using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using EditorHelper.Models;

namespace EditorHelper.Services.Install;

/// <summary>Прогресс скачивания: какая часть, сколько байт, скорость.</summary>
public sealed record PackageDownloadProgress(int FileIndex, int FileCount, string FileName, long FileBytes, long FileSize, long TotalBytes, long TotalSize, double BytesPerSecond);

public sealed class PackageDownloadException : Exception
{
    public PackageDownloadException(string message, Exception? inner = null) : base(message, inner) { }
}

/// <summary>
/// Скачивание файлов пакета. Файл пишется в «имя.part» потоком (без загрузки в память);
/// при обрыве или повторном запуске докачивается с последнего байта (Range), уже скачанный
/// целиком файл повторно не качается. Временные сбои сети повторяются с паузой, после
/// скачивания размер сверяется с тем, что сообщил сервер: обрезанный файл не выдаётся за целый.
/// </summary>
public sealed class PackageDownloader
{
    private const int BufferSize = 1024 * 1024;
    internal static int MaxAttempts = 6;
    internal static TimeSpan RetryBase = TimeSpan.FromSeconds(1);

    private readonly HttpClient _http;
    private readonly Action<HttpRequestMessage>? _authorize;

    public PackageDownloader(HttpClient http, Action<HttpRequestMessage>? authorize)
    {
        _http = http;
        _authorize = authorize;
    }

    /// <summary>Скачивает все файлы в папку и возвращает пути готовых файлов в том же порядке.</summary>
    public async Task<IReadOnlyList<string>> DownloadAllAsync(
        IReadOnlyList<PackageFileInfo> files, string folder, IProgress<PackageDownloadProgress>? progress, CancellationToken ct)
    {
        Directory.CreateDirectory(folder);
        var totalSize = files.Sum(f => f.SizeBytes);

        // Места должно хватить на то, что ещё не скачано
        var remaining = files.Sum(f => Math.Max(0, f.SizeBytes - ExistingBytes(Path.Combine(folder, SafeName(f.Name)), f.SizeBytes)));
        DiskSpace.Require(folder, remaining, "скачивания");

        var paths = new List<string>();
        long doneBefore = 0;
        for (var i = 0; i < files.Count; i++)
        {
            var file = files[i];
            var target = Path.Combine(folder, SafeName(file.Name));
            await DownloadOneAsync(file, target, i, files.Count, doneBefore, totalSize, progress, ct);
            doneBefore += file.SizeBytes;
            paths.Add(target);
        }
        return paths;
    }

    private static long ExistingBytes(string target, long size)
    {
        if (File.Exists(target) && new FileInfo(target).Length == size) return size;
        return File.Exists(target + ".part") ? new FileInfo(target + ".part").Length : 0;
    }

    private async Task DownloadOneAsync(PackageFileInfo file, string target, int index, int count,
        long doneBefore, long totalSize, IProgress<PackageDownloadProgress>? progress, CancellationToken ct)
    {
        // Уже скачан целиком при прошлом запуске: повторно не качаем
        if (File.Exists(target) && new FileInfo(target).Length == file.SizeBytes)
        {
            progress?.Report(new PackageDownloadProgress(index, count, file.Name, file.SizeBytes, file.SizeBytes, doneBefore + file.SizeBytes, totalSize, 0));
            return;
        }
        if (File.Exists(target)) File.Delete(target); // другого размера: старый или чужой файл

        var part = target + ".part";
        var speed = new SpeedMeter();

        for (var attempt = 1; ; attempt++)
        {
            ct.ThrowIfCancellationRequested();
            var have = File.Exists(part) ? new FileInfo(part).Length : 0;
            if (have > file.SizeBytes) { File.Delete(part); have = 0; }

            try
            {
                if (have < file.SizeBytes || file.SizeBytes == 0)
                    await TransferAsync(file, part, have, index, count, doneBefore, totalSize, speed, progress, ct);

                var length = new FileInfo(part).Length;
                if (length != file.SizeBytes)
                {
                    if (length < file.SizeBytes) throw new IOException("соединение оборвалось до конца файла");
                    File.Delete(part);
                    throw new PackageDownloadException($"Файл «{file.Name}» повреждён: получено {length} байт вместо {file.SizeBytes}.");
                }

                File.Move(part, target, overwrite: true);
                return;
            }
            catch (Exception ex) when (IsTransient(ex) && attempt < MaxAttempts && !ct.IsCancellationRequested)
            {
                // Сеть моргнула или сервер перегружен: ждём и докачиваем с того же места
                await Task.Delay(TimeSpan.FromTicks(RetryBase.Ticks * (1L << Math.Min(attempt - 1, 5))), ct);
            }
            catch (Exception ex) when (IsTransient(ex) && !ct.IsCancellationRequested)
            {
                throw new PackageDownloadException($"Не удалось скачать «{file.Name}»: сеть недоступна. Повторите позже, скачанное сохранится.", ex);
            }
        }
    }

    private async Task TransferAsync(PackageFileInfo file, string part, long have, int index, int count,
        long doneBefore, long totalSize, SpeedMeter speed, IProgress<PackageDownloadProgress>? progress, CancellationToken ct)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, file.Url);
        _authorize?.Invoke(request);
        if (have > 0) request.Headers.Range = new RangeHeaderValue(have, null);

        using var response = await _http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct);
        if (response.StatusCode == HttpStatusCode.Unauthorized)
            throw new PackageDownloadException("Войдите в аккаунт, чтобы скачать программу.");
        if (response.StatusCode == HttpStatusCode.NotFound)
            throw new PackageDownloadException($"Файл «{file.Name}» не найден на сервере. Возможно, карточку обновили: откройте её заново.");
        if (response.StatusCode == HttpStatusCode.RequestedRangeNotSatisfiable)
        {
            // Сервер считает, что файл короче: начинаем заново
            File.Delete(part);
            throw new IOException("сервер не принял докачку");
        }
        if ((int)response.StatusCode >= 500) throw new HttpRequestException($"сервер ответил {(int)response.StatusCode}", null, response.StatusCode);
        if (!response.IsSuccessStatusCode)
            throw new PackageDownloadException($"Сервер отказал в скачивании «{file.Name}» ({(int)response.StatusCode}).");

        // Сервер проигнорировал Range и прислал файл целиком: пишем с нуля
        var append = have > 0 && response.StatusCode == HttpStatusCode.PartialContent;
        if (!append) have = 0;

        await using var input = await response.Content.ReadAsStreamAsync(ct);
        await using var output = new FileStream(part, append ? FileMode.Append : FileMode.Create, FileAccess.Write, FileShare.None, BufferSize, useAsync: true);

        var buffer = new byte[BufferSize];
        var lastReport = Stopwatch.StartNew();
        int read;
        while ((read = await input.ReadAsync(buffer, ct)) > 0)
        {
            await output.WriteAsync(buffer.AsMemory(0, read), ct);
            have += read;
            speed.Add(read);
            if (lastReport.ElapsedMilliseconds >= 200)
            {
                lastReport.Restart();
                progress?.Report(new PackageDownloadProgress(index, count, file.Name, have, file.SizeBytes, doneBefore + have, totalSize, speed.BytesPerSecond));
            }
        }
        progress?.Report(new PackageDownloadProgress(index, count, file.Name, have, file.SizeBytes, doneBefore + have, totalSize, speed.BytesPerSecond));
    }

    private static bool IsTransient(Exception ex) => ex switch
    {
        PackageDownloadException => false,
        OperationCanceledException => false,
        HttpRequestException h => h.StatusCode is null or >= HttpStatusCode.InternalServerError or HttpStatusCode.RequestTimeout or HttpStatusCode.TooManyRequests,
        IOException => true,
        _ => false
    };

    internal static string SafeName(string name)
    {
        var clean = (name ?? "").Replace('\\', '/').Split('/').Last().Trim();
        foreach (var bad in Path.GetInvalidFileNameChars()) clean = clean.Replace(bad, '_');
        return clean is "" or "." or ".." ? "file" : clean;
    }

    /// <summary>Скорость по последним секундам, а не средняя с начала: она честнее при обрывах.</summary>
    private sealed class SpeedMeter
    {
        private readonly Queue<(long Ticks, long Bytes)> _window = new();
        private readonly Stopwatch _clock = Stopwatch.StartNew();
        private long _bytes;

        public void Add(long bytes)
        {
            var now = _clock.ElapsedTicks;
            _window.Enqueue((now, bytes));
            _bytes += bytes;
            while (_window.Count > 0 && now - _window.Peek().Ticks > Stopwatch.Frequency * 3)
                _bytes -= _window.Dequeue().Bytes;
        }

        public double BytesPerSecond
        {
            get
            {
                if (_window.Count < 2) return 0;
                var seconds = (double)(_clock.ElapsedTicks - _window.Peek().Ticks) / Stopwatch.Frequency;
                return seconds > 0.05 ? _bytes / seconds : 0;
            }
        }
    }
}

internal static class DiskSpace
{
    /// <summary>Проверяет, что на диске папки есть столько места (плюс 200 МБ запаса).</summary>
    public static void Require(string folder, long bytes, string purpose)
    {
        if (bytes <= 0) return;
        try
        {
            var root = Path.GetPathRoot(Path.GetFullPath(folder));
            if (string.IsNullOrEmpty(root)) return;
            var free = new DriveInfo(root).AvailableFreeSpace;
            const long reserve = 200L * 1024 * 1024;
            if (free < bytes + reserve)
                throw new PackageDownloadException(
                    $"Недостаточно места на диске {root.TrimEnd('\\')} для {purpose}: нужно {Ui.Format.FileSize(bytes + reserve)}, свободно {Ui.Format.FileSize(free)}.");
        }
        catch (PackageDownloadException) { throw; }
        catch { /* сетевой диск или нет прав: не мешаем, ошибка всплывёт при записи */ }
    }
}

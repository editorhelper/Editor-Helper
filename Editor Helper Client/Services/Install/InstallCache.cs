using System.IO;

namespace EditorHelper.Services.Install;

/// <summary>
/// Скачанные установщики программ и обновлений не должны копиться на диске. Папка установки
/// удаляется сразу после установки, а если установка не дошла до конца — живёт несколько дней,
/// чтобы кнопка «Запустить установщик» не качала гигабайты заново, и потом удаляется сама.
/// Установщик обновления после запуска больше не нужен: при следующем обновлении скачается свежий,
/// поэтому при следующем старте приложения (обновлённого им же) он удаляется.
/// </summary>
internal static class InstallCache
{
    /// <summary>Сколько хранить скачанное для незавершённой установки.</summary>
    public static readonly TimeSpan KeepFor = TimeSpan.FromDays(3);

    /// <summary>Установщик обновления моложе этого может ещё работать (приложение перезапущено им же).</summary>
    public static readonly TimeSpan UpdateGrace = TimeSpan.FromMinutes(10);

    public static string InstallsRoot => Path.Combine(AppPaths.UserDataFolder, "installs");

    public static string UpdatesRoot => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "EditorHelper", "updates");

    /// <summary>
    /// Удаляет давно не тронутые папки установок и использованные установщики обновлений.
    /// busy — папки идущих сейчас установок, их не трогаем. Возвращает освобождённые байты.
    /// </summary>
    public static long Sweep(string installsRoot, string updatesRoot, DateTime nowUtc, IReadOnlySet<string>? busy = null)
    {
        long freed = 0;
        foreach (var dir in Folders(installsRoot))
        {
            if (busy?.Contains(dir.Name) == true) continue;
            if (nowUtc - LastActivity(dir) < KeepFor) continue;
            freed += DeleteFolder(dir);
        }
        foreach (var file in Files(updatesRoot))
        {
            if (nowUtc - file.LastWriteTimeUtc < UpdateGrace) continue;
            freed += DeleteFile(file);
        }
        return freed;
    }

    /// <summary>Сколько сейчас занимают скачанные установщики.</summary>
    public static long Size(string installsRoot, string updatesRoot) =>
        Folders(installsRoot).Sum(FolderSize) + Files(updatesRoot).Sum(f => f.Length);

    /// <summary>Удаляет всё скачанное, кроме идущих установок. Возвращает освобождённые байты.</summary>
    public static long Clear(string installsRoot, string updatesRoot, DateTime nowUtc, IReadOnlySet<string>? busy = null)
    {
        long freed = 0;
        foreach (var dir in Folders(installsRoot))
            if (busy?.Contains(dir.Name) != true) freed += DeleteFolder(dir);
        foreach (var file in Files(updatesRoot))
        {
            // Свежий «.part» — обновление качается прямо сейчас
            var downloading = file.Name.EndsWith(".part", StringComparison.OrdinalIgnoreCase) && nowUtc - file.LastWriteTimeUtc < UpdateGrace;
            if (!downloading) freed += DeleteFile(file);
        }
        return freed;
    }

    /// <summary>Имя папки установки для id карточки — так их называет <see cref="PackageInstaller"/>.</summary>
    public static string FolderName(string resourceId) => PackageDownloader.SafeName(resourceId);

    /// <summary>Размер папки установки (0 — её нет).</summary>
    public static long SizeAt(string folder) => Directory.Exists(folder) ? FolderSize(new DirectoryInfo(folder)) : 0;

    /// <summary>Удаляет папку установки; занятые файлы остаются. Возвращает освобождённые байты.</summary>
    public static long DeleteAt(string folder) => Directory.Exists(folder) ? DeleteFolder(new DirectoryInfo(folder)) : 0;

    /// <summary>
    /// Установщик часто не отпускает свои файлы сразу (закрывается чуть позже, чем программа
    /// появилась в системе) — пробуем удалить ещё раз, пока не получится.
    /// </summary>
    public static async Task DeleteWhenReleasedAsync(string folder, TimeSpan every, TimeSpan giveUpAfter)
    {
        var deadline = DateTime.UtcNow + giveUpAfter;
        while (Directory.Exists(folder) && DateTime.UtcNow < deadline)
        {
            await Task.Delay(every);
            DeleteAt(folder);
        }
    }

    private static DateTime LastActivity(DirectoryInfo dir)
    {
        var last = dir.LastWriteTimeUtc;
        try
        {
            foreach (var file in dir.EnumerateFiles("*", SearchOption.AllDirectories))
                if (file.LastWriteTimeUtc > last) last = file.LastWriteTimeUtc;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        return last;
    }

    private static IEnumerable<DirectoryInfo> Folders(string root)
    {
        try { return Directory.Exists(root) ? new DirectoryInfo(root).GetDirectories() : []; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return []; }
    }

    private static IEnumerable<FileInfo> Files(string root)
    {
        try { return Directory.Exists(root) ? new DirectoryInfo(root).GetFiles() : []; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return []; }
    }

    private static long FolderSize(DirectoryInfo dir)
    {
        try { return dir.EnumerateFiles("*", SearchOption.AllDirectories).Sum(f => f.Length); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return 0; }
    }

    private static long DeleteFolder(DirectoryInfo dir)
    {
        var size = FolderSize(dir);
        try { dir.Delete(recursive: true); return size; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            // Файл держит запущенный установщик: удалим в следующий раз
            return size - FolderSize(dir);
        }
    }

    private static long DeleteFile(FileInfo file)
    {
        try { var size = file.Length; file.Delete(); return size; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return 0; }
    }
}

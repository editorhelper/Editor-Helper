using System.IO;
using System.Windows.Media.Imaging;
using EditorHelper.Services;

namespace EditorHelper.Ui;

/// <summary>
/// Загружает изображения обложек. Отсутствующая или повреждённая картинка —
/// это не ошибка приложения: карточка просто покажет тип ресурса.
/// </summary>
public static class ThumbnailLoader
{
    private static readonly Dictionary<string, BitmapImage?> Cache = new();

    // Неудачная загрузка с сервера (сеть, карточка ещё не опубликована) не запоминается навсегда:
    // через полминуты обложку можно попробовать снова, без перезапуска приложения
    private static readonly Dictionary<string, DateTime> RemoteFailures = new();
    internal static TimeSpan RetryAfter = TimeSpan.FromSeconds(30);
    private const long MaxRemoteBytes = 10 * 1024 * 1024;
    private static readonly System.Net.Http.HttpClient Http = new() { Timeout = TimeSpan.FromSeconds(20) };

    /// <summary>Обложка по ссылке из интернета: её нельзя тянуть на интерфейсном потоке.</summary>
    public static bool IsRemote(string? thumbnail) =>
        !string.IsNullOrWhiteSpace(thumbnail) &&
        Uri.TryCreate(thumbnail, UriKind.Absolute, out var u) &&
        (u.Scheme == Uri.UriSchemeHttp || u.Scheme == Uri.UriSchemeHttps);

    /// <summary>
    /// Быстрый путь для построения карточек: готовая обложка из кэша или файл с диска.
    /// Удалённые обложки здесь не качаются (вернётся null): для них есть <see cref="LoadRemoteAsync"/>.
    /// Раньше BitmapImage с OnLoad скачивал картинку прямо внутри EndInit на интерфейсном потоке,
    /// и каждая обложка с сервера подвешивала окно, пока строились карточки.
    /// </summary>
    public static BitmapImage? TryLoadFast(string? thumbnail)
    {
        if (string.IsNullOrWhiteSpace(thumbnail)) return null;
        if (Cache.TryGetValue(thumbnail, out var cached)) return cached;
        return IsRemote(thumbnail) ? null : TryLoad(thumbnail);
    }

    /// <summary>
    /// Скачивает обложку целиком, декодирует её в фоне и отдаёт готовое замороженное изображение.
    /// Раньше адрес отдавался BitmapImage напрямую: WPF качает такие картинки асинхронно, Freeze()
    /// на недокачанной падал, и вместо обложки с сервера всегда показывалась заглушка.
    /// </summary>
    public static async Task<BitmapImage?> LoadRemoteAsync(string? thumbnail)
    {
        if (!IsRemote(thumbnail)) return null;
        var url = thumbnail!;
        if (Cache.TryGetValue(url, out var cached)) return cached;
        if (RemoteFailures.TryGetValue(url, out var failedAt) && DateTime.UtcNow - failedAt < RetryAfter) return null;

        var bytes = await DownloadAsync(url);
        var image = bytes == null ? null : await Task.Run(() => Decode(bytes));
        if (image != null)
        {
            Cache[url] = image;
            RemoteFailures.Remove(url);
        }
        else
        {
            RemoteFailures[url] = DateTime.UtcNow;
        }
        return image;
    }

    private static async Task<byte[]?> DownloadAsync(string url)
    {
        try
        {
            using var response = await Http.GetAsync(url, System.Net.Http.HttpCompletionOption.ResponseHeadersRead);
            if (!response.IsSuccessStatusCode) return null;
            if (response.Content.Headers.ContentLength is > MaxRemoteBytes) return null;

            await using var input = await response.Content.ReadAsStreamAsync();
            using var buffer = new MemoryStream();
            var chunk = new byte[81920];
            int read;
            while ((read = await input.ReadAsync(chunk)) > 0)
            {
                if (buffer.Length + read > MaxRemoteBytes) return null;
                buffer.Write(chunk, 0, read);
            }
            return buffer.ToArray();
        }
        catch
        {
            return null;
        }
    }

    private static BitmapImage? Decode(byte[] bytes)
    {
        try
        {
            var image = new BitmapImage();
            image.BeginInit();
            image.StreamSource = new MemoryStream(bytes);
            image.CacheOption = BitmapCacheOption.OnLoad;
            image.DecodePixelWidth = 480;
            image.EndInit();
            image.Freeze();
            return image;
        }
        catch
        {
            return null;
        }
    }

    public static BitmapImage? TryLoad(string? thumbnail)
    {
        if (string.IsNullOrWhiteSpace(thumbnail) || IsRemote(thumbnail)) return null;

        if (Cache.TryGetValue(thumbnail, out var cached)) return cached;

        var result = Load(thumbnail);
        Cache[thumbnail] = result;
        return result;
    }

    private static BitmapImage? Load(string thumbnail)
    {
        try
        {
            // Только файлы на диске: обложки с сервера загружает LoadRemoteAsync
            if (IsRemote(thumbnail)) return null;
            var uri = new Uri(Path.Combine(AppPaths.Root, thumbnail), UriKind.Absolute);

            if (uri.IsFile && !File.Exists(uri.LocalPath)) return null;

            var image = new BitmapImage();
            image.BeginInit();
            image.UriSource = uri;
            image.CacheOption = BitmapCacheOption.OnLoad;
            image.DecodePixelWidth = 480;
            image.EndInit();
            image.Freeze();

            return image;
        }
        catch
        {
            return null;
        }
    }
}
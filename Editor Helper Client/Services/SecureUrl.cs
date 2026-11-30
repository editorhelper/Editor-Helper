namespace EditorHelper.Services;

/// <summary>
/// Проверка адреса сервера: сессия, обновления и файлы ходят только по HTTPS.
/// Обычный http разрешён лишь для сервера разработки на этой же машине.
/// </summary>
internal static class SecureUrl
{
    public static bool IsAllowed(string? url)
    {
        if (string.IsNullOrWhiteSpace(url) || !Uri.TryCreate(url.Trim(), UriKind.Absolute, out var uri))
            return false;

        if (uri.Scheme == Uri.UriSchemeHttps) return true;
        if (uri.Scheme != Uri.UriSchemeHttp) return false;

        return uri.IsLoopback;
    }

    /// <summary>Адрес без хвостового слэша, либо ArgumentException.</summary>
    public static string Require(string url)
    {
        if (!IsAllowed(url))
            throw new ArgumentException(
                "Адрес сервера должен начинаться с https:// (http допустим только для localhost).", nameof(url));
        return url.Trim().TrimEnd('/');
    }
}

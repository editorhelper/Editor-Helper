using System.Text.RegularExpressions;
using EditorHelper.Server.Storage;

namespace EditorHelper.Server.Telegram;

/// <summary>Ссылка на пост: приватный канал (t.me/c/123/45) или публичный (t.me/name/45).</summary>
public sealed record TelegramPostLink(long? ChannelId, string? Username, int MessageId)
{
    private static readonly Regex Private = new(@"^https?://(?:www\.)?(?:t|telegram)\.me/c/(\d{1,20})/(?:\d+/)?(\d{1,10})/?(?:\?.*)?$", RegexOptions.IgnoreCase);
    private static readonly Regex Public = new(@"^https?://(?:www\.)?(?:t|telegram)\.me/([A-Za-z][A-Za-z0-9_]{3,31})/(?:\d+/)?(\d{1,10})/?(?:\?.*)?$", RegexOptions.IgnoreCase);

    public static TelegramPostLink? Parse(string? url)
    {
        url = url?.Trim();
        if (string.IsNullOrEmpty(url)) return null;

        var m = Private.Match(url);
        if (m.Success && long.TryParse(m.Groups[1].Value, out var channel) && int.TryParse(m.Groups[2].Value, out var id) && id > 0)
            return new TelegramPostLink(channel, null, id);

        m = Public.Match(url);
        if (m.Success && int.TryParse(m.Groups[2].Value, out id) && id > 0 &&
            !m.Groups[1].Value.Equals("c", StringComparison.OrdinalIgnoreCase))
            return new TelegramPostLink(null, m.Groups[1].Value, id);

        return null;
    }

    /// <summary>Ключ канала для PackageFile.ChatId: "c:123" или "@name".</summary>
    public string ChatKey => ChannelId is { } id ? "c:" + id : "@" + Username;
}

/// <summary>
/// Посты канала и их файлы. Bot API для этого не годится: он не читает сообщения по ссылке
/// и не отдаёт файлы больше 20 МБ. Реализация на MTProto (от имени того же бота) снимает
/// оба ограничения: файл до 4 ГБ читается кусками по 1 МБ и сразу уходит клиенту.
/// </summary>
public interface ITelegramPostStore
{
    /// <summary>Настроено ли (есть TELEGRAM_API_ID и TELEGRAM_API_HASH).</summary>
    bool IsConfigured { get; }

    /// <summary>Файлы поста: сам пост и, если он часть альбома, все сообщения альбома.</summary>
    Task<IReadOnlyList<PackageFile>> ReadPostAsync(TelegramPostLink link, CancellationToken ct);

    /// <summary>Пишет байты файла [offset, offset+count) в output. Возвращает, сколько записано.</summary>
    Task<long> CopyAsync(PackageFile file, long offset, long count, Stream output, CancellationToken ct);
}

public sealed class TelegramPostException : Exception
{
    public TelegramPostException(string message, Exception? inner = null) : base(message, inner) { }
}

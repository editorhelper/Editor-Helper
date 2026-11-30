using System.Collections.Concurrent;
using EditorHelper.Server.Storage;
using TL;

namespace EditorHelper.Server.Telegram;

/// <summary>
/// Чтение постов и файлов канала по MTProto от имени бота (WTelegramClient).
/// Нужны TELEGRAM_API_ID и TELEGRAM_API_HASH (my.telegram.org) и токен бота; бот должен
/// быть участником канала. Сессия хранится в папке данных сервера, секреты в журнал не пишутся.
/// </summary>
public sealed class MtprotoPostStore : ITelegramPostStore, IAsyncDisposable
{
    // Telegram отдаёт файл кусками до 1 МБ, смещение кратно размеру куска
    internal const int ChunkSize = 1024 * 1024;
    // Замеры на реальном канале: бот получает около 5 МБ/с при любом числе параллельных
    // запросов, лишние запросы лишь чаще упираются в FLOOD_WAIT. Двух хватает, чтобы скрыть задержку.
    internal static int Prefetch = 2;
    // FLOOD_WAIT при скачивании — обычное дело (Telegram дозирует скорость бота), это не ошибка
    private const int MaxFloodWaits = 40;

    private readonly ServerConfig _config;
    private readonly ILogger _logger;
    private readonly SemaphoreSlim _gate = new(1, 1);
    private WTelegram.Client? _client;

    // Документы с действующим file_reference: ссылка на файл живёт ограниченное время,
    // при FILE_REFERENCE_EXPIRED сообщение перечитывается
    private readonly ConcurrentDictionary<string, Document> _documents = new();
    private readonly ConcurrentDictionary<string, InputChannelBase> _channels = new();

    public MtprotoPostStore(ServerConfig config, ILogger<MtprotoPostStore> logger)
    {
        _config = config;
        _logger = logger;
        WTelegram.Helpers.Log = (level, message) =>
        {
            // Уровни 3+ — предупреждения и ошибки библиотеки, остальное шум
            if (level >= 3) logger.LogWarning("MTProto: {Message}", message);
        };
    }

    public bool IsConfigured =>
        _config.TelegramApiId > 0 && !string.IsNullOrWhiteSpace(_config.TelegramApiHash) &&
        !string.IsNullOrWhiteSpace(_config.TelegramToken);

    private async Task<WTelegram.Client> ClientAsync(CancellationToken ct)
    {
        if (_client != null) return _client;
        if (!IsConfigured)
            throw new TelegramPostException("Чтение постов Telegram не настроено: задайте TELEGRAM_API_ID и TELEGRAM_API_HASH на сервере.");

        await _gate.WaitAsync(ct);
        try
        {
            if (_client != null) return _client;
            var session = Path.Combine(_config.DataDir, "mtproto.session");
            var client = new WTelegram.Client(what => what switch
            {
                "api_id" => _config.TelegramApiId.ToString(),
                "api_hash" => _config.TelegramApiHash,
                "bot_token" => _config.TelegramToken,
                "session_pathname" => session,
                _ => null
            });
            try
            {
                await client.LoginBotIfNeeded(_config.TelegramToken);
            }
            catch (Exception ex)
            {
                client.Dispose();
                throw new TelegramPostException("Не удалось войти в Telegram от имени бота: " + ex.Message, ex);
            }
            _client = client;
            return client;
        }
        finally { _gate.Release(); }
    }

    public async Task<IReadOnlyList<PackageFile>> ReadPostAsync(TelegramPostLink link, CancellationToken ct)
    {
        var client = await ClientAsync(ct);
        var channel = await ResolveChannelAsync(client, link, ct);

        // Альбом — соседние сообщения с одним grouped_id; Telegram кладёт до 10 файлов в альбом
        var ids = Enumerable.Range(link.MessageId - 10, 21).Where(i => i > 0)
            .Select(i => (InputMessage)new InputMessageID { id = i }).ToArray();
        Messages_MessagesBase result;
        try { result = await client.Channels_GetMessages(channel, ids); }
        catch (RpcException ex) { throw new TelegramPostException(Describe(ex), ex); }

        var messages = result.Messages.OfType<Message>().ToList();
        var target = messages.FirstOrDefault(m => m.id == link.MessageId)
                     ?? throw new TelegramPostException("Пост не найден: возможно, он удалён или бот не видит этот канал.");

        var album = target.grouped_id != 0
            ? messages.Where(m => m.grouped_id == target.grouped_id).OrderBy(m => m.id).ToList()
            : new List<Message> { target };

        var files = new List<PackageFile>();
        foreach (var message in album)
        {
            if (message.media is not MessageMediaDocument { document: Document document }) continue;
            var file = new PackageFile
            {
                Name = SafeName(document.Filename) ?? $"file-{message.id}",
                SizeBytes = document.size,
                MessageId = message.id,
                ChatId = link.ChatKey,
                DocumentId = document.id
            };
            _documents[Key(file)] = document;
            files.Add(file);
        }

        if (files.Count == 0) throw new TelegramPostException("В посте нет файлов.");
        return files;
    }

    public async Task<long> CopyAsync(PackageFile file, long offset, long count, Stream output, CancellationToken ct)
    {
        if (offset < 0 || count <= 0 || offset >= file.SizeBytes) return 0;
        count = Math.Min(count, file.SizeBytes - offset);

        var client = await ClientAsync(ct);
        var document = await DocumentAsync(client, file, refresh: false, ct);
        var dcClient = await DcClientAsync(client, document);

        long written = 0;
        var aligned = offset - offset % ChunkSize;
        var skip = (int)(offset - aligned);

        // Несколько кусков запрашиваются заранее: скорость упирается в задержку до Telegram, а не в канал
        var pending = new Queue<Task<byte[]>>();
        var next = aligned;
        var end = offset + count;
        void Enqueue()
        {
            while (pending.Count < Prefetch && next < end)
            {
                var at = next;
                pending.Enqueue(FetchChunkAsync(client, () => document, d => document = d, file, dcClient, at, ct));
                next += ChunkSize;
            }
        }

        Enqueue();
        while (pending.Count > 0)
        {
            var bytes = await pending.Dequeue();
            Enqueue();
            if (bytes.Length == 0) break;
            var take = (int)Math.Min(bytes.Length - skip, count - written);
            if (take > 0) await output.WriteAsync(bytes.AsMemory(skip, take), ct);
            written += Math.Max(take, 0);
            skip = 0;
            if (written >= count) break;
        }
        return written;
    }

    private async Task<byte[]> FetchChunkAsync(WTelegram.Client client, Func<Document> current, Action<Document> replace,
        PackageFile file, WTelegram.Client dcClient, long offset, CancellationToken ct)
    {
        var floods = 0;
        for (var attempt = 0; ; attempt++)
        {
            ct.ThrowIfCancellationRequested();
            var document = current();
            try
            {
                var location = new InputDocumentFileLocation
                {
                    id = document.id, access_hash = document.access_hash,
                    file_reference = document.file_reference, thumb_size = ""
                };
                var part = await dcClient.Upload_GetFile(location, offset, ChunkSize);
                return part is Upload_File f ? f.bytes : throw new TelegramPostException("Telegram вернул файл через CDN, это не поддерживается.");
            }
            catch (RpcException ex) when (ex.Message.StartsWith("FILE_REFERENCE_") && attempt < 2)
            {
                replace(await DocumentAsync(client, file, refresh: true, ct));
            }
            catch (RpcException ex) when (ex.Code == 420 && ex.X <= 300 && ++floods <= MaxFloodWaits)
            {
                // FLOOD_WAIT: Telegram просит подождать несколько секунд — ждём и берём тот же кусок
                attempt--;
                await Task.Delay(TimeSpan.FromSeconds(Math.Max(ex.X, 1)), ct);
            }
            catch (Exception ex) when (ex is IOException or System.Net.Sockets.SocketException && attempt < 3)
            {
                await Task.Delay(TimeSpan.FromSeconds(1 << attempt), ct);
            }
            catch (RpcException ex)
            {
                throw new TelegramPostException(Describe(ex), ex);
            }
        }
    }

    private async Task<Document> DocumentAsync(WTelegram.Client client, PackageFile file, bool refresh, CancellationToken ct)
    {
        if (!refresh && _documents.TryGetValue(Key(file), out var cached)) return cached;

        var link = ParseChatKey(file.ChatId, (int)file.MessageId)
                   ?? throw new TelegramPostException("У файла нет ссылки на канал, проверьте пост заново.");
        var channel = await ResolveChannelAsync(client, link, ct);
        var result = await client.Channels_GetMessages(channel, new InputMessage[] { new InputMessageID { id = (int)file.MessageId } });
        if (result.Messages.OfType<Message>().FirstOrDefault()?.media is not MessageMediaDocument { document: Document document } ||
            document.id != file.DocumentId)
            throw new TelegramPostException("Файл в посте изменился или удалён. Проверьте ссылку на пост в карточке заново.");
        _documents[Key(file)] = document;
        return document;
    }

    private static async Task<WTelegram.Client> DcClientAsync(WTelegram.Client client, Document document)
    {
        try { return await client.GetClientForDC(document.dc_id, true); }
        catch { return client; }
    }

    private async Task<InputChannelBase> ResolveChannelAsync(WTelegram.Client client, TelegramPostLink link, CancellationToken ct)
    {
        if (_channels.TryGetValue(link.ChatKey, out var known)) return known;
        try
        {
            ChatBase? chat;
            if (link.Username != null)
            {
                var resolved = await client.Contacts_ResolveUsername(link.Username);
                chat = resolved.Chat;
            }
            else
            {
                // Боту access_hash канала, где он состоит, не нужен: Telegram принимает 0
                var chats = await client.Channels_GetChannels(new InputChannel(link.ChannelId!.Value, 0));
                chat = chats.chats.Values.FirstOrDefault();
            }
            if (chat is not Channel channel)
                throw new TelegramPostException("Канал не найден. Добавьте бота в канал (достаточно прав участника).");
            InputChannelBase input = channel;
            _channels[link.ChatKey] = input;
            return input;
        }
        catch (RpcException ex) { throw new TelegramPostException(Describe(ex), ex); }
    }

    private static string Describe(RpcException ex) => ex.Message switch
    {
        "CHANNEL_INVALID" or "CHANNEL_PRIVATE" or "PEER_ID_INVALID" =>
            "Бот не имеет доступа к каналу. Добавьте бота в канал и повторите.",
        "MSG_ID_INVALID" => "Пост не найден.",
        "USERNAME_NOT_OCCUPIED" or "USERNAME_INVALID" => "Канал с таким именем не найден.",
        _ => "Ошибка Telegram: " + ex.Message
    };

    private static TelegramPostLink? ParseChatKey(string? chatKey, int messageId)
    {
        if (chatKey == null) return null;
        if (chatKey.StartsWith("c:") && long.TryParse(chatKey[2..], out var id)) return new TelegramPostLink(id, null, messageId);
        if (chatKey.StartsWith("@")) return new TelegramPostLink(null, chatKey[1..], messageId);
        return null;
    }

    private static string Key(PackageFile file) => $"{file.ChatId}:{file.MessageId}:{file.DocumentId}";

    /// <summary>Имя файла без путей и запрещённых символов: оно станет именем файла у пользователя.</summary>
    public static string? SafeName(string? name)
    {
        if (string.IsNullOrWhiteSpace(name)) return null;
        // Path.GetFileName не годится: на Windows он считает «b:» в «b:c.rar» диском
        name = name.Replace('\\', '/').Split('/').Last().Trim();
        foreach (var bad in Path.GetInvalidFileNameChars().Concat(new[] { '<', '>', ':', '"', '|', '?', '*' }))
            name = name.Replace(bad, '_');
        return name is "" or "." or ".." ? null : name;
    }

    public async ValueTask DisposeAsync()
    {
        _client?.Dispose();
        await Task.CompletedTask;
    }
}

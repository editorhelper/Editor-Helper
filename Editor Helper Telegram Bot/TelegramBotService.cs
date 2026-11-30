using System.Collections.Concurrent;
using System.Text;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Storage;

namespace EditorHelper.Server.Telegram;

public sealed class TelegramBotService : BackgroundService
{
    private readonly ServerConfig _config;
    private readonly IdentityStore _identity;
    private readonly CatalogRepository _catalog;
    private readonly ILogger<TelegramBotService> _logger;
    private readonly AdminActionTickets _pending = new();


    public TelegramBotService(ServerConfig config, IdentityStore identity, CatalogRepository catalog, ILogger<TelegramBotService> logger)
    {
        _config = config;
        _identity = identity;
        _catalog = catalog;
        _logger = logger;
    }

    // Паузы между попытками запуска бота; открыты, чтобы тест мог их сократить
    public static TimeSpan StartupRetryInitial = TimeSpan.FromSeconds(5);
    public static TimeSpan StartupRetryMax = TimeSpan.FromMinutes(5);

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        if (string.IsNullOrWhiteSpace(_config.TelegramToken))
        {
            _logger.LogInformation("Telegram bot is not configured; login, admin and discovery handlers are disabled.");
            return;
        }

        var bot = new TelegramClient(_config.TelegramToken, apiBase: _config.TelegramApiBase);
        TgUser? me = null;

        // Раньше одна неудачная попытка при старте (короткий сбой сети на VPS) выключала бота
        // до следующего перезапуска сервиса. Теперь попытки повторяются с растущей паузой,
        // не чаще раза в 5 минут, пока сервис работает
        var retryDelay = StartupRetryInitial;
        while (me == null)
        {
            try
            {
                var candidate = await bot.GetMeAsync(stoppingToken);
                if (!string.IsNullOrWhiteSpace(_config.TelegramChannel)) await VerifyChannelAccessAsync(bot, candidate, stoppingToken);
                me = candidate;
            }
            catch (OperationCanceledException) when (stoppingToken.IsCancellationRequested) { return; }
            catch (TelegramException ex)
            {
                _logger.LogError(ex,
                    "Telegram bot startup failed: {Message}. Check TELEGRAM_BOT_TOKEN (401 Unauthorized = token revoked or wrong, 404 Not Found = token value is corrupted, e.g. stray whitespace or placeholder), TELEGRAM_CHANNEL_ID and bot admin rights in the channel. The token itself is not logged. Next attempt in {Delay}.",
                    ex.Message, retryDelay);
            }
            catch (Exception ex) when (ex is HttpRequestException or TaskCanceledException)
            {
                _logger.LogError(ex,
                    "Telegram bot startup failed: could not reach {ApiBase} — network, proxy or TELEGRAM_API_BASE problem. Next attempt in {Delay}.",
                    _config.TelegramApiBase, retryDelay);
            }

            if (me != null) break;
            try { await Task.Delay(retryDelay, stoppingToken); }
            catch (OperationCanceledException) { return; }
            retryDelay = TimeSpan.FromTicks(Math.Min(retryDelay.Ticks * 2, StartupRetryMax.Ticks));
        }
        if (retryDelay != StartupRetryInitial)
            _logger.LogInformation("Telegram bot started after retrying.");

        using var gate = PollingGate.Acquire("bot:" + me.Id);
        if (gate == null)
        {
            _logger.LogWarning("Telegram polling already active for bot {BotId}.", me.Id);
            return;
        }

        var offset = await LoadOffsetAsync();
        _logger.LogInformation("Single Telegram bot @{Username} is running login, admin and catalog handlers.", me.Username);
        while (!stoppingToken.IsCancellationRequested)
        {
            try
            {
                var updates = await bot.GetUpdatesAsync(offset, Math.Min(_config.PollTimeoutSeconds, 20), new[] { "message", "callback_query", "channel_post" }, stoppingToken);
                foreach (var update in updates)
                {
                    offset = Math.Max(offset, update.UpdateId + 1);
                    await HandleUpdateAsync(bot, update, stoppingToken);
                }
                if (updates.Count > 0 && !string.IsNullOrWhiteSpace(_config.TelegramChannel)) await SaveOffsetAsync(offset);
            }
            catch (OperationCanceledException) when (stoppingToken.IsCancellationRequested) { break; }
            catch (Exception ex)
            {
                _logger.LogWarning("Telegram polling failed: {Message}", ex.Message);
                try { await Task.Delay(TimeSpan.FromSeconds(5), stoppingToken); }
                catch (OperationCanceledException) { break; }
            }
        }
    }

    private async Task HandleUpdateAsync(TelegramClient bot, TgUpdate update, CancellationToken ct)
    {
        if (update.ChannelPost != null)
        {
            await HandleChannelPostAsync(update, ct);
            return;
        }
        if (update.Message?.From is { } sender && update.Message.Chat is { } chat && !string.IsNullOrWhiteSpace(update.Message.Text))
        {
            await HandlePrivateMessageAsync(bot, chat.Id.ToString(), new TgUser { Id = sender.Id, Username = sender.Username, FirstName = sender.FirstName ?? "" }, update.Message.Text.Trim(), ct);
            return;
        }
        if (update.CallbackQuery != null) await HandleCallbackAsync(bot, update.CallbackQuery, ct);
    }

    private async Task HandlePrivateMessageAsync(TelegramClient bot, string chatId, TgUser sender, string text, CancellationToken ct)
    {

        if (text.StartsWith("/start", StringComparison.OrdinalIgnoreCase))
        {
            var payload = text["/start".Length..].Trim();
            if (!string.IsNullOrWhiteSpace(payload))
            {
                await HandleLoginDeepLinkAsync(bot, chatId, sender, payload, ct);
                return;
            }
            var account = await GetAuthorizedUserAsync(sender.Id, ct);
            if (account is { Role: UserRole.Owner, IsBlocked: false })
            {
                await bot.SendMessageAsync(chatId, "Откройте Editor Helper и нажмите «Войти через Telegram» — я пришлю подтверждение сюда. Пароль Telegram не требуется. Используйте inline-меню ниже для управления.", await BuildMainKeyboardAsync(account, ct), ct);
                return;
            }
            // Не Owner, но есть аккаунт: меню строится по правам его кастомных
            // ролей (например, manage_users открывает список пользователей)
            var self = await GetSelfUserAsync(sender.Id, ct);
            if (self != null)
            {
                await bot.SendMessageAsync(chatId, "Откройте Editor Helper и нажмите «Войти через Telegram» — я пришлю подтверждение сюда. Пароль Telegram не требуется.", await BuildMainKeyboardAsync(self, ct), ct);
                return;
            }
            await bot.SendMessageAsync(chatId, "Откройте Editor Helper и нажмите «Войти через Telegram» — я пришлю подтверждение сюда. Пароль Telegram не требуется.", ct: ct);
            return;
        }

        // Команда устройств доступна любому владельцу аккаунта, не только Owner
        if (text.StartsWith("/devices", StringComparison.OrdinalIgnoreCase))
        {
            await ShowMyDevicesAsync(bot, chatId, sender.Id, ct);
            return;
        }

        // Команды ниже требуют аккаунт: не-Owner получает свой аккаунт (как
        // раньше — только для устройств), Owner — полный доступ. Права внутри
        // команд проверяются на сервере; сам этот гейт — только аутентификация
        var user = await GetAuthorizedUserAsync(sender.Id, ct)
                   ?? await GetSelfUserAsync(sender.Id, ct);
        if (user == null) { await bot.SendMessageAsync(chatId, "Команда не распознана. Для входа откройте Editor Helper и нажмите «Войти через Telegram».", ct: ct); return; }

        // /find и чужие /userinfo: только с правом manage_users (Owner имеет
        // его всегда — серверная проверка). Свой профиль — любому аккаунту
        if (text.StartsWith("/find ", StringComparison.OrdinalIgnoreCase))
        {
            if (await _identity.HasPermissionAsync(user.Id, "manage_users", ct))
                await ShowUserAsync(bot, chatId, user, text[6..].Trim(), ct);
            else
                await bot.SendMessageAsync(chatId, "Поиск пользователей требует права manage_users.", ct: ct);
        }
        else if (text.StartsWith("/userinfo", StringComparison.OrdinalIgnoreCase))
        {
            var args = text["/userinfo".Length..].Trim();
            var targetIsSelf = string.IsNullOrWhiteSpace(args) || args.TrimStart('#').Equals(user.TelegramId?.ToString());
            if (targetIsSelf || await _identity.HasPermissionAsync(user.Id, "manage_users", ct))
                await HandleUserInfoCommandAsync(bot, chatId, user, args, ct);
            else
                await bot.SendMessageAsync(chatId, "Просмотр чужих профилей требует права manage_users.", ct: ct);
        }
        else if (text.StartsWith("/role", StringComparison.OrdinalIgnoreCase))
            await HandleRoleCommandAsync(bot, chatId, user, text["/role".Length..].Trim(), ct);
        else if (text.StartsWith("/beta ", StringComparison.OrdinalIgnoreCase))
            await HandleBetaCommandAsync(bot, chatId, user, text["/beta".Length..].Trim(), ct);
    }

    /// <summary>
    /// /beta &lt;Telegram ID&gt; &lt;on|off&gt; — выдача и отзыв доступа к бета-каналу
    /// обновлений. Доступно только Owner; право проверяется на сервере при
    /// каждом вызове ChangeBetaAccessAsync, а не только при разборе команды.
    /// </summary>
    private async Task HandleBetaCommandAsync(TelegramClient bot, string chatId, AuthUser actor, string args, CancellationToken ct)
    {
        if (actor.Role != UserRole.Owner)
        {
            await bot.SendMessageAsync(chatId, "Управление бета-каналом доступно только Owner.", ct: ct);
            return;
        }

        var parts = args.Split(' ', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length != 2 || !long.TryParse(parts[0], out var telegramId) ||
            !new[] { "on", "off" }.Contains(parts[1].ToLowerInvariant()))
        {
            await bot.SendMessageAsync(chatId, "Формат: /beta <Telegram ID> <on|off> — выдать или отозвать доступ к бета-каналу.", ct: ct);
            return;
        }

        var target = await _identity.FindUserAsync(telegramId.ToString(), ct);
        if (target == null)
        {
            await bot.SendMessageAsync(chatId, $"Пользователь с Telegram ID {telegramId} не найден. Он должен хотя бы раз войти через Editor Helper.", ct: ct);
            return;
        }

        var allowed = parts[1].Equals("on", StringComparison.OrdinalIgnoreCase);
        var result = await _identity.ChangeBetaAccessAsync(actor.Id, target.Id, allowed, ct);
        await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message +
            (result.Success ? $"\n{target.DisplayName}: бета-канал {(allowed ? "включён" : "выключен")}" : ""), ct: ct);
        if (result.Success) await ShowUserAsync(bot, chatId, actor, telegramId.ToString(), ct);
    }

    /// <summary>
    /// Управление ролями RBAC. Системные роли (User/Owner; VIP упразднён) назначаются
    /// по-старому через кнопки карточки пользователя; эта команда управляет
    /// кастомными ролями: create/delete/add/remove/list/user/permissions.
    /// Право проверяется на сервере в каждом методе IdentityStore, а не
    /// только здесь. Все действия пишутся в журнал аудита.
    /// </summary>
    private async Task HandleRoleCommandAsync(TelegramClient bot, string chatId, AuthUser actor, string args, CancellationToken ct)
    {
        if (actor.Role != UserRole.Owner)
        {
            await bot.SendMessageAsync(chatId, "Управление ролями доступно только Owner.", ct: ct);
            return;
        }

        var parts = args.Split(' ', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length == 0)
        {
            await bot.SendMessageAsync(chatId, """
                Управление ролями:
                /role list — все роли
                /role user <Telegram ID> — роли пользователя
                /role create <имя> — создать роль
                /role delete <имя> — удалить роль
                /role add <Telegram ID> <роль> — выдать роль
                /role remove <Telegram ID> <роль> — снять роль
                /role permissions <роль> — права роли
                /role permissions <роль> add <право> — добавить право
                /role permissions <роль> remove <право> — убрать право
                """, ct: ct);
            return;
        }

        switch (parts[0].ToLowerInvariant())
        {
            case "list":
                await ListRolesAsync(bot, chatId, ct);
                return;

            case "create" when parts.Length == 2:
            {
                var result = await _identity.CreateCustomRoleAsync(actor.Id, parts[1], ct);
                await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message, ct: ct);
                return;
            }

            case "delete" when parts.Length == 2:
            {
                var result = await _identity.DeleteCustomRoleAsync(actor.Id, parts[1], ct);
                await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message, ct: ct);
                return;
            }

            case "user" when parts.Length == 2 && long.TryParse(parts[1], out var userIdKey):
                await ShowUserRolesAsync(bot, chatId, actor, parts[1], ct);
                return;

            case "add" when parts.Length == 3 && long.TryParse(parts[1], out var addTelegramId):
            {
                var target = await _identity.FindUserAsync(parts[1], ct);
                if (target == null)
                {
                    await bot.SendMessageAsync(chatId, $"Пользователь с Telegram ID {addTelegramId} не найден. Он должен хотя бы раз войти через Editor Helper.", ct: ct);
                    return;
                }
                var result = await _identity.AssignRoleAsync(actor.Id, target.Id, parts[2], ct);
                await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message, ct: ct);
                if (result.Success) await ShowUserRolesAsync(bot, chatId, actor, parts[1], ct);
                return;
            }

            case "remove" when parts.Length == 3 && long.TryParse(parts[1], out var removeTelegramId):
            {
                var target = await _identity.FindUserAsync(parts[1], ct);
                if (target == null)
                {
                    await bot.SendMessageAsync(chatId, $"Пользователь с Telegram ID {removeTelegramId} не найден.", ct: ct);
                    return;
                }
                var result = await _identity.UnassignRoleAsync(actor.Id, target.Id, parts[2], ct);
                await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message, ct: ct);
                if (result.Success) await ShowUserRolesAsync(bot, chatId, actor, parts[1], ct);
                return;
            }

            case "permissions" when parts.Length >= 2:
                await HandleRolePermissionsAsync(bot, chatId, actor, parts, ct);
                return;

            default:
                await bot.SendMessageAsync(chatId, "Неизвестная подкоманда или неверный формат. Отправьте /role — покажу справку.", ct: ct);
                return;
        }
    }

    /// <summary>/role permissions &lt;роль&gt; [add|remove &lt;право&gt;] — просмотр и изменение прав.</summary>
    private async Task HandleRolePermissionsAsync(TelegramClient bot, string chatId, AuthUser actor, string[] parts, CancellationToken ct)
    {
        var roleName = parts[1];

        if (parts.Length == 2)
        {
            var role = await _identity.FindCustomRoleAsync(roleName, ct);
            if (role == null)
            {
                await bot.SendMessageAsync(chatId, $"Роль {roleName} не найдена. Создайте её: /role create {roleName}", ct: ct);
                return;
            }
            var text = role.Permissions.Count == 0
                ? $"Роль {role.Name}: прав нет. Добавьте: /role permissions {role.Name} add <право>"
                : $"Роль {role.Name} — права:\n" + string.Join("\n", role.Permissions.Select(p => "• " + p));
            await bot.SendMessageAsync(chatId, text, ct: ct);
            return;
        }

        if (parts.Length != 4 || (parts[2].ToLowerInvariant() != "add" && parts[2].ToLowerInvariant() != "remove"))
        {
            await bot.SendMessageAsync(chatId, $"Формат: /role permissions {roleName} add <право> или /role permissions {roleName} remove <право>", ct: ct);
            return;
        }

        var grant = parts[2].Equals("add", StringComparison.OrdinalIgnoreCase);
        var result = await _identity.ChangeRolePermissionAsync(actor.Id, roleName, parts[3], grant, ct);
        await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message, ct: ct);
    }

    /// <summary>/role list — системные и кастомные роли.</summary>
    private async Task ListRolesAsync(TelegramClient bot, string chatId, CancellationToken ct)
    {
        var custom = await _identity.ListCustomRolesAsync(ct);
        var text = new StringBuilder("Системные роли:\n• User — обычный доступ\n• Бета 🧪 — User с бета-доступом (включается кнопкой бета)\n• Owner ⭐ — полный доступ (по конфигурации)");
        text.Append("\n\nПользовательские роли:");
        if (custom.Count == 0)
        {
            text.Append("\n(нет — создайте: /role create <имя>)");
        }
        else
        {
            foreach (var role in custom)
            {
                var perms = role.Permissions.Count == 0 ? "без прав" : role.Permissions.Count + " прав";
                text.Append($"\n• {role.Name} — {perms}");
            }
        }
        await bot.SendMessageAsync(chatId, text.ToString(), ct: ct);
    }

    /// <summary>/role user &lt;Telegram ID&gt; — системная роль + кастомные роли пользователя.</summary>
    private async Task ShowUserRolesAsync(TelegramClient bot, string chatId, AuthUser actor, string key, CancellationToken ct)
    {
        var target = await _identity.FindUserAsync(key, ct);
        if (target == null)
        {
            await bot.SendMessageAsync(chatId, "Пользователь не найден. Он должен хотя бы раз войти через Editor Helper.", ct: ct);
            return;
        }

        var roles = await _identity.GetUserRolesAsync(target.Id, ct);
        var text = $"{target.DisplayName} (ID: {target.Id}, Telegram: {target.TelegramId?.ToString() ?? "не привязан"})\nСистемная роль: {RoleLabel(target)}";
        text += "\nПользовательские роли:";
        text += roles.Count == 0 ? "\n(нет)" : "\n" + string.Join("\n", roles.Select(r => "• " + r.Name));
        await bot.SendMessageAsync(chatId, text, ct: ct);
    }

    /// <summary>/userinfo &lt;Telegram ID&gt; — информация о пользователе и роли.</summary>
    private async Task HandleUserInfoCommandAsync(TelegramClient bot, string chatId, AuthUser actor, string args, CancellationToken ct)
    {
        if (string.IsNullOrWhiteSpace(args))
        {
            await ShowUserAsync(bot, chatId, actor, actor.Id.ToString(), ct);
            return;
        }
        if (!long.TryParse(args, out var telegramId) && !long.TryParse(args.TrimStart('#'), out telegramId))
        {
            await bot.SendMessageAsync(chatId, "Формат: /userinfo <Telegram ID> или /userinfo без аргумента — ваш профиль.", ct: ct);
            return;
        }
        await ShowUserAsync(bot, chatId, actor, telegramId.ToString(), ct);
    }

    /// <summary>
    /// Ссылка входа из приложения: /start &lt;requestId&gt;. Бот спрашивает «Войти? Да / Нет».
    /// Решение принимает сервер по привязке устройства (и при Start, и при нажатии «Да»):
    /// чужое устройство отклоняется без кнопки «Да», а первая привязка к привилегированному
    /// аккаунту просит выбрать число из окна приложения. Бот только показывает результат.
    /// </summary>
    private async Task HandleLoginDeepLinkAsync(TelegramClient bot, string chatId, TgUser sender, string requestId, CancellationToken ct)
    {
        if (Guid.TryParseExact(requestId.Replace("-", ""), "N", out _))
            requestId = requestId.Replace("-", "");

        // Подписка на канал проверяется до любого шага входа, и только здесь, в боте:
        // приложение об этом ничего не знает и не показывает
        if (!await EnsureSubscribedAsync(bot, chatId, sender.Id, requestId, null, ct)) return;
        await ContinueLoginAsync(bot, chatId, sender, requestId, ct);
    }

    private async Task ContinueLoginAsync(TelegramClient bot, string chatId, TgUser sender, string requestId, CancellationToken ct)
    {
        var result = await _identity.BeginTelegramConfirmationAsync(requestId, sender.Id, sender.Username, sender.FirstName, chatId, ct);
        var device = DescribeDevice(result);

        switch (result.Outcome)
        {
            case StartOutcome.AskConfirm:
                await bot.SendMessageAsync(chatId,
                    $"Войти в Editor Helper?\n{device}\n\nЕсли вы ничего не запускали, нажмите «Нет».",
                    new { inline_keyboard = new object[][] { new[] { Button("✅ Да, войти", $"login:yes:{requestId}"), Button("🚫 Нет", $"login:deny:{requestId}") } } }, ct);
                break;

            case StartOutcome.Confirmed:
                await bot.SendMessageAsync(chatId, ConfirmedText, NotMeKeyboard(requestId), ct);
                break;

            case StartOutcome.NeedsNumber:
                await SendNumberChoiceAsync(bot, chatId, requestId, result, device, ct);
                break;

            case StartOutcome.DeviceMismatch:
                await bot.SendMessageAsync(chatId,
                    "⛔ Вход не выполнен.\n" + device + "\n\nВаш аккаунт привязан к другому устройству" +
                    (string.IsNullOrWhiteSpace(result.BoundDeviceLabel) ? "" : $" («{result.BoundDeviceLabel}»)") + ".\n\n" +
                    "Если вы перешли на новый компьютер, отвяжите прежнее устройство и войдите снова. " +
                    "Если вход начали не вы, ничего не делайте.",
                    new { inline_keyboard = new object[][] { new[] { Button("📱 Мои устройства", "mydev") } } }, ct);
                break;

            case StartOutcome.Blocked:
                await bot.SendMessageAsync(chatId, "⛔ Этот аккаунт заблокирован. Вход невозможен.", ct: ct);
                break;

            case StartOutcome.Taken:
                await bot.SendMessageAsync(chatId, "Этот запрос входа уже используется другим пользователем. Нажмите «Войти» в Editor Helper ещё раз.", ct: ct);
                break;

            default:
                await bot.SendMessageAsync(chatId, "Запрос на вход не найден, истёк или уже использован. Нажмите «Войти» в Editor Helper ещё раз.", ct: ct);
                break;
        }
    }

    // ------------------------------------------------------------- подписка на канал

    private enum Subscription { NotRequired, Subscribed, NotSubscribed, Unavailable }

    /// <summary>
    /// Проверка через getChatMember на стороне сервера. Любая ошибка Telegram (сеть, права бота,
    /// лимиты) считается «не подтверждено»: пользователя нельзя считать подписанным без ответа.
    /// </summary>
    private async Task<Subscription> CheckSubscriptionAsync(TelegramClient bot, long userId, CancellationToken ct)
    {
        if (string.IsNullOrWhiteSpace(_config.TelegramChannel)) return Subscription.NotRequired;
        try
        {
            var member = await bot.GetChatMemberStrictAsync(_config.TelegramChannel, userId, ct);
            return member.HasActiveMembership ? Subscription.Subscribed : Subscription.NotSubscribed;
        }
        catch (OperationCanceledException) { throw; }
        catch (Exception ex)
        {
            _logger.LogWarning("Не удалось проверить подписку пользователя на канал: {Error}", ex.Message);
            return Subscription.Unavailable;
        }
    }

    private string? ChannelLink()
    {
        var url = _config.TelegramChannelUrl;
        if (!string.IsNullOrWhiteSpace(url) && Uri.TryCreate(url, UriKind.Absolute, out var u) &&
            (u.Scheme == Uri.UriSchemeHttps || u.Scheme == Uri.UriSchemeHttp))
            return url;

        var channel = _config.TelegramChannel;
        return !string.IsNullOrWhiteSpace(channel) && channel.StartsWith('@') && channel.Length > 1
            ? "https://t.me/" + channel[1..]
            : null;
    }

    /// <summary>
    /// true: можно продолжать вход. Иначе пользователю уже отправлено сообщение со ссылкой на канал
    /// и кнопкой «Проверить подписку» (или с просьбой повторить, если Telegram не ответил).
    /// </summary>
    private async Task<bool> EnsureSubscribedAsync(
        TelegramClient bot, string chatId, long userId, string requestId, string? callbackId, CancellationToken ct)
    {
        var status = await CheckSubscriptionAsync(bot, userId, ct);
        if (status is Subscription.NotRequired or Subscription.Subscribed)
        {
            if (callbackId != null && status == Subscription.Subscribed)
                await bot.AnswerCallbackQueryAsync(callbackId, "Подписка подтверждена.", ct);
            return true;
        }

        var rows = new List<object[]>();
        var link = ChannelLink();
        if (status == Subscription.NotSubscribed && link != null)
            rows.Add(new object[] { new { text = "📢 Подписаться", url = link } });
        rows.Add(new[] { Button("✅ Проверить подписку", $"login:sub:{requestId}") });

        if (callbackId != null)
            await bot.AnswerCallbackQueryAsync(callbackId,
                status == Subscription.NotSubscribed ? "Подписка не найдена." : "Не удалось проверить подписку.", ct);

        await bot.SendMessageAsync(chatId,
            status == Subscription.NotSubscribed
                ? "Чтобы войти в Editor Helper, подпишитесь на наш канал. После подписки нажмите «Проверить подписку»."
                : "Не удалось проверить подписку на канал: Telegram сейчас не ответил. Нажмите «Проверить подписку» ещё раз чуть позже.",
            new { inline_keyboard = rows }, ct);
        return false;
    }

    private const string ConfirmedText = "✅ Вход подтверждён. Вернитесь в Editor Helper: он откроется сам, устройство привяжется автоматически.";

    // Только название компьютера: адреса и сетевые подробности человеку не нужны (они в журнале аудита)
    private static string DescribeDevice(TelegramStartResult result) =>
        $"Устройство: «{(string.IsNullOrWhiteSpace(result.DeviceLabel) ? "не указано" : result.DeviceLabel)}»";

    private static object NotMeKeyboard(string requestId) =>
        new { inline_keyboard = new object[][] { new[] { Button("🚫 Это не я", $"login:notme:{requestId}") } } };

    // Первый вход на устройстве: правильное число прячется среди остальных. Видно его только
    // в окне приложения, поэтому подсунутая ссылка чужого входа без этого числа бесполезна
    private static async Task SendNumberChoiceAsync(
        TelegramClient bot, string chatId, string requestId, TelegramStartResult result, string device, CancellationToken ct)
    {
        var correct = result.Number!.Value;
        var choices = new HashSet<int> { correct };
        while (choices.Count < 6) choices.Add(Random.Shared.Next(10, 100));
        var shuffled = choices.OrderBy(_ => Random.Shared.Next()).ToArray();

        var rows = new List<object[]>
        {
            shuffled.Take(3).Select(n => Button(n.ToString(), $"login:num:{requestId}:{n}")).ToArray(),
            shuffled.Skip(3).Select(n => Button(n.ToString(), $"login:num:{requestId}:{n}")).ToArray(),
            new[] { Button("🚫 Это не я", $"login:deny:{requestId}") }
        };

        await bot.SendMessageAsync(chatId,
            "Первый вход в этот аккаунт на новом устройстве.\n" + device + "\n\n" +
            "Для защиты нажмите число, которое сейчас показано в окне приложения.\n\n" +
            "Если вы ничего не запускали, нажмите «Это не я» и никому не показывайте числа.",
            new { inline_keyboard = rows }, ct);
    }

    private async Task HandleLoginCallbackAsync(TelegramClient bot, TgCallbackQuery callback, string[] parts, CancellationToken ct)
    {
        var chatId = callback.Message!.Chat!.Id.ToString();
        var sender = callback.From!;

        if (parts.Length < 3 || !Guid.TryParseExact(parts[2].Replace("-", ""), "N", out _))
        {
            await bot.AnswerCallbackQueryAsync(callback.Id, "Кнопка недействительна.", ct);
            return;
        }
        var requestId = parts[2];

        switch (parts[1])
        {
            case "sub":
            {
                // «Проверить подписку»: повторная проверка на сервере, затем обычный вход
                if (await EnsureSubscribedAsync(bot, chatId, sender.Id, requestId, callback.Id, ct))
                    await ContinueLoginAsync(bot, chatId, sender, requestId, ct);
                break;
            }

            case "yes":
            {
                // Подписку могли снять между Start и «Да»
                if (!await EnsureSubscribedAsync(bot, chatId, sender.Id, requestId, callback.Id, ct)) break;
                var result = await _identity.ConfirmTelegramLoginAsync(requestId, sender.Id, ct);
                switch (result.Outcome)
                {
                    case StartOutcome.Confirmed:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Вход подтверждён.", ct);
                        await bot.SendMessageAsync(chatId, ConfirmedText, NotMeKeyboard(requestId), ct);
                        break;
                    case StartOutcome.NeedsNumber:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Нужно выбрать число.", ct);
                        await SendNumberChoiceAsync(bot, chatId, requestId, result, DescribeDevice(result), ct);
                        break;
                    case StartOutcome.DeviceMismatch:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Вход отклонён.", ct);
                        await bot.SendMessageAsync(chatId,
                            "⛔ Вход не выполнен: аккаунт привязан к другому устройству. Если вы перешли на новый компьютер, отвяжите прежнее и войдите снова.",
                            new { inline_keyboard = new object[][] { new[] { Button("📱 Мои устройства", "mydev") } } }, ct);
                        break;
                    case StartOutcome.Blocked:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Аккаунт заблокирован.", ct);
                        await bot.SendMessageAsync(chatId, "⛔ Этот аккаунт заблокирован. Вход невозможен.", ct: ct);
                        break;
                    default:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Запрос устарел. Нажмите «Войти» в Editor Helper ещё раз.", ct);
                        break;
                }
                break;
            }

            case "num" when parts.Length == 4 && int.TryParse(parts[3], out var chosen):
            {
                if (!await EnsureSubscribedAsync(bot, chatId, sender.Id, requestId, callback.Id, ct)) break;
                var result = await _identity.ConfirmTelegramNumberAsync(requestId, sender.Id, chosen, ct);
                switch (result)
                {
                    case LoginCodeResult.Confirmed:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Вход подтверждён.", ct);
                        await bot.SendMessageAsync(chatId, "✅ Вход подтверждён. Вернитесь в Editor Helper: он откроется сам.", NotMeKeyboard(requestId), ct);
                        break;
                    case LoginCodeResult.WrongCode:
                    case LoginCodeResult.Locked:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Неверное число.", ct);
                        await bot.SendMessageAsync(chatId,
                            "⛔ Выбрано неверное число, вход отменён. Если вы ничего не запускали, никому не показывайте числа. " +
                            "Чтобы войти, нажмите «Войти» в Editor Helper ещё раз.", ct: ct);
                        break;
                    default:
                        await bot.AnswerCallbackQueryAsync(callback.Id, "Запрос устарел.", ct);
                        break;
                }
                break;
            }

            case "deny":
            {
                var declined = await _identity.DeclineTelegramChallengeAsync(requestId, sender.Id, "user_declined", ct);
                await bot.AnswerCallbackQueryAsync(callback.Id, declined ? "Вход отменён." : "Кнопка устарела.", ct);
                if (declined) await bot.SendMessageAsync(chatId, "Вход отменён. Если вы хотите войти, нажмите «Войти» в Editor Helper.", ct: ct);
                break;
            }

            case "notme":
            {
                // «Это не я»: отменяем вход, закрываем сессии и отвязываем устройство этого входа
                var (declined, revoked, unbound) = await _identity.RevokeLoginAsync(requestId, sender.Id, ct);
                await bot.AnswerCallbackQueryAsync(callback.Id, "Готово.", ct);
                await bot.SendMessageAsync(chatId,
                    "🚫 Вход отменён" + (revoked > 0 ? $", закрыто сессий: {revoked}" : "") + (unbound ? ", устройство отвязано" : "") + ".\n" +
                    (declined || revoked > 0 ? "" : "Запрос уже не действует.\n") +
                    "Если считаете, что кто-то пытается войти в ваш аккаунт, откройте «Мои устройства» и проверьте привязку.", ct: ct);
                break;
            }

            default:
                // В том числе кнопка «Да, войти» из прежних сообщений: так вход больше не подтверждается
                await bot.AnswerCallbackQueryAsync(callback.Id, "Эта кнопка устарела. Нажмите «Войти» в Editor Helper ещё раз.", ct);
                break;
        }
    }

    private async Task HandleCallbackAsync(TelegramClient bot, TgCallbackQuery callback, CancellationToken ct)
    {
        if (callback.From == null || callback.Message?.Chat == null || string.IsNullOrWhiteSpace(callback.Data)) return;
        var chatId = callback.Message.Chat.Id.ToString();
        var parts = callback.Data.Split(':');

        // Колбэки входа доступны до авторизации: пользователь жмёт кнопку,
        // ещё не имея сессии, поэтому фильтр роли для них не применяется
        if (parts[0] == "login")
        {
            await HandleLoginCallbackAsync(bot, callback, parts, ct);
            return;
        }

        // Кнопка из оповещения о входе: владелец одним нажатием закрывает все свои сессии
        if (parts[0] == "ownerpanic")
        {
            await HandleOwnerPanicAsync(bot, callback, chatId, ct);
            return;
        }

        // Свои устройства — операция владельца аккаунта, доступна любой роли.
        // Актор определяется по Telegram ID из проверенного сервером апдейта,
        // поэтому отвязать чужое устройство подменой ID нельзя.
        if (parts[0] is "mydev" or "mydevask" or "mydevunbind" or "mydevcancel")
        {
            await HandleMyDeviceCallbackAsync(bot, callback, parts, ct);
            return;
        }

        // Кнопка «назад» у пользователя без админ-меню: просто гасим колбэк
        if (parts[0] == "noop")
        {
            await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct);
            return;
        }

        // Гейт колбэков — аутентификация: не-Owner с аккаунтом тоже доходит
        // до разрешённых ему кнопок. Опасные операции ниже дополнительно
        // требуют Owner и перепроверяются на сервере при выполнении
        var actor = await GetAuthorizedUserAsync(callback.From.Id, ct)
                    ?? await GetSelfUserAsync(callback.From.Id, ct);
        if (actor == null) { await bot.AnswerCallbackQueryAsync(callback.Id, "Доступ запрещён.", ct); return; }
        switch (parts[0])
        {
            case "menu": await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await ShowMainMenuAsync(bot, chatId, callback.From.Id, ct); break;
            case "me": await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await ShowSelfInfoAsync(bot, chatId, actor, ct); break;
            // Список/поиск/карточка/журнал: право проверяется на сервере для
            // каждого — Owner имеет его всегда
            case "users" when await _identity.HasPermissionAsync(actor.Id, "manage_users", ct):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await ShowUsersAsync(bot, chatId, ct); break;
            case "find" when await _identity.HasPermissionAsync(actor.Id, "manage_users", ct):
                await bot.AnswerCallbackQueryAsync(callback.Id, "Отправьте /find <ID> или /find <Telegram ID>.", ct); break;
            case "user" when parts.Length == 2 && long.TryParse(parts[1], out var targetId) && await _identity.HasPermissionAsync(actor.Id, "manage_users", ct):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await ShowUserAsync(bot, chatId, actor, targetId.ToString(), ct); break;
            case "audit" when await _identity.HasPermissionAsync(actor.Id, "view_audit", ct):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await ShowAuditAsync(bot, chatId, ct); break;
            case "refresh": await bot.AnswerCallbackQueryAsync(callback.Id, "Данные обновлены.", ct); await ShowMainMenuAsync(bot, chatId, callback.From.Id, ct); break;
            // Управление привилегиями — только Owner; кнопки для остальных
            // даже не создаются (см. ShowUserAsync), а исполнение всё равно
            // проверяет роль на сервере (ExecutePendingAsync)
            case "role" when actor.Role == UserRole.Owner && parts.Length == 3 && long.TryParse(parts[1], out var roleId) && Enum.TryParse<UserRole>(parts[2], true, out var role):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await AskConfirmationAsync(bot, chatId, actor, callback.From.Id, "role", roleId, role.ToString(), ct); break;
            case "beta" when actor.Role == UserRole.Owner && parts.Length == 3 && long.TryParse(parts[1], out var betaId) && bool.TryParse(parts[2], out var betaAllowed):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await AskConfirmationAsync(bot, chatId, actor, callback.From.Id, "beta", betaId, betaAllowed.ToString(), ct); break;
            case "block" when actor.Role == UserRole.Owner && parts.Length == 3 && long.TryParse(parts[1], out var blockId) && bool.TryParse(parts[2], out var blocked):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await AskConfirmationAsync(bot, chatId, actor, callback.From.Id, "block", blockId, blocked.ToString(), ct); break;
            case "revoke" when actor.Role == UserRole.Owner && parts.Length == 2 && long.TryParse(parts[1], out var revokeId):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await AskConfirmationAsync(bot, chatId, actor, callback.From.Id, "revoke", revokeId, "", ct); break;
            case "device" when actor.Role == UserRole.Owner && parts.Length == 2 && long.TryParse(parts[1], out var deviceUserId):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct); await AskConfirmationAsync(bot, chatId, actor, callback.From.Id, "unbind", deviceUserId, "", ct); break;
            case "confirm" when parts.Length == 2 && _pending.TryConsume(parts[1], callback.From.Id, out var pending):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct);
                if (pending == null || pending.ExpiresAt < DateTime.UtcNow) { await bot.SendMessageAsync(chatId, "Подтверждение истекло.", ct: ct); return; }
                var fresh = await GetAuthorizedUserAsync(callback.From.Id, ct) ?? await GetSelfUserAsync(callback.From.Id, ct);
                if (fresh == null || fresh.Id != pending.ActorUserId) { await bot.SendMessageAsync(chatId, "Права изменились, операция отменена.", ct: ct); return; }
                await ExecutePendingAsync(bot, chatId, fresh, pending, ct); break;
            case "cancel" when parts.Length == 2 && _pending.TryCancel(parts[1], callback.From.Id):
                await bot.AnswerCallbackQueryAsync(callback.Id, "Отменено.", ct); await bot.SendMessageAsync(chatId, "Операция отменена.", ct: ct); break;
            default: await bot.AnswerCallbackQueryAsync(callback.Id, "Кнопка устарела или не принадлежит вам.", ct); break;
        }
    }

    private async Task HandleOwnerPanicAsync(TelegramClient bot, TgCallbackQuery callback, string chatId, CancellationToken ct)
    {
        // Только настоящий владелец из конфигурации сервера, а не просто тот, у кого есть это сообщение
        if (_config.OwnerTelegramId != callback.From!.Id)
        {
            await bot.AnswerCallbackQueryAsync(callback.Id, "Доступ запрещён.", ct);
            return;
        }

        var owner = await _identity.FindUserAsync(callback.From.Id.ToString(), ct);
        if (owner is not { Role: UserRole.Owner })
        {
            await bot.AnswerCallbackQueryAsync(callback.Id, "Аккаунт владельца не найден.", ct);
            return;
        }

        var result = await _identity.RevokeAllSessionsAsync(owner.Id, owner.Id, ct);
        await bot.AnswerCallbackQueryAsync(callback.Id, result.Success ? "Сессии закрыты." : "Не удалось закрыть сессии.", ct);
        await bot.SendMessageAsync(chatId,
            (result.Success ? "✅ " : "⛔ ") + result.Message +
            (result.Success ? "\nЕсли подозреваете чужой вход, отвяжите устройство в разделе «Мои устройства» и смените токен бота в BotFather." : ""),
            ct: ct);
    }

    private async Task ShowMainMenuAsync(TelegramClient bot, string chatId, long telegramId, CancellationToken ct)
    {
        var user = await GetAuthorizedUserAsync(telegramId, ct)
                   ?? await GetSelfUserAsync(telegramId, ct);
        if (user == null) { await bot.SendMessageAsync(chatId, "Доступ запрещён. Для входа используйте код в Editor Helper.", ct: ct); return; }
        await bot.SendMessageAsync(chatId, $"Editor Helper\nРоль: {RoleLabel(user)}", await BuildMainKeyboardAsync(user, ct), ct);
    }

    /// <summary>
    /// Меню строится по правам: пункты «Пользователи»/«Поиск» требуют права
    /// manage_users, «Журнал» — view_audit (Owner имеет оба всегда; сервер
    /// перепроверяет право при каждом нажатии кнопки).
    /// </summary>
    private async Task<object> BuildMainKeyboardAsync(AuthUser user, CancellationToken ct)
    {
        var rows = new List<object[]>
        {
            new[] { Button("👤 Мой аккаунт", "me") },
            new[] { Button("📱 Мои устройства", "mydev") }
        };
        if (await _identity.HasPermissionAsync(user.Id, "manage_users", ct))
        {
            rows.Add(new[] { Button("👥 Пользователи", "users") });
            rows.Add(new[] { Button("🔎 Найти пользователя", "find") });
        }
        if (await _identity.HasPermissionAsync(user.Id, "view_audit", ct))
            rows.Add(new[] { Button("📋 Журнал действий", "audit") });
        rows.Add(new[] { Button("🔄 Обновить данные", "refresh") });
        return new { inline_keyboard = rows };
    }

    // ---------------------------------------------------------------- Мои устройства (любая роль)

    /// <summary>Владелец аккаунта по своему Telegram ID — для операций над своими данными.</summary>
    private async Task<AuthUser?> GetSelfUserAsync(long telegramId, CancellationToken ct)
    {
        var user = await _identity.FindUserAsync(telegramId.ToString(), ct);
        return user is { IsBlocked: false } ? user : null;
    }

    /// <summary>
    /// Колбэки раздела «мои устройства». Идут до Owner-гейта, потому что
    /// управление своей привязкой доступно любой роли. Владелец аккаунта
    /// определяется по Telegram ID из проверенного сервером апдейта
    /// (callback.From.Id) — подмена невозможна, а операция всегда адресует
    /// только собственный аккаунт.
    /// </summary>
    private async Task HandleMyDeviceCallbackAsync(TelegramClient bot, TgCallbackQuery callback, string[] parts, CancellationToken ct)
    {
        var chatId = callback.Message!.Chat!.Id.ToString();
        var telegramId = callback.From!.Id;

        // mydev — показать список; mydevask — запросить подтверждение отвязки;
        // mydevunbind:<ticket> / mydevcancel:<ticket> — подтвердить или отменить
        switch (parts[0])
        {
            case "mydev":
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct);
                await ShowMyDevicesAsync(bot, chatId, telegramId, ct);
                break;

            case "mydevask":
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct);
                var self = await GetSelfUserAsync(telegramId, ct);
                if (self == null) { await bot.SendMessageAsync(chatId, "Аккаунт не найден.", ct: ct); return; }
                var ticket = Guid.NewGuid().ToString("N");
                _pending.Add(ticket, new PendingAdminAction(self.Id, telegramId, self.Id, "unbind_self", "", DateTime.UtcNow.AddMinutes(2)));
                await bot.SendMessageAsync(chatId, "Отвязать устройство? Все активные сессии аккаунта будут закрыты. Подтверждение действует 2 минуты.",
                    new { inline_keyboard = new[] { new[] { Button("🔓 Да, отвязать", $"mydevunbind:{ticket}"), Button("Отмена", $"mydevcancel:{ticket}") } } }, ct);
                break;

            case "mydevunbind" when parts.Length == 2 && _pending.TryConsume(parts[1], telegramId, out var pending):
                await bot.AnswerCallbackQueryAsync(callback.Id, ct: ct);
                if (pending == null || pending.ExpiresAt < DateTime.UtcNow) { await bot.SendMessageAsync(chatId, "Подтверждение истекло.", ct: ct); return; }
                // Повторная серверная проверка: аккаунт существует, не заблокирован,
                // и Telegram ID тикета совпадает с отправителем колбэка
                if (pending.ActorTelegramId != telegramId) { await bot.SendMessageAsync(chatId, "Операция отклонена.", ct: ct); return; }
                var result = await _identity.UnbindDeviceAsync(telegramId, ct);
                await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message, ct: ct);
                await ShowMyDevicesAsync(bot, chatId, telegramId, ct);
                break;

            case "mydevcancel" when parts.Length == 2 && _pending.TryCancel(parts[1], telegramId):
                await bot.AnswerCallbackQueryAsync(callback.Id, "Отменено.", ct);
                await bot.SendMessageAsync(chatId, "Отвязка отменена.", ct: ct);
                break;

            default:
                await bot.AnswerCallbackQueryAsync(callback.Id, "Кнопка устарела или не принадлежит вам.", ct);
                break;
        }
    }

    /// <summary>Показывает текущую привязку аккаунта и кнопку отвязки.</summary>
    private async Task ShowMyDevicesAsync(TelegramClient bot, string chatId, long telegramId, CancellationToken ct)
    {
        var self = await GetSelfUserAsync(telegramId, ct);
        if (self == null) { await bot.SendMessageAsync(chatId, "Аккаунт не найден. Сначала войдите через Editor Helper.", ct: ct); return; }

        var binding = await _identity.GetDeviceAsync(self.Id, ct);
        if (binding == null)
        {
            await bot.SendMessageAsync(chatId, "К вашему аккаунту не привязано ни одно устройство.\nВойдите через Editor Helper — устройство привяжется автоматически при первом входе.",
                new { inline_keyboard = new[] { new[] { Button("← Меню", self.Role == UserRole.Owner ? "menu" : "noop") } } }, ct);
            return;
        }

        var label = string.IsNullOrWhiteSpace(binding.DeviceLabel) ? "Устройство" : binding.DeviceLabel!;
        var text = $"📱 Привязанное устройство\n\n{label}\nПривязано: {binding.BoundAt:yyyy-MM-dd HH:mm} UTC\nПоследний вход: {binding.LastSeenAt:yyyy-MM-dd HH:mm} UTC\n\nК аккаунту привязано одно устройство. Чтобы войти с другого — отвязайте текущее.";
        await bot.SendMessageAsync(chatId, text,
            new { inline_keyboard = new object[][] { new object[] { Button("🔓 Отвязать устройство", "mydevask") }, new object[] { Button("← Меню", self.Role == UserRole.Owner ? "menu" : "noop") } } }, ct);
    }

    private async Task ShowUsersAsync(TelegramClient bot, string chatId, CancellationToken ct)
    {
        var users = await _identity.ListUsersAsync(ct: ct);
        var rows = users.Take(20).Select(u => (object)new[] { Button($"{u.DisplayName} · {RoleLabel(u)}{(u.IsBlocked ? " · заблокирован" : "")}", $"user:{u.Id}") }).ToList();
        rows.Add(new[] { Button("← Назад", "menu") });
        await bot.SendMessageAsync(chatId, $"Пользователи: {Math.Min(users.Count, 20)} из {users.Count}. Поиск: /find <ID> или /find <Telegram ID>.", new { inline_keyboard = rows }, ct);
    }

    private async Task ShowUserAsync(TelegramClient bot, string chatId, AuthUser actor, string key, CancellationToken ct)
    {
        var target = await _identity.FindUserAsync(key, ct);
        if (target == null) { await bot.SendMessageAsync(chatId, "Пользователь не найден.", ct: ct); return; }
        var customRoles = await _identity.GetUserRolesAsync(target.Id, ct);
        var rolesText = customRoles.Count == 0 ? "" : "\nРоли: " + string.Join(", ", customRoles.Select(r => r.Name));
        var rows = new List<object[]>();
        // Управление системной ролью, бетой, блокировкой — только Owner:
        // это меняет привилегии, кастомное право manage_users его не даёт
        if (actor.Role == UserRole.Owner && actor.Id != target.Id && target.Role != UserRole.Owner)
        {
            rows.Add(new[] { Button(target.IsBetaTester ? "🧪 Отозвать бета-канал" : "🧪 Выдать бета-канал", $"beta:{target.Id}:{!target.IsBetaTester}") });
            rows.Add(new[] { Button(target.IsBlocked ? "Разблокировать" : "Блокировать", $"block:{target.Id}:{!target.IsBlocked}"), Button("Отозвать сессии", $"revoke:{target.Id}") });
            if (await _identity.GetDeviceAsync(target.Id, ct) != null)
                rows.Add(new[] { Button("🔓 Отвязать устройство", $"device:{target.Id}") });
        }
        rows.Add(new[] { Button("← Назад", actor.Role == UserRole.Owner ? "users" : "menu") });
        await bot.SendMessageAsync(chatId, $"ID: {target.Id}\nTelegram ID: {target.TelegramId?.ToString() ?? "не привязан"}\nИмя: {target.DisplayName}\nРоль: {RoleLabel(target)}{rolesText}\nБета-канал: {(target.IsBetaTester ? "доступ выдан 🧪" : "закрыт")}\nСтатус: {(target.IsBlocked ? "заблокирован" : "активен")}\nРегистрация UTC: {target.CreatedAt:yyyy-MM-dd HH:mm}", new { inline_keyboard = rows }, ct);
    }

    /// <summary>Профиль отправившего: системная роль и назначенные кастомные роли.</summary>
    private async Task ShowSelfInfoAsync(TelegramClient bot, string chatId, AuthUser actor, CancellationToken ct)
    {
        var roles = await _identity.GetUserRolesAsync(actor.Id, ct);
        var custom = roles.Count == 0 ? "" : "\nРоли: " + string.Join(", ", roles.Select(r => r.Name));
        await bot.SendMessageAsync(chatId, $"ID: {actor.Id}\nTelegram ID: {actor.TelegramId}\nРоль: {RoleLabel(actor)}{custom}\nСтатус: активен", ct: ct);
    }

    // Бета-тестер показывается как «Бета», а не просто User
    private static string RoleLabel(AuthUser user) =>
        user.Role == UserRole.Owner ? "Owner ⭐" : user.IsBetaTester ? "Бета 🧪" : "User";

    private async Task ShowAuditAsync(TelegramClient bot, string chatId, CancellationToken ct)
    {
        var events = await _identity.ListAuditAsync(ct);
        var text = events.Count == 0 ? "Журнал пуст." : string.Join("\n", events.Take(10).Select(e => $"{e.CreatedAt:MM-dd HH:mm} · {e.Action} · {e.Target}"));
        await bot.SendMessageAsync(chatId, "Последние действия:\n" + text, new { inline_keyboard = new[] { new[] { Button("← Назад", "menu") } } }, ct);
    }

    private async Task AskConfirmationAsync(TelegramClient bot, string chatId, AuthUser actor, long telegramId, string action, long targetId, string value, CancellationToken ct)
    {
        var ticket = Guid.NewGuid().ToString("N");
        _pending.Add(ticket, new PendingAdminAction(actor.Id, telegramId, targetId, action, value, DateTime.UtcNow.AddMinutes(2)));
        await bot.SendMessageAsync(chatId, "Подтвердите операцию (действует 2 минуты).", new { inline_keyboard = new[] { new[] { Button("✅ Подтвердить", $"confirm:{ticket}"), Button("Отмена", $"cancel:{ticket}") } } }, ct);
    }

    private async Task ExecutePendingAsync(TelegramClient bot, string chatId, AuthUser actor, PendingAdminAction action, CancellationToken ct)
    {
        (bool Success, string Message) result = action.Action switch
        {
            "role" when actor.Role == UserRole.Owner && Enum.TryParse<UserRole>(action.Value, out var role) => await _identity.ChangeRoleAsync(actor.Id, action.TargetId, role, ct),
            "beta" when actor.Role == UserRole.Owner && bool.TryParse(action.Value, out var betaAllowed) => await _identity.ChangeBetaAccessAsync(actor.Id, action.TargetId, betaAllowed, ct),
            "block" when actor.Role == UserRole.Owner && bool.TryParse(action.Value, out var blocked) => await _identity.SetBlockedAsync(actor.Id, action.TargetId, blocked, ct),
            "revoke" when actor.Role == UserRole.Owner => await _identity.RevokeAllSessionsAsync(actor.Id, action.TargetId, ct),
            "unbind" when actor.Role == UserRole.Owner => await _identity.UnbindDeviceByOwnerAsync(actor.Id, action.TargetId, ct),
            _ => (false, "Операция не разрешена.")
        };
        await bot.SendMessageAsync(chatId, (result.Success ? "✅ " : "⛔ ") + result.Message, ct: ct);
        if (result.Success) await ShowUserAsync(bot, chatId, actor, action.TargetId.ToString(), ct);
    }

    /// <summary>
    /// Админ-меню бота доступно только владельцу: Owner определяется
    /// постоянным Telegram ID из конфигурации сервера, а не username.
    /// </summary>
    private async Task<AuthUser?> GetAuthorizedUserAsync(long telegramId, CancellationToken ct)
    {
        if (_config.OwnerTelegramId == telegramId)
        {
            await _identity.EnsureConfiguredOwnerAsync(telegramId, ct);
            var owner = await _identity.FindUserAsync(telegramId.ToString(), ct);
            if (owner is { IsBlocked: false, Role: UserRole.Owner }) return owner;
        }
        return null;
    }

    private async Task VerifyChannelAccessAsync(TelegramClient bot, TgUser me, CancellationToken ct)
    {
        var chat = await bot.GetChatAsync(_config.TelegramChannel!, ct);
        var member = await bot.GetChatMemberAsync(_config.TelegramChannel!, me.Id, ct);
        if (member is not { IsAdmin: true })
            throw new TelegramException(
                $"Bot @{me.Username} needs administrator rights in channel {chat.Title ?? _config.TelegramChannel}. " +
                "Open the channel in Telegram → Manage Channel → Administrators → add the bot as admin. " +
                "This cannot be granted through the Bot API.");
        _logger.LogInformation("Single Telegram bot is configured for channel discovery: {Channel}", _config.TelegramChannel);
    }

    private async Task HandleChannelPostAsync(TgUpdate update, CancellationToken ct)
    {
        if (string.IsNullOrWhiteSpace(_config.TelegramChannel) || update.ChannelPost?.Document == null) return;
        var chat = update.ChannelPost.Chat;
        var chatId = chat?.Id.ToString() ?? "";
        var configured = _config.TelegramChannel.Trim();
        if (configured != chatId && (string.IsNullOrEmpty(chat?.Username) || !string.Equals(chat.Username, configured.TrimStart('@'), StringComparison.OrdinalIgnoreCase))) return;
        var document = update.ChannelPost.Document;
        var fileName = string.IsNullOrWhiteSpace(document.FileName) ? $"document-{document.FileUniqueId}" : document.FileName!;
        await _catalog.UpdateDiscoveredAsync<bool>(data =>
        {
            data.LastUpdateId = Math.Max(data.LastUpdateId, update.UpdateId);
            var existing = data.Documents.FirstOrDefault(d => d.FileUniqueId == document.FileUniqueId);
            var link = BuildMessageLink(chat?.Username, chatId, update.ChannelPost.MessageId);
            if (existing != null)
            {
                existing.MessageId = update.ChannelPost.MessageId;
                existing.ChatId = chatId;
                existing.MessageLink = link;
                existing.SeenAt = DateTime.UtcNow;
                return false;
            }
            data.Documents.Insert(0, new DiscoveredDocument { FileId = document.FileId, FileUniqueId = document.FileUniqueId, FileName = fileName, SizeBytes = document.FileSize ?? 0, MessageId = update.ChannelPost.MessageId, ChatId = chatId, MessageLink = link, SeenAt = DateTime.UtcNow });
            return true;
        });
        _logger.LogInformation("Discovered channel document: {FileName}", fileName);
    }

    private async Task<long> LoadOffsetAsync()
    {
        if (string.IsNullOrWhiteSpace(_config.TelegramChannel)) return 0;
        var data = await _catalog.LoadDiscoveredAsync();
        return data.LastUpdateId > 0 ? data.LastUpdateId + 1 : 0;
    }

    private Task SaveOffsetAsync(long offset) => _catalog.UpdateDiscoveredAsync<object?>(data => { data.LastUpdateId = Math.Max(data.LastUpdateId, offset - 1); return null; });
    private static string? BuildMessageLink(string? username, string chatId, long messageId)
    {
        if (!string.IsNullOrEmpty(username)) return $"https://t.me/{username}/{messageId}";
        if (long.TryParse(chatId, out var numeric) && numeric < 0) return $"https://t.me/c/{-numeric - 1000000000000L}/{messageId}";
        return null;
    }

    private static object Button(string text, string data) => new { text, callback_data = data };
}

public sealed record PendingAdminAction(long ActorUserId, long ActorTelegramId, long TargetId, string Action, string Value, DateTime ExpiresAt);

public sealed class AdminActionTickets
{
    private readonly ConcurrentDictionary<string, PendingAdminAction> _tickets = new();
    public void Add(string ticket, PendingAdminAction action) => _tickets[ticket] = action;
    public bool TryConsume(string ticket, long telegramId, out PendingAdminAction? action)
    {
        action = null;
        if (!_tickets.TryGetValue(ticket, out var current) || current.ActorTelegramId != telegramId || current.ExpiresAt < DateTime.UtcNow) return false;
        if (!_tickets.TryRemove(new KeyValuePair<string, PendingAdminAction>(ticket, current))) return false;
        action = current;
        return true;
    }
    public bool TryCancel(string ticket, long telegramId)
    {
        if (!_tickets.TryGetValue(ticket, out var current) || current.ActorTelegramId != telegramId) return false;
        return _tickets.TryRemove(new KeyValuePair<string, PendingAdminAction>(ticket, current));
    }
}

internal static class PollingGate
{
    private static readonly ConcurrentDictionary<string, byte> Active = new();
    public static IDisposable? Acquire(string key) => Active.TryAdd(key, 0) ? new Releaser(key) : null;
    private sealed class Releaser(string key) : IDisposable { public void Dispose() => Active.TryRemove(key, out _); }
}

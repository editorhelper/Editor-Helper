using System.Security.Cryptography;
using System.Text;
using Microsoft.Data.Sqlite;

namespace EditorHelper.Server.Auth;

/// <summary>Что произошло, когда пользователь нажал Start в боте по ссылке входа.</summary>
public enum StartOutcome
{
    /// <summary>Вход подтверждён.</summary>
    Confirmed,
    /// <summary>Устройство допустимо: бот спрашивает «Войти? Да / Нет».</summary>
    AskConfirm,
    /// <summary>Первая привязка устройства к привилегированному аккаунту: нужно выбрать число из окна приложения.</summary>
    NeedsNumber,
    /// <summary>Аккаунт привязан к другому устройству, вход отклонён.</summary>
    DeviceMismatch,
    Blocked,
    /// <summary>Запрос не найден, истёк или уже использован.</summary>
    NotFound,
    /// <summary>Этот запрос уже взял в работу другой пользователь Telegram.</summary>
    Taken
}

public sealed record TelegramStartResult(
    StartOutcome Outcome, int? Number = null, string? DeviceLabel = null, string? RequestIp = null, string? BoundDeviceLabel = null);

/// <summary>Состояние входа для окна приложения.</summary>
public sealed record TelegramLoginState(string Status, int? Number, string? Reason, DateTime ExpiresAt);

/// <summary>Подтверждённый вход: кто подтвердил и с какого устройства он начат.</summary>
public sealed record ConfirmedLogin(long TelegramId, string? DeviceHash);

/// <summary>
/// Вход через Telegram.
///
/// Приложение начинает вход и передаёт серверу идентификатор своего устройства (хеш).
/// Пользователь нажимает Start в боте, бот спрашивает «Войти? Да / Нет», и сервер при
/// начале и ещё раз при нажатии «Да» решает по привязке устройства:
///  • устройство совпало с привязанным или ещё не привязано: достаточно «Да, войти»,
///    а при завершении входа устройство привязывается автоматически;
///  • аккаунт привязан к другому устройству: вход отклонён, кнопки «Да» нет вовсе;
///  • первая привязка устройства к привилегированному аккаунту (Owner, VIP, бета-тестер,
///    кастомные роли): вместо «Да» нужно выбрать число из окна приложения. Это защищает
///    от ссылки входа, подсунутой владельцу: число видно только на экране того, кто вход начал.
///
/// Завершить вход (получить сессию) может только то устройство, которое его начало:
/// сервер сверяет хеш и при завершении, поэтому даже утёкший requestId бесполезен.
/// Решения принимает только сервер, клиентские данные ничего не подтверждают.
/// </summary>
public sealed partial class IdentityStore
{
    /// <summary>Одна попытка на выбор числа: промах отменяет вход.</summary>
    public const int MaxNumberAttempts = 1;

    internal static bool SameHash(string? a, string? b)
    {
        if (string.IsNullOrEmpty(a) || string.IsNullOrEmpty(b)) return false;
        var x = Encoding.ASCII.GetBytes(a.ToLowerInvariant());
        var y = Encoding.ASCII.GetBytes(b.ToLowerInvariant());
        return x.Length == y.Length && CryptographicOperations.FixedTimeEquals(x, y);
    }

    // ------------------------------------------------------------- начало входа

    public async Task<TelegramAuthChallenge> StartTelegramAuthAsync(
        TimeSpan lifetime, string deviceHash, string? deviceLabel, string? requestIp, CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(deviceHash))
            throw new ArgumentException("Вход начинается только с идентификатором устройства.", nameof(deviceHash));

        await InitializeAsync(ct);
        var requestId = Convert.ToHexString(RandomNumberGenerator.GetBytes(16)).ToLowerInvariant();
        var expires = DateTime.UtcNow.Add(lifetime);

        await using var connection = await OpenAsync(ct);
        await PurgeStaleAsync(connection, ct);

        await using var command = connection.CreateCommand();
        command.CommandText = "INSERT INTO telegram_auth_challenges(request_id,code_hash,expires_at,device_hash,device_label,request_ip) VALUES($id,'n/a',$expires,$device,$label,$ip)";
        command.Parameters.AddWithValue("$id", requestId);
        command.Parameters.AddWithValue("$expires", expires.ToString("O"));
        command.Parameters.AddWithValue("$device", deviceHash.Trim());
        command.Parameters.AddWithValue("$label", (object?)CleanDeviceLabel(deviceLabel) ?? DBNull.Value);
        command.Parameters.AddWithValue("$ip", (object?)requestIp ?? DBNull.Value);
        await command.ExecuteNonQueryAsync(ct);
        return new TelegramAuthChallenge(requestId, null, expires);
    }

    // Просроченные попытки входа и старые сессии не нужны: без чистки таблицы росли бы бесконечно
    private static async Task PurgeStaleAsync(SqliteConnection connection, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.CommandText = """
            DELETE FROM telegram_auth_challenges WHERE expires_at < $challengeCutoff;
            DELETE FROM login_challenges WHERE expires_at < $challengeCutoff;
            DELETE FROM sessions WHERE expires_at < $sessionCutoff OR (revoked_at IS NOT NULL AND revoked_at < $sessionCutoff);
            """;
        command.Parameters.AddWithValue("$challengeCutoff", DateTime.UtcNow.AddHours(-1).ToString("O"));
        command.Parameters.AddWithValue("$sessionCutoff", DateTime.UtcNow.AddDays(-7).ToString("O"));
        await command.ExecuteNonQueryAsync(ct);
    }

    // Что известно серверу об аккаунте человека, нажавшего Start или «Да»
    private sealed record AccountView(long? UserId, bool Blocked, DeviceBinding? Binding, bool Privileged);

    private async Task<AccountView> LookupAccountAsync(SqliteConnection connection, SqliteTransaction transaction, long telegramId, CancellationToken ct)
    {
        long? userId = null;
        var blocked = false;
        var privileged = _ownerTelegramId == telegramId;
        await using (var user = connection.CreateCommand())
        {
            user.Transaction = transaction;
            user.CommandText = "SELECT id,is_blocked,role,is_beta_tester FROM users WHERE telegram_id=$tg";
            user.Parameters.AddWithValue("$tg", telegramId);
            await using var reader = await user.ExecuteReaderAsync(ct);
            if (await reader.ReadAsync(ct))
            {
                userId = reader.GetInt64(0);
                blocked = reader.GetInt32(1) != 0;
                if (!string.Equals(reader.GetString(2), "User", StringComparison.Ordinal) || reader.GetInt32(3) != 0) privileged = true;
            }
        }

        DeviceBinding? binding = null;
        if (userId != null)
        {
            binding = await GetDeviceBindingAsync(connection, transaction, userId.Value, ct);
            await using var roles = connection.CreateCommand();
            roles.Transaction = transaction;
            roles.CommandText = "SELECT COUNT(*) FROM user_roles WHERE user_id=$id";
            roles.Parameters.AddWithValue("$id", userId.Value);
            if (Convert.ToInt64(await roles.ExecuteScalarAsync(ct)) > 0) privileged = true;
        }

        return new AccountView(userId, blocked, binding, privileged);
    }

    // Решение сервера: что делать с входом этого человека с этого устройства
    private enum Decision { Ask, StepUp, Mismatch, Blocked }

    private Decision Decide(AccountView account, string deviceHash)
    {
        if (account.Blocked) return Decision.Blocked;
        if (account.Binding != null)
            return SameHash(account.Binding.DeviceIdHash, deviceHash) ? Decision.Ask : Decision.Mismatch;

        // Устройство ещё не привязано: обычному пользователю хватает «Да», привилегированному нужно число
        return _stepUpPrivileged && account.Privileged ? Decision.StepUp : Decision.Ask;
    }

    // ------------------------------------------------------------- Start в боте

    public async Task<TelegramStartResult> BeginTelegramConfirmationAsync(
        string requestId, long telegramId, string? username, string? firstName, string? chatId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);

        long? ownerOfRequest;
        string? deviceHash, deviceLabel, requestIp;
        int? existingNumber;
        await using (var read = connection.CreateCommand())
        {
            read.Transaction = transaction;
            read.CommandText = "SELECT telegram_id,device_hash,device_label,request_ip,match_number FROM telegram_auth_challenges WHERE request_id=$id AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL AND expires_at>$now";
            read.Parameters.AddWithValue("$id", requestId);
            read.Parameters.AddWithValue("$now", Now());
            await using var reader = await read.ExecuteReaderAsync(ct);
            if (!await reader.ReadAsync(ct)) return new TelegramStartResult(StartOutcome.NotFound);
            ownerOfRequest = reader.IsDBNull(0) ? null : reader.GetInt64(0);
            deviceHash = reader.IsDBNull(1) ? null : reader.GetString(1);
            deviceLabel = reader.IsDBNull(2) ? null : reader.GetString(2);
            requestIp = reader.IsDBNull(3) ? null : reader.GetString(3);
            existingNumber = reader.IsDBNull(4) ? null : reader.GetInt32(4);
        }

        // Запрос уже взял в работу другой пользователь: не отдаём его второму
        if (ownerOfRequest != null && ownerOfRequest != telegramId)
            return new TelegramStartResult(StartOutcome.Taken);

        // Запрос без устройства (остался от старой версии): подтвердить нечем
        if (string.IsNullOrEmpty(deviceHash)) return new TelegramStartResult(StartOutcome.NotFound);

        var account = await LookupAccountAsync(connection, transaction, telegramId, ct);
        var decision = Decide(account, deviceHash);

        switch (decision)
        {
            case Decision.Blocked:
                await DeclineInTransactionAsync(connection, transaction, requestId, telegramId, "blocked", ct);
                await transaction.CommitAsync(ct);
                return new TelegramStartResult(StartOutcome.Blocked, DeviceLabel: deviceLabel);

            case Decision.Mismatch:
                // Чужое устройство для привязанного аккаунта: «Да» не предлагается вообще
                await DeclineInTransactionAsync(connection, transaction, requestId, telegramId, "device_mismatch", ct);
                await AddAuditAsync(connection, transaction, account.UserId, "telegram.login.device_mismatch", telegramId.ToString(), $"{deviceLabel} ({requestIp})", ct);
                await transaction.CommitAsync(ct);
                return new TelegramStartResult(StartOutcome.DeviceMismatch, DeviceLabel: deviceLabel, BoundDeviceLabel: account.Binding?.DeviceLabel);
        }

        // Человек взял запрос в работу. Для StepUp ещё и загадываем число (повторный Start даёт то же)
        int? number = decision == Decision.StepUp ? existingNumber ?? RandomNumberGenerator.GetInt32(10, 100) : null;
        await using (var update = connection.CreateCommand())
        {
            update.Transaction = transaction;
            update.CommandText = "UPDATE telegram_auth_challenges SET telegram_id=$tg,username=$username,first_name=$firstName,bot_chat_id=$chat,match_number=$number WHERE request_id=$id AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL";
            update.Parameters.AddWithValue("$id", requestId);
            update.Parameters.AddWithValue("$tg", telegramId);
            update.Parameters.AddWithValue("$username", (object?)username ?? DBNull.Value);
            update.Parameters.AddWithValue("$firstName", (object?)firstName ?? DBNull.Value);
            update.Parameters.AddWithValue("$chat", (object?)chatId ?? DBNull.Value);
            update.Parameters.AddWithValue("$number", (object?)number ?? DBNull.Value);
            await update.ExecuteNonQueryAsync(ct);
        }
        await transaction.CommitAsync(ct);

        return decision == Decision.StepUp
            ? new TelegramStartResult(StartOutcome.NeedsNumber, number, deviceLabel)
            : new TelegramStartResult(StartOutcome.AskConfirm, DeviceLabel: deviceLabel);
    }

    // ------------------------------------------------------------- кнопка «Да, войти»

    /// <summary>
    /// Человек нажал «Да, войти». Сервер не верит самой кнопке: тот же человек, что нажал Start,
    /// и всё проверяется заново (аккаунт мог быть заблокирован или привязан к другому устройству
    /// за это время). Привилегированному аккаунту на новом устройстве «Да» недостаточно.
    /// </summary>
    public async Task<TelegramStartResult> ConfirmTelegramLoginAsync(string requestId, long telegramId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);

        string? username, firstName, chatId, deviceHash, deviceLabel;
        int? existingNumber;
        await using (var read = connection.CreateCommand())
        {
            read.Transaction = transaction;
            read.CommandText = "SELECT username,first_name,bot_chat_id,device_hash,device_label,match_number FROM telegram_auth_challenges WHERE request_id=$id AND telegram_id=$tg AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL AND expires_at>$now";
            read.Parameters.AddWithValue("$id", requestId);
            read.Parameters.AddWithValue("$tg", telegramId);
            read.Parameters.AddWithValue("$now", Now());
            await using var reader = await read.ExecuteReaderAsync(ct);
            if (!await reader.ReadAsync(ct)) return new TelegramStartResult(StartOutcome.NotFound);
            username = reader.IsDBNull(0) ? null : reader.GetString(0);
            firstName = reader.IsDBNull(1) ? null : reader.GetString(1);
            chatId = reader.IsDBNull(2) ? null : reader.GetString(2);
            deviceHash = reader.IsDBNull(3) ? null : reader.GetString(3);
            deviceLabel = reader.IsDBNull(4) ? null : reader.GetString(4);
            existingNumber = reader.IsDBNull(5) ? null : reader.GetInt32(5);
        }
        if (string.IsNullOrEmpty(deviceHash)) return new TelegramStartResult(StartOutcome.NotFound);

        // Запрос уже ждёт число: кнопкой «Да» его не подтвердить
        if (existingNumber != null)
            return new TelegramStartResult(StartOutcome.NeedsNumber, existingNumber, deviceLabel);

        var account = await LookupAccountAsync(connection, transaction, telegramId, ct);
        switch (Decide(account, deviceHash))
        {
            case Decision.Blocked:
                await DeclineInTransactionAsync(connection, transaction, requestId, telegramId, "blocked", ct);
                await transaction.CommitAsync(ct);
                return new TelegramStartResult(StartOutcome.Blocked, DeviceLabel: deviceLabel);

            case Decision.Mismatch:
                await DeclineInTransactionAsync(connection, transaction, requestId, telegramId, "device_mismatch", ct);
                await AddAuditAsync(connection, transaction, account.UserId, "telegram.login.device_mismatch", telegramId.ToString(), deviceLabel, ct);
                await transaction.CommitAsync(ct);
                return new TelegramStartResult(StartOutcome.DeviceMismatch, DeviceLabel: deviceLabel, BoundDeviceLabel: account.Binding?.DeviceLabel);

            case Decision.StepUp:
            {
                // Права аккаунта выросли между Start и «Да»: теперь нужно число
                var number = RandomNumberGenerator.GetInt32(10, 100);
                await using var raise = connection.CreateCommand();
                raise.Transaction = transaction;
                raise.CommandText = "UPDATE telegram_auth_challenges SET match_number=$number WHERE request_id=$id";
                raise.Parameters.AddWithValue("$number", number);
                raise.Parameters.AddWithValue("$id", requestId);
                await raise.ExecuteNonQueryAsync(ct);
                await transaction.CommitAsync(ct);
                return new TelegramStartResult(StartOutcome.NeedsNumber, number, deviceLabel);
            }
        }

        await ConfirmInTransactionAsync(connection, transaction, requestId, telegramId, username, firstName, chatId, ct);
        await transaction.CommitAsync(ct);
        return new TelegramStartResult(StartOutcome.Confirmed, DeviceLabel: deviceLabel);
    }

    private static async Task ConfirmInTransactionAsync(
        SqliteConnection connection, SqliteTransaction transaction, string requestId, long telegramId,
        string? username, string? firstName, string? chatId, CancellationToken ct)
    {
        await using var confirm = connection.CreateCommand();
        confirm.Transaction = transaction;
        confirm.CommandText = "UPDATE telegram_auth_challenges SET telegram_id=$tg,username=$username,first_name=$firstName,confirmed_at=$now,subscription_checked=0,bot_chat_id=$chat WHERE request_id=$id AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL";
        confirm.Parameters.AddWithValue("$id", requestId);
        confirm.Parameters.AddWithValue("$tg", telegramId);
        confirm.Parameters.AddWithValue("$username", (object?)username ?? DBNull.Value);
        confirm.Parameters.AddWithValue("$firstName", (object?)firstName ?? DBNull.Value);
        confirm.Parameters.AddWithValue("$chat", (object?)chatId ?? DBNull.Value);
        confirm.Parameters.AddWithValue("$now", Now());
        await confirm.ExecuteNonQueryAsync(ct);
    }

    private static async Task DeclineInTransactionAsync(
        SqliteConnection connection, SqliteTransaction transaction, string requestId, long telegramId, string reason, CancellationToken ct)
    {
        await using var decline = connection.CreateCommand();
        decline.Transaction = transaction;
        decline.CommandText = "UPDATE telegram_auth_challenges SET telegram_id=$tg,declined_at=$now,decline_reason=$reason WHERE request_id=$id AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL";
        decline.Parameters.AddWithValue("$id", requestId);
        decline.Parameters.AddWithValue("$tg", telegramId);
        decline.Parameters.AddWithValue("$reason", reason);
        decline.Parameters.AddWithValue("$now", Now());
        await decline.ExecuteNonQueryAsync(ct);
    }

    // ------------------------------------------------------------- выбор числа

    /// <summary>
    /// Пользователь нажал число в боте. Подтвердить может только тот же человек Telegram,
    /// что нажал Start. Попытка одна: неверное число отменяет вход.
    /// </summary>
    public async Task<LoginCodeResult> ConfirmTelegramNumberAsync(string requestId, long telegramId, int chosen, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);

        int expected, attempts;
        string? username, firstName, chatId;
        await using (var read = connection.CreateCommand())
        {
            read.Transaction = transaction;
            read.CommandText = "SELECT match_number,attempts,username,first_name,bot_chat_id FROM telegram_auth_challenges WHERE request_id=$id AND telegram_id=$tg AND match_number IS NOT NULL AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL AND expires_at>$now";
            read.Parameters.AddWithValue("$id", requestId);
            read.Parameters.AddWithValue("$tg", telegramId);
            read.Parameters.AddWithValue("$now", Now());
            await using var reader = await read.ExecuteReaderAsync(ct);
            if (!await reader.ReadAsync(ct)) return LoginCodeResult.NotFound;
            expected = reader.GetInt32(0);
            attempts = reader.GetInt32(1);
            username = reader.IsDBNull(2) ? null : reader.GetString(2);
            firstName = reader.IsDBNull(3) ? null : reader.GetString(3);
            chatId = reader.IsDBNull(4) ? null : reader.GetString(4);
        }

        if (attempts >= MaxNumberAttempts) return LoginCodeResult.Locked;

        if (chosen != expected)
        {
            await using var wrong = connection.CreateCommand();
            wrong.Transaction = transaction;
            wrong.CommandText = "UPDATE telegram_auth_challenges SET attempts=attempts+1,declined_at=$now,decline_reason='wrong_number' WHERE request_id=$id";
            wrong.Parameters.AddWithValue("$id", requestId);
            wrong.Parameters.AddWithValue("$now", Now());
            await wrong.ExecuteNonQueryAsync(ct);
            await AddAuditAsync(connection, transaction, null, "telegram.login.wrong_number", telegramId.ToString(), null, ct);
            await transaction.CommitAsync(ct);
            return LoginCodeResult.WrongCode;
        }

        await ConfirmInTransactionAsync(connection, transaction, requestId, telegramId, username, firstName, chatId, ct);
        await transaction.CommitAsync(ct);
        return LoginCodeResult.Confirmed;
    }

    // ------------------------------------------------------------- состояние для приложения

    /// <summary>
    /// Состояние входа. Отдаётся только тому устройству, которое вход начало: чужой
    /// requestId без правильного идентификатора устройства выглядит как «истёк».
    /// </summary>
    public async Task<TelegramLoginState?> GetTelegramLoginStateAsync(string requestId, string deviceHash, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT device_hash,expires_at,consumed_at,confirmed_at,declined_at,decline_reason,match_number,telegram_id FROM telegram_auth_challenges WHERE request_id=$id";
        command.Parameters.AddWithValue("$id", requestId);
        await using var reader = await command.ExecuteReaderAsync(ct);
        if (!await reader.ReadAsync(ct)) return null;

        var stored = reader.IsDBNull(0) ? null : reader.GetString(0);
        if (!SameHash(stored, deviceHash)) return null;

        var expires = DateTime.Parse(reader.GetString(1), null, System.Globalization.DateTimeStyles.RoundtripKind);
        var consumed = !reader.IsDBNull(2);
        var confirmed = !reader.IsDBNull(3);
        var declined = !reader.IsDBNull(4);
        var reason = reader.IsDBNull(5) ? null : reader.GetString(5);
        var number = reader.IsDBNull(6) ? (int?)null : reader.GetInt32(6);
        var hasTelegram = !reader.IsDBNull(7);

        if (consumed) return new TelegramLoginState("expired", null, null, expires);
        if (declined) return new TelegramLoginState("declined", null, reason ?? "user_declined", expires);
        if (expires <= DateTime.UtcNow) return new TelegramLoginState("expired", null, null, expires);
        if (confirmed) return new TelegramLoginState("confirmed", null, null, expires);
        if (number != null && hasTelegram) return new TelegramLoginState("number", number, null, expires);
        if (hasTelegram) return new TelegramLoginState("confirm", null, null, expires);
        return new TelegramLoginState("waiting", null, null, expires);
    }

    // ------------------------------------------------------------- отмена

    public async Task CancelTelegramChallengeAsync(string requestId, string deviceHash, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "UPDATE telegram_auth_challenges SET consumed_at=$now WHERE request_id=$id AND consumed_at IS NULL AND device_hash=$device";
        command.Parameters.AddWithValue("$now", Now());
        command.Parameters.AddWithValue("$id", requestId);
        command.Parameters.AddWithValue("$device", deviceHash.Trim());
        await command.ExecuteNonQueryAsync(ct);
    }

    /// <summary>
    /// Пользователь нажал «Это не я». Отменить можно только свою попытку (или ещё ничью):
    /// чужую запись UPDATE не тронет.
    /// </summary>
    public async Task<bool> DeclineTelegramChallengeAsync(string requestId, long telegramId, string reason = "user_declined", CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "UPDATE telegram_auth_challenges SET declined_at=$now,decline_reason=$reason WHERE request_id=$id AND consumed_at IS NULL AND declined_at IS NULL AND (telegram_id=$telegram OR telegram_id IS NULL) AND expires_at>$now";
        command.Parameters.AddWithValue("$id", requestId);
        command.Parameters.AddWithValue("$telegram", telegramId);
        command.Parameters.AddWithValue("$reason", reason);
        command.Parameters.AddWithValue("$now", Now());
        return await command.ExecuteNonQueryAsync(ct) > 0;
    }

    /// <summary>
    /// «Это не я» из бота. Вход ещё не завершён: отменяем его. Уже завершён: закрываем все
    /// сессии аккаунта и отвязываем устройство, с которого он был: так чужое устройство, которое
    /// успело войти по подсунутой ссылке, теряет и сессию, и привязку. Личность подтверждена Telegram.
    /// </summary>
    public async Task<(bool Declined, int SessionsClosed, bool DeviceUnbound)> RevokeLoginAsync(string requestId, long telegramId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);

        string? challengeDevice = null;
        var ownRequest = false;
        var completed = false;
        await using (var read = connection.CreateCommand())
        {
            read.Transaction = transaction;
            read.CommandText = "SELECT device_hash,consumed_at FROM telegram_auth_challenges WHERE request_id=$id AND telegram_id=$tg";
            read.Parameters.AddWithValue("$id", requestId);
            read.Parameters.AddWithValue("$tg", telegramId);
            await using var reader = await read.ExecuteReaderAsync(ct);
            if (await reader.ReadAsync(ct))
            {
                ownRequest = true;
                challengeDevice = reader.IsDBNull(0) ? null : reader.GetString(0);
                completed = !reader.IsDBNull(1);
            }
        }
        if (!ownRequest) { await transaction.CommitAsync(ct); return (false, 0, false); }

        var declined = false;
        await using (var decline = connection.CreateCommand())
        {
            decline.Transaction = transaction;
            decline.CommandText = "UPDATE telegram_auth_challenges SET declined_at=$now,decline_reason='user_declined' WHERE request_id=$id AND consumed_at IS NULL AND declined_at IS NULL";
            decline.Parameters.AddWithValue("$id", requestId);
            decline.Parameters.AddWithValue("$now", Now());
            declined = await decline.ExecuteNonQueryAsync(ct) > 0;
        }

        long? userId = null;
        await using (var find = connection.CreateCommand())
        {
            find.Transaction = transaction;
            find.CommandText = "SELECT id FROM users WHERE telegram_id=$tg";
            find.Parameters.AddWithValue("$tg", telegramId);
            if (await find.ExecuteScalarAsync(ct) is long id) userId = id;
        }

        var closed = 0;
        var unbound = false;
        if (userId != null)
        {
            await using var revoke = connection.CreateCommand();
            revoke.Transaction = transaction;
            revoke.CommandText = "UPDATE sessions SET revoked_at=$now WHERE user_id=$user AND revoked_at IS NULL";
            revoke.Parameters.AddWithValue("$now", Now());
            revoke.Parameters.AddWithValue("$user", userId.Value);
            closed = await revoke.ExecuteNonQueryAsync(ct);

            var binding = await GetDeviceBindingAsync(connection, transaction, userId.Value, ct);
            // Отвязываем только устройство, которое уже успело войти по этому запросу
            if (completed && binding != null && SameHash(binding.DeviceIdHash, challengeDevice))
            {
                await using var unbind = connection.CreateCommand();
                unbind.Transaction = transaction;
                unbind.CommandText = "DELETE FROM devices WHERE user_id=$user";
                unbind.Parameters.AddWithValue("$user", userId.Value);
                await unbind.ExecuteNonQueryAsync(ct);
                unbound = true;
            }
            await AddAuditAsync(connection, transaction, userId, "telegram.login.not_me", telegramId.ToString(), $"sessions={closed}, unbound={unbound}", ct);
        }
        await transaction.CommitAsync(ct);
        return (declined, closed, unbound);
    }

    /// <summary>Закрыть все свои сессии: кнопка «Это не я» в боте, личность подтверждена самим Telegram.</summary>
    public async Task<int> RevokeOwnSessionsAsync(long telegramId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "UPDATE sessions SET revoked_at=$now WHERE revoked_at IS NULL AND user_id=(SELECT id FROM users WHERE telegram_id=$tg)";
        command.Parameters.AddWithValue("$now", Now());
        command.Parameters.AddWithValue("$tg", telegramId);
        var count = await command.ExecuteNonQueryAsync(ct);
        if (count > 0)
            await AddAuditAsync(connection, transaction, null, "user.sessions.self_revoked", telegramId.ToString(), count.ToString(), ct);
        await transaction.CommitAsync(ct);
        return count;
    }

    // ------------------------------------------------------------- завершение

    /// <summary>Подтверждённый вход, ожидающий завершения: кто подтвердил и с какого устройства начат.</summary>
    public async Task<ConfirmedLogin?> GetConfirmedLoginAsync(string requestId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT telegram_id,device_hash FROM telegram_auth_challenges WHERE request_id=$id AND consumed_at IS NULL AND confirmed_at IS NOT NULL AND expires_at>$now AND declined_at IS NULL";
        command.Parameters.AddWithValue("$id", requestId);
        command.Parameters.AddWithValue("$now", Now());
        await using var reader = await command.ExecuteReaderAsync(ct);
        if (!await reader.ReadAsync(ct) || reader.IsDBNull(0)) return null;
        return new ConfirmedLogin(reader.GetInt64(0), reader.IsDBNull(1) ? null : reader.GetString(1));
    }

    /// <summary>
    /// Выдача сессии. Идентификатор устройства обязателен, и он должен быть тем самым,
    /// с которого вход начат. Привязка проверяется заново в той же транзакции: аккаунт
    /// привязан к другому устройству, вход отклоняется (409); привязки ещё нет, она
    /// создаётся. Попытка не расходуется, если устройство не то: настоящее устройство
    /// всё ещё может завершить вход.
    /// </summary>
    public async Task<TelegramAuthOutcome> CompleteTelegramAuthAsync(
        string requestId, long? configuredOwnerTelegramId, string? deviceHash, string? deviceLabel, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        if (string.IsNullOrWhiteSpace(deviceHash)) return TelegramAuthOutcome.NeedDevice;

        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);

        long telegramId;
        string? username, firstName, startedOnDevice, requestIp;
        await using (var challenge = connection.CreateCommand())
        {
            challenge.Transaction = transaction;
            challenge.CommandText = "SELECT telegram_id,username,first_name,device_hash,request_ip FROM telegram_auth_challenges WHERE request_id=$id AND consumed_at IS NULL AND confirmed_at IS NOT NULL AND declined_at IS NULL AND expires_at>$now";
            challenge.Parameters.AddWithValue("$id", requestId);
            challenge.Parameters.AddWithValue("$now", Now());
            await using var reader = await challenge.ExecuteReaderAsync(ct);
            if (!await reader.ReadAsync(ct) || reader.IsDBNull(0)) return TelegramAuthOutcome.Failed;
            telegramId = reader.GetInt64(0);
            username = reader.IsDBNull(1) ? null : reader.GetString(1);
            firstName = reader.IsDBNull(2) ? null : reader.GetString(2);
            startedOnDevice = reader.IsDBNull(3) ? null : reader.GetString(3);
            requestIp = reader.IsDBNull(4) ? null : reader.GetString(4);
        }

        // Вход принадлежит тому устройству, что его начало
        if (!SameHash(startedOnDevice, deviceHash)) return TelegramAuthOutcome.Failed;

        await using (var consume = connection.CreateCommand())
        {
            consume.Transaction = transaction;
            consume.CommandText = "UPDATE telegram_auth_challenges SET consumed_at=$now WHERE request_id=$id AND consumed_at IS NULL";
            consume.Parameters.AddWithValue("$now", Now());
            consume.Parameters.AddWithValue("$id", requestId);
            if (await consume.ExecuteNonQueryAsync(ct) != 1) return TelegramAuthOutcome.Failed;
        }

        long? existingId = null;
        await using (var find = connection.CreateCommand())
        {
            find.Transaction = transaction;
            find.CommandText = "SELECT id FROM users WHERE telegram_id=$tg";
            find.Parameters.AddWithValue("$tg", telegramId);
            if (await find.ExecuteScalarAsync(ct) is long id) existingId = id;
        }

        long userId;
        if (existingId == null)
        {
            var displayName = !string.IsNullOrWhiteSpace(username) ? $"@{username}" : (!string.IsNullOrWhiteSpace(firstName) ? firstName : $"Telegram {telegramId}");
            var assignedRole = configuredOwnerTelegramId == telegramId ? UserRole.Owner : UserRole.User;
            userId = await FindOrCreateTelegramUserAsync(connection, transaction, telegramId, displayName, assignedRole, ct);
        }
        else userId = existingId.Value;

        var authUser = (await GetUserAsync(connection, transaction, userId, ct))!;
        if (authUser.IsBlocked) return TelegramAuthOutcome.Failed;

        var binding = await GetDeviceBindingAsync(connection, transaction, authUser.Id, ct);
        if (binding == null)
        {
            await BindDeviceAsync(connection, transaction, authUser.Id, deviceHash, CleanDeviceLabel(deviceLabel), ct);
            await AddAuditAsync(connection, transaction, authUser.Id, "device.bound", telegramId.ToString(), null, ct);
        }
        else if (!SameHash(binding.DeviceIdHash, deviceHash))
        {
            // Привязка могла измениться между подтверждением и завершением: не пускаем
            await AddAuditAsync(connection, transaction, authUser.Id, "device.conflict", telegramId.ToString(), binding.DeviceLabel, ct);
            await transaction.CommitAsync(ct);
            return new TelegramAuthOutcome(null, binding);
        }
        else
        {
            await using var seen = connection.CreateCommand();
            seen.Transaction = transaction;
            seen.CommandText = "UPDATE devices SET last_seen_at=$now, device_label=COALESCE($label, device_label) WHERE user_id=$user";
            seen.Parameters.AddWithValue("$now", Now());
            seen.Parameters.AddWithValue("$label", (object?)CleanDeviceLabel(deviceLabel) ?? DBNull.Value);
            seen.Parameters.AddWithValue("$user", authUser.Id);
            await seen.ExecuteNonQueryAsync(ct);
        }

        var session = await CreateSessionAsync(connection, transaction, authUser, ct);
        // Адрес и устройство остаются в журнале аудита для разбора, пользователю их не показываем
        await AddAuditAsync(connection, transaction, authUser.Id, "telegram.auth.success", telegramId.ToString(), $"{CleanDeviceLabel(deviceLabel)} ({requestIp})", ct);
        await transaction.CommitAsync(ct);
        return new TelegramAuthOutcome(session, null);
    }
}

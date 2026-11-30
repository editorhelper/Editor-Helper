using System.Security.Cryptography;
using System.Text;
using Microsoft.Data.Sqlite;

namespace EditorHelper.Server.Auth;

public sealed partial class IdentityStore
{
    private readonly string _connectionString;
    private readonly SemaphoreSlim _initializeGate = new(1, 1);
    private bool _initialized;
    private readonly int _ownerSessionHours;
    private readonly long? _ownerTelegramId;
    private readonly bool _stepUpPrivileged;

    public IdentityStore(ServerConfig config)
    {
        _ownerSessionHours = Math.Clamp(config.OwnerSessionHours, 1, 24);
        _ownerTelegramId = config.OwnerTelegramId;
        _stepUpPrivileged = config.StepUpPrivileged;
        Directory.CreateDirectory(config.DataDir);
        _connectionString = new SqliteConnectionStringBuilder
        {
            DataSource = Path.Combine(config.DataDir, "identity.db"),
            Mode = SqliteOpenMode.ReadWriteCreate,
            Cache = SqliteCacheMode.Shared
        }.ToString();
    }

    public async Task InitializeAsync(CancellationToken ct = default)
    {
        if (_initialized) return;
        await _initializeGate.WaitAsync(ct);
        try
        {
            if (_initialized) return;
            await using var connection = await OpenAsync(ct);
            await using var command = connection.CreateCommand();
            command.CommandText = """
                PRAGMA journal_mode=WAL;
                CREATE TABLE IF NOT EXISTS users (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    telegram_id INTEGER NULL UNIQUE,
                    display_name TEXT NOT NULL,
                    role TEXT NOT NULL CHECK(role IN ('User','VIP','Owner')),
                    is_blocked INTEGER NOT NULL DEFAULT 0,
                    is_beta_tester INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    last_login_at TEXT NULL
                );
                CREATE TABLE IF NOT EXISTS login_challenges (
                    request_id TEXT PRIMARY KEY,
                    code_hash TEXT NOT NULL,
                    display_name TEXT NOT NULL,
                    expires_at TEXT NOT NULL,
                    consumed_at TEXT NULL
                );
                CREATE TABLE IF NOT EXISTS telegram_auth_challenges (
                    request_id TEXT PRIMARY KEY,
                    code_hash TEXT NOT NULL,
                    telegram_id INTEGER NULL,
                    username TEXT NULL,
                    first_name TEXT NULL,
                    bot_chat_id TEXT NULL,
                    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                    expires_at TEXT NOT NULL,
                    consumed_at TEXT NULL,
                    confirmed_at TEXT NULL,
                    declined_at TEXT NULL,
                    subscription_checked INTEGER NULL
                );
                CREATE INDEX IF NOT EXISTS ix_telegram_auth_challenges_expiry ON telegram_auth_challenges(expires_at);
                CREATE TABLE IF NOT EXISTS sessions (
                    token_hash TEXT PRIMARY KEY,
                    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    created_at TEXT NOT NULL,
                    expires_at TEXT NOT NULL,
                    revoked_at TEXT NULL
                );
                CREATE INDEX IF NOT EXISTS ix_sessions_user_id ON sessions(user_id);
                CREATE TABLE IF NOT EXISTS favorites (
                    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    resource_id TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    PRIMARY KEY(user_id, resource_id)
                );
                CREATE INDEX IF NOT EXISTS ix_favorites_user_id ON favorites(user_id);
                CREATE TABLE IF NOT EXISTS audit_events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    actor_user_id INTEGER NULL,
                    action TEXT NOT NULL,
                    target TEXT NULL,
                    details TEXT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS ix_audit_created_at ON audit_events(created_at DESC);
                CREATE TABLE IF NOT EXISTS devices (
                    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
                    device_id_hash TEXT NOT NULL,
                    device_label TEXT NULL,
                    bound_at TEXT NOT NULL,
                    last_seen_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS device_unbind_attempts (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    telegram_id INTEGER NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS ix_device_unbind_attempts ON device_unbind_attempts(telegram_id,created_at);
                CREATE TABLE IF NOT EXISTS custom_roles (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                    permissions TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS user_roles (
                    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    role_id INTEGER NOT NULL REFERENCES custom_roles(id) ON DELETE CASCADE,
                    granted_by INTEGER NULL,
                    granted_at TEXT NOT NULL,
                    PRIMARY KEY(user_id, role_id)
                );
                CREATE INDEX IF NOT EXISTS ix_user_roles_role_id ON user_roles(role_id);
                """;
            await command.ExecuteNonQueryAsync(ct);
            await AddMissingColumnsAsync(connection, "telegram_auth_challenges", new[]
            {
                ("bot_chat_id", "TEXT NULL"),
                ("declined_at", "TEXT NULL"),
                ("attempts", "INTEGER NOT NULL DEFAULT 0"),
                // Устройство, начавшее вход: завершить вход может только оно
                ("device_hash", "TEXT NULL"),
                ("device_label", "TEXT NULL"),
                ("request_ip", "TEXT NULL"),
                // Число, которое пользователь выбирает в боте при первом входе на устройстве
                ("match_number", "INTEGER NULL"),
                ("decline_reason", "TEXT NULL")
            }, ct);
            // Бета-доступ: отдельный флаг, а не роль — ортогонален VIP/Owner
            // и не участвует в CHECK(role ...), поэтому старая база обновляется
            // простым ALTER без пересборки таблицы
            await AddMissingColumnsAsync(connection, "users", new[]
            {
                ("is_beta_tester", "INTEGER NOT NULL DEFAULT 0")
            }, ct);
            await UpgradeRoleSchemaAsync(connection, ct);
            // VIP упразднён: бывшие VIP становятся обычными пользователями
            await using (var dropVip = connection.CreateCommand())
            {
                dropVip.CommandText = "UPDATE users SET role='User' WHERE role='VIP'";
                await dropVip.ExecuteNonQueryAsync(ct);
            }
            _initialized = true;
        }
        finally { _initializeGate.Release(); }
    }

    /// <summary>
    /// Дописывает колонки, которых ещё нет в таблице: старые identity.db,
    /// созданные до появления bot_chat_id/declined_at, обновляются на месте,
    /// свежие — уже содержат их в CREATE TABLE, и ALTER пропускается.
    /// </summary>
    private static async Task AddMissingColumnsAsync(SqliteConnection connection, string table, (string Name, string Type)[] columns, CancellationToken ct)
    {
        var existing = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        await using (var pragma = connection.CreateCommand())
        {
            pragma.CommandText = $"PRAGMA table_info({table})";
            await using var reader = await pragma.ExecuteReaderAsync(ct);
            while (await reader.ReadAsync(ct)) existing.Add(reader.GetString(1));
        }

        foreach (var (name, type) in columns)
        {
            if (existing.Contains(name)) continue;
            await using var alter = connection.CreateCommand();
            alter.CommandText = $"ALTER TABLE {table} ADD COLUMN {name} {type}";
            await alter.ExecuteNonQueryAsync(ct);
        }
    }

    /// <summary>
    /// Исторические схемы знали роли User/Admin/Owner и User/Admin/BetaTester/
    /// Creator. Текущая — ровно User/VIP/Owner: BetaTester становится VIP,
    /// Creator — Owner, упразднённый Admin понижается до User. Аккаунты,
    /// избранные и сессии сохраняются: SQLite позволяет table rename + copy
    /// внутри транзакции, данные не теряются.
    /// </summary>
    private static async Task UpgradeRoleSchemaAsync(SqliteConnection connection, CancellationToken ct)
    {
        var needsUpgrade = false;
        await using (var check = connection.CreateCommand())
        {
            check.CommandText = "SELECT sql FROM sqlite_master WHERE type='table' AND name='users'";
            var sql = await check.ExecuteScalarAsync(ct) as string;
            if (sql != null && !sql.Contains("CHECK(role IN ('User','VIP','Owner'))", StringComparison.OrdinalIgnoreCase))
                needsUpgrade = true;
        }
        if (!needsUpgrade) return;

        // favorites и sessions ссылаются на users c ON DELETE CASCADE, а
        // Microsoft.Data.Sqlite открывает соединение с foreign_keys=ON:
        // без этого PRAGMA DROP TABLE users унёс бы избранное и сессии.
        // Внутри транзакции PRAGMA не действует, поэтому ставим её до BEGIN.
        await using (var pragma = connection.CreateCommand())
        {
            pragma.CommandText = "PRAGMA foreign_keys=OFF;";
            await pragma.ExecuteNonQueryAsync(ct);
        }

        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);
        try
        {
            await using (var migrate = connection.CreateCommand())
            {
                migrate.Transaction = transaction;
                migrate.CommandText = """
                    CREATE TABLE users_new (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        telegram_id INTEGER NULL UNIQUE,
                        display_name TEXT NOT NULL,
                        role TEXT NOT NULL CHECK(role IN ('User','VIP','Owner')),
                        is_blocked INTEGER NOT NULL DEFAULT 0,
                        is_beta_tester INTEGER NOT NULL DEFAULT 0,
                        created_at TEXT NOT NULL,
                        last_login_at TEXT NULL
                    );
                    INSERT INTO users_new(id,telegram_id,display_name,role,is_blocked,is_beta_tester,created_at,last_login_at)
                        SELECT id,telegram_id,display_name,
                               CASE role WHEN 'BetaTester' THEN 'VIP'
                                         WHEN 'Creator' THEN 'Owner'
                                         WHEN 'Owner' THEN 'Owner'
                                         WHEN 'VIP' THEN 'VIP'
                                         ELSE 'User' END,
                               is_blocked,
                               CASE WHEN is_beta_tester IS NULL THEN 0 ELSE is_beta_tester END,
                               created_at,last_login_at FROM users;
                    DROP TABLE users;
                    ALTER TABLE users_new RENAME TO users;
                    """;
                await migrate.ExecuteNonQueryAsync(ct);
            }
            await using (var sessions = connection.CreateCommand())
            {
                // sessions держит FK на users: после пересоздания таблицы
                // пересоздаём индекс, foreign_keys в WAL-режиме не мешает
                sessions.Transaction = transaction;
                sessions.CommandText = "CREATE INDEX IF NOT EXISTS ix_sessions_user_id ON sessions(user_id);";
                await sessions.ExecuteNonQueryAsync(ct);
            }
            await transaction.CommitAsync(ct);
        }
        catch
        {
            await transaction.RollbackAsync(ct);
            throw;
        }
    }

    public async Task<(long Id, UserRole Role)?> FindUserByTelegramIdAsync(long telegramId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT id, role FROM users WHERE telegram_id=$id";
        command.Parameters.AddWithValue("$id", telegramId);
        await using var reader = await command.ExecuteReaderAsync(ct);
        if (!await reader.ReadAsync(ct)) return null;
        return (reader.GetInt64(0), Enum.Parse<UserRole>(reader.GetString(1)));
    }

    public async Task<long> CreateUserAsync(long? telegramId, string displayName, UserRole role, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES($telegram,$name,$role,$now); SELECT last_insert_rowid();";
        command.Parameters.AddWithValue("$telegram", (object?)telegramId ?? DBNull.Value);
        command.Parameters.AddWithValue("$name", CleanDisplayName(displayName));
        command.Parameters.AddWithValue("$role", role.ToString());
        command.Parameters.AddWithValue("$now", Now());
        return (long)(await command.ExecuteScalarAsync(ct) ?? 0L);
    }

    /// <summary>
    /// Приводит configured Telegram ID к роли Owner и гарантирует, что других
    /// Owner в базе нет: роль владельца определяется конфигурацией сервера,
    /// а не выдаётся через API, поэтому посторонние Owner понижаются до User.
    /// </summary>
    public async Task<long?> EnsureConfiguredOwnerAsync(long telegramId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);

        await using (var demote = connection.CreateCommand())
        {
            demote.Transaction = (SqliteTransaction)transaction;
            demote.CommandText = "UPDATE users SET role='User' WHERE role='Owner' AND (telegram_id IS NULL OR telegram_id!=$telegram)";
            demote.Parameters.AddWithValue("$telegram", telegramId);
            var demoted = await demote.ExecuteNonQueryAsync(ct);
            if (demoted > 0)
                await AddAuditAsync(connection, (SqliteTransaction)transaction, null, "owner.others.demoted", telegramId.ToString(), demoted.ToString(), ct);
        }

        await using (var existingOwner = connection.CreateCommand())
        {
            existingOwner.Transaction = (SqliteTransaction)transaction;
            existingOwner.CommandText = "SELECT id FROM users WHERE role='Owner' AND telegram_id=$telegram LIMIT 1";
            existingOwner.Parameters.AddWithValue("$telegram", telegramId);
            var idValue = await existingOwner.ExecuteScalarAsync(ct);
            if (idValue != null)
            {
                await transaction.CommitAsync(ct);
                return (long)idValue;
            }
        }

        await using var bound = connection.CreateCommand();
        bound.Transaction = (SqliteTransaction)transaction;
        bound.CommandText = "SELECT id,role FROM users WHERE telegram_id=$telegram LIMIT 1";
        bound.Parameters.AddWithValue("$telegram", telegramId);
        await using var reader = await bound.ExecuteReaderAsync(ct);
        if (await reader.ReadAsync(ct))
        {
            var id = reader.GetInt64(0);
            reader.Close();
            await using var promote = connection.CreateCommand();
            promote.Transaction = (SqliteTransaction)transaction;
            promote.CommandText = "UPDATE users SET role='Owner',is_blocked=0 WHERE id=$id";
            promote.Parameters.AddWithValue("$id", id);
            await promote.ExecuteNonQueryAsync(ct);
            await AddAuditAsync(connection, (SqliteTransaction)transaction, id, "owner.configured", id.ToString(), null, ct);
            await transaction.CommitAsync(ct);
            return id;
        }
        reader.Close();
        await using var create = connection.CreateCommand();
        create.Transaction = (SqliteTransaction)transaction;
        create.CommandText = "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES($telegram,$name,'Owner',$now); SELECT last_insert_rowid();";
        create.Parameters.AddWithValue("$telegram", telegramId);
        create.Parameters.AddWithValue("$name", $"Owner {telegramId}");
        create.Parameters.AddWithValue("$now", Now());
        var newId = (long)(await create.ExecuteScalarAsync(ct) ?? 0L);
        await AddAuditAsync(connection, (SqliteTransaction)transaction, newId, "owner.configured", newId.ToString(), null, ct);
        await transaction.CommitAsync(ct);
        return newId;
    }

    public async Task<(bool Created, long? UserId)> BootstrapOwnerAsync(string displayName, long? telegramId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        await using var count = connection.CreateCommand();
        count.Transaction = (SqliteTransaction)transaction;
        count.CommandText = "SELECT COUNT(*) FROM users WHERE role='Owner'";
        if (Convert.ToInt32(await count.ExecuteScalarAsync(ct)) > 0)
            return (false, null);

        await using var create = connection.CreateCommand();
        create.Transaction = (SqliteTransaction)transaction;
        create.CommandText = "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES($telegram,$name,'Owner',$now); SELECT last_insert_rowid();";
        create.Parameters.AddWithValue("$telegram", (object?)telegramId ?? DBNull.Value);
        create.Parameters.AddWithValue("$name", CleanDisplayName(displayName));
        create.Parameters.AddWithValue("$now", Now());
        var id = (long)(await create.ExecuteScalarAsync(ct) ?? 0L);
        await AddAuditAsync(connection, (SqliteTransaction)transaction, id, "owner.bootstrap", id.ToString(), "Development bootstrap", ct);
        await transaction.CommitAsync(ct);
        return (true, id);
    }

    // ---------------------------------------------------------------- Привязка устройств

    public async Task<DeviceBinding?> GetDeviceAsync(long userId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        return await GetDeviceBindingAsync(connection, null, userId, ct);
    }

    /// <summary>
    /// Отвязка устройства по серверно-подтверждённому Telegram ID. Актор —
    /// всегда сам владелец аккаунта: telegramId берётся из апдейта Telegram,
    /// проверенного сервером, а не из данных клиента. Все сессии аккаунта
    /// инвалидируются: после отвязки вход возможен с нового устройства.
    /// Rate limiting: не чаще трёх отвязок в час на один Telegram ID.
    /// </summary>
    public async Task<(bool Success, string Message)> UnbindDeviceAsync(long telegramId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);

        // Rate limiting по количеству недавних попыток отвязки
        await using (var trim = connection.CreateCommand())
        {
            trim.Transaction = (SqliteTransaction)transaction;
            trim.CommandText = "DELETE FROM device_unbind_attempts WHERE created_at<$cutoff";
            trim.Parameters.AddWithValue("$cutoff", DateTime.UtcNow.AddHours(-24).ToString("O"));
            await trim.ExecuteNonQueryAsync(ct);
        }
        await using (var recent = connection.CreateCommand())
        {
            recent.Transaction = (SqliteTransaction)transaction;
            recent.CommandText = "SELECT COUNT(*) FROM device_unbind_attempts WHERE telegram_id=$tg AND created_at>$since";
            recent.Parameters.AddWithValue("$tg", telegramId);
            recent.Parameters.AddWithValue("$since", DateTime.UtcNow.AddHours(-1).ToString("O"));
            if (Convert.ToInt32(await recent.ExecuteScalarAsync(ct)) >= 3)
            {
                await transaction.CommitAsync(ct);
                return (false, "Слишком много попыток отвязки. Повторите через час.");
            }
        }
        await using (var attempt = connection.CreateCommand())
        {
            attempt.Transaction = (SqliteTransaction)transaction;
            attempt.CommandText = "INSERT INTO device_unbind_attempts(telegram_id,created_at) VALUES($tg,$now)";
            attempt.Parameters.AddWithValue("$tg", telegramId);
            attempt.Parameters.AddWithValue("$now", Now());
            await attempt.ExecuteNonQueryAsync(ct);
        }

        await using var find = connection.CreateCommand();
        find.Transaction = (SqliteTransaction)transaction;
        find.CommandText = "SELECT id FROM users WHERE telegram_id=$tg";
        find.Parameters.AddWithValue("$tg", telegramId);
        if (await find.ExecuteScalarAsync(ct) is not long userId)
        {
            await transaction.CommitAsync(ct);
            return (false, "Аккаунт не найден.");
        }

        var binding = await GetDeviceBindingAsync(connection, (SqliteTransaction)transaction, userId, ct);
        if (binding == null)
        {
            await transaction.CommitAsync(ct);
            return (false, "К аккаунту не привязано ни одно устройство.");
        }

        await using (var unbind = connection.CreateCommand())
        {
            unbind.Transaction = (SqliteTransaction)transaction;
            unbind.CommandText = "DELETE FROM devices WHERE user_id=$user";
            unbind.Parameters.AddWithValue("$user", userId);
            await unbind.ExecuteNonQueryAsync(ct);
        }
        await using (var revoke = connection.CreateCommand())
        {
            revoke.Transaction = (SqliteTransaction)transaction;
            revoke.CommandText = "UPDATE sessions SET revoked_at=$now WHERE user_id=$user AND revoked_at IS NULL";
            revoke.Parameters.AddWithValue("$now", Now());
            revoke.Parameters.AddWithValue("$user", userId);
            await revoke.ExecuteNonQueryAsync(ct);
        }
        await AddAuditAsync(connection, (SqliteTransaction)transaction, userId, "device.unbound", telegramId.ToString(), binding.DeviceLabel, ct);
        await transaction.CommitAsync(ct);
        return (true, "Устройство отвязано. Сессии закрыты — теперь можно войти с другого устройства.");
    }

    /// <summary>Служебная отвязка без сессий владельца: для админ-операций Owner.</summary>
    public async Task<(bool Success, string Message)> UnbindDeviceByOwnerAsync(long actorId, long targetId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        var actor = await GetUserAsync(connection, (SqliteTransaction)transaction, actorId, ct);
        if (actor?.Role != UserRole.Owner)
        {
            await transaction.CommitAsync(ct);
            return (false, "Недостаточно прав.");
        }
        var binding = await GetDeviceBindingAsync(connection, (SqliteTransaction)transaction, targetId, ct);
        if (binding == null)
        {
            await transaction.CommitAsync(ct);
            return (false, "У пользователя нет привязанного устройства.");
        }
        await using (var unbind = connection.CreateCommand())
        {
            unbind.Transaction = (SqliteTransaction)transaction;
            unbind.CommandText = "DELETE FROM devices WHERE user_id=$user";
            unbind.Parameters.AddWithValue("$user", targetId);
            await unbind.ExecuteNonQueryAsync(ct);
        }
        await using (var revoke = connection.CreateCommand())
        {
            revoke.Transaction = (SqliteTransaction)transaction;
            revoke.CommandText = "UPDATE sessions SET revoked_at=$now WHERE user_id=$user AND revoked_at IS NULL";
            revoke.Parameters.AddWithValue("$now", Now());
            revoke.Parameters.AddWithValue("$user", targetId);
            await revoke.ExecuteNonQueryAsync(ct);
        }
        await AddAuditAsync(connection, (SqliteTransaction)transaction, actorId, "device.unbound.by_owner", targetId.ToString(), binding.DeviceLabel, ct);
        await transaction.CommitAsync(ct);
        return (true, "Устройство пользователя отвязано, сессии закрыты.");
    }

    private static async Task BindDeviceAsync(SqliteConnection connection, SqliteTransaction? transaction, long userId, string deviceHash, string? label, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = """
            INSERT INTO devices(user_id,device_id_hash,device_label,bound_at,last_seen_at)
            VALUES($user,$hash,$label,$now,$now)
            ON CONFLICT(user_id) DO UPDATE SET device_id_hash=$hash, device_label=$label, bound_at=$now, last_seen_at=$now
            """;
        command.Parameters.AddWithValue("$user", userId);
        command.Parameters.AddWithValue("$hash", deviceHash);
        command.Parameters.AddWithValue("$label", (object?)label ?? DBNull.Value);
        command.Parameters.AddWithValue("$now", Now());
        await command.ExecuteNonQueryAsync(ct);
    }

    private static async Task<DeviceBinding?> GetDeviceBindingAsync(SqliteConnection connection, SqliteTransaction? transaction, long userId, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "SELECT user_id,device_id_hash,device_label,bound_at,last_seen_at FROM devices WHERE user_id=$user";
        command.Parameters.AddWithValue("$user", userId);
        await using var reader = await command.ExecuteReaderAsync(ct);
        if (!await reader.ReadAsync(ct)) return null;
        return new DeviceBinding(
            reader.GetInt64(0), reader.GetString(1), reader.IsDBNull(2) ? null : reader.GetString(2),
            DateTime.Parse(reader.GetString(3), null, System.Globalization.DateTimeStyles.RoundtripKind),
            DateTime.Parse(reader.GetString(4), null, System.Globalization.DateTimeStyles.RoundtripKind));
    }

    /// <summary>Метка устройства приходит из клиента: режем длину и управляющие символы.</summary>
    private static string? CleanDeviceLabel(string? value)
    {
        var label = new string((value ?? "").Where(c => !char.IsControl(c)).Take(120).ToArray()).Trim();
        return string.IsNullOrWhiteSpace(label) ? null : label;
    }

    private static async Task<long> FindOrCreateTelegramUserAsync(SqliteConnection connection, SqliteTransaction transaction, long telegramId, string displayName, UserRole role, CancellationToken ct)
    {
        await using var find = connection.CreateCommand();
        find.Transaction = transaction;
        find.CommandText = "SELECT id FROM users WHERE telegram_id=$id";
        find.Parameters.AddWithValue("$id", telegramId);
        var existing = await find.ExecuteScalarAsync(ct);
        if (existing != null) return (long)existing;
        await using var create = connection.CreateCommand();
        create.Transaction = transaction;
        create.CommandText = "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES($telegram,$name,$role,$now); SELECT last_insert_rowid();";
        create.Parameters.AddWithValue("$telegram", telegramId);
        create.Parameters.AddWithValue("$role", role.ToString());
        create.Parameters.AddWithValue("$name", CleanDisplayName(displayName));
        create.Parameters.AddWithValue("$now", Now());
        return (long)(await create.ExecuteScalarAsync(ct) ?? 0L);
    }

    public async Task<LoginStartResult> StartDevelopmentLoginAsync(string displayName, TimeSpan lifetime, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        var requestId = Convert.ToHexString(RandomNumberGenerator.GetBytes(16)).ToLowerInvariant();
        var code = Convert.ToHexString(RandomNumberGenerator.GetBytes(4)).ToLowerInvariant();
        var expires = DateTime.UtcNow.Add(lifetime);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "INSERT INTO login_challenges(request_id,code_hash,display_name,expires_at) VALUES($id,$hash,$name,$expires)";
        command.Parameters.AddWithValue("$id", requestId);
        command.Parameters.AddWithValue("$hash", Hash(code));
        command.Parameters.AddWithValue("$name", CleanDisplayName(displayName));
        command.Parameters.AddWithValue("$expires", expires.ToString("O"));
        await command.ExecuteNonQueryAsync(ct);
        return new LoginStartResult(requestId, code, expires, true);
    }

    public async Task<LoginResult?> CompleteDevelopmentLoginAsync(string requestId, string code, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        string name;
        await using (var challenge = connection.CreateCommand())
        {
            challenge.Transaction = (SqliteTransaction)transaction;
            challenge.CommandText = "SELECT display_name FROM login_challenges WHERE request_id=$id AND code_hash=$hash AND consumed_at IS NULL AND expires_at>$now";
            challenge.Parameters.AddWithValue("$id", requestId);
            challenge.Parameters.AddWithValue("$hash", Hash(code));
            challenge.Parameters.AddWithValue("$now", Now());
            var value = await challenge.ExecuteScalarAsync(ct);
            if (value is not string foundName) return null;
            name = foundName;
        }

        await using (var consume = connection.CreateCommand())
        {
            consume.Transaction = (SqliteTransaction)transaction;
            consume.CommandText = "UPDATE login_challenges SET consumed_at=$now WHERE request_id=$id AND consumed_at IS NULL";
            consume.Parameters.AddWithValue("$now", Now());
            consume.Parameters.AddWithValue("$id", requestId);
            if (await consume.ExecuteNonQueryAsync(ct) != 1) return null;
        }

        var userId = await FindOrCreateLocalUserAsync(connection, (SqliteTransaction)transaction, name, ct);
        var user = await GetUserAsync(connection, (SqliteTransaction)transaction, userId, ct);
        if (user == null || user.IsBlocked) return null;
        var session = await CreateSessionAsync(connection, (SqliteTransaction)transaction, user, ct);
        await transaction.CommitAsync(ct);
        return session;
    }

    private static async Task<long> FindOrCreateLocalUserAsync(SqliteConnection connection, SqliteTransaction transaction, string name, CancellationToken ct)
    {
        await using var find = connection.CreateCommand();
        find.Transaction = transaction;
        find.CommandText = "SELECT id FROM users WHERE telegram_id IS NULL AND display_name=$name LIMIT 1";
        find.Parameters.AddWithValue("$name", name);
        var existing = await find.ExecuteScalarAsync(ct);
        if (existing != null) return (long)existing;
        await using var create = connection.CreateCommand();
        create.Transaction = transaction;
        create.CommandText = "INSERT INTO users(display_name,role,created_at) VALUES($name,'User',$now); SELECT last_insert_rowid();";
        create.Parameters.AddWithValue("$name", name);
        create.Parameters.AddWithValue("$now", Now());
        return (long)(await create.ExecuteScalarAsync(ct) ?? 0L);
    }

    public async Task<AuthSession?> AuthenticateAsync(string token, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT u.id,u.telegram_id,u.display_name,u.role,u.is_blocked,u.is_beta_tester,u.created_at,u.last_login_at,s.expires_at FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.token_hash=$hash AND s.revoked_at IS NULL AND s.expires_at>$now";
        command.Parameters.AddWithValue("$hash", Hash(token));
        command.Parameters.AddWithValue("$now", Now());
        await using var reader = await command.ExecuteReaderAsync(ct);
        if (!await reader.ReadAsync(ct) || reader.GetInt32(4) != 0) return null;
        var user = ReadUser(reader);
        // Роли дочитываются после закрытия reader по sessions: один и тот же
        // connection не может держать два открытых reader одновременно
        var expires = DateTime.Parse(reader.GetString(8), null, System.Globalization.DateTimeStyles.RoundtripKind);
        var withRoles = user with { CustomRoles = await LoadCustomRoleNamesAsync(connection, null, user.Id, ct) };
        return new AuthSession(token, withRoles, expires);
    }

    public async Task<LoginResult> CreateLocalDevelopmentSessionAsync(string displayName, TimeSpan lifetime, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        var id = await FindOrCreateLocalUserAsync(connection, (SqliteTransaction)transaction, CleanDisplayName(displayName), ct);
        var user = await GetUserAsync(connection, (SqliteTransaction)transaction, id, ct) ?? throw new InvalidOperationException("User creation failed.");
        var result = await CreateSessionAsync(connection, (SqliteTransaction)transaction, user, ct);
        await transaction.CommitAsync(ct);
        return result;
    }

    private async Task<LoginResult> CreateSessionAsync(SqliteConnection connection, SqliteTransaction transaction, AuthUser user, CancellationToken ct)
    {
        var token = Convert.ToBase64String(RandomNumberGenerator.GetBytes(32));

        // Сессия владельца короткая: украденный токен живёт недолго
        var expires = DateTime.UtcNow.AddHours(user.Role == UserRole.Owner ? _ownerSessionHours : 12);
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "INSERT INTO sessions(token_hash,user_id,created_at,expires_at) VALUES($hash,$user,$now,$expires); UPDATE users SET last_login_at=$now WHERE id=$user;";
        command.Parameters.AddWithValue("$hash", Hash(token));
        command.Parameters.AddWithValue("$user", user.Id);
        command.Parameters.AddWithValue("$now", Now());
        command.Parameters.AddWithValue("$expires", expires.ToString("O"));
        await command.ExecuteNonQueryAsync(ct);
        user = user with { LastLoginAt = DateTime.UtcNow };
        return new LoginResult(token, expires, user);
    }

    public async Task RevokeSessionAsync(string token, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "UPDATE sessions SET revoked_at=$now WHERE token_hash=$hash AND revoked_at IS NULL";
        command.Parameters.AddWithValue("$now", Now());
        command.Parameters.AddWithValue("$hash", Hash(token));
        await command.ExecuteNonQueryAsync(ct);
    }

    public async Task<IReadOnlyList<string>> GetFavoritesAsync(long userId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT resource_id FROM favorites WHERE user_id=$user ORDER BY created_at DESC";
        command.Parameters.AddWithValue("$user", userId);
        var result = new List<string>();
        await using var reader = await command.ExecuteReaderAsync(ct);
        while (await reader.ReadAsync(ct)) result.Add(reader.GetString(0));
        return result;
    }

    public async Task<bool> AddFavoriteAsync(long userId, string resourceId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "INSERT OR IGNORE INTO favorites(user_id,resource_id,created_at) VALUES($user,$resource,$now)";
        command.Parameters.AddWithValue("$user", userId);
        command.Parameters.AddWithValue("$resource", resourceId);
        command.Parameters.AddWithValue("$now", Now());
        return await command.ExecuteNonQueryAsync(ct) > 0;
    }

    public async Task<bool> RemoveFavoriteAsync(long userId, string resourceId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "DELETE FROM favorites WHERE user_id=$user AND resource_id=$resource";
        command.Parameters.AddWithValue("$user", userId);
        command.Parameters.AddWithValue("$resource", resourceId);
        return await command.ExecuteNonQueryAsync(ct) > 0;
    }

    public async Task<IReadOnlyList<AuthUser>> ListUsersAsync(string? query = null, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT id,telegram_id,display_name,role,is_blocked,is_beta_tester,created_at,last_login_at FROM users WHERE ($query IS NULL OR CAST(telegram_id AS TEXT)=$query OR display_name LIKE '%' || $query || '%') ORDER BY id LIMIT 200";
        command.Parameters.AddWithValue("$query", (object?)query ?? DBNull.Value);
        var result = new List<AuthUser>();
        await using var reader = await command.ExecuteReaderAsync(ct);
        while (await reader.ReadAsync(ct)) result.Add(ReadUser(reader));
        reader.Dispose();
        // Роли всех пользователей одним запросом — списку карточек нужны
        // бейджи, N+1 запросов здесь был бы заметен
        await using var roles = connection.CreateCommand();
        roles.CommandText = "SELECT ur.user_id, r.name FROM user_roles ur JOIN custom_roles r ON r.id=ur.role_id ORDER BY r.name COLLATE NOCASE";
        var byUser = new Dictionary<long, List<string>>();
        await using var roleReader = await roles.ExecuteReaderAsync(ct);
        while (await roleReader.ReadAsync(ct))
        {
            var userId = roleReader.GetInt64(0);
            if (!byUser.TryGetValue(userId, out var list)) byUser[userId] = list = new List<string>();
            list.Add(roleReader.GetString(1));
        }
        for (int i = 0; i < result.Count; i++)
        {
            if (byUser.TryGetValue(result[i].Id, out var names))
                result[i] = result[i] with { CustomRoles = names };
        }
        return result;
    }

    /// <summary>
    /// Смена роли. Доступна только Owner и только для назначения User или VIP:
    /// роль Owner выдаётся конфигурацией сервера по Telegram ID и через этот
    /// метод не присваивается. Целью не может быть Owner (роль владельца
    /// неприкосновенна), а также собственный аккаунт.
    /// </summary>
    public async Task<(bool Success, string Message)> ChangeRoleAsync(long actorId, long targetId, UserRole role, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        var actor = await GetUserAsync(connection, (SqliteTransaction)transaction, actorId, ct);
        var target = await GetUserAsync(connection, (SqliteTransaction)transaction, targetId, ct);
        if (actor?.Role != UserRole.Owner) return (false, "Только Owner может менять роли.");
        if (target == null) return (false, "Пользователь не найден.");
        if (role != UserRole.User) return (false, role == UserRole.VIP
            ? "Роль VIP упразднена. Для бета-доступа включите бету пользователю."
            : "Можно назначить только User.");
        if (actorId == targetId) return (false, "Нельзя менять собственную роль.");
        if (target.Role == UserRole.Owner) return (false, "Роль Owner не изменяется.");
        await using var update = connection.CreateCommand();
        update.Transaction = (SqliteTransaction)transaction;
        update.CommandText = "UPDATE users SET role=$role WHERE id=$id";
        update.Parameters.AddWithValue("$role", role.ToString());
        update.Parameters.AddWithValue("$id", targetId);
        await update.ExecuteNonQueryAsync(ct);
        await AddAuditAsync(connection, (SqliteTransaction)transaction, actorId, "user.role.changed", targetId.ToString(), role.ToString(), ct);
        await transaction.CommitAsync(ct);
        return (true, "Роль обновлена.");
    }

    /// <summary>
    /// Выдача и отзыв доступа к бета-каналу обновлений. Только Owner; цель —
    /// любой пользователь, включая самого себя (владельцу тестировать бету
    /// можно). Отзыв не удаляет установленную бета-версию — клиент сам
    /// предложит вернуться на Stable, — но новые бета-обновления выдаваться
    /// перестанут.
    /// </summary>
    public async Task<(bool Success, string Message)> ChangeBetaAccessAsync(long actorId, long targetId, bool allowed, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        var actor = await GetUserAsync(connection, (SqliteTransaction)transaction, actorId, ct);
        var target = await GetUserAsync(connection, (SqliteTransaction)transaction, targetId, ct);
        if (actor?.Role != UserRole.Owner) return (false, "Только Owner может управлять бета-доступом.");
        if (target == null) return (false, "Пользователь не найден.");

        await using var update = connection.CreateCommand();
        update.Transaction = (SqliteTransaction)transaction;
        update.CommandText = "UPDATE users SET is_beta_tester=$beta WHERE id=$id";
        update.Parameters.AddWithValue("$beta", allowed ? 1 : 0);
        update.Parameters.AddWithValue("$id", targetId);
        await update.ExecuteNonQueryAsync(ct);
        await AddAuditAsync(connection, (SqliteTransaction)transaction, actorId,
            allowed ? "beta.access.granted" : "beta.access.revoked",
            targetId.ToString(), null, ct);
        await transaction.CommitAsync(ct);
        return (true, allowed ? "Доступ к бета-каналу выдан." : "Доступ к бета-каналу отозван.");
    }

    public async Task<(bool Success, string Message)> SetBlockedAsync(long actorId, long targetId, bool blocked, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        var actor = await GetUserAsync(connection, (SqliteTransaction)transaction, actorId, ct);
        var target = await GetUserAsync(connection, (SqliteTransaction)transaction, targetId, ct);
        if (actor?.Role != UserRole.Owner) return (false, "Недостаточно прав.");
        if (target == null) return (false, "Пользователь не найден.");
        if (target.Id == actorId) return (false, "Нельзя блокировать собственный аккаунт.");
        if (target.Role == UserRole.Owner) return (false, "Недостаточно прав для этого пользователя.");
        await using var update = connection.CreateCommand();
        update.Transaction = (SqliteTransaction)transaction;
        update.CommandText = "UPDATE users SET is_blocked=$blocked WHERE id=$id; UPDATE sessions SET revoked_at=$now WHERE user_id=$id AND revoked_at IS NULL";
        update.Parameters.AddWithValue("$blocked", blocked ? 1 : 0);
        update.Parameters.AddWithValue("$id", targetId);
        update.Parameters.AddWithValue("$now", Now());
        await update.ExecuteNonQueryAsync(ct);
        await AddAuditAsync(connection, (SqliteTransaction)transaction, actorId, blocked ? "user.blocked" : "user.unblocked", targetId.ToString(), null, ct);
        await transaction.CommitAsync(ct);
        return (true, blocked ? "Пользователь заблокирован." : "Пользователь разблокирован.");
    }

    public async Task<(bool Success, string Message)> RevokeAllSessionsAsync(long actorId, long targetId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var transaction = await connection.BeginTransactionAsync(ct);
        var actor = await GetUserAsync(connection, (SqliteTransaction)transaction, actorId, ct);
        var target = await GetUserAsync(connection, (SqliteTransaction)transaction, targetId, ct);
        if (actor?.Role != UserRole.Owner) return (false, "Недостаточно прав.");
        if (target == null) return (false, "Пользователь не найден.");
        await using var revoke = connection.CreateCommand();
        revoke.Transaction = (SqliteTransaction)transaction;
        revoke.CommandText = "UPDATE sessions SET revoked_at=$now WHERE user_id=$target AND revoked_at IS NULL";
        revoke.Parameters.AddWithValue("$now", Now());
        revoke.Parameters.AddWithValue("$target", targetId);
        var count = await revoke.ExecuteNonQueryAsync(ct);
        await AddAuditAsync(connection, (SqliteTransaction)transaction, actorId, "user.sessions.revoked", targetId.ToString(), count.ToString(), ct);
        await transaction.CommitAsync(ct);
        return (true, $"Отозвано сессий: {count}.");
    }

    public async Task<AuthUser?> FindUserAsync(string key, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT id,telegram_id,display_name,role,is_blocked,is_beta_tester,created_at,last_login_at FROM users WHERE CAST(id AS TEXT)=$key OR CAST(telegram_id AS TEXT)=$key LIMIT 1";
        command.Parameters.AddWithValue("$key", key);
        await using var reader = await command.ExecuteReaderAsync(ct);
        if (!await reader.ReadAsync(ct)) return null;
        var user = ReadUser(reader);
        return user with { CustomRoles = await LoadCustomRoleNamesAsync(connection, null, user.Id, ct) };
    }

    public async Task<IReadOnlyList<AuditEvent>> ListAuditAsync(CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT id,actor_user_id,action,target,details,created_at FROM audit_events ORDER BY id DESC LIMIT 200";
        var result = new List<AuditEvent>();
        await using var reader = await command.ExecuteReaderAsync(ct);
        while (await reader.ReadAsync(ct)) result.Add(new AuditEvent(reader.GetInt64(0), reader.IsDBNull(1) ? null : reader.GetInt64(1), reader.GetString(2), reader.IsDBNull(3) ? null : reader.GetString(3), reader.IsDBNull(4) ? null : reader.GetString(4), DateTime.Parse(reader.GetString(5), null, System.Globalization.DateTimeStyles.RoundtripKind)));
        return result;
    }

    public async Task AddAuditAsync(long? actorId, string action, string? target = null, string? details = null, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await AddAuditAsync(connection, null, actorId, action, target, details, ct);
    }

    private static async Task AddAuditAsync(SqliteConnection connection, SqliteTransaction? transaction, long? actorId, string action, string? target, string? details, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "INSERT INTO audit_events(actor_user_id,action,target,details,created_at) VALUES($actor,$action,$target,$details,$now)";
        command.Parameters.AddWithValue("$actor", (object?)actorId ?? DBNull.Value);
        command.Parameters.AddWithValue("$action", action);
        command.Parameters.AddWithValue("$target", (object?)target ?? DBNull.Value);
        command.Parameters.AddWithValue("$details", (object?)details ?? DBNull.Value);
        command.Parameters.AddWithValue("$now", Now());
        await command.ExecuteNonQueryAsync(ct);
    }

    private async Task<SqliteConnection> OpenAsync(CancellationToken ct)
    {
        var connection = new SqliteConnection(_connectionString);
        await connection.OpenAsync(ct);
        return connection;
    }

    private static async Task<AuthUser?> GetUserAsync(SqliteConnection connection, SqliteTransaction? transaction, long id, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "SELECT id,telegram_id,display_name,role,is_blocked,is_beta_tester,created_at,last_login_at FROM users WHERE id=$id";
        command.Parameters.AddWithValue("$id", id);
        await using var reader = await command.ExecuteReaderAsync(ct);
        if (!await reader.ReadAsync(ct)) return null;
        var user = ReadUser(reader);
        // Кастомные роли для бейджей в клиенте: читаются тут же, чтобы каждый
        // показ пользователя был полным без отдельного вызова
        return user with { CustomRoles = await LoadCustomRoleNamesAsync(connection, transaction, id, ct) };
    }

    /// <summary>Имена кастомных ролей пользователя — для AuthUser.CustomRoles.</summary>
    private static async Task<IReadOnlyList<string>> LoadCustomRoleNamesAsync(SqliteConnection connection, SqliteTransaction? transaction, long userId, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "SELECT r.name FROM user_roles ur JOIN custom_roles r ON r.id=ur.role_id WHERE ur.user_id=$user ORDER BY r.name COLLATE NOCASE";
        command.Parameters.AddWithValue("$user", userId);
        var names = new List<string>();
        await using var reader = await command.ExecuteReaderAsync(ct);
        while (await reader.ReadAsync(ct)) names.Add(reader.GetString(0));
        return names;
    }

    private static AuthUser ReadUser(SqliteDataReader reader) => new(
        reader.GetInt64(0), reader.IsDBNull(1) ? null : reader.GetInt64(1), reader.GetString(2),
        Enum.Parse<UserRole>(reader.GetString(3)), reader.GetInt32(4) != 0,
        DateTime.Parse(reader.GetString(6), null, System.Globalization.DateTimeStyles.RoundtripKind),
        reader.IsDBNull(7) ? null : DateTime.Parse(reader.GetString(7), null, System.Globalization.DateTimeStyles.RoundtripKind))
    {
        IsBetaTester = BetaFlag(reader, 5)
    };

    /// <summary>
    /// is_beta_tester появился позже остальных колонок: старая база после
    /// ALTER содержит его, но при расширении запросов читатель может попасть
    /// на SELECT без колонки. NULL трактуется как «нет доступа» — так миграция
    /// не даёт никому бета-доступ по умолчанию.
    /// </summary>
    private static bool BetaFlag(SqliteDataReader reader, int ordinal) =>
        reader.FieldCount > ordinal && !reader.IsDBNull(ordinal) && reader.GetInt32(ordinal) != 0;

    private static string CleanDisplayName(string? value)
    {
        var name = new string((value ?? "Local user").Where(c => !char.IsControl(c)).Take(80).ToArray()).Trim();
        return string.IsNullOrWhiteSpace(name) ? "Local user" : name;
    }

    // ------------------------------------------------------------ RBAC: кастомные роли

    /// <summary>
    /// Все кастомные роли. Системные (User/VIP/Owner) сюда не входят — они
    /// живут в users.role и администрируются по-старому.
    /// </summary>
    public async Task<IReadOnlyList<CustomRole>> ListCustomRolesAsync(CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT id,name,permissions,created_at FROM custom_roles ORDER BY name COLLATE NOCASE";
        var result = new List<CustomRole>();
        await using var reader = await command.ExecuteReaderAsync(ct);
        while (await reader.ReadAsync(ct))
            result.Add(new CustomRole(reader.GetInt64(0), reader.GetString(1), ParsePermissions(reader.GetString(2)), DateTime.Parse(reader.GetString(3), null, System.Globalization.DateTimeStyles.RoundtripKind)));
        return result;
    }

    /// <summary>Роли конкретного пользователя с правами каждой.</summary>
    public async Task<IReadOnlyList<AssignedRole>> GetUserRolesAsync(long userId, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = """
            SELECT r.name, r.permissions, ur.granted_at
            FROM user_roles ur JOIN custom_roles r ON r.id = ur.role_id
            WHERE ur.user_id=$user ORDER BY r.name COLLATE NOCASE
            """;
        command.Parameters.AddWithValue("$user", userId);
        var result = new List<AssignedRole>();
        await using var reader = await command.ExecuteReaderAsync(ct);
        while (await reader.ReadAsync(ct))
            result.Add(new AssignedRole(reader.GetString(0), ParsePermissions(reader.GetString(1)), DateTime.Parse(reader.GetString(2), null, System.Globalization.DateTimeStyles.RoundtripKind)));
        return result;
    }

    /// <summary>
    /// Создание кастомной роли. Имя свободное, но защищено от путаницы с
    /// системными (user/vip/owner запрещены — иначе /role add давал бы
    /// двусмысленные команды) и от мусора. Права задаются позже командой
    /// /role permissions. Только Owner; аудит.
    /// </summary>
    public async Task<(bool Success, string Message, CustomRole? Role)> CreateCustomRoleAsync(long actorId, string name, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        var clean = CleanRoleName(name);
        if (clean == null) return (false, "Имя роли: 1–40 символов, буквы, цифры, дефис и подчёркивание.", null);
        if (IsSystemRoleName(clean)) return (false, "Это имя зарезервировано системной ролью (User, VIP, Owner).", null);

        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);
        if (!await IsOwnerAsync(connection, (SqliteTransaction)transaction, actorId, ct))
            return (false, "Только Owner может создавать роли.", null);

        try
        {
            await using var insert = connection.CreateCommand();
            insert.Transaction = transaction;
            insert.CommandText = "INSERT INTO custom_roles(name,permissions,created_at) VALUES($name,'',$now); SELECT last_insert_rowid();";
            insert.Parameters.AddWithValue("$name", clean);
            insert.Parameters.AddWithValue("$now", Now());
            var id = (long)(await insert.ExecuteScalarAsync(ct) ?? 0L);
            await AddAuditAsync(connection, transaction, actorId, "role.created", clean, null, ct);
            await transaction.CommitAsync(ct);
            return (true, $"Роль {clean} успешно создана.", new CustomRole(id, clean, Array.Empty<string>(), DateTime.UtcNow));
        }
        catch (SqliteException ex) when (ex.SqliteErrorCode == 19 /* SQLITE_CONSTRAINT */)
        {
            return (false, $"Роль {clean} уже существует.", null);
        }
    }

    /// <summary>
    /// Удаление кастомной роли вместе со всеми назначениями (ON DELETE
    /// CASCADE). Системные роли удалить нельзя. Только Owner; аудит.
    /// </summary>
    public async Task<(bool Success, string Message)> DeleteCustomRoleAsync(long actorId, string name, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        var clean = CleanRoleName(name);
        if (clean == null || IsSystemRoleName(clean)) return (false, "Такой роли не существует.");

        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);
        if (!await IsOwnerAsync(connection, transaction, actorId, ct))
            return (false, "Только Owner может удалять роли.");

        var id = await FindCustomRoleIdAsync(connection, transaction, clean, ct);
        if (id == null) return (false, $"Роль {clean} не найдена.");

        await using (var delete = connection.CreateCommand())
        {
            delete.Transaction = transaction;
            delete.CommandText = "DELETE FROM custom_roles WHERE id=$id";
            delete.Parameters.AddWithValue("$id", id);
            await delete.ExecuteNonQueryAsync(ct);
        }
        await AddAuditAsync(connection, transaction, actorId, "role.deleted", clean, null, ct);
        await transaction.CommitAsync(ct);
        return (true, $"Роль {clean} удалена вместе со всеми назначениями.");
    }

    /// <summary>
    /// Назначение кастомной роли пользователю. Несколько ролей одному
    /// пользователю допустимы. Дубликат — не ошибка, а понятный ответ.
    /// Только Owner; аудит.
    /// </summary>
    public async Task<(bool Success, string Message)> AssignRoleAsync(long actorId, long targetId, string roleName, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        var clean = CleanRoleName(roleName);
        if (clean == null) return (false, "Некорректное имя роли.");

        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);
        if (!await IsOwnerAsync(connection, transaction, actorId, ct))
            return (false, "Только Owner может выдавать роли.");

        var target = await GetUserAsync(connection, transaction, targetId, ct);
        if (target == null) return (false, "Пользователь не найден.");
        var roleId = await FindCustomRoleIdAsync(connection, transaction, clean, ct);
        if (roleId == null) return (false, $"Роль {clean} не найдена. Создайте её: /role create {clean}");

        await using (var check = connection.CreateCommand())
        {
            check.Transaction = transaction;
            check.CommandText = "SELECT COUNT(*) FROM user_roles WHERE user_id=$user AND role_id=$role";
            check.Parameters.AddWithValue("$user", targetId);
            check.Parameters.AddWithValue("$role", roleId);
            if ((long)(await check.ExecuteScalarAsync(ct) ?? 0L) > 0)
                return (false, $"У пользователя уже есть роль {clean}.");
        }

        await using (var insert = connection.CreateCommand())
        {
            insert.Transaction = transaction;
            insert.CommandText = "INSERT INTO user_roles(user_id,role_id,granted_by,granted_at) VALUES($user,$role,$actor,$now)";
            insert.Parameters.AddWithValue("$user", targetId);
            insert.Parameters.AddWithValue("$role", roleId);
            insert.Parameters.AddWithValue("$actor", (object?)actorId ?? DBNull.Value);
            insert.Parameters.AddWithValue("$now", Now());
            await insert.ExecuteNonQueryAsync(ct);
        }
        await AddAuditAsync(connection, transaction, actorId, "role.assigned", clean, target.Id.ToString(), ct);
        await transaction.CommitAsync(ct);
        return (true, $"Пользователю {target.DisplayName} успешно выдана роль {clean}.");
    }

    /// <summary>Снятие кастомной роли с пользователя. Только Owner; аудит.</summary>
    public async Task<(bool Success, string Message)> UnassignRoleAsync(long actorId, long targetId, string roleName, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        var clean = CleanRoleName(roleName);
        if (clean == null) return (false, "Некорректное имя роли.");

        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);
        if (!await IsOwnerAsync(connection, transaction, actorId, ct))
            return (false, "Только Owner может снимать роли.");

        var target = await GetUserAsync(connection, transaction, targetId, ct);
        if (target == null) return (false, "Пользователь не найден.");
        var roleId = await FindCustomRoleIdAsync(connection, transaction, clean, ct);
        if (roleId == null) return (false, $"Роль {clean} не найдена.");

        await using (var delete = connection.CreateCommand())
        {
            delete.Transaction = transaction;
            delete.CommandText = "DELETE FROM user_roles WHERE user_id=$user AND role_id=$role";
            delete.Parameters.AddWithValue("$user", targetId);
            delete.Parameters.AddWithValue("$role", roleId);
            if (await delete.ExecuteNonQueryAsync(ct) == 0)
                return (false, $"У пользователя нет роли {clean}.");
        }
        await AddAuditAsync(connection, transaction, actorId, "role.unassigned", clean, target.Id.ToString(), ct);
        await transaction.CommitAsync(ct);
        return (true, $"С пользователя {target.DisplayName} снята роль {clean}.");
    }

    /// <summary>
    /// Изменение прав кастомной роли: add или remove одного права.
    /// Имена прав свободные (владелец сам решает, что означает manage_users).
    /// Пустой список прав допустим — роль остаётся бейджем. Только Owner; аудит.
    /// </summary>
    public async Task<(bool Success, string Message)> ChangeRolePermissionAsync(long actorId, string roleName, string permission, bool grant, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        var cleanRole = CleanRoleName(roleName);
        var cleanPermission = CleanPermissionName(permission);
        if (cleanRole == null) return (false, "Некорректное имя роли.");
        if (cleanPermission == null) return (false, "Имя права: 1–64 символа, буквы, цифры, дефис и подчёркивание.");

        await using var connection = await OpenAsync(ct);
        await using var transaction = (SqliteTransaction)await connection.BeginTransactionAsync(ct);
        if (!await IsOwnerAsync(connection, transaction, actorId, ct))
            return (false, "Только Owner может управлять правами ролей.");

        var roleId = await FindCustomRoleIdAsync(connection, transaction, cleanRole, ct);
        if (roleId == null) return (false, $"Роль {cleanRole} не найдена.");

        var permissions = new List<string>();
        await using (var read = connection.CreateCommand())
        {
            read.Transaction = transaction;
            read.CommandText = "SELECT permissions FROM custom_roles WHERE id=$id";
            read.Parameters.AddWithValue("$id", roleId);
            var stored = (await read.ExecuteScalarAsync(ct) as string ?? "").Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            permissions.AddRange(stored);
        }

        if (grant)
        {
            if (permissions.Contains(cleanPermission, StringComparer.OrdinalIgnoreCase))
                return (false, $"У роли {cleanRole} уже есть право {cleanPermission}.");
            permissions.Add(cleanPermission);
        }
        else
        {
            if (!permissions.RemoveAll(p => string.Equals(p, cleanPermission, StringComparison.OrdinalIgnoreCase)).Equals(1))
                return (false, $"У роли {cleanRole} нет права {cleanPermission}.");
        }

        await using (var update = connection.CreateCommand())
        {
            update.Transaction = transaction;
            update.CommandText = "UPDATE custom_roles SET permissions=$permissions WHERE id=$id";
            update.Parameters.AddWithValue("$permissions", string.Join(",", permissions));
            update.Parameters.AddWithValue("$id", roleId);
            await update.ExecuteNonQueryAsync(ct);
        }
        await AddAuditAsync(connection, transaction, actorId, grant ? "role.permission.granted" : "role.permission.revoked", cleanRole, cleanPermission, ct);
        await transaction.CommitAsync(ct);
        return (true, grant
            ? $"Роли {cleanRole} выдано право {cleanPermission}."
            : $"С роли {cleanRole} снято право {cleanPermission}.");
    }

    /// <summary>
    /// Проверка права у пользователя: Owner всегда имеет всё (системная
    /// роль всемогуща и permissions её не ограничивают), кастомные роли
    /// проверяются по своим спискам. Бета-канал и админ-API проверяются
    /// отдельно — эта проверка только для функций бота.
    /// </summary>
    public async Task<bool> HasPermissionAsync(long userId, string permission, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        await using var connection = await OpenAsync(ct);
        var user = await GetUserAsync(connection, null, userId, ct);
        if (user == null) return false;
        if (user.Role == UserRole.Owner) return true;

        await using var command = connection.CreateCommand();
        command.CommandText = """
            SELECT COUNT(*) FROM user_roles ur
            JOIN custom_roles r ON r.id = ur.role_id
            WHERE ur.user_id=$user AND instr(',' || r.permissions || ',', ',' || $permission || ',') > 0
            """;
        command.Parameters.AddWithValue("$user", userId);
        command.Parameters.AddWithValue("$permission", permission);
        return (long)(await command.ExecuteScalarAsync(ct) ?? 0L) > 0;
    }

    /// <summary>Роли по имени — для команды /role user и подсказок.</summary>
    public async Task<CustomRole?> FindCustomRoleAsync(string name, CancellationToken ct = default)
    {
        await InitializeAsync(ct);
        var clean = CleanRoleName(name);
        if (clean == null) return null;
        await using var connection = await OpenAsync(ct);
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT id,name,permissions,created_at FROM custom_roles WHERE name=$name COLLATE NOCASE";
        command.Parameters.AddWithValue("$name", clean);
        await using var reader = await command.ExecuteReaderAsync(ct);
        return await reader.ReadAsync(ct)
            ? new CustomRole(reader.GetInt64(0), reader.GetString(1), ParsePermissions(reader.GetString(2)), DateTime.Parse(reader.GetString(3), null, System.Globalization.DateTimeStyles.RoundtripKind))
            : null;
    }

    private static async Task<bool> IsOwnerAsync(SqliteConnection connection, SqliteTransaction transaction, long actorId, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "SELECT role FROM users WHERE id=$id";
        command.Parameters.AddWithValue("$id", actorId);
        var role = await command.ExecuteScalarAsync(ct) as string;
        return role == UserRole.Owner.ToString();
    }

    private static async Task<long?> FindCustomRoleIdAsync(SqliteConnection connection, SqliteTransaction transaction, string name, CancellationToken ct)
    {
        await using var command = connection.CreateCommand();
        command.Transaction = transaction;
        command.CommandText = "SELECT id FROM custom_roles WHERE name=$name COLLATE NOCASE";
        command.Parameters.AddWithValue("$name", name);
        var value = await command.ExecuteScalarAsync(ct);
        return value is long id ? id : null;
    }

    /// <summary>Имя роли: 1–40 символов, буквы/цифры/дефис/подчёркивание.</summary>
    private static string? CleanRoleName(string? value)
    {
        var name = value?.Trim();
        if (string.IsNullOrWhiteSpace(name) || name.Length > 40) return null;
        return name.All(c => char.IsLetterOrDigit(c) || c is '-' or '_') ? name : null;
    }

    /// <summary>Имя права: строчными, 1–64 символа, буквы/цифры/дефис/подчёркивание.</summary>
    private static string? CleanPermissionName(string? value)
    {
        var name = value?.Trim().ToLowerInvariant();
        if (string.IsNullOrWhiteSpace(name) || name.Length > 64) return null;
        return name.All(c => char.IsLetterOrDigit(c) || c is '-' or '_') ? name : null;
    }

    private static bool IsSystemRoleName(string name) =>
        name.Equals("User", StringComparison.OrdinalIgnoreCase) ||
        name.Equals("VIP", StringComparison.OrdinalIgnoreCase) ||
        name.Equals("Owner", StringComparison.OrdinalIgnoreCase) ||
        name.Equals("Beta", StringComparison.OrdinalIgnoreCase) ||
        name.Equals("BetaTester", StringComparison.OrdinalIgnoreCase);

    private static IReadOnlyList<string> ParsePermissions(string stored) =>
        stored.Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);

    private static string Hash(string value) => Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(value)));
    private static string Now() => DateTime.UtcNow.ToString("O");
}

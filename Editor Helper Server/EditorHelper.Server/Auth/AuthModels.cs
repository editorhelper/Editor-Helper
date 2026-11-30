using System.Text.Json.Serialization;

namespace EditorHelper.Server.Auth;

/// <summary>
/// Системные роли: User (по умолчанию) и Owner (полный доступ, назначается только
/// по Telegram ID из конфигурации сервера). VIP упразднён (15.11.2026): значение
/// оставлено только ради старых баз и CHECK в схеме, при открытии базы все VIP
/// становятся User, назначить VIP нельзя. Бета — отдельный флаг IsBetaTester.
/// </summary>
[JsonConverter(typeof(JsonStringEnumConverter))]
public enum UserRole
{
    User,
    VIP,
    Owner
}

public sealed record AuthUser(long Id, long? TelegramId, string DisplayName, UserRole Role, bool IsBlocked, DateTime CreatedAt, DateTime? LastLoginAt)
{
    /// <summary>
    /// Разрешение на бета-канал обновлений. Выдаётся только Owner через
    /// ChangeBetaAccessAsync; сериализуется в JSON сессии, поэтому поле
    /// видит и клиент — но только как ответ сервера, сам себе его назначить
    /// он не может.
    /// </summary>
    public bool IsBetaTester { get; init; }

    /// <summary>
    /// Кастомные RBAC-роли пользователя (выдаются в Telegram-боте). Для
    /// клиента это только названия-бейджи: права проверяет сервер, поле
    /// информационное и самоназначению не поддаётся.
    /// </summary>
    public IReadOnlyList<string> CustomRoles { get; init; } = Array.Empty<string>();
}
public sealed record AuthSession(string Token, AuthUser User, DateTime ExpiresAt);
public sealed record TelegramAuthChallenge(string RequestId, string? Code, DateTime ExpiresAt)
{
    public long TelegramId { get; init; }
    public string? BotChatId { get; init; }
    public bool Declined { get; init; }
}

/// <summary>
/// Привязка аккаунта к устройству. DeviceIdHash — SHA-256 идентификатора
/// устройства: даже при утечке базы сопоставить запись с конкретным
/// устройством нельзя.
/// </summary>
public sealed record DeviceBinding(long UserId, string DeviceIdHash, string? DeviceLabel, DateTime BoundAt, DateTime LastSeenAt);

/// <summary>
/// Итог завершения Telegram-входа: сессия, либо конфликт привязки
/// (аккаунт уже привязан к другому устройству), либо отказ.
/// </summary>
public sealed record TelegramAuthOutcome(LoginResult? Session, DeviceBinding? Conflict)
{
    public static TelegramAuthOutcome Failed { get; } = new(null, null);

    /// <summary>Вход без идентификатора устройства: так входить нельзя никому.</summary>
    public bool DeviceRequired { get; init; }
    public static TelegramAuthOutcome NeedDevice { get; } = new(null, null) { DeviceRequired = true };
}

/// <summary>Итог проверки кода входа, который пользователь прислал боту.</summary>
public enum LoginCodeResult { Confirmed, WrongCode, Locked, NotFound }
public sealed record LoginStartResult(string RequestId, string Code, DateTime ExpiresAt, bool DevelopmentOnly);
public sealed record LoginResult(string Token, DateTime ExpiresAt, AuthUser User);
public sealed record AuditEvent(long Id, long? ActorUserId, string Action, string? Target, string? Details, DateTime CreatedAt);

/// <summary>
/// Пользовательская (кастомная) роль RBAC: произвольное имя и список прав.
/// Имена прав не ограничены словарём — владелец настраивает их сам; пустой
/// список прав делает роль просто бейджем. Системный уровень (UserRole)
/// остаётся отдельно: Owner по-прежнему назначается конфигурацией сервера.
/// </summary>
public sealed record CustomRole(long Id, string Name, IReadOnlyList<string> Permissions, DateTime CreatedAt);

/// <summary>Роль пользователя с её правами — результат /role user.</summary>
public sealed record AssignedRole(string Name, IReadOnlyList<string> Permissions, DateTime GrantedAt);

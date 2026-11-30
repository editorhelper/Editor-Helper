using System.Text;
using EditorHelper.Server.Api;
using EditorHelper.Server.Telegram;

namespace EditorHelper.Server.Auth;

public static class AuthEndpoints
{
    public static void MapAuthEndpoints(this WebApplication app)
    {
        var auth = app.MapGroup("/api/v1/auth");
        auth.MapPost("/dev/bootstrap-owner", async (DevelopmentBootstrapInput input, HttpContext context, IdentityStore store, ServerConfig config, IWebHostEnvironment environment, CancellationToken ct) =>
        {
            if (!environment.IsDevelopment() || !config.EnableDevelopmentLogin || !IsLoopback(context.Connection.RemoteIpAddress))
                return Results.NotFound();
            if (!LegacyAdminAllowed(context, config, environment)) return Results.Unauthorized();
            if (string.IsNullOrWhiteSpace(input.DisplayName)) return Results.UnprocessableEntity(new { message = "Укажите имя владельца." });
            var result = await store.BootstrapOwnerAsync(input.DisplayName, config.OwnerTelegramId, ct);
            return result.Created ? Results.Json(new { userId = result.UserId, message = "Owner создан. Удалите legacy-токен и сохраните его только в серверных секретах." }, statusCode: 201) : Results.Conflict(new { message = "Owner уже настроен." });
        });
        auth.MapPost("/telegram/start", async (TelegramLoginStart? input, HttpContext http, IdentityStore store, ServerConfig config, CancellationToken ct) =>
        {
            if (string.IsNullOrWhiteSpace(config.TelegramToken)) return Results.Json(new { message = "Telegram bot is not configured." }, statusCode: 503);

            // Вход всегда привязан к устройству, которое его начало. Без идентификатора устройства
            // (старая версия приложения, прямой запрос) вход не начинается
            var deviceId = CleanDeviceId(input?.DeviceId);
            if (deviceId == null)
                return Results.Json(new { message = "Эта версия Editor Helper не поддерживает безопасный вход. Обновите приложение." }, statusCode: 422);

            var challenge = await store.StartTelegramAuthAsync(
                TimeSpan.FromMinutes(5), DeviceIdentityHash(deviceId), input?.DeviceLabel, http.Connection.RemoteIpAddress?.ToString(), ct);
            return Results.Json(new { challenge.RequestId, challenge.ExpiresAt, botUsername = config.TelegramBotUsername });
        });

        // Состояние входа видит только устройство, которое его начало: заголовок X-Device-Id.
        // Чужой requestId без устройства выглядит как «истёк» и ничего о входе не раскрывает
        auth.MapGet("/telegram/status/{requestId}", async (string requestId, HttpContext http, IdentityStore store, CancellationToken ct) =>
        {
            var deviceId = CleanDeviceId(http.Request.Headers["X-Device-Id"].ToString());
            var state = deviceId == null ? null : await store.GetTelegramLoginStateAsync(requestId, DeviceIdentityHash(deviceId), ct);
            return state == null
                ? Results.Json(new { status = "expired" })
                : Results.Json(new { status = state.Status, number = state.Number, reason = state.Reason, expiresAt = state.ExpiresAt });
        });

        auth.MapPost("/telegram/complete", async (TelegramLoginComplete input, HttpContext http, IdentityStore store, ServerConfig config, TelegramClient telegram, CancellationToken ct) =>
        {
            // Идентификатор устройства обязателен: по нему сервер проверяет и привязку, и то,
            // что вход завершает именно то устройство, которое его начало. В базу попадает
            // только SHA-256 этого идентификатора
            var deviceId = CleanDeviceId(input.DeviceId);
            if (deviceId == null)
                return Results.Json(new { message = "Не удалось определить устройство. Обновите Editor Helper." }, statusCode: 422);
            var deviceHash = DeviceIdentityHash(deviceId);

            var confirmed = await store.GetConfirmedLoginAsync(input.RequestId, ct);
            if (confirmed == null || !IdentityStore.SameHash(confirmed.DeviceHash, deviceHash))
                return Results.Json(new { message = "Подтверждение не получено, истекло или уже использовано." }, statusCode: 401);

            // Второй замок: подписка проверяется ещё и здесь, на случай если её сняли после подтверждения
            // в боте. Бот уже отправил человеку просьбу подписаться, поэтому приложению тексты про
            // канал не отдаём вообще: оно показывает нейтральный статус
            if (!string.IsNullOrWhiteSpace(config.TelegramChannel))
            {
                TgChatMember membership;
                try { membership = await telegram.GetChatMemberStrictAsync(config.TelegramChannel, confirmed.TelegramId, ct); }
                catch (TelegramException) { return Results.Json(new { message = "Не удалось завершить вход. Повторите попытку через минуту." }, statusCode: 503); }
                if (!membership.HasActiveMembership) return Results.Json(new { message = "Вход не подтверждён. Завершите его в Telegram." }, statusCode: 401);
            }

            var outcome = await store.CompleteTelegramAuthAsync(input.RequestId, config.OwnerTelegramId, deviceHash, input.DeviceLabel, ct);
            var isOwnerAccount = config.OwnerTelegramId is { } ownerId && ownerId == confirmed.TelegramId;
            var where = $"IP {http.Connection.RemoteIpAddress}, устройство: {(string.IsNullOrWhiteSpace(input.DeviceLabel) ? "не указано" : new string(input.DeviceLabel.Where(c => !char.IsControl(c)).Take(60).ToArray()))}";

            if (outcome.DeviceRequired)
                return Results.Json(new { message = "Не удалось определить устройство. Обновите Editor Helper." }, statusCode: 422);

            if (outcome.Conflict != null)
            {
                if (isOwnerAccount) AlertOwner(telegram, confirmed.TelegramId, "🚫 Попытка входа в аккаунт владельца с другого устройства заблокирована.\n" + where, panicButton: true);
                return Results.Json(new
                {
                    message = "Аккаунт уже привязан к другому устройству. Отвяжите его через Telegram-бота («Мои устройства» → «Отвязать устройство»), затем войдите снова.",
                    boundAt = outcome.Conflict.BoundAt,
                    lastSeenAt = outcome.Conflict.LastSeenAt,
                    deviceLabel = outcome.Conflict.DeviceLabel
                }, statusCode: 409);
            }

            if (outcome.Session != null && outcome.Session.User.Role == UserRole.Owner)
                AlertOwner(telegram, confirmed.TelegramId, "🔐 Вход в админку Editor Helper.\n" + where + $"\nВремя (UTC): {DateTime.UtcNow:yyyy-MM-dd HH:mm}\nЕсли это были не вы, закройте все сессии кнопкой ниже.", panicButton: true);

            return outcome.Session == null ? Results.Json(new { message = "Сессия уже использована или истекла." }, statusCode: 401) : Results.Json(outcome.Session);
        });

        auth.MapPost("/telegram/cancel", async (TelegramLoginCancel input, IdentityStore store, CancellationToken ct) =>
        {
            // Отменить вход может только устройство, которое его начало
            var deviceId = CleanDeviceId(input.DeviceId);
            if (deviceId != null) await store.CancelTelegramChallengeAsync(input.RequestId, DeviceIdentityHash(deviceId), ct);
            return Results.NoContent();
        });
        auth.MapPost("/dev/start", async (DevelopmentLoginInput input, IdentityStore store, ServerConfig config, IWebHostEnvironment environment, CancellationToken ct) =>
        {
            if (!environment.IsDevelopment() || !config.EnableDevelopmentLogin)
                return Results.NotFound();
            if (string.IsNullOrWhiteSpace(input.DisplayName))
                return Results.UnprocessableEntity(new { message = "Укажите имя тестового пользователя." });
            var challenge = await store.StartDevelopmentLoginAsync(input.DisplayName, TimeSpan.FromMinutes(5), ct);
            return Results.Json(challenge);
        });
        auth.MapPost("/dev/complete", async (DevelopmentLoginComplete input, IdentityStore store, ServerConfig config, IWebHostEnvironment environment, CancellationToken ct) =>
        {
            if (!environment.IsDevelopment() || !config.EnableDevelopmentLogin)
                return Results.NotFound();
            var result = await store.CompleteDevelopmentLoginAsync(input.RequestId, input.Code, ct);
            return result == null ? Results.Json(new { message = "Код недействителен или уже использован." }, statusCode: 401) : Results.Json(result);
        });
        auth.MapGet("/session", async (HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            return session == null ? Results.Unauthorized() : Results.Json(session.User);
        });
        auth.MapPost("/logout", async (HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var token = BearerToken(context);
            if (token == null) return Results.Unauthorized();
            await store.RevokeSessionAsync(token, ct);
            return Results.NoContent();
        });

        var users = app.MapGroup("/admin/api/users");
        users.AddEndpointFilter((context, next) => RequireRoleAsync(context, next, store: null, UserRole.Owner));
        users.MapGet("", async (HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            if (session == null) return Results.Unauthorized();
            return Results.Json(await store.ListUsersAsync(context.Request.Query["q"].FirstOrDefault(), ct));
        });
        users.MapPut("/{id:long}/role", async (long id, ChangeRoleInput input, HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            if (session == null) return Results.Unauthorized();
            if (!Enum.TryParse<UserRole>(input.Role, true, out var role))
                return Results.UnprocessableEntity(new { message = "Неизвестная роль." });
            var result = await store.ChangeRoleAsync(session.User.Id, id, role, ct);
            return result.Success ? Results.Ok(new { message = result.Message }) : Results.Json(new { message = result.Message }, statusCode: 403);
        });

        // Бета-канал обновлений: выдача и отзыв доступа. Права проверяет
        // IdentityStore по сессии актора, UI-скрытие защитой не является
        users.MapPut("/{id:long}/beta", async (long id, BetaAccessInput input, HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            if (session == null) return Results.Unauthorized();
            var result = await store.ChangeBetaAccessAsync(session.User.Id, id, input.Allowed, ct);
            return result.Success
                ? Results.Ok(new { message = result.Message, allowed = input.Allowed })
                : Results.Json(new { message = result.Message }, statusCode: 403);
        });
        users.MapPut("/{id:long}/block", async (long id, BlockUserInput input, HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            if (session == null) return Results.Unauthorized();
            var result = await store.SetBlockedAsync(session.User.Id, id, input.Blocked, ct);
            return result.Success ? Results.Ok(new { message = result.Message }) : Results.Json(new { message = result.Message }, statusCode: 403);
        });

        var favorites = app.MapGroup("/api/v1/me/favorites");
        favorites.MapGet("", async (HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            return session == null ? Results.Unauthorized() : Results.Json(await store.GetFavoritesAsync(session.User.Id, ct));
        });
        favorites.MapPut("/{resourceId}", async (string resourceId, HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            if (session == null) return Results.Unauthorized();
            if (!ValidFavoriteId(resourceId)) return Results.UnprocessableEntity(new { message = "Недопустимый идентификатор избранного." });
            await store.AddFavoriteAsync(session.User.Id, resourceId, ct);
            return Results.NoContent();
        });
        favorites.MapDelete("/{resourceId}", async (string resourceId, HttpContext context, IdentityStore store, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            if (session == null) return Results.Unauthorized();
            if (!ValidFavoriteId(resourceId)) return Results.UnprocessableEntity(new { message = "Недопустимый идентификатор избранного." });
            await store.RemoveFavoriteAsync(session.User.Id, resourceId, ct);
            return Results.NoContent();
        });

        app.MapGet("/admin/api/audit", async (HttpContext context, IdentityStore store, ServerConfig config, CancellationToken ct) =>
        {
            var session = await CurrentSessionAsync(context, store, ct);
            if (session?.User.Role != UserRole.Owner && !LegacyAdminAllowed(context, config, app.Environment)) return Results.Unauthorized();
            return Results.Json(await store.ListAuditAsync(ct));
        });
    }

    /// <summary>
    /// Сообщение владельцу в Telegram о входе или попытке входа. Отправляется в фоне:
    /// недоступный Telegram не должен ломать вход. Кнопка закрывает все сессии владельца.
    /// </summary>
    private static void AlertOwner(TelegramClient telegram, long ownerTelegramId, string text, bool panicButton)
    {
        _ = Task.Run(async () =>
        {
            try
            {
                object? markup = panicButton
                    ? new { inline_keyboard = new[] { new[] { new { text = "🚨 Закрыть все мои сессии", callback_data = "ownerpanic" } } } }
                    : null;
                await telegram.SendMessageAsync(ownerTelegramId.ToString(), text, markup);
            }
            catch
            {
                // Оповещение не обязательно для входа
            }
        });
    }

    public static async Task<AuthSession?> CurrentSessionAsync(HttpContext context, IdentityStore store, CancellationToken ct)
    {
        var token = BearerToken(context);
        return token == null ? null : await store.AuthenticateAsync(token, ct);
    }

    public static string? BearerToken(HttpContext context)
    {
        var value = context.Request.Headers.Authorization.ToString();
        return value.StartsWith("Bearer ", StringComparison.OrdinalIgnoreCase) ? value[7..].Trim() : null;
    }

    public static bool LegacyAdminAllowed(HttpContext context, ServerConfig config, IWebHostEnvironment environment) =>
        environment.IsDevelopment() && config.AllowLegacyAdminToken && AdminAuth.IsValid(context, config);

    public static async ValueTask<object?> RequireRoleAsync(EndpointFilterInvocationContext context, EndpointFilterDelegate next, IdentityStore? store, UserRole minimum)
    {
        var http = context.HttpContext;
        var requiredStore = store ?? http.RequestServices.GetRequiredService<IdentityStore>();
        var config = http.RequestServices.GetRequiredService<ServerConfig>();
        var environment = http.RequestServices.GetRequiredService<IWebHostEnvironment>();
        var session = await CurrentSessionAsync(http, requiredStore, http.RequestAborted);
        if (session != null && HasMinimumRole(session.User.Role, minimum))
        {
            var result = await next(context);
            if (http.Request.Method is not "GET" and not "HEAD")
                await requiredStore.AddAuditAsync(session.User.Id, $"admin.{http.Request.Method.ToLowerInvariant()}", http.Request.Path, null, http.RequestAborted);
            return result;
        }
        if (session == null && LegacyAdminAllowed(http, config, environment)) return await next(context);
        return Results.Json(new { message = "Требуется соответствующая роль." }, statusCode: session == null ? 401 : 403);
    }

    private static bool ValidFavoriteId(string value) => value.Length is > 0 and <= 160 && value.All(c => char.IsLetterOrDigit(c) || c is '-' or '_' or '.');

    /// <summary>
    /// DeviceId от клиента: base64url или hex, 16–64 байта энтропии.
    /// Пустое значение допустимо (клиент без привязки), мусор — нет:
    /// иначе «идентификатором» стал бы любой повторяющийся мусор.
    /// </summary>
    private static string? CleanDeviceId(string? value)
    {
        if (string.IsNullOrWhiteSpace(value)) return null;
        var id = value.Trim();
        if (id.Length is < 16 or > 128) return null;
        return id.All(c => char.IsAsciiLetterOrDigit(c) || c is '-' or '_' or '.') ? id : null;
    }

    /// <summary>В базе хранится только SHA-256 идентификатора устройства.</summary>
    private static string DeviceIdentityHash(string deviceId) =>
        Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(Encoding.UTF8.GetBytes(deviceId)));

    private static bool IsLoopback(System.Net.IPAddress? address) => address != null && System.Net.IPAddress.IsLoopback(address);

    private static bool HasMinimumRole(UserRole actual, UserRole minimum) =>
        minimum == UserRole.Owner ? actual == UserRole.Owner : actual != UserRole.User;
}

public sealed class TelegramLoginComplete { public string RequestId { get; set; } = ""; public string? DeviceId { get; set; } public string? DeviceLabel { get; set; } }
public sealed class TelegramLoginStart { public string? DeviceId { get; set; } public string? DeviceLabel { get; set; } }
public sealed class TelegramLoginCancel { public string RequestId { get; set; } = ""; public string? DeviceId { get; set; } }
public sealed class DevelopmentBootstrapInput { public string DisplayName { get; set; } = ""; public long? TelegramId { get; set; } }
public sealed class DevelopmentLoginInput { public string DisplayName { get; set; } = ""; }
public sealed class DevelopmentLoginComplete { public string RequestId { get; set; } = ""; public string Code { get; set; } = ""; }
public sealed class ChangeRoleInput { public string Role { get; set; } = ""; }
public sealed class BlockUserInput { public bool Blocked { get; set; } }
public sealed class BetaAccessInput { public bool Allowed { get; set; } }

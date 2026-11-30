using EditorHelper.Server.Auth;

namespace EditorHelper.Server.Api;

/// <summary>
/// Ограничение частоты запросов по адресу клиента.
///
/// Пределы зависят от назначения маршрута. Строже всего завершение входа, где
/// подбираются одноразовые коды. Опрос статуса мягче: клиент штатно спрашивает
/// его раз в две секунды. Скачивание файлов каталога и обложек не ограничивается:
/// прервать загрузку архива на середине хуже, чем дать докачать. А вот обновления
/// ограничены, потому что каждый такой запрос ходит в GitHub и стоит дорого.
/// </summary>
public static class RateLimitingMiddleware
{
    public static IApplicationBuilder UseRateLimiting(this WebApplication app) =>
        app.UseMiddleware<RateLimitingFilter>();

    private sealed class RateLimitingFilter
    {
        private readonly RequestDelegate _next;

        public RateLimitingFilter(RequestDelegate next) => _next = next;

        public async Task Invoke(HttpContext context, RateLimiter limiter, ServerConfig config)
        {
            var path = context.Request.Path.Value ?? "";

            if (IsBulkTransfer(path))
            {
                await _next(context);
                return;
            }

            var tier = Classify(path);

            // Счётчик свой на каждый тип маршрута. Раньше он был один на адрес, а порог
            // проверялся у каждого типа свой: каталог и опрос статуса входа засчитывались
            // в строгий лимит входа (20 в минуту), и первая же попытка входа получала 429.
            var ip = $"ip:{tier}:" + (context.Connection.RemoteIpAddress?.ToString() ?? "unknown");
            var limit = LimitFor(tier, config);
            var sessionTier = tier is Tier.Owner or Tier.Updates;

            // Лимит по адресу есть всегда. Ключ из Bearer-токена его не заменяет:
            // токен задаёт клиент, и перебор случайных значений давал бы новое
            // ведро на каждый запрос.
            var decision = limiter.Allow(ip, sessionTier ? limit * 5 : limit);

            // Админка и обновления работают под сессией, а за одним NAT сидят разные
            // люди, поэтому поверх адреса считаем ещё и по сессии
            if (decision.Allowed && sessionTier)
            {
                var token = AuthEndpoints.BearerToken(context);
                if (!string.IsNullOrWhiteSpace(token))
                    decision = limiter.Allow($"session:{tier}:" + token, limit);
            }

            limiter.CleanupExpired();

            if (!decision.Allowed)
            {
                context.Response.Headers.RetryAfter = decision.RetryAfterSeconds.ToString();
                context.Response.StatusCode = StatusCodes.Status429TooManyRequests;
                await context.Response.WriteAsJsonAsync(new
                {
                    message = "Слишком много запросов. Повторите попытку через несколько секунд."
                });
                return;
            }

            context.Response.Headers["X-RateLimit-Remaining"] = decision.Remaining.ToString();
            await _next(context);
        }

        // Файлы каталога и обложки. Загрузка баннера (POST в админке) сюда не попадает
        private static bool IsBulkTransfer(string path) =>
            path.StartsWith("/api/v1/resources/", StringComparison.OrdinalIgnoreCase) &&
            (path.EndsWith("/download", StringComparison.OrdinalIgnoreCase) ||
             path.Contains("/files/", StringComparison.OrdinalIgnoreCase) ||
             path.EndsWith("/banner", StringComparison.OrdinalIgnoreCase));

        private enum Tier { Public, AuthCompletion, AuthPolling, Owner, Updates }

        private static Tier Classify(string path)
        {
            if (path.StartsWith("/api/v1/auth", StringComparison.OrdinalIgnoreCase))
            {
                // Завершение входа принимает одноразовый код: подбирать его должно быть дорого
                // /start пишет в базу и дёргает бота: тоже под жёсткий лимит
                return path.EndsWith("/complete", StringComparison.OrdinalIgnoreCase) ||
                       path.EndsWith("/start", StringComparison.OrdinalIgnoreCase) ||
                       path.EndsWith("/logout", StringComparison.OrdinalIgnoreCase)
                    ? Tier.AuthCompletion
                    : Tier.AuthPolling;
            }

            if (path.StartsWith("/api/v1/updates", StringComparison.OrdinalIgnoreCase)) return Tier.Updates;

            return path.StartsWith("/admin/api", StringComparison.OrdinalIgnoreCase)
                ? Tier.Owner
                : Tier.Public;
        }

        private static int LimitFor(Tier tier, ServerConfig config) => tier switch
        {
            Tier.AuthCompletion => config.AuthRateLimitPerMinute,
            Tier.Owner => config.OwnerRateLimitPerMinute,
            Tier.Updates => config.UpdateRateLimitPerMinute,
            _ => config.RateLimitPerMinute
        };
    }
}

/// <summary>
/// Потолки размера тела запроса. Работают всегда, включён ли rate limiting или
/// нет. Kestrel режет тело по общему потолку (см. ServerHost), а здесь он
/// уточняется по маршруту: JSON-форма не принимает тело размером с архив.
/// </summary>
public static class BodySizeLimitMiddleware
{
    public static IApplicationBuilder UseBodySizeLimits(this WebApplication app) =>
        app.Use(async (context, next) =>
        {
            Apply(context);
            await next();
        });

    internal static void Apply(HttpContext context)
    {
        if (HttpMethods.IsGet(context.Request.Method) || HttpMethods.IsHead(context.Request.Method))
            return;

        var feature = context.Features.Get<Microsoft.AspNetCore.Http.Features.IHttpMaxRequestBodySizeFeature>();
        if (feature == null || feature.IsReadOnly) return;

        var path = context.Request.Path.Value ?? "";
        long? limit = null;

        if (path.EndsWith("/files/upload", StringComparison.OrdinalIgnoreCase))
            limit = UploadLimits.MaxRequestBodyBytes;
        else if (path.EndsWith("/telegram/upload", StringComparison.OrdinalIgnoreCase))
            limit = UploadLimits.TelegramBytes + UploadLimits.MultipartOverheadBytes;
        else if (path.EndsWith("/banner", StringComparison.OrdinalIgnoreCase))
            limit = UploadLimits.BannerBytes + UploadLimits.MultipartOverheadBytes;
        else if (path.StartsWith("/admin/api", StringComparison.OrdinalIgnoreCase) ||
                 path.StartsWith("/api/v1/", StringComparison.OrdinalIgnoreCase))
            limit = UploadLimits.JsonBodyBytes;

        if (limit != null) feature.MaxRequestBodySize = limit;
    }
}

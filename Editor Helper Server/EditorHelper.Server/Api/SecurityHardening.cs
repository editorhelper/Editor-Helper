using System.Net;
using System.Security.Cryptography;

namespace EditorHelper.Server.Api;

/// <summary>
/// Защитные слои вокруг админки и API: заголовки безопасности, CSP для страницы
/// админки, ограничение админки по сети.
/// </summary>
public static class SecurityHardening
{
    // ------------------------------------------------------------- заголовки

    public static IApplicationBuilder UseSecurityHeaders(this WebApplication app) =>
        app.Use(async (context, next) =>
        {
            context.Response.OnStarting(() =>
            {
                var h = context.Response.Headers;
                var path = context.Request.Path.Value ?? "";

                h["X-Content-Type-Options"] = "nosniff";
                h["Referrer-Policy"] = "no-referrer";
                h["X-Frame-Options"] = "DENY";
                h["Cross-Origin-Opener-Policy"] = "same-origin";
                h["Cross-Origin-Resource-Policy"] = "same-origin";
                h["Permissions-Policy"] = "camera=(), microphone=(), geolocation=(), payment=()";

                // API отдаёт только JSON и файлы: страницам из него делать нечего
                if (!h.ContainsKey("Content-Security-Policy"))
                    h["Content-Security-Policy"] = "default-src 'none'; frame-ancestors 'none'; base-uri 'none'";

                // HSTS только по HTTPS (за прокси схема приходит из X-Forwarded-Proto)
                if (context.Request.IsHttps)
                    h["Strict-Transport-Security"] = "max-age=31536000; includeSubDomains";

                // Админка, вход, сессии и обновления не должны оседать в кэше браузера или прокси
                if (!h.ContainsKey("Cache-Control") &&
                    (path.StartsWith("/admin", StringComparison.OrdinalIgnoreCase) ||
                     path.StartsWith("/api/v1/auth", StringComparison.OrdinalIgnoreCase) ||
                     path.StartsWith("/api/v1/me", StringComparison.OrdinalIgnoreCase) ||
                     path.StartsWith("/api/v1/updates", StringComparison.OrdinalIgnoreCase)))
                    h["Cache-Control"] = "no-store";

                return Task.CompletedTask;
            });

            await next();
        });

    // ------------------------------------------------------------- админка по сети

    /// <summary>
    /// Если задан список сетей (EDITORHELPER_ADMIN_ALLOWED_IPS), страница и API
    /// админки открываются только с них. Остальным отвечаем 404, а не 403: незачем
    /// подсказывать, что там что-то есть. Украденная сессия владельца с чужого
    /// адреса тоже не заработает.
    /// </summary>
    public static IApplicationBuilder UseAdminNetworkRestriction(this WebApplication app, ServerConfig config)
    {
        var rules = config.AdminAllowedNetworks.Select(IpRule.Parse).ToList();
        if (rules.Count == 0) return app;

        var logger = app.Services.GetRequiredService<ILoggerFactory>().CreateLogger("AdminNetwork");

        return app.Use(async (context, next) =>
        {
            var path = context.Request.Path.Value ?? "";
            if (path.Equals("/admin", StringComparison.OrdinalIgnoreCase) ||
                path.StartsWith("/admin/", StringComparison.OrdinalIgnoreCase))
            {
                var ip = context.Connection.RemoteIpAddress;
                if (ip == null || !rules.Any(r => r.Contains(ip)))
                {
                    logger.LogWarning("Admin request from a disallowed address {Ip}: {Method} {Path}",
                        ip?.ToString() ?? "unknown", context.Request.Method, path);
                    context.Response.StatusCode = StatusCodes.Status404NotFound;
                    return;
                }
            }
            await next();
        });
    }

    // ------------------------------------------------------------- страница админки

    /// <summary>
    /// Страница админки отдаётся с CSP на nonce: выполняется только свой скрипт,
    /// подгруженный код и инлайновые обработчики из внедрённой разметки не запустятся.
    /// Если в данные карточки каким-то образом попадёт разметка, XSS не получит
    /// доступа к сессии владельца.
    /// </summary>
    public static void MapAdminPage(this WebApplication app)
    {
        var file = Path.Combine(AppContext.BaseDirectory, "wwwroot", "index.html");
        if (!File.Exists(file)) return;

        var html = File.ReadAllText(file);

        IResult Page(HttpContext context)
        {
            var nonce = Convert.ToBase64String(RandomNumberGenerator.GetBytes(18));
            var body = html.Replace("<script>", $"<script nonce=\"{nonce}\">");

            context.Response.Headers["Content-Security-Policy"] =
                $"default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; " +
                "img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
            return Results.Content(body, "text/html; charset=utf-8");
        }

        app.MapGet("/admin", Page);
        app.MapGet("/admin/index.html", Page);
    }
}

/// <summary>Адрес или сеть в виде "203.0.113.5" или "10.0.0.0/8" (IPv4 и IPv6).</summary>
public sealed class IpRule
{
    private readonly byte[] _network;
    private readonly int _prefixBits;

    private IpRule(byte[] network, int prefixBits)
    {
        _network = network;
        _prefixBits = prefixBits;
    }

    public static IpRule Parse(string text)
    {
        var value = text.Trim();
        var slash = value.IndexOf('/');
        var addressText = slash >= 0 ? value[..slash] : value;

        if (!IPAddress.TryParse(addressText, out var address))
            throw new FormatException($"Не удалось разобрать адрес в EDITORHELPER_ADMIN_ALLOWED_IPS: \"{text}\".");

        if (address.IsIPv4MappedToIPv6) address = address.MapToIPv4();
        var bytes = address.GetAddressBytes();

        var bits = bytes.Length * 8;
        if (slash >= 0 && (!int.TryParse(value[(slash + 1)..], out bits) || bits < 0 || bits > bytes.Length * 8))
            throw new FormatException($"Неверная длина сети в EDITORHELPER_ADMIN_ALLOWED_IPS: \"{text}\".");

        return new IpRule(bytes, bits);
    }

    public bool Contains(IPAddress address)
    {
        if (address.IsIPv4MappedToIPv6) address = address.MapToIPv4();
        var bytes = address.GetAddressBytes();
        if (bytes.Length != _network.Length) return false;

        var fullBytes = _prefixBits / 8;
        for (var i = 0; i < fullBytes; i++)
            if (bytes[i] != _network[i]) return false;

        var rest = _prefixBits % 8;
        if (rest == 0) return true;

        var mask = (byte)(0xFF << (8 - rest));
        return (bytes[fullBytes] & mask) == (_network[fullBytes] & mask);
    }
}

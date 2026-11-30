using System.Collections.Concurrent;
using System.Net.Http.Json;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using EditorHelper.Server.Api;
using EditorHelper.Server.Auth;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Защита от угона сервера и админки: заголовки и CSP, ограничение админки по сети,
/// вход по коду, привязка устройства владельца, оповещения, кнопка «закрыть все сессии».
/// </summary>
public static partial class Program
{
    private const long OwnerTg = 777;

    private static async Task<RunningServer> StartPlainServerAsync(Action<ServerConfig>? tweak = null, string? existingDataDir = null, Action<IServiceCollection>? services = null)
    {
        var dataDir = existingDataDir ?? NewTempDir();
        var port = FakeTelegram.GetFreePort();
        var config = new ServerConfig
        {
            DataDir = dataDir,
            ListenAddress = "127.0.0.1",
            Port = port,
            AdminToken = "admin-" + Guid.NewGuid().ToString("N"),
            PollTimeoutSeconds = 2,
            EnableDevelopmentLogin = true,
            AllowLegacyAdminToken = true,
            TelegramToken = "",
            EnableRateLimiting = false,
            UpdateCacheSeconds = 0,
            OwnerTelegramId = OwnerTg
        };
        tweak?.Invoke(config);

        // EH_TEST_LOG=1 включает вывод логов сервера: пригодится при разборе падений
        var logging = Environment.GetEnvironmentVariable("EH_TEST_LOG") == "1"
            ? (Action<ILoggingBuilder>)(l => l.AddSimpleConsole(o => o.SingleLine = true))
            : null;
        var app = ServerHost.Create(Array.Empty<string>(), config, logging, services);
        app.Environment.EnvironmentName = "Development";
        await app.StartAsync();
        return new RunningServer { App = app, BaseUrl = $"http://127.0.0.1:{port}", AdminToken = config.AdminToken, DataDir = dataDir };
    }

    // Сессия настоящего владельца: Telegram-ID из конфигурации, устройство привязано
    private static async Task<LoginResult> OwnerSessionAsync(IdentityStore store)
    {
        var outcome = await LoginFlow.LoginAsync(store, OwnerTg, "owner-session-device-hash", OwnerTg, "Test");
        return outcome.Session ?? throw new InvalidOperationException("owner session was not created");
    }

    private static async Task<HttpResponseMessage> RawGetAsync(string url, params (string Name, string Value)[] headers)
    {
        using var http = new HttpClient { Timeout = TimeSpan.FromSeconds(20) };
        using var request = new HttpRequestMessage(HttpMethod.Get, url);
        foreach (var (name, value) in headers) request.Headers.TryAddWithoutValidation(name, value);
        return await http.SendAsync(request);
    }

    // ------------------------------------------------------------- заголовки и CSP

    private static async Task TestSecurityHeadersAsync()
    {
        Section("Security headers and admin page CSP");

        await using var server = await StartPlainServerAsync();

        using var health = await RawGetAsync(server.BaseUrl + "/api/v1/health");
        Check("nosniff on API responses", health.Headers.TryGetValues("X-Content-Type-Options", out var nosniff) && nosniff.Contains("nosniff"));
        Check("framing is denied", health.Headers.TryGetValues("X-Frame-Options", out var frame) && frame.Contains("DENY"));
        Check("referrer is not leaked", health.Headers.TryGetValues("Referrer-Policy", out var referrer) && referrer.Contains("no-referrer"));
        Check("API responses get a closed CSP",
            health.Headers.TryGetValues("Content-Security-Policy", out var apiCsp) && apiCsp.First().Contains("default-src 'none'"));
        Check("no HSTS over plain http", !health.Headers.Contains("Strict-Transport-Security"));

        using var session = await RawGetAsync(server.BaseUrl + "/api/v1/auth/session");
        Check("auth responses are not cached", session.Headers.CacheControl?.NoStore == true);

        using var page = await RawGetAsync(server.BaseUrl + "/admin");
        var html = await page.Content.ReadAsStringAsync();
        Check("admin page is served", page.IsSuccessStatusCode && html.Contains("Editor Helper"), page.StatusCode.ToString());
        Check("admin page is not cached", page.Headers.CacheControl?.NoStore == true);

        var csp = page.Headers.GetValues("Content-Security-Policy").First();
        var nonce = Regex.Match(csp, "script-src 'nonce-([^']+)'").Groups[1].Value;
        Check("script policy is a nonce", nonce.Length >= 16, csp);
        Check("script policy has no unsafe-inline or eval", !Regex.IsMatch(csp, "script-src[^;]*('unsafe-inline'|'unsafe-eval')"), csp);
        Check("page cannot be framed or post forms elsewhere", csp.Contains("frame-ancestors 'none'") && csp.Contains("form-action 'none'"));
        Check("connections only to the same origin", csp.Contains("connect-src 'self'"));
        Check("the page's script carries the nonce", html.Contains($"<script nonce=\"{nonce}\">"));
        Check("no script runs without the nonce", !Regex.IsMatch(html, "<script(?![^>]*nonce)[^>]*>"));
        Check("no inline event handlers remain", !Regex.IsMatch(html, "\\son(click|change|submit|input|load|error)\\s*="));

        using var second = await RawGetAsync(server.BaseUrl + "/admin/");
        var nonce2 = Regex.Match(second.Headers.GetValues("Content-Security-Policy").First(), "'nonce-([^']+)'").Groups[1].Value;
        Check("every response gets a fresh nonce", nonce2.Length >= 16 && nonce2 != nonce);

        using var index = await RawGetAsync(server.BaseUrl + "/admin/index.html");
        Check("/admin/index.html is served the same way", index.IsSuccessStatusCode && index.Headers.Contains("Content-Security-Policy"));

        using var stray = await RawGetAsync(server.BaseUrl + "/admin/appsettings.json");
        Check("nothing else is served under /admin", stray.StatusCode == System.Net.HttpStatusCode.NotFound);

        // За прокси: схема приходит из X-Forwarded-Proto, HSTS включается только для https
        await using var proxied = await StartPlainServerAsync(c => c.BehindProxy = true);
        using var secure = await RawGetAsync(proxied.BaseUrl + "/api/v1/health", ("X-Forwarded-Proto", "https"));
        Check("HSTS is sent when the proxy says https", secure.Headers.TryGetValues("Strict-Transport-Security", out var hsts) && hsts.First().Contains("max-age="));
        using var plain = await RawGetAsync(proxied.BaseUrl + "/api/v1/health", ("X-Forwarded-Proto", "http"));
        Check("no HSTS when the proxy says http", !plain.Headers.Contains("Strict-Transport-Security"));
    }

    // ------------------------------------------------------------- админка по сети

    private static async Task TestAdminNetworkRestrictionAsync()
    {
        Section("Admin is limited to allowed networks");

        Check("single address matches itself", IpRule.Parse("203.0.113.5").Contains(System.Net.IPAddress.Parse("203.0.113.5")));
        Check("single address does not match a neighbour", !IpRule.Parse("203.0.113.5").Contains(System.Net.IPAddress.Parse("203.0.113.6")));
        Check("/8 network matches inside", IpRule.Parse("10.0.0.0/8").Contains(System.Net.IPAddress.Parse("10.200.3.4")));
        Check("/8 network rejects outside", !IpRule.Parse("10.0.0.0/8").Contains(System.Net.IPAddress.Parse("11.0.0.1")));
        Check("non byte-aligned /20 matches its last address", IpRule.Parse("198.51.96.0/20").Contains(System.Net.IPAddress.Parse("198.51.111.255")));
        Check("non byte-aligned /20 rejects the next block", !IpRule.Parse("198.51.96.0/20").Contains(System.Net.IPAddress.Parse("198.51.112.0")));
        Check("ipv6 network matches", IpRule.Parse("2001:db8::/32").Contains(System.Net.IPAddress.Parse("2001:db8:1::5")));
        Check("ipv6 network rejects outside", !IpRule.Parse("2001:db8::/32").Contains(System.Net.IPAddress.Parse("2001:db9::1")));
        Check("ipv4-mapped client matches an ipv4 rule", IpRule.Parse("203.0.113.0/24").Contains(System.Net.IPAddress.Parse("::ffff:203.0.113.9")));
        Check("ipv4 rule never matches ipv6", !IpRule.Parse("0.0.0.0/0").Contains(System.Net.IPAddress.Parse("2001:db8::1")));
        Check("/0 matches everything of its family", IpRule.Parse("0.0.0.0/0").Contains(System.Net.IPAddress.Parse("8.8.8.8")));

        foreach (var bad in new[] { "not-an-ip", "10.0.0.0/33", "10.0.0.0/x", "" })
        {
            var rejected = false;
            try { IpRule.Parse(bad); } catch (FormatException) { rejected = true; }
            Check($"bad rule \"{bad}\" is refused at startup", rejected);
        }

        await using var server = await StartPlainServerAsync(c =>
        {
            c.BehindProxy = true;
            c.AdminAllowedNetworks = new List<string> { "203.0.113.0/24" };
        });
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var owner = await OwnerSessionAsync(store);

        async Task<int> Status(string path, string ip, bool withToken)
        {
            var headers = new List<(string, string)> { ("X-Forwarded-For", ip) };
            if (withToken) headers.Add(("Authorization", "Bearer " + owner.Token));
            using var r = await RawGetAsync(server.BaseUrl + path, headers.ToArray());
            return (int)r.StatusCode;
        }

        Check("admin page opens from an allowed address", await Status("/admin", "203.0.113.9", false) == 200);
        Check("admin page is a 404 from anywhere else", await Status("/admin", "198.51.100.7", false) == 404);
        Check("admin API works from an allowed address with the owner token", await Status("/admin/api/resources", "203.0.113.9", true) == 200);
        Check("a stolen owner token is useless from another address", await Status("/admin/api/resources", "198.51.100.7", true) == 404);
        Check("the audit endpoint is closed too", await Status("/admin/api/audit", "198.51.100.7", true) == 404);
        Check("the public API is not affected", await Status("/api/v1/health", "198.51.100.7", false) == 200);
        Check("login endpoints are not affected (owner must be able to sign in)", await Status("/api/v1/auth/session", "198.51.100.7", false) == 401);

        // Без списка ограничения нет
        await using var open = await StartPlainServerAsync();
        using var anyone = await RawGetAsync(open.BaseUrl + "/admin");
        Check("without a list the page is open to everyone", anyone.IsSuccessStatusCode);
    }

    // ------------------------------------------------------------- конфигурация

    private static void TestUnsafeConfigurationRefused()
    {
        Section("Unsafe configuration is refused");

        var dev = new ServerConfig { EnableDevelopmentLogin = true, ListenAddress = "127.0.0.1" };
        Check("dev login on a production server is refused", dev.SecurityProblems(isDevelopment: false).Any(p => p.Contains("ENABLE_DEV_LOGIN")));
        Check("dev login on localhost in development is fine", dev.SecurityProblems(isDevelopment: true).Count == 0);

        var open = new ServerConfig { EnableDevelopmentLogin = true, ListenAddress = "0.0.0.0" };
        Check("dev login on a server open to the network is refused even in development", open.SecurityProblems(isDevelopment: true).Count == 1);

        var lan = new ServerConfig { EnableDevelopmentLogin = true, ListenAddress = "192.168.1.10" };
        Check("dev login on a LAN address is refused", lan.SecurityProblems(isDevelopment: true).Count == 1);

        var legacy = new ServerConfig { AllowLegacyAdminToken = true };
        Check("the static admin token is refused in production", legacy.SecurityProblems(isDevelopment: false).Any(p => p.Contains("LEGACY_ADMIN_TOKEN")));
        Check("the static admin token is allowed in development", legacy.SecurityProblems(isDevelopment: true).Count == 0);

        Check("a clean production config has no problems", new ServerConfig { ListenAddress = "0.0.0.0" }.SecurityProblems(isDevelopment: false).Count == 0);
        Check("the secure defaults are on", new ServerConfig().OwnerRequiresDevice && new ServerConfig().OwnerSessionHours == 4);
    }
}

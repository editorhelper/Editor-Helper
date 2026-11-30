using System.Collections.Concurrent;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Reflection;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using EditorHelper.Services;

namespace EditorHelper.Tests;

/// <summary>Запрос, принятый фейковым сервером входа.</summary>
internal sealed record LoginRequest(string Method, string Path, Dictionary<string, string> Headers, string Body);

/// <summary>
/// Фейковый сервер входа на loopback: принимает запросы с телом, записывает заголовки и тело и
/// отвечает тем, что вернёт Handler. Нужен, чтобы проверить, что именно клиент отправляет и как
/// разбирает ответы сервера.
/// </summary>
internal sealed class FakeLoginServer : IDisposable
{
    private readonly TcpListener _listener;
    private readonly CancellationTokenSource _cts = new();

    public string BaseUrl { get; }
    public ConcurrentQueue<LoginRequest> Requests { get; } = new();
    public Func<LoginRequest, (int Status, string Json)> Handler { get; set; } = _ => (404, "{}");

    public FakeLoginServer()
    {
        _listener = new TcpListener(IPAddress.Loopback, 0);
        _listener.Start();
        BaseUrl = $"http://127.0.0.1:{((IPEndPoint)_listener.LocalEndpoint).Port}";

        _ = Task.Run(async () =>
        {
            while (!_cts.IsCancellationRequested)
            {
                TcpClient client;
                try { client = await _listener.AcceptTcpClientAsync(_cts.Token); }
                catch { return; }

                _ = Task.Run(async () =>
                {
                    try
                    {
                        await using var stream = client.GetStream();
                        await ServeAsync(stream);
                    }
                    catch { }
                    finally { client.Dispose(); }
                });
            }
        });
    }

    public LoginRequest? Last(string pathContains) => Requests.LastOrDefault(r => r.Path.Contains(pathContains));

    private async Task ServeAsync(NetworkStream stream)
    {
        var raw = new List<byte>();
        var buffer = new byte[4096];
        int headEnd;
        while ((headEnd = IndexOfHeaderEnd(raw)) < 0)
        {
            var read = await stream.ReadAsync(buffer);
            if (read == 0) return;
            raw.AddRange(buffer.AsSpan(0, read).ToArray());
        }

        var head = Encoding.ASCII.GetString(raw.Take(headEnd).ToArray());
        var lines = head.Split("\r\n");
        var requestLine = lines[0].Split(' ');
        var headers = lines.Skip(1).Where(l => l.Contains(':'))
            .ToDictionary(l => l[..l.IndexOf(':')].Trim(), l => l[(l.IndexOf(':') + 1)..].Trim(), StringComparer.OrdinalIgnoreCase);

        var body = raw.Skip(headEnd + 4).ToList();
        string text;
        if (headers.TryGetValue("Transfer-Encoding", out var te) && te.Contains("chunked", StringComparison.OrdinalIgnoreCase))
        {
            // HttpClient шлёт JSON кусками (chunked): читаем до завершающего нулевого куска
            while (!EndsWithTerminator(body))
            {
                var read = await stream.ReadAsync(buffer);
                if (read == 0) break;
                body.AddRange(buffer.AsSpan(0, read).ToArray());
            }
            text = DecodeChunked(body.ToArray());
        }
        else
        {
            var length = headers.TryGetValue("Content-Length", out var cl) && int.TryParse(cl, out var n) ? n : 0;
            while (body.Count < length)
            {
                var read = await stream.ReadAsync(buffer);
                if (read == 0) break;
                body.AddRange(buffer.AsSpan(0, read).ToArray());
            }
            text = Encoding.UTF8.GetString(body.ToArray());
        }

        var request = new LoginRequest(requestLine[0], requestLine[1], headers, text);
        Requests.Enqueue(request);

        var (status, json) = Handler(request);
        var payload = Encoding.UTF8.GetBytes(json);
        var response = $"HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {payload.Length}\r\nConnection: close\r\n\r\n";
        await stream.WriteAsync(Encoding.ASCII.GetBytes(response));
        await stream.WriteAsync(payload);
    }

    private static bool EndsWithTerminator(List<byte> body) =>
        body.Count >= 5 && body[^5] == '0' && body[^4] == 13 && body[^3] == 10 && body[^2] == 13 && body[^1] == 10;

    private static string DecodeChunked(byte[] data)
    {
        var result = new List<byte>();
        var i = 0;
        while (i < data.Length)
        {
            var lineEnd = Array.IndexOf(data, (byte)13, i);
            if (lineEnd < 0) break;
            var size = Convert.ToInt32(Encoding.ASCII.GetString(data, i, lineEnd - i).Trim(), 16);
            if (size == 0) break;
            result.AddRange(data.AsSpan(lineEnd + 2, size).ToArray());
            i = lineEnd + 2 + size + 2;
        }
        return Encoding.UTF8.GetString(result.ToArray());
    }

    private static int IndexOfHeaderEnd(List<byte> data)
    {
        for (var i = 0; i + 3 < data.Count; i++)
            if (data[i] == 13 && data[i + 1] == 10 && data[i + 2] == 13 && data[i + 3] == 10) return i;
        return -1;
    }

    public void Dispose()
    {
        _cts.Cancel();
        _listener.Stop();
    }
}

internal static class TestLogin
{
    private static Action<string, bool, string?> _check = null!;
    private static Action<string> _section = null!;
    private static void Check(string name, bool ok, string? detail = null) => _check(name, ok, detail);

    private const string UserJson =
        "{\"id\":5,\"telegramId\":9,\"displayName\":\"Test User\",\"role\":\"User\",\"isBlocked\":false," +
        "\"createdAt\":\"2026-01-01T00:00:00Z\",\"lastLoginAt\":null,\"customRoles\":[]}";

    private static string SessionJson(string token) =>
        $"{{\"token\":\"{token}\",\"expiresAt\":\"2030-01-01T00:00:00Z\",\"user\":{UserJson}}}";

    private static string TokenFile => Path.Combine(AppPaths.UserDataFolder, "session.bin");
    private static string DeviceKeyFile => Path.Combine(AppPaths.UserDataFolder, "device.key");

    public static async Task RunAsync(Action<string, bool, string?> check, Action<string> section)
    {
        _check = check;
        _section = section;

        await TestStartAndStatusAsync();
        await TestCompleteAsync();
        await TestSessionAcrossRestartAsync();
        TestDeviceIdentity();
    }

    private static void ClearSession()
    {
        try { if (File.Exists(TokenFile)) File.Delete(TokenFile); } catch { }
    }

    // ------------------------------------------------------------- начало и состояние

    private static async Task TestStartAndStatusAsync()
    {
        _section("Login requests carry the device");

        using var server = new FakeLoginServer();
        var session = new SessionService(server.BaseUrl);
        var deviceId = DeviceIdentity.GetDeviceId();

        server.Handler = r => r.Path.EndsWith("/telegram/start")
            ? (200, "{\"requestId\":\"abc123\",\"expiresAt\":\"2030-01-01T00:00:00Z\",\"botUsername\":\"eh_bot\"}")
            : (404, "{}");
        var challenge = await session.StartTelegramLoginAsync();
        var start = server.Last("/telegram/start")!;
        using var startBody = JsonDocument.Parse(start.Body);

        Check("start is a POST to the login route", start.Method == "POST" && start.Path == "/api/v1/auth/telegram/start");
        Check("start sends this device's id", startBody.RootElement.GetProperty("deviceId").GetString() == deviceId);
        Check("start sends a readable device label", startBody.RootElement.GetProperty("deviceLabel").GetString()!.Contains(Environment.MachineName));
        Check("start carries no code or other secret", startBody.RootElement.EnumerateObject().Select(p => p.Name).OrderBy(n => n).SequenceEqual(new[] { "deviceId", "deviceLabel" }));
        Check("the challenge is parsed", challenge.RequestId == "abc123" && challenge.BotUsername == "eh_bot");

        server.Handler = _ => (422, "{\"message\":\"Эта версия Editor Helper не поддерживает безопасный вход. Обновите приложение.\"}");
        string? refused = null;
        try { await session.StartTelegramLoginAsync(); } catch (InvalidOperationException ex) { refused = ex.Message; }
        Check("the server's reason reaches the user", refused != null && refused.Contains("Обновите приложение"), refused);

        // --- состояние
        foreach (var (json, status, number, reason) in new (string, string, int?, string?)[]
        {
            ("{\"status\":\"waiting\"}", "waiting", null, null),
            ("{\"status\":\"confirm\",\"number\":null}", "confirm", null, null),
            ("{\"status\":\"number\",\"number\":47}", "number", 47, null),
            ("{\"status\":\"confirmed\"}", "confirmed", null, null),
            ("{\"status\":\"declined\",\"reason\":\"device_mismatch\"}", "declined", null, "device_mismatch"),
            ("{\"status\":\"declined\",\"reason\":\"wrong_number\"}", "declined", null, "wrong_number"),
            ("{\"status\":\"expired\"}", "expired", null, null),
            ("{}", "unknown", null, null)
        })
        {
            server.Handler = _ => (200, json);
            var state = await session.GetTelegramLoginStatusAsync("abc123");
            Check($"status {status}{(reason != null ? " / " + reason : "")}{(number != null ? " / " + number : "")} is parsed",
                state.Status == status && state.Number == number && state.Reason == reason);
        }

        var poll = server.Last("/telegram/status/abc123")!;
        Check("status asks for the request by id", poll.Method == "GET");
        Check("status proves the device with a header", poll.Headers.TryGetValue("X-Device-Id", out var header) && header == deviceId);

        server.Handler = _ => (500, "<html>boom</html>");
        string? failed = null;
        try { await session.GetTelegramLoginStatusAsync("abc123"); } catch (InvalidOperationException ex) { failed = ex.Message; }
        Check("a server error on polling is reported", failed != null && failed.Contains("HTTP 500"), failed);

        // --- отмена
        server.Handler = _ => (204, "");
        await session.CancelTelegramLoginAsync("abc123");
        using var cancelBody = JsonDocument.Parse(server.Last("/telegram/cancel")!.Body);
        Check("cancel names the request and the device",
            cancelBody.RootElement.GetProperty("requestId").GetString() == "abc123" && cancelBody.RootElement.GetProperty("deviceId").GetString() == deviceId);
    }

    // ------------------------------------------------------------- завершение

    private static async Task TestCompleteAsync()
    {
        _section("Completing a login");

        ClearSession();
        using var server = new FakeLoginServer();
        var session = new SessionService(server.BaseUrl);
        var deviceId = DeviceIdentity.GetDeviceId();

        server.Handler = _ => (409, "{\"message\":\"Аккаунт уже привязан к другому устройству. Отвяжите его через Telegram-бота.\"}");
        string? conflict = null;
        try { await session.CompleteTelegramLoginAsync("rid1"); } catch (DeviceConflictException ex) { conflict = ex.Message; }
        Check("a device conflict is reported as such with the server's advice", conflict != null && conflict.Contains("Отвяжите"), conflict);
        Check("a conflict saves nothing", !File.Exists(TokenFile) && !session.IsAuthenticated);

        server.Handler = _ => (401, "{\"message\":\"Подтверждение не получено, истекло или уже использовано.\"}");
        string? unauthorized = null;
        try { await session.CompleteTelegramLoginAsync("rid1"); } catch (InvalidOperationException ex) { unauthorized = ex.Message; }
        Check("a refused completion shows the server's message", unauthorized != null && unauthorized.Contains("истекло"), unauthorized);
        Check("a refusal saves nothing", !File.Exists(TokenFile));

        server.Handler = _ => (422, "{\"message\":\"Не удалось определить устройство. Обновите Editor Helper.\"}");
        string? needDevice = null;
        try { await session.CompleteTelegramLoginAsync("rid1"); } catch (InvalidOperationException ex) { needDevice = ex.Message; }
        Check("the 'update the app' answer is shown", needDevice != null && needDevice.Contains("Обновите"), needDevice);

        const string token = "SECRET-SESSION-TOKEN-0123456789";
        server.Handler = _ => (200, SessionJson(token));
        var user = await session.CompleteTelegramLoginAsync("rid2");
        var complete = server.Last("/telegram/complete")!;
        using var body = JsonDocument.Parse(complete.Body);
        Check("completion sends the request id and the device id",
            body.RootElement.GetProperty("requestId").GetString() == "rid2" && body.RootElement.GetProperty("deviceId").GetString() == deviceId);
        Check("completion sends a device label", body.RootElement.GetProperty("deviceLabel").GetString()!.Length > 0);
        Check("the user is returned and remembered", user.DisplayName == "Test User" && session.CurrentUser?.Id == 5);
        Check("the session is stored and the app is signed in", File.Exists(TokenFile) && session.IsAuthenticated);
        Check("the token is not stored in clear on disk", !Contains(File.ReadAllBytes(TokenFile), Encoding.UTF8.GetBytes(token)));

        // Токен уходит в Authorization только по безопасному адресу и только с этого устройства
        using var request = new HttpRequestMessage(HttpMethod.Get, server.BaseUrl + "/x");
        session.ApplyAuthorization(request);
        Check("the token is attached to authorized requests", request.Headers.Authorization?.Parameter == token);
        ClearSession();
    }

    private static bool Contains(byte[] haystack, byte[] needle) => haystack.AsSpan().IndexOf(needle) >= 0;

    // ------------------------------------------------------------- перезапуск приложения

    private static async Task TestSessionAcrossRestartAsync()
    {
        _section("After the app restarts");

        ClearSession();
        using var server = new FakeLoginServer();
        server.Handler = _ => (200, SessionJson("TOKEN-ACROSS-RESTART-123456"));
        var first = new SessionService(server.BaseUrl);
        await first.CompleteTelegramLoginAsync("rid");

        // Новый экземпляр = перезапуск приложения: токен берётся из защищённого файла
        var restarted = new SessionService(server.BaseUrl);
        Check("a restarted app finds the saved session", restarted.CurrentUser == null);

        server.Handler = r => r.Path.EndsWith("/auth/session") ? (200, UserJson) : (404, "{}");
        var restored = await restarted.RestoreAsync();
        Check("the session is restored from the server", restored?.DisplayName == "Test User" && restarted.IsAuthenticated);
        var restoreRequest = server.Last("/auth/session")!;
        Check("restoring presents the saved token", restoreRequest.Headers.TryGetValue("Authorization", out var auth) && auth == "Bearer TOKEN-ACROSS-RESTART-123456");

        // Сервер недоступен: токен не выбрасываем (офлайн-запуск не разлогинивает)
        var offline = new SessionService("http://127.0.0.1:1");
        var offlineResult = await offline.RestoreAsync();
        Check("an offline start does not sign the user in", offlineResult == null && !offline.IsAuthenticated);
        Check("but it keeps the saved session for later", File.Exists(TokenFile));
        Check("and the session comes back when the server is reachable", (await new SessionService(server.BaseUrl).RestoreAsync())?.Id == 5);

        // Сессия истекла или отозвана на сервере: токен стирается
        server.Handler = _ => (401, "{}");
        var expired = new SessionService(server.BaseUrl);
        Check("an expired or revoked session is not restored", await expired.RestoreAsync() == null && !expired.IsAuthenticated);
        Check("and the dead token is deleted from disk", !File.Exists(TokenFile));

        // Выход
        server.Handler = _ => (200, SessionJson("TOKEN-FOR-LOGOUT-1234567"));
        var loggedIn = new SessionService(server.BaseUrl);
        await loggedIn.CompleteTelegramLoginAsync("rid");
        server.Handler = _ => (204, "");
        await loggedIn.LogoutAsync();
        Check("logout clears the token and the user", !File.Exists(TokenFile) && loggedIn.CurrentUser == null);
        Check("logout told the server", server.Last("/auth/logout") != null);
    }

    // ------------------------------------------------------------- устройство

    private static void ResetDeviceCache() =>
        typeof(DeviceIdentity).GetField("_cachedId", BindingFlags.NonPublic | BindingFlags.Static)!.SetValue(null, null);

    private static void TestDeviceIdentity()
    {
        _section("Device identity");

        ResetDeviceCache();
        var id = DeviceIdentity.GetDeviceId();
        Check("the device id has the shape the server accepts", Regex.IsMatch(id, "^[A-Za-z0-9_.-]{16,128}$"), id);
        Check("the device id is created once and stays the same", DeviceIdentity.GetDeviceId() == id);

        ResetDeviceCache();
        Check("it survives an app restart", DeviceIdentity.GetDeviceId() == id);
        Check("the key file does not hold the id in clear", File.Exists(DeviceKeyFile) && !Contains(File.ReadAllBytes(DeviceKeyFile), Encoding.UTF8.GetBytes(id)));

        // Нет файла ключа (переустановка Windows, другой профиль): это новое устройство
        File.Delete(DeviceKeyFile);
        ResetDeviceCache();
        var fresh = DeviceIdentity.GetDeviceId();
        Check("a missing key file means a new device", fresh != id && Regex.IsMatch(fresh, "^[A-Za-z0-9_.-]{16,128}$"));

        // Повреждённый файл ключа тоже не роняет приложение
        File.WriteAllBytes(DeviceKeyFile, new byte[] { 1, 2, 3, 4, 5 });
        ResetDeviceCache();
        var recovered = DeviceIdentity.GetDeviceId();
        Check("a damaged key file gives a fresh device id instead of a crash", recovered != fresh && Regex.IsMatch(recovered, "^[A-Za-z0-9_.-]{16,128}$"));
        Check("the label names this computer", DeviceIdentity.GetDeviceLabel().Contains(Environment.MachineName));
    }
}

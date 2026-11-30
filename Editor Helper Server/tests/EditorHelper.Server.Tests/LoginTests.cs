using System.Collections.Concurrent;
using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using EditorHelper.Server.Auth;
using Microsoft.Data.Sqlite;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Вход через Telegram: состояния попытки входа, привязка устройств, попытки обхода через
/// API, перезапуск сервера и сквозные сценарии с ботом на фейковом Telegram.
/// </summary>
public static partial class Program
{
    // Хеш устройства так, как его считает сервер (SHA-256 от идентификатора, hex)
    private static string DeviceHashOf(string deviceId) =>
        Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(deviceId)));

    private static string DeviceId(char c) => "device-" + new string(c, 32);

    private static long CountRows(string dataDir, string sql)
    {
        using var connection = new SqliteConnection($"Data Source={Path.Combine(dataDir, "identity.db")};Mode=ReadWrite");
        connection.Open();
        using var command = connection.CreateCommand();
        command.CommandText = sql;
        return Convert.ToInt64(command.ExecuteScalar());
    }

    private static void ExecuteSql(string dataDir, string sql)
    {
        using var connection = new SqliteConnection($"Data Source={Path.Combine(dataDir, "identity.db")};Mode=ReadWrite");
        connection.Open();
        using var command = connection.CreateCommand();
        command.CommandText = sql;
        command.ExecuteNonQuery();
    }

    // ------------------------------------------------------------- состояния входа (хранилище)

    private static async Task TestLoginStateMachineAsync()
    {
        Section("Login states: one \"Yes\" button, a number only for privileged accounts on a new device");

        var dir = NewTempDir();
        try
        {
            var store = new IdentityStore(new ServerConfig { DataDir = dir, OwnerTelegramId = OwnerTg });
            const string A = "DEVICE-A-HASH", B = "DEVICE-B-HASH";

            // --- старт только с устройством, состояние видит только оно
            var c1 = await LoginFlow.StartAsync(store, A, "PC-A");
            Check("a new attempt waits for Start", (await store.GetTelegramLoginStateAsync(c1.RequestId, A))?.Status == "waiting");
            Check("another device sees nothing of the attempt", await store.GetTelegramLoginStateAsync(c1.RequestId, B) == null);
            Check("an empty device sees nothing", await store.GetTelegramLoginStateAsync(c1.RequestId, "") == null);
            Check("an unknown request has no state", await store.GetTelegramLoginStateAsync("00000000000000000000000000000000", A) == null);

            // --- первый вход обычного пользователя: одна кнопка «Да, войти», числа нет
            var begin = await store.BeginTelegramConfirmationAsync(c1.RequestId, 555, "u555", "U", "555");
            Check("first login of a regular user asks only Yes/No", begin.Outcome == StartOutcome.AskConfirm && begin.Number == null);
            Check("the bot gets the device label to show", begin.DeviceLabel == "PC-A");
            Check("the device is asked to wait for the button", (await store.GetTelegramLoginStateAsync(c1.RequestId, A))?.Status == "confirm");
            Check("another device does not see the attempt", await store.GetTelegramLoginStateAsync(c1.RequestId, B) == null);
            Check("pressing Start twice asks the same question", (await store.BeginTelegramConfirmationAsync(c1.RequestId, 555, "u555", "U", "555")).Outcome == StartOutcome.AskConfirm);
            Check("someone else cannot take over the attempt", (await store.BeginTelegramConfirmationAsync(c1.RequestId, 556, "x", "X", "556")).Outcome == StartOutcome.Taken);
            Check("someone else cannot press Yes", (await store.ConfirmTelegramLoginAsync(c1.RequestId, 556)).Outcome == StartOutcome.NotFound);
            Check("a number cannot confirm an attempt that has none", await store.ConfirmTelegramNumberAsync(c1.RequestId, 555, 42) == LoginCodeResult.NotFound);
            Check("without Yes the attempt cannot be completed", (await store.CompleteTelegramAuthAsync(c1.RequestId, OwnerTg, A, "PC-A")).Session == null);
            Check("pressing Yes confirms", (await store.ConfirmTelegramLoginAsync(c1.RequestId, 555)).Outcome == StartOutcome.Confirmed);
            Check("Yes cannot be pressed twice", (await store.ConfirmTelegramLoginAsync(c1.RequestId, 555)).Outcome == StartOutcome.NotFound);
            Check("the device sees it confirmed", (await store.GetTelegramLoginStateAsync(c1.RequestId, A))?.Status == "confirmed");
            var c2 = c1;

            // --- привилегированный аккаунт (владелец) на новом устройстве: число вместо кнопки
            var co = await LoginFlow.StartAsync(store, "OWNER-DEV-1", "PC-O");
            var bo = await store.BeginTelegramConfirmationAsync(co.RequestId, OwnerTg, "owner", "Owner", "1");
            Check("a privileged account on a new device needs a number", bo.Outcome == StartOutcome.NeedsNumber && bo.Number is >= 10 and <= 99);
            var number = bo.Number!.Value;
            var state = await store.GetTelegramLoginStateAsync(co.RequestId, "OWNER-DEV-1");
            Check("the number is visible only to the starting device", state?.Status == "number" && state.Number == number && await store.GetTelegramLoginStateAsync(co.RequestId, B) == null);
            Check("Yes does not replace the number", (await store.ConfirmTelegramLoginAsync(co.RequestId, OwnerTg)) is { Outcome: StartOutcome.NeedsNumber } yes && yes.Number == number);
            Check("the attempt is still not confirmed after Yes", (await store.GetTelegramLoginStateAsync(co.RequestId, "OWNER-DEV-1"))?.Status == "number");
            Check("pressing Start twice shows the same number", (await store.BeginTelegramConfirmationAsync(co.RequestId, OwnerTg, "owner", "Owner", "1")).Number == number);
            Check("someone else cannot choose the number", await store.ConfirmTelegramNumberAsync(co.RequestId, 556, number) == LoginCodeResult.NotFound);
            var wrong = number == 10 ? 11 : 10;
            Check("a wrong number cancels the attempt", await store.ConfirmTelegramNumberAsync(co.RequestId, OwnerTg, wrong) == LoginCodeResult.WrongCode);
            var afterWrong = await store.GetTelegramLoginStateAsync(co.RequestId, "OWNER-DEV-1");
            Check("the device is told why", afterWrong?.Status == "declined" && afterWrong.Reason == "wrong_number");
            Check("the right number no longer helps after a miss", await store.ConfirmTelegramNumberAsync(co.RequestId, OwnerTg, number) == LoginCodeResult.NotFound);
            Check("Yes no longer helps after a miss", (await store.ConfirmTelegramLoginAsync(co.RequestId, OwnerTg)).Outcome == StartOutcome.NotFound);
            Check("a missed attempt cannot be completed", (await store.CompleteTelegramAuthAsync(co.RequestId, OwnerTg, "OWNER-DEV-1", "PC-O")).Session == null);

            // Утёкший requestId: другое устройство завершить вход не может и попытку не сжигает
            var stolen = await store.CompleteTelegramAuthAsync(c2.RequestId, OwnerTg, B, "PC-B");
            Check("a leaked request id is useless from another device", stolen.Session == null && stolen.Conflict == null);
            Check("the failed theft did not use up the attempt", (await store.GetTelegramLoginStateAsync(c2.RequestId, A))?.Status == "confirmed");

            var done = await store.CompleteTelegramAuthAsync(c2.RequestId, OwnerTg, A, "PC-A");
            Check("the starting device gets the session", done.Session != null && done.Session.User.TelegramId == 555);
            var userId = done.Session!.User.Id;
            Check("the device is bound to the account", (await store.GetDeviceAsync(userId))?.DeviceLabel == "PC-A");
            Check("a used attempt reads as expired", (await store.GetTelegramLoginStateAsync(c2.RequestId, A))?.Status == "expired");
            Check("a used attempt cannot be replayed", (await store.CompleteTelegramAuthAsync(c2.RequestId, OwnerTg, A, "PC-A")).Session == null);

            // --- повторный вход на привязанном устройстве: тоже одна кнопка
            var c3 = await LoginFlow.StartAsync(store, A, "PC-A");
            var begin3 = await store.BeginTelegramConfirmationAsync(c3.RequestId, 555, "u555", "U", "555");
            Check("a known device is asked only Yes/No", begin3.Outcome == StartOutcome.AskConfirm && begin3.Number == null);
            Check("pressing Yes confirms on the known device", (await store.ConfirmTelegramLoginAsync(c3.RequestId, 555)).Outcome == StartOutcome.Confirmed);
            Check("the device sees it confirmed without a number", (await store.GetTelegramLoginStateAsync(c3.RequestId, A))?.Status == "confirmed");
            var again = await store.CompleteTelegramAuthAsync(c3.RequestId, OwnerTg, A, "PC-A");
            Check("repeat login gives a fresh session", again.Session != null && again.Session.Token != done.Session.Token);
            Check("both sessions of the device work", await store.AuthenticateAsync(done.Session.Token) != null && await store.AuthenticateAsync(again.Session!.Token) != null);

            // --- чужое устройство для привязанного аккаунта
            var c4 = await LoginFlow.StartAsync(store, B, "PC-B", "198.51.100.9");
            var begin4 = await store.BeginTelegramConfirmationAsync(c4.RequestId, 555, "u555", "U", "555");
            Check("another device is refused", begin4.Outcome == StartOutcome.DeviceMismatch);
            Check("the refusal names the bound device", begin4.BoundDeviceLabel == "PC-A");
            Check("the refusal shows the other device by name", begin4.DeviceLabel == "PC-B");
            Check("Yes cannot be pressed after a refusal", (await store.ConfirmTelegramLoginAsync(c4.RequestId, 555)).Outcome == StartOutcome.NotFound);
            var s4 = await store.GetTelegramLoginStateAsync(c4.RequestId, B);
            Check("the refused device is told why", s4?.Status == "declined" && s4.Reason == "device_mismatch");
            Check("a refused device cannot complete", (await store.CompleteTelegramAuthAsync(c4.RequestId, OwnerTg, B, "PC-B")).Session == null);
            Check("the refusal is audited", (await store.ListAuditAsync()).Any(e => e.Action == "telegram.login.device_mismatch"));
            Check("the binding is untouched", (await store.GetDeviceAsync(userId))?.DeviceLabel == "PC-A");

            // --- после отвязки новое устройство входит с одной кнопкой
            Check("owner of the account unbinds the old device", (await store.UnbindDeviceAsync(555)).Success);
            Check("unbinding closed the old sessions", await store.AuthenticateAsync(done.Session.Token) == null && await store.AuthenticateAsync(again.Session!.Token) == null);
            var c5 = await LoginFlow.StartAsync(store, B, "PC-B");
            var begin5 = await store.BeginTelegramConfirmationAsync(c5.RequestId, 555, "u555", "U", "555");
            Check("after unbinding the new device is asked only Yes/No", begin5.Outcome == StartOutcome.AskConfirm);
            await store.ConfirmTelegramLoginAsync(c5.RequestId, 555);
            var moved = await store.CompleteTelegramAuthAsync(c5.RequestId, OwnerTg, B, "PC-B");
            Check("the new device is bound", moved.Session != null && (await store.GetDeviceAsync(userId))?.DeviceLabel == "PC-B");

            // --- заблокированный пользователь
            var ownerId = (await store.EnsureConfiguredOwnerAsync(OwnerTg))!.Value;
            Check("owner blocks the account", (await store.SetBlockedAsync(ownerId, userId, true)).Success);
            Check("a block closes the session at once", await store.AuthenticateAsync(moved.Session!.Token) == null);
            var c6 = await LoginFlow.StartAsync(store, B, "PC-B");
            var begin6 = await store.BeginTelegramConfirmationAsync(c6.RequestId, 555, "u555", "U", "555");
            Check("a blocked account cannot log in", begin6.Outcome == StartOutcome.Blocked);
            Check("the device is told the account is blocked", (await store.GetTelegramLoginStateAsync(c6.RequestId, B))?.Reason == "blocked");
            await store.SetBlockedAsync(ownerId, userId, false);

            // --- истёкший запрос
            var c7 = await store.StartTelegramAuthAsync(TimeSpan.FromMilliseconds(1), A, "PC-A", null);
            await Task.Delay(60);
            Check("an expired attempt cannot be started in the bot", (await store.BeginTelegramConfirmationAsync(c7.RequestId, 555, "u", "U", "555")).Outcome == StartOutcome.NotFound);
            Check("an expired attempt reads as expired", (await store.GetTelegramLoginStateAsync(c7.RequestId, A))?.Status == "expired");

            // --- гонка: привязка изменилась между подтверждением и завершением
            const long racer = 558;
            var cr1 = await LoginFlow.StartAsync(store, "RACE-DEVICE-1");
            Check("racer confirms on device 1 (not completed yet)", await LoginFlow.ConfirmAsync(store, cr1.RequestId, racer) == StartOutcome.Confirmed);
            var other = await LoginFlow.LoginAsync(store, racer, "RACE-DEVICE-2", OwnerTg);
            Check("meanwhile device 2 logs in and binds", other.Session != null);
            var lateOutcome = await store.CompleteTelegramAuthAsync(cr1.RequestId, OwnerTg, "RACE-DEVICE-1", "late");
            Check("the late device is refused with a conflict", lateOutcome.Session == null && lateOutcome.Conflict != null);
            Check("the binding stays with device 2", (await store.GetDeviceAsync(other.Session!.User.Id))?.DeviceIdHash == "RACE-DEVICE-2");

            // --- привязка изменилась между Start и «Да»: сервер проверяет заново, кнопке не верит
            const long yesRacer = 563;
            var cy = await LoginFlow.StartAsync(store, "YES-DEVICE-1");
            Check("Start on device 1 asks Yes/No", (await store.BeginTelegramConfirmationAsync(cy.RequestId, yesRacer, "u", "U", "563")).Outcome == StartOutcome.AskConfirm);
            var yesOther = await LoginFlow.LoginAsync(store, yesRacer, "YES-DEVICE-2", OwnerTg);
            Check("meanwhile device 2 logs in and binds", yesOther.Session != null);
            Check("late Yes from device 1 is refused", (await store.ConfirmTelegramLoginAsync(cy.RequestId, yesRacer)).Outcome == StartOutcome.DeviceMismatch);
            Check("device 1 is told why", (await store.GetTelegramLoginStateAsync(cy.RequestId, "YES-DEVICE-1"))?.Reason == "device_mismatch");

            // --- права выросли между Start и «Да»: нужно число
            const long grown = 564;
            await LoginFlow.LoginAsync(store, grown, "GROWN-DEVICE-1", OwnerTg);
            await store.UnbindDeviceAsync(grown);
            var cg = await LoginFlow.StartAsync(store, "GROWN-DEVICE-2");
            Check("a regular user is first asked Yes/No", (await store.BeginTelegramConfirmationAsync(cg.RequestId, grown, "u", "U", "564")).Outcome == StartOutcome.AskConfirm);
            ExecuteSql(dir, "UPDATE users SET is_beta_tester=1 WHERE telegram_id=" + grown);
            Check("after a promotion Yes is not enough", (await store.ConfirmTelegramLoginAsync(cg.RequestId, grown)).Outcome == StartOutcome.NeedsNumber);

            // --- «Это не я» после входа: сессия закрыта, устройство отвязано
            const long victim = 565;
            var evil = await LoginFlow.LoginAsync(store, victim, "EVIL-DEVICE", OwnerTg, "Evil PC");
            Check("the attacker's device got in by the leaked link", evil.Session != null && await store.AuthenticateAsync(evil.Session.Token) != null);
            var cn = await LoginFlow.StartAsync(store, "EVIL-DEVICE-2");
            await LoginFlow.ConfirmAsync(store, cn.RequestId, 566);
            var (notMeDeclined, notMeClosed, notMeUnbound) = await store.RevokeLoginAsync(cn.RequestId, 566);
            Check("\"Not me\" before completion cancels the attempt", notMeDeclined && notMeClosed == 0 && !notMeUnbound);
            Check("a stranger's \"Not me\" does nothing", await store.RevokeLoginAsync(cn.RequestId, 999999) is (false, 0, false));
            var cv = await LoginFlow.StartAsync(store, "EVIL-DEVICE-3", "Evil PC 3");
            await LoginFlow.ConfirmAsync(store, cv.RequestId, 567);
            var evil3 = await store.CompleteTelegramAuthAsync(cv.RequestId, OwnerTg, "EVIL-DEVICE-3", "Evil PC 3");
            var (_, closed3, unbound3) = await store.RevokeLoginAsync(cv.RequestId, 567);
            Check("\"Not me\" after completion closes the session", closed3 == 1 && evil3.Session != null && await store.AuthenticateAsync(evil3.Session.Token) == null);
            Check("\"Not me\" after completion unbinds that device", unbound3 && await store.GetDeviceAsync(evil3.Session!.User.Id) == null);

            // --- отмена только своим устройством, «Это не я», закрытие своих сессий
            var cc = await LoginFlow.StartAsync(store, A);
            await store.CancelTelegramChallengeAsync(cc.RequestId, B);
            Check("another device cannot cancel the attempt", (await store.GetTelegramLoginStateAsync(cc.RequestId, A))?.Status == "waiting");
            await store.CancelTelegramChallengeAsync(cc.RequestId, A);
            Check("the starting device can cancel it", (await store.GetTelegramLoginStateAsync(cc.RequestId, A))?.Status == "expired");

            var cd = await LoginFlow.StartAsync(store, "DEVICE-D-HASH");
            await LoginFlow.ConfirmAsync(store, cd.RequestId, 559);
            Check("the account owner can say \"not me\" before completion", await store.DeclineTelegramChallengeAsync(cd.RequestId, 559));
            Check("a declined attempt cannot be completed", (await store.CompleteTelegramAuthAsync(cd.RequestId, OwnerTg, "DEVICE-D-HASH", null)).Session == null);
            Check("a stranger cannot decline someone else's attempt", !await store.DeclineTelegramChallengeAsync(cd.RequestId, 999999));

            var mine = await LoginFlow.LoginAsync(store, 560, "DEVICE-M-HASH", OwnerTg);
            var mine2 = await LoginFlow.LoginAsync(store, 560, "DEVICE-M-HASH", OwnerTg);
            Check("closing own sessions reports how many", await store.RevokeOwnSessionsAsync(560) == 2);
            Check("both sessions are closed", await store.AuthenticateAsync(mine.Session!.Token) == null && await store.AuthenticateAsync(mine2.Session!.Token) == null);
            Check("a stranger closes nothing", await store.RevokeOwnSessionsAsync(424242) == 0);

            // --- чистка: просроченные попытки и давние сессии не копятся
            var stale = await store.StartTelegramAuthAsync(TimeSpan.FromMilliseconds(1), A, null, null);
            ExecuteSql(dir, $"UPDATE telegram_auth_challenges SET expires_at='2000-01-01T00:00:00.0000000Z' WHERE request_id='{stale.RequestId}'");
            var old = await LoginFlow.LoginAsync(store, 561, "DEVICE-P-HASH", OwnerTg);
            ExecuteSql(dir, "UPDATE sessions SET expires_at='2000-01-01T00:00:00.0000000Z' WHERE expires_at > '2000'  AND user_id=" + old.Session!.User.Id);
            await LoginFlow.StartAsync(store);
            Check("an old expired attempt is purged", CountRows(dir, $"SELECT COUNT(*) FROM telegram_auth_challenges WHERE request_id='{stale.RequestId}'") == 0);
            Check("an old expired session is purged", CountRows(dir, $"SELECT COUNT(*) FROM sessions WHERE user_id={old.Session.User.Id}") == 0);

            // --- перезапуск процесса посреди входа
            var cp = await LoginFlow.StartAsync(store, "RESTART-DEVICE");
            await store.BeginTelegramConfirmationAsync(cp.RequestId, 562, "u", "U", "562");
            var restarted = new IdentityStore(new ServerConfig { DataDir = dir, OwnerTelegramId = OwnerTg });
            Check("the attempt survives a restart", (await restarted.GetTelegramLoginStateAsync(cp.RequestId, "RESTART-DEVICE"))?.Status == "confirm");
            Check("Yes works after a restart", (await restarted.ConfirmTelegramLoginAsync(cp.RequestId, 562)).Outcome == StartOutcome.Confirmed);
            var afterRestart = await restarted.CompleteTelegramAuthAsync(cp.RequestId, OwnerTg, "RESTART-DEVICE", "PC");
            Check("the session is issued after a restart", afterRestart.Session != null);
            Check("sessions issued before the restart keep working", await new IdentityStore(new ServerConfig { DataDir = dir }).AuthenticateAsync(afterRestart.Session!.Token) != null);

            // --- токены хранятся только в виде хеша
            var dbBytes = await ReadSharedAsync(Path.Combine(dir, "identity.db"));
            var walPath = Path.Combine(dir, "identity.db-wal");
            var walBytes = File.Exists(walPath) ? await ReadSharedAsync(walPath) : Array.Empty<byte>();
            var tokenBytes = Encoding.ASCII.GetBytes(afterRestart.Session.Token);
            Check("the session token is not stored in clear", !Contains(dbBytes, tokenBytes) && !Contains(walBytes, tokenBytes));
        }
        finally { TryDeleteDir(dir); }
    }

    private static async Task<byte[]> ReadSharedAsync(string path)
    {
        await using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        using var memory = new MemoryStream();
        await stream.CopyToAsync(memory);
        return memory.ToArray();
    }

    private static bool Contains(byte[] haystack, byte[] needle) => haystack.AsSpan().IndexOf(needle) >= 0;

    // ------------------------------------------------------------- попытки обхода через API

    private static async Task<(int Status, JsonElement Json)> PostJsonAsync(string baseUrl, string path, object? body)
    {
        using var http = new HttpClient { Timeout = TimeSpan.FromSeconds(20) };
        using var response = body == null
            ? await http.PostAsync(baseUrl + path, null)
            : await http.PostAsJsonAsync(baseUrl + path, body);
        var text = await response.Content.ReadAsStringAsync();
        using var doc = JsonDocument.Parse(string.IsNullOrWhiteSpace(text) ? "{}" : text);
        return ((int)response.StatusCode, doc.RootElement.Clone());
    }

    private static async Task<JsonElement> StatusHttpAsync(string baseUrl, string requestId, string? deviceId)
    {
        using var http = new HttpClient();
        using var request = new HttpRequestMessage(HttpMethod.Get, $"{baseUrl}/api/v1/auth/telegram/status/{requestId}");
        if (deviceId != null) request.Headers.Add("X-Device-Id", deviceId);
        using var response = await http.SendAsync(request);
        using var doc = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
        return doc.RootElement.Clone();
    }

    private static async Task<int> SessionStatusAsync(string baseUrl, string token)
    {
        using var response = await SendBearerAsync(baseUrl, token, HttpMethod.Get, "/api/v1/auth/session");
        return (int)response.StatusCode;
    }

    private static async Task TestLoginApiAttacksAsync()
    {
        Section("Direct API attempts to get around login");

        await using var server = await StartPlainServerAsync(c =>
        {
            c.TelegramToken = "1:unreachable-test-token";
            c.TelegramApiBase = "http://127.0.0.1:9";
            c.TelegramBotUsername = "eh_test_bot";
        });
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var url = server.BaseUrl;

        // --- без идентификатора устройства вход не начинается
        Check("starting without a body is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/start", null)).Status == 422);
        Check("starting with an empty body is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { })).Status == 422);
        Check("a junk device id is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = "short" })).Status == 422);
        Check("a device id with bad characters is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = "device id with spaces!!!!" })).Status == 422);

        var deviceA = DeviceId('a');
        var start = await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = deviceA, deviceLabel = "PC-A" });
        Check("a proper start gives a request id and the bot name", start.Status == 200 && start.Json.GetProperty("botUsername").GetString() == "eh_test_bot");
        Check("the start answer carries no code to type", !start.Json.TryGetProperty("code", out _));
        var rid = start.Json.GetProperty("requestId").GetString()!;

        // --- состояние и отмена доступны только своему устройству
        Check("status without the device header reads as expired", (await StatusHttpAsync(url, rid, null)).GetProperty("status").GetString() == "expired");
        Check("status from another device reads as expired", (await StatusHttpAsync(url, rid, DeviceId('b'))).GetProperty("status").GetString() == "expired");
        Check("status from the starting device is waiting", (await StatusHttpAsync(url, rid, deviceA)).GetProperty("status").GetString() == "waiting");
        await PostJsonAsync(url, "/api/v1/auth/telegram/cancel", new { requestId = rid, deviceId = DeviceId('b') });
        Check("another device cannot cancel the attempt", (await StatusHttpAsync(url, rid, deviceA)).GetProperty("status").GetString() == "waiting");

        // --- завершение без подтверждения, без устройства, с чужого устройства
        Check("completing before confirmation is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = deviceA })).Status == 401);
        Check("completing with a made-up request id is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = "00000000000000000000000000000000", deviceId = deviceA })).Status == 401);

        Check("Telegram confirms the attempt", await LoginFlow.ConfirmAsync(store, rid, 701, DeviceHashOf(deviceA)) == StartOutcome.Confirmed);
        Check("completing without a device id is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid })).Status == 422);
        Check("completing with a junk device id is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = "x" })).Status == 422);
        var stolenComplete = await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = DeviceId('b') });
        Check("a leaked request id does not work from another device", stolenComplete.Status == 401);
        Check("the confirmation survives that attempt", (await StatusHttpAsync(url, rid, deviceA)).GetProperty("status").GetString() == "confirmed");

        var complete = await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = deviceA, deviceLabel = "PC-A" });
        Check("the starting device completes the login", complete.Status == 200 && complete.Json.GetProperty("user").GetProperty("role").GetString() == "User");
        var token = complete.Json.GetProperty("token").GetString()!;
        Check("the session lasts about twelve hours", (complete.Json.GetProperty("expiresAt").GetDateTime() - DateTime.UtcNow).TotalHours is > 11.5 and < 12.5);
        Check("the session works", await SessionStatusAsync(url, token) == 200);

        // Сервер хранит только хеш устройства и хеш токена: сырые значения в базе не лежат
        var dbNow = await ReadSharedAsync(Path.Combine(server.DataDir, "identity.db"));
        var walNow = File.Exists(Path.Combine(server.DataDir, "identity.db-wal")) ? await ReadSharedAsync(Path.Combine(server.DataDir, "identity.db-wal")) : Array.Empty<byte>();
        Check("the raw device id is not stored", !Contains(dbNow, Encoding.ASCII.GetBytes(deviceA)) && !Contains(walNow, Encoding.ASCII.GetBytes(deviceA)));
        Check("the raw session token is not stored", !Contains(dbNow, Encoding.ASCII.GetBytes(token)) && !Contains(walNow, Encoding.ASCII.GetBytes(token)));
        Check("replaying the completion is refused", (await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = deviceA })).Status == 401);

        // --- подмена и порча токена
        var flipped = token[..^2] + (token[^2] == 'A' ? 'B' : 'A') + token[^1];
        Check("a tampered token is rejected", await SessionStatusAsync(url, flipped) == 401);
        Check("a truncated token is rejected", await SessionStatusAsync(url, token[..10]) == 401);
        Check("an empty token is rejected", await SessionStatusAsync(url, "") == 401);
        Check("another user's guessed token is rejected", await SessionStatusAsync(url, Convert.ToBase64String(RandomNumberGenerator.GetBytes(32))) == 401);
        using (var noScheme = new HttpRequestMessage(HttpMethod.Get, url + "/api/v1/auth/session"))
        {
            noScheme.Headers.TryAddWithoutValidation("Authorization", token);
            using var http = new HttpClient();
            using var response = await http.SendAsync(noScheme);
            Check("a token without the Bearer scheme is rejected", response.StatusCode == System.Net.HttpStatusCode.Unauthorized);
        }
        using (var viaQuery = await RawGetAsync(url + "/api/v1/auth/session?token=" + Uri.EscapeDataString(token)))
            Check("a token in the query string is ignored", viaQuery.StatusCode == System.Net.HttpStatusCode.Unauthorized);

        // --- администрирование не открывается обычной сессией и подменой роли
        using (var adminTry = await SendBearerAsync(url, token, HttpMethod.Get, "/admin/api/users"))
            Check("a user session does not open the admin API", adminTry.StatusCode == System.Net.HttpStatusCode.Forbidden);
        using (var roleTry = await SendBearerJsonAsync(url, token, HttpMethod.Put, "/admin/api/users/1/role", new { role = "Owner" }))
            Check("a user cannot make anyone Owner", roleTry.StatusCode == System.Net.HttpStatusCode.Forbidden);

        // --- истёкшая сессия
        ExecuteSql(server.DataDir, "UPDATE sessions SET expires_at='2000-01-01T00:00:00.0000000Z' WHERE user_id=(SELECT id FROM users WHERE telegram_id=701)");
        Check("an expired session is rejected", await SessionStatusAsync(url, token) == 401);

        // --- выход и отзыв доступа
        var second = await LoginFlow.LoginAsync(store, 701, DeviceHashOf(deviceA), OwnerTg);
        Check("a new login works after the old session expired", second.Session != null && await SessionStatusAsync(url, second.Session.Token) == 200);
        using (var logout = await SendBearerAsync(url, second.Session!.Token, HttpMethod.Post, "/api/v1/auth/logout"))
            Check("logout succeeds", logout.IsSuccessStatusCode);
        Check("a logged-out token is rejected", await SessionStatusAsync(url, second.Session.Token) == 401);

        var third = await LoginFlow.LoginAsync(store, 701, DeviceHashOf(deviceA), OwnerTg);
        var ownerId = (await store.EnsureConfiguredOwnerAsync(OwnerTg))!.Value;
        await store.SetBlockedAsync(ownerId, third.Session!.User.Id, true);
        Check("revoking access (block) rejects the session at once", await SessionStatusAsync(url, third.Session.Token) == 401);
        await store.SetBlockedAsync(ownerId, third.Session.User.Id, false);

        // --- владелец: первый вход на устройстве с числом, чужое устройство закрыто
        var ownerStart = await store.StartTelegramAuthAsync(TimeSpan.FromMinutes(2), DeviceHashOf(DeviceId('o')), "Owner PC", null);
        var ownerBegin = await store.BeginTelegramConfirmationAsync(ownerStart.RequestId, OwnerTg, "owner", "Owner", null);
        Check("even the owner's first login on a device needs a number", ownerBegin.Outcome == StartOutcome.NeedsNumber);
        await store.ConfirmTelegramNumberAsync(ownerStart.RequestId, OwnerTg, ownerBegin.Number!.Value);
        var ownerDone = await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = ownerStart.RequestId, deviceId = DeviceId('o'), deviceLabel = "Owner PC" });
        Check("the owner signs in as Owner", ownerDone.Status == 200 && ownerDone.Json.GetProperty("user").GetProperty("role").GetString() == "Owner");
        Check("the owner session lasts about four hours", (ownerDone.Json.GetProperty("expiresAt").GetDateTime() - DateTime.UtcNow).TotalHours is > 3.5 and < 4.5);

        var attackerStart = await store.StartTelegramAuthAsync(TimeSpan.FromMinutes(2), DeviceHashOf(DeviceId('x')), "Attacker PC", "198.51.100.66");
        var attackerBegin = await store.BeginTelegramConfirmationAsync(attackerStart.RequestId, OwnerTg, "owner", "Owner", null);
        Check("the owner's account refuses another device", attackerBegin.Outcome == StartOutcome.DeviceMismatch);
        Check("the other device cannot complete", (await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = attackerStart.RequestId, deviceId = DeviceId('x') })).Status == 401);

        // --- перезапуск сервера: сессии и начатый вход живут в базе
        var dataDir = NewTempDir();
        var portA = FakeTelegram.GetFreePort();
        RunningServer? restarted = null;
        try
        {
            var a = await StartPlainServerAsync(c => { c.TelegramToken = "1:x"; c.TelegramApiBase = "http://127.0.0.1:9"; }, dataDir);
            var storeA = a.App.Services.GetRequiredService<IdentityStore>();
            var sessionBefore = (await LoginFlow.LoginAsync(storeA, 702, DeviceHashOf(DeviceId('r')), OwnerTg)).Session!;
            var pending = await PostJsonAsync(a.BaseUrl, "/api/v1/auth/telegram/start", new { deviceId = DeviceId('s') });
            var pendingId = pending.Json.GetProperty("requestId").GetString()!;
            await LoginFlow.ConfirmAsync(storeA, pendingId, 703, DeviceHashOf(DeviceId('s')));

            await a.App.StopAsync();
            await a.App.DisposeAsync();

            restarted = await StartPlainServerAsync(c => { c.TelegramToken = "1:x"; c.TelegramApiBase = "http://127.0.0.1:9"; }, dataDir);
            Check("a session issued before the restart still works", await SessionStatusAsync(restarted.BaseUrl, sessionBefore.Token) == 200);
            Check("a login confirmed before the restart can be completed", (await PostJsonAsync(restarted.BaseUrl, "/api/v1/auth/telegram/complete",
                new { requestId = pendingId, deviceId = DeviceId('s') })).Status == 200);
            Check("a revoked session stays revoked after a restart", await RevokedStaysRevokedAsync(restarted, 702));
        }
        finally
        {
            if (restarted != null) { await restarted.App.StopAsync(); await restarted.App.DisposeAsync(); }
            TryDeleteDir(dataDir);
        }

        // --- /start под жёстким лимитом
        await using var limited = await StartPlainServerAsync(c =>
        {
            c.TelegramToken = "1:x"; c.TelegramApiBase = "http://127.0.0.1:9";
            c.EnableRateLimiting = true; c.AuthRateLimitPerMinute = 3;
        });
        var codes = new List<int>();
        for (var i = 0; i < 6; i++)
            codes.Add((await PostJsonAsync(limited.BaseUrl, "/api/v1/auth/telegram/start", new { deviceId = DeviceId('l') })).Status);
        Check("starting logins is rate limited", codes.Take(3).All(c => c == 200) && codes.Skip(3).Any(c => c == 429), string.Join(",", codes));
    }

    // Лимиты не должны мешать обычному входу: приложение само шлёт запросы (каталог, опрос статуса
    // раз в две секунды), и первая же попытка входа обязана проходить
    private static async Task TestRateLimitsDoNotBlockLoginAsync()
    {
        Section("Rate limits do not block a normal login");

        // Боевые лимиты по умолчанию
        await using var server = await StartPlainServerAsync(c =>
        {
            c.TelegramToken = "1:x"; c.TelegramApiBase = "http://127.0.0.1:9";
            c.EnableRateLimiting = true;
        });
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var url = server.BaseUrl;
        Check("the defaults are what production runs with", server.App.Services.GetRequiredService<ServerConfig>() is { AuthRateLimitPerMinute: 20, RateLimitPerMinute: 120 });

        // Приложение уже поработало до входа: каталог, обложки, проверка сессии
        var before = new List<int>();
        for (var i = 0; i < 30; i++) before.Add((int)(await RawGetAsync(url + "/api/v1/catalog")).StatusCode);
        Check("ordinary browsing stays under its limit", before.All(c => c == 200), string.Join(",", before.Distinct()));

        var deviceA = DeviceId('q');
        var start = await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = deviceA, deviceLabel = "PC" });
        Check("the first login attempt is not blocked after ordinary browsing", start.Status == 200, start.Status + " " + start.Json);
        var rid = start.Json.GetProperty("requestId").GetString()!;

        // Окно входа опрашивает состояние раз в две секунды: полторы минуты ожидания = 45 запросов
        var polls = new List<int>();
        for (var i = 0; i < 45; i++)
        {
            using var http = new HttpClient();
            using var request = new HttpRequestMessage(HttpMethod.Get, $"{url}/api/v1/auth/telegram/status/{rid}");
            request.Headers.Add("X-Device-Id", deviceA);
            using var response = await http.SendAsync(request);
            polls.Add((int)response.StatusCode);
        }
        Check("a minute and a half of status polling is not blocked", polls.All(c => c == 200), string.Join(",", polls.Distinct()));

        // И сразу после опроса завершение входа проходит (оно под самым строгим лимитом)
        await LoginFlow.ConfirmAsync(store, rid, 801, DeviceHashOf(deviceA));
        var complete = await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = deviceA, deviceLabel = "PC" });
        Check("completing the login right after polling is not blocked", complete.Status == 200, complete.Status + " " + complete.Json);

        // Несколько входов подряд (повтор после отмены, второй компьютер) тоже проходят
        var statuses = new List<int>();
        for (var i = 0; i < 5; i++)
        {
            var again = await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = DeviceId((char)('a' + i)), deviceLabel = "PC" });
            statuses.Add(again.Status);
        }
        Check("a handful of fresh attempts in a row all start", statuses.All(s => s == 200), string.Join(",", statuses));

        // Настоящий перебор по-прежнему упирается в лимит
        var burst = new List<int>();
        for (var i = 0; i < 40; i++)
            burst.Add((await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = DeviceId('z') })).Status);
        Check("hammering the start route is still throttled", burst.Contains(429), string.Join(",", burst.Distinct()));
        Check("the throttle explains itself in plain words",
            (await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = DeviceId('z') })) is { Status: 429 } r && r.Json.GetProperty("message").GetString()!.Contains("Слишком много"));
    }

    private static async Task<bool> RevokedStaysRevokedAsync(RunningServer server, long telegramId)
    {
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var login = await LoginFlow.LoginAsync(store, telegramId, DeviceHashOf(DeviceId('r')), OwnerTg);
        await store.RevokeOwnSessionsAsync(telegramId);
        return await SessionStatusAsync(server.BaseUrl, login.Session!.Token) == 401;
    }
}

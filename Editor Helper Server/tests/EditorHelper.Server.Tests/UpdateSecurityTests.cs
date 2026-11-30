using System.Net.Http.Headers;
using System.Text.Json;
using EditorHelper.Server.Api;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Sources;
using EditorHelper.Services;
using EditorHelper.Shared;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Проверки доступа к обновлениям и целостности установщиков: подпись, каналы
/// Stable/Beta, мгновенный отзыв beta, кэш списка релизов, лимиты.
/// </summary>
public static partial class Program
{
    private const string BetaRepo = "editorhelper/editorhelper-beta";
    private const string BetaToken = "ghp_beta_read_token_do_not_leak";

    private static byte[] RandomBytes(int seed, int length = 4096)
    {
        var bytes = new byte[length];
        new Random(seed).NextBytes(bytes);
        return bytes;
    }

    private static async Task<RunningServer> StartUpdateServerAsync(
        FakeGitHub github, Action<ServerConfig>? tweak = null, bool withBeta = false)
    {
        var dataDir = NewTempDir();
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
            StableRepository = github.Repository,
            BetaRepository = withBeta ? BetaRepo : "",
            BetaRepositoryToken = withBeta ? BetaToken : null,
            GitHubApiBase = github.BaseUrl,
            UpdateCacheSeconds = 0
        };
        tweak?.Invoke(config);

        var app = ServerHost.Create(Array.Empty<string>(), config);
        app.Environment.EnvironmentName = "Development";
        await app.StartAsync();
        return new RunningServer { App = app, BaseUrl = $"http://127.0.0.1:{port}", AdminToken = config.AdminToken, DataDir = dataDir };
    }

    private static async Task<(int Status, string Body, byte[] Bytes)> GetAsync(string baseUrl, string? token, string path)
    {
        using var http = new HttpClient { Timeout = TimeSpan.FromSeconds(30) };
        using var request = new HttpRequestMessage(HttpMethod.Get, baseUrl + path);
        if (token != null) request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
        using var response = await http.SendAsync(request);
        var bytes = await response.Content.ReadAsByteArrayAsync();
        return ((int)response.StatusCode, System.Text.Encoding.UTF8.GetString(bytes), bytes);
    }

    private static string? BetaTag(string checkBody)
    {
        using var doc = JsonDocument.Parse(checkBody);
        if (!doc.RootElement.TryGetProperty("beta", out var beta) || beta.ValueKind != JsonValueKind.Object) return null;
        if (!beta.TryGetProperty("release", out var release) || release.ValueKind != JsonValueKind.Object) return null;
        return release.GetProperty("tag").GetString();
    }

    private static string? StableTag(string checkBody)
    {
        using var doc = JsonDocument.Parse(checkBody);
        return doc.RootElement.TryGetProperty("stable", out var s) && s.ValueKind == JsonValueKind.Object
            ? s.GetProperty("tag").GetString() : null;
    }

    private static UpdateService ClientFor(RunningServer server, string token, params string[] trusted)
    {
        var session = new SessionService(server.BaseUrl);
        session.SetSessionTokenForTests(token);
        return new UpdateService(server.BaseUrl, session, trusted.Length == 0 ? new[] { TestSigning.PublicPem } : trusted,
            retryDelays: new[] { TimeSpan.FromMilliseconds(10), TimeSpan.FromMilliseconds(10) });
    }

    // ------------------------------------------------------------- подпись

    private static async Task TestUpdateSignaturesAsync()
    {
        Section("Update signatures");

        var good = RandomBytes(1);
        var releases = new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v2.0.0", good),
            TestSigning.Release("v2.1.0", RandomBytes(2), withSignature: false),
            TestSigning.Release("v2.2.0", RandomBytes(3), withChecksum: false)
        };
        await using var github = await FakeGitHub.StartAsync(releases);
        await using var server = await StartUpdateServerAsync(github);
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var user = await store.CreateLocalDevelopmentSessionAsync("Signed User", TimeSpan.FromHours(1));

        var check = await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/check?channel=stable");
        Check("release without signature is not offered", StableTag(check.Body) == "v2.0.0", check.Body);
        Check("release without checksum is not offered", StableTag(check.Body) != "v2.2.0");

        var sig = await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=stable&tag=v2.0.0.sig");
        Check("signature served through the .sig suffix", sig.Status == 200, sig.Status.ToString());
        Check("served signature verifies against the public key",
            UpdateSignature.Verify(new[] { TestSigning.PublicPem }, sig.Body, "2.0.0", TestSigning.Sha256Hex(good), "EditorHelper-Setup-2.0.0.exe") == UpdateSignature.Result.Valid);

        var missing = await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=stable&tag=v2.1.0.sig");
        Check("missing signature is a 404", missing.Status == 404, missing.Status.ToString());

        // Клиент: правильный ключ
        var destination = NewTempDir();
        try
        {
            var service = ClientFor(server, user.Token);
            var offered = (await service.CheckAsync(false)).Stable!;
            var path = await service.DownloadInstallerAsync(offered, destination);
            Check("signed installer is accepted", File.Exists(path) && TestSigning.Sha256Hex(File.ReadAllBytes(path)) == TestSigning.Sha256Hex(good));

            // Чужой ключ: подпись есть и верна, но не издателя
            var other = NewTempDir();
            var rejected = false;
            try { await ClientFor(server, user.Token, TestSigning.OtherPublicPem).DownloadInstallerAsync(offered, other); }
            catch (InvalidDataException) { rejected = true; }
            Check("signature from an untrusted key is rejected", rejected);
            Check("rejected download leaves no file", Directory.GetFiles(other).Length == 0);
            TryDeleteDir(other);
        }
        finally { TryDeleteDir(destination); }

        // Подмена установщика на стороне хранилища: сумма «правильная» (пересчитана),
        // подпись относится к оригиналу
        var evilReleases = new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v3.0.0", RandomBytes(4), servedInstaller: RandomBytes(99)),
            TestSigning.Release("v4.0.0", RandomBytes(5), signedVersion: "1.0.0")
        };
        await using var evilGithub = await FakeGitHub.StartAsync(evilReleases);
        await using var evilServer = await StartUpdateServerAsync(evilGithub);
        var evilStore = evilServer.App.Services.GetRequiredService<IdentityStore>();
        var victim = await evilStore.CreateLocalDevelopmentSessionAsync("Victim", TimeSpan.FromHours(1));
        var evilService = ClientFor(evilServer, victim.Token);

        var evilDir = NewTempDir();
        try
        {
            var all = await GetAsync(evilServer.BaseUrl, victim.Token, "/api/v1/updates/check?channel=stable");
            Check("tampered releases look fine to the server (it cannot tell)", StableTag(all.Body) == "v4.0.0", all.Body);

            var v4 = (await evilService.CheckAsync(false)).Stable!;
            var rollbackRejected = false;
            try { await evilService.DownloadInstallerAsync(v4, evilDir); } catch (InvalidDataException ex) { rollbackRejected = ex.Message.Contains("Подпись"); }
            Check("old signed installer sold as a new version is rejected", rollbackRejected);

            var v3 = new UpdateRelease
            {
                Tag = "v3.0.0", Version = "3.0.0", InstallerName = "EditorHelper-Setup-3.0.0.exe",
                InstallerUrl = "/api/v1/updates/download?channel=stable&tag=v3.0.0", SizeBytes = 4096
            };
            var swapRejected = false;
            try { await evilService.DownloadInstallerAsync(v3, evilDir); } catch (InvalidDataException) { swapRejected = true; }
            Check("swapped installer with a matching checksum is rejected by the signature", swapRejected);
            Check("nothing from the tampered releases was kept", Directory.GetFiles(evilDir).Length == 0);
        }
        finally { TryDeleteDir(evilDir); }
    }

    // ------------------------------------------------------------- отзыв beta

    private static async Task TestBetaRevocationChainAsync()
    {
        Section("Beta grant, install and instant revocation");

        var betaBytes = RandomBytes(10);
        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.0.0", RandomBytes(11))
        });
        github.SetRepository(BetaRepo, new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.1.0-beta.1", betaBytes, prerelease: true, body: "Бета: новые переходы")
        });

        await using var server = await StartUpdateServerAsync(github, withBeta: true);
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        await store.BootstrapOwnerAsync("Chain Owner", telegramId: null);
        var owner = await store.CreateLocalDevelopmentSessionAsync("Chain Owner", TimeSpan.FromHours(1));
        var tester = await store.CreateLocalDevelopmentSessionAsync("Chain Tester", TimeSpan.FromHours(1));
        var plain = await store.CreateLocalDevelopmentSessionAsync("Chain Plain", TimeSpan.FromHours(1));

        const string betaDownload = "/api/v1/updates/download?channel=beta&tag=v1.1.0-beta.1";

        // До выдачи прав беты нет ни в метаданных, ни в файлах
        var before = await GetAsync(server.BaseUrl, tester.Token, "/api/v1/updates/check?channel=beta");
        Check("without the grant check shows no beta section", before.Status == 200 && BetaTag(before.Body) == null, before.Body);
        Check("without the grant stable is still offered", StableTag(before.Body) == "v1.0.0");
        Check("beta installer download is 403 without the grant", (await GetAsync(server.BaseUrl, tester.Token, betaDownload)).Status == 403);
        Check("beta checksum is 403 without the grant", (await GetAsync(server.BaseUrl, tester.Token, betaDownload + ".sha256")).Status == 403);
        Check("beta signature is 403 without the grant", (await GetAsync(server.BaseUrl, tester.Token, betaDownload + ".sig")).Status == 403);

        // Выдаёт Owner через REST
        using (var grant = await SendBearerJsonAsync(server.BaseUrl, owner.Token, HttpMethod.Put,
                   $"/admin/api/users/{tester.User.Id}/beta", new { allowed = true }))
            Check("owner grants beta over REST", grant.IsSuccessStatusCode);

        var granted = await GetAsync(server.BaseUrl, tester.Token, "/api/v1/updates/check?channel=beta");
        Check("after the grant the beta release is offered", BetaTag(granted.Body) == "v1.1.0-beta.1", granted.Body);
        Check("release notes reach the client", granted.Body.Contains("новые переходы"));
        Check("private repo token is never sent to the client", !granted.Body.Contains(BetaToken));
        Check("server reads the private repo with its own token", github.LastAuthorization(BetaRepo) == "Bearer " + BetaToken);

        // Полный цикл клиентской библиотекой: проверка, загрузка, подпись
        var destination = NewTempDir();
        try
        {
            var service = ClientFor(server, tester.Token);
            var found = await service.CheckAsync(requestBetaChannel: true);
            Check("client sees beta access allowed", found.BetaAllowed && found.Beta?.Tag == "v1.1.0-beta.1");
            Check("beta is newer than the stable baseline", UpdateService.IsNewer(found.Beta!.Version, "1.0.0"));
            Check("beta is not an update for the same stable number", !UpdateService.IsNewer("1.1.0-beta.1", "1.1.0"));

            var path = await service.DownloadInstallerAsync(found.Beta!, destination);
            Check("beta installer downloaded and verified", File.Exists(path) && TestSigning.Sha256Hex(File.ReadAllBytes(path)) == TestSigning.Sha256Hex(betaBytes));
        }
        finally { TryDeleteDir(destination); }

        var audit = await store.ListAuditAsync();
        Check("beta download is audited", audit.Any(e => e.Action == "update.download" && e.Target == "beta:v1.1.0-beta.1" && e.ActorUserId == tester.User.Id));

        // Отзыв: тот же токен, следующий же запрос
        using (var revoke = await SendBearerJsonAsync(server.BaseUrl, owner.Token, HttpMethod.Put,
                   $"/admin/api/users/{tester.User.Id}/beta", new { allowed = false }))
            Check("owner revokes beta over REST", revoke.IsSuccessStatusCode);

        var after = await GetAsync(server.BaseUrl, tester.Token, "/api/v1/updates/check?channel=beta");
        Check("after revocation check shows no beta", after.Status == 200 && BetaTag(after.Body) == null && !after.Body.Contains("beta.1"), after.Body);
        Check("after revocation the installer is 403", (await GetAsync(server.BaseUrl, tester.Token, betaDownload)).Status == 403);
        Check("after revocation the checksum is 403", (await GetAsync(server.BaseUrl, tester.Token, betaDownload + ".sha256")).Status == 403);
        Check("after revocation the signature is 403", (await GetAsync(server.BaseUrl, tester.Token, betaDownload + ".sig")).Status == 403);
        Check("after revocation stable is still available", StableTag(after.Body) == "v1.0.0");

        // Пользователь, которому беты не выдавали вообще
        Check("never-granted user is refused", (await GetAsync(server.BaseUrl, plain.Token, betaDownload)).Status == 403);

        // Повторная выдача возвращает доступ
        using (var regrant = await SendBearerJsonAsync(server.BaseUrl, owner.Token, HttpMethod.Put,
                   $"/admin/api/users/{tester.User.Id}/beta", new { allowed = true }))
            Check("re-grant works", regrant.IsSuccessStatusCode);
        Check("access is back after the re-grant", (await GetAsync(server.BaseUrl, tester.Token, betaDownload)).Status == 200);
    }

    // ------------------------------------------------------------- правила доступа

    private static async Task TestUpdateAccessRulesAsync()
    {
        Section("Update access rules");

        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.0.0", RandomBytes(20))
        });
        github.SetRepository(BetaRepo, new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.1.0-beta.1", RandomBytes(21), prerelease: true)
        });
        await using var server = await StartUpdateServerAsync(github, withBeta: true);
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var user = await store.CreateLocalDevelopmentSessionAsync("Rules User", TimeSpan.FromHours(1));

        Check("check without a session is 401", (await GetAsync(server.BaseUrl, null, "/api/v1/updates/check")).Status == 401);
        Check("download without a session is 401", (await GetAsync(server.BaseUrl, null, "/api/v1/updates/download?channel=stable&tag=v1.0.0")).Status == 401);
        Check("garbage token is 401", (await GetAsync(server.BaseUrl, "garbage-token", "/api/v1/updates/check")).Status == 401);

        Check("channel BETA without access is still closed",
            (await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=BETA&tag=v1.1.0-beta.1")).Status == 403);
        Check("channel Beta without access is still closed",
            (await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=Beta&tag=v1.1.0-beta.1")).Status == 403);
        var checkUpper = await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/check?channel=BETA");
        Check("check with uppercase beta gives no beta section", checkUpper.Status == 200 && BetaTag(checkUpper.Body) == null);

        Check("unknown channel is 422", (await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=nightly&tag=v1.0.0")).Status == 422);
        Check("missing tag is 422", (await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=stable")).Status == 422);
        Check("unknown tag is 403", (await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=stable&tag=v7.7.7")).Status == 403);
        Check("a beta tag asked through the stable channel is 403",
            (await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/download?channel=stable&tag=v1.1.0-beta.1")).Status == 403);

        // Заблокированный пользователь теряет доступ сразу
        var owner = await OwnerAsync(store, "Rules Owner");
        var blockedUser = await store.CreateLocalDevelopmentSessionAsync("Rules Blocked", TimeSpan.FromHours(1));
        Check("user works before the block", (await GetAsync(server.BaseUrl, blockedUser.Token, "/api/v1/updates/check")).Status == 200);
        using (var block = await SendBearerJsonAsync(server.BaseUrl, owner.Token, HttpMethod.Put,
                   $"/admin/api/users/{blockedUser.User.Id}/block", new { blocked = true }))
            Check("owner blocks the user", block.IsSuccessStatusCode);
        Check("blocked user is cut off at once", (await GetAsync(server.BaseUrl, blockedUser.Token, "/api/v1/updates/check")).Status == 401);

        // Вышедшая сессия
        var leaving = await store.CreateLocalDevelopmentSessionAsync("Rules Leaver", TimeSpan.FromHours(1));
        await store.RevokeSessionAsync(leaving.Token);
        Check("revoked session is 401", (await GetAsync(server.BaseUrl, leaving.Token, "/api/v1/updates/check")).Status == 401);

        // Ответ не кэшируется прокси
        using var http = new HttpClient();
        using var request = new HttpRequestMessage(HttpMethod.Get, server.BaseUrl + "/api/v1/updates/download?channel=stable&tag=v1.0.0");
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", user.Token);
        using var response = await http.SendAsync(request);
        Check("installer response is marked no-store", response.Headers.CacheControl?.NoStore == true);
    }

    private static async Task<LoginResult> OwnerAsync(IdentityStore store, string name)
    {
        await store.BootstrapOwnerAsync(name, telegramId: null);
        return await store.CreateLocalDevelopmentSessionAsync(name, TimeSpan.FromHours(1));
    }

    // ------------------------------------------------------------- защита ролей

    private static async Task TestUpdateAdminGuardAsync()
    {
        Section("Beta administration is server-enforced");

        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.0.0", RandomBytes(30))
        });
        await using var server = await StartUpdateServerAsync(github);
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var owner = await OwnerAsync(store, "Guard Owner");
        var vip = await store.CreateLocalDevelopmentSessionAsync("Guard Vip", TimeSpan.FromHours(1));
        var target = await store.CreateLocalDevelopmentSessionAsync("Guard Target", TimeSpan.FromHours(1));
        await store.ChangeRoleAsync(owner.User.Id, vip.User.Id, UserRole.VIP);

        var path = $"/admin/api/users/{target.User.Id}/beta";

        using (var anon = await SendBearerJsonAsync(server.BaseUrl, "nope", HttpMethod.Put, path, new { allowed = true }))
            Check("no valid session cannot grant beta", anon.StatusCode == System.Net.HttpStatusCode.Unauthorized);

        using (var vipTry = await SendBearerJsonAsync(server.BaseUrl, vip.Token, HttpMethod.Put, path, new { allowed = true }))
            Check("VIP cannot grant beta", vipTry.StatusCode == System.Net.HttpStatusCode.Forbidden, vipTry.StatusCode.ToString());

        using (var selfTry = await SendBearerJsonAsync(server.BaseUrl, target.Token, HttpMethod.Put, path, new { allowed = true }))
            Check("a user cannot grant beta to themselves", selfTry.StatusCode == System.Net.HttpStatusCode.Forbidden);

        using (var listTry = await SendBearerAsync(server.BaseUrl, vip.Token, HttpMethod.Get, "/admin/api/users"))
            Check("VIP cannot list users", listTry.StatusCode == System.Net.HttpStatusCode.Forbidden);

        using (var roleTry = await SendBearerJsonAsync(server.BaseUrl, vip.Token, HttpMethod.Put,
                   $"/admin/api/users/{target.User.Id}/role", new { role = "VIP" }))
            Check("VIP cannot change roles", roleTry.StatusCode == System.Net.HttpStatusCode.Forbidden);

        var untouched = await store.FindUserAsync(target.User.Id.ToString());
        Check("target stayed without beta after every refused attempt", untouched?.IsBetaTester == false);

        // Прямая попытка в обход HTTP: метод хранилища тоже проверяет роль актора
        var direct = await store.ChangeBetaAccessAsync(vip.User.Id, target.User.Id, true);
        Check("the store refuses a non-owner actor too", !direct.Success);

        using (var ok = await SendBearerJsonAsync(server.BaseUrl, owner.Token, HttpMethod.Put, path, new { allowed = true }))
            Check("owner can grant", ok.IsSuccessStatusCode);

        var audit = await store.ListAuditAsync();
        Check("grant is in the audit log", audit.Any(e => e.Action == "beta.access.granted" && e.ActorUserId == owner.User.Id));
        Check("refused attempts did not write a grant", audit.Count(e => e.Action == "beta.access.granted") == 1);
        Check("the REST call itself is audited", audit.Any(e => e.Action == "admin.put" && e.Target == path));
    }

    // ------------------------------------------------------------- кэш списка релизов

    private static async Task TestReleaseCacheAsync()
    {
        Section("Release list cache");

        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.0.0", RandomBytes(40))
        });

        // Кэш включён: GitHub опрашивается один раз
        await using (var cached = await StartUpdateServerAsync(github, c => c.UpdateCacheSeconds = 60))
        {
            var store = cached.App.Services.GetRequiredService<IdentityStore>();
            var user = await store.CreateLocalDevelopmentSessionAsync("Cache User", TimeSpan.FromHours(1));
            for (var i = 0; i < 4; i++) await GetAsync(cached.BaseUrl, user.Token, "/api/v1/updates/check");
            Check("four checks hit GitHub once with the cache on", github.ListRequests(github.Repository) == 1, github.ListRequests(github.Repository).ToString());
        }

        // Кэш выключен: каждый раз свежие данные
        await using var fresh = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease> { TestSigning.Release("v1.0.0", RandomBytes(41)) });
        await using (var uncached = await StartUpdateServerAsync(fresh, c => c.UpdateCacheSeconds = 0))
        {
            var store = uncached.App.Services.GetRequiredService<IdentityStore>();
            var user = await store.CreateLocalDevelopmentSessionAsync("NoCache User", TimeSpan.FromHours(1));
            await GetAsync(uncached.BaseUrl, user.Token, "/api/v1/updates/check");
            await GetAsync(uncached.BaseUrl, user.Token, "/api/v1/updates/check");
            Check("with the cache off every check goes to GitHub", fresh.ListRequests(fresh.Repository) == 2);

            fresh.Releases.Add(TestSigning.Release("v1.2.0", RandomBytes(42)));
            var updated = await GetAsync(uncached.BaseUrl, user.Token, "/api/v1/updates/check");
            Check("a new release shows up immediately without the cache", StableTag(updated.Body) == "v1.2.0");
        }

        // GitHub лёг: отдаём прошлый удачный ответ, а не ошибку
        await using var outage = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease> { TestSigning.Release("v1.0.0", RandomBytes(43)) });
        await using (var server = await StartUpdateServerAsync(outage, c => c.UpdateCacheSeconds = 1))
        {
            var store = server.App.Services.GetRequiredService<IdentityStore>();
            var user = await store.CreateLocalDevelopmentSessionAsync("Outage User", TimeSpan.FromHours(1));
            var first = await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/check");
            Check("first check works", first.Status == 200 && StableTag(first.Body) == "v1.0.0");

            await Task.Delay(1300);
            outage.Down = true;
            var stale = await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/check");
            Check("GitHub outage serves the last good list", stale.Status == 200 && StableTag(stale.Body) == "v1.0.0", stale.Status.ToString());
        }

        // Лёг до первого удачного ответа: честная ошибка
        await using var dead = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>());
        dead.Down = true;
        await using (var server = await StartUpdateServerAsync(dead, c => c.UpdateCacheSeconds = 60))
        {
            var store = server.App.Services.GetRequiredService<IdentityStore>();
            var user = await store.CreateLocalDevelopmentSessionAsync("Dead User", TimeSpan.FromHours(1));
            var failed = await GetAsync(server.BaseUrl, user.Token, "/api/v1/updates/check");
            Check("outage with nothing cached is a 502", failed.Status == 502, failed.Status.ToString());
        }
    }

    // ------------------------------------------------------------- порядок релизов

    private static async Task TestReleaseOrderingAsync()
    {
        Section("Release ordering");

        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v0.9.0", RandomBytes(50)),
            TestSigning.Release("v0.10.0", RandomBytes(51)),
            TestSigning.Release("v0.2.0", RandomBytes(52))
        });
        github.SetRepository(BetaRepo, new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.0.0-beta.9", RandomBytes(53), prerelease: true),
            TestSigning.Release("v1.0.0-beta.10", RandomBytes(54), prerelease: true),
            TestSigning.Release("v1.0.0-beta.2", RandomBytes(55), prerelease: true)
        });

        await using var server = await StartUpdateServerAsync(github, withBeta: true);
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var owner = await OwnerAsync(store, "Order Owner");
        await store.ChangeBetaAccessAsync(owner.User.Id, owner.User.Id, true);

        var body = await GetAsync(server.BaseUrl, owner.Token, "/api/v1/updates/check?channel=beta");
        Check("v0.10.0 beats v0.9.0 for stable", StableTag(body.Body) == "v0.10.0", body.Body);
        Check("beta.10 beats beta.9 and beta.2", BetaTag(body.Body) == "v1.0.0-beta.10", body.Body);

        // Сервер и клиент собраны из одного исходника SemVer: ведут себя одинаково
        Check("client: beta.10 > beta.9", UpdateService.IsNewer("1.0.0-beta.10", "1.0.0-beta.9"));
        Check("client: final > prerelease", UpdateService.IsNewer("1.0.0", "1.0.0-rc.1"));
        Check("server: beta.11 > beta.2", UpdateEndpoints.CompareTags("v2.0.0-beta.11", "v2.0.0-beta.2") > 0);
        Check("server: garbage tag never wins", UpdateEndpoints.CompareTags("latest", "0.0.1") < 0);
    }

    // ------------------------------------------------------------- размер тела запроса

    private static async Task TestBodyLimitsAsync()
    {
        Section("Request body limits do not depend on rate limiting");

        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>());
        foreach (var rateLimited in new[] { false, true })
        {
            await using var server = await StartUpdateServerAsync(github, c => c.EnableRateLimiting = rateLimited);
            using var http = new HttpClient();

            var rejected = false;
            try
            {
                using var big = new StringContent(new string('a', 400 * 1024), System.Text.Encoding.UTF8, "application/json");
                using var response = await http.PostAsync(server.BaseUrl + "/api/v1/auth/telegram/complete", big);
                rejected = (int)response.StatusCode == 413;
            }
            catch (HttpRequestException) { rejected = true; }
            Check($"oversized JSON body is refused (rate limiting {(rateLimited ? "on" : "off")})", rejected);

            using var small = new StringContent("{\"requestId\":\"x\"}", System.Text.Encoding.UTF8, "application/json");
            using var ok = await http.PostAsync(server.BaseUrl + "/api/v1/auth/telegram/complete", small);
            Check($"normal body still reaches the handler (rate limiting {(rateLimited ? "on" : "off")})", (int)ok.StatusCode is 401 or 422);
        }
    }

    // ------------------------------------------------------------- лимиты на обновления

    private static async Task TestUpdateRateLimitsAsync()
    {
        Section("Update endpoints are rate limited");

        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>
        {
            TestSigning.Release("v1.0.0", RandomBytes(60))
        });
        await using var server = await StartUpdateServerAsync(github, c =>
        {
            c.EnableRateLimiting = true;
            c.UpdateRateLimitPerMinute = 3;
            c.RateLimitPerMinute = 1000;
            c.UpdateCacheSeconds = 60;
        });
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var a = await store.CreateLocalDevelopmentSessionAsync("Limit A", TimeSpan.FromHours(1));
        var b = await store.CreateLocalDevelopmentSessionAsync("Limit B", TimeSpan.FromHours(1));

        var statuses = new List<int>();
        for (var i = 0; i < 5; i++)
            statuses.Add((await GetAsync(server.BaseUrl, a.Token, "/api/v1/updates/check")).Status);
        Check("session is throttled after its limit", statuses.Take(3).All(s => s == 200) && statuses.Skip(3).All(s => s == 429), string.Join(",", statuses));

        var other = await GetAsync(server.BaseUrl, b.Token, "/api/v1/updates/check");
        Check("another session on the same address is not blocked by the first", other.Status == 200, other.Status.ToString());

        // Подбор случайных токенов не даёт каждый раз новое ведро: общий потолок по адресу
        var random = new List<int>();
        for (var i = 0; i < 25; i++)
            random.Add((await GetAsync(server.BaseUrl, "random-token-" + i, "/api/v1/updates/check")).Status);
        Check("random bearer tokens still hit the per-address ceiling", random.Contains(429), string.Join(",", random));

        // Загрузки обновлений тоже лимитируются, в отличие от файлов каталога
        await using var dl = await StartUpdateServerAsync(github, c =>
        {
            c.EnableRateLimiting = true;
            c.UpdateRateLimitPerMinute = 2;
            c.UpdateCacheSeconds = 60;
        });
        var dlStore = dl.App.Services.GetRequiredService<IdentityStore>();
        var user = await dlStore.CreateLocalDevelopmentSessionAsync("Limit Download", TimeSpan.FromHours(1));
        var codes = new List<int>();
        for (var i = 0; i < 4; i++)
            codes.Add((await GetAsync(dl.BaseUrl, user.Token, "/api/v1/updates/download?channel=stable&tag=v1.0.0.sha256")).Status);
        Check("update downloads are not exempt from limiting", codes.Contains(429), string.Join(",", codes));
    }

    // ------------------------------------------------------------- reverse proxy

    private static async Task TestProxyHeadersAsync()
    {
        Section("Reverse proxy headers");

        await using var github = await FakeGitHub.StartAsync(new List<FakeGitHub.FakeRelease>());

        async Task<List<int>> Hit(RunningServer server, string forwardedFor, int count)
        {
            using var http = new HttpClient();
            var result = new List<int>();
            for (var i = 0; i < count; i++)
            {
                using var request = new HttpRequestMessage(HttpMethod.Get, server.BaseUrl + "/api/v1/health");
                request.Headers.Add("X-Forwarded-For", forwardedFor);
                using var response = await http.SendAsync(request);
                result.Add((int)response.StatusCode);
            }
            return result;
        }

        await using (var proxied = await StartUpdateServerAsync(github, c => { c.EnableRateLimiting = true; c.RateLimitPerMinute = 2; c.BehindProxy = true; }))
        {
            var first = await Hit(proxied, "203.0.113.7", 3);
            var second = await Hit(proxied, "203.0.113.8", 1);
            Check("behind a proxy clients are counted by their forwarded address", first[2] == 429 && second[0] == 200, string.Join(",", first) + " / " + string.Join(",", second));
        }

        await using (var direct = await StartUpdateServerAsync(github, c => { c.EnableRateLimiting = true; c.RateLimitPerMinute = 2; c.BehindProxy = false; }))
        {
            var spoofed = new List<int>();
            for (var i = 0; i < 4; i++) spoofed.AddRange(await Hit(direct, "198.51.100." + i, 1));
            Check("without a proxy the header cannot be used to dodge the limit", spoofed.Contains(429), string.Join(",", spoofed));
        }
    }

    // ------------------------------------------------------------- SSRF: остальные ветки

    private static async Task TestSsrfResolvedAsync()
    {
        Section("SSRF guard: resolution and edge cases");

        Check("loopback literal is blocked before any network call",
            await SsrfGuard.ValidateResolvedAsync("http://127.0.0.1/a.zip", CancellationToken.None) != null);
        Check("localhost name is blocked", await SsrfGuard.ValidateResolvedAsync("http://localhost/a.zip", CancellationToken.None) != null);
        Check("subdomain of localhost is blocked", await SsrfGuard.ValidateResolvedAsync("http://app.localhost/a.zip", CancellationToken.None) != null);
        Check("a public literal passes without DNS", await SsrfGuard.ValidateResolvedAsync("https://8.8.8.8/a.zip", CancellationToken.None) == null);
        Check("ipv6 loopback literal is blocked", SsrfGuard.ValidateUrl("http://[::1]/a.zip") != null);
        Check("ipv6 link-local literal is blocked", SsrfGuard.ValidateUrl("http://[fe80::1]/a.zip") != null);
        Check("ipv4-mapped private literal is blocked", SsrfGuard.ValidateUrl("http://[::ffff:10.0.0.1]/a.zip") != null);

        var unresolved = await SsrfGuard.ValidateResolvedAsync("https://no-such-host.invalid/a.zip", CancellationToken.None);
        Check("a name that does not resolve is refused, not allowed", unresolved != null && unresolved.Contains("не разрешается"), unresolved);

        Check("syntax-only accepts a loopback address (test mode)", SsrfGuard.ValidateUrlSyntaxOnly("http://127.0.0.1:5000/a.zip") == null);
        Check("syntax-only still rejects other schemes", SsrfGuard.ValidateUrlSyntaxOnly("ftp://x/a") != null);
        Check("syntax-only still rejects credentials in the address", SsrfGuard.ValidateUrlSyntaxOnly("http://u:p@host/a") != null);
        Check("syntax-only rejects empty", SsrfGuard.ValidateUrlSyntaxOnly("") != null);
        Check("syntax-only rejects garbage", SsrfGuard.ValidateUrlSyntaxOnly("not a url") != null);

        Check("0.0.0.0 is blocked", SsrfGuard.IsBlockedAddress(System.Net.IPAddress.Any));
        Check("ipv6 any is blocked", SsrfGuard.IsBlockedAddress(System.Net.IPAddress.IPv6Any));
        Check("multicast is blocked", SsrfGuard.IsBlockedAddress(System.Net.IPAddress.Parse("224.0.0.1")));
        Check("reserved 240/4 is blocked", SsrfGuard.IsBlockedAddress(System.Net.IPAddress.Parse("250.1.2.3")));
        Check("ipv6 site-local is blocked", SsrfGuard.IsBlockedAddress(System.Net.IPAddress.Parse("fec0::1")));
        Check("ordinary ipv6 is allowed", !SsrfGuard.IsBlockedAddress(System.Net.IPAddress.Parse("2606:4700:4700::1111")));
        Check("172.15 is allowed (outside the private block)", !SsrfGuard.IsBlockedAddress(System.Net.IPAddress.Parse("172.15.0.1")));
        Check("100.63 is allowed (outside CGNAT)", !SsrfGuard.IsBlockedAddress(System.Net.IPAddress.Parse("100.63.0.1")));
    }
}

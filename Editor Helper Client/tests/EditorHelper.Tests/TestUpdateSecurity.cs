using System.IO;
using System.Net.Http;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Shared;

namespace EditorHelper.Tests;

/// <summary>
/// Проверки безопасности обновлений и загрузок: версии, подпись, откат версии,
/// обрывы сети, небезопасные адреса и имена файлов. Сервер поднимается на
/// loopback, наружу ничего не ходит.
/// </summary>
internal static class TestUpdateSecurity
{
    private static Action<string, bool, string?> _check = null!;
    private static Action<string> _section = null!;

    // Ключ, которому клиент в тестах доверяет, и посторонний
    private static readonly ECDsa Trusted = UpdateSignature.GenerateKey();
    private static readonly ECDsa Stranger = UpdateSignature.GenerateKey();
    private static readonly string TrustedPem = Trusted.ExportSubjectPublicKeyInfoPem();
    private static readonly string StrangerPem = Stranger.ExportSubjectPublicKeyInfoPem();

    private const string StablePath = "/api/v1/updates/download?channel=stable&tag=v9.9.9";

    private static void Check(string name, bool ok, string? detail = null) => _check(name, ok, detail);

    public static async Task RunAsync(Action<string, bool, string?> check, Action<string> section)
    {
        _check = check;
        _section = section;

        TestSemVer();
        TestSignature();
        await TestDownloadSecurityAsync();
        await TestNetworkFailuresAsync();
        TestUnsafeInstallerNames();
        TestAddressAndSession();
        await TestLogoutOfflineAsync();
        await TestDownloadServiceSafetyAsync();
    }

    // ------------------------------------------------------------- хелперы

    public static UpdateService NewService(FakeUpdateServer api, params string[] keys) =>
        new(api.BaseUrl, new SessionService(api.BaseUrl),
            keys.Length == 0 ? new[] { TrustedPem } : keys,
            retryDelays: new[] { TimeSpan.FromMilliseconds(20), TimeSpan.FromMilliseconds(20) });

    /// <summary>
    /// Выкладывает релиз на фейковый сервер: установщик, сумма и подпись.
    /// Каждый кусок можно испортить или не выкладывать.
    /// </summary>
    public static void Publish(
        FakeUpdateServer api, string tag, byte[] payload,
        ECDsa? signer = null, string? signVersion = null,
        bool withSha = true, bool withSig = true,
        string? shaOverride = null, bool registerInstaller = true)
    {
        var path = $"/api/v1/updates/download?channel=stable&tag={tag}";
        var name = $"EditorHelper-Setup-{tag.TrimStart('v')}.exe";
        var sha = Convert.ToHexString(SHA256.HashData(payload)).ToLowerInvariant();

        if (registerInstaller) api.File(path, payload);

        if (withSha)
            api.File(path + ".sha256", Encoding.ASCII.GetBytes((shaOverride ?? sha) + "  " + name));

        if (withSig)
        {
            var signature = UpdateSignature.Sign(signer ?? Trusted, signVersion ?? tag, sha, name);
            api.File(path + ".sig", Encoding.ASCII.GetBytes(signature));
        }
    }

    private static string TempFolder() =>
        Path.Combine(Path.GetTempPath(), "eh-update-sec-" + Guid.NewGuid().ToString("N"));

    private static string[] FilesIn(string folder) =>
        Directory.Exists(folder) ? Directory.GetFiles(folder) : Array.Empty<string>();

    private static byte[] RandomPayload(int size = 4096)
    {
        var data = new byte[size];
        new Random(11).NextBytes(data);
        return data;
    }

    private static async Task<UpdateRelease> OfferedAsync(FakeUpdateServer api, UpdateService service)
    {
        api.CheckResponse = TestUpdateService.CheckJson("v9.9.9", prerelease: false, beta: false);
        var result = await service.CheckAsync(false);
        return result.Stable!;
    }

    // ------------------------------------------------------------- SemVer

    private static void TestSemVer()
    {
        _section("SemVer");

        Check("beta.10 is newer than beta.9", SemVer.IsNewer("1.0.0-beta.10", "1.0.0-beta.9"));
        Check("beta.9 is not newer than beta.10", !SemVer.IsNewer("1.0.0-beta.9", "1.0.0-beta.10"));
        Check("stable is newer than its prerelease", SemVer.IsNewer("1.0.0", "1.0.0-beta.5"));
        Check("prerelease is not newer than its stable", !SemVer.IsNewer("1.0.0-rc.1", "1.0.0"));
        Check("next patch beats previous stable", SemVer.IsNewer("1.0.1-beta.1", "1.0.0"));
        Check("v prefix is ignored", SemVer.Compare("v1.2.3", "1.2.3") == 0);
        Check("build metadata is ignored", SemVer.Compare("1.2.3+abc", "1.2.3+xyz") == 0);
        Check("numeric identifier is lower than alphanumeric", SemVer.IsNewer("1.0.0-alpha", "1.0.0-1"));
        Check("shorter prerelease set is lower", SemVer.IsNewer("1.0.0-alpha.1", "1.0.0-alpha"));
        Check("alphanumeric identifiers compare ordinally", SemVer.IsNewer("1.0.0-beta", "1.0.0-alpha"));
        Check("two-digit parts compare numerically", SemVer.IsNewer("0.10.0", "0.9.0"));

        foreach (var junk in new[] { "latest", "", "   ", "1.2.3.4", "1.-2.3", "a.b.c", "1.0.0-", "1.0.0-beta..1" })
            Check($"garbage \"{junk}\" rejected", !SemVer.TryParse(junk, out _));
        Check("null rejected", !SemVer.TryParse(null, out _));

        Check("garbage is never newer than a real version", !SemVer.IsNewer("latest", "1.0.0"));
        Check("real version is never compared against garbage as newer", !SemVer.IsNewer("1.0.0", "latest"));

        var tags = new[] { "v1.0.0", "junk", "v1.0.0-beta.10", "v0.10.0", "v0.9.0", "v1.0.0-beta.2" };
        var sorted = tags.OrderBy(t => t, SemVer.TagComparer).ToArray();
        Check("TagComparer orders tags numerically",
            string.Join(" ", sorted) == "junk v0.9.0 v0.10.0 v1.0.0-beta.2 v1.0.0-beta.10 v1.0.0",
            string.Join(" ", sorted));

        var parsed = SemVer.TryParse("v2.3.4-beta.1+build5");
        Check("parsed parts are correct",
            parsed is { Major: 2, Minor: 3, Patch: 4, PreRelease: "beta.1" } && parsed.ToString() == "2.3.4-beta.1");

        var current = UpdateService.CurrentVersion;
        Check("current version is a valid SemVer", !string.IsNullOrWhiteSpace(current) && SemVer.TryParse(current, out _), current);
        Check("current version is not the 0.0.0 fallback", current != "0.0.0", current);
    }

    // ------------------------------------------------------------- подпись

    private static void TestSignature()
    {
        _section("Update signature");

        const string name = "EditorHelper-Setup-1.2.0.exe";
        var sha = Convert.ToHexString(SHA256.HashData(RandomPayload())).ToLowerInvariant();
        var good = UpdateSignature.Sign(Trusted, "1.2.0", sha, name);

        UpdateSignature.Result Verify(string sig, string version = "1.2.0", string? hash = null, string file = name, params string[] keys) =>
            UpdateSignature.Verify(keys.Length == 0 ? new[] { TrustedPem } : keys, sig, version, hash ?? sha, file);

        Check("valid signature accepted", Verify(good) == UpdateSignature.Result.Valid);
        Check("v-prefixed version counts as the same version", Verify(good, "v1.2.0") == UpdateSignature.Result.Valid);
        Check("uppercase hash counts as the same hash", Verify(good, hash: sha.ToUpperInvariant()) == UpdateSignature.Result.Valid);
        Check("foreign key rejected", Verify(good, keys: StrangerPem) == UpdateSignature.Result.Invalid);
        Check("signature of another version rejected", Verify(good, "1.2.1") == UpdateSignature.Result.Invalid);
        Check("signature for another prerelease rejected", Verify(good, "1.2.0-beta.1") == UpdateSignature.Result.Invalid);
        Check("signature of another hash rejected",
            Verify(good, hash: new string('a', 64)) == UpdateSignature.Result.Invalid);
        Check("signature of another file name rejected",
            Verify(good, file: "EditorHelper-Setup-9.9.9.exe") == UpdateSignature.Result.Invalid);

        Check("not base64 is malformed", Verify("!!!not base64!!!") == UpdateSignature.Result.Malformed);
        Check("short signature is malformed", Verify("AAAA") == UpdateSignature.Result.Malformed);
        Check("empty signature is malformed", Verify("") == UpdateSignature.Result.Malformed);

        var flipped = Convert.FromBase64String(good);
        flipped[10] ^= 0xFF;
        Check("flipped bit rejected", Verify(Convert.ToBase64String(flipped)) == UpdateSignature.Result.Invalid);

        Check("no trusted keys means no trust",
            UpdateSignature.Verify(Array.Empty<string>(), good, "1.2.0", sha, name) == UpdateSignature.Result.NoTrustedKeys);
        Check("blank keys do not count as keys",
            UpdateSignature.Verify(new[] { "", "  " }, good, "1.2.0", sha, name) == UpdateSignature.Result.NoTrustedKeys);

        // Ротация: подпись старым ключом проходит, пока он в списке, новым тоже
        Check("rotation: old key still trusted next to the new one",
            Verify(good, keys: new[] { StrangerPem, TrustedPem }) == UpdateSignature.Result.Valid);
        var byNew = UpdateSignature.Sign(Stranger, "1.2.0", sha, name);
        Check("rotation: new key accepted too",
            Verify(byNew, keys: new[] { StrangerPem, TrustedPem }) == UpdateSignature.Result.Valid);
        Check("rotation: retired key rejected",
            Verify(good, keys: StrangerPem) == UpdateSignature.Result.Invalid);
        // Мусорный PEM в списке не должен ронять проверку по остальным ключам
        string? brokenKeyDetail = null;
        var brokenKeyOk = false;
        try { brokenKeyOk = Verify(good, keys: new[] { "not a pem", TrustedPem }) == UpdateSignature.Result.Valid; }
        catch (Exception ex) { brokenKeyDetail = ex.GetType().Name + ": " + ex.Message; }
        Check("broken key in the list does not cancel the others", brokenKeyOk, brokenKeyDetail);
    }

    // ------------------------------------------------------------- проверки загрузки

    private static async Task TestDownloadSecurityAsync()
    {
        _section("Update download security");
        var payload = RandomPayload();

        // Нет подписи: отказ до начала загрузки
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload, withSig: false);
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var ex = await CatchAsync<InvalidDataException>(() => service.DownloadInstallerAsync(release, folder));
            Check("release without signature refused", ex != null && ex.Message.Contains("подписан"), ex?.Message);
            Check("installer not even downloaded without signature", api.Hits(StablePath) == 0);
            Check("nothing left on disk without signature", FilesIn(folder).Length == 0);
            Cleanup(folder);
        }

        // Подпись чужим ключом
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload, signer: Stranger);
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var ex = await CatchAsync<InvalidDataException>(() => service.DownloadInstallerAsync(release, folder));
            Check("signature from untrusted key rejected", ex != null && ex.Message.Contains("Подпись"), ex?.Message);
            Check("untrusted signature leaves no installer or .part", FilesIn(folder).Length == 0,
                string.Join(", ", FilesIn(folder)));
            Cleanup(folder);
        }

        // Откат версии: подпись от старой версии под новым тегом
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload, signVersion: "1.0.0");
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var ex = await CatchAsync<InvalidDataException>(() => service.DownloadInstallerAsync(release, folder));
            Check("old version's signature under a new tag rejected", ex != null, ex?.Message);
            Check("rollback attempt leaves nothing on disk", FilesIn(folder).Length == 0);
            Cleanup(folder);
        }

        // Подпись повреждена
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload);
            api.File(StablePath + ".sig", Encoding.ASCII.GetBytes("this is not a signature"));
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var ex = await CatchAsync<InvalidDataException>(() => service.DownloadInstallerAsync(release, folder));
            Check("garbled signature rejected", ex != null && FilesIn(folder).Length == 0, ex?.Message);
            Cleanup(folder);
        }

        // Клиент без доверенных ключей ничего не принимает
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload);
            var service = new UpdateService(api.BaseUrl, new SessionService(api.BaseUrl),
                trustedKeys: Array.Empty<string>(),
                retryDelays: new[] { TimeSpan.FromMilliseconds(10) });
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var ex = await CatchAsync<InvalidDataException>(() => service.DownloadInstallerAsync(release, folder));
            Check("client without trusted keys installs nothing", ex != null && FilesIn(folder).Length == 0, ex?.Message);
            Cleanup(folder);
        }

        // Успех: остаётся только готовый файл, без .part
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload);
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var path = await service.DownloadInstallerAsync(release, folder);
            var files = FilesIn(folder);
            Check("signed installer downloaded", File.Exists(path) && File.ReadAllBytes(path).SequenceEqual(payload));
            Check("no .part left after success", files.Length == 1 && !files[0].EndsWith(".part"), string.Join(", ", files));
            Cleanup(folder);
        }
    }

    // ------------------------------------------------------------- нестабильная сеть

    private static async Task TestNetworkFailuresAsync()
    {
        _section("Update download on a flaky network");
        var payload = RandomPayload(64 * 1024);

        // Первая попытка обрывается, вторая проходит
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload, registerInstaller: false);
            api.FlakyFile(StablePath, payload, failures: 1);
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var path = await service.DownloadInstallerAsync(release, folder);
            Check("truncated download is retried and succeeds", File.ReadAllBytes(path).SequenceEqual(payload));
            Check("exactly two attempts were needed", api.Hits(StablePath) == 2, "hits = " + api.Hits(StablePath));
            Check("no .part after a retried download", FilesIn(folder).All(f => !f.EndsWith(".part")));
            Cleanup(folder);
        }

        // Рвётся каждый раз
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload, registerInstaller: false);
            api.FlakyFile(StablePath, payload, failures: 99);
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            var ex = await CatchAsync<IOException>(() => service.DownloadInstallerAsync(release, folder));
            Check("download that never completes ends with an IOException", ex != null, ex?.GetType().Name);
            Check("gave up after three attempts", api.Hits(StablePath) == 3, "hits = " + api.Hits(StablePath));
            Check("no installer or .part after the failure", FilesIn(folder).Length == 0, string.Join(", ", FilesIn(folder)));
            Cleanup(folder);
        }

        // Отмена посреди загрузки
        {
            using var api = new FakeUpdateServer();
            Publish(api, "v9.9.9", payload, registerInstaller: false);
            api.HangingFile(StablePath);
            var service = NewService(api);
            var release = await OfferedAsync(api, service);
            var folder = TempFolder();

            using var cts = new CancellationTokenSource();
            cts.CancelAfter(400);
            var canceled = false;
            try { await service.DownloadInstallerAsync(release, folder, ct: cts.Token); }
            catch (OperationCanceledException) { canceled = true; }

            Check("cancellation stops the download", canceled);
            Check("cancellation removes the .part file", FilesIn(folder).Length == 0, string.Join(", ", FilesIn(folder)));
            Cleanup(folder);
        }
    }

    // ------------------------------------------------------------- имена установщика

    private static void TestUnsafeInstallerNames()
    {
        _section("Installer name validation");

        using var api = new FakeUpdateServer();
        var service = NewService(api);

        foreach (var name in new[]
                 {
                     @"..\x.exe", @"C:\x.exe", "other.exe", "EditorHelper-Setup-1.0.0.zip",
                     @"sub\EditorHelper-Setup-1.0.0.exe", "../EditorHelper-Setup-1.0.0.exe", ""
                 })
        {
            var release = new UpdateRelease
            {
                Tag = "v9.9.9", Version = "9.9.9", SizeBytes = 1000,
                InstallerUrl = StablePath, InstallerName = name
            };
            var folder = TempFolder();

            InvalidDataException? ex = null;
            try { service.DownloadInstallerAsync(release, folder).GetAwaiter().GetResult(); }
            catch (InvalidDataException e) { ex = e; }
            catch (Exception e) { ex = null; Check($"unsafe name \"{name}\" gives the wrong error", false, e.GetType().Name); }

            Check($"unsafe installer name \"{name}\" rejected", ex != null);
            Check($"nothing written for \"{name}\"", FilesIn(folder).Length == 0);
            Cleanup(folder);
        }

        Check("proper installer name accepted", UpdateService.IsSafeInstallerName("EditorHelper-Setup-1.2.3-beta.1.exe"));
    }

    // ------------------------------------------------------------- адреса и сессия

    private static void TestAddressAndSession()
    {
        _section("Insecure addresses");

        var session = new SessionService("https://example.com");

        var rejected = false;
        try { _ = new UpdateService("http://example.com", session); }
        catch (ArgumentException) { rejected = true; }
        Check("update service refuses plain http to a remote host", rejected);

        var ftp = false;
        try { _ = new UpdateService("ftp://example.com", session); }
        catch (ArgumentException) { ftp = true; }
        Check("update service refuses non-http schemes", ftp);

        var ok = true;
        try
        {
            _ = new UpdateService("https://example.com/", session);
            _ = new UpdateService("http://127.0.0.1:5080", session);
            _ = new UpdateService("http://localhost:5080", session);
        }
        catch { ok = false; }
        Check("https and local development addresses are allowed", ok);

        // Токен по небезопасному адресу не уходит
        var insecure = new SessionService("http://example.com");
        insecure.SetSessionTokenForTests("secret-token");
        using var request = new HttpRequestMessage(HttpMethod.Get, "http://example.com/x");
        insecure.ApplyAuthorization(request);
        Check("session token is not attached to a plain-http remote address", request.Headers.Authorization == null);

        var threw = false;
        try { insecure.StartTelegramLoginAsync().GetAwaiter().GetResult(); }
        catch (InvalidOperationException) { threw = true; }
        Check("login over plain http to a remote host is refused", threw);

        var secure = new SessionService("https://example.com");
        secure.SetSessionTokenForTests("secret-token");
        using var secureRequest = new HttpRequestMessage(HttpMethod.Get, "https://example.com/x");
        secure.ApplyAuthorization(secureRequest);
        Check("session token is attached over https", secureRequest.Headers.Authorization?.Parameter == "secret-token");

        var local = new SessionService("http://127.0.0.1:5080");
        local.SetSessionTokenForTests("secret-token");
        using var localRequest = new HttpRequestMessage(HttpMethod.Get, "http://127.0.0.1:5080/x");
        local.ApplyAuthorization(localRequest);
        Check("session token is attached to the local dev server", localRequest.Headers.Authorization != null);
    }

    private static async Task TestLogoutOfflineAsync()
    {
        _section("Offline logout");

        // Настоящий session.bin пользователя не должен пострадать от теста
        var tokenFile = Path.Combine(AppPaths.UserDataFolder, "session.bin");
        var backup = File.Exists(tokenFile) ? File.ReadAllBytes(tokenFile) : null;

        try
        {
            File.WriteAllBytes(tokenFile, new byte[] { 1, 2, 3 });

            // Порт 1 никто не слушает: сервер «недоступен»
            var session = new SessionService("http://127.0.0.1:1");
            session.SetSessionTokenForTests("token");

            var threw = false;
            try { await session.LogoutAsync(); }
            catch { threw = true; }

            Check("logout does not throw when the server is unreachable", !threw);
            Check("logout clears the local user", session.CurrentUser == null);
            Check("logout deletes the stored token even offline", !File.Exists(tokenFile));
        }
        finally
        {
            if (backup != null) File.WriteAllBytes(tokenFile, backup);
            else if (File.Exists(tokenFile)) File.Delete(tokenFile);
        }
    }

    // ------------------------------------------------------------- DownloadService

    private static async Task TestDownloadServiceSafetyAsync()
    {
        _section("Resource download safety");

        Check("path traversal is cut to the file name", DownloadService.SafeFileName(@"..\..\x.exe") == "x.exe");
        Check("absolute path is cut to the file name", DownloadService.SafeFileName(@"C:\evil\a.zip") == "a.zip");
        Check("forward slashes are handled", DownloadService.SafeFileName("a/b/c.jsx") == "c.jsx");
        Check("plain name stays as is", DownloadService.SafeFileName("preset.ffx") == "preset.ffx");
        Check("trailing dots are trimmed", DownloadService.SafeFileName("name.zip.") == "name.zip");

        foreach (var bad in new[] { "..", ".", "", "   ", @"dir\" })
        {
            var threw = false;
            try { DownloadService.SafeFileName(bad); }
            catch (InvalidOperationException) { threw = true; }
            Check($"file name \"{bad}\" rejected", threw);
        }

        var payload = Encoding.UTF8.GetBytes("editor-helper-resource-payload");
        var hash = Convert.ToHexString(SHA256.HashData(payload)).ToLowerInvariant();
        var root = Path.Combine(AppContext.BaseDirectory, "TestOutput", "dl-safety");
        if (Directory.Exists(root)) Directory.Delete(root, true);
        var folder = Path.Combine(root, "inner", "downloads");

        using var server = new LoopbackHttpServer(async stream =>
        {
            var head = "HTTP/1.1 200 OK\r\nContent-Length: " + payload.Length +
                       "\r\nContent-Type: application/octet-stream\r\n\r\n";
            await stream.WriteAsync(Encoding.ASCII.GetBytes(head));
            await stream.WriteAsync(payload);
        });

        var service = new DownloadService(folder);

        // Имя с обходом пути не выводит файл из папки загрузок
        var evilName = "evil-" + Guid.NewGuid().ToString("N") + ".bin";
        var traversal = new Resource
        {
            Id = "t", Slug = "t", Title = "T",
            FileName = @"..\..\" + evilName, DownloadUrl = server.Url, Checksum = "sha256:" + hash
        };
        var saved = await service.DownloadResourceAsync(traversal, overwrite: true);
        Check("traversal name is saved inside the downloads folder",
            Path.GetFullPath(saved.FilePath) == Path.GetFullPath(Path.Combine(folder, evilName)), saved.FilePath);
        Check("nothing written outside the downloads folder",
            !File.Exists(Path.Combine(root, evilName)) && !File.Exists(Path.Combine(root, "inner", evilName)));

        // Существующий файл с неверной суммой не принимается за готовый
        var resource = new Resource
        {
            Id = "r", Slug = "r", Title = "R",
            FileName = "a.bin", DownloadUrl = server.Url, Checksum = "sha256:" + hash
        };
        var target = Path.Combine(folder, "a.bin");
        await File.WriteAllTextAsync(target, "junk that is not the real file");

        var fixedUp = await service.DownloadResourceAsync(resource);
        Check("existing file with a wrong checksum is downloaded again", !fixedUp.WasSkipped);
        Check("the replacement matches the checksum", File.ReadAllBytes(target).SequenceEqual(payload));
        Check("replacement is reported as verified", fixedUp.Checksum == ChecksumStatus.Verified);

        // С верной суммой: пропускаем без загрузки
        var skipped = await service.DownloadResourceAsync(resource);
        Check("existing file with the right checksum is skipped", skipped.WasSkipped);
        Check("skipped file is reported as verified", skipped.Checksum == ChecksumStatus.Verified);

        // Незащищённая ссылка не открывается
        var insecure = new Resource
        {
            Id = "i", Slug = "i", Title = "I",
            FileName = "i.zip", DownloadUrl = "http://example.com/i.zip"
        };
        var refused = false;
        try { await service.DownloadResourceAsync(insecure, overwrite: true); }
        catch (InvalidOperationException ex) when (ex.Message.Contains("HTTPS")) { refused = true; }
        Check("plain http download link to a remote host is refused", refused);
        Check("refused link leaves no file", !File.Exists(Path.Combine(folder, "i.zip")));
    }

    // ------------------------------------------------------------- мелочи

    private static async Task<T?> CatchAsync<T>(Func<Task> action) where T : Exception
    {
        try { await action(); }
        catch (T ex) { return ex; }
        catch { return null; }
        return null;
    }

    private static void Cleanup(string folder)
    {
        try { if (Directory.Exists(folder)) Directory.Delete(folder, true); }
        catch { }
    }
}

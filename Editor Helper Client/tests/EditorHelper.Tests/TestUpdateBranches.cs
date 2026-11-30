using System.IO;
using System.Text;
using EditorHelper.Services;

namespace EditorHelper.Tests;

/// <summary>
/// Отказные ветки обновлений: ответы сервера с ошибками, битые подписи и суммы,
/// запуск установщика и безопасность ссылок.
/// </summary>
internal static class TestUpdateBranches
{
    private static Action<string, bool, string?> _check = null!;
    private static Action<string> _section = null!;

    private static void Check(string name, bool ok, string? detail = null) => _check(name, ok, detail);

    public static async Task RunAsync(Action<string, bool, string?> check, Action<string> section)
    {
        _check = check;
        _section = section;

        TestLauncher();
        TestVersionWrappers();
        TestBetaIsMandatory();
        await TestServerErrorsAsync();
        await TestBrokenArtifactsAsync();
    }

    // Бета обязательна для аккаунтов с доступом: выбора у тестера нет, а из двух каналов
    // предлагается более новая версия
    private static void TestBetaIsMandatory()
    {
        _section("Beta channel is mandatory for testers");
        UpdateRelease R(string v) => new() { Tag = "v" + v, Version = v };

        Check("a tester is offered the beta without any setting",
            new UpdateService.UpdateCheck(R("0.5.3"), R("0.5.4-beta.2"), BetaAllowed: true).Candidate?.Version == "0.5.4-beta.2");
        Check("a tester gets the stable release once it is newer than the beta",
            new UpdateService.UpdateCheck(R("0.5.4"), R("0.5.4-beta.2"), BetaAllowed: true).Candidate?.Version == "0.5.4");
        Check("a tester still gets stable when no beta is published",
            new UpdateService.UpdateCheck(R("0.5.4"), null, BetaAllowed: true).Candidate?.Version == "0.5.4");
        Check("a tester gets the beta when there is no stable release at all",
            new UpdateService.UpdateCheck(null, R("0.5.4-beta.2"), BetaAllowed: true).Candidate?.Version == "0.5.4-beta.2");
        Check("a user without access never gets the beta",
            new UpdateService.UpdateCheck(R("0.5.3"), R("0.5.4-beta.2"), BetaAllowed: false).Candidate?.Version == "0.5.3");
    }

    private static void TestLauncher()
    {
        _section("Update launcher");

        var info = UpdateLauncher.BuildStartInfo(@"C:\Users\me\AppData\Local\EditorHelper\updates\EditorHelper-Setup-1.0.0.exe",
            @"C:\Program Files\Editor Helper\", 4242);
        Check("installer is the process to start", info.FileName.EndsWith("EditorHelper-Setup-1.0.0.exe"));
        Check("update mode flag passed", info.Arguments.StartsWith("--update "));
        Check("app pid passed so the installer waits for it", info.Arguments.Contains("--wait-pid 4242"));
        Check("install folder is quoted and has no trailing slash",
            info.Arguments.EndsWith("--install-dir \"C:\\Program Files\\Editor Helper\""), info.Arguments);
        Check("working directory is the download folder", info.WorkingDirectory!.EndsWith("updates"));

        Check("https link is safe", UpdateLauncher.IsSafeWebUrl("https://github.com/o/r/releases/tag/v1"));
        Check("http link is safe", UpdateLauncher.IsSafeWebUrl("http://example.com/x"));
        foreach (var bad in new[] { "file:///C:/Windows/System32/calc.exe", @"C:\Windows\System32\calc.exe",
                     "ms-msdt:/id PCWDiagnostic", "javascript:alert(1)", "ftp://example.com/a", "", "not a url" })
            Check($"link \"{bad}\" is not opened", !UpdateLauncher.IsSafeWebUrl(bad));
        Check("null link is not opened", !UpdateLauncher.IsSafeWebUrl(null));
    }

    private static void TestVersionWrappers()
    {
        _section("Version helpers");

        Check("tuple parse of a beta version",
            UpdateService.TryParseVersion("v1.2.3-beta.4", out var v) && v == (1, 2, 3, "beta.4"));
        Check("tuple parse rejects garbage", !UpdateService.TryParseVersion("nope", out _));
        Check("major decides", UpdateService.CompareVersions((2, 0, 0, null), (1, 9, 9, null)) > 0);
        Check("minor decides", UpdateService.CompareVersions((1, 3, 0, null), (1, 2, 9, null)) > 0);
        Check("patch decides", UpdateService.CompareVersions((1, 2, 4, null), (1, 2, 3, null)) > 0);
        Check("stable beats prerelease", UpdateService.CompareVersions((1, 2, 3, null), (1, 2, 3, "beta.1")) > 0);
        Check("equal versions compare equal", UpdateService.CompareVersions((1, 2, 3, "rc.1"), (1, 2, 3, "rc.1")) == 0);
        Check("older loses", UpdateService.CompareVersions((0, 9, 0, null), (1, 0, 0, null)) < 0);
    }

    private static async Task TestServerErrorsAsync()
    {
        _section("Update server errors");

        using var api = new FakeUpdateServer();
        var service = TestUpdateSecurity.NewService(api);

        api.CheckStatus = 503;
        api.CheckResponse = "{\"message\":\"Обновления не настроены на сервере.\"}";
        string? message = null;
        try { await service.CheckAsync(false); } catch (InvalidOperationException ex) { message = ex.Message; }
        Check("server's own message reaches the user", message == "Обновления не настроены на сервере.", message);

        api.CheckStatus = 500;
        api.CheckResponse = "<html>boom</html>";
        message = null;
        try { await service.CheckAsync(false); } catch (InvalidOperationException ex) { message = ex.Message; }
        Check("a non-JSON error falls back to the status code", message != null && message.Contains("HTTP 500"), message);

        api.CheckStatus = 200;
        api.CheckResponse = "null";
        var empty = false;
        try { await service.CheckAsync(false); } catch (InvalidDataException) { empty = true; }
        Check("an empty answer is reported as invalid data", empty);

        // Релиз без ссылки на установщик
        var folder = Path.Combine(Path.GetTempPath(), "eh-branches-" + Guid.NewGuid().ToString("N"));
        try
        {
            var noUrl = new UpdateRelease { Tag = "v1.0.0", Version = "1.0.0", InstallerName = "EditorHelper-Setup-1.0.0.exe", InstallerUrl = "" };
            var refused = false;
            try { await service.DownloadInstallerAsync(noUrl, folder); } catch (InvalidOperationException) { refused = true; }
            Check("a release without an installer link is refused", refused);

            // Установщик не отдаётся (404) при том, что сумма и подпись есть
            TestUpdateSecurity.Publish(api, "v9.9.9", new byte[2048], registerInstaller: false);
            var release = await OfferedAsync(api, service);
            var missing = false;
            try { await service.DownloadInstallerAsync(release, folder); } catch (InvalidOperationException) { missing = true; }
            Check("a 404 on the installer file is an error, not a retry loop", missing);
            Check("nothing is left behind after the 404", !Directory.Exists(folder) || Directory.GetFiles(folder).Length == 0);
        }
        finally { try { Directory.Delete(folder, true); } catch { } }
    }

    private static async Task TestBrokenArtifactsAsync()
    {
        _section("Broken checksum and signature files");

        var payload = new byte[3000];
        new Random(5).NextBytes(payload);
        var folder = Path.Combine(Path.GetTempPath(), "eh-branches2-" + Guid.NewGuid().ToString("N"));

        async Task<string?> TryAsync(FakeUpdateServer api, UpdateService service)
        {
            var release = await OfferedAsync(api, service);
            try { await service.DownloadInstallerAsync(release, folder); return null; }
            catch (InvalidDataException ex) { return ex.Message; }
        }

        try
        {
            // Подпись не base64
            using (var api = new FakeUpdateServer())
            {
                TestUpdateSecurity.Publish(api, "v9.9.9", payload);
                api.File("/api/v1/updates/download?channel=stable&tag=v9.9.9.sig", Encoding.ASCII.GetBytes("this is !!! not base64"));
                var error = await TryAsync(api, TestUpdateSecurity.NewService(api));
                Check("a damaged signature file is rejected as damaged", error != null && error.Contains("повреждена"), error);
            }

            // Подпись нужной длины, но чужой формы
            using (var api = new FakeUpdateServer())
            {
                TestUpdateSecurity.Publish(api, "v9.9.9", payload);
                api.File("/api/v1/updates/download?channel=stable&tag=v9.9.9.sig", Encoding.ASCII.GetBytes(Convert.ToBase64String(new byte[10])));
                var error = await TryAsync(api, TestUpdateSecurity.NewService(api));
                Check("a signature of the wrong length is rejected", error != null && error.Contains("повреждена"), error);
            }

            // Огромный «ответ» вместо подписи считаем отсутствием подписи
            using (var api = new FakeUpdateServer())
            {
                TestUpdateSecurity.Publish(api, "v9.9.9", payload);
                api.File("/api/v1/updates/download?channel=stable&tag=v9.9.9.sig", new byte[10_000].Select(_ => (byte)'A').ToArray());
                var error = await TryAsync(api, TestUpdateSecurity.NewService(api));
                Check("an oversized signature answer counts as no signature", error != null && error.Contains("не подписан"), error);
            }

            // Мусор вместо контрольной суммы
            using (var api = new FakeUpdateServer())
            {
                TestUpdateSecurity.Publish(api, "v9.9.9", payload);
                api.File("/api/v1/updates/download?channel=stable&tag=v9.9.9.sha256", Encoding.ASCII.GetBytes("zzzz not a hash"));
                var error = await TryAsync(api, TestUpdateSecurity.NewService(api));
                Check("a garbage checksum counts as no checksum", error != null && error.Contains("контрольной суммы"), error);
            }

            // Клиент без ключей проверять не может
            using (var api = new FakeUpdateServer())
            {
                TestUpdateSecurity.Publish(api, "v9.9.9", payload);
                var noKeys = new UpdateService(api.BaseUrl, new SessionService(api.BaseUrl), Array.Empty<string>(),
                    retryDelays: new[] { TimeSpan.FromMilliseconds(10) });
                var error = await TryAsync(api, noKeys);
                Check("a client with no trusted keys refuses to install", error != null && error.Contains("нет ключей"), error);
            }

            Check("none of the failures left a file", !Directory.Exists(folder) || Directory.GetFiles(folder).Length == 0);
        }
        finally { try { Directory.Delete(folder, true); } catch { } }
    }

    private static async Task<UpdateRelease> OfferedAsync(FakeUpdateServer api, UpdateService service)
    {
        api.CheckResponse = TestUpdateService.CheckJson("v9.9.9", prerelease: false, beta: false);
        api.CheckStatus = 200;
        return (await service.CheckAsync(false)).Stable!;
    }
}

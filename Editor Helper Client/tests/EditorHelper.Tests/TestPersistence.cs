using System.IO;
using System.Net;
using System.Net.Http;
using System.Text;
using EditorHelper.Services;

namespace EditorHelper.Tests;

/// <summary>
/// Пользовательские данные не теряются: запись атомарная, повреждённый файл не затирается,
/// а когда сервер недоступен, показывается последний полученный каталог, а не пустой список.
/// </summary>
internal static class TestPersistence
{
    private sealed class StubHandler : HttpMessageHandler
    {
        public Func<HttpResponseMessage> Respond { get; set; } = () => new HttpResponseMessage(HttpStatusCode.OK);
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken) =>
            Task.FromResult(Respond());
    }

    private sealed class DownHandler : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken) =>
            throw new HttpRequestException("connection refused");
    }

    private static HttpResponseMessage Json(string body, HttpStatusCode code = HttpStatusCode.OK) =>
        new(code) { Content = new StringContent(body, Encoding.UTF8, "application/json") };

    private const string TwoCards =
        "{\"version\":\"1.0\",\"lastUpdated\":\"2026-11-14T10:00:00Z\",\"resources\":[" +
        "{\"id\":\"a\",\"slug\":\"a\",\"title\":\"Card A\",\"application\":\"After Effects\",\"type\":\"Plugin\"}," +
        "{\"id\":\"b\",\"slug\":\"b\",\"title\":\"Card B\",\"application\":\"Premiere Pro\",\"type\":\"Script\"}]}";

    public static void Run(Action<string, bool, string?> check, Action<string> section)
    {
        section("Safe user data");

        check("tests run in an isolated user data folder, not the real one",
            AppPaths.UserDataFolder.StartsWith(Path.GetTempPath(), StringComparison.OrdinalIgnoreCase), AppPaths.UserDataFolder);

        CrashLog.Write("test", new InvalidOperationException("boom-marker"));
        var secret = "Bearer abcdef1234567890SECRETVALUE";
        var cleaned = CrashLog.Sanitize($"fail {secret} at {Environment.GetFolderPath(Environment.SpecialFolder.UserProfile)}\\x.cs " + new string('a', 64));
        check("crash log hides tokens and the profile path", !cleaned.Contains("SECRETVALUE") && !cleaned.Contains(Environment.UserName + "\\") && !cleaned.Contains(new string('a', 64)) && cleaned.Contains("%USERPROFILE%"), cleaned);
        File.WriteAllText(CrashLog.FilePath, new string('x', 210 * 1024));
        CrashLog.Write("test", new InvalidOperationException("after-rotation"));
        check("crash log rotates when it grows past the limit", File.Exists(CrashLog.FilePath + ".old") && new FileInfo(CrashLog.FilePath).Length < 20 * 1024, null);
        check("crash log records an unhandled error", File.Exists(CrashLog.FilePath) && File.ReadAllText(CrashLog.FilePath).Contains("after-rotation"), null);

        var dir = Path.Combine(Path.GetTempPath(), "eh-persist-" + Guid.NewGuid().ToString("N")[..8]);
        Directory.CreateDirectory(dir);
        try
        {
            // ------------------------------------------------ SafeFile
            var file = Path.Combine(dir, "data.json");
            SafeFile.WriteAtomic(file, "[\"one\"]");
            SafeFile.WriteAtomic(file, "[\"two\"]");
            check("the previous version is kept as .bak", File.Exists(file + ".bak") && File.ReadAllText(file + ".bak") == "[\"one\"]", null);
            check("no temporary file is left behind", !File.Exists(file + ".tmp"), null);
            check("reading returns the latest version", SafeFile.ReadJson<List<string>>(file)?[0] == "two", null);

            File.WriteAllText(file, "[\"tw");   // обрыв записи
            var recovered = SafeFile.ReadJson<List<string>>(file);
            check("a truncated file is recovered from the backup", recovered?[0] == "one", null);
            check("the broken file is set aside, not overwritten", Directory.GetFiles(dir, "data.json.corrupt-*").Length == 1, null);
            check("the good copy is put back in place", File.ReadAllText(file) == "[\"one\"]", null);

            File.WriteAllText(file, "garbage");
            File.WriteAllText(file + ".bak", "also garbage");
            check("with nothing readable the result is empty, never an exception", SafeFile.ReadJson<List<string>>(file) == null, null);
            check("a missing file is simply empty", SafeFile.ReadJson<List<string>>(Path.Combine(dir, "none.json")) == null, null);

            // ------------------------------------------------ настройки
            var settingsPath = AppSettings.SettingsPath;
            var hadSettings = File.Exists(settingsPath);
            var originalBytes = hadSettings ? File.ReadAllBytes(settingsPath) : null;
            var originalBak = File.Exists(settingsPath + ".bak") ? File.ReadAllBytes(settingsPath + ".bak") : null;
            try
            {
                var mine = new AppSettings { EffectsEnabled = false, Language = "ru", ApiBaseUrl = "https://persist.example.test", DownloadFolder = Path.Combine(dir, "dl") };
                mine.Save();
                mine.Language = "ru";
                mine.Save();
                var back = AppSettings.Load();
                check("settings survive an app restart", !back.EffectsEnabled && back.Language == "ru" && back.ApiBaseUrl == "https://persist.example.test" && back.DownloadFolder == mine.DownloadFolder, null);

                File.WriteAllText(settingsPath, "{ \"EffectsEnabled\": fal");   // обрыв записи или сбой диска
                var afterCrash = AppSettings.Load();
                check("broken settings do not reset to defaults while a backup exists", !afterCrash.EffectsEnabled && afterCrash.ApiBaseUrl == "https://persist.example.test", null);
                afterCrash.Save();
                check("saving after the recovery keeps the user's values", !AppSettings.Load().EffectsEnabled, null);
            }
            finally
            {
                if (originalBytes != null) File.WriteAllBytes(settingsPath, originalBytes); else if (File.Exists(settingsPath)) File.Delete(settingsPath);
                if (originalBak != null) File.WriteAllBytes(settingsPath + ".bak", originalBak); else if (File.Exists(settingsPath + ".bak")) File.Delete(settingsPath + ".bak");
                foreach (var junk in Directory.GetFiles(Path.GetDirectoryName(settingsPath)!, "settings.json.corrupt-*")) File.Delete(junk);
            }

            // ------------------------------------------------ избранное
            var favPath = Path.Combine(dir, "favorites.json");
            var favorites = new FavoritesService(favPath);
            favorites.ToggleFavorite("card-1");
            favorites.ToggleFavorite("card-2");
            check("favorites survive a restart", new FavoritesService(favPath).GetAllFavoriteIds().OrderBy(x => x).SequenceEqual(new[] { "card-1", "card-2" }), null);
            File.WriteAllText(favPath, "[\"card-");
            check("broken favorites fall back to the backup", new FavoritesService(favPath).GetAllFavoriteIds().Count >= 1, null);

            // ------------------------------------------------ каталог при недоступном сервере
            const string server = "https://catalog.example.test";
            var online = new RemoteCatalogProvider(server, new HttpClient(new StubHandler { Respond = () => Json(TwoCards) }));
            check("online: the server catalog is shown", (await_(online.GetAllResourcesAsync())).Count == 2 && !online.IsOfflineCopy, null);

            var down = new RemoteCatalogProvider(server, new HttpClient(new DownHandler()));
            var offline = await_(down.GetAllResourcesAsync());
            check("server down: the last received catalog is shown, not an empty list", offline.Count == 2 && offline[0].Title == "Card A", null);
            check("and it is marked as an offline copy", down.IsOfflineCopy, null);

            var emptyNow = new RemoteCatalogProvider(server, new HttpClient(new StubHandler { Respond = () => Json("{\"version\":\"1.0\",\"resources\":[]}") }));
            check("an empty answer from a healthy server is shown as is", await_(emptyNow.GetAllResourcesAsync()).Count == 0, null);
            var downAgain = new RemoteCatalogProvider(server, new HttpClient(new DownHandler()));
            check("an empty answer did not overwrite the saved catalog", await_(downAgain.GetAllResourcesAsync()).Count == 2, null);

            var broken = new RemoteCatalogProvider(server, new HttpClient(new StubHandler { Respond = () => Json("<html>oops</html>") }));
            string? brokenError = null;
            try { await_(broken.GetAllResourcesAsync()); } catch (CatalogUnavailableException ex) { brokenError = ex.Message; }
            var afterBroken = new RemoteCatalogProvider(server, new HttpClient(new DownHandler()));
            check("a garbled answer does not damage the saved catalog", await_(afterBroken.GetAllResourcesAsync()).Count == 2, brokenError);

            var denied = new RemoteCatalogProvider(server, new HttpClient(new StubHandler { Respond = () => Json("{\"message\":\"no\"}", HttpStatusCode.Unauthorized) }));
            string? deniedError = null;
            try { await_(denied.GetAllResourcesAsync()); } catch (CatalogUnavailableException ex) { deniedError = ex.Message; }
            check("an access error (401) is NOT hidden behind the saved copy", deniedError != null, null);

            var otherServer = new RemoteCatalogProvider("https://other.example.test", new HttpClient(new DownHandler()));
            string? otherError = null;
            try { await_(otherServer.GetAllResourcesAsync()); } catch (CatalogUnavailableException ex) { otherError = ex.Message; }
            check("a saved catalog of another server is never shown", otherError != null, null);
        }
        finally
        {
            try { Directory.Delete(dir, true); } catch { }
            // офлайн-копии лежат в изолированной папке данных тестов, её чистит общий код
        }
    }

    private static T await_<T>(Task<T> task) => task.GetAwaiter().GetResult();
}

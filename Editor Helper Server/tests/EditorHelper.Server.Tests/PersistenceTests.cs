using EditorHelper.Server.Auth;
using EditorHelper.Server.Storage;

namespace EditorHelper.Server.Tests;

/// <summary>Данные сервера переживают перезапуск, пересборку и удаление карточек.</summary>
public static partial class Program
{
    private static async Task TestPersistentStorageAsync()
    {
        Section("Persistent storage");

        // ---------------------------------------------------------- путь данных
        var sandbox = NewTempDir();
        try
        {
            var bin = Path.Combine(sandbox, "proj", "bin", "Release", "net8.0") + Path.DirectorySeparatorChar;
            var local = Path.Combine(sandbox, "localappdata");
            Directory.CreateDirectory(bin);

            Check("an explicit data directory always wins",
                ServerConfig.ResolveDataDir(Path.Combine(sandbox, "explicit"), bin, local, out _) == Path.GetFullPath(Path.Combine(sandbox, "explicit")));

            var stable = ServerConfig.ResolveDataDir(null, bin, local, out var note);
            Check("without settings the data is NOT kept in the build folder", !stable.StartsWith(Path.GetFullPath(bin.TrimEnd(Path.DirectorySeparatorChar)), StringComparison.OrdinalIgnoreCase), stable);
            Check("it goes to a permanent per-user folder", stable == Path.GetFullPath(Path.Combine(local, "EditorHelper", "Server")) && note != null);
            Check("the choice is stable between builds", ServerConfig.ResolveDataDir(null, Path.Combine(sandbox, "proj", "bin", "Debug", "net9.0") + Path.DirectorySeparatorChar, local, out _) == stable);

            // данные, оставшиеся рядом с exe, переезжают один раз и не удаляются
            var oldData = Path.Combine(bin, "server-data");
            Directory.CreateDirectory(Path.Combine(oldData, "files"));
            File.WriteAllText(Path.Combine(oldData, "catalog.json"), "{\"Resources\":[{\"Id\":\"old\"}]}");
            File.WriteAllText(Path.Combine(oldData, "files", "a.bin"), "x");
            var migrated = ServerConfig.ResolveDataDir(null, bin, local, out var migNote);
            Check("data left next to the exe is copied to the permanent folder", File.Exists(Path.Combine(migrated, "catalog.json")) && File.Exists(Path.Combine(migrated, "files", "a.bin")) && migNote!.Contains("скопированы"));
            Check("the original data is not deleted", File.Exists(Path.Combine(oldData, "catalog.json")));
            File.WriteAllText(Path.Combine(migrated, "catalog.json"), "{\"Resources\":[{\"Id\":\"newer\"}]}");
            ServerConfig.ResolveDataDir(null, bin, local, out _);
            Check("a second start never overwrites newer data", File.ReadAllText(Path.Combine(migrated, "catalog.json")).Contains("newer"));

            // основная база проекта выше папки сборки (её используют server.cmd и run-local.ps1)
            var sandbox2 = NewTempDir();
            try
            {
                var projectData = Path.Combine(sandbox2, "EditorHelper.Server", "server-data");
                Directory.CreateDirectory(projectData);
                File.WriteAllText(Path.Combine(projectData, "catalog.json"), "{}");
                var deepBin = Path.Combine(sandbox2, "EditorHelper.Server", "bin", "Debug", "net8.0") + Path.DirectorySeparatorChar;
                Directory.CreateDirectory(deepBin);
                Check("the project's main database is found and used", ServerConfig.ResolveDataDir(null, deepBin, Path.Combine(sandbox2, "la"), out _) == projectData);
            }
            finally { try { Directory.Delete(sandbox2, true); } catch { } }
        }
        finally { try { Directory.Delete(sandbox, true); } catch { } }

        // ---------------------------------------------------------- демо-карточки кладутся один раз
        var dataDir = NewTempDir();
        var seedRoot = NewTempDir();
        try
        {
            Directory.CreateDirectory(Path.Combine(seedRoot, "Catalog"));
            File.WriteAllText(Path.Combine(seedRoot, "Catalog", "catalog.json"),
                "{\"resources\":[{\"id\":\"demo-1\",\"slug\":\"demo-1\",\"title\":\"Demo 1\",\"application\":\"After Effects\"},{\"id\":\"demo-2\",\"slug\":\"demo-2\",\"title\":\"Demo 2\",\"application\":\"Premiere Pro\"}]}");

            var repo = new CatalogRepository(dataDir);
            await CatalogSeeder.SeedAsync(repo, seedRoot);
            Check("a clean storage gets the demo cards once", (await repo.LoadCatalogAsync()).Resources.Count == 2);

            await repo.UpsertAsync(new ResourceRecord { Id = "mine", Slug = "mine", Title = "My card", Application = "After Effects" });
            Check("a user card is saved", await repo.FindAsync("mine") != null);
            foreach (var id in new[] { "demo-1", "demo-2", "mine" }) await repo.DeleteAsync(id);
            Check("the owner can delete every card", (await repo.LoadCatalogAsync()).Resources.Count == 0);

            await CatalogSeeder.SeedAsync(new CatalogRepository(dataDir), seedRoot);
            Check("a restart does NOT bring the demo cards back", (await new CatalogRepository(dataDir).LoadCatalogAsync()).Resources.Count == 0);

            // карточка пользователя после «перезапуска» на месте
            var repo2 = new CatalogRepository(dataDir);
            await repo2.UpsertAsync(new ResourceRecord { Id = "kept", Slug = "kept", Title = "Kept", Application = "Photoshop" });
            await CatalogSeeder.SeedAsync(new CatalogRepository(dataDir), seedRoot);
            var after = await new CatalogRepository(dataDir).LoadCatalogAsync();
            Check("a user card survives a restart untouched", after.Resources.Count == 1 && after.Resources[0].Id == "kept");

            // предыдущая версия файла остаётся как .bak
            Check("the previous version of the catalog is kept as a .bak", File.Exists(Path.Combine(dataDir, "catalog.json.bak")));

            // повреждённый файл откладывается, а не затирается и не засевается заново
            File.WriteAllText(Path.Combine(dataDir, "catalog.json"), "{ not json");
            var corrupt = new CatalogRepository(dataDir);
            string? corruptError = null;
            try { await corrupt.LoadCatalogAsync(); } catch (InvalidDataException ex) { corruptError = ex.Message; }
            Check("a broken catalog file is reported, not silently replaced", corruptError != null);
            Check("the broken file is set aside as a copy", Directory.GetFiles(dataDir, "catalog.json.corrupt-*").Length == 1);
        }
        finally
        {
            try { Directory.Delete(dataDir, true); } catch { }
            try { Directory.Delete(seedRoot, true); } catch { }
        }

        // ---------------------------------------------------------- настоящий сервер: перезапуск с теми же данными
        var restartDir = NewTempDir();
        try
        {
            long userId; string token;
            var first = await StartPlainServerAsync(c => { c.TelegramToken = "1:x"; c.TelegramApiBase = "http://127.0.0.1:9"; }, restartDir);
            {
                var store = first.App.Services.GetRequiredService<IdentityStore>();
                var repo = first.App.Services.GetRequiredService<CatalogRepository>();
                await repo.UpsertAsync(new ResourceRecord { Id = "card-1", Slug = "card-1", Title = "Card 1", Application = "After Effects" });
                var login = await LoginFlow.LoginAsync(store, 777001, DeviceHashOf(DeviceId('p')), OwnerTg);
                userId = login.Session!.User.Id;
                token = login.Session.Token;
                await store.AddFavoriteAsync(userId, "card-1");
                Check("before the restart: card, session and favorite exist", await repo.FindAsync("card-1") != null && await SessionStatusAsync(first.BaseUrl, token) == 200);
            }

            // Выключение сервера: данные должны остаться на диске (RunningServer.Dispose стёр бы папку, поэтому останавливаем само приложение)
            await first.App.StopAsync();
            await first.App.DisposeAsync();

            await using (var second = await StartPlainServerAsync(c => { c.TelegramToken = "1:x"; c.TelegramApiBase = "http://127.0.0.1:9"; }, restartDir))
            {
                var store = second.App.Services.GetRequiredService<IdentityStore>();
                var repo = second.App.Services.GetRequiredService<CatalogRepository>();
                var found = await repo.FindAsync("card-1");
                Check("after the server restart the card is there", found?.Title == "Card 1",
                    "found=" + (found == null ? "null" : found.Title) + " ids=" + string.Join(",", (await repo.LoadCatalogAsync()).Resources.Select(r => r.Id)) +
                    " file=" + (File.Exists(Path.Combine(restartDir, "catalog.json")) ? File.ReadAllText(Path.Combine(restartDir, "catalog.json")).Replace(Environment.NewLine, " ") : "missing"));
                Check("the session still works (no new login needed)", await SessionStatusAsync(second.BaseUrl, token) == 200);
                Check("the favorites are intact", (await store.GetFavoritesAsync(userId)).Contains("card-1"));

                var again = await LoginFlow.LoginAsync(store, 777001, DeviceHashOf(DeviceId('p')), OwnerTg);
                Check("logging in again gives the same account (same id)", again.Session!.User.Id == userId);
                Check("and the favorites are still there after the new login", (await store.GetFavoritesAsync(userId)).Contains("card-1"));
            }
        }
        finally { try { Directory.Delete(restartDir, true); } catch { } }
    }
}

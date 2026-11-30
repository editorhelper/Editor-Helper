using System.Net.Http.Headers;
using System.Text.Json;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Storage;
using EditorHelper.Server.Telegram;
using Microsoft.Extensions.DependencyInjection;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Версии одной программы — отдельные карточки: у каждой свой пост, установщик и статус.
/// Одинаковое название с другой версией не конфликтует, точный дубликат отклоняется.
/// </summary>
public static partial class Program
{
    private static async Task TestCardVersionsAsync()
    {
        Section("Versions of one program are separate cards");

        var fake = new FakePostStore();
        fake.Posts[24] = new() { ("Set-up.exe", new byte[] { 1, 2 }) };
        fake.Posts[20] = new() { ("AE2020.part1.rar", new byte[] { 1 }), ("AE2020.part2.rar", new byte[] { 2 }) };

        await using var server = await StartPlainServerAsync(services: s => s.AddSingleton<ITelegramPostStore>(fake));
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var api = new BearerApi(server.BaseUrl, (await OwnerSessionAsync(store)).Token);
        var repository = server.App.Services.GetRequiredService<CatalogRepository>();

        object Card(string title, string version, int post, string mode, string status = "published") => new
        {
            title, version, description = "Motion graphics", application = "After Effects", type = "Program",
            installationType = "Installer", status, tags = new[] { "adobe" },
            package = new { postUrl = $"https://t.me/c/4306094397/{post}", mode, installerPath = mode == "exe" ? "Set-up.exe" : null,
                detection = new { exePath = $@"%ProgramFiles%\Adobe\Adobe After Effects {version}\AfterFX.exe" } }
        };

        var v2024 = await api.SendAsync(HttpMethod.Post, "/resources", Card("Adobe After Effects 2024", "2024", 24, "exe"));
        var v2020 = await api.SendAsync(HttpMethod.Post, "/resources", Card("Adobe After Effects 2020", "2020", 20, "rar"));
        Check("two versions of one program are created as two cards",
            v2024.status == 201 && v2020.status == 201 && v2024.json.GetProperty("id").GetString() != v2020.json.GetProperty("id").GetString(),
            v2020.Body);

        var id2024 = v2024.json.GetProperty("id").GetString()!;
        var id2020 = v2020.json.GetProperty("id").GetString()!;
        var first = await repository.FindAsync(id2024);
        var second = await repository.FindAsync(id2020);
        Check("each version keeps its own post, install mode and detection",
            first!.Package!.PostUrl.EndsWith("/24") && second!.Package!.PostUrl.EndsWith("/20")
            && first.Package.Mode == "exe" && second.Package.Mode == "rar"
            && first.Package.Detection.ExePath!.Contains("2024") && second.Package.Detection.ExePath!.Contains("2020"));

        // Название без года, версии разные: адрес карточки получает номер версии
        var plain17 = await api.SendAsync(HttpMethod.Post, "/resources", Card("Adobe After Effects", "17.0", 24, "exe", "draft"));
        var plain18 = await api.SendAsync(HttpMethod.Post, "/resources", Card("Adobe After Effects", "18.0", 24, "exe", "draft"));
        Check("same title with another version gets its own address",
            plain17.status == 201 && plain18.status == 201
            && plain17.json.GetProperty("slug").GetString() != plain18.json.GetProperty("slug").GetString(), plain18.Body);

        // Повторное создание той же версии (двойное нажатие, повтор после обрыва связи)
        var again = await api.SendAsync(HttpMethod.Post, "/resources", Card("Adobe After Effects 2020", "2020", 20, "rar"));
        var againPlain = await api.SendAsync(HttpMethod.Post, "/resources", Card("Adobe After Effects", "18.0", 24, "exe", "draft"));
        Check("the same version is not created twice", again.status == 422 && againPlain.status == 422 && againPlain.Body.Contains("уже есть"), again.Body + againPlain.Body);

        // Правка одной версии не трогает другую
        var edit = await api.SendAsync(HttpMethod.Put, $"/resources/{id2020}", Card("Adobe After Effects 2020", "2020", 20, "rar", "draft"));
        first = await repository.FindAsync(id2024);
        second = await repository.FindAsync(id2020);
        Check("editing one version leaves the other as it was",
            edit.status == 200 && second!.Status == "draft" && first!.Status == "published" && first.Package!.PostUrl.EndsWith("/24"), edit.Body);

        var delete = await api.SendAsync(HttpMethod.Delete, $"/resources/{id2020}", null);
        Check("deleting one version keeps the others",
            delete.status == 200 && await repository.FindAsync(id2020) == null && await repository.FindAsync(id2024) != null);

        var catalog = await repository.LoadCatalogAsync();
        Check("versions stay in the catalog store",
            catalog.Resources.Count(r => r.Title.StartsWith("Adobe After Effects")) == 3);

        // Удалённая версия создаётся заново под тем же названием
        var recreated = await api.SendAsync(HttpMethod.Post, "/resources", Card("Adobe After Effects 2020", "2020", 20, "rar"));
        Check("a deleted version can be added again", recreated.status == 201, recreated.Body);
    }

    private static async Task TestMultiPackageCardAsync()
    {
        Section("One card with several versions and install methods");

        var fake = new FakePostStore();
        fake.Posts[124] = new() { ("Set-up.exe", new byte[] { 24, 24 }) };
        fake.Posts[120] = new() { ("AE2020.part1.rar", new byte[] { 20, 1 }), ("AE2020.part2.rar", new byte[] { 20, 2 }) };
        fake.Posts[121] = new() { ("AE2020-Setup.exe", new byte[] { 20, 9, 9 }) };

        await using var server = await StartPlainServerAsync(services: s => s.AddSingleton<ITelegramPostStore>(fake));
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var owner = await OwnerSessionAsync(store);
        var api = new BearerApi(server.BaseUrl, owner.Token);
        var repository = server.App.Services.GetRequiredService<CatalogRepository>();

        object Pkg(string? id, string version, int post, string mode, string? exe = null) => new
        {
            id, version, mode, postUrl = $"https://t.me/c/4306094397/{post}", installerPath = exe,
            detection = new { exePath = Path.Combine(server.DataDir, $"Adobe After Effects {version}", "AfterFX.exe") }
        };
        object Card(string status, params object[] packages) => new
        {
            title = "Adobe After Effects", version = "2024", description = "d", application = "After Effects", type = "Program",
            installationType = "Installer", status, packages
        };

        var created = await api.SendAsync(HttpMethod.Post, "/resources", Card("published",
            Pkg(null, "2024", 124, "exe"), Pkg(null, "2020", 120, "rar"), Pkg(null, "2020", 121, "exe")));
        Check("a card with three versions/methods is created and published",
            created.status == 201 && created.json.GetProperty("status").GetString() == "published", created.Body);
        var id = created.json.GetProperty("id").GetString()!;

        var record = (await repository.FindAsync(id))!;
        var all = record.AllPackages().ToList();
        Check("every version keeps its own post, method and detection",
            all.Count == 3 && all[0].Version == "2024" && all[1].Mode == "rar" && all[2].Mode == "exe"
            && all[1].Files.Count == 2 && all[2].Files[0].Name == "AE2020-Setup.exe"
            && all[2].Detection.ExePath!.Contains("2020") && all.Select(p => p.Id).Distinct().Count() == 3);

        using var http = new HttpClient();
        var catalog = JsonDocument.Parse(await http.GetStringAsync(server.BaseUrl + "/api/v1/catalog")).RootElement
            .GetProperty("resources").EnumerateArray().Single(r => r.GetProperty("id").GetString() == id);
        var packages = catalog.GetProperty("packages").EnumerateArray().ToList();
        Check("the catalog lists all versions; old apps still get the main package",
            packages.Count == 3 && catalog.GetProperty("package").GetProperty("files")[0].GetProperty("url").GetString()!.EndsWith($"/{id}/files/0")
            && packages[1].GetProperty("version").GetString() == "2020" && packages[1].GetProperty("mode").GetString() == "rar");

        using var authed = new HttpClient();
        authed.DefaultRequestHeaders.Authorization = new AuthenticationHeaderValue("Bearer", owner.Token);
        var second = await authed.GetByteArrayAsync(packages[2].GetProperty("files")[0].GetProperty("url").GetString()!);
        var mainOld = await authed.GetByteArrayAsync(catalog.GetProperty("package").GetProperty("files")[0].GetProperty("url").GetString()!);
        using var unknown = await authed.GetAsync(server.BaseUrl + $"/api/v1/resources/{id}/packages/nope/files/0");
        Check("each version downloads its own files, the old address still serves the main one",
            second.SequenceEqual(new byte[] { 20, 9, 9 }) && mainOld.SequenceEqual(new byte[] { 24, 24 }) && unknown.StatusCode == System.Net.HttpStatusCode.NotFound);

        // Сквозной сценарий: приложение читает каталог и ставит именно 2020 EXE
        var clientCatalog = new EditorHelper.Services.RemoteCatalogProvider(server.BaseUrl, new HttpClient());
        var card = (await clientCatalog.GetAllResourcesAsync()).Single(r => r.Id == id);
        var chosen = card.InstallPackages.Single(p => p.Version == "2020" && p.Mode == "exe");
        var variant = card.ForPackage(chosen);
        string? launched = null;
        var installer = new EditorHelper.Services.Install.PackageInstaller(new HttpClient(),
            r => r.Headers.Authorization = new AuthenticationHeaderValue("Bearer", owner.Token), Path.Combine(server.DataDir, "client-installs"))
        {
            ConfirmLaunch = _ => Task.FromResult(true),
            DetectionGrace = TimeSpan.FromMilliseconds(200),
            RunInstaller = (path, installed, status, ct) =>
            {
                launched = path;
                var exe = chosen.Detection.ExePath!;
                Directory.CreateDirectory(Path.GetDirectoryName(exe)!);
                File.WriteAllText(exe, "ok");
                return Task.FromResult<int?>(0);
            }
        };
        var outcome = await installer.InstallAsync(variant, new InlineProgress(_ => { }), CancellationToken.None);
        var detect = (EditorHelper.Models.InstallDetection d) => EditorHelper.Services.Install.InstallDetector.Detect(d, fresh: true).State;
        Check("e2e: the app installs exactly the chosen version through the server",
            card.InstallPackages.Count == 3 && outcome.Installed && Path.GetFileName(launched) == "AE2020-Setup.exe"
            && installer.WorkFolder(variant) != installer.WorkFolder(card.ForPackage(card.InstallPackages[0])), outcome.Message);
        Check("e2e: «installed» belongs to that version only",
            detect(chosen.Detection) == EditorHelper.Services.Install.InstallState.Installed
            && detect(card.InstallPackages[0].Detection) != EditorHelper.Services.Install.InstallState.Installed);

        // Правка: 2020 RAR убрана, 2022 добавлена; оставшиеся версии сохраняют Id
        var ids = all.Select(p => p.Id).ToList();
        fake.Posts[122] = new() { ("AE2022.exe", new byte[] { 22 }) };
        var edited = await api.SendAsync(HttpMethod.Put, $"/resources/{id}", Card("published",
            Pkg(ids[0], "2024", 124, "exe"), Pkg(ids[2], "2020", 121, "exe"), Pkg(null, "2022", 122, "exe")));
        record = (await repository.FindAsync(id))!;
        all = record.AllPackages().ToList();
        Check("removing and adding versions keeps the others and their ids",
            edited.status == 200 && all.Count == 3 && all[0].Id == ids[0] && all[1].Id == ids[2]
            && all[2].Version == "2022" && !all.Any(p => p.Id == ids[1]), edited.Body);

        var twin = await api.SendAsync(HttpMethod.Put, $"/resources/{id}", Card("draft",
            Pkg(ids[0], "2024", 124, "exe"), Pkg(null, "2024", 121, "exe")));
        Check("the same version with the same method twice is refused", twin.status == 422 && twin.Body.Contains("дважды"), twin.Body);

        fake.Posts[130] = new() { ("Broken.part1.rar", new byte[] { 1 }), ("Broken.part3.rar", new byte[] { 3 }) };
        var broken = await api.SendAsync(HttpMethod.Put, $"/resources/{id}", Card("published",
            Pkg(ids[0], "2024", 124, "exe"), Pkg(null, "2019", 130, "rar")));
        Check("a broken version blocks publishing and is named in the message",
            broken.status == 422 && broken.Body.Contains("2019"), broken.Body);

        // Старая админка шлёт один пакет: дополнительные версии не теряются
        record = (await repository.FindAsync(id))!;
        var before = record.AllPackages().Count();
        var legacy = await api.SendAsync(HttpMethod.Put, $"/resources/{id}", new
        {
            title = "Adobe After Effects", version = "2024", description = "d2", application = "After Effects", type = "Program",
            installationType = "Installer", status = "published",
            package = new { postUrl = "https://t.me/c/4306094397/124", mode = "exe" }
        });
        record = (await repository.FindAsync(id))!;
        Check("saving from an old admin keeps the extra versions and the main version label",
            legacy.status == 200 && record.AllPackages().Count() == before && record.Package!.Version == "2024", legacy.Body);

        var cleared = await api.SendAsync(HttpMethod.Put, $"/resources/{id}", new
        {
            title = "Adobe After Effects", version = "2024", description = "d", application = "After Effects", type = "Program",
            installationType = "Installer", status = "draft", packages = Array.Empty<object>()
        });
        record = (await repository.FindAsync(id))!;
        Check("an empty list removes installation from posts", cleared.status == 200 && record.Package == null && record.ExtraPackages.Count == 0, cleared.Body);

        // Карточка из старого файла каталога: пакет без Id получает его при старте
        record.Package = new InstallPackage { PostUrl = "https://t.me/c/4306094397/124", Mode = "exe", Files = new() { new PackageFile { Name = "Set-up.exe", SizeBytes = 2 } } };
        await repository.UpsertAsync(record);
        await repository.EnsurePackageIdsAsync();
        Check("packages saved before versions get an id", !string.IsNullOrEmpty((await repository.FindAsync(id))!.Package!.Id));
    }
}

using System.Net;
using System.Net.Http.Headers;
using System.Text.Json;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Storage;
using EditorHelper.Server.Telegram;
using EditorHelper.Shared;
using Microsoft.Extensions.DependencyInjection;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Установка из поста Telegram: разбор сценариев (EXE, RAR, многотомный RAR любой длины,
/// независимые архивы, недостающие части), карточка с пакетом, публикация и отдача файлов
/// с докачкой. Telegram заменён фейковым каналом: настоящий MTProto требует api_id/api_hash.
/// </summary>
public static partial class Program
{
    /// <summary>Фейковый канал: посты с файлами в памяти.</summary>
    private sealed class FakePostStore : ITelegramPostStore
    {
        public readonly Dictionary<int, List<(string Name, byte[] Data)>> Posts = new();
        public int Reads;
        public bool Fail;
        public bool IsConfigured => true;

        public Task<IReadOnlyList<PackageFile>> ReadPostAsync(TelegramPostLink link, CancellationToken ct)
        {
            Interlocked.Increment(ref Reads);
            if (Fail) throw new TelegramPostException("Бот не имеет доступа к каналу.");
            if (!Posts.TryGetValue(link.MessageId, out var files)) throw new TelegramPostException("Пост не найден.");
            IReadOnlyList<PackageFile> result = files.Select((f, i) => new PackageFile
            {
                Name = f.Name, SizeBytes = f.Data.Length, MessageId = link.MessageId * 100 + i, ChatId = link.ChatKey, DocumentId = link.MessageId * 1000 + i
            }).ToList();
            return Task.FromResult(result);
        }

        public async Task<long> CopyAsync(PackageFile file, long offset, long count, Stream output, CancellationToken ct)
        {
            var post = (int)(file.MessageId / 100);
            var data = Posts[post][(int)(file.MessageId % 100)].Data;
            var take = (int)Math.Min(count, data.Length - offset);
            await output.WriteAsync(data.AsMemory((int)offset, take), ct);
            return take;
        }
    }

    private sealed class InlineProgress : IProgress<EditorHelper.Services.Install.InstallStatus>
    {
        private readonly Action<EditorHelper.Services.Install.InstallStatus> _report;
        public InlineProgress(Action<EditorHelper.Services.Install.InstallStatus> report) => _report = report;
        public void Report(EditorHelper.Services.Install.InstallStatus value) => _report(value);
    }

    private static string? FindFixtures()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        for (var i = 0; dir != null && i < 10; i++, dir = dir.Parent)
        {
            var candidate = Path.Combine(dir.FullName, "Editor Helper Client", "tests", "EditorHelper.Tests", "Fixtures", "Packages");
            if (Directory.Exists(candidate)) return candidate;
        }
        return null;
    }

    private static void TestPackagePlanner()
    {
        Section("Package planner: EXE, RAR, multi-volume RAR, independent archives");

        PackagePlan P(params string[] names) => PackagePlanner.Plan(names);

        var exe = P("PhotoshopSetup.exe");
        Check("one EXE is a single installer", exe.Scenario == PackageScenario.SingleInstaller && exe.Installer == "PhotoshopSetup.exe" && exe.IsComplete);

        var rar = P("Photoshop.rar");
        Check("one RAR is a single archive", rar.Scenario == PackageScenario.SingleArchive && rar.Archives.Single().FirstVolume == "Photoshop.rar");

        var two = P("Program.part2.rar", "Program.part1.rar");
        Check("two parts are one multi-volume archive opened through part1", two.Scenario == PackageScenario.MultiVolume &&
              two.Archives.Single().FirstVolume == "Program.part1.rar" && two.Archives.Single().Volumes.Count == 2 && two.IsComplete);

        var many = P(Enumerable.Range(1, 37).Select(n => $"Big.part{n:00}.rar").Reverse().ToArray());
        Check("any number of parts (37) is still one archive", many.Scenario == PackageScenario.MultiVolume &&
              many.Archives.Single().Volumes.Count == 37 && many.Archives.Single().FirstVolume == "Big.part01.rar" && many.IsComplete);

        var hole = P("Program.part1.rar", "Program.part2.rar", "Program.part4.rar");
        Check("a missing middle part is reported before download", !hole.IsComplete && hole.Problem!.Contains("Program.part3.rar"));

        var noFirst = P("Program.part2.rar", "Program.part3.rar");
        Check("a missing first part is reported", !noFirst.IsComplete && noFirst.Problem!.Contains("Program.part1.rar"));

        var old = P("Legacy.r01", "Legacy.rar", "Legacy.r00");
        Check("old naming .rar + .r00 + .r01 is one archive opened through .rar", old.Scenario == PackageScenario.MultiVolume &&
              old.Archives.Single().FirstVolume == "Legacy.rar" && old.Archives.Single().Volumes.Count == 3 && old.IsComplete);

        var oldNoRar = P("Legacy.r00", "Legacy.r01");
        Check("old naming without the .rar first volume is incomplete", !oldNoRar.IsComplete && oldNoRar.Problem!.Contains("Legacy.rar"));

        var independent = P("Plugins.rar", "Presets.rar");
        Check("two unrelated RARs are independent archives", independent.Scenario == PackageScenario.IndependentArchives &&
              independent.Archives.Count == 2 && independent.Archives.All(a => !a.IsMultiVolume));

        var mixed = P("App.part1.rar", "App.part2.rar", "Extras.rar");
        Check("a multi-volume set next to a plain RAR stays two separate archives", mixed.Scenario == PackageScenario.IndependentArchives &&
              mixed.Archives.Count == 2 && mixed.Archives.Single(a => a.BaseName == "App").IsMultiVolume);

        var withReadme = P("Setup.exe", "readme.txt");
        Check("unrelated files are ignored, not executed", withReadme.Scenario == PackageScenario.SingleInstaller && withReadme.Ignored.Single() == "readme.txt");

        var twoExe = P("a.exe", "b.exe");
        Check("two installers without an archive are not guessed", twoExe.Scenario == PackageScenario.Unsupported && twoExe.Problem != null);

        Check("exe mode refuses a post without an installer", PackagePlanner.Plan(new[] { "x.rar" }, "exe").Scenario == PackageScenario.Unsupported);
        Check("rar mode treats a RAR with a stray EXE as an archive", PackagePlanner.Plan(new[] { "x.rar", "notes.exe" }, "rar").Scenario == PackageScenario.SingleArchive);

        Check("installer path inside the archive is normalized", PackagePlanner.NormalizeRelativePath("Setup/setup.exe") == Path.Combine("Setup", "setup.exe"));
        Check("installer path cannot escape the folder", PackagePlanner.NormalizeRelativePath("../evil.exe") == null &&
              PackagePlanner.NormalizeRelativePath("C:\\Windows\\x.exe") == null && PackagePlanner.NormalizeRelativePath("/abs.exe") == null);

        Check("t.me/c/<id>/<msg> links are parsed", TelegramPostLink.Parse("https://t.me/c/4306094397/13") is { ChannelId: 4306094397, MessageId: 13 });
        Check("public channel links are parsed", TelegramPostLink.Parse("https://t.me/editorhelper/19?single") is { Username: "editorhelper", MessageId: 19 });
        Check("non-Telegram links are rejected", TelegramPostLink.Parse("https://evil.example/c/1/2") == null && TelegramPostLink.Parse("t.me/c/x/1") == null);
        Check("file names from Telegram cannot carry paths", MtprotoPostStore.SafeName("..\\..\\evil.exe") == "evil.exe" && MtprotoPostStore.SafeName("a/b:c.rar") == "b_c.rar");
    }

    private static async Task TestPackageEndpointsAsync()
    {
        Section("Install from a Telegram post: card, publish, download with resume");

        var fake = new FakePostStore();
        var part1 = Enumerable.Range(0, 3_000_000).Select(i => (byte)(i * 7)).ToArray();
        var part2 = Enumerable.Range(0, 1_234_567).Select(i => (byte)(i * 13)).ToArray();
        fake.Posts[13] = new() { ("Program.part1.rar", part1), ("Program.part2.rar", part2) };
        fake.Posts[19] = new() { ("Program.part1.rar", part1), ("Program.part3.rar", part2) };

        await using var server = await StartPlainServerAsync(services: s => s.AddSingleton<ITelegramPostStore>(fake));
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var owner = await OwnerSessionAsync(store);
        var api = new BearerApi(server.BaseUrl, owner.Token);
        var user = await store.CreateLocalDevelopmentSessionAsync("Package User", TimeSpan.FromHours(1));

        var resolved = await api.SendAsync(HttpMethod.Post, "/telegram/resolve-post", new { postUrl = "https://t.me/c/4306094397/13" });
        Check("admin sees the files and the scenario of a post", resolved.status == 200 &&
              resolved.json.GetProperty("scenario").GetString() == "MultiVolume" && resolved.json.GetProperty("files").GetArrayLength() == 2, resolved.Body);

        var broken = await api.SendAsync(HttpMethod.Post, "/telegram/resolve-post", new { postUrl = "https://t.me/c/4306094397/19" });
        Check("admin is told which part is missing", broken.status == 200 && broken.json.GetProperty("problem").GetString()!.Contains("part2"), broken.Body);

        var bad = await api.SendAsync(HttpMethod.Post, "/telegram/resolve-post", new { postUrl = "https://example.com/x" });
        Check("a non-Telegram link is rejected", bad.status == 422);

        var create = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Program From Telegram", application = "Photoshop", type = "Plugin", installationType = "Installer",
            package = new
            {
                postUrl = "https://t.me/c/4306094397/13", mode = "auto", installerPath = "Setup/setup.exe",
                detection = new { exePath = "%ProgramFiles%\\Program\\program.exe", uninstallName = "Program", minVersion = "2.0" }
            }
        });
        Check("a card with a Telegram package is saved", create.status == 201, create.Body);
        var id = create.json.GetProperty("id").GetString()!;
        Check("files of the post are stored with the card", create.json.GetProperty("package").GetProperty("files").GetArrayLength() == 2);

        var traversal = await api.SendAsync(HttpMethod.Put, $"/resources/{id}", new
        {
            title = "Program From Telegram", application = "Photoshop", type = "Plugin", installationType = "Installer",
            package = new { postUrl = "https://t.me/c/4306094397/13", installerPath = "..\\..\\Windows\\evil.exe" }
        });
        Check("an installer path outside the archive is refused", traversal.status == 422, traversal.Body);

        var readsBefore = fake.Reads;
        var publish = await api.SendAsync(HttpMethod.Post, $"/resources/{id}/publish", null);
        Check("a complete package can be published", publish.status == 200, publish.Body);
        Check("publishing does not re-read the post", fake.Reads == readsBefore);

        // Публичная карточка: файлы с адресами, служебные id Telegram наружу не уходят
        using var http = new HttpClient();
        var catalog = await http.GetStringAsync(server.BaseUrl + "/api/v1/catalog");
        using var doc = JsonDocument.Parse(catalog);
        var card = doc.RootElement.GetProperty("resources").EnumerateArray().Single(r => r.GetProperty("id").GetString() == id);
        var package = card.GetProperty("package");
        Check("the client sees files, installer path and detection rules", package.GetProperty("files").GetArrayLength() == 2 &&
              package.GetProperty("installerPath").GetString() == Path.Combine("Setup", "setup.exe") &&
              package.GetProperty("detection").GetProperty("uninstallName").GetString() == "Program");
        Check("Telegram document ids are not exposed", !catalog.Contains("documentId", StringComparison.OrdinalIgnoreCase) &&
              !catalog.Contains("4306094397"));
        var url = package.GetProperty("files")[0].GetProperty("url").GetString()!;

        using (var anonymous = await http.GetAsync(url))
            Check("downloading a package file requires sign-in", anonymous.StatusCode == HttpStatusCode.Unauthorized);

        using var authed = new HttpClient();
        authed.DefaultRequestHeaders.Authorization = new AuthenticationHeaderValue("Bearer", user.Token);
        var whole = await authed.GetByteArrayAsync(url);
        Check("a signed-in user downloads the whole part byte for byte", whole.AsSpan().SequenceEqual(part1));

        using var rangeRequest = new HttpRequestMessage(HttpMethod.Get, url);
        rangeRequest.Headers.Range = new RangeHeaderValue(2_000_000, null);
        using var rangeResponse = await authed.SendAsync(rangeRequest);
        var tail = await rangeResponse.Content.ReadAsByteArrayAsync();
        Check("a broken download resumes from the given byte (206 + Content-Range)",
              rangeResponse.StatusCode == HttpStatusCode.PartialContent &&
              rangeResponse.Content.Headers.ContentRange?.From == 2_000_000 &&
              tail.AsSpan().SequenceEqual(part1.AsSpan(2_000_000)), rangeResponse.StatusCode.ToString());
        Check("nginx is told not to buffer multi-gigabyte files on the VPS disk",
              rangeResponse.Headers.TryGetValues("X-Accel-Buffering", out var buffering) && buffering.Single() == "no");

        using var beyond = new HttpRequestMessage(HttpMethod.Get, url);
        beyond.Headers.Range = new RangeHeaderValue(part1.Length + 10, null);
        using var beyondResponse = await authed.SendAsync(beyond);
        Check("a range past the end is 416", (int)beyondResponse.StatusCode == 416);

        using (var missing = await authed.GetAsync(server.BaseUrl + $"/api/v1/resources/{id}/files/5"))
            Check("a file index outside the post is 404", missing.StatusCode == HttpStatusCode.NotFound);

        // Пакет без всех частей опубликовать нельзя
        var incomplete = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Broken Program", application = "Photoshop", type = "Plugin", installationType = "Installer",
            package = new { postUrl = "https://t.me/c/4306094397/19" }
        });
        var incompleteId = incomplete.json.GetProperty("id").GetString()!;
        var publishBroken = await api.SendAsync(HttpMethod.Post, $"/resources/{incompleteId}/publish", null);
        Check("a package with a missing part cannot be published", publishBroken.status is 409 or 422 && publishBroken.Body.Contains("part2"), publishBroken.Body);

        // Telegram недоступен: черновик сохраняется с понятной ошибкой
        fake.Fail = true;
        var offline = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Offline Program", application = "Photoshop", type = "Plugin", installationType = "Installer",
            package = new { postUrl = "https://t.me/c/4306094397/77" }
        });
        Check("when Telegram is unavailable the draft is saved with the reason",
              offline.status == 201 && offline.json.GetProperty("package").GetProperty("lastError").GetString()!.Contains("доступа"), offline.Body);
        fake.Fail = false;

        // ---------- сквозной сценарий: сервер ↔ клиентский установщик на настоящих томах WinRAR
        var fixtures = FindFixtures();
        if (fixtures != null)
        {
            var volumes = new[] { "Four.part1.rar", "Four.part2.rar", "Four.part3.rar", "Four.part4.rar" };
            fake.Posts[42] = volumes.Select(v => (v, File.ReadAllBytes(Path.Combine(fixtures, v)))).ToList();
            var marker = Path.Combine(server.DataDir, "fake-installed", "program.exe");
            var e2e = await api.SendAsync(HttpMethod.Post, "/resources", new
            {
                title = "E2E Program", application = "Photoshop", type = "Plugin", installationType = "Installer", status = "published",
                package = new { postUrl = "https://t.me/c/4306094397/42", installerPath = "Setup/setup.exe", detection = new { exePath = marker } }
            });
            Check("e2e: a four-part package card is published", e2e.status == 201 && e2e.json.GetProperty("status").GetString() == "published", e2e.Body);
            var e2eId = e2e.json.GetProperty("id").GetString()!;

            var clientCatalog = new EditorHelper.Services.RemoteCatalogProvider(server.BaseUrl, new HttpClient());
            var resource = (await clientCatalog.GetAllResourcesAsync()).Single(r => r.Id == e2eId);
            Check("e2e: the client reads the package from the catalog", resource.Package?.Files.Count == 4 && resource.Package.InstallerPath != null);

            string? launched = null;
            var installer = new EditorHelper.Services.Install.PackageInstaller(new HttpClient(),
                r => r.Headers.Authorization = new AuthenticationHeaderValue("Bearer", user.Token), Path.Combine(server.DataDir, "client-installs"))
            {
                ConfirmLaunch = _ => Task.FromResult(true),
                DetectionGrace = TimeSpan.FromMilliseconds(200),
                RunInstaller = (path, installed, status, ct) =>
                {
                    launched = path;
                    Directory.CreateDirectory(Path.GetDirectoryName(marker)!);
                    File.WriteAllText(marker, "ok");
                    return Task.FromResult<int?>(0);
                }
            };
            var statuses = new List<string>();
            var outcome = await installer.InstallAsync(resource, new InlineProgress(s => { lock (statuses) statuses.Add(s.Text); }), CancellationToken.None);
            Check("e2e: four RAR parts go server → client over HTTP, extract and install", outcome.Installed &&
                  launched?.EndsWith(Path.Combine("Setup", "setup.exe")) == true, outcome.Message + " | " + string.Join(" / ", statuses.TakeLast(3)));
            Check("e2e: the progress named each part", statuses.Any(t => t.StartsWith("Скачивание части 4 из 4")));
        }
        else
        {
            Check("e2e fixtures found (Editor Helper Client/tests/.../Fixtures/Packages)", false);
        }

        // Настройки пакета переживают перезапуск сервера (хранятся в catalog.json)
        var repo = server.App.Services.GetRequiredService<CatalogRepository>();
        var reopened = new CatalogRepository(repo.DataDir);
        var saved = await reopened.FindAsync(id);
        Check("package settings survive a server restart", saved?.Package?.Files.Count == 2 &&
              saved.Package.InstallerPath == Path.Combine("Setup", "setup.exe") && saved.Package.Detection.MinVersion == "2.0");
    }
}

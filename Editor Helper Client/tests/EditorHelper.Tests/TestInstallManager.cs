using System.IO;
using System.Net;
using System.Net.Http;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Services.Install;

namespace EditorHelper.Tests;

/// <summary>
/// Глобальный менеджер установок: задача живёт отдельно от страниц, одна задача на карточку,
/// отмена и повтор с докачкой, ошибки, несколько программ сразу, обычное скачивание,
/// уведомления о результате. Установщик подменён: настоящие программы не запускаются.
/// </summary>
internal static partial class TestPackageInstall
{
    internal sealed class AutoInteraction : IInstallInteraction
    {
        public int Asked;
        public bool Confirm = true;
        public Task<string?> ChooseInstallerAsync(InstallJob job, IReadOnlyList<string> candidates, string root)
        {
            Interlocked.Increment(ref Asked);
            return Task.FromResult<string?>(candidates.FirstOrDefault());
        }
        public Task<bool> ConfirmLaunchAsync(InstallJob job, LaunchRequest request)
        {
            Interlocked.Increment(ref Asked);
            return Task.FromResult(Confirm);
        }
    }

    internal static readonly Action<HttpRequestMessage> TestAuth = r => r.Headers.Authorization = new("Bearer", "token-1");

    /// <summary>Менеджер для тестов: установщик «ставит» программу, создавая файл-признак.</summary>
    internal static InstallManager MakeManager(FileServer server, string root, Func<string, string> markerFor, out AutoInteraction ui, SynchronizationContext? context = null)
    {
        var interaction = new AutoInteraction();
        ui = interaction;
        var launched = 0;
        return new InstallManager(new HttpClient(server), root, context)
        {
            Interaction = interaction,
            DetectionGraceOverride = TimeSpan.FromMilliseconds(300),
            RunInstallerOverride = (path, installed, status, ct) =>
            {
                Interlocked.Increment(ref launched);
                status("Ожидание завершения установки");
                var marker = markerFor(path);
                Directory.CreateDirectory(Path.GetDirectoryName(marker)!);
                File.WriteAllText(marker, "installed");
                return Task.FromResult<int?>(0);
            }
        };
    }

    public static async Task RunManagerAsync(Action<string, bool, string?> check, Action<string> section)
    {
        _check = check;
        section("Install manager: installs run in the background, independent of pages");

        PackageDownloader.RetryBase = TimeSpan.FromMilliseconds(20);
        var temp = Path.Combine(Path.GetTempPath(), "eh-mgr-" + Guid.NewGuid().ToString("N")[..8]);
        Directory.CreateDirectory(temp);
        try
        {
            var root = Path.Combine(temp, "installs");

            // ---------- успех, одна задача на карточку, события
            {
                var marker = Path.Combine(temp, "A", "a.exe");
                var server = ServeFixtures("Two.part1.rar", "Two.part2.rar");
                var manager = MakeManager(server, root, _ => marker, out var ui);
                int changed = 0, finished = 0, needsUser = 0;
                manager.JobChanged += _ => Interlocked.Increment(ref changed);
                manager.JobFinished += _ => Interlocked.Increment(ref finished);
                manager.ActionRequired += _ => Interlocked.Increment(ref needsUser);

                var card = Card(server, "mgr-two", marker, "Setup/setup.exe", "Two.part1.rar", "Two.part2.rar");
                var job = manager.StartPackage(card, TestAuth);
                var again = manager.StartPackage(card, TestAuth);
                Check("pressing Install again while it runs returns the same job (no second install)", ReferenceEquals(job, again) && manager.ActiveJobs.Count == 1);

                // Подписчик-страница уходит с экрана (отписка) — задача продолжается
                void Page(InstallJob _) { }
                manager.JobChanged += Page;
                manager.JobChanged -= Page;

                await job.Completion.WaitAsync(TimeSpan.FromSeconds(60));
                Check("the job finishes on its own after the page is gone: multi-volume RAR installed",
                      job.Outcome?.Installed == true && !job.IsRunning && job.Status.Stage == InstallStage.Installed, job.Outcome?.Message);
                Check("the installer opens by itself: no confirmation window for an ordinary installer", ui.Asked == 0 && needsUser == 0, $"asked={ui.Asked} needsUser={needsUser}");
                Check("progress events flowed and the finish was announced once", changed > 3 && finished == 1, $"changed={changed} finished={finished}");
                Check("the finished job stays visible for a page that opens later", manager.Find("mgr-two")?.Outcome?.Installed == true && !manager.HasActiveJobs);

                var (text, kind) = global::EditorHelper.MainWindow.FinishedMessage(job)!.Value;
                Check("the success notification is only for a verified install", kind == Ui.TrayNotifier.Kind.Info && text.StartsWith("Установка успешно завершена"));
            }

            // ---------- отмена во время скачивания и повтор с докачкой
            {
                var marker = Path.Combine(temp, "B", "b.exe");
                var server = new FileServer { Delay = TimeSpan.FromMilliseconds(15) };
                server.Files["Big.exe"] = Enumerable.Range(0, 6_000_000).Select(i => (byte)(i * 31)).ToArray();
                var manager = MakeManager(server, root, _ => marker, out _);
                var card = Card(server, "mgr-cancel", marker, null, "Big.exe");

                var job = manager.StartPackage(card, TestAuth);
                var started = DateTime.UtcNow;
                while (job.Status.Percent is not > 5 && DateTime.UtcNow - started < TimeSpan.FromSeconds(20)) await Task.Delay(20);
                manager.Cancel("mgr-cancel");
                await job.Completion.WaitAsync(TimeSpan.FromSeconds(20));
                Check("Cancel stops the download and the job ends as cancelled", job.Status.Stage == InstallStage.Cancelled && job.Outcome?.Installed == false && !job.IsRunning);
                Check("a cancelled install does not raise a notification", global::EditorHelper.MainWindow.FinishedMessage(job) == null);

                var servedBefore = Interlocked.Read(ref server.BytesServed);
                server.Delay = TimeSpan.Zero;
                var retry = manager.StartPackage(card, TestAuth);
                Check("Retry after cancel starts a new job", !ReferenceEquals(retry, job));
                await retry.Completion.WaitAsync(TimeSpan.FromSeconds(60));
                var servedRetry = Interlocked.Read(ref server.BytesServed) - servedBefore;
                Check("the retry resumes the download instead of starting over and installs",
                      retry.Outcome?.Installed == true && servedRetry < server.Files["Big.exe"].Length, $"retry served {servedRetry}");
            }

            // ---------- ошибка: файла нет на сервере
            {
                var marker = Path.Combine(temp, "C", "c.exe");
                var server = new FileServer();
                server.Files["Gone.exe"] = new byte[1000];
                var manager = MakeManager(server, root, _ => marker, out _);
                var card = Card(server, "mgr-404", marker, null, "Gone.exe");
                server.Files.Remove("Gone.exe");
                var job = manager.StartPackage(card, TestAuth);
                await job.Completion.WaitAsync(TimeSpan.FromSeconds(20));
                var message = global::EditorHelper.MainWindow.FinishedMessage(job);
                Check("a download error ends the job as failed with a readable reason and an error notification",
                      job.Outcome?.Installed == false && job.Status.Stage == InstallStage.Failed &&
                      message is { Kind: Ui.TrayNotifier.Kind.Error } m && m.Text.StartsWith("Ошибка установки") && m.Text.Contains("не найден"),
                      job.Outcome?.Message);
            }

            // ---------- несколько разных программ одновременно
            {
                var markerX = Path.Combine(temp, "X", "x.exe");
                var markerY = Path.Combine(temp, "Y", "y.exe");
                var server = ServeFixtures("Single.rar", "Plugins.rar");
                server.Files["Y.exe"] = new byte[200_000];
                var manager = MakeManager(server, root, path => path.Contains("mgr-y") ? markerY : markerX, out _);
                var x = manager.StartPackage(Card(server, "mgr-x", markerX, "Setup/setup.exe", "Single.rar"), TestAuth);
                var y = manager.StartPackage(Card(server, "mgr-y", markerY, null, "Y.exe"), TestAuth);
                Check("two different programs run as two jobs at once", !ReferenceEquals(x, y) && manager.ActiveJobs.Count == 2);
                await Task.WhenAll(x.Completion, y.Completion).WaitAsync(TimeSpan.FromSeconds(60));
                Check("both programs finish installed", x.Outcome?.Installed == true && y.Outcome?.Installed == true && !manager.HasActiveJobs, $"{x.Outcome?.Message} | {y.Outcome?.Message}");
            }

            // ---------- обычное скачивание ресурса (скрипт, плагин)
            {
                var bytes = Enumerable.Range(0, 300_000).Select(i => (byte)(i * 7)).ToArray();
                var probe = new System.Net.Sockets.TcpListener(IPAddress.Loopback, 0);
                probe.Start();
                var port = ((IPEndPoint)probe.LocalEndpoint).Port;
                probe.Stop();
                using var listener = new HttpListener();
                listener.Prefixes.Add($"http://localhost:{port}/");
                listener.Start();
                _ = Task.Run(async () =>
                {
                    while (listener.IsListening)
                    {
                        HttpListenerContext ctx;
                        try { ctx = await listener.GetContextAsync(); } catch { break; }
                        ctx.Response.ContentLength64 = bytes.Length;
                        await ctx.Response.OutputStream.WriteAsync(bytes);
                        ctx.Response.Close();
                    }
                });

                var folder = Path.Combine(temp, "downloads");
                var manager = new InstallManager();
                var resource = new Resource { Id = "plain-script", Slug = "plain-script", Title = "Plain Script", FileName = "script.zip", DownloadUrl = $"http://localhost:{port}/script.zip" };
                string? recorded = null;
                var job = manager.StartDownload(resource, new DownloadService(folder), overwrite: false, path => recorded = path);
                await job.Completion.WaitAsync(TimeSpan.FromSeconds(30));
                listener.Stop();
                Check("a plain download runs as a background job and records the file",
                      job.Outcome?.Installed == true && job.DownloadedPath != null && File.ReadAllBytes(job.DownloadedPath).Length == bytes.Length && recorded == job.DownloadedPath,
                      job.Outcome?.Message);
                Check("a finished download is announced with a download message", global::EditorHelper.MainWindow.FinishedMessage(job) is { Kind: Ui.TrayNotifier.Kind.Info } d && d.Text.StartsWith("Файл скачан"));
            }
        }
        finally
        {
            try { Directory.Delete(temp, true); } catch { }
        }
    }
}

/// <summary>Поиск вкладки «Всё»: по названию, без учёта регистра и «ё», несколько слов.</summary>
internal static class TestAllTabSearch
{
    public static void Run(Action<string, bool, string?> check, Action<string> section)
    {
        section("All tab: search by title");
        var now = DateTime.UtcNow;
        var items = new List<Resource>
        {
            new() { Id = "1", Title = "Adobe After Effects 2020", Type = ResourceType.Program, PublishedAt = now.AddDays(-3) },
            new() { Id = "2", Title = "Ёлочные эффекты", Type = ResourceType.Plugin, PublishedAt = now.AddDays(-1) },
            new() { Id = "3", Title = "Motion Tools Pro", Type = ResourceType.Script, PublishedAt = now },
            new() { Id = "4", Title = "After Effects Shortcuts", Type = ResourceType.Script, PublishedAt = now.AddDays(-2) }
        };
        check("an empty query shows everything, newest first",
              CatalogSearch.Filter(items, "  ").Select(r => r.Id).SequenceEqual(new[] { "3", "2", "4", "1" }), null);
        check("search ignores case", CatalogSearch.Filter(items, "MOTION").Single().Id == "3", null);
        check("all words must match, in any order",
              CatalogSearch.Filter(items, "effects after").Select(r => r.Id).OrderBy(x => x).SequenceEqual(new[] { "1", "4" }) &&
              CatalogSearch.Filter(items, "after 2020").Single().Id == "1", null);
        check("«ё» and «е» are the same letter", CatalogSearch.Filter(items, "елочные").Single().Id == "2" && CatalogSearch.Filter(items, "ЁЛОЧ").Single().Id == "2", null);
        check("no match gives an empty list", CatalogSearch.Filter(items, "photoshop").Count == 0, null);

        var many = Enumerable.Range(0, 5000).Select(i => new Resource { Id = i.ToString(), Title = $"Resource {i} pack", PublishedAt = now.AddMinutes(-i) }).ToList();
        var clock = System.Diagnostics.Stopwatch.StartNew();
        var hits = CatalogSearch.Filter(many, "pack 42");
        check("search over 5000 resources is instant (under 50 ms)", clock.ElapsedMilliseconds < 50 && hits.Count > 0, clock.ElapsedMilliseconds + " ms");
    }
}

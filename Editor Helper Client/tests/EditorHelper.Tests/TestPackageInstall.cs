using System.IO;
using System.IO.Compression;
using System.Net;
using System.Net.Http;
using System.Security.Cryptography;
using EditorHelper.Models;
using EditorHelper.Services.Install;
using EditorHelper.Shared;

namespace EditorHelper.Tests;

/// <summary>
/// Установка из поста Telegram на настоящих архивах WinRAR (Fixtures/Packages): один EXE,
/// один RAR, многотомные на 2 и 4 части (solid), старая схема .rar/.r00/.r01, независимые
/// архивы, недостающая часть, повреждённая и оборванная загрузка, отмена и повтор, ошибка
/// установщика, проверка установки, опасные пути в архиве. Установщики не запускаются:
/// запуск подменён фейком, который ведёт себя как успешная или сломанная установка.
/// </summary>
internal static partial class TestPackageInstall
{
    private static Action<string, bool, string?> _check = null!;
    private static void Check(string name, bool ok, string? detail = null) => _check(name, ok, detail);

    private static readonly string Fixtures = Path.Combine(AppContext.BaseDirectory, "Fixtures", "Packages");

    /// <summary>Сервер файлов пакета: Range, обрывы, 503, порча данных — всё по заказу.</summary>
    internal sealed class FileServer : HttpMessageHandler
    {
        public readonly Dictionary<string, byte[]> Files = new();
        public readonly List<string> Requests = new();
        public long BytesServed;
        public int FailOnceAfterBytes = -1;     // оборвать соединение один раз после N байт
        public int Status503Times;              // сколько раз ответить 503
        public bool IgnoreRange = false;
        public TimeSpan Delay = TimeSpan.Zero;  // медленная сеть (для отмены)
        public Func<string, byte[], byte[]>? Mutate;

        public string Url(string name) => "https://files.test/" + Uri.EscapeDataString(name);

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            var name = Uri.UnescapeDataString(request.RequestUri!.AbsolutePath.TrimStart('/'));
            lock (Requests) Requests.Add(name + (request.Headers.Range != null ? " " + request.Headers.Range : ""));
            if (request.Headers.Authorization?.Parameter != "token-1")
                return new HttpResponseMessage(HttpStatusCode.Unauthorized);
            if (Status503Times > 0) { Status503Times--; return new HttpResponseMessage(HttpStatusCode.ServiceUnavailable); }
            if (!Files.TryGetValue(name, out var data)) return new HttpResponseMessage(HttpStatusCode.NotFound);
            if (Mutate != null) data = Mutate(name, data);

            long from = 0;
            var partial = false;
            if (!IgnoreRange && request.Headers.Range?.Ranges.FirstOrDefault()?.From is { } start)
            {
                if (start >= data.Length) return new HttpResponseMessage(HttpStatusCode.RequestedRangeNotSatisfiable);
                from = start; partial = true;
            }

            var slice = data.AsMemory((int)from).ToArray();
            var cut = FailOnceAfterBytes;
            if (cut >= 0) FailOnceAfterBytes = -1;
            var response = new HttpResponseMessage(partial ? HttpStatusCode.PartialContent : HttpStatusCode.OK)
            {
                Content = new StreamContent(new ServingStream(this, slice, cut, Delay, ct))
            };
            response.Content.Headers.ContentLength = slice.Length;
            if (partial) response.Content.Headers.ContentRange = new System.Net.Http.Headers.ContentRangeHeaderValue(from, data.Length - 1, data.Length);
            await Task.Yield();
            return response;
        }

        private sealed class ServingStream : Stream
        {
            private readonly FileServer _owner; private readonly byte[] _data; private readonly int _cut; private readonly TimeSpan _delay; private readonly CancellationToken _ct;
            private int _pos;
            public ServingStream(FileServer owner, byte[] data, int cut, TimeSpan delay, CancellationToken ct) { _owner = owner; _data = data; _cut = cut; _delay = delay; _ct = ct; }
            public override int Read(byte[] buffer, int offset, int count)
            {
                if (_delay > TimeSpan.Zero) Task.Delay(_delay, _ct).GetAwaiter().GetResult();
                if (_cut >= 0 && _pos >= _cut) throw new IOException("connection reset by peer");
                var n = Math.Min(Math.Min(count, 64 * 1024), _data.Length - _pos);
                if (_cut >= 0) n = Math.Min(n, _cut - _pos);
                Array.Copy(_data, _pos, buffer, offset, n);
                _pos += n;
                Interlocked.Add(ref _owner.BytesServed, n);
                return n;
            }
            public override bool CanRead => true; public override bool CanSeek => false; public override bool CanWrite => false;
            public override long Length => _data.Length; public override long Position { get => _pos; set => throw new NotSupportedException(); }
            public override void Flush() { } public override long Seek(long o, SeekOrigin s) => throw new NotSupportedException();
            public override void SetLength(long v) => throw new NotSupportedException(); public override void Write(byte[] b, int o, int c) => throw new NotSupportedException();
        }
    }

    private sealed class Run
    {
        public readonly List<InstallStatus> Statuses = new();
        public string? LaunchedInstaller;
        public byte[]? LaunchedBytes;
        public int Asked;
    }

    private sealed class SyncProgress : IProgress<InstallStatus>
    {
        private readonly Run _run;
        public SyncProgress(Run run) => _run = run;
        public void Report(InstallStatus value) { lock (_run.Statuses) _run.Statuses.Add(value); }
    }

    private static (PackageInstaller Installer, Run Run) Make(FileServer server, string root, string marker,
        bool installerSucceeds = true, int? exitCode = 0, Func<IReadOnlyList<string>, Task<string?>>? choose = null, bool confirm = true,
        SignatureState signature = SignatureState.Unsigned)
    {
        var run = new Run();
        var installer = new PackageInstaller(new HttpClient(server), r => r.Headers.Authorization = new("Bearer", "token-1"), root)
        {
            ChooseInstaller = choose,
            ConfirmLaunch = _ => { run.Asked++; return Task.FromResult(confirm); },
            CheckSignature = _ => new SignatureInfo(signature, null),
            DetectionGrace = TimeSpan.FromMilliseconds(300),
            RunInstaller = (path, installed, status, ct) =>
            {
                run.LaunchedInstaller = path;
                run.LaunchedBytes = File.ReadAllBytes(path);
                status("Ожидание завершения установки");
                if (installerSucceeds) File.WriteAllText(marker, "installed");
                return Task.FromResult(exitCode);
            }
        };
        return (installer, run);
    }

    internal static Resource Card(FileServer server, string id, string marker, string? installerPath, params string[] names) => new()
    {
        Id = id,
        Title = id,
        Package = new ResourcePackage
        {
            InstallerPath = installerPath,
            Detection = new InstallDetection { ExePath = marker },
            Files = names.Select(n => new PackageFileInfo { Name = n, SizeBytes = server.Files[n].Length, Url = server.Url(n) }).ToList()
        }
    };

    internal static FileServer ServeFixtures(params string[] names)
    {
        var server = new FileServer();
        foreach (var n in names) server.Files[n] = File.ReadAllBytes(Path.Combine(Fixtures, n));
        return server;
    }

    private static string Sha(string path) => Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path)));

    public static async Task RunAsync(Action<string, bool, string?> check, Action<string> section)
    {
        _check = check;
        section("Install from a Telegram post (real WinRAR archives, fake installer)");

        PackageDownloader.RetryBase = TimeSpan.FromMilliseconds(20);
        var temp = Path.Combine(Path.GetTempPath(), "eh-pkg-" + Guid.NewGuid().ToString("N")[..8]);
        Directory.CreateDirectory(temp);
        try
        {
            var root = Path.Combine(temp, "installs");
            var marker = Path.Combine(temp, "Program", "program.exe");
            Directory.CreateDirectory(Path.GetDirectoryName(marker)!);
            void Uninstall() { if (File.Exists(marker)) File.Delete(marker); }

            // Эталон содержимого: big.bin из одиночного архива
            var reference = Path.Combine(temp, "reference");
            ArchiveExtractor.Extract(PackagePlanner.Plan(new[] { "Single.rar" }).Archives[0], Fixtures, reference, 0, 1, null, CancellationToken.None);
            var bigReference = Directory.GetFiles(reference, "big.bin", SearchOption.AllDirectories).Single();
            var bigSha = Sha(bigReference);
            var setupReference = File.ReadAllBytes(Directory.GetFiles(reference, "setup.exe", SearchOption.AllDirectories).Single());

            // ---------------------------------------------- 1. один EXE
            {
                Uninstall();
                var server = new FileServer();
                server.Files["AppSetup.exe"] = Enumerable.Range(0, 500_000).Select(i => (byte)i).ToArray();
                var (installer, run) = Make(server, root, marker);
                var card = Card(server, "single-exe", marker, null, "AppSetup.exe");
                var outcome = await installer.InstallAsync(card, new SyncProgress(run), CancellationToken.None);
                Check("1. single EXE: downloaded, launched, detected as installed", outcome.Installed && run.LaunchedInstaller!.EndsWith("AppSetup.exe"), outcome.Message);
                Check("1. the launched EXE is byte-for-byte what the server sent", run.LaunchedBytes!.AsSpan().SequenceEqual(server.Files["AppSetup.exe"]));
                Check("1. temporary files are removed after success", !Directory.Exists(installer.WorkFolder(card)));
                Check("1. progress shows real download percent and the final state",
                    run.Statuses.Any(s => s.Stage == InstallStage.Downloading && s.Percent is > 0 and <= 100) &&
                    run.Statuses.Last().Stage == InstallStage.Installed && run.Statuses.Last().Text == "Установлено");
            }

            // ---------------------------------------------- 2. один RAR + путь установщика
            {
                Uninstall();
                var server = ServeFixtures("Single.rar");
                var (installer, run) = Make(server, root, marker);
                var outcome = await installer.InstallAsync(Card(server, "single-rar", marker, "Setup/setup.exe", "Single.rar"), new SyncProgress(run), CancellationToken.None);
                Check("2. single RAR: extracted and the configured Setup/setup.exe is launched", outcome.Installed &&
                      run.LaunchedInstaller!.EndsWith(Path.Combine("Setup", "setup.exe")) && run.LaunchedBytes!.AsSpan().SequenceEqual(setupReference), outcome.Message);
                Check("2. extraction progress is reported", run.Statuses.Any(s => s.Stage == InstallStage.Extracting && s.Percent is > 0));
            }

            // ---------------------------------------------- 3–4. многотомные 2 и 4 части, старая схема
            foreach (var (label, names) in new[]
                     {
                         ("3. two-part RAR", new[] { "Two.part2.rar", "Two.part1.rar" }),
                         ("4. four-part solid RAR", new[] { "Four.part3.rar", "Four.part1.rar", "Four.part4.rar", "Four.part2.rar" }),
                         ("old naming .rar/.r00/.r01", new[] { "Legacy.r01", "Legacy.rar", "Legacy.r00" })
                     })
            {
                Uninstall();
                var server = ServeFixtures(names);
                var (installer, run) = Make(server, root, marker, installerSucceeds: false);
                var card = Card(server, "multi-" + names.Length + label[0], marker, "Setup/setup.exe", names);
                await installer.InstallAsync(card, new SyncProgress(run), CancellationToken.None);
                var big = Directory.GetFiles(Path.Combine(installer.WorkFolder(card), "extract"), "big.bin", SearchOption.AllDirectories);
                Check($"{label}: all parts downloaded, extracted through the first volume, content identical",
                      big.Length == 1 && Sha(big[0]) == bigSha && run.LaunchedBytes!.AsSpan().SequenceEqual(setupReference),
                      string.Join("; ", run.Statuses.Select(s => s.Text).TakeLast(2)));
                Check($"{label}: every part was requested exactly once", names.All(n => server.Requests.Count(r => r.StartsWith(n)) == 1));
                Check($"{label}: parts are not extracted one by one (single extracted tree)",
                      Directory.GetFiles(Path.Combine(installer.WorkFolder(card), "extract"), "readme.txt", SearchOption.AllDirectories).Length == 1);
                if (names.Length == 4)
                    Check("4. progress names the part being downloaded", run.Statuses.Any(s => s.Text.StartsWith("Скачивание части") && s.Text.Contains("из 4")));
                PackageInstaller.Cleanup(installer.WorkFolder(card));
            }

            // ---------------------------------------------- 5. независимые архивы
            {
                var server = ServeFixtures("Plugins.rar", "Presets.rar");
                var (installer, run) = Make(server, root, marker);
                var card = Card(server, "independent", marker, null, "Plugins.rar", "Presets.rar");
                var outcome = await installer.InstallAsync(card, new SyncProgress(run), CancellationToken.None);
                var extract = Path.Combine(installer.WorkFolder(card), "extract");
                Check("5. independent archives are extracted each into its own folder",
                      File.Exists(Directory.GetFiles(Path.Combine(extract, "Plugins"), "plugins.txt", SearchOption.AllDirectories).SingleOrDefault() ?? "") &&
                      File.Exists(Directory.GetFiles(Path.Combine(extract, "Presets"), "presets.txt", SearchOption.AllDirectories).SingleOrDefault() ?? ""));
                Check("5. without an installer inside nothing is launched and the reason is shown",
                      !outcome.Installed && run.LaunchedInstaller == null && outcome.Message.Contains("нет установщика"), outcome.Message);
                PackageInstaller.Cleanup(installer.WorkFolder(card));
            }

            // ---------------------------------------------- 6. недостающая часть
            {
                var server = ServeFixtures("Four.part1.rar", "Four.part2.rar", "Four.part4.rar");
                var (installer, run) = Make(server, root, marker);
                var outcome = await installer.InstallAsync(Card(server, "missing", marker, null, "Four.part1.rar", "Four.part2.rar", "Four.part4.rar"), new SyncProgress(run), CancellationToken.None);
                Check("6. a missing part stops the install before any download", !outcome.Installed &&
                      outcome.Message.Contains("Four.part3.rar") && server.Requests.Count == 0, outcome.Message);

                // Часть пропала с диска уже после скачивания: распаковщик сам не начнёт
                var set = PackagePlanner.Plan(new[] { "Two.part1.rar", "Two.part2.rar" }).Archives[0];
                var lonely = Path.Combine(temp, "lonely");
                Directory.CreateDirectory(lonely);
                File.Copy(Path.Combine(Fixtures, "Two.part1.rar"), Path.Combine(lonely, "Two.part1.rar"));
                string? error = null;
                try { ArchiveExtractor.Extract(set, lonely, Path.Combine(lonely, "out"), 0, 1, null, CancellationToken.None); }
                catch (ArchiveException ex) { error = ex.Message; }
                Check("6. a volume missing on disk is detected before extraction", error?.Contains("Two.part2.rar") == true, error);
            }

            // ---------------------------------------------- 7. повреждённая и оборванная загрузка
            {
                Uninstall();
                var server = ServeFixtures("Two.part1.rar", "Two.part2.rar");
                server.FailOnceAfterBytes = 70_000;
                server.Status503Times = 1;
                var (installer, run) = Make(server, root, marker);
                var card = Card(server, "flaky", marker, "Setup/setup.exe", "Two.part1.rar", "Two.part2.rar");
                var outcome = await installer.InstallAsync(card, new SyncProgress(run), CancellationToken.None);
                Check("7. a dropped connection and a 503 are retried and the download resumes from the byte it stopped at",
                      outcome.Installed && server.Requests.Any(r => r.Contains("bytes=70000-")), string.Join(" | ", server.Requests));

                Uninstall();
                var corrupt = ServeFixtures("Two.part1.rar", "Two.part2.rar");
                corrupt.Mutate = (name, data) =>
                {
                    if (name != "Two.part2.rar") return data;
                    var copy = (byte[])data.Clone();
                    for (var i = 20_000; i < 20_400; i++) copy[i] ^= 0x5A; // порча внутри данных, размер тот же
                    return copy;
                };
                var (badInstaller, badRun) = Make(corrupt, root, marker);
                var badCard = Card(corrupt, "corrupt", marker, "Setup/setup.exe", "Two.part1.rar", "Two.part2.rar");
                var bad = await badInstaller.InstallAsync(badCard, new SyncProgress(badRun), CancellationToken.None);
                Check("7. corrupted data inside a volume is caught by the archive check, nothing is launched",
                      !bad.Installed && badRun.LaunchedInstaller == null && bad.Message.Contains("повреждён"), bad.Message);
                PackageInstaller.Cleanup(badInstaller.WorkFolder(badCard));

                var longer = new FileServer();
                longer.Files["x.exe"] = new byte[1000];
                var lying = new PackageInstaller(new HttpClient(longer), r => r.Headers.Authorization = new("Bearer", "token-1"), root);
                var lyingCard = new Resource { Id = "lying", Package = new ResourcePackage { Files = { new PackageFileInfo { Name = "x.exe", SizeBytes = 900, Url = longer.Url("x.exe") } } } };
                var lie = await lying.InstallAsync(lyingCard, new SyncProgress(new Run()), CancellationToken.None);
                Check("7. a file larger than announced is rejected as corrupted", !lie.Installed && lie.Message.Contains("повреждён"), lie.Message);
                PackageInstaller.Cleanup(lying.WorkFolder(lyingCard));
            }

            // ---------------------------------------------- 8. отмена и безопасный повтор
            {
                Uninstall();
                var server = ServeFixtures("Single.rar");
                server.Delay = TimeSpan.FromMilliseconds(15);
                var (installer, run) = Make(server, root, marker);
                var card = Card(server, "cancel", marker, "Setup/setup.exe", "Single.rar");
                using var cts = new CancellationTokenSource();
                var task = installer.InstallAsync(card, new SyncProgress(run), cts.Token);
                while (Interlocked.Read(ref server.BytesServed) < 100_000) await Task.Delay(10);
                cts.Cancel();
                var cancelled = await task;
                var part = Directory.GetFiles(Path.Combine(installer.WorkFolder(card), "download"), "*.part").SingleOrDefault();
                Check("8. cancel stops the download and keeps what was fetched", !cancelled.Installed &&
                      run.Statuses.Last().Stage == InstallStage.Cancelled && part != null && new FileInfo(part).Length > 0, cancelled.Message);

                server.Delay = TimeSpan.Zero;
                var servedBefore = Interlocked.Read(ref server.BytesServed);
                var again = await installer.InstallAsync(card, new SyncProgress(new Run()), CancellationToken.None);
                var servedNow = Interlocked.Read(ref server.BytesServed) - servedBefore;
                Check("8. retry after cancel resumes instead of starting over", again.Installed && servedNow < server.Files["Single.rar"].Length,
                      $"second run fetched {servedNow} of {server.Files["Single.rar"].Length}");
            }

            // ---------------------------------------------- 9. ошибка установщика и отказ от запуска
            {
                Uninstall();
                var server = ServeFixtures("Single.rar");
                var (installer, run) = Make(server, root, marker, installerSucceeds: false, exitCode: 1603);
                var card = Card(server, "broken-installer", marker, "Setup/setup.exe", "Single.rar");
                var outcome = await installer.InstallAsync(card, new SyncProgress(run), CancellationToken.None);
                Check("9. an installer that exits without installing is NOT shown as installed", !outcome.Installed &&
                      run.Statuses.Last().Stage == InstallStage.Failed && outcome.Message.Contains("1603"), outcome.Message);
                Check("9. downloads are kept for a retry", Directory.Exists(installer.WorkFolder(card)));
                Check("9. the page can offer 'Run the installer': all files are already here", installer.HasDownloaded(card));
                Check("9. an ordinary (unsigned) installer was launched without a confirmation window", run.Asked == 0 && run.LaunchedInstaller != null);

                var servedBefore = Interlocked.Read(ref server.BytesServed);
                var (retry, retryRun) = Make(server, root, marker);
                var second = await retry.InstallAsync(card, new SyncProgress(retryRun), CancellationToken.None);
                Check("9. retry neither downloads nor extracts again", second.Installed && Interlocked.Read(ref server.BytesServed) == servedBefore &&
                      !retryRun.Statuses.Any(s => s.Stage == InstallStage.Extracting), second.Message);
                Check("9. after a successful install nothing is left to run again", !retry.HasDownloaded(card));

                Uninstall();
                var declineServer = ServeFixtures("Single.rar");
                var (declining, declineRun) = Make(declineServer, root, marker, confirm: false, signature: SignatureState.Invalid);
                var declineCard = Card(declineServer, "declined", marker, "Setup/setup.exe", "Single.rar");
                Check("9. nothing downloaded yet: the page offers Install, not Run the installer", !declining.HasDownloaded(declineCard));
                var declined = await declining.InstallAsync(declineCard, new SyncProgress(declineRun), CancellationToken.None);
                Check("9. an installer with a broken signature asks first; declined — it is not started",
                      declineRun.Asked == 1 && !declined.Installed && declineRun.LaunchedInstaller == null);
                PackageInstaller.Cleanup(declining.WorkFolder(declineCard));
            }

            // ---------------------------------------------- выбор установщика
            {
                var zipPath = Path.Combine(temp, "Two-installers.zip");
                using (var zip = ZipFile.Open(zipPath, ZipArchiveMode.Create))
                {
                    foreach (var entry in new[] { "a/setup.exe", "b/setup.exe" })
                        using (var w = new StreamWriter(zip.CreateEntry(entry).Open())) w.Write(entry);
                }
                Uninstall();
                var server = new FileServer();
                server.Files["Two-installers.zip"] = File.ReadAllBytes(zipPath);
                IReadOnlyList<string>? offered = null;
                var (installer, run) = Make(server, root, marker, choose: c => { offered = c; return Task.FromResult<string?>(c.First(x => x.Contains(Path.Combine("b", "setup.exe")))); });
                var outcome = await installer.InstallAsync(Card(server, "choice", marker, null, "Two-installers.zip"), new SyncProgress(run), CancellationToken.None);
                Check("several equal installers: the user chooses, nothing is picked at random",
                      offered?.Count == 2 && outcome.Installed && run.LaunchedInstaller!.EndsWith(Path.Combine("b", "setup.exe")), outcome.Message);

                Uninstall();
                var asked = false;
                var (strict, strictRun) = Make(server, root, marker, choose: c => { asked = true; return Task.FromResult<string?>(c[0]); });
                var strictCard = Card(server, "strict", marker, "Setup/setup.exe", "Two-installers.zip");
                var wrongPath = await strict.InstallAsync(strictCard, new SyncProgress(strictRun), CancellationToken.None);
                Check("a configured installer path that is not in the archive is an error, no other file is launched",
                      !wrongPath.Installed && !asked && strictRun.LaunchedInstaller == null && wrongPath.Message.Contains("setup.exe"), wrongPath.Message);
                PackageInstaller.Cleanup(strict.WorkFolder(strictCard));

                // Раскладка реальной сборки After Effects 2026 из канала (пост 19): меню autoplay.exe
                // в корне и настоящий установщик «Adobe 2026\Set-up.exe» глубже
                var layout = Path.Combine(temp, "ae-layout");
                foreach (var f in new[] { "AE/autoplay.exe", "AE/Adobe 2026/Set-up.exe", "AE/Adobe 2026/products/COMP/helper.exe", "AE/Adobe 2026/resources/x/setup.exe" })
                {
                    Directory.CreateDirectory(Path.GetDirectoryName(Path.Combine(layout, f))!);
                    File.WriteAllText(Path.Combine(layout, f), f);
                }
                var found = InstallerLocator.Find(layout, null);
                Check("Set-up.exe is recognised as the installer, the autoplay menu is not launched",
                      found.Installer?.EndsWith(Path.Combine("Adobe 2026", "Set-up.exe")) == true && !found.NeedsChoice, found.Installer ?? found.Problem);
                Check("installer names are compared without dashes and case",
                      InstallerLocator.Normalize("Set-Up.EXE") == "setup" && InstallerLocator.Normalize("install_x64.exe") == "installx64");

                File.Delete(Path.Combine(layout, "AE/Adobe 2026/Set-up.exe"));
                File.Delete(Path.Combine(layout, "AE/Adobe 2026/resources/x/setup.exe"));
                var menuOnly = InstallerLocator.Find(layout, null);
                Check("an autoplay menu is used only when there is no installer at all",
                      menuOnly.Installer?.EndsWith("autoplay.exe") == true, menuOnly.Installer ?? menuOnly.Problem);
            }

            // ---------------------------------------------- опасные пути
            {
                var set = PackagePlanner.Plan(new[] { "Evil.zip" }).Archives[0];
                var dest = Path.Combine(temp, "evil", "out");
                string? error = null;
                try { ArchiveExtractor.Extract(set, Fixtures, dest, 0, 1, null, CancellationToken.None); }
                catch (ArchiveException ex) { error = ex.Message; }
                Check("an archive entry with ../ is refused and nothing escapes the folder",
                      error?.Contains("опасным путём") == true && !File.Exists(Path.Combine(temp, "evil", "escape.txt")), error);
                var rootSlash = Path.GetFullPath(dest) + Path.DirectorySeparatorChar;
                Check("absolute paths, drives, UNC and reserved names are refused",
                      ArchiveExtractor.SafeTarget(rootSlash, "C:\\Windows\\x.dll") == null && ArchiveExtractor.SafeTarget(rootSlash, "/etc/x") == null &&
                      ArchiveExtractor.SafeTarget(rootSlash, "\\\\server\\share\\x") == null && ArchiveExtractor.SafeTarget(rootSlash, "a/CON.txt") == null &&
                      ArchiveExtractor.SafeTarget(rootSlash, "Program/Setup/setup.exe") != null);
            }

            // ---------------------------------------------- 10. определение установленной программы
            {
                var savedEntries = InstallDetector.UninstallEntries;
                var savedRegistry = InstallDetector.RegistryProbe;
                try
                {
                    InstallDetector.UninstallEntries = () => new[] { ("Adobe Photoshop 2025", (string?)"26.1.0"), ("Some Tool", (string?)null) };
                    InstallDetector.RegistryProbe = (key, value) => key == @"HKLM\SOFTWARE\Vendor\App" && (value == null || value == "InstallDir");

                    Check("10. no rules: the state is unknown, never 'installed'", InstallDetector.Detect(new InstallDetection()).State == InstallState.Unknown);
                    Check("10. found in Installed apps by part of the name", InstallDetector.Detect(new InstallDetection { UninstallName = "photoshop" }).State == InstallState.Installed);
                    Check("10. minimum version is respected", InstallDetector.Detect(new InstallDetection { UninstallName = "Photoshop", MinVersion = "26.0" }).State == InstallState.Installed &&
                          InstallDetector.Detect(new InstallDetection { UninstallName = "Photoshop", MinVersion = "27" }).State == InstallState.NotInstalled);
                    Check("10. an entry without a version does not satisfy a minimum version", InstallDetector.Detect(new InstallDetection { UninstallName = "Some Tool", MinVersion = "1.0" }).State == InstallState.NotInstalled);
                    Check("10. registry key and value", InstallDetector.Detect(new InstallDetection { RegistryKey = @"HKLM\SOFTWARE\Vendor\App", RegistryValue = "InstallDir" }).State == InstallState.Installed &&
                          InstallDetector.Detect(new InstallDetection { RegistryKey = @"HKLM\SOFTWARE\Vendor\App", RegistryValue = "Missing" }).State == InstallState.NotInstalled);
                    File.WriteAllText(marker, "x");
                    Check("10. main EXE present: installed", InstallDetector.Detect(new InstallDetection { ExePath = marker }).State == InstallState.Installed);
                    File.Delete(marker);
                    Check("10. program removed: the state flips back", InstallDetector.Detect(new InstallDetection { ExePath = marker }).State == InstallState.NotInstalled);
                    var pf = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles);
                    var pf86 = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86);
                    Check("10. %ProgramFiles% is checked in both 64- and 32-bit folders",
                          InstallDetector.ExpandCandidates(@"%ProgramFiles%\App\app.exe").Contains(Path.Combine(pf86, "App", "app.exe")) &&
                          InstallDetector.ExpandCandidates(@"%ProgramFiles%\App\app.exe").Contains(Path.Combine(pf, "App", "app.exe")));
                }
                finally
                {
                    InstallDetector.UninstallEntries = savedEntries;
                    InstallDetector.RegistryProbe = savedRegistry;
                }
                Check("10. real registry read works (this machine has installed apps)", InstallDetector.UninstallEntries().Any());
            }

            // ---------------------------------------------- 11. признаков в карточке нет: программа находится сама
            {
                var savedEntries = InstallDetector.UninstallEntries;
                var savedFolders = InstallDetector.ProgramFolders;
                var savedStore = ProgramDetection.StoreFile;
                var entries = new List<(string Name, string? Version)> { ("Adobe After Effects 2020", "17.7"), ("Adobe After Effects 20201 Tool", null) };
                var folders = new List<(string Name, string Path, bool HasExe)>();
                try
                {
                    InstallDetector.UninstallEntries = () => entries.ToList();
                    InstallDetector.ProgramFolders = () => folders.ToList();
                    ProgramDetection.StoreFile = Path.Combine(temp, "installed-programs.json");
                    ProgramDetection.Reload();

                    ResourcePackage P(string id, string version, params string[] files) => new()
                    {
                        Id = id, Version = version, Mode = "exe",
                        Files = files.Select(f => new PackageFileInfo { Name = f, SizeBytes = 10, Url = "https://files.test/" + f }).ToList()
                    };
                    // Как на сервере сейчас: карточка «Adobe After Effects», версии 2020–2022, признаки не заполнены
                    var ae = new Resource { Id = "ae", Title = "Adobe After Effects", Version = "2026", Type = ResourceType.Program,
                        Packages = new() { P("p20", "2020", "a.exe"), P("p21", "2021", "b.exe"), P("p22", "2022", "c.exe") } };
                    ae.Package = ae.Packages[0];
                    Check("11. no rules in the card: the installed version is found in Windows 'Installed apps' by its title",
                          ProgramDetection.Detect(ae, ae.Packages[0]).State == InstallState.Installed &&
                          ProgramDetection.Detect(ae, ae.Packages[0]).Version == "17.7");
                    Check("11. other versions of the same program are not marked installed (2021, and 2020 ≠ 20201)",
                          ProgramDetection.Detect(ae, ae.Packages[1]).State != InstallState.Installed &&
                          ProgramDetection.Detect(ae, ae.Packages[2]).State != InstallState.Installed);
                    Check("11. the main version is searched with its year too", ProgramDetection.AutoName(ae.ForPackage(ae.Packages[0])) == "Adobe After Effects 2020",
                          ProgramDetection.AutoName(ae.ForPackage(ae.Packages[0])));
                    var badge = Ui.ResourceCardView.InstalledBadge(ae);
                    Check("11. the tile says which version is installed", badge == "Установлена 2020", badge);

                    // Как на этом компьютере: 2021 стоит папкой без записи в «Установленных приложениях»,
                    // от 2022 остались только служебные файлы без программы
                    folders.Add(("Adobe After Effects 2021", @"C:\Program Files\Adobe\Adobe After Effects 2021", true));
                    folders.Add(("Adobe After Effects 2022", @"C:\Program Files\Adobe\Adobe After Effects 2022", false));
                    InstallDetector.Invalidate();
                    var byFolder = ProgramDetection.Detect(ae, ae.Packages[1]);
                    Check("11. a version installed without an 'Installed apps' entry is found by its Program Files folder",
                          byFolder.State == InstallState.Installed && byFolder.Evidence!.EndsWith("Adobe After Effects 2021"), byFolder.Evidence);
                    Check("11. a leftover folder without the program (no EXE) does not count",
                          ProgramDetection.Detect(ae, ae.Packages[2]).State != InstallState.Installed);
                    badge = Ui.ResourceCardView.InstalledBadge(ae);
                    Check("11. both found versions are on the tile", badge == "Установлены 2020, 2021", badge);
                    folders.Clear();
                    InstallDetector.Invalidate();
                    entries.Add(("Adobe After Effects 2022", "22.0"));
                    InstallDetector.Invalidate();
                    badge = Ui.ResourceCardView.InstalledBadge(ae);
                    Check("11. two installed versions are both named on the tile", badge == "Установлены 2020, 2022", badge);

                    var noVersion = new Resource { Id = "nv", Title = "Adobe After Effects", Packages = new() { P("x", "", "x.exe"), P("y", "2021", "y.exe") } };
                    noVersion.Package = noVersion.Packages[0];
                    Check("11. a version without a number is not guessed in a multi-version card (any version would match)",
                          ProgramDetection.AutoName(noVersion.ForPackage(noVersion.Packages[0])) == null);
                    var single = new Resource { Id = "s", Title = "Some Tool", Package = P("", "", "s.exe") };
                    Check("11. a card with one version is searched by its title", ProgramDetection.AutoName(single.ForPackage(single.Package!)) == "Some Tool");
                    Check("11. explicit rules from the admin panel win over the title",
                          ProgramDetection.RulesFor(new Resource { Id = "r", Title = "Adobe After Effects 2020",
                              Package = new ResourcePackage { Detection = new InstallDetection { ExePath = @"C:\nope\x.exe" } } })?.ExePath == @"C:\nope\x.exe");

                    // Установка: программа назвалась в Windows иначе, чем карточка — запись, добавленная
                    // установщиком, запоминается, и карточка остаётся «установленной» и после перезапуска
                    var server = new FileServer();
                    server.Files["Repack.exe"] = new byte[2048];
                    var card = new Resource { Id = "repack", Title = "Super Editor", Type = ResourceType.Program,
                        Package = new ResourcePackage { Mode = "exe", Files = new() { new PackageFileInfo { Name = "Repack.exe", SizeBytes = 2048, Url = server.Url("Repack.exe") } } } };
                    var asked = 0;
                    var installer = new PackageInstaller(new HttpClient(server), r => r.Headers.Authorization = new("Bearer", "token-1"), root)
                    {
                        ConfirmLaunch = _ => { asked++; return Task.FromResult(true); },
                        CheckSignature = _ => new SignatureInfo(SignatureState.Unsigned, null),
                        DetectionGrace = TimeSpan.FromSeconds(3),
                        RunInstaller = (_, _, _, _) =>
                        {
                            entries.Add(("Microsoft Visual C++ 2015-2022 Redistributable (x64)", "14.40"));
                            entries.Add(("SuperEditor Studio 5 (x64)", "5.1"));
                            return Task.FromResult<int?>(0);
                        }
                    };
                    var run = new Run();
                    var outcome = await installer.InstallAsync(card, new SyncProgress(run), CancellationToken.None);
                    Check("11. no rules: the entry the installer added is picked (not the VC++ runtime next to it)",
                          outcome.Installed && ProgramDetection.Remembered("repack") == "SuperEditor Studio 5 (x64)" && asked == 0, outcome.Message);
                    ProgramDetection.Reload();
                    Check("11. remembered on this computer: still installed after a restart", ProgramDetection.Detect(card.ForPackage(card.Package!)).State == InstallState.Installed);
                    entries.RemoveAll(e => e.Name.StartsWith("SuperEditor"));
                    InstallDetector.Invalidate();
                    Check("11. uninstalled in Windows: the card is not installed any more", ProgramDetection.Detect(card.ForPackage(card.Package!)).State == InstallState.NotInstalled);

                    // Установщик закрыли, ничего не поставив: не ошибка «признак не задан», а предложение запустить снова
                    var quitter = new PackageInstaller(new HttpClient(server), r => r.Headers.Authorization = new("Bearer", "token-1"), root)
                    {
                        CheckSignature = _ => new SignatureInfo(SignatureState.Unsigned, null),
                        DetectionGrace = TimeSpan.FromMilliseconds(300),
                        RunInstaller = (_, _, _, _) => Task.FromResult<int?>(0)
                    };
                    var other = new Resource { Id = "quit", Title = "Other Thing", Type = ResourceType.Program, Package = card.Package };
                    var quit = await quitter.InstallAsync(other, new SyncProgress(new Run()), CancellationToken.None);
                    Check("11. installer closed without installing: honest message and the files stay for 'Run the installer'",
                          !quit.Installed && quit.Message.Contains("запустите установщик снова") && quitter.HasDownloaded(other), quit.Message);
                    PackageInstaller.Cleanup(quitter.WorkFolder(other));
                }
                finally
                {
                    InstallDetector.UninstallEntries = savedEntries;
                    InstallDetector.ProgramFolders = savedFolders;
                    ProgramDetection.StoreFile = savedStore;
                    ProgramDetection.Reload();
                    InstallDetector.Invalidate();
                }
            }

            // ---------------------------------------------- подпись и дерево процессов
            {
                var unsigned = Path.Combine(temp, "unsigned.exe");
                File.WriteAllBytes(unsigned, new byte[] { 0x4D, 0x5A, 0, 0 });
                Check("an unsigned installer is reported as unsigned", InstallerSignature.Check(unsigned).State == SignatureState.Unsigned);
                var dotnet = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "dotnet", "dotnet.exe");
                if (File.Exists(dotnet))
                {
                    var info = InstallerSignature.Check(dotnet);
                    Check("a Microsoft-signed EXE is trusted and shows its publisher", info.IsTrusted && !string.IsNullOrWhiteSpace(info.Publisher), info.State + " " + info.Publisher);
                }

                // Установщик, который запускает дочерний процесс и сразу выходит: ждём потомка
                var cmd = Path.Combine(Environment.SystemDirectory, "cmd.exe");
                var flag = Path.Combine(temp, "child-done.txt");
                using var parent = System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(cmd,
                    $"/c start \"\" /b cmd /c \"ping -n 3 127.0.0.1 >nul & echo done>\"{flag}\"\"") { UseShellExecute = false, CreateNoWindow = true })!;
                InstallerRunner.PollInterval = TimeSpan.FromMilliseconds(100);
                var sw = System.Diagnostics.Stopwatch.StartNew();
                await InstallerRunner.WaitAsync(parent, () => false, null, CancellationToken.None);
                Check("an installer that exits early is waited for until its child process finishes",
                      File.Exists(flag) && sw.Elapsed > TimeSpan.FromSeconds(1.5), $"{sw.Elapsed.TotalSeconds:0.0}s, flag={File.Exists(flag)}");
            }
        }
        finally
        {
            try { Directory.Delete(temp, true); } catch { }
        }
    }
}

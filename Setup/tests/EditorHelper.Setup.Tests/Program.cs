using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text;
using EditorHelper.Setup.Logic;
using Microsoft.Win32;

namespace EditorHelper.Setup.Tests;

/// <summary>
/// Проверки установщика: чистая установка, обновление, откат при сбое в любой
/// точке, оборванная установка, удаление. Работают во временных папках и в
/// отдельном ключе реестра HKCU\Software\EditorHelperTests, реальную установку
/// и ярлыки пользователя не трогают.
/// Запуск: dotnet run --project Setup/tests/EditorHelper.Setup.Tests
/// </summary>
public static class Program
{
    private static int _passed;
    private static int _failed;
    private static readonly List<string> Failures = new();
    private static readonly string Root = Path.Combine(Path.GetTempPath(), "eh-setup-tests-" + Guid.NewGuid().ToString("N"));

    public static int Main()
    {
        Console.WriteLine("Editor Helper — installer tests");
        Console.WriteLine(new string('=', 60));
        Directory.CreateDirectory(Root);

        try
        {
            TestCleanInstall();
            TestReinstall();
            TestUpgrade();
            TestFailureAtEveryStep();
            TestCrashRecovery();
            TestBrokenPayload();
            TestLockedFileDuringUpgrade();
            TestRepeatedCycles();
            TestPathSafety();
            TestPayloadFormat();
            TestEmbeddedPayload();
            TestUninstall();
            TestLegacyUninstall();
            TestRegistration();
            TestSingleInstance();
            TestRequirements();
            TestArguments();
            TestArchiveInstallAndShortcuts();
            TestCloseRunningApp();
            TestRecoveryWithoutJournal();
            TestSelfDelete();
            TestDefaults();
        }
        finally
        {
            try { Registry.CurrentUser.DeleteSubKeyTree(@"Software\EditorHelperTests", false); } catch { }
            try { Directory.Delete(Root, true); } catch { }
        }

        Console.WriteLine();
        Console.WriteLine(new string('=', 60));
        Console.WriteLine($"Passed: {_passed}   Failed: {_failed}");
        foreach (var f in Failures) Console.WriteLine($"  - {f}");
        return _failed == 0 ? 0 : 1;
    }

    // ------------------------------------------------------------- стенд

    private sealed class Env
    {
        public string Dir { get; } = Path.Combine(Root, Guid.NewGuid().ToString("N")[..8]);
        public string Target => Path.Combine(Dir, "app");
        public string UninstallerSource => Path.Combine(Dir, "setup-bin");
        public string RegKey { get; } = @"Software\EditorHelperTests\" + Guid.NewGuid().ToString("N")[..8];

        public Env()
        {
            Directory.CreateDirectory(Dir);
            Directory.CreateDirectory(UninstallerSource);
            File.WriteAllText(Path.Combine(UninstallerSource, "EditorHelperSetup.exe"), "setup-exe");
            File.WriteAllText(Path.Combine(UninstallerSource, "EditorHelperSetup.dll"), "setup-dll");
            File.WriteAllText(Path.Combine(UninstallerSource, "payload.lzma"), "must-not-be-copied");
        }

        /// <summary>Готовый payload: набор файлов, version влияет на содержимое.</summary>
        public string Payload(string name, Dictionary<string, string> files)
        {
            var dir = Path.Combine(Dir, "payload-" + name);
            Directory.CreateDirectory(dir);
            foreach (var (rel, content) in files)
            {
                var path = Path.Combine(dir, rel.Replace('/', Path.DirectorySeparatorChar));
                Directory.CreateDirectory(Path.GetDirectoryName(path)!);
                File.WriteAllText(path, content);
            }
            return dir;
        }

        public InstallEngine Engine(string payload, string version, Action<string>? checkpoint = null) =>
            new(new InstallEngineOptions
            {
                PayloadDirectory = payload,
                UninstallerSourceDirectory = UninstallerSource,
                RegistryKeyPath = RegKey,
                CloseRunningApp = false,
                Version = version,
                Checkpoint = checkpoint
            });

        public InstallOptions Options(bool register = false) => new()
        {
            InstallFolder = Target,
            RegisterInSystem = register
        };
    }

    private static Dictionary<string, string> V1() => new()
    {
        ["EditorHelper.exe"] = "exe-v1",
        ["EditorHelper.dll"] = "dll-v1",
        ["Data/catalog.json"] = "catalog-v1",
        ["lib/old-helper.dll"] = "old-helper",
        ["lib/shared.dll"] = "shared"
    };

    // v2: dll обновлён, old-helper убран, появился new-helper
    private static Dictionary<string, string> V2() => new()
    {
        ["EditorHelper.exe"] = "exe-v2",
        ["EditorHelper.dll"] = "dll-v2",
        ["Data/catalog.json"] = "catalog-v1",
        ["lib/new-helper.dll"] = "new-helper",
        ["lib/shared.dll"] = "shared"
    };

    private static readonly Progress<InstallProgress> NoProgress = new(_ => { });

    private static Dictionary<string, string> Snapshot(string folder)
    {
        var result = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        if (!Directory.Exists(folder)) return result;
        foreach (var file in Directory.EnumerateFiles(folder, "*", SearchOption.AllDirectories))
        {
            var rel = Path.GetRelativePath(folder, file).Replace('\\', '/');
            result[rel] = Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(file)));
        }
        return result;
    }

    private static bool NoLeftovers(string target) =>
        !Directory.Exists(Path.Combine(target, ".eh-staging")) &&
        !Directory.Exists(Path.Combine(target, ".eh-rollback")) &&
        !File.Exists(Path.Combine(target, ".eh-journal.json"));

    private static bool SameSnapshot(Dictionary<string, string> a, Dictionary<string, string> b) =>
        a.Count == b.Count && a.All(p => b.TryGetValue(p.Key, out var h) && h == p.Value);

    private static string Read(string target, string rel) =>
        File.ReadAllText(Path.Combine(target, rel.Replace('/', Path.DirectorySeparatorChar)));

    // ------------------------------------------------------------- чистая установка

    private static void TestCleanInstall()
    {
        Section("Clean install");
        var env = new Env();
        var engine = env.Engine(env.Payload("v1", V1()), "1.0.0");

        engine.Install(env.Options(), NoProgress);

        Check("all payload files installed", V1().All(p => File.Exists(Path.Combine(env.Target, p.Key.Replace('/', '\\')))));
        Check("file contents match payload", Read(env.Target, "EditorHelper.exe") == "exe-v1" && Read(env.Target, "lib/shared.dll") == "shared");
        Check("uninstaller copied", File.Exists(Path.Combine(env.Target, "uninstall", "EditorHelperSetup.exe")));
        Check("payload archive not copied into uninstall folder", !File.Exists(Path.Combine(env.Target, "uninstall", "payload.lzma")));
        Check("no staging, rollback or journal left", NoLeftovers(env.Target));
        Check("install folder reported", engine.InstalledExeFolder == env.Target);

        var manifest = InstallManifest.Load(env.Target);
        Check("manifest written with version", manifest is { Version: "1.0.0" });
        Check("manifest lists every installed file",
            manifest != null && V1().Keys.All(k => manifest.Files.Any(f => f.Path == k)) &&
            manifest.Files.Any(f => f.Path == "uninstall/EditorHelperSetup.exe"));
        Check("manifest hashes are right",
            manifest != null && manifest.Files.All(f => Snapshot(env.Target)[f.Path] == f.Sha256.ToUpperInvariant()));
    }

    private static void TestReinstall()
    {
        Section("Reinstall over the same version");
        var env = new Env();
        var payload = env.Payload("v1", V1());
        env.Engine(payload, "1.0.0").Install(env.Options(), NoProgress);
        var first = Snapshot(env.Target);

        env.Engine(payload, "1.0.0").Install(env.Options(), NoProgress);

        Check("repeat install succeeds with identical result", SameSnapshot(first, Snapshot(env.Target)));
        Check("no leftovers after reinstall", NoLeftovers(env.Target));

        // Повреждённая установка: файл удалён руками. Повторная установка её чинит
        File.Delete(Path.Combine(env.Target, "lib", "shared.dll"));
        File.WriteAllText(Path.Combine(env.Target, "EditorHelper.dll"), "corrupted");
        env.Engine(payload, "1.0.0").Install(env.Options(), NoProgress);
        Check("reinstall repairs missing and damaged files", SameSnapshot(first, Snapshot(env.Target)));
    }

    // ------------------------------------------------------------- обновление

    private static void TestUpgrade()
    {
        Section("Upgrade");
        var env = new Env();
        env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(), NoProgress);

        // Свои файлы пользователя в папке приложения
        File.WriteAllText(Path.Combine(env.Target, "my-notes.txt"), "keep me");
        Directory.CreateDirectory(Path.Combine(env.Target, "my-plugins"));
        File.WriteAllText(Path.Combine(env.Target, "my-plugins", "a.jsx"), "user plugin");

        env.Engine(env.Payload("v2", V2()), "1.1.0").Install(env.Options(), NoProgress);

        Check("changed files updated", Read(env.Target, "EditorHelper.exe") == "exe-v2" && Read(env.Target, "EditorHelper.dll") == "dll-v2");
        Check("new files added", Read(env.Target, "lib/new-helper.dll") == "new-helper");
        Check("files removed in the new version are gone", !File.Exists(Path.Combine(env.Target, "lib", "old-helper.dll")));
        Check("unchanged files kept", Read(env.Target, "lib/shared.dll") == "shared");
        Check("user files in app folder untouched",
            Read(env.Target, "my-notes.txt") == "keep me" && Read(env.Target, "my-plugins/a.jsx") == "user plugin");
        Check("manifest updated to new version", InstallManifest.Load(env.Target) is { Version: "1.1.0" });
        Check("no leftovers after upgrade", NoLeftovers(env.Target));

        // Данные пользователя лежат вне папки приложения и установщик к ним не обращается
        var userData = Path.Combine(env.Dir, "userdata");
        Directory.CreateDirectory(userData);
        File.WriteAllText(Path.Combine(userData, "settings.json"), "{\"lang\":\"ru\"}");
        env.Engine(env.Payload("v1b", V1()), "1.0.0").Install(env.Options(), NoProgress);
        Check("downgrade (same mechanism) works", Read(env.Target, "EditorHelper.exe") == "exe-v1");
        Check("user data outside the app folder untouched", File.ReadAllText(Path.Combine(userData, "settings.json")) == "{\"lang\":\"ru\"}");
    }

    // ------------------------------------------------------------- сбои

    private static void TestFailureAtEveryStep()
    {
        Section("Failure at every step keeps the previous version");

        // Собираем список точек, на которых бывает сбой: один пробный проход
        var points = new List<string>();
        {
            var probe = new Env();
            probe.Engine(probe.Payload("v1", V1()), "1.0.0").Install(probe.Options(), NoProgress);
            probe.Engine(probe.Payload("v2", V2()), "1.1.0", points.Add).Install(probe.Options(), NoProgress);
        }
        Check("probe run reports checkpoints", points.Count >= 8 && points.Contains("staged") && points.Any(p => p.StartsWith("placing:")), string.Join(",", points));

        foreach (var point in points)
        {
            var env = new Env();
            env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(register: true), NoProgress);
            File.WriteAllText(Path.Combine(env.Target, "my-notes.txt"), "keep me");
            var before = Snapshot(env.Target);

            InstallFailedException? failure = null;
            try
            {
                env.Engine(env.Payload("v2", V2()), "1.1.0", name =>
                {
                    if (name == point) throw new IOException("simulated failure at " + point);
                }).Install(env.Options(register: true), NoProgress);
            }
            catch (InstallFailedException ex) { failure = ex; }

            // «registered» и «committed» сработают уже после замены, но тоже обязаны откатиться
            Check($"[{point}] install reports failure", failure != null);
            Check($"[{point}] previous version restored flag", failure is { PreviousVersionRestored: true });
            Check($"[{point}] files identical to before", SameSnapshot(before, Snapshot(env.Target)));
            Check($"[{point}] no leftovers", NoLeftovers(env.Target));
            Check($"[{point}] registry still describes old version", ReadRegistryVersion(env.RegKey) == "1.0.0");
            Check($"[{point}] message is readable", failure != null && failure.Message.Contains("Прежняя версия возвращена"));
        }

        // Сбой при самой первой установке: после отката не остаётся ни файлов, ни записи
        var fresh = new Env();
        InstallFailedException? freshFailure = null;
        try
        {
            fresh.Engine(fresh.Payload("v1", V1()), "1.0.0", n => { if (n == "committed") throw new IOException("x"); })
                .Install(fresh.Options(register: true), NoProgress);
        }
        catch (InstallFailedException ex) { freshFailure = ex; }
        Check("failed first install fails cleanly", freshFailure != null);
        Check("failed first install leaves no application files",
            !File.Exists(Path.Combine(fresh.Target, "EditorHelper.exe")) && !File.Exists(Path.Combine(fresh.Target, "EditorHelper.dll")));
        Check("failed first install leaves no registry entry", ReadRegistryVersion(fresh.RegKey) == null);
        Check("failed first install leaves no service folders", NoLeftovers(fresh.Target));
    }

    private static string? ReadRegistryVersion(string key)
    {
        using var k = Registry.CurrentUser.OpenSubKey(key);
        return k?.GetValue("DisplayVersion") as string;
    }

    // Процесс могли убить посреди замены (питание, диспетчер задач). Состояние диска
    // в этот момент снимаем из чекпойнта и дальше работаем уже с копией
    private static void TestCrashRecovery()
    {
        Section("Interrupted install recovery");

        var crashPoints = new[] { "backed-up", "placing:EditorHelper.dll", "placing:lib/new-helper.dll", "committed" };

        foreach (var point in crashPoints)
        {
            var env = new Env();
            env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(), NoProgress);
            var before = Snapshot(env.Target);

            var crashed = Path.Combine(env.Dir, "crashed-disk");
            try
            {
                env.Engine(env.Payload("v2", V2()), "1.1.0", name =>
                {
                    if (name != point) return;
                    CopyDirectory(env.Target, crashed);
                    throw new IOException("crash");
                }).Install(env.Options(), NoProgress);
            }
            catch (InstallFailedException) { }

            Check($"[{point}] crash snapshot captured with a journal", File.Exists(Path.Combine(crashed, ".eh-journal.json")));

            // Следующий запуск установщика: сначала доводит откат до конца
            var recovery = env.Engine(env.Payload("v2r", V2()), "1.1.0");
            recovery.RecoverIncompleteInstall(crashed);
            Check($"[{point}] recovery restores the previous version", SameSnapshot(before, Snapshot(crashed)));
            Check($"[{point}] recovery cleans service folders", NoLeftovers(crashed));
        }

        // Сквозной сценарий: после оборванной установки обычная установка поверх проходит
        var e2 = new Env();
        e2.Engine(e2.Payload("v1", V1()), "1.0.0").Install(e2.Options(), NoProgress);
        var leftover = Path.Combine(e2.Dir, "leftover");
        try
        {
            e2.Engine(e2.Payload("v2", V2()), "1.1.0", n =>
            {
                if (n != "placing:lib/new-helper.dll") return;
                CopyDirectory(e2.Target, leftover);
                throw new IOException("crash");
            }).Install(e2.Options(), NoProgress);
        }
        catch (InstallFailedException) { }

        var options = new InstallOptions { InstallFolder = leftover, RegisterInSystem = false };
        e2.Engine(e2.Payload("v2full", V2()), "1.1.0").Install(options, NoProgress);
        Check("install over a crashed state completes", Read(leftover, "EditorHelper.exe") == "exe-v2" && NoLeftovers(leftover));
        Check("it leaves exactly the new version",
            !File.Exists(Path.Combine(leftover, "lib", "old-helper.dll")) && File.Exists(Path.Combine(leftover, "lib", "new-helper.dll")));

        // Журнал помечен завершённым, но служебные папки остались: просто чистим, файлы не откатываем
        var e3 = new Env();
        e3.Engine(e3.Payload("v1", V1()), "1.0.0").Install(e3.Options(), NoProgress);
        e3.Engine(e3.Payload("v2", V2()), "1.1.0").Install(e3.Options(), NoProgress);
        var done = Snapshot(e3.Target);
        Directory.CreateDirectory(Path.Combine(e3.Target, ".eh-rollback"));
        File.WriteAllText(Path.Combine(e3.Target, ".eh-rollback", "EditorHelper.exe"), "old-binary");
        File.WriteAllText(Path.Combine(e3.Target, ".eh-journal.json"), "{\"State\":\"committed\",\"New\":[],\"Old\":[]}");
        e3.Engine(e3.Payload("v2c", V2()), "1.1.0").RecoverIncompleteInstall(e3.Target);
        Check("committed journal is cleaned without rolling back", SameSnapshot(done, Snapshot(e3.Target)));
    }

    private static void TestBrokenPayload()
    {
        Section("Broken payload");
        var env = new Env();
        env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(), NoProgress);
        var before = Snapshot(env.Target);

        var broken = V2();
        broken.Remove("EditorHelper.dll");
        InstallFailedException? failure = null;
        try { env.Engine(env.Payload("broken", broken), "1.1.0").Install(env.Options(), NoProgress); }
        catch (InstallFailedException ex) { failure = ex; }

        Check("payload without the main assembly is refused", failure != null && failure.Message.Contains("EditorHelper.dll"));
        Check("previous version untouched", SameSnapshot(before, Snapshot(env.Target)));
        Check("nothing left behind", NoLeftovers(env.Target));

        // Установщик без payload вообще
        InstallFailedException? missing = null;
        try
        {
            new InstallEngine(new InstallEngineOptions { PayloadDirectory = Path.Combine(env.Dir, "no-such-dir"), CloseRunningApp = false, UninstallerSourceDirectory = "" })
                .Install(env.Options(), NoProgress);
        }
        catch (InstallFailedException ex) { missing = ex; }
        catch (DirectoryNotFoundException) { missing = new InstallFailedException("dir", true); }
        Check("missing payload is a clean failure", missing != null && SameSnapshot(before, Snapshot(env.Target)));

        // Пустая папка установки
        InstallFailedException? empty = null;
        try { env.Engine(env.Payload("v1x", V1()), "1.0.0").Install(new InstallOptions { InstallFolder = "  " }, NoProgress); }
        catch (InstallFailedException ex) { empty = ex; }
        Check("empty install folder refused", empty != null);

        // Корень диска и системная папка
        var root = Path.GetPathRoot(Environment.SystemDirectory)!;
        InstallFailedException? driveRoot = null;
        try { env.Engine(env.Payload("v1y", V1()), "1.0.0").Install(new InstallOptions { InstallFolder = root }, NoProgress); }
        catch (InstallFailedException ex) { driveRoot = ex; }
        Check("drive root refused", driveRoot != null && driveRoot.Message.Contains("корень диска"));

        InstallFailedException? system = null;
        try { env.Engine(env.Payload("v1z", V1()), "1.0.0").Install(new InstallOptions { InstallFolder = Path.Combine(Environment.SystemDirectory, "EH") }, NoProgress); }
        catch (InstallFailedException ex) { system = ex; }
        Check("Windows folder refused", system != null && system.Message.Contains("системную папку"));
    }

    private static void TestLockedFileDuringUpgrade()
    {
        Section("Locked file during upgrade");
        var env = new Env();
        env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(register: true), NoProgress);
        var before = Snapshot(env.Target);

        // Антивирус или запущенный процесс держит файл: заменить его нельзя
        InstallFailedException? failure = null;
        using (new FileStream(Path.Combine(env.Target, "EditorHelper.dll"), FileMode.Open, FileAccess.Read, FileShare.None))
        {
            try { env.Engine(env.Payload("v2", V2()), "1.1.0").Install(env.Options(register: true), NoProgress); }
            catch (InstallFailedException ex) { failure = ex; }
        }

        Check("locked file makes the upgrade fail", failure != null);
        Check("previous version restored after locked file", failure is { PreviousVersionRestored: true } && SameSnapshot(before, Snapshot(env.Target)));
        Check("registry untouched", ReadRegistryVersion(env.RegKey) == "1.0.0");

        // Файл освободили: тот же апдейт проходит
        env.Engine(env.Payload("v2b", V2()), "1.1.0").Install(env.Options(register: true), NoProgress);
        Check("upgrade succeeds once the file is free", Read(env.Target, "EditorHelper.dll") == "dll-v2" && ReadRegistryVersion(env.RegKey) == "1.1.0");
    }

    private static void TestRepeatedCycles()
    {
        Section("Repeated install and upgrade cycles");
        var env = new Env();
        var p1 = env.Payload("v1", V1());
        var p2 = env.Payload("v2", V2());

        var ok = true;
        for (var i = 0; i < 6 && ok; i++)
        {
            var payload = i % 2 == 0 ? p1 : p2;
            env.Engine(payload, i % 2 == 0 ? "1.0.0" : "1.1.0").Install(env.Options(), NoProgress);
            var expectedExe = i % 2 == 0 ? "exe-v1" : "exe-v2";
            ok = Read(env.Target, "EditorHelper.exe") == expectedExe && NoLeftovers(env.Target);
        }
        Check("six alternating installs stay consistent", ok);
        Check("no orphan files from the other version",
            !File.Exists(Path.Combine(env.Target, "lib", "old-helper.dll")) && File.Exists(Path.Combine(env.Target, "lib", "new-helper.dll")));
    }

    // ------------------------------------------------------------- пути и формат

    private static void TestPathSafety()
    {
        Section("Path safety");
        Check("plain relative path ok", PathSafe.IsSafeRelative("lib/a.dll"));
        Check("parent traversal rejected", !PathSafe.IsSafeRelative("../evil.dll"));
        Check("nested traversal rejected", !PathSafe.IsSafeRelative("lib/../../evil.dll"));
        Check("backslash traversal rejected", !PathSafe.IsSafeRelative("..\\evil.dll"));
        Check("absolute path rejected", !PathSafe.IsSafeRelative("C:\\Windows\\x.dll"));
        Check("rooted path rejected", !PathSafe.IsSafeRelative("/etc/x"));
        Check("empty rejected", !PathSafe.IsSafeRelative(""));
        Check("alternate stream rejected", !PathSafe.IsSafeRelative("a.dll:stream"));

        var threw = false;
        try { PathSafe.Combine(Root, "..\\outside.txt"); } catch (InvalidDataException) { threw = true; }
        Check("Combine refuses to leave the root", threw);

        // Манифест на диске подделан: небезопасные записи при загрузке отбрасываются
        var env = new Env();
        Directory.CreateDirectory(Path.Combine(env.Target, "uninstall"));
        File.WriteAllText(InstallManifest.PathFor(env.Target),
            "{\"Version\":\"1\",\"Files\":[{\"Path\":\"ok.dll\",\"Size\":1,\"Sha256\":\"\"},{\"Path\":\"..\\\\..\\\\evil.dll\",\"Size\":1,\"Sha256\":\"\"},{\"Path\":\"C:\\\\Windows\\\\win.ini\",\"Size\":1,\"Sha256\":\"\"}]}");
        var loaded = InstallManifest.Load(env.Target);
        Check("tampered manifest keeps only safe paths", loaded != null && loaded.Files.Count == 1 && loaded.Files[0].Path == "ok.dll");

        File.WriteAllText(InstallManifest.PathFor(env.Target), "{ not json");
        Check("corrupt manifest does not crash", InstallManifest.Load(env.Target) == null);
    }

    private static void TestPayloadFormat()
    {
        Section("Payload archive");
        var env = new Env();
        var src = env.Payload("pack", V1());
        var archive = Path.Combine(env.Dir, "payload.lzma");
        LzmaPayload.Pack(src, archive);
        var outDir = Path.Combine(env.Dir, "unpacked");
        var count = LzmaPayload.Extract(archive, outDir);

        Check("round trip restores every file", count == V1().Count && SameSnapshot(Snapshot(src), Snapshot(outDir)));

        // Архив с путём за пределами папки (zip-slip) распаковывать нельзя
        var evil = Path.Combine(env.Dir, "evil.lzma");
        WriteRawArchive(evil, "../../evil.txt", "pwned");
        var blocked = false;
        try { LzmaPayload.Extract(evil, Path.Combine(env.Dir, "evil-out")); } catch (InvalidDataException) { blocked = true; }
        Check("archive entry escaping the folder is refused", blocked && !File.Exists(Path.Combine(env.Dir, "..", "evil.txt")));

        var garbage = Path.Combine(env.Dir, "garbage.lzma");
        File.WriteAllText(garbage, "not an archive at all");
        var rejected = false;
        try { LzmaPayload.Extract(garbage, Path.Combine(env.Dir, "garbage-out")); } catch (InvalidDataException) { rejected = true; }
        Check("garbage file rejected by magic", rejected);

        // Обрезанный архив: ошибка, а не тихая половинчатая распаковка
        var bytes = File.ReadAllBytes(archive);
        var truncated = Path.Combine(env.Dir, "truncated.lzma");
        File.WriteAllBytes(truncated, bytes[..(bytes.Length / 2)]);
        var failed = false;
        try { LzmaPayload.Extract(truncated, Path.Combine(env.Dir, "trunc-out")); } catch (Exception ex) when (ex is EndOfStreamException or InvalidDataException or IOException) { failed = true; }
        Check("truncated archive fails loudly", failed);
    }

    private static void TestEmbeddedPayload()
    {
        Section("Payload embedded in the installer exe");
        var env = new Env();
        var archive = Path.Combine(env.Dir, "payload.lzma");
        LzmaPayload.Pack(env.Payload("pack", V1()), archive);

        // Вместо настоящего однофайлового установщика: произвольные байты с заголовком PE
        var setupBytes = new byte[300_000];
        new Random(7).NextBytes(setupBytes);
        setupBytes[0] = (byte)'M'; setupBytes[1] = (byte)'Z';
        var setupExe = Path.Combine(env.Dir, "EditorHelperSetup.exe");
        File.WriteAllBytes(setupExe, setupBytes);

        var dist = Path.Combine(env.Dir, "Downloads", "EditorHelper-Setup-1.0.0.exe");
        Directory.CreateDirectory(Path.GetDirectoryName(dist)!);
        // Чужой файл рядом с дистрибутивом: в деинсталлятор он попасть не должен
        File.WriteAllText(Path.Combine(env.Dir, "Downloads", "holiday.jpg"), "user file");
        EmbeddedPayload.Attach(setupExe, archive, dist);

        var bundle = EmbeddedPayload.Find(dist);
        Check("embedded payload is found by the tail",
            bundle != null && bundle.Offset == setupBytes.Length && bundle.Length == new FileInfo(archive).Length);
        Check("plain exe without payload is not mistaken for a bundle", EmbeddedPayload.Find(setupExe) == null);
        Check("missing file is not a bundle", EmbeddedPayload.Find(Path.Combine(env.Dir, "nope.exe")) == null);

        var engine = new InstallEngine(new InstallEngineOptions
        {
            InstallerExe = dist,
            RegistryKeyPath = env.RegKey,
            CloseRunningApp = false,
            Version = "1.0.0"
        });
        Check("installer with embedded payload reports it has payload", engine.HasPayload());
        Check("self-check reads every file of the embedded payload", engine.VerifyEmbeddedPayload().Count == V1().Count);

        engine.Install(env.Options(), NoProgress);
        Check("files installed from the payload inside the exe",
            Read(env.Target, "EditorHelper.exe") == "exe-v1" && Read(env.Target, "Data/catalog.json") == "catalog-v1");

        var uninstaller = Path.Combine(env.Target, "uninstall", "EditorHelperSetup.exe");
        Check("uninstaller is the installer without the payload",
            File.Exists(uninstaller) && File.ReadAllBytes(uninstaller).AsSpan().SequenceEqual(setupBytes));
        // Рядом с деинсталлятором лежит только манифест установки
        var uninstallFiles = Directory.GetFiles(Path.Combine(env.Target, "uninstall")).Select(Path.GetFileName)
            .Where(n => n != "install-manifest.json").ToList();
        Check("uninstall folder holds only the uninstaller (nothing from Downloads)",
            uninstallFiles.Count == 1 && uninstallFiles[0] == "EditorHelperSetup.exe");
        Check("bare uninstaller is not a bundle", EmbeddedPayload.Find(uninstaller) == null);

        // Недокачанный файл: обрезан конец, хвоста нет
        var distBytes = File.ReadAllBytes(dist);
        var truncated = Path.Combine(env.Dir, "truncated.exe");
        File.WriteAllBytes(truncated, distBytes[..(distBytes.Length - 5000)]);
        var truncatedEngine = new InstallEngine(new InstallEngineOptions { InstallerExe = truncated, RegistryKeyPath = env.RegKey, CloseRunningApp = false, Version = "1.0.0", UninstallerSourceDirectory = "" });
        Check("truncated download has no payload (reported at launch)", !truncatedEngine.HasPayload());
        string? truncatedMessage = null;
        try { truncatedEngine.Install(new InstallOptions { InstallFolder = Path.Combine(env.Dir, "app-trunc") }, NoProgress); }
        catch (InstallFailedException ex) { truncatedMessage = ex.Message; }
        Check("installing from a truncated download fails with a clear message",
            truncatedMessage != null && truncatedMessage.Contains("скачан не полностью"));

        // Хвост на месте, но длина не сходится с файлом: повреждение, а не «нет payload»
        var tampered = Path.Combine(env.Dir, "tampered.exe");
        var tamperedBytes = (byte[])distBytes.Clone();
        BitConverter.GetBytes((long)12345).CopyTo(tamperedBytes, tamperedBytes.Length - EmbeddedPayload.TailSize + 8);
        File.WriteAllBytes(tampered, tamperedBytes);
        var mismatch = false;
        try { EmbeddedPayload.Find(tampered); } catch (InvalidDataException) { mismatch = true; }
        Check("tail with wrong length is reported as damage", mismatch);

        // Испорченные байты внутри payload: самопроверка сборки их ловит
        var corrupt = Path.Combine(env.Dir, "corrupt.exe");
        var corruptBytes = (byte[])distBytes.Clone();
        for (var i = setupBytes.Length + 40; i < setupBytes.Length + 140; i++) corruptBytes[i] ^= 0x5A;
        File.WriteAllBytes(corrupt, corruptBytes);
        var caught = false;
        try { new InstallEngine(new InstallEngineOptions { InstallerExe = corrupt, Version = "1.0.0" }).VerifyEmbeddedPayload(); }
        catch (InvalidDataException) { caught = true; }
        Check("corrupted payload bytes fail the self-check", caught);

        var corruptTarget = Path.Combine(env.Dir, "app-corrupt");
        string? corruptMessage = null;
        try
        {
            new InstallEngine(new InstallEngineOptions { InstallerExe = corrupt, RegistryKeyPath = env.RegKey, CloseRunningApp = false, Version = "1.0.0", UninstallerSourceDirectory = "" })
                .Install(new InstallOptions { InstallFolder = corruptTarget }, NoProgress);
        }
        catch (InstallFailedException ex) { corruptMessage = ex.Message; }
        Check("corrupted installer refuses to install and says to re-download",
            corruptMessage != null && corruptMessage.Contains("Скачайте его заново")
            && !File.Exists(Path.Combine(corruptTarget, "EditorHelper.exe")));

        // Обновление поверх старой установки, где деинсталлятор был папкой из многих файлов
        var old = new Env();
        old.Engine(old.Payload("v1", V1()), "1.0.0").Install(old.Options(), NoProgress);
        var hadOldDll = File.Exists(Path.Combine(old.Target, "uninstall", "EditorHelperSetup.dll"));
        new InstallEngine(new InstallEngineOptions { InstallerExe = dist, RegistryKeyPath = old.RegKey, CloseRunningApp = false, Version = "1.1.0" })
            .Install(old.Options(), NoProgress);
        Check("upgrade to the single-file installer removes the old multi-file uninstaller",
            hadOldDll && !File.Exists(Path.Combine(old.Target, "uninstall", "EditorHelperSetup.dll"))
            && File.ReadAllBytes(Path.Combine(old.Target, "uninstall", "EditorHelperSetup.exe")).AsSpan().SequenceEqual(setupBytes));
    }

    private static void WriteRawArchive(string path, string rel, string content)
    {
        using var file = File.Create(path);
        file.Write(Encoding.ASCII.GetBytes("EHP1"));
        using var deflate = new DeflateStream(file, CompressionLevel.Fastest, leaveOpen: true);
        var name = Encoding.UTF8.GetBytes(rel);
        var data = Encoding.UTF8.GetBytes(content);
        deflate.WriteByte((byte)name.Length);
        deflate.Write(name);
        deflate.WriteByte((byte)data.Length);
        deflate.Write(data);
        deflate.WriteByte(0);
    }

    // ------------------------------------------------------------- удаление

    private static void TestUninstall()
    {
        Section("Uninstall");
        var env = new Env();
        env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(register: true), NoProgress);
        File.WriteAllText(Path.Combine(env.Target, "my-notes.txt"), "user file");

        var userData = Path.Combine(env.Dir, "userdata");
        Directory.CreateDirectory(userData);
        File.WriteAllText(Path.Combine(userData, "session.bin"), "secret");

        var engine = Uninstaller(env);
        Check("install is found through the registry", engine.FindInstall() == env.Target);
        var result = engine.Uninstall(new Progress<UninstallProgress>(_ => { }));

        Check("application files removed",
            !File.Exists(Path.Combine(env.Target, "EditorHelper.exe")) && !File.Exists(Path.Combine(env.Target, "lib", "shared.dll")));
        Check("user's own file in the app folder kept", File.Exists(Path.Combine(env.Target, "my-notes.txt")));
        Check("user data kept", File.ReadAllText(Path.Combine(userData, "session.bin")) == "secret");
        Check("registry entry removed", ReadRegistryVersion(env.RegKey) == null);
        Check("nothing failed", result.Failed.Count == 0 && result.Removed >= V1().Count);
        Check("empty subfolders removed", !Directory.Exists(Path.Combine(env.Target, "lib")) && !Directory.Exists(Path.Combine(env.Target, "Data")));

        // Занятый файл: удаление не падает, запись в реестре остаётся, чтобы можно было повторить
        var env2 = new Env();
        env2.Engine(env2.Payload("v1", V1()), "1.0.0").Install(env2.Options(register: true), NoProgress);
        UninstallResult busy;
        using (new FileStream(Path.Combine(env2.Target, "lib", "shared.dll"), FileMode.Open, FileAccess.Read, FileShare.None))
            busy = Uninstaller(env2).Uninstall(new Progress<UninstallProgress>(_ => { }));
        Check("locked file reported, not thrown", busy.Failed.Count == 1 && busy.Failed[0].EndsWith("shared.dll"));
        Check("registry entry kept after a partial uninstall", ReadRegistryVersion(env2.RegKey) == "1.0.0");
        var retry = Uninstaller(env2).Uninstall(new Progress<UninstallProgress>(_ => { }));
        Check("second attempt completes", retry.Failed.Count == 0 && ReadRegistryVersion(env2.RegKey) == null);

        // Прерванная установка тоже вычищается при удалении
        var env3 = new Env();
        env3.Engine(env3.Payload("v1", V1()), "1.0.0").Install(env3.Options(register: true), NoProgress);
        Directory.CreateDirectory(Path.Combine(env3.Target, ".eh-staging"));
        File.WriteAllText(Path.Combine(env3.Target, ".eh-staging", "x.dll"), "x");
        File.WriteAllText(Path.Combine(env3.Target, ".eh-journal.json"), "{}");
        Uninstaller(env3).Uninstall(new Progress<UninstallProgress>(_ => { }));
        Check("service leftovers removed on uninstall", NoLeftovers(env3.Target));
    }

    private static UninstallEngine Uninstaller(Env env) => new(new UninstallEngineOptions
    {
        RegistryKeyPath = env.RegKey,
        CloseRunningApp = false,
        RemoveShortcuts = false,
        ScheduleSelfDelete = false
    });

    private static void TestLegacyUninstall()
    {
        Section("Uninstall of an install without a manifest");
        var env = new Env();
        Directory.CreateDirectory(env.Target);
        File.WriteAllText(Path.Combine(env.Target, "EditorHelper.exe"), "e");
        File.WriteAllText(Path.Combine(env.Target, "EditorHelper.dll"), "d");
        File.WriteAllText(Path.Combine(env.Target, "EditorHelper.deps.json"), "{}");
        File.WriteAllText(Path.Combine(env.Target, "my-photo.png"), "photo");

        var result = Uninstaller(env).Uninstall(env.Target, new Progress<UninstallProgress>(_ => { }));
        Check("known build files removed", !File.Exists(Path.Combine(env.Target, "EditorHelper.exe")) && !File.Exists(Path.Combine(env.Target, "EditorHelper.deps.json")));
        Check("unknown user file kept", File.Exists(Path.Combine(env.Target, "my-photo.png")));
        Check("no failures", result.Failed.Count == 0);
    }

    // ------------------------------------------------------------- реестр, мьютекс, требования

    private static void TestRegistration()
    {
        Section("System registration");
        var env = new Env();
        env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(register: true), NoProgress);

        using var key = Registry.CurrentUser.OpenSubKey(env.RegKey);
        Check("DisplayVersion written", key?.GetValue("DisplayVersion") as string == "1.0.0");
        Check("InstallLocation written", key?.GetValue("InstallLocation") as string == env.Target);
        Check("UninstallString points to our uninstaller",
            (key?.GetValue("UninstallString") as string ?? "").Contains("uninstall") &&
            (key?.GetValue("UninstallString") as string ?? "").EndsWith("--uninstall"));

        var found = env.Engine(env.Payload("v2", V2()), "1.1.0").FindExistingInstall();
        Check("existing install detected with its version", found is { Version: "1.0.0" } && found.InstallFolder == env.Target);

        var none = new Env().Engine(env.Payload("v3", V1()), "1.0.0").FindExistingInstall();
        Check("no install in a fresh registry key", none == null);

        // Без RegisterInSystem в реестр ничего не пишется
        var quiet = new Env();
        quiet.Engine(quiet.Payload("v1", V1()), "1.0.0").Install(quiet.Options(register: false), NoProgress);
        Check("RegisterInSystem=false writes nothing", ReadRegistryVersion(quiet.RegKey) == null);
    }

    private static void TestSingleInstance()
    {
        Section("Single instance guard");
        var name = "Local\\EditorHelperSetupTest-" + Guid.NewGuid().ToString("N");
        using var first = new SingleInstanceGuard(name);
        Check("first instance acquires", first.Acquired);

        bool secondAcquired;
        // Мьютекс принадлежит потоку, поэтому второй захват проверяем из другого потока
        var t = new Thread(() =>
        {
            using var second = new SingleInstanceGuard(name);
            secondAcquired = second.Acquired;
            Check("second instance is refused", !secondAcquired);
        });
        t.Start();
        t.Join();

        first.Dispose();
        var t2 = new Thread(() =>
        {
            using var third = new SingleInstanceGuard(name);
            Check("after release a new instance can start", third.Acquired);
        });
        t2.Start();
        t2.Join();
    }

    private static void TestRequirements()
    {
        Section("System requirements");
        var ok = Path.Combine(Path.GetTempPath(), "eh-req-" + Guid.NewGuid().ToString("N"));
        Check("a normal folder passes", SystemRequirements.Check(ok, 10 * 1024 * 1024).Count == 0);
        Check("not enough space is reported",
            SystemRequirements.Check(ok, long.MaxValue / 4).Any(p => p.Contains("мало места")));
        Check("drive root is rejected", SystemRequirements.Check(Path.GetPathRoot(ok), 1).Any(p => p.Contains("корень диска")));
        Check("Windows folder is rejected",
            SystemRequirements.Check(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "x"), 1).Any(p => p.Contains("системную")));
        Check("invalid path is reported, not thrown", SystemRequirements.Check("C:\\bad|path?", 1).Count > 0);
    }

    private static void TestArguments()
    {
        Section("Command line");
        var a = SetupArguments.Parse(new[] { "--update", "--wait-pid", "1234", "--install-dir", "D:\\Apps\\Editor Helper", "--no-launch", "--no-register" });
        Check("update flags parsed", a.Update && a.NoLaunch && a.NoRegister && a.WaitPid == 1234 && a.InstallDir == "D:\\Apps\\Editor Helper");
        Check("uninstall flag parsed", SetupArguments.Parse(new[] { "--UNINSTALL" }).Uninstall);
        var empty = SetupArguments.Parse(Array.Empty<string>());
        Check("no arguments means the wizard", !empty.Update && !empty.Uninstall && empty.InstallDir == null);
        var broken = SetupArguments.Parse(new[] { "--wait-pid", "abc", "--install-dir" });
        Check("malformed values are ignored", broken.WaitPid == null && broken.InstallDir == null);
    }


    // ------------------------------------------------------------- архив, ярлыки

    private static void TestArchiveInstallAndShortcuts()
    {
        Section("Install from the payload archive, with shortcuts");
        var env = new Env();
        var archive = Path.Combine(env.Dir, "payload.lzma");
        LzmaPayload.Pack(env.Payload("pack", V1()), archive);

        var desktop = Path.Combine(env.Dir, "desktop");
        var menu = Path.Combine(env.Dir, "startmenu");
        Directory.CreateDirectory(desktop);
        Directory.CreateDirectory(menu);

        InstallEngine Engine(Action<string>? checkpoint = null) => new(new InstallEngineOptions
        {
            PayloadArchive = archive,
            UninstallerSourceDirectory = env.UninstallerSource,
            RegistryKeyPath = env.RegKey,
            CloseRunningApp = false,
            Version = "1.0.0",
            DesktopDirectory = desktop,
            StartMenuDirectory = menu,
            Checkpoint = checkpoint
        });

        var options = new InstallOptions { InstallFolder = env.Target, RegisterInSystem = true, CreateDesktopShortcut = true, CreateStartMenuShortcut = true };
        Engine().Install(options, NoProgress);

        Check("files unpacked from the .lzma archive", Read(env.Target, "EditorHelper.exe") == "exe-v1" && Read(env.Target, "Data/catalog.json") == "catalog-v1");
        Check("desktop shortcut created", File.Exists(Path.Combine(desktop, "Editor Helper.lnk")));
        Check("start menu shortcut created", File.Exists(Path.Combine(menu, "Editor Helper", "Editor Helper.lnk")));
        Check("start menu uninstall shortcut created", File.Exists(Path.Combine(menu, "Editor Helper", "Удалить Editor Helper.lnk")));
        Check("existing shortcuts are detected (kept on update)", InstallEngine.DetectShortcuts(desktop, menu) == (true, true));
        Check("no shortcuts are detected in empty folders",
            InstallEngine.DetectShortcuts(Path.Combine(env.Dir, "none1"), Path.Combine(env.Dir, "none2")) == (false, false));

        var uninstall = new UninstallEngine(new UninstallEngineOptions
        {
            RegistryKeyPath = env.RegKey,
            CloseRunningApp = false,
            RemoveShortcuts = true,
            DesktopDirectory = desktop,
            StartMenuDirectory = menu,
            ScheduleSelfDelete = false
        }).Uninstall(new Progress<UninstallProgress>(_ => { }));
        Check("uninstall removes the desktop shortcut", !File.Exists(Path.Combine(desktop, "Editor Helper.lnk")));
        Check("uninstall removes the start menu folder", !Directory.Exists(Path.Combine(menu, "Editor Helper")));
        Check("uninstall through the archive install is clean", uninstall.Failed.Count == 0);

        // Неудачная первая установка не оставляет ярлыков
        var fresh = new Env();
        var freshDesktop = Path.Combine(fresh.Dir, "desktop");
        Directory.CreateDirectory(freshDesktop);
        try
        {
            new InstallEngine(new InstallEngineOptions
            {
                PayloadDirectory = fresh.Payload("v1", V1()),
                UninstallerSourceDirectory = fresh.UninstallerSource,
                RegistryKeyPath = fresh.RegKey,
                CloseRunningApp = false,
                Version = "1.0.0",
                DesktopDirectory = freshDesktop,
                StartMenuDirectory = Path.Combine(fresh.Dir, "menu"),
                Checkpoint = n => { if (n == "registered") throw new IOException("boom"); }
            }).Install(new InstallOptions { InstallFolder = fresh.Target, RegisterInSystem = true, CreateDesktopShortcut = true }, NoProgress);
        }
        catch (InstallFailedException) { }
        Check("a failed install removes the shortcut it created", !File.Exists(Path.Combine(freshDesktop, "Editor Helper.lnk")));
    }

    // ------------------------------------------------------------- запущенное приложение

    // Вместо настоящего приложения копия ping.exe под именем EditorHelper.exe: живёт, пока её не закроют
    private static Process StartFakeApp(string folder)
    {
        Directory.CreateDirectory(folder);
        var exe = Path.Combine(folder, "EditorHelper.exe");
        File.Copy(Path.Combine(Environment.SystemDirectory, "ping.exe"), exe, true);
        var process = Process.Start(new ProcessStartInfo(exe, "-t 127.0.0.1") { UseShellExecute = false, CreateNoWindow = true })!;
        Thread.Sleep(600);
        return process;
    }

    private static void TestCloseRunningApp()
    {
        Section("Running application is closed before files are replaced");

        var env = new Env();
        env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(), NoProgress);

        var running = StartFakeApp(env.Target);
        // Другая копия с тем же именем, но из другой папки: её трогать нельзя
        var bystander = StartFakeApp(Path.Combine(env.Dir, "somewhere-else"));
        try
        {
            Check("fake app is running before the update", !running.HasExited);

            var engine = new InstallEngine(new InstallEngineOptions
            {
                PayloadDirectory = env.Payload("v2", V2()),
                UninstallerSourceDirectory = env.UninstallerSource,
                RegistryKeyPath = env.RegKey,
                CloseRunningApp = true,
                Version = "1.1.0"
            });
            engine.Install(env.Options(), NoProgress);

            running.Refresh();
            Check("the app from the install folder was closed", running.HasExited);
            Check("the update went through over the formerly running file", Read(env.Target, "EditorHelper.exe") == "exe-v2");
            bystander.Refresh();
            Check("a process with the same name from another folder was left alone", !bystander.HasExited);
        }
        finally
        {
            foreach (var p in new[] { running, bystander }) { try { if (!p.HasExited) p.Kill(); } catch { } }
        }

        // То же при удалении
        var env2 = new Env();
        env2.Engine(env2.Payload("v1", V1()), "1.0.0").Install(env2.Options(register: true), NoProgress);
        var running2 = StartFakeApp(env2.Target);
        try
        {
            var result = new UninstallEngine(new UninstallEngineOptions
            {
                RegistryKeyPath = env2.RegKey,
                CloseRunningApp = true,
                RemoveShortcuts = false,
                ScheduleSelfDelete = false
            }).Uninstall(new Progress<UninstallProgress>(_ => { }));

            running2.Refresh();
            Check("uninstall closes the running app", running2.HasExited);
            Check("uninstall then removes its files without failures", result.Failed.Count == 0 && !File.Exists(Path.Combine(env2.Target, "lib", "shared.dll")));
        }
        finally { try { if (!running2.HasExited) running2.Kill(); } catch { } }
    }

    // ------------------------------------------------------------- остатки без журнала

    private static void TestRecoveryWithoutJournal()
    {
        Section("Recovery when the journal was never written");

        var env = new Env();
        Directory.CreateDirectory(Path.Combine(env.Target, ".eh-rollback", "lib"));
        File.WriteAllText(Path.Combine(env.Target, ".eh-rollback", "EditorHelper.exe"), "old-binary");
        File.WriteAllText(Path.Combine(env.Target, ".eh-rollback", "lib", "a.dll"), "old-lib");
        File.WriteAllText(Path.Combine(env.Target, "EditorHelper.exe"), "half-written");
        Directory.CreateDirectory(Path.Combine(env.Target, ".eh-staging"));
        File.WriteAllText(Path.Combine(env.Target, ".eh-staging", "x"), "x");

        env.Engine(env.Payload("v1", V1()), "1.0.0").RecoverIncompleteInstall(env.Target);

        Check("backed up files are put back", Read(env.Target, "EditorHelper.exe") == "old-binary" && Read(env.Target, "lib/a.dll") == "old-lib");
        Check("service folders are gone", NoLeftovers(env.Target));

        // Чисто: в папке без следов прерванной установки ничего не происходит
        var clean = new Env();
        Directory.CreateDirectory(clean.Target);
        File.WriteAllText(Path.Combine(clean.Target, "EditorHelper.exe"), "fine");
        clean.Engine(clean.Payload("v1", V1()), "1.0.0").RecoverIncompleteInstall(clean.Target);
        Check("a healthy folder is not touched", Read(clean.Target, "EditorHelper.exe") == "fine");
    }

    private static void TestSelfDelete()
    {
        Section("Uninstaller removes its own folder");

        var env = new Env();
        env.Engine(env.Payload("v1", V1()), "1.0.0").Install(env.Options(register: true), NoProgress);

        new UninstallEngine(new UninstallEngineOptions
        {
            RegistryKeyPath = env.RegKey,
            CloseRunningApp = false,
            RemoveShortcuts = false
            // ScheduleSelfDelete по умолчанию: отдельный cmd стирает uninstall и корень после выхода
        }).Uninstall(new Progress<UninstallProgress>(_ => { }));

        var deadline = DateTime.UtcNow.AddSeconds(20);
        while (Directory.Exists(env.Target) && DateTime.UtcNow < deadline) Thread.Sleep(300);
        Check("uninstall folder and the empty app folder disappear after the process ends", !Directory.Exists(env.Target));
    }

    private static void TestDefaults()
    {
        Section("Defaults and OS checks");

        var env = new Env();
        var engine = env.Engine(env.Payload("v1", V1()), "1.0.0");
        var existedBefore = Directory.Exists(engine.DefaultInstallFolder);
        var folder = engine.DefaultInstallFolder;
        Check("default install folder is named after the app", folder.EndsWith("Editor Helper", StringComparison.OrdinalIgnoreCase), folder);
        Check("reading the default folder creates nothing", Directory.Exists(folder) == existedBefore, folder);
        Check("product version is reported", engine.ProductVersion == "1.0.0");
        Check("default version comes from the assembly", new InstallEngine().ProductVersion.Length > 0 && new InstallEngine().ProductVersion != "0.0.0");
        Check("required space is a sane number", engine.RequiredMegabytes > 0);

        Check("64-bit Windows 11 passes", !SystemRequirements.OsProblems(true, new Version(10, 0, 26100)).Any());
        Check("Windows 10 1607 passes", !SystemRequirements.OsProblems(true, new Version(10, 0, 14393)).Any());
        Check("old Windows 10 build is refused", SystemRequirements.OsProblems(true, new Version(10, 0, 10240)).Any());
        Check("Windows 7 is refused", SystemRequirements.OsProblems(true, new Version(6, 1, 7601)).Any());
        Check("32-bit Windows is refused", SystemRequirements.OsProblems(false, new Version(10, 0, 19045)).Any(m => m.Contains("64-разряд")));

        var parts = SetupArguments.Parse(new[] { "--update", "--install-dir", "C:\\A B\\App" });
        Check("install dir with spaces survives parsing", parts.InstallDir == "C:\\A B\\App");
    }

    // ------------------------------------------------------------- помощники

    private static void CopyDirectory(string source, string target)
    {
        Directory.CreateDirectory(target);
        foreach (var dir in Directory.EnumerateDirectories(source, "*", SearchOption.AllDirectories))
            Directory.CreateDirectory(Path.Combine(target, Path.GetRelativePath(source, dir)));
        foreach (var file in Directory.EnumerateFiles(source, "*", SearchOption.AllDirectories))
            File.Copy(file, Path.Combine(target, Path.GetRelativePath(source, file)), true);
    }

    private static readonly object Gate = new();

    private static void Section(string name)
    {
        Console.WriteLine();
        Console.WriteLine($"-- {name}");
    }

    private static void Check(string name, bool condition, string? detail = null)
    {
        lock (Gate)
        {
            if (condition)
            {
                _passed++;
                Console.WriteLine($"   ok   {name}");
            }
            else
            {
                _failed++;
                var line = detail == null ? name : $"{name} ({detail})";
                Failures.Add(line);
                Console.WriteLine($"   FAIL {line}");
            }
        }
    }
}

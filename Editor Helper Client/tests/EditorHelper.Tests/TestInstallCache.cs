using System.IO;
using EditorHelper.Models;
using EditorHelper.Services.Install;

namespace EditorHelper.Tests;

/// <summary>
/// Скачанные установщики не копятся: старые папки установок и использованные установщики
/// обновлений удаляются сами, идущие установки и качающееся обновление не трогаются.
/// </summary>
internal static partial class TestPackageInstall
{
    public static async Task RunCacheAsync(Action<string, bool, string?> check, Action<string> section)
    {
        _check = check;
        section("Downloaded installers are cleaned up");

        var temp = Path.Combine(Path.GetTempPath(), "eh-cache-" + Guid.NewGuid().ToString("N")[..8]);
        var installs = Path.Combine(temp, "installs");
        var updates = Path.Combine(temp, "updates");
        var now = DateTime.UtcNow;
        try
        {
            string Folder(string name, int bytes, TimeSpan age)
            {
                var dir = Path.Combine(installs, name, "download");
                Directory.CreateDirectory(dir);
                var file = Path.Combine(dir, "setup.exe");
                File.WriteAllBytes(file, new byte[bytes]);
                File.SetLastWriteTimeUtc(file, now - age);
                Directory.SetLastWriteTimeUtc(dir, now - age);
                Directory.SetLastWriteTimeUtc(Path.Combine(installs, name), now - age);
                return Path.Combine(installs, name);
            }
            string Update(string name, int bytes, TimeSpan age)
            {
                Directory.CreateDirectory(updates);
                var file = Path.Combine(updates, name);
                File.WriteAllBytes(file, new byte[bytes]);
                File.SetLastWriteTimeUtc(file, now - age);
                return file;
            }

            // ---------- уборка по возрасту
            var stale = Folder("old-program", 1000, TimeSpan.FromDays(4));
            var fresh = Folder("fresh-program", 2000, TimeSpan.FromHours(5));
            var busy = Folder("running-program", 3000, TimeSpan.FromDays(10));
            var usedUpdate = Update("EditorHelper-Setup-0.5.4-beta.3.exe", 400, TimeSpan.FromDays(1));
            var justLaunched = Update("EditorHelper-Setup-0.5.5.exe", 500, TimeSpan.FromMinutes(5));

            Check("cache size counts install folders and update installers",
                InstallCache.Size(installs, updates) == 1000 + 2000 + 3000 + 400 + 500, InstallCache.Size(installs, updates).ToString());

            var freed = InstallCache.Sweep(installs, updates, now, new HashSet<string>(StringComparer.OrdinalIgnoreCase) { "running-program" });
            Check("an install left for more than 3 days is deleted", !Directory.Exists(stale));
            Check("a recent unfinished install is kept for «Запустить установщик»", Directory.Exists(fresh));
            Check("a running install is never deleted, however old", Directory.Exists(busy));
            Check("a used update installer is deleted", !File.Exists(usedUpdate));
            Check("an update installer launched minutes ago is kept (it may still be running)", File.Exists(justLaunched));
            Check("sweep reports freed bytes", freed == 1000 + 400, freed.ToString());

            // ---------- файл держит установщик: уборка не падает, удалит позже
            var locked = Folder("locked-program", 700, TimeSpan.FromDays(5));
            using (new FileStream(Path.Combine(locked, "download", "setup.exe"), FileMode.Open, FileAccess.Read, FileShare.None))
            {
                var ok = true;
                try { InstallCache.Sweep(installs, updates, now, new HashSet<string> { "running-program" }); } catch { ok = false; }
                Check("a file held by a running installer does not break the sweep", ok && File.Exists(Path.Combine(locked, "download", "setup.exe")));
            }
            InstallCache.Sweep(installs, updates, now, new HashSet<string> { "running-program" });
            Check("the held folder is deleted on the next sweep", !Directory.Exists(locked));

            // ---------- «Удалить сейчас»
            var downloading = Update("EditorHelper-Setup-0.6.0.exe.part", 50, TimeSpan.FromMinutes(1));
            InstallCache.Clear(installs, updates, now, new HashSet<string> { "running-program" });
            Check("«Удалить сейчас» deletes recent installs too", !Directory.Exists(fresh));
            Check("«Удалить сейчас» keeps a running install", Directory.Exists(busy));
            Check("«Удалить сейчас» deletes finished update installers", !File.Exists(justLaunched));
            Check("«Удалить сейчас» keeps an update that is downloading right now", File.Exists(downloading));
            Check("missing folders are fine", InstallCache.Size(Path.Combine(temp, "nope"), Path.Combine(temp, "nope2")) == 0 &&
                                              InstallCache.Sweep(Path.Combine(temp, "nope"), Path.Combine(temp, "nope2"), now) == 0);

            // ---------- программа уже стоит: менеджер убирает её установщик, но не во время установки
            var server = new FileServer { Delay = TimeSpan.FromMilliseconds(40) };
            server.Files["Big.exe"] = new byte[3_000_000];
            var marker = Path.Combine(temp, "Program", "big.exe");
            var manager = new InstallManager(new System.Net.Http.HttpClient(server), installs)
            {
                RunInstallerOverride = (_, _, _, _) => Task.FromResult<int?>(0),
                DetectionGraceOverride = TimeSpan.FromMilliseconds(100),
                UpdatesRoot = updates
            };
            var card = Card(server, "release-files", marker, null, "Big.exe");
            var work = Path.Combine(installs, InstallCache.FolderName(card.Id));
            var job = manager.StartPackage(card, TestAuth);
            for (var i = 0; i < 200 && !File.Exists(Path.Combine(work, "download", "Big.exe.part")); i++) await Task.Delay(20);
            Check("«Удалить установщик» does nothing while the install is running", manager.DeleteFiles(card) == 0);
            manager.ClearCache();
            Check("files of a running install survive «Удалить установщик» and «Удалить сейчас»", Directory.Exists(work) && job.IsRunning);
            manager.Cancel(card.Id);
            await job.Completion;
            Check("after cancel the partial download is kept for resuming", Directory.Exists(work));
            var partSize = manager.DownloadedSize(card);
            Check("the page sees how much the partial download takes", partSize > 0, partSize.ToString());
            var freedManual = manager.DeleteFiles(card);
            Check("«Удалить установщик» removes the files of the version and reports the freed size",
                !Directory.Exists(work) && freedManual == partSize && manager.DownloadedSize(card) == 0, $"{freedManual} of {partSize}");

            // ---------- установщик ещё держит файл, когда программа уже появилась: удаление повторяется
            server.Delay = TimeSpan.Zero;
            FileStream? held = null;
            var lockedManager = new InstallManager(new System.Net.Http.HttpClient(server), installs)
            {
                CleanupRetry = TimeSpan.FromMilliseconds(100),
                DetectionGraceOverride = TimeSpan.FromMilliseconds(100),
                RunInstallerOverride = (path, _, _, _) =>
                {
                    // Как Adobe: программа уже стоит, а процесс установщика ещё открыт
                    held = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
                    Directory.CreateDirectory(Path.GetDirectoryName(marker)!);
                    File.WriteAllText(marker, "installed");
                    return Task.FromResult<int?>(0);
                }
            };
            var lockedCard = Card(server, "held-installer", marker, null, "Big.exe");
            var lockedWork = Path.Combine(installs, InstallCache.FolderName(lockedCard.Id));
            var lockedJob = lockedManager.StartPackage(lockedCard, TestAuth);
            await lockedJob.Completion;
            Check("installed while the installer still holds its file: the files could not be deleted yet",
                lockedJob.Outcome?.Installed == true && Directory.Exists(lockedWork), lockedJob.Outcome?.Message);
            held?.Dispose();
            for (var i = 0; i < 50 && Directory.Exists(lockedWork); i++) await Task.Delay(50);
            Check("…and they are deleted as soon as the installer lets go", !Directory.Exists(lockedWork));
            File.Delete(marker);
        }
        finally
        {
            try { Directory.Delete(temp, true); } catch { }
        }
    }
}

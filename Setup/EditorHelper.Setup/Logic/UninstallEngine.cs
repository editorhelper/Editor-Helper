using System.IO;
using Microsoft.Win32;

namespace EditorHelper.Setup.Logic;

/// <summary>Шаг удаления.</summary>
public sealed class UninstallProgress
{
    public int Percent { get; init; } = -1;
    public string? StageText { get; init; }
}

public sealed class UninstallResult
{
    public int Removed { get; set; }

    /// <summary>Файлы, которые удалить не удалось (заняты). Остаются до перезагрузки.</summary>
    public List<string> Failed { get; } = new();
}

public sealed class UninstallEngineOptions
{
    public string RegistryKeyPath { get; init; } = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\EditorHelper";
    public bool CloseRunningApp { get; init; } = true;

    /// <summary>Убирать ярлыки.</summary>
    public bool RemoveShortcuts { get; init; } = true;

    /// <summary>Где искать ярлык на рабочем столе. null = рабочий стол пользователя.</summary>
    public string? DesktopDirectory { get; init; }

    /// <summary>Где искать папку ярлыков в меню «Пуск». null = Программы пользователя.</summary>
    public string? StartMenuDirectory { get; init; }

    /// <summary>Отложенно удалять папку uninstall вместе с самим деинсталлятором.</summary>
    public bool ScheduleSelfDelete { get; init; } = true;
}

/// <summary>
/// Удаление: только файлы, которые поставил установщик (по манифесту), ярлыки
/// и запись в реестре. Свои файлы пользователя в папке приложения и его данные
/// в %LOCALAPPDATA%\EditorHelper не трогаются.
/// </summary>
public sealed class UninstallEngine
{
    private readonly UninstallEngineOptions _o;

    public UninstallEngine(UninstallEngineOptions? options = null) => _o = options ?? new UninstallEngineOptions();

    /// <summary>Папка установленного приложения или null, если не найдена.</summary>
    public string? FindInstall()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(_o.RegistryKeyPath);
            if (key?.GetValue("InstallLocation") is string folder &&
                Directory.Exists(folder) &&
                File.Exists(Path.Combine(folder, "EditorHelper.exe")))
                return folder;
            return null;
        }
        catch
        {
            return null;
        }
    }

    public UninstallResult Uninstall(IProgress<UninstallProgress> progress) => Uninstall(FindInstall(), progress);

    public UninstallResult Uninstall(string? folder, IProgress<UninstallProgress> progress)
    {
        var result = new UninstallResult();

        Report(progress, -1, "Завершение приложения…");
        if (folder != null && _o.CloseRunningApp) CloseApp(folder);

        if (folder != null)
        {
            Report(progress, -1, "Удаление файлов…");
            DeleteAppFiles(folder, progress, result);
        }

        if (_o.RemoveShortcuts)
        {
            Report(progress, -1, "Удаление ярлыков…");
            DeleteShortcuts(InstallEngine.DesktopDir(_o.DesktopDirectory), InstallEngine.StartMenuDir(_o.StartMenuDirectory));
        }

        // Запись в реестре убираем в конце и только если файлы действительно ушли:
        // иначе программа пропала бы из списка, оставив на диске то, что не удаётся стереть
        Report(progress, 100, "Удаление записи из списка программ…");
        if (result.Failed.Count == 0)
        {
            try { Registry.CurrentUser.DeleteSubKey(_o.RegistryKeyPath, throwOnMissingSubKey: false); }
            catch { /* записи уже нет */ }
        }

        if (folder != null)
        {
            // Папка uninstall содержит запущенный сейчас exe, сам себя он не удалит
            var uninstallFolder = Path.Combine(folder, "uninstall");
            if (_o.ScheduleSelfDelete && Directory.Exists(uninstallFolder))
                ScheduleSelfDelete(uninstallFolder, folder);
            else
                TryDeleteEmptyTree(folder);
        }

        return result;
    }

    // Отложенное самоудаление: cmd ждёт выхода деинсталлятора, затем стирает uninstall и пустой корень
    private static void ScheduleSelfDelete(string uninstallFolder, string rootFolder)
    {
        var script = Path.Combine(Path.GetTempPath(), "eh-uninstall-" + Guid.NewGuid().ToString("N") + ".cmd");
        File.WriteAllText(script,
            "@echo off\r\n" +
            "timeout /t 3 /nobreak >nul\r\n" +
            $"rd /s /q \"{uninstallFolder}\"\r\n" +
            $"dir /b \"{rootFolder}\" 2>nul | findstr /r \".*\" >nul || rd /q \"{rootFolder}\"\r\n" +
            "del \"%~f0\"\r\n");
        System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo
        {
            FileName = "cmd.exe",
            Arguments = $"/c \"{script}\"",
            WindowStyle = System.Diagnostics.ProcessWindowStyle.Hidden,
            CreateNoWindow = true,
            UseShellExecute = false
        });
    }

    private static void DeleteAppFiles(string folder, IProgress<UninstallProgress> progress, UninstallResult result)
    {
        var manifest = InstallManifest.Load(folder);
        var files = manifest != null
            ? manifest.Files.Select(f => PathSafe.Combine(folder, f.Path)).ToList()
            : LegacyFileList(folder);

        // uninstall\* удалит скрипт самоудаления: эти файлы заняты работающим деинсталлятором
        var uninstallPrefix = Path.Combine(folder, "uninstall") + Path.DirectorySeparatorChar;

        var done = 0;
        foreach (var file in files)
        {
            done++;
            if (file.StartsWith(uninstallPrefix, StringComparison.OrdinalIgnoreCase)) continue;

            try
            {
                if (File.Exists(file))
                {
                    File.Delete(file);
                    result.Removed++;
                }
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                result.Failed.Add(file);
            }

            Report(progress, done * 100 / Math.Max(1, files.Count), "Удаление файлов…");
        }

        // Служебные остатки прерванной установки
        foreach (var leftover in new[] { ".eh-staging", ".eh-rollback" })
            InstallEngine.TryDeleteDirectory(Path.Combine(folder, leftover));
        try { File.Delete(Path.Combine(folder, ".eh-journal.json")); } catch { }

        TryDeleteEmptyTree(folder, keep: Path.Combine(folder, "uninstall"));
    }

    // Установки без манифеста (до его появления): известные расширения сборки, чужие файлы не трогаем
    private static List<string> LegacyFileList(string folder) =>
        Directory.EnumerateFiles(folder, "*", SearchOption.AllDirectories)
            .Where(f => Path.GetExtension(f).ToLowerInvariant() is ".exe" or ".dll" or ".json" or ".deps" or ".config" or ".txt")
            .ToList();

    private static void DeleteShortcuts(string desktop, string startMenu)
    {
        TryDelete(Path.Combine(desktop, "Editor Helper.lnk"));

        var menuFolder = Path.Combine(startMenu, "Editor Helper");
        TryDelete(Path.Combine(menuFolder, "Editor Helper.lnk"));
        TryDelete(Path.Combine(menuFolder, "Удалить Editor Helper.lnk"));
        try
        {
            if (Directory.Exists(menuFolder) && !Directory.EnumerateFileSystemEntries(menuFolder).Any())
                Directory.Delete(menuFolder);
        }
        catch { }
    }

    private static void CloseApp(string folder)
    {
        var exe = Path.Combine(folder, "EditorHelper.exe");
        foreach (var process in System.Diagnostics.Process.GetProcessesByName("EditorHelper"))
        {
            try
            {
                if (!string.Equals(process.MainModule?.FileName, exe, StringComparison.OrdinalIgnoreCase))
                    continue;
                process.CloseMainWindow();
                if (!process.WaitForExit(4000))
                {
                    process.Kill();
                    process.WaitForExit(3000);
                }
            }
            catch { }
        }
    }

    // Пустые подпапки снизу вверх и сам корень. Папки с чужими файлами остаются
    private static void TryDeleteEmptyTree(string root, string? keep = null)
    {
        try
        {
            foreach (var dir in Directory.EnumerateDirectories(root, "*", SearchOption.AllDirectories)
                         .OrderByDescending(d => d.Length))
            {
                if (keep != null && (string.Equals(dir, keep, StringComparison.OrdinalIgnoreCase) ||
                                     dir.StartsWith(keep + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase)))
                    continue;
                if (!Directory.EnumerateFileSystemEntries(dir).Any()) Directory.Delete(dir);
            }

            if (keep == null && !Directory.EnumerateFileSystemEntries(root).Any()) Directory.Delete(root);
        }
        catch { }
    }

    private static void TryDelete(string path)
    {
        try { if (File.Exists(path)) File.Delete(path); } catch { }
    }

    private static void Report(IProgress<UninstallProgress> progress, int percent, string? stage) =>
        progress.Report(new UninstallProgress { Percent = percent, StageText = stage });
}

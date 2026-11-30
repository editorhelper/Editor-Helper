using System.Diagnostics;
using System.IO;
using EditorHelper.Models;
using Microsoft.Win32;

namespace EditorHelper.Services.Install;

public enum InstallState { Unknown, Installed, NotInstalled }

public sealed record DetectionResult(InstallState State, string? Evidence, string? Version);

/// <summary>
/// Установлена ли программа на самом деле. Проверяются признаки из карточки: главный EXE,
/// запись в «Установленных приложениях» (Uninstall, 64- и 32-битный реестр, машина и
/// пользователь), ключ или значение реестра. Минимальная версия сверяется с DisplayVersion
/// или версией EXE. Завершение установщика само по себе ничего не доказывает.
/// </summary>
internal static class InstallDetector
{
    // Тесты подменяют реестр и файловую систему, чтобы не трогать настоящие
    internal static Func<IEnumerable<(string Name, string? Version)>> UninstallEntries = CachedUninstallEntries;

    // Каталог проверяет все карточки сразу: список установленных программ читается из реестра
    // один раз за несколько секунд, а не на каждую карточку
    private static (DateTime At, List<(string, string?)> Items)? _uninstallCache;
    private static readonly object CacheLock = new();

    private static IEnumerable<(string, string?)> CachedUninstallEntries()
    {
        lock (CacheLock)
        {
            if (_uninstallCache is { } c && DateTime.UtcNow - c.At < TimeSpan.FromSeconds(10)) return c.Items;
            var items = ReadUninstallEntries().ToList();
            _uninstallCache = (DateTime.UtcNow, items);
            return items;
        }
    }

    /// <summary>Сбросить кэш: после установки или удаления программы состояние читается заново.</summary>
    public static void Invalidate() { lock (CacheLock) { _uninstallCache = null; _foldersCache = null; } }

    /// <summary>
    /// Папки программ: Program Files (64 и 32) и папки производителей в них
    /// («Program Files\Adobe\Adobe After Effects 2021»). HasExe — внутри (до двух уровней) есть EXE.
    /// </summary>
    internal static Func<IEnumerable<(string Name, string Path, bool HasExe)>> ProgramFolders = CachedProgramFolders;

    private static (DateTime At, List<(string, string, bool)> Items)? _foldersCache;

    private static IEnumerable<(string, string, bool)> CachedProgramFolders()
    {
        lock (CacheLock)
        {
            if (_foldersCache is { } c && DateTime.UtcNow - c.At < TimeSpan.FromSeconds(10)) return c.Items;
            var items = new List<(string, string, bool)>();
            var roots = new[] { Environment.SpecialFolder.ProgramFiles, Environment.SpecialFolder.ProgramFilesX86 }
                .Select(Environment.GetFolderPath).Where(p => !string.IsNullOrEmpty(p)).Distinct(StringComparer.OrdinalIgnoreCase);
            foreach (var root in roots)
            foreach (var dir in SafeDirs(root))
            {
                items.Add((Path.GetFileName(dir), dir, false));
                foreach (var sub in SafeDirs(dir)) items.Add((Path.GetFileName(sub), sub, false));
            }
            _foldersCache = (DateTime.UtcNow, items);
            return items;
        }
    }

    private static IEnumerable<string> SafeDirs(string path)
    {
        try { return Directory.GetDirectories(path); }
        catch { return Array.Empty<string>(); }
    }

    /// <summary>В папке есть программа, а не остатки: EXE в ней или на два уровня ниже.</summary>
    internal static Func<string, bool> FolderHasExe = path =>
    {
        try
        {
            if (Directory.EnumerateFiles(path, "*.exe").Any()) return true;
            foreach (var sub in Directory.EnumerateDirectories(path))
            {
                if (Directory.EnumerateFiles(sub, "*.exe").Any()) return true;
                foreach (var deeper in Directory.EnumerateDirectories(sub))
                    if (Directory.EnumerateFiles(deeper, "*.exe").Any()) return true;
            }
        }
        catch { }
        return false;
    };

    /// <summary>Папка программы с таким названием целиком (не кусок другого слова). Null — нет.</summary>
    internal static string? FindProgramFolder(string name)
    {
        foreach (var folder in ProgramFolders())
            if (CardVersions.ContainsWhole(folder.Name, name) && (folder.HasExe || FolderHasExe(folder.Path)))
                return folder.Path;
        return null;
    }
    internal static Func<string, string?, bool> RegistryProbe = ProbeRegistry;

    public static DetectionResult Detect(InstallDetection? rules, bool fresh = false)
    {
        if (fresh) Invalidate();
        if (rules == null || !rules.HasRules) return new DetectionResult(InstallState.Unknown, null, null);
        var minVersion = ParseVersion(rules.MinVersion);

        if (!string.IsNullOrWhiteSpace(rules.ExePath))
        {
            foreach (var path in ExpandCandidates(rules.ExePath))
            {
                if (!File.Exists(path)) continue;
                var version = FileVersion(path);
                if (minVersion == null || (ParseVersion(version) is { } v && v >= minVersion))
                    return new DetectionResult(InstallState.Installed, path, version);
            }
        }

        if (!string.IsNullOrWhiteSpace(rules.UninstallName))
        {
            var name = rules.UninstallName.Trim();
            foreach (var entry in UninstallEntries())
            {
                if (rules.WholeName ? !CardVersions.ContainsWhole(entry.Name, name) : !entry.Name.Contains(name, StringComparison.OrdinalIgnoreCase)) continue;
                if (minVersion == null || (ParseVersion(entry.Version) is { } v && v >= minVersion))
                    return new DetectionResult(InstallState.Installed, "Установленные приложения: " + entry.Name, entry.Version);
            }
        }

        // Ключ реестра версию не несёт: при заданной минимальной версии он один не доказывает установку
        if (!string.IsNullOrWhiteSpace(rules.RegistryKey) && minVersion == null &&
            RegistryProbe(rules.RegistryKey.Trim(), string.IsNullOrWhiteSpace(rules.RegistryValue) ? null : rules.RegistryValue.Trim()))
            return new DetectionResult(InstallState.Installed, "Реестр: " + rules.RegistryKey, null);

        return new DetectionResult(InstallState.NotInstalled, null, null);
    }

    /// <summary>%ProgramFiles% проверяется и в 64-, и в 32-битной папке: установщик мог выбрать любую.</summary>
    internal static IEnumerable<string> ExpandCandidates(string path)
    {
        var expanded = Environment.ExpandEnvironmentVariables(path.Trim().Trim('"'));
        yield return expanded;
        var pf = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles);
        var pf86 = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86);
        if (!string.IsNullOrEmpty(pf86) && !string.Equals(pf, pf86, StringComparison.OrdinalIgnoreCase))
        {
            if (expanded.StartsWith(pf + "\\", StringComparison.OrdinalIgnoreCase)) yield return pf86 + expanded[pf.Length..];
            else if (expanded.StartsWith(pf86 + "\\", StringComparison.OrdinalIgnoreCase)) yield return pf + expanded[pf86.Length..];
        }
    }

    private static string? FileVersion(string path)
    {
        try
        {
            var info = FileVersionInfo.GetVersionInfo(path);
            return string.IsNullOrWhiteSpace(info.ProductVersion) ? info.FileVersion : info.ProductVersion;
        }
        catch { return null; }
    }

    internal static Version? ParseVersion(string? text)
    {
        if (string.IsNullOrWhiteSpace(text)) return null;
        var digits = new string(text.Trim().TakeWhile(c => char.IsDigit(c) || c == '.').ToArray()).Trim('.');
        if (!digits.Contains('.')) digits += ".0";
        return Version.TryParse(digits, out var v) ? v : null;
    }

    private static IEnumerable<(string, string?)> ReadUninstallEntries()
    {
        const string path = @"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
        foreach (var hive in new[] { RegistryHive.LocalMachine, RegistryHive.CurrentUser })
        foreach (var view in new[] { RegistryView.Registry64, RegistryView.Registry32 })
        {
            List<(string, string?)> found = new();
            try
            {
                using var root = RegistryKey.OpenBaseKey(hive, view);
                using var uninstall = root.OpenSubKey(path);
                if (uninstall == null) continue;
                foreach (var sub in uninstall.GetSubKeyNames())
                {
                    using var key = uninstall.OpenSubKey(sub);
                    if (key?.GetValue("DisplayName") is string name && !string.IsNullOrWhiteSpace(name))
                        found.Add((name, key.GetValue("DisplayVersion") as string));
                }
            }
            catch { /* нет доступа к ветке — смотрим остальные */ }
            foreach (var item in found) yield return item;
        }
    }

    private static bool ProbeRegistry(string fullKey, string? value)
    {
        var slash = fullKey.IndexOf('\\');
        if (slash <= 0) return false;
        var hive = fullKey[..slash].ToUpperInvariant() switch
        {
            "HKLM" or "HKEY_LOCAL_MACHINE" => RegistryHive.LocalMachine,
            "HKCU" or "HKEY_CURRENT_USER" => RegistryHive.CurrentUser,
            _ => (RegistryHive?)null
        };
        if (hive == null) return false;
        foreach (var view in new[] { RegistryView.Registry64, RegistryView.Registry32 })
        {
            try
            {
                using var root = RegistryKey.OpenBaseKey(hive.Value, view);
                using var key = root.OpenSubKey(fullKey[(slash + 1)..]);
                if (key != null && (value == null || key.GetValue(value) != null)) return true;
            }
            catch { }
        }
        return false;
    }
}

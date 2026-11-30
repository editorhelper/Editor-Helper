using System.IO;
using EditorHelper.Shared;

namespace EditorHelper.Services.Install;

/// <summary>NeedsChoice — кандидатов несколько и они равноценны: выбирает пользователь.</summary>
public sealed record InstallerSearch(string? Installer, IReadOnlyList<string> Candidates, string? Problem, bool NeedsChoice = false);

/// <summary>
/// Поиск установщика в распакованных файлах. Путь из настроек карточки главнее всего:
/// запускается ровно он (или единственный файл, чей путь им заканчивается, если архив
/// завернул всё в папку верхнего уровня). Без пути ищутся setup/install-файлы; если
/// подходящих несколько, установщик не угадывается, а выбор отдаётся пользователю.
/// </summary>
internal static class InstallerLocator
{
    private static readonly string[] StrongNames = { "setup", "install", "installer" };
    private static readonly string[] MenuNames = { "autorun", "autoplay" };

    /// <summary>Имя без расширения и разделителей: «Set-up.exe» и «SETUP.exe» — это «setup».</summary>
    internal static string Normalize(string path) =>
        new string(Path.GetFileNameWithoutExtension(path).Where(char.IsLetterOrDigit).ToArray()).ToLowerInvariant();

    /// <summary>0 — явный установщик, 1 — в имени есть setup/install, 2 — меню автозапуска, 3 — прочее.</summary>
    private static int Rank(string path)
    {
        if (path.EndsWith(".msi", StringComparison.OrdinalIgnoreCase)) return 0;
        var name = Normalize(path);
        if (StrongNames.Contains(name)) return 0;
        if (name.Contains("setup") || name.Contains("install")) return 1;
        return MenuNames.Contains(name) ? 2 : 3;
    }

    public static InstallerSearch Find(string root, string? configuredPath)
    {
        var rootFull = Path.GetFullPath(root);
        var rootWithSlash = rootFull.EndsWith(Path.DirectorySeparatorChar) ? rootFull : rootFull + Path.DirectorySeparatorChar;
        if (!Directory.Exists(rootFull)) return new InstallerSearch(null, Array.Empty<string>(), "Распакованные файлы не найдены.");

        var all = Directory.EnumerateFiles(rootFull, "*", SearchOption.AllDirectories)
            .Where(f => f.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) || f.EndsWith(".msi", StringComparison.OrdinalIgnoreCase))
            .ToList();

        if (!string.IsNullOrWhiteSpace(configuredPath))
        {
            var relative = PackagePlanner.NormalizeRelativePath(configuredPath);
            if (relative == null) return new InstallerSearch(null, Array.Empty<string>(), $"Путь установщика «{configuredPath}» недопустим.");

            var exact = Path.GetFullPath(Path.Combine(rootFull, relative));
            if (exact.StartsWith(rootWithSlash, StringComparison.OrdinalIgnoreCase) && File.Exists(exact))
                return new InstallerSearch(exact, new[] { exact }, null);

            // Архив мог положить всё в папку верхнего уровня: Program\Setup\setup.exe
            var suffix = Path.DirectorySeparatorChar + relative;
            var matches = all.Where(f => f.EndsWith(suffix, StringComparison.OrdinalIgnoreCase)).ToList();
            return matches.Count switch
            {
                1 => new InstallerSearch(matches[0], matches, null),
                0 => new InstallerSearch(null, all, $"В архиве нет установщика «{relative}». Проверьте путь в настройках карточки."),
                _ => new InstallerSearch(null, matches, $"Путь «{relative}» встречается в архиве несколько раз: выберите нужный установщик.", true)
            };
        }

        if (all.Count == 0) return new InstallerSearch(null, all, "В архиве нет установщика (.exe или .msi).");
        if (all.Count == 1) return new InstallerSearch(all[0], all, null);

        // Сильные кандидаты: setup/install в любом написании (Set-up.exe, SETUP.EXE, Install.exe) и .msi
        // на минимальной глубине. Меню-запускалки autorun/autoplay — только запасной вариант:
        // в сборках они лишь открывают окно с кнопкой, которая запускает тот же setup.
        int Depth(string f) => Path.GetRelativePath(rootFull, f).Count(c => c == Path.DirectorySeparatorChar);
        var ranked = all.OrderBy(Rank).ThenBy(Depth).ThenBy(f => f, StringComparer.OrdinalIgnoreCase).ToList();

        var strong = ranked.Where(f => Rank(f) == 0).ToList();
        if (strong.Count > 0)
        {
            var min = strong.Min(Depth);
            var top = strong.Where(f => Depth(f) == min).ToList();
            if (top.Count == 1) return new InstallerSearch(top[0], ranked, null);
            return new InstallerSearch(null, top, "В архиве несколько установщиков: выберите, какой запустить.", true);
        }

        var loose = ranked.Where(f => Rank(f) == 1).ToList();
        if (loose.Count == 1) return new InstallerSearch(loose[0], ranked, null);
        var menus = ranked.Where(f => Rank(f) == 2).ToList();
        if (loose.Count == 0 && menus.Count == 1) return new InstallerSearch(menus[0], ranked, null);
        return new InstallerSearch(null, loose.Count > 1 ? loose : ranked, "Не удалось однозначно определить установщик: выберите, какой запустить.", true);
    }
}

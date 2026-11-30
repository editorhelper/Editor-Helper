using System.IO;
using System.Text.RegularExpressions;

namespace EditorHelper.Shared;

/// <summary>Что делать с файлами поста.</summary>
internal enum PackageScenario
{
    /// <summary>Нет файлов или ни одного подходящего.</summary>
    Unsupported,
    /// <summary>Один установщик .exe/.msi: скачать и запустить.</summary>
    SingleInstaller,
    /// <summary>Один обычный архив .rar/.zip/.7z: распаковать, найти установщик.</summary>
    SingleArchive,
    /// <summary>Многотомный RAR: распаковка через первый том, остальные подхватываются.</summary>
    MultiVolume,
    /// <summary>Несколько независимых архивов (и/или многотомных наборов): каждый в свою папку.</summary>
    IndependentArchives
}

/// <summary>Один многотомный набор или одиночный архив.</summary>
internal sealed record ArchiveSet(string BaseName, IReadOnlyList<string> Volumes, string FirstVolume, bool IsMultiVolume, IReadOnlyList<string> Missing);

internal sealed record PackagePlan(
    PackageScenario Scenario,
    IReadOnlyList<ArchiveSet> Archives,
    string? Installer,
    IReadOnlyList<string> Ignored,
    string? Problem)
{
    public bool IsComplete => Problem == null && Scenario != PackageScenario.Unsupported;
}

/// <summary>
/// Разбор файлов поста. Несколько .rar в посте — не всегда один архив: это может быть
/// многотомный набор (Program.part1.rar … partN.rar или старая схема Program.rar + .r00, .r01…),
/// несколько независимых архивов или их смесь. Части группируются по базовому имени, а
/// набор проверяется на пропуски до скачивания и до распаковки: распаковывать набор
/// без части бессмысленно, а угадывать, какой том первый, нельзя.
/// Количество частей не ограничено.
/// </summary>
internal static class PackagePlanner
{
    // Program.part1.rar, Program.part01.rar, Program.part001.rar
    private static readonly Regex PartRar = new(@"^(?<base>.+)\.part(?<n>\d{1,4})\.rar$", RegexOptions.IgnoreCase);
    // Старая схема: Program.r00, Program.r01 … (первый том — Program.rar)
    private static readonly Regex OldVolume = new(@"^(?<base>.+)\.r(?<n>\d{2,3})$", RegexOptions.IgnoreCase);
    // 7-Zip/ZIP по частям: Program.7z.001, Program.zip.001
    private static readonly Regex Split = new(@"^(?<base>.+\.(?:7z|zip))\.(?<n>\d{3})$", RegexOptions.IgnoreCase);

    private static readonly string[] InstallerExtensions = { ".exe", ".msi" };
    private static readonly string[] ArchiveExtensions = { ".rar", ".zip", ".7z" };

    /// <param name="installerName">Имя установщика из карточки: в режиме exe выбирает нужный файл, если в посте их несколько.</param>
    public static PackagePlan Plan(IEnumerable<string> fileNames, string mode = "auto", string? installerName = null)
    {
        var names = fileNames.Where(n => !string.IsNullOrWhiteSpace(n)).Distinct(StringComparer.OrdinalIgnoreCase).ToList();
        var sets = new Dictionary<string, (string Kind, SortedDictionary<int, string> Parts, string? Plain)>(StringComparer.OrdinalIgnoreCase);
        var installers = new List<string>();
        var ignored = new List<string>();

        foreach (var name in names)
        {
            Match m;
            if ((m = PartRar.Match(name)).Success) Add(m.Groups["base"].Value, "part", int.Parse(m.Groups["n"].Value), name);
            else if ((m = OldVolume.Match(name)).Success) Add(m.Groups["base"].Value, "old", int.Parse(m.Groups["n"].Value), name);
            else if ((m = Split.Match(name)).Success) Add(m.Groups["base"].Value, "split", int.Parse(m.Groups["n"].Value), name);
            else if (HasExtension(name, ArchiveExtensions))
            {
                var key = Path.GetFileNameWithoutExtension(name);
                if (name.EndsWith(".rar", StringComparison.OrdinalIgnoreCase))
                {
                    // Program.rar может оказаться первым томом старой схемы — решится, когда соберём .r00
                    var current = sets.TryGetValue(key, out var e) ? e : ("old", new SortedDictionary<int, string>(), (string?)null);
                    sets[key] = (current.Item1, current.Item2, name);
                }
                else sets["plain:" + name] = ("plain", new SortedDictionary<int, string>(), name);
            }
            else if (HasExtension(name, InstallerExtensions)) installers.Add(name);
            else ignored.Add(name);
        }

        void Add(string baseName, string kind, int number, string name)
        {
            var current = sets.TryGetValue(baseName, out var e) ? e : (kind, new SortedDictionary<int, string>(), (string?)null);
            current.Item2[number] = name;
            sets[baseName] = (kind, current.Item2, current.Item3);
        }

        var archives = new List<ArchiveSet>();
        foreach (var (key, set) in sets.OrderBy(s => s.Key, StringComparer.OrdinalIgnoreCase))
        {
            var baseName = key.StartsWith("plain:") ? Path.GetFileNameWithoutExtension(set.Plain!) : key;
            switch (set.Kind)
            {
                case "plain":
                    archives.Add(new ArchiveSet(baseName, new[] { set.Plain! }, set.Plain!, false, Array.Empty<string>()));
                    break;

                case "part":
                {
                    // Нумерация с 1; ширину номера берём из имеющихся частей (part1/part01/part001)
                    var width = set.Parts.Values.Select(v => PartRar.Match(v).Groups["n"].Value.Length).Max();
                    var last = set.Parts.Keys.Max();
                    var missing = Enumerable.Range(1, last).Where(n => !set.Parts.ContainsKey(n))
                        .Select(n => $"{baseName}.part{n.ToString().PadLeft(width, '0')}.rar").ToList();
                    // Одноимённый Program.rar рядом с part-томами — отдельный архив, не часть набора
                    var first = set.Parts.TryGetValue(1, out var one) ? one : $"{baseName}.part{1.ToString().PadLeft(width, '0')}.rar";
                    archives.Add(new ArchiveSet(baseName, set.Parts.Values.ToList(), first, set.Parts.Count > 1 || last > 1, missing));
                    if (set.Plain != null) archives.Add(new ArchiveSet(baseName, new[] { set.Plain }, set.Plain, false, Array.Empty<string>()));
                    break;
                }

                case "old":
                {
                    if (set.Parts.Count == 0)
                    {
                        // Просто Program.rar без .r00 — обычный архив
                        archives.Add(new ArchiveSet(baseName, new[] { set.Plain! }, set.Plain!, false, Array.Empty<string>()));
                        break;
                    }
                    var width = set.Parts.Values.Select(v => OldVolume.Match(v).Groups["n"].Value.Length).Max();
                    var last = set.Parts.Keys.Max();
                    var missing = Enumerable.Range(0, last + 1).Where(n => !set.Parts.ContainsKey(n))
                        .Select(n => $"{baseName}.r{n.ToString().PadLeft(width, '0')}").ToList();
                    var first = set.Plain ?? $"{baseName}.rar";
                    if (set.Plain == null) missing.Insert(0, first);
                    var volumes = new List<string>();
                    if (set.Plain != null) volumes.Add(set.Plain);
                    volumes.AddRange(set.Parts.Values);
                    archives.Add(new ArchiveSet(baseName, volumes, first, true, missing));
                    break;
                }

                case "split":
                {
                    var last = set.Parts.Keys.Max();
                    var missing = Enumerable.Range(1, last).Where(n => !set.Parts.ContainsKey(n))
                        .Select(n => $"{baseName}.{n:000}").ToList();
                    var first = set.Parts.TryGetValue(1, out var one) ? one : $"{baseName}.001";
                    archives.Add(new ArchiveSet(baseName, set.Parts.Values.ToList(), first, true, missing));
                    break;
                }
            }
        }

        var missingAll = archives.SelectMany(a => a.Missing).ToList();
        string? problem = missingAll.Count > 0
            ? "Не хватает частей архива: " + string.Join(", ", missingAll.Take(5)) + (missingAll.Count > 5 ? $" и ещё {missingAll.Count - 5}" : "")
            : null;

        mode = (mode ?? "auto").Trim().ToLowerInvariant();
        PackageScenario scenario;
        string? installer = null;

        if (mode == "exe")
        {
            // Имя из карточки сравнивается без папок и регистра: «Setup.exe» найдёт «setup.EXE»
            var wanted = string.IsNullOrWhiteSpace(installerName) ? null
                : installers.Where(i => string.Equals(i, installerName.Replace('\\', '/').Split('/').Last().Trim(), StringComparison.OrdinalIgnoreCase)).ToList();
            if (installers.Count == 1) { scenario = PackageScenario.SingleInstaller; installer = installers[0]; }
            else if (wanted is { Count: 1 }) { scenario = PackageScenario.SingleInstaller; installer = wanted[0]; }
            else
            {
                scenario = PackageScenario.Unsupported;
                problem ??= installers.Count == 0 ? "В посте нет установщика .exe/.msi." : "В посте несколько установщиков: укажите имя нужного в поле «Имя установщика» или оставьте в посте один.";
            }
        }
        else if (archives.Count == 0 && installers.Count == 1 && mode != "rar")
        {
            scenario = PackageScenario.SingleInstaller;
            installer = installers[0];
        }
        else if (archives.Count == 1)
        {
            scenario = archives[0].IsMultiVolume ? PackageScenario.MultiVolume : PackageScenario.SingleArchive;
        }
        else if (archives.Count > 1)
        {
            scenario = PackageScenario.IndependentArchives;
        }
        else
        {
            scenario = PackageScenario.Unsupported;
            problem ??= installers.Count > 1
                ? "В посте несколько установщиков без архива: непонятно, какой запускать."
                : "В посте нет установщика или архива.";
        }

        return new PackagePlan(scenario, archives, installer, ignored, problem);
    }

    private static bool HasExtension(string name, string[] extensions) =>
        extensions.Any(e => name.EndsWith(e, StringComparison.OrdinalIgnoreCase));

    /// <summary>
    /// Безопасный относительный путь установщика внутри распакованной папки: без «..», без
    /// абсолютных путей и дисков. Null — путь недопустим.
    /// </summary>
    public static string? NormalizeRelativePath(string? path)
    {
        if (string.IsNullOrWhiteSpace(path)) return null;
        var parts = path.Trim().Replace('\\', '/').Split('/', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length == 0 || path.Contains(':') || path.TrimStart().StartsWith("/") || path.TrimStart().StartsWith("\\")) return null;
        if (parts.Any(p => p is "." or ".." || p.Trim().Length == 0)) return null;
        return string.Join(Path.DirectorySeparatorChar, parts);
    }
}

using System.Text.RegularExpressions;
using EditorHelper.Models;

namespace EditorHelper.Services;

/// <summary>
/// Версии одной программы — это отдельные карточки (свой пост, установщик, проверка
/// установки, статус). Здесь — общее: как из названия «Adobe After Effects 2024»
/// получить «… 2020», как перенести признаки установки на другую версию и как найти
/// в каталоге другие версии той же программы.
/// </summary>
public static class CardVersions
{
    private static readonly Regex Year = new(@"(?<![\d.])(19|20)\d{2}(?![\d.])", RegexOptions.Compiled);
    private static readonly Regex Number = new(@"(?<![\w.])v?\d+(\.\d+)+(?![\w.])", RegexOptions.Compiled | RegexOptions.IgnoreCase);

    /// <summary>
    /// Часть названия, которая обозначает версию: сама версия карточки, если она есть
    /// в названии, иначе год или номер вида 17.0. null — версии в названии нет.
    /// </summary>
    public static string? VersionToken(string title, string? version)
    {
        if (string.IsNullOrWhiteSpace(title)) return null;
        if (!string.IsNullOrWhiteSpace(version) && IndexOfToken(title, version.Trim()) >= 0) return version.Trim();
        var years = Year.Matches(title);
        if (years.Count > 0) return years[^1].Value;
        var numbers = Number.Matches(title);
        return numbers.Count > 0 ? numbers[^1].Value : null;
    }

    /// <summary>Название для другой версии: токен версии заменён, а если его нет — версия дописана.</summary>
    public static string TitleFor(string title, string? token, string newVersion)
    {
        newVersion = newVersion.Trim();
        if (newVersion.Length == 0) return title;
        if (token != null && IndexOfToken(title, token) >= 0) return ReplaceToken(title, token, newVersion);
        return $"{title.TrimEnd()} {newVersion}";
    }

    /// <summary>
    /// Признак установки (путь к EXE, имя в списке программ, ключ реестра) для другой версии.
    /// Содержит токен версии — токен заменяется; не содержит — признак общий для всех версий
    /// и отметил бы установленной чужую версию, поэтому он сбрасывается.
    /// </summary>
    public static string? DetectionFor(string? value, string? token, string newVersion)
    {
        if (string.IsNullOrWhiteSpace(value) || token == null || IndexOfToken(value, token) < 0) return null;
        return newVersion.Trim().Length == 0 ? value : ReplaceToken(value, token, newVersion.Trim());
    }

    /// <summary>Название без версии: по нему версии одной программы узнают друг друга.</summary>
    public static string BaseTitle(string title)
    {
        var withoutVersion = Number.Replace(Year.Replace(title, " "), " ");
        return Regex.Replace(withoutVersion, @"[\s\-–—:()]+", " ").Trim().ToLowerInvariant();
    }

    /// <summary>Другие версии той же программы в каталоге, от новой к старой.</summary>
    public static List<Resource> OtherVersions(Resource resource, IEnumerable<Resource> catalog)
    {
        var key = BaseTitle(resource.Title);
        if (key.Length == 0 || VersionToken(resource.Title, resource.Version) == null) return new();

        return catalog
            .Where(r => r.Id != resource.Id
                        && r.Type == resource.Type
                        && string.Equals(r.Application, resource.Application, StringComparison.OrdinalIgnoreCase)
                        && VersionToken(r.Title, r.Version) != null
                        && BaseTitle(r.Title) == key)
            .OrderByDescending(r => SortKey(VersionLabel(r)))
            .ToList();
    }

    /// <summary>Способ установки версии: «EXE» или «RAR» (по режиму, а для «авто» — по файлам поста).</summary>
    public static string MethodLabel(ResourcePackage package)
    {
        var mode = package.Mode?.ToLowerInvariant();
        if (mode == "exe") return "EXE";
        if (mode == "rar") return "RAR";
        var plan = EditorHelper.Shared.PackagePlanner.Plan(package.Files.Select(f => f.Name), package.Mode ?? "auto", package.InstallerPath);
        return plan.Scenario == EditorHelper.Shared.PackageScenario.SingleInstaller ? "EXE" : "RAR";
    }

    /// <summary>
    /// Подписи версий внутри одной карточки: «2024», «2020». Если у версии несколько способов
    /// установки — «2020 · EXE» и «2020 · RAR»; версия не указана — версия карточки.
    /// </summary>
    public static List<string> PackageLabels(Resource card)
    {
        var packages = card.InstallPackages;
        var versions = packages.Select(p => string.IsNullOrWhiteSpace(p.Version)
            ? VersionToken(card.Title, card.Version) ?? card.Version
            : p.Version.Trim()).ToList();
        return packages.Select((p, i) =>
            versions.Count(v => string.Equals(v, versions[i], StringComparison.OrdinalIgnoreCase)) > 1
                ? $"{versions[i]} · {MethodLabel(p)}"
                : versions[i]).ToList();
    }

    /// <summary>Подпись версии для переключателя: «2020», «17.0».</summary>
    public static string VersionLabel(Resource resource) =>
        VersionToken(resource.Title, resource.Version) ?? resource.Version;

    internal static Version SortKey(string label)
    {
        var digits = Regex.Match(label, @"\d+(\.\d+){0,3}").Value;
        return Version.TryParse(digits.Contains('.') ? digits : digits + ".0", out var parsed) ? parsed : new Version(0, 0);
    }

    // Токен — отдельное «слово»: 2024 не ищется внутри 120245, 17.0 — внутри 117.05
    // Без Regex: проверка идёт по каждой карточке каталога при сортировке и должна быть дешёвой
    /// <summary>Есть ли в тексте эта фраза целиком (не кусок другого слова или числа).</summary>
    internal static bool ContainsWhole(string text, string phrase) => IndexOfToken(text, phrase.Trim()) >= 0;

    private static int IndexOfToken(string text, string token, int from = 0)
    {
        if (token.Length == 0) return -1;
        for (var i = text.IndexOf(token, from, StringComparison.OrdinalIgnoreCase); i >= 0;
             i = i + 1 < text.Length ? text.IndexOf(token, i + 1, StringComparison.OrdinalIgnoreCase) : -1)
        {
            var end = i + token.Length;
            var before = i > 0 && (IsWordChar(text[i - 1]) || text[i - 1] == '.');
            var after = end < text.Length && (IsWordChar(text[end]) || (text[end] == '.' && end + 1 < text.Length && char.IsDigit(text[end + 1])));
            if (!before && !after) return i;
        }
        return -1;
    }

    private static bool IsWordChar(char c) => char.IsLetterOrDigit(c) || c == '_';

    private static string ReplaceToken(string text, string token, string replacement)
    {
        var result = new System.Text.StringBuilder();
        var position = 0;
        for (var at = IndexOfToken(text, token); at >= 0; at = IndexOfToken(text, token, position))
        {
            result.Append(text, position, at - position).Append(replacement);
            position = at + token.Length;
            if (position >= text.Length) break;
        }
        return result.Append(text, position, text.Length - position).ToString();
    }
}

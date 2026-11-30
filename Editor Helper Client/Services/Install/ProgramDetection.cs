using System.IO;
using System.Text.Json;
using EditorHelper.Models;

namespace EditorHelper.Services.Install;

/// <summary>
/// Установлена ли версия программы из карточки. Признаки из админки главнее всего. Если их
/// нет, программа ищется в «Установленных приложениях» Windows: сначала по записи, которую
/// оставил установщик при установке через Editor Helper (она запоминается на этом компьютере),
/// затем по названию с версией — «Adobe After Effects 2020» целиком.
/// </summary>
internal static class ProgramDetection
{
    private static string? _storeFile;
    internal static string StoreFile
    {
        get => _storeFile ??= Path.Combine(AppPaths.UserDataFolder, "installed-programs.json");
        set => _storeFile = value;
    }

    private static Dictionary<string, string>? _remembered;
    private static readonly object Gate = new();

    /// <summary>Признаки для версии: из карточки, запомненные или по названию. Null — проверить нечем.</summary>
    public static InstallDetection? RulesFor(Resource variant)
    {
        var package = variant.Package;
        if (package == null) return null;
        if (package.Detection.HasRules) return package.Detection;
        if (Remembered(variant.Id) is { } name) return new InstallDetection { UninstallName = name, WholeName = true };
        return AutoName(variant) is { } auto ? new InstallDetection { UninstallName = auto, WholeName = true } : null;
    }

    public static DetectionResult Detect(Resource variant, bool fresh = false)
    {
        if (RulesFor(variant) is not { } rules) return new DetectionResult(InstallState.Unknown, null, null);
        var result = InstallDetector.Detect(rules, fresh);
        // Признак по названию: часть сборок не пишет себя в «Установленные приложения», зато
        // ставится в Program Files в папку с тем же названием («Adobe After Effects 2021»)
        if (result.State != InstallState.Installed && rules.WholeName && Remembered(variant.Id) == null &&
            InstallDetector.FindProgramFolder(rules.UninstallName!) is { } folder)
            return new DetectionResult(InstallState.Installed, folder, null);
        return result;
    }

    /// <summary>Установлена ли версия пакета карточки.</summary>
    public static DetectionResult Detect(Resource card, ResourcePackage package, bool fresh = false) => Detect(card.ForPackage(package), fresh);

    /// <summary>
    /// Название, по которому версия ищется в «Установленных приложениях». В карточке с
    /// несколькими версиями название без версии подошло бы любой из них, поэтому не годится.
    /// </summary>
    internal static string? AutoName(Resource variant)
    {
        var title = variant.Title?.Trim();
        if (string.IsNullOrEmpty(title) || title.Count(char.IsLetter) < 3) return null;
        var several = variant.Card.InstallPackages.Count > 1;
        if (several && CardVersions.VersionToken(title, variant.Package?.Version) == null) return null;
        return title;
    }

    /// <summary>
    /// Что добавилось в «Установленные приложения» за время работы установщика. Записей
    /// несколько (программа и её служебные компоненты) — берётся та, что больше похожа на
    /// название карточки; ни одна не похожа — только если запись одна.
    /// </summary>
    internal static string? PickNewEntry(Resource variant, IReadOnlyCollection<string> before, IEnumerable<string> after)
    {
        var added = after.Where(n => !before.Contains(n)).Distinct(StringComparer.OrdinalIgnoreCase).ToList();
        if (added.Count == 0) return null;
        // Слова названия ищутся внутри имени записи: «Super Editor» узнаёт «SuperEditor Studio 5»
        var words = Words(CardVersions.BaseTitle(variant.Title));
        var best = added
            .Select(n => (Name: n, Score: words.Count(w => n.Contains(w, StringComparison.OrdinalIgnoreCase))))
            .OrderByDescending(x => x.Score).First();
        return best.Score > 0 ? best.Name : added.Count == 1 ? added[0] : null;
    }

    private static HashSet<string> Words(string text) =>
        text.Split(new[] { ' ', '-', '_', '.', '(', ')', ',', ':' }, StringSplitOptions.RemoveEmptyEntries)
            .Where(w => w.Length >= 3 && !w.All(char.IsDigit)).ToHashSet(StringComparer.OrdinalIgnoreCase);

    /// <summary>Имена всех записей «Установленных приложений» сейчас (без кэша).</summary>
    internal static HashSet<string> Snapshot()
    {
        InstallDetector.Invalidate();
        return InstallDetector.UninstallEntries().Select(e => e.Name).ToHashSet(StringComparer.OrdinalIgnoreCase);
    }

    public static string? Remembered(string variantId)
    {
        lock (Gate) return Load().TryGetValue(variantId, out var name) ? name : null;
    }

    public static void Remember(string variantId, string uninstallName)
    {
        lock (Gate)
        {
            var map = Load();
            map[variantId] = uninstallName;
            try { SafeFile.WriteAtomic(StoreFile, JsonSerializer.Serialize(map)); }
            catch (IOException) { /* не записалось: найдётся по названию или после следующей установки */ }
            catch (UnauthorizedAccessException) { }
        }
    }

    /// <summary>Сбросить кэш в памяти (тесты подменяют файл).</summary>
    internal static void Reload() { lock (Gate) _remembered = null; }

    private static Dictionary<string, string> Load()
    {
        if (_remembered != null) return _remembered;
        var map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        try
        {
            if (File.Exists(StoreFile) &&
                JsonSerializer.Deserialize<Dictionary<string, string>>(File.ReadAllText(StoreFile)) is { } saved)
                foreach (var (key, value) in saved)
                    if (!string.IsNullOrWhiteSpace(value)) map[key] = value;
        }
        catch { /* испорченный файл: начинаем с пустого */ }
        return _remembered = map;
    }
}

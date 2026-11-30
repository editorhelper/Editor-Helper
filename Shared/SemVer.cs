namespace EditorHelper.Shared;

/// <summary>
/// Единая реализация сравнения версий по SemVer 2.0. Исходник подключается
/// как linked source в клиент, сервер и установщик: у всех троих одинаковые
/// правила, поэтому сервер и клиент никогда не расходятся в том, какая версия
/// новее.
///
/// Поддерживается формат <c>[v]MAJOR[.MINOR[.PATCH]][-prerelease][+build]</c>.
/// Предрелиз сравнивается по идентификаторам через точку: числовые — как числа
/// (beta.10 новее beta.9), числовой идентификатор младше буквенного, более
/// короткий набор младше при равном префиксе. Метаданные сборки (+hash) при
/// сравнении игнорируются.
/// </summary>
public sealed class SemVer : IComparable<SemVer>, IEquatable<SemVer>
{
    public long Major { get; }
    public long Minor { get; }
    public long Patch { get; }

    /// <summary>Предрелизная часть без дефиса ("beta.2") или null у стабильной версии.</summary>
    public string? PreRelease { get; }

    public bool IsPreRelease => PreRelease != null;

    private SemVer(long major, long minor, long patch, string? pre)
    {
        Major = major;
        Minor = minor;
        Patch = patch;
        PreRelease = pre;
    }

    public static bool TryParse(string? text, out SemVer version)
    {
        version = null!;
        if (string.IsNullOrWhiteSpace(text)) return false;

        var value = text.Trim();
        if (value[0] is 'v' or 'V') value = value[1..];

        // Метаданные сборки (+commit) на порядок версий не влияют
        var plus = value.IndexOf('+');
        if (plus >= 0) value = value[..plus];

        string? pre = null;
        var dash = value.IndexOf('-');
        if (dash >= 0)
        {
            pre = value[(dash + 1)..];
            value = value[..dash];
            if (!IsValidPreRelease(pre)) return false;
        }

        var parts = value.Split('.');
        if (parts.Length is < 1 or > 3) return false;

        var numbers = new long[3];
        for (var i = 0; i < parts.Length; i++)
        {
            if (parts[i].Length == 0 || parts[i].Length > 9) return false;
            if (!parts[i].All(char.IsAsciiDigit)) return false;
            numbers[i] = long.Parse(parts[i], System.Globalization.CultureInfo.InvariantCulture);
        }

        version = new SemVer(numbers[0], numbers[1], numbers[2], pre);
        return true;
    }

    public static SemVer? TryParse(string? text) => TryParse(text, out var v) ? v : null;

    private static bool IsValidPreRelease(string pre)
    {
        if (pre.Length == 0) return false;
        foreach (var identifier in pre.Split('.'))
        {
            if (identifier.Length == 0) return false;
            if (!identifier.All(c => char.IsAsciiLetterOrDigit(c) || c == '-')) return false;
        }
        return true;
    }

    /// <summary>
    /// Сравнение строк-версий. Нераспознанная версия считается младшей любой
    /// распознанной, а две нераспознанные — равными: так мусорный тег никогда
    /// не станет «последним» релизом.
    /// </summary>
    public static int Compare(string? left, string? right)
    {
        var l = TryParse(left);
        var r = TryParse(right);
        if (l == null && r == null) return 0;
        if (l == null) return -1;
        if (r == null) return 1;
        return l.CompareTo(r);
    }

    public static bool IsNewer(string? candidate, string? current)
    {
        var c = TryParse(candidate);
        var cur = TryParse(current);
        return c != null && cur != null && c.CompareTo(cur) > 0;
    }

    public int CompareTo(SemVer? other)
    {
        if (other is null) return 1;

        var cmp = Major.CompareTo(other.Major);
        if (cmp != 0) return cmp;
        cmp = Minor.CompareTo(other.Minor);
        if (cmp != 0) return cmp;
        cmp = Patch.CompareTo(other.Patch);
        if (cmp != 0) return cmp;

        return ComparePreRelease(PreRelease, other.PreRelease);
    }

    /// <summary>Сравнение предрелизных частей по правилам SemVer 2.0, п. 11.</summary>
    public static int ComparePreRelease(string? left, string? right)
    {
        // Стабильная версия новее любого предрелиза с тем же номером
        if (left == null && right == null) return 0;
        if (left == null) return 1;
        if (right == null) return -1;

        var a = left.Split('.');
        var b = right.Split('.');
        var count = Math.Min(a.Length, b.Length);

        for (var i = 0; i < count; i++)
        {
            var aNumeric = a[i].All(char.IsAsciiDigit);
            var bNumeric = b[i].All(char.IsAsciiDigit);

            int cmp;
            if (aNumeric && bNumeric)
            {
                // Числа произвольной длины: сначала по длине без ведущих нулей, затем по строке
                var x = a[i].TrimStart('0');
                var y = b[i].TrimStart('0');
                cmp = x.Length != y.Length ? x.Length.CompareTo(y.Length) : string.CompareOrdinal(x, y);
            }
            else if (aNumeric) cmp = -1;
            else if (bNumeric) cmp = 1;
            else cmp = string.CompareOrdinal(a[i], b[i]);

            if (cmp != 0) return cmp < 0 ? -1 : 1;
        }

        return a.Length.CompareTo(b.Length);
    }

    public bool Equals(SemVer? other) => other is not null && CompareTo(other) == 0;
    public override bool Equals(object? obj) => Equals(obj as SemVer);
    public override int GetHashCode() => HashCode.Combine(Major, Minor, Patch, PreRelease);

    public override string ToString() =>
        $"{Major}.{Minor}.{Patch}" + (PreRelease != null ? "-" + PreRelease : "");

    /// <summary>Компаратор тегов релизов для OrderBy: v0.10.0 новее v0.9.0, beta.10 новее beta.9.</summary>
    public static readonly IComparer<string?> TagComparer = Comparer<string?>.Create(Compare);
}

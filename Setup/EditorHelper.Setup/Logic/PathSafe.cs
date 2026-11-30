using System.IO;

namespace EditorHelper.Setup.Logic;

internal static class PathSafe
{
    /// <summary>Единый вид относительного пути: прямые слэши.</summary>
    public static string Normalize(string relative) => relative.Replace('\\', '/');

    /// <summary>Относительный путь без выхода за корень, без диска и без пустых частей.</summary>
    public static bool IsSafeRelative(string? relative)
    {
        if (string.IsNullOrWhiteSpace(relative)) return false;
        if (System.IO.Path.IsPathRooted(relative) || relative.Contains(':')) return false;
        var parts = Normalize(relative).Split('/');
        return parts.All(p => p.Length > 0 && p != "." && p != "..");
    }

    /// <summary>Полный путь внутри корня, иначе исключение.</summary>
    public static string Combine(string root, string relative)
    {
        if (!IsSafeRelative(relative))
            throw new InvalidDataException($"Недопустимый путь в данных установки: {relative}");

        var full = System.IO.Path.GetFullPath(System.IO.Path.Combine(root, relative));
        var prefix = System.IO.Path.GetFullPath(root).TrimEnd('\\', '/') + System.IO.Path.DirectorySeparatorChar;
        if (!full.StartsWith(prefix, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException($"Путь выходит за пределы папки установки: {relative}");
        return full;
    }
}

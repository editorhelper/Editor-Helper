using System.IO;
using System.Text.Json;

namespace EditorHelper.Services;

/// <summary>
/// Надёжное хранение пользовательских файлов (настройки, избранное, учёт загрузок, офлайн-копия каталога).
/// Раньше они писались прямо поверх файла: обрыв записи оставлял обрезанный JSON, чтение молча
/// возвращало значения по умолчанию, и следующее сохранение навсегда затирало остатки.
///  • запись идёт во временный файл и заменяет оригинал целиком, предыдущая версия остаётся как .bak;
///  • при чтении повреждённый файл не затирается: он откладывается как .corrupt-*, данные берутся из .bak.
/// </summary>
internal static class SafeFile
{
    public static void WriteAtomic(string path, string content)
    {
        var directory = Path.GetDirectoryName(path);
        if (!string.IsNullOrEmpty(directory)) Directory.CreateDirectory(directory);

        var temp = path + ".tmp";
        File.WriteAllText(temp, content);

        if (File.Exists(path)) File.Replace(temp, path, path + ".bak");
        else File.Move(temp, path);
    }

    /// <summary>
    /// Читает JSON. null: файла нет или в нём пусто. Повреждённый основной файл откладывается,
    /// вместо него берётся последняя резервная копия (и возвращается на место).
    /// </summary>
    public static T? ReadJson<T>(string path, JsonSerializerOptions? options = null) where T : class
    {
        foreach (var candidate in new[] { path, path + ".bak" })
        {
            if (!File.Exists(candidate)) continue;

            string text;
            try { text = File.ReadAllText(candidate); }
            catch (IOException) { continue; }
            catch (UnauthorizedAccessException) { continue; }

            if (string.IsNullOrWhiteSpace(text)) continue;

            try
            {
                var value = JsonSerializer.Deserialize<T>(text, options);
                if (value == null) continue;

                if (candidate != path)
                {
                    try { File.Copy(candidate, path, overwrite: true); } catch { }
                }
                return value;
            }
            catch (JsonException)
            {
                if (candidate == path) Quarantine(path);
            }
        }
        return null;
    }

    private static void Quarantine(string path)
    {
        try { File.Move(path, path + ".corrupt-" + DateTime.Now.ToString("yyyyMMdd-HHmmss"), overwrite: true); }
        catch { }
    }
}

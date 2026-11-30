using System.IO;
using System.Text.RegularExpressions;

namespace EditorHelper.Services;

/// <summary>
/// Необработанные ошибки пишутся в crash.log в папке данных пользователя (последние ~200 КБ),
/// а не роняют приложение молча. Личных данных в записи нет: только тип, сообщение и стек.
/// </summary>
internal static class CrashLog
{
    private const long MaxBytes = 200 * 1024;

    public static string FilePath => Path.Combine(AppPaths.UserDataFolder, "crash.log");

    /// <summary>Убирает из текста ошибки то, что нельзя хранить в журнале: токены, ключи и имя пользователя из путей.</summary>
    internal static string Sanitize(string text)
    {
        var profile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        if (!string.IsNullOrEmpty(profile)) text = text.Replace(profile, "%USERPROFILE%", StringComparison.OrdinalIgnoreCase);
        text = Regex.Replace(text, @"(?i)\b(bearer|token|authorization|x-admin-token|secret|password)\b\s*[:=]?\s*[A-Za-z0-9._~+/=-]{8,}", "$1 [скрыто]");
        text = Regex.Replace(text, @"\b[A-Fa-f0-9]{32,}\b|\b[A-Za-z0-9_-]{40,}\b", "[скрыто]");
        return text;
    }

    public static void Write(string source, Exception ex)
    {
        try
        {
            Directory.CreateDirectory(AppPaths.UserDataFolder);
            var info = new FileInfo(FilePath);
            if (info.Exists && info.Length > MaxBytes)
                File.Move(FilePath, FilePath + ".old", overwrite: true);
            File.AppendAllText(FilePath, $"[{DateTime.Now:yyyy-MM-dd HH:mm:ss}] {source}: {Sanitize(ex.ToString())}{Environment.NewLine}{Environment.NewLine}");
        }
        catch { /* журнал не должен сам становиться причиной сбоя */ }
    }
}

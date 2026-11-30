using System.Diagnostics;
using System.IO;

namespace EditorHelper.Services;

/// <summary>
/// Запуск скачанного и проверенного установщика в режиме автообновления.
/// Вызывающий после этого должен закрыть приложение: установщик ждёт его выхода
/// (--wait-pid), ставит новую версию поверх текущей папки и сам запускает её.
/// </summary>
public static class UpdateLauncher
{
    public static void Launch(string installerPath) =>
        Process.Start(BuildStartInfo(installerPath, AppContext.BaseDirectory, Environment.ProcessId));

    internal static ProcessStartInfo BuildStartInfo(string installerPath, string installDir, int appProcessId)
    {
        // Пути в кавычках: папка установки может содержать пробелы (Program Files)
        var arguments = $"--update --wait-pid {appProcessId} --install-dir \"{installDir.TrimEnd('\\', '/')}\"";

        return new ProcessStartInfo
        {
            FileName = installerPath,
            Arguments = arguments,
            WorkingDirectory = Path.GetDirectoryName(installerPath),
            UseShellExecute = true
        };
    }

    /// <summary>
    /// Ссылки из ответов сервера открываем в браузере только если это обычные
    /// http(s). Иначе ShellExecute запустил бы что угодно: file:, ms-*, путь к exe.
    /// </summary>
    public static bool IsSafeWebUrl(string? url) =>
        Uri.TryCreate(url, UriKind.Absolute, out var uri) &&
        (uri.Scheme == Uri.UriSchemeHttps || uri.Scheme == Uri.UriSchemeHttp);
}

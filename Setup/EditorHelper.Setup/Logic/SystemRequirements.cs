using System.IO;

namespace EditorHelper.Setup.Logic;

/// <summary>
/// Проверка, что на этой машине приложение вообще можно поставить. Сообщения
/// читает пользователь, поэтому пишем прямо, что не так и что делать.
/// </summary>
public static class SystemRequirements
{
    // Минимум для self-contained .NET 8: Windows 10 версии 1607
    private const int MinimumWindowsBuild = 14393;

    internal static IEnumerable<string> OsProblems(bool is64Bit, Version os)
    {
        if (!is64Bit)
            yield return "Editor Helper работает только в 64-разрядной Windows.";

        if (os.Major < 10 || (os.Major == 10 && os.Build < MinimumWindowsBuild))
            yield return $"Нужна Windows 10 (версия 1607 и новее) или Windows 11. Сейчас: {os}.";
    }

    public static IReadOnlyList<string> Check(string? installFolder, long requiredBytes)
    {
        var problems = new List<string>(OsProblems(Environment.Is64BitOperatingSystem, Environment.OSVersion.Version));

        if (!string.IsNullOrWhiteSpace(installFolder))
        {
            try
            {
                // GetFullPath эти символы пропускает, а создать такую папку Windows не даст
                if (installFolder.IndexOfAny(new[] { '<', '>', '|', '"', '?', '*' }) >= 0 ||
                    installFolder.IndexOfAny(Path.GetInvalidPathChars()) >= 0)
                {
                    problems.Add("В пути установки есть недопустимые символы: < > | \" ? *");
                    return problems;
                }

                var full = Path.GetFullPath(installFolder);
                var root = Path.GetPathRoot(full);

                if (string.Equals(full.TrimEnd('\\'), root?.TrimEnd('\\'), StringComparison.OrdinalIgnoreCase))
                    problems.Add("Нельзя устанавливать прямо в корень диска. Выберите папку, например «Editor Helper».");

                var windows = Environment.GetFolderPath(Environment.SpecialFolder.Windows);
                if (!string.IsNullOrEmpty(windows) &&
                    full.StartsWith(windows.TrimEnd('\\') + "\\", StringComparison.OrdinalIgnoreCase))
                    problems.Add("Нельзя устанавливать в системную папку Windows.");

                if (root != null)
                {
                    var drive = new DriveInfo(root);
                    if (!drive.IsReady)
                        problems.Add($"Диск {root} недоступен.");
                    else if (drive.AvailableFreeSpace < requiredBytes)
                        problems.Add($"На диске {root} мало места: нужно ~{requiredBytes / 1024 / 1024} МБ, " +
                                     $"свободно {drive.AvailableFreeSpace / 1024 / 1024} МБ.");
                }
            }
            catch (Exception ex) when (ex is ArgumentException or NotSupportedException or PathTooLongException)
            {
                problems.Add("Путь установки некорректен: " + ex.Message);
            }
        }

        return problems;
    }
}

/// <summary>
/// Защита от второго одновременного запуска установщика или деинсталлятора:
/// два процесса, пишущие в одну папку, и дали бы ту самую повреждённую установку.
/// </summary>
public sealed class SingleInstanceGuard : IDisposable
{
    private readonly Mutex _mutex;
    private bool _owned;

    public SingleInstanceGuard(string name = "Local\\EditorHelperSetup")
    {
        _mutex = new Mutex(false, name);
        try
        {
            _owned = _mutex.WaitOne(0);
        }
        catch (AbandonedMutexException)
        {
            // Предыдущий установщик упал, не отпустив мьютекс: теперь он наш
            _owned = true;
        }
    }

    public bool Acquired => _owned;

    public void Dispose()
    {
        if (_owned)
        {
            try { _mutex.ReleaseMutex(); } catch (ApplicationException) { }
            _owned = false;
        }
        _mutex.Dispose();
    }
}

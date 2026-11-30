using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;

namespace EditorHelper.Services.Install;

public sealed class InstallerLaunchException : Exception
{
    public InstallerLaunchException(string message, Exception? inner = null) : base(message, inner) { }
}

/// <summary>
/// Запуск установщика через оболочку Windows: UAC, SmartScreen и Defender работают как при
/// двойном щелчке. Многие установщики распаковывают себя и запускают дочерний процесс, а сами
/// завершаются сразу, поэтому ожидание идёт по всему дереву процессов: пока жив установщик
/// или кто-то из его потомков, установка считается идущей. Готовность всё равно решает
/// InstallDetector: если программа уже найдена, а установщик закрыт, ждать оставшиеся
/// процессы (например, запущенную после установки программу) не нужно.
/// </summary>
internal static class InstallerRunner
{
    internal static TimeSpan PollInterval = TimeSpan.FromSeconds(1);

    public static Process Start(string installer)
    {
        var info = installer.EndsWith(".msi", StringComparison.OrdinalIgnoreCase)
            ? new ProcessStartInfo("msiexec.exe", $"/i \"{installer}\"") { UseShellExecute = true }
            : new ProcessStartInfo(installer) { UseShellExecute = true, WorkingDirectory = Path.GetDirectoryName(installer)! };
        try
        {
            return Process.Start(info) ?? throw new InstallerLaunchException("Windows не запустила установщик.");
        }
        catch (Win32Exception ex) when (ex.NativeErrorCode == 1223)
        {
            throw new InstallerLaunchException("Запуск установщика отменён в окне контроля учётных записей (UAC).", ex);
        }
        catch (Win32Exception ex)
        {
            throw new InstallerLaunchException("Windows не запустила установщик: " + ex.Message, ex);
        }
    }

    /// <summary>
    /// Ждёт конца установки. installed — проверка установки, вызывается на каждом шаге.
    /// Возвращает код выхода корневого процесса (если доступен).
    /// </summary>
    public static async Task<int?> WaitAsync(Process root, Func<bool> installed, Action<string>? status, CancellationToken ct)
    {
        var tracked = new HashSet<int> { root.Id };
        DateTime rootStart;
        try { rootStart = root.StartTime; } catch { rootStart = DateTime.Now.AddSeconds(-5); }

        while (true)
        {
            ct.ThrowIfCancellationRequested();
            var snapshot = Snapshot();

            // Потомки: всё, чей родитель уже в дереве и кто запущен не раньше установщика
            bool grew;
            do
            {
                grew = false;
                foreach (var (pid, parent) in snapshot)
                    if (!tracked.Contains(pid) && tracked.Contains(parent) && StartedAfter(pid, rootStart))
                        grew |= tracked.Add(pid);
            } while (grew);

            var alive = tracked.Where(snapshot.ContainsKey).ToList();
            var rootAlive = alive.Contains(root.Id);

            if (!rootAlive && installed()) return ExitCode(root);
            if (alive.Count == 0) return ExitCode(root);

            status?.Invoke(rootAlive ? "Ожидание завершения установки" : "Ожидание завершения установки (работают дочерние процессы)");
            await Task.Delay(PollInterval, ct);
        }
    }

    private static int? ExitCode(Process process)
    {
        try { return process.HasExited ? process.ExitCode : null; } catch { return null; }
    }

    private static bool StartedAfter(int pid, DateTime start)
    {
        try { using var p = Process.GetProcessById(pid); return p.StartTime >= start.AddSeconds(-1); }
        catch { return true; } // повышенный процесс не даёт прочитать время: доверяем связи с родителем
    }

    /// <summary>Все процессы системы: pid → pid родителя (Toolhelp видит и повышенные процессы).</summary>
    internal static Dictionary<int, int> Snapshot()
    {
        var result = new Dictionary<int, int>();
        var handle = CreateToolhelp32Snapshot(0x2, 0);
        if (handle == IntPtr.Zero || handle == new IntPtr(-1)) return result;
        try
        {
            var entry = new PROCESSENTRY32 { dwSize = (uint)Marshal.SizeOf<PROCESSENTRY32>() };
            if (!Process32First(handle, ref entry)) return result;
            do { result[(int)entry.th32ProcessID] = (int)entry.th32ParentProcessID; }
            while (Process32Next(handle, ref entry));
        }
        finally { CloseHandle(handle); }
        return result;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint processId);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern bool Process32First(IntPtr snapshot, ref PROCESSENTRY32 entry);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern bool Process32Next(IntPtr snapshot, ref PROCESSENTRY32 entry);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct PROCESSENTRY32
    {
        public uint dwSize;
        public uint cntUsage;
        public uint th32ProcessID;
        public IntPtr th32DefaultHeapID;
        public uint th32ModuleID;
        public uint cntThreads;
        public uint th32ParentProcessID;
        public int pcPriClassBase;
        public uint dwFlags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string szExeFile;
    }
}

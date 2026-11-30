using System.IO;
using System.Windows;
using System.Windows.Threading;
using EditorHelper.Setup.Logic;

namespace EditorHelper.Setup;

public partial class App : Application
{
    private SingleInstanceGuard? _guard;

    /// <summary>Код выхода процесса: 0 успех, 1 ошибка установки, 2 уже запущен, 3 повреждённый дистрибутив.</summary>
    public static int ExitCodeValue { get; set; }

    /// <summary>Журнал запуска: по нему видно, почему установщик не открылся у человека.</summary>
    public static string LogPath { get; } = Path.Combine(Path.GetTempPath(), "EditorHelper-Setup.log");

    public App()
    {
        // Любое необработанное исключение раньше закрывало процесс молча: окно просто
        // не появлялось. Теперь человек видит причину, а в журнале остаются подробности
        DispatcherUnhandledException += OnDispatcherException;
        AppDomain.CurrentDomain.UnhandledException += (_, e) =>
        {
            if (e.ExceptionObject is Exception ex) ReportFatal(ex);
        };
        TaskScheduler.UnobservedTaskException += (_, e) =>
        {
            Log("unobserved task: " + e.Exception);
            e.SetObserved();
        };
    }

    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        Log($"start {Environment.ProcessPath} args=[{string.Join(' ', e.Args)}] os={Environment.OSVersion.Version} x64={Environment.Is64BitOperatingSystem}");

        // Проверка готового дистрибутива при сборке: без окна, только код выхода
        if (e.Args.Any(a => a.Equals("--self-check", StringComparison.OrdinalIgnoreCase)))
        {
            ShutdownMode = ShutdownMode.OnExplicitShutdown;
            Shutdown(SelfCheck());
            return;
        }

        var args = SetupArguments.Parse(e.Args);

        // Два процесса, пишущих в одну папку, дали бы испорченную установку
        _guard = new SingleInstanceGuard();
        if (!_guard.Acquired)
        {
            Log("another setup instance is running");
            if (!args.Update)
                MessageBox.Show(
                    "Установка или удаление Editor Helper уже выполняется. Дождитесь завершения и запустите снова.",
                    "Editor Helper", MessageBoxButton.OK, MessageBoxImage.Information);
            ExitCodeValue = 2;
            Shutdown(2);
            return;
        }

        // Деинсталлятор (тот же exe без payload из папки uninstall), открытый двойным щелчком
        var uninstall = args.Uninstall || (!args.Update && IsUninstallerCopy());

        if (!uninstall && !PayloadPresent())
        {
            MessageBox.Show(EmbeddedPayload.DamagedMessage, "Editor Helper", MessageBoxButton.OK, MessageBoxImage.Error);
            ExitCodeValue = 3;
            Shutdown(3);
            return;
        }

        if (uninstall)
            new UninstallWindow().Show();
        else
            new SetupWindow(args).Show();
        Log("window shown");
    }

    private static bool IsUninstallerCopy()
    {
        var dir = Path.GetDirectoryName(Environment.ProcessPath);
        return dir != null
               && string.Equals(Path.GetFileName(dir), "uninstall", StringComparison.OrdinalIgnoreCase)
               && File.Exists(Path.Combine(dir, "install-manifest.json"));
    }

    private static bool PayloadPresent()
    {
        try
        {
            if (new InstallEngine().HasPayload()) return true;
            Log("payload not found");
        }
        catch (Exception ex) when (ex is InvalidDataException or IOException or UnauthorizedAccessException)
        {
            Log("payload check failed: " + ex);
        }
        return false;
    }

    private static int SelfCheck()
    {
        try
        {
            var entries = new InstallEngine().VerifyEmbeddedPayload();
            Log($"self-check ok: {entries.Count} files, {entries.Sum(x => x.Size) / 1024 / 1024} MB");
            return 0;
        }
        catch (Exception ex)
        {
            Log("self-check failed: " + ex);
            return 3;
        }
    }

    protected override void OnExit(ExitEventArgs e)
    {
        _guard?.Dispose();
        e.ApplicationExitCode = ExitCodeValue != 0 ? ExitCodeValue : e.ApplicationExitCode;
        Log("exit " + e.ApplicationExitCode);
        base.OnExit(e);
    }

    private void OnDispatcherException(object sender, DispatcherUnhandledExceptionEventArgs e)
    {
        e.Handled = true;
        ReportFatal(e.Exception);
        // Состояние окна после сбоя неизвестно: закрываемся, прежняя установка не тронута
        // (замена файлов идёт с откатом, а журнал доделает его при следующем запуске)
        ExitCodeValue = 1;
        Shutdown(1);
    }

    private static int _reported;

    private static void ReportFatal(Exception ex)
    {
        Log("fatal: " + ex);
        if (Interlocked.Exchange(ref _reported, 1) != 0) return;
        try
        {
            MessageBox.Show(
                "Установщик Editor Helper столкнулся с ошибкой и будет закрыт.\n\n" +
                ex.GetBaseException().Message +
                $"\n\nПодробности сохранены в файле:\n{LogPath}",
                "Editor Helper", MessageBoxButton.OK, MessageBoxImage.Error);
        }
        catch
        {
            // Окно сообщения показать не удалось: остаётся журнал
        }
    }

    private static readonly object LogLock = new();

    public static void Log(string line)
    {
        try
        {
            lock (LogLock)
            {
                // Журнал не растёт бесконечно: старые записи не нужны
                var info = new FileInfo(LogPath);
                if (info.Exists && info.Length > 512 * 1024) info.Delete();
                File.AppendAllText(LogPath, $"{DateTime.Now:yyyy-MM-dd HH:mm:ss.fff} [{Environment.ProcessId}] {line}{Environment.NewLine}");
            }
        }
        catch
        {
            // Журнал не записался: установке это не мешает
        }
    }
}

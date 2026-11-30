using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Text.Json;
using Microsoft.Win32;

namespace EditorHelper.Setup.Logic;

/// <summary>Параметры установки, выбранные на экране настроек.</summary>
public sealed class InstallOptions
{
    public string InstallFolder { get; init; } = "";
    public bool CreateDesktopShortcut { get; init; }
    public bool CreateStartMenuShortcut { get; init; }

    /// <summary>Писать в «Программы и компоненты» и создавать ярлыки. Тесты и ручные проверки это отключают.</summary>
    public bool RegisterInSystem { get; init; } = true;
}

/// <summary>Один шаг реального прогресса: байты и текущее действие.</summary>
public sealed class InstallProgress
{
    /// <summary>0–100; -1 = неопределённый этап (подготовка/ярлыки).</summary>
    public int Percent { get; init; } = -1;
    public string? StageText { get; init; }
    public string? FileText { get; init; }
}

/// <summary>Обнаруженная предыдущая установка.</summary>
public sealed record ExistingInstall(string InstallFolder, string Version, bool IsNewer);

/// <summary>Установка не удалась, а прежняя версия возвращена на место.</summary>
public sealed class InstallFailedException : Exception
{
    public bool PreviousVersionRestored { get; }

    public InstallFailedException(string message, bool previousVersionRestored, Exception? inner = null)
        : base(message, inner) => PreviousVersionRestored = previousVersionRestored;
}

/// <summary>Настройки движка, нужные в основном тестам.</summary>
public sealed class InstallEngineOptions
{
    /// <summary>Папка с готовым payload вместо встроенного payload.lzma.</summary>
    public string? PayloadDirectory { get; init; }

    /// <summary>Архив payload.lzma. null = payload.lzma рядом с установщиком.</summary>
    public string? PayloadArchive { get; init; }

    /// <summary>Куда класть ярлык на рабочем столе. null = рабочий стол пользователя.</summary>
    public string? DesktopDirectory { get; init; }

    /// <summary>Куда класть папку ярлыков меню «Пуск». null = Программы пользователя.</summary>
    public string? StartMenuDirectory { get; init; }

    /// <summary>Откуда брать файлы деинсталлятора. null = сам установщик, "" = не копировать.</summary>
    public string? UninstallerSourceDirectory { get; init; }

    /// <summary>Exe установщика со вшитым payload. null = запущенный сейчас exe.</summary>
    public string? InstallerExe { get; init; }

    public string RegistryKeyPath { get; init; } = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\EditorHelper";

    public bool CloseRunningApp { get; init; } = true;

    /// <summary>Версия продукта. null = версия сборки установщика.</summary>
    public string? Version { get; init; }

    /// <summary>
    /// Вызывается в ключевых точках установки. Тесты бросают отсюда исключение,
    /// чтобы проверить, что при сбое в любой точке прежняя версия остаётся целой.
    /// </summary>
    public Action<string>? Checkpoint { get; init; }
}

/// <summary>
/// Установка приложения.
///
/// Файлы не копируются прямо в рабочую папку. Сначала payload распаковывается
/// и проверяется, потом кладётся в служебную папку рядом (.eh-staging) и
/// сверяется по SHA-256, и лишь затем одним быстрым шагом заменяет прежние
/// файлы: старые уходят в .eh-rollback, новые встают на их места. Если на
/// любом шаге что-то идёт не так (диск, антивирус, занятый файл), прежняя
/// версия возвращается из .eh-rollback, и приложение остаётся рабочим. Если же
/// сам установщик убили посреди замены, при следующем запуске журнал
/// (.eh-journal.json) позволяет доделать откат.
///
/// Данные пользователя (%LOCALAPPDATA%\EditorHelper) установщик не трогает.
/// Чужие файлы в папке приложения тоже: удаляются только те, что есть в
/// манифесте предыдущей установки.
///
/// Права администратора не нужны: по умолчанию установка в папку пользователя
/// и запись в HKCU. В Program Files UAC поднимет систему сама.
/// </summary>
public sealed class InstallEngine
{
    private const string AppName = "Editor Helper";
    private const string Publisher = "Editor Helper";

    private const string StagingDir = ".eh-staging";
    private const string RollbackDir = ".eh-rollback";
    private const string JournalFile = ".eh-journal.json";

    private readonly InstallEngineOptions _o;

    public InstallEngine(InstallEngineOptions? options = null)
    {
        _o = options ?? new InstallEngineOptions();
        ProductVersion = _o.Version ?? ReadAssemblyVersion();
    }

    /// <summary>Версия устанавливаемого продукта.</summary>
    public string ProductVersion { get; }

    private static string ReadAssemblyVersion()
    {
        var assembly = Assembly.GetExecutingAssembly();
        var info = assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
        if (!string.IsNullOrWhiteSpace(info))
        {
            var plus = info.IndexOf('+');
            return plus >= 0 ? info[..plus] : info;
        }
        return assembly.GetName().Version?.ToString(3) ?? "0.0.0";
    }

    /// <summary>Папка по умолчанию: Program Files, если доступна на запись, иначе LocalAppData.</summary>
    public string DefaultInstallFolder
    {
        get
        {
            var programFiles = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Editor Helper");
            if (IsWritable(programFiles, createIfMissing: false)) return programFiles;

            return Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Programs", "Editor Helper");
        }
    }

    /// <summary>Папка, куда установлено приложение сейчас (после Install).</summary>
    public string InstalledExeFolder { get; private set; } = "";

    /// <summary>Приблизительный объём необходимых файлов, МБ.</summary>
    public int RequiredMegabytes { get; private set; } = 145;

    private void Checkpoint(string name) => _o.Checkpoint?.Invoke(name);

    // ------------------------------------------------------------ Установка

    /// <summary>
    /// Полная установка. Выполняется в фоновом потоке. Любая ошибка выходит
    /// наружу как <see cref="InstallFailedException"/> (сообщение можно показать
    /// пользователю), прежняя установка к этому моменту уже восстановлена.
    /// </summary>
    public void Install(InstallOptions options, IProgress<InstallProgress> progress)
    {
        if (string.IsNullOrWhiteSpace(options.InstallFolder))
            throw new InstallFailedException("Не указана папка установки.", true);

        var target = Path.GetFullPath(options.InstallFolder);

        Report(progress, -1, "Проверка системы…", null);
        var problems = SystemRequirements.Check(target, RequiredMegabytes * 1024L * 1024L);
        if (problems.Count > 0)
            throw new InstallFailedException(string.Join("\n", problems), true);

        try { Directory.CreateDirectory(target); }
        catch (Exception ex)
        {
            throw new InstallFailedException($"Не удалось создать папку:\n{target}\n\n{ex.Message}", true, ex);
        }

        if (!IsWritable(target, createIfMissing: true))
            throw new InstallFailedException(
                $"Нет прав на запись в папку:\n{target}\n\n" +
                "Выберите другую папку или запустите установщик от имени администратора.", true);

        // Прошлый запуск мог оборваться посреди замены файлов
        Report(progress, -1, "Проверка прошлой установки…", null);
        RecoverIncompleteInstall(target);

        if (_o.CloseRunningApp)
        {
            Report(progress, -1, "Завершение запущенного приложения…", null);
            if (!CloseRunningApp(target))
                throw new InstallFailedException(
                    "Editor Helper сейчас запущен и не закрывается. Закройте приложение и повторите установку.", true);
        }

        var temp = Path.Combine(Path.GetTempPath(), "EditorHelper-Setup-" + Guid.NewGuid().ToString("N"));
        var staging = Path.Combine(target, StagingDir);
        var committing = false;
        var registeredBefore = options.RegisterInSystem ? FindExistingInstall() : null;
        _createdShortcuts.Clear();

        try
        {
            Report(progress, -1, "Распаковка файлов установки…", null);
            ExtractPayload(temp);
            ValidatePayload(temp);
            Checkpoint("extracted");

            // Деинсталлятор едет вместе с приложением и тоже попадает в манифест
            AddUninstaller(temp);

            var manifest = InstallManifest.Build(temp, ProductVersion);
            RequiredMegabytes = Math.Max(RequiredMegabytes, (int)(manifest.Files.Sum(f => f.Size) / 1024 / 1024 * 2));

            StageFiles(temp, staging, manifest, progress);
            Checkpoint("staged");

            var previous = InstallManifest.Load(target);

            committing = true;
            Commit(target, staging, manifest, previous, progress);
            Checkpoint("committed");

            InstalledExeFolder = target;

            if (options.RegisterInSystem)
            {
                Report(progress, -1, "Регистрация в системе…", null);
                CreateShortcuts(target, options);
                RegisterUninstall(target, ProductVersion);
            }
            Checkpoint("registered");

            manifest.Save(target);
            MarkCommitted(target);
            FinishCleanup(target);
            Report(progress, 100, "Готово", null);
        }
        catch (Exception ex) when (committing)
        {
            // Замена началась, значит старые файлы уже частично в .eh-rollback: возвращаем
            var restored = TryRollback(target);
            if (options.RegisterInSystem) UndoRegistration(registeredBefore);
            throw new InstallFailedException(DescribeFailure(ex, restored), restored, ex);
        }
        catch (InstallFailedException)
        {
            throw;
        }
        catch (Exception ex)
        {
            // До замены рабочая папка не менялась, откатывать нечего
            TryDeleteDirectory(staging);
            throw new InstallFailedException(DescribeFailure(ex, true), true, ex);
        }
        finally
        {
            TryDeleteDirectory(temp);
        }
    }

    private static string DescribeFailure(Exception ex, bool restored) =>
        $"Установка не завершена: {ex.Message}\n\n" +
        (restored
            ? "Прежняя версия возвращена на место, приложение продолжит работать как раньше."
            : "Не удалось полностью вернуть прежнюю версию. Запустите установщик ещё раз: он дочистит и восстановит файлы.");

    // ------------------------------------------------------------ Payload

    /// <summary>
    /// Распаковка payload.lzma, встроенного в установщик сборочным скриптом.
    /// Запасной источник для локальной разработки: папка payload рядом.
    /// </summary>
    private void ExtractPayload(string destination)
    {
        Directory.CreateDirectory(destination);

        if (_o.PayloadDirectory != null)
        {
            CopyDirectory(_o.PayloadDirectory, destination);
            return;
        }

        if (_o.PayloadArchive != null)
        {
            LzmaPayload.Extract(_o.PayloadArchive, destination);
            return;
        }

        // Обычный дистрибутив: payload вшит в конец exe установщика
        var bundle = EmbeddedPayload.Find(InstallerExePath);
        if (bundle != null)
        {
            // Битый файл не должен дойти до замены: сначала сверка контрольной суммы
            EmbeddedPayload.VerifyHash(bundle);
            using var stream = EmbeddedPayload.Open(bundle);
            LzmaPayload.Extract(stream, destination);
            return;
        }

        // Запуск из папки сборки при разработке
        var archive = Path.Combine(AppContext.BaseDirectory, "payload.lzma");
        if (File.Exists(archive))
        {
            LzmaPayload.Extract(archive, destination);
            return;
        }

        var folder = Path.Combine(AppContext.BaseDirectory, "payload");
        if (Directory.Exists(folder))
        {
            CopyDirectory(folder, destination);
            return;
        }

        throw new InvalidOperationException(EmbeddedPayload.DamagedMessage);
    }

    private string? InstallerExePath => _o.InstallerExe ?? Environment.ProcessPath;

    // В однофайловой сборке сборка установщика лежит внутри exe, а не рядом с ним
    private static bool IsSingleFile =>
        !File.Exists(Path.Combine(AppContext.BaseDirectory, "EditorHelperSetup.dll"));

    /// <summary>
    /// Есть ли что устанавливать. Проверяется при запуске, чтобы о битом или
    /// недокачанном файле человек узнал сразу, а не после мастера.
    /// Файл с повреждённым хвостом — <see cref="InvalidDataException"/>.
    /// </summary>
    public bool HasPayload() =>
        _o.PayloadDirectory != null || _o.PayloadArchive != null
        || EmbeddedPayload.Find(InstallerExePath) != null
        || File.Exists(Path.Combine(AppContext.BaseDirectory, "payload.lzma"))
        || Directory.Exists(Path.Combine(AppContext.BaseDirectory, "payload"));

    /// <summary>
    /// Полная проверка вшитого payload без записи на диск: архив читается до
    /// конца, главные файлы приложения на месте. Запускается сборкой
    /// (--self-check) по готовому дистрибутиву.
    /// </summary>
    public IReadOnlyList<(string Path, long Size)> VerifyEmbeddedPayload()
    {
        var bundle = EmbeddedPayload.Find(InstallerExePath)
                     ?? throw new InvalidDataException("В установщик не вшит payload.");
        EmbeddedPayload.VerifyHash(bundle);
        using var stream = EmbeddedPayload.Open(bundle);
        var entries = LzmaPayload.List(stream);
        foreach (var required in new[] { "EditorHelper.exe", "EditorHelper.dll" })
        {
            if (!entries.Any(e => e.Path.Equals(required, StringComparison.OrdinalIgnoreCase)))
                throw new InvalidDataException($"В установщике нет {required}: сборка повреждена.");
        }
        return entries;
    }

    // Без главных файлов приложение не запустится: лучше отказаться до замены, чем после
    private static void ValidatePayload(string folder)
    {
        foreach (var required in new[] { "EditorHelper.exe", "EditorHelper.dll" })
        {
            if (!File.Exists(Path.Combine(folder, required)))
                throw new InvalidDataException($"В установщике нет {required}: сборка повреждена.");
        }
    }

    private void AddUninstaller(string payloadFolder)
    {
        var uninstallFolder = Path.Combine(payloadFolder, "uninstall");
        var source = _o.UninstallerSourceDirectory;

        if (source == null)
        {
            // Однофайловый установщик: деинсталлятор — он же, но без вшитого payload.
            // Папку, где лежит exe (часто «Загрузки»), копировать нельзя: там чужие файлы
            var bundle = EmbeddedPayload.Find(InstallerExePath);
            if (bundle != null)
            {
                Directory.CreateDirectory(uninstallFolder);
                EmbeddedPayload.CopyBareInstaller(bundle, Path.Combine(uninstallFolder, "EditorHelperSetup.exe"));
                return;
            }
            if (IsSingleFile)
            {
                var exe = InstallerExePath;
                if (string.IsNullOrEmpty(exe) || !File.Exists(exe)) return;
                Directory.CreateDirectory(uninstallFolder);
                File.Copy(exe, Path.Combine(uninstallFolder, "EditorHelperSetup.exe"), overwrite: true);
                return;
            }
            source = AppContext.BaseDirectory;
        }

        if (string.IsNullOrEmpty(source) || !Directory.Exists(source)) return;
        Directory.CreateDirectory(uninstallFolder);

        foreach (var file in Directory.EnumerateFiles(source))
        {
            var name = Path.GetFileName(file);
            if (name.Equals("payload.lzma", StringComparison.OrdinalIgnoreCase)) continue;
            File.Copy(file, Path.Combine(uninstallFolder, name), overwrite: true);
        }
    }

    // ------------------------------------------------------------ Подготовка и замена

    // Копия во временную папку внутри целевой (тот же том, значит замена будет переименованиями)
    private void StageFiles(string source, string staging, InstallManifest manifest, IProgress<InstallProgress> progress)
    {
        TryDeleteDirectory(staging);
        Directory.CreateDirectory(staging);

        var total = Math.Max(1, manifest.Files.Sum(f => f.Size));
        long done = 0;
        var totalMb = total / 1024.0 / 1024;

        foreach (var file in manifest.Files)
        {
            var from = PathSafe.Combine(source, file.Path);
            var to = PathSafe.Combine(staging, file.Path);
            Directory.CreateDirectory(Path.GetDirectoryName(to)!);

            Report(progress, (int)(done * 90 / total),
                $"Копирование файлов… {(done / 1024.0 / 1024).ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)} из {totalMb.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)} МБ",
                file.Path);

            CopyWithRetry(from, to);

            // Проверяем копию: не битая ли она (диск, антивирус) до того, как заменит рабочие файлы
            using (var check = File.OpenRead(to))
            {
                if (check.Length != file.Size ||
                    !string.Equals(Convert.ToHexString(SHA256.HashData(check)), file.Sha256, StringComparison.OrdinalIgnoreCase))
                    throw new IOException($"Файл {file.Path} скопирован с ошибкой.");
            }

            done += file.Size;
        }
    }

    private sealed class Journal
    {
        /// <summary>backing-up → placing → committed.</summary>
        public string State { get; set; } = "backing-up";
        public List<string> New { get; set; } = new();
        public List<string> Old { get; set; } = new();
    }

    private void Commit(string target, string staging, InstallManifest manifest, InstallManifest? previous, IProgress<InstallProgress> progress)
    {
        var rollback = Path.Combine(target, RollbackDir);
        TryDeleteDirectory(rollback);
        Directory.CreateDirectory(rollback);

        var newFiles = manifest.Files.Select(f => f.Path).ToList();
        var newSet = new HashSet<string>(newFiles, StringComparer.OrdinalIgnoreCase);

        // Файлы прошлой версии, которых нет в новой, уберём: иначе после обновлений копится мусор
        var stale = (previous?.Files.Select(f => f.Path) ?? Enumerable.Empty<string>())
            .Where(p => !newSet.Contains(p)).ToList();

        var journal = new Journal { State = "backing-up", New = newFiles, Old = stale };
        WriteJournal(target, journal);

        Report(progress, 90, "Замена файлов…", null);

        // Шаг 1: всё, что сейчас лежит на местах новых и устаревших файлов, уходит в rollback
        foreach (var rel in newFiles.Concat(stale))
        {
            var current = PathSafe.Combine(target, rel);
            if (!File.Exists(current)) continue;

            var backup = PathSafe.Combine(rollback, rel);
            Directory.CreateDirectory(Path.GetDirectoryName(backup)!);
            File.Move(current, backup, overwrite: true);
        }
        Checkpoint("backed-up");

        journal.State = "placing";
        WriteJournal(target, journal);

        // Шаг 2: новые файлы встают на место. Это просто переименования в пределах тома
        var placed = 0;
        foreach (var rel in newFiles)
        {
            Checkpoint("placing:" + rel);
            var from = PathSafe.Combine(staging, rel);
            var to = PathSafe.Combine(target, rel);
            Directory.CreateDirectory(Path.GetDirectoryName(to)!);
            File.Move(from, to, overwrite: true);

            placed++;
            Report(progress, 90 + placed * 9 / Math.Max(1, newFiles.Count), "Замена файлов…", null);
        }
    }

    private static void MarkCommitted(string target)
    {
        var journal = ReadJournal(target) ?? new Journal();
        journal.State = "committed";
        WriteJournal(target, journal);
    }

    private static void FinishCleanup(string target)
    {
        TryDeleteDirectory(Path.Combine(target, StagingDir));
        TryDeleteDirectory(Path.Combine(target, RollbackDir));
        try { File.Delete(Path.Combine(target, JournalFile)); } catch { }
    }

    private static void WriteJournal(string target, Journal journal)
    {
        var path = Path.Combine(target, JournalFile);
        File.WriteAllText(path + ".tmp", JsonSerializer.Serialize(journal));
        File.Move(path + ".tmp", path, overwrite: true);
    }

    private static Journal? ReadJournal(string target)
    {
        try
        {
            var path = Path.Combine(target, JournalFile);
            return File.Exists(path) ? JsonSerializer.Deserialize<Journal>(File.ReadAllText(path)) : null;
        }
        catch (Exception ex) when (ex is IOException or JsonException) { return null; }
    }

    /// <summary>
    /// Если прошлый установщик оборвался (питание, убитый процесс), в папке остались
    /// служебные каталоги и журнал. Завершённую установку просто чистим, незавершённую
    /// откатываем к прежней версии.
    /// </summary>
    public void RecoverIncompleteInstall(string target)
    {
        var journal = ReadJournal(target);
        var hasLeftovers = Directory.Exists(Path.Combine(target, RollbackDir)) ||
                           Directory.Exists(Path.Combine(target, StagingDir));

        if (journal == null)
        {
            // Журнала нет, но rollback есть: оборвались сразу после его создания, файлы не тронуты
            if (hasLeftovers) RestoreFromRollback(target, null);
            FinishCleanup(target);
            return;
        }

        if (!string.Equals(journal.State, "committed", StringComparison.Ordinal))
            RestoreFromRollback(target, journal);

        FinishCleanup(target);
    }

    private bool TryRollback(string target)
    {
        try
        {
            RestoreFromRollback(target, ReadJournal(target));
            FinishCleanup(target);
            return true;
        }
        catch
        {
            return false;
        }
    }

    // Возвращает прежние файлы из rollback. Для "placing" дополнительно убирает уже
    // положенные новые файлы, у которых прежней версии не было
    private static void RestoreFromRollback(string target, Journal? journal)
    {
        var rollback = Path.Combine(target, RollbackDir);

        var restored = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        if (Directory.Exists(rollback))
        {
            foreach (var file in Directory.EnumerateFiles(rollback, "*", SearchOption.AllDirectories))
            {
                var rel = PathSafe.Normalize(Path.GetRelativePath(rollback, file));
                var dest = PathSafe.Combine(target, rel);
                Directory.CreateDirectory(Path.GetDirectoryName(dest)!);
                File.Move(file, dest, overwrite: true);
                restored.Add(rel);
            }
        }

        if (journal is { State: "placing" })
        {
            foreach (var rel in journal.New)
            {
                if (restored.Contains(rel)) continue;
                var placed = PathSafe.Combine(target, rel);
                if (File.Exists(placed)) File.Delete(placed);
            }
        }
    }

    // ------------------------------------------------------------ Ярлыки

    private readonly List<string> _createdShortcuts = new();

    private void CreateShortcuts(string target, InstallOptions options)
    {
        var exe = Path.Combine(target, "EditorHelper.exe");

        if (options.CreateDesktopShortcut)
            CreateShortcut(Path.Combine(DesktopDir(_o.DesktopDirectory), "Editor Helper.lnk"), exe, target);

        if (options.CreateStartMenuShortcut)
        {
            var menuFolder = Path.Combine(StartMenuDir(_o.StartMenuDirectory), "Editor Helper");
            Directory.CreateDirectory(menuFolder);
            CreateShortcut(Path.Combine(menuFolder, "Editor Helper.lnk"), exe, target);
            CreateShortcut(
                Path.Combine(menuFolder, "Удалить Editor Helper.lnk"),
                Path.Combine(target, "uninstall", "EditorHelperSetup.exe"), target, arguments: "--uninstall");
        }
    }

    /// <summary>Есть ли уже ярлыки: при автообновлении сохраняем то, что выбрал пользователь.</summary>
    public static (bool Desktop, bool StartMenu) DetectShortcuts(string? desktopDirectory = null, string? startMenuDirectory = null)
    {
        var desktop = File.Exists(Path.Combine(DesktopDir(desktopDirectory), "Editor Helper.lnk"));
        var menu = File.Exists(Path.Combine(StartMenuDir(startMenuDirectory), "Editor Helper", "Editor Helper.lnk"));
        return (desktop, menu);
    }

    internal static string DesktopDir(string? overridden) =>
        overridden ?? Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);

    internal static string StartMenuDir(string? overridden) =>
        overridden ?? Environment.GetFolderPath(Environment.SpecialFolder.Programs);

    // Через COM-обёртку WScript.Shell (позднее связывание, без interop-сборки)
    private void CreateShortcut(string path, string targetExe, string workingDir, string arguments = "")
    {
        try
        {
            var existed = File.Exists(path);
            var shellType = Type.GetTypeFromCLSID(new Guid("72C24DD5-D70A-438B-8A42-98424B88AFB8"))!;
            dynamic? shell = Activator.CreateInstance(shellType);
            if (shell == null) return;

            var shortcut = shell.CreateShortcut(path);
            try
            {
                shortcut.TargetPath = targetExe;
                shortcut.WorkingDirectory = workingDir;
                shortcut.Arguments = arguments;
                shortcut.IconLocation = $"{targetExe},0";
                shortcut.Description = "Editor Helper — creative workspace";
                shortcut.Save();
                if (!existed) _createdShortcuts.Add(path);
            }
            finally
            {
                shortcut.Close();
            }
        }
        catch
        {
            // Ярлык не критичен: приложение установлено, запустить его можно из папки
        }
    }

    // ------------------------------------------------------------ Реестр

    // HKCU: работает без прав администратора
    private void RegisterUninstall(string target, string version)
    {
        var sizeKb = 0L;
        try
        {
            sizeKb = Directory.EnumerateFiles(target, "*", SearchOption.AllDirectories)
                .Sum(f => new FileInfo(f).Length) / 1024;
        }
        catch { /* размер не критичен */ }

        using var key = Registry.CurrentUser.CreateSubKey(_o.RegistryKeyPath)
                        ?? throw new InvalidOperationException("Не удалось создать запись в реестре.");

        key.SetValue("DisplayName", $"{AppName} {version}");
        key.SetValue("DisplayVersion", version);
        key.SetValue("DisplayIcon", Path.Combine(target, "EditorHelper.exe") + ",0");
        key.SetValue("InstallLocation", target);
        key.SetValue("Publisher", Publisher);
        key.SetValue("UninstallString", $"\"{Path.Combine(target, "uninstall", "EditorHelperSetup.exe")}\" --uninstall");
        key.SetValue("EstimatedSize", sizeKb, RegistryValueKind.DWord);
        key.SetValue("NoModify", 1, RegistryValueKind.DWord);
        key.SetValue("NoRepair", 1, RegistryValueKind.DWord);
    }

    // После отката запись в «Программах и компонентах» должна снова описывать прежнюю версию
    private void UndoRegistration(ExistingInstall? before)
    {
        try
        {
            if (before != null)
                RegisterUninstall(before.InstallFolder, before.Version);
            else
                Registry.CurrentUser.DeleteSubKey(_o.RegistryKeyPath, throwOnMissingSubKey: false);
        }
        catch { /* запись в реестре не критична для работоспособности приложения */ }

        foreach (var shortcut in _createdShortcuts)
        {
            try { File.Delete(shortcut); } catch { }
        }
        _createdShortcuts.Clear();
    }

    /// <summary>Поиск существующей установки по записи в реестре.</summary>
    public ExistingInstall? FindExistingInstall()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(_o.RegistryKeyPath);
            if (key?.GetValue("InstallLocation") is not string folder || !Directory.Exists(folder))
                return null;

            var version = key.GetValue("DisplayVersion") as string ?? "";
            return new ExistingInstall(folder, version, !string.IsNullOrEmpty(version) && version != ProductVersion);
        }
        catch
        {
            return null;
        }
    }

    // ------------------------------------------------------------ Утилиты

    private static void Report(IProgress<InstallProgress> progress, int percent, string? stage, string? file) =>
        progress.Report(new InstallProgress { Percent = percent, StageText = stage, FileText = file });

    private static bool IsWritable(string folder, bool createIfMissing)
    {
        try
        {
            if (!Directory.Exists(folder))
            {
                // Проверка свойства DefaultInstallFolder не должна оставлять за собой папки
                if (!createIfMissing)
                    return IsWritable(Path.GetDirectoryName(folder) ?? folder, false);
                Directory.CreateDirectory(folder);
            }
            var probe = Path.Combine(folder, ".write-probe-" + Guid.NewGuid().ToString("N"));
            File.WriteAllText(probe, "probe");
            File.Delete(probe);
            return true;
        }
        catch
        {
            return false;
        }
    }

    private static void CopyDirectory(string source, string target)
    {
        foreach (var dir in Directory.EnumerateDirectories(source, "*", SearchOption.AllDirectories))
            Directory.CreateDirectory(Path.Combine(target, Path.GetRelativePath(source, dir)));
        foreach (var file in Directory.EnumerateFiles(source, "*", SearchOption.AllDirectories))
            File.Copy(file, Path.Combine(target, Path.GetRelativePath(source, file)), overwrite: true);
    }

    // Антивирус или кэш Windows иногда держат файл долю секунды: одна повторная попытка
    private static void CopyWithRetry(string source, string destination)
    {
        for (var attempt = 1; ; attempt++)
        {
            try
            {
                File.Copy(source, destination, overwrite: true);
                return;
            }
            catch (IOException) when (attempt < 3)
            {
                Thread.Sleep(400);
            }
        }
    }

    /// <summary>
    /// Закрывает запущенное приложение из этой папки. Сначала просит закрыться
    /// (оно сохранит состояние), и только потом завершает принудительно.
    /// false: процесс остался жив, заменять файлы нельзя.
    /// </summary>
    private static bool CloseRunningApp(string targetFolder)
    {
        var exe = Path.Combine(targetFolder, "EditorHelper.exe");
        if (!File.Exists(exe)) return true;

        var allClosed = true;
        foreach (var process in System.Diagnostics.Process.GetProcessesByName("EditorHelper"))
        {
            try
            {
                if (!string.Equals(process.MainModule?.FileName, exe, StringComparison.OrdinalIgnoreCase))
                    continue;
            }
            catch
            {
                continue;
            }

            try
            {
                process.CloseMainWindow();
                if (!process.WaitForExit(5000))
                {
                    process.Kill();
                    if (!process.WaitForExit(5000)) allClosed = false;
                }
            }
            catch (InvalidOperationException)
            {
                // Процесс уже завершился между вызовами
            }
            catch
            {
                allClosed = false;
            }
        }
        return allClosed;
    }

    internal static void TryDeleteDirectory(string path)
    {
        try
        {
            if (Directory.Exists(path)) Directory.Delete(path, recursive: true);
        }
        catch
        {
            // Временную папку почистит Windows, на установку это не влияет
        }
    }
}

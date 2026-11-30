using System.IO;
using System.Net.Http;
using EditorHelper.Models;

namespace EditorHelper.Services.Install;

/// <summary>Что делает задача: установка программы из поста или обычное скачивание файла ресурса.</summary>
public enum InstallJobKind { Package, Download }

/// <summary>
/// Действия, для которых нужен пользователь. Реализует главное окно: диалоги открываются
/// поверх него, даже если страница карточки уже закрыта или окно свёрнуто.
/// </summary>
public interface IInstallInteraction
{
    Task<string?> ChooseInstallerAsync(InstallJob job, IReadOnlyList<string> candidates, string root);
    Task<bool> ConfirmLaunchAsync(InstallJob job, LaunchRequest request);
}

/// <summary>
/// Одна задача установки или скачивания. Живёт в <see cref="InstallManager"/>, а не в странице
/// интерфейса: переход в другой раздел или закрытие карточки её не прерывает.
/// </summary>
public sealed class InstallJob
{
    internal InstallJob(Resource resource, InstallJobKind kind)
    {
        Resource = resource;
        Kind = kind;
        Status = new InstallStatus(InstallStage.Preparing, kind == InstallJobKind.Package ? "Подготовка" : "Подготовка к скачиванию");
    }

    public Resource Resource { get; }
    public string ResourceId => Resource.Id;
    public InstallJobKind Kind { get; }

    /// <summary>Последнее состояние — по нему страница, вернувшись, сразу рисует актуальный прогресс.</summary>
    public InstallStatus Status { get; internal set; }

    public bool IsRunning { get; internal set; } = true;

    /// <summary>Задача ждёт решения пользователя (выбор или подтверждение запуска установщика).</summary>
    public bool WaitingForUser { get; internal set; }

    public InstallOutcome? Outcome { get; internal set; }

    /// <summary>Для скачивания: путь к готовому файлу.</summary>
    public string? DownloadedPath { get; internal set; }

    public bool CancelRequested => Cancellation.IsCancellationRequested;

    internal CancellationTokenSource Cancellation { get; } = new();
    internal Task Completion { get; set; } = Task.CompletedTask;
}

/// <summary>
/// Глобальный менеджер установок и скачиваний. Владеет жизненным циклом задач: страницы
/// лишь подписываются на изменения и отписываются, уходя с экрана (отписка ничего не отменяет).
/// На одну карточку — одна активная задача: повторное нажатие возвращает уже идущую.
/// События приходят в контексте синхронизации, в котором создан менеджер (UI-поток приложения).
/// </summary>
public sealed class InstallManager
{
    /// <summary>Менеджер приложения; создаётся главным окном.</summary>
    public static InstallManager? Current { get; set; }

    private readonly object _gate = new();
    private readonly Dictionary<string, InstallJob> _jobs = new(StringComparer.OrdinalIgnoreCase);
    private readonly SynchronizationContext? _context;
    private readonly HttpClient _http;
    private readonly string? _installRoot;

    /// <param name="context">Куда доставлять события; по умолчанию — текущий контекст (UI-поток).</param>
    public InstallManager(HttpClient? http = null, string? installRoot = null, SynchronizationContext? context = null)
    {
        _context = context ?? SynchronizationContext.Current;
        _http = http ?? new HttpClient { Timeout = Timeout.InfiniteTimeSpan };
        _installRoot = installRoot;
    }

    public IInstallInteraction? Interaction { get; set; }

    /// <summary>Любое изменение задачи: прогресс, ожидание пользователя, завершение.</summary>
    public event Action<InstallJob>? JobChanged;

    /// <summary>Задача завершилась (успех, ошибка или отмена).</summary>
    public event Action<InstallJob>? JobFinished;

    /// <summary>Задаче нужно действие пользователя (окно может быть свёрнуто).</summary>
    public event Action<InstallJob>? ActionRequired;

    /// <summary>Подмена запуска установщика и ожидания программы — только для тестов.</summary>
    internal Func<string, Func<bool>, Action<string>, CancellationToken, Task<int?>>? RunInstallerOverride { get; set; }
    internal TimeSpan? DetectionGraceOverride { get; set; }
    internal Func<string, SignatureInfo>? SignatureOverride { get; set; }

    /// <summary>Файлы версии уже скачаны: кнопка страницы предлагает сразу запустить установщик.</summary>
    public bool HasDownloaded(Resource resource) => new PackageInstaller(_http, null, _installRoot).HasDownloaded(resource);

    private string InstallsRoot => _installRoot ?? InstallCache.InstallsRoot;

    /// <summary>Папка скачанных обновлений; тесты подменяют.</summary>
    internal string UpdatesRoot { get; set; } = InstallCache.UpdatesRoot;

    private HashSet<string> BusyFolders()
    {
        lock (_gate)
            return _jobs.Values.Where(j => j.IsRunning).Select(j => InstallCache.FolderName(j.ResourceId))
                .ToHashSet(StringComparer.OrdinalIgnoreCase);
    }

    internal string WorkFolder(Resource resource) => new PackageInstaller(_http, null, _installRoot).WorkFolder(resource);

    /// <summary>
    /// Удаляет всё скачанное для версии: программа уже стоит или пользователь нажал «Удалить
    /// установщик». Идущую установку не трогаем. Возвращает освобождённые байты.
    /// </summary>
    public long DeleteFiles(Resource resource)
    {
        if (Find(resource.Id) is { IsRunning: true }) return 0;
        return InstallCache.DeleteAt(WorkFolder(resource));
    }

    /// <summary>Сколько занимает скачанное для версии (0 — ничего не хранится).</summary>
    public long DownloadedSize(Resource resource) => InstallCache.SizeAt(WorkFolder(resource));

    /// <summary>Как часто повторять удаление, если установщик ещё держит файлы.</summary>
    internal TimeSpan CleanupRetry { get; set; } = TimeSpan.FromSeconds(30);

    /// <summary>
    /// После установки всё скачанное удаляется. Установщик, бывает, ещё работает, когда программа
    /// уже появилась в системе, и держит свои файлы — тогда пробуем снова, пока не отпустит.
    /// </summary>
    private void DeleteAfterInstall(Resource resource, InstallJob job)
    {
        var work = WorkFolder(resource);
        if (!Directory.Exists(work)) return;
        _ = Task.Run(async () =>
        {
            var deadline = DateTime.UtcNow + TimeSpan.FromMinutes(30);
            while (Directory.Exists(work) && DateTime.UtcNow < deadline)
            {
                await Task.Delay(CleanupRetry);
                // Пользователь уже запустил новую установку этой версии — её файлы не наши
                if (Find(resource.Id) is { IsRunning: true } current && !ReferenceEquals(current, job)) return;
                try { InstallCache.DeleteAt(work); } catch { }
            }
        });
    }

    /// <summary>Убирает давно не нужные установщики. Возвращает освобождённые байты.</summary>
    public long SweepCache() => InstallCache.Sweep(InstallsRoot, UpdatesRoot, DateTime.UtcNow, BusyFolders());

    /// <summary>Сколько занимают скачанные установщики.</summary>
    public long CacheSize() => InstallCache.Size(InstallsRoot, UpdatesRoot);

    /// <summary>Удаляет все скачанные установщики, кроме идущих установок.</summary>
    public long ClearCache() => InstallCache.Clear(InstallsRoot, UpdatesRoot, DateTime.UtcNow, BusyFolders());

    public InstallJob? Find(string resourceId)
    {
        lock (_gate) return _jobs.TryGetValue(resourceId, out var job) ? job : null;
    }

    public IReadOnlyList<InstallJob> ActiveJobs
    {
        get { lock (_gate) return _jobs.Values.Where(j => j.IsRunning).ToList(); }
    }

    public bool HasActiveJobs => ActiveJobs.Count > 0;

    /// <summary>
    /// Ставит программу из поста. Если для карточки уже идёт задача — возвращает её,
    /// вторая установка не запускается.
    /// </summary>
    public InstallJob StartPackage(Resource resource, Action<HttpRequestMessage> authorize)
    {
        if (resource.Package is not { Files.Count: > 0 })
            throw new InvalidOperationException("У карточки нет пакета установки.");

        return Start(resource, InstallJobKind.Package, async job =>
        {
            var installer = new PackageInstaller(_http, authorize, _installRoot)
            {
                ChooseInstaller = candidates => AskAsync(job, () =>
                    Interaction?.ChooseInstallerAsync(job, candidates, Path.Combine(new PackageInstaller(_http, authorize, _installRoot).WorkFolder(resource), "extract"))
                    ?? Task.FromResult<string?>(null)),
                ConfirmLaunch = request => AskAsync(job, () =>
                    Interaction?.ConfirmLaunchAsync(job, request) ?? Task.FromResult(false)),
                RunInstaller = RunInstallerOverride ?? PackageInstaller.DefaultRun,
                CheckSignature = SignatureOverride ?? InstallerSignature.Check,
                DetectionGrace = DetectionGraceOverride ?? TimeSpan.FromSeconds(15)
            };
            var outcome = await installer.InstallAsync(resource, new Reporter(this, job), job.Cancellation.Token);
            if (outcome.Installed) DeleteAfterInstall(resource, job);
            return outcome;
        });
    }

    /// <summary>Обычное скачивание файла ресурса (скрипт, плагин) в папку загрузок.</summary>
    public InstallJob StartDownload(Resource resource, DownloadService service, bool overwrite, Action<string>? onDownloaded = null)
    {
        return Start(resource, InstallJobKind.Download, async job =>
        {
            var reporter = new Reporter(this, job);
            reporter.Report(new InstallStatus(InstallStage.Downloading, "Скачивание", null));
            var progress = new Callback<DownloadProgress>(p => reporter.Report(new InstallStatus(
                InstallStage.Downloading,
                p.TotalBytes > 0 ? $"Скачивание — {p.Percent}%" : "Скачивание",
                p.TotalBytes > 0 ? p.Percent : null,
                p.TotalBytes > 0 ? $"{Ui.Format.FileSize(p.ReceivedBytes)} из {Ui.Format.FileSize(p.TotalBytes)}" : null)));
            try
            {
                var result = await service.DownloadResourceAsync(resource, overwrite, progress, job.Cancellation.Token);
                job.DownloadedPath = result.FilePath;
                if (onDownloaded != null) Post(() => onDownloaded(result.FilePath));
                var text = result.Checksum == ChecksumStatus.Verified ? "Скачано, контрольная сумма совпала" : "Скачано";
                reporter.Report(new InstallStatus(InstallStage.Installed, text, 100, Path.GetFileName(result.FilePath)));
                return new InstallOutcome(true, text);
            }
            catch (OperationCanceledException)
            {
                reporter.Report(new InstallStatus(InstallStage.Cancelled, "Скачивание отменено"));
                return new InstallOutcome(false, "Скачивание отменено.");
            }
            catch (Exception ex) when (ex is not OperationCanceledException)
            {
                var message = "Не удалось скачать: " + ex.Message;
                reporter.Report(new InstallStatus(InstallStage.Failed, message));
                return new InstallOutcome(false, message);
            }
        });
    }

    /// <summary>Отмена задачи карточки. Пока работает установщик Windows, отмена лишь прекращает ожидание.</summary>
    public void Cancel(string resourceId)
    {
        var job = Find(resourceId);
        if (job is { IsRunning: true }) job.Cancellation.Cancel();
    }

    /// <summary>Отменяет все задачи (выход из приложения) и ждёт их завершения не дольше timeout.</summary>
    public void CancelAll(TimeSpan timeout)
    {
        var running = ActiveJobs;
        foreach (var job in running) job.Cancellation.Cancel();
        try { Task.WaitAll(running.Select(j => j.Completion).ToArray(), timeout); }
        catch { /* задачи сами сообщают об отмене */ }
    }

    /// <summary>Убирает завершённую задачу, чтобы страница показала исходное состояние.</summary>
    public void Forget(string resourceId)
    {
        lock (_gate)
        {
            if (_jobs.TryGetValue(resourceId, out var job) && !job.IsRunning) _jobs.Remove(resourceId);
        }
    }

    private InstallJob Start(Resource resource, InstallJobKind kind, Func<InstallJob, Task<InstallOutcome>> work)
    {
        InstallJob job;
        lock (_gate)
        {
            if (_jobs.TryGetValue(resource.Id, out var existing) && existing.IsRunning) return existing;
            job = new InstallJob(resource, kind);
            _jobs[resource.Id] = job;
        }

        Raise(JobChanged, job);
        job.Completion = Task.Run(async () =>
        {
            InstallOutcome outcome;
            try { outcome = await work(job); }
            catch (Exception ex)
            {
                // Непредвиденная ошибка не должна оставлять задачу «вечно идущей»
                outcome = new InstallOutcome(false, "Ошибка: " + ex.Message);
                job.Status = new InstallStatus(InstallStage.Failed, outcome.Message);
            }
            job.Outcome = outcome;
            job.WaitingForUser = false;
            job.IsRunning = false;
            Raise(JobChanged, job);
            Raise(JobFinished, job);
        });
        return job;
    }

    private async Task<T> AskAsync<T>(InstallJob job, Func<Task<T>> ask)
    {
        job.WaitingForUser = true;
        Raise(JobChanged, job);
        Raise(ActionRequired, job);
        try
        {
            // Диалог открывается в UI-потоке, установка ждёт ответа в фоне
            if (_context == null) return await ask();
            var answer = new TaskCompletionSource<T>(TaskCreationOptions.RunContinuationsAsynchronously);
            _context.Post(async _ =>
            {
                try { answer.SetResult(await ask()); }
                catch (Exception ex) { answer.SetException(ex); }
            }, null);
            return await answer.Task;
        }
        finally
        {
            job.WaitingForUser = false;
            Raise(JobChanged, job);
        }
    }

    /// <summary>Выполнить в UI-потоке (сервисы интерфейса не потокобезопасны).</summary>
    private void Post(Action action)
    {
        if (_context == null) action();
        else _context.Post(_ => action(), null);
    }

    private void Raise(Action<InstallJob>? handler, InstallJob job)
    {
        if (handler == null) return;
        if (_context == null) handler(job);
        else _context.Post(_ => handler(job), null);
    }

    /// <summary>Прогресс установщика → состояние задачи и событие для подписчиков.</summary>
    private sealed class Reporter(InstallManager owner, InstallJob job) : IProgress<InstallStatus>
    {
        public void Report(InstallStatus value)
        {
            job.Status = value;
            owner.Raise(owner.JobChanged, job);
        }
    }

    /// <summary>Синхронный IProgress: Progress&lt;T&gt; переносит вызов в контекст создателя, а здесь он не нужен.</summary>
    private sealed class Callback<T>(Action<T> action) : IProgress<T>
    {
        public void Report(T value) => action(value);
    }
}

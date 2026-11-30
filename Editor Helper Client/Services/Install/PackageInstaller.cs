using System.IO;
using System.Net.Http;
using System.Text.Json;
using EditorHelper.Models;
using EditorHelper.Shared;

namespace EditorHelper.Services.Install;

public enum InstallStage
{
    Preparing, Downloading, Verifying, Extracting, Launching, Waiting, Checking, Installed, Failed, Cancelled
}

/// <summary>
/// Состояние для интерфейса. Percent == null — неопределённый индикатор (процент неизвестен).
/// </summary>
public sealed record InstallStatus(InstallStage Stage, string Text, double? Percent = null, string? Detail = null);

/// <summary>Что спросить у пользователя перед запуском установщика.</summary>
public sealed record LaunchRequest(string Installer, string DisplayName, SignatureInfo Signature);

public sealed record InstallOutcome(bool Installed, string Message, DetectionResult? Detection = null);

/// <summary>
/// Установка из поста Telegram целиком: скачивание → проверка → распаковка → выбор и запуск
/// установщика → ожидание → проверка, что программа действительно установлена.
/// Всё лежит в %LOCALAPPDATA%\EditorHelper\installs\&lt;id&gt;: при ошибке или отмене повторный
/// запуск продолжит с того же места (скачанные части и готовая распаковка не теряются),
/// после успешной установки папка удаляется. Пользовательские файлы вне неё не трогаются.
/// </summary>
internal sealed class PackageInstaller
{
    private readonly PackageDownloader _downloader;
    private readonly string _root;

    /// <summary>Выбор установщика, если кандидатов несколько. Null — пользователь отказался.</summary>
    public Func<IReadOnlyList<string>, Task<string?>>? ChooseInstaller { get; init; }

    /// <summary>
    /// Подтверждение запуска установщика с недействительной подписью. False — не запускать.
    /// Неподписанный или подписанный установщик запускается сразу.
    /// </summary>
    public Func<LaunchRequest, Task<bool>>? ConfirmLaunch { get; init; }

    internal Func<string, SignatureInfo> CheckSignature { get; init; } = InstallerSignature.Check;

    /// <summary>Запуск и ожидание установщика; тесты подменяют, чтобы не запускать настоящие программы.</summary>
    internal Func<string, Func<bool>, Action<string>, CancellationToken, Task<int?>> RunInstaller { get; init; } = DefaultRun;

    /// <summary>Сколько ждать появления программы после закрытия установщика.</summary>
    internal TimeSpan DetectionGrace { get; init; } = TimeSpan.FromSeconds(15);

    public PackageInstaller(HttpClient http, Action<HttpRequestMessage>? authorize, string? root = null)
    {
        _downloader = new PackageDownloader(http, authorize);
        _root = root ?? Path.Combine(AppPaths.UserDataFolder, "installs");
    }

    public string WorkFolder(Resource resource) => Path.Combine(_root, PackageDownloader.SafeName(resource.Id));

    /// <summary>
    /// Все файлы пакета уже скачаны (прошлая установка не дошла до конца): повторный запуск
    /// сразу откроет установщик, без скачивания.
    /// </summary>
    public bool HasDownloaded(Resource resource)
    {
        if (resource.Package is not { Files.Count: > 0 } package) return false;
        try
        {
            var work = WorkFolder(resource);
            var stamp = Path.Combine(work, "package.json");
            if (!File.Exists(stamp) || JsonSerializer.Deserialize<string>(File.ReadAllText(stamp)) != Fingerprint(package)) return false;
            return package.Files.All(f =>
            {
                var path = Path.Combine(work, "download", PackageDownloader.SafeName(f.Name));
                return File.Exists(path) && new FileInfo(path).Length == f.SizeBytes;
            });
        }
        catch { return false; }
    }

    private static string Fingerprint(ResourcePackage package) => string.Join("|", package.Files.Select(f => f.Name + ":" + f.SizeBytes));

    public async Task<InstallOutcome> InstallAsync(Resource resource, IProgress<InstallStatus> progress, CancellationToken ct)
    {
        var package = resource.Package ?? throw new InvalidOperationException("У карточки нет пакета установки.");
        var work = WorkFolder(resource);
        var downloads = Path.Combine(work, "download");
        var extracted = Path.Combine(work, "extract");

        try
        {
            progress.Report(new InstallStatus(InstallStage.Preparing, "Подготовка"));

            var plan = PackagePlanner.Plan(package.Files.Select(f => f.Name), package.Mode, package.InstallerPath);
            if (!plan.IsComplete) return Fail(progress, plan.Problem ?? "Пакет не поддерживается.");

            // Пакет на сервере поменялся (другие файлы): старые скачанные части не годятся
            ResetIfChanged(work, Fingerprint(package));

            // ---------- скачивание
            var download = new Progress<PackageDownloadProgress>(p =>
            {
                var percent = p.TotalSize > 0 ? 100.0 * p.TotalBytes / p.TotalSize : (double?)null;
                var text = p.FileCount > 1
                    ? $"Скачивание части {p.FileIndex + 1} из {p.FileCount} — {percent:0}%"
                    : $"Скачивание — {percent:0}%";
                var detail = $"{Ui.Format.FileSize(p.TotalBytes)} из {Ui.Format.FileSize(p.TotalSize)}" +
                             (p.BytesPerSecond > 0 ? $" · {Ui.Format.FileSize((long)p.BytesPerSecond)}/с" : "");
                progress.Report(new InstallStatus(InstallStage.Downloading, text, percent, detail));
            });
            await _downloader.DownloadAllAsync(package.Files, downloads, download, ct);

            // ---------- проверка
            progress.Report(new InstallStatus(InstallStage.Verifying, "Проверка файлов"));
            foreach (var file in package.Files)
            {
                var path = Path.Combine(downloads, PackageDownloader.SafeName(file.Name));
                if (!File.Exists(path) || new FileInfo(path).Length != file.SizeBytes)
                    return Fail(progress, $"Файл «{file.Name}» скачан не полностью. Повторите установку.");
            }

            // ---------- распаковка (или сразу установщик)
            string? installer;
            if (plan.Scenario == PackageScenario.SingleInstaller)
            {
                installer = Path.Combine(downloads, PackageDownloader.SafeName(plan.Installer!));
            }
            else
            {
                var marker = Path.Combine(extracted, ".complete");
                if (!File.Exists(marker))
                {
                    if (Directory.Exists(extracted)) Directory.Delete(extracted, true); // недораспакованное начинаем заново
                    var separate = plan.Archives.Count > 1;
                    for (var i = 0; i < plan.Archives.Count; i++)
                    {
                        var set = plan.Archives[i];
                        var destination = separate ? Path.Combine(extracted, PackageDownloader.SafeName(set.BaseName)) : extracted;
                        var count = plan.Archives.Count;
                        var extract = new Progress<ExtractProgress>(p =>
                        {
                            double? percent = p.TotalBytes > 0 ? 100.0 * p.Bytes / p.TotalBytes : null;
                            var text = count > 1 ? $"Распаковка архива {p.ArchiveIndex + 1} из {count}" : "Распаковка";
                            progress.Report(new InstallStatus(InstallStage.Extracting, percent is { } v ? $"{text} — {v:0}%" : text, percent));
                        });
                        progress.Report(new InstallStatus(InstallStage.Extracting, count > 1 ? $"Распаковка архива {i + 1} из {count}" : "Распаковка"));
                        await Task.Run(() => ArchiveExtractor.Extract(set, downloads, destination, i, count, extract, ct), ct);
                    }
                    await File.WriteAllTextAsync(marker, DateTime.UtcNow.ToString("O"), ct);
                }

                var search = InstallerLocator.Find(extracted, package.InstallerPath);
                installer = search.Installer;
                if (installer == null)
                {
                    if (search.NeedsChoice && ChooseInstaller != null)
                        installer = await ChooseInstaller(search.Candidates);
                    if (installer == null)
                        return Fail(progress, search.Problem ?? "Установщик не выбран.");
                    // Выбрать можно только из найденного внутри распакованной папки
                    if (!search.Candidates.Contains(installer, StringComparer.OrdinalIgnoreCase))
                        return Fail(progress, "Выбран файл вне распакованного архива.");
                }
            }

            // ---------- запуск: установщик открывается сам, без лишних вопросов. Спрашиваем только
            // про файл с испорченной подписью (его могли подменить)
            var signature = CheckSignature(installer);
            if (signature.State == SignatureState.Invalid && ConfirmLaunch != null &&
                !await ConfirmLaunch(new LaunchRequest(installer, Path.GetFileName(installer), signature)))
            {
                progress.Report(new InstallStatus(InstallStage.Cancelled, "Установщик не запущен. Файлы сохранены: его можно запустить снова."));
                return new InstallOutcome(false, "Установщик не запущен.");
            }

            // Признаков в карточке нет — запоминаем, что было в «Установленных приложениях»,
            // чтобы после установщика найти добавленную им запись
            var explicitRules = package.Detection.HasRules;
            var before = explicitRules ? null : ProgramDetection.Snapshot();
            DetectionResult Check() => ProgramDetection.Detect(resource, fresh: true);

            progress.Report(new InstallStatus(InstallStage.Launching, "Запуск установщика"));
            var exitCode = await RunInstaller(installer, () => Check().State == InstallState.Installed,
                text => progress.Report(new InstallStatus(InstallStage.Waiting, text)), ct);

            // ---------- проверка установки
            progress.Report(new InstallStatus(InstallStage.Checking, "Проверка установки"));
            var detection = Check();
            var deadline = DateTime.UtcNow + DetectionGrace;
            while (detection.State != InstallState.Installed && DateTime.UtcNow < deadline)
            {
                if (before != null && ProgramDetection.PickNewEntry(resource, before, ProgramDetection.Snapshot()) is { } added)
                {
                    ProgramDetection.Remember(resource.Id, added);
                    detection = Check();
                    if (detection.State == InstallState.Installed) break;
                }
                await Task.Delay(1000, ct);
                detection = Check();
            }

            if (detection.State != InstallState.Installed)
            {
                var reason = exitCode is { } code and not 0 ? $" (код выхода {code})" : "";
                return Fail(progress, explicitRules
                    ? $"Ошибка установки: установщик закрылся{reason}, но программа не найдена. Возможно, установка прервана. Скачанные файлы сохранены для повтора."
                    : $"Установщик закрылся{reason}, но программа не появилась в «Установленных приложениях» Windows. Если установка прервалась, запустите установщик снова.");
            }

            progress.Report(new InstallStatus(InstallStage.Installed, "Установлено", 100, detection.Evidence));
            Cleanup(work);
            return new InstallOutcome(true, "Установлено", detection);
        }
        catch (OperationCanceledException)
        {
            progress.Report(new InstallStatus(InstallStage.Cancelled, "Отменено. Скачанное сохранено: повторный запуск продолжит с места остановки."));
            return new InstallOutcome(false, "Отменено.");
        }
        catch (Exception ex) when (ex is PackageDownloadException or ArchiveException or InstallerLaunchException)
        {
            return Fail(progress, ex.Message);
        }
        catch (IOException ex)
        {
            return Fail(progress, "Ошибка диска: " + ex.Message);
        }
        catch (UnauthorizedAccessException ex)
        {
            return Fail(progress, "Нет доступа к файлам: " + ex.Message);
        }
    }

    private static InstallOutcome Fail(IProgress<InstallStatus> progress, string message)
    {
        progress.Report(new InstallStatus(InstallStage.Failed, message));
        return new InstallOutcome(false, message);
    }

    private static void ResetIfChanged(string work, string fingerprint)
    {
        var path = Path.Combine(work, "package.json");
        try
        {
            if (File.Exists(path))
            {
                var previous = JsonSerializer.Deserialize<string>(File.ReadAllText(path));
                if (previous == fingerprint) return;
                Cleanup(work);
            }
            Directory.CreateDirectory(work);
            SafeFile.WriteAtomic(path, JsonSerializer.Serialize(fingerprint));
        }
        catch (IOException) { /* не смогли записать отпечаток: качаем как есть */ }
    }

    /// <summary>Удаляет только рабочую папку установки этой карточки.</summary>
    internal static void Cleanup(string work)
    {
        try { if (Directory.Exists(work)) Directory.Delete(work, recursive: true); }
        catch { /* установщик ещё держит файл: удалится при следующей установке */ }
    }

    internal static async Task<int?> DefaultRun(string installer, Func<bool> installed, Action<string> status, CancellationToken ct)
    {
        using var process = InstallerRunner.Start(installer);
        status("Ожидание завершения установки");
        return await InstallerRunner.WaitAsync(process, installed, status, ct);
    }
}

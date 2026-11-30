using System.Net.Http.Headers;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Storage;
using EditorHelper.Server.Telegram;
using EditorHelper.Shared;

namespace EditorHelper.Server.Api;

/// <summary>
/// Установка из поста Telegram: проверка ссылки в админке и отдача файлов поста клиенту.
/// Файл идёт из Telegram кусками и сразу уходит клиенту, на диск сервера не ложится.
/// Поддерживается Range, поэтому оборванная загрузка многогигабайтного тома докачивается
/// с места обрыва. Скачивать может только вошедший пользователь: файлы большие, и без
/// входа сервер раздавал бы их кому угодно.
/// </summary>
public static class PackageEndpoints
{
    public static void MapPackageEndpoints(this WebApplication app)
    {
        // Основной пакет — прежний адрес (его знают старые версии приложения); любой пакет — по его Id
        app.MapGet("/api/v1/resources/{id}/files/{index:int}", (HttpContext context, string id, int index, CatalogRepository repository,
                IdentityStore identity, ITelegramPostStore store, ILogger<ResourceRecord> logger, CancellationToken ct) =>
            ServeFileAsync(context, id, null, index, repository, identity, store, logger, ct));
        app.MapGet("/api/v1/resources/{id}/packages/{packageId}/files/{index:int}", ServeFileAsync);

        var admin = app.MapGroup("/admin/api");
        admin.AddEndpointFilter((context, next) =>
            AuthEndpoints.RequireRoleAsync(context, next, null, UserRole.Owner));

        admin.MapPost("/telegram/resolve-post", async Task<IResult> (PackageInput input, ITelegramPostStore store, CancellationToken ct) =>
        {
            var link = TelegramPostLink.Parse(input.PostUrl);
            if (link == null)
                return Results.UnprocessableEntity(new { message = "Ссылка не похожа на пост Telegram: жду https://t.me/c/<канал>/<пост> или https://t.me/<имя>/<пост>." });
            try
            {
                var files = await store.ReadPostAsync(link, ct);
                return Results.Json(Describe(files, input.Mode, input.InstallerPath));
            }
            catch (TelegramPostException ex)
            {
                return Results.Json(new { message = ex.Message }, statusCode: 502);
            }
        });
    }

    /// <summary>Что получилось из поста: файлы и сценарий установки (для админки).</summary>
    internal static object Describe(IReadOnlyList<PackageFile> files, string? mode, string? installerPath = null)
    {
        var plan = PackagePlanner.Plan(files.Select(f => f.Name), mode ?? "auto", installerPath);
        return new
        {
            files = files.Select(f => new { name = f.Name, sizeBytes = f.SizeBytes }),
            scenario = plan.Scenario.ToString(),
            archives = plan.Archives.Select(a => new { a.BaseName, a.FirstVolume, volumes = a.Volumes.Count, a.IsMultiVolume, a.Missing }),
            installer = plan.Installer,
            ignored = plan.Ignored,
            problem = plan.Problem
        };
    }

    /// <summary>
    /// Применяет настройки пакета из формы карточки. Пост перечитывается, если ссылка
    /// новая или список файлов пуст. Ошибка чтения поста не мешает сохранить черновик,
    /// но публикация без файлов невозможна (см. Endpoints.TryPublishAsync).
    /// </summary>
    internal static async Task<string?> ApplyAsync(ResourceRecord record, PackageInput? input, ITelegramPostStore store, CancellationToken ct)
    {
        if (input == null) return null;
        if (string.IsNullOrWhiteSpace(input.PostUrl))
        {
            // Основной пакет убран: его место занимает следующая версия, если она есть
            record.Package = record.ExtraPackages.FirstOrDefault();
            if (record.ExtraPackages.Count > 0) record.ExtraPackages.RemoveAt(0);
            return null;
        }

        var (package, error) = await BuildAsync(record.Package, input, store, ct);
        if (error != null) return error;
        // Старая админка не знает о версиях пакета: версия, заданная раньше, не стирается
        if (input.Version == null) package!.Version = record.Package?.Version;
        record.Package = package;
        EnsureIds(record);
        UpdateFileSummary(record);
        return null;
    }

    /// <summary>
    /// Все версии и способы установки из формы: первый пакет — основной, остальные —
    /// дополнительные. Пакет узнаётся по Id: файлы неизменённой версии не перечитываются.
    /// Пустой список убирает установку из поста целиком.
    /// </summary>
    internal static async Task<string?> ApplyAllAsync(ResourceRecord record, List<PackageInput> inputs, ITelegramPostStore store, CancellationToken ct)
    {
        var existing = record.AllPackages().ToList();
        var filled = inputs.Where(i => !string.IsNullOrWhiteSpace(i.PostUrl)).ToList();
        if (filled.Count > 20) return "Не больше 20 версий в одной карточке.";

        var built = new List<InstallPackage>();
        foreach (var input in filled)
        {
            var match = string.IsNullOrWhiteSpace(input.Id) ? null : existing.FirstOrDefault(p => p.Id == input.Id);
            var (package, error) = await BuildAsync(match, input, store, ct);
            if (error != null)
                return filled.Count > 1 ? $"Версия {DescribeVersion(input.Version, built.Count + 1)}: {error}" : error;

            var twin = built.FirstOrDefault(p => SameVersion(p.Version, package!.Version) && p.Mode == package!.Mode);
            if (twin != null)
                return $"Версия {DescribeVersion(package!.Version, built.Count + 1)} с этим способом установки указана дважды.";
            built.Add(package!);
        }

        record.Package = built.FirstOrDefault();
        record.ExtraPackages = built.Skip(1).ToList();
        EnsureIds(record);
        UpdateFileSummary(record);
        return null;
    }

    private static string DescribeVersion(string? version, int number) =>
        string.IsNullOrWhiteSpace(version) ? $"№{number}" : version.Trim();

    private static bool SameVersion(string? a, string? b) =>
        string.Equals((a ?? "").Trim(), (b ?? "").Trim(), StringComparison.OrdinalIgnoreCase);

    // Идентификатор назначается один раз и дальше не меняется: по нему приложение докачивает файлы
    private static void EnsureIds(ResourceRecord record)
    {
        var used = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var package in record.AllPackages())
        {
            if (string.IsNullOrWhiteSpace(package.Id) || !used.Add(package.Id))
            {
                do package.Id = Guid.NewGuid().ToString("N")[..8]; while (!used.Add(package.Id));
            }
        }
    }

    private static void UpdateFileSummary(ResourceRecord record)
    {
        if (record.Package is not { Files.Count: > 0 } primary) return;
        record.FileName = primary.Files.Count == 1 ? primary.Files[0].Name : record.FileName;
        record.FileSize = primary.Files.Sum(f => f.SizeBytes);
    }

    /// <summary>
    /// Пакет из формы: проверка полей, затем копия прежнего пакета с новыми настройками.
    /// Прежний объект не меняется — при ошибке карточка остаётся как была.
    /// </summary>
    private static async Task<(InstallPackage? Package, string? Error)> BuildAsync(
        InstallPackage? previous, PackageInput input, ITelegramPostStore store, CancellationToken ct)
    {
        var link = TelegramPostLink.Parse(input.PostUrl!);
        if (link == null) return (null, "Ссылка на пост Telegram не распознана: жду https://t.me/c/<канал>/<пост> или https://t.me/<имя>/<пост>.");

        var mode = (input.Mode ?? "auto").Trim().ToLowerInvariant();
        if (mode is not ("auto" or "exe" or "rar")) return (null, "Тип установки: auto, exe или rar.");

        string? installerPath = null;
        if (!string.IsNullOrWhiteSpace(input.InstallerPath))
        {
            installerPath = PackagePlanner.NormalizeRelativePath(input.InstallerPath);
            if (installerPath == null) return (null, "Путь установщика должен быть относительным путём внутри архива, без «..» и диска (например Setup/setup.exe).");
            if (!installerPath.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) && !installerPath.EndsWith(".msi", StringComparison.OrdinalIgnoreCase))
                return (null, "Установщик должен быть файлом .exe или .msi.");
        }

        var version = string.IsNullOrWhiteSpace(input.Version) ? null : input.Version.Trim();
        if (version is { Length: > 40 }) return (null, "Версия слишком длинная (до 40 символов).");

        var detection = Clean(input.Detection);
        var detectionError = Validate(detection);
        if (detectionError != null) return (null, detectionError);

        var postUrl = input.PostUrl!.Trim();
        var urlChanged = previous == null || !string.Equals(previous.PostUrl, postUrl, StringComparison.Ordinal);
        var package = new InstallPackage
        {
            Id = previous?.Id ?? "",
            Version = version,
            PostUrl = postUrl,
            Mode = mode,
            InstallerPath = installerPath,
            Detection = detection,
            Files = urlChanged ? new() : previous!.Files,
            ResolvedAt = previous?.ResolvedAt,
            LastError = urlChanged ? null : previous!.LastError
        };

        if (urlChanged || package.Files.Count == 0 || input.Refresh)
        {
            try
            {
                package.Files = (await store.ReadPostAsync(link, ct)).ToList();
                package.ResolvedAt = DateTime.UtcNow;
                package.LastError = null;
            }
            catch (TelegramPostException ex)
            {
                if (urlChanged) package.Files = new();
                package.LastError = ex.Message;
            }
        }
        return (package, null);
    }

    /// <summary>Готовы ли к публикации все версии карточки. Null — готовы.</summary>
    internal static string? PublishProblem(ResourceRecord record)
    {
        var packages = record.AllPackages().ToList();
        for (var i = 0; i < packages.Count; i++)
        {
            if (PublishProblem(packages[i]) is { } problem)
                return packages.Count > 1 ? $"версия {DescribeVersion(packages[i].Version, i + 1)}: {problem}" : problem;
        }
        return null;
    }

    /// <summary>Готов ли пакет к публикации. Null — готов.</summary>
    internal static string? PublishProblem(InstallPackage package)
    {
        if (package.Files.Count == 0)
            return "Файлы поста не получены" + (package.LastError != null ? ": " + package.LastError : ".");
        var plan = PackagePlanner.Plan(package.Files.Select(f => f.Name), package.Mode, package.InstallerPath);
        return plan.Problem;
    }

    private static InstallDetection Clean(InstallDetection? d) => new()
    {
        ExePath = Trim(d?.ExePath),
        UninstallName = Trim(d?.UninstallName),
        RegistryKey = Trim(d?.RegistryKey),
        RegistryValue = Trim(d?.RegistryValue),
        MinVersion = Trim(d?.MinVersion)
    };

    private static string? Trim(string? s) => string.IsNullOrWhiteSpace(s) ? null : s.Trim();

    private static string? Validate(InstallDetection d)
    {
        if (d.ExePath != null && !d.ExePath.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
            return "Проверка установки: путь к программе должен вести к .exe.";
        if (d.RegistryKey != null && !RegistryRoots.Any(r => d.RegistryKey.StartsWith(r + "\\", StringComparison.OrdinalIgnoreCase)))
            return "Ключ реестра должен начинаться с HKLM\\, HKCU\\, HKEY_LOCAL_MACHINE\\ или HKEY_CURRENT_USER\\.";
        if (d.RegistryValue != null && d.RegistryKey == null)
            return "Значение реестра задаётся вместе с ключом.";
        if (d.MinVersion != null && !Version.TryParse(d.MinVersion.Split('-')[0], out _))
            return "Минимальная версия должна быть вида 1.2 или 1.2.3.";
        return null;
    }

    private static readonly string[] RegistryRoots = { "HKLM", "HKCU", "HKEY_LOCAL_MACHINE", "HKEY_CURRENT_USER" };

    private static async Task<IResult> ServeFileAsync(
        HttpContext context, string id, string? packageId, int index, CatalogRepository repository, IdentityStore identity,
        ITelegramPostStore store, ILogger<ResourceRecord> logger, CancellationToken ct)
    {
        var session = await AuthEndpoints.CurrentSessionAsync(context, identity, ct);
        if (session == null) return Results.Json(new { message = "Войдите в аккаунт, чтобы скачивать программы." }, statusCode: 401);

        var record = await repository.FindAsync(id);
        if (record == null || record.Status != "published" || record.Package == null)
            return Results.NotFound(new { message = "Ресурс не найден." });

        var package = packageId == null
            ? record.Package
            : record.AllPackages().FirstOrDefault(p => string.Equals(p.Id, packageId, StringComparison.OrdinalIgnoreCase));
        if (package == null) return Results.NotFound(new { message = "Версия не найдена." });
        if (index < 0 || index >= package.Files.Count)
            return Results.NotFound(new { message = "Файл не найден." });

        var file = package.Files[index];
        var total = file.SizeBytes;

        long start = 0, end = total - 1;
        var ranged = false;
        if (RangeHeaderValue.TryParse(context.Request.Headers.Range.ToString(), out var range) &&
            range.Unit == "bytes" && range.Ranges.Count == 1)
        {
            var r = range.Ranges.First();
            if (r.From is { } from) { start = from; end = r.To is { } to ? Math.Min(to, total - 1) : total - 1; }
            else if (r.To is { } suffix) { start = Math.Max(0, total - suffix); }
            if (start >= total || start > end)
            {
                context.Response.Headers.ContentRange = $"bytes */{total}";
                return Results.StatusCode(416);
            }
            ranged = true;
        }

        var response = context.Response;
        response.Headers.AcceptRanges = "bytes";
        // nginx по умолчанию копит ответ во временном файле (до 1 ГБ на загрузку), если клиент
        // медленнее Telegram: для многогигабайтных файлов это забивает диск VPS
        response.Headers["X-Accel-Buffering"] = "no";
        response.ContentType = "application/octet-stream";
        response.ContentLength = end - start + 1;
        response.Headers.ContentDisposition = new ContentDispositionHeaderValue("attachment") { FileNameStar = file.Name }.ToString();
        if (ranged)
        {
            response.StatusCode = 206;
            response.Headers.ContentRange = $"bytes {start}-{end}/{total}";
        }

        try
        {
            if (start == 0) await identity.AddAuditAsync(session.User.Id, "package.download", $"{record.Id}:{file.Name}", null, ct);
            await store.CopyAsync(file, start, end - start + 1, response.Body, ct);
        }
        catch (OperationCanceledException) when (ct.IsCancellationRequested)
        {
            // Клиент отменил загрузку: не ошибка сервера
        }
        catch (TelegramPostException ex)
        {
            logger.LogWarning("Файл поста не отдан: {Message}", ex.Message);
            if (!response.HasStarted)
                return Results.Json(new { message = "Не удалось получить файл из Telegram: " + ex.Message }, statusCode: 502);
            context.Abort();
        }
        return Results.Empty;
    }
}

public class PackageInput
{
    /// <summary>Id существующего пакета карточки; пусто — новая версия.</summary>
    public string? Id { get; set; }
    public string? Version { get; set; }
    public string? PostUrl { get; set; }
    public string? Mode { get; set; }
    public string? InstallerPath { get; set; }
    public InstallDetection? Detection { get; set; }
    /// <summary>Перечитать пост, даже если ссылка не менялась (файлы в посте заменили).</summary>
    public bool Refresh { get; set; }
}

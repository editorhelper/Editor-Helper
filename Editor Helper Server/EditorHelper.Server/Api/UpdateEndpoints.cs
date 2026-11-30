using System.Net.Http.Headers;
using System.Text.Json;
using System.Text.Json.Serialization;
using EditorHelper.Server.Auth;
using EditorHelper.Shared;

namespace EditorHelper.Server.Api;

/// <summary>
/// Серверные метаданные обновлений. Клиент не ходит в GitHub API напрямую:
/// он спрашивает этот эндпоинт со своей Bearer-сессией, а сервер решает,
/// что можно показать конкретному пользователю.
///
/// Зачем так:
/// - Stable-релизы публичны и в бете-канале не нуждаются, но даже их описание
///   отдаётся отсюда — единая точка, где версии сравниваются;
/// - Beta-релизы живут в отдельном приватном репозитории (см. BetaRepository),
///   их метаданные и артефакты без авторизации не видны вообще;
/// - доступ к бете проверяется по сессии на каждый запрос: отзыв флага
///   is_beta_tester мгновенно прекращает выдачу бета-метаданных.
///
/// Загрузка установщика тоже идёт через сервер (GET /download), потому что
/// приватный артефакт GitHub требует авторизации, а токен в клиенте хранить
/// нельзя. Файл стримится серверу -> клиенту; целостность подтверждает
/// SHA-256 из метаданных, посчитанный по фактическому потоку.
/// </summary>
public static class UpdateEndpoints
{
    private static readonly HttpClient Http = new()
    {
        Timeout = TimeSpan.FromSeconds(30)
    };

    public static void MapUpdateEndpoints(this WebApplication app)
    {
        var updates = app.MapGroup("/api/v1/updates");

        // Проверка обновления. Ответ зависит от прав пользователя:
        // бета-секция присутствует только при is_beta_tester и только
        // когда клиент явно запросил бета-канал
        updates.MapGet("/check", async Task<IResult> (
            HttpContext context, IdentityStore store, ServerConfig config, CancellationToken ct) =>
        {
            var session = await AuthEndpoints.CurrentSessionAsync(context, store, ct);
            if (session == null)
                return Results.Json(new { message = "Войдите в аккаунт, чтобы проверять обновления." }, statusCode: 401);

            if (string.IsNullOrWhiteSpace(config.StableRepository))
                return Results.Json(new { message = "Обновления не настроены на сервере." }, statusCode: 503);

            var wantsBeta = string.Equals(context.Request.Query["channel"], "beta", StringComparison.OrdinalIgnoreCase)
                            && session.User.IsBetaTester;

            var (stable, beta, error) = await FetchReleasesAsync(config, includeBeta: wantsBeta, ct);
            if (error != null)
                return Results.Json(new { message = error }, statusCode: 502);

            return Results.Json(BuildResponse(session.User, stable!, beta, config));
        });

        // Загрузка установщика. Разрешение проверяется на каждый запрос по
        // сессии, поэтому отозванный доступ прерывает даже начатую серию.
        //
        // Суффикс ".sha256" у тега — запрос контрольной суммы установщика:
        // клиент скачивает артефакт <установщик>.exe.sha256 тем же маршрутом.
        // Сумма не секретна, но правило то же: только релизы, доступные
        // аккаунту, поэтому обработка идёт в этом же эндпоинте после
        // авторизации.
        updates.MapGet("/download", async Task<IResult> (
            HttpContext context, IdentityStore store, ServerConfig config, CancellationToken ct) =>
        {
            var session = await AuthEndpoints.CurrentSessionAsync(context, store, ct);
            if (session == null)
                return Results.Json(new { message = "Требуется вход в аккаунт." }, statusCode: 401);

            var channel = (context.Request.Query["channel"].FirstOrDefault() ?? "stable").Trim().ToLowerInvariant();
            if (channel is not ("stable" or "beta"))
                return Results.UnprocessableEntity(new { message = "Неизвестный канал обновлений." });

            var tag = context.Request.Query["tag"].FirstOrDefault() ?? "";
            if (string.IsNullOrWhiteSpace(tag))
                return Results.UnprocessableEntity(new { message = "Не указан тег релиза." });

            // К тегу можно добавить .sha256 или .sig: так клиент забирает сумму и
            // подпись того же релиза тем же маршрутом и с теми же проверками прав
            var artifact = Artifact.Installer;
            if (tag.EndsWith(".sha256", StringComparison.OrdinalIgnoreCase))
            {
                artifact = Artifact.Checksum;
                tag = tag[..^".sha256".Length];
            }
            else if (tag.EndsWith(".sig", StringComparison.OrdinalIgnoreCase))
            {
                artifact = Artifact.Signature;
                tag = tag[..^".sig".Length];
            }

            // Бета отдаётся только с действующим флагом: он читается из базы на
            // каждый запрос, поэтому отзыв доступа действует сразу
            var (repository, token) = RepositoryFor(config, channel, session.User.IsBetaTester);
            if (repository == null)
                return Results.Json(new { message = "Канал обновлений недоступен." }, statusCode: 403);

            var (stable, beta, error) = await FetchReleasesAsync(config, includeBeta: channel == "beta", ct);
            if (error != null)
                return Results.Json(new { message = error }, statusCode: 502);

            var release = FindByTag(channel == "beta" ? beta : stable, tag);
            if (release == null)
                return Results.Json(new { message = "Релиз недоступен для вашего аккаунта." }, statusCode: 403);

            var asset = artifact switch
            {
                Artifact.Checksum => ChecksumAsset(release.Assets),
                Artifact.Signature => SignatureAsset(release.Assets),
                _ => InstallerAsset(release.Assets)
            };
            if (asset == null)
            {
                var what = artifact switch
                {
                    Artifact.Checksum => "контрольной суммы установщика",
                    Artifact.Signature => "подписи установщика",
                    _ => "установщика (требуется EditorHelper-Setup-*.exe)"
                };
                return Results.Json(new { message = $"В релизе нет {what}." }, statusCode: 404);
            }

            if (artifact == Artifact.Installer)
                await store.AddAuditAsync(session.User.Id, "update.download", $"{channel}:{release.TagName}", null, ct);

            return await ProxyAssetAsync(context, asset, token, ct);
        });
    }

    private enum Artifact { Installer, Checksum, Signature }

    /// <summary>
    /// Поток сервер -> клиент: ассет GitHub читается и отдаётся без
    /// буферизации в память. Один код для установщика и контрольной суммы.
    ///
    /// User-Agent обязателен: GitHub API отвечает 403 на запросы без него,
    /// и проксирование молча падало бы в «Файл обновления недоступен».
    /// </summary>
    private static async Task<IResult> ProxyAssetAsync(HttpContext context, GitHubApiAsset asset, string? token, CancellationToken ct)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, asset.Url ?? "");
        if (token != null) request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
        request.Headers.UserAgent.ParseAdd("EditorHelper-Server");
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/octet-stream"));

        HttpResponseMessage upstream;
        try
        {
            upstream = await Http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct);
        }
        catch (HttpRequestException)
        {
            return Results.Json(new { message = "Хранилище обновлений недоступно." }, statusCode: 502);
        }

        if (!upstream.IsSuccessStatusCode)
        {
            upstream.Dispose();
            return Results.Json(new { message = "Файл обновления недоступен." }, statusCode: 502);
        }

        context.Response.StatusCode = StatusCodes.Status200OK;
        context.Response.ContentType = "application/octet-stream";
        context.Response.Headers.CacheControl = "no-store";
        if (upstream.Content.Headers.ContentLength is { } length)
            context.Response.ContentLength = length;
        if (upstream.Content.Headers.ContentDisposition?.FileName is { } fileName)
            context.Response.Headers.ContentDisposition = $"attachment; filename=\"{fileName}\"";

        await using var stream = await upstream.Content.ReadAsStreamAsync(ct);
        await stream.CopyToAsync(context.Response.Body, 81920, ct);
        return Results.Empty;
    }

    /// <summary>
    /// Единый конвейер метаданных для /check и /download: и Stable, и Beta
    /// описываются одинаково, чтобы сравнение версий не смешивало каналы.
    /// </summary>
    internal static async Task<(List<GitHubApiRelease>? Stable, List<GitHubApiRelease>? Beta, string? Error)> FetchReleasesAsync(
        ServerConfig config, bool includeBeta, CancellationToken ct)
    {
        var stable = await TryListAsync(config, config.StableRepository, null, ct);
        if (stable == null) return (null, null, "Не удалось получить список стабильных релизов.");

        List<GitHubApiRelease>? beta = null;
        if (includeBeta && !string.IsNullOrWhiteSpace(config.BetaRepository))
        {
            beta = await TryListAsync(config, config.BetaRepository, config.BetaRepositoryToken, ct);
            if (beta == null) return (null, null, "Не удалось получить список бета-релизов.");
        }

        return (stable, beta, null);
    }

    private static object BuildResponse(AuthUser user, List<GitHubApiRelease> stable, List<GitHubApiRelease>? beta, ServerConfig config)
    {
        // Кандидат должен содержать установщик и контрольную сумму: релиз без
        // EditorHelper-Setup-*.exe предложить нечем, а без суммы клиент
        // откажется ставить. Отбор идёт до выбора последнего, чтобы более
        // старый полноценный релиз не перекрывался новым без артефактов.
        var latestStable = stable
            .Where(r => r.Draft != true && r.Prerelease != true && !string.IsNullOrWhiteSpace(r.TagName))
            .Where(IsInstallable)
            .OrderByDescending(r => r.TagName, TagComparer)
            .FirstOrDefault();

        // Бета-секция присутствует в ответе только для авторизованных
        // тестировщиков — пользователь без доступа не увидит ни версии,
        // ни описания, ни ссылок
        object? betaSection = null;
        if (user.IsBetaTester && beta != null)
        {
            var latestBeta = beta
                .Where(r => r.Draft != true && !string.IsNullOrWhiteSpace(r.TagName))
                .Where(IsInstallable)
                .OrderByDescending(r => r.TagName, TagComparer)
                .FirstOrDefault();

            if (latestBeta != null)
            {
                betaSection = new
                {
                    allowed = true,
                    release = ToPublicRelease(latestBeta, config, "beta")
                };
            }
        }

        return new
        {
            stable = latestStable == null ? null : ToPublicRelease(latestStable, config, "stable"),
            beta = betaSection ?? (user.IsBetaTester ? new { allowed = true, release = (object?)null } : null)
        };
    }

    private static GitHubApiRelease? FindByTag(List<GitHubApiRelease>? releases, string tag) =>
        releases?.FirstOrDefault(r =>
            string.Equals(r.TagName, tag, StringComparison.OrdinalIgnoreCase) && r.Draft != true);

    private static object ToPublicRelease(GitHubApiRelease release, ServerConfig config, string channel) => new
    {
        tag = release.TagName,
        title = release.Name ?? release.TagName,
        notes = release.Body ?? "",
        publishedAt = release.PublishedAt,
        prerelease = release.Prerelease,
        // Ссылки ведут на сервер, а не в GitHub: так права проверяются при
        // каждой загрузке, и прямой URL бета-файла наружу не утекает
        installerUrl = $"/api/v1/updates/download?channel={channel}&tag={Uri.EscapeDataString(release.TagName ?? "")}",
        installerName = InstallerAsset(release.Assets)?.Name,
        sizeBytes = InstallerAsset(release.Assets)?.Size ?? 0,
        htmlUrl = release.HtmlUrl
    };

    /// <summary>
    /// Артефакт-установщик релиза: только самораспаковывающийся .exe
    /// (EditorHelper-Setup-*.exe). Zip-дистрибутив прошлых версий клиент
    /// запустить не может: Process.Start открывает Проводник, а при запуске
    /// exe из окна архива Проводник не извлекает payload — установка падает.
    /// Старые релизы с одним zip честно считаются «без установщика».
    /// </summary>
    private static GitHubApiAsset? InstallerAsset(List<GitHubApiAsset>? assets)
    {
        if (assets == null) return null;
        return assets.FirstOrDefault(a =>
            a.Name != null &&
            a.Name.StartsWith("EditorHelper-Setup-", StringComparison.OrdinalIgnoreCase) &&
            a.Name.EndsWith(".exe", StringComparison.OrdinalIgnoreCase));
    }

    /// <summary>
    /// Артефакт контрольной суммы установщика: &lt;установщик&gt;.exe.sha256,
    /// публикуется той же сборкой CI из того же тега. Релиз без суммы
    /// установки не достоин: клиент не сможет подтвердить целостность.
    /// </summary>
    private static GitHubApiAsset? ChecksumAsset(List<GitHubApiAsset>? assets)
    {
        if (assets == null) return null;
        var installer = InstallerAsset(assets);
        if (installer?.Name == null) return null;
        var checksumName = installer.Name + ".sha256";
        return assets.FirstOrDefault(a =>
            string.Equals(a.Name, checksumName, StringComparison.OrdinalIgnoreCase));
    }

    /// <summary>Подпись установщика: &lt;установщик&gt;.exe.sig, её кладёт в релиз CI.</summary>
    private static GitHubApiAsset? SignatureAsset(List<GitHubApiAsset>? assets)
    {
        var installer = InstallerAsset(assets);
        if (installer?.Name == null) return null;
        return assets!.FirstOrDefault(a =>
            string.Equals(a.Name, installer.Name + ".sig", StringComparison.OrdinalIgnoreCase));
    }

    /// <summary>
    /// Релиз можно предлагать клиенту только целиком: установщик, сумма и подпись.
    /// Без любого из них клиент всё равно откажется ставить, так что такой релиз
    /// не должен перекрывать более старый полноценный.
    /// </summary>
    private static bool IsInstallable(GitHubApiRelease release) =>
        InstallerAsset(release.Assets) != null &&
        ChecksumAsset(release.Assets) != null &&
        SignatureAsset(release.Assets) != null;

    private static (string? Repository, string? Token) RepositoryFor(ServerConfig config, string channel, bool isBeta) =>
        channel.ToLowerInvariant() switch
        {
            // Запрос беты без права — откажем явно, а не подменим стейблом:
            // подмена каналов хуже честного отказа
            "beta" when !isBeta => (null, null),
            "beta" => (config.BetaRepository, config.BetaRepositoryToken),
            _ => (config.StableRepository, null)
        };

    // Ответы GitHub кэшируются: без токена у GitHub лимит 60 запросов в час на адрес,
    // и каждая проверка клиента его бы быстро съела. Права проверяются на каждый
    // запрос отдельно (см. эндпоинты), кэшируется только список релизов.
    private static readonly System.Collections.Concurrent.ConcurrentDictionary<string, (DateTime At, List<GitHubApiRelease> Data)> Cache = new();

    internal static void ClearCache() => Cache.Clear();

    private static async Task<List<GitHubApiRelease>?> TryListAsync(ServerConfig config, string repository, string? token, CancellationToken ct)
    {
        // owner/repo -> API URL
        var parts = repository.Trim().TrimEnd('/').Split('/', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length < 2) return null;
        var url = $"{config.GitHubApiBase}/repos/{parts[0]}/{parts[1]}/releases?per_page=20";

        var ttl = TimeSpan.FromSeconds(Math.Max(0, config.UpdateCacheSeconds));
        if (ttl > TimeSpan.Zero && Cache.TryGetValue(url, out var hit) && DateTime.UtcNow - hit.At < ttl)
            return hit.Data;

        using var request = new HttpRequestMessage(HttpMethod.Get, url);
        request.Headers.UserAgent.ParseAdd("EditorHelper-Server");
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/vnd.github+json"));
        if (token != null) request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);

        try
        {
            using var response = await Http.SendAsync(request, ct);
            if (!response.IsSuccessStatusCode) return StaleOrNull(url, ttl);

            var list = await response.Content.ReadFromJsonAsync<List<GitHubApiRelease>>(JsonOptions, ct);
            if (list != null && ttl > TimeSpan.Zero) Cache[url] = (DateTime.UtcNow, list);
            return list ?? StaleOrNull(url, ttl);
        }
        catch (Exception ex) when (ex is HttpRequestException or TaskCanceledException or System.Text.Json.JsonException)
        {
            return StaleOrNull(url, ttl);
        }
    }

    // GitHub недоступен: отдаём прошлый удачный ответ, если он не старше часа
    private static List<GitHubApiRelease>? StaleOrNull(string url, TimeSpan ttl)
    {
        if (ttl > TimeSpan.Zero && Cache.TryGetValue(url, out var old) && DateTime.UtcNow - old.At < TimeSpan.FromHours(1))
            return old.Data;
        return null;
    }

    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNameCaseInsensitive = true
    };

    internal sealed class GitHubApiRelease
    {
        [JsonPropertyName("tag_name")] public string? TagName { get; set; }
        [JsonPropertyName("name")] public string? Name { get; set; }
        [JsonPropertyName("body")] public string? Body { get; set; }
        [JsonPropertyName("html_url")] public string? HtmlUrl { get; set; }
        [JsonPropertyName("prerelease")] public bool? Prerelease { get; set; }
        [JsonPropertyName("draft")] public bool? Draft { get; set; }
        [JsonPropertyName("published_at")] public DateTime? PublishedAt { get; set; }
        [JsonPropertyName("assets")] public List<GitHubApiAsset>? Assets { get; set; }
    }

    internal sealed class GitHubApiAsset
    {
        [JsonPropertyName("name")] public string? Name { get; set; }
        [JsonPropertyName("url")] public string? Url { get; set; }
        [JsonPropertyName("size")] public long Size { get; set; }
    }

    /// <summary>Порядок тегов релизов: числовой, beta.10 новее beta.9.</summary>
    public static int CompareTags(string? left, string? right) => SemVer.Compare(left, right);

    internal static readonly IComparer<string?> TagComparer = SemVer.TagComparer;
}

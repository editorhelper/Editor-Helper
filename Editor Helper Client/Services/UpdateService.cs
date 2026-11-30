using System.IO;
using System.Net.Http;
using System.Reflection;
using System.Text.Json;
using System.Text.Json.Serialization;
using EditorHelper.Shared;

namespace EditorHelper.Services;

/// <summary>Релиз, найденный через сервер обновлений.</summary>
public sealed class UpdateRelease
{
    /// <summary>Тег релиза (v1.2.0 или v1.3.0-beta.1).</summary>
    public string Tag { get; init; } = "";

    /// <summary>Версия, разобранная из тега: v1.2.0 -> 1.2.0.</summary>
    public string Version { get; init; } = "";

    public string Title { get; init; } = "";

    /// <summary>Описание изменений из Release Notes.</summary>
    public string Notes { get; init; } = "";

    /// <summary>Страница релиза (для беты может отсутствовать: репозиторий приватный).</summary>
    public string HtmlUrl { get; init; } = "";

    public bool Prerelease { get; init; }

    /// <summary>Относительный путь загрузки установщика на сервере обновлений.</summary>
    public string InstallerUrl { get; init; } = "";

    public string InstallerName { get; init; } = "";

    public long SizeBytes { get; init; }

    public DateTime PublishedAt { get; init; }
}

/// <summary>Один шаг прогресса загрузки установщика.</summary>
public sealed class UpdateProgress
{
    public long ReceivedBytes { get; init; }
    public long TotalBytes { get; init; }
}

/// <summary>
/// Проверка и загрузка обновлений. Клиент не ходит в GitHub напрямую: он
/// спрашивает наш сервер со своей Bearer-сессией, а сервер решает, что можно
/// показать этому аккаунту (бета только при is_beta_tester).
///
/// Скачанный установщик принимается, только если совпали и контрольная сумма,
/// и подпись. Сумма ловит порчу файла, подпись (ключ в UpdateTrust) ловит
/// подмену: без приватного ключа CI подходящую пару не собрать, даже владея
/// каналом доставки. Подпись привязана к версии релиза, так что старый
/// подписанный установщик под видом нового тоже не пройдёт.
/// </summary>
public sealed class UpdateService
{
    private static readonly HttpClient SharedHttp = new() { Timeout = TimeSpan.FromMinutes(10) };

    private readonly string _baseUrl;
    private readonly SessionService _session;
    private readonly HttpClient _http;
    private readonly IReadOnlyList<string> _trustedKeys;
    private readonly TimeSpan[] _retryDelays;

    public UpdateService(
        string baseUrl, SessionService session,
        IEnumerable<string>? trustedKeys = null,
        HttpClient? http = null,
        TimeSpan[]? retryDelays = null)
    {
        _baseUrl = SecureUrl.Require(baseUrl);
        _session = session;
        _http = http ?? SharedHttp;
        _trustedKeys = (trustedKeys ?? UpdateTrust.PublicKeysPem).ToList();
        _retryDelays = retryDelays ?? new[] { TimeSpan.FromSeconds(1), TimeSpan.FromSeconds(3) };
    }

    /// <summary>
    /// Установленная версия с предрелизным суффиксом (1.2.0-beta.1).
    /// AssemblyVersion суффикс теряет, поэтому читаем InformationalVersion.
    /// </summary>
    public static string CurrentVersion { get; } = ReadCurrentVersion();

    private static string ReadCurrentVersion()
    {
        var assembly = Assembly.GetExecutingAssembly();
        var info = assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
        var parsed = SemVer.TryParse(info);
        if (parsed != null) return parsed.ToString();
        return assembly.GetName().Version?.ToString(3) ?? "0.0.0";
    }

    /// <summary>
    /// Результат проверки: лучший релиз канала и признак бета-доступа.
    /// BetaAllowed приходит от сервера и отражает право аккаунта, а не
    /// желание клиента.
    /// </summary>
    public sealed record UpdateCheck(UpdateRelease? Stable, UpdateRelease? Beta, bool BetaAllowed)
    {
        /// <summary>
        /// Что предлагать к установке. Бета-канал обязателен для тех, кому администратор дал
        /// доступ: выбора у тестера нет. Из беты и stable берётся более новая версия, чтобы
        /// вышедший stable 0.5.4 не застрял за старой 0.5.4-beta.2. Без доступа: только stable.
        /// </summary>
        public UpdateRelease? Candidate =>
            BetaAllowed && Beta != null && (Stable == null || SemVer.IsNewer(Beta.Version, Stable.Version))
                ? Beta
                : Stable;
    }

    public async Task<UpdateCheck> CheckAsync(bool requestBetaChannel, CancellationToken ct = default)
    {
        var channel = requestBetaChannel ? "beta" : "stable";
        using var request = new HttpRequestMessage(HttpMethod.Get,
            $"{_baseUrl}/api/v1/updates/check?channel={channel}");
        _session.ApplyAuthorization(request);

        using var response = await _http.SendAsync(request, ct);
        if (!response.IsSuccessStatusCode)
            throw await ErrorAsync(response, "Не удалось проверить обновления.", ct);

        await using var stream = await response.Content.ReadAsStreamAsync(ct);
        var body = await JsonSerializer.DeserializeAsync<CheckResponse>(stream, Json, ct)
                   ?? throw new InvalidDataException("Сервер обновлений вернул пустой ответ.");

        return new UpdateCheck(
            ParseRelease(body.Stable),
            body.Beta?.Release == null ? null : ParseRelease(body.Beta.Release),
            body.Beta != null);
    }

    /// <summary>
    /// Скачивает установщик и проверяет сумму и подпись. Файл сначала пишется
    /// в «.part» и становится настоящим только после проверок, поэтому
    /// оборванная или подменённая загрузка не оставляет файл, похожий на
    /// установщик. Сетевые сбои повторяются.
    /// </summary>
    public async Task<string> DownloadInstallerAsync(
        UpdateRelease release, string destinationFolder,
        IProgress<UpdateProgress>? progress = null, CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(release.InstallerUrl))
            throw new InvalidOperationException(
                "В релизе нет установщика для Windows (EditorHelper-Setup-*.exe).");

        if (!IsSafeInstallerName(release.InstallerName))
            throw new InvalidDataException("Сервер прислал недопустимое имя установщика.");

        CheckFreeSpace(release, destinationFolder);

        Directory.CreateDirectory(destinationFolder);
        var path = Path.Combine(destinationFolder, release.InstallerName);
        var partPath = path + ".part";

        // Сумма и подпись берутся до установщика: нет одного из них, файлу доверять нельзя
        var expectedHash = await FetchChecksumAsync(release, ct);
        if (expectedHash == null)
            throw new InvalidDataException(
                $"В релизе {release.Tag} нет контрольной суммы для {release.InstallerName}. " +
                "Обновление не устанавливается без подтверждения целостности файла.");

        var signature = await FetchTextAsync(release.InstallerUrl + ".sig", ct);
        if (string.IsNullOrWhiteSpace(signature))
            throw new InvalidDataException(
                $"Релиз {release.Tag} не подписан. Обновление не устанавливается без подтверждения подлинности.");

        try
        {
            await WithRetriesAsync(() => DownloadToAsync(release, partPath, progress, ct), partPath, ct);

            var actualHash = await Sha256FileAsync(partPath, ct);
            if (!string.Equals(actualHash, expectedHash, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException(
                    "Контрольная сумма установщика не совпала. Файл удалён, " +
                    "обновление не установлено. Повторите попытку позже.");

            var verdict = UpdateSignature.Verify(
                _trustedKeys, signature, release.Version, actualHash, release.InstallerName);
            if (verdict != UpdateSignature.Result.Valid)
                throw new InvalidDataException(verdict switch
                {
                    UpdateSignature.Result.NoTrustedKeys =>
                        "В приложении нет ключей для проверки подписи, обновление нельзя подтвердить.",
                    UpdateSignature.Result.Malformed =>
                        "Подпись обновления повреждена. Файл удалён, обновление не установлено.",
                    _ => "Подпись обновления не совпала: файл не от издателя или версия подменена. " +
                         "Файл удалён, обновление не установлено."
                });

            File.Move(partPath, path, overwrite: true);
            return path;
        }
        catch
        {
            TryDelete(partPath);
            throw;
        }
    }

    private async Task DownloadToAsync(
        UpdateRelease release, string partPath, IProgress<UpdateProgress>? progress, CancellationToken ct)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, _baseUrl + release.InstallerUrl);
        _session.ApplyAuthorization(request);

        using var response = await _http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct);
        if (!response.IsSuccessStatusCode)
            throw await ErrorAsync(response, "Не удалось скачать обновление.", ct);

        var total = response.Content.Headers.ContentLength ?? release.SizeBytes;
        long received = 0;

        await using (var content = await response.Content.ReadAsStreamAsync(ct))
        await using (var file = new FileStream(partPath, FileMode.Create, FileAccess.Write, FileShare.None))
        {
            var buffer = new byte[81920];
            int read;
            while ((read = await content.ReadAsync(buffer, ct)) > 0)
            {
                await file.WriteAsync(buffer.AsMemory(0, read), ct);
                received += read;
                progress?.Report(new UpdateProgress { ReceivedBytes = received, TotalBytes = total });
            }
        }

        if (total > 0 && received != total)
            throw new IOException($"Загрузка прервана: получено {received} из {total} байт.");
    }

    // Повторяем только сетевые сбои. Несовпавшая сумма или подпись проверяются
    // уже после загрузки, и повтор их не лечит.
    private async Task WithRetriesAsync(Func<Task> action, string partPath, CancellationToken ct)
    {
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                await action();
                return;
            }
            catch (Exception ex) when (!ct.IsCancellationRequested
                                       && attempt < _retryDelays.Length
                                       && ex is HttpRequestException or IOException or TaskCanceledException)
            {
                TryDelete(partPath);
                await Task.Delay(_retryDelays[attempt], ct);
            }
        }
    }

    // Места нужно вдвое больше размера: сам установщик и распакованный payload
    private static void CheckFreeSpace(UpdateRelease release, string destinationFolder)
    {
        var root = Path.GetPathRoot(Path.GetFullPath(destinationFolder));
        if (string.IsNullOrEmpty(root)) return;

        var drive = new DriveInfo(root);
        if (!drive.IsReady) return;

        var needed = Math.Max(release.SizeBytes, 0) * 2;
        if (drive.AvailableFreeSpace < needed)
            throw new IOException(
                $"Недостаточно места на диске {root}: требуется ~{needed / 1024 / 1024} МБ, " +
                $"свободно {drive.AvailableFreeSpace / 1024 / 1024} МБ.");
    }

    // Имя приходит с сервера: пускаем только простое имя нашего установщика
    internal static bool IsSafeInstallerName(string? name)
    {
        if (string.IsNullOrWhiteSpace(name)) return false;
        if (name != Path.GetFileName(name)) return false;
        if (name.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0) return false;
        return name.StartsWith("EditorHelper-Setup-", StringComparison.OrdinalIgnoreCase)
               && name.EndsWith(".exe", StringComparison.OrdinalIgnoreCase);
    }

    private async Task<string?> FetchChecksumAsync(UpdateRelease release, CancellationToken ct)
    {
        var text = await FetchTextAsync(release.InstallerUrl + ".sha256", ct);
        if (string.IsNullOrWhiteSpace(text)) return null;

        // Формат shasum: "<hex>  <имя>" или просто "<hex>"
        var value = text.Split(new[] { ' ', '\t', '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries)[0];
        return value.Length == 64 && value.All(Uri.IsHexDigit) ? value.ToLowerInvariant() : null;
    }

    // Небольшой текстовый артефакт релиза (сумма, подпись). Недоступен: null
    private async Task<string?> FetchTextAsync(string relativeUrl, CancellationToken ct)
    {
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                using var request = new HttpRequestMessage(HttpMethod.Get, _baseUrl + relativeUrl);
                _session.ApplyAuthorization(request);
                using var response = await _http.SendAsync(request, ct);
                if (!response.IsSuccessStatusCode) return null;

                var text = (await response.Content.ReadAsStringAsync(ct)).Trim();
                return text.Length is > 0 and < 4096 ? text : null;
            }
            catch (Exception ex) when (!ct.IsCancellationRequested
                                       && ex is HttpRequestException or TaskCanceledException)
            {
                if (attempt >= _retryDelays.Length) return null;
                await Task.Delay(_retryDelays[attempt], ct);
            }
        }
    }

    private static UpdateRelease? ParseRelease(ReleaseResponse? raw)
    {
        if (raw == null || string.IsNullOrWhiteSpace(raw.Tag)) return null;

        var version = raw.Tag.Trim();
        if (version.StartsWith('v') || version.StartsWith('V')) version = version[1..];

        return new UpdateRelease
        {
            Tag = raw.Tag,
            Version = version,
            Title = raw.Title ?? raw.Tag,
            Notes = raw.Notes ?? "",
            HtmlUrl = raw.HtmlUrl ?? "",
            Prerelease = raw.Prerelease,
            InstallerUrl = raw.InstallerUrl ?? "",
            InstallerName = raw.InstallerName ?? "",
            SizeBytes = raw.SizeBytes,
            PublishedAt = raw.PublishedAt ?? default
        };
    }

    private static async Task<InvalidOperationException> ErrorAsync(
        HttpResponseMessage response, string fallback, CancellationToken ct)
    {
        try
        {
            using var json = await JsonDocument.ParseAsync(
                await response.Content.ReadAsStreamAsync(ct), cancellationToken: ct);
            if (json.RootElement.TryGetProperty("message", out var message) &&
                message.GetString() is { Length: > 0 } text)
                return new InvalidOperationException(text);
        }
        catch { }
        return new InvalidOperationException($"{fallback} (HTTP {(int)response.StatusCode})");
    }

    // ------------------------------------------------------------- версии

    public static bool IsNewer(string candidate, string current) => SemVer.IsNewer(candidate, current);

    public static int CompareVersions(
        (int Major, int Minor, int Patch, string? Pre) a,
        (int Major, int Minor, int Patch, string? Pre) b)
    {
        var cmp = a.Major.CompareTo(b.Major);
        if (cmp != 0) return cmp;
        cmp = a.Minor.CompareTo(b.Minor);
        if (cmp != 0) return cmp;
        cmp = a.Patch.CompareTo(b.Patch);
        if (cmp != 0) return cmp;
        return SemVer.ComparePreRelease(a.Pre, b.Pre);
    }

    public static bool TryParseVersion(string text, out (int Major, int Minor, int Patch, string? Pre) version)
    {
        version = default;
        if (!SemVer.TryParse(text, out var parsed)) return false;
        version = ((int)parsed.Major, (int)parsed.Minor, (int)parsed.Patch, parsed.PreRelease);
        return true;
    }

    private static async Task<string> Sha256FileAsync(string path, CancellationToken ct)
    {
        await using var stream = File.OpenRead(path);
        var hash = await System.Security.Cryptography.SHA256.HashDataAsync(stream, ct);
        return Convert.ToHexString(hash).ToLowerInvariant();
    }

    private static void TryDelete(string path)
    {
        try { if (File.Exists(path)) File.Delete(path); }
        catch { /* файл занят: важнее сообщение об ошибке */ }
    }

    private static readonly JsonSerializerOptions Json = new()
    {
        PropertyNameCaseInsensitive = true
    };

    // ------------------------------------------------------------ ответы сервера

    private sealed class CheckResponse
    {
        [JsonPropertyName("stable")] public ReleaseResponse? Stable { get; set; }
        [JsonPropertyName("beta")] public BetaSection? Beta { get; set; }
    }

    private sealed class BetaSection
    {
        [JsonPropertyName("allowed")] public bool Allowed { get; set; }
        [JsonPropertyName("release")] public ReleaseResponse? Release { get; set; }
    }

    private sealed class ReleaseResponse
    {
        [JsonPropertyName("tag")] public string? Tag { get; set; }
        [JsonPropertyName("title")] public string? Title { get; set; }
        [JsonPropertyName("notes")] public string? Notes { get; set; }
        [JsonPropertyName("publishedAt")] public DateTime? PublishedAt { get; set; }
        [JsonPropertyName("prerelease")] public bool Prerelease { get; set; }
        [JsonPropertyName("installerUrl")] public string? InstallerUrl { get; set; }
        [JsonPropertyName("installerName")] public string? InstallerName { get; set; }
        [JsonPropertyName("sizeBytes")] public long SizeBytes { get; set; }
        [JsonPropertyName("htmlUrl")] public string? HtmlUrl { get; set; }
    }
}

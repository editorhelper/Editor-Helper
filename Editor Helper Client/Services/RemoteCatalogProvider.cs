using System.IO;
using System.Net.Http;
using System.Text.Json;
using System.Text.Json.Serialization;
using EditorHelper.Models;

namespace EditorHelper.Services;

/// <summary>
/// Провайдер каталога, работающий через HTTP API будущего сервера.
///
/// Ожидаемый контракт API (версия v1):
///   GET {base}/api/v1/catalog
///       -> { "version": "1.0", "lastUpdated": "...", "resources": [ ... ] }
///   GET {base}/api/v1/resources/{id}
///       -> { ...один ресурс... }  либо 404
///   GET {base}/api/v1/resources?query=...&amp;application=...&amp;type=...
///       -> { "version": "1.0", "lastUpdated": "...", "resources": [ ... ] }
///
/// Провайдер не притворяется работающим сервером: если сервер недоступен,
/// он выбрасывает CatalogUnavailableException с понятным описанием,
/// а интерфейс показывает ошибку и предлагает вернуться к локальному каталогу.
/// </summary>
public class RemoteCatalogProvider : ICatalogProvider
{
    private readonly string _apiBaseUrl;
    private readonly HttpClient _httpClient;
    private readonly SessionService _sessionService;

    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNameCaseInsensitive = true,
        Converters = { new JsonStringEnumConverter(allowIntegerValues: false) }
    };

    public RemoteCatalogProvider(string apiBaseUrl, HttpClient? httpClient = null, SessionService? sessionService = null)
    {
        if (string.IsNullOrWhiteSpace(apiBaseUrl))
            throw new ArgumentException("API base URL cannot be empty.", nameof(apiBaseUrl));

        // Enforce HTTPS in production environments to protect credentials and data integrity.
        // Allow HTTP only when explicitly configured for development (e.g., localhost during testing).
        var trimmed = apiBaseUrl.TrimEnd('/');
        var isLocalhost = trimmed.StartsWith("http://localhost", StringComparison.OrdinalIgnoreCase) ||
                           trimmed.StartsWith("http://127.0.0.1", StringComparison.OrdinalIgnoreCase) ||
                           trimmed.StartsWith("http://[::1]", StringComparison.OrdinalIgnoreCase);
        if (!trimmed.StartsWith("https://", StringComparison.OrdinalIgnoreCase) && !isLocalhost)
            throw new ArgumentException("API base URL must use HTTPS in production environments.", nameof(apiBaseUrl));

        _apiBaseUrl = trimmed;
        _httpClient = httpClient ?? new HttpClient { Timeout = TimeSpan.FromSeconds(20) };
        _sessionService = sessionService ?? new SessionService(_apiBaseUrl);
    }

    // Simple in‑memory cache for catalog responses to reduce repeated network traffic.
    // TTL is deliberately short (60 seconds) because catalog data may change frequently.
    private CatalogResponse? _cachedCatalog;
    private DateTime _cacheExpiration = DateTime.MinValue;
    private readonly SemaphoreSlim _cacheLock = new(1, 1);


    public string GetSourceName() => "Remote Server";

    public string GetApiBaseUrl() => _apiBaseUrl;

    public async Task<List<Resource>> GetAllResourcesAsync()
    {
        var catalog = await GetCachedCatalogAsync();
        return catalog.Resources;
    }

    /// <summary>
    /// Возвращает кэшированный каталог, если он ещё действителен (TTL 60 секунд).
    /// Это снижает нагрузку на сервер и ускоряет отклик интерфейса.
    /// </summary>
    private async Task<CatalogResponse> GetCachedCatalogAsync()
    {
        if (_cachedCatalog != null && DateTime.UtcNow < _cacheExpiration)
            return _cachedCatalog;

        await _cacheLock.WaitAsync();
        try
        {
            // Повторная проверка после захвата блокировки: другой поток мог уже обновить кэш
            if (_cachedCatalog != null && DateTime.UtcNow < _cacheExpiration)
                return _cachedCatalog;

            try
            {
                _cachedCatalog = await GetCatalogAsync("catalog");
                _cacheExpiration = DateTime.UtcNow.AddSeconds(60);
                IsOfflineCopy = false;
            }
            catch (CatalogUnavailableException ex) when (IsConnectivityFailure(ex) && TryLoadOfflineCopy() is { } offline)
            {
                // Сервер выключен или не отвечает: показываем последний полученный каталог, а не пустой
                // список и не демо-карточки из установщика. Повтор через 15 секунд
                _cachedCatalog = offline;
                _cacheExpiration = DateTime.UtcNow.AddSeconds(15);
                IsOfflineCopy = true;
            }
            return _cachedCatalog;
        }
        finally
        {
            _cacheLock.Release();
        }
    }

    /// <summary>Сбрасывает кэш — используется при переключении источника каталога.</summary>
    public void ClearCache()
    {
        _cachedCatalog = null;
        _cacheExpiration = DateTime.MinValue;
    }

    public async Task<Resource?> GetResourceByIdAsync(string id)
    {
        try
        {
            var json = await GetStringAsync($"resources/{Uri.EscapeDataString(id)}");
            return JsonSerializer.Deserialize<Resource>(json, JsonOptions);
        }
        catch (CatalogUnavailableException ex) when (ex.StatusCode == 404)
        {
            return null;
        }
    }

    public async Task<List<Resource>> SearchResourcesAsync(string query)
    {
        var catalog = await GetCatalogAsync(
            $"resources?query={Uri.EscapeDataString(query)}");
        return catalog.Resources;
    }

    public async Task<List<Resource>> GetResourcesByApplicationAsync(string application)
    {
        var catalog = await GetCatalogAsync(
            $"resources?application={Uri.EscapeDataString(application)}");
        return catalog.Resources;
    }

    public async Task<List<Resource>> GetResourcesByTypeAsync(ResourceType type)
    {
        var catalog = await GetCatalogAsync(
            $"resources?type={Uri.EscapeDataString(type.ToString())}");
        return catalog.Resources;
    }

    public async Task<List<Resource>> GetFeaturedResourcesAsync()
    {
        var catalog = await GetCatalogAsync("resources?featured=true");
        return catalog.Resources;
    }

    /// <summary>Проверяет, отвечает ли сервер. Используется на странице настроек.</summary>
    public async Task<bool> IsAvailableAsync()
    {
        try
        {
            await GetStringAsync("catalog");
            return true;
        }
        catch
        {
            return false;
        }
    }

    /// <summary>Каталог сейчас взят из сохранённой копии, потому что сервер недоступен.</summary>
    public bool IsOfflineCopy { get; private set; }

    // Нет ответа вообще или сбой на стороне сервера. Ошибки доступа (401/403) и «не найдено» прячутся
    // за копией нельзя: пользователь должен увидеть настоящую причину
    private static bool IsConnectivityFailure(CatalogUnavailableException ex) =>
        ex.StatusCode is null or 0 or >= 500;

    private string OfflineCopyPath
    {
        get
        {
            var hash = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(
                System.Text.Encoding.UTF8.GetBytes(_apiBaseUrl.ToLowerInvariant())))[..12].ToLowerInvariant();
            return Path.Combine(AppPaths.UserDataFolder, $"catalog-cache-{hash}.json");
        }
    }

    private void SaveOfflineCopy(string json)
    {
        try { SafeFile.WriteAtomic(OfflineCopyPath, json); }
        catch { /* копия нужна только на случай отключения сервера */ }
    }

    private CatalogResponse? TryLoadOfflineCopy()
    {
        try
        {
            var path = OfflineCopyPath;
            var catalog = SafeFile.ReadJson<CatalogResponse>(path, JsonOptions);
            return catalog?.Resources is { Count: > 0 } ? catalog : null;
        }
        catch { return null; }
    }

    private async Task<CatalogResponse> GetCatalogAsync(string relativePath)
    {
        var json = await GetStringAsync(relativePath);

        try
        {
            var catalog = JsonSerializer.Deserialize<CatalogResponse>(json, JsonOptions);
            if (catalog == null)
            {
                throw new CatalogUnavailableException(
                    "The server returned an empty catalog response.", _apiBaseUrl);
            }

            // Строгая валидация обязательных полей каждого ресурса для защиты от повреждённых данных.
            var invalidResources = catalog.Resources
                .Where(r => string.IsNullOrWhiteSpace(r.Id) ||
                            string.IsNullOrWhiteSpace(r.Title) ||
                            string.IsNullOrWhiteSpace(r.Application))
                .ToList();

            if (invalidResources.Any())
            {
                var examples = string.Join(", ", invalidResources.Take(3).Select(r => $"\"{r.Title}\" (Id={r.Id ?? "null"})"));
                throw new CatalogUnavailableException(
                    $"Server returned {invalidResources.Count} invalid resource entries. " +
                    $"Each resource must have non-empty Id, Title, and Application fields. " +
                    $"Examples: {examples}",
                    _apiBaseUrl, 200);
            }

            // Только корректный и непустой ответ становится офлайн-копией: пустой или битый ответ
            // не должен затереть последний хороший каталог
            if (relativePath == "catalog" && catalog.Resources.Count > 0) SaveOfflineCopy(json);
            return catalog;
        }
        catch (CatalogUnavailableException)
        {
            throw;
        }
        catch (JsonException ex)
        {
            throw new CatalogUnavailableException(
                "The server response could not be parsed: invalid JSON.", _apiBaseUrl, 200, ex);
        }
    }

    private async Task<string> GetStringAsync(string relativePath)
    {
        var url = $"{_apiBaseUrl}/api/v1/{relativePath}";

        try
        {
            using var request = new HttpRequestMessage(HttpMethod.Get, url);
            _sessionService.ApplyAuthorization(request);
            var response = await _httpClient.SendAsync(request);

            if (!response.IsSuccessStatusCode)
            {
                var status = (int)response.StatusCode;
                var message = status switch
                {
                    401 or 403 => "The server rejected the request: authorization required.",
                    404 => "The requested resource was not found on the server.",
                    >= 500 => "The server returned an error. Try again later.",
                    _ => $"The server returned an unexpected response (HTTP {status})."
                };

                throw new CatalogUnavailableException(message, _apiBaseUrl, status);
            }

            return await response.Content.ReadAsStringAsync();
        }
        catch (HttpRequestException ex)
        {
            throw new CatalogUnavailableException(
                "Could not connect to the server. Check the address and your connection.",
                _apiBaseUrl, null, ex);
        }
        catch (TaskCanceledException ex)
        {
            throw new CatalogUnavailableException(
                "The server did not respond in time. It may be unavailable.",
                _apiBaseUrl, null, ex);
        }
    }

    private class CatalogResponse
    {
        public string Version { get; set; } = string.Empty;
        public DateTime LastUpdated { get; set; }
        public List<Resource> Resources { get; set; } = new();
    }
}

/// <summary>
/// Ошибка получения каталога: недоступен сервер, отсутствует файл
/// или повреждены данные. Интерфейс показывает текст этой ошибки пользователю.
/// </summary>
public class CatalogUnavailableException : Exception
{
    /// <summary>Адрес сервера или путь к локальному файлу каталога.</summary>
    public string CatalogSource { get; }

    /// <summary>HTTP-код ответа сервера, если запрос дошёл до него.</summary>
    public int? StatusCode { get; }

    public CatalogUnavailableException(
        string message, string catalogSource, int? statusCode = null, Exception? inner = null)
        : base(message, inner)
    {
        CatalogSource = catalogSource;
        StatusCode = statusCode;
    }
}
using System;
using System.IO;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace EditorHelper.Services;

public sealed record SessionUser(
    long Id,
    long? TelegramId,
    string DisplayName,
    string Role,
    bool IsBlocked,
    DateTime CreatedAt,
    DateTime? LastLoginAt)
{
    /// <summary>
    /// Кастомные роли, выданные через Telegram-бота. Носит информационный
    /// характер: права проверяет сервер, клиенту приходят только названия.
    /// </summary>
    public IReadOnlyList<string> CustomRoles { get; init; } = Array.Empty<string>();

    /// <summary>Бета-доступ, выданный администратором (приходит с сервера).</summary>
    public bool IsBetaTester { get; init; }

    /// <summary>
    /// Подпись ролей: кастомные роли показываются вместо системной для любой
    /// системной роли, включая Owner. Только отображение — права определяются
    /// полем Role и сервером. Синхронизировано с RolesBadge в MainWindow.
    /// </summary>
    public string DisplayRoles =>
        CustomRoles.Count == 0 ? Role : string.Join(" · ", CustomRoles);
}
public sealed record SessionLogin(string Token, DateTime ExpiresAt, SessionUser User);

/// <summary>Аккаунт, в который уже входили на этом компьютере: на него можно переключиться без нового входа.</summary>
public sealed record SavedAccount(long UserId, string DisplayName, string Role, bool IsBetaTester, IReadOnlyList<string> CustomRoles);
public sealed record SessionChallenge(string RequestId, DateTime ExpiresAt, string? BotUsername = null, bool DevelopmentOnly = false);

/// <summary>
/// Состояние входа на сервере: waiting (ждём Start в Telegram), number (нужно нажать
/// показанное число в боте), confirmed, declined (с причиной), expired.
/// </summary>
public sealed record LoginStatus(string Status, int? Number = null, string? Reason = null);

/// <summary>
/// Аккаунт привязан к другому устройству (HTTP 409). Вход возможен после
/// отвязки текущего устройства через Telegram-бота.
/// </summary>
public sealed class DeviceConflictException(string message) : InvalidOperationException(message);

public sealed class SessionService
{
    private static readonly HttpClient Http = new() { Timeout = TimeSpan.FromSeconds(20) };
    private readonly string _baseUrl;
    public SessionUser? CurrentUser { get; private set; }
    public bool IsAuthenticated => CurrentUser != null && !string.IsNullOrWhiteSpace(LoadToken());

    /// <summary>Адрес сервера сессии — нужен другим сервисам (админка, баннеры).</summary>
    public string BaseUrl => _baseUrl;

    public SessionService(string baseUrl)
    {
        _baseUrl = baseUrl.TrimEnd('/');
        _secure = SecureUrl.IsAllowed(_baseUrl);
    }

    // Адрес без HTTPS не бросает в конструкторе (настройки могут быть любыми),
    // но токен по нему не отправляется и вход не начинается
    private readonly bool _secure;

    private void EnsureSecure()
    {
        if (!_secure)
            throw new InvalidOperationException("Адрес сервера должен начинаться с https:// (http допустим только для localhost).");
    }

    /// <summary>
    /// Начинает вход. Вместе с запросом уходит идентификатор этого устройства (сервер хранит
    /// только его хеш): вход привязан к устройству, и завершить его сможет только оно.
    /// </summary>
    public async Task<SessionChallenge> StartTelegramLoginAsync(CancellationToken ct = default)
    {
        EnsureSecure();
        using var response = await Http.PostAsJsonAsync(_baseUrl + "/api/v1/auth/telegram/start",
            new { deviceId = DeviceIdentity.GetDeviceId(), deviceLabel = DeviceIdentity.GetDeviceLabel() }, ct);
        if (!response.IsSuccessStatusCode) throw await ErrorAsync(response, "Не удалось начать Telegram-вход.", ct);
        return await response.Content.ReadFromJsonAsync<SessionChallenge>(cancellationToken: ct)
               ?? throw new InvalidDataException("Сервер вернул пустой запрос входа.");
    }

    public async Task<LoginStatus> GetTelegramLoginStatusAsync(string requestId, CancellationToken ct = default)
    {
        EnsureSecure();
        using var request = new HttpRequestMessage(HttpMethod.Get, _baseUrl + "/api/v1/auth/telegram/status/" + Uri.EscapeDataString(requestId));
        // Состояние входа отдаётся только устройству, которое его начало
        request.Headers.Add("X-Device-Id", DeviceIdentity.GetDeviceId());
        using var response = await Http.SendAsync(request, ct);
        if (!response.IsSuccessStatusCode) throw await ErrorAsync(response, "Не удалось проверить Telegram-вход.", ct);
        using var json = await JsonDocument.ParseAsync(await response.Content.ReadAsStreamAsync(ct), cancellationToken: ct);
        var root = json.RootElement;
        var status = root.TryGetProperty("status", out var s) ? s.GetString() ?? "unknown" : "unknown";
        int? number = root.TryGetProperty("number", out var n) && n.ValueKind == JsonValueKind.Number ? n.GetInt32() : null;
        var reason = root.TryGetProperty("reason", out var r) && r.ValueKind == JsonValueKind.String ? r.GetString() : null;
        return new LoginStatus(status, number, reason);
    }

    public async Task CancelTelegramLoginAsync(string requestId, CancellationToken ct = default)
    {
        EnsureSecure();
        using var response = await Http.PostAsJsonAsync(_baseUrl + "/api/v1/auth/telegram/cancel", new { requestId, deviceId = DeviceIdentity.GetDeviceId() }, ct);
        if (!response.IsSuccessStatusCode) throw await ErrorAsync(response, "Не удалось отменить вход.", ct);
    }

    /// <summary>
    /// Завершает Telegram-вход. Вместе с requestId отправляется криптографический
    /// идентификатор этого устройства (сервер хранит только его хеш): при первом
    /// входе аккаунт автоматически привязывается к устройству, повторный вход с
    /// него проходит как обычно, а вход с чужого устройства сервер отклоняет —
    /// это приходит как <see cref="DeviceConflictException"/>.
    /// </summary>
    public async Task<SessionUser> CompleteTelegramLoginAsync(string requestId, CancellationToken ct = default)
    {
        EnsureSecure();
        using var response = await Http.PostAsJsonAsync(_baseUrl + "/api/v1/auth/telegram/complete",
            new { requestId, deviceId = DeviceIdentity.GetDeviceId(), deviceLabel = DeviceIdentity.GetDeviceLabel() }, ct);

        if ((int)response.StatusCode == StatusCodes409Conflict)
            throw new DeviceConflictException(await MessageAsync(response,
                "Аккаунт привязан к другому устройству. Отвяжите его через Telegram-бота и войдите снова.", ct));

        if (!response.IsSuccessStatusCode) throw await ErrorAsync(response, "Telegram-авторизация не подтверждена.", ct);
        var result = await response.Content.ReadFromJsonAsync<SessionLogin>(cancellationToken: ct)
                     ?? throw new InvalidDataException("Сервер вернул пустую сессию.");
        SaveToken(result.Token);
        CurrentUser = result.User;
        Remember(result.Token, result.User);
        return result.User;
    }

    private const int StatusCodes409Conflict = 409;

    private static async Task<string> MessageAsync(HttpResponseMessage response, string fallback, CancellationToken ct)
    {
        try
        {
            using var json = await JsonDocument.ParseAsync(await response.Content.ReadAsStreamAsync(ct), cancellationToken: ct);
            if (json.RootElement.TryGetProperty("message", out var message) && message.GetString() is { Length: > 0 } text)
                return text;
        }
        catch { }
        return fallback;
    }

    public async Task<SessionChallenge> StartDevelopmentLoginAsync(string displayName, CancellationToken ct = default)
    {
        EnsureSecure();
        using var response = await Http.PostAsJsonAsync(_baseUrl + "/api/v1/auth/dev/start", new { displayName }, ct);
        if (!response.IsSuccessStatusCode) throw await ErrorAsync(response, "Локальный Development-вход недоступен.", ct);
        return await response.Content.ReadFromJsonAsync<SessionChallenge>(cancellationToken: ct)
               ?? throw new InvalidDataException("Сервер вернул пустой запрос входа.");
    }

    public async Task<SessionUser> CompleteDevelopmentLoginAsync(string requestId, string code, CancellationToken ct = default)
    {
        EnsureSecure();
        using var response = await Http.PostAsJsonAsync(_baseUrl + "/api/v1/auth/dev/complete", new { requestId, code }, ct);
        if (!response.IsSuccessStatusCode) throw await ErrorAsync(response, "Код Development-входа недействителен или истёк.", ct);
        var result = await response.Content.ReadFromJsonAsync<SessionLogin>(cancellationToken: ct)
                     ?? throw new InvalidDataException("Сервер вернул пустую сессию.");
        SaveToken(result.Token);
        CurrentUser = result.User;
        Remember(result.Token, result.User);
        return result.User;
    }

    public void ApplyAuthorization(HttpRequestMessage request)
    {
        if (!_secure) return;
        var token = LoadToken();
        if (!string.IsNullOrWhiteSpace(token)) request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
    }

    /// <summary>
    /// Задаёт токен сессии напрямую, в обход DPAPI-файла. Только для
    /// интеграционных тестов: настоящие входы пишут токен через SaveToken.
    /// </summary>
    internal void SetSessionTokenForTests(string token)
    {
        _testToken = token;
        _hasToken = true;
    }

    private string? _testToken;
    private bool _hasToken;

    private string? LoadToken()
    {
        if (_hasToken) return _testToken;
        try
        {
            if (!File.Exists(TokenFile)) return null;
            var clear = ProtectedData.Unprotect(File.ReadAllBytes(TokenFile), null, DataProtectionScope.CurrentUser);
            try { return Encoding.UTF8.GetString(clear); }
            finally { CryptographicOperations.ZeroMemory(clear); }
        }
        catch { return null; }
    }

    public async Task<SessionUser?> RestoreAsync(CancellationToken ct = default)
    {
        var token = LoadToken();
        if (!_secure || string.IsNullOrWhiteSpace(token)) return CurrentUser = null;
        using var request = new HttpRequestMessage(HttpMethod.Get, _baseUrl + "/api/v1/auth/session");
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
        HttpResponseMessage response;
        try
        {
            response = await Http.SendAsync(request, ct);
        }
        catch (HttpRequestException)
        {
            // Сервер недоступен: это не отзыв сессии. Токен сохраняем —
            // офлайн-запуск не должен выкидывать пользователя из аккаунта,
            // вход восстановится, когда сервер снова будет доступен
            return CurrentUser = null;
        }
        using (response)
        {
            if (!response.IsSuccessStatusCode && (int)response.StatusCode is 401 or 403)
            {
                // Сервер ответил и отверг токен: сессия действительно
                // недействительна, сохранять её больше нельзя
                ClearToken();
                ForgetToken(token);
                return CurrentUser = null;
            }
            if (!response.IsSuccessStatusCode) return CurrentUser = null;
            CurrentUser = await response.Content.ReadFromJsonAsync<SessionUser>(cancellationToken: ct);
            // Сессия из прошлых версий (до списка аккаунтов) тоже попадает в список
            if (CurrentUser != null) Remember(token, CurrentUser);
            return CurrentUser;
        }
    }

    // ---------------------------------------------------------------- Несколько аккаунтов

    /// <summary>
    /// Несколько аккаунтов — инструмент владельца для проверки ролей: доступен, если среди
    /// аккаунтов этого компьютера есть Owner (так из тестового аккаунта можно вернуться к своему).
    /// У остальных пользователей, как и раньше, один аккаунт.
    /// </summary>
    public bool CanUseSeveralAccounts => IsOwner(CurrentUser?.Role) || LoadAccounts().Any(a => IsOwner(a.Role));

    private static bool IsOwner(string? role) => string.Equals(role, "Owner", StringComparison.OrdinalIgnoreCase);

    /// <summary>Сохранённые аккаунты, кроме текущего: на них можно переключиться из меню.</summary>
    public IReadOnlyList<SavedAccount> OtherAccounts() =>
        !CanUseSeveralAccounts ? Array.Empty<SavedAccount>() :
        LoadAccounts()
            .Where(a => a.UserId != CurrentUser?.Id)
            .Select(a => new SavedAccount(a.UserId, a.DisplayName, a.Role, a.IsBetaTester, a.CustomRoles))
            .ToList();

    /// <summary>
    /// Переключает приложение на сохранённый аккаунт. Сессия проверяется сервером; если она
    /// отозвана или сервер недоступен, остаётся прежний аккаунт и возвращается null.
    /// </summary>
    public async Task<SessionUser?> SwitchToAsync(long userId, CancellationToken ct = default)
    {
        var target = LoadAccounts().FirstOrDefault(a => a.UserId == userId);
        if (target == null) return null;

        var previous = LoadToken();
        var previousUser = CurrentUser;
        SaveToken(target.Token);
        var user = await RestoreAsync(ct);
        if (user != null) return user;

        // Не вышло: возвращаем прежнюю сессию как была
        if (!string.IsNullOrWhiteSpace(previous)) SaveToken(previous);
        else ClearToken();
        CurrentUser = previousUser;
        return null;
    }

    private sealed class StoredAccount
    {
        public long UserId { get; set; }
        public string DisplayName { get; set; } = "";
        public string Role { get; set; } = "User";
        public bool IsBetaTester { get; set; }
        public List<string> CustomRoles { get; set; } = new();
        public string Token { get; set; } = "";
    }

    private static string AccountsFile => Path.Combine(AppPaths.UserDataFolder, "accounts.bin");

    private List<StoredAccount> LoadAccounts()
    {
        if (_hasToken) return new List<StoredAccount>();
        try
        {
            if (!File.Exists(AccountsFile)) return new List<StoredAccount>();
            var clear = ProtectedData.Unprotect(File.ReadAllBytes(AccountsFile), null, DataProtectionScope.CurrentUser);
            try { return JsonSerializer.Deserialize<List<StoredAccount>>(clear) ?? new List<StoredAccount>(); }
            finally { CryptographicOperations.ZeroMemory(clear); }
        }
        catch { return new List<StoredAccount>(); }
    }

    private void SaveAccounts(List<StoredAccount> accounts)
    {
        if (_hasToken) return;
        try
        {
            Directory.CreateDirectory(AppPaths.UserDataFolder);
            var clear = JsonSerializer.SerializeToUtf8Bytes(accounts);
            File.WriteAllBytes(AccountsFile, ProtectedData.Protect(clear, null, DataProtectionScope.CurrentUser));
            CryptographicOperations.ZeroMemory(clear);
        }
        catch { /* список аккаунтов — удобство: без него остаётся обычный вход */ }
    }

    private void Remember(string token, SessionUser user)
    {
        var accounts = LoadAccounts();
        accounts.RemoveAll(a => a.UserId == user.Id || a.Token == token);
        // Без владельца на этом компьютере хранится только текущий вход, как до списка аккаунтов
        if (!IsOwner(user.Role) && !accounts.Any(a => IsOwner(a.Role))) accounts.Clear();
        accounts.Insert(0, new StoredAccount
        {
            UserId = user.Id, DisplayName = user.DisplayName, Role = user.Role,
            IsBetaTester = user.IsBetaTester, CustomRoles = user.CustomRoles.ToList(), Token = token
        });
        SaveAccounts(accounts);
    }

    private void ForgetToken(string? token)
    {
        if (string.IsNullOrEmpty(token)) return;
        var accounts = LoadAccounts();
        if (accounts.RemoveAll(a => a.Token == token) > 0) SaveAccounts(accounts);
    }

    public async Task LogoutAsync(CancellationToken ct = default)
    {
        var token = LoadToken();
        try
        {
            if (_secure && !string.IsNullOrWhiteSpace(token))
            {
                using var request = new HttpRequestMessage(HttpMethod.Post, _baseUrl + "/api/v1/auth/logout");
                request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
                using var response = await Http.SendAsync(request, ct);
            }
        }
        catch (Exception ex) when (ex is HttpRequestException or TaskCanceledException)
        {
            // Сервер недоступен: сессия на нём истечёт сама, а локально выходим в любом случае
        }
        finally
        {
            ClearToken();
            ForgetToken(token);
            CurrentUser = null;
        }
    }

    private static async Task<InvalidOperationException> ErrorAsync(HttpResponseMessage response, string fallback, CancellationToken ct)
    {
        try
        {
            using var json = await JsonDocument.ParseAsync(await response.Content.ReadAsStreamAsync(ct), cancellationToken: ct);
            if (json.RootElement.TryGetProperty("message", out var message) && message.GetString() is { Length: > 0 } text)
                return new InvalidOperationException(text);
        }
        catch { }
        return new InvalidOperationException($"{fallback} (HTTP {(int)response.StatusCode})");
    }

    private static string TokenFile => Path.Combine(AppPaths.UserDataFolder, "session.bin");
    private static void SaveToken(string token)
    {
        Directory.CreateDirectory(AppPaths.UserDataFolder);
        var input = Encoding.UTF8.GetBytes(token);
        File.WriteAllBytes(TokenFile, ProtectedData.Protect(input, null, DataProtectionScope.CurrentUser));
        CryptographicOperations.ZeroMemory(input);
    }
    private static void ClearToken() { try { if (File.Exists(TokenFile)) File.Delete(TokenFile); } catch { } }
}

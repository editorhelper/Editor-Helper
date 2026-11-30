using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Text.Json;
using EditorHelper.Services;
using Microsoft.Extensions.DependencyInjection;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Несколько аккаунтов на одном компьютере: приложение помнит все входы, переключается
/// между ними без нового входа, переживает перезапуск, а отозванную сессию убирает из списка.
/// </summary>
public static partial class Program
{
    private static async Task TestMultiAccountAsync()
    {
        Section("Several accounts on one computer");

        foreach (var file in new[] { "session.bin", "accounts.bin" })
            File.Delete(Path.Combine(AppPaths.UserDataFolder, file));

        await using var server = await StartPlainServerAsync();
        using var http = new HttpClient();

        async Task<SessionUser> LoginAsync(SessionService session, string name)
        {
            using var start = await http.PostAsJsonAsync(server.BaseUrl + "/api/v1/auth/dev/start", new { displayName = name });
            using var json = JsonDocument.Parse(await start.Content.ReadAsStringAsync());
            return await session.CompleteDevelopmentLoginAsync(
                json.RootElement.GetProperty("requestId").GetString()!, json.RootElement.GetProperty("code").GetString()!);
        }

        async Task<string?> WhoAmIAsync(SessionService session)
        {
            using var request = new HttpRequestMessage(HttpMethod.Get, server.BaseUrl + "/api/v1/auth/session");
            session.ApplyAuthorization(request);
            using var response = await http.SendAsync(request);
            if (!response.IsSuccessStatusCode) return null;
            using var json = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
            return json.RootElement.GetProperty("displayName").GetString();
        }

        // Обычный пользователь: как раньше, один аккаунт — новый вход заменяет прежний
        var plain = new SessionService(server.BaseUrl);
        await LoginAsync(plain, "Plain One");
        await LoginAsync(plain, "Plain Two");
        var plainRestarted = new SessionService(server.BaseUrl);
        await plainRestarted.RestoreAsync();
        Check("a regular user keeps one account: no switching, the old login is not stored",
              !plainRestarted.CanUseSeveralAccounts && plainRestarted.OtherAccounts().Count == 0 && plainRestarted.CurrentUser?.DisplayName == "Plain Two");
        await plainRestarted.LogoutAsync();

        // Владелец: сессия владельца уже на компьютере (как после обычного входа)
        var store = server.App.Services.GetRequiredService<EditorHelper.Server.Auth.IdentityStore>();
        var ownerLogin = await OwnerSessionAsync(store);
        var ownerBytes = System.Text.Encoding.UTF8.GetBytes(ownerLogin.Token);
        File.WriteAllBytes(Path.Combine(AppPaths.UserDataFolder, "session.bin"),
            System.Security.Cryptography.ProtectedData.Protect(ownerBytes, null, System.Security.Cryptography.DataProtectionScope.CurrentUser));

        var app = new SessionService(server.BaseUrl);
        var owner = (await app.RestoreAsync())!;
        Check("the owner can use several accounts", app.CanUseSeveralAccounts && owner.Role == "Owner");

        var a = await LoginAsync(app, "Account A");
        var b = await LoginAsync(app, "Account B");
        Check("after adding test accounts the owner and the first one stay in the list",
              app.CurrentUser?.Id == b.Id && app.OtherAccounts().Select(x => x.UserId).OrderBy(x => x).SequenceEqual(new[] { owner.Id, a.Id }.OrderBy(x => x)));

        // Перезапуск приложения: активный аккаунт и список на месте
        var restarted = new SessionService(server.BaseUrl);
        var restored = await restarted.RestoreAsync();
        Check("after a restart the active account and the saved list are restored (switching works from a test account)",
              restored?.Id == b.Id && restarted.CanUseSeveralAccounts && restarted.OtherAccounts().Any(x => x.DisplayName == "Account A"));

        var switched = await restarted.SwitchToAsync(a.Id);
        Check("switching makes requests go as the other account without a new login",
              switched?.Id == a.Id && await WhoAmIAsync(restarted) == "Account A" && restarted.OtherAccounts().Any(x => x.UserId == b.Id));

        // Сессию A отзывают (например, выход на сервере): переключиться на неё уже нельзя
        using (var logoutA = new HttpRequestMessage(HttpMethod.Post, server.BaseUrl + "/api/v1/auth/logout"))
        {
            restarted.ApplyAuthorization(logoutA);
            (await http.SendAsync(logoutA)).Dispose();
        }
        await restarted.SwitchToAsync(b.Id);
        var failed = await restarted.SwitchToAsync(a.Id);
        Check("a revoked account cannot be switched to: the current one stays and the dead entry is dropped",
              failed == null && restarted.CurrentUser?.Id == b.Id && await WhoAmIAsync(restarted) == "Account B" &&
              restarted.OtherAccounts().All(x => x.UserId != a.Id));

        var back = await restarted.SwitchToAsync(owner.Id);
        Check("from a test account the owner switches back to his own", back?.Id == owner.Id && await WhoAmIAsync(restarted) == owner.DisplayName);
        await restarted.SwitchToAsync(b.Id);

        await restarted.LogoutAsync();
        Check("signing out removes the account from the list", !restarted.IsAuthenticated && restarted.OtherAccounts().All(x => x.UserId != b.Id));

        var stored = await File.ReadAllBytesAsync(Path.Combine(AppPaths.UserDataFolder, "accounts.bin"));
        Check("saved accounts are encrypted on disk (no plain names or tokens)",
              !System.Text.Encoding.UTF8.GetString(stored).Contains("Account"));
    }
}

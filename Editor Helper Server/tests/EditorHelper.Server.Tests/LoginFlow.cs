using EditorHelper.Server.Auth;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Вход в тестах так, как он идёт в жизни: приложение начинает вход со своим устройством,
/// человек жмёт Start и «Да, войти» в боте (привилегированный аккаунт на новом устройстве выбирает число), приложение
/// завершает вход. Сервер принимает решения сам, тесты только играют роли.
/// </summary>
internal static class LoginFlow
{
    public const string DefaultDevice = "DEFAULT-DEVICE-HASH";

    public static Task<TelegramAuthChallenge> StartAsync(
        IdentityStore store, string? device = null, string? label = "Test PC", string? ip = "203.0.113.7") =>
        store.StartTelegramAuthAsync(TimeSpan.FromMinutes(2), device ?? DefaultDevice, label, ip);

    /// <summary>
    /// Человек нажал Start в боте и «Да, войти»; если бот вместо этого спросил число
    /// (первая привязка привилегированного аккаунта), нажал правильное.
    /// </summary>
    public static async Task<StartOutcome> ConfirmAsync(
        IdentityStore store, string requestId, long telegramId, string? device = null,
        string? username = null, string? firstName = null, string? chatId = null)
    {
        var started = await store.BeginTelegramConfirmationAsync(
            requestId, telegramId, username ?? "user" + telegramId, firstName ?? "User", chatId ?? telegramId.ToString());

        if (started.Outcome == StartOutcome.AskConfirm)
            started = await store.ConfirmTelegramLoginAsync(requestId, telegramId);

        if (started.Outcome != StartOutcome.NeedsNumber) return started.Outcome;

        var result = await store.ConfirmTelegramNumberAsync(requestId, telegramId, started.Number!.Value);
        return result == LoginCodeResult.Confirmed ? StartOutcome.Confirmed : StartOutcome.NotFound;
    }

    public static async Task<TelegramAuthOutcome> LoginAsync(
        IdentityStore store, long telegramId, string? device = null, long? ownerId = null, string? label = null, string? username = null)
    {
        var challenge = await StartAsync(store, device, label);
        var outcome = await ConfirmAsync(store, challenge.RequestId, telegramId, device, username);
        if (outcome != StartOutcome.Confirmed) return TelegramAuthOutcome.Failed;
        return await store.CompleteTelegramAuthAsync(challenge.RequestId, ownerId, device ?? DefaultDevice, label);
    }
}

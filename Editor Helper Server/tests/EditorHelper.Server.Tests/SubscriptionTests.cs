using System.Text.Json;
using EditorHelper.Server.Auth;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Обязательная подписка на канал: проверяет и просит подписаться только бот. Приложению сервер
/// не отдаёт ни одного слова про подписку, а без подтверждённой подписки вход не завершается.
/// </summary>
public static partial class Program
{
    private static async Task TestChannelSubscriptionAsync()
    {
        Section("Channel subscription (checked by the bot only)");

        await using var bot = await FakeBotApi.StartAsync();
        bot.ChannelStatus[1] = "administrator";   // сам бот (getMe отдаёт id 1) админ канала, иначе он не стартует
        await using var server = await StartPlainServerAsync(c =>
        {
            c.TelegramToken = FakeBotApi.Token;
            c.TelegramApiBase = bot.BaseUrl;
            c.TelegramBotUsername = "eh_test_bot";
            c.TelegramChannel = "-1001234567890";
            c.TelegramChannelUrl = "https://t.me/eh_test_channel";
            c.UsePolling = true;
        });
        var url = server.BaseUrl;
        const string Ask = "Войти в Editor Helper?";

        async Task<string> NewLoginAsync(char device)
        {
            var started = await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = DeviceId(device), deviceLabel = "PC-" + device });
            return started.Json.GetProperty("requestId").GetString()!;
        }
        async Task<JsonElement> StateAsync(string rid, char device) => await StatusHttpAsync(url, rid, DeviceId(device));
        async Task<(int Status, JsonElement Json)> CompleteAsync(string rid, char device) =>
            await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = DeviceId(device), deviceLabel = "PC-" + device });
        async Task<bool> StartAsync(long user, string rid, string expected)
        {
            var before = bot.CountSent(user.ToString(), expected);
            bot.Message(user, "/start " + rid);
            return await bot.WaitNewAsync(user.ToString(), expected, before);
        }
        async Task<bool> PressAsync(long user, string data, string expected)
        {
            var before = bot.CountSent(user.ToString(), expected);
            bot.Callback(user, data);
            return await bot.WaitNewAsync(user.ToString(), expected, before);
        }
        // Всё, что сервер отдаёт приложению, не должно упоминать подписку или канал
        static bool Neutral(JsonElement json)
        {
            var text = json.GetRawText().ToLowerInvariant();
            return !text.Contains("подпис") && !text.Contains("канал") && !text.Contains("channel") && !text.Contains("subscri");
        }
        string AllSent(long user) => string.Join("\n", bot.Sent.Where(m => m.Chat == user.ToString()).Select(m => m.Text));

        // ---------------------------------------------------------- 1. не подписан
        const long anna = 901;
        var ridA = await NewLoginAsync('a');
        Check("1: an unsubscribed user is asked to subscribe", await StartAsync(anna, ridA, "подпишитесь на наш канал"), "sent: " + AllSent(anna) + " | getChatMember calls: " + bot.ChatMemberCalls);
        var links = bot.LinkButtons("901", "подпишитесь");
        Check("1: the message has a Subscribe button with the channel link", links.Count == 1 && links[0].Url == "https://t.me/eh_test_channel" && links[0].Text.Contains("Подписаться"));
        Check("1: and a Check subscription button", bot.Buttons("901", "подпишитесь").Contains($"login:sub:{ridA}"));
        Check("1: no Yes button is offered yet", !bot.Buttons("901", "подпишитесь").Any(b => b.StartsWith("login:yes:")));
        var stateA = await StateAsync(ridA, 'a');
        Check("1: the app only sees a neutral waiting state", stateA.GetProperty("status").GetString() == "waiting" && Neutral(stateA));
        var completeA = await CompleteAsync(ridA, 'a');
        Check("1: the login cannot be completed", completeA.Status == 401 && Neutral(completeA.Json), completeA.Status + " " + completeA.Json);

        // ---------------------------------------------------------- 3. «Проверить подписку», не подписавшись
        var answeredBefore = bot.CountAnswered("Подписка не найдена");
        var promptsBefore = bot.CountSent("901", "подпишитесь на наш канал");
        bot.Callback(anna, $"login:sub:{ridA}");
        Check("3: Check subscription without subscribing answers that it was not found", await bot.WaitAnsweredAsync("Подписка не найдена", answeredBefore));
        Check("3: and offers to subscribe again", await bot.WaitNewAsync("901", "подпишитесь на наш канал", promptsBefore));
        Check("3: still nothing to confirm", !bot.Buttons("901", "подпишитесь").Any(b => b.StartsWith("login:yes:")) && (await CompleteAsync(ridA, 'a')).Status == 401);
        var forgedBefore = bot.CountAnswered("устарел");
        bot.Callback(anna, $"login:yes:{ridA}");
        await Task.Delay(500);
        Check("3: a forged Yes does not log in an unsubscribed user", (await CompleteAsync(ridA, 'a')).Status == 401 && (await StateAsync(ridA, 'a')).GetProperty("status").GetString() == "waiting");

        // ---------------------------------------------------------- 2. подписался
        bot.ChannelStatus[anna] = "member";
        Check("2: after subscribing the check lets the login continue", await PressAsync(anna, $"login:sub:{ridA}", Ask));
        Check("2: the subscription is acknowledged", bot.CountAnswered("Подписка подтверждена") > 0);
        Check("2: the app is now waiting for the Yes button", (await StateAsync(ridA, 'a')).GetProperty("status").GetString() == "confirm");
        Check("2: Yes confirms", await PressAsync(anna, $"login:yes:{ridA}", "Вход подтверждён"));
        var doneA = await CompleteAsync(ridA, 'a');
        Check("6: the user gets a proper session", doneA.Status == 200 && doneA.Json.GetProperty("user").GetProperty("role").GetString() == "User" && await SessionStatusAsync(url, doneA.Json.GetProperty("token").GetString()!) == 200);
        Check("5: the bot never talked about the app, the app never heard about the channel", Neutral(doneA.Json) && Neutral(await StateAsync(ridA, 'a')));

        // ---------------------------------------------------------- 4. Telegram API недоступен
        const long boris = 902;
        bot.ChannelStatus[boris] = "member";
        bot.ChatMemberFails = true;
        var ridB = await NewLoginAsync('b');
        Check("4: when Telegram cannot answer the user is asked to retry", await StartAsync(boris, ridB, "Не удалось проверить подписку"));
        Check("4: the user is NOT treated as subscribed (no Yes button)", !bot.Buttons("902", "Не удалось проверить подписку").Any(b => b.StartsWith("login:yes:")));
        Check("4: a Check subscription button is offered", bot.Buttons("902", "Не удалось проверить подписку").Contains($"login:sub:{ridB}"));
        Check("4: no Subscribe link for an API error", bot.LinkButtons("902", "Не удалось проверить подписку").Count == 0);
        var stateB = await StateAsync(ridB, 'b');
        Check("4: the app sees nothing but a neutral state", stateB.GetProperty("status").GetString() == "waiting" && Neutral(stateB));
        var failedComplete = await CompleteAsync(ridB, 'b');
        Check("4: login cannot be completed while the check fails", failedComplete.Status == 401 && Neutral(failedComplete.Json));
        bot.ChatMemberFails = false;
        Check("4: after Telegram recovers the retry button continues the login", await PressAsync(boris, $"login:sub:{ridB}", Ask));

        // ---------------------------------------------------------- 7. подписку сняли после Start
        const long vera = 903;
        bot.ChannelStatus[vera] = "member";
        var ridV = await NewLoginAsync('c');
        await StartAsync(vera, ridV, Ask);
        bot.ChannelStatus[vera] = "left";
        var answeredYes = bot.CountAnswered("Подписка не найдена");
        bot.Callback(vera, $"login:yes:{ridV}");
        Check("7: unsubscribing between Start and Yes is caught", await bot.WaitAnsweredAsync("Подписка не найдена", answeredYes));
        Check("7: the login stays unconfirmed", (await StateAsync(ridV, 'c')).GetProperty("status").GetString() == "confirm" && (await CompleteAsync(ridV, 'c')).Status == 401);

        // ---------------------------------------------------------- 8. второй замок на сервере
        const long gleb = 904;
        bot.ChannelStatus[gleb] = "member";
        var ridG = await NewLoginAsync('d');
        await StartAsync(gleb, ridG, Ask);
        await PressAsync(gleb, $"login:yes:{ridG}", "Вход подтверждён");
        bot.ChannelStatus[gleb] = "left";
        var late = await CompleteAsync(ridG, 'd');
        Check("8: unsubscribing after the bot confirmed still blocks completion, without channel talk", late.Status == 401 && Neutral(late.Json), late.Status + " " + late.Json);
        bot.ChatMemberFails = true;
        var lateFail = await CompleteAsync(ridG, 'd');
        Check("8: a failing check at completion blocks it too (503, neutral)", lateFail.Status == 503 && Neutral(lateFail.Json), lateFail.Status + " " + lateFail.Json);
        bot.ChatMemberFails = false;
        bot.ChannelStatus[gleb] = "member";
        Check("8: once subscribed again the same confirmed login completes", (await CompleteAsync(ridG, 'd')).Status == 200);

        // ---------------------------------------------------------- статусы канала
        foreach (var (status, ok) in new[] { ("member", true), ("administrator", true), ("creator", true), ("left", false), ("kicked", false), ("restricted", false) })
        {
            const long probe = 910;
            bot.ChannelStatus[probe] = status;
            var rid = await NewLoginAsync('e');
            var asked = await StartAsync(probe, rid, ok ? Ask : "подпишитесь на наш канал");
            Check($"status \"{status}\" is {(ok ? "accepted" : "refused")}", asked);
            await PressAsync(probe, $"login:notme:{rid}", "Вход отменён");
        }

        // у пользователя в сообщениях бота нет технических подробностей
        Check("the bot messages carry no IP addresses", !AllSent(anna).Contains("127.0.0.1") && !AllSent(anna).Contains("IP "));
    }
}

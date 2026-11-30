using System.Collections.Concurrent;
using System.Text.Json;
using EditorHelper.Server.Auth;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Сквозные сценарии входа: настоящий сервер и настоящий бот, а Telegram подменён фейком,
/// который отдаёт «нажатия» людей и записывает всё, что бот им ответил.
/// </summary>
public static partial class Program
{
    private sealed class FakeBotApi : IAsyncDisposable
    {
        public const string Token = "123456789:fake-telegram-test-token";
        private readonly WebApplication _app;
        private readonly ConcurrentQueue<string> _updates = new();
        private int _updateId = 9000;

        public ConcurrentQueue<(string Chat, string Text, string? Markup)> Sent { get; } = new();
        public ConcurrentQueue<string> Answered { get; } = new();
        public string BaseUrl { get; }

        /// <summary>Статус пользователя в канале (member, left...). Нет записи: left.</summary>
        public ConcurrentDictionary<long, string> ChannelStatus { get; } = new();
        /// <summary>Telegram не отвечает на getChatMember (бот не админ, сеть, лимиты).</summary>
        public volatile bool ChatMemberFails;
        public int ChatMemberCalls;
        /// <summary>Сколько первых вызовов getMe провалить (сбой сети при старте).</summary>
        public int GetMeFailures;

        private FakeBotApi(WebApplication app, string baseUrl) { _app = app; BaseUrl = baseUrl; }

        public static async Task<FakeBotApi> StartAsync()
        {
            var port = FakeTelegram.GetFreePort();
            var url = $"http://127.0.0.1:{port}";
            var builder = WebApplication.CreateSlimBuilder(Array.Empty<string>());
            builder.Logging.ClearProviders();
            builder.WebHost.UseUrls(url);
            var app = builder.Build();
            var fake = new FakeBotApi(app, url);

            app.MapPost("/bot{token}/{method}", async (HttpContext context, string token, string method) =>
            {
                if (token != Token) { context.Response.StatusCode = 401; return; }

                string result;
                switch (method)
                {
                    case "getMe":
                        if (Interlocked.Decrement(ref fake.GetMeFailures) >= 0)
                        {
                            // Telegram временно недоступен при запуске сервиса
                            context.Response.StatusCode = 502;
                            return;
                        }
                        result ="{\"ok\":true,\"result\":{\"id\":1,\"is_bot\":true,\"first_name\":\"Bot\",\"username\":\"eh_test_bot\"}}";
                        break;
                    case "getUpdates":
                        var batch = new List<string>();
                        while (fake._updates.TryDequeue(out var u)) batch.Add(u);
                        if (batch.Count == 0) await Task.Delay(150);
                        result = "{\"ok\":true,\"result\":[" + string.Join(",", batch) + "]}";
                        break;
                    case "sendMessage":
                        using (var doc = await JsonDocument.ParseAsync(context.Request.Body))
                        {
                            var chat = doc.RootElement.GetProperty("chat_id").ToString();
                            var markup = doc.RootElement.TryGetProperty("reply_markup", out var m) ? m.GetRawText() : null;
                            fake.Sent.Enqueue((chat, doc.RootElement.GetProperty("text").GetString() ?? "", markup));
                            result = $"{{\"ok\":true,\"result\":{{\"message_id\":1,\"chat\":{{\"id\":{chat},\"type\":\"private\"}}}}}}";
                        }
                        break;
                    case "getChat":
                        result = "{\"ok\":true,\"result\":{\"id\":-1001234567890,\"type\":\"channel\",\"title\":\"Test channel\"}}";
                        break;
                    case "getChatMember":
                        using (var doc = await JsonDocument.ParseAsync(context.Request.Body))
                        {
                            Interlocked.Increment(ref fake.ChatMemberCalls);
                            var user = long.Parse(doc.RootElement.GetProperty("user_id").ToString());
                            if (fake.ChatMemberFails)
                            {
                                context.Response.StatusCode = 400;
                                context.Response.ContentType = "application/json";
                                await context.Response.WriteAsync("{\"ok\":false,\"error_code\":400,\"description\":\"Bad Request: member list is inaccessible\"}");
                                return;
                            }
                            var status = fake.ChannelStatus.TryGetValue(user, out var st) ? st : "left";
                            result = $"{{\"ok\":true,\"result\":{{\"status\":\"{status}\",\"user\":{{\"id\":{user},\"is_bot\":false,\"first_name\":\"T\"}}}}}}";
                        }
                        break;
                    case "answerCallbackQuery":
                        using (var doc = await JsonDocument.ParseAsync(context.Request.Body))
                            fake.Answered.Enqueue(doc.RootElement.TryGetProperty("text", out var t) ? t.GetString() ?? "" : "");
                        result = "{\"ok\":true,\"result\":true}";
                        break;
                    default:
                        result = "{\"ok\":true,\"result\":true}";
                        break;
                }
                context.Response.ContentType = "application/json";
                await context.Response.WriteAsync(result);
            });

            await app.StartAsync();
            return fake;
        }

        public void Message(long userId, string text) => _updates.Enqueue(
            $"{{\"update_id\":{Interlocked.Increment(ref _updateId)},\"message\":{{\"message_id\":1,\"from\":{{\"id\":{userId},\"is_bot\":false,\"first_name\":\"T\",\"username\":\"u{userId}\"}},\"chat\":{{\"id\":{userId},\"type\":\"private\"}},\"text\":{JsonSerializer.Serialize(text)}}}}}");

        public void Callback(long userId, string data) => _updates.Enqueue(
            $"{{\"update_id\":{Interlocked.Increment(ref _updateId)},\"callback_query\":{{\"id\":\"cb{_updateId}\",\"from\":{{\"id\":{userId},\"is_bot\":false,\"first_name\":\"T\",\"username\":\"u{userId}\"}},\"message\":{{\"message_id\":1,\"chat\":{{\"id\":{userId},\"type\":\"private\"}}}},\"data\":{JsonSerializer.Serialize(data)}}}}}");

        public int CountSent(string chat, string contains) => Sent.Count(m => m.Chat == chat && m.Text.Contains(contains));

        public async Task<bool> WaitNewAsync(string chat, string contains, int before, int seconds = 12)
        {
            var deadline = DateTime.UtcNow.AddSeconds(seconds);
            while (DateTime.UtcNow < deadline)
            {
                if (CountSent(chat, contains) > before) return true;
                await Task.Delay(100);
            }
            return false;
        }

        public async Task<bool> WaitSentAsync(string chat, string contains, int seconds = 12) => await WaitNewAsync(chat, contains, 0, seconds);

        public async Task<bool> WaitAnsweredAsync(string contains, int before = 0, int seconds = 12)
        {
            var deadline = DateTime.UtcNow.AddSeconds(seconds);
            while (DateTime.UtcNow < deadline)
            {
                if (Answered.Count(a => a.Contains(contains)) > before) return true;
                await Task.Delay(100);
            }
            return false;
        }

        public int CountAnswered(string contains) => Answered.Count(a => a.Contains(contains));

        /// <summary>Кнопки последнего сообщения с этим текстом: callback_data каждой.</summary>
        public List<string> Buttons(string chat, string contains)
        {
            var message = Sent.Where(m => m.Chat == chat && m.Text.Contains(contains) && m.Markup != null).LastOrDefault();
            var result = new List<string>();
            if (message.Markup == null) return result;
            using var doc = JsonDocument.Parse(message.Markup);
            foreach (var row in doc.RootElement.GetProperty("inline_keyboard").EnumerateArray())
                foreach (var button in row.EnumerateArray())
                    if (button.TryGetProperty("callback_data", out var data)) result.Add(data.GetString() ?? "");
            return result;
        }

        /// <summary>Кнопки-ссылки последнего сообщения с этим текстом: (подпись, адрес).</summary>
        public List<(string Text, string Url)> LinkButtons(string chat, string contains)
        {
            var message = Sent.Where(m => m.Chat == chat && m.Text.Contains(contains) && m.Markup != null).LastOrDefault();
            var result = new List<(string, string)>();
            if (message.Markup == null) return result;
            using var doc = JsonDocument.Parse(message.Markup);
            foreach (var row in doc.RootElement.GetProperty("inline_keyboard").EnumerateArray())
                foreach (var button in row.EnumerateArray())
                    if (button.TryGetProperty("url", out var url))
                        result.Add((button.GetProperty("text").GetString() ?? "", url.GetString() ?? ""));
            return result;
        }

        public async ValueTask DisposeAsync() { await _app.StopAsync(); await _app.DisposeAsync(); }
    }

    /// <summary>
    /// На VPS после перезапуска сеть до api.telegram.org однажды пропала на минуту, бот упал
    /// на первой попытке и больше не поднимался до следующего рестарта сервиса.
    /// </summary>
    private static async Task TestBotStartupRetryAsync()
    {
        Section("Bot survives Telegram being unreachable at startup");

        var (initial, max) = (EditorHelper.Server.Telegram.TelegramBotService.StartupRetryInitial, EditorHelper.Server.Telegram.TelegramBotService.StartupRetryMax);
        EditorHelper.Server.Telegram.TelegramBotService.StartupRetryInitial = TimeSpan.FromMilliseconds(200);
        EditorHelper.Server.Telegram.TelegramBotService.StartupRetryMax = TimeSpan.FromMilliseconds(400);
        try
        {
            await using var bot = await FakeBotApi.StartAsync();
            bot.GetMeFailures = 3;
            await using var server = await StartPlainServerAsync(c =>
            {
                c.TelegramToken = FakeBotApi.Token;
                c.TelegramApiBase = bot.BaseUrl;
                c.TelegramBotUsername = "eh_test_bot";
                c.UsePolling = true;
            });

            var started = await PostJsonAsync(server.BaseUrl, "/api/v1/auth/telegram/start", new { deviceId = DeviceId('r'), deviceLabel = "PC-r" });
            var rid = started.Json.GetProperty("requestId").GetString()!;
            bot.Message(424242, "/start " + rid);
            Check("after three failed startup attempts the bot still comes up and answers Start",
                await bot.WaitSentAsync("424242", "", seconds: 20), $"getMe failures left: {bot.GetMeFailures}");
        }
        finally
        {
            EditorHelper.Server.Telegram.TelegramBotService.StartupRetryInitial = initial;
            EditorHelper.Server.Telegram.TelegramBotService.StartupRetryMax = max;
        }
    }

    private static async Task TestBotLoginScenariosAsync()
    {
        Section("Bot login scenarios (fake Telegram, real server and bot)");

        await using var bot = await FakeBotApi.StartAsync();
        await using var server = await StartPlainServerAsync(c =>
        {
            c.TelegramToken = FakeBotApi.Token;
            c.TelegramApiBase = bot.BaseUrl;
            c.TelegramBotUsername = "eh_test_bot";
            c.UsePolling = true;
        });
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var url = server.BaseUrl;

        async Task<string> NewLoginAsync(char device)
        {
            var started = await PostJsonAsync(url, "/api/v1/auth/telegram/start", new { deviceId = DeviceId(device), deviceLabel = "PC-" + device });
            return started.Json.GetProperty("requestId").GetString()!;
        }
        async Task<JsonElement> StateAsync(string rid, char device) => await StatusHttpAsync(url, rid, DeviceId(device));
        async Task<string> StatusOfAsync(string rid, char device) => (await StateAsync(rid, device)).GetProperty("status").GetString()!;
        async Task<(int Status, JsonElement Json)> CompleteHttpAsync(string rid, char device) =>
            await PostJsonAsync(url, "/api/v1/auth/telegram/complete", new { requestId = rid, deviceId = DeviceId(device), deviceLabel = "PC-" + device });

        async Task<bool> PressStartAsync(long user, string rid, string expectedText)
        {
            var before = bot.CountSent(user.ToString(), expectedText);
            bot.Message(user, "/start " + rid);
            return await bot.WaitNewAsync(user.ToString(), expectedText, before);
        }

        const string AskText = "Войти в Editor Helper?";

        async Task<bool> TapYesAsync(long user, string rid)
        {
            var before = bot.CountSent(user.ToString(), "Вход подтверждён");
            bot.Callback(user, $"login:yes:{rid}");
            return await bot.WaitNewAsync(user.ToString(), "Вход подтверждён", before);
        }

        // ------------------------------------------------------------ A. первый вход обычного пользователя: «Да, войти»
        const long alice = 601;
        var ridA = await NewLoginAsync('a');
        Check("A: opening the link asks \"Sign in?\"", await PressStartAsync(alice, ridA, AskText));
        var buttonsA = bot.Buttons("601", AskText);
        Check("A: the bot offers Yes and No, no numbers", buttonsA.Contains($"login:yes:{ridA}") && buttonsA.Contains($"login:deny:{ridA}") && !buttonsA.Any(b => b.StartsWith("login:num:")));
        Check("A: the message shows the device by name only, no network details",
            bot.Sent.Any(m => m.Chat == "601" && m.Text.Contains("PC-a")) && !bot.Sent.Any(m => m.Chat == "601" && (m.Text.Contains("IP ") || m.Text.Contains("127.0.0.1"))));
        var stateA = await StateAsync(ridA, 'a');
        Check("A: the app window is told to wait for the button", stateA.GetProperty("status").GetString() == "confirm" && stateA.GetProperty("number").ValueKind == JsonValueKind.Null);
        Check("A: another device cannot see the attempt", await StatusOfAsync(ridA, 'b') == "expired");
        Check("A: nothing is confirmed before the button is pressed", (await CompleteHttpAsync(ridA, 'a')).Status == 401);

        Check("A: pressing Yes confirms", await TapYesAsync(alice, ridA));
        Check("A: the app sees the confirmation", await StatusOfAsync(ridA, 'a') == "confirmed");
        var doneA = await CompleteHttpAsync(ridA, 'a');
        Check("A: the app gets a session", doneA.Status == 200 && doneA.Json.GetProperty("user").GetProperty("role").GetString() == "User");
        var aliceToken = doneA.Json.GetProperty("token").GetString()!;
        Check("A: the account is bound to this device automatically", (await store.GetDeviceAsync(doneA.Json.GetProperty("user").GetProperty("id").GetInt64()))?.DeviceLabel == "PC-a");
        Check("A: the response carries no address of the user", !doneA.Json.GetRawText().Contains("127.0.0.1"));

        // ------------------------------------------------------------ B. «Нет»
        const long bob = 602;
        var ridB = await NewLoginAsync('c');
        await PressStartAsync(bob, ridB, AskText);
        var beforeB = bot.CountSent("602", "Вход отменён");
        bot.Callback(bob, $"login:deny:{ridB}");
        Check("B: pressing No cancels the login", await bot.WaitNewAsync("602", "Вход отменён", beforeB));
        var stateB = await StateAsync(ridB, 'c');
        Check("B: the app is told it was declined", stateB.GetProperty("status").GetString() == "declined");
        Check("B: no session is possible afterwards", (await CompleteHttpAsync(ridB, 'c')).Status == 401);
        var answeredBefore = bot.CountAnswered("устарел");
        bot.Callback(bob, $"login:yes:{ridB}");
        Check("B: Yes no longer works after No", await bot.WaitAnsweredAsync("устарел", answeredBefore));
        Check("B: still no session", (await CompleteHttpAsync(ridB, 'c')).Status == 401);

        // ------------------------------------------------------------ C. повторный вход: тоже одна кнопка
        var ridC = await NewLoginAsync('a');
        Check("C: a known device is asked the same question", await PressStartAsync(alice, ridC, AskText));
        Check("C: no numbers on a known device", !bot.Buttons("601", AskText).Any(b => b.StartsWith("login:num:")));
        Check("C: not confirmed until Yes", await StatusOfAsync(ridC, 'a') == "confirm");
        Check("C: Yes confirms", await TapYesAsync(alice, ridC));
        var doneC = await CompleteHttpAsync(ridC, 'a');
        Check("C: the second login works and gives its own session", doneC.Status == 200 && doneC.Json.GetProperty("token").GetString() != aliceToken);

        // ------------------------------------------------------------ D. фишинг привязанного аккаунта
        var ridD = await NewLoginAsync('x');
        Check("D: the victim opening the attacker's link is told it is another device", await PressStartAsync(alice, ridD, "привязан к другому устройству"));
        Check("D: the message shows the attacker's device", bot.Sent.Any(m => m.Chat == "601" && m.Text.Contains("PC-x")));
        Check("D: no Yes button is offered", !bot.Buttons("601", "привязан к другому устройству").Any(b => b.StartsWith("login:yes:")));
        var stateD = await StateAsync(ridD, 'x');
        Check("D: the attacker's app is told the login is refused", stateD.GetProperty("status").GetString() == "declined" && stateD.GetProperty("reason").GetString() == "device_mismatch");
        var answeredD = bot.CountAnswered("устарел");
        bot.Callback(alice, $"login:yes:{ridD}");
        Check("D: a forged Yes for the refused request does nothing", await bot.WaitAnsweredAsync("устарел", answeredD));
        Check("D: the attacker gets no session", (await CompleteHttpAsync(ridD, 'x')).Status == 401);
        Check("D: the victim's binding is untouched", (await store.GetDeviceAsync(doneA.Json.GetProperty("user").GetProperty("id").GetInt64()))?.DeviceLabel == "PC-a");
        Check("D: the victim's own session still works", await SessionStatusAsync(url, aliceToken) == 200);

        // ------------------------------------------------------------ E. фишинг привилегированного аккаунта без привязки
        const long carol = 603;
        await LoginFlow.LoginAsync(store, carol, "E-OLD-DEVICE", OwnerTg);
        await store.UnbindDeviceAsync(carol);
        ExecuteSql(server.DataDir, "UPDATE users SET is_beta_tester=1 WHERE telegram_id=" + carol);
        var ridE = await NewLoginAsync('y');
        await PressStartAsync(carol, ridE, "новом устройстве");
        Check("E: a privileged account is not offered a plain Yes", !bot.Buttons("603", "новом устройстве").Any(b => b.StartsWith("login:yes:")));
        var numberE = (await StateAsync(ridE, 'y')).GetProperty("number").GetInt32();
        var forgedYes = bot.CountAnswered("Нужно выбрать число");
        bot.Callback(carol, $"login:yes:{ridE}");
        Check("E: a forged Yes only brings the number question back", await bot.WaitAnsweredAsync("Нужно выбрать число", forgedYes));
        Check("E: the attacker is still not logged in", (await CompleteHttpAsync(ridE, 'y')).Status == 401 && await StatusOfAsync(ridE, 'y') == "number");
        // Жертва числа не видит (оно в окне приложения атакующего), нажимает наугад
        var guessE = bot.Buttons("603", "новом устройстве").First(b => b.StartsWith($"login:num:{ridE}:") && !b.EndsWith(":" + numberE));
        bot.Callback(carol, guessE);
        await Task.Delay(700);
        Check("E: a blind tap by the victim does not log the attacker in", (await CompleteHttpAsync(ridE, 'y')).Status == 401);
        Check("E: the attacker's app sees a refusal", await StatusOfAsync(ridE, 'y') == "declined");

        // ------------------------------------------------------------ F. «Это не я»
        var ridF1 = await NewLoginAsync('a');
        await PressStartAsync(alice, ridF1, AskText);
        await TapYesAsync(alice, ridF1);
        var sessionF = (await CompleteHttpAsync(ridF1, 'a')).Json.GetProperty("token").GetString()!;
        var ridF2 = await NewLoginAsync('a');
        await PressStartAsync(alice, ridF2, AskText);
        await TapYesAsync(alice, ridF2);
        Check("F: a confirmed message offers \"not me\"", bot.Buttons("601", "Вход подтверждён").Contains($"login:notme:{ridF2}"));
        var beforeF = bot.CountSent("601", "Вход отменён");
        bot.Callback(alice, $"login:notme:{ridF2}");
        Check("F: \"not me\" is acknowledged", await bot.WaitNewAsync("601", "Вход отменён", beforeF));
        Check("F: the pending login is cancelled", (await CompleteHttpAsync(ridF2, 'a')).Status == 401);
        Check("F: the account's sessions are closed as a precaution", await SessionStatusAsync(url, sessionF) == 401 && await SessionStatusAsync(url, aliceToken) == 401);
        Check("F: a request that never completed does not unbind the device", (await store.GetDeviceAsync(doneA.Json.GetProperty("user").GetProperty("id").GetInt64()))?.DeviceLabel == "PC-a");

        // ------------------------------------------------------------ G. старая кнопка «Да, войти»
        const long dave = 605;
        var ridG = await NewLoginAsync('d');
        var answeredG = bot.CountAnswered("устарела");
        bot.Callback(dave, $"login:allow:{ridG}");
        Check("G: the old Yes button is rejected", await bot.WaitAnsweredAsync("устарела", answeredG));
        Check("G: it confirms nothing", await StatusOfAsync(ridG, 'd') == "waiting");

        // ------------------------------------------------------------ H. запрос уже занят
        const long erin = 606, frank = 607;
        var ridH = await NewLoginAsync('e');
        await PressStartAsync(erin, ridH, AskText);
        Check("H: a second person opening the same link is turned away", await PressStartAsync(frank, ridH, "уже используется"));
        Check("H: the first person's login is not disturbed", await StatusOfAsync(ridH, 'e') == "confirm");
        var answeredYesH = bot.CountAnswered("устарел");
        bot.Callback(frank, $"login:yes:{ridH}");
        Check("H: the second person cannot press Yes for it", await bot.WaitAnsweredAsync("устарел", answeredYesH));
        Check("H: and it changed nothing", await StatusOfAsync(ridH, 'e') == "confirm");

        // ------------------------------------------------------------ I. владелец
        var ridO = await NewLoginAsync('o');
        Check("I: even the owner picks a number on a new device", await PressStartAsync(OwnerTg, ridO, "новом устройстве"));
        var numberO = (await StateAsync(ridO, 'o')).GetProperty("number").GetInt32();
        var beforeO = bot.CountSent("777", "Вход подтверждён");
        bot.Callback(OwnerTg, $"login:num:{ridO}:{numberO}");
        await bot.WaitNewAsync("777", "Вход подтверждён", beforeO);
        var doneO = await CompleteHttpAsync(ridO, 'o');
        Check("I: the owner signs in as Owner", doneO.Status == 200 && doneO.Json.GetProperty("user").GetProperty("role").GetString() == "Owner");
        var ownerToken = doneO.Json.GetProperty("token").GetString()!;
        Check("I: the owner is alerted about the sign-in", await bot.WaitSentAsync("777", "Вход в админку"));

        var answeredDenied = bot.CountAnswered("Доступ запрещён");
        bot.Callback(608, "ownerpanic");
        Check("I: a stranger cannot press the panic button", await bot.WaitAnsweredAsync("Доступ запрещён", answeredDenied));
        Check("I: the owner's session is untouched by that", await SessionStatusAsync(url, ownerToken) == 200);

        var ridO2 = await NewLoginAsync('p');
        Check("I: the owner's account refuses a second device", await PressStartAsync(OwnerTg, ridO2, "привязан к другому устройству"));
        Check("I: the other device is told so", await StatusOfAsync(ridO2, 'p') == "declined");

        var beforePanic = bot.CountSent("777", "Отозвано сессий");
        bot.Callback(OwnerTg, "ownerpanic");
        Check("I: the owner closes all sessions with one button", await bot.WaitNewAsync("777", "Отозвано сессий", beforePanic));
        Check("I: the owner session is closed", await SessionStatusAsync(url, ownerToken) == 401);

        // ------------------------------------------------------------ J. устаревшие и чужие кнопки
        var answeredStale = bot.CountAnswered("недействительна");
        bot.Callback(alice, "login:num:not-a-guid:42");
        Check("J: a malformed button is rejected", await bot.WaitAnsweredAsync("недействительна", answeredStale));
        var answeredStale2 = bot.CountAnswered("недействительна");
        bot.Callback(alice, "login:yes:not-a-guid");
        Check("J: a malformed Yes is rejected", await bot.WaitAnsweredAsync("недействительна", answeredStale2));
        var answeredOther = bot.CountAnswered("устарел");
        bot.Callback(alice, $"login:num:{ridH}:11");
        Check("J: someone else's request cannot be answered", await bot.WaitAnsweredAsync("устарел", answeredOther));
        Check("J: and it changed nothing", await StatusOfAsync(ridH, 'e') == "confirm");
    }
}

using System.Diagnostics;
using System.Net.Http.Headers;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Telegram;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Ручная проверка на настоящем канале: EH_REAL_TG=&lt;ссылка на пост&gt;, EH_REAL_TG_KEYS=&lt;файл с api_id и api_hash&gt;,
/// EH_BOT=&lt;токен бота&gt;. Сервер поднимается локально без Telegram-бота (токен ему не даётся,
/// чтобы не мешать боевому боту), MTProto подключается отдельно. Установщик НЕ запускается:
/// проверяется скачивание, распаковка и то, какой установщик был бы запущен.
/// </summary>
public static partial class Program
{
    private static async Task<int> RunRealTelegramAsync(string postUrl)
    {
        Section("REAL Telegram: " + postUrl);
        var keys = File.ReadAllLines(Environment.GetEnvironmentVariable("EH_REAL_TG_KEYS")!)
            .Select(l => l.Trim()).Where(l => l.Length > 0).ToArray();
        var work = Environment.GetEnvironmentVariable("EH_REAL_TG_DIR") ?? NewTempDir();
        Directory.CreateDirectory(work);

        var mtConfig = new ServerConfig
        {
            TelegramApiId = int.Parse(keys[0]), TelegramApiHash = keys[1],
            TelegramToken = Environment.GetEnvironmentVariable("EH_BOT"), DataDir = work
        };
        using var logs = LoggerFactory.Create(b => b.AddSimpleConsole(o => o.SingleLine = true).SetMinimumLevel(LogLevel.Warning));
        var real = new MtprotoPostStore(mtConfig, logs.CreateLogger<MtprotoPostStore>());

        await using var server = await StartPlainServerAsync(services: s => s.AddSingleton<ITelegramPostStore>(real));
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var owner = await OwnerSessionAsync(store);
        var api = new BearerApi(server.BaseUrl, owner.Token);
        var user = await store.CreateLocalDevelopmentSessionAsync("Real User", TimeSpan.FromHours(6));

        var resolved = await api.SendAsync(HttpMethod.Post, "/telegram/resolve-post", new { postUrl });
        Console.WriteLine("  resolve-post: " + resolved.Body);
        Check("real: the post is read through MTProto", resolved.status == 200, resolved.Body);

        var create = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Real Telegram Program", application = "After Effects", type = "Plugin", installationType = "Installer", status = "published",
            package = new { postUrl, mode = "auto" }
        });
        Check("real: the card is published", create.status == 201 && create.json.GetProperty("status").GetString() == "published", create.Body);
        var id = create.json.GetProperty("id").GetString()!;

        var catalog = new EditorHelper.Services.RemoteCatalogProvider(server.BaseUrl, new HttpClient());
        var resource = (await catalog.GetAllResourcesAsync()).Single(r => r.Id == id);

        string? launched = null;
        IReadOnlyList<string>? offered = null;
        EditorHelper.Services.Install.LaunchRequest? confirm = null;
        var installer = new EditorHelper.Services.Install.PackageInstaller(new HttpClient { Timeout = Timeout.InfiniteTimeSpan },
            r => r.Headers.Authorization = new AuthenticationHeaderValue("Bearer", user.Token), Path.Combine(work, "client-installs"))
        {
            ChooseInstaller = c => { offered = c; return Task.FromResult<string?>(c.FirstOrDefault()); },
            ConfirmLaunch = r => { confirm = r; return Task.FromResult(true); },
            DetectionGrace = TimeSpan.FromMilliseconds(100),
            // Настоящий установщик не запускаем: только запоминаем, что было бы запущено
            RunInstaller = (path, installed, status, ct) => { launched = path; return Task.FromResult<int?>(0); }
        };

        var clock = Stopwatch.StartNew();
        string? last = null;
        var outcome = await installer.InstallAsync(resource, new InlineProgress(s =>
        {
            var line = s.Text + (s.Detail != null ? " | " + s.Detail : "");
            var key = s.Text.Split('—')[0] + (s.Percent is { } p ? ((int)p / 10).ToString() : "");
            if (key != last) { last = key; Console.WriteLine($"  [{clock.Elapsed:mm\\:ss}] {line}"); }
        }), CancellationToken.None);

        Console.WriteLine($"  итог: {outcome.Message} за {clock.Elapsed:hh\\:mm\\:ss}");
        Console.WriteLine($"  установщик: {launched ?? "-"}; предложено на выбор: {(offered == null ? "-" : string.Join(", ", offered))}");
        if (confirm != null) Console.WriteLine($"  подпись: {confirm.Signature.State} {confirm.Signature.Publisher}");
        Check("real: download and extraction reached the installer", launched != null, outcome.Message);
        Console.WriteLine($"Passed: {_passed}   Failed: {_failed}");
        foreach (var f in Failures) Console.WriteLine($"  - {f}");
        return _failed == 0 ? 0 : 1;
    }
}

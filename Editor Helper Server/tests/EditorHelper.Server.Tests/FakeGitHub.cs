using System.Collections.Concurrent;
using System.Security.Cryptography;
using System.Text;
using EditorHelper.Shared;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Фейковый GitHub API на Kestrel: списки релизов репозиториев и скачивание
/// ассетов. Позволяет проверять путь обновлений целиком, от /check до
/// загрузки установщика, суммы и подписи, без публикации настоящих релизов.
/// Репозиториев может быть несколько (stable и приватный beta), у каждого
/// свой список.
/// </summary>
public sealed class FakeGitHub : IAsyncDisposable
{
    public sealed class FakeAsset
    {
        public string Name { get; init; } = "";
        public byte[] Bytes { get; init; } = Array.Empty<byte>();
        public long Size => Bytes.Length;
    }

    public sealed class FakeRelease
    {
        public string Tag { get; init; } = "";
        public string Name { get; init; } = "";
        public string Body { get; init; } = "";
        public bool Prerelease { get; init; }
        public bool Draft { get; init; }
        public List<FakeAsset> Assets { get; init; } = new();
    }

    private readonly WebApplication _app;
    private readonly ConcurrentDictionary<string, List<FakeRelease>> _repos = new(StringComparer.OrdinalIgnoreCase);
    private readonly ConcurrentDictionary<string, int> _listRequests = new(StringComparer.OrdinalIgnoreCase);
    private readonly ConcurrentDictionary<string, string> _lastAuth = new(StringComparer.OrdinalIgnoreCase);

    public string BaseUrl { get; }

    /// <summary>owner/repo основного (stable) репозитория.</summary>
    public string Repository { get; init; } = "editorhelper/Editor-Helper";

    /// <summary>Пока true, фейк отвечает 500 на список релизов: GitHub «лёг».</summary>
    public volatile bool Down;

    private FakeGitHub(WebApplication app, string baseUrl, List<FakeRelease> releases)
    {
        _app = app;
        BaseUrl = baseUrl;
        _repos["editorhelper/Editor-Helper"] = releases;
    }

    /// <summary>Релизы основного репозитория; список можно менять по ходу теста.</summary>
    public List<FakeRelease> Releases => _repos["editorhelper/Editor-Helper"];

    public void SetRepository(string repository, List<FakeRelease> releases) => _repos[repository] = releases;

    /// <summary>Сколько раз сервер запрашивал список релизов этого репозитория.</summary>
    public int ListRequests(string repository) => _listRequests.GetValueOrDefault(repository);

    /// <summary>Заголовок Authorization последнего запроса списка к репозиторию (пусто, если не было).</summary>
    public string LastAuthorization(string repository) => _lastAuth.GetValueOrDefault(repository, "");

    public static async Task<FakeGitHub> StartAsync(List<FakeRelease> releases)
    {
        var port = FakeTelegram.GetFreePort();
        var baseUrl = $"http://127.0.0.1:{port}";
        var builder = WebApplication.CreateSlimBuilder(Array.Empty<string>());
        builder.Logging.ClearProviders();
        builder.WebHost.UseUrls(baseUrl);
        var app = builder.Build();
        var fake = new FakeGitHub(app, baseUrl, releases);

        // Список релизов — тот же JSON-контракт, что отдаёт настоящий GitHub
        app.MapGet("/repos/{owner}/{repo}/releases", (HttpContext context, string owner, string repo) =>
        {
            var key = $"{owner}/{repo}";
            fake._listRequests.AddOrUpdate(key, 1, (_, n) => n + 1);
            fake._lastAuth[key] = context.Request.Headers.Authorization.ToString();

            if (fake.Down) return Results.StatusCode(500);
            if (!fake._repos.TryGetValue(key, out var list)) return Results.NotFound();

            return Results.Json(list.Select(r => new
            {
                tag_name = r.Tag,
                name = r.Name,
                body = r.Body,
                html_url = $"https://github.com/{key}/releases/tag/{r.Tag}",
                prerelease = r.Prerelease,
                draft = r.Draft,
                published_at = "2026-01-01T00:00:00Z",
                assets = r.Assets.Select(a => new
                {
                    id = 1,
                    name = a.Name,
                    size = a.Size,
                    url = $"{fake.BaseUrl}/repos/{key}/assets/{a.Name}",
                    browser_download_url = ""
                })
            }).ToList(), statusCode: 200);
        });

        // Скачивание ассета по API-URL. Как настоящий GitHub, требуем
        // User-Agent: без него API отвечает 403, и сервер обязан слать его
        // при проксировании ассетов (см. ProxyAssetAsync)
        app.MapGet("/repos/{owner}/{repo}/assets/{name}", (HttpContext context, string owner, string repo, string name) =>
        {
            var userAgent = context.Request.Headers.UserAgent.ToString();
            if (string.IsNullOrWhiteSpace(userAgent))
            {
                context.Response.StatusCode = 403;
                return Results.Text("{\"message\":\"Request forbidden by administrative rules\"}", "application/json");
            }

            if (!fake._repos.TryGetValue($"{owner}/{repo}", out var list)) return Results.NotFound();
            var asset = list.SelectMany(r => r.Assets).FirstOrDefault(a => a.Name == name);
            if (asset == null) return Results.NotFound();
            return Results.Bytes(asset.Bytes, "application/octet-stream");
        });

        await app.StartAsync();
        return fake;
    }

    public async ValueTask DisposeAsync()
    {
        await _app.StopAsync();
        await _app.DisposeAsync();
    }
}

/// <summary>Ключ подписи для тестов и сборка релизов с подписью, как это делает CI.</summary>
public static class TestSigning
{
    public static readonly ECDsa Key = UpdateSignature.GenerateKey();
    public static readonly string PublicPem = Key.ExportSubjectPublicKeyInfoPem();

    /// <summary>Чужой ключ: подпись им клиент принимать не должен.</summary>
    public static readonly string OtherPublicPem = UpdateSignature.GenerateKey().ExportSubjectPublicKeyInfoPem();

    public static string Sha256Hex(byte[] bytes) => Convert.ToHexString(SHA256.HashData(bytes)).ToLowerInvariant();

    /// <summary>
    /// Релиз «как из CI»: установщик, .sha256 и .sig. Параметры позволяют
    /// сломать отдельные части: убрать подпись, подписать другую версию или
    /// подменить установщик уже после подписи.
    /// </summary>
    public static FakeGitHub.FakeRelease Release(
        string tag, byte[] installer, bool withSignature = true, bool withChecksum = true,
        string? signedVersion = null, byte[]? servedInstaller = null, string body = "", bool prerelease = false)
    {
        var version = tag.TrimStart('v');
        var name = $"EditorHelper-Setup-{version}.exe";
        var served = servedInstaller ?? installer;

        var assets = new List<FakeGitHub.FakeAsset>
        {
            new() { Name = name, Bytes = served }
        };

        if (withChecksum)
        {
            // Контрольная сумма считается по тому, что реально отдаётся: подмена
            // файла вместе с суммой не ловится суммой, только подписью
            assets.Add(new FakeGitHub.FakeAsset
            {
                Name = name + ".sha256",
                Bytes = Encoding.ASCII.GetBytes(Sha256Hex(served) + "  " + name)
            });
        }

        if (withSignature)
        {
            var signature = UpdateSignature.Sign(Key, signedVersion ?? version, Sha256Hex(installer), name);
            assets.Add(new FakeGitHub.FakeAsset { Name = name + ".sig", Bytes = Encoding.ASCII.GetBytes(signature + "\n") });
        }

        return new FakeGitHub.FakeRelease
        {
            Tag = tag, Name = "Editor Helper " + version, Body = body,
            Prerelease = prerelease, Assets = assets
        };
    }
}

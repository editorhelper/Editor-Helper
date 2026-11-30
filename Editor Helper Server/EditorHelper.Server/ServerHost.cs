using EditorHelper.Server.Api;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Sources;
using EditorHelper.Server.Storage;
using EditorHelper.Server.Telegram;

namespace EditorHelper.Server;

/// <summary>
/// Сборка веб-хоста вынесена из Program, чтобы тесты могли поднять такой же
/// сервер в своём процессе и со своей конфигурацией.
/// </summary>
public static class ServerHost
{
    public static WebApplication Create(
        string[] args,
        ServerConfig? config = null,
        Action<ILoggingBuilder>? logging = null,
        Action<IServiceCollection>? services = null)
    {
        var builder = WebApplication.CreateBuilder(args);
        builder.Logging.ClearProviders();
        logging?.Invoke(builder.Logging);

        config ??= ServerConfig.Load(builder.Environment.ContentRootPath);

        builder.Services.AddSingleton(config);
        builder.Services.AddSingleton<RateLimiter>();
        builder.Services.AddSingleton<IdentityStore>();
        builder.Services.AddSingleton(_ => new TelegramClient(config.TelegramToken ?? "", apiBase: config.TelegramApiBase));
        builder.Services.AddSingleton<CatalogRepository>(_ => new CatalogRepository(config.DataDir));
        builder.Services.AddSingleton<FileSourceResolver>();
        builder.Services.AddHostedService<TelegramBotService>();
        // Запланированные карточки публикуются сервером в назначенное время
        builder.Services.AddSingleton<EditorHelper.Server.Api.ScheduledPublisher>();
        builder.Services.AddHostedService(sp => sp.GetRequiredService<EditorHelper.Server.Api.ScheduledPublisher>());
        builder.Services.AddSingleton<ITelegramPostStore, MtprotoPostStore>();
        // Тесты подменяют здесь внешние зависимости (Telegram) фейками; последняя регистрация главнее
        services?.Invoke(builder.Services);

        builder.WebHost.UseUrls($"http://{config.ListenAddress}:{config.Port}");

        // Потолок размера тела запроса: совпадает с лимитом самой крупной
        // загрузки, иначе транспорт отбивал бы её с 413 раньше, чем до неё
        // дошла бы внятная проверка в обработчике.
        //
        // Это именно потолок. Точные пределы задаются у каждого эндпоинта через
        // RequestSizeLimit (см. Endpoints), поэтому JSON-формы не принимают
        // тела размером с архив.
        builder.WebHost.ConfigureKestrel(options =>
            options.Limits.MaxRequestBodySize = UploadLimits.MaxRequestBodyBytes);

        var app = builder.Build();

        if (config.BehindProxy)
        {
            // Сервер слушает только за своим reverse proxy, ему верим насчёт адреса и схемы
            var forwarded = new ForwardedHeadersOptions
            {
                ForwardedHeaders = Microsoft.AspNetCore.HttpOverrides.ForwardedHeaders.XForwardedFor |
                                   Microsoft.AspNetCore.HttpOverrides.ForwardedHeaders.XForwardedProto
            };
            forwarded.KnownNetworks.Clear();
            forwarded.KnownProxies.Clear();
            app.UseForwardedHeaders(forwarded);
        }

        // Заголовки безопасности и ограничение админки по сети: до всего остального
        app.UseSecurityHeaders();
        app.UseAdminNetworkRestriction(config);

        // Лимиты размера тела не зависят от rate limiting
        app.UseBodySizeLimits();
        if (config.EnableRateLimiting) app.UseRateLimiting();

        // Id пакетов нужны каталогу с первого запроса: донастройка до приёма соединений
        app.Services.GetRequiredService<EditorHelper.Server.Storage.CatalogRepository>().EnsurePackageIdsAsync().GetAwaiter().GetResult();

        app.Lifetime.ApplicationStarted.Register(() =>
        {
            if (config.OwnerTelegramId is > 0)
            {
                _ = Task.Run(async () =>
                {
                    try { await app.Services.GetRequiredService<IdentityStore>().EnsureConfiguredOwnerAsync(config.OwnerTelegramId.Value); }
                    catch (Exception ex) { app.Logger.LogError("Could not initialize configured Owner: {Message}", ex.Message); }
                });
            }
        });

        app.MapAuthEndpoints();
        app.MapPublicEndpoints();
        app.MapPackageEndpoints();
        app.MapUpdateEndpoints();
        app.MapAdminEndpoints();

        // Страница админки отдаётся с CSP на nonce (в wwwroot лежит один index.html)
        app.MapAdminPage();

        return app;
    }
}

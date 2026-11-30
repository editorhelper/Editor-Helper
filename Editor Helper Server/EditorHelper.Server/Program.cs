using System.Text.Json;
using EditorHelper.Server;
using EditorHelper.Server.Storage;

var app = ServerHost.Create(args, logging: l => l.AddSimpleConsole(o =>
{
    o.SingleLine = true;
    o.TimestampFormat = "HH:mm:ss ";
}));

var config = app.Services.GetRequiredService<ServerConfig>();
var repository = app.Services.GetRequiredService<CatalogRepository>();

var log = app.Logger;

// Опасные режимы разработки не должны доехать до боевого сервера. Лучше упасть на
// старте с понятной причиной, чем работать с открытым входом
var listensPublicly = !(System.Net.IPAddress.TryParse(config.ListenAddress, out var listenIp) && System.Net.IPAddress.IsLoopback(listenIp));
var configProblems = config.SecurityProblems(app.Environment.IsDevelopment());
if (configProblems.Count > 0)
    throw new InvalidOperationException(
        "Небезопасная конфигурация сервера, запуск остановлен:\n - " + string.Join("\n - ", configProblems));

if (config.OwnerTelegramId is not > 0)
    log.LogWarning("EDITORHELPER_OWNER_TELEGRAM_ID не задан: владельца нет, админка недоступна.");

RestrictDataPermissions(config.DataDir, log);

await CatalogSeeder.SeedAsync(repository, Path.Combine(AppContext.BaseDirectory, "Data"));
log.LogInformation("Editor Helper server: http://{Address}:{Port}", config.ListenAddress, config.Port);
log.LogInformation("Админка: http://{Address}:{Port}/admin", config.ListenAddress, config.Port);
log.LogInformation("Данные: {DataDir}", config.DataDir);

// Прямой запуск exe (не через run-server.cmd) оставляет EDITORHELPER_DATA_DIR
// пустым, и сервер работает с базой рядом с exe — в папке сборки. Это другая
// база, чем основная: пользователь внезапно теряет роль и вход. Предупреждение
// делает ситуацию видимой вместо тихого раскола данных
if (!string.IsNullOrWhiteSpace(config.DataDirNote))
    log.LogWarning("{Note}", config.DataDirNote);

// Клиент принимает только https:// (http допустим лишь для localhost). Сервер, открытый
// наружу без HTTPS, для настоящих пользователей работать не будет: предупреждаем сразу
if (listensPublicly && !(config.PublicBaseUrl ?? "").StartsWith("https://", StringComparison.OrdinalIgnoreCase))
{
    log.LogWarning(
        "Сервер слушает не только localhost, а EDITORHELPER_PUBLIC_URL не https://. Клиент Editor Helper " +
        "работает только по HTTPS: поставьте перед сервером reverse proxy с сертификатом " +
        "(и задайте EDITORHELPER_BEHIND_PROXY=true).");
}

log.LogInformation("Telegram: {State}", config.TelegramConfigured
    ? "настроен, канал " + config.TelegramChannel
    : "не настроен — работают локальные файлы и внешние ссылки");
log.LogInformation("Токен админки лежит в {File}", Path.Combine(config.DataDir, "admin-token.txt"));

await app.RunAsync();

/// <summary>
/// Данные сервера (секреты, база пользователей, токены) доступны только владельцу процесса.
/// На Linux это права 700 на папку: другие пользователи системы не откроют в ней ничего.
/// На Windows права наследуются от папки, там их задают через ACL (см. docs/HARDENING.md).
/// </summary>
static void RestrictDataPermissions(string dataDir, ILogger log)
{
    if (OperatingSystem.IsWindows()) return;

    try
    {
        Directory.CreateDirectory(dataDir);
        File.SetUnixFileMode(dataDir, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);

        foreach (var name in new[] { "secrets.json", "admin-token.txt", "identity.db", "identity.db-wal", "identity.db-shm" })
        {
            var path = Path.Combine(dataDir, name);
            if (File.Exists(path)) File.SetUnixFileMode(path, UnixFileMode.UserRead | UnixFileMode.UserWrite);
        }
    }
    catch (Exception ex)
    {
        log.LogWarning("Не удалось ограничить права на папку данных: {Message}", ex.Message);
    }
}

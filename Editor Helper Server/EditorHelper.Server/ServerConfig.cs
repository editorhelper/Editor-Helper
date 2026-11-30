using System.Text.Json;
using System.Text.Json.Serialization;

namespace EditorHelper.Server;

/// <summary>
/// Настройки сервера. Секреты приходят из переменных окружения, чтобы токен
/// не оказался ни в репозитории, ни в командной строке процесса. Файл
/// server-data/secrets.json — запасной вариант для тех, кому удобнее держать
/// значения рядом с данными; он не попадает в git (см. .gitignore).
/// </summary>
public class ServerConfig
{
    public string? TelegramToken { get; set; }

    /// <summary>
    /// api_id и api_hash приложения Telegram (my.telegram.org): нужны, чтобы бот читал посты
    /// по ссылке и отдавал файлы больше 20 МБ через MTProto. Без них установка из поста недоступна.
    /// </summary>
    public int TelegramApiId { get; set; }
    public string? TelegramApiHash { get; set; }
    public string? TelegramChannel { get; set; }
    public string? TelegramChannelUrl { get; set; }
    public string? TelegramBotUsername { get; set; }

    public long? OwnerTelegramId { get; set; }

    /// <summary>
    /// Базовый адрес Bot API. По умолчанию api.telegram.org; можно указать
    /// свой локальный Bot API-сервер — Telegram такую схему официально
    /// поддерживает, тесты используют её для фейка.
    /// </summary>
    public string TelegramApiBase { get; set; } = "https://api.telegram.org";

    /// <summary>
    /// Базовый адрес GitHub API для списков релизов. По умолчанию
    /// api.github.com; переопределяется в тестах (локальный фейк) и может
    /// указывать на Enterprise-инстанс или зеркало.
    /// </summary>
    public string GitHubApiBase { get; set; } = "https://api.github.com";

    /// <summary>
    /// Long polling вместо webhook. Локально нет публичного HTTPS, а Telegram
    /// не принимает webhook на произвольный адрес, поэтому это основной режим.
    /// </summary>
    public bool UsePolling { get; set; } = true;

    public int PollTimeoutSeconds { get; set; } = 25;

    /// <summary>
    /// Разрешить внешние ссылки на локальные адреса. Только для тестов, где
    /// «внешний» источник поднят на этой же машине; в бою должно быть false,
    /// иначе SSRF-защита теряет смысл.
    /// </summary>
    public bool AllowLocalExternalUrls { get; set; }

    public string AdminToken { get; set; } = string.Empty;
    public bool EnableDevelopmentLogin { get; set; }
    public bool AllowLegacyAdminToken { get; set; }

    public string DataDir { get; set; } = string.Empty;

    /// <summary>Пояснение, откуда взят путь данных (или что перенесено), для журнала при старте.</summary>
    public string? DataDirNote { get; set; }

    /// <summary>
    /// Базовый адрес, который сервер подставляет в downloadUrl. Пусто — взять
    /// из запроса (удобно локально, когда адрес знает только клиент).
    /// </summary>
    public string? PublicBaseUrl { get; set; }

    public int Port { get; set; } = 5080;
    public string ListenAddress { get; set; } = "127.0.0.1";

    /// <summary>
    /// Публичный репозиторий со стабильными релизами (owner/repo или полный
    /// адрес). Стабильные обновления доступны всем вошедшим пользователям.
    /// </summary>
    public string StableRepository { get; set; } = "";

    /// <summary>
    /// Приватный репозиторий с бета-релизами. Его артефакты недоступны
    /// анонимно; сервер читает их по токену BetaRepositoryToken и раздаёт
    /// только пользователям с флагом is_beta_tester.
    /// </summary>
    public string BetaRepository { get; set; } = "";

    /// <summary>
    /// GitHub-токен с правом чтения приватного бета-репозитория
    /// (fine-grained, Contents: Read-only). Живёт только на сервере,
    /// в клиент не попадает никогда.
    /// </summary>
    public string? BetaRepositoryToken { get; set; }

    /// <summary>
    /// Ограничение частоты запросов по адресу клиента. Включено по умолчанию;
    /// отключается переменной окружения в тестовых сценариях, где один
    /// локальный адрес делает сотни запросов подряд.
    /// </summary>
    public bool EnableRateLimiting { get; set; } = true;

    /// <summary>
    /// Сколько секунд держать в памяти список релизов GitHub. Права доступа от
    /// кэша не зависят. 0 отключает кэш (нужно тестам).
    /// </summary>
    public int UpdateCacheSeconds { get; set; } = 120;

    /// <summary>
    /// Адреса и сети (через запятую: "203.0.113.5,10.0.0.0/8"), с которых открыта админка.
    /// Пусто: без ограничения. Остальные получают 404.
    /// </summary>
    public List<string> AdminAllowedNetworks { get; set; } = new();

    /// <summary>Сколько часов живёт сессия Owner. Обычным пользователям 12 часов.</summary>
    public int OwnerSessionHours { get; set; } = 4;

    /// <summary>
    /// Owner входит только с привязанного устройства. Без этого флага тот, кто выманил
    /// у владельца подтверждение входа, получил бы админку, просто не прислав deviceId.
    /// </summary>
    public bool OwnerRequiresDevice { get; set; } = true;

    /// <summary>
    /// Первая привязка устройства к аккаунту с повышенными правами (Owner, VIP, бета-тестер,
    /// кастомные роли) требует выбрать число из окна приложения, а не просто нажать «Да, войти».
    /// У обычных пользователей хватает кнопки. Выключать не стоит: так подсунутая ссылка не
    /// даст чужому устройству привязаться к привилегированному аккаунту.
    /// </summary>
    public bool StepUpPrivileged { get; set; } = true;

    /// <summary>Сервер стоит за reverse proxy: доверять X-Forwarded-For/Proto от него.</summary>
    public bool BehindProxy { get; set; }

    /// <summary>Сколько запросов в минуту разрешено одному адресу на публичное API.</summary>
    public int RateLimitPerMinute { get; set; } = 120;

    /// <summary>Предел для входа: подбор кодов и запросов Telegram дороже каталога.</summary>
    public int AuthRateLimitPerMinute { get; set; } = 20;

    /// <summary>Предел проверок и загрузок обновлений на одну сессию.</summary>
    public int UpdateRateLimitPerMinute { get; set; } = 30;

    /// <summary>Предел админки на одну сессию владельца.</summary>
    public int OwnerRateLimitPerMinute { get; set; } = 240;

    /// <summary>
    /// Настройки, с которыми сервер нельзя запускать: режимы для разработки в боевой
    /// среде и вход без Telegram на сервере, видимом из сети.
    /// </summary>
    public IReadOnlyList<string> SecurityProblems(bool isDevelopment)
    {
        var problems = new List<string>();
        var listensPublicly = !(System.Net.IPAddress.TryParse(ListenAddress, out var address) && System.Net.IPAddress.IsLoopback(address));

        if (!isDevelopment)
        {
            if (EnableDevelopmentLogin)
                problems.Add("EDITORHELPER_ENABLE_DEV_LOGIN=true: вход без Telegram, только для разработки.");
            if (AllowLegacyAdminToken)
                problems.Add("EDITORHELPER_ALLOW_LEGACY_ADMIN_TOKEN=true: вход в админку по статичному токену, только для разработки.");
        }
        else if (EnableDevelopmentLogin && listensPublicly)
        {
            problems.Add("Вход для разработки включён, а сервер слушает не localhost: любой в сети получил бы сессию.");
        }

        return problems;
    }

    public bool TelegramConfigured =>
        !string.IsNullOrWhiteSpace(TelegramToken) && !string.IsNullOrWhiteSpace(TelegramChannel);

    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        WriteIndented = true,
        PropertyNameCaseInsensitive = true,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull
    };

    /// <summary>
    /// Куда сервер кладёт данные (пользователи, сессии, каталог, файлы). Папка сборки для этого не годится:
    /// пересборка, публикация или запуск другой конфигурации (Debug/Release) давали бы пустую базу, и всё
    /// выглядело как сброс. Порядок: 1) EDITORHELPER_DATA_DIR; 2) основная база проекта выше папки сборки
    /// (её же используют server.cmd и run-local.ps1); 3) постоянная папка в профиле пользователя, куда
    /// заодно копируются данные, оставшиеся рядом с exe (оригинал не удаляется).
    /// </summary>
    public static string ResolveDataDir(string? configured, string baseDirectory, string localAppData, out string? note)
    {
        note = null;
        if (!string.IsNullOrWhiteSpace(configured)) return Path.GetFullPath(configured);

        var binLocal = Path.GetFullPath(Path.Combine(baseDirectory, "server-data"));

        // Основная база проекта: server-data с identity.db где-то выше папки сборки
        var dir = Directory.GetParent(Path.TrimEndingDirectorySeparator(Path.GetFullPath(baseDirectory)));
        for (var level = 0; dir != null && level < 8; level++, dir = dir.Parent)
        {
            foreach (var candidate in new[]
            {
                Path.Combine(dir.FullName, "server-data"),
                Path.Combine(dir.FullName, "EditorHelper.Server", "server-data")
            })
            {
                if (File.Exists(Path.Combine(candidate, "identity.db")) || File.Exists(Path.Combine(candidate, "catalog.json")))
                {
                    note = "EDITORHELPER_DATA_DIR не задан: использована основная база проекта " + candidate;
                    return candidate;
                }
            }
        }

        if (string.IsNullOrWhiteSpace(localAppData))
        {
            note = "EDITORHELPER_DATA_DIR не задан, профиль пользователя недоступен: данные рядом с exe. Задайте EDITORHELPER_DATA_DIR.";
            return binLocal;
        }

        var stable = Path.GetFullPath(Path.Combine(localAppData, "EditorHelper", "Server"));
        note = "EDITORHELPER_DATA_DIR не задан: данные хранятся в " + stable + " и переживают пересборку.";

        // Раньше без переменной данные лежали рядом с exe. Переносим их один раз, если в новом месте пусто
        if (Directory.Exists(binLocal) && !HasServerData(stable) && HasServerData(binLocal))
        {
            try
            {
                CopyTree(binLocal, stable);
                note += " Данные из " + binLocal + " скопированы (оригинал оставлен).";
            }
            catch (Exception ex)
            {
                note += " Перенос данных из " + binLocal + " не удался: " + ex.Message;
            }
        }
        return stable;
    }

    private static bool HasServerData(string dir) =>
        File.Exists(Path.Combine(dir, "identity.db")) || File.Exists(Path.Combine(dir, "catalog.json"));

    private static void CopyTree(string from, string to)
    {
        Directory.CreateDirectory(to);
        foreach (var file in Directory.GetFiles(from))
        {
            if (file.EndsWith(".tmp", StringComparison.OrdinalIgnoreCase)) continue;
            File.Copy(file, Path.Combine(to, Path.GetFileName(file)), overwrite: false);
        }
        foreach (var sub in Directory.GetDirectories(from))
            CopyTree(sub, Path.Combine(to, Path.GetFileName(sub)));
    }

    /// <summary>
    /// Переменные окружения главнее файла: так значение можно разово переопределить,
    /// не правя данные на диске.
    /// </summary>
    public static ServerConfig Load(string contentRoot)
    {
        var dataDir = ResolveDataDir(
            Environment.GetEnvironmentVariable("EDITORHELPER_DATA_DIR"),
            AppContext.BaseDirectory,
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            out var dataDirNote);

        var config = new ServerConfig
        {
            DataDir = dataDir,
            DataDirNote = dataDirNote,
            TelegramToken = CleanTelegramSecret(Environment.GetEnvironmentVariable("TELEGRAM_BOT_TOKEN")),
            TelegramApiId = int.TryParse(Environment.GetEnvironmentVariable("TELEGRAM_API_ID")?.Trim(), out var apiId) ? apiId : 0,
            TelegramApiHash = CleanTelegramSecret(Environment.GetEnvironmentVariable("TELEGRAM_API_HASH")),
            TelegramChannel = CleanTelegramSecret(Environment.GetEnvironmentVariable("TELEGRAM_CHANNEL_ID")),
            TelegramChannelUrl = CleanTelegramSecret(Environment.GetEnvironmentVariable("TELEGRAM_CHANNEL_URL")),
            TelegramBotUsername = CleanTelegramSecret(Environment.GetEnvironmentVariable("TELEGRAM_BOT_USERNAME")),
            AdminToken = Environment.GetEnvironmentVariable("EDITORHELPER_ADMIN_TOKEN") ?? "",
            EnableDevelopmentLogin = bool.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_ENABLE_DEV_LOGIN"), out var devLogin) && devLogin,
            AllowLegacyAdminToken = bool.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_ALLOW_LEGACY_ADMIN_TOKEN"), out var legacyAdmin)
                ? legacyAdmin
                : string.Equals(Environment.GetEnvironmentVariable("ASPNETCORE_ENVIRONMENT"), "Development", StringComparison.OrdinalIgnoreCase),
            OwnerTelegramId = long.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_OWNER_TELEGRAM_ID"), out var ownerId) ? ownerId : null,
            PublicBaseUrl = Environment.GetEnvironmentVariable("EDITORHELPER_PUBLIC_URL")
        };

        config.StableRepository = Environment.GetEnvironmentVariable("EDITORHELPER_STABLE_REPO") ?? "";
        config.BetaRepository = Environment.GetEnvironmentVariable("EDITORHELPER_BETA_REPO") ?? "";
        config.BetaRepositoryToken = string.IsNullOrWhiteSpace(Environment.GetEnvironmentVariable("EDITORHELPER_BETA_REPO_TOKEN"))
            ? null
            : Environment.GetEnvironmentVariable("EDITORHELPER_BETA_REPO_TOKEN");

        if (int.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_PORT"), out var port))
            config.Port = port;

        // Адрес, который сервер слушает. По умолчанию 127.0.0.1 (только этот
        // ПК). 0.0.0.0 — все интерфейсы: сервер становится доступен устройствам
        // локальной сети (телефон, ноутбуки на том же роутере). Наружу в
        // интернет он при этом НЕ пробрасывается: роутер сам не пускает входящие
        var listenAddress = Environment.GetEnvironmentVariable("EDITORHELPER_LISTEN");
        if (!string.IsNullOrWhiteSpace(listenAddress))
            config.ListenAddress = listenAddress.Trim();

        if (bool.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_RATE_LIMITING"), out var rateLimiting))
            config.EnableRateLimiting = rateLimiting;

        if (int.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_UPDATE_CACHE_SECONDS"), out var cacheSeconds) && cacheSeconds >= 0)
            config.UpdateCacheSeconds = cacheSeconds;

        var allowedNetworks = Environment.GetEnvironmentVariable("EDITORHELPER_ADMIN_ALLOWED_IPS");
        if (!string.IsNullOrWhiteSpace(allowedNetworks))
            config.AdminAllowedNetworks = allowedNetworks.Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries).ToList();

        if (int.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_OWNER_SESSION_HOURS"), out var ownerHours) && ownerHours is > 0 and <= 24)
            config.OwnerSessionHours = ownerHours;

        if (bool.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_OWNER_REQUIRE_DEVICE"), out var ownerDevice))
            config.OwnerRequiresDevice = ownerDevice;

        if (bool.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_STEPUP_PRIVILEGED"), out var stepUp))
            config.StepUpPrivileged = stepUp;

        config.BehindProxy = bool.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_BEHIND_PROXY"), out var behindProxy) && behindProxy;

        if (int.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_RATE_LIMIT_PER_MINUTE"), out var perMinute) && perMinute > 0)
            config.RateLimitPerMinute = perMinute;

        if (int.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_AUTH_RATE_LIMIT_PER_MINUTE"), out var authPerMinute) && authPerMinute > 0)
            config.AuthRateLimitPerMinute = authPerMinute;

        if (int.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_UPDATE_RATE_LIMIT_PER_MINUTE"), out var updatePerMinute) && updatePerMinute > 0)
            config.UpdateRateLimitPerMinute = updatePerMinute;

        if (int.TryParse(Environment.GetEnvironmentVariable("EDITORHELPER_OWNER_RATE_LIMIT_PER_MINUTE"), out var ownerPerMinute) && ownerPerMinute > 0)
            config.OwnerRateLimitPerMinute = ownerPerMinute;

        if (bool.TryParse(Environment.GetEnvironmentVariable("TELEGRAM_USE_POLLING"), out var polling))
            config.UsePolling = polling;

        var apiBase = Environment.GetEnvironmentVariable("TELEGRAM_API_BASE");
        if (!string.IsNullOrWhiteSpace(apiBase))
            config.TelegramApiBase = apiBase;

        var githubBase = Environment.GetEnvironmentVariable("EDITORHELPER_GITHUB_API_BASE");
        if (!string.IsNullOrWhiteSpace(githubBase))
            config.GitHubApiBase = githubBase.Trim().TrimEnd('/');

        if (int.TryParse(Environment.GetEnvironmentVariable("TELEGRAM_POLL_TIMEOUT"), out var pollTimeout))
            config.PollTimeoutSeconds = pollTimeout;

        var secretsPath = Path.Combine(dataDir, "secrets.json");
        if (File.Exists(secretsPath))
        {
            try
            {
                var fromFile = JsonSerializer.Deserialize<SecretsFile>(
                    File.ReadAllText(secretsPath), JsonOptions);

                if (fromFile != null)
                {
                    config.TelegramToken ??= CleanTelegramSecret(fromFile.TelegramToken);
                    config.TelegramChannel ??= CleanTelegramSecret(fromFile.TelegramChannel);
                    config.TelegramChannelUrl ??= CleanTelegramSecret(fromFile.TelegramChannelUrl);
                    config.TelegramBotUsername ??= CleanTelegramSecret(fromFile.TelegramBotUsername);
                    if (string.IsNullOrEmpty(config.AdminToken))
                        config.AdminToken = fromFile.AdminToken ?? "";
                    config.PublicBaseUrl ??= fromFile.PublicBaseUrl;
                    if (fromFile.Port is > 0) config.Port = fromFile.Port.Value;
                    config.StableRepository = string.IsNullOrWhiteSpace(config.StableRepository)
                        ? fromFile.StableRepository ?? ""
                        : config.StableRepository;
                    config.BetaRepository = string.IsNullOrWhiteSpace(config.BetaRepository)
                        ? fromFile.BetaRepository ?? ""
                        : config.BetaRepository;
                    config.BetaRepositoryToken ??= string.IsNullOrWhiteSpace(fromFile.BetaRepositoryToken)
                        ? null
                        : fromFile.BetaRepositoryToken;
                }
            }
            catch
            {
                // Битый файл секретов не должен мешать запуску: сервер поднимется
                // без Telegram, а в консоли будет видно, что интеграция выключена
            }
        }

        if (string.IsNullOrWhiteSpace(config.AdminToken))
            config.AdminToken = LoadOrCreateAdminToken(dataDir);

        return config;
    }

    /// <summary>
    /// Токен админки при первом запуске генерируется сам: иначе панель
    /// оказалась бы либо открытой всем, либо недоступной до ручной настройки.
    /// </summary>
    private static string LoadOrCreateAdminToken(string dataDir)
    {
        Directory.CreateDirectory(dataDir);
        var path = Path.Combine(dataDir, "admin-token.txt");

        if (File.Exists(path))
        {
            var existing = File.ReadAllText(path).Trim();
            if (existing.Length > 0) return existing;
        }

        var token = Convert.ToHexString(
            System.Security.Cryptography.RandomNumberGenerator.GetBytes(24));
        File.WriteAllText(path, token);
        return token;
    }

    private class SecretsFile
    {
        public string? TelegramToken { get; set; }
        public string? TelegramChannel { get; set; }
        public string? TelegramChannelUrl { get; set; }
        public string? TelegramBotUsername { get; set; }
        public string? AdminToken { get; set; }
        public string? PublicBaseUrl { get; set; }
        public string? StableRepository { get; set; }
        public string? BetaRepository { get; set; }
        public string? BetaRepositoryToken { get; set; }
        public int? Port { get; set; }
    }

    /// <summary>
    /// Секреты Telegram приходят из env-переменных PowerShell или ручного JSON —
    /// и там регулярно оказываются невидимые хвостовые пробелы или перевод строки.
    /// Telegram отвечает на такой токен 404 Not Found, что выглядит как «неверный
    /// метод», хотя повреждён сам токен. Поэтому значение чистится до проверки.
    /// </summary>
    private static string? CleanTelegramSecret(string? value) =>
        string.IsNullOrWhiteSpace(value) ? null : value.Trim();
}
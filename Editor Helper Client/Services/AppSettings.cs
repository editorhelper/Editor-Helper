using System.IO;
using System.Text.Json;

namespace EditorHelper.Services;

/// <summary>
/// Настройки приложения. Хранятся в settings.json рядом с exe.
/// Именно здесь переключается источник каталога: локальный файл или сервер.
/// </summary>
public class AppSettings
{
    /// <summary>"local" или "remote". По умолчанию берётся из конфигурации сборки.</summary>
    public string CatalogSource { get; set; } = BuildDefaults.CatalogSource;

    /// <summary>Базовый адрес API сервера каталога.</summary>
    public string ApiBaseUrl { get; set; } = BuildDefaults.ApiBaseUrl;

    public bool RequireAuthentication { get; set; }

    /// <summary>Язык интерфейса: en, ru, pl.</summary>
    public string Language { get; set; } = "en";

    /// <summary>Папка для загруженных файлов. null = папка по умолчанию.</summary>
    public string? DownloadFolder { get; set; }

    /// <summary>
    /// Фоновые и интерфейсные анимации: живой космос, переходы, наведение.
    /// При false интерфейс остаётся статичным — для слабых машин и для тех,
    /// кому движение мешает. Уважает системную настройку reduced-motion.
    /// </summary>
    public bool EffectsEnabled { get; set; } = true;

    /// <summary>
    /// Канал обновлений. Желание клиента: сервер всё равно не отдаст
    /// бета-метаданные без права is_beta_tester, поэтому включённый флаг без
    /// разрешения просто не даёт эффекта.
    /// </summary>
    // Больше не используется: бета обязательна для аккаунтов с доступом. Поле оставлено, чтобы
    // старые settings.json читались без потерь
    public bool UpdateBetaChannel { get; set; }

    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        WriteIndented = true,
        PropertyNameCaseInsensitive = true
    };

    public static string SettingsPath => AppPaths.SettingsFile;

    public static AppSettings Load()
    {
        try
        {
            // Повреждённый файл не мешает запуску и не затирается: берётся резервная копия
            return SafeFile.ReadJson<AppSettings>(SettingsPath, JsonOptions) ?? new AppSettings();
        }
        catch
        {
            return new AppSettings();
        }
    }

    public void Save()
    {
        try
        {
            SafeFile.WriteAtomic(SettingsPath, JsonSerializer.Serialize(this, JsonOptions));
        }
        catch
        {
            // Игнорируем ошибки записи настроек
        }
    }
}
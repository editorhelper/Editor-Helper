namespace EditorHelper.Models;

public class Resource
{
    public string Id { get; set; } = string.Empty;
    public string Slug { get; set; } = string.Empty;
    public string Title { get; set; } = string.Empty;
    public string Description { get; set; } = string.Empty;
    public string? LongDescription { get; set; }
    private ResourceType _type;
    private ResourceType? _kindType;

    /// <summary>
    /// Тип карточки. Сервер шлёт старым версиям совместимый type (Program → Other),
    /// а настоящий тип — в kind: если kind знаком, он главнее.
    /// </summary>
    public ResourceType Type { get => _kindType ?? _type; set => _type = value; }

    [System.Text.Json.Serialization.JsonPropertyName("kind")]
    public string? Kind
    {
        get => _kindType?.ToString();
        set => _kindType = Enum.TryParse<ResourceType>(value, true, out var t) && Enum.IsDefined(t) && !int.TryParse(value, out _) ? t : null;
    }
    public string Application { get; set; } = string.Empty;
    public string Category { get; set; } = string.Empty;
    public string? Thumbnail { get; set; }
    public string Version { get; set; } = "1.0.0";
    public string? Author { get; set; }
    public List<string> Tags { get; set; } = new();
    public string? FileName { get; set; }
    public long FileSize { get; set; }
    public string? DownloadUrl { get; set; }
    public string? DocumentationUrl { get; set; }
    public List<ResourceLink> Links { get; set; } = new();
    public InstallationType InstallationType { get; set; }
    public List<string> SupportedVersions { get; set; } = new();
    public DateTime PublishedAt { get; set; }
    public DateTime UpdatedAt { get; set; }
    public bool IsFeatured { get; set; }
    public bool IsFree { get; set; } = true;
    public string? Checksum { get; set; }

    /// <summary>Установка из поста Telegram (EXE, RAR, многотомный RAR). Null — обычное скачивание.</summary>
    public ResourcePackage? Package { get; set; }

    /// <summary>
    /// Все версии и способы установки (2024 EXE, 2020 RAR…), первая — основная.
    /// Старый сервер списка не присылает: тогда версия одна — Package.
    /// </summary>
    public List<ResourcePackage> Packages { get; set; } = new();

    /// <summary>Версии для установки: список с сервера или единственный основной пакет.</summary>
    [System.Text.Json.Serialization.JsonIgnore]
    public IReadOnlyList<ResourcePackage> InstallPackages =>
        Packages.Count > 0 ? Packages
        : Package is { Files.Count: > 0 } single ? new[] { single }
        : Array.Empty<ResourcePackage>();

    /// <summary>Карточка, из которой взята версия (у самой карточки — null).</summary>
    [System.Text.Json.Serialization.JsonIgnore]
    public Resource? VersionOf { get; private set; }

    /// <summary>Карточка в каталоге: для версии — исходная карточка.</summary>
    [System.Text.Json.Serialization.JsonIgnore]
    public Resource Card => VersionOf ?? this;

    /// <summary>
    /// Карточка с выбранной версией вместо основной: её ставит менеджер установки. Основная
    /// версия сохраняет Id карточки (прежние задачи и докачка продолжают работать),
    /// остальные получают свой — папки и задачи разных версий не пересекаются.
    /// </summary>
    public Resource ForPackage(ResourcePackage package)
    {
        var card = Card;
        var primary = card.InstallPackages.Count == 0 || ReferenceEquals(card.InstallPackages[0], package)
                      || (package.Id.Length > 0 && card.InstallPackages[0].Id == package.Id);
        var variant = (Resource)card.MemberwiseClone();
        variant.Package = package;
        variant.VersionOf = card;
        if (!primary) variant.Id = $"{card.Id}@{package.Id}";
        // Название с версией («Adobe After Effects 2020»): в уведомлениях и при поиске программы
        // в «Установленных приложениях». Основная версия тоже, если версий в карточке несколько
        if ((!primary || card.InstallPackages.Count > 1) && !string.IsNullOrWhiteSpace(package.Version))
            variant.Title = EditorHelper.Services.CardVersions.TitleFor(card.Title,
                EditorHelper.Services.CardVersions.VersionToken(card.Title, card.Version), package.Version);
        return variant;
    }
}

/// <summary>Именованная ссылка в карточке ресурса (сайт автора, демо, changelog).</summary>
public class ResourceLink
{
    public string Label { get; set; } = string.Empty;
    public string Url { get; set; } = string.Empty;
}

public enum ResourceType
{
    Plugin,
    Script,
    Program,
    Preset,
    Overlay,
    Sound,
    Texture,
    Template,
    Extension,
    Other
}

public enum InstallationType
{
    Manual,
    CopyToFolder,
    Installer,
    Script,
    Extension
}

/// <summary>Пакет установки из поста Telegram, как его отдаёт сервер.</summary>
public class ResourcePackage
{
    /// <summary>Постоянный Id версии внутри карточки (назначает сервер).</summary>
    public string Id { get; set; } = string.Empty;

    /// <summary>Версия программы, например 2020. Пусто — версия карточки.</summary>
    public string? Version { get; set; }

    /// <summary>auto, exe или rar.</summary>
    public string Mode { get; set; } = "auto";

    /// <summary>Путь установщика внутри архива (Setup\setup.exe). Пусто — искать автоматически.</summary>
    public string? InstallerPath { get; set; }

    public InstallDetection Detection { get; set; } = new();
    public List<PackageFileInfo> Files { get; set; } = new();
}

public class PackageFileInfo
{
    public string Name { get; set; } = string.Empty;
    public long SizeBytes { get; set; }
    public string Url { get; set; } = string.Empty;
}

/// <summary>Признаки установленной программы (любого достаточно, MinVersion проверяется дополнительно).</summary>
public class InstallDetection
{
    public string? ExePath { get; set; }
    public string? UninstallName { get; set; }
    public string? RegistryKey { get; set; }
    public string? RegistryValue { get; set; }
    public string? MinVersion { get; set; }

    /// <summary>
    /// Имя в «Установленных приложениях» должно встретиться целиком, а не куском: так
    /// проверяется автоматический признак по названию («… 2020» не совпадёт с «… 2020 Beta 12020»).
    /// </summary>
    [System.Text.Json.Serialization.JsonIgnore]
    public bool WholeName { get; set; }

    public bool HasRules =>
        !string.IsNullOrWhiteSpace(ExePath) || !string.IsNullOrWhiteSpace(UninstallName) || !string.IsNullOrWhiteSpace(RegistryKey);
}

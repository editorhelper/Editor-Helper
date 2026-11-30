using System.Text.Json.Serialization;
using EditorHelper.Server.Storage;

namespace EditorHelper.Server.Api;

/// <summary>
/// Ресурс в том виде, в каком его видит клиент: формат совпадает с локальным
/// catalog.json, чтобы описания были взаимозаменяемы. Служебные поля сервера
/// (черновик, источник, заметка) сюда не попадают — клиент не должен знать
/// ни про Telegram, ни про внутреннее устройство хранилища.
/// </summary>
public class PublicResource
{
    public string Id { get; set; } = string.Empty;
    public string Slug { get; set; } = string.Empty;
    public string Title { get; set; } = string.Empty;
    public string Description { get; set; } = string.Empty;
    public string? LongDescription { get; set; }
    public string Type { get; set; } = "Other";
    /// <summary>Настоящий тип карточки, включая новые (Program), которых нет в Type для старых клиентов.</summary>
    public string Kind { get; set; } = "Other";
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
    public string InstallationType { get; set; } = "Manual";
    public List<string> SupportedVersions { get; set; } = new();
    public DateTime PublishedAt { get; set; }
    public DateTime UpdatedAt { get; set; }
    public bool IsFeatured { get; set; }
    public bool IsFree { get; set; } = true;
    public string? Checksum { get; set; }

    /// <summary>Установка из поста Telegram: файлы (только имя, размер, ссылка), сценарий и признаки установки.</summary>
    public PublicPackage? Package { get; set; }

    /// <summary>Все версии и способы установки (первая — та же, что Package). Старые приложения поле пропускают.</summary>
    public List<PublicPackage> Packages { get; set; } = new();

    public static PublicResource FromRecord(ResourceRecord record, string baseUrl)
    {
        var id = Uri.EscapeDataString(record.Id);

        return new PublicResource
        {
            Id = record.Id,
            Slug = record.Slug,
            Title = record.Title,
            Description = record.Description,
            LongDescription = record.LongDescription,
            // Старые версии приложения не знают тип Program и не разберут каталог целиком:
            // им уходит Other, а настоящий тип — в поле kind, которое они пропускают
            Type = record.Type == "Program" ? "Other" : record.Type,
            Kind = record.Type,
            Application = record.Application,
            Category = record.Category,
            Thumbnail = record.Banner != null
                ? $"{baseUrl}/api/v1/resources/{id}/banner"
                : null,
            Version = record.Version,
            Author = record.Author,
            Tags = record.Tags,
            FileName = record.FileName ?? record.Source.FileName,
            FileSize = record.FileSize > 0 ? record.FileSize : record.Source.SizeBytes,
            DownloadUrl = $"{baseUrl}/api/v1/resources/{id}/download",
            DocumentationUrl = record.DocumentationUrl,
            Links = record.Links,
            InstallationType = record.InstallationType,
            SupportedVersions = record.SupportedVersions,
            PublishedAt = record.PublishedAt,
            UpdatedAt = record.UpdatedAt,
            IsFeatured = record.IsFeatured,
            IsFree = record.IsFree,
            Checksum = record.Checksum ?? (
                string.IsNullOrEmpty(record.Source.Sha256) ? null : $"sha256:{record.Source.Sha256}"),
            Package = record.Package is { Files.Count: > 0 } package
                ? ToPublic(package, $"{baseUrl}/api/v1/resources/{id}/files/")
                : null,
            Packages = record.AllPackages()
                .Where(p => p.Files.Count > 0 && !string.IsNullOrEmpty(p.Id))
                .Select(p => ToPublic(p, $"{baseUrl}/api/v1/resources/{id}/packages/{Uri.EscapeDataString(p.Id)}/files/"))
                .ToList()
        };
    }

    private static PublicPackage ToPublic(InstallPackage package, string filesUrl) => new()
    {
        Id = package.Id,
        Version = package.Version,
        Mode = package.Mode,
        InstallerPath = package.InstallerPath,
        Detection = package.Detection,
        Files = package.Files.Select((f, index) => new PublicPackageFile
        {
            Name = f.Name,
            SizeBytes = f.SizeBytes,
            Url = filesUrl + index
        }).ToList()
    };
}

public class CatalogEnvelope
{
    public string Version { get; set; } = "1.0";
    public DateTime LastUpdated { get; set; }
    public List<PublicResource> Resources { get; set; } = new();
}

public class PublicPackage
{
    public string Id { get; set; } = string.Empty;
    public string? Version { get; set; }
    public string Mode { get; set; } = "auto";
    public string? InstallerPath { get; set; }
    public InstallDetection Detection { get; set; } = new();
    public List<PublicPackageFile> Files { get; set; } = new();
}

public class PublicPackageFile
{
    public string Name { get; set; } = string.Empty;
    public long SizeBytes { get; set; }
    public string Url { get; set; } = string.Empty;
}

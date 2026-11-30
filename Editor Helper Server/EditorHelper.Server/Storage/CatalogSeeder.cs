using System.Text.Json;

namespace EditorHelper.Server.Storage;

public static class CatalogSeeder
{
    /// <summary>
    /// Первый запуск: если своих данных ещё нет, а в проекте лежит демонстрационный
    /// catalog.json, переносим его в хранилище сервера. Файлы архивов копируются
    /// в папку данных, чтобы отдача не зависела от расположения исходников, а
    /// существующие описания ресурсов не потерялись.
    /// </summary>
    public static async Task SeedAsync(CatalogRepository repository, string seedRoot)
    {
        // Демо-карточки кладутся ровно один раз, в совсем чистое хранилище. Раньше они возвращались при
        // каждом старте, когда каталог был пуст: удалил все карточки, перезапустил сервер и демо вернулись.
        // Файл каталога или метка засева означают, что хранилище уже живёт своей жизнью
        var seededMarker = Path.Combine(repository.DataDir, ".seeded");
        if (File.Exists(seededMarker) || File.Exists(Path.Combine(repository.DataDir, "catalog.json"))) return;

        var existing = await repository.LoadCatalogAsync();
        if (existing.Resources.Count > 0) return;

        var catalogPath = Path.Combine(seedRoot, "Catalog", "catalog.json");
        if (!File.Exists(catalogPath)) return;

        var filesRoot = Path.Combine(repository.DataDir, "files");

        try
        {
            var json = await File.ReadAllTextAsync(catalogPath);
            var legacy = JsonSerializer.Deserialize<LegacyCatalog>(json, new JsonSerializerOptions
            {
                PropertyNameCaseInsensitive = true
            });

            if (legacy?.Resources is not { Count: > 0 }) return;

            foreach (var item in legacy.Resources)
            {
                CopyIfExists(item.DownloadUrl);
                CopyIfExists(item.Thumbnail);
                await repository.UpsertAsync(item.ToRecord());
            }
            Directory.CreateDirectory(repository.DataDir);
            await File.WriteAllTextAsync(seededMarker, DateTime.UtcNow.ToString("O"));
        }
        catch (JsonException)
        {
            // Старый каталог повреждён — стартуем пустыми, это не смертельно
        }

        void CopyIfExists(string? relative)
        {
            if (string.IsNullOrWhiteSpace(relative) || relative.StartsWith("http")) return;

            var source = Path.Combine(seedRoot, relative.Replace('/', Path.DirectorySeparatorChar));
            if (!File.Exists(source)) return;

            var target = Path.Combine(filesRoot, relative.Replace('/', Path.DirectorySeparatorChar));
            Directory.CreateDirectory(Path.GetDirectoryName(target)!);
            if (!File.Exists(target)) File.Copy(source, target);
        }

    }
}

internal class LegacyCatalog
{
    public List<LegacyResource> Resources { get; set; } = new();
}

internal class LegacyResource
{
    public string Id { get; set; } = "";
    public string Slug { get; set; } = "";
    public string Title { get; set; } = "";
    public string Description { get; set; } = "";
    public string? LongDescription { get; set; }
    public string Type { get; set; } = "Other";
    public string Application { get; set; } = "";
    public string Category { get; set; } = "";
    public string? Thumbnail { get; set; }
    public string Version { get; set; } = "1.0.0";
    public string? Author { get; set; }
    public List<string> Tags { get; set; } = new();
    public string? FileName { get; set; }
    public long FileSize { get; set; }
    public string? DownloadUrl { get; set; }
    public string InstallationType { get; set; } = "Manual";
    public List<string> SupportedVersions { get; set; } = new();
    public DateTime PublishedAt { get; set; }
    public DateTime UpdatedAt { get; set; }
    public bool IsFeatured { get; set; }
    public bool IsFree { get; set; } = true;
    public string? Checksum { get; set; }

    public ResourceRecord ToRecord() => new()
    {
        Id = Id,
        Slug = Slug,
        Title = Title,
        Description = Description,
        LongDescription = LongDescription,
        Type = Type,
        Application = Application,
        Category = Category,
        Version = Version,
        Author = Author,
        Tags = Tags,
        SupportedVersions = SupportedVersions,
        FileName = FileName,
        FileSize = FileSize,
        InstallationType = InstallationType,
        PublishedAt = PublishedAt,
        UpdatedAt = UpdatedAt,
        IsFeatured = IsFeatured,
        IsFree = IsFree,
        Checksum = Checksum,
        Status = "published",

        Source = new FileSourceRef
        {
            Kind = "local",
            LocalPath = DownloadUrl,
            FileName = FileName,
            SizeBytes = FileSize,
            Sha256 = Checksum?.StartsWith("sha256:") == true ? Checksum["sha256:".Length..] : null
        },

        Banner = string.IsNullOrWhiteSpace(Thumbnail) ? null : new FileSourceRef
        {
            Kind = "local",
            LocalPath = Thumbnail,
            FileName = Path.GetFileName(Thumbnail)
        }
    };
}

namespace EditorHelper.Server.Storage;

/// <summary>
/// Каталог на диске: карточки ресурсов и журнал обнаруженных в канале
/// документов. Один файл на коллекцию, все операции под замком хранилища.
/// </summary>
public class CatalogRepository
{
    private readonly JsonFileStore<CatalogData> _catalog;
    private readonly JsonFileStore<DiscoveredData> _discovered;

    public CatalogRepository(string dataDir)
    {
        Directory.CreateDirectory(dataDir);
        _catalog = new JsonFileStore<CatalogData>(Path.Combine(dataDir, "catalog.json"));
        _discovered = new JsonFileStore<DiscoveredData>(Path.Combine(dataDir, "discovered.json"));
    }

    public string DataDir => System.IO.Path.GetDirectoryName(_catalog.FilePath)!;

    public Task<CatalogData> LoadCatalogAsync() => _catalog.LoadAsync();

    public Task<TResult> UpdateCatalogAsync<TResult>(Func<CatalogData, TResult> change) =>
        _catalog.UpdateAsync(change);

    public Task<DiscoveredData> LoadDiscoveredAsync() => _discovered.LoadAsync();

    public Task<TResult> UpdateDiscoveredAsync<TResult>(Func<DiscoveredData, TResult> change) =>
        _discovered.UpdateAsync(change);

    // ------------------------------------------------------------ Карточки

    public async Task<ResourceRecord?> FindAsync(string idOrSlug)
    {
        var catalog = await _catalog.LoadAsync();
        return catalog.Resources.FirstOrDefault(r =>
            string.Equals(r.Id, idOrSlug, StringComparison.OrdinalIgnoreCase) ||
            string.Equals(r.Slug, idOrSlug, StringComparison.OrdinalIgnoreCase));
    }

    public async Task<ResourceRecord> UpsertAsync(ResourceRecord record)
    {
        return await _catalog.UpdateAsync(catalog =>
        {
            var index = catalog.Resources.FindIndex(r => r.Id == record.Id);
            record.UpdatedAt = DateTime.UtcNow;

            if (index >= 0)
            {
                catalog.Resources[index] = record;
            }
            else
            {
                catalog.Resources.Add(record);
            }

            catalog.LastUpdated = DateTime.UtcNow;
            return record;
        });
    }

    public Task<bool> DeleteAsync(string id)
    {
        return _catalog.UpdateAsync(catalog =>
        {
            var victim = catalog.Resources.FirstOrDefault(r => r.Id == id);
            if (victim == null) return false;
            SaveToTrash(victim);   // сначала копия, потом удаление: ошибочное удаление можно откатить
            catalog.Resources.RemoveAll(r => r.Id == id);
            catalog.LastUpdated = DateTime.UtcNow;
            return true;
        });
    }

    /// <summary>Папка с копиями удалённых карточек (последние 200).</summary>
    public string TrashDir => Path.Combine(DataDir, "trash");

    private void SaveToTrash(ResourceRecord record)
    {
        try
        {
            Directory.CreateDirectory(TrashDir);
            var name = $"{DateTime.UtcNow:yyyyMMddTHHmmssfff}-{Guid.NewGuid().ToString("N")[..6]}.json";
            File.WriteAllText(Path.Combine(TrashDir, name),
                System.Text.Json.JsonSerializer.Serialize(record, new System.Text.Json.JsonSerializerOptions { WriteIndented = true }));
            foreach (var old in Directory.GetFiles(TrashDir, "*.json").OrderByDescending(f => f).Skip(200))
                File.Delete(old);
        }
        catch { /* корзина не должна мешать удалению */ }
    }

    /// <summary>Что лежит в корзине: имя файла и карточка, новые сверху.</summary>
    public IReadOnlyList<(string Name, ResourceRecord Record)> ListTrash()
    {
        var result = new List<(string, ResourceRecord)>();
        if (!Directory.Exists(TrashDir)) return result;
        foreach (var file in Directory.GetFiles(TrashDir, "*.json").OrderByDescending(f => f))
        {
            try
            {
                var record = System.Text.Json.JsonSerializer.Deserialize<ResourceRecord>(File.ReadAllText(file));
                if (record != null) result.Add((Path.GetFileName(file), record));
            }
            catch { /* битый файл пропускаем */ }
        }
        return result;
    }

    /// <summary>Возвращает карточку из корзины в каталог. Имя берётся только из самой корзины (без путей).</summary>
    public async Task<ResourceRecord?> RestoreFromTrashAsync(string name)
    {
        var found = ListTrash().FirstOrDefault(t => t.Name == name);
        if (found.Record == null) return null;
        var restored = await UpsertAsync(found.Record);
        try { File.Delete(Path.Combine(TrashDir, found.Name)); } catch { }
        return restored;
    }

    /// <summary>Миграция на случай, если структура каталога изменится.</summary>
    public async Task MigrateAsync()
    {
        await _catalog.UpdateAsync(catalog =>
        {
            var changed = false;
            foreach (var r in catalog.Resources)
            {
                if (string.IsNullOrEmpty(r.Status))
                {
                    r.Status = "published";
                    changed = true;
                }

                // Списки могли прийти null из старого файла каталога
                if (r.Links == null) { r.Links = new(); changed = true; }
                if (r.Tags == null) { r.Tags = new(); changed = true; }
                if (r.SupportedVersions == null) { r.SupportedVersions = new(); changed = true; }
                if (r.ExtraPackages == null) { r.ExtraPackages = new(); changed = true; }
            }
            return changed;
        });
    }

    /// <summary>
    /// Пакеты, сохранённые до появления версий, получают постоянный Id: по нему приложение
    /// скачивает файлы конкретной версии. Запускается при старте сервера, повторно ничего не меняет.
    /// </summary>
    public async Task EnsurePackageIdsAsync()
    {
        await _catalog.UpdateAsync(catalog =>
        {
            var changed = false;
            foreach (var r in catalog.Resources)
            {
                r.ExtraPackages ??= new();
                var ids = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                foreach (var package in r.AllPackages())
                {
                    if (!string.IsNullOrWhiteSpace(package.Id) && ids.Add(package.Id)) continue;
                    do package.Id = Guid.NewGuid().ToString("N")[..8]; while (!ids.Add(package.Id));
                    changed = true;
                }
            }
            return changed;
        });
    }
}

public class CatalogData
{
    public string Version { get; set; } = "1.0";
    public DateTime LastUpdated { get; set; } = DateTime.UtcNow;
    public List<ResourceRecord> Resources { get; set; } = new();
}

/// <summary>
/// Документы, замеченные поллингом в канале. Хранятся отдельно от карточек:
/// один архив можно привязать к карточке позже или не привязывать вовсе, а
/// дубликаты отсекаются по file_unique_id.
/// </summary>
public class DiscoveredData
{
    public List<DiscoveredDocument> Documents { get; set; } = new();
    public long LastUpdateId { get; set; }
}

public class DiscoveredDocument
{
    public string FileId { get; set; } = string.Empty;
    public string FileUniqueId { get; set; } = string.Empty;
    public string FileName { get; set; } = string.Empty;
    public long SizeBytes { get; set; }
    public long MessageId { get; set; }
    public string ChatId { get; set; } = string.Empty;
    public string? MessageLink { get; set; }
    public DateTime SeenAt { get; set; } = DateTime.UtcNow;

    /// <summary>id карточки, к которой документ уже привязан — в списке помечается как занятый.</summary>
    public string? BoundResourceId { get; set; }
}

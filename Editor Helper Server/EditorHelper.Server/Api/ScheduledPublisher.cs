using EditorHelper.Server.Sources;
using EditorHelper.Server.Storage;

namespace EditorHelper.Server.Api;

/// <summary>
/// Запланированная публикация: раз в полминуты сервер сам публикует карточки со статусом
/// scheduled, у которых наступило время. Админ-панель для этого открывать не нужно.
/// Публикация проходит те же проверки, что и кнопка «Опубликовать»; если файл недоступен,
/// карточка остаётся запланированной с причиной в ScheduleError и пробуется снова.
/// </summary>
public sealed class ScheduledPublisher : BackgroundService
{
    internal static TimeSpan Interval = TimeSpan.FromSeconds(30);

    private readonly CatalogRepository _repository;
    private readonly FileSourceResolver _resolver;
    private readonly ILogger<ScheduledPublisher> _logger;

    public ScheduledPublisher(CatalogRepository repository, FileSourceResolver resolver, ILogger<ScheduledPublisher> logger)
    {
        _repository = repository;
        _resolver = resolver;
        _logger = logger;
    }

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        using var timer = new PeriodicTimer(Interval);
        do
        {
            try { await PublishDueAsync(DateTime.UtcNow, stoppingToken); }
            catch (OperationCanceledException) when (stoppingToken.IsCancellationRequested) { break; }
            catch (Exception ex) { _logger.LogWarning(ex, "Scheduled publishing failed, will retry"); }
        }
        while (await timer.WaitForNextTickAsync(stoppingToken));
    }

    /// <summary>Публикует всё, чему пора. Возвращает число опубликованных карточек.</summary>
    public async Task<int> PublishDueAsync(DateTime now, CancellationToken ct)
    {
        var catalog = await _repository.LoadCatalogAsync();
        var due = catalog.Resources
            .Where(r => r.Status == "scheduled" && r.ScheduledAt is { } at && at <= now)
            .Select(r => r.Id)
            .ToList();

        var published = 0;
        foreach (var id in due)
        {
            // Карточку могли поменять, пока мы шли по списку: перечитываем
            var record = await _repository.FindAsync(id);
            if (record is not { Status: "scheduled", ScheduledAt: { } at } || at > now) continue;

            var error = await Endpoints.TryPublishAsync(record, _resolver, ct);
            if (error == null)
            {
                record.PublishedAt = at;
                record.ScheduledAt = null;
                record.ScheduleError = null;
                published++;
                _logger.LogInformation("Scheduled card {Id} published", record.Id);
            }
            else
            {
                if (record.ScheduleError == error) continue; // та же ошибка: не переписываем файл каждые 30 с
                record.ScheduleError = error;
                _logger.LogWarning("Scheduled card {Id} could not be published: {Error}", record.Id, error);
            }
            await _repository.UpsertAsync(record);
        }
        return published;
    }
}

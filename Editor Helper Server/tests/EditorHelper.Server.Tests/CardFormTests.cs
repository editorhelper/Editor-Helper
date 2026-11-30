using System.Text.Json;
using EditorHelper.Server.Api;
using EditorHelper.Server.Auth;
using EditorHelper.Server.Storage;
using EditorHelper.Server.Telegram;
using EditorHelper.Shared;
using Microsoft.Extensions.DependencyInjection;

namespace EditorHelper.Server.Tests;

/// <summary>
/// Упрощённая форма карточки: типы Скрипт/Программа/Плагин, установка EXE или архив с EXE
/// из поста Telegram, статусы черновик/опубликовано/запланировано. Поля, которых в форме
/// больше нет (slug, версии, «Бесплатно», заметка), у старых карточек не стираются.
/// </summary>
public static partial class Program
{
    private static async Task TestCardFormAsync()
    {
        Section("Card form: Program type, scheduled publishing, removed fields kept");

        var fake = new FakePostStore();
        fake.Posts[5] = new() { ("Setup.exe", new byte[] { 1, 2, 3 }), ("Readme.exe", new byte[] { 4 }) };
        fake.Posts[6] = new() { ("App.part1.rar", new byte[] { 1 }), ("App.part3.rar", new byte[] { 2 }) };
        fake.Posts[7] = new() { ("App.part1.rar", new byte[] { 1 }), ("App.part2.rar", new byte[] { 2 }) };

        await using var server = await StartPlainServerAsync(services: s => s.AddSingleton<ITelegramPostStore>(fake));
        var store = server.App.Services.GetRequiredService<IdentityStore>();
        var api = new BearerApi(server.BaseUrl, (await OwnerSessionAsync(store)).Token);
        var repository = server.App.Services.GetRequiredService<CatalogRepository>();
        var publisher = server.App.Services.GetRequiredService<ScheduledPublisher>();

        // ---------- тип «Программа» и EXE по имени из карточки
        var program = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Some Program", description = "d", application = "After Effects", type = "Program", installationType = "Installer",
            status = "published",
            package = new { postUrl = "https://t.me/c/4306094397/5", mode = "exe", installerPath = "setup.EXE" }
        });
        Check("a Program card with two EXE in the post publishes when the installer name picks one",
              program.status == 201 && program.json.GetProperty("status").GetString() == "published", program.Body);
        var programId = program.json.GetProperty("id").GetString()!;

        var noName = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Ambiguous Program", description = "d", application = "After Effects", type = "Program", installationType = "Installer",
            status = "published", package = new { postUrl = "https://t.me/c/4306094397/5", mode = "exe" }
        });
        Check("without the installer name two EXE in a post are refused with a hint", noName.status == 422 && noName.Body.Contains("Имя установщика"), noName.Body);

        using var http = new HttpClient();
        var catalogJson = await http.GetStringAsync(server.BaseUrl + "/api/v1/catalog");
        var publicCard = JsonDocument.Parse(catalogJson).RootElement.GetProperty("resources").EnumerateArray()
            .Single(r => r.GetProperty("id").GetString() == programId);
        Check("old apps get type Other for a Program card, the real type goes in kind",
              publicCard.GetProperty("type").GetString() == "Other" && publicCard.GetProperty("kind").GetString() == "Program");

        var client = new EditorHelper.Services.RemoteCatalogProvider(server.BaseUrl, new HttpClient());
        var parsed = (await client.GetAllResourcesAsync()).Single(r => r.Id == programId);
        Check("the new app reads the Program type from kind", parsed.Type == EditorHelper.Models.ResourceType.Program);

        // ---------- поля, которых больше нет в форме, не стираются
        var legacy = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Old Card", description = "d", application = "Premiere Pro", type = "Preset", installationType = "Manual",
            slug = "my-custom-slug", supportedVersions = new[] { "2024", "2025" }, isFree = false, note = "internal"
        });
        var legacyId = legacy.json.GetProperty("id").GetString()!;
        var edited = await api.SendAsync(HttpMethod.Put, $"/resources/{legacyId}", new
        {
            title = "Old Card renamed", description = "d2", application = "Premiere Pro", type = "Preset", installationType = "Installer"
        });
        var after = await repository.FindAsync(legacyId);
        Check("editing an old card without slug/versions/free/note keeps them",
              edited.status == 200 && after?.Slug == "my-custom-slug" && after.SupportedVersions.SequenceEqual(new[] { "2024", "2025" }) &&
              after.IsFree == false && after.Note == "internal" && after.Type == "Preset", edited.Body);

        // ---------- запланированная публикация
        var at = DateTime.UtcNow.AddHours(1);
        var scheduled = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Scheduled Program", description = "d", application = "Photoshop", type = "Plugin", installationType = "Installer",
            status = "scheduled", scheduledAt = at,
            package = new { postUrl = "https://t.me/c/4306094397/7", mode = "rar", installerPath = "Setup/setup.exe" }
        });
        var scheduledId = scheduled.json.GetProperty("id").GetString()!;
        Check("a card is saved as scheduled with its time", scheduled.status == 201 &&
              scheduled.json.GetProperty("status").GetString() == "scheduled" &&
              Math.Abs((scheduled.json.GetProperty("scheduledAt").GetDateTime().ToUniversalTime() - at).TotalSeconds) < 1, scheduled.Body);

        async Task<bool> InCatalog(string id) =>
            JsonDocument.Parse(await http.GetStringAsync(server.BaseUrl + "/api/v1/catalog")).RootElement
                .GetProperty("resources").EnumerateArray().Any(r => r.GetProperty("id").GetString() == id);

        Check("a scheduled card is not visible before its time", !await InCatalog(scheduledId));
        Check("nothing is published before the time comes", await publisher.PublishDueAsync(DateTime.UtcNow, CancellationToken.None) == 0);

        var count = await publisher.PublishDueAsync(at.AddSeconds(1), CancellationToken.None);
        var published = await repository.FindAsync(scheduledId);
        Check("at its time the server publishes the card by itself",
              count == 1 && published?.Status == "published" && published.ScheduledAt == null && published.PublishedAt == at && await InCatalog(scheduledId));

        // Прошлое время (админка была закрыта, сервер перезапускался): публикуется на ближайшем проходе
        var late = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Late Program", description = "d", application = "Photoshop", type = "Script", installationType = "Installer",
            status = "scheduled", scheduledAt = DateTime.UtcNow.AddMinutes(-5),
            package = new { postUrl = "https://t.me/c/4306094397/7", mode = "rar" }
        });
        await publisher.PublishDueAsync(DateTime.UtcNow, CancellationToken.None);
        Check("an overdue scheduled card is published on the next pass",
              (await repository.FindAsync(late.json.GetProperty("id").GetString()!))?.Status == "published");

        var broken = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Broken Program", description = "d", application = "Photoshop", type = "Program", installationType = "Installer",
            status = "scheduled", scheduledAt = DateTime.UtcNow.AddHours(2),
            package = new { postUrl = "https://t.me/c/4306094397/6", mode = "rar" }
        });
        Check("a package with a missing part cannot be scheduled", broken.status == 422 && broken.Body.Contains("part2"), broken.Body);

        var noTime = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "No Time", description = "d", application = "Photoshop", type = "Program", installationType = "Installer", status = "scheduled"
        });
        Check("scheduling without a time is refused", noTime.status == 422 && noTime.Body.Contains("время"), noTime.Body);

        // Файл пропал к назначенному часу: карточка остаётся запланированной с причиной
        var fragile = await api.SendAsync(HttpMethod.Post, "/resources", new
        {
            title = "Fragile Program", description = "d", application = "Photoshop", type = "Program", installationType = "Installer",
            status = "scheduled", scheduledAt = DateTime.UtcNow.AddHours(1),
            package = new { postUrl = "https://t.me/c/4306094397/7", mode = "rar" }
        });
        var fragileId = fragile.json.GetProperty("id").GetString()!;
        var record = (await repository.FindAsync(fragileId))!;
        record.Package!.Files.RemoveAt(0); // без первой части архив не распаковать
        await repository.UpsertAsync(record);
        await publisher.PublishDueAsync(DateTime.UtcNow.AddHours(2), CancellationToken.None);
        var failed = await repository.FindAsync(fragileId);
        Check("if the file is gone at publish time the card stays scheduled with the reason",
              failed?.Status == "scheduled" && failed.ScheduleError?.Contains("part1") == true && !await InCatalog(fragileId), failed?.ScheduleError);

        // Перевод в черновик снимает расписание
        await api.SendAsync(HttpMethod.Post, $"/resources/{fragileId}/unpublish", null);
        Check("moving a scheduled card to draft cancels the schedule", (await repository.FindAsync(fragileId))?.ScheduledAt == null);

        // ---------- планировщик: имя установщика в режиме EXE
        var plan = PackagePlanner.Plan(new[] { "Setup.exe", "Crack.exe" }, "exe", "Setup/SETUP.exe");
        Check("exe mode picks the installer by the name from the card", plan.Scenario == PackageScenario.SingleInstaller && plan.Installer == "Setup.exe");
        var single = PackagePlanner.Plan(new[] { "Adobe After Effects 2020.exe" }, "exe", "Setup.exe");
        Check("a single EXE in the post is used even if the card names it differently", single.Installer == "Adobe After Effects 2020.exe" && single.Problem == null);
    }
}

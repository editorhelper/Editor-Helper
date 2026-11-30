using EditorHelper.Models;
using EditorHelper.Services;

namespace EditorHelper.Tests;

/// <summary>Версии одной программы: название, признаки установки, поиск соседних версий, порядок в каталоге.</summary>
internal static class TestCardVersions
{
    public static void Run(Action<string, bool, string?> check, Action<string> section)
    {
        section("Versions of one program");

        var token = CardVersions.VersionToken("Adobe After Effects 2024", "24.0");
        check("year in the title is the version token", token == "2024", token);
        check("card version inside the title wins", CardVersions.VersionToken("Plugin Pro 17.0", "17.0") == "17.0", null);
        check("title without a version has no token", CardVersions.VersionToken("Adobe After Effects", "1.0.0") == null, null);

        check("new year replaces the old one",
            CardVersions.TitleFor("Adobe After Effects 2024", "2024", "2020") == "Adobe After Effects 2020", null);
        check("version is appended when the title has none",
            CardVersions.TitleFor("Adobe After Effects", null, "17.0") == "Adobe After Effects 17.0", null);
        check("empty version keeps the title", CardVersions.TitleFor("Adobe After Effects 2024", "2024", " ") == "Adobe After Effects 2024", null);
        check("token is not matched inside a longer number",
            CardVersions.TitleFor("Build 120245 2024", "2024", "2020") == "Build 120245 2020", null);

        var exe = CardVersions.DetectionFor(@"%ProgramFiles%\Adobe\Adobe After Effects 2024\Support Files\AfterFX.exe", "2024", "2020");
        check("detection path follows the version", exe == @"%ProgramFiles%\Adobe\Adobe After Effects 2020\Support Files\AfterFX.exe", exe);
        check("detection without the version is dropped (would match every version)",
            CardVersions.DetectionFor("Adobe After Effects", "2024", "2020") == null, null);
        check("no token — detection is dropped", CardVersions.DetectionFor("Adobe After Effects 2024", null, "2020") == null, null);

        check("base title ignores the version",
            CardVersions.BaseTitle("Adobe After Effects 2024") == CardVersions.BaseTitle("Adobe After Effects 2020")
            && CardVersions.BaseTitle("Adobe After Effects 2024") == "adobe after effects", CardVersions.BaseTitle("Adobe After Effects 2024"));

        var now = DateTime.UtcNow;
        Resource Program(string id, string title, int age, string app = "After Effects", ResourceType type = ResourceType.Program) =>
            new() { Id = id, Title = title, Application = app, Type = type, Version = "1.0.0", PublishedAt = now.AddDays(-age) };
        var catalog = new List<Resource>
        {
            Program("ae24", "Adobe After Effects 2024", 5),
            Program("ae20", "Adobe After Effects 2020", 0),
            Program("ae22", "Adobe After Effects 2022", 9),
            Program("pr24", "Adobe Premiere Pro 2024", 1, "Premiere Pro"),
            Program("ae-script", "After Effects Shortcuts", 2, type: ResourceType.Script),
            Program("plain", "Adobe After Effects", 3)
        };

        var others = CardVersions.OtherVersions(catalog[0], catalog).Select(r => r.Id).ToList();
        check("other versions of the program, newest first", others.SequenceEqual(new[] { "ae22", "ae20" }), string.Join(",", others));
        check("a program without versions has no switcher", CardVersions.OtherVersions(catalog[5], catalog).Count == 0, null);
        check("version label for the switcher", CardVersions.VersionLabel(catalog[1]) == "2020", null);

        var order = CatalogSearch.Order(catalog).Select(r => r.Id).ToList();
        check("catalog keeps versions of one program together, newest version first",
            order.SequenceEqual(new[] { "ae24", "ae22", "ae20", "pr24", "ae-script", "plain" }), string.Join(",", order));
        var found = CatalogSearch.Filter(catalog, "after effects 2020").Select(r => r.Id).ToList();
        check("search finds the exact version", found.SequenceEqual(new[] { "ae20" }), string.Join(",", found));

        // Несколько версий в одной карточке
        ResourcePackage Pkg(string id, string version, string mode, params string[] files) => new()
        {
            Id = id, Version = version, Mode = mode,
            Files = files.Select(f => new PackageFileInfo { Name = f, SizeBytes = 10, Url = "http://x/" + f }).ToList()
        };
        var multi = new Resource
        {
            Id = "ae", Title = "Adobe After Effects", Version = "2024", Type = ResourceType.Program, Application = "After Effects",
            Packages = new() { Pkg("a", "2024", "exe", "Set-up.exe"), Pkg("b", "2020", "rar", "AE.part1.rar", "AE.part2.rar"), Pkg("c", "2020", "exe", "AE2020.exe") }
        };
        multi.Package = multi.Packages[0];
        var labels = CardVersions.PackageLabels(multi);
        check("version buttons: the same version with two methods shows the method",
            labels.SequenceEqual(new[] { "2024", "2020 · RAR", "2020 · EXE" }), string.Join(" | ", labels));
        var main = multi.ForPackage(multi.Packages[0]);
        var rar = multi.ForPackage(multi.Packages[1]);
        check("the main version keeps the card id (old jobs and resume caches still match)", main.Id == "ae" && main.Package == multi.Packages[0], main.Id);
        check("another version gets its own id and title, and knows its card",
            rar.Id == "ae@b" && rar.Title == "Adobe After Effects 2020" && rar.Package == multi.Packages[1] && rar.Card == multi
            && rar.ForPackage(multi.Packages[2]).Id == "ae@c", rar.Id + " / " + rar.Title);
        check("tile caption lists the versions", EditorHelper.Ui.ResourceCardView.VersionsCaption(multi) == "2024 · 2020", EditorHelper.Ui.ResourceCardView.VersionsCaption(multi));
        check("the hover button asks to choose a version", EditorHelper.Ui.ResourceCardView.InstallLabel(multi, null, false) == "Выбрать версию", null);

        var oldServer = new Resource { Id = "x", Title = "Old", Package = Pkg("", "", "exe", "Setup.exe") };
        check("a catalog from a server without versions still has one installable version",
            oldServer.InstallPackages.Count == 1 && oldServer.ForPackage(oldServer.InstallPackages[0]).Id == "x", null);
    }
}

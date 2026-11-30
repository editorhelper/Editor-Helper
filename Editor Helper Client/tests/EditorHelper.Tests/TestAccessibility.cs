using System.IO;
using System.Text.RegularExpressions;

namespace EditorHelper.Tests;

/// <summary>
/// Кнопки, у которых первым идёт значок из Segoe MDL2, экранный диктор читал как символ-глиф,
/// а UI Automation не мог найти их по имени. У каждой такой кнопки должно быть AutomationProperties.Name.
/// </summary>
internal static class TestAccessibility
{
    public static void Run(Action<string, bool, string?> check, Action<string> section)
    {
        section("Accessibility of the main window");

        var xamlPath = FindClientFile("MainWindow.xaml");
        check("MainWindow.xaml found", xamlPath != null, null);
        if (xamlPath == null) return;

        var xaml = File.ReadAllText(xamlPath);
        var buttons = Regex.Matches(xaml, @"<Button\b[^>]*>", RegexOptions.Singleline).Select(m => m.Value).ToList();

        var nav = buttons.Where(b => b.Contains("StaticResource NavButton")).ToList();
        var unnamedNav = nav.Where(b => !b.Contains("AutomationProperties.Name")).Select(b => Regex.Match(b, "Tag=\"([^\"]+)\"").Groups[1].Value).ToList();
        check("every sidebar button has an accessible name", nav.Count >= 6 && unnamedNav.Count == 0, string.Join(", ", unnamedNav));

        var glyph = buttons.Where(b => b.Contains("Content=\"&#xE") || b.Contains("StaticResource CaptionButton")).ToList();
        var unnamedGlyph = glyph.Where(b => !b.Contains("AutomationProperties.Name")).Select(b => Regex.Match(b, "x:Name=\"([^\"]+)\"").Groups[1].Value).ToList();
        check("every icon-only button has an accessible name", glyph.Count >= 4 && unnamedGlyph.Count == 0, string.Join(", ", unnamedGlyph));
    }

    /// <summary>Обновление обязательно для всех: в окне обновления нет кнопки «Позже».</summary>
    public static void RunMandatoryUpdate(Action<string, bool, string?> check, Action<string> section)
    {
        section("Update is mandatory");
        var dialog = FindClientFile(Path.Combine("Views", "UpdateDialog.xaml"));
        var code = FindClientFile(Path.Combine("Views", "UpdateDialog.xaml.cs"));
        var main = FindClientFile("MainWindow.Updates.cs");
        check("update dialog files found", dialog != null && code != null && main != null, null);
        if (dialog == null || code == null || main == null) return;

        var xaml = File.ReadAllText(dialog);
        var buttons = Regex.Matches(xaml, @"<Button\b", RegexOptions.Singleline).Count;
        check("the update window has a single button: update", buttons == 1 && !xaml.Contains("Позже") && !xaml.Contains("LaterButton"), $"buttons: {buttons}");
        check("closing the update window without updating closes the app",
            File.ReadAllText(main).Contains("if (accepted != true) Application.Current.Shutdown();"), null);
    }

    /// <summary>VIP упразднён, бета-тестер показывается как BETA.</summary>
    public static void RunRoleBadges(Action<string, bool, string?> check, Action<string> section)
    {
        section("Role badges");
        check("a beta tester is shown as BETA, not User", EditorHelper.MainWindow.RoleBadge("User", isBetaTester: true) == "🧪 BETA", null);
        check("a plain user is shown as User", EditorHelper.MainWindow.RoleBadge("User") == "User", null);
        check("the owner stays OWNER even with beta access", EditorHelper.MainWindow.RoleBadge("Owner", isBetaTester: true) == "⭐ OWNER", null);
        check("a leftover VIP is shown as a plain User", EditorHelper.MainWindow.RoleBadge("VIP") == "User", null);
    }

    /// <summary>Анимации идут с частотой монитора пользователя.</summary>
    public static void RunRefreshRate(Action<string, bool, string?> check, Action<string> section)
    {
        section("Monitor refresh rate");
        var hz = EditorHelper.Ui.DisplayRefresh.Hz;
        check("the monitor refresh rate is detected", hz is >= 30 and <= 360, hz + " Hz");
        check("absurd driver values fall back safely",
            EditorHelper.Ui.DisplayRefresh.Clamp(0) == 60 && EditorHelper.Ui.DisplayRefresh.Clamp(1000) == 360 && EditorHelper.Ui.DisplayRefresh.Clamp(144) == 144, null);
        var app = File.ReadAllText(FindClientFile("App.xaml.cs")!);
        check("App.OnStartup makes the monitor rate the default for every animation",
            app.Contains("DesiredFrameRateProperty.OverrideMetadata") && app.Contains("DisplayRefresh.Hz"), null);
    }

    private static string? FindClientFile(string name)
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        for (var i = 0; dir != null && i < 10; i++, dir = dir.Parent)
        {
            var candidate = Path.Combine(dir.FullName, name);
            if (File.Exists(candidate) && File.Exists(Path.Combine(dir.FullName, "EditorHelper.csproj"))) return candidate;
            var nested = Path.Combine(dir.FullName, "Editor Helper Client", name);
            if (File.Exists(nested)) return nested;
        }
        return null;
    }
}

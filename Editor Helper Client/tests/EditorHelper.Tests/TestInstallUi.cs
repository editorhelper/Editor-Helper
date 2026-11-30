using System.IO;
using System.Net.Http;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Services.Install;
using EditorHelper.Ui;
using EditorHelper.Views;

namespace EditorHelper.Tests;

/// <summary>
/// Проверки интерфейса установки в настоящем окне WPF (за краем экрана, без активации):
/// установка переживает уход со страницы, вернувшаяся страница показывает прогресс,
/// контекстное меню полей, тонкий индикатор. Запускается в STA-потоке TestXaml.
/// </summary>
internal static class TestInstallUi
{
    public static List<string> Run(string? snapshots)
    {
        var problems = new List<string>();
        void Expect(bool ok, string what) { if (!ok) problems.Add(what); }

        var motion = Motion.Enabled;
        Motion.Enabled = false;
        var host = new Window
        {
            WindowStyle = WindowStyle.None, ShowInTaskbar = false, ShowActivated = false,
            Left = -6000, Top = -6000, Width = 1000, Height = 700
        };
        host.Show();
        var previousManager = InstallManager.Current;
        var temp = Path.Combine(Path.GetTempPath(), "eh-ui-" + Guid.NewGuid().ToString("N")[..8]);
        try
        {
            // ---------- установка переживает уход со страницы
            var marker = Path.Combine(temp, "Prog", "prog.exe");
            var server = new TestPackageInstall.FileServer { Delay = TimeSpan.FromMilliseconds(12) };
            server.Files["Setup.exe"] = Enumerable.Range(0, 4_000_000).Select(i => (byte)i).ToArray();
            var card = TestPackageInstall.Card(server, "ui-prog", marker, null, "Setup.exe");
            card.Title = "Тестовая программа";

            var manager = TestPackageInstall.MakeManager(server, Path.Combine(temp, "installs"), _ => marker, out _,
                new DispatcherSynchronizationContext(Dispatcher.CurrentDispatcher));
            InstallManager.Current = manager;

            ResourceDetailView Open()
            {
                var view = new ResourceDetailView(card, new AppSettings(), new LoadedResourcesService(), null, () => { }, TestPackageInstall.TestAuth);
                host.Content = view;
                Pump(() => view.IsLoaded, TimeSpan.FromSeconds(5));
                return view;
            }

            var first = Open();
            first.StartInstall();
            var job = manager.Find("ui-prog");
            Pump(() => job?.Status.Stage == InstallStage.Downloading && job.Status.Percent > 0, TimeSpan.FromSeconds(15));
            Expect(job is { IsRunning: true }, "install did not start from the card");
            Expect(Button(first, "InstallButton") is { IsEnabled: false } b1 && (string)b1.Content == "Установка…", "the Install button is not in the loading state while installing");
            Expect(Button(first, "CancelButton") is { Visibility: Visibility.Visible } c1 && (string)c1.Content == "Отмена", "Cancel is not shown in Russian while installing");
            Expect(first.FindName("DownloadProgressBar") is SlimProgress { Visibility: Visibility.Visible }, "the progress bar is hidden while installing");
            if (snapshots != null) Snapshot(first, Path.Combine(snapshots, "install-downloading.png"));
            if (snapshots != null)
            {
                // Узкое окно: кнопки и статус не должны наезжать друг на друга
                host.Width = 640;
                Pump(() => false, TimeSpan.FromMilliseconds(120));
                Snapshot(first, Path.Combine(snapshots, "install-narrow.png"));
                host.Width = 1000;
            }

            // Уходим со страницы (переключение раздела): страница выгружается, задача должна жить
            host.Content = new TextBlock { Text = "другой раздел" };
            Pump(() => !first.IsLoaded, TimeSpan.FromSeconds(5));
            Expect(job is { IsRunning: true } && !job.CancelRequested, "leaving the page cancelled the install");

            // Возвращаемся: новая страница сразу показывает идущую задачу, второй установки нет
            var second = Open();
            Expect(manager.Find("ui-prog") == job, "reopening the card started a second install");
            Expect(job!.IsRunning ? Button(second, "InstallButton") is { IsEnabled: false } : true, "the reopened page does not show the running install");
            second.StartInstall();
            Expect(manager.ActiveJobs.Count <= 1, "pressing Install on the reopened page started another job");

            Pump(() => !job.IsRunning, TimeSpan.FromSeconds(60));
            Pump(() => (string)Button(second, "InstallButton")!.Content == "Переустановить", TimeSpan.FromSeconds(3));
            Expect(job.Outcome?.Installed == true, "the install did not finish after leaving and reopening the page: " + job.Outcome?.Message);
            Expect((string)Button(second, "InstallButton")!.Content == "Переустановить" && Text(second, "StatusText").StartsWith("Установлено"),
                "the reopened page did not switch to the installed state");
            Expect(second.FindName("DownloadProgressBar") is SlimProgress { Visibility: Visibility.Collapsed } && Button(second, "CancelButton")!.Visibility == Visibility.Collapsed,
                "progress and Cancel stay visible after the install finished");

            // Состояния панели для глаз: ожидание пользователя и ошибка
            if (snapshots != null)
            {
                var render = typeof(ResourceDetailView).GetMethod("Render", System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Instance, new[] { typeof(InstallJob) })!;
                var other = TestPackageInstall.Card(server, "ui-states", marker, null, "Setup.exe");
                other.Title = "Adobe After Effects 2020";
                var view = new ResourceDetailView(other, new AppSettings(), new LoadedResourcesService(), null, () => { }, TestPackageInstall.TestAuth);
                host.Content = view;
                Pump(() => view.IsLoaded, TimeSpan.FromSeconds(5));
                Snapshot(view, Path.Combine(snapshots, "install-idle.png"));

                var fake = (InstallJob)Activator.CreateInstance(typeof(InstallJob), System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Instance, null, new object[] { other, InstallJobKind.Package }, null)!;
                Set(fake, "Status", new InstallStatus(InstallStage.Extracting, "Распаковка — 65%", 65));
                render.Invoke(view, new object[] { fake });
                Pump(() => false, TimeSpan.FromMilliseconds(150));
                Snapshot(view, Path.Combine(snapshots, "install-extracting.png"));

                Set(fake, "Status", new InstallStatus(InstallStage.Waiting, "Ожидание завершения установки"));
                render.Invoke(view, new object[] { fake });
                Pump(() => false, TimeSpan.FromMilliseconds(150));
                Snapshot(view, Path.Combine(snapshots, "install-waiting.png"));

                Set(fake, "Status", new InstallStatus(InstallStage.Failed, "Ошибка установки: установщик закрылся (код выхода 1603), но программа не найдена."));
                Set(fake, "IsRunning", false);
                Set(fake, "Outcome", new InstallOutcome(false, "Ошибка установки: установщик закрылся (код выхода 1603), но программа не найдена."));
                render.Invoke(view, new object[] { fake });
                Snapshot(view, Path.Combine(snapshots, "install-failed.png"));
            }

            // ---------- контекстное меню полей
            TextContextMenu.Register();
            var box = new TextBox { Text = "hello world", Width = 300 };
            var readOnly = new TextBox { Text = "read only", IsReadOnly = true, Width = 300 };
            var stack = new StackPanel();
            stack.Children.Add(box);
            stack.Children.Add(readOnly);
            host.Content = stack;
            Pump(() => box.IsLoaded, TimeSpan.FromSeconds(5));

            var menu = box.ContextMenu;
            Expect(menu?.Style == Application.Current.TryFindResource("AppContextMenu"), "text fields do not get the app-styled context menu");
            var items = menu?.Items.OfType<MenuItem>().ToList() ?? new();
            Expect(items.Select(i => i.Command).SequenceEqual(new ICommand[] { ApplicationCommands.Cut, ApplicationCommands.Copy, ApplicationCommands.Paste, ApplicationCommands.SelectAll }),
                "the menu does not have Cut, Copy, Paste and Select all in order");
            Expect(items.Select(i => i.InputGestureText).SequenceEqual(new[] { "Ctrl+X", "Ctrl+C", "Ctrl+V", "Ctrl+A" }), "the menu does not show the shortcuts");
            Expect(items.All(i => i.CommandTarget == box), "menu commands do not target their own field");

            // Как в приложении: правый клик ставит фокус в поле, открывает меню, затем клик по пункту
            box.Focus();
            menu!.PlacementTarget = box;
            menu.IsOpen = true;
            Pump(() => PresentationSource.FromVisual(menu) != null, TimeSpan.FromSeconds(3));
            Pump(() => items[3].IsEnabled, TimeSpan.FromSeconds(2));
            if (PresentationSource.FromVisual(menu) is HwndSource popup)
            {
                var exStyle = GetWindowLong(popup.Handle, -20);
                Expect((exStyle & 0x80000) != 0, "the menu popup is not transparent: rounded corners would show black");
            }
            else problems.Add("the context menu did not open");
            if (snapshots != null) Snapshot(menu, Path.Combine(snapshots, "context-menu.png"));

            Expect(items[3].IsEnabled && items[2].IsEnabled == ApplicationCommands.Paste.CanExecute(null, box), "menu items do not reflect what the field can do");
            Expect(!items[0].IsEnabled && !items[1].IsEnabled, "Cut/Copy are offered with nothing selected");
            var peer = new System.Windows.Automation.Peers.MenuItemAutomationPeer(items[3]);
            ((System.Windows.Automation.Provider.IInvokeProvider)peer.GetPattern(System.Windows.Automation.Peers.PatternInterface.Invoke)).Invoke();
            Pump(() => box.SelectedText.Length > 0, TimeSpan.FromSeconds(2));
            Expect(box.SelectedText == "hello world", "Select all from the menu did not select the text");
            Expect(ApplicationCommands.Copy.CanExecute(null, box) && ApplicationCommands.Cut.CanExecute(null, box), "Copy/Cut are not available with a selection");
            readOnly.Focus();
            readOnly.SelectAll();
            Expect(!ApplicationCommands.Cut.CanExecute(null, readOnly) && ApplicationCommands.Copy.CanExecute(null, readOnly), "Cut is offered in a read-only field");
            box.CaretIndex = 5;
            Expect(box.CaretIndex == 5 && box.Text == "hello world", "the field text or caret changed");

            menu.IsOpen = false;

            // ---------- плитка с несколькими версиями: «Выбрать версию» раскрывает список, выбор ставит версию
            ResourcePackage Version(string id, string version, string mode, long size) => new()
            {
                Id = id, Version = version, Mode = mode,
                Detection = new InstallDetection { ExePath = Path.Combine(temp, "nope-" + id, "app.exe") },
                Files = new() { new PackageFileInfo { Name = id + ".exe", SizeBytes = size, Url = "http://127.0.0.1:1/" + id } }
            };
            var multi = new Resource
            {
                Id = "multi", Title = "Adobe After Effects", Description = "d", Version = "2024", Type = ResourceType.Program, Application = "After Effects",
                Packages = new() { Version("a", "2024", "exe", 3_000_000_000), Version("b", "2020", "rar", 2_000_000_000), Version("c", "2020", "exe", 1_000_000_000) }
            };
            multi.Package = multi.Packages[0];
            ResourcePackage? chosen = null;
            var tile = ResourceCardView.Create(multi, null, () => { }, null, onInstall: () => problems.Add("a multi-version tile ran the single install"),
                onInstallVersion: p => chosen = p);
            tile.Width = 320;
            host.Content = tile;
            Pump(() => tile.IsLoaded, TimeSpan.FromSeconds(5));
            var hoverButton = FindChildren<Button>(tile).FirstOrDefault();
            Expect(hoverButton?.Content?.ToString() == "Выбрать версию  ▾", $"the hover button reads «{hoverButton?.Content}»");
            hoverButton?.RaiseEvent(new RoutedEventArgs(System.Windows.Controls.Primitives.ButtonBase.ClickEvent));
            Pump(() => FindOpenMenu() != null, TimeSpan.FromSeconds(3));
            var opened = FindOpenMenu();
            var versionItems = opened?.Items.OfType<MenuItem>().ToList() ?? new();
            Expect(versionItems.Select(i => i.Header?.ToString()).SequenceEqual(new[] { "2024", "2020 · RAR", "2020 · EXE" }),
                "the version list shows: " + string.Join(" | ", versionItems.Select(i => i.Header)));
            Expect(versionItems.Select(i => i.InputGestureText).SequenceEqual(new[] { Format.FileSize(3_000_000_000), Format.FileSize(2_000_000_000), Format.FileSize(1_000_000_000) }),
                "the version list does not show sizes");
            if (snapshots != null && opened != null) Snapshot(opened, Path.Combine(snapshots, "version-menu.png"));
            if (versionItems.Count == 3)
            {
                var itemPeer = new System.Windows.Automation.Peers.MenuItemAutomationPeer(versionItems[1]);
                ((System.Windows.Automation.Provider.IInvokeProvider)itemPeer.GetPattern(System.Windows.Automation.Peers.PatternInterface.Invoke)).Invoke();
                Pump(() => chosen != null, TimeSpan.FromSeconds(2));
            }
            Expect(chosen?.Id == "b", "picking «2020 · RAR» did not start that version");
            Expect(FindOpenMenu() == null, "the version list stayed open after the choice");

            // ---------- настоящее уведомление Windows (только по EH_LIVE_NOTIFY=1: оно видно пользователю)
            if (Environment.GetEnvironmentVariable("EH_LIVE_NOTIFY") == "1")
            {
                using var tray = new TrayNotifier(() => { });
                var shown = tray.Notify("Editor Helper", "Проверка уведомлений: установка завершена. Это тестовое сообщение.", TrayNotifier.Kind.Info);
                Pump(() => false, TimeSpan.FromSeconds(4));
                Expect(tray.IsAvailable && shown, "Windows did not accept the notification");
            }

            // ---------- тонкий индикатор
            var bar = new SlimProgress { Width = 200 };
            host.Content = bar;
            Pump(() => bar.IsLoaded && bar.ActualWidth > 0, TimeSpan.FromSeconds(3));
            bar.Value = 50;
            var fill = (Border)((Grid)((Border)bar.Children[0]).Child).Children[0];
            Expect(Math.Abs(fill.Width - 100) < 0.5, $"50% fills {fill.Width:0.#} px of 200");
            bar.IsIndeterminate = true;
            Expect(fill.Visibility == Visibility.Collapsed, "the indeterminate bar still shows a fill");
        }
        catch (Exception ex)
        {
            problems.Add("exception: " + ex.GetBaseException().Message);
        }
        finally
        {
            InstallManager.Current = previousManager;
            host.Close();
            Motion.Enabled = motion;
            try { Directory.Delete(temp, true); } catch { }
        }
        return problems;
    }

    private static Button? Button(FrameworkElement view, string name) => view.FindName(name) as Button;
    private static string Text(FrameworkElement view, string name) => (view.FindName(name) as TextBlock)?.Text ?? "";

    private static void Set(object target, string property, object? value) =>
        target.GetType().GetProperty(property)!.SetValue(target, value);

    /// <summary>Крутит очередь сообщений, пока условие не выполнится (или не выйдет время).</summary>
    private static IEnumerable<T> FindChildren<T>(DependencyObject root) where T : DependencyObject
    {
        for (var i = 0; i < System.Windows.Media.VisualTreeHelper.GetChildrenCount(root); i++)
        {
            var child = System.Windows.Media.VisualTreeHelper.GetChild(root, i);
            if (child is T match) yield return match;
            foreach (var nested in FindChildren<T>(child)) yield return nested;
        }
    }

    // Открытое меню живёт в своём всплывающем окне, а не в дереве карточки
    private static ContextMenu? FindOpenMenu() =>
        PresentationSource.CurrentSources.OfType<PresentationSource>()
            .Select(s => s.RootVisual).Where(v => v != null)
            .SelectMany(v => v is ContextMenu self ? new[] { self } : FindChildren<ContextMenu>(v))
            .FirstOrDefault(m => m.IsOpen);

    private static void Pump(Func<bool> until, TimeSpan timeout)
    {
        var frame = new DispatcherFrame();
        var started = DateTime.UtcNow;
        var timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(15) };
        timer.Tick += (_, _) =>
        {
            if (until() || DateTime.UtcNow - started > timeout) { timer.Stop(); frame.Continue = false; }
        };
        timer.Start();
        Dispatcher.PushFrame(frame);
    }

    private static void Snapshot(FrameworkElement element, string path)
    {
        element.UpdateLayout();
        var width = Math.Max(1, (int)element.ActualWidth);
        var height = Math.Max(1, (int)element.ActualHeight);
        var visual = new DrawingVisual();
        using (var dc = visual.RenderOpen())
        {
            dc.DrawRectangle(new SolidColorBrush(Color.FromRgb(10, 10, 12)), null, new Rect(0, 0, width, height));
            dc.DrawRectangle(new VisualBrush(element), null, new Rect(0, 0, width, height));
        }
        var bitmap = new RenderTargetBitmap(width, height, 96, 96, PixelFormats.Pbgra32);
        bitmap.Render(visual);
        var encoder = new PngBitmapEncoder();
        encoder.Frames.Add(BitmapFrame.Create(bitmap));
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        using var file = File.Create(path);
        encoder.Save(file);
    }

    [DllImport("user32.dll")]
    private static extern int GetWindowLong(IntPtr hwnd, int index);
}

using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Views;

namespace EditorHelper.Tests;

/// <summary>
/// Шаблоны WPF разбираются не при запуске, а когда элемент впервые создаётся. Ошибка вроде
/// цвета вместо кисти в шаблоне CheckBox роняла приложение только при открытии панели, где
/// есть флажок. Здесь каждый стиль приложения создаёт свой элемент и применяет шаблон:
/// такая ошибка находится в тесте, а не у пользователя.
/// </summary>
internal static class TestXaml
{
    public static void Run(Action<string, bool, string?> check, Action<string> section)
    {
        section("XAML styles and templates");

        string? failure = null;
        string? formResult = null;
        string? versionResult = null;
        string? detailResult = null;
        string? hoverResult = null;
        List<string>? installUiProblems = null;
        var checkedStyles = 0;
        var problems = new List<string>();
        var viewProblems = new List<string>();
        var viewsBuilt = 0;

        var thread = new Thread(() =>
        {
            try
            {
                // Pack URI приложения работают, когда создан Application (как в настоящем запуске)
                var app = Application.Current ?? new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
                var resources = new ResourceDictionary
                {
                    Source = new Uri("pack://application:,,,/EditorHelper;component/Resources/Styles.xaml", UriKind.Absolute)
                };
                app.Resources.MergedDictionaries.Add(resources);

                foreach (var key in resources.Keys)
                {
                    if (resources[key] is not Style style) continue;
                    var type = style.TargetType;
                    if (type == null || type.IsAbstract || type.GetConstructor(Type.EmptyTypes) == null) continue;
                    if (!typeof(FrameworkElement).IsAssignableFrom(type)) continue;

                    try
                    {
                        var element = (FrameworkElement)Activator.CreateInstance(type)!;
                        element.Style = style;
                        // Шаблон загружается здесь: неверное значение свойства бросает исключение
                        element.ApplyTemplate();
                        if (element is Control control && control.Template != null)
                            control.Template.LoadContent();
                        element.Measure(new Size(400, 200));
                        checkedStyles++;
                    }
                    catch (Exception ex)
                    {
                        var inner = ex;
                        while (inner.InnerException != null) inner = inner.InnerException;
                        problems.Add($"{key} ({type.Name}): {inner.Message}");
                    }
                }
            }
            catch (Exception ex) { failure = ex.ToString(); }

            // Сами экраны: XAML экрана разбирается при создании, ошибка разметки роняет приложение
            void Build(string name, Func<object> create)
            {
                try
                {
                    var view = create();
                    if (view is FrameworkElement fe) { fe.Measure(new Size(900, 700)); fe.Arrange(new Rect(0, 0, 900, 700)); fe.UpdateLayout(); }
                    viewsBuilt++;
                }
                catch (Exception ex)
                {
                    var inner = ex;
                    while (inner.InnerException != null) inner = inner.InnerException;
                    viewProblems.Add($"{name}: {inner.GetType().Name}: {inner.Message}");
                }
            }

            var session = new SessionService("http://127.0.0.1:1");
            var admin = new AdminService("http://127.0.0.1:1", session);
            Build("AdminEditorView (new card)", () => new AdminEditorView(admin, null, _ => { }));

            // Форма старой карточки: запланирована, пакет из поста, старый тип Preset, скрытые поля заполнены
            try
            {
                var at = new DateTime(2030, 5, 6, 7, 8, 0, DateTimeKind.Utc);
                var card = new AdminResource
                {
                    Id = "c1", Slug = "custom-slug", Title = "AE Program", Description = "d", Type = "Preset", Application = "Premiere Pro",
                    SupportedVersions = new() { "2025" }, IsFree = false, Note = "note", Status = "scheduled", ScheduledAt = at,
                    Package = new AdminPackage
                    {
                        PostUrl = "https://t.me/c/4306094397/19", Mode = "auto", InstallerPath = "Adobe 2026/Set-up.exe",
                        Detection = new InstallDetection { UninstallName = "Adobe After Effects 2026" },
                        Files = new() { new AdminPackageFile { Name = "AE.part1.rar", SizeBytes = 3_221_225_472 }, new AdminPackageFile { Name = "AE.part2.rar", SizeBytes = 2_380_741_074 } }
                    }
                };
                var form = new AdminEditorView(admin, card, _ => { });
                form.Measure(new Size(900, 2600)); form.Arrange(new Rect(0, 0, 900, 2600)); form.UpdateLayout();
                var input = (AdminResource)typeof(AdminEditorView).GetMethod("BuildInput", System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Instance)!.Invoke(form, null)!;
                formResult =
                    (input.Status == "scheduled" ? "" : "status ") +
                    (input.ScheduledAt == at ? "" : $"time({input.ScheduledAt:o}) ") +
                    (input.Type == "Preset" ? "" : "type ") +
                    (input.Slug == "custom-slug" && input.IsFree == false && input.Note == "note" && input.SupportedVersions.SequenceEqual(new[] { "2025" }) ? "" : "hidden-fields ") +
                    (input.Package is { Mode: "rar", PostUrl: "https://t.me/c/4306094397/19", InstallerPath: "Adobe 2026/Set-up.exe" } ? "" : "package ") +
                    (input.Package?.Detection.UninstallName == "Adobe After Effects 2026" ? "" : "detection ") +
                    (input.Source == null && input.InstallationType == "Installer" ? "" : "source ");

                // Снимок формы для глаз: только сама форма, не экран
                if (Environment.GetEnvironmentVariable("EH_FORM_PNG") is { Length: > 0 } png)
                {
                    var host = new Border { Background = new SolidColorBrush(Color.FromRgb(18, 18, 22)), Child = form, Width = 900 };
                    host.Measure(new Size(900, double.PositiveInfinity)); host.Arrange(new Rect(host.DesiredSize)); host.UpdateLayout();
                    var bmp = new System.Windows.Media.Imaging.RenderTargetBitmap((int)host.ActualWidth, (int)Math.Min(host.ActualHeight, 4000), 96, 96, PixelFormats.Pbgra32);
                    bmp.Render(host);
                    var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
                    encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(bmp));
                    using var file = System.IO.File.Create(png);
                    encoder.Save(file);
                }
            }
            catch (Exception ex) { formResult = "exception: " + ex.GetBaseException().Message; }
            // Несколько версий в одной карточке: 2024 EXE (основная) и 2020 RAR, затем «Добавить версию»
            try
            {
                var flags = System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Instance;
                var card = new AdminResource
                {
                    Id = "ae", Slug = "adobe-after-effects", Title = "Adobe After Effects", Description = "short", Type = "Program",
                    Application = "After Effects", Version = "2024", Status = "published",
                    Package = new AdminPackage
                    {
                        Id = "p24", Version = "2024", PostUrl = "https://t.me/c/1/24", Mode = "exe", InstallerPath = "Set-up.exe",
                        Detection = new InstallDetection { ExePath = @"%ProgramFiles%\Adobe\Adobe After Effects 2024\AfterFX.exe" },
                        Files = new() { new AdminPackageFile { Name = "Set-up.exe", SizeBytes = 2_000_000_000 } }
                    },
                    ExtraPackages = new()
                    {
                        new AdminPackage
                        {
                            Id = "p20", Version = "2020", PostUrl = "https://t.me/c/1/20", Mode = "rar", InstallerPath = "Adobe 2020/Set-up.exe",
                            Detection = new InstallDetection { ExePath = @"%ProgramFiles%\Adobe\Adobe After Effects 2020\AfterFX.exe", UninstallName = "Adobe After Effects" },
                            Files = new() { new AdminPackageFile { Name = "AE.part1.rar", SizeBytes = 1 }, new AdminPackageFile { Name = "AE.part2.rar", SizeBytes = 1 } }
                        }
                    }
                };
                var form = new AdminEditorView(admin, card, _ => { });
                var blocks = (System.Collections.IList)typeof(AdminEditorView).GetField("_packageBlocks", flags)!.GetValue(form)!;
                var loaded = blocks.Count;

                var add = (System.Windows.Controls.Button)typeof(AdminEditorView).GetField("_addPackageButton", flags)!.GetValue(form)!;
                add.RaiseEvent(new RoutedEventArgs(System.Windows.Controls.Primitives.ButtonBase.ClickEvent));
                var block = blocks[2]!;
                System.Windows.Controls.TextBox Box(object b, string name) => (System.Windows.Controls.TextBox)b.GetType().GetField(name, flags)!.GetValue(b)!;
                Box(block, "_version").Text = "2022";
                Box(block, "_url").Text = "https://t.me/c/1/22";

                var input = (AdminResource)typeof(AdminEditorView).GetMethod("BuildInput", flags)!.Invoke(form, null)!;
                var validate = typeof(AdminEditorView).GetMethod("Validate", flags)!;
                var problem = validate.Invoke(form, null);
                var added = input.Packages?.ElementAtOrDefault(2);

                // Та же версия тем же способом — ошибка
                Box(block, "_version").Text = "2020";
                var twin = validate.Invoke(form, null)?.ToString() ?? "";
                Box(block, "_version").Text = "2022";

                // «Убрать версию» у добавленной
                var remove = (System.Windows.Controls.Button)block.GetType().GetField("_remove", flags)!.GetValue(block)!;
                remove.RaiseEvent(new RoutedEventArgs(System.Windows.Controls.Primitives.ButtonBase.ClickEvent));
                var afterRemove = (AdminResource)typeof(AdminEditorView).GetMethod("BuildInput", flags)!.Invoke(form, null)!;

                versionResult =
                    (loaded == 2 ? "" : $"loaded({loaded}) ") +
                    (problem == null ? "" : $"validate({problem}) ") +
                    (input.Packages is { Count: 3 } && input.Package?.Id == "p24" && input.Packages[1].Id == "p20" && input.Packages[1].Mode == "rar" ? "" : "packages ") +
                    (added is { Id: null, Version: "2022", Mode: "rar", InstallerPath: "Adobe 2020/Set-up.exe", PostUrl: "https://t.me/c/1/22" } ? "" : "new-version ") +
                    (added?.Detection.ExePath == @"%ProgramFiles%\Adobe\Adobe After Effects 2022\AfterFX.exe" && added.Detection.UninstallName == null ? "" : "detection ") +
                    (twin.Contains("повторяет") ? "" : $"twin({twin}) ") +
                    (afterRemove.Packages is { Count: 2 } && blocks.Count == 2 ? "" : "remove ");

                if (Environment.GetEnvironmentVariable("EH_VERSION_PNG") is { Length: > 0 } dir)
                {
                    add.RaiseEvent(new RoutedEventArgs(System.Windows.Controls.Primitives.ButtonBase.ClickEvent));
                    var host = new Border { Background = new SolidColorBrush(Color.FromRgb(18, 18, 22)), Child = form, Width = 1100, Padding = new Thickness(24) };
                    host.Measure(new Size(1100, 4000)); host.Arrange(new Rect(0, 0, 1100, 4000)); host.UpdateLayout();
                    var bmp = new System.Windows.Media.Imaging.RenderTargetBitmap(1100, 4000, 96, 96, PixelFormats.Pbgra32);
                    bmp.Render(host);
                    var crop = new System.Windows.Media.Imaging.CroppedBitmap(bmp, new Int32Rect(0, 740, 1100, (int)Math.Min(host.ActualHeight - 740, 1900)));
                    var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
                    encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(crop));
                    using var file = System.IO.File.Create(System.IO.Path.Combine(dir, "versions.png"));
                    encoder.Save(file);
                }
            }
            catch (Exception ex) { versionResult = "exception: " + ex.GetBaseException().Message; }
            // Страница программы с тремя версиями: переключатель и задача выбранной версии
            try
            {
                var flags = System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.Public;
                ResourcePackage Pkg(string id, string version, string mode, string file, long size) => new()
                {
                    Id = id, Version = version, Mode = mode, Detection = new InstallDetection { ExePath = $@"C:\nope-{id}\app.exe" },
                    Files = new() { new PackageFileInfo { Name = file, SizeBytes = size, Url = "http://127.0.0.1:1/" + file } }
                };
                var multi = new Resource
                {
                    Id = "ae", Title = "Adobe After Effects", Description = "d", Version = "2024", Type = ResourceType.Program, Application = "After Effects",
                    Packages = new() { Pkg("a", "2024", "exe", "Set-up.exe", 3_000_000_000), Pkg("b", "2020", "rar", "AE.rar", 2_000_000_000), Pkg("c", "2020", "exe", "AE.exe", 1_000_000_000) }
                };
                multi.Package = multi.Packages[0];
                // 2020 RAR «установлена»: признак — существующий файл
                multi.Packages[1].Detection = new InstallDetection { ExePath = Environment.ProcessPath };
                var page = new ResourceDetailView(multi, new AppSettings(), new LoadedResourcesService(), null, () => { });
                T Field<T>(string name) => (T)typeof(ResourceDetailView).GetField(name, flags)!.GetValue(page)!;
                var panel = Field<System.Windows.Controls.WrapPanel>("VersionPanel");
                var buttons = panel.Children.OfType<System.Windows.Controls.Button>().Select(b => b.Content?.ToString()).ToList();
                var firstId = page.ResourceId;
                var size1 = Field<System.Windows.Controls.TextBlock>("FileSizeText").Text;
                var statusMain = Field<System.Windows.Controls.TextBlock>("StatusText").Text;
                page.SelectPackage(multi.Packages[1]);
                var size2 = Field<System.Windows.Controls.TextBlock>("FileSizeText").Text;
                var statusInstalled = Field<System.Windows.Controls.TextBlock>("StatusText").Text;
                var buttonInstalled = Field<System.Windows.Controls.Button>("InstallButton").Content?.ToString();

                var deleteOnInstalled = Field<System.Windows.Controls.Button>("DeleteFilesButton").Visibility;

                // 2020 EXE скачана наполовину: на странице есть «Удалить установщик»
                var manager = EditorHelper.Services.Install.InstallManager.Current ??= new EditorHelper.Services.Install.InstallManager();
                var partWork = manager.WorkFolder(multi.ForPackage(multi.Packages[2]));
                System.IO.Directory.CreateDirectory(System.IO.Path.Combine(partWork, "download"));
                System.IO.File.WriteAllBytes(System.IO.Path.Combine(partWork, "download", "AE.exe.part"), new byte[4096]);

                // Открытие из уведомления о версии 2020 EXE: страница сразу на ней
                var fromJob = new ResourceDetailView(multi.ForPackage(multi.Packages[2]), new AppSettings(), new LoadedResourcesService(), null, () => { });
                System.Windows.Controls.Button JobField(string name) => (System.Windows.Controls.Button)typeof(ResourceDetailView).GetField(name, flags)!.GetValue(fromJob)!;
                var deleteButton = JobField("DeleteFilesButton");
                var deleteShown = deleteButton.Visibility == Visibility.Visible && deleteButton.ToolTip?.ToString()?.Contains("4") == true;
                // Продолжение после фонового удаления возвращается в поток страницы через диспетчер
                // (только на время этой проверки: дальше тесты ждут синхронно и упёрлись бы в него)
                var previousContext = System.Threading.SynchronizationContext.Current;
                System.Threading.SynchronizationContext.SetSynchronizationContext(
                    new System.Windows.Threading.DispatcherSynchronizationContext(System.Windows.Threading.Dispatcher.CurrentDispatcher));
                deleteButton.RaiseEvent(new RoutedEventArgs(System.Windows.Controls.Primitives.ButtonBase.ClickEvent));
                for (var i = 0; i < 100 && System.IO.Directory.Exists(partWork); i++)
                {
                    System.Threading.Thread.Sleep(20);
                    System.Windows.Threading.Dispatcher.CurrentDispatcher.Invoke(() => { }, System.Windows.Threading.DispatcherPriority.Background);
                }
                // Удаление в фоне; дождаться, пока страница его отрисует
                for (var i = 0; i < 100 && deleteButton.Visibility == Visibility.Visible; i++)
                {
                    System.Threading.Thread.Sleep(20);
                    System.Windows.Threading.Dispatcher.CurrentDispatcher.Invoke(() => { }, System.Windows.Threading.DispatcherPriority.Background);
                }
                var deleteStatus = ((System.Windows.Controls.TextBlock)typeof(ResourceDetailView).GetField("StatusText", flags)!.GetValue(fromJob)!).Text;
                var deleteAfter = (deleteButton.Visibility, System.IO.Directory.Exists(partWork), JobField("InstallButton").Content?.ToString(), deleteStatus);
                System.Threading.SynchronizationContext.SetSynchronizationContext(previousContext);

                var single = new Resource { Id = "one", Title = "One", Description = "d", Type = ResourceType.Program, Application = "After Effects", Package = Pkg("", "", "exe", "S.exe", 5) };
                var singlePage = new ResourceDetailView(single, new AppSettings(), new LoadedResourcesService(), null, () => { });
                var singlePanel = (System.Windows.Controls.WrapPanel)typeof(ResourceDetailView).GetField("VersionPanel", flags)!.GetValue(singlePage)!;

                detailResult =
                    (panel.Visibility == Visibility.Visible && buttons.SequenceEqual(new[] { "2024", "✓  2020 · RAR", "2020 · EXE" }) ? "" : $"buttons({string.Join("|", buttons)}) ") +
                    (!statusMain.StartsWith("Установлен") && statusInstalled.StartsWith("Установлена версия 2020 · RAR") && buttonInstalled == "Переустановить"
                        ? "" : $"installed({statusMain}|{statusInstalled}|{buttonInstalled}) ") +
                    (firstId == "ae" && page.ResourceId == "ae@b" && page.CardId == "ae" ? "" : $"ids({firstId},{page.ResourceId}) ") +
                    (size1 != size2 ? "" : "size ") +
                    (fromJob.ResourceId == "ae@c" ? "" : $"from-job({fromJob.ResourceId}) ") +
                    (deleteOnInstalled == Visibility.Collapsed ? "" : "delete-on-installed ") +
                    (deleteShown ? "" : $"delete-hidden({deleteButton.Visibility},{deleteButton.ToolTip}) ") +
                    (deleteAfter is (Visibility.Collapsed, false, "Установить", var s) && s.StartsWith("Установщик удалён") ? "" : $"delete-click({deleteAfter}) ") +
                    (singlePanel.Visibility == Visibility.Collapsed && singlePage.ResourceId == "one" ? "" : "single ");
                if (Environment.GetEnvironmentVariable("EH_VERSION_PNG") is { Length: > 0 } shotDir)
                {
                    var host = new Border { Background = new SolidColorBrush(Color.FromRgb(10, 10, 12)), Child = page, Width = 1000, Height = 720, Padding = new Thickness(24) };
                    host.Measure(new Size(1000, 720)); host.Arrange(new Rect(0, 0, 1000, 720)); host.UpdateLayout();
                    var bmp = new System.Windows.Media.Imaging.RenderTargetBitmap(1000, 720, 96, 96, PixelFormats.Pbgra32);
                    bmp.Render(host);
                    var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
                    encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(bmp));
                    using var file = System.IO.File.Create(System.IO.Path.Combine(shotDir, "detail-versions.png"));
                    encoder.Save(file);
                }
            }
            catch (Exception ex) { detailResult = "exception: " + ex.GetBaseException().Message; }

            // Кнопка «Установить» при наведении на карточку каталога. Анимации выключены:
            // тестовый поток завершится, а живые часы анимации на мёртвом потоке роняют процесс
            var motionWas = EditorHelper.Ui.Motion.Enabled;
            EditorHelper.Ui.Motion.Enabled = false;
            try
            {
                var program = new Resource
                {
                    Id = "p1", Title = "Program", Description = "d", Application = "After Effects", Type = ResourceType.Program,
                    Package = new ResourcePackage { Files = new() { new PackageFileInfo { Name = "Setup.exe", SizeBytes = 1, Url = "http://x/1" } } }
                };
                int opened = 0, installs = 0;
                var card = EditorHelper.Ui.ResourceCardView.Create(program, null, () => opened++, onInstall: () => installs++);
                card.Measure(new Size(320, 500)); card.Arrange(new Rect(0, 0, 320, 500)); card.UpdateLayout();
                var button = FindChild<Button>(card);
                var hiddenAtRest = button is { IsHitTestVisible: false, Opacity: 0 };
                card.RaiseEvent(new System.Windows.Input.MouseEventArgs(System.Windows.Input.Mouse.PrimaryDevice, 0) { RoutedEvent = System.Windows.Input.Mouse.MouseEnterEvent });
                var shownOnHover = button?.IsHitTestVisible == true;
                button?.RaiseEvent(new RoutedEventArgs(System.Windows.Controls.Primitives.ButtonBase.ClickEvent));
                card.RaiseEvent(new System.Windows.Input.MouseEventArgs(System.Windows.Input.Mouse.PrimaryDevice, 0) { RoutedEvent = System.Windows.Input.Mouse.MouseLeaveEvent });
                hoverResult =
                    (button?.Content as string == "Установить" ? "" : $"label({button?.Content}) ") +
                    (hiddenAtRest ? "" : "visible-at-rest ") + (shownOnHover ? "" : "not-shown ") +
                    (installs == 1 && opened == 0 ? "" : $"click(install={installs},open={opened}) ") +
                    (button?.IsHitTestVisible == false ? "" : "not-hidden-after-leave ") +
                    (EditorHelper.Ui.ResourceCardView.InstallLabel(program, null, installed: true) == "Переустановить" ? "" : "reinstall ") +
                    (EditorHelper.Ui.ResourceCardView.InstallLabel(new Resource { InstallationType = InstallationType.Installer }, null, false) == "Скачать" ? "" : "download ") +
                    (FindChild<Button>(EditorHelper.Ui.ResourceCardView.Create(program, null, null)) == null ? "" : "admin-preview-has-button");
            }
            catch (Exception ex) { hoverResult = "exception: " + ex.GetBaseException().Message; }
            finally { EditorHelper.Ui.Motion.Enabled = motionWas; }

            // Интерфейс установки, контекстное меню и индикатор в настоящем окне (за краем экрана)
            installUiProblems = TestInstallUi.Run(Environment.GetEnvironmentVariable("EH_UI_SNAPSHOTS"));
            Build("ConfirmDialog", () => new ConfirmDialog("Удалить?", "Это действие нельзя отменить.", "Подсказка", "Удалить"));
            Build("UpdateDialog", () => new UpdateDialog(
                new UpdateRelease { Tag = "v9.9.9", Version = "9.9.9", Notes = "заметки", InstallerName = "EditorHelper-Setup-9.9.9.exe", InstallerUrl = "/x" },
                new UpdateService("http://127.0.0.1:1", session)));
            Build("ResourceDetailView", () =>
            {
                var resource = new LocalCatalogProvider().GetAllResourcesAsync().GetAwaiter().GetResult().First();
                return new ResourceDetailView(resource, new AppSettings(), new LoadedResourcesService(), null, () => { });
            });

            // Скрытые окна WPF этого потока (ввод мыши, диспетчер) закрываются вместе с ним:
            // иначе позднее сообщение в окно умершего потока роняет весь процесс тестов
            // Сначала разбираем отложенные операции (курсор, раскладка), затем корректно завершаем диспетчер
            System.Windows.Threading.Dispatcher.CurrentDispatcher.BeginInvokeShutdown(System.Windows.Threading.DispatcherPriority.ApplicationIdle);
            System.Windows.Threading.Dispatcher.Run();
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();

        check("the style dictionary loads", failure == null, failure);
        check("a good number of styles were exercised", checkedStyles >= 10, checkedStyles.ToString());
        check("every style creates its element and loads its template", problems.Count == 0, string.Join(" | ", problems));
        check("the app's screens and dialogs are created without errors", viewProblems.Count == 0 && viewsBuilt == 4, string.Join(" | ", viewProblems));
        check("the card form keeps a scheduled Telegram package and the fields it no longer shows", formResult == "", formResult);
        check("one card holds several versions; «Add version» copies the method and moves detection to the new year", versionResult == "", versionResult);
        check("the program page switches versions; each version has its own install job", detailResult == "", detailResult);
        check("hovering a catalog card shows an Install button that starts the install, not the card", hoverResult == "", hoverResult);
        check("install UI: survives leaving the page, shows live progress on return, menu and progress bar work",
              installUiProblems is { Count: 0 }, installUiProblems == null ? "not run" : string.Join(" | ", installUiProblems));

        RunPerformanceChecks(check, section);
    }

    // Регрессии производительности: то, что замер показал самым дорогим
    private static void RunPerformanceChecks(Action<string, bool, string?> check, Action<string> section)
    {
        section("Performance guards");

        // --- Обложки с сервера не тянутся на вызывающем потоке
        check("a web address is a remote cover", Ui.ThumbnailLoader.IsRemote("https://example.com/a.png") && Ui.ThumbnailLoader.IsRemote("http://example.com/a.png"), null);
        check("a file path or empty value is not remote", !Ui.ThumbnailLoader.IsRemote("Data/a.png") && !Ui.ThumbnailLoader.IsRemote("") && !Ui.ThumbnailLoader.IsRemote(null) && !Ui.ThumbnailLoader.IsRemote("ftp://x/a.png"), null);

        var clock = System.Diagnostics.Stopwatch.StartNew();
        // Порт 1 никто не слушает: прежний синхронный код ждал бы сетевую ошибку прямо здесь
        var fast = Ui.ThumbnailLoader.TryLoadFast("http://127.0.0.1:1/cover.png");
        check("the fast path never waits for the network", fast == null && clock.ElapsedMilliseconds < 150, clock.ElapsedMilliseconds + " ms");

        System.Windows.Media.Imaging.BitmapImage? downloaded = new();
        string? loadError = null;
        try { downloaded = Ui.ThumbnailLoader.LoadRemoteAsync("http://127.0.0.1:1/cover.png").GetAwaiter().GetResult(); }
        catch (Exception ex) { loadError = ex.Message; }
        check("an unreachable cover ends as a plain placeholder, not an error", loadError == null && downloaded == null, loadError);
        check("a local value is not fetched by the remote loader", Ui.ThumbnailLoader.LoadRemoteAsync("Data/none.png").GetAwaiter().GetResult() == null, null);

        // --- Обложка с сервера: раньше BitmapImage по http не успевал скачаться до Freeze, и всегда была заглушка
        {
            var pixels = new byte[1600 * 900 * 4];
            for (var i = 0; i < pixels.Length; i += 4) { pixels[i] = 40; pixels[i + 1] = 120; pixels[i + 2] = 200; pixels[i + 3] = 255; }
            var source = System.Windows.Media.Imaging.BitmapSource.Create(1600, 900, 96, 96, System.Windows.Media.PixelFormats.Bgra32, null, pixels, 1600 * 4);
            var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
            encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(source));
            using var png = new System.IO.MemoryStream();
            encoder.Save(png);
            var pngBytes = png.ToArray();

            var probe = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, 0);
            probe.Start();
            var port = ((System.Net.IPEndPoint)probe.LocalEndpoint).Port;
            probe.Stop();
            var listener = new System.Net.HttpListener();
            listener.Prefixes.Add($"http://localhost:{port}/");
            listener.Start();
            var published = false;
            var serving = Task.Run(async () =>
            {
                while (listener.IsListening)
                {
                    System.Net.HttpListenerContext ctx;
                    try { ctx = await listener.GetContextAsync(); } catch { break; }
                    if (!published) { ctx.Response.StatusCode = 404; ctx.Response.Close(); continue; }
                    ctx.Response.ContentType = "image/png";
                    ctx.Response.ContentLength64 = pngBytes.Length;
                    await ctx.Response.OutputStream.WriteAsync(pngBytes);
                    ctx.Response.Close();
                }
            });

            var url = $"http://localhost:{port}/api/v1/resources/x/banner";
            var oldRetry = Ui.ThumbnailLoader.RetryAfter;
            Ui.ThumbnailLoader.RetryAfter = TimeSpan.Zero;
            try
            {
                var before = Ui.ThumbnailLoader.LoadRemoteAsync(url).GetAwaiter().GetResult();
                published = true;
                var after = Ui.ThumbnailLoader.LoadRemoteAsync(url).GetAwaiter().GetResult();
                check("a cover from the server is downloaded and shown (not a placeholder)",
                      before == null && after is { IsFrozen: true, PixelWidth: 480 }, after == null ? "null" : $"{after.PixelWidth}x{after.PixelHeight}");
            }
            finally
            {
                Ui.ThumbnailLoader.RetryAfter = oldRetry;
                listener.Stop();
            }
        }

        // --- Законченные анимации появления снимаются: живые часы держат WPF в режиме постоянных кадров
        bool released = false, opacityOk = false, offsetOk = false;
        string? animError = null;
        var thread = new Thread(() =>
        {
            try
            {
                var wasEnabled = Ui.Motion.Enabled;
                Ui.Motion.Enabled = true;
                var card = new Border { Width = 50, Height = 50 };
                // Часы анимации тикают только у элемента в живом окне: окно за краем экрана
                var host = new Window
                {
                    WindowStyle = WindowStyle.None, ShowInTaskbar = false, ShowActivated = false,
                    Left = -5000, Top = -5000, Width = 120, Height = 120, Content = card
                };
                host.Show();
                Ui.Motion.Entrance(card, 0, 12);
                check("entrance starts the animation", card.HasAnimatedProperties, null);

                var frame = new System.Windows.Threading.DispatcherFrame();
                var timer = new System.Windows.Threading.DispatcherTimer { Interval = TimeSpan.FromMilliseconds(1500) };
                timer.Tick += (_, _) => { timer.Stop(); frame.Continue = false; };
                timer.Start();
                System.Windows.Threading.Dispatcher.PushFrame(frame);

                released = !card.HasAnimatedProperties && !((card.RenderTransform as TranslateTransform)?.HasAnimatedProperties ?? false);
                opacityOk = card.Opacity == 1;
                offsetOk = (card.RenderTransform as TranslateTransform)?.Y == 0;
                host.Close();
                Ui.Motion.Enabled = wasEnabled;
            }
            catch (Exception ex) { animError = ex.ToString(); }
            // Окно этого потока закрыто — завершаем и его диспетчер, иначе скрытые окна WPF
            // получат сообщение после смерти потока и уронят процесс
            System.Windows.Threading.Dispatcher.CurrentDispatcher.BeginInvokeShutdown(System.Windows.Threading.DispatcherPriority.ApplicationIdle);
            System.Windows.Threading.Dispatcher.Run();
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        check("the entrance animation runs without errors", animError == null, animError);
        check("a finished entrance animation is released", released, null);
        check("the element ends fully visible and in place", opacityOk && offsetOk, null);
    }

    private static T? FindChild<T>(DependencyObject parent) where T : DependencyObject
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(parent); i++)
        {
            var child = VisualTreeHelper.GetChild(parent, i);
            if (child is T match) return match;
            if (FindChild<T>(child) is { } nested) return nested;
        }
        return null;
    }
}

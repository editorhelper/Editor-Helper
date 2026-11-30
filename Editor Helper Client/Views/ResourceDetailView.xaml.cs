using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media.Animation;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Services.Install;
using EditorHelper.Ui;
using static EditorHelper.Ui.Strings;

namespace EditorHelper.Views;

/// <summary>
/// Страница ресурса внутри основного окна: карточка скрипта или плагина
/// открывается здесь же, а не отдельным окном.
/// </summary>
public partial class ResourceDetailView : UserControl
{
    private readonly Resource _resource;
    private readonly AppSettings _settings;
    private readonly FavoritesService _favoritesService;
    private readonly DownloadService _downloadService;
    private readonly InstallationService _installationService;
    private readonly LoadedResourcesService _loadedService;
    private readonly Action _onClosed;

    private string? _downloadedFilePath;

    // Скачивание и установку ведёт глобальный менеджер: страница лишь показывает их состояние,
    // поэтому уход в другой раздел или закрытие карточки задачу не прерывает
    private readonly InstallManager _manager;
    private readonly Action<System.Net.Http.HttpRequestMessage>? _authorize;

    // Выбранная версия программы (карточка с её пакетом): её ставит кнопка «Установить»,
    // по ней идут прогресс, отмена и «Установлено». У карточки без версий — сама карточка
    private Resource _target;

    /// <summary>Что показывает страница: карточка или её выбранная версия (Id задачи установки).</summary>
    public string ResourceId => _target.Id;

    /// <summary>Карточка программы (без учёта выбранной версии).</summary>
    public string CardId => _resource.Id;

    public ResourcePackage? PackageById(string id) => _resource.InstallPackages.FirstOrDefault(p => p.Id == id);

    public ResourceDetailView(
        Resource resource,
        AppSettings settings,
        LoadedResourcesService loadedService,
        FavoritesService? favoritesService,
        Action onClosed,
        Action<System.Net.Http.HttpRequestMessage>? authorize = null)
    {
        InitializeComponent();

        _resource = resource.Card;
        _target = _resource;
        _settings = settings;
        _loadedService = loadedService;
        _favoritesService = favoritesService ?? new FavoritesService();
        _downloadService = new DownloadService(settings.DownloadFolder);
        _installationService = new InstallationService();
        _onClosed = onClosed;
        _authorize = authorize;
        _manager = InstallManager.Current ??= new InstallManager();

        LoadResourceDetails();
        UpdateFavoriteButton();
        RestoreDownloadState();

        // Кнопки XAML локализуются здесь: словарь применён до создания окна
        CancelButton.Content = "Отмена";
        InstallButton.Content = L("Install");
        DownloadButton.Content = L("Download");
        CopyInstructionsButton.Content = L("Copy instructions");
        if (_resource.InstallPackages.Count > 0) SetupPackageMode(resource.VersionOf != null ? resource.Package : null);

        Loaded += (_, _) =>
        {
            // Вернулись на страницу: показываем актуальное состояние задачи, если она есть
            _manager.JobChanged -= OnJobChanged;
            _manager.JobChanged += OnJobChanged;
            if (_manager.Find(_target.Id) is { } job) Render(job);

            if (!Motion.Enabled) return;
            ContentPanel.Opacity = 0;
            ContentPanel.BeginAnimation(OpacityProperty, new DoubleAnimation(0, 1,
                TimeSpan.FromMilliseconds(300))
            { EasingFunction = Motion.EaseOut });
        };

        // Страницу убрали из окна: только отписываемся. Задача остаётся у менеджера
        // и продолжается в фоне; вернувшись, пользователь увидит её прогресс.
        Unloaded += (_, _) => _manager.JobChanged -= OnJobChanged;
    }

    /// <summary>
    /// Переключатель версий: другие карточки той же программы (After Effects 2024 → 2020).
    /// Нет других версий — ряд не показывается.
    /// </summary>
    public void ShowOtherVersions(IEnumerable<Resource> catalog, Action<Resource> open)
    {
        var others = CardVersions.OtherVersions(_resource, catalog);
        OtherVersionsPanel.Children.Clear();
        OtherVersionsPanel.Visibility = others.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (others.Count == 0) return;

        OtherVersionsPanel.Children.Add(new TextBlock
        {
            Text = "Другие версии:",
            FontSize = 12,
            Foreground = Palette.TextMuted,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 10, 0)
        });
        foreach (var other in others)
        {
            var button = new Button
            {
                Content = CardVersions.VersionLabel(other),
                Style = (Style)FindResource("GlassButtonSmall"),
                Padding = new Thickness(12, 5, 12, 5),
                Margin = new Thickness(0, 0, 8, 0),
                ToolTip = other.Title
            };
            System.Windows.Automation.AutomationProperties.SetName(button, "Версия " + CardVersions.VersionLabel(other));
            button.Click += (_, _) => open(other);
            OtherVersionsPanel.Children.Add(button);
        }
    }

    private void LoadResourceDetails()
    {
        TitleText.Text = _resource.Title;
        AuthorText.Text = string.IsNullOrWhiteSpace(_resource.Author)
            ? _resource.Application
            : $"by {_resource.Author}";

        TypeText.Text = _resource.Type.ToString();
        AppText.Text = _resource.Application;
        VersionText.Text = _resource.InstallPackages.Count > 1 ? ResourceCardView.VersionsCaption(_resource) : $"v{_resource.Version}";

        DescriptionText.Text = _resource.Description;

        if (!string.IsNullOrWhiteSpace(_resource.LongDescription))
            FeaturesText.Text = _resource.LongDescription;
        else
        {
            FeaturesHeader.Visibility = Visibility.Collapsed;
            FeaturesText.Visibility = Visibility.Collapsed;
        }

        AddDetailRow(L("File Name"), _resource.FileName);
        AddDetailRow(L("File Size"), Format.FileSize(_resource.FileSize));
        AddDetailRow(L("Category"), _resource.Category);

        if (_resource.SupportedVersions.Any())
            AddDetailRow(L("Supported Versions"), string.Join(", ", _resource.SupportedVersions));

        AddDetailRow(L("Installation"), DescribeInstallation(_resource.InstallationType));
        AddDetailRow(L("Published"), Format.Date(_resource.PublishedAt));
        AddDetailRow(L("Updated"), Format.Date(_resource.UpdatedAt));
        AddDetailRow(L("License"), _resource.IsFree ? L("Free") : L("Paid"));
        AddDetailRow(L("Checksum"), _resource.Checksum);

        if (_resource.Tags.Any())
        {
            foreach (var tag in _resource.Tags)
            {
                var tagBorder = new Border
                {
                    Background = Palette.Glass,
                    BorderBrush = Palette.GlassBorder,
                    BorderThickness = new Thickness(1),
                    CornerRadius = new CornerRadius(999),
                    Padding = new Thickness(12, 5, 12, 5),
                    Margin = new Thickness(0, 0, 8, 8)
                };

                tagBorder.Child = new TextBlock
                {
                    Text = $"#{tag}",
                    FontSize = 12,
                    Foreground = Palette.TextSecondary
                };

                TagsPanel.Children.Add(tagBorder);
            }
        }
        else
        {
            TagsHeader.Visibility = Visibility.Collapsed;
        }

        FileSizeText.Text = $"Download size: {Format.FileSize(_resource.FileSize)}";

        // Кнопка Install показывается сразу, если способ установки поддерживается,
        // и после скачивания — если требуется сначала скачать файл.
        InstallButton.Visibility = CanInstallWithoutDownload()
            ? Visibility.Visible
            : Visibility.Collapsed;

        if (string.IsNullOrWhiteSpace(_resource.DownloadUrl))
            DownloadButton.IsEnabled = false;
    }

    /// <summary>Восстанавливает состояние кнопок, если ресурс уже скачивался ранее.</summary>
    private void RestoreDownloadState()
    {
        var existing = _loadedService.GetFilePath(_resource.Id);
        if (existing == null) return;

        _downloadedFilePath = existing;
        DownloadButton.Content = L("Downloaded");
        InstallButton.Visibility = Visibility.Visible;
    }

    private bool CanInstallWithoutDownload() =>
        _resource.InstallationType == InstallationType.Manual;

    private static string DescribeInstallation(InstallationType type) => type switch
    {
        InstallationType.CopyToFolder => L("Copy to a folder you choose"),
        InstallationType.Script => L("Automatic script installation"),
        InstallationType.Installer => L("Runs a separate installer"),
        InstallationType.Extension => L("Extension manager"),
        _ => L("Manual installation")
    };

    private void AddDetailRow(string label, string? value)
    {
        var grid = new Grid { Margin = new Thickness(0, 0, 0, 10) };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(150) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        var labelBlock = new TextBlock
        {
            Text = label,
            FontSize = 13,
            FontWeight = FontWeights.Medium,
            Foreground = Palette.TextPrimary,
            VerticalAlignment = VerticalAlignment.Top
        };
        Grid.SetColumn(labelBlock, 0);

        var valueBlock = new TextBlock
        {
            Text = string.IsNullOrWhiteSpace(value) ? "—" : value,
            FontSize = 13,
            Foreground = Palette.TextSecondary,
            TextWrapping = TextWrapping.Wrap,
            VerticalAlignment = VerticalAlignment.Top
        };
        Grid.SetColumn(valueBlock, 1);

        grid.Children.Add(labelBlock);
        grid.Children.Add(valueBlock);
        DetailsPanel.Children.Add(grid);
    }

    /// <summary>Диалог с владельцем — основным окном, а не отдельной страницей.</summary>
    private MessageBoxResult Message(
        string text, string title,
        MessageBoxButton button = MessageBoxButton.OK,
        MessageBoxImage image = MessageBoxImage.None) =>
        MessageBox.Show(Window.GetWindow(this), text, title, button, image);

    private void BackButton_Click(object sender, RoutedEventArgs e) => _onClosed();

    // ---------------------------------------------------------------- Загрузка

    private void DownloadButton_Click(object sender, RoutedEventArgs e)
    {
        if (_manager.Find(_target.Id) is { IsRunning: true } running) { Render(running); return; }

        // Существующий файл не перезаписываем без подтверждения
        var existing = Path.Combine(
            _downloadService.GetDownloadFolder(),
            string.IsNullOrWhiteSpace(_resource.FileName) ? $"{_resource.Slug}.zip" : _resource.FileName);

        var overwrite = false;
        if (File.Exists(existing))
        {
            var dialog = new ConfirmDialog("Файл уже скачан",
                $"«{Path.GetFileName(existing)}» уже лежит в папке загрузок. Скачать заново и заменить его?",
                null, "Скачать заново") { Owner = Window.GetWindow(this) };
            if (dialog.ShowDialog() != true) return;
            overwrite = true;
        }

        var loaded = _loadedService;
        var id = _resource.Id;
        Render(_manager.StartDownload(_resource, _downloadService, overwrite, path => loaded.MarkDownloaded(id, path)));
    }

    /// <summary>
    /// То же, что основная кнопка страницы: программа из поста ставится целиком,
    /// скачанный ресурс устанавливается, нескачанный — скачивается.
    /// </summary>
    public void StartInstall()
    {
        if (_target.Package is { Files.Count: > 0 })
            PackageInstall_Click(InstallButton, new RoutedEventArgs());
        else if (InstallButton.Visibility == Visibility.Visible)
            InstallButton_Click(InstallButton, new RoutedEventArgs());
        else if (DownloadButton.IsEnabled)
            DownloadButton_Click(DownloadButton, new RoutedEventArgs());
    }

    private void CancelButton_Click(object sender, RoutedEventArgs e)
    {
        if (_manager.Find(_target.Id) is not { IsRunning: true } job) return;
        _manager.Cancel(_target.Id);
        CancelButton.IsEnabled = false;
        StatusText.Text = job.Status.Stage == InstallStage.Waiting ? "Прекращаем ожидание…" : "Отмена…";
    }

    // ---------------------------------------------------------------- Отображение задачи

    private void OnJobChanged(InstallJob job)
    {
        if (string.Equals(job.ResourceId, _target.Id, StringComparison.OrdinalIgnoreCase)) Render(job);
    }

    /// <summary>
    /// Рисует состояние задачи: прогресс, текст, кнопки. Вызывается на каждое изменение
    /// и при возврате на страницу, поэтому опирается только на состояние задачи.
    /// </summary>
    private void Render(InstallJob job)
    {
        var package = job.Kind == InstallJobKind.Package;
        var primary = package ? InstallButton : DownloadButton;
        var status = job.Status;

        if (job.IsRunning)
        {
            if (package) DeleteFilesButton.Visibility = Visibility.Collapsed;
            primary.IsEnabled = false;
            primary.Content = package ? "Установка…" : "Скачивание…";
            CancelButton.Visibility = Visibility.Visible;
            CancelButton.IsEnabled = !job.CancelRequested;
            // Пока работает установщик Windows, отмена лишь прекращает ожидание: подписываем честно
            CancelButton.Content = status.Stage == InstallStage.Waiting ? "Не ждать" : "Отмена";

            StatusText.Foreground = (System.Windows.Media.Brush)FindResource("TextSecondary");
            StatusText.Text = job.WaitingForUser ? "Ждём вашего решения в окне подтверждения" : status.Text;
            SetDetail(status.Detail);

            DownloadProgressBar.Visibility = Visibility.Visible;
            DownloadProgressBar.IsIndeterminate = status.Percent == null;
            if (status.Percent is { } percent) DownloadProgressBar.Value = percent;
            return;
        }

        // Завершена
        DownloadProgressBar.Visibility = Visibility.Collapsed;
        DownloadProgressBar.Reset();
        CancelButton.Visibility = Visibility.Collapsed;
        CancelButton.IsEnabled = true;
        primary.IsEnabled = true;
        SetDetail(null);

        var outcome = job.Outcome;
        if (package)
        {
            if (outcome?.Installed == true)
            {
                RefreshInstalledState();
                return;
            }
            StatusText.Text = outcome?.Message ?? status.Text;
            StatusText.Foreground = status.Stage == InstallStage.Cancelled ? (System.Windows.Media.Brush)FindResource("TextMuted") : Palette.Danger;
            // Файлы уже скачаны: следующее нажатие сразу откроет установщик
            InstallButton.Content = _manager.HasDownloaded(_target) ? RunInstallerLabel : "Повторить";
            UpdateDeleteFilesButton();
            return;
        }

        if (outcome?.Installed == true && job.DownloadedPath != null)
        {
            _downloadedFilePath = job.DownloadedPath;
            DownloadButton.Content = L("Downloaded");
            InstallButton.Visibility = Visibility.Visible;
            StatusText.Text = status.Text;
            StatusText.Foreground = Palette.Success;
        }
        else
        {
            DownloadButton.Content = L("Download");
            StatusText.Text = outcome?.Message ?? status.Text;
            StatusText.Foreground = status.Stage == InstallStage.Cancelled ? (System.Windows.Media.Brush)FindResource("TextMuted") : Palette.Danger;
        }
    }

    private void SetDetail(string? detail)
    {
        StatusDetail.Text = detail ?? "";
        StatusDetail.Visibility = string.IsNullOrEmpty(detail) ? Visibility.Collapsed : Visibility.Visible;
    }

    // ---------------------------------------------------------------- Установка из поста Telegram

    /// <summary>
    /// Карточка с пакетом из Telegram: одна основная кнопка «Установить» делает всё сама
    /// (скачивание, распаковка, установщик, проверка). Состояние «Установлено» берётся из
    /// реальной проверки программы при каждом открытии карточки.
    /// </summary>
    private void SetupPackageMode(ResourcePackage? preferred)
    {
        DownloadButton.Visibility = Visibility.Collapsed;
        InstallButton.Visibility = Visibility.Visible;
        InstallButton.Style = (Style)FindResource("PrimaryButton");
        InstallButton.Click -= InstallButton_Click;
        InstallButton.Click += PackageInstall_Click;

        // Открыли страницу во время установки одной из версий — сразу показываем её
        var packages = _resource.InstallPackages;
        var running = packages.FirstOrDefault(p => _manager.Find(_resource.ForPackage(p).Id) is { IsRunning: true });
        SelectPackage(preferred != null ? packages.FirstOrDefault(p => p.Id == preferred.Id) ?? packages[0] : running ?? packages[0]);
    }

    /// <summary>Выбор версии: кнопки версий, размер, состояние установки или идущая задача этой версии.</summary>
    public void SelectPackage(ResourcePackage package)
    {
        _target = _resource.ForPackage(package);
        BuildVersionButtons();

        DownloadProgressBar.Visibility = Visibility.Collapsed;
        DownloadProgressBar.Reset();
        CancelButton.Visibility = Visibility.Collapsed;
        CancelButton.IsEnabled = true;
        InstallButton.IsEnabled = true;
        SetDetail(null);

        var total = package.Files.Sum(f => f.SizeBytes);
        FileSizeText.Text = package.Files.Count > 1
            ? $"{Format.FileSize(total)} · {package.Files.Count} файлов"
            : Format.FileSize(total);
        if (_manager.Find(_target.Id) is { } job) Render(job);
        else RefreshInstalledState();
    }

    private void BuildVersionButtons()
    {
        var packages = _resource.InstallPackages;
        VersionPanel.Children.Clear();
        VersionPanel.Visibility = packages.Count > 1 ? Visibility.Visible : Visibility.Collapsed;
        if (packages.Count < 2) return;

        VersionPanel.Children.Add(new TextBlock
        {
            Text = "Версия:",
            FontSize = 12,
            Foreground = Palette.TextMuted,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 10, 0)
        });
        var labels = CardVersions.PackageLabels(_resource);
        for (var i = 0; i < packages.Count; i++)
        {
            var package = packages[i];
            var selected = ReferenceEquals(package, _target.Package);
            var installed = ProgramDetection.Detect(_resource, package).State == InstallState.Installed;
            var button = new Button
            {
                // Установленная версия отмечена галочкой прямо на кнопке
                Content = installed ? "✓  " + labels[i] : labels[i],
                ToolTip = installed ? "Эта версия установлена" : null,
                // Выбранная версия — светлая кнопка, остальные — стеклянные: тот же чёрно-белый язык
                Style = (Style)FindResource(selected ? "PrimaryButton" : "GlassButton"),
                Height = 32,
                MinWidth = 64,
                Padding = new Thickness(14, 0, 14, 0),
                FontSize = 12.5,
                Margin = new Thickness(0, 0, 8, 0)
            };
            System.Windows.Automation.AutomationProperties.SetName(button, "Версия " + labels[i] + (installed ? ", установлена" : ""));
            if (!selected) button.Click += (_, _) => SelectPackage(package);
            VersionPanel.Children.Add(button);
        }
    }

    internal const string RunInstallerLabel = "Запустить установщик";

    private void RefreshInstalledState()
    {
        var detection = ProgramDetection.Detect(_target, fresh: true);
        var several = _resource.InstallPackages.Count > 1;
        if (detection.State == InstallState.Installed)
        {
            InstallButton.Content = "Переустановить";
            // Несколько версий: явно пишем, какая именно стоит
            var index = _resource.InstallPackages.ToList().IndexOf(_target.Package!);
            var label = several && index >= 0 ? CardVersions.PackageLabels(_resource)[index] : null;
            StatusText.Text = (label != null ? $"Установлена версия {label}" : "Установлено") +
                              // «1.0.0+abc123» — служебный хвост сборки пользователю не нужен
                              (detection.Version is { Length: > 0 } v ? $" · {v.Split('+')[0].Trim()}" : "");
            StatusText.Foreground = Palette.Success;
            // Программа стоит — скачанный для неё установщик только занимает место
            var manager = _manager;
            var target = _target;
            DeleteFilesButton.Visibility = Visibility.Collapsed;
            _ = Task.Run(() => { try { manager.DeleteFiles(target); } catch { } });
            return;
        }
        else if (_manager.HasDownloaded(_target))
        {
            // Прошлый запуск не довёл установку до конца, файлы на месте: установщик откроется сразу
            InstallButton.Content = RunInstallerLabel;
            StatusText.Foreground = (System.Windows.Media.Brush)FindResource("TextMuted");
            StatusText.Text = "Файлы уже скачаны: установщик откроется сразу";
        }
        else
        {
            InstallButton.Content = "Установить";
            StatusText.Foreground = (System.Windows.Media.Brush)FindResource("TextMuted");
            var package = _target.Package!;
            var plan = EditorHelper.Shared.PackagePlanner.Plan(package.Files.Select(f => f.Name), package.Mode, package.InstallerPath);
            StatusText.Text = plan.Scenario switch
            {
                EditorHelper.Shared.PackageScenario.MultiVolume => $"Многотомный архив: {plan.Archives[0].Volumes.Count} частей",
                EditorHelper.Shared.PackageScenario.IndependentArchives => $"{plan.Archives.Count} архива",
                _ => ""
            };
        }
        UpdateDeleteFilesButton();
    }

    /// <summary>
    /// «Удалить установщик» видна, пока для версии что-то скачано (целиком или частично)
    /// и установка не идёт. В подсказке — сколько места освободится.
    /// </summary>
    private void UpdateDeleteFilesButton()
    {
        var size = _manager.Find(_target.Id) is { IsRunning: true } ? 0 : _manager.DownloadedSize(_target);
        DeleteFilesButton.Visibility = size > 0 ? Visibility.Visible : Visibility.Collapsed;
        DeleteFilesButton.IsEnabled = true;
        DeleteFilesButton.ToolTip = size > 0 ? $"Удалить скачанные файлы этой версии и освободить {Format.FileSize(size)}" : null;
        System.Windows.Automation.AutomationProperties.SetName(DeleteFilesButton,
            size > 0 ? $"Удалить установщик, {Format.FileSize(size)}" : "Удалить установщик");
    }

    private async void DeleteFilesButton_Click(object sender, RoutedEventArgs e)
    {
        if (_manager.Find(_target.Id) is { IsRunning: true }) return;
        DeleteFilesButton.IsEnabled = false;
        var manager = _manager;
        var target = _target;
        var freed = await Task.Run(() => { try { return manager.DeleteFiles(target); } catch { return 0L; } });
        var left = manager.DownloadedSize(target);
        if (!ReferenceEquals(target, _target)) return; // пока удаляли, выбрали другую версию

        // Прошлая неудачная попытка больше не актуальна: страница возвращается к «Установить»
        _manager.Forget(_target.Id);
        RefreshInstalledState();
        if (left > 0)
        {
            StatusText.Text = "Часть файлов занята (установщик ещё открыт?). Закройте его и нажмите ещё раз.";
            StatusText.Foreground = Palette.Danger;
        }
        else
        {
            StatusText.Text = $"Установщик удалён, освобождено {Format.FileSize(freed)}";
            StatusText.Foreground = (System.Windows.Media.Brush)FindResource("TextMuted");
        }
    }

    private void PackageInstall_Click(object sender, RoutedEventArgs e)
    {
        if (_manager.Find(_target.Id) is { IsRunning: true } running) { Render(running); return; }
        if (_authorize == null)
        {
            Message("Войдите в аккаунт, чтобы установить программу.", "Установка", MessageBoxButton.OK, MessageBoxImage.Information);
            return;
        }

        DownloadProgressBar.Reset();
        Render(_manager.StartPackage(_target, _authorize));
    }

    // ---------------------------------------------------------------- Установка

    private async void InstallButton_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not Button button) return;

        if (string.IsNullOrEmpty(_downloadedFilePath) &&
            _resource.InstallationType != InstallationType.Manual)
        {
            Message("Download the resource first, then install it.", "Not Downloaded",
                MessageBoxButton.OK, MessageBoxImage.Warning);
            return;
        }

        // Установка затрагивает файлы Adobe — спрашиваем подтверждение
        var confirmation = Message(
            $"Editor Helper will install \"{_resource.Title}\".\n\n" +
            "Only proceed if you trust this resource and want it placed in your " +
            $"{_resource.Application} folders.",
            "Confirm Installation",
            MessageBoxButton.YesNo,
            MessageBoxImage.Question);

        if (confirmation != MessageBoxResult.Yes) return;

        button.IsEnabled = false;
        button.Content = "Installing...";

        try
        {
            var result = await _installationService.InstallResourceAsync(_resource, _downloadedFilePath ?? "");

            if (!result.Success)
            {
                Message(result.Message, "Installation Failed",
                    MessageBoxButton.OK, MessageBoxImage.Error);

                button.Content = "Install";
                button.IsEnabled = true;
                return;
            }

            if (result.RequiresManualSteps)
            {
                ShowInstructions(result.Message, result.Instructions ?? "");
                button.Content = "Install";
                button.IsEnabled = true;
            }
            else
            {
                if (result.InstalledPath != null)
                    _loadedService.MarkInstalled(_resource.Id, result.InstalledPath);

                Message(result.Message, "Installation Complete",
                    MessageBoxButton.OK, MessageBoxImage.Information);

                button.Content = "Installed";
            }

            StatusText.Text = result.Message;
        }
        catch (Exception ex)
        {
            Message($"Installation failed.\n\n{ex.Message}", "Installation Error",
                MessageBoxButton.OK, MessageBoxImage.Error);

            button.Content = "Install";
            button.IsEnabled = true;
        }
    }

    /// <summary>
    /// Инструкция ручной установки показывается оверлеем на этой же странице:
    /// текст длинный, его удобнее читать и копировать, чем в MessageBox.
    /// </summary>
    private void ShowInstructions(string summary, string instructions)
    {
        InstructionsSummary.Text = summary;
        InstructionsBody.Text = instructions;
        InstructionsBody.ScrollToHome();
        CopyInstructionsButton.Content = "Copy instructions";
        InstructionsOverlay.Visibility = Visibility.Visible;

        if (Motion.Enabled)
        {
            InstructionsOverlay.Opacity = 0;
            InstructionsOverlay.BeginAnimation(OpacityProperty, new DoubleAnimation(0, 1,
                TimeSpan.FromMilliseconds(Motion.Base))
            { EasingFunction = Motion.EaseOut });
        }
    }

    private void CloseInstructionsButton_Click(object sender, RoutedEventArgs e) =>
        InstructionsOverlay.Visibility = Visibility.Collapsed;

    private void CopyInstructionsButton_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            Clipboard.SetText(InstructionsBody.Text);
            // Ненавязчивое подтверждение копирования
            CopyInstructionsButton.Content = "Copied ✓";
            var timer = new System.Windows.Threading.DispatcherTimer
            {
                Interval = TimeSpan.FromSeconds(1.6)
            };
            timer.Tick += (_, _) =>
            {
                timer.Stop();
                CopyInstructionsButton.Content = "Copy instructions";
            };
            timer.Start();
        }
        catch { /* буфер обмена занят */ }
    }

    private void OpenFolderButton_Click(object sender, RoutedEventArgs e) => OpenAdobeFolder();

    private void OpenAdobeFolder()
    {
        try
        {
            var folder = _installationService.GetSuggestedFolder(_resource.Application);
            if (folder == null || !Directory.Exists(folder))
            {
                Message($"Folder not found:\n{folder}\n\nCreate it manually or check that {_resource.Application} is installed.",
                    "Folder Not Found", MessageBoxButton.OK, MessageBoxImage.Information);
                return;
            }

            Process.Start(new ProcessStartInfo
            {
                FileName = folder,
                UseShellExecute = true
            });
        }
        catch (Exception ex)
        {
            Message($"Could not open the folder.\n\n{ex.Message}", "Error",
                MessageBoxButton.OK, MessageBoxImage.Error);
        }
    }

    // ---------------------------------------------------------------- Избранное

    private async void FavoriteButton_Click(object sender, RoutedEventArgs e)
    {
        FavoriteButton.IsEnabled = false;
        try
        {
            if (_favoritesService.IsServerBacked)
                await _favoritesService.ToggleFavoriteAsync(_resource.Id);
            else
                _favoritesService.ToggleFavorite(_resource.Id);
            UpdateFavoriteButton();
            Motion.Pulse(FavoriteButton, _favoritesService.IsFavorite(_resource.Id) ? 1.3 : 1.12);
        }
        catch (Exception ex)
        {
            Message(ex.Message, "Favorites", MessageBoxButton.OK, MessageBoxImage.Information);
        }
        finally { FavoriteButton.IsEnabled = true; }
    }

    private void UpdateFavoriteButton()
    {
        var isFavorite = _favoritesService.IsFavorite(_resource.Id);
        FavoriteButton.Content = isFavorite ? "♥" : "♡";
        FavoriteButton.Foreground = isFavorite ? Palette.Accent : Palette.TextSecondary;
    }
}

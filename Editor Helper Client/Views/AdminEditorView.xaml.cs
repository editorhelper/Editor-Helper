using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Microsoft.Win32;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Ui;

namespace EditorHelper.Views;

/// <summary>
/// Форма карточки каталога: создание и редактирование. Живёт внутри главного
/// окна как обычная страница раздела Admin, а не отдельным окном.
///
/// Все поля уходят на сервер одним сохранением, сервер проверяет права и
/// содержимое — клиентская валидация нужна только чтобы не отправлять
/// заведомо неполную форму.
///
/// Файл программы берётся из поста Telegram: админ указывает ссылку на пост, способ
/// установки (EXE или архив с EXE) и имя установщика. Сам файл в админке не загружается —
/// сервер читает пост и отдаёт файлы приложению. Старые карточки с другими источниками
/// (документ, внешняя ссылка, файл на сервере) сохраняют их, пока не указан пост.
/// Обложка грузится отдельным запросом после сохранения, потому что путь к ней
/// привязан к идентификатору карточки.
/// </summary>
public partial class AdminEditorView : UserControl
{
    /// <summary>Типы контента в форме: значение для сервера и подпись.</summary>
    private static readonly (string Value, string Label)[] TypeOptions =
    {
        ("Script", "Скрипт"), ("Program", "Программа"), ("Plugin", "Плагин")
    };

    private static readonly string[] Applications = { "After Effects", "Premiere Pro", "Photoshop" };

    private const int MaxLinks = 8;

    private readonly AdminService _admin;
    private readonly AdminResource? _current;
    private readonly Action<string?> _onClosed;

    // Карточка уже создана этой формой (например, не загрузилась обложка):
    // повторное «Сохранить» обновляет её, а не создаёт вторую
    private string? _savedId;

    private readonly TextBox _title = CreateBox();
    private readonly TextBox _description = CreateBox();
    private readonly TextBox _longDescription = CreateArea(110);
    private readonly TextBox _version = CreateBox();
    private readonly TextBox _author = CreateBox();
    private readonly TextBox _tags = CreateBox();
    private readonly TextBox _documentation = CreateBox();

    // Значения типа параллельно пунктам списка: у старой карточки может быть тип вне трёх основных
    private readonly List<string> _typeValues = TypeOptions.Select(t => t.Value).ToList();
    private readonly ComboBox _type = CreateCombo(TypeOptions.Select(t => t.Label).ToArray());
    private readonly ComboBox _application = CreateCombo(Applications);
    private readonly ComboBox _status = CreateCombo(new[] { "Черновик", "Опубликовано", "Запланировано" });

    private readonly StackPanel _schedulePanel = new() { Visibility = Visibility.Collapsed };
    private readonly TextBox _scheduleDate = CreateBox();
    private readonly TextBox _scheduleTime = CreateBox();

    private readonly CheckBox _featured = new() { Content = "Показывать в подборке на главной" };

    private readonly TextBlock _legacySource = CreateStateText();

    private readonly StackPanel _linksHost = new();

    private readonly TextBlock _bannerState = CreateStateText();
    private readonly Image _bannerPreview = new()
    {
        Height = 120,
        Stretch = Stretch.UniformToFill,
        HorizontalAlignment = HorizontalAlignment.Stretch
    };

    private string? _bannerFileName;
    private byte[]? _bannerBytes;
    private ImageSource? _bannerImage;
    private bool _busy;

    /// <param name="onClosed">
    /// Вызывается при закрытии формы: сообщение для уведомления, если карточка
    /// сохранена, или null, если пользователь отказался от изменений.
    /// </param>
    public AdminEditorView(AdminService admin, AdminResource? current, Action<string?> onClosed)
    {
        InitializeComponent();

        // Кнопки XAML локализуются здесь: словарь применён до создания окна
        CancelButton.Content = EditorHelper.Ui.Strings.L("Cancel");
        SaveButton.Content = EditorHelper.Ui.Strings.L("Create card");

        _admin = admin;
        _current = current;
        _onClosed = onClosed;

        HeaderTitle.Text = current == null ? "Новая карточка" : "Редактирование карточки";
        SaveButton.Content = current == null ? "Создать карточку" : "Сохранить изменения";

        BuildForm();
        LoadValues();
        AttachPreviewUpdates();
        UpdatePreview();

        Loaded += (_, _) => _title.Focus();
    }

    // ---------------------------------------------------------------- Форма

    private void BuildForm()
    {
        FormPanel.Children.Add(SectionHeader("Основное"));
        FormPanel.Children.Add(Labeled("Название *", _title));
        FormPanel.Children.Add(Labeled("Краткое описание — текст в карточке каталога *", _description));
        FormPanel.Children.Add(Labeled("Полное описание — страница ресурса", _longDescription));

        FormPanel.Children.Add(TwoColumns(
            ("Тип *", _type),
            ("Для какого редактора *", _application)));

        FormPanel.Children.Add(TwoColumns(
            ("Автор или разработчик", _author),
            ("Версия", _version)));

        FormPanel.Children.Add(Labeled("Статус *", _status));
        _schedulePanel.Children.Add(TwoColumns(
            ("Дата публикации (дд.мм.гггг)", _scheduleDate),
            ("Время (чч:мм, по вашему часовому поясу)", _scheduleTime)));
        FormPanel.Children.Add(_schedulePanel);
        _status.SelectionChanged += (_, _) =>
        {
            _schedulePanel.Visibility = _status.SelectedIndex == 2 ? Visibility.Visible : Visibility.Collapsed;
            if (_status.SelectedIndex == 2 && _scheduleDate.Text.Length == 0)
            {
                // Подсказка по умолчанию: завтра в полдень
                var tomorrow = DateTime.Now.Date.AddDays(1).AddHours(12);
                _scheduleDate.Text = tomorrow.ToString("dd.MM.yyyy");
                _scheduleTime.Text = tomorrow.ToString("HH:mm");
            }
        };

        FormPanel.Children.Add(Labeled("Теги через запятую", _tags));
        _featured.Margin = new Thickness(0, 0, 0, 4);
        FormPanel.Children.Add(_featured);

        FormPanel.Children.Add(SectionHeader("Установка через Telegram"));
        FormPanel.Children.Add(InstallEditor());

        FormPanel.Children.Add(SectionHeader("Документация и ссылки"));
        FormPanel.Children.Add(Labeled("Документация или инструкция", _documentation,
            "Только http/https. Внутренние адреса сервер отклоняет."));
        FormPanel.Children.Add(LinksEditor());

        FormPanel.Children.Add(SectionHeader("Обложка"));
        FormPanel.Children.Add(BannerEditor());
    }

    private static TextBlock SectionHeader(string text) => new()
    {
        Text = text,
        FontSize = 13,
        FontWeight = FontWeights.SemiBold,
        Foreground = Palette.TextPrimary,
        Margin = new Thickness(0, 24, 0, 12)
    };

    private static TextBox CreateBox() => new() { FontSize = 13 };

    private static TextBox CreateArea(double height) => new()
    {
        FontSize = 13,
        Height = height,
        AcceptsReturn = true,
        TextWrapping = TextWrapping.Wrap,
        VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
        VerticalContentAlignment = VerticalAlignment.Top
    };

    private static ComboBox CreateCombo(string[] items)
    {
        var combo = new ComboBox { FontSize = 12.5, MaxDropDownHeight = 260 };
        foreach (var item in items) combo.Items.Add(item);
        if (items.Length > 0) combo.SelectedIndex = 0;
        return combo;
    }

    private static TextBlock CreateStateText() => new()
    {
        FontSize = 11.5,
        Foreground = Palette.TextMuted,
        TextWrapping = TextWrapping.Wrap,
        Margin = new Thickness(0, 8, 0, 0)
    };

    /// <summary>
    /// Поле ввода в стеклянной рамке — тот же вид, что в настройках.
    /// Список получает стиль целиком: его шаблон уже рисует границу и скругление,
    /// поэтому оборачивать его в ещё одну рамку нельзя (получился бы двойной контур).
    /// </summary>
    private static FrameworkElement Framed(FrameworkElement input)
    {
        if (input is ComboBox combo)
        {
            combo.Style = (Style)Application.Current.FindResource("GlassComboBox");
            return combo;
        }

        if (input is TextBox box) box.Style = (Style)Application.Current.FindResource("GlassTextBox");

        return new Border
        {
            Background = Palette.Glass,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(10),
            Child = input
        };
    }

    private static FrameworkElement Labeled(string label, FrameworkElement input, string? hint = null)
    {
        var panel = new StackPanel { Margin = new Thickness(0, 0, 0, 14) };
        panel.Children.Add(new TextBlock
        {
            Text = label,
            FontSize = 11.5,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(2, 0, 0, 6)
        });
        panel.Children.Add(Framed(input));

        if (hint != null)
        {
            panel.Children.Add(new TextBlock
            {
                Text = hint,
                FontSize = 11,
                Foreground = Palette.TextMuted,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(2, 6, 0, 0)
            });
        }

        return panel;
    }

    private FrameworkElement TwoColumns(
        (string Label, FrameworkElement Input) left, (string Label, FrameworkElement Input) right)
    {
        var grid = new Grid { Margin = new Thickness(0, 0, 0, 14) };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        var leftPanel = (StackPanel)Labeled(left.Label, left.Input);
        leftPanel.Margin = new Thickness(0, 0, 10, 0);
        var rightPanel = (StackPanel)Labeled(right.Label, right.Input);
        rightPanel.Margin = new Thickness(10, 0, 0, 0);

        Grid.SetColumn(leftPanel, 0);
        Grid.SetColumn(rightPanel, 1);
        grid.Children.Add(leftPanel);
        grid.Children.Add(rightPanel);
        return grid;
    }

    // ---------------------------------------------------------------- Дополнительные ссылки

    private FrameworkElement LinksEditor()
    {
        var panel = new StackPanel { Margin = new Thickness(0, 0, 0, 6) };

        panel.Children.Add(new TextBlock
        {
            Text = $"Дополнительные ссылки (до {MaxLinks}): сайт автора, демо, changelog",
            FontSize = 11.5,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(2, 0, 0, 8)
        });

        panel.Children.Add(_linksHost);

        var add = new Button
        {
            Content = "Добавить ссылку",
            Style = (Style)FindResource("GlassButtonSmall"),
            Padding = new Thickness(14, 7, 14, 7),
            HorizontalAlignment = HorizontalAlignment.Left,
            Margin = new Thickness(0, 2, 0, 14)
        };
        add.Click += (_, _) =>
        {
            if (_linkRows.Count >= MaxLinks)
            {
                SetStatus($"Больше {MaxLinks} ссылок добавить нельзя.");
                return;
            }
            AddLinkRow("", "");
        };
        panel.Children.Add(add);

        return panel;
    }

    private sealed class LinkRow
    {
        public required TextBox Label { get; init; }
        public required TextBox Url { get; init; }
    }

    private readonly List<LinkRow> _linkRows = new();

    private void AddLinkRow(string label, string url)
    {
        var row = new Grid { Margin = new Thickness(0, 0, 0, 8) };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(180) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        var labelBox = CreateBox();
        labelBox.Text = label;
        labelBox.ToolTip = "Название ссылки";
        var urlBox = CreateBox();
        urlBox.Text = url;
        urlBox.ToolTip = "https://…";

        var remove = new Button
        {
            Content = "",
            FontFamily = new FontFamily("Segoe MDL2 Assets"),
            FontSize = 11,
            Style = (Style)FindResource("GlassButtonSmall"),
            Padding = new Thickness(9, 7, 9, 7),
            Margin = new Thickness(8, 0, 0, 0),
            ToolTip = "Убрать ссылку"
        };

        var labelFrame = Framed(labelBox);
        labelFrame.Margin = new Thickness(0, 0, 10, 0);
        row.Children.Add(labelFrame);

        var urlFrame = Framed(urlBox);
        Grid.SetColumn(urlFrame, 1);
        row.Children.Add(urlFrame);

        Grid.SetColumn(remove, 2);
        row.Children.Add(remove);

        var link = new LinkRow { Label = labelBox, Url = urlBox };

        remove.Click += (_, _) =>
        {
            _linkRows.Remove(link);
            _linksHost.Children.Remove(row);
        };

        _linkRows.Add(link);
        _linksHost.Children.Add(row);
    }

    private List<(string Label, string Url)> CollectLinks() =>
        _linkRows.Select(row => (row.Label.Text.Trim(), row.Url.Text.Trim())).ToList();

    private static string DescribePost(List<AdminPackageFile> files, string scenario, string? problem)
    {
        var kind = scenario switch
        {
            "SingleInstaller" => "установщик EXE",
            "SingleArchive" => "один архив",
            "MultiVolume" => $"многотомный архив из {files.Count} частей",
            "IndependentArchives" => "несколько независимых архивов",
            _ => "способ установки не определён"
        };
        var list = string.Join(", ", files.Take(6).Select(f => $"{f.Name} ({Format.FileSize(f.SizeBytes)})")) + (files.Count > 6 ? $" и ещё {files.Count - 6}" : "");
        return $"Найдено файлов: {files.Count} — {kind}. {list}" + (problem != null ? $"\n⚠ {problem}" : "");
    }
    // ---------------------------------------------------------------- Обложка

    private FrameworkElement BannerEditor()
    {
        var panel = new StackPanel { Margin = new Thickness(0, 0, 0, 6) };

        var cover = new Border
        {
            Background = Palette.CoverPlaceholder,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(10),
            ClipToBounds = true,
            Height = 120,
            Margin = new Thickness(0, 0, 0, 10),
            Child = _bannerPreview
        };
        panel.Children.Add(cover);

        var buttons = new StackPanel { Orientation = Orientation.Horizontal };

        var pick = new Button
        {
            Content = "Выбрать изображение",
            Style = (Style)FindResource("GlassButtonSmall"),
            Padding = new Thickness(14, 7, 14, 7),
            Margin = new Thickness(0, 0, 10, 0)
        };
        pick.Click += (_, _) => PickBanner();
        buttons.Children.Add(pick);

        var clear = new Button
        {
            Content = "Убрать выбранное",
            Style = (Style)FindResource("GlassButtonSmall"),
            Padding = new Thickness(14, 7, 14, 7)
        };
        clear.Click += (_, _) =>
        {
            _bannerBytes = null;
            _bannerFileName = null;
            _bannerPreview.Source = _current == null ? null : _bannerImage;
            _bannerState.Text = _current?.Banner == null
                ? "Обложки нет — карточка покажет заглушку с типом ресурса."
                : "Новое изображение не выбрано; сохранена прежняя обложка.";
            UpdatePreview();
        };
        buttons.Children.Add(clear);

        panel.Children.Add(buttons);
        panel.Children.Add(_bannerState);
        return panel;
    }

    private void PickBanner()
    {
        var dialog = new OpenFileDialog
        {
            Title = "Обложка карточки",
            Filter = "Изображения|*.png;*.jpg;*.jpeg;*.webp",
            CheckFileExists = true
        };

        if (dialog.ShowDialog(Window.GetWindow(this)) != true) return;

        try
        {
            var info = new FileInfo(dialog.FileName);
            if (info.Length == 0)
            {
                SetStatus("Файл обложки пустой.");
                return;
            }
            if (info.Length > 5 * 1024 * 1024)
            {
                SetStatus($"Обложка {info.Length / 1024 / 1024} МБ больше лимита 5 МБ.");
                return;
            }

            _bannerBytes = File.ReadAllBytes(dialog.FileName);
            _bannerFileName = Path.GetFileName(dialog.FileName);
            _bannerImage = DecodeImage(_bannerBytes);
            _bannerPreview.Source = _bannerImage;
            _bannerState.Text = $"Выбрано: {_bannerFileName} ({Format.FileSize(info.Length)}). Загрузится при сохранении.";
            UpdatePreview();
        }
        catch (Exception ex)
        {
            SetStatus("Не удалось прочитать изображение: " + ex.Message);
        }
    }

    private static BitmapImage? DecodeImage(byte[] bytes)
    {
        try
        {
            using var stream = new MemoryStream(bytes);
            var image = new BitmapImage();
            image.BeginInit();
            image.CacheOption = BitmapCacheOption.OnLoad;
            image.StreamSource = stream;
            image.DecodePixelWidth = 640;
            image.EndInit();
            image.Freeze();
            return image;
        }
        catch
        {
            return null;
        }
    }

    // ---------------------------------------------------------------- Заполнение

    private void LoadValues()
    {
        var card = _current;
        if (card == null)
        {
            AddPackageBlock(null);
            _version.Text = "1.0.0";
            _status.SelectedIndex = 0;
            _bannerState.Text = "Обложки нет — карточка покажет заглушку с типом ресурса.";
            return;
        }

        _title.Text = card.Title;
        _description.Text = card.Description;
        _longDescription.Text = card.LongDescription ?? "";
        _version.Text = string.IsNullOrWhiteSpace(card.Version) ? "1.0.0" : card.Version;
        _author.Text = card.Author ?? "";
        _tags.Text = string.Join(", ", card.Tags);
        _documentation.Text = card.DocumentationUrl ?? "";
        _featured.IsChecked = card.IsFeatured;

        // Старый тип (Preset, Overlay…) остаётся как есть, пока его не сменят
        var typeIndex = _typeValues.FindIndex(v => string.Equals(v, card.Type, StringComparison.OrdinalIgnoreCase));
        if (typeIndex < 0 && !string.IsNullOrWhiteSpace(card.Type))
        {
            _typeValues.Add(card.Type);
            _type.Items.Add($"{card.Type} (старый тип)");
            typeIndex = _typeValues.Count - 1;
        }
        _type.SelectedIndex = Math.Max(typeIndex, 0);
        SelectByText(_application, card.Application);

        _status.SelectedIndex = card.Status switch { "published" => 1, "scheduled" => 2, _ => 0 };
        if (card.Status == "scheduled" && card.ScheduledAt is { } at)
        {
            var local = DateTime.SpecifyKind(at, DateTimeKind.Utc).ToLocalTime();
            _scheduleDate.Text = local.ToString("dd.MM.yyyy");
            _scheduleTime.Text = local.ToString("HH:mm");
        }

        foreach (var link in card.Links) AddLinkRow(link.Label, link.Url);

        foreach (var package in card.AllPackages) AddPackageBlock(package);
        if (_packageBlocks.Count == 0) AddPackageBlock(null);

        if (card.Package == null && DescribeLegacySource(card.Source) is { } legacy)
        {
            // Карточка со старым источником: файл продолжает раздаваться, пока не указан пост
            _legacySource.Text = $"Сейчас файл карточки: {legacy}. Он остаётся, пока не указана ссылка на пост.";
            _legacySource.Visibility = Visibility.Visible;
        }

        if (!string.IsNullOrEmpty(card.ScheduleError))
            SetStatus("Запланированная публикация не прошла: " + card.ScheduleError);

        _bannerState.Text = card.Banner == null
            ? "Обложки нет — карточка покажет заглушку с типом ресурса."
            : $"Сохранена обложка {card.Banner.FileName ?? ""}. Выберите изображение, чтобы заменить её.";

        if (card.Banner != null) _ = LoadBannerPreviewAsync(card.Id);
    }

    private static string? DescribeLegacySource(AdminFileSource? source) => source?.Kind?.ToLowerInvariant() switch
    {
        "telegram" when !string.IsNullOrWhiteSpace(source.TelegramFileId) => $"документ Telegram {source.FileName}",
        "http" when !string.IsNullOrWhiteSpace(source.ExternalUrl) => $"внешняя ссылка {source.ExternalUrl}",
        "local" when !string.IsNullOrWhiteSpace(source.LocalPath) => $"файл на сервере {source.FileName}",
        _ => null
    };

    private async Task LoadBannerPreviewAsync(string id)
    {
        try
        {
            var bytes = await _admin.FetchBannerAsync(id);
            if (bytes == null || _bannerBytes != null) return;

            _bannerImage = DecodeImage(bytes);
            if (_bannerImage == null) return;

            _bannerPreview.Source = _bannerImage;
            UpdatePreview();
        }
        catch
        {
            // Обложка не загрузилась — предпросмотр покажет заглушку, это не ошибка формы
        }
    }

    private static void SelectByText(ComboBox combo, string? value)
    {
        for (int i = 0; i < combo.Items.Count; i++)
        {
            if (string.Equals(combo.Items[i]?.ToString(), value, StringComparison.OrdinalIgnoreCase))
            {
                combo.SelectedIndex = i;
                return;
            }
        }
    }

    // ---------------------------------------------------------------- Предпросмотр

    /// <summary>
    /// Подписывает поля, влияющие на карточку, на обновление предпросмотра.
    /// Делается один раз после заполнения, чтобы LoadValues не дёргал
    /// перерисовку на каждое присваивание.
    /// </summary>
    private void AttachPreviewUpdates()
    {
        foreach (var box in new[] { _title, _description, _version })
            box.TextChanged += (_, _) => UpdatePreview();

        foreach (var combo in new[] { _type, _application, _status })
            combo.SelectionChanged += (_, _) => UpdatePreview();
    }

    private void UpdatePreview()
    {
        var resource = new Resource
        {
            Id = _current?.Id ?? "preview",
            Slug = _current?.Slug ?? _title.Text,
            Title = string.IsNullOrWhiteSpace(_title.Text) ? "Название карточки" : _title.Text,
            Description = string.IsNullOrWhiteSpace(_description.Text)
                ? "Краткое описание появится здесь"
                : _description.Text,
            LongDescription = string.IsNullOrWhiteSpace(_longDescription.Text) ? null : _longDescription.Text,
            Type = Enum.TryParse<ResourceType>(SelectedType, out var type) ? type : ResourceType.Other,
            Application = _application.SelectedItem?.ToString() ?? "",
            Category = _current?.Category ?? "",
            Version = string.IsNullOrWhiteSpace(_version.Text) ? "1.0.0" : _version.Text.Trim(),
            Author = string.IsNullOrWhiteSpace(_author.Text) ? null : _author.Text.Trim(),
            // Версии с постом: плитка покажет «2024 · 2020», как в каталоге
            Packages = _packageBlocks.Where(b => b.HasPost)
                .Select(b => new ResourcePackage { Version = b.VersionText, Mode = b.Mode }).ToList()
        };

        var card = ResourceCardView.Create(resource, null, null, _bannerImage);
        card.Margin = new Thickness(0);
        card.Cursor = System.Windows.Input.Cursors.Arrow;
        PreviewHost.Content = card;

        var status = _status.SelectedIndex switch { 1 => "опубликована", 2 => "запланирована", _ => "черновик" };
        PreviewNote.Text = $"Статус после сохранения: {status}. В каталоге приложения видны только опубликованные карточки.";
    }

    // ---------------------------------------------------------------- Сохранение

    private async void SaveButton_Click(object sender, RoutedEventArgs e)
    {
        if (_busy) return;

        if (Validate() is { } invalid)
        {
            SetStatus(invalid.Message);
            invalid.Field.Focus();
            return;
        }

        var input = BuildInput();
        await RunAsync(async () =>
        {
            var existingId = _current?.Id ?? _savedId;
            var saved = existingId == null
                ? await _admin.CreateAsync(input)
                : await _admin.UpdateAsync(existingId, input);
            _savedId = saved.Id;

            if (_bannerBytes != null && _bannerFileName != null)
            {
                await using var banner = new MemoryStream(_bannerBytes);
                await _admin.UploadBannerAsync(saved.Id, _bannerFileName, banner);
            }

            var message = _current == null
                ? $"Карточка «{saved.Title}» создана ({StatusLabel(saved.Status)})"
                : $"Карточка «{saved.Title}» сохранена ({StatusLabel(saved.Status)})";
            _onClosed(message);
        }, closeOnSuccess: false);
    }

    private string SelectedType =>
        _type.SelectedIndex >= 0 && _type.SelectedIndex < _typeValues.Count ? _typeValues[_type.SelectedIndex] : "Other";

    private AdminResource BuildInput()
    {
        var packages = CollectPackages();
        var hadPackages = _current?.Package != null;

        return new AdminResource
        {
            Id = _current?.Id ?? "",
            Title = _title.Text.Trim(),
            Description = _description.Text.Trim(),
            LongDescription = EmptyToNull(_longDescription.Text),
            Type = SelectedType,
            Application = _application.SelectedItem?.ToString() ?? "",
            Category = _current?.Category ?? "",
            Version = string.IsNullOrWhiteSpace(_version.Text) ? "1.0.0" : _version.Text.Trim(),
            Author = EmptyToNull(_author.Text),
            Tags = SplitList(_tags.Text),
            // Полей slug, категории, версий, «Бесплатно» и заметки в форме нет: у старой карточки
            // отправляем прежние значения, чтобы сохранение их не стёрло
            Slug = _current?.Slug ?? "",
            SupportedVersions = _current?.SupportedVersions.ToList() ?? new List<string>(),
            IsFree = _current?.IsFree ?? true,
            Note = _current?.Note,
            InstallationType = "Installer",
            IsFeatured = _featured.IsChecked == true,
            Status = _status.SelectedIndex switch { 1 => "published", 2 => "scheduled", _ => "draft" },
            ScheduledAt = _status.SelectedIndex == 2 ? ParseSchedule()?.ToUniversalTime() : null,
            DocumentationUrl = EmptyToNull(_documentation.Text),
            // Пустые строки ссылок не отправляем; без этого поля сохранение стирало ссылки карточки
            Links = CollectLinks().Where(l => l.Label.Length > 0 || l.Url.Length > 0)
                .Select(l => new ResourceLink { Label = l.Label, Url = l.Url }).ToList(),
            FileName = _current?.FileName,
            FileSize = _current?.FileSize ?? 0,
            Checksum = _current?.Checksum,
            // Старый источник (если был) сервер оставляет как есть: null = «не менять»
            Source = null,
            // Ссылка указана — пакет из поста; стёрта у карточки с пакетом — пакет убирается
            // Все версии — списком; основная дублируется в Package для сервера без версий.
            // Версий не осталось у карточки с пакетом — пакет убирается
            Package = packages.Count > 0 ? packages[0] : hadPackages ? new AdminPackage { PostUrl = "" } : null,
            Packages = packages.Count > 0 || hadPackages ? packages : null,
            Banner = _current?.Banner,
            PublishedAt = _current?.PublishedAt ?? default,
            UpdatedAt = _current?.UpdatedAt ?? default
        };
    }

    /// <summary>Дата и время публикации из полей формы (местное время) или null, если не разобрались.</summary>
    private DateTime? ParseSchedule()
    {
        var text = $"{_scheduleDate.Text.Trim()} {_scheduleTime.Text.Trim()}";
        return DateTime.TryParseExact(text, new[] { "dd.MM.yyyy HH:mm", "d.M.yyyy H:mm", "dd.MM.yyyy H:mm", "d.M.yyyy HH:mm" },
            System.Globalization.CultureInfo.InvariantCulture, System.Globalization.DateTimeStyles.AssumeLocal, out var at)
            ? at
            : null;
    }

    private (string Message, FrameworkElement Field)? Validate()
    {
        if (string.IsNullOrWhiteSpace(_title.Text))
            return ("Название обязательно.", _title);
        if (string.IsNullOrWhiteSpace(_description.Text))
            return ("Краткое описание обязательно — его видно в карточке каталога.", _description);

        if (ValidatePackages() is { } packageProblem) return packageProblem;
        if (!HasAnyPost && _status.SelectedIndex != 0 && DescribeLegacySource(_current?.Source) == null)
            return ("Чтобы опубликовать карточку, вставьте ссылку на Telegram-пост с программой.", _packagesHost);

        if (_status.SelectedIndex == 2)
        {
            if (ParseSchedule() is not { } at)
                return ("Укажите дату (дд.мм.гггг) и время (чч:мм) публикации.", _scheduleDate);
            if (at <= DateTime.Now)
                return ("Время публикации уже прошло: выберите будущее время или статус «Опубликовано».", _scheduleTime);
        }

        var documentation = _documentation.Text.Trim();
        if (documentation.Length > 0 && UrlError(documentation) is { } docError)
            return ($"Ссылка на документацию: {docError}", _documentation);

        foreach (var (label, url) in CollectLinks())
        {
            if (label.Length == 0 && url.Length == 0) continue;
            if (label.Length == 0 || url.Length == 0)
                return ("У дополнительной ссылки нужны и название, и адрес.", _linksHost);
            if (UrlError(url) is { } linkError) return ($"Ссылка «{label}»: {linkError}", _linksHost);
        }

        return null;
    }

    private static string? UrlError(string url)
    {
        if (!Uri.TryCreate(url, UriKind.Absolute, out var uri))
            return "не разбирается как абсолютный URL.";
        if (uri.Scheme != Uri.UriSchemeHttp && uri.Scheme != Uri.UriSchemeHttps)
            return $"схема {uri.Scheme} не поддерживается — только http и https.";
        if (uri.UserInfo.Length > 0)
            return "адреса с логином и паролем (user@host) запрещены.";
        return null;
    }

    private static string? EmptyToNull(string? value) => string.IsNullOrWhiteSpace(value) ? null : value.Trim();

    private static List<string> SplitList(string value) =>
        value.Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries).ToList();

    private static string StatusLabel(string status) => status switch
    {
        "published" => "опубликована",
        "scheduled" => "запланирована",
        "hidden" => "скрыта",
        _ => "черновик"
    };

    // ---------------------------------------------------------------- Служебное

    private async Task RunAsync(Func<Task> action, bool closeOnSuccess = true)
    {
        if (_busy) return;

        _busy = true;
        SaveButton.IsEnabled = false;
        SetStatus("Выполняем запрос…");

        try
        {
            await action();
            if (closeOnSuccess) _onClosed(null);
        }
        catch (AdminApiException ex)
        {
            SetStatus(ex.Message);
        }
        catch (Exception ex)
        {
            SetStatus("Сервер недоступен: " + ex.Message);
        }
        finally
        {
            _busy = false;
            SaveButton.IsEnabled = true;
        }
    }

    private void SetStatus(string message) => FooterStatus.Text = message;

    private void BackButton_Click(object sender, RoutedEventArgs e) => Close();

    private void CancelButton_Click(object sender, RoutedEventArgs e) => Close();

    private void Close() => _onClosed(null);
}

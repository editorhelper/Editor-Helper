using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Shapes;
using EditorHelper.Models;

namespace EditorHelper.Ui;

/// <summary>
/// Карточка ресурса в каталоге. Один общий построитель: им пользуется сетка
/// разделов и предпросмотр карточки в админ-панели, чтобы владелец видел ровно
/// то оформление, которое получат пользователи.
///
/// Hover — как у остальных карточек приложения: мягкое осветление границы и
/// фона, подъём на 3px (Motion.AttachCardInteraction). Свечения намеренно нет:
/// DropShadow-ореол выходил за зазор между карточками и ложился поверх соседей.
/// </summary>
public static class ResourceCardView
{
    /// <param name="coverImage">
    /// Готовая обложка вместо загрузки по <see cref="Resource.Thumbnail"/>.
    /// Нужна предпросмотру в админке: там изображение ещё не опубликовано и
    /// отдаётся только по сессии владельца, а не по открытому URL.
    /// </param>
    /// <param name="onInstall">
    /// Кнопка «Установить» при наведении на карточку. Null — кнопки нет (предпросмотр в админке).
    /// </param>
    /// <param name="onInstallVersion">
    /// Карточка с несколькими версиями: кнопка при наведении раскрывает список версий,
    /// выбор версии сразу запускает её установку.
    /// </param>
    public static Border Create(
        Resource resource, string? downloadedPath,
        Action? onClick = null, ImageSource? coverImage = null, Action? onInstall = null,
        Action<ResourcePackage>? onInstallVersion = null)
    {
        var card = new Border
        {
            Background = Palette.CardSurface,
            BorderBrush = Palette.CardBorderRest,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(14),
            Cursor = Cursors.Hand,
            ClipToBounds = true
        };

        var stack = new StackPanel();
        var coverHost = new Grid();
        coverHost.Children.Add(CreateCover(resource, coverImage));
        stack.Children.Add(coverHost);

        var content = new StackPanel { Margin = new Thickness(18) };

        var badgeRow = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 0, 0, 12) };
        badgeRow.Children.Add(CreateBadge(resource.Type.ToString()));
        if (downloadedPath != null)
            badgeRow.Children.Add(CreateBadge(Strings.L("Downloaded"), Palette.Success));
        // Программа из поста Telegram: «Установлено» только по реальной проверке на этом компьютере.
        // Несколько версий в карточке: на значке написано, какая именно стоит
        var installedBadge = InstalledBadge(resource);
        var installed = installedBadge != null;
        if (installedBadge != null)
            badgeRow.Children.Add(CreateBadge(installedBadge, Palette.Success));
        content.Children.Add(badgeRow);

        content.Children.Add(new TextBlock
        {
            Text = resource.Title,
            FontSize = 15,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextPrimary,
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 0, 0, 8)
        });

        content.Children.Add(new TextBlock
        {
            Text = resource.Description,
            FontSize = 12.5,
            Foreground = Palette.TextSecondary,
            TextWrapping = TextWrapping.Wrap,
            Height = 54,
            TextTrimming = TextTrimming.CharacterEllipsis,
            Margin = new Thickness(0, 0, 0, 14)
        });

        var footer = new Grid();
        footer.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        footer.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        var appText = new TextBlock
        {
            Text = resource.Application,
            FontSize = 11.5,
            Foreground = Palette.TextMuted
        };
        Grid.SetColumn(appText, 0);

        var versionText = new TextBlock
        {
            Text = resource.InstallPackages.Count > 1 ? VersionsCaption(resource) : $"v{resource.Version}",
            FontSize = 11.5,
            Foreground = Palette.TextMuted
        };
        Grid.SetColumn(versionText, 1);

        footer.Children.Add(appText);
        footer.Children.Add(versionText);
        content.Children.Add(footer);

        stack.Children.Add(content);
        card.Child = stack;
        card.Margin = new Thickness(0, 0, 20, 20);

        // Граница при наведении — мягче CardBorderHover (60% белого): на тёмной
        // сетке яркий контур спорил со свечением соседних карточек и «кричал».
        Motion.AttachCardInteraction(card, Palette.GlassBorderBright, Palette.CardBorderRest);

        if (onInstallVersion != null && resource.InstallPackages.Count > 1 && RunningJob(resource) == null)
            AttachHoverInstall(card, coverHost, InstallLabel(resource, downloadedPath, installed) + "  ▾",
                button => ShowVersionMenu(button, resource, onInstallVersion));
        else if (onInstall != null)
            AttachHoverInstall(card, coverHost, InstallLabel(resource, downloadedPath, installed), _ => onInstall());

        if (onClick != null)
        {
            var pressOrigin = new Point();
            card.PreviewMouseLeftButtonDown += (_, e) => pressOrigin = e.GetPosition(card);
            card.MouseLeftButtonUp += (_, e) =>
            {
                // Клик, а не drag: открытие окна после «протаскивания» курсора
                // по карточке выглядело как ложное срабатывание
                var pos = e.GetPosition(card);
                if (Math.Abs(pos.X - pressOrigin.X) < 6 && Math.Abs(pos.Y - pressOrigin.Y) < 6)
                    onClick();
            };
        }

        return card;
    }

    // Идущая установка карточки или любой её версии
    private static EditorHelper.Services.Install.InstallJob? RunningJob(Resource resource)
    {
        var manager = EditorHelper.Services.Install.InstallManager.Current;
        if (manager == null) return null;
        if (manager.Find(resource.Id) is { IsRunning: true } job) return job;
        return resource.InstallPackages.Select(p => manager.Find(resource.ForPackage(p).Id)).FirstOrDefault(j => j is { IsRunning: true });
    }

    private static bool IsInstalled(Resource resource, ResourcePackage package) =>
        EditorHelper.Services.Install.ProgramDetection.Detect(resource, package).State == EditorHelper.Services.Install.InstallState.Installed;

    /// <summary>
    /// Значок установленной программы: «Установлено» для одной версии, «Установлена 2020»
    /// или «Установлены 2020, 2024» — когда версий в карточке несколько. Null — ничего не стоит.
    /// </summary>
    internal static string? InstalledBadge(Resource resource)
    {
        var packages = resource.InstallPackages;
        if (packages.Count == 0) return null;
        if (packages.Count == 1) return IsInstalled(resource, packages[0]) ? "Установлено" : null;
        var labels = EditorHelper.Services.CardVersions.PackageLabels(resource);
        var installed = packages.Select((p, i) => (p, i)).Where(x => IsInstalled(resource, x.p))
            .Select(x => labels[x.i].Split(" · ")[0]).Distinct(StringComparer.OrdinalIgnoreCase).ToList();
        return installed.Count switch
        {
            0 => null,
            1 => "Установлена " + installed[0],
            <= 3 => "Установлены " + string.Join(", ", installed),
            _ => $"Установлено версий: {installed.Count}"
        };
    }

    /// <summary>Подпись версий в углу карточки: «2024 · 2020», при большом числе — «5 версий».</summary>
    internal static string VersionsCaption(Resource resource)
    {
        var labels = EditorHelper.Services.CardVersions.PackageLabels(resource)
            .Select(l => l.Split(" · ")[0]).Distinct(StringComparer.OrdinalIgnoreCase).ToList();
        if (labels.Count == 1) return labels[0];
        if (labels.Count <= 3) return string.Join(" · ", labels);
        var n = labels.Count;
        var word = n % 10 == 1 && n % 100 != 11 ? "версия" : n % 10 is >= 2 and <= 4 && (n % 100 < 12 || n % 100 > 14) ? "версии" : "версий";
        return $"{n} {word}";
    }

    /// <summary>Что сделает кнопка при наведении: программу из поста ставят сразу, обычный ресурс сначала скачивают.</summary>
    internal static string InstallLabel(Resource resource, string? downloadedPath, bool installed) =>
        RunningJob(resource) is { } running
            ? (running.Kind == EditorHelper.Services.Install.InstallJobKind.Package ? "Идёт установка" : "Идёт скачивание")
        : resource.InstallPackages.Count > 1 ? "Выбрать версию"
        : resource.Package is { Files.Count: > 0 } ? (installed ? "Переустановить"
            : EditorHelper.Services.Install.InstallManager.Current?.HasDownloaded(resource) == true ? "Запустить установщик" : "Установить")
        : downloadedPath != null || resource.InstallationType == InstallationType.Manual ? "Установить"
        : "Скачать";

    /// <summary>
    /// Кнопка в правом нижнем углу обложки: появляется, пока курсор над карточкой.
    /// Нажатие не открывает карточку обычным кликом (кнопка сама обрабатывает мышь).
    /// </summary>
    private static void AttachHoverInstall(Border card, Grid coverHost, string label, Action<Button> onInstall)
    {
        var button = new Button
        {
            Content = label,
            HorizontalAlignment = HorizontalAlignment.Right,
            VerticalAlignment = VerticalAlignment.Bottom,
            Margin = new Thickness(0, 0, 12, 12),
            Padding = new Thickness(16, 8, 16, 8),
            Opacity = 0,
            IsHitTestVisible = false,
            Cursor = Cursors.Hand
        };
        if (Application.Current?.TryFindResource("PrimaryButton") is Style style) button.Style = style;
        System.Windows.Automation.AutomationProperties.SetName(button, label);
        button.Click += (_, e) => { e.Handled = true; onInstall(button); };
        coverHost.Children.Add(button);

        void Show(bool visible)
        {
            button.IsHitTestVisible = visible;
            if (!Motion.Enabled)
            {
                button.BeginAnimation(UIElement.OpacityProperty, null);
                button.Opacity = visible ? 1 : 0;
                return;
            }
            button.BeginAnimation(UIElement.OpacityProperty,
                new System.Windows.Media.Animation.DoubleAnimation(visible ? 1 : 0, TimeSpan.FromMilliseconds(visible ? 160 : 120))
                { EasingFunction = Motion.EaseOut });
        }

        card.MouseEnter += (_, _) => Show(true);
        card.MouseLeave += (_, _) => Show(false);
        // С клавиатуры кнопка тоже доступна: фокус внутри карточки показывает её
        card.IsKeyboardFocusWithinChanged += (_, e) => Show((bool)e.NewValue || card.IsMouseOver);
    }

    /// <summary>
    /// Список версий под кнопкой: подпись версии, размер, отметка уже установленной.
    /// Меню в стиле приложения (AppContextMenu), как у полей ввода.
    /// </summary>
    internal static ContextMenu ShowVersionMenu(Button anchor, Resource resource, Action<ResourcePackage> onInstallVersion)
    {
        var menu = new ContextMenu
        {
            PlacementTarget = anchor,
            Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom,
            VerticalOffset = 6
        };
        if (Application.Current?.TryFindResource("AppContextMenu") is Style menuStyle) menu.Style = menuStyle;
        var itemStyle = Application.Current?.TryFindResource("AppMenuItem") as Style;

        var packages = resource.InstallPackages;
        var labels = EditorHelper.Services.CardVersions.PackageLabels(resource);
        for (var i = 0; i < packages.Count; i++)
        {
            var package = packages[i];
            var installed = IsInstalled(resource, package);
            var item = new MenuItem
            {
                Header = installed ? $"{labels[i]} · установлена" : labels[i],
                InputGestureText = Format.FileSize(package.Files.Sum(f => f.SizeBytes)),
                Icon = new TextBlock
                {
                    Text = installed ? "\uE73E" : "\uE896",
                    FontFamily = new FontFamily("Segoe MDL2 Assets"),
                    FontSize = 12,
                    Foreground = installed ? Palette.Success : Palette.TextSecondary,
                    VerticalAlignment = VerticalAlignment.Center
                }
            };
            if (itemStyle != null) item.Style = itemStyle;
            System.Windows.Automation.AutomationProperties.SetName(item, "Установить версию " + labels[i]);
            item.Click += (_, e) =>
            {
                e.Handled = true;
                menu.IsOpen = false;
                onInstallVersion(package);
            };
            menu.Items.Add(item);
        }

        menu.IsOpen = true;
        return menu;
    }

    /// <summary>Обложка: изображение, если оно есть, иначе типографическая плашка с орбитой.</summary>
    private static Border CreateCover(Resource resource, ImageSource? provided)
    {
        var cover = new Border
        {
            Background = Palette.CoverPlaceholder,
            Height = 150,
            CornerRadius = new CornerRadius(13, 13, 0, 0),
            ClipToBounds = true
        };

        var image = provided ?? ThumbnailLoader.TryLoadFast(resource.Thumbnail);
        if (image != null)
        {
            cover.Child = new Image
            {
                Source = image,
                Stretch = Stretch.UniformToFill
            };
            return cover;
        }

        var placeholder = new Grid();

        // Лёгкий градиент глубины на обложке-заглушке
        placeholder.Background = new LinearGradientBrush(
            (Color)ColorConverter.ConvertFromString("#161616"),
            (Color)ColorConverter.ConvertFromString("#0A0A0A"), 90);

        placeholder.Children.Add(new Ellipse
        {
            Width = 96,
            Height = 96,
            Stroke = Palette.CardBorderHover,
            StrokeThickness = 1,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            Opacity = 0.5
        });
        placeholder.Children.Add(new Ellipse
        {
            Width = 62,
            Height = 62,
            Stroke = Palette.GlassBorder,
            StrokeThickness = 1,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center
        });
        placeholder.Children.Add(new TextBlock
        {
            Text = resource.Type.ToString().ToUpperInvariant(),
            FontSize = 12,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextSecondary,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center
        });

        cover.Child = placeholder;

        // Обложка с сервера подгружается в фоне и заменяет заглушку, когда будет готова
        if (ThumbnailLoader.IsRemote(resource.Thumbnail))
            _ = ShowRemoteCoverAsync(cover, placeholder, resource.Thumbnail);

        return cover;
    }

    private static async Task ShowRemoteCoverAsync(Border cover, UIElement placeholder, string? thumbnail)
    {
        try
        {
            var image = await ThumbnailLoader.LoadRemoteAsync(thumbnail);
            // Карточку могли убрать или перестроить, пока качалось
            if (image == null || !ReferenceEquals(cover.Child, placeholder)) return;
            cover.Child = new Image { Source = image, Stretch = Stretch.UniformToFill };
        }
        catch
        {
            // Нет обложки: остаётся заглушка с типом ресурса
        }
    }

    private static Border CreateBadge(string text, Brush? foreground = null)
    {
        var badge = new Border
        {
            Background = Palette.Glass,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(999),
            Padding = new Thickness(10, 3, 10, 3),
            Margin = new Thickness(0, 0, 8, 0)
        };

        badge.Child = new TextBlock
        {
            Text = text,
            FontSize = 10.5,
            FontWeight = FontWeights.Medium,
            Foreground = foreground ?? Palette.TextSecondary
        };

        return badge;
    }
}

using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Threading;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Ui;
using static EditorHelper.Ui.Strings;

namespace EditorHelper;

/// <summary>
/// Вкладка «Всё» и поиск по названию, общий для всех вкладок со списками ресурсов
/// («Всё», «Скрипты», «Плагины», «Программы», «Моя библиотека», «Загрузки»).
/// Поиск идёт по уже загруженному списку вкладки в памяти; карточки выводятся
/// порциями, чтобы большой каталог не тормозил.
/// </summary>
public partial class MainWindow
{
    internal const int AllPageChunk = 30;

    /// <summary>Раздел списка: необязательный заголовок, ресурсы и путь к скачанному файлу.</summary>
    private sealed record ResourceSection(string? Header, List<Resource> Items, Func<string, string?>? PathFor = null);

    private async void LoadAllPage()
    {
        var page = _activePage;
        AddPageHeader(L("All"), L("Every resource in the catalog"));

        var resources = await LoadCatalogSafeAsync();
        if (resources == null || _activePage != page) return;

        if (resources.Count == 0)
        {
            ContentArea.Children.Add(CreateEmptyState(L("The catalog is empty"), L("This section fills up as resources are added to the catalog")));
            return;
        }

        AddSearchableResources(page, new[] { new ResourceSection(null, resources) });
    }

    /// <summary>
    /// Поле поиска, счётчик и списки под ним. Пустой запрос — всё; запрос — только
    /// совпадения по названию в каждом разделе (раздел без совпадений скрывается).
    /// </summary>
    /// <param name="keepOrder">Не пересортировывать (загрузки и библиотека — в своём порядке).</param>
    private void AddSearchableResources(string page, IReadOnlyList<ResourceSection> sections, bool keepOrder = false)
    {
        var (searchHost, search) = CreatePageSearch();
        ContentArea.Children.Add(searchHost);

        var counter = new TextBlock { FontSize = 12, Foreground = Palette.TextMuted, Margin = new Thickness(2, 0, 0, 16) };
        ContentArea.Children.Add(counter);

        var results = new StackPanel();
        ContentArea.Children.Add(results);

        var total = sections.SelectMany(s => s.Items).Select(r => r.Id).Distinct().Count();
        var catalogOrder = sections.Count == 1 && !keepOrder;

        void Apply(bool animate)
        {
            results.Children.Clear();
            var query = search.Text.Trim();
            var found = new HashSet<string>();

            foreach (var section in sections)
            {
                // Один раздел — порядок каталога (версии одной программы рядом); у разделов
                // библиотеки свой порядок (сохранённые, скачанные), его не меняем
                var matches = catalogOrder
                    ? CatalogSearch.Filter(section.Items, query)
                    : query.Length == 0 ? section.Items : section.Items.Where(r => CatalogSearch.Matches(r, query)).ToList();
                if (matches.Count == 0) continue;
                foreach (var match in matches) found.Add(match.Id);

                if (section.Header != null) results.Children.Add(CreateSectionHeader(section.Header));
                var list = new StackPanel();
                results.Children.Add(list);
                ShowChunked(list, matches, section.PathFor, animate);
            }

            counter.Text = query.Length == 0
                ? L("Resources: {0}", total)
                : L("Found: {0} of {1}", found.Count, total);

            if (found.Count == 0)
                results.Children.Add(CreateEmptyState(L("No resources found"), L("Nothing matches “{0}”", query)));
        }

        // Поиск по мере ввода, с короткой паузой: сетка не перестраивается на каждую букву
        var debounce = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(140) };
        debounce.Tick += (_, _) =>
        {
            debounce.Stop();
            if (_activePage == page) Apply(animate: false);
        };
        search.TextChanged += (_, _) =>
        {
            debounce.Stop();
            debounce.Start();
        };
        search.KeyDown += (_, e) =>
        {
            if (e.Key == Key.Escape && search.Text.Length > 0) { search.Clear(); e.Handled = true; }
            if (e.Key == Key.Enter) { debounce.Stop(); Apply(animate: false); e.Handled = true; }
        };
        search.Unloaded += (_, _) => debounce.Stop();

        Apply(animate: true);
    }

    /// <summary>Карточки порциями: остальные — по кнопке «Показать ещё» в конце списка.</summary>
    private void ShowChunked(StackPanel list, List<Resource> items, Func<string, string?>? pathFor, bool animate)
    {
        var shown = 0;

        void ShowMore(bool withAnimation)
        {
            var next = items.Skip(shown).Take(AllPageChunk).ToList();
            if (next.Count == 0) return;
            if (list.Children.Count > 0 && list.Children[^1] is Button more) list.Children.Remove(more);
            list.Children.Add(CreateResourceGrid(next, pathFor, animate: withAnimation));
            shown += next.Count;
            if (shown < items.Count) list.Children.Add(CreateShowMoreButton(() => ShowMore(withAnimation: false)));
        }

        ShowMore(animate);
    }

    /// <summary>
    /// Поле поиска страницы: во всю ширину, но не шире 520 (колонка с MaxWidth держит
    /// его у левого края), лупа слева, подсказка ровно там, где встанет курсор.
    /// </summary>
    private (FrameworkElement Host, TextBox Box) CreatePageSearch()
    {
        var search = new TextBox
        {
            FontSize = 13.5,
            Style = (Style)FindResource("GlassTextBox"),
            Padding = new Thickness(34, 0, 12, 0),
            VerticalContentAlignment = VerticalAlignment.Center
        };
        System.Windows.Automation.AutomationProperties.SetName(search, L("Search by name"));
        var placeholder = new TextBlock
        {
            Text = L("Search by name"),
            FontSize = 13.5,
            Foreground = Palette.TextMuted,
            IsHitTestVisible = false,
            VerticalAlignment = VerticalAlignment.Center,
            // Отступ поля + внутренний отступ текста TextBox: подсказка стоит там же, где курсор
            Margin = new Thickness(36, 0, 12, 0)
        };
        var icon = new TextBlock
        {
            Text = "",
            FontFamily = new System.Windows.Media.FontFamily("Segoe MDL2 Assets"),
            FontSize = 13,
            Foreground = Palette.TextMuted,
            IsHitTestVisible = false,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(13, 0, 0, 0)
        };
        search.TextChanged += (_, _) =>
            placeholder.Visibility = search.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;

        var field = new Grid();
        field.Children.Add(search);
        field.Children.Add(icon);
        field.Children.Add(placeholder);

        var frame = new Border
        {
            Height = 40,
            Background = Palette.Glass,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(10),
            Child = field
        };
        // Фокус в поле — рамка светлее, как у остальных полей
        search.GotKeyboardFocus += (_, _) => frame.BorderBrush = Palette.CardBorderHover;
        search.LostKeyboardFocus += (_, _) => frame.BorderBrush = Palette.GlassBorder;

        var host = new Grid { Margin = new Thickness(0, 0, 0, 10) };
        host.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star), MaxWidth = 520 });
        host.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(0, GridUnitType.Star) });
        host.Children.Add(frame);
        return (host, search);
    }

    private Button CreateShowMoreButton(Action onClick)
    {
        var button = new Button
        {
            Content = L("Show more"),
            Style = (Style)FindResource("GlassButton"),
            Height = 40,
            MinWidth = 160,
            Padding = new Thickness(20, 0, 20, 0),
            HorizontalAlignment = HorizontalAlignment.Center,
            Margin = new Thickness(0, 4, 0, 28)
        };
        button.Click += (_, _) => onClick();
        return button;
    }
}

using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Animation;
using static EditorHelper.Ui.Strings;

namespace EditorHelper.Ui;

/// <summary>
/// Контекстное меню полей ввода в стиле приложения (стили AppContextMenu/AppMenuItem) вместо
/// системного серого меню WPF. Пункты — стандартные команды ApplicationCommands с целью-полем,
/// поэтому буфер обмена, выделение, позиция курсора, доступность пунктов (нечего копировать,
/// поле только для чтения) и Ctrl+X/C/V/A работают ровно как у обычного поля.
/// Поле со своим меню не трогается.
/// </summary>
public static class TextContextMenu
{
    private static bool _registered;

    /// <summary>Подключает меню ко всем полям ввода приложения. Вызывается один раз при старте.</summary>
    public static void Register()
    {
        if (_registered) return;
        _registered = true;
        EventManager.RegisterClassHandler(typeof(TextBoxBase), FrameworkElement.LoadedEvent, new RoutedEventHandler(OnLoaded));
        EventManager.RegisterClassHandler(typeof(PasswordBox), FrameworkElement.LoadedEvent, new RoutedEventHandler(OnLoaded));
    }

    private static void OnLoaded(object sender, RoutedEventArgs e)
    {
        if (sender is Control field && field.ContextMenu == null) Attach(field);
    }

    /// <summary>Ставит меню на поле (отдельно — для тестов и полей, созданных до Register).</summary>
    public static ContextMenu Attach(Control field)
    {
        var menu = Build(field);
        field.ContextMenu = menu;
        return menu;
    }

    internal static ContextMenu Build(Control field)
    {
        var menu = new ContextMenu { PlacementTarget = field };
        if (Application.Current?.TryFindResource("AppContextMenu") is Style menuStyle) menu.Style = menuStyle;

        var isPassword = field is PasswordBox;
        // В поле пароля WPF запрещает копирование и вырезание: пунктов просто нет
        if (!isPassword)
        {
            menu.Items.Add(Item(field, ApplicationCommands.Cut, L("Cut"), ""));
            menu.Items.Add(Item(field, ApplicationCommands.Copy, L("Copy"), ""));
        }
        menu.Items.Add(Item(field, ApplicationCommands.Paste, L("Paste"), ""));
        var separator = new Separator();
        if (Application.Current?.TryFindResource("AppMenuSeparator") is Style separatorStyle) separator.Style = separatorStyle;
        menu.Items.Add(separator);
        menu.Items.Add(Item(field, ApplicationCommands.SelectAll, L("Select all"), ""));

        menu.Opened += (_, _) =>
        {
            // Пункты пересчитывают доступность (есть ли выделение, есть ли текст в буфере)
            CommandManager.InvalidateRequerySuggested();
            if (!Motion.Enabled) return;
            var lift = new TranslateTransform(0, 4);
            menu.RenderTransform = lift;
            menu.BeginAnimation(UIElement.OpacityProperty, new DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(120)) { EasingFunction = Motion.EaseOut });
            lift.BeginAnimation(TranslateTransform.YProperty, new DoubleAnimation(0, TimeSpan.FromMilliseconds(140)) { EasingFunction = Motion.EaseOut });
        };
        return menu;
    }

    private static MenuItem Item(Control field, RoutedUICommand command, string header, string glyph)
    {
        var item = new MenuItem
        {
            Header = header,
            Command = command,
            CommandTarget = field,
            Icon = new TextBlock
            {
                Text = glyph,
                FontFamily = new FontFamily("Segoe MDL2 Assets"),
                FontSize = 12,
                Foreground = Palette.TextSecondary,
                VerticalAlignment = VerticalAlignment.Center
            }
        };
        if (Application.Current?.TryFindResource("AppMenuItem") is Style style) item.Style = style;
        // Подпись сочетания задаём сами: у команды она зависит от языка Windows
        item.InputGestureText = command == ApplicationCommands.Cut ? "Ctrl+X"
            : command == ApplicationCommands.Copy ? "Ctrl+C"
            : command == ApplicationCommands.Paste ? "Ctrl+V"
            : "Ctrl+A";
        return item;
    }
}

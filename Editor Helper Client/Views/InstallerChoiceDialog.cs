using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;

namespace EditorHelper.Views;

/// <summary>
/// Выбор установщика, когда в архиве несколько равноценных: Editor Helper не угадывает,
/// какой запускать. Показываются пути внутри архива; запустить можно только один из них.
/// </summary>
internal sealed class InstallerChoiceDialog : Window
{
    private readonly ListBox _list;
    private readonly IReadOnlyList<string> _candidates;

    public string? Selected { get; private set; }

    public InstallerChoiceDialog(IReadOnlyList<string> candidates, string root)
    {
        _candidates = candidates;
        Title = "Выбор установщика";
        Width = 520;
        SizeToContent = SizeToContent.Height;
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        ResizeMode = ResizeMode.NoResize;
        WindowStyle = WindowStyle.None;
        AllowsTransparency = true;
        Background = Brushes.Transparent;
        ShowInTaskbar = false;

        var panel = new StackPanel { Margin = new Thickness(24) };
        panel.Children.Add(new TextBlock
        {
            Text = "В архиве несколько установщиков",
            FontSize = 17,
            FontWeight = FontWeights.SemiBold,
            Foreground = (Brush)FindResource("TextPrimary"),
            Margin = new Thickness(0, 0, 0, 6)
        });
        panel.Children.Add(new TextBlock
        {
            Text = "Выберите, какой запустить. Чтобы не спрашивать каждый раз, укажите путь установщика в настройках карточки.",
            TextWrapping = TextWrapping.Wrap,
            FontSize = 12.5,
            Foreground = (Brush)FindResource("TextMuted"),
            Margin = new Thickness(0, 0, 0, 14)
        });

        _list = new ListBox { MaxHeight = 260, Margin = new Thickness(0, 0, 0, 18) };
        foreach (var c in candidates)
            _list.Items.Add(Path.GetRelativePath(root, c));
        _list.SelectedIndex = 0;
        _list.MouseDoubleClick += (_, _) => Accept();
        panel.Children.Add(_list);

        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
        var cancel = new Button { Content = "Отмена", Style = (Style)FindResource("GlassButtonSmall"), Padding = new Thickness(18, 8, 18, 8), Margin = new Thickness(0, 0, 10, 0), IsCancel = true };
        cancel.Click += (_, _) => { DialogResult = false; Close(); };
        var ok = new Button { Content = "Запустить выбранный", Style = (Style)FindResource("PrimaryButton"), Padding = new Thickness(18, 8, 18, 8), IsDefault = true };
        ok.Click += (_, _) => Accept();
        buttons.Children.Add(cancel);
        buttons.Children.Add(ok);
        panel.Children.Add(buttons);

        Content = new Border
        {
            Background = (Brush)FindResource("BgElevated"),
            BorderBrush = (Brush)FindResource("GlassBorderBright"),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(14),
            Child = panel
        };
    }

    private void Accept()
    {
        if (_list.SelectedIndex < 0) return;
        Selected = _candidates[_list.SelectedIndex];
        DialogResult = true;
        Close();
    }
}

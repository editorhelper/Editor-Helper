using System.Windows;

namespace EditorHelper.Views;

/// <summary>
/// Подтверждение опасного действия в стиле приложения: тёмная карточка вместо
/// системного MessageBox. Возвращает true только при явном «Подтвердить» —
/// Esc, клик вне окна и крестик окна считаются отказом.
/// </summary>
public partial class ConfirmDialog : Window
{
    /// <summary>Нажата необязательная средняя кнопка (alternativeLabel), например «Свернуть».</summary>
    public bool AlternativeChosen { get; private set; }

    public ConfirmDialog(string title, string message, string? hint = null, string confirmLabel = "Подтвердить",
        string? alternativeLabel = null, string cancelLabel = "Отмена")
    {
        InitializeComponent();

        CancelButton.Content = cancelLabel;
        if (!string.IsNullOrWhiteSpace(alternativeLabel))
        {
            AlternativeButton.Content = alternativeLabel;
            AlternativeButton.Visibility = Visibility.Visible;
        }

        TitleText.Text = title;
        MessageText.Text = message;
        ConfirmButton.Content = confirmLabel;

        if (!string.IsNullOrWhiteSpace(hint))
        {
            HintText.Text = hint;
            HintText.Visibility = Visibility.Visible;
        }

        Loaded += (_, _) => CancelButton.Focus();
    }

    private void AlternativeButton_Click(object sender, RoutedEventArgs e)
    {
        AlternativeChosen = true;
        DialogResult = false;
        Close();
    }

    private void ConfirmButton_Click(object sender, RoutedEventArgs e)
    {
        DialogResult = true;
        Close();
    }
}

using System.Windows;
using EditorHelper.Services;
using EditorHelper.Ui;

namespace EditorHelper;

/// <summary>
/// Точка входа приложения. Здесь применяются настройки, влияющие
/// на всё приложение сразу: язык интерфейса и источник каталога.
/// </summary>
public partial class App : Application
{
    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);

        // Все анимации рисуются с частотой монитора пользователя (144 Гц, 240 Гц...),
        // а не с фиксированными 60 кадрами WPF. Задаётся до создания первой анимации
        System.Windows.Media.Animation.Timeline.DesiredFrameRateProperty.OverrideMetadata(
            typeof(System.Windows.Media.Animation.Timeline),
            new FrameworkPropertyMetadata { DefaultValue = (int?)DisplayRefresh.Hz });

        // Поля ввода получают контекстное меню в стиле приложения вместо системного
        TextContextMenu.Register();

        // Ошибка в обработчике кнопки или фоновой задаче не должна закрывать приложение целиком
        DispatcherUnhandledException += (_, args) =>
        {
            CrashLog.Write("UI", args.Exception);
            args.Handled = true;
        };
        TaskScheduler.UnobservedTaskException += (_, args) =>
        {
            CrashLog.Write("Task", args.Exception);
            args.SetObserved();
        };
        AppDomain.CurrentDomain.UnhandledException += (_, args) =>
        {
            if (args.ExceptionObject is Exception ex) CrashLog.Write("Fatal", ex);
        };

        // Состояние из переносимой сборки (рядом с exe) переносится в данные
        // пользователя до первого чтения настроек — иначе оно «пропадёт».
        AppPaths.MigrateLegacyState();

        var settings = AppSettings.Load();

        // Культура задаётся из настроек, а не берётся из системы:
        // интерфейс на английском не должен показывать русские названия месяцев
        Format.Culture = settings.Language switch
        {
            "ru" => new System.Globalization.CultureInfo("ru-RU"),
            _ => new System.Globalization.CultureInfo("en-US")
        };

        Strings.ApplyLanguage(settings.Language);

        CatalogService.Instance.ApplySettings(settings);
    }
}
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Media.Effects;
using System.Windows.Media.Imaging;
using System.Windows.Shapes;
using System.Windows.Threading;
using EditorHelper.Models;
using EditorHelper.Services;
using EditorHelper.Ui;
using static EditorHelper.Ui.Strings;
using EditorHelper.Views;

namespace EditorHelper;

/// <summary>
/// Главное окно приложения: оболочка Premium Cosmic — живой космический фон,
/// стеклянные панели, верхняя панель, боковая навигация и область содержимого.
/// </summary>
public partial class MainWindow : Window
{

    private readonly CatalogService _catalogService;
    // Пересоздаётся при выходе из аккаунта: избранное старого пользователя
    // не должно оставаться в памяти после logout
    private FavoritesService _favoritesService;
    private readonly LoadedResourcesService _loadedService;
    private SessionService? _sessionService;
    private AdminService? _adminService;
    private AppSettings _settings;
    private string _activePage = "Home";
    private int _contentVersion;   // растёт при каждой смене содержимого: поздний ответ поиска не должен перерисовать чужую страницу
    private bool _introDone;

    public MainWindow()
    {
        InitializeComponent();
        InitInstalls();

        _settings = AppSettings.Load();
        _catalogService = CatalogService.Instance;
        _loadedService = new LoadedResourcesService();
        _favoritesService = CreateFavoritesService(_settings);
        _ = LoadRemoteFavoritesAsync();
        if (_settings.CatalogSource.Equals("remote", StringComparison.OrdinalIgnoreCase))
        {
            _sessionService = new SessionService(_settings.ApiBaseUrl);
            _ = RestoreAccountAsync();
        }

        ApplyEffectsSetting(_settings.EffectsEnabled && !SystemPrefersReducedMotion());
        UpdateSourceBadge();
        LocalizeStaticText();

        // Безрамочное окно при разворачивании должно уважать рабочую область
        // (панель задач) и не выходить за края экрана
        SourceInitialized += (_, _) =>
        {
            var handle = new System.Windows.Interop.WindowInteropHelper(this).Handle;
            System.Windows.Interop.HwndSource.FromHwnd(handle)?
                .AddHook(MaximizeHook);

            ApplyRoundedCorners(handle);
        };

        // Первая загрузка каталога — в Loaded, а не в конструкторе:
        // в конструкторе ещё не установлен SynchronizationContext,
        // и продолжение после await ушло бы в фоновый поток.
        Loaded += (_, _) =>
        {
            SetActiveNavButton(FindNavButton(_activePage));
            LoadPage("Home");
            PlayIntro();
            StartUpdateWatch();
            if (CatalogService.ConfigurationWarning is { } warning)
                ShowToast(warning, Palette.Secondary);
        };
    }

    private FavoritesService CreateFavoritesService(AppSettings settings)
    {
        if (!settings.CatalogSource.Equals("remote", StringComparison.OrdinalIgnoreCase)) return new FavoritesService();
        _sessionService ??= new SessionService(settings.ApiBaseUrl);
        return new FavoritesService(settings.ApiBaseUrl, _sessionService);
    }

    private async Task LoadRemoteFavoritesAsync()
    {
        try { if (_favoritesService.IsServerBacked) await _favoritesService.LoadAsync(); }
        catch { }
    }

    private async Task RestoreAccountAsync()
    {
        if (_sessionService == null) return;
        try
        {
            var user = await _sessionService.RestoreAsync();
            Dispatcher.Invoke(() => UpdateAccountButton(user));
        }
        catch
        {
            Dispatcher.Invoke(() => UpdateAccountButton(null));
        }
    }

    private void UpdateAccountButton(SessionUser? user)
    {
        if (AccountButton == null) return;
        AccountButton.Content = user == null ? "Sign in" : $"{user.DisplayName} · {RolesBadge(user)}";
        AccountButton.ToolTip = user == null
            ? "Sign in with Telegram"
            : $"Account: {user.DisplayRoles}. Click to sign out.";

        ApplyAdminAccess(user);
    }

    /// <summary>
    /// Раздел Admin виден только роли Owner и только при работе через сервер —
    /// в локальном каталоге админ-API нет. Это удобство навигации: каждое
    /// действие всё равно проверяет роль на сервере, поэтому скрытый пункт
    /// не является защитой и не может ей считаться.
    /// </summary>
    private void ApplyAdminAccess(SessionUser? user)
    {
        if (AdminNavButton == null) return;

        var isOwner = string.Equals(user?.Role, "Owner", StringComparison.OrdinalIgnoreCase);
        var serverBacked = _catalogService.IsRemote;

        _adminService = isOwner && serverBacked && _sessionService != null
            ? new AdminService(_sessionService.BaseUrl, _sessionService)
            : null;

        AdminNavButton.Visibility = _adminService != null ? Visibility.Visible : Visibility.Collapsed;

        // После выхода или потери прав нельзя остаться на странице Admin
        if (_adminService == null && _activePage == "Admin")
            NavigateTo("Home");
    }

    /// <summary>
    /// Подпись ролей для кнопки аккаунта и профиля. Кастомные роли из
    /// Telegram-бота показываются ВМЕСТО системной для любой системной роли,
    /// включая Owner. Это только отображение: права (админ-панель, бета)
    /// по-прежнему определяются системной ролью и проверяются сервером.
    /// </summary>
    private static string RolesBadge(SessionUser user) =>
        user.CustomRoles.Count == 0
            ? RoleBadge(user.Role, user.IsBetaTester)
            : string.Join(" · ", user.CustomRoles);

    // VIP упразднён; бета-тестер показывается как BETA, а не просто User
    internal static string RoleBadge(string role, bool isBetaTester = false) => role switch
    {
        "Owner" => "⭐ OWNER",
        _ when isBetaTester => "🧪 BETA",
        _ => "User"
    };

    // ---------------------------------------------------------------- Оверлей авторизации

    private static readonly TimeSpan AuthPollInterval = TimeSpan.FromSeconds(2);

    private SessionChallenge? _authChallenge;
    private bool _authCompleting;
    private bool _authClosing;
    private DispatcherTimer? _authPoll;

    /// <summary>
    /// Показывает оверлей входа. Космический фон остаётся виден и живёт
    /// под полупрозрачным затемнением, карточка всплывает с масштабом и
    /// свечением. Повторный вызов при открытом оверлее игнорируется.
    /// </summary>
    private void OpenAuthOverlay()
    {
        if (AuthOverlay.Visibility == Visibility.Visible) return;

        _authChallenge = null;
        _authCompleting = false;
        _authClosing = false;
        ShowButtonIdle();
        ResetAuthStatus("Ожидание авторизации", "Нажмите «Продолжить через Telegram», чтобы начать вход.");

        AuthDimBrush.BeginAnimation(SolidColorBrush.ColorProperty, null);
        AuthDimBrush.Color = Color.FromArgb(0, 0, 0, 0);
        AuthCardFrame.BeginAnimation(UIElement.OpacityProperty, null);
        AuthCardScale.BeginAnimation(ScaleTransform.ScaleXProperty, null);
        AuthCardScale.BeginAnimation(ScaleTransform.ScaleYProperty, null);
        AuthCardLift.BeginAnimation(TranslateTransform.YProperty, null);
        AuthButtonLift.BeginAnimation(TranslateTransform.YProperty, null);
        AuthButtonLift.Y = 0;
        AuthCardFrame.Opacity = 1;
        AuthCard.Opacity = 1;
        AuthCardScale.ScaleX = 1;
        AuthCardScale.ScaleY = 1;
        AuthCardLift.Y = 0;

        AuthOverlay.Visibility = Visibility.Visible;
        AuthOverlay.IsHitTestVisible = true;
        AuthTelegramButton.IsEnabled = true;

        if (Motion.Enabled)
        {
            AuthDimBrush.BeginAnimation(SolidColorBrush.ColorProperty,
                new ColorAnimation(Color.FromArgb(0xB4, 0, 0, 0), TimeSpan.FromMilliseconds(Motion.Slow)) { EasingFunction = Motion.EaseOut });
            AuthCardScale.ScaleX = 0.96;
            AuthCardScale.ScaleY = 0.96;
            AuthCardLift.Y = 18;
            AuthCardFrame.Opacity = 0;

            AuthCardScale.BeginAnimation(ScaleTransform.ScaleXProperty,
                new DoubleAnimation(1, TimeSpan.FromMilliseconds(Motion.Slow)) { EasingFunction = Motion.EaseOut });
            AuthCardScale.BeginAnimation(ScaleTransform.ScaleYProperty,
                new DoubleAnimation(1, TimeSpan.FromMilliseconds(Motion.Slow)) { EasingFunction = Motion.EaseOut });
            AuthCardLift.BeginAnimation(TranslateTransform.YProperty,
                new DoubleAnimation(0, TimeSpan.FromMilliseconds(Motion.Slow)) { EasingFunction = Motion.EaseOut });
            AuthCardFrame.BeginAnimation(UIElement.OpacityProperty,
                new DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(Motion.Slow)) { EasingFunction = Motion.EaseOut });

            if (AuthPanel is { } panel)
            {
                var i = 0;
                foreach (FrameworkElement child in panel.Children)
                {
                    child.Opacity = 0;
                    child.BeginAnimation(UIElement.OpacityProperty, new DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(Motion.Base + 80))
                    {
                        BeginTime = TimeSpan.FromMilliseconds(120 + i * 45),
                        EasingFunction = Motion.EaseOut
                    });
                    i++;
                }
            }
        }
    }

    /// <summary>Обратная анимация и скрытие оверлея. Активный вход не прерывает.</summary>
    private void CloseAuthOverlay()
    {
        if (AuthOverlay.Visibility != Visibility.Visible || _authClosing) return;
        if (_authCompleting)
        {
            ShowAuthError("Вход выполняется", "Дождитесь завершения проверки авторизации.");
            return;
        }

        _authClosing = true;
        StopAuthPolling();
        StopButtonSpinner();
        StopStatusSpinner();

        void Finish()
        {
            AuthOverlay.Visibility = Visibility.Collapsed;
            AuthOverlay.IsHitTestVisible = false;
            _authClosing = false;
            if (_authChallenge != null)
            {
                var requestId = _authChallenge.RequestId;
                _authChallenge = null;
                _ = TryCancelAuthChallengeAsync(requestId);
            }
        }

        if (!Motion.Enabled)
        {
            Finish();
            return;
        }

        var fade = new DoubleAnimation(1, 0, TimeSpan.FromMilliseconds(Motion.Fast)) { EasingFunction = Motion.EaseOut };
        fade.Completed += (_, _) =>
        {
            AuthCardFrame.BeginAnimation(UIElement.OpacityProperty, null);
            AuthCardFrame.Opacity = 1;
            Finish();
        };
        AuthCardFrame.BeginAnimation(UIElement.OpacityProperty, fade);

        AuthCardScale.BeginAnimation(ScaleTransform.ScaleXProperty,
            new DoubleAnimation(0.98, TimeSpan.FromMilliseconds(Motion.Fast)) { EasingFunction = Motion.EaseOut });
        AuthCardScale.BeginAnimation(ScaleTransform.ScaleYProperty,
            new DoubleAnimation(0.98, TimeSpan.FromMilliseconds(Motion.Fast)) { EasingFunction = Motion.EaseOut });
        AuthCardLift.BeginAnimation(TranslateTransform.YProperty,
            new DoubleAnimation(10, TimeSpan.FromMilliseconds(Motion.Fast)) { EasingFunction = Motion.EaseOut });
        AuthDimBrush.BeginAnimation(SolidColorBrush.ColorProperty,
            new ColorAnimation(Color.FromArgb(0, 0, 0, 0), TimeSpan.FromMilliseconds(Motion.Base)) { EasingFunction = Motion.EaseOut });
        foreach (FrameworkElement child in AuthPanel.Children)
            child.BeginAnimation(UIElement.OpacityProperty, null);
    }

    // ---------------------------------------------------------------- Главная кнопка

    private void AuthTelegramButton_MouseEnter(object sender, MouseEventArgs e)
    {
        if (!Motion.Enabled || !AuthTelegramButton.IsEnabled) return;
        AuthButtonLift.BeginAnimation(TranslateTransform.YProperty,
            new DoubleAnimation(-1.5, TimeSpan.FromMilliseconds(Motion.Base)) { EasingFunction = Motion.EaseOut });
    }

    private void AuthTelegramButton_MouseLeave(object sender, MouseEventArgs e)
    {
        if (!Motion.Enabled) return;
        AuthButtonLift.BeginAnimation(TranslateTransform.YProperty,
            new DoubleAnimation(0, TimeSpan.FromMilliseconds(Motion.Base)) { EasingFunction = Motion.EaseOut });
    }

    private void AuthTelegramButton_PreviewDown(object sender, MouseButtonEventArgs e)
    {
        if (!Motion.Enabled || !AuthTelegramButton.IsEnabled) return;
        AuthButtonLift.BeginAnimation(TranslateTransform.YProperty,
            new DoubleAnimation(0.5, TimeSpan.FromMilliseconds(70)) { EasingFunction = Motion.EaseOut });
    }

    private void AuthTelegramButton_PreviewUp(object sender, MouseButtonEventArgs e)
    {
        if (!Motion.Enabled || !AuthTelegramButton.IsEnabled) return;
        AuthButtonLift.BeginAnimation(TranslateTransform.YProperty,
            new DoubleAnimation(-1.5, TimeSpan.FromMilliseconds(Motion.Fast)) { EasingFunction = Motion.Snap });
    }

    /// <summary>Загрузка кнопки: спиннер вместо логотипа, текст этапа, повторные клики исключены.</summary>
    private void ShowButtonBusy(string text)
    {
        AuthButtonBusyText.Text = text;
        AuthButtonIdleContent.Visibility = Visibility.Collapsed;
        AuthButtonBusyContent.Visibility = Visibility.Visible;
        if (Motion.Enabled)
        {
            AuthButtonSpin.BeginAnimation(RotateTransform.AngleProperty, new DoubleAnimation(0, 360, TimeSpan.FromSeconds(0.9))
            {
                RepeatBehavior = RepeatBehavior.Forever
            });
        }
        AuthButtonLift.BeginAnimation(TranslateTransform.YProperty, null);
        AuthButtonLift.Y = 0;
    }

    private void ShowButtonIdle()
    {
        StopButtonSpinner();
        AuthButtonBusyContent.Visibility = Visibility.Collapsed;
        AuthButtonIdleContent.Visibility = Visibility.Visible;
    }

    private void StopButtonSpinner() =>
        AuthButtonSpin.BeginAnimation(RotateTransform.AngleProperty, null);

    private async Task TryCancelAuthChallengeAsync(string requestId)
    {
        try
        {
            if (_sessionService != null) await _sessionService.CancelTelegramLoginAsync(requestId);
        }
        catch { }
    }

    private async void AuthTelegramButton_Click(object sender, RoutedEventArgs e)
    {
        if (_sessionService == null || _authCompleting) return;
        AuthTelegramButton.IsEnabled = false;
        ShowButtonBusy("Открываем Telegram…");
        ShowAuthStage(AuthStage.Busy, "Открываем Telegram", "Создаём запрос входа на сервере…");
        try
        {
            var challenge = await _sessionService.StartTelegramLoginAsync();
            _authChallenge = challenge;

            var bot = challenge.BotUsername;
            if (string.IsNullOrWhiteSpace(bot))
            {
                ShowButtonIdle();
                AuthCancelButton.IsEnabled = false;
                ShowAuthError("Не удалось войти", "Сервер не настроен для входа через Telegram. Попробуйте позже.");
                AuthTelegramButton.IsEnabled = true;
                return;
            }

            ShowButtonIdle();
            ShowAuthStage(AuthStage.WaitingConfirm, "Откройте Telegram",
                $"В чате @{bot} нажмите Start, затем «Да, войти». Приложение продолжит само.");
            AuthCancelButton.IsEnabled = true;
            StartAuthPolling();

            var link = $"https://t.me/{bot}?start={challenge.RequestId}";
            try { Process.Start(new ProcessStartInfo(link) { UseShellExecute = true }); }
            catch
            {
                ShowAuthStage(AuthStage.WaitingConfirm, "Откройте Telegram",
                    $"Telegram не открылся сам. Откройте t.me/{bot}, нажмите Start, затем «Да, войти».");
            }

            await PollAuthStatusAsync();
        }
        catch (Exception ex)
        {
            ShowButtonIdle();
            AuthCancelButton.IsEnabled = false;
            ShowAuthError("Не удалось войти", ex.Message);
            AuthTelegramButton.IsEnabled = true;
        }
    }

    private void StartAuthPolling()
    {
        _authPoll ??= new DispatcherTimer(DispatcherPriority.Background) { Interval = AuthPollInterval };
        _authPoll.Tick -= AuthPoll_Tick;
        _authPoll.Tick += AuthPoll_Tick;
        _authPoll.Start();
    }

    private void StopAuthPolling() => _authPoll?.Stop();

    private async void AuthPoll_Tick(object? sender, EventArgs e) => await PollAuthStatusAsync();

    private async Task PollAuthStatusAsync()
    {
        if (_authChallenge == null || _authCompleting || _sessionService == null) return;

        try
        {
            var status = await _sessionService.GetTelegramLoginStatusAsync(_authChallenge.RequestId);
            switch (status.Status)
            {
                case "confirm":
                    ShowAuthStage(AuthStage.WaitingConfirm, "Подтвердите вход в Telegram",
                        "В чате с ботом нажмите «Да, войти». Приложение продолжит само.");
                    break;
                case "number":
                    // Первый вход на этом устройстве: число нужно нажать в боте. Видно его только здесь
                    ShowAuthStage(AuthStage.WaitingConfirm, $"Нажмите в Telegram число {status.Number}",
                        "Первый вход на этом устройстве: для защиты выберите в боте число, которое написано здесь.");
                    break;
                case "expired":
                    FinishAuthWithMessage("Время вышло", "Запрос входа истёк. Нажмите «Продолжить через Telegram», чтобы повторить.");
                    return;
                case "declined":
                    FinishAuthWithMessage(DeclinedTitle(status.Reason), DeclinedMessage(status.Reason));
                    return;
                case "confirmed":
                    await CompleteAuthAsync();
                    break;
            }
        }
        catch
        {
            // Фоновый опрос: единичный сбой сети не должен пугать пользователя,
            // причину покажет ручная проверка
        }
    }

    // Любой конец входа без сессии: показываем причину, кнопка остаётся для повтора
    private void FinishAuthWithMessage(string title, string message)
    {
        StopAuthPolling();
        _authChallenge = null;
        _authCompleting = false;
        ShowButtonIdle();
        ShowAuthError(title, message);
        AuthCancelButton.IsEnabled = false;
        AuthTelegramButton.IsEnabled = true;
    }

    private static string DeclinedTitle(string? reason) => reason switch
    {
        "device_mismatch" => "Другое устройство",
        "wrong_number" => "Неверное число",
        "blocked" => "Аккаунт заблокирован",
        _ => "Вход отменён"
    };

    private static string DeclinedMessage(string? reason) => reason switch
    {
        "device_mismatch" =>
            "Ваш аккаунт привязан к другому устройству. Если вы сменили компьютер, откройте бота → «Мои устройства» → «Отвязать устройство» и войдите снова.",
        "wrong_number" => "В боте выбрано не то число, вход отменён. Нажмите «Продолжить через Telegram» и попробуйте ещё раз.",
        "blocked" => "Доступ к этому аккаунту закрыт администратором.",
        _ => "Вход отменён в Telegram. Нажмите «Продолжить через Telegram», если хотите войти."
    };

    private async Task CompleteAuthAsync()
    {
        if (_authChallenge == null || _sessionService == null || _authCompleting) return;
        _authCompleting = true;
        StopAuthPolling();
        ShowButtonBusy("Проверяем авторизацию…");
        ShowAuthStage(AuthStage.Busy, "Проверка авторизации", "Получаем сессию с сервера…");
        AuthCancelButton.IsEnabled = false;
        try
        {
            var user = await _sessionService.CompleteTelegramLoginAsync(_authChallenge.RequestId, CancellationToken.None);
            _authChallenge = null;
            _authCompleting = false;
            ShowButtonIdle();
            ShowAuthStage(AuthStage.Success, "Вы успешно вошли в аккаунт", $"Устройство привязано · {user.DisplayName} · {RolesBadge(user)}");
            await OnAccountChangedAsync(user);
            await Task.Delay(700);
            CloseAuthOverlay();
            ShowToast($"Signed in as {user.DisplayName} ({user.DisplayRoles})", Palette.Accent);
        }
        catch (DeviceConflictException ex)
        {
            _authCompleting = false;
            _authChallenge = null;
            StopAuthPolling();
            ShowButtonIdle();
            ShowAuthError("Другое устройство", ex.Message);
            AuthTelegramButton.IsEnabled = true;
            AuthCancelButton.IsEnabled = false;
        }
        catch (Exception ex)
        {
            _authCompleting = false;
            _authChallenge = null;
            StopAuthPolling();
            ShowButtonIdle();
            ShowAuthError("Не удалось войти", ex.Message);
            AuthTelegramButton.IsEnabled = true;
            AuthCancelButton.IsEnabled = false;
        }
    }

    private async void AuthCancelButton_Click(object sender, RoutedEventArgs e)
    {
        if (_authCompleting) return;
        var challenge = _authChallenge;
        StopAuthPolling();
        _authChallenge = null;
        if (challenge != null) await TryCancelAuthChallengeAsync(challenge.RequestId);
        ResetAuthStatus("Ожидание авторизации", "Вход отменён. Нажмите кнопку, чтобы начать заново.");
        AuthTelegramButton.IsEnabled = true;
    }

    private void AuthCloseButton_Click(object sender, RoutedEventArgs e) => CloseAuthOverlay();

    /// <summary>Клик по затемнению закрывает оверлей; карточка перехватывает клик.</summary>
    private void AuthOverlay_MouseDown(object sender, MouseButtonEventArgs e)
    {
        if (ReferenceEquals(e.OriginalSource, AuthOverlay)) CloseAuthOverlay();
    }

    /// <summary>Клик по карточке не должен закрывать оверлей.</summary>
    private void AuthCard_MouseLeftButtonDown(object sender, MouseButtonEventArgs e) => e.Handled = true;

    /// <summary>Escape закрывает оверлей, пока не идёт завершение входа.</summary>
    private void Window_PreviewKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Escape && AuthOverlay.Visibility == Visibility.Visible)
        {
            if (!_authCompleting)
            {
                CloseAuthOverlay();
                e.Handled = true;
            }
        }
    }

    // ---------------------------------------------------------------- Состояния авторизации

    /// <summary>
    /// Этап входа: один активный статус, своя иконка и индикатор на каждый.
    /// Busy покрывает «Открываем Telegram» и «Проверяем авторизацию» —
    /// различаются заголовком, визуально это одно непрерывное ожидание.
    /// </summary>
    private enum AuthStage { Idle, Busy, WaitingConfirm, Success, Error }

    private void ShowAuthStage(AuthStage stage, string title, string hint)
    {
        AuthStatusTitle.Text = title;
        AuthStatusHint.Text = hint;

        var glyph = stage switch
        {
            AuthStage.WaitingConfirm => "\uE823",  // Segoe MDL2: Clock
            _ => "\uE77B"                          // Segoe MDL2: Contact
        };
        AuthStateGlyph.Text = glyph;
        // Busy, Success и Error рисуют собственный индикатор (спиннер, галочка,
        // крест) — глиф в этих состояниях скрыт, иначе иконки наложились бы.
        AuthStateGlyph.Visibility = stage is AuthStage.Idle or AuthStage.WaitingConfirm
            ? Visibility.Visible : Visibility.Collapsed;
        AuthStateSpinner.Visibility = stage == AuthStage.Busy ? Visibility.Visible : Visibility.Collapsed;
        AuthStateCheck.Visibility = stage == AuthStage.Success ? Visibility.Visible : Visibility.Collapsed;
        AuthStateError.Visibility = stage == AuthStage.Error ? Visibility.Visible : Visibility.Collapsed;

        if (stage == AuthStage.Busy && Motion.Enabled)
        {
            AuthStateSpin.BeginAnimation(RotateTransform.AngleProperty, new DoubleAnimation(0, 360, TimeSpan.FromSeconds(1.1))
            {
                RepeatBehavior = RepeatBehavior.Forever
            });
        }
        else StopStatusSpinner();

        if (stage == AuthStage.Success) Motion.Pulse(AuthStateIconHost, 1.18);

        // Смена текста — короткий мягкий переход, без резких скачков
        if (Motion.Enabled)
        {
            AuthStatusTextHost.BeginAnimation(UIElement.OpacityProperty, new DoubleAnimation(0.2, 1, TimeSpan.FromMilliseconds(Motion.Base))
            {
                EasingFunction = Motion.EaseOut
            });
        }
    }

    private void StopStatusSpinner() =>
        AuthStateSpin.BeginAnimation(RotateTransform.AngleProperty, null);

    private void ShowAuthError(string title, string message)
    {
        ShowAuthStage(AuthStage.Error, title, message);
    }

    /// <summary>Возврат к ожиданию: кнопка доступна, отмена скрыта, спиннеры сняты.</summary>
    private void ResetAuthStatus(string title, string message)
    {
        ShowButtonIdle();
        ShowAuthStage(AuthStage.Idle, title, message);
        AuthCancelButton.IsEnabled = false;
    }

    private Popup? _accountMenu;

    private async void AccountButton_Click(object sender, RoutedEventArgs e)
    {
        if (_sessionService == null)
        {
            _sessionService = new SessionService(_settings.ApiBaseUrl);
            await RestoreAccountAsync();
        }
        if (_sessionService.IsAuthenticated && _sessionService.CurrentUser != null)
        {
            if (_accountMenu?.IsOpen == true) { _accountMenu.IsOpen = false; return; }
            ShowAccountMenu(_sessionService.CurrentUser);
            return;
        }

        if (AuthOverlay.Visibility != Visibility.Visible)
            OpenAuthOverlay();
    }

    /// <summary>
    /// Выпадающее меню аккаунта: тёмная карточка в стиле приложения вместо
    /// системного MessageBox. Аватар, имя, роль и выход одним понятным
    /// действием — сессия на сервере отзывается, локальный токен удаляется.
    /// </summary>
    private void ShowAccountMenu(SessionUser user)
    {
        var card = new Border
        {
            Background = Palette.BgElevated,
            BorderBrush = Palette.GlassBorderBright,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(12),
            Padding = new Thickness(8),
            MinWidth = 264,
            MaxWidth = 320,
            Effect = Palette.CardShadowEffect()
        };

        var root = new StackPanel();

        // Шапка: аватар + имя + роль
        var header = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(8, 6, 8, 10) };
        var avatar = new Border
        {
            Width = 36,
            Height = 36,
            Background = Palette.BgPrimary,
            CornerRadius = new CornerRadius(18),
            BorderBrush = Palette.GlassBorderBright,
            BorderThickness = new Thickness(1),
            Child = new AvatarImage { Source = LoadAvatar() }
        };
        header.Children.Add(avatar);

        var names = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(11, 0, 0, 0) };
        names.Children.Add(new TextBlock
        {
            Text = user.DisplayName,
            FontSize = 13,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextPrimary,
            TextTrimming = TextTrimming.CharacterEllipsis
        });
        names.Children.Add(new TextBlock
        {
            Text = $"Роль: {RolesBadge(user)}",
            FontSize = 11,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(0, 2, 0, 0)
        });
        header.Children.Add(names);
        root.Children.Add(header);

        root.Children.Add(new Separator
        {
            Background = Palette.GlassBorder,
            Height = 1,
            Margin = new Thickness(4, 0, 4, 6)
        });

        // Другие аккаунты, в которые входили на этом компьютере: переключение без нового входа
        foreach (var other in _sessionService!.OtherAccounts())
        {
            var account = other;
            var badge = account.CustomRoles.Count > 0 ? string.Join(" · ", account.CustomRoles) : RoleBadge(account.Role, account.IsBetaTester);
            root.Children.Add(CreateAccountMenuItem("\uE748", $"{account.DisplayName} · {badge}", () =>
            {
                if (_accountMenu != null) _accountMenu.IsOpen = false;
                _ = SwitchAccountAsync(account);
            }));
        }

        // Только у владельца: проверка приложения под разными аккаунтами
        if (_sessionService.CanUseSeveralAccounts)
            root.Children.Add(CreateAccountMenuItem("\uE8FA", "Добавить аккаунт", () =>
            {
                if (_accountMenu != null) _accountMenu.IsOpen = false;
                // Текущий аккаунт остаётся: новый вход лишь добавит ещё один и сделает его активным
                OpenAuthOverlay();
            }));

        root.Children.Add(CreateAccountMenuItem("", "Выйти из аккаунта", async () =>
        {
            if (_accountMenu != null) _accountMenu.IsOpen = false;
            try
            {
                await _sessionService!.LogoutAsync();
                ShowToast("Вы вышли из аккаунта", Palette.Secondary);
                // Есть другие сохранённые аккаунты — переходим на следующий, а не на экран входа
                if (_sessionService.OtherAccounts().FirstOrDefault() is { } next)
                {
                    await SwitchAccountAsync(next);
                    return;
                }
                UpdateAccountButton(null);
                _favoritesService = CreateFavoritesService(_settings);
                OpenAuthOverlay();
            }
            catch (Exception ex)
            {
                ShowToast("Не удалось выйти: " + ex.Message, Palette.Accent);
            }
        }));

        card.Child = root;

        _accountMenu = new Popup
        {
            PlacementTarget = AccountButton,
            Placement = PlacementMode.Bottom,
            VerticalOffset = 6,
            HorizontalOffset = -8,
            StaysOpen = false,
            AllowsTransparency = true,
            Child = card
        };
        _accountMenu.Opened += (_, _) => Motion.Entrance(card, 0, 8);
        _accountMenu.IsOpen = true;
        // Esc закрывает меню (Window_PreviewKeyDown не видит Popup без фокуса)
        card.PreviewKeyDown += (_, ke) => { if (ke.Key == Key.Escape) _accountMenu!.IsOpen = false; };
        card.Focusable = true;
        card.Focus();
    }

    /// <summary>Переключение на сохранённый аккаунт: новая сессия, права, избранное и обновления.</summary>
    private async Task SwitchAccountAsync(SavedAccount account)
    {
        if (_sessionService == null) return;
        var user = await _sessionService.SwitchToAsync(account.UserId);
        if (user == null)
        {
            ShowToast($"Не удалось войти как {account.DisplayName}: сессия истекла или сервер недоступен. Войдите в этот аккаунт заново.", Palette.Accent);
            UpdateAccountButton(_sessionService.CurrentUser);
            return;
        }
        await OnAccountChangedAsync(user);
        ShowToast($"Аккаунт: {user.DisplayName} ({RolesBadge(user)})", Palette.Accent);
    }

    /// <summary>После входа или переключения: права, избранное, текущая страница и бета-обновления нового аккаунта.</summary>
    private async Task OnAccountChangedAsync(SessionUser user)
    {
        UpdateAccountButton(user);
        _favoritesService = CreateFavoritesService(_settings);
        await LoadRemoteFavoritesAsync();
        if (_activePage != "Admin" || _adminService != null) LoadPage(_activePage);
        _ = CheckForUpdateOfferAsync();
    }

    private Border CreateAccountMenuItem(string glyph, string label, Action onClick)
    {
        var item = new Border
        {
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(10, 9, 10, 9),
            Background = Brushes.Transparent,
            Cursor = Cursors.Hand
        };

        var content = new StackPanel { Orientation = Orientation.Horizontal };
        content.Children.Add(new TextBlock
        {
            Text = glyph,
            FontFamily = new FontFamily("Segoe MDL2 Assets"),
            FontSize = 13,
            Foreground = Palette.TextSecondary,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 11, 0)
        });
        content.Children.Add(new TextBlock
        {
            Text = label,
            FontSize = 12.5,
            Foreground = Palette.TextPrimary,
            VerticalAlignment = VerticalAlignment.Center
        });
        item.Child = content;

        item.MouseEnter += (_, _) => item.Background = Palette.GlassHover;
        item.MouseLeave += (_, _) => item.Background = Brushes.Transparent;
        item.MouseLeftButtonUp += (_, _) => onClick();

        return item;
    }

    // ---------------------------------------------------------------- Форма окна

    private const int DWMWA_WINDOW_CORNER_PREFERENCE = 33;
    private const int DWMWCP_ROUND = 2;

    /// <summary>
    /// Закругляет углы безрамочного окна средствами DWM (Windows 11).
    ///
    /// Именно DWM, а не AllowsTransparency: последний переключает окно
    /// в программный рендер и лишил бы аппаратного ускорения живой космический
    /// фон с частицами. Если система старше Windows 11, вызов просто вернёт
    /// ошибку и окно останется прямоугольным — это не критично.
    /// </summary>
    private static void ApplyRoundedCorners(IntPtr hwnd)
    {
        if (hwnd == IntPtr.Zero) return;

        try
        {
            int preference = DWMWCP_ROUND;
            DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE,
                ref preference, Marshal.SizeOf<int>());
        }
        catch
        {
            // Закругление — украшение: его отсутствие не должно мешать запуску
        }
    }

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attribute,
        ref int value, int size);

    // ---------------------------------------------------------------- Эффекты и доступность

    /// <summary>Системная настройка «уменьшить движение» (SPI_GETCLIENTAREAANIMATION).</summary>
    private static bool SystemPrefersReducedMotion()
    {
        int value = 1;
        try
        {
            SystemParametersInfo(0x1043, 0, ref value, 0);
        }
        catch
        {
            return false;
        }
        return value == 0;
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SystemParametersInfo(int uiAction, int uiParam, ref int pvParam, int fWinIni);

    /// <summary>Включает или выключает все декоративные анимации приложения.</summary>
    private void ApplyEffectsSetting(bool enabled)
    {
        Motion.Enabled = enabled;

        if (enabled) SpaceCanvas.Start();
        else
        {
            SpaceCanvas.Stop();
            SpaceCanvas.InvalidateVisual();
        }

        if (LogoGlow != null) LogoGlow.Opacity = enabled ? 0.4 : 0.25;

        // Оверлей входа мог остаться открытым: его спиннеры должны подчиняться флагу
        if (AuthOverlay.Visibility == Visibility.Visible && !enabled)
        {
            StopStatusSpinner();
            StopButtonSpinner();
        }
    }

    // ---------------------------------------------------------------- Окно

    private void TopBar_MouseLeftButtonDown(object sender, MouseButtonEventArgs e)
    {
        if (e.ClickCount == 2) ToggleMaximize();
        else DragMove();
    }

    private void MinimizeButton_Click(object sender, RoutedEventArgs e) => WindowState = WindowState.Minimized;

    private void MaximizeButton_Click(object sender, RoutedEventArgs e) => ToggleMaximize();

    private void CloseButton_Click(object sender, RoutedEventArgs e) => Close();

    protected override void OnClosed(EventArgs e)
    {
        // Таймер обновлений и фоновые проверки не должны переживать окно:
        // DispatcherTimer держит окно в памяти после закрытия
        StopUpdateWatch();
        _updateCts?.Cancel();
        _updateCts?.Dispose();
        _updateCts = null;
        _authPoll?.Stop();
        ShutdownInstalls();
        base.OnClosed(e);
    }

    private void ToggleMaximize()
    {
        WindowState = WindowState == WindowState.Maximized ? WindowState.Normal : WindowState.Maximized;
        MaximizeButton.Content = WindowState == WindowState.Maximized ? "" : "";
    }

    /// <summary>
    /// Безрамочное окно при разворачивании по умолчанию закрывает всю панель задач
    /// и выходит за экран. Обрабатываем WM_GETMINMAXINFO и ограничиваем размер
    /// рабочей областью текущего монитора.
    /// </summary>
    private IntPtr MaximizeHook(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
        const int WM_GETMINMAXINFO = 0x0024;
        const int WM_ENTERSIZEMOVE = 0x0231;
        const int WM_EXITSIZEMOVE = 0x0232;

        // Пока окно тащат или тянут за край, живой фон стоит: его кадры на частоте монитора
        // конкурируют с перемещением окна, и оно дёргается
        if (msg == WM_ENTERSIZEMOVE)
        {
            SpaceCanvas.Stop();
            return IntPtr.Zero;
        }
        if (msg == WM_EXITSIZEMOVE)
        {
            if (Motion.Enabled && WindowState != WindowState.Minimized) SpaceCanvas.Start();
            return IntPtr.Zero;
        }
        if (msg != WM_GETMINMAXINFO) return IntPtr.Zero;

        var info = Marshal.PtrToStructure<MINMAXINFO>(lParam);
        const int MONITOR_DEFAULTTONEAREST = 0x0002;
        var monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);

        if (monitor != IntPtr.Zero)
        {
            var placement = new MONITORINFO { cbSize = Marshal.SizeOf(typeof(MONITORINFO)) };
            GetMonitorInfo(monitor, ref placement);

            info.ptMaxPosition.X = placement.rcWork.Left - placement.rcMonitor.Left;
            info.ptMaxPosition.Y = placement.rcWork.Top - placement.rcMonitor.Top;
            info.ptMaxSize.X = placement.rcWork.Right - placement.rcWork.Left;
            info.ptMaxSize.Y = placement.rcWork.Bottom - placement.rcWork.Top;

            Marshal.StructureToPtr(info, lParam, true);
        }

        handled = true;
        return IntPtr.Zero;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct POINT { public int X; public int Y; }

    [StructLayout(LayoutKind.Sequential)]
    private struct MINMAXINFO
    {
        public POINT ptReserved;
        public POINT ptMaxSize;
        public POINT ptMaxPosition;
        public POINT ptMinTrackSize;
        public POINT ptMaxTrackSize;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct MONITORINFO
    {
        public int cbSize;
        public RECT rcMonitor;
        public RECT rcWork;
        public int dwFlags;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct RECT { public int Left; public int Top; public int Right; public int Bottom; }

    [DllImport("user32.dll")]
    private static extern IntPtr MonitorFromWindow(IntPtr hwnd, int flags);

    [DllImport("user32.dll")]
    private static extern bool GetMonitorInfo(IntPtr hMonitor, ref MONITORINFO info);

    /// <summary>Фон ставится на паузу, когда окно свёрнуто, — экономия ресурсов.</summary>
    private void Window_StateChanged(object? sender, EventArgs e)
    {
        if (WindowState == WindowState.Minimized) SpaceCanvas.Stop();
        else if (Motion.Enabled) SpaceCanvas.Start();
        FitMaximizedContent();
    }

    /// <summary>
    /// Развёрнутое окно с системной рамкой Windows выносит за край экрана на толщину рамки
    /// (обычно 8 px с каждой стороны). Сдвигаем содержимое внутрь, чтобы края не обрезались.
    /// </summary>
    private void FitMaximizedContent()
    {
        if (WindowState != WindowState.Maximized)
        {
            RootGrid.Margin = new Thickness(0);
            return;
        }

        var hwnd = new System.Windows.Interop.WindowInteropHelper(this).Handle;
        var monitor = MonitorFromWindow(hwnd, 0x0002);
        var info = new MONITORINFO { cbSize = Marshal.SizeOf(typeof(MONITORINFO)) };
        if (hwnd == IntPtr.Zero || monitor == IntPtr.Zero || !GetMonitorInfo(monitor, ref info) || !GetWindowRect(hwnd, out var rect))
            return;

        var dpi = VisualTreeHelper.GetDpi(this);
        RootGrid.Margin = new Thickness(
            Math.Max(0, info.rcWork.Left - rect.Left) / dpi.DpiScaleX,
            Math.Max(0, info.rcWork.Top - rect.Top) / dpi.DpiScaleY,
            Math.Max(0, rect.Right - info.rcWork.Right) / dpi.DpiScaleX,
            Math.Max(0, rect.Bottom - info.rcWork.Bottom) / dpi.DpiScaleY);
    }

    [DllImport("user32.dll")]
    private static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);

    /// <summary>Параллакс: фон мягко следует за курсором.</summary>
    private void Window_MouseMove(object sender, MouseEventArgs e)
    {
        var pos = e.GetPosition(RootGrid);
        SpaceCanvas.UpdateParallax(pos.X, pos.Y, RootGrid.ActualWidth, RootGrid.ActualHeight);
    }

    // ---------------------------------------------------------------- Вступление

    /// <summary>
    /// Последовательное появление приложения: окно, свет логотипа,
    /// верхняя панель, навигация, затем контент. Быстро, без задержек доступа.
    /// </summary>
    private void PlayIntro()
    {
        if (_introDone) return;
        _introDone = true;

        if (!Motion.Enabled)
        {
            Opacity = 1;
            return;
        }

        Opacity = 0;
        BeginAnimation(OpacityProperty, new DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(420))
        {
            EasingFunction = Motion.EaseOut
        });

        Motion.Entrance(TopBar, 0.05, 10);
        Motion.Entrance(Sidebar, 0.14, 12);

        // Свет логотипа набирает интенсивность
        LogoGlow.BeginAnimation(DropShadowEffect.OpacityProperty, new DoubleAnimation(0, 0.45,
            TimeSpan.FromMilliseconds(900))
        {
            BeginTime = TimeSpan.FromMilliseconds(250),
            EasingFunction = Motion.EaseOut
        });
    }

    // ---------------------------------------------------------------- Навигация

    private void NavButton_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not Button button) return;

        var page = button.Tag?.ToString();
        if (string.IsNullOrEmpty(page)) return;

        SetActiveNavButton(button);
        LoadPage(page);
    }

    private Button? FindNavButton(string page) =>
        SidebarPanel.Children.OfType<Button>()
            .FirstOrDefault(b => Equals(b.Tag?.ToString(), page));

    /// <summary>
    /// Активный пункт: стеклянная подложка, светлая граница и градиентный индикатор слева.
    /// DropShadowEffect не используется — сайдбар живёт в ScrollViewer, который обрезает
    /// свечение по краям («невидимая стена» вокруг кнопки).
    /// </summary>
    private void SetActiveNavButton(Button? active)
    {
        foreach (var button in SidebarPanel.Children.OfType<Button>())
        {
            button.Background = Brushes.Transparent;
            button.BorderBrush = Brushes.Transparent;
            button.Effect = null;
            button.FontWeight = FontWeights.Medium;

            if (button.Template?.FindName("NavIndicator", button) is Border indicator)
                indicator.Background = Brushes.Transparent;
        }

        if (active == null) return;

        active.Background = (Brush)FindResource("GlassHover");
        active.BorderBrush = Palette.CardBorderHover;
        active.FontWeight = FontWeights.SemiBold;

        if (active.Template?.FindName("NavIndicator", active) is Border activeIndicator)
        {
            activeIndicator.Background = Palette.AccentGradient();
            if (Motion.Enabled)
            {
                activeIndicator.Opacity = 0;
                activeIndicator.BeginAnimation(OpacityProperty, new DoubleAnimation(0, 1,
                    TimeSpan.FromMilliseconds(280))
                { EasingFunction = Motion.EaseOut });
            }
        }
    }

    private void NavigateTo(string page)
    {
        SetActiveNavButton(FindNavButton(page));
        LoadPage(page);
    }

    private void LoadPage(string pageName)
    {
        var previous = _activePage;
        _activePage = pageName;
        _contentVersion++;

        // Направление перехода: вперёд по списку разделов — контент всплывает снизу
        double direction = PageOrder(pageName) >= PageOrder(previous) ? 1 : -1;

        Motion.PageTransition(ContentArea, () => BuildPage(pageName), direction);
    }

    private static int PageOrder(string page) => page switch
    {
        "Home" => 0,
        "All" => 1,
        "Scripts" => 2,
        "Plugins" => 3,
        "Programs" => 4,
        "Presets" => 5,
        "Overlays" => 6,
        "Sounds" => 7,
        "Library" => 8,
        "Downloads" => 9,
        "Admin" => 10,
        "Settings" => 11,
        _ => 10
    };

    private void BuildPage(string pageName)
    {
        ContentArea.Children.Clear();

        // Форма карточки админки и страница ресурса живут в отдельных хостах
        // поверх списка: при переходе на любой раздел они закрываются,
        // а контент возвращается. Список перечитает сама страница Admin —
        // иначе две параллельные загрузки встретились бы на флаге занятости
        // и оставили спиннер.
        if (AdminEditorHost.Visibility == Visibility.Visible) CloseAdminEditor(null, reload: false);
        if (ResourceDetailHost.Visibility == Visibility.Visible) CloseResourceDetail(rebuild: false);

        switch (pageName)
        {
            case "Home": LoadHomePage(); break;
            case "All": LoadAllPage(); break;
            case "Scripts": LoadCategoryPage("Scripts", ResourceType.Script); break;
            case "Plugins": LoadCategoryPage("Plugins", ResourceType.Plugin); break;
            case "Programs": LoadCategoryPage("Programs", ResourceType.Program); break;
            case "Library": LoadLibraryPage(); break;
            case "Downloads": LoadDownloadsPage(); break;
            case "Admin": LoadAdminPage(); break;
            case "Settings": LoadSettingsPage(); break;
            default: LoadHomePage(); break;
        }
    }

    private string GetActivePage() => _activePage;

    // ---------------------------------------------------------------- Страницы

    private async void LoadHomePage()
    {
        var hero = CreateHero();
        Motion.Entrance(hero, 0.02);
        ContentArea.Children.Add(hero);

        var resources = await LoadCatalogSafeAsync();
        if (resources == null) return;

        // Страница могла смениться, пока каталог грузился
        if (_activePage != "Home") return;

        var recent = resources.OrderByDescending(r => r.PublishedAt).Take(3).ToList();
        var favoriteIds = _favoritesService.GetAllFavoriteIds();
        var downloads = _loadedService.GetAll();
        var lastDownload = downloads
            .Select(d => resources.FirstOrDefault(r => r.Id == d.ResourceId))
            .LastOrDefault(r => r != null);

        // Continue Creating + Your Library — две стеклянные карточки в ряд
        var duo = new Grid { Margin = new Thickness(0, 8, 0, 8) };
        duo.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1.15, GridUnitType.Star) });
        duo.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        var continueCard = CreateContinueCard(lastDownload);
        Grid.SetColumn(continueCard, 0);
        continueCard.Margin = new Thickness(0, 0, 10, 0);

        var libraryCard = CreateLibraryCard(favoriteIds.Count, downloads.Count);
        Grid.SetColumn(libraryCard, 1);
        libraryCard.Margin = new Thickness(10, 0, 0, 0);

        duo.Children.Add(continueCard);
        duo.Children.Add(libraryCard);
        Motion.Entrance(duo, 0.10);
        ContentArea.Children.Add(duo);

        var quick = CreateQuickAccess(
            favoriteIds.Count + downloads.Count,
            resources.Count(r => r.Type == ResourceType.Script),
            resources.Count(r => r.Type == ResourceType.Plugin));
        Motion.Entrance(quick, 0.16);
        ContentArea.Children.Add(quick);

        var recentHeader = CreateSectionHeader(L("Recently Added"));
        Motion.Entrance(recentHeader, 0.22);
        ContentArea.Children.Add(recentHeader);

        if (recent.Any())
            ContentArea.Children.Add(CreateResourceGrid(recent, startDelay: 0.24));
        else
            ContentArea.Children.Add(CreateEmptyState(L("Nothing here yet"), L("New resources will appear in this section")));
    }

    private async void LoadCategoryPage(string title, ResourceType type)
    {
        var page = _activePage;
        AddPageHeader(L(title), L($"Browse {title.ToLowerInvariant()}"));

        var resources = await LoadCatalogSafeAsync();
        if (resources == null) return;
        if (_activePage != page) return;

        var filtered = resources.Where(r => r.Type == type).ToList();

        if (filtered.Any())
            AddSearchableResources(page, new[] { new ResourceSection(null, filtered) });
        else
            ContentArea.Children.Add(CreateEmptyState(title switch { "Scripts" => L("No scripts yet"), "Programs" => L("No programs yet"), _ => L("No plugins yet") }, L("This section fills up as resources are added to the catalog")));
    }

    private async void LoadDownloadsPage()
    {
        var page = _activePage;
        AddPageHeader(L("Downloads"), L("Resources you have downloaded"));

        var downloaded = _loadedService.GetAll();

        if (!downloaded.Any())
        {
            ContentArea.Children.Add(CreateEmptyState(L("No downloads yet"), L("Downloaded resources will appear here")));
            return;
        }

        var resources = await LoadCatalogSafeAsync();
        if (resources == null) return;
        if (_activePage != page) return;

        var known = downloaded
            .Select(entry => (entry, resource: resources.FirstOrDefault(r => r.Id == entry.ResourceId)))
            .Where(x => x.resource != null)
            .ToList();

        AddSearchableResources(page, new[]
        {
            new ResourceSection(null, known.Select(x => x.resource!).ToList(),
                id => known.FirstOrDefault(x => x.resource!.Id == id).entry.FilePath)
        }, keepOrder: true);
    }

    private async void LoadLibraryPage()
    {
        var page = _activePage;
        AddPageHeader(L("My Library"), L("Everything you saved and downloaded"));

        var favoriteIds = _favoritesService.GetAllFavoriteIds();
        var downloaded = _loadedService.GetAll();

        if (favoriteIds.Count == 0 && downloaded.Count == 0)
        {
            var empty = CreateEmptyState(
                L("Your library is empty"),
                L("Save resources with the heart button or download them — they will collect here"));
            ContentArea.Children.Add(empty);

            // CTA: из пустой библиотеки — сразу в каталог, без поиска кнопки в сайдбаре
            var browse = new Button
            {
                Content = L("Browse catalog"),
                Style = (Style)FindResource("PrimaryButton"),
                HorizontalAlignment = HorizontalAlignment.Center,
                Margin = new Thickness(0, 18, 0, 0)
            };
            browse.Click += (_, _) => NavigateTo("Scripts");
            empty.Children.Add(browse);
            return;
        }

        var resources = await LoadCatalogSafeAsync();
        if (resources == null) return;
        if (_activePage != page) return;

        var saved = resources.Where(r => favoriteIds.Contains(r.Id)).ToList();
        var owned = downloaded
            .Select(d => resources.FirstOrDefault(r => r.Id == d.ResourceId))
            .OfType<Resource>()
            .ToList();

        var sections = new List<ResourceSection>();
        if (saved.Any()) sections.Add(new ResourceSection(L("Saved"), saved));
        if (owned.Any()) sections.Add(new ResourceSection(L("Downloaded"), owned, id => downloaded.FirstOrDefault(d => d.ResourceId == id).FilePath));
        if (sections.Count > 0) AddSearchableResources(page, sections, keepOrder: true);
    }

    private void LoadSettingsPage()
    {
        AddPageHeader(L("Settings"), L("Configure Editor Helper"));

        BuildLanguageSettings();
        BuildDownloadLocationSettings();
        BuildUpdateSettings();
        BuildAboutSettings();
    }

    /// <summary>Язык: применяется к интерфейсу после смены страницы.</summary>
    private void BuildLanguageSettings()
    {
        ContentArea.Children.Add(CreateSectionHeader(L("Language")));

        var card = CreateCard();
        var stack = new StackPanel();

        stack.Children.Add(new TextBlock
        {
            Text = L("Interface language"),
            FontSize = 13,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(0, 0, 0, 10)
        });

        var englishRadio = CreateRadio(!string.Equals(_settings.Language, "ru", StringComparison.OrdinalIgnoreCase), "English", "lang");
        var russianRadio = CreateRadio(string.Equals(_settings.Language, "ru", StringComparison.OrdinalIgnoreCase), "Русский", "lang");
        englishRadio.Margin = new Thickness(0, 0, 0, 8);

        englishRadio.Checked += (_, _) => SwitchLanguage("en");
        russianRadio.Checked += (_, _) => SwitchLanguage("ru");

        stack.Children.Add(englishRadio);
        stack.Children.Add(russianRadio);

        card.Child = stack;
        ContentArea.Children.Add(card);
    }

    private void SwitchLanguage(string language)
    {
        if (string.Equals(_settings.Language, language, StringComparison.OrdinalIgnoreCase)) return;

        _settings.Language = language;
        _settings.Save();

        Strings.ApplyLanguage(language);
        Format.Culture = language == "ru"
            ? new System.Globalization.CultureInfo("ru-RU")
            : new System.Globalization.CultureInfo("en-US");
        LocalizeStaticText();
        ShowToast(L("Language changed"), Palette.Accent);
        LoadPage("Settings");
    }

    /// <summary>
    /// Папка загрузок: выбор через системный диалог, проверка доступности
    /// на запись (пробный файл), сохранение пути и мгновенное применение —
    /// следующие загрузки пойдут в новую папку.
    /// </summary>
    private void BuildDownloadLocationSettings()
    {
        ContentArea.Children.Add(CreateSectionHeader(L("Download Location")));

        var card = CreateCard();
        var stack = new StackPanel();

        stack.Children.Add(new TextBlock
        {
            Text = L("Currently downloading to:"),
            FontSize = 13,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(0, 0, 0, 6)
        });

        var folderText = new TextBlock
        {
            Text = new DownloadService(_settings.DownloadFolder).GetDownloadFolder(),
            FontSize = 12,
            Foreground = Palette.TextMuted,
            TextWrapping = TextWrapping.Wrap
        };
        stack.Children.Add(folderText);

        var chooseButton = new Button
        {
            Content = string.IsNullOrWhiteSpace(_settings.DownloadFolder) ? L("Choose Folder") : L("Change Folder"),
            Style = (Style)FindResource("GlassButton"),
            HorizontalAlignment = HorizontalAlignment.Left,
            Margin = new Thickness(0, 14, 0, 0)
        };

        chooseButton.Click += (_, _) =>
        {
            var dialog = new Microsoft.Win32.OpenFolderDialog
            {
                Title = L("Download Location")
            };

            if (dialog.ShowDialog(this) != true) return;

            try
            {
                // Проверка записи до сохранения: недоступная папка не должна
                // стать целевой и молча ломать следующие загрузки
                var probe = System.IO.Path.Combine(dialog.FolderName, ".eh-write-probe");
                File.WriteAllText(probe, "probe");
                File.Delete(probe);
            }
            catch (Exception)
            {
                ShowToast(L("Could not access the selected folder"), Palette.Danger);
                return;
            }

            _settings.DownloadFolder = dialog.FolderName;
            _settings.Save();
            folderText.Text = new DownloadService(_settings.DownloadFolder).GetDownloadFolder();
            chooseButton.Content = L("Change Folder");
            ShowToast(L("Folder changed") + ": " + dialog.FolderName, Palette.Accent);
        };

        stack.Children.Add(chooseButton);
        stack.Children.Add(BuildInstallerCacheBlock());

        card.Child = stack;
        ContentArea.Children.Add(card);
    }

    /// <summary>Сколько места занимают скачанные установщики программ и обновлений, кнопка удалить.</summary>
    private FrameworkElement BuildInstallerCacheBlock()
    {
        var stack = new StackPanel { Margin = new Thickness(0, 20, 0, 0) };
        stack.Children.Add(new TextBlock
        {
            Text = L("Program installers"),
            FontSize = 13,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(0, 0, 0, 4)
        });
        stack.Children.Add(new TextBlock
        {
            Text = L("Installers are deleted after the program is installed, unfinished ones after 3 days."),
            FontSize = 12,
            Foreground = Palette.TextMuted,
            TextWrapping = TextWrapping.Wrap
        });
        var sizeText = new TextBlock
        {
            Text = "…",
            FontSize = 12,
            Foreground = Palette.TextMuted,
            Margin = new Thickness(0, 6, 0, 0)
        };
        stack.Children.Add(sizeText);
        var clearButton = new Button
        {
            Content = L("Delete now"),
            Style = (Style)FindResource("GlassButton"),
            HorizontalAlignment = HorizontalAlignment.Left,
            Margin = new Thickness(0, 12, 0, 0),
            IsEnabled = false
        };
        stack.Children.Add(clearButton);

        var installs = _installs;
        async Task ShowSize()
        {
            var size = await Task.Run(() => { try { return installs.CacheSize(); } catch { return 0L; } });
            sizeText.Text = size > 0 ? string.Format(L("Taking up: {0}"), Ui.Format.FileSize(size)) : L("Nothing is stored");
            clearButton.IsEnabled = size > 0;
        }

        clearButton.Click += async (_, _) =>
        {
            clearButton.IsEnabled = false;
            var freed = await Task.Run(() => { try { return installs.ClearCache(); } catch { return 0L; } });
            ShowToast(string.Format(L("Freed: {0}"), Ui.Format.FileSize(freed)), Palette.Accent);
            await ShowSize();
        };
        _ = ShowSize();
        return stack;
    }

    private void BuildUpdateSettings()
    {
        ContentArea.Children.Add(CreateSectionHeader(L("Updates")));

        var card = CreateCard();
        var stack = new StackPanel();

        stack.Children.Add(BuildUpdateSection());
        card.Child = stack;
        ContentArea.Children.Add(card);
    }

    private void BuildAboutSettings()
    {
        ContentArea.Children.Add(CreateSectionHeader(L("About")));

        var card = CreateCard();
        var stack = new StackPanel();

        var version = System.Reflection.Assembly.GetExecutingAssembly().GetName().Version;
        stack.Children.Add(new TextBlock
        {
            Text = $"Editor Helper v{version?.ToString(3) ?? "0.4"}",
            FontSize = 12,
            Foreground = Palette.TextMuted,
            Margin = new Thickness(0, 0, 0, 6)
        });

        stack.Children.Add(new TextBlock
        {
            Text = L("Editor Helper works offline: the catalog, your library and settings are stored locally. The server connection is optional and adds account features when available."),
            FontSize = 12.5,
            Foreground = Palette.TextSecondary,
            TextWrapping = TextWrapping.Wrap
        });

        card.Child = stack;
        ContentArea.Children.Add(card);
    }

    private RadioButton CreateRadio(bool isChecked, string text, string group) => new()
    {
        Content = text,
        IsChecked = isChecked,
        Foreground = Palette.TextPrimary,
        FontSize = 13,
        GroupName = group
    };


    // ---------------------------------------------------------------- Hero и блоки Home

    /// <summary>
    /// Приветственная область: крупный заголовок слева и космическая
    /// композиция с аватаркой-«светилом» справа.
    /// </summary>
    private Grid CreateHero()
    {
        var hero = new Grid { Margin = new Thickness(0, 24, 0, 40) };
        hero.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        hero.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        var text = new StackPanel
        {
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 32, 0)
        };

        text.Children.Add(new TextBlock
        {
            Text = "PREMIUM COSMIC WORKSPACE",
            FontSize = 11,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.Accent,
            Margin = new Thickness(0, 0, 0, 16)
        });

        text.Children.Add(new TextBlock
        {
            Text = "Your creative universe.",
            FontSize = 44,
            FontWeight = FontWeights.Light,
            Foreground = Palette.TextPrimary,
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 0, 0, 12)
        });

        text.Children.Add(new TextBlock
        {
            Text = "Everything you need to create something extraordinary.",
            FontSize = 15,
            Foreground = Palette.TextSecondary,
            TextWrapping = TextWrapping.Wrap,
            MaxWidth = 520,
            Margin = new Thickness(0, 0, 0, 28)
        });

        var actions = new StackPanel { Orientation = Orientation.Horizontal };

        var exploreButton = new Button
        {
            Content = "Explore library",
            Style = (Style)FindResource("PrimaryButton")
        };
        exploreButton.Click += (_, _) => NavigateTo("Scripts");

        var libraryButton = new Button
        {
            Content = "My Library",
            Style = (Style)FindResource("GlassButton"),
            Margin = new Thickness(12, 0, 0, 0)
        };
        libraryButton.Click += (_, _) => NavigateTo("Library");

        actions.Children.Add(exploreButton);
        actions.Children.Add(libraryButton);
        text.Children.Add(actions);

        Grid.SetColumn(text, 0);
        hero.Children.Add(text);

        var composition = CreateCosmicComposition(300);
        Grid.SetColumn(composition, 1);
        hero.Children.Add(composition);

        return hero;
    }

    /// <summary>
    /// Космическая композиция: аватарка-«светило» с холодным свечением
    /// в центре медленно вращающихся орбит.
    /// </summary>
    // Фоновые бесконечные анимации (вращение колец, дыхание ореола) идут с частотой монитора,
    // как и весь интерфейс. Кольца кешируются как растр (BitmapCache), поэтому каждый кадр
    // для них дешёвый: видеокарта только поворачивает готовую картинку
    private static int AmbientFrameRate => DisplayRefresh.Hz;

    private Grid CreateCosmicComposition(double size)
    {
        var composition = new Grid
        {
            Width = size,
            Height = size,
            VerticalAlignment = VerticalAlignment.Center
        };

        int orbitIndex = 0;
        foreach (var ratio in new[] { 1.0, 0.78, 0.56 })
        {
            var ring = new Ellipse
            {
                Width = size * ratio,
                Height = size * ratio,
                Stroke = orbitIndex == 1 ? Palette.CardBorderHover : Palette.OrbitLine,
                StrokeThickness = 1,
                HorizontalAlignment = HorizontalAlignment.Center,
                VerticalAlignment = VerticalAlignment.Center,
                StrokeDashArray = new DoubleCollection { 6, 4 },
                RenderTransformOrigin = new Point(0.5, 0.5)
            };

            if (Motion.Enabled)
            {
                var spin = new RotateTransform(0);
                ring.RenderTransform = spin;
                // Кольцо проворачивается за 90..150 секунд, то есть на 2..4 градуса в секунду: на 10
                // кадрах в секунду шаг меньше пикселя. WPF по умолчанию гонит такие анимации на 60,
                // и пунктирная обводка заново перестраивалась каждые 16 мс. Растр кольца кэшируется,
                // поэтому вращение крутит готовую текстуру
                var orbit = new DoubleAnimation(
                    orbitIndex % 2 == 0 ? 0 : 360,
                    orbitIndex % 2 == 0 ? 360 : 0,
                    TimeSpan.FromSeconds(90 + orbitIndex * 30))
                { RepeatBehavior = RepeatBehavior.Forever };
                Timeline.SetDesiredFrameRate(orbit, AmbientFrameRate);
                spin.BeginAnimation(RotateTransform.AngleProperty, orbit);
                ring.CacheMode = new BitmapCache(VisualTreeHelper.GetDpi(this).DpiScaleX);
            }

            composition.Children.Add(ring);
            orbitIndex++;
        }

        double avatar = size * 0.34;

        // Свечение живёт отдельным слоем ЗА аватаркой. DropShadowEffect на родителе
        // растеризовал бы поддерево и лишил центр резкости, поэтому ореол нарисован
        // радиальным градиентом — он независим от маски прозрачности изображения.
        var halo = new Ellipse
        {
            Width = avatar * 2.1,
            Height = avatar * 2.1,
            Fill = HaloBrush(),
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            IsHitTestVisible = false,
            Opacity = 0.9
        };
        composition.Children.Add(halo);

        // Никакой жёсткой круглой рамки: маску растворяет края сама,
        // а контур поверх неё вернул бы эффект «вырезанного кружка».
        var avatarBorder = new Border
        {
            Width = avatar,
            Height = avatar,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            Child = new AvatarImage { Source = LoadAvatar() }
        };
        composition.Children.Add(avatarBorder);

        if (Motion.Enabled)
        {
            // Мягкое «дыхание» ореола вокруг аватарки — независимо от маски
            var haloBreath = new DoubleAnimation(0.55, 0.95, TimeSpan.FromSeconds(3.6))
            {
                AutoReverse = true,
                RepeatBehavior = RepeatBehavior.Forever,
                EasingFunction = Motion.EaseInOut
            };
            Timeline.SetDesiredFrameRate(haloBreath, AmbientFrameRate);
            halo.BeginAnimation(OpacityProperty, haloBreath);

            // Едва заметное «дыхание» масштаба в такт свечению
            var breathe = new ScaleTransform(1, 1, avatar / 2, avatar / 2);
            avatarBorder.RenderTransform = breathe;
            var breatheX = new DoubleAnimation(1.0, 1.025, TimeSpan.FromSeconds(3.6))
            {
                AutoReverse = true,
                RepeatBehavior = RepeatBehavior.Forever,
                EasingFunction = Motion.EaseInOut
            };
            Timeline.SetDesiredFrameRate(breatheX, AmbientFrameRate);
            breathe.BeginAnimation(ScaleTransform.ScaleXProperty, breatheX);
            var breatheY = new DoubleAnimation(1.0, 1.025, TimeSpan.FromSeconds(3.6))
            {
                AutoReverse = true,
                RepeatBehavior = RepeatBehavior.Forever,
                EasingFunction = Motion.EaseInOut
            };
            Timeline.SetDesiredFrameRate(breatheY, AmbientFrameRate);
            breathe.BeginAnimation(ScaleTransform.ScaleYProperty, breatheY);
        }

        // Орбитальные точки — по одной на каждой орбите, холодный циан
        var points = new[] { (size * 1.0, 0.0), (size * 0.78, 2.3), (size * 0.56, 4.1) };
        foreach (var (diameter, angle) in points)
        {
            double x = size / 2 + Math.Cos(angle) * diameter / 2;
            double y = size / 2 + Math.Sin(angle) * diameter / 2;

            var dot = new Ellipse
            {
                Width = 5,
                Height = 5,
                Fill = Palette.Accent,
                Opacity = 0.7,
                HorizontalAlignment = HorizontalAlignment.Left,
                VerticalAlignment = VerticalAlignment.Top,
                Margin = new Thickness(x - 2.5, y - 2.5, 0, 0),
                Effect = Palette.Glow(0.55, 10)
            };
            composition.Children.Add(dot);
        }

        return composition;
    }

    private static BitmapImage? _avatarCache;

    /// <summary>
    /// Мягкий ореол за аватаркой: радиальный градиент от белого к прозрачному.
    /// Заменяет DropShadowEffect, который растеризовал бы изображение и лишил
    /// центр резкости.
    /// </summary>
    private static Brush HaloBrush()
    {
        var halo = new RadialGradientBrush
        {
            GradientOrigin = new Point(0.5, 0.5),
            Center = new Point(0.5, 0.5),
            RadiusX = 0.5,
            RadiusY = 0.5
        };
        halo.GradientStops.Add(new GradientStop(Color.FromArgb(0x5A, 0xFF, 0xFF, 0xFF), 0.00));
        halo.GradientStops.Add(new GradientStop(Color.FromArgb(0x2E, 0xFF, 0xFF, 0xFF), 0.45));
        halo.GradientStops.Add(new GradientStop(Color.FromArgb(0x00, 0xFF, 0xFF, 0xFF), 1.00));
        halo.Freeze();
        return halo;
    }

    /// <summary>Аватарка вшита в сборку как ресурс, с рабочего стола не читается.</summary>
    private static BitmapImage? LoadAvatar()
    {
        if (_avatarCache != null) return _avatarCache;

        try
        {
            var image = new BitmapImage();
            image.BeginInit();
            image.UriSource = new Uri("pack://application:,,,/Resources/avatar.png");
            image.CacheOption = BitmapCacheOption.OnLoad;
            image.EndInit();
            image.Freeze();
            _avatarCache = image;
            return image;
        }
        catch
        {
            return null;
        }
    }

    private Border CreateContinueCard(Resource? last)
    {
        var card = CreateGlassCard();
        card.MinHeight = 150;
        var stack = new StackPanel();

        stack.Children.Add(CreateIconBadge(""));

        stack.Children.Add(new TextBlock
        {
            Text = "Continue Creating",
            FontSize = 17,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextPrimary,
            Margin = new Thickness(0, 16, 0, 6)
        });

        stack.Children.Add(new TextBlock
        {
            Text = last != null
                ? $"Pick up where you left off — {last.Title}"
                : "Nothing in progress yet. Your last opened resource will appear here.",
            FontSize = 13,
            Foreground = last != null ? Palette.TextSecondary : Palette.TextMuted,
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 0, 0, 18)
        });

        var resume = new Button
        {
            Content = last != null ? "Resume" : "Browse catalog",
            Style = (Style)FindResource("GlassButtonSmall"),
            HorizontalAlignment = HorizontalAlignment.Left
        };
        resume.Click += (_, _) =>
        {
            if (last != null) OpenDetails(last);
            else NavigateTo("Scripts");
        };

        stack.Children.Add(resume);
        card.Child = stack;
        Motion.AttachCardInteraction(card, Palette.CardBorderHover, Palette.GlassBorder);
        return card;
    }

    private Border CreateLibraryCard(int savedCount, int downloadCount)
    {
        var card = CreateGlassCard();
        card.MinHeight = 150;
        var stack = new StackPanel();

        stack.Children.Add(CreateIconBadge(""));

        stack.Children.Add(new TextBlock
        {
            Text = "Your Library",
            FontSize = 17,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextPrimary,
            Margin = new Thickness(0, 16, 0, 6)
        });

        stack.Children.Add(new TextBlock
        {
            Text = $"{savedCount} saved · {downloadCount} downloaded",
            FontSize = 13,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(0, 0, 0, 18)
        });

        var open = new Button
        {
            Content = "Open library",
            Style = (Style)FindResource("GlassButtonSmall"),
            HorizontalAlignment = HorizontalAlignment.Left
        };
        open.Click += (_, _) => NavigateTo("Library");

        stack.Children.Add(open);
        card.Child = stack;
        Motion.AttachCardInteraction(card, Palette.CardBorderHover, Palette.GlassBorder);
        return card;
    }

    /// <summary>
    /// Быстрый доступ: три крупные рабочие плитки — Scripts, Plugins и
    /// статистика каталога. Мёртвых разделов больше нет: каждая плитка
    /// ведёт в реальный раздел либо показывает живые данные.
    /// </summary>
    private StackPanel CreateQuickAccess(int totalResources, int scriptCount, int pluginCount)
    {
        var section = new StackPanel { Margin = new Thickness(0, 24, 0, 0) };
        section.Children.Add(CreateSectionHeader(L("Quick Access")));

        var items = new (string Page, string Glyph, string Label, string Value)[]
        {
            ("Scripts", "", L("Scripts"), $"{scriptCount}"),
            ("Plugins", "", L("Plugins"), $"{pluginCount}"),
            ("Library", "", L("My Library"), $"{totalResources}")
        };

        var grid = new Grid();
        for (int i = 0; i < items.Length; i++)
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        for (int i = 0; i < items.Length; i++)
        {
            var (page, glyph, label, value) = items[i];

            var tile = CreateGlassCard();
            tile.Padding = new Thickness(18, 16, 18, 16);
            tile.Margin = new Thickness(0, 0, i < items.Length - 1 ? 14 : 0, 0);
            tile.Cursor = Cursors.Hand;

            var stack = new StackPanel();

            var topRow = new StackPanel { Orientation = Orientation.Horizontal };
            topRow.Children.Add(new TextBlock
            {
                Text = glyph,
                FontFamily = new FontFamily("Segoe MDL2 Assets"),
                FontSize = 18,
                Foreground = Palette.Accent,
                VerticalAlignment = VerticalAlignment.Center
            });
            topRow.Children.Add(new TextBlock
            {
                Text = value,
                FontSize = 18,
                FontWeight = FontWeights.SemiBold,
                Foreground = Palette.TextPrimary,
                Margin = new Thickness(10, 0, 0, 0),
                VerticalAlignment = VerticalAlignment.Center
            });
            stack.Children.Add(topRow);

            stack.Children.Add(new TextBlock
            {
                Text = label,
                FontSize = 12.5,
                Foreground = Palette.TextSecondary,
                Margin = new Thickness(0, 10, 0, 0)
            });

            tile.Child = stack;

            Motion.AttachCardInteraction(tile, Palette.CardBorderHover, Palette.GlassBorder);
            string target = page;
            tile.MouseLeftButtonUp += (_, _) => NavigateTo(target);

            Grid.SetColumn(tile, i);
            grid.Children.Add(tile);
        }

        section.Children.Add(grid);
        return section;
    }

    private Border CreateIconBadge(string glyph)
    {
        return new Border
        {
            Width = 40,
            Height = 40,
            CornerRadius = new CornerRadius(10),
            Background = Palette.Glass,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            Child = new TextBlock
            {
                Text = glyph,
                FontFamily = new FontFamily("Segoe MDL2 Assets"),
                FontSize = 16,
                Foreground = Palette.Accent,
                HorizontalAlignment = HorizontalAlignment.Center,
                VerticalAlignment = VerticalAlignment.Center
            }
        };
    }

    // ---------------------------------------------------------------- Каталог, загрузка и ошибки

    /// <summary>
    /// Загружает ресурсы, показывая индикатор загрузки вместо пустого экрана.
    /// Если источник недоступен — понятное сообщение об ошибке. Возвращает null при ошибке.
    /// </summary>
    private async Task<List<Resource>?> LoadCatalogSafeAsync()
    {
        var spinner = CreateLoadingState();
        ContentArea.Children.Add(spinner);

        try
        {
            var resources = await _catalogService.GetAllResourcesAsync();
            ContentArea.Children.Remove(spinner);
            StatusText.Text = L("Ready");
            return resources;
        }
        catch (CatalogUnavailableException)
        {
            // Автономность: недоступность сетевого источника — не ошибка для
            // пользователя. Тихо переходим на локальный каталог, который
            // всегда едет с приложением
            var local = new LocalCatalogProvider();
            try
            {
                var resources = await local.GetAllResourcesAsync();
                ContentArea.Children.Remove(spinner);
                StatusText.Text = L("Ready");
                _catalogService.SetProvider(local);
                return resources;
            }
            catch
            {
                ContentArea.Children.Remove(spinner);
                StatusText.Text = L("Catalog unavailable");
                ContentArea.Children.Add(CreateErrorState(
                    L("Cannot load the catalog"),
                    local.GetCatalogPath(),
                    null));
                return null;
            }
        }
        catch (Exception ex)
        {
            ContentArea.Children.Remove(spinner);
            StatusText.Text = L("Catalog error");
            ContentArea.Children.Add(CreateErrorState(L("Something went wrong"), ex.Message, null));
            return null;
        }
    }

    /// <summary>Аккуратный индикатор загрузки каталога (без выдуманных процентов).</summary>
    private StackPanel CreateLoadingState()
    {
        var stack = new StackPanel
        {
            Margin = new Thickness(0, 48, 0, 0),
            HorizontalAlignment = HorizontalAlignment.Center
        };

        var ring = new Ellipse
        {
            Width = 34,
            Height = 34,
            Stroke = Palette.AccentSoft,
            StrokeThickness = 2.5,
            StrokeDashArray = new DoubleCollection { 3.2, 2.2 },
            StrokeDashCap = PenLineCap.Round,
            HorizontalAlignment = HorizontalAlignment.Center,
            RenderTransformOrigin = new Point(0.5, 0.5)
        };

        if (Motion.Enabled)
        {
            var spin = new RotateTransform(0);
            ring.RenderTransform = spin;
            spin.BeginAnimation(RotateTransform.AngleProperty, new DoubleAnimation(0, 360,
                TimeSpan.FromSeconds(1.4))
            { RepeatBehavior = RepeatBehavior.Forever });
        }

        stack.Children.Add(ring);
        stack.Children.Add(new TextBlock
        {
            Text = "Loading catalog…",
            FontSize = 13,
            Foreground = Palette.TextMuted,
            HorizontalAlignment = HorizontalAlignment.Center,
            Margin = new Thickness(0, 14, 0, 0)
        });

        return stack;
    }

    private void UpdateSourceBadge()
    {
        // Версия в верхней панели берётся из сборки: после обновления
        // пользователь сразу видит новый номер без похода в настройки
        VersionBadge.Text = "v" + Services.UpdateService.CurrentVersion;
    }

    /// <summary>
    /// Статичные надписи XAML (навигация, статус) не локализуются разметкой —
    /// заполняются из словаря здесь. Вызывается в конструкторе, когда
    /// Strings уже применён из настроек.
    /// </summary>
    private void LocalizeStaticText()
    {
        NavHomeText.Text = L("Home");
        NavLibraryHeader.Text = L("LIBRARY");
        NavAllText.Text = L("All");
        NavScriptsText.Text = L("Scripts");
        NavPluginsText.Text = L("Plugins");
        NavProgramsText.Text = L("Programs");
        NavWorkspaceHeader.Text = L("WORKSPACE");
        NavMyLibraryText.Text = L("My Library");
        NavDownloadsText.Text = L("Downloads");
        NavAdminText.Text = L("Admin Panel");
        NavSettingsText.Text = L("Settings");
        StatusText.Text = L("Ready");
        AccountButton.Content = L("Sign in");
    }

    // ---------------------------------------------------------------- Уведомления

    /// <summary>
    /// Всплывающее уведомление справа внизу: появляется, держится и аккуратно исчезает.
    /// Не перекрывает контент — живёт в отдельном хосте поверх окна.
    /// </summary>
    private void ShowToast(string message, Brush? accent = null)
    {
        var toast = new Border
        {
            Background = Palette.BgElevated,
            BorderBrush = Palette.GlassBorderBright,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(12),
            Padding = new Thickness(16, 12, 16, 12),
            Margin = new Thickness(0, 0, 0, 10),
            MaxWidth = 340,
            HorizontalAlignment = HorizontalAlignment.Right,
            IsHitTestVisible = false,
            Effect = Palette.CardShadowEffect()
        };

        var panel = new StackPanel { Orientation = Orientation.Horizontal };

        panel.Children.Add(new TextBlock
        {
            Text = "",  // MDL2: Info
            FontFamily = new FontFamily("Segoe MDL2 Assets"),
            FontSize = 14,
            Foreground = accent ?? Palette.Accent,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 10, 0)
        });

        panel.Children.Add(new TextBlock
        {
            Text = message,
            FontSize = 12.5,
            Foreground = Palette.TextPrimary,
            TextWrapping = TextWrapping.Wrap,
            VerticalAlignment = VerticalAlignment.Center
        });

        toast.Child = panel;
        ToastHost.Children.Add(toast);

        if (!Motion.Enabled)
        {
            var plainTimer = new System.Windows.Threading.DispatcherTimer
            {
                Interval = TimeSpan.FromSeconds(3)
            };
            plainTimer.Tick += (_, _) =>
            {
                plainTimer.Stop();
                ToastHost.Children.Remove(toast);
            };
            plainTimer.Start();
            return;
        }

        var slide = new TranslateTransform(40, 0);
        toast.RenderTransform = slide;
        toast.Opacity = 0;

        slide.BeginAnimation(TranslateTransform.XProperty, new DoubleAnimation(40, 0,
            TimeSpan.FromMilliseconds(320))
        { EasingFunction = Motion.EaseOut });
        toast.BeginAnimation(OpacityProperty, new DoubleAnimation(0, 1,
            TimeSpan.FromMilliseconds(260))
        { EasingFunction = Motion.EaseOut });

        var timer = new System.Windows.Threading.DispatcherTimer
        {
            Interval = TimeSpan.FromSeconds(3.2)
        };
        timer.Tick += (_, _) =>
        {
            timer.Stop();

            var fadeOut = new DoubleAnimation(1, 0, TimeSpan.FromMilliseconds(300))
            {
                EasingFunction = Motion.EaseOut
            };
            fadeOut.Completed += (_, _) => ToastHost.Children.Remove(toast);
            toast.BeginAnimation(OpacityProperty, fadeOut);
        };
        timer.Start();
    }

    // ---------------------------------------------------------------- Карточки

    /// <param name="animate">Волна появления карточек; при перестройке по ходу поиска не нужна.</param>
    private Grid CreateResourceGrid(List<Resource> resources, Func<string, string?>? pathFor = null, double startDelay = 0, bool animate = true)
    {
        const double gap = 20;

        // Отрицательный правый отступ компенсирует margin последней колонки:
        // правый край сетки совпадает с заголовком страницы, а карточки во всех
        // колонках одинаковой ширины.
        var grid = new Grid { Margin = new Thickness(0, 0, -gap, 24) };

        for (int i = 0; i < 3; i++)
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        int row = 0, col = 0, index = 0;
        foreach (var resource in resources)
        {
            if (col == 0) grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });

            var card = CreateResourceCard(resource, pathFor?.Invoke(resource.Id) ?? _loadedService.GetFilePath(resource.Id));
            Grid.SetRow(card, row);
            Grid.SetColumn(card, col);
            grid.Children.Add(card);

            // Карточки «всплывают» волной, но не дольше первых двенадцати
            if (animate) Motion.Entrance(card, startDelay + Math.Min(index, 12) * 0.045);
            index++;

            if (++col >= 3) { col = 0; row++; }
        }

        return grid;
    }

    /// <summary>
    /// Карточка ресурса в сетке каталога. Общий построитель живёт в
    /// <see cref="ResourceCardView"/>: его же использует предпросмотр в
    /// админ-панели, чтобы владелец видел ровно то, что получат пользователи.
    /// </summary>
    private FrameworkElement CreateResourceCard(Resource resource, string? downloadedPath) =>
        ResourceCardView.Create(resource, downloadedPath, () => OpenDetails(resource),
            onInstall: () => OpenDetails(resource, startInstall: resource.InstallPackages.Count < 2),
            // Несколько версий: выбор в списке под кнопкой сразу ставит эту версию
            onInstallVersion: package => OpenDetails(resource.ForPackage(package), startInstall: true));

    /// <summary>
    /// Страница карточки открывается внутри основного окна — отдельным хостом
    /// поверх каталога, как форма админки. Кнопка «назад» возвращает список.
    /// </summary>
    /// <param name="startInstall">Сразу запустить установку (кнопка «Установить» при наведении на карточку).</param>
    private void OpenDetails(Resource resource, bool startInstall = false)
    {
        var detail = new ResourceDetailView(
            resource, _settings, _loadedService, _favoritesService,
            () => CloseResourceDetail(),
            _sessionService is { IsAuthenticated: true } session ? session.ApplyAuthorization : null);

        ResourceDetailHost.Children.Clear();
        ResourceDetailHost.Children.Add(detail);
        ContentScroll.Visibility = Visibility.Collapsed;
        ResourceDetailHost.Visibility = Visibility.Visible;
        ContentScroll.ScrollToTop();
        Motion.Entrance(detail, 0, 10);
        _ = ShowOtherVersionsAsync(detail, resource);
        if (startInstall)
        {
            void Start(object? sender, RoutedEventArgs e)
            {
                detail.Loaded -= Start;
                detail.StartInstall();
            }
            detail.Loaded += Start;
        }
    }

    // Каталог уже в кэше провайдера: ряд версий появляется сразу, без отдельного запроса
    private async Task ShowOtherVersionsAsync(ResourceDetailView detail, Resource resource)
    {
        try
        {
            // Публичный каталог содержит только опубликованные карточки
            var catalog = await _catalogService.GetAllResourcesAsync();
            if (ResourceDetailHost.Children.Contains(detail))
                detail.ShowOtherVersions(catalog, other => OpenDetails(other));
        }
        catch
        {
            // Без каталога переключателя версий просто нет
        }
    }

    /// <param name="rebuild">Перечитать ли каталог: статус загрузки мог измениться.</param>
    private void CloseResourceDetail(bool rebuild = true)
    {
        if (ResourceDetailHost.Visibility != Visibility.Visible) return;

        ResourceDetailHost.Children.Clear();
        ResourceDetailHost.Visibility = Visibility.Collapsed;
        ContentScroll.Visibility = Visibility.Visible;

        // Без анимированного перехода: пользователь не менял раздел.
        if (rebuild) BuildPage(GetActivePage());
    }

    // ---------------------------------------------------------------- UI-помощники

    private void AddPageHeader(string title, string description)
    {
        ContentArea.Children.Add(new TextBlock
        {
            Text = title,
            FontSize = 32,
            FontWeight = FontWeights.Light,
            Foreground = Palette.TextPrimary,
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 8, 0, 8)
        });

        ContentArea.Children.Add(new TextBlock
        {
            Text = description,
            FontSize = 13.5,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(0, 0, 0, 30)
        });
    }

    private TextBlock CreateSectionHeader(string text) => new()
    {
        Text = text,
        FontSize = 17,
        FontWeight = FontWeights.SemiBold,
        Foreground = Palette.TextPrimary,
        Margin = new Thickness(0, 12, 0, 14)
    };

    /// <summary>Стеклянная карточка-контейнер: полупрозрачная поверхность, тонкая граница.</summary>
    private Border CreateGlassCard()
    {
        return new Border
        {
            Background = Palette.CardSurface,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(14),
            Padding = new Thickness(22),
            Margin = new Thickness(0, 0, 0, 16)
        };
    }

    private Border CreateCard() => CreateGlassCard();

    private Border CreateBadge(string text, Brush? foreground = null)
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

    private StackPanel CreateEmptyState(string title, string message)
    {
        var stack = new StackPanel
        {
            Margin = new Thickness(0, 64, 0, 0),
            HorizontalAlignment = HorizontalAlignment.Center
        };

        stack.Children.Add(new TextBlock
        {
            Text = "✦",
            FontSize = 22,
            Foreground = Palette.AccentSoft,
            HorizontalAlignment = HorizontalAlignment.Center,
            Margin = new Thickness(0, 0, 0, 14)
        });

        stack.Children.Add(new TextBlock
        {
            Text = title,
            FontSize = 17,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextPrimary,
            HorizontalAlignment = HorizontalAlignment.Center,
            Margin = new Thickness(0, 0, 0, 8)
        });

        stack.Children.Add(new TextBlock
        {
            Text = message,
            FontSize = 13.5,
            Foreground = Palette.TextMuted,
            HorizontalAlignment = HorizontalAlignment.Center,
            TextAlignment = TextAlignment.Center,
            MaxWidth = 460,
            TextWrapping = TextWrapping.Wrap
        });

        Motion.Entrance(stack, 0.05);
        return stack;
    }

    private Border CreateErrorState(string title, string message, string? hint)
    {
        var card = new Border
        {
            Background = Palette.CardSurface,
            BorderBrush = Palette.Danger,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(14),
            Padding = new Thickness(24),
            Margin = new Thickness(0, 24, 0, 0),
            MaxWidth = 620,
            HorizontalAlignment = HorizontalAlignment.Left
        };

        var stack = new StackPanel();

        var header = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 0, 0, 8) };
        header.Children.Add(new TextBlock
        {
            Text = "",
            FontFamily = new FontFamily("Segoe MDL2 Assets"),
            FontSize = 15,
            Foreground = Palette.Danger,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 8, 0)
        });
        header.Children.Add(new TextBlock
        {
            Text = title,
            FontSize = 16,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextPrimary,
            VerticalAlignment = VerticalAlignment.Center
        });
        stack.Children.Add(header);

        stack.Children.Add(new TextBlock
        {
            Text = message,
            FontSize = 13,
            Foreground = Palette.TextSecondary,
            TextWrapping = TextWrapping.Wrap
        });

        if (hint != null)
        {
            stack.Children.Add(new TextBlock
            {
                Text = hint,
                FontSize = 12.5,
                Foreground = Palette.TextMuted,
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 12, 0, 0)
            });
        }

        card.Child = stack;
        Motion.Entrance(card, 0.05);
        return card;
    }
}

using System.Diagnostics;
using System.IO;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Threading;
using EditorHelper.Services;
using EditorHelper.Ui;
using static EditorHelper.Ui.Strings;
using EditorHelper.Views;

namespace EditorHelper;

/// <summary>
/// Раздел обновлений в Settings.
///
/// Канал обновлений решает сервер, а не клиент: бета-переключатель активен
/// только когда сервер подтвердил право аккаунта (BetaAllowed в ответе
/// /api/v1/updates/check). Пользователь без разрешения не видит ни
/// бета-версий, ни их описаний — и не может включить бету локальной
/// настройкой, потому что сервер просто не отдаст бета-метаданные.
///
/// Проверка и загрузка не блокируют интерфейс. Установка — SFX-дистрибутив
/// поверх закрытого приложения: установщик сам закрывает его (по процессу и
/// пути установки), ставит файлы и запускает приложение заново.
/// </summary>
public partial class MainWindow
{
    private UpdateRelease? _pendingUpdate;
    private CancellationTokenSource? _updateCts;
    private bool _updateBusy;
    private bool _betaAllowed;

    // ------------------------------------------------------------ Автопроверка

    private static readonly TimeSpan UpdateCheckInterval = TimeSpan.FromMinutes(60);

    private DispatcherTimer? _updateTimer;
    private bool _updateDialogOpen;

    /// <summary>
    /// Запускает автоматическую проверку обновлений: первая — сразу после
    /// старта (в фоне, интерфейс не блокируется), далее — каждый час.
    /// Вызывается из конструктора окна только при работе с сервером:
    /// локальный каталог не имеет источника обновлений.
    /// </summary>
    private void StartUpdateWatch()
    {
        if (_updateTimer != null) return;

        // Первая проверка — сразу, но восстановление сессии ещё идёт параллельно
        // (RestoreAccountAsync из конструктора): дождаться его, иначе сессия
        // не восстановлена и проверка обновлений тихо уйдёт без авторизации
        _ = CheckForUpdateOfferAsync(waitForSession: true);

        _updateTimer = new DispatcherTimer(DispatcherPriority.Background)
        {
            Interval = UpdateCheckInterval
        };
        _updateTimer.Tick += async (_, _) => await CheckForUpdateOfferAsync();
        _updateTimer.Start();
    }

    private void StopUpdateWatch()
    {
        _updateTimer?.Stop();
        _updateTimer = null;
    }

    /// <summary>
    /// Тихая периодическая проверка: при новой версии показывает модальное
    /// окно предложения. Версия, отложенная кнопкой «Позже» в этом сеансе,
    /// повторно не предлагается до перезапуска приложения.
    /// </summary>
    private async Task CheckForUpdateOfferAsync(bool waitForSession = false)
    {
        if (waitForSession)
        {
            // Восстановление сессии идёт параллельно старту: без токена
            // сервер ответит 401, и первая проверка потеряется. Ждём
            // недолго — если вход так и не восстановился, проверка уйдёт
            // тихо, как и раньше
            for (int waited = 0; waited < 50 && _sessionService is not { IsAuthenticated: true }; waited++)
                await Task.Delay(100);
        }

        var service = CreateUpdateService();
        if (service == null) return;

        try
        {
            // Канал всегда «beta»: сервер отдаёт бету только аккаунтам с доступом, остальным stable
            var result = await service.CheckAsync(requestBetaChannel: true, CancellationToken.None);
            var candidate = result.Candidate;

            if (candidate == null ||
                !UpdateService.IsNewer(candidate.Version, UpdateService.CurrentVersion) ||
                _updateDialogOpen)
                return;

            // Только UI-поток: первая проверка идёт параллельно старту окна,
            // поэтому при необходимости ждём загрузки, а не отказываемся —
            // иначе мгновенный ответ сети потерял бы окно до следующего часа
            await Dispatcher.InvokeAsync(async () =>
            {
                while (!IsLoaded)
                {
                    await Task.Delay(200);
                    if (!IsAlive()) return;
                }
                if (_updateBusy) return;

                if (_updateDialogOpen) return;
                _updateDialogOpen = true;
                bool? accepted;
                try
                {
                    var dialog = new UpdateDialog(candidate, service) { Owner = this };
                    accepted = dialog.ShowDialog();
                }
                finally { _updateDialogOpen = false; }

                // Обновление обязательно: окно закрыли без установки, значит закрываем
                // и приложение. При следующем запуске окно появится снова
                if (accepted != true) Application.Current.Shutdown();
            });

            bool IsAlive() => IsLoaded || _updateTimer != null;
        }
        catch
        {
            // Фоновая проверка молчит: недоступность сервера или GitHub —
            // не событие для пользователя, ручная проверка покажет причину
        }
    }

    private UpdateService? CreateUpdateService() =>
        _sessionService is { IsAuthenticated: true } authed
            ? new UpdateService(authed.BaseUrl, authed)
            : null;

    /// <summary>Строит блок обновлений: состояние, заметки и действия.</summary>
    private StackPanel BuildUpdateSection()
    {
        var stack = new StackPanel();

        // Ссылка на страницу релиза заполняется результатом проверки;
        // объявлена первой, потому что кнопка-ссылка захватывает её замыканием
        string releasePageUrl = "";

        var service = CreateUpdateService();

        if (service == null)
        {
            stack.Children.Add(new TextBlock
            {
                Text = L("Updates are checked through the catalog server. Sign in to check and install updates."),
                FontSize = 12.5,
                Foreground = Palette.TextSecondary,
                TextWrapping = TextWrapping.Wrap
            });
            return stack;
        }

        // Статус: версии и результат последней проверки
        var statusCard = new Border
        {
            Background = Palette.Glass,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(10),
            Padding = new Thickness(14, 12, 14, 12),
            Margin = new Thickness(0, 0, 0, 12)
        };
        var statusPanel = new StackPanel();
        statusPanel.Children.Add(new TextBlock
        {
            Text = L("Current version: {0}", UpdateService.CurrentVersion),
            FontSize = 12.5,
            Foreground = Palette.TextSecondary
        });
        var statusText = new TextBlock
        {
            Text = L("No check has been run in this session."),
            FontSize = 12,
            Foreground = Palette.TextMuted,
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 6, 0, 0)
        };
        statusPanel.Children.Add(statusText);
        statusCard.Child = statusPanel;
        stack.Children.Add(statusCard);

        // Бета-канал не выбирается: доступ включает администратор, и тогда бета проверяется всегда
        var betaHint = new TextBlock
        {
            Text = L("Beta channel is closed: access is granted by the administrator."),
            FontSize = 11,
            Foreground = Palette.TextMuted,
            Margin = new Thickness(0, 0, 0, 14)
        };
        stack.Children.Add(betaHint);


        // Заметки релиза: показываются, когда найдено обновление
        var notesCard = new Border
        {
            Background = Palette.CardSurface,
            BorderBrush = Palette.CardBorderRest,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(10),
            Padding = new Thickness(14, 12, 14, 12),
            Margin = new Thickness(0, 0, 0, 12),
            Visibility = Visibility.Collapsed
        };
        var notesPanel = new StackPanel();
        notesPanel.Children.Add(new TextBlock
        {
            Text = L("What's new"),
            FontSize = 13,
            FontWeight = FontWeights.SemiBold,
            Foreground = Palette.TextPrimary,
            Margin = new Thickness(0, 0, 0, 8)
        });
        var notesText = new TextBlock
        {
            FontSize = 12.5,
            Foreground = Palette.TextSecondary,
            TextWrapping = TextWrapping.Wrap,
            MaxHeight = 220
        };
        notesPanel.Children.Add(notesText);

        var releaseLink = new Button
        {
            Content = L("Open release page"),
            Style = (Style)FindResource("GlassButtonSmall"),
            Margin = new Thickness(0, 10, 0, 0),
            HorizontalAlignment = HorizontalAlignment.Left
        };
        releaseLink.Click += (_, _) => OpenInBrowser(releasePageUrl);
        notesPanel.Children.Add(releaseLink);
        notesCard.Child = notesPanel;
        stack.Children.Add(notesCard);

        // Прогресс: честный индикатор по фактическим байтам
        var progressCard = new Border
        {
            Background = Palette.Glass,
            BorderBrush = Palette.GlassBorder,
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(10),
            Padding = new Thickness(14, 12, 14, 12),
            Margin = new Thickness(0, 0, 0, 12),
            Visibility = Visibility.Collapsed
        };
        var progressPanel = new StackPanel();
        var progressText = new TextBlock
        {
            Text = L("Downloading update…"),
            FontSize = 12,
            Foreground = Palette.TextSecondary,
            Margin = new Thickness(0, 0, 0, 8)
        };
        progressPanel.Children.Add(progressText);

        var progressTrack = new Border
        {
            Height = 4,
            Background = Palette.GlassBorder,
            CornerRadius = new CornerRadius(2),
            ClipToBounds = true
        };
        var progressFill = new Border
        {
            Width = 0,
            Background = Palette.AccentGradient(),
            CornerRadius = new CornerRadius(2),
            HorizontalAlignment = HorizontalAlignment.Left
        };
        progressTrack.Child = progressFill;
        progressPanel.Children.Add(progressTrack);
        progressCard.Child = progressPanel;
        stack.Children.Add(progressCard);

        // Действия. Кнопки объявлены до обработчиков: локальные функции ниже
        // ссылаются на них, и использование до объявления для локальной
        // переменной — ошибка компиляции
        var actions = new StackPanel { Orientation = Orientation.Horizontal };

        var checkButton = new Button
        {
            Content = L("Check for updates"),
            Style = (Style)FindResource("PrimaryButton"),
            Margin = new Thickness(0, 0, 12, 0)
        };

        var updateButton = new Button
        {
            Content = L("Update now"),
            Style = (Style)FindResource("GlassButton"),
            Visibility = Visibility.Collapsed
        };

        // Возврат на Stable: показывается, если установлена бета и права нет
        var downgradeButton = new Button
        {
            Content = L("Return to the stable version"),
            Style = (Style)FindResource("GlassButton"),
            Visibility = Visibility.Collapsed,
            Margin = new Thickness(0, 12, 0, 0)
        };

        checkButton.Click += async (_, _) => await CheckForUpdatesAsync();
        actions.Children.Add(checkButton);
        updateButton.Click += async (_, _) => await InstallUpdateAsync();
        actions.Children.Add(updateButton);

        downgradeButton.Click += async (_, _) => await InstallUpdateAsync();
        stack.Children.Add(downgradeButton);

        // Первая проверка — тихая, в фоне
        _ = QuietCheckAsync();

        return stack;

        // ------------------------------------------------------- локальные функции

        async Task QuietCheckAsync()
        {
            try
            {
                var result = await service.CheckAsync(requestBetaChannel: true, CancellationToken.None);
                ShowUpdateResult(result);
            }
            catch
            {
                // Тихая проверка не должна пугать: ручная покажет причину
            }
        }

        async Task CheckForUpdatesAsync()
        {
            if (_updateBusy) return;

            _updateBusy = true;
            checkButton.IsEnabled = false;
            statusText.Text = L("Checking for updates…");

            try
            {
                var result = await service.CheckAsync(requestBetaChannel: true, CancellationToken.None);
                ShowUpdateResult(result);
            }
            catch (Exception ex)
            {
                statusText.Text = L("Could not check for updates: ") + ex.Message;
                notesCard.Visibility = Visibility.Collapsed;
                updateButton.Visibility = Visibility.Collapsed;
            }
            finally
            {
                _updateBusy = false;
                checkButton.IsEnabled = true;
            }
        }

        void ShowUpdateResult(UpdateService.UpdateCheck result)
        {
            // Право на бету пришло с сервера: с ним бета проверяется всегда
            _betaAllowed = result.BetaAllowed;
            betaHint.Text = _betaAllowed
                ? L("Beta channel is on: access granted by the administrator.")
                : L("Beta channel is closed: access is granted by the administrator.");

            _pendingUpdate = null;
            releasePageUrl = "";

            // Тестеру предлагается более новая из беты и stable, остальным только stable
            var candidate = result.Candidate;

            if (candidate != null && UpdateService.IsNewer(candidate.Version, UpdateService.CurrentVersion))
            {
                _pendingUpdate = candidate;
                releasePageUrl = candidate.HtmlUrl;
                statusText.Text = L("Version {0} is available", candidate.Version) +
                    (candidate.Prerelease ? " (предрелиз)" : "") +
                    $" — установлена {UpdateService.CurrentVersion}.";

                notesText.Text = string.IsNullOrWhiteSpace(candidate.Notes)
                    ? L("No release notes attached to this release.")
                    : candidate.Notes;
                notesCard.Visibility = Visibility.Visible;
                updateButton.Visibility = Visibility.Visible;
                updateButton.Content = L("Update now");
            }
            else
            {
                // Установлена бета, а права уже нет: предлагаем вернуться на
                // стабильную версию, если она новее установленной
                var onBeta = CurrentIsBeta();
                var stableNewer = result.Stable != null &&
                    UpdateService.IsNewer(result.Stable.Version, UpdateService.CurrentVersion);

                if (onBeta && stableNewer && result.Stable != null)
                {
                    _pendingUpdate = result.Stable;
                    releasePageUrl = result.Stable.HtmlUrl;
                    statusText.Text = L("Beta access revoked. Stable version {0} is available — {1} (beta) is installed.", result.Stable.Version, UpdateService.CurrentVersion);
                    notesText.Text = result.Stable.Notes;
                    notesCard.Visibility = Visibility.Visible;
                    updateButton.Visibility = Visibility.Collapsed;
                    downgradeButton.Visibility = Visibility.Visible;
                }
                else if (onBeta && !_betaAllowed)
                {
                    statusText.Text = L("Beta channel access revoked. Version {0} (beta) is installed. A newer stable version will be offered here once it ships.", UpdateService.CurrentVersion);
                    notesCard.Visibility = Visibility.Collapsed;
                    updateButton.Visibility = Visibility.Collapsed;
                    downgradeButton.Visibility = Visibility.Collapsed;
                }
                else
                {
                    statusText.Text = L("No updates — version {0} is current.", UpdateService.CurrentVersion) +
                        (_betaAllowed ? " " + L("(Beta channel is on.)") : "");
                    notesCard.Visibility = Visibility.Collapsed;
                    updateButton.Visibility = Visibility.Collapsed;
                    downgradeButton.Visibility = Visibility.Collapsed;
                }
            }
        }

        /// <summary>
        /// Установленная версия — бета: суффикс -beta.N в номере версии
        /// сборки. Определяется по локальному номеру, страницы GitHub не нужно.
        /// </summary>
        static bool CurrentIsBeta() => UpdateService.CurrentVersion.Contains("-beta", StringComparison.OrdinalIgnoreCase);

        async Task InstallUpdateAsync()
        {
            if (_updateBusy || _pendingUpdate == null) return;

            var release = _pendingUpdate;
            _updateBusy = true;
            updateButton.IsEnabled = false;
            downgradeButton.IsEnabled = false;
            checkButton.IsEnabled = false;
            progressCard.Visibility = Visibility.Visible;
            progressFill.Width = 0;
            progressText.Text = L("Downloading update…");

            _updateCts = new CancellationTokenSource();

            var progress = new Progress<UpdateProgress>(p =>
            {
                progressFill.Width = p.TotalBytes > 0
                    ? progressTrack.ActualWidth * p.ReceivedBytes / p.TotalBytes
                    : 0;
                progressText.Text = p.TotalBytes > 0
                    ? L("Downloading… {0} of {1}", Format.FileSize(p.ReceivedBytes), Format.FileSize(p.TotalBytes))
                    : L("Downloading… {0}", Format.FileSize(p.ReceivedBytes));
            });

            try
            {
                var destination = Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                    "EditorHelper", "updates");
                Directory.CreateDirectory(destination);

                var installerPath = await service.DownloadInstallerAsync(
                    release, destination, progress, _updateCts.Token);

                progressText.Text = L("Update downloaded and verified. Starting the installer…");
                StatusText.Text = L("Installing update {0}…", release.Version);

                // Установщик закрывает приложение сам (Inno: CloseApplications)
                await Task.Delay(400);

                // Установщик в режиме --update ждёт нашего выхода, ставит версию и запускает её
                UpdateLauncher.Launch(installerPath);
                Application.Current.Shutdown();
            }
            catch (OperationCanceledException)
            {
                progressText.Text = L("Download canceled.");
                ShowToast(L("Update download canceled"), Palette.Secondary);
                ResetUpdateUi();
            }
            catch (InvalidDataException ex)
            {
                progressText.Text = ex.Message;
                ShowToast(L("Update rejected: file integrity not confirmed"), Palette.Secondary);
                ResetUpdateUi();
            }
            catch (Exception ex)
            {
                progressText.Text = L("Could not download the update: ") + ex.Message;
                ShowToast(L("Update error: ") + ex.Message, Palette.Secondary);
                ResetUpdateUi();
            }

            void ResetUpdateUi()
            {
                _updateBusy = false;
                _updateCts?.Dispose();
                _updateCts = null;
                updateButton.IsEnabled = true;
                downgradeButton.IsEnabled = true;
                checkButton.IsEnabled = true;
                progressCard.Visibility = Visibility.Collapsed;
            }
        }
    }

    private static void OpenInBrowser(string url)
    {
        if (!UpdateLauncher.IsSafeWebUrl(url)) return;
        try
        {
            Process.Start(new ProcessStartInfo { FileName = url, UseShellExecute = true });
        }
        catch
        {
            // Браузер не открылся: адрес виден в подсказке кнопки
        }
    }
}

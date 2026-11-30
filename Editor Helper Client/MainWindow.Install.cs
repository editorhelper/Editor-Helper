using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Shell;
using System.Windows.Threading;
using EditorHelper.Models;
using EditorHelper.Services.Install;
using EditorHelper.Ui;
using EditorHelper.Views;

namespace EditorHelper;

/// <summary>
/// Установки в фоне: менеджер задач приложения, диалоги поверх главного окна, уведомления
/// Windows, прогресс на кнопке панели задач и защита от закрытия во время установки.
/// </summary>
public partial class MainWindow : IInstallInteraction
{
    private InstallManager _installs = null!;
    private TrayNotifier? _tray;
    private bool _closeConfirmed;

    private void InitInstalls()
    {
        _installs = new InstallManager(context: new DispatcherSynchronizationContext(Dispatcher)) { Interaction = this };
        InstallManager.Current = _installs;
        _installs.JobChanged += _ => UpdateBackgroundIndicators();
        _installs.JobFinished += OnInstallFinished;
        _installs.ActionRequired += OnInstallNeedsUser;

        // Ненужные установщики убираются при запуске, ещё раз через несколько минут (установщик
        // обновления, который нас запустил, к этому времени отпустит свой файл) и потом раз в
        // несколько часов, если приложение не закрывают сутками; работа с диском — в фоне
        SweepInstallCache();
        var sweep = new DispatcherTimer(DispatcherPriority.Background, Dispatcher) { Interval = TimeSpan.FromMinutes(11) };
        sweep.Tick += (_, _) =>
        {
            sweep.Interval = TimeSpan.FromHours(6);
            SweepInstallCache();
        };
        sweep.Start();

        _tray = new TrayNotifier(BringToFront);
        TaskbarItemInfo = new TaskbarItemInfo();

        // Пользователь вернулся в окно: значок в трее больше не нужен, если ничего не идёт
        Activated += (_, _) =>
        {
            StopFlash();
            if (!_installs.HasActiveJobs) _tray?.Hide();
        };
    }

    private void SweepInstallCache()
    {
        var installs = _installs;
        _ = Task.Run(() =>
        {
            try { installs.SweepCache(); }
            catch { /* уборка не должна мешать работе */ }
        });
    }

    /// <summary>Пользователь сейчас не смотрит на приложение: окно свёрнуто или в фоне.</summary>
    private bool UserAway => WindowState == WindowState.Minimized || !IsActive;

    // ---------------------------------------------------------------- Индикаторы

    private void UpdateBackgroundIndicators()
    {
        var active = _installs.ActiveJobs;
        var bar = TaskbarItemInfo;

        if (active.Count == 0)
        {
            if (bar != null) bar.ProgressState = TaskbarItemProgressState.None;
            if (_tray != null) _tray.Tooltip = "Editor Helper";
            return;
        }

        // Пока что-то идёт — значок в трее: из него можно вернуться в приложение
        _tray?.Show();

        if (bar != null)
        {
            if (active.Any(j => j.WaitingForUser))
            {
                bar.ProgressState = TaskbarItemProgressState.Paused;
            }
            else if (active.Any(j => j.Status.Percent == null))
            {
                bar.ProgressState = TaskbarItemProgressState.Indeterminate;
            }
            else
            {
                bar.ProgressState = TaskbarItemProgressState.Normal;
                bar.ProgressValue = active.Average(j => j.Status.Percent ?? 0) / 100;
            }
        }

        if (_tray != null)
        {
            var first = active[0];
            _tray.Tooltip = active.Count == 1
                ? $"{first.Resource.Title}: {first.Status.Text}"
                : $"Editor Helper: задач в работе — {active.Count}";
        }
    }

    // ---------------------------------------------------------------- Уведомления

    /// <summary>Тексты уведомлений о завершении. Null — уведомлять не о чем (отмена).</summary>
    internal static (string Text, TrayNotifier.Kind Kind)? FinishedMessage(InstallJob job)
    {
        if (job.Status.Stage == InstallStage.Cancelled) return null;
        var ok = job.Outcome?.Installed == true;
        return job.Kind switch
        {
            // «Установлено» приходит только после реальной проверки программы (PackageInstaller)
            InstallJobKind.Package when ok => ("Установка успешно завершена. Программа готова к использованию.", TrayNotifier.Kind.Info),
            InstallJobKind.Package => ("Ошибка установки: " + (job.Outcome?.Message ?? job.Status.Text), TrayNotifier.Kind.Error),
            _ when ok => ("Файл скачан. Откройте карточку, чтобы установить.", TrayNotifier.Kind.Info),
            _ => ("Ошибка скачивания: " + (job.Outcome?.Message ?? job.Status.Text), TrayNotifier.Kind.Error)
        };
    }

    private void OnInstallFinished(InstallJob job)
    {
        UpdateBackgroundIndicators();
        if (FinishedMessage(job) is not { } message) return;

        if (UserAway)
        {
            var shown = _tray?.Notify(job.Resource.Title, message.Text, message.Kind, () => BringToFront(job.Resource)) == true;
            if (!shown) Flash();
        }
        else
        {
            // Окно перед глазами: системное уведомление не нужно, хватит сообщения в приложении
            if (!IsDetailOpenFor(job.ResourceId))
                ShowToast($"{job.Resource.Title}: {message.Text}", message.Kind == TrayNotifier.Kind.Error ? Palette.Danger : Palette.Accent);
            if (!_installs.HasActiveJobs) _tray?.Hide();
        }
    }

    private void OnInstallNeedsUser(InstallJob job)
    {
        if (!UserAway) return;
        _tray?.Notify(job.Resource.Title, "Нужно ваше решение в Editor Helper.", TrayNotifier.Kind.Warning, () => BringToFront(job.Resource));
        Flash();
    }

    private bool IsDetailOpenFor(string resourceId) =>
        ResourceDetailHost.Visibility == Visibility.Visible &&
        ResourceDetailHost.Children.OfType<ResourceDetailView>().Any(v => string.Equals(v.ResourceId, resourceId, StringComparison.OrdinalIgnoreCase));

    /// <summary>Вернуть окно (клик по значку или уведомлению — действие пользователя, активация уместна).</summary>
    private void BringToFront()
    {
        if (WindowState == WindowState.Minimized) WindowState = WindowState.Normal;
        Show();
        Activate();
    }

    private void BringToFront(Resource resource)
    {
        BringToFront();
        if (IsDetailOpenFor(resource.Id)) return;
        // Задача версии: открывается карточка программы с этой версией
        var page = ResourceDetailHost.Visibility == Visibility.Visible
            ? ResourceDetailHost.Children.OfType<ResourceDetailView>().FirstOrDefault(v => v.CardId == resource.Card.Id)
            : null;
        if (page != null && resource.Package != null) page.SelectPackage(page.PackageById(resource.Package.Id) ?? resource.Package);
        else OpenDetails(resource);
    }

    // ---------------------------------------------------------------- Диалоги установки

    public async Task<string?> ChooseInstallerAsync(InstallJob job, IReadOnlyList<string> candidates, string root)
    {
        await WaitUntilShownAsync();
        var dialog = new InstallerChoiceDialog(candidates, root) { Owner = this };
        return dialog.ShowDialog() == true ? dialog.Selected : null;
    }

    public async Task<bool> ConfirmLaunchAsync(InstallJob job, LaunchRequest request)
    {
        await WaitUntilShownAsync();
        // Спрашиваем только про установщик с испорченной подписью: обычный запускается сам
        var dialog = new ConfirmDialog("Подпись установщика недействительна",
            $"«{request.DisplayName}» для «{job.Resource.Title}» подписан, но подпись не сходится с файлом.",
            LaunchHint(request.Signature), "Запустить всё равно") { Owner = this };
        return dialog.ShowDialog() == true;
    }

    internal static string LaunchHint(SignatureInfo signature) => signature.State switch
    {
        SignatureState.Trusted => $"Издатель: {signature.Publisher ?? "подписан"} (подпись проверена Windows).",
        SignatureState.Unsigned => "⚠ Установщик не подписан, издатель неизвестен. Запускайте, только если доверяете источнику.",
        _ => "⚠ Цифровая подпись установщика недействительна. Файл мог быть изменён: запускайте, только если уверены в источнике."
    };

    /// <summary>
    /// Диалог поверх свёрнутого окна не виден: ждём, пока пользователь вернётся
    /// (по уведомлению, значку или панели задач), и только тогда спрашиваем.
    /// </summary>
    private Task WaitUntilShownAsync()
    {
        if (WindowState != WindowState.Minimized) return Task.CompletedTask;
        var shown = new TaskCompletionSource();
        void OnState(object? s, EventArgs e)
        {
            if (WindowState == WindowState.Minimized) return;
            StateChanged -= OnState;
            shown.TrySetResult();
        }
        StateChanged += OnState;
        return shown.Task;
    }

    // ---------------------------------------------------------------- Закрытие

    protected override void OnClosing(CancelEventArgs e)
    {
        if (!_closeConfirmed && _installs.HasActiveJobs)
        {
            e.Cancel = true;
            var active = _installs.ActiveJobs;
            var names = string.Join(", ", active.Take(3).Select(j => $"«{j.Resource.Title}»")) + (active.Count > 3 ? " и другие" : "");
            var waiting = active.Any(j => j.Status.Stage == InstallStage.Waiting);
            var dialog = new ConfirmDialog("Идёт установка",
                $"Сейчас выполняется: {names}. Если закрыть Editor Helper, операция прервётся." +
                (waiting ? " Уже запущенный установщик Windows продолжит работу, но проверить результат приложение не сможет." : "") +
                " Скачанные файлы сохранятся: повторная установка продолжит с места остановки.",
                "Можно свернуть приложение: работа продолжится в фоне, а по завершении придёт уведомление Windows.",
                "Закрыть и прервать", alternativeLabel: "Свернуть", cancelLabel: "Остаться") { Owner = this };

            var close = dialog.ShowDialog() == true;
            if (dialog.AlternativeChosen) WindowState = WindowState.Minimized;
            else if (close)
            {
                _closeConfirmed = true;
                Dispatcher.BeginInvoke(Close);
            }
            return;
        }
        base.OnClosing(e);
    }

    private void ShutdownInstalls()
    {
        // Выход из приложения (в том числе при обновлении): задачи отменяются, скачанное остаётся
        _installs?.CancelAll(TimeSpan.FromSeconds(2));
        _tray?.Dispose();
        _tray = null;
    }

    // ---------------------------------------------------------------- Мигание кнопки на панели задач

    private void Flash()
    {
        var info = new FLASHWINFO
        {
            cbSize = (uint)Marshal.SizeOf<FLASHWINFO>(),
            hwnd = new System.Windows.Interop.WindowInteropHelper(this).Handle,
            dwFlags = 0x2 | 0xC, // FLASHW_TRAY | FLASHW_TIMERNOFG: до возвращения в окно
            uCount = 5
        };
        if (info.hwnd != IntPtr.Zero) FlashWindowEx(ref info);
    }

    private void StopFlash()
    {
        var info = new FLASHWINFO
        {
            cbSize = (uint)Marshal.SizeOf<FLASHWINFO>(),
            hwnd = new System.Windows.Interop.WindowInteropHelper(this).Handle,
            dwFlags = 0 // FLASHW_STOP
        };
        if (info.hwnd != IntPtr.Zero) FlashWindowEx(ref info);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FLASHWINFO { public uint cbSize; public IntPtr hwnd; public uint dwFlags; public uint uCount; public uint dwTimeout; }

    [DllImport("user32.dll")]
    private static extern bool FlashWindowEx(ref FLASHWINFO info);
}

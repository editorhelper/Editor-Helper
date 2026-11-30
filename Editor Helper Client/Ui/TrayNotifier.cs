using System.Runtime.InteropServices;
using System.Windows.Interop;

namespace EditorHelper.Ui;

/// <summary>
/// Нативные уведомления Windows через значок в области уведомлений (Shell_NotifyIcon).
/// В Windows 10/11 такие сообщения показываются как обычные уведомления Windows: попадают
/// в центр уведомлений, учитывают «Не беспокоить» и отключение уведомлений в параметрах.
/// Значок один и появляется только когда нужен (идёт задача или есть непрочитанное
/// уведомление); <see cref="Hide"/> убирает его. Если API недоступно, методы ничего не делают.
/// </summary>
public sealed class TrayNotifier : IDisposable
{
    public enum Kind { Info, Warning, Error }

    private const int WM_APP = 0x8000;
    private const int CallbackMessage = WM_APP + 0x42;
    private const int NIM_ADD = 0, NIM_MODIFY = 1, NIM_DELETE = 2, NIM_SETVERSION = 4;
    private const int NIF_MESSAGE = 0x1, NIF_ICON = 0x2, NIF_TIP = 0x4, NIF_INFO = 0x10, NIF_SHOWTIP = 0x80;
    private const int NIIF_INFO = 0x1, NIIF_WARNING = 0x2, NIIF_ERROR = 0x3, NIIF_USER = 0x4, NIIF_LARGE_ICON = 0x20, NIIF_RESPECT_QUIET_TIME = 0x80;
    private const int NOTIFYICON_VERSION_4 = 4;
    private const int NIN_SELECT = 0x400, NIN_KEYSELECT = 0x401, NIN_BALLOONUSERCLICK = 0x405, WM_LBUTTONUP = 0x202;

    private readonly HwndSource? _window;
    private readonly IntPtr _smallIcon, _largeIcon;
    private readonly int _taskbarCreated;
    private readonly Action _onIconClick;
    private bool _visible;
    private string _tip = "Editor Helper";
    private Action? _onNotificationClick;

    /// <param name="onIconClick">Клик по значку: обычно — показать окно приложения.</param>
    public TrayNotifier(Action onIconClick)
    {
        _onIconClick = onIconClick;
        try
        {
            // Невидимое окно для сообщений от значка (не message-only: ему нужен широковещательный TaskbarCreated)
            _window = new HwndSource(new HwndSourceParameters("EditorHelperTray") { Width = 0, Height = 0, WindowStyle = 0 });
            _window.AddHook(Hook);
            _taskbarCreated = RegisterWindowMessage("TaskbarCreated");
            var exe = Environment.ProcessPath ?? "";
            ExtractIconEx(exe, 0, out _largeIcon, out _smallIcon, 1);
        }
        catch
        {
            _window = null; // нет оболочки Windows (тесты, серверная ОС без Explorer)
        }
    }

    public bool IsAvailable => _window != null;

    /// <summary>Подсказка значка, например «Editor Helper — установка 35%».</summary>
    public string Tooltip
    {
        get => _tip;
        set
        {
            _tip = string.IsNullOrWhiteSpace(value) ? "Editor Helper" : value;
            if (_visible) Modify(NIF_TIP | NIF_SHOWTIP);
        }
    }

    /// <summary>Показать значок (идёт фоновая задача).</summary>
    public void Show()
    {
        if (_window == null || _visible) return;
        var data = Data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        if (!Shell_NotifyIcon(NIM_ADD, ref data)) return;
        data.uTimeoutOrVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIcon(NIM_SETVERSION, ref data);
        _visible = true;
    }

    /// <summary>Убрать значок (задач нет, пользователь вернулся в приложение).</summary>
    public void Hide()
    {
        if (_window == null || !_visible) return;
        var data = Data(0);
        Shell_NotifyIcon(NIM_DELETE, ref data);
        _visible = false;
        _onNotificationClick = null;
    }

    /// <summary>
    /// Уведомление Windows. onClick — действие при нажатии на уведомление (открыть карточку).
    /// Возвращает false, если система уведомление не приняла.
    /// </summary>
    public bool Notify(string title, string text, Kind kind = Kind.Info, Action? onClick = null)
    {
        if (_window == null) return false;
        Show();
        if (!_visible) return false;

        var data = Data(NIF_INFO);
        data.szInfoTitle = Trim(title, 63);
        data.szInfo = Trim(text, 255);
        var flags = NIIF_RESPECT_QUIET_TIME | kind switch
        {
            Kind.Error => NIIF_ERROR,
            Kind.Warning => NIIF_WARNING,
            _ => _largeIcon != IntPtr.Zero ? NIIF_USER | NIIF_LARGE_ICON : NIIF_INFO
        };
        data.dwInfoFlags = flags;
        if (kind == Kind.Info && _largeIcon != IntPtr.Zero) data.hBalloonIcon = _largeIcon;
        _onNotificationClick = onClick;
        return Shell_NotifyIcon(NIM_MODIFY, ref data);
    }

    private IntPtr Hook(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
        if (msg == _taskbarCreated && _visible)
        {
            // Проводник перезапустился: значок нужно добавить заново
            _visible = false;
            Show();
            return IntPtr.Zero;
        }
        if (msg != CallbackMessage) return IntPtr.Zero;

        switch ((int)(lParam.ToInt64() & 0xFFFF))
        {
            case NIN_BALLOONUSERCLICK:
                var click = _onNotificationClick;
                _onNotificationClick = null;
                (click ?? _onIconClick)();
                handled = true;
                break;
            case NIN_SELECT:
            case NIN_KEYSELECT:
            case WM_LBUTTONUP:
                _onIconClick();
                handled = true;
                break;
        }
        return IntPtr.Zero;
    }

    private void Modify(int flags)
    {
        var data = Data(flags);
        Shell_NotifyIcon(NIM_MODIFY, ref data);
    }

    private NOTIFYICONDATA Data(int flags) => new()
    {
        cbSize = Marshal.SizeOf<NOTIFYICONDATA>(),
        hWnd = _window?.Handle ?? IntPtr.Zero,
        uID = 1,
        uFlags = flags,
        uCallbackMessage = CallbackMessage,
        hIcon = _smallIcon,
        szTip = Trim(_tip, 127),
        szInfo = "",
        szInfoTitle = ""
    };

    private static string Trim(string text, int max) => text.Length <= max ? text : text[..(max - 1)] + "…";

    public void Dispose()
    {
        Hide();
        _window?.Dispose();
        if (_smallIcon != IntPtr.Zero) DestroyIcon(_smallIcon);
        if (_largeIcon != IntPtr.Zero) DestroyIcon(_largeIcon);
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct NOTIFYICONDATA
    {
        public int cbSize;
        public IntPtr hWnd;
        public int uID;
        public int uFlags;
        public int uCallbackMessage;
        public IntPtr hIcon;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string szTip;
        public int dwState;
        public int dwStateMask;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string szInfo;
        public int uTimeoutOrVersion;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string szInfoTitle;
        public int dwInfoFlags;
        public Guid guidItem;
        public IntPtr hBalloonIcon;
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern bool Shell_NotifyIcon(int message, ref NOTIFYICONDATA data);

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern uint ExtractIconEx(string file, int index, out IntPtr large, out IntPtr small, uint count);

    [DllImport("user32.dll")]
    private static extern bool DestroyIcon(IntPtr icon);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int RegisterWindowMessage(string name);
}

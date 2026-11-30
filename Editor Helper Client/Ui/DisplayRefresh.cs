using System.Runtime.InteropServices;

namespace EditorHelper.Ui;

/// <summary>
/// Частота обновления мониторов пользователя. Анимации рисуются с ней, а не с фиксированными
/// 60 кадрами WPF: на мониторе 144 Гц интерфейс двигается на 144 кадрах. Берётся максимум
/// по всем мониторам: окно может переехать на быстрый экран, а на медленном WPF всё равно
/// не рисует чаще его вертикальной синхронизации, лишней работы это не добавляет.
/// </summary>
internal static class DisplayRefresh
{
    public const int Fallback = 60;
    private const int Min = 30;
    private const int Max = 360;

    private static int? _hz;

    /// <summary>Частота самого быстрого монитора, Гц (30–360, при ошибке 60).</summary>
    public static int Hz => _hz ??= Detect();

    /// <summary>Пересчитать (монитор подключили, сменили режим экрана).</summary>
    public static void Refresh() => _hz = null;

    internal static int Clamp(int hz) => hz is >= Min and <= Max ? hz : hz > Max ? Max : Fallback;

    private static int Detect()
    {
        try
        {
            var best = 0;
            EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, (monitor, _, _, _) =>
            {
                var info = new MONITORINFOEX { cbSize = Marshal.SizeOf<MONITORINFOEX>() };
                if (GetMonitorInfo(monitor, ref info))
                {
                    var mode = new DEVMODE { dmSize = (short)Marshal.SizeOf<DEVMODE>() };
                    if (EnumDisplaySettings(info.szDevice, EnumCurrentSettings, ref mode) && mode.dmDisplayFrequency > best)
                        best = mode.dmDisplayFrequency;
                }
                return true;
            }, IntPtr.Zero);

            // 0 или 1 означает «частота по умолчанию у драйвера»
            return best > 1 ? Clamp(best) : Fallback;
        }
        catch
        {
            return Fallback;
        }
    }

    private const int EnumCurrentSettings = -1;

    private delegate bool MonitorEnumProc(IntPtr monitor, IntPtr hdc, IntPtr rect, IntPtr data);

    [DllImport("user32.dll")]
    private static extern bool EnumDisplayMonitors(IntPtr hdc, IntPtr clip, MonitorEnumProc callback, IntPtr data);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern bool GetMonitorInfo(IntPtr monitor, ref MONITORINFOEX info);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern bool EnumDisplaySettings(string deviceName, int modeNum, ref DEVMODE mode);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct MONITORINFOEX
    {
        public int cbSize;
        public RECT rcMonitor;
        public RECT rcWork;
        public int dwFlags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string szDevice;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct RECT { public int Left, Top, Right, Bottom; }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct DEVMODE
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
        public short dmSpecVersion;
        public short dmDriverVersion;
        public short dmSize;
        public short dmDriverExtra;
        public int dmFields;
        public int dmPositionX;
        public int dmPositionY;
        public int dmDisplayOrientation;
        public int dmDisplayFixedOutput;
        public short dmColor;
        public short dmDuplex;
        public short dmYResolution;
        public short dmTTOption;
        public short dmCollate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
        public short dmLogPixels;
        public int dmBitsPerPel;
        public int dmPelsWidth;
        public int dmPelsHeight;
        public int dmDisplayFlags;
        public int dmDisplayFrequency;
        public int dmICMMethod;
        public int dmICMIntent;
        public int dmMediaType;
        public int dmDitherType;
        public int dmReserved1;
        public int dmReserved2;
        public int dmPanningWidth;
        public int dmPanningHeight;
    }
}

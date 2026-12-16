using System.Runtime.InteropServices;

namespace DeskBeam;

internal static class Native
{
    // --- Power: keep display & system awake while viewing ---
    private const uint ES_CONTINUOUS = 0x80000000;
    private const uint ES_SYSTEM_REQUIRED = 0x00000001;
    private const uint ES_DISPLAY_REQUIRED = 0x00000002;

    [DllImport("kernel32.dll")]
    private static extern uint SetThreadExecutionState(uint esFlags);

    public static void KeepAwake(bool on) =>
        SetThreadExecutionState(on ? ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED : ES_CONTINUOUS);

    // --- Icons ---
    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool DestroyIcon(IntPtr hIcon);

    // --- Monitor DPI ---
    [StructLayout(LayoutKind.Sequential)]
    private struct POINT
    {
        public int X;
        public int Y;
    }

    private const uint MONITOR_DEFAULTTONEAREST = 2;
    private const int MDT_EFFECTIVE_DPI = 0;

    [DllImport("user32.dll")]
    private static extern IntPtr MonitorFromPoint(POINT pt, uint dwFlags);

    [DllImport("shcore.dll")]
    private static extern int GetDpiForMonitor(IntPtr hmonitor, int dpiType, out uint dpiX, out uint dpiY);

    /// <summary>Effective scale factor (devicePixelRatio) of a screen; 1.0 on failure.</summary>
    public static double GetScale(Screen screen)
    {
        try
        {
            var b = screen.Bounds;
            var hmon = MonitorFromPoint(new POINT { X = b.Left + b.Width / 2, Y = b.Top + b.Height / 2 }, MONITOR_DEFAULTTONEAREST);
            if (hmon != IntPtr.Zero && GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, out uint dpiX, out _) == 0 && dpiX > 0)
                return Math.Round(dpiX / 96.0, 2);
        }
        catch (Exception)
        {
            // shcore missing / unsupported → fall through
        }
        return 1.0;
    }

    // --- Physical monitor resolution ---
    private const int ENUM_CURRENT_SETTINGS = -1;

    /// <summary>DEVMODEW (220 bytes); only the display variant of the printer/display union is declared.</summary>
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct DEVMODE
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
        public string dmDeviceName;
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
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
        public string dmFormName;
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

    [DllImport("user32.dll", EntryPoint = "EnumDisplaySettingsW", CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool EnumDisplaySettings(string lpszDeviceName, int iModeNum, ref DEVMODE lpDevMode);

    /// <summary>
    /// Current mode of the monitor in true physical pixels (e.g. 2560×1440), independent of DPI scaling and of
    /// this process' DPI awareness. Falls back to <see cref="Screen.Bounds"/> if the driver query fails.
    /// </summary>
    public static Size GetPhysicalMonitorSize(Screen screen)
    {
        try
        {
            var mode = new DEVMODE
            {
                dmDeviceName = string.Empty,
                dmFormName = string.Empty,
                dmSize = (short)Marshal.SizeOf<DEVMODE>(),
            };
            if (EnumDisplaySettings(screen.DeviceName, ENUM_CURRENT_SETTINGS, ref mode) && mode.dmPelsWidth > 0 && mode.dmPelsHeight > 0)
                return new Size(mode.dmPelsWidth, mode.dmPelsHeight);
        }
        catch (Exception)
        {
            // fall through
        }
        return screen.Bounds.Size;
    }

    // --- Window placement ---
    private static readonly IntPtr HWND_TOP = IntPtr.Zero;
    private const uint SWP_FRAMECHANGED = 0x0020;
    private const uint SWP_SHOWWINDOW = 0x0040;

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetWindowPos(IntPtr hWnd, IntPtr hWndInsertAfter, int x, int y, int cx, int cy, uint uFlags);

    /// <summary>Exact placement in physical (PerMonitorV2) coordinates, re-evaluating the (borderless) frame.</summary>
    public static void PlaceWindow(IntPtr hwnd, Rectangle bounds) =>
        SetWindowPos(hwnd, HWND_TOP, bounds.X, bounds.Y, bounds.Width, bounds.Height, SWP_FRAMECHANGED | SWP_SHOWWINDOW);

    // --- Dark title bar (Windows 10 20H1+ / 11) ---
    private const int DWMWA_USE_IMMERSIVE_DARK_MODE = 20;

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int attrValue, int attrSize);

    public static void UseDarkTitleBar(IntPtr hwnd)
    {
        try
        {
            int on = 1;
            DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, ref on, sizeof(int));
        }
        catch (Exception)
        {
            // Older Windows: cosmetic only.
        }
    }
}

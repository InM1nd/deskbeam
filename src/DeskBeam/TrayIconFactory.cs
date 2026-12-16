using System.Drawing.Drawing2D;

namespace DeskBeam;

internal enum TrayState
{
    Disconnected,
    Connected,
    Streaming,
}

/// <summary>Draws the tray / window icons with GDI+ (no .ico files shipped).</summary>
internal static class TrayIconFactory
{
    private static readonly Dictionary<TrayState, Icon> Cache = new();

    public static Icon Get(TrayState state)
    {
        lock (Cache)
        {
            if (!Cache.TryGetValue(state, out var icon))
            {
                icon = Create(state);
                Cache[state] = icon; // ponytail: 3 icons cached for the process lifetime, never disposed.
            }
            return icon;
        }
    }

    private static Icon Create(TrayState state)
    {
        const int size = 32;
        Color body = state == TrayState.Disconnected ? Color.FromArgb(0x9C, 0xA3, 0xAF) : Color.FromArgb(0xE5, 0xE7, 0xEB);
        Color dot = state switch
        {
            TrayState.Streaming => Color.FromArgb(0x22, 0xD3, 0xEE),  // bright cyan
            TrayState.Connected => Color.FromArgb(0x10, 0xB9, 0x81),  // emerald
            _ => Color.FromArgb(0x6B, 0x72, 0x80),                    // gray
        };

        using var bmp = new Bitmap(size, size, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(bmp))
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Color.Transparent);

            // Monitor outline.
            using (var path = RoundedRect(new RectangleF(2.5f, 4.5f, 27f, 18f), 3f))
            using (var pen = new Pen(body, 3f))
            {
                if (state == TrayState.Streaming)
                {
                    using var fill = new SolidBrush(Color.FromArgb(0x60, dot));
                    g.FillPath(fill, path);
                }
                g.DrawPath(pen, path);
            }

            // Stand.
            using (var stand = new SolidBrush(body))
            {
                g.FillRectangle(stand, 13f, 23f, 6f, 3f);
                g.FillRectangle(stand, 9f, 26f, 14f, 3f);
            }

            // Status dot with dark ring for contrast on light taskbars.
            using (var ring = new SolidBrush(Color.FromArgb(0x11, 0x18, 0x27)))
                g.FillEllipse(ring, 18f, 16f, 14f, 14f);
            using (var fill = new SolidBrush(dot))
                g.FillEllipse(fill, 20f, 18f, 10f, 10f);
        }

        IntPtr hIcon = bmp.GetHicon();
        try
        {
            using var temp = Icon.FromHandle(hIcon);
            return (Icon)temp.Clone(); // Clone owns its own handle; the original HICON is destroyed below.
        }
        finally
        {
            Native.DestroyIcon(hIcon);
        }
    }

    private static GraphicsPath RoundedRect(RectangleF r, float radius)
    {
        float d = radius * 2;
        var path = new GraphicsPath();
        path.AddArc(r.Left, r.Top, d, d, 180, 90);
        path.AddArc(r.Right - d, r.Top, d, d, 270, 90);
        path.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
        path.AddArc(r.Left, r.Bottom - d, d, d, 90, 90);
        path.CloseFigure();
        return path;
    }
}

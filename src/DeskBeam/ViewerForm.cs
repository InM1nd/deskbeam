using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace DeskBeam;

/// <summary>
/// Hosts the WebView2 viewer page. Borderless fullscreen on the preferred monitor by default.
/// F11 / double-click toggles fullscreen, Esc closes (keys arrive from the page via postMessage,
/// because WebView2 owns keyboard focus).
/// </summary>
internal sealed class ViewerForm : Form
{
    private static readonly string UserDataFolder = Path.Combine(ConfigStore.Folder, "WebView2");

    private readonly WebView2 _web;
    private readonly LocalViewerServer _server;
    private readonly Screen _screen;
    private Rectangle _windowedBounds;
    private bool _fullscreen;
    private bool _silentClose;
    private bool _webReady;
    private string? _pendingUrl;

    /// <summary>Raised when the user closed the viewer (Esc, close button, Alt+F4) — not for stream_stop.</summary>
    public event Action? UserClosed;

    public ViewerForm(LocalViewerServer server, StreamStartInfo info, Screen screen, bool startFullscreen)
    {
        _server = server;
        _screen = screen;

        Text = $"DeskBeam — {info.MacName}";
        Icon = TrayIconFactory.Get(TrayState.Streaming);
        BackColor = Color.Black;
        KeyPreview = true;
        StartPosition = FormStartPosition.Manual;
        ShowInTaskbar = true;
        MinimumSize = new Size(320, 200);

        var wa = screen.WorkingArea;
        _windowedBounds = new Rectangle(
            wa.Left + wa.Width / 10, wa.Top + wa.Height / 10, wa.Width * 8 / 10, wa.Height * 8 / 10);
        Bounds = _windowedBounds;

        _web = new WebView2
        {
            Dock = DockStyle.Fill,
            DefaultBackgroundColor = Color.Black,
        };
        Controls.Add(_web);

        if (startFullscreen) SetFullscreen(true);
        _pendingUrl = _server.BuildViewerUrl(info, _fullscreen);
    }

    /// <summary>Re-targets an already open viewer to a new stream (new stream_start while open).</summary>
    public void LoadStream(StreamStartInfo info)
    {
        Text = $"DeskBeam — {info.MacName}";
        string url = _server.BuildViewerUrl(info, _fullscreen);
        if (_webReady && _web.CoreWebView2 is not null) _web.CoreWebView2.Navigate(url);
        else _pendingUrl = url;
        BringToForeground();
    }

    /// <summary>Close because the Mac stopped the stream (no viewer_closed is sent).</summary>
    public void CloseSilently()
    {
        _silentClose = true;
        Close();
    }

    protected override async void OnLoad(EventArgs e)
    {
        base.OnLoad(e);
        Native.UseDarkTitleBar(Handle);
        Native.KeepAwake(true);

        try
        {
            Directory.CreateDirectory(UserDataFolder);
            var env = await CoreWebView2Environment.CreateAsync(null, UserDataFolder, null);
            await _web.EnsureCoreWebView2Async(env);
            if (IsDisposed) return;

            var core = _web.CoreWebView2!;
            core.Settings.AreDevToolsEnabled = false;
            core.Settings.AreDefaultContextMenusEnabled = false;
            core.Settings.IsStatusBarEnabled = false;
            core.Settings.IsZoomControlEnabled = false;
            core.Settings.AreBrowserAcceleratorKeysEnabled = false;
            core.WebMessageReceived += OnWebMessage;
            core.NewWindowRequested += (_, args) => args.Handled = true;
            core.NavigationStarting += (_, args) =>
            {
                // Only our own loopback page may ever be shown.
                if (!args.Uri.StartsWith(_server.Origin + "/", StringComparison.OrdinalIgnoreCase)) args.Cancel = true;
            };

            _webReady = true;
            if (_pendingUrl is not null)
            {
                core.Navigate(_pendingUrl);
                _pendingUrl = null;
            }
        }
        catch (WebView2RuntimeNotFoundException)
        {
            MessageBox.Show(this,
                "Microsoft Edge WebView2 Runtime is not installed.\n\nInstall it from https://go.microsoft.com/fwlink/p/?LinkId=2124703 and try again.",
                "DeskBeam", MessageBoxButtons.OK, MessageBoxIcon.Error);
            Close();
        }
        catch (Exception ex)
        {
            MessageBox.Show(this, $"Could not start the viewer: {ex.Message}", "DeskBeam",
                MessageBoxButtons.OK, MessageBoxIcon.Error);
            Close();
        }
    }

    protected override void OnShown(EventArgs e)
    {
        base.OnShown(e);
        BringToForeground();
    }

    /// <summary>TopMost toggle: the reliable way to make Windows actually focus a window opened from the tray.</summary>
    public void BringToForeground()
    {
        if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
        TopMost = true;
        Show();
        Activate();
        BringToFront();
        TopMost = false;
        _web.Focus();
    }

    private void OnWebMessage(object? sender, CoreWebView2WebMessageReceivedEventArgs e)
    {
        if (!e.Source.StartsWith(_server.Origin + "/", StringComparison.OrdinalIgnoreCase)) return;

        string? message;
        try { message = e.TryGetWebMessageAsString(); }
        catch (ArgumentException) { return; }

        switch (message)
        {
            case "toggle-fullscreen":
                SetFullscreen(!_fullscreen);
                break;
            case "close":
                Close();
                break;
        }
    }

    protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
    {
        // Only reached while the WebView doesn't have focus (e.g. still loading).
        switch (keyData)
        {
            case Keys.F11:
                SetFullscreen(!_fullscreen);
                return true;
            case Keys.Escape:
                Close();
                return true;
        }
        return base.ProcessCmdKey(ref msg, keyData);
    }

    private void SetFullscreen(bool on)
    {
        if (on == _fullscreen) return;
        _fullscreen = on;
        SuspendLayout();
        if (on)
        {
            if (WindowState == FormWindowState.Normal) _windowedBounds = Bounds;
            WindowState = FormWindowState.Normal;
            FormBorderStyle = FormBorderStyle.None;
            Bounds = _screen.Bounds;
        }
        else
        {
            FormBorderStyle = FormBorderStyle.Sizable;
            WindowState = FormWindowState.Normal;
            Bounds = _windowedBounds;
        }
        ResumeLayout();

        if (_webReady && _web.CoreWebView2 is not null)
        {
            try { _web.CoreWebView2.PostWebMessageAsString(on ? "fullscreen:1" : "fullscreen:0"); }
            catch (Exception) { }
        }
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        base.OnFormClosing(e);
        if (!e.Cancel && !_silentClose)
        {
            _silentClose = true; // raise once
            UserClosed?.Invoke();
        }
    }

    protected override void OnFormClosed(FormClosedEventArgs e)
    {
        Native.KeepAwake(false);
        base.OnFormClosed(e);
    }
}

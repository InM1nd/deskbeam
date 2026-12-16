using DeskBeam.Core;

namespace DeskBeam;

/// <summary>Tray icon + menu; wires discovery, control channel, viewer, dialogs and updater together.</summary>
internal sealed class TrayApplicationContext : ApplicationContext
{
    private readonly ConfigStore _store = new();
    private readonly LocalViewerServer _server = new();
    private readonly GitHubUpdater _updater = new();
    private readonly MdnsDiscovery _discovery;
    private readonly ControlClient _client;
    private readonly Control _ui; // owns a handle on the UI thread; background events are marshalled through it
    private readonly NotifyIcon _tray;
    private readonly ContextMenuStrip _menu;
    private readonly ToolStripMenuItem _statusItem;

    private ViewerForm? _viewer;
    private PairDialog? _pairDialog;
    private SettingsDialog? _settingsDialog;
    private Action? _balloonAction;
    private TrayState _trayState = TrayState.Disconnected;
    private bool _updateBusy;

    public TrayApplicationContext()
    {
        _ui = new Control();
        _ = _ui.Handle; // force handle creation on this thread (also installs the WinForms SynchronizationContext)

        _discovery = new MdnsDiscovery(_store);
        _client = new ControlClient(_store, _discovery, GetDisplayInfo);

        _statusItem = new ToolStripMenuItem("Starting…") { Enabled = false };
        _menu = new ContextMenuStrip();
        _menu.Items.Add(_statusItem);
        _menu.Items.Add(new ToolStripSeparator());
        _menu.Items.Add("Pair with Mac…", null, (_, _) => ShowPairDialog());
        _menu.Items.Add("Settings…", null, (_, _) => ShowSettings());
        _menu.Items.Add("Check for Updates…", null, async (_, _) => await CheckForUpdatesAsync(interactive: true));
        _menu.Items.Add(new ToolStripSeparator());
        _menu.Items.Add("Exit DeskBeam", null, (_, _) => ExitThread());

        _tray = new NotifyIcon
        {
            Icon = TrayIconFactory.Get(TrayState.Disconnected),
            Text = "DeskBeam",
            ContextMenuStrip = _menu,
            Visible = true,
        };
        _tray.DoubleClick += (_, _) => OnTrayDoubleClick();
        _tray.BalloonTipClicked += (_, _) =>
        {
            var action = _balloonAction;
            _balloonAction = null;
            action?.Invoke();
        };

        _client.StatusChanged += (status, text) => Post(() => OnStatusChanged(status, text));
        _client.StreamStarted += info => Post(() => OnStreamStarted(info));
        _client.StreamStopped += () => Post(OnStreamStopped);
        _client.StreamOptionsChanged += (audio, control) => Post(() => _viewer?.ApplyStreamOptions(audio, control));
        _client.PairingRequired += (name, host, port) => Post(() => OnPairingRequired(name));

        ConfigStore.RefreshAutostartPath();
        _client.Start();

        if (_store.Config.PairedMacs.Count == 0) Post(ShowPairDialog); // first run: guide straight to pairing
        if (_store.Config.AutoUpdateCheck) _ = BackgroundUpdateCheckAsync();
    }

    private void Post(Action action)
    {
        try
        {
            if (!_ui.IsDisposed) _ui.BeginInvoke(action);
        }
        catch (InvalidOperationException) { } // shutting down (also covers ObjectDisposedException)
    }

    // ------------------------------------------------------------------ display

    private Screen PreferredScreen()
    {
        string? name = _store.Config.PreferredMonitorDeviceName;
        Screen[] all = Screen.AllScreens;
        return all.FirstOrDefault(s => string.Equals(s.DeviceName, name, StringComparison.OrdinalIgnoreCase))
            ?? Screen.PrimaryScreen
            ?? all[0];
    }

    /// <summary>
    /// True physical pixel size (current display mode, e.g. 2560×1440) and scale of the viewer monitor, for hello /
    /// display_info. Called from the control loop thread.
    /// </summary>
    private DisplayInfo GetDisplayInfo()
    {
        var screen = PreferredScreen();
        var size = Native.GetPhysicalMonitorSize(screen);
        return new DisplayInfo(size.Width, size.Height, Native.GetScale(screen));
    }

    // ------------------------------------------------------------------ control events

    private void OnStatusChanged(ConnectionStatus status, string text)
    {
        _statusItem.Text = text;
        string tip = $"DeskBeam — {text}";
        _tray.Text = tip.Length > 127 ? tip.Substring(0, 127) : tip;

        var state = status switch
        {
            ConnectionStatus.Streaming => TrayState.Streaming,
            ConnectionStatus.Connected => TrayState.Connected,
            _ => TrayState.Disconnected,
        };
        if (state != _trayState)
        {
            _trayState = state;
            _tray.Icon = TrayIconFactory.Get(state);
        }
    }

    private void OnStreamStarted(StreamStartInfo info)
    {
        if (_viewer is { IsDisposed: false } open)
        {
            open.LoadStream(info);
            return;
        }

        var viewer = new ViewerForm(_server, info, PreferredScreen(), _store.Config.StartFullscreen, _store.Config.SwapCtrlCmd);
        viewer.UserClosed += () => _ = _client.SendViewerClosedAsync();
        viewer.FormClosed += (_, _) =>
        {
            if (ReferenceEquals(_viewer, viewer)) _viewer = null;
        };
        _viewer = viewer;
        viewer.Show();
    }

    private void OnStreamStopped()
    {
        _viewer?.CloseSilently();
    }

    private void OnPairingRequired(string macName)
    {
        if (_pairDialog is { IsDisposed: false }) return;
        ShowBalloon($"Pair with {macName}", "Click here and enter the 6-digit code shown on your Mac.", ShowPairDialog);
    }

    private void OnTrayDoubleClick()
    {
        if (_viewer is { IsDisposed: false } viewer)
            viewer.BringToForeground();
        else if (_store.Config.PairedMacs.Count == 0 || _client.Status == ConnectionStatus.PairingRequired)
            ShowPairDialog();
        else
            ShowSettings();
    }

    private void ShowBalloon(string title, string text, Action? onClick)
    {
        _balloonAction = onClick;
        _tray.ShowBalloonTip(8000, title, text, ToolTipIcon.Info);
    }

    // ------------------------------------------------------------------ dialogs

    private void ShowPairDialog()
    {
        if (_pairDialog is { IsDisposed: false } open)
        {
            open.Activate();
            return;
        }

        var dialog = new PairDialog(_client, _discovery, _client.PendingPairEndpoint);
        dialog.FormClosed += (_, _) =>
        {
            if (ReferenceEquals(_pairDialog, dialog)) _pairDialog = null;
        };
        _pairDialog = dialog;
        dialog.Show();
    }

    private void ShowSettings()
    {
        if (_settingsDialog is { IsDisposed: false } open)
        {
            open.Activate();
            return;
        }

        var dialog = new SettingsDialog(_store, () => _ = CheckForUpdatesAsync(interactive: true));
        dialog.FormClosed += (_, _) =>
        {
            if (ReferenceEquals(_settingsDialog, dialog)) _settingsDialog = null;
            if (dialog.Saved)
            {
                if (dialog.MonitorChanged)
                {
                    var d = GetDisplayInfo();
                    _ = _client.SendDisplayInfoAsync(d.Width, d.Height, d.DevicePixelRatio);
                }
                if (dialog.ConnectionChanged) _client.Reconnect();
            }
        };
        _settingsDialog = dialog;
        dialog.Show();
    }

    // ------------------------------------------------------------------ updates

    private async Task BackgroundUpdateCheckAsync()
    {
        await Task.Delay(TimeSpan.FromSeconds(15));
        await CheckForUpdatesAsync(interactive: false);
    }

    private async Task CheckForUpdatesAsync(bool interactive)
    {
        if (_updateBusy) return;
        _updateBusy = true;
        GitHubUpdater.UpdateInfo? update;
        try
        {
            update = await _updater.CheckAsync(CancellationToken.None);
        }
        catch (Exception ex)
        {
            if (interactive) ShowMessage($"Could not check for updates:\n{ex.Message}", MessageBoxIcon.Warning);
            return;
        }
        finally
        {
            _updateBusy = false;
        }

        if (update is null)
        {
            if (interactive) ShowMessage($"DeskBeam {AppVersion.Current} is up to date.", MessageBoxIcon.Information);
            return;
        }

        if (interactive)
            await InstallUpdateAsync(update);
        else
            ShowBalloon($"DeskBeam {update.Version} is available", "Click here to install the update.", () => _ = InstallUpdateAsync(update));
    }

    private async Task InstallUpdateAsync(GitHubUpdater.UpdateInfo update)
    {
        if (_updateBusy) return;

        var answer = MessageBox.Show(
            $"DeskBeam {update.Version} is available (you have {AppVersion.Current}).\n\nDownload and install it now? DeskBeam will restart.",
            "DeskBeam Update", MessageBoxButtons.YesNo, MessageBoxIcon.Information);
        if (answer != DialogResult.Yes) return;

        _updateBusy = true;
        try
        {
            _statusItem.Text = $"Downloading DeskBeam {update.Version}…";
            string path = await _updater.DownloadAndVerifyAsync(update, CancellationToken.None);
            GitHubUpdater.LaunchSwap(path);
            ExitThread();
        }
        catch (Exception ex)
        {
            ShowMessage($"The update failed:\n{ex.Message}", MessageBoxIcon.Error);
            _statusItem.Text = _client.StatusText;
        }
        finally
        {
            _updateBusy = false;
        }
    }

    private static void ShowMessage(string text, MessageBoxIcon icon) =>
        MessageBox.Show(text, "DeskBeam", MessageBoxButtons.OK, icon);

    // ------------------------------------------------------------------ shutdown

    protected override void ExitThreadCore()
    {
        _tray.Visible = false;
        if (_viewer is { IsDisposed: false } viewer)
        {
            viewer.CloseSilently();
            // Tell the Mac before the socket goes away (all awaits inside use ConfigureAwait(false): no UI deadlock).
            try { _client.SendViewerClosedAsync().Wait(TimeSpan.FromMilliseconds(500)); }
            catch (Exception) { }
        }
        _client.Dispose();
        _server.Dispose();
        _updater.Dispose();
        _tray.Dispose();
        _menu.Dispose();
        _ui.Dispose();
        base.ExitThreadCore();
    }
}

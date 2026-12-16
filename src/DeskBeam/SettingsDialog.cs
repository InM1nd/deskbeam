using DeskBeam.Core;

namespace DeskBeam;

/// <summary>Monitor, fullscreen, autostart, remote-control keys, manual Mac address, paired Macs, updates.</summary>
internal sealed class SettingsDialog : Form
{
    private sealed record MonitorItem(string? DeviceName, string Label)
    {
        public override string ToString() => Label;
    }

    private sealed record PairedItem(PairedMac Mac)
    {
        public override string ToString() =>
            string.IsNullOrEmpty(Mac.LastHost) ? Mac.DeviceName : $"{Mac.DeviceName}  ({Mac.LastHost}:{Mac.LastPort})";
    }

    private readonly ConfigStore _store;
    private readonly ComboBox _monitor = new()
    {
        DropDownStyle = ComboBoxStyle.DropDownList,
        FlatStyle = FlatStyle.Flat,
        BackColor = Theme.Surface,
        ForeColor = Theme.Text,
        Dock = DockStyle.Fill,
        Margin = new Padding(0, 3, 0, 3),
    };
    private readonly CheckBox _fullscreen;
    private readonly CheckBox _autostart;
    private readonly CheckBox _swapCtrlCmd;
    private readonly CheckBox _autoUpdate;
    private readonly TextBox _manualHost = Theme.MakeTextBox("empty = automatic (Bonjour)");
    private readonly ListBox _paired = Theme.MakeListBox();
    private readonly Button _unpair = Theme.MakeButton("Unpair");
    private readonly Button _checkUpdates = Theme.MakeButton("Check for Updates");
    private readonly Label _error = Theme.MakeLabel("");
    private readonly List<string> _removedDeviceIds = new();

    public bool Saved { get; private set; }
    public bool MonitorChanged { get; private set; }
    public bool ConnectionChanged { get; private set; }

    public SettingsDialog(ConfigStore store, Action checkForUpdates)
    {
        _store = store;
        var cfg = store.Config;

        Theme.ApplyForm(this);
        Text = "DeskBeam Settings";
        Icon = TrayIconFactory.Get(TrayState.Connected);
        FormBorderStyle = FormBorderStyle.FixedDialog;
        MaximizeBox = false;
        MinimizeBox = false;
        StartPosition = FormStartPosition.CenterScreen;
        AutoSize = true;
        AutoSizeMode = AutoSizeMode.GrowAndShrink;
        ShowInTaskbar = true;

        int width = Theme.Px(this, 460);
        _fullscreen = Theme.MakeCheckBox("Open viewer in fullscreen", cfg.StartFullscreen);
        _autostart = Theme.MakeCheckBox("Start DeskBeam with Windows", ConfigStore.IsAutostartEnabled());
        _swapCtrlCmd = Theme.MakeCheckBox("Remote control: swap Ctrl ↔ Cmd (Ctrl+C = Cmd+C)", cfg.SwapCtrlCmd);
        _autoUpdate = Theme.MakeCheckBox("Check for updates automatically", cfg.AutoUpdateCheck);
        _paired.Height = Theme.Px(this, 90);
        _manualHost.Text = cfg.ManualHost ?? string.Empty;
        _error.ForeColor = Theme.Error;
        _error.MaximumSize = new Size(width, 0);

        // Monitors
        _monitor.Items.Add(new MonitorItem(null, "Primary display"));
        int index = 1, selected = 0;
        foreach (var screen in Screen.AllScreens)
        {
            var size = Native.GetPhysicalMonitorSize(screen);
            string label = $"Display {index}: {size.Width}×{size.Height}" + (screen.Primary ? " (primary)" : "");
            if (string.Equals(screen.DeviceName, cfg.PreferredMonitorDeviceName, StringComparison.OrdinalIgnoreCase)) selected = index;
            _monitor.Items.Add(new MonitorItem(screen.DeviceName, label));
            index++;
        }
        _monitor.SelectedIndex = selected;

        foreach (var mac in store.SnapshotPairedMacs()) _paired.Items.Add(new PairedItem(mac));
        _unpair.Enabled = false;
        _paired.SelectedIndexChanged += (_, _) => _unpair.Enabled = _paired.SelectedIndex >= 0;
        _unpair.Click += (_, _) =>
        {
            if (_paired.SelectedItem is PairedItem item)
            {
                _removedDeviceIds.Add(item.Mac.DeviceId);
                _paired.Items.Remove(item);
            }
        };
        _checkUpdates.Click += (_, _) => checkForUpdates();

        var layout = Theme.Column(width);
        layout.Controls.Add(Theme.MakeLabel("Viewer monitor", muted: true));
        layout.Controls.Add(_monitor);
        layout.Controls.Add(_fullscreen);
        layout.Controls.Add(_autostart);
        layout.Controls.Add(_swapCtrlCmd);

        layout.Controls.Add(Theme.MakeLabel("Mac address override (IP:port or Tailscale name)", muted: true));
        layout.Controls.Add(_manualHost);

        layout.Controls.Add(Theme.MakeLabel("Paired Macs", muted: true));
        layout.Controls.Add(_paired);
        var pairedButtons = new FlowLayoutPanel { AutoSize = true, Margin = new Padding(0), BackColor = Theme.Back };
        _unpair.Margin = new Padding(0, 3, 0, 3);
        pairedButtons.Controls.Add(_unpair);
        layout.Controls.Add(pairedButtons);

        layout.Controls.Add(Theme.MakeLabel($"Updates — current version {AppVersion.Current}", muted: true));
        var updateRow = new FlowLayoutPanel { AutoSize = true, Margin = new Padding(0), BackColor = Theme.Back, WrapContents = false };
        _checkUpdates.Margin = new Padding(0, 3, 12, 3);
        updateRow.Controls.Add(_checkUpdates);
        updateRow.Controls.Add(_autoUpdate);
        layout.Controls.Add(updateRow);

        layout.Controls.Add(_error);

        var save = Theme.MakeButton("Save", primary: true);
        var cancel = Theme.MakeButton("Cancel");
        cancel.Click += (_, _) => Close(); // modeless: DialogResult alone does not close
        save.Click += (_, _) => Save();
        var buttons = Theme.ButtonRow();
        buttons.Controls.Add(cancel);
        buttons.Controls.Add(save);
        layout.Controls.Add(buttons);

        Controls.Add(layout);
        AcceptButton = save;
        CancelButton = cancel;
    }

    private void Save()
    {
        var cfg = _store.Config;
        string manual = _manualHost.Text.Trim();
        if (manual.Length > 0 && !MacEndpoint.TryParseHostPort(manual, out _, out _))
        {
            _error.Text = "Invalid Mac address. Use IP:port, e.g. 192.168.1.42:57820.";
            _manualHost.Focus();
            return;
        }

        string? monitor = (_monitor.SelectedItem as MonitorItem)?.DeviceName;
        MonitorChanged = !string.Equals(monitor, cfg.PreferredMonitorDeviceName, StringComparison.OrdinalIgnoreCase);
        ConnectionChanged = _removedDeviceIds.Count > 0 || !string.Equals(manual, cfg.ManualHost ?? string.Empty, StringComparison.Ordinal);

        cfg.PreferredMonitorDeviceName = monitor;
        cfg.StartFullscreen = _fullscreen.Checked;
        cfg.SwapCtrlCmd = _swapCtrlCmd.Checked;
        cfg.AutoUpdateCheck = _autoUpdate.Checked;
        cfg.ManualHost = manual.Length > 0 ? manual : null;
        _store.RemovePairedMacs(_removedDeviceIds); // also saves

        ConfigStore.SetAutostart(_autostart.Checked);

        Saved = true;
        Close();
    }
}

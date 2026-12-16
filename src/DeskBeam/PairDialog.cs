using DeskBeam.Core;

namespace DeskBeam;

/// <summary>Pick a discovered Mac (or type host:port) and enter the 6-digit code shown on the Mac.</summary>
internal sealed class PairDialog : Form
{
    private readonly ControlClient _client;
    private readonly MdnsDiscovery _discovery;
    private readonly ListBox _macs = Theme.MakeListBox();
    private readonly TextBox _manual = Theme.MakeTextBox("e.g. 192.168.1.42:57820 or my-mac.tailnet.ts.net");
    private readonly TextBox _code = Theme.MakeTextBox("6-digit code");
    private readonly Button _refresh = Theme.MakeButton("Refresh");
    private readonly Button _pair = Theme.MakeButton("Pair", primary: true);
    private readonly Button _cancel = Theme.MakeButton("Cancel");
    private readonly Label _status = Theme.MakeLabel("", muted: true);
    private readonly CancellationTokenSource _cts = new();
    private bool _busy;

    public PairDialog(ControlClient client, MdnsDiscovery discovery, MacEndpoint? suggested)
    {
        _client = client;
        _discovery = discovery;

        Theme.ApplyForm(this);
        Text = "Pair with Mac — DeskBeam";
        Icon = TrayIconFactory.Get(TrayState.Connected);
        FormBorderStyle = FormBorderStyle.FixedDialog;
        MaximizeBox = false;
        MinimizeBox = false;
        StartPosition = FormStartPosition.CenterScreen;
        AutoSize = true;
        AutoSizeMode = AutoSizeMode.GrowAndShrink;
        ShowInTaskbar = true;

        int width = Theme.Px(this, 440);
        _macs.Height = Theme.Px(this, 110);
        _code.MaxLength = 6;
        _code.Font = new Font("Segoe UI", 16f, FontStyle.Bold);
        _code.TextAlign = HorizontalAlignment.Center;
        _code.KeyPress += (_, e) => { if (!char.IsControl(e.KeyChar) && !char.IsDigit(e.KeyChar)) e.Handled = true; };
        _manual.TextChanged += (_, _) => { if (_manual.TextLength > 0) _macs.ClearSelected(); };
        _macs.SelectedIndexChanged += (_, _) => { if (_macs.SelectedIndex >= 0) _manual.Clear(); };
        _status.MaximumSize = new Size(width, 0);

        var layout = Theme.Column(width);
        var header = Theme.MakeLabel("Open DeskBeam on your Mac and start pairing — a 6-digit code appears there.");
        header.MaximumSize = new Size(width, 0);
        layout.Controls.Add(header);

        var macsHeader = new FlowLayoutPanel { AutoSize = true, WrapContents = false, Margin = new Padding(0, 8, 0, 0), BackColor = Theme.Back };
        macsHeader.Controls.Add(Theme.MakeLabel("Macs found on this network:", muted: true));
        _refresh.Margin = new Padding(12, 0, 0, 0);
        macsHeader.Controls.Add(_refresh);
        layout.Controls.Add(macsHeader);
        layout.Controls.Add(_macs);

        layout.Controls.Add(Theme.MakeLabel("…or enter the Mac address manually (IP:port or Tailscale name):", muted: true));
        layout.Controls.Add(_manual);
        layout.Controls.Add(Theme.MakeLabel("Pairing code:", muted: true));
        layout.Controls.Add(_code);
        layout.Controls.Add(_status);

        var buttons = Theme.ButtonRow();
        buttons.Controls.Add(_cancel);
        buttons.Controls.Add(_pair);
        layout.Controls.Add(buttons);
        Controls.Add(layout);

        AcceptButton = _pair;
        CancelButton = _cancel;
        _cancel.Click += (_, _) => Close(); // modeless: DialogResult alone does not close
        _pair.Click += async (_, _) => await PairAsync();
        _refresh.Click += async (_, _) => await RefreshAsync();

        if (suggested is not null) AddMac(suggested, select: true);
        foreach (var mac in discovery.LastDiscovered) AddMac(mac, select: false);
    }

    protected override async void OnShown(EventArgs e)
    {
        base.OnShown(e);
        Activate();
        _code.Focus();
        await RefreshAsync();
    }

    protected override void OnFormClosed(FormClosedEventArgs e)
    {
        _cts.Cancel();
        base.OnFormClosed(e);
    }

    private void AddMac(MacEndpoint mac, bool select)
    {
        int existing = -1;
        for (int i = 0; i < _macs.Items.Count; i++)
        {
            if (_macs.Items[i] is MacEndpoint m && m.Key == mac.Key) existing = i;
        }
        if (existing < 0) existing = _macs.Items.Add(mac);
        if (select) _macs.SelectedIndex = existing;
    }

    private async Task RefreshAsync()
    {
        if (_busy) return;
        _refresh.Enabled = false;
        _refresh.Text = "Scanning…";
        try
        {
            var found = await _discovery.ScanAsync(_cts.Token);
            if (IsDisposed) return;
            foreach (var mac in found) AddMac(mac, select: _macs.SelectedIndex < 0 && _manual.TextLength == 0);
            if (_macs.Items.Count == 0)
                SetStatus("No Mac found automatically. Enter its address manually (shown in DeskBeam on the Mac).", Theme.Muted);
        }
        catch (OperationCanceledException) { }
        finally
        {
            if (!IsDisposed)
            {
                _refresh.Enabled = true;
                _refresh.Text = "Refresh";
            }
        }
    }

    private async Task PairAsync()
    {
        if (_busy) return;

        string host;
        int port;
        if (_manual.TextLength > 0)
        {
            if (!MacEndpoint.TryParseHostPort(_manual.Text, out host, out port))
            {
                SetStatus("Invalid address. Use IP:port, e.g. 192.168.1.42:57820.", Theme.Error);
                return;
            }
        }
        else if (_macs.SelectedItem is MacEndpoint mac)
        {
            host = mac.Host;
            port = mac.Port;
        }
        else
        {
            SetStatus("Select a Mac or enter its address.", Theme.Error);
            return;
        }

        if (!Protocol.IsValidPairingCode(_code.Text.Trim()))
        {
            SetStatus("Enter the 6-digit code shown on your Mac.", Theme.Error);
            _code.Focus();
            return;
        }

        _busy = true;
        _pair.Enabled = false;
        SetStatus($"Pairing with {MacEndpoint.FormatHost(host)}:{port}…", Theme.Muted);
        try
        {
            PairResult result = await _client.PairAsync(host, port, _code.Text.Trim(), _cts.Token);
            if (IsDisposed) return;
            SetStatus(result.Message, result.Success ? Theme.Success : Theme.Error);
            if (result.Success)
            {
                await Task.Delay(900);
                if (!IsDisposed)
                {
                    Close();
                }
                return;
            }
            _code.SelectAll();
            _code.Focus();
        }
        catch (OperationCanceledException) { }
        finally
        {
            _busy = false;
            if (!IsDisposed) _pair.Enabled = true;
        }
    }

    private void SetStatus(string text, Color color)
    {
        _status.Text = text;
        _status.ForeColor = color;
    }
}

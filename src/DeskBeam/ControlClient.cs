using System.Net.WebSockets;
using System.Text;
using DeskBeam.Core;

namespace DeskBeam;

internal enum ConnectionStatus
{
    Searching,
    Connecting,
    PairingRequired,
    Connected,
    Streaming,
}

internal sealed record StreamStartInfo(
    string Host, int WsPort, string SessionToken, string MacName,
    string Mode, string Codec, double Fps, int Width, int Height, bool Audio, bool Control)
{
    /// <summary>Video channel URL: control host + wsPort from stream_start (Protocol v2 §3.1).</summary>
    public Uri VideoUri => new MacEndpoint(Host, WsPort, null, null, "video").WebSocketUri;
}

internal sealed record PairResult(bool Success, string Message);

internal readonly record struct DisplayInfo(int Width, int Height, double DevicePixelRatio);

/// <summary>
/// Control channel (Protocol v1 §2): outgoing WebSocket to the Mac, hello → challenge → auth / pair,
/// 5 s ping keepalive with 15 s pong timeout, reconnect backoff 1 s → 2 s → 5 s.
/// All events are raised on background threads.
/// </summary>
internal sealed class ControlClient : IDisposable
{
    private static readonly TimeSpan[] Backoff = { TimeSpan.FromSeconds(1), TimeSpan.FromSeconds(2), TimeSpan.FromSeconds(5) };
    private static readonly TimeSpan ScanInterval = TimeSpan.FromSeconds(5);
    private static readonly TimeSpan PingInterval = TimeSpan.FromSeconds(5);
    private static readonly TimeSpan PongTimeout = TimeSpan.FromSeconds(15);
    private static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(5);
    private static readonly TimeSpan HandshakeTimeout = TimeSpan.FromSeconds(10);
    private static readonly TimeSpan PairTimeout = TimeSpan.FromSeconds(20);
    private static readonly TimeSpan UnpairedIdleTimeout = TimeSpan.FromMinutes(2);
    private const int MaxMessageBytes = 1024 * 1024;

    private readonly ConfigStore _store;
    private readonly MdnsDiscovery _discovery;
    private readonly Func<DisplayInfo> _display;
    private readonly CancellationTokenSource _cts = new();
    private readonly SemaphoreSlim _wake = new(0);
    private readonly object _gate = new();
    private readonly HashSet<string> _needsPairing = new(StringComparer.OrdinalIgnoreCase); // endpoint keys
    private readonly HashSet<string> _pairPromptShown = new(StringComparer.OrdinalIgnoreCase);

    private Session? _session;
    private MacEndpoint? _forcedTarget;
    private Task? _loop;
    private int _attempt;
    private string? _lastError;

    public ControlClient(ConfigStore store, MdnsDiscovery discovery, Func<DisplayInfo> display)
    {
        _store = store;
        _discovery = discovery;
        _display = display;
    }

    public event Action<ConnectionStatus, string>? StatusChanged;
    public event Action<StreamStartInfo>? StreamStarted;
    public event Action? StreamStopped;

    /// <summary>stream_options (audio, control) while streaming; null = unchanged.</summary>
    public event Action<bool?, bool?>? StreamOptionsChanged;

    /// <summary>(macName, host, port) of a Mac that is reachable but not paired with this PC yet.</summary>
    public event Action<string, string, int>? PairingRequired;

    public ConnectionStatus Status { get; private set; } = ConnectionStatus.Searching;
    public string StatusText { get; private set; } = "Starting…";

    /// <summary>Most recent unpaired Mac we know about (pre-selects the Pair dialog).</summary>
    public MacEndpoint? PendingPairEndpoint { get; private set; }

    private static string ClientName => Environment.MachineName;

    public void Start() => _loop ??= Task.Run(() => RunLoopAsync(_cts.Token));

    /// <summary>Drop the current connection and rescan (after settings / pairing changes).</summary>
    public void Reconnect()
    {
        lock (_gate)
        {
            _needsPairing.Clear();
            _pairPromptShown.Clear();
        }
        _session?.Abort();
        Kick();
    }

    /// <summary>Wakes the connection loop out of its backoff / scan wait.</summary>
    private void Kick()
    {
        if (_wake.CurrentCount == 0) _wake.Release();
    }

    public void Dispose()
    {
        _cts.Cancel();
        _session?.Abort();
        Kick();
        try { _loop?.Wait(TimeSpan.FromSeconds(2)); }
        catch (AggregateException) { }
    }

    // ------------------------------------------------------------------ outbound API

    public Task SendViewerClosedAsync()
    {
        var s = _session;
        if (s is { Streaming: true })
        {
            s.Streaming = false;
            SetStatus(ConnectionStatus.Connected, $"Connected to {s.DeviceName}");
        }
        return SendIfAuthenticatedAsync(Protocol.ViewerClosed());
    }

    public Task SendDisplayInfoAsync(int width, int height, double devicePixelRatio) =>
        SendIfAuthenticatedAsync(Protocol.DisplayInfo(width, height, devicePixelRatio));

    private async Task SendIfAuthenticatedAsync(string json)
    {
        var s = _session;
        if (s is not { Authenticated: true }) return;
        try { await SendAsync(s, json).ConfigureAwait(false); }
        catch (Exception) { /* connection is dying; the receive loop will reconnect */ }
    }

    /// <summary>
    /// Pairs with the Mac at host:port using the 6-digit code (Protocol v1 §2.4). The pair message goes over the
    /// control connection that received the challenge; on pair_ok that same connection is authenticated.
    /// </summary>
    public async Task<PairResult> PairAsync(string host, int port, string code, CancellationToken ct)
    {
        code = code.Trim();
        if (!Protocol.IsValidPairingCode(code))
            return new PairResult(false, "Enter the 6-digit code shown on your Mac.");

        var target = new MacEndpoint(host, port, null, null, "pair");
        Session? s;
        lock (_gate)
        {
            _needsPairing.Remove(target.Key);
            s = _session;
        }

        try
        {
            if (s is null || !s.Target.SameEndpoint(host, port) || s.Authenticated || !s.ChallengeReceived)
            {
                bool reuse = s is not null && s.Target.SameEndpoint(host, port) && !s.Authenticated;
                if (!reuse)
                {
                    _lastError = null;
                    _forcedTarget = target;
                    s?.Abort();
                    Kick();
                }

                s = await WaitForChallengedSessionAsync(host, port, ConnectTimeout + HandshakeTimeout, ct).ConfigureAwait(false);
                if (s is null)
                {
                    string why = string.IsNullOrEmpty(_lastError) ? "" : $" ({_lastError})";
                    return new PairResult(false, $"Could not reach DeskBeam on {MacEndpoint.FormatHost(host)}:{port}{why}.");
                }
            }

            if (s.Authenticated)
                return new PairResult(true, $"Already paired with {s.DeviceName}.");

            var tcs = new TaskCompletionSource<PairResult>(TaskCreationOptions.RunContinuationsAsynchronously);
            s.PendingPair = tcs;
            s.Cts.CancelAfter(PairTimeout);
            await SendAsync(s, Protocol.Pair(code, _store.Config.ClientId, ClientName)).ConfigureAwait(false);
            return await tcs.Task.WaitAsync(PairTimeout, ct).ConfigureAwait(false);
        }
        catch (TimeoutException)
        {
            return new PairResult(false, "The Mac did not answer. Please try again.");
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested)
        {
            return new PairResult(false, "Connection to the Mac was lost.");
        }
        catch (WebSocketException ex)
        {
            return new PairResult(false, $"Connection error: {ex.Message}");
        }
        catch (ObjectDisposedException)
        {
            return new PairResult(false, "Connection to the Mac was lost.");
        }
        finally
        {
            Interlocked.CompareExchange(ref _forcedTarget, null, target);
        }
    }

    // ponytail: 100 ms polling for "session reached challenge"; a TCS per session is the upgrade if it ever matters.
    private async Task<Session?> WaitForChallengedSessionAsync(string host, int port, TimeSpan timeout, CancellationToken ct)
    {
        var deadline = DateTime.UtcNow + timeout;
        while (DateTime.UtcNow < deadline)
        {
            ct.ThrowIfCancellationRequested();
            var s = _session;
            if (s is not null && s.Target.SameEndpoint(host, port))
            {
                if (s.ChallengeReceived || s.Authenticated) return s;
            }
            else
            {
                s?.Abort(); // loop picked another Mac before seeing the pairing target: drop it
            }
            await Task.Delay(100, ct).ConfigureAwait(false);
        }
        return null;
    }

    // ------------------------------------------------------------------ connection loop

    private async Task RunLoopAsync(CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            try
            {
                IReadOnlyList<MacEndpoint> targets;
                var forced = _forcedTarget;
                if (forced is not null)
                {
                    targets = new[] { forced };
                }
                else
                {
                    if (Status != ConnectionStatus.PairingRequired)
                        SetStatus(ConnectionStatus.Searching, "Searching for your Mac…");
                    targets = PickTargets(await _discovery.GetCandidatesAsync(ct).ConfigureAwait(false));
                }

                foreach (var target in targets)
                {
                    if (ct.IsCancellationRequested) break;
                    bool wasAuthenticated = await RunSessionAsync(target, ct).ConfigureAwait(false);
                    if (wasAuthenticated || _forcedTarget is not null) break;
                }

                TimeSpan delay = targets.Count == 0 ? ScanInterval : Backoff[Math.Min(_attempt++, Backoff.Length - 1)];
                if (_forcedTarget is not null) delay = TimeSpan.FromMilliseconds(200);
                await _wake.WaitAsync(delay, ct).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (ct.IsCancellationRequested)
            {
                break;
            }
            catch (Exception ex)
            {
                _lastError = ex.Message;
                try { await Task.Delay(Backoff[^1], ct).ConfigureAwait(false); }
                catch (OperationCanceledException) { break; }
            }
        }
    }

    private List<MacEndpoint> PickTargets(IReadOnlyList<MacEndpoint> candidates)
    {
        var paired = new List<MacEndpoint>();
        var unknown = new List<MacEndpoint>();
        MacEndpoint? unpaired = null;

        lock (_gate)
        {
            foreach (var c in candidates)
            {
                if (_needsPairing.Contains(c.Key)) continue;

                if (c.DeviceId is null)
                {
                    unknown.Add(c); // manual host: deviceId is only learned from the challenge
                }
                else if (_store.Config.FindPaired(c.DeviceId) is not null)
                {
                    paired.Add(c);
                }
                else
                {
                    unpaired ??= c; // advertised via mDNS but not paired: don't connect, just prompt
                }
            }
        }

        if (paired.Count == 0 && unknown.Count == 0 && unpaired is not null)
        {
            string name = unpaired.Name ?? unpaired.Host;
            PendingPairEndpoint = unpaired;
            SetStatus(ConnectionStatus.PairingRequired, $"{name} found — pairing required");
            NotifyPairingRequired(unpaired.DeviceId!, name, unpaired.Host, unpaired.Port);
        }

        paired.AddRange(unknown);
        return paired;
    }

    private void NotifyPairingRequired(string key, string name, string host, int port)
    {
        bool first;
        lock (_gate) first = _pairPromptShown.Add(key);
        if (first) PairingRequired?.Invoke(name, host, port);
    }

    /// <summary>Runs one control connection until it closes. Returns true if it was authenticated at some point.</summary>
    private async Task<bool> RunSessionAsync(MacEndpoint target, CancellationToken ct)
    {
        var session = new Session(target, CancellationTokenSource.CreateLinkedTokenSource(ct));
        CancellationToken token = session.Cts.Token;
        Task? pingTask = null;
        using var ws = new ClientWebSocket();
        ws.Options.Proxy = null; // LAN / Tailscale address: never route through a system HTTP proxy
        session.Ws = ws;

        try
        {
            SetStatus(ConnectionStatus.Connecting, $"Connecting to {target}…");
            session.Cts.CancelAfter(ConnectTimeout);
            await ws.ConnectAsync(target.WebSocketUri, token).ConfigureAwait(false);
            session.Cts.CancelAfter(HandshakeTimeout);

            lock (_gate) _session = session;

            var d = _display();
            await SendAsync(session, Protocol.HelloControl(
                _store.Config.ClientId, ClientName, AppVersion.Current.ToString(),
                d.Width, d.Height, d.DevicePixelRatio)).ConfigureAwait(false);

            while (true)
            {
                string? text = await ReceiveTextAsync(ws, token).ConfigureAwait(false);
                if (text is null) break; // Mac closed the connection

                var msg = Protocol.ParseInbound(text);
                if (msg is null) continue;

                await HandleMessageAsync(session, msg).ConfigureAwait(false);

                if (session.Authenticated && pingTask is null)
                    pingTask = PingLoopAsync(session);
            }
        }
        catch (OperationCanceledException) when (ct.IsCancellationRequested)
        {
            throw;
        }
        catch (Exception ex)
        {
            _lastError = ex is OperationCanceledException ? "timed out" : ex.Message;
        }
        finally
        {
            lock (_gate)
            {
                if (ReferenceEquals(_session, session)) _session = null;
                if (session.AwaitingPairing && !session.Authenticated) _needsPairing.Add(target.Key);
            }

            session.Abort();
            session.PendingPair?.TrySetResult(new PairResult(false, "Connection to the Mac was lost."));
            if (pingTask is not null)
            {
                try { await pingTask.ConfigureAwait(false); }
                catch (Exception) { }
            }
            session.Cts.Dispose();

            if (session.Streaming)
            {
                session.Streaming = false;
                StreamStopped?.Invoke();
            }
            if (session.Authenticated && !ct.IsCancellationRequested)
                SetStatus(ConnectionStatus.Searching, "Connection lost — reconnecting…");
        }

        return session.Authenticated;
    }

    private async Task HandleMessageAsync(Session s, InboundMessage msg)
    {
        switch (msg.Type)
        {
            case MessageTypes.Challenge:
            {
                s.DeviceId = msg.DeviceId?.ToLowerInvariant();
                s.DeviceName = string.IsNullOrWhiteSpace(msg.DeviceName) ? (s.Target.Name ?? s.Target.Host) : msg.DeviceName;
                s.PairingActive = msg.PairingActive ?? false;

                bool pairingRequested = _forcedTarget is { } f && s.Target.SameEndpoint(f.Host, f.Port);
                string? secret = pairingRequested ? null : _store.GetSecret(s.DeviceId);
                if (secret is not null && !string.IsNullOrEmpty(msg.Nonce))
                {
                    string hmac = HmacAuth.ComputeHex(secret, msg.Nonce);
                    await SendAsync(s, Protocol.Auth(hmac, _store.Config.ClientId, ClientName)).ConfigureAwait(false);
                }
                else
                {
                    EnterPairingRequired(s, notify: !pairingRequested);
                }
                s.ChallengeReceived = true;
                break;
            }

            case MessageTypes.AuthOk:
                MarkAuthenticated(s, msg.DeviceId, msg.DeviceName);
                break;

            case MessageTypes.AuthRequired:
                // Stored secret rejected (Mac forgot this PC) → pair again on this same connection.
                s.PairingActive = msg.PairingActive ?? false;
                EnterPairingRequired(s, notify: true);
                break;

            case MessageTypes.PairOk:
            {
                string? deviceId = (msg.DeviceId ?? s.DeviceId)?.ToLowerInvariant();
                if (!HmacAuth.IsHex64(msg.SharedSecret) || string.IsNullOrEmpty(deviceId))
                {
                    s.PendingPair?.TrySetResult(new PairResult(false, "The Mac sent an invalid pairing response."));
                    break;
                }

                string name = string.IsNullOrWhiteSpace(msg.DeviceName) ? (s.DeviceName ?? s.Target.Host) : msg.DeviceName;
                _store.UpsertPairedMac(deviceId, name, msg.SharedSecret!, s.Target.Host, s.Target.Port);
                MarkAuthenticated(s, deviceId, name); // pair_ok authenticates this connection (no separate auth)
                lock (_gate) _pairPromptShown.Remove(deviceId);
                if (PendingPairEndpoint?.SameEndpoint(s.Target.Host, s.Target.Port) == true) PendingPairEndpoint = null;
                s.PendingPair?.TrySetResult(new PairResult(true, $"Paired with {name}."));
                break;
            }

            case MessageTypes.PairError:
                s.Cts.CancelAfter(UnpairedIdleTimeout); // let the user retry with a new code on this connection
                s.PendingPair?.TrySetResult(new PairResult(false, string.IsNullOrWhiteSpace(msg.Reason) ? "Pairing failed." : msg.Reason));
                break;

            case MessageTypes.Pong:
                Interlocked.Exchange(ref s.LastPongTicks, Environment.TickCount64);
                break;

            case MessageTypes.StreamStart:
            {
                if (!s.Authenticated || string.IsNullOrEmpty(msg.SessionToken)) break;
                int wsPort = msg.WsPort is > 0 and <= 65535 ? msg.WsPort.Value : s.Target.Port;
                var info = new StreamStartInfo(
                    s.Target.Host, wsPort, msg.SessionToken, s.DeviceName ?? s.Target.Host,
                    msg.Mode ?? "mirror", msg.Codec ?? "h264", msg.Fps ?? 60, msg.Width ?? 0, msg.Height ?? 0,
                    msg.Audio ?? false, msg.Control ?? false);
                s.Streaming = true;
                SetStatus(ConnectionStatus.Streaming, $"Streaming from {info.MacName}");
                StreamStarted?.Invoke(info);
                break;
            }

            case MessageTypes.StreamOptions:
                if (s.Streaming) StreamOptionsChanged?.Invoke(msg.Audio, msg.Control);
                break;

            case MessageTypes.StreamStop:
                if (s.Streaming)
                {
                    s.Streaming = false;
                    StreamStopped?.Invoke();
                }
                if (s.Authenticated) SetStatus(ConnectionStatus.Connected, $"Connected to {s.DeviceName}");
                break;
        }
    }

    private void EnterPairingRequired(Session s, bool notify)
    {
        s.AwaitingPairing = true;
        if (s.PendingPair is null) s.Cts.CancelAfter(UnpairedIdleTimeout);

        string name = s.DeviceName ?? s.Target.Host;
        PendingPairEndpoint = s.Target with { DeviceId = s.DeviceId, Name = name };
        SetStatus(ConnectionStatus.PairingRequired, s.PairingActive
            ? $"Enter the pairing code shown on {name}"
            : $"Pairing required — start pairing on {name}");
        if (notify) NotifyPairingRequired(s.DeviceId ?? s.Target.Key, name, s.Target.Host, s.Target.Port);
    }

    private void MarkAuthenticated(Session s, string? deviceId, string? deviceName)
    {
        if (!string.IsNullOrEmpty(deviceId)) s.DeviceId = deviceId.ToLowerInvariant();
        if (!string.IsNullOrWhiteSpace(deviceName)) s.DeviceName = deviceName;
        s.Authenticated = true;
        s.AwaitingPairing = false;
        s.Cts.CancelAfter(Timeout.InfiniteTimeSpan); // no more handshake / pairing deadline
        _attempt = 0;
        _lastError = null;

        if (s.DeviceId is not null) _store.UpdateLastEndpoint(s.DeviceId, s.DeviceName, s.Target.Host, s.Target.Port);
        lock (_gate) _needsPairing.Remove(s.Target.Key);
        SetStatus(ConnectionStatus.Connected, $"Connected to {s.DeviceName}");
    }

    private async Task PingLoopAsync(Session s)
    {
        CancellationToken token = s.Cts.Token;
        Interlocked.Exchange(ref s.LastPongTicks, Environment.TickCount64);
        try
        {
            while (!token.IsCancellationRequested)
            {
                await Task.Delay(PingInterval, token).ConfigureAwait(false);
                long sincePong = Environment.TickCount64 - Interlocked.Read(ref s.LastPongTicks);
                if (sincePong > (long)PongTimeout.TotalMilliseconds)
                {
                    _lastError = "no pong for 15 s";
                    s.Abort(); // receive loop ends → reconnect with backoff
                    return;
                }
                await SendAsync(s, Protocol.Ping(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds())).ConfigureAwait(false);
            }
        }
        catch (OperationCanceledException) { }
        catch (Exception)
        {
            s.Abort();
        }
    }

    // ------------------------------------------------------------------ socket helpers

    private static async Task SendAsync(Session s, string json)
    {
        var ws = s.Ws ?? throw new InvalidOperationException("Not connected.");
        CancellationToken token = s.Cts.Token;
        byte[] bytes = Encoding.UTF8.GetBytes(json);
        await s.SendLock.WaitAsync(token).ConfigureAwait(false); // ClientWebSocket allows one send at a time
        try
        {
            await ws.SendAsync(new ArraySegment<byte>(bytes), WebSocketMessageType.Text, true, token).ConfigureAwait(false);
        }
        finally
        {
            s.SendLock.Release();
        }
    }

    /// <summary>Reads one complete text message (looping until EndOfMessage). Null when the peer closed.</summary>
    private static async Task<string?> ReceiveTextAsync(ClientWebSocket ws, CancellationToken token)
    {
        var buffer = new byte[16 * 1024];
        using var ms = new MemoryStream();
        while (true)
        {
            WebSocketReceiveResult r = await ws.ReceiveAsync(new ArraySegment<byte>(buffer), token).ConfigureAwait(false);
            if (r.MessageType == WebSocketMessageType.Close)
            {
                try { await ws.CloseOutputAsync(WebSocketCloseStatus.NormalClosure, string.Empty, CancellationToken.None).ConfigureAwait(false); }
                catch (Exception) { }
                return null;
            }

            ms.Write(buffer, 0, r.Count);
            if (ms.Length > MaxMessageBytes) throw new InvalidDataException("Control message too large.");
            if (!r.EndOfMessage) continue;

            if (r.MessageType == WebSocketMessageType.Text)
                return Encoding.UTF8.GetString(ms.GetBuffer(), 0, (int)ms.Length);

            ms.SetLength(0); // binary frames are not part of the control protocol: ignore
        }
    }

    private void SetStatus(ConnectionStatus status, string text)
    {
        Status = status;
        StatusText = text;
        StatusChanged?.Invoke(status, text);
    }

    private sealed class Session
    {
        public Session(MacEndpoint target, CancellationTokenSource cts)
        {
            Target = target;
            Cts = cts;
        }

        public MacEndpoint Target { get; }
        public CancellationTokenSource Cts { get; }
        public ClientWebSocket? Ws { get; set; }
        public SemaphoreSlim SendLock { get; } = new(1, 1);

        public volatile bool ChallengeReceived;
        public volatile bool Authenticated;
        public volatile bool Streaming;
        public volatile bool AwaitingPairing;
        public bool PairingActive;
        public string? DeviceId;
        public string? DeviceName;
        public long LastPongTicks;
        public volatile TaskCompletionSource<PairResult>? PendingPair;

        public void Abort()
        {
            try { Cts.Cancel(); }
            catch (ObjectDisposedException) { }
        }
    }
}

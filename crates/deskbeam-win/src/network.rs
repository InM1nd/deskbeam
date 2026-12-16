//! Discovery (mDNS + manual host + last known endpoints), the control channel (Protocol §2) and the
//! video/audio/input channel (Protocol §3) plus its dedicated audio socket (Protocol §4) and the cursor shape /
//! frame ack messages on it (Protocol §5). Runs on the tokio runtime; reports to the UI via `ui::post`.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deskbeam_core::audio_ring::JitterBuffer;
use deskbeam_core::auth;
use deskbeam_core::endpoint::{self, format_host, ws_url, Endpoint, Source};
use deskbeam_core::frames::{self, AudioFrame, Frame, FORMAT_I16LE};
use deskbeam_core::protocol::{self, Codec, CursorMsg, Inbound, SERVICE_TYPE};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::Notify;
use tokio::time::{interval_at, sleep, sleep_until, timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async, WebSocketStream};

use crate::display;
use crate::storage::{log, Store};
use crate::ui::{self, Status, StreamInfo, UiEvent};
use crate::video::DecoderMsg;

const BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5)];
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const PONG_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PAIR_TIMEOUT: Duration = Duration::from_secs(20);
const UNPAIRED_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// TCP connect probe per advertised address when a Mac has several (Wi-Fi + wired link).
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);
/// Audio socket reconnect delays: an older Mac that rejects role "audio" is not hammered every second.
const AUDIO_BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5)];

type Ws = WebSocketStream<TcpStream>;
type WsTx = SplitSink<Ws, Message>;

/// Opens `ws://host:port/` with TCP_NODELAY.
async fn connect(host: &str, port: u16) -> Result<Ws, String> {
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);
    let (ws, _) = timeout(CONNECT_TIMEOUT, client_async(ws_url(host, port), tcp))
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|e| e.to_string())?;
    Ok(ws)
}

async fn send(tx: &mut WsTx, text: String) -> Result<(), String> {
    tx.send(Message::Text(text)).await.map_err(|e| e.to_string())
}

fn client_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".to_string())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400)
}

/// Microseconds on a process-wide monotonic clock (video frame arrival stamps).
fn mono_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// A Mac advertising several addresses (e.g. Wi-Fi 10.0.0.x and a USB-C / Thunderbolt Bridge / Ethernet link):
/// probe TCP connect time to all of them in parallel and dial the fastest, so a plugged-in cable wins.
async fn fastest_host(target: &Endpoint) -> String {
    if target.alt_hosts.is_empty() {
        return target.host.clone();
    }
    let hosts = std::iter::once(&target.host).chain(&target.alt_hosts);
    let probes = futures_util::future::join_all(hosts.map(|h| async move {
        let started = Instant::now();
        let ok = matches!(timeout(PROBE_TIMEOUT, TcpStream::connect((h.as_str(), target.port))).await, Ok(Ok(_)));
        (h.clone(), ok.then(|| started.elapsed()))
    }))
    .await;
    let summary: Vec<String> = probes
        .iter()
        .map(|(h, rtt)| match rtt {
            Some(d) => format!("{h} {:.1} ms", d.as_secs_f64() * 1000.0),
            None => format!("{h} unreachable"),
        })
        .collect();
    match endpoint::fastest(&probes) {
        Some((host, rtt)) => {
            log(&format!("network: {} → {host} (lowest RTT {:.1} ms; {})", target.label(), rtt.as_secs_f64() * 1000.0, summary.join(", ")));
            host
        }
        None => target.host.clone(),
    }
}

// ------------------------------------------------------------------ discovery

pub struct Discovery {
    found: Mutex<HashMap<String, Endpoint>>,
    pub changed: Notify,
    _daemon: Option<ServiceDaemon>,
}

impl Discovery {
    /// Starts browsing `_deskbeam._tcp.local.` (mDNS can be blocked on some networks: manual/last endpoints still work).
    pub fn start() -> Arc<Discovery> {
        let daemon = ServiceDaemon::new().ok();
        let events = daemon.as_ref().and_then(|d| d.browse(SERVICE_TYPE).ok());
        let disc = Arc::new(Discovery { found: Mutex::new(HashMap::new()), changed: Notify::new(), _daemon: daemon });
        if let Some(rx) = events {
            let d = disc.clone();
            std::thread::spawn(move || {
                while let Ok(ev) = rx.recv() {
                    d.on_event(ev);
                }
            });
        }
        disc
    }

    fn on_event(&self, ev: ServiceEvent) {
        match ev {
            ServiceEvent::ServiceResolved(info) => {
                // Protocol TXT: v=1, name=<Mac name>, id=<12-hex device id>
                if info.get_property_val_str("v") != Some("1") || info.get_port() == 0 {
                    return;
                }
                let mut v4: Vec<IpAddr> = info.get_addresses().iter().copied().filter(IpAddr::is_ipv4).collect();
                v4.sort(); // stable primary address, so the endpoint key does not flap between resolves
                let Some(ip) = v4.first().copied().or_else(|| pick_address(info.get_addresses().iter().copied())) else { return };
                let fullname = info.get_fullname().to_string();
                let instance = fullname.split("._deskbeam").next().unwrap_or(&fullname).to_string();
                let name = info.get_property_val_str("name").filter(|n| !n.trim().is_empty()).map(str::to_string).unwrap_or(instance);
                let mut e = Endpoint::new(&ip.to_string(), info.get_port(), Source::Mdns);
                e.device_id = info.get_property_val_str("id").filter(|i| !i.is_empty()).map(|i| i.to_ascii_lowercase());
                e.name = Some(name);
                e.alt_hosts = v4.iter().skip(1).map(IpAddr::to_string).collect();
                self.found.lock().unwrap().insert(fullname, e);
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                if self.found.lock().unwrap().remove(&fullname).is_none() {
                    return;
                }
            }
            _ => return,
        }
        self.changed.notify_one();
        ui::post(UiEvent::Discovered(self.discovered()));
    }

    pub fn discovered(&self) -> Vec<Endpoint> {
        let mut list: Vec<Endpoint> = self.found.lock().unwrap().values().cloned().collect();
        list.sort_by(|a, b| a.label().cmp(&b.label()));
        list
    }

    /// mDNS results, then the manual host, then last-known endpoints of paired Macs (deduplicated).
    fn candidates(&self, cfg: &deskbeam_core::config::Config) -> Vec<Endpoint> {
        let mut list = self.discovered();
        if let Some((host, port)) = cfg.manual_host.as_deref().and_then(deskbeam_core::endpoint::parse_host_port) {
            list.push(Endpoint::new(&host, port, Source::Manual));
        }
        for m in &cfg.paired_macs {
            if let Some((host, port)) = m.last_endpoint() {
                let mut e = Endpoint::new(&host, port, Source::Last);
                e.device_id = Some(m.device_id.to_ascii_lowercase());
                e.name = Some(m.device_name.clone());
                list.push(e);
            }
        }
        let mut seen = HashSet::new();
        list.retain(|e| seen.insert(e.key()));
        list
    }
}

/// Prefer IPv4 (a link-local IPv6 needs a scope id that a ws:// URL cannot carry).
fn pick_address(addrs: impl Iterator<Item = IpAddr>) -> Option<IpAddr> {
    let all: Vec<IpAddr> = addrs.collect();
    all.iter().copied().find(IpAddr::is_ipv4).or_else(|| {
        all.into_iter().find(|a| match a {
            IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
            IpAddr::V4(_) => false,
        })
    })
}

// ------------------------------------------------------------------ control channel

pub enum NetCmd {
    Pair { host: String, port: u16, code: String },
    /// Drop the connection and rescan (after settings / unpairing).
    Reconnect,
    ViewerClosed,
    /// Preferred monitor changed: send display_info.
    DisplayInfo,
    /// Local clipboard text for the Mac (only sent on an authenticated connection).
    Clipboard(String),
}

struct PendingPair {
    host: String,
    port: u16,
    code: String,
    deadline: Instant,
}

struct Session {
    target: Endpoint,
    /// Address actually dialed (the fastest of the target's addresses); video and audio sockets use it too.
    host: String,
    device_id: Option<String>,
    device_name: String,
    challenged: bool,
    authed: bool,
    awaiting_pairing: bool,
    pairing_active: bool,
    streaming: bool,
    last_pong: Instant,
    deadline: Option<Instant>,
}

enum Flow {
    Continue,
    Exit,
}

struct Control {
    store: Arc<Store>,
    disc: Arc<Discovery>,
    codecs: Vec<Codec>,
    rx: UnboundedReceiver<NetCmd>,
    client_name: String,
    needs_pairing: HashSet<String>,
    prompted: HashSet<String>,
    forced: Option<Endpoint>,
    pair: Option<PendingPair>,
    attempt: usize,
    last_error: Option<String>,
    status: Status,
}

/// Starts the control loop; the returned sender drives it.
pub fn start(rt: &tokio::runtime::Runtime, store: Arc<Store>, disc: Arc<Discovery>, codecs: Vec<Codec>) -> UnboundedSender<NetCmd> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let control = Control {
        store,
        disc,
        codecs,
        rx,
        client_name: client_name(),
        needs_pairing: HashSet::new(),
        prompted: HashSet::new(),
        forced: None,
        pair: None,
        attempt: 0,
        last_error: None,
        status: Status::Searching,
    };
    rt.spawn(control.run());
    tx
}

impl Control {
    fn set_status(&mut self, status: Status, text: String) {
        self.status = status;
        ui::post(UiEvent::Status(status, text));
    }

    fn finish_pair(&mut self, ok: bool, message: String) {
        if self.pair.take().is_some() {
            ui::post(UiEvent::PairResult { ok, message });
        }
        self.forced = None;
    }

    fn pair_targets(&self, target: &Endpoint) -> bool {
        self.pair.as_ref().is_some_and(|p| target.same(&p.host, p.port))
    }

    async fn run(mut self) {
        loop {
            if let Some(p) = &self.pair {
                if Instant::now() >= p.deadline {
                    let why = self.last_error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default();
                    let msg = format!("Could not reach DeskBeam on {}:{}{why}.", format_host(&p.host), p.port);
                    self.finish_pair(false, msg);
                }
            }

            let targets = match self.forced.clone() {
                Some(f) => vec![f],
                None => {
                    if self.status != Status::PairingRequired {
                        self.set_status(Status::Searching, "Searching for your Mac…".into());
                    }
                    let candidates = self.disc.candidates(&self.store.get());
                    self.pick_targets(candidates)
                }
            };

            for t in &targets {
                match self.session(t.clone()).await {
                    None => return, // command channel closed: app is exiting
                    Some(authed) => {
                        if authed || self.forced.is_some() {
                            break;
                        }
                    }
                }
            }

            let delay = if self.forced.is_some() {
                Duration::from_millis(200)
            } else if targets.is_empty() {
                SCAN_INTERVAL
            } else {
                let d = BACKOFF[self.attempt.min(BACKOFF.len() - 1)];
                self.attempt += 1;
                d
            };
            tokio::select! {
                _ = sleep(delay) => {}
                _ = self.disc.changed.notified(), if self.forced.is_none() => {}
                cmd = self.rx.recv() => match cmd {
                    None => return,
                    Some(c) => self.idle_cmd(c),
                },
            }
        }
    }

    fn pick_targets(&mut self, candidates: Vec<Endpoint>) -> Vec<Endpoint> {
        let cfg = self.store.get();
        let mut paired = Vec::new();
        let mut unknown = Vec::new();
        let mut unpaired: Option<Endpoint> = None;
        for c in candidates {
            if self.needs_pairing.contains(&c.key()) {
                continue;
            }
            match c.device_id.as_deref() {
                None => unknown.push(c), // manual host: deviceId is only learned from the challenge
                Some(id) if cfg.find_paired(id).is_some() => paired.push(c),
                Some(_) => {
                    if unpaired.is_none() {
                        unpaired = Some(c); // advertised but not paired: don't connect, just prompt
                    }
                }
            }
        }
        if paired.is_empty() && unknown.is_empty() {
            if let Some(u) = unpaired {
                let name = u.name.clone().unwrap_or_else(|| u.host.clone());
                self.set_status(Status::PairingRequired, format!("{name} found — pairing required"));
                let notify = self.prompted.insert(u.device_id.clone().unwrap_or_else(|| u.key()));
                ui::post(UiEvent::PairingRequired { name, endpoint: u, notify });
            }
        }
        paired.extend(unknown);
        paired
    }

    fn idle_cmd(&mut self, cmd: NetCmd) {
        match cmd {
            NetCmd::Pair { host, port, code } => {
                if !protocol::is_valid_pairing_code(&code) {
                    ui::post(UiEvent::PairResult { ok: false, message: "Enter the 6-digit code shown on your Mac.".into() });
                    return;
                }
                let target = Endpoint::new(&host, port, Source::Pair);
                self.needs_pairing.remove(&target.key());
                self.last_error = None;
                self.pair = Some(PendingPair { host, port, code, deadline: Instant::now() + CONNECT_TIMEOUT + HANDSHAKE_TIMEOUT + PAIR_TIMEOUT });
                self.forced = Some(target);
            }
            NetCmd::Reconnect => {
                self.needs_pairing.clear();
                self.prompted.clear();
            }
            NetCmd::ViewerClosed | NetCmd::DisplayInfo | NetCmd::Clipboard(_) => {}
        }
    }

    /// One control connection until it closes. None = app exiting, Some(true) = was authenticated.
    async fn session(&mut self, target: Endpoint) -> Option<bool> {
        self.set_status(Status::Connecting, format!("Connecting to {}…", target.label()));
        let host = fastest_host(&target).await;
        let ws = match connect(&host, target.port).await {
            Ok(ws) => ws,
            Err(e) => {
                if self.pair_targets(&target) {
                    let msg = format!("Could not reach DeskBeam on {}:{} ({e}).", format_host(&target.host), target.port);
                    self.finish_pair(false, msg);
                }
                self.last_error = Some(e);
                return Some(false);
            }
        };
        let (mut tx, mut rx) = ws.split();

        let mut s = Session {
            device_id: target.device_id.clone(),
            device_name: target.name.clone().unwrap_or_else(|| target.host.clone()),
            target,
            host,
            challenged: false,
            authed: false,
            awaiting_pairing: false,
            pairing_active: false,
            streaming: false,
            last_pong: Instant::now(),
            deadline: Some(Instant::now() + HANDSHAKE_TIMEOUT),
        };

        let cfg = self.store.get();
        let mon = display::preferred(cfg.preferred_monitor.as_deref());
        let hello = protocol::hello_control(&cfg.client_id, &self.client_name, crate::VERSION, mon.width, mon.height, mon.scale(), &self.codecs);
        let mut quit = false;
        if let Err(e) = send(&mut tx, hello).await {
            self.last_error = Some(e);
        } else {
            let mut ping = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
            ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                let deadline = s.deadline.unwrap_or_else(far_future);
                tokio::select! {
                    msg = rx.next() => match msg {
                        Some(Ok(Message::Text(text))) => {
                            if let Some(m) = Inbound::parse(&text) {
                                if let Err(e) = self.on_message(&mut s, m, &mut tx).await {
                                    self.last_error = Some(e);
                                    break;
                                }
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            self.last_error = Some(e.to_string());
                            break;
                        }
                    },
                    _ = ping.tick(), if s.authed => {
                        if s.last_pong.elapsed() > PONG_TIMEOUT {
                            self.last_error = Some("no pong for 15 s".into());
                            break;
                        }
                        if let Err(e) = send(&mut tx, protocol::ping(now_ms())).await {
                            self.last_error = Some(e);
                            break;
                        }
                    }
                    _ = sleep_until(deadline), if s.deadline.is_some() => {
                        self.last_error = Some("timed out".into());
                        break;
                    }
                    cmd = self.rx.recv() => match cmd {
                        None => {
                            quit = true;
                            break;
                        }
                        Some(c) => {
                            if let Flow::Exit = self.session_cmd(c, &mut s, &mut tx).await {
                                break;
                            }
                        }
                    },
                }
            }
        }
        let _ = tx.close().await;

        if s.awaiting_pairing && !s.authed {
            self.needs_pairing.insert(s.target.key());
        }
        if self.pair_targets(&s.target) {
            let msg = if self.last_error.as_deref() == Some("timed out") {
                "The Mac did not answer. Please try again.".to_string()
            } else {
                "Connection to the Mac was lost.".to_string()
            };
            self.finish_pair(false, msg);
        }
        if s.streaming {
            ui::post(UiEvent::StreamStopped);
        }
        if quit {
            return None;
        }
        if s.authed {
            self.set_status(Status::Searching, "Connection lost — reconnecting…".into());
        }
        Some(s.authed)
    }

    async fn on_message(&mut self, s: &mut Session, m: Inbound, tx: &mut WsTx) -> Result<(), String> {
        match m.kind.as_str() {
            "challenge" => {
                if let Some(id) = m.device_id.as_deref().filter(|i| !i.is_empty()) {
                    s.device_id = Some(id.to_ascii_lowercase());
                }
                if let Some(n) = m.device_name.as_deref().filter(|n| !n.trim().is_empty()) {
                    s.device_name = n.to_string();
                }
                s.pairing_active = m.pairing_active.unwrap_or(false);
                s.challenged = true;
                if self.pair_targets(&s.target) {
                    let code = self.pair.as_ref().map(|p| p.code.clone()).unwrap_or_default();
                    let cfg = self.store.get();
                    send(tx, protocol::pair(&code, &cfg.client_id, &self.client_name)).await?;
                    s.deadline = Some(Instant::now() + PAIR_TIMEOUT);
                } else {
                    let secret = s.device_id.as_deref().and_then(|id| self.store.secret(id));
                    match (secret, m.nonce.as_deref().filter(|n| !n.is_empty())) {
                        (Some(secret), Some(nonce)) => {
                            let cfg = self.store.get();
                            send(tx, protocol::auth(&auth::hmac_hex(&secret, nonce), &cfg.client_id, &self.client_name)).await?;
                        }
                        _ => self.enter_pairing_required(s),
                    }
                }
            }
            "auth_ok" => self.mark_authenticated(s, m.device_id.as_deref(), m.device_name.as_deref()),
            "auth_required" => {
                // Stored secret rejected (the Mac forgot this PC): pair again on this connection.
                s.pairing_active = m.pairing_active.unwrap_or(false);
                self.enter_pairing_required(s);
            }
            "pair_ok" => {
                let device_id = m.device_id.as_deref().filter(|i| !i.is_empty()).map(str::to_ascii_lowercase).or_else(|| s.device_id.clone());
                let secret = m.shared_secret.as_deref().filter(|x| auth::is_hex64(x));
                match (device_id, secret) {
                    (Some(id), Some(secret)) => {
                        let name = m.device_name.as_deref().filter(|n| !n.trim().is_empty()).map(str::to_string).unwrap_or_else(|| s.device_name.clone());
                        self.store.upsert_paired(&id, &name, secret, &s.target.host, s.target.port);
                        self.mark_authenticated(s, Some(&id), Some(&name)); // pair_ok authenticates this connection
                        self.prompted.remove(&id);
                        self.finish_pair(true, format!("Paired with {name}."));
                    }
                    _ => self.finish_pair(false, "The Mac sent an invalid pairing response.".into()),
                }
            }
            "pair_error" => {
                s.deadline = Some(Instant::now() + UNPAIRED_IDLE_TIMEOUT); // the user may retry with a new code
                let reason = m.reason.filter(|r| !r.trim().is_empty()).unwrap_or_else(|| "Pairing failed.".into());
                self.finish_pair(false, reason);
            }
            "pong" => s.last_pong = Instant::now(),
            "stream_start" => {
                let Some(token) = m.session_token.clone().filter(|t| !t.is_empty()) else { return Ok(()) };
                if !s.authed {
                    return Ok(());
                }
                let ws_port = m.ws_port.and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).unwrap_or(s.target.port);
                let info = StreamInfo {
                    host: s.host.clone(),
                    ws_port,
                    session_token: token,
                    mac_name: s.device_name.clone(),
                    mode: m.mode.clone().unwrap_or_else(|| "mirror".into()),
                    codec: m.codec_kind(),
                    width: m.width.unwrap_or(0).clamp(0, 16384) as u32,
                    height: m.height.unwrap_or(0).clamp(0, 16384) as u32,
                    audio: m.audio.unwrap_or(false),
                    control: m.control.unwrap_or(false),
                };
                s.streaming = true;
                self.set_status(Status::Streaming, format!("Streaming from {}", s.device_name));
                ui::post(UiEvent::StreamStarted(info));
            }
            "stream_options" => {
                if s.streaming {
                    ui::post(UiEvent::StreamOptions { audio: m.audio, control: m.control });
                }
            }
            "clipboard" => {
                if let (true, Some(text)) = (s.authed, m.text) {
                    ui::post(UiEvent::ClipboardFromMac(text));
                }
            }
            "stream_stop" => {
                if s.streaming {
                    s.streaming = false;
                    ui::post(UiEvent::StreamStopped);
                }
                if s.authed {
                    self.set_status(Status::Connected, format!("Connected to {}", s.device_name));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn enter_pairing_required(&mut self, s: &mut Session) {
        s.awaiting_pairing = true;
        if self.pair.is_none() {
            s.deadline = Some(Instant::now() + UNPAIRED_IDLE_TIMEOUT);
        }
        let name = s.device_name.clone();
        let text = if s.pairing_active {
            format!("Enter the pairing code shown on {name}")
        } else {
            format!("Pairing required — start pairing on {name}")
        };
        self.set_status(Status::PairingRequired, text);
        let mut endpoint = s.target.clone();
        endpoint.device_id = s.device_id.clone();
        endpoint.name = Some(name.clone());
        let notify = self.prompted.insert(s.device_id.clone().unwrap_or_else(|| s.target.key()));
        ui::post(UiEvent::PairingRequired { name, endpoint, notify });
    }

    fn mark_authenticated(&mut self, s: &mut Session, device_id: Option<&str>, device_name: Option<&str>) {
        if let Some(id) = device_id.filter(|i| !i.is_empty()) {
            s.device_id = Some(id.to_ascii_lowercase());
        }
        if let Some(n) = device_name.filter(|n| !n.trim().is_empty()) {
            s.device_name = n.to_string();
        }
        s.authed = true;
        s.awaiting_pairing = false;
        s.deadline = None; // no more handshake / pairing deadline
        s.last_pong = Instant::now();
        self.attempt = 0;
        self.last_error = None;
        if let Some(id) = &s.device_id {
            self.store.update_last_endpoint(id, Some(&s.device_name), &s.target.host, s.target.port);
        }
        self.needs_pairing.remove(&s.target.key());
        self.set_status(Status::Connected, format!("Connected to {}", s.device_name));
    }

    async fn session_cmd(&mut self, cmd: NetCmd, s: &mut Session, tx: &mut WsTx) -> Flow {
        match cmd {
            NetCmd::Pair { host, port, code } => {
                if !protocol::is_valid_pairing_code(&code) {
                    ui::post(UiEvent::PairResult { ok: false, message: "Enter the 6-digit code shown on your Mac.".into() });
                    return Flow::Continue;
                }
                if s.target.same(&host, port) {
                    if s.authed {
                        ui::post(UiEvent::PairResult { ok: true, message: format!("Already paired with {}.", s.device_name) });
                        return Flow::Continue;
                    }
                    self.needs_pairing.remove(&s.target.key());
                    let deadline = Instant::now() + PAIR_TIMEOUT + HANDSHAKE_TIMEOUT;
                    self.pair = Some(PendingPair { host, port, code: code.clone(), deadline });
                    if s.challenged {
                        let cfg = self.store.get();
                        if send(tx, protocol::pair(&code, &cfg.client_id, &self.client_name)).await.is_err() {
                            return Flow::Exit;
                        }
                        s.deadline = Some(Instant::now() + PAIR_TIMEOUT);
                    }
                    Flow::Continue
                } else {
                    self.idle_cmd(NetCmd::Pair { host, port, code });
                    Flow::Exit
                }
            }
            NetCmd::Reconnect => {
                self.idle_cmd(NetCmd::Reconnect);
                Flow::Exit
            }
            NetCmd::ViewerClosed => {
                if s.streaming {
                    s.streaming = false;
                    self.set_status(Status::Connected, format!("Connected to {}", s.device_name));
                }
                if s.authed && send(tx, protocol::viewer_closed()).await.is_err() {
                    return Flow::Exit;
                }
                Flow::Continue
            }
            NetCmd::DisplayInfo => {
                if s.authed {
                    let mon = display::preferred(self.store.get().preferred_monitor.as_deref());
                    if send(tx, protocol::display_info(mon.width, mon.height, mon.scale())).await.is_err() {
                        return Flow::Exit;
                    }
                }
                Flow::Continue
            }
            NetCmd::Clipboard(text) => {
                if s.authed && send(tx, protocol::clipboard(&text)).await.is_err() {
                    return Flow::Exit;
                }
                Flow::Continue
            }
        }
    }
}

// ------------------------------------------------------------------ video + audio + input channel

/// Aborts the task when dropped: the audio socket lives exactly as long as its video connection.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct VideoSink {
    pub decoder: mpsc::Sender<DecoderMsg>,
    pub audio: Arc<Mutex<JitterBuffer>>,
}

/// Runs until `input` closes (viewer gone) or the task is aborted; reconnects after 1 s on drops.
pub async fn run_video(info: StreamInfo, width: u32, height: u32, sink: VideoSink, mut input: UnboundedReceiver<String>) {
    loop {
        if let Ok(ws) = connect(&info.host, info.ws_port).await {
            let (mut tx, mut rx) = ws.split();
            if send(&mut tx, protocol::hello_video(&info.session_token, width, height)).await.is_ok() {
                // Dedicated audio socket (Protocol §4): audio never waits behind a large keyframe on this one.
                // Dropped (aborted) when this connection ends, the viewer closes or the stream stops.
                let _audio = AbortOnDrop(tokio::spawn(run_audio(info.host.clone(), info.ws_port, info.session_token.clone(), sink.audio.clone())));
                loop {
                    tokio::select! {
                        msg = rx.next() => match msg {
                            Some(Ok(Message::Binary(data))) => on_binary(data, &sink),
                            Some(Ok(Message::Text(text))) => on_text(&text, &sink),
                            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                            Some(Ok(_)) => {}
                        },
                        out = input.recv() => match out {
                            Some(text) => {
                                if send(&mut tx, text).await.is_err() {
                                    break;
                                }
                            }
                            None => return,
                        },
                    }
                }
            }
        }
        // ponytail: fixed 1 s retry while the viewer is open; stream_stop on the control channel ends it.
        tokio::select! {
            _ = sleep(Duration::from_secs(1)) => {}
            out = input.recv() => {
                if out.is_none() {
                    return;
                }
            }
        }
    }
}

/// Protocol §4 audio socket: reconnects on its own while the video connection that spawned it is alive.
async fn run_audio(host: String, port: u16, session_token: String, audio: Arc<Mutex<JitterBuffer>>) {
    let mut attempt = 0;
    loop {
        if let Ok(ws) = connect(&host, port).await {
            let (mut tx, mut rx) = ws.split();
            if send(&mut tx, protocol::hello_audio(&session_token)).await.is_ok() {
                // Reading keeps tungstenite answering pings.
                while let Some(Ok(msg)) = rx.next().await {
                    match msg {
                        Message::Binary(data) => {
                            if let Some(Frame::Audio(a)) = frames::parse(&data) {
                                push_audio(&a, &audio);
                                attempt = 0; // the Mac speaks role "audio": reconnect quickly after a drop
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }
        sleep(AUDIO_BACKOFF[attempt.min(AUDIO_BACKOFF.len() - 1)]).await;
        attempt += 1;
    }
}

fn push_audio(a: &AudioFrame, buffer: &Mutex<JitterBuffer>) {
    if a.format == FORMAT_I16LE && a.channels == 2 && a.sample_rate == 48000 {
        buffer.lock().unwrap().push(frames::pcm_i16le(a.payload));
    }
}

fn on_binary(data: Vec<u8>, sink: &VideoSink) {
    let arrival_us = mono_us();
    let video = match frames::parse(&data) {
        Some(Frame::Video(v)) => Some((v.is_keyframe(), v.timestamp_us, v.seq)),
        Some(Frame::Audio(a)) => {
            push_audio(&a, &sink.audio); // older Macs (no audio socket) still send audio here
            None
        }
        None => None,
    };
    if let Some((key, ts_us, seq)) = video {
        let _ = sink.decoder.send(DecoderMsg::Frame { key, ts_us, seq, arrival_us, data });
    }
}

fn on_text(text: &str, sink: &VideoSink) {
    let Some(m) = Inbound::parse(text) else { return };
    match m.kind.as_str() {
        "video_config" => {
            let codec = m.codec_kind();
            let width = m.width.unwrap_or(0).clamp(0, 16384) as u32;
            let height = m.height.unwrap_or(0).clamp(0, 16384) as u32;
            let fps = m.fps.unwrap_or(60.0);
            let _ = sink.decoder.send(DecoderMsg::Config { codec, width, height, fps });
            ui::post(UiEvent::VideoConfig { codec, width, height });
            ui::post(UiEvent::StreamOptions { audio: m.audio, control: m.control });
        }
        "stream_options" => ui::post(UiEvent::StreamOptions { audio: m.audio, control: m.control }),
        "cursor" => {
            // Base64 decoding + validation here, off the UI thread; the viewer builds the HICON.
            if let Some(c) = CursorMsg::parse(text) {
                let image = c.image();
                ui::post(UiEvent::Cursor { visible: c.visible, hash: c.hash.filter(|h| !h.is_empty() && h.len() <= 64), image });
            }
        }
        _ => {}
    }
}

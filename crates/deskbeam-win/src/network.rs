//! Discovery (mDNS + manual host + last known endpoints), the control channel (Protocol §2) and the
//! video/audio/input channel (Protocol §3) plus its dedicated audio socket (Protocol §4) and the cursor shape /
//! frame ack messages on it (Protocol §5), and the start / stop of Open PC sessions (Protocol §6.1, the session
//! itself is `host`). Every socket is a protocol v3 secure socket (`secure_ws`).
//! Runs on the tokio runtime; reports to the UI via `ui::post`.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deskbeam_core::audio_ring::JitterBuffer;
use deskbeam_core::endpoint::{self, format_host, Endpoint, Source};
use deskbeam_core::frames::{self, AudioFrame, Frame, FORMAT_I16LE};
use deskbeam_core::pc::PcStart;
use deskbeam_core::protocol::{self, Codec, CursorMsg, HostInfo, Inbound};
use deskbeam_core::secure::{self, Message as Plain, Welcome};
use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::{oneshot, Notify};
use tokio::time::{interval_at, sleep, sleep_until, timeout, Instant, MissedTickBehavior};

use crate::display;
use crate::host;
use crate::lang::{t, tf};
use crate::secure_ws::{connect_secure, ConnectError, Key, SecureRx, SecureTx};
use crate::storage::{log, Store};
use crate::ui::{self, Status, StreamInfo, UiEvent};
use crate::video::DecoderMsg;

const BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5)];
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const PONG_TIMEOUT: Duration = Duration::from_secs(15);
/// After the secure opening: time for `auth_ok`, or for `pair_ok` on a pairing connection.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const PAIR_TIMEOUT: Duration = Duration::from_secs(20);
/// Opening (10 s) + pair_ok, for the pairing dialog's overall deadline.
const PAIR_DEADLINE: Duration = Duration::from_secs(5 + 10 + 20);
/// TCP connect probe per advertised address when a Mac has several (Wi-Fi + wired link).
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const AUDIO_BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5)];

pub fn client_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".to_string())
}

pub fn now_ms() -> u64 {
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
    /// What the UI is told after every change.
    event: fn(Vec<Endpoint>) -> UiEvent,
    _daemon: Option<ServiceDaemon>,
}

impl Discovery {
    /// Starts browsing `service`: the Macs' or the TVs' (mDNS can be blocked on some networks: manual/last endpoints still work).
    pub fn start(service: &str, event: fn(Vec<Endpoint>) -> UiEvent) -> Arc<Discovery> {
        let daemon = ServiceDaemon::new().ok();
        let events = daemon.as_ref().and_then(|d| d.browse(service).ok());
        let disc = Arc::new(Discovery { found: Mutex::new(HashMap::new()), changed: Notify::new(), event, _daemon: daemon });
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
                // Protocol TXT: v=3, name=<Mac name>, id=<12-hex device id>. Older Macs are listed too, so the user
                // is told to update Cyclop instead of seeing nothing.
                if info.get_port() == 0 {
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
                e.outdated = info.get_property_val_str("v") != Some("3");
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
        ui::post((self.event)(self.discovered()));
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
    /// `code`: as typed; normalised (12 characters) before use.
    Pair { host: String, port: u16, code: String },
    /// Drop the connection and rescan (after settings / unpairing).
    Reconnect,
    ViewerClosed,
    /// Preferred monitor changed: send display_info.
    DisplayInfo,
    /// Local clipboard text for the Mac (only sent on an authenticated connection).
    Clipboard(String),
    /// "Allow paired Macs to open this PC" changed: send host_info (and end a running session when turned off).
    HostInfo,
    /// Tray "Stop remote session".
    StopHost,
}

/// What a Mac's media sockets authenticate with: the clientId and secret of its control connection.
#[derive(Clone)]
pub struct MediaAuth {
    pub client_id: String,
    pub device_id: String,
    pub psk: [u8; 32],
}

impl MediaAuth {
    pub fn key(&self) -> Key<'_> {
        Key::Paired { device_id: &self.device_id, psk: self.psk }
    }
}

impl std::fmt::Debug for MediaAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MediaAuth {{ device_id: {}, .. }}", self.device_id) // never the secret
    }
}

struct PendingPair {
    host: String,
    port: u16,
    code: String,
    deadline: Instant,
}

struct Session {
    target: Endpoint,
    /// Address actually dialed (the fastest of the target's addresses); media sockets use it too.
    host: String,
    device_id: String,
    device_name: String,
    /// Opened with the pairing code: waits for `pair_ok` instead of `auth_ok`.
    pairing: bool,
    /// The secret the handshake used (or `pair_ok` delivered): the media sockets use it too.
    psk: Option<[u8; 32]>,
    authed: bool,
    streaming: bool,
    last_pong: Instant,
    deadline: Option<Instant>,
}

enum Flow {
    Continue,
    Exit,
}

/// A running Open PC session (Protocol §6).
struct Hosting {
    token: String,
    /// Fired or dropped: the session stops.
    stop: Option<oneshot::Sender<()>>,
    done: tokio::task::JoinHandle<Result<(), host::Failure>>,
    /// Whether the Mac still has to hear that the session ended (not after its own pc_stop / pc_error, nor
    /// after ours).
    notify_mac: bool,
}

/// Completes when the running session ends; never without one.
async fn host_done(h: &mut Option<Hosting>) -> Result<Result<(), host::Failure>, tokio::task::JoinError> {
    match h {
        Some(h) => (&mut h.done).await,
        None => std::future::pending().await,
    }
}

/// Stops a session and waits (bounded) until it released its keys and sockets.
async fn end_host(h: Hosting) {
    drop(h.stop);
    if timeout(Duration::from_secs(5), h.done).await.is_err() {
        log("network: Open PC session did not stop within 5 s");
    }
    host::input::release_all();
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

fn connected_to(name: &str) -> String {
    tf!("Connected to {name}", "{name} подключён")
}

fn streaming_from(name: &str) -> String {
    tf!("Streaming from {name}", "Экран {name} на этом ПК")
}

fn pairing_failure(reason: &str, name: &str) -> String {
    match reason {
        "bad_key" => tf!("Wrong or expired code. Check the code shown on {name} and try again.", "Код не подошёл или устарел. Сверьте его с {name} и попробуйте ещё раз."),
        "pairing_inactive" => tf!("Pairing is not active on {name}. Start pairing in Cyclop, then enter the code it shows.", "{name} не ждёт код. Нажмите «Связать» в Cyclop и введите код оттуда."),
        r => tf!("{name} refused pairing ({r}).", "{name} отказал в подключении ({r})."),
    }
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

    fn host_info(&self) -> HostInfo {
        // shortcut: secureDesktop stays false until the optional DeskBeam service exists.
        HostInfo { available: self.store.get().allow_open_pc, secure_desktop: false }
    }

    async fn run(mut self) {
        loop {
            if let Some(p) = &self.pair {
                if Instant::now() >= p.deadline {
                    let why = self.last_error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default();
                    let (host, port) = (format_host(&p.host), p.port);
                    let msg = tf!("Could not reach DeskBeam on {host}:{port}{why}.", "DeskBeam по адресу {host}:{port} не отвечает{why}.");
                    self.finish_pair(false, msg);
                }
            }

            let targets = match self.forced.clone() {
                Some(f) => vec![f],
                None => {
                    if !matches!(self.status, Status::PairingRequired | Status::Outdated) {
                        self.set_status(Status::Searching, t("Searching for your Mac…", "Ищу Mac…").into());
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
                None => unknown.push(c), // manual host: deviceId is only learned from the welcome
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
                if u.outdated {
                    self.set_status(Status::Outdated, tf!("Update Cyclop on {name} to pair with this PC", "Обновите Cyclop на {name}"));
                } else {
                    self.set_status(Status::PairingRequired, tf!("{name} found — pairing required", "Найден {name}: нужен код"));
                    let notify = self.prompted.insert(u.device_id.clone().unwrap_or_else(|| u.key()));
                    ui::post(UiEvent::PairingRequired { name, endpoint: u, notify });
                }
            }
        }
        paired.extend(unknown);
        paired
    }

    fn idle_cmd(&mut self, cmd: NetCmd) {
        match cmd {
            NetCmd::Pair { host, port, code } => {
                let Some(code) = secure::normalize_code(&code) else {
                    ui::post(UiEvent::PairResult { ok: false, message: t("Enter the 12-character code shown on your Mac.", "Введите 12 знаков кода с Mac.").into() });
                    return;
                };
                let target = Endpoint::new(&host, port, Source::Pair);
                self.needs_pairing.remove(&target.key());
                self.last_error = None;
                self.pair = Some(PendingPair { host, port, code, deadline: Instant::now() + PAIR_DEADLINE });
                self.forced = Some(target);
            }
            NetCmd::Reconnect => {
                self.needs_pairing.clear();
                self.prompted.clear();
            }
            NetCmd::ViewerClosed | NetCmd::DisplayInfo | NetCmd::Clipboard(_) | NetCmd::HostInfo | NetCmd::StopHost => {}
        }
    }

    /// The secure opening failed: tell the user what to do, never forget a secret over it.
    fn opening_failed(&mut self, target: &Endpoint, err: ConnectError, pairing: bool) {
        let name = target.name.clone().unwrap_or_else(|| target.host.clone());
        match err {
            ConnectError::Io(e) | ConnectError::Protocol(e) => {
                if pairing {
                    let (host, port) = (format_host(&target.host), target.port);
                    self.finish_pair(false, tf!("Could not reach DeskBeam on {host}:{port} ({e}).", "DeskBeam по адресу {host}:{port} не отвечает ({e})."));
                }
                self.last_error = Some(e);
            }
            ConnectError::OldMac => {
                log(&format!("network: {} does not speak protocol v3", target.label()));
                if pairing {
                    self.finish_pair(false, t("Update Cyclop on your Mac: this DeskBeam needs protocol v3.", "Обновите Cyclop на Mac: эта версия DeskBeam с ним не работает.").into());
                }
                self.set_status(Status::Outdated, tf!("Update Cyclop on {name}", "Обновите Cyclop на {name}"));
                self.last_error = Some("old Cyclop".into());
            }
            ConnectError::NotPaired(welcome) => self.enter_pairing_required(target, &welcome),
            ConnectError::Rejected { reason, welcome } => {
                log(&format!("network: {} refused the handshake ({reason})", target.label()));
                if pairing {
                    self.needs_pairing.insert(target.key());
                    self.finish_pair(false, pairing_failure(&reason, &welcome.device_name));
                } else if reason == "unknown_client" || reason == "bad_key" {
                    // The Mac no longer knows this PC: pair again. The stored secret stays.
                    self.enter_pairing_required(target, &welcome);
                } else {
                    self.last_error = Some(format!("refused ({reason})"));
                }
            }
        }
    }

    /// One control connection until it closes. None = app exiting, Some(true) = was authenticated.
    async fn session(&mut self, target: Endpoint) -> Option<bool> {
        let label = target.label();
        self.set_status(Status::Connecting, tf!("Connecting to {label}…", "Подключаюсь к {label}…"));
        let host = fastest_host(&target).await;
        let cfg = self.store.get();
        let pair_code = self.pair.as_ref().filter(|p| target.same(&p.host, p.port)).map(|p| p.code.clone());
        let store = self.store.clone();
        let lookup = move |id: &str| store.psk(id);
        let key = match &pair_code {
            Some(code) => Key::Pairing { code },
            None => Key::Lookup(&lookup),
        };
        let (mut tx, mut rx, welcome) = match connect_secure(&host, target.port, &cfg.client_id, key).await {
            Ok(c) => c,
            Err(e) => {
                self.opening_failed(&target, e, pair_code.is_some());
                return Some(false);
            }
        };
        let pairing = pair_code.is_some();
        let mut s = Session {
            target,
            host,
            psk: if pairing { None } else { self.store.psk(&welcome.device_id) },
            device_id: welcome.device_id,
            device_name: welcome.device_name,
            pairing,
            authed: false,
            streaming: false,
            last_pong: Instant::now(),
            deadline: Some(Instant::now() + if pairing { PAIR_TIMEOUT } else { AUTH_TIMEOUT }),
        };

        let mon = display::preferred(cfg.preferred_monitor.as_deref());
        let hello = protocol::hello_control(&self.client_name, crate::VERSION, mon.width, mon.height, mon.scale(), &self.codecs, self.host_info());
        let mut quit = false;
        let mut hosting: Option<Hosting> = None;
        if let Err(e) = tx.send_json(&hello).await {
            self.last_error = Some(e);
        } else {
            let mut ping = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
            ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                let deadline = s.deadline.unwrap_or_else(far_future);
                tokio::select! {
                    msg = rx.recv() => match msg {
                        Some(Ok(Plain::Json(text))) => {
                            if let Some(m) = Inbound::parse(&text) {
                                let r = if m.kind.starts_with("pc_") {
                                    self.pc_message(&mut s, m, &mut tx, &mut hosting).await
                                } else {
                                    self.on_message(&mut s, m)
                                };
                                if let Err(e) = r {
                                    self.last_error = Some(e);
                                    break;
                                }
                            }
                        }
                        Some(Ok(Plain::Media(_))) => {}
                        Some(Err(e)) => {
                            log(&format!("network: control connection: {e}"));
                            self.last_error = Some(e);
                            break;
                        }
                        None => break,
                    },
                    _ = ping.tick(), if s.authed => {
                        if s.last_pong.elapsed() > PONG_TIMEOUT {
                            self.last_error = Some("no pong for 15 s".into());
                            break;
                        }
                        if let Err(e) = tx.send_json(&protocol::ping(now_ms())).await {
                            self.last_error = Some(e);
                            break;
                        }
                    }
                    _ = sleep_until(deadline), if s.deadline.is_some() => {
                        self.last_error = Some("timed out".into());
                        break;
                    }
                    r = host_done(&mut hosting) => {
                        let h = hosting.take().expect("host_done only completes with a session");
                        host::input::release_all();
                        let reply = match r {
                            Ok(Ok(())) => h.notify_mac.then(protocol::pc_stop),
                            Ok(Err(f)) => {
                                log(&format!("network: Open PC failed: {f}"));
                                h.notify_mac.then(|| protocol::pc_error(&h.token, f.reason, &f.message))
                            }
                            Err(_) => h.notify_mac.then(|| protocol::pc_error(&h.token, "internal", "The session ended unexpectedly.")),
                        };
                        self.host_ended(&s);
                        if let Some(reply) = reply {
                            if let Err(e) = tx.send_json(&reply).await {
                                self.last_error = Some(e);
                                break;
                            }
                        }
                    }
                    cmd = self.rx.recv() => match cmd {
                        None => {
                            quit = true;
                            break;
                        }
                        Some(c) => {
                            if let Flow::Exit = self.session_cmd(c, &mut s, &mut tx, &mut hosting).await {
                                break;
                            }
                        }
                    },
                }
            }
        }
        if let Some(h) = hosting.take() {
            end_host(h).await; // losing control ends the session (§6.1)
        }
        tx.close().await;

        if self.pair_targets(&s.target) {
            let msg = if self.last_error.as_deref() == Some("timed out") {
                t("The Mac did not answer. Please try again.", "Mac не ответил. Попробуйте ещё раз.").to_string()
            } else {
                t("Connection to the Mac was lost.", "Связь с Mac прервалась.").to_string()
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
            self.set_status(Status::Searching, t("Connection lost — reconnecting…", "Связь прервалась, подключаюсь снова…").into());
        }
        Some(s.authed)
    }

    fn on_message(&mut self, s: &mut Session, m: Inbound) -> Result<(), String> {
        match m.kind.as_str() {
            "auth_ok" if !s.pairing => self.mark_authenticated(s, m.device_name.as_deref()),
            "pair_ok" if s.pairing && !s.authed => {
                let same_mac = m.device_id.as_deref().is_none_or(|id| id.eq_ignore_ascii_case(&s.device_id));
                let secret = m.shared_secret.as_deref().map(str::to_ascii_lowercase);
                let Some((secret, psk)) = secret.and_then(|x| secure::secret_psk(&x).map(|p| (x, p))).filter(|_| same_mac) else {
                    self.finish_pair(false, t("The Mac sent an invalid pairing response.", "Mac прислал неверный ответ.").into());
                    return Err("invalid pair_ok".into());
                };
                let name = m.device_name.as_deref().filter(|n| !n.trim().is_empty()).map(str::to_string).unwrap_or_else(|| s.device_name.clone());
                self.store.upsert_paired(&s.device_id, &name, &secret, &s.target.host, s.target.port);
                s.psk = Some(psk);
                self.mark_authenticated(s, Some(&name)); // pair_ok authenticates this connection
                self.prompted.remove(&s.device_id);
                self.finish_pair(true, tf!("Paired with {name}.", "{name} подключён."));
            }
            "pong" => s.last_pong = Instant::now(),
            "stream_start" => {
                let Some(token) = m.session_token.clone().filter(|t| !t.is_empty()) else { return Ok(()) };
                let (true, Some(psk)) = (s.authed, s.psk) else { return Ok(()) };
                let ws_port = m.ws_port.and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).unwrap_or(s.target.port);
                let info = StreamInfo {
                    host: s.host.clone(),
                    ws_port,
                    session_token: token,
                    auth: MediaAuth { client_id: self.store.get().client_id, device_id: s.device_id.clone(), psk },
                    mac_name: s.device_name.clone(),
                    mode: m.mode.clone().unwrap_or_else(|| "mirror".into()),
                    codec: m.codec_kind(),
                    width: m.width.unwrap_or(0).clamp(0, 16384) as u32,
                    height: m.height.unwrap_or(0).clamp(0, 16384) as u32,
                    audio: m.audio.unwrap_or(false),
                    control: m.control.unwrap_or(false),
                };
                s.streaming = true;
                self.set_status(Status::Streaming, streaming_from(&s.device_name));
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
                    self.set_status(Status::Connected, connected_to(&s.device_name));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Protocol §6.1 on the control channel.
    async fn pc_message(&mut self, s: &mut Session, m: Inbound, tx: &mut SecureTx, hosting: &mut Option<Hosting>) -> Result<(), String> {
        match m.kind.as_str() {
            "pc_start" => {
                // Only an authenticated control connection starts a session; without a token nobody can be answered.
                let (true, Some(psk)) = (s.authed, s.psk) else { return Ok(()) };
                let Some(start) = PcStart::from_inbound(&m) else { return Ok(()) };
                if let Some(old) = hosting.take() {
                    end_host(old).await; // the Mac starts over: the new pc_start replaces the old session
                }
                if !self.store.get().allow_open_pc {
                    let msg = "Open PC is turned off in DeskBeam on this PC (double-click its icon → Mac → Access to this computer).";
                    return tx.send_json(&protocol::pc_error(&start.session_token, "disabled", msg)).await;
                }
                log(&format!("network: pc_start from {} ({:?} up to {} fps, monitor {:?})", s.device_name, start.codecs, start.fps, start.monitor));
                let token = start.session_token.clone();
                let params = host::Params {
                    host: s.host.clone(),
                    port: s.target.port,
                    auth: MediaAuth { client_id: self.store.get().client_id, device_id: s.device_id.clone(), psk },
                    audio: Arc::new(AtomicBool::new(start.audio)),
                    start,
                    secure_desktop: false,
                    mute: Arc::new(AtomicBool::new(false)),
                    tv: None,
                };
                let (stop, stop_rx) = oneshot::channel();
                let done = tokio::spawn(host::run(params, stop_rx));
                *hosting = Some(Hosting { token, stop: Some(stop), done, notify_mac: true });
                self.set_status(Status::Hosting, {
                    let name = &s.device_name;
                    tf!("{name} is controlling this PC", "{name} управляет этим компьютером")
                });
            }
            "pc_stop" | "pc_error" => {
                if let Some(h) = hosting.as_mut() {
                    if m.kind == "pc_error" && m.session_token.as_deref().is_some_and(|t| t != h.token) {
                        return Ok(()); // about some other session
                    }
                    if let Some(msg) = m.message.as_deref().filter(|_| m.kind == "pc_error") {
                        log(&format!("network: the Mac ended Open PC: {} ({msg})", m.reason.as_deref().unwrap_or("?")));
                    }
                    h.notify_mac = false;
                    h.stop.take(); // host_done reports the end
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn host_ended(&mut self, s: &Session) {
        if s.streaming {
            self.set_status(Status::Streaming, streaming_from(&s.device_name));
        } else {
            self.set_status(Status::Connected, connected_to(&s.device_name));
        }
    }

    fn enter_pairing_required(&mut self, target: &Endpoint, welcome: &Welcome) {
        self.needs_pairing.insert(target.key());
        let name = welcome.device_name.clone();
        let text = if welcome.pairing_active {
            tf!("Enter the pairing code shown on {name}", "Введите код, который показывает {name}")
        } else {
            tf!("Pairing required — start pairing on {name}", "Нужен код: нажмите «Связать» в Cyclop на {name}")
        };
        self.set_status(Status::PairingRequired, text);
        let mut endpoint = target.clone();
        endpoint.device_id = Some(welcome.device_id.clone());
        endpoint.name = Some(name.clone());
        let notify = self.prompted.insert(welcome.device_id.clone());
        ui::post(UiEvent::PairingRequired { name, endpoint, notify });
    }

    fn mark_authenticated(&mut self, s: &mut Session, device_name: Option<&str>) {
        if let Some(n) = device_name.filter(|n| !n.trim().is_empty()) {
            s.device_name = n.to_string();
        }
        s.authed = true;
        s.deadline = None; // no more handshake / pairing deadline
        s.last_pong = Instant::now();
        self.attempt = 0;
        self.last_error = None;
        self.store.update_last_endpoint(&s.device_id, Some(&s.device_name), &s.target.host, s.target.port);
        self.needs_pairing.remove(&s.target.key());
        self.set_status(Status::Connected, connected_to(&s.device_name));
    }

    async fn session_cmd(&mut self, cmd: NetCmd, s: &mut Session, tx: &mut SecureTx, hosting: &mut Option<Hosting>) -> Flow {
        match cmd {
            NetCmd::Pair { host, port, code } => {
                if s.target.same(&host, port) && s.authed && !s.pairing {
                    let name = &s.device_name;
                    ui::post(UiEvent::PairResult { ok: true, message: tf!("Already paired with {name}.", "{name} уже подключён.") });
                    return Flow::Continue;
                }
                // The code is part of the Noise handshake: pairing always takes a new connection.
                self.idle_cmd(NetCmd::Pair { host, port, code });
                Flow::Exit
            }
            NetCmd::Reconnect => {
                self.idle_cmd(NetCmd::Reconnect);
                Flow::Exit
            }
            NetCmd::ViewerClosed => {
                if s.streaming {
                    s.streaming = false;
                    self.set_status(Status::Connected, connected_to(&s.device_name));
                }
                if s.authed && tx.send_json(&protocol::viewer_closed()).await.is_err() {
                    return Flow::Exit;
                }
                Flow::Continue
            }
            NetCmd::DisplayInfo => {
                if s.authed {
                    let mon = display::preferred(self.store.get().preferred_monitor.as_deref());
                    if tx.send_json(&protocol::display_info(mon.width, mon.height, mon.scale())).await.is_err() {
                        return Flow::Exit;
                    }
                }
                Flow::Continue
            }
            NetCmd::Clipboard(text) => {
                if s.authed && tx.send_json(&protocol::clipboard(&text)).await.is_err() {
                    return Flow::Exit;
                }
                Flow::Continue
            }
            NetCmd::HostInfo | NetCmd::StopHost => {
                let info = self.host_info();
                if s.authed && matches!(cmd, NetCmd::HostInfo) && tx.send_json(&protocol::host_info(info)).await.is_err() {
                    return Flow::Exit;
                }
                // Stop asked for, or Open PC switched off: tell the Mac now, the session winds down in host_done.
                if let Some(h) = hosting.as_mut().filter(|_| matches!(cmd, NetCmd::StopHost) || !info.available) {
                    if h.notify_mac {
                        h.notify_mac = false;
                        if tx.send_json(&protocol::pc_stop()).await.is_err() {
                            return Flow::Exit;
                        }
                    }
                    h.stop.take();
                }
                Flow::Continue
            }
        }
    }
}

// ------------------------------------------------------------------ video + audio + input channel (Share Mac)

/// Aborts the task when dropped: the audio socket lives exactly as long as its video connection.
pub struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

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
        match connect_secure(&info.host, info.ws_port, &info.auth.client_id, info.auth.key()).await {
            Ok((mut tx, mut rx, _)) => {
                if tx.send_json(&protocol::hello_video(&info.session_token, width, height)).await.is_ok() {
                    // Dedicated audio socket (Protocol §4): audio never waits behind a large keyframe on this one.
                    // Dropped (aborted) when this connection ends, the viewer closes or the stream stops.
                    let audio = run_audio(info.host.clone(), info.ws_port, info.session_token.clone(), info.auth.clone(), sink.audio.clone());
                    let _audio = AbortOnDrop(tokio::spawn(audio));
                    if video_loop(&mut tx, &mut rx, &sink, &mut input).await {
                        return;
                    }
                }
            }
            Err(e) => log(&format!("video: cannot open the video socket: {e}")),
        }
        // shortcut: fixed 1 s retry while the viewer is open; stream_stop on the control channel ends it.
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

/// True when the viewer is gone (stop for good), false when the connection dropped.
async fn video_loop(tx: &mut SecureTx, rx: &mut SecureRx, sink: &VideoSink, input: &mut UnboundedReceiver<String>) -> bool {
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(Ok(Plain::Media(data))) => on_binary(data, sink),
                Some(Ok(Plain::Json(text))) => on_text(&text, sink),
                Some(Err(e)) => {
                    log(&format!("video: {e}"));
                    return false;
                }
                None => return false,
            },
            out = input.recv() => match out {
                Some(text) => {
                    if tx.send_json(&text).await.is_err() {
                        return false;
                    }
                }
                None => return true,
            },
        }
    }
}

/// Protocol §4 audio socket: reconnects on its own while the video connection that spawned it is alive.
async fn run_audio(host: String, port: u16, session_token: String, auth: MediaAuth, audio: Arc<Mutex<JitterBuffer>>) {
    let mut attempt = 0;
    loop {
        if let Ok((mut tx, mut rx, _)) = connect_secure(&host, port, &auth.client_id, auth.key()).await {
            if tx.send_json(&protocol::hello_audio(&session_token)).await.is_ok() {
                while let Some(Ok(msg)) = rx.recv().await {
                    if let Plain::Media(data) = msg {
                        if let Some(Frame::Audio(a)) = frames::parse(&data) {
                            push_audio(&a, &audio);
                            attempt = 0; // working: reconnect quickly after a drop
                        }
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

/// Video frames only: audio travels on its own socket (Protocol §4).
fn on_binary(data: Vec<u8>, sink: &VideoSink) {
    let arrival_us = mono_us();
    if let Some(Frame::Video(v)) = frames::parse(&data) {
        let (key, ts_us, seq) = (v.is_keyframe(), v.timestamp_us, v.seq);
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

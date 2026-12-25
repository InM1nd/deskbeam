//! A fake DeskBeam PC for testing a Mac (Cyclop) against protocol v3 without Windows. Runs on macOS / Linux.
//!
//! ```text
//! cargo run -p deskbeam-core --example fake_pc -- <mac-host> <port> <PAIRING-CODE | secret-hex | saved>
//!     [--video clip.h264|clip.h265] [--size 1920x1080] [--fps 30] [--state fake_pc_state.json]
//! ```
//!
//! With a pairing code it pairs and saves clientId + sharedSecret to the state file; `saved` (or the 64-hex
//! secret) reconnects with it. It sends the control hello (host available), pings every 5 s, and on `pc_start`
//! opens `pc_video` + `pc_audio`: `pc_config`, the Annex B file looped as access units (keyframes carry their
//! parameter sets), one cursor shape, and a 440 Hz tone. Every `input`, `pc_options`, `request_keyframe` and
//! `release_all` it receives is printed.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deskbeam_core::annexb;
use deskbeam_core::endpoint::ws_url;
use deskbeam_core::frames;
use deskbeam_core::protocol::{self, Codec, CursorImage, HostInfo, Inbound, PcConfig, PcMonitor};
use deskbeam_core::secure::{self, Initiator, Message as Plain, Opener, Sealer, Welcome};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

type Ws = WebSocket<TcpStream>;

struct Conn {
    ws: Ws,
    sealer: Sealer,
    opener: Opener,
}

enum Key {
    Code(String),
    Secret([u8; 32]),
}

fn opening_text(ws: &mut Ws) -> Result<String, String> {
    loop {
        match ws.read().map_err(|e| e.to_string())? {
            Message::Text(t) => return Ok(t),
            Message::Binary(_) => return Err("binary frame during the opening".into()),
            Message::Close(_) => return Err("closed during the opening".into()),
            _ => {}
        }
    }
}

/// Protocol §1.1 + §1.2, blocking. Returns the transport and the Mac's welcome.
fn connect_secure(host: &str, port: u16, client_id: &str, key: &Key) -> Result<(Conn, Welcome), String> {
    let tcp = TcpStream::connect((host, port)).map_err(|e| e.to_string())?;
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).ok(); // the opening deadline
    let config = WebSocketConfig { max_message_size: Some(secure::max_frame_len()), max_frame_size: Some(secure::max_frame_len()), ..Default::default() };
    let (mut ws, _) = tungstenite::client::client_with_config(ws_url(host, port), tcp, Some(config)).map_err(|e| e.to_string())?;
    ws.send(Message::Text(secure::opening_hello())).map_err(|e| e.to_string())?;
    let welcome = secure::parse_welcome(&opening_text(&mut ws)?).map_err(|e| e.to_string())?;
    let (psk, pairing) = match key {
        Key::Code(c) => (secure::pairing_psk(c), true),
        Key::Secret(s) => (*s, false),
    };
    let (init, msg1) = Initiator::start(&psk, &secure::prologue(&welcome.device_id, client_id, pairing)).map_err(|e| e.to_string())?;
    ws.send(Message::Text(secure::noise_init(client_id, pairing, &msg1))).map_err(|e| e.to_string())?;
    let msg2 = secure::parse_noise_reply(&opening_text(&mut ws)?).map_err(|e| e.to_string())?;
    let (sealer, opener) = init.finish(&msg2).map_err(|e| e.to_string())?;
    // From here on reads poll, so one thread can both send on a timer and receive.
    ws.get_mut().set_read_timeout(Some(Duration::from_millis(2))).ok();
    Ok((Conn { ws, sealer, opener }, welcome))
}

impl Conn {
    fn send_json(&mut self, text: &str) -> Result<(), String> {
        let frame = self.sealer.seal_json(text).map_err(|e| e.to_string())?;
        self.ws.send(Message::Binary(frame)).map_err(|e| e.to_string())
    }

    fn send_media(&mut self, data: &[u8]) -> Result<(), String> {
        let frame = self.sealer.seal_media(data).map_err(|e| e.to_string())?;
        self.ws.send(Message::Binary(frame)).map_err(|e| e.to_string())
    }

    /// Ok(None) when nothing arrived within the poll timeout.
    fn poll(&mut self) -> Result<Option<Plain>, String> {
        match self.ws.read() {
            Ok(Message::Binary(frame)) => self.opener.open(&frame).map(Some).map_err(|e| e.to_string()),
            Ok(Message::Text(_)) => Err("text frame after the opening".into()),
            Ok(Message::Close(_)) => Err("closed by the Mac".into()),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn mono_us(epoch: Instant) -> u64 {
    epoch.elapsed().as_micros() as u64
}

// ------------------------------------------------------------------ args + state

struct Args {
    host: String,
    port: u16,
    key: String,
    video: Option<String>,
    size: (u32, u32),
    fps: u32,
    state: String,
}

fn usage() -> ! {
    eprintln!("usage: fake_pc <mac-host> <port> <PAIRING-CODE | secret-hex | saved> [--video clip.h264|clip.h265] [--size WxH] [--fps N] [--state file]");
    std::process::exit(2)
}

fn parse_args() -> Args {
    let mut it = std::env::args().skip(1);
    let (Some(host), Some(port), Some(key)) = (it.next(), it.next(), it.next()) else { usage() };
    let port = port.parse().unwrap_or_else(|_| usage());
    let mut a = Args { host, port, key, video: None, size: (1920, 1080), fps: 30, state: "fake_pc_state.json".into() };
    while let Some(flag) = it.next() {
        let value = it.next().unwrap_or_else(|| usage());
        match flag.as_str() {
            "--video" => a.video = Some(value),
            "--fps" => a.fps = value.parse().unwrap_or_else(|_| usage()),
            "--state" => a.state = value,
            "--size" => {
                let (w, h) = value.split_once('x').unwrap_or_else(|| usage());
                a.size = (w.parse().unwrap_or_else(|_| usage()), h.parse().unwrap_or_else(|_| usage()));
            }
            _ => usage(),
        }
    }
    a
}

#[derive(Default)]
struct State {
    client_id: String,
    secret: Option<String>,
}

fn load_state(path: &str) -> State {
    let v: serde_json::Value = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let client_id = v["clientId"].as_str().map(str::to_string).unwrap_or_else(deskbeam_core::config::new_client_id);
    State { client_id, secret: v["sharedSecret"].as_str().map(str::to_string) }
}

fn save_state(path: &str, s: &State) {
    let v = serde_json::json!({ "clientId": s.client_id, "sharedSecret": s.secret });
    if let Err(e) = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap()) {
        eprintln!("cannot write {path}: {e}");
    }
}

// ------------------------------------------------------------------ Open PC session

struct Session {
    token: String,
    host: String,
    port: u16,
    client_id: String,
    psk: [u8; 32],
    fps: u32,
    size: (u32, u32),
    video: Option<(Codec, Vec<Vec<u8>>)>,
}

fn print_incoming(tag: &str, text: &str) {
    if let Some(m) = Inbound::parse(text) {
        if matches!(m.kind.as_str(), "input" | "pc_options" | "request_keyframe" | "release_all") {
            println!("{tag} <- {text}");
            return;
        }
    }
    println!("{tag} <- (other) {text}");
}

/// A 24×24 arrow: black with a white outline, hotspot at the tip.
fn arrow_cursor() -> CursorImage {
    let (w, h) = (24u32, 24u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let inside = x <= y && y < 18 && x < 12;
            let edge = inside && (x == 0 || x == y || y == 17 || x == 11);
            if inside {
                let i = ((y * w + x) * 4) as usize;
                let c = if edge { 255 } else { 0 };
                rgba[i..i + 4].copy_from_slice(&[c, c, c, 255]);
            }
        }
    }
    CursorImage { width: w, height: h, hot_x: 0, hot_y: 0, rgba }
}

fn cursor_hash(img: &CursorImage) -> String {
    use sha2::{Digest, Sha256};
    let mut d = Sha256::new();
    d.update(img.width.to_be_bytes());
    d.update(img.height.to_be_bytes());
    d.update(&img.rgba);
    hex::encode(&d.finalize()[..8])
}

fn run_pc_video(s: Arc<Session>, stop: Arc<AtomicBool>, audio_on: Arc<AtomicBool>) {
    let (mut c, _) = match connect_secure(&s.host, s.port, &s.client_id, &Key::Secret(s.psk)) {
        Ok(c) => c,
        Err(e) => return eprintln!("pc_video: {e}"),
    };
    let codec = s.video.as_ref().map_or(Codec::H264, |v| v.0);
    let config = PcConfig {
        codec,
        width: s.size.0,
        height: s.size.1,
        fps: s.fps,
        monitor: r"\\.\DISPLAY1".into(),
        monitors: vec![
            PcMonitor { id: r"\\.\DISPLAY1".into(), name: "1. DISPLAY1".into(), width: s.size.0, height: s.size.1, primary: true },
            PcMonitor { id: r"\\.\DISPLAY2".into(), name: "2. DISPLAY2".into(), width: 1280, height: 720, primary: false },
        ],
        secure_desktop: false,
    };
    let cursor = arrow_cursor();
    let hash = cursor_hash(&cursor);
    let setup = [protocol::hello_pc("pc_video", &s.token), config.to_json(), protocol::cursor(true, &hash, Some(&cursor))];
    for m in &setup {
        if let Err(e) = c.send_json(m) {
            return eprintln!("pc_video: {e}");
        }
    }
    println!("pc_video: open ({} {}x{} @ {} fps, {} access units)", codec.as_str(), s.size.0, s.size.1, s.fps, s.video.as_ref().map_or(0, |v| v.1.len()));
    let epoch = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / s.fps.max(1) as f64);
    let mut next = Instant::now();
    let (mut index, mut seq, mut cache) = (0usize, 0u32, Vec::new());
    let mut cursor_visible = true;
    while !stop.load(Ordering::Relaxed) {
        match c.poll() {
            Ok(Some(Plain::Json(text))) => {
                print_incoming("pc_video", &text);
                match Inbound::parse(&text).map(|m| m.kind).as_deref() {
                    Some("request_keyframe") => index = 0, // the clip starts with a keyframe
                    Some("pc_options") => {
                        if let Some(m) = Inbound::parse(&text) {
                            if let Some(a) = m.audio {
                                audio_on.store(a, Ordering::Relaxed);
                            }
                            if m.monitor.is_some() {
                                let _ = c.send_json(&config.to_json()); // "changed": the next frame is a keyframe
                                index = 0;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Some(Plain::Media(_))) => {}
            Ok(None) => {}
            Err(e) => {
                println!("pc_video: closed ({e})");
                break;
            }
        }
        if Instant::now() < next {
            continue;
        }
        next += interval;
        let Some((codec, aus)) = s.video.as_ref() else { continue };
        let au = annexb::with_parameter_sets(*codec, aus[index].clone(), &mut cache);
        let key = annexb::is_keyframe(*codec, &au);
        if let Err(e) = c.send_media(&frames::build_video(key, mono_us(epoch), seq, &au)) {
            println!("pc_video: closed ({e})");
            break;
        }
        seq = seq.wrapping_add(1);
        index = (index + 1) % aus.len();
        // Blink the cursor every 5 s, exercising the hash-only and hidden forms.
        if seq % (s.fps * 5).max(1) == 0 {
            cursor_visible = !cursor_visible;
            let _ = c.send_json(&protocol::cursor(cursor_visible, &hash, None));
        }
    }
    stop.store(true, Ordering::Relaxed);
}

fn run_pc_audio(s: Arc<Session>, stop: Arc<AtomicBool>, audio_on: Arc<AtomicBool>) {
    let (mut c, _) = match connect_secure(&s.host, s.port, &s.client_id, &Key::Secret(s.psk)) {
        Ok(c) => c,
        Err(e) => return eprintln!("pc_audio: {e}"),
    };
    if let Err(e) = c.send_json(&protocol::hello_pc("pc_audio", &s.token)) {
        return eprintln!("pc_audio: {e}");
    }
    println!("pc_audio: open (440 Hz, 48 kHz stereo Int16LE, 10 ms packets)");
    let epoch = Instant::now();
    let mut next = Instant::now();
    let mut phase = 0f64;
    while !stop.load(Ordering::Relaxed) {
        match c.poll() {
            Ok(Some(Plain::Json(text))) => print_incoming("pc_audio", &text),
            Ok(_) => {}
            Err(e) => {
                println!("pc_audio: closed ({e})");
                break;
            }
        }
        if Instant::now() < next {
            continue;
        }
        next += Duration::from_millis(10);
        if !audio_on.load(Ordering::Relaxed) {
            continue;
        }
        let mut pcm = Vec::with_capacity(480 * 4);
        for _ in 0..480 {
            let v = ((phase * std::f64::consts::TAU).sin() * 8000.0) as i16;
            phase = (phase + 440.0 / 48000.0).fract();
            pcm.extend_from_slice(&v.to_le_bytes());
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        if let Err(e) = c.send_media(&frames::build_audio(mono_us(epoch), 48000, 2, frames::FORMAT_I16LE, &pcm)) {
            println!("pc_audio: closed ({e})");
            break;
        }
    }
}

fn load_video(path: &str) -> (Codec, Vec<Vec<u8>>) {
    let lower = path.to_ascii_lowercase();
    let codec = if [".h265", ".hevc", ".265"].iter().any(|e| lower.ends_with(e)) { Codec::Hevc } else { Codec::H264 };
    let data = std::fs::read(path).unwrap_or_else(|e| {
        eprintln!("cannot read {path}: {e}");
        std::process::exit(1)
    });
    let aus = annexb::access_units(codec, &data);
    if aus.is_empty() || !annexb::is_keyframe(codec, &aus[0]) {
        eprintln!("{path}: no access units, or the first one is not a keyframe");
        std::process::exit(1);
    }
    (codec, aus)
}

// ------------------------------------------------------------------ control

fn main() {
    let args = parse_args();
    let video = args.video.as_deref().map(load_video);
    let mut state = load_state(&args.state);
    let key = if args.key == "saved" {
        match state.secret.as_deref().and_then(secure::secret_psk) {
            Some(p) => Key::Secret(p),
            None => {
                eprintln!("{} has no saved secret: pair first", args.state);
                std::process::exit(1)
            }
        }
    } else if let Some(p) = secure::secret_psk(&args.key) {
        Key::Secret(p)
    } else if let Some(code) = secure::normalize_code(&args.key) {
        Key::Code(code)
    } else {
        eprintln!("{:?} is neither a 12-character pairing code nor a 64-hex secret", args.key);
        std::process::exit(2)
    };
    println!("clientId {}", state.client_id);
    let (mut c, welcome) = connect_secure(&args.host, args.port, &state.client_id, &key).unwrap_or_else(|e| {
        eprintln!("opening failed: {e}");
        std::process::exit(1)
    });
    println!("welcome from {} ({}), pairingActive {}", welcome.device_name, welcome.device_id, welcome.pairing_active);
    let hello = protocol::hello_control("fake-pc", "2.0.0", args.size.0, args.size.1, 1.0, &[Codec::Hevc, Codec::H264], HostInfo { available: true, secure_desktop: false });
    c.send_json(&hello).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let mut psk = match key {
        Key::Secret(p) => Some(p),
        Key::Code(_) => None,
    };
    let mut ping = Instant::now();
    let mut session: Option<(Arc<AtomicBool>, Vec<JoinHandle<()>>)> = None;
    loop {
        if ping.elapsed() >= Duration::from_secs(5) {
            ping = Instant::now();
            if let Err(e) = c.send_json(&protocol::ping(now_ms())) {
                eprintln!("control: {e}");
                break;
            }
        }
        if session.as_ref().is_some_and(|(stop, _)| stop.load(Ordering::Relaxed)) {
            let (_, threads) = session.take().unwrap();
            threads.into_iter().for_each(|t| drop(t.join()));
            println!("open pc: session ended");
        }
        let text = match c.poll() {
            Ok(Some(Plain::Json(t))) => t,
            Ok(_) => continue,
            Err(e) => {
                eprintln!("control: {e}");
                break;
            }
        };
        let Some(m) = Inbound::parse(&text) else { continue };
        match m.kind.as_str() {
            "pong" => {}
            "auth_ok" => println!("control: authenticated"),
            "pair_ok" => match m.shared_secret.as_deref().and_then(|s| secure::secret_psk(s).map(|p| (s, p))) {
                Some((s, p)) => {
                    psk = Some(p);
                    state.secret = Some(s.to_ascii_lowercase());
                    save_state(&args.state, &state);
                    println!("control: paired, secret saved to {} (rerun with `saved`)", args.state);
                }
                None => println!("control: invalid pair_ok {text}"),
            },
            "pc_start" => {
                let token = m.session_token.clone().unwrap_or_default();
                println!("control <- {text}");
                let Some(p) = psk else { continue };
                if let Some((stop, threads)) = session.take() {
                    stop.store(true, Ordering::Relaxed);
                    threads.into_iter().for_each(|t| drop(t.join()));
                }
                let port = m.ws_port.and_then(|p| u16::try_from(p).ok()).unwrap_or(args.port);
                let fps = (m.fps.unwrap_or(60.0) as u32).clamp(1, 240).min(args.fps);
                let s = Arc::new(Session {
                    token,
                    host: args.host.clone(),
                    port,
                    client_id: state.client_id.clone(),
                    psk: p,
                    fps,
                    size: args.size,
                    video: video.clone(),
                });
                let stop = Arc::new(AtomicBool::new(false));
                let audio_on = Arc::new(AtomicBool::new(m.audio.unwrap_or(true)));
                let (s1, st1, a1) = (s.clone(), stop.clone(), audio_on.clone());
                let (s2, st2, a2) = (s, stop.clone(), audio_on);
                let threads = vec![std::thread::spawn(move || run_pc_video(s1, st1, a1)), std::thread::spawn(move || run_pc_audio(s2, st2, a2))];
                println!("open pc: session for Mac {} started", welcome.device_id);
                session = Some((stop, threads));
            }
            "pc_stop" | "pc_error" => {
                println!("control <- {text}");
                if let Some((stop, threads)) = session.take() {
                    stop.store(true, Ordering::Relaxed);
                    threads.into_iter().for_each(|t| drop(t.join()));
                }
            }
            _ => println!("control <- {text}"),
        }
    }
}

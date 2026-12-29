//! A fake DeskBeam TV for testing the PC's share (protocol §7) without a TV. Runs anywhere.
//!
//! ```text
//! cargo run -p deskbeam-core --example fake_tv -- [--max 3840x2160] [--save folder] [--back-after seconds]
//! ```
//!
//! Listens on the TV's port and pairs with the code `TESTTESTTEST`. Acknowledges every frame and prints, once a second,
//! what arrived. `--save` keeps the video, one Annex B file per `pc_config`. `--back-after` ends each share from this side.

use std::collections::HashMap;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use deskbeam_core::frames::{self, Frame};
use deskbeam_core::protocol::{self, TV_PORT};
use deskbeam_core::secure::{self, Message as Plain, Opener, Sealer};
use serde_json::{json, Value};
use tungstenite::{Message, WebSocket};

type Fail = Box<dyn std::error::Error>;

const ID: &str = "0123456789ab";
const CODE: &str = "TESTTESTTEST";
const SECRET: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Args {
    max: (u32, u32),
    save: Option<String>,
    back_after: Option<Duration>,
}

struct Conn {
    ws: WebSocket<TcpStream>,
    sealer: Sealer,
    opener: Opener,
    pairing: bool,
}

impl Conn {
    fn accept(tcp: TcpStream) -> Result<Conn, Fail> {
        tcp.set_nodelay(true)?;
        let mut ws = tungstenite::accept(tcp).map_err(|e| e.to_string())?;
        let mut opening = |answer: &dyn Fn(Value) -> Result<String, Fail>| -> Result<(), Fail> {
            let text = ws.read()?.into_text()?;
            ws.send(Message::Text(answer(serde_json::from_str(&text)?)?))?;
            Ok(())
        };
        opening(&|_| Ok(json!({ "type": "welcome", "v": 3, "deviceId": ID, "deviceName": "Fake TV", "pairingActive": true }).to_string()))?;
        let keys = Mutex::new(None);
        opening(&|m| {
            let b64 = base64::engine::general_purpose::STANDARD;
            let pairing = m["pairing"] == true;
            let psk = if pairing { secure::pairing_psk(CODE) } else { secure::secret_psk(SECRET).unwrap() };
            let prologue = secure::prologue(ID, m["clientId"].as_str().unwrap_or(""), pairing);
            let first = b64.decode(m["msg"].as_str().unwrap_or(""))?;
            Ok(match secure::respond(&psk, &prologue, &first) {
                Ok((msg, sealer, opener)) => {
                    *keys.lock().unwrap() = Some((sealer, opener, pairing));
                    json!({ "type": "noise", "msg": b64.encode(msg) }).to_string()
                }
                Err(_) => json!({ "type": "noise_error", "reason": "bad_key" }).to_string(),
            })
        })?;
        let (sealer, opener, pairing) = keys.into_inner().unwrap().ok_or("wrong key")?;
        Ok(Conn { ws, sealer, opener, pairing })
    }

    fn read(&mut self) -> Result<Plain, Fail> {
        loop {
            match self.ws.read()? {
                Message::Binary(frame) => return Ok(self.opener.open(&frame).map_err(|e| e.to_string())?),
                Message::Close(_) => return Err("closed".into()),
                _ => {}
            }
        }
    }

    fn send(&mut self, text: &str) -> Result<(), Fail> {
        let frame = self.sealer.seal_json(text).map_err(|e| e.to_string())?;
        Ok(self.ws.send(Message::Binary(frame))?)
    }
}

fn serve(tcp: TcpStream, args: &Args, epoch: Instant) -> Result<(), Fail> {
    let mut conn = Conn::accept(tcp)?;
    let Plain::Json(hello) = conn.read()? else { return Err("no hello".into()) };
    let hello: Value = serde_json::from_str(&hello)?;
    match hello["role"].as_str() {
        Some("control") => control(conn, args, epoch),
        Some(role) if hello["sessionToken"] == TOKEN => media(conn, role, args, epoch),
        _ => Err(format!("unexpected hello {hello}").into()),
    }
}

fn control(mut conn: Conn, args: &Args, epoch: Instant) -> Result<(), Fail> {
    let kind = if conn.pairing { "pair_ok" } else { "auth_ok" };
    conn.send(&json!({ "type": kind, "sharedSecret": SECRET, "deviceId": ID, "deviceName": "Fake TV" }).to_string())?;
    let mut started = None;
    loop {
        let Plain::Json(text) = conn.read()? else { return Err("media on the control socket".into()) };
        let m: Value = serde_json::from_str(&text)?;
        match m["type"].as_str().unwrap_or("") {
            "ping" => conn.send(&json!({ "type": "pong", "ts": m["ts"] }).to_string())?,
            kind => println!("{:6.1} control: {text}{}", epoch.elapsed().as_secs_f32(), if kind == "pc_error" { "  <-- ERROR" } else { "" }),
        }
        if m["type"] == "share_start" {
            started = Some(Instant::now());
            conn.send(&json!({ "type": "pc_start", "sessionToken": TOKEN, "wsPort": TV_PORT, "codecs": ["hevc", "h264"], "fps": 60,
                "audio": m["audio"], "maxWidth": args.max.0, "maxHeight": args.max.1 }).to_string())?;
        }
        if let (Some(s), Some(after)) = (started, args.back_after) {
            if s.elapsed() > after {
                println!("{:6.1} control: Back", epoch.elapsed().as_secs_f32());
                conn.send(&protocol::pc_stop())?;
                started = None;
            }
        }
    }
}

fn media(mut conn: Conn, role: &str, args: &Args, epoch: Instant) -> Result<(), Fail> {
    let (mut second, mut count, mut bytes, mut keys, mut peak) = (Instant::now(), 0, 0, 0, 0u16);
    let mut configs = 0;
    let mut file = None;
    loop {
        match conn.read()? {
            Plain::Json(text) => {
                let m: HashMap<String, Value> = serde_json::from_str(&text)?;
                println!("{:6.1} {role}: {} {} {}x{} on {}", epoch.elapsed().as_secs_f32(), m["type"], m["codecType"], m["width"], m["height"], m["monitor"]);
                configs += 1;
                if let Some(folder) = &args.save {
                    let codec = m["codecType"].as_str().unwrap_or("video");
                    file = Some(std::fs::File::create(format!("{folder}/{:03}-{configs}.{codec}", epoch.elapsed().as_secs()))?);
                }
            }
            Plain::Media(data) => match frames::parse(&data) {
                Some(Frame::Video(f)) => {
                    count += 1;
                    bytes += data.len();
                    keys += u32::from(f.is_keyframe());
                    if let Some(file) = &mut file {
                        file.write_all(f.payload)?;
                    }
                    conn.send(&protocol::frame_ack(f.seq))?;
                }
                Some(Frame::Audio(a)) => {
                    count += 1;
                    bytes += data.len();
                    peak = frames::pcm_i16le(a.payload).map(i16::unsigned_abs).fold(peak, u16::max);
                }
                None => return Err("unknown packet".into()),
            },
        }
        let s = second.elapsed().as_secs_f32();
        if s >= 1.0 {
            let detail = if role == "pc_audio" { format!("peak {peak}") } else { format!("{keys} keyframes") };
            println!("{:6.1} {role}: {:.0} a second, {:.1} Mbit/s, {detail}", epoch.elapsed().as_secs_f32(), count as f32 / s, bytes as f32 * 8e-6 / s);
            (second, count, bytes, keys, peak) = (Instant::now(), 0, 0, 0, 0);
        }
    }
}

fn main() -> Result<(), Fail> {
    let mut args = Args { max: (3840, 2160), save: None, back_after: None };
    let mut it = std::env::args().skip(1);
    while let (Some(name), Some(value)) = (it.next(), it.next()) {
        match name.as_str() {
            "--max" => {
                let (w, h) = value.split_once('x').ok_or("--max WxH")?;
                args.max = (w.parse()?, h.parse()?);
            }
            "--save" => args.save = Some(value),
            "--back-after" => args.back_after = Some(Duration::from_secs(value.parse()?)),
            _ => return Err(format!("unknown option {name}").into()),
        }
    }
    let (args, epoch) = (Arc::new(args), Instant::now());
    let listener = TcpListener::bind(("0.0.0.0", TV_PORT))?;
    println!("listening on {TV_PORT}, code {CODE}");
    for tcp in listener.incoming() {
        let (tcp, args) = (tcp?, args.clone());
        std::thread::spawn(move || {
            if let Err(e) = serve(tcp, &args, epoch) {
                println!("{:6.1} a connection ended: {e}", epoch.elapsed().as_secs_f32());
            }
        });
    }
    Ok(())
}

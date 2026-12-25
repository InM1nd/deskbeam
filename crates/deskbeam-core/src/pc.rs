//! Open PC (Protocol §6), the platform-independent part: `pc_start` and `input` validation, mapping normalised
//! coordinates to `SendInput`'s virtual-desktop units, wheel accumulation, the encoder bitrate, and frame pacing
//! (latest frame wins, the static-screen rule of §6.2.2).

use serde::Deserialize;

use crate::keymap;
use crate::layout::Rect;
use crate::protocol::{Codec, Inbound};

/// Frames encoded but not yet written to the socket before capture waits (latest frame wins).
pub const MAX_OUTSTANDING: u32 = 2;
/// §6.2.2: encodes of the last texture after the screen stops changing.
pub const STATIC_REPEATS: u32 = 10;
/// Wheel deltas beyond this (50 notches in one event) are clamped.
pub const MAX_WHEEL: f64 = 6000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct PcStart {
    pub session_token: String,
    pub ws_port: Option<u16>,
    /// Codecs both sides can use, in the Mac's order (only `hevc` and `h264` exist for Open PC).
    pub codecs: Vec<Codec>,
    pub fps: u32,
    pub audio: bool,
    /// A `pc_config` monitor id; None = the primary monitor.
    pub monitor: Option<String>,
}

/// True for a 32-character hex session token.
pub fn is_session_token(t: &str) -> bool {
    t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

impl PcStart {
    /// None unless the session token is well-formed (without one there is nobody to answer).
    pub fn from_inbound(m: &Inbound) -> Option<PcStart> {
        let session_token = m.session_token.clone().filter(|t| is_session_token(t))?;
        let mut codecs = Vec::new();
        for name in m.codecs.clone().unwrap_or_else(|| vec!["h264".into()]) {
            let c = match name.trim().to_ascii_lowercase().as_str() {
                "hevc" => Codec::Hevc,
                "h264" => Codec::H264,
                _ => continue,
            };
            if !codecs.contains(&c) {
                codecs.push(c);
            }
        }
        let fps = m.fps.filter(|f| f.is_finite()).unwrap_or(60.0).round().clamp(1.0, 240.0) as u32;
        Some(PcStart {
            session_token,
            ws_port: m.ws_port.and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0),
            codecs,
            fps,
            audio: m.audio.unwrap_or(true),
            monitor: m.monitor.clone().filter(|id| !id.trim().is_empty()),
        })
    }
}

// ------------------------------------------------------------------ input (Mac → Windows, on pc_video)

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Move { x: f64, y: f64 },
    /// `button`: 0 = left, 1 = middle, 2 = right; the position, when sent, is moved to first.
    Button { down: bool, button: u8, at: Option<(f64, f64)> },
    /// DOM deltas, clamped; 120 = one notch.
    Wheel { dx: f64, dy: f64, at: Option<(f64, f64)> },
    /// `code` already resolved to the scan code to press (the modifier booleans are ignored, §6.2.4).
    Key { down: bool, scan: u16, extended: bool },
}

#[derive(Deserialize)]
struct RawInput {
    #[serde(rename = "type")]
    kind_type: String,
    kind: String,
    x: Option<f64>,
    y: Option<f64>,
    button: Option<i64>,
    dx: Option<f64>,
    dy: Option<f64>,
    code: Option<String>,
}

fn unit(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0))
}

impl Input {
    /// None for anything malformed: unknown kind or key code, non-finite numbers, missing fields, bad button.
    pub fn parse(text: &str) -> Option<Input> {
        let r: RawInput = serde_json::from_str(text).ok()?;
        if r.kind_type != "input" {
            return None;
        }
        let at = match (unit(r.x), unit(r.y)) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => None,
        };
        let wheel = |d: Option<f64>| d.filter(|v| v.is_finite()).map(|v| v.clamp(-MAX_WHEEL, MAX_WHEEL));
        Some(match r.kind.as_str() {
            "mouse_move" => {
                let (x, y) = at?;
                Input::Move { x, y }
            }
            "mouse_down" | "mouse_up" => {
                let button = r.button.filter(|b| (0..=2).contains(b))? as u8;
                Input::Button { down: r.kind == "mouse_down", button, at }
            }
            "wheel" => {
                let (dx, dy) = (wheel(r.dx.or(Some(0.0)))?, wheel(r.dy.or(Some(0.0)))?);
                Input::Wheel { dx, dy, at }
            }
            "key_down" | "key_up" => {
                let (scan, extended) = keymap::code_to_scan(r.code.as_deref()?)?;
                Input::Key { down: r.kind == "key_down", scan, extended }
            }
            _ => return None,
        })
    }
}

/// Normalised `(x, y)` on `monitor` → `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` units over `desktop`
/// (the virtual screen), both in physical pixels. Aims at the pixel centre, so Windows' `n * width / 65536`
/// lands on exactly the intended pixel.
pub fn to_absolute(x: f64, y: f64, monitor: Rect, desktop: Rect) -> (i32, i32) {
    let axis = |v: f64, lo: i32, len: i32, dlo: i32, dlen: i32| {
        let px = lo + (v.clamp(0.0, 1.0) * (len.max(1) - 1) as f64).round() as i32;
        let rel = (px - dlo).clamp(0, dlen.max(1) - 1) as i64;
        (((2 * rel + 1) * 65536) / (2 * dlen.max(1) as i64)).clamp(0, 65535) as i32
    };
    (axis(x, monitor.left, monitor.width(), desktop.left, desktop.width()), axis(y, monitor.top, monitor.height(), desktop.top, desktop.height()))
}

/// Keeps the fractional part of wheel deltas so slow trackpad scrolling still adds up.
#[derive(Default)]
pub struct WheelAccumulator {
    x: f64,
    y: f64,
}

impl WheelAccumulator {
    /// `(MOUSEEVENTF_HWHEEL data, MOUSEEVENTF_WHEEL data)`: negative `dy` scrolls up, so the wheel gets `-dy`;
    /// negative `dx` scrolls left, so the horizontal wheel gets `dx`.
    pub fn take(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        self.x += dx;
        self.y -= dy;
        let (h, v) = (self.x.trunc(), self.y.trunc());
        self.x -= h;
        self.y -= v;
        (h as i32, v as i32)
    }
}

// ------------------------------------------------------------------ encoder settings and pacing

/// Target bitrate: 40 Mbit/s for H.264 at 2560×1440 / 60 fps, linear in pixels and frame rate, HEVC 30 % less;
/// 4–150 Mbit/s.
pub fn bitrate(codec: Codec, width: u32, height: u32, fps: u32) -> u32 {
    let scale = (width as f64 * height as f64) / (2560.0 * 1440.0) * (fps.max(1) as f64 / 60.0);
    let codec_factor = if codec == Codec::H264 { 1.0 } else { 0.7 };
    (40e6 * scale * codec_factor).clamp(4e6, 150e6) as u32
}

/// Encoded size for a desktop: the desktop itself, scaled down (aspect kept, even dimensions) when it is above
/// 4K's pixel count, which hardware encoders and the Mac's decoder are sure to handle.
pub fn encode_size(width: u32, height: u32) -> (u32, u32) {
    const MAX_PIXELS: f64 = 3840.0 * 2160.0;
    let px = width as f64 * height as f64;
    let s = if px > MAX_PIXELS { (MAX_PIXELS / px).sqrt() } else { 1.0 };
    let even = |v: f64| ((v as u32) & !1).max(2);
    (even(width as f64 * s), even(height as f64 * s))
}

/// When to encode. Capture always keeps only the newest texture; this decides whether that texture is encoded
/// now, later (frame interval, socket behind) or not at all (static screen gone quiet).
pub struct Pacer {
    interval_us: u64,
    last_us: Option<u64>,
    /// A captured picture not encoded yet.
    dirty: bool,
    /// Re-encodes of the unchanged texture still to do (§6.2.2).
    repeats: u32,
    key: bool,
}

impl Pacer {
    pub fn new(fps: u32) -> Pacer {
        Pacer { interval_us: 1_000_000 / fps.max(1) as u64, last_us: None, dirty: false, repeats: 0, key: true }
    }

    pub fn captured(&mut self) {
        self.dirty = true;
    }

    /// `request_keyframe`, a new `pc_config` or a new encoder: the next encode is a keyframe, even on a quiet
    /// screen.
    pub fn keyframe(&mut self) {
        self.key = true;
    }

    /// Microseconds until the next encode is due: Some(0) = now, None = nothing to do (quiet).
    pub fn wait_us(&self, now_us: u64) -> Option<u64> {
        if !(self.dirty || self.key || self.repeats > 0) {
            return None;
        }
        let next = self.last_us.map_or(0, |t| t + self.interval_us);
        Some(next.saturating_sub(now_us))
    }

    /// Encode now? False when not due or when the socket is behind (`outstanding` frames not yet written):
    /// dropping happens here, before encoding, never after.
    pub fn should_encode(&self, now_us: u64, outstanding: u32) -> bool {
        self.wait_us(now_us) == Some(0) && outstanding < MAX_OUTSTANDING
    }

    /// The texture was handed to the encoder; returns whether it must be a keyframe.
    pub fn encoded(&mut self, now_us: u64) -> bool {
        if self.dirty {
            self.dirty = false;
            self.repeats = STATIC_REPEATS;
        } else {
            self.repeats = self.repeats.saturating_sub(1);
        }
        self.last_us = Some(now_us);
        std::mem::take(&mut self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(json: &str) -> Option<PcStart> {
        PcStart::from_inbound(&Inbound::parse(json).unwrap())
    }

    const TOKEN: &str = "0123456789abcdef0123456789ABCDEF";

    #[test]
    fn parses_pc_start() {
        let s = start(&format!(r#"{{"type":"pc_start","sessionToken":"{TOKEN}","wsPort":57820,"codecs":["hevc","h264"],"fps":120,"audio":false,"monitor":null}}"#)).unwrap();
        assert_eq!(s, PcStart { session_token: TOKEN.into(), ws_port: Some(57820), codecs: vec![Codec::Hevc, Codec::H264], fps: 120, audio: false, monitor: None });
        let s = start(&format!(r#"{{"type":"pc_start","sessionToken":"{TOKEN}","codecs":["av1","H264","h264","hevc10"],"fps":1e9,"monitor":"\\\\.\\DISPLAY2"}}"#)).unwrap();
        assert_eq!((s.codecs, s.fps, s.audio, s.ws_port), (vec![Codec::H264], 240, true, None));
        assert_eq!(s.monitor.as_deref(), Some(r"\\.\DISPLAY2"));
        assert_eq!(start(&format!(r#"{{"type":"pc_start","sessionToken":"{TOKEN}"}}"#)).unwrap().codecs, vec![Codec::H264]);
        assert!(start(&format!(r#"{{"type":"pc_start","sessionToken":"{TOKEN}","codecs":[]}}"#)).unwrap().codecs.is_empty());
        assert!(start(r#"{"type":"pc_start","sessionToken":"short"}"#).is_none());
        assert!(start(r#"{"type":"pc_start"}"#).is_none());
        assert!(start(&format!(r#"{{"type":"pc_start","sessionToken":"{}"}}"#, "g".repeat(32))).is_none());
    }

    #[test]
    fn parses_input() {
        let p = Input::parse;
        assert_eq!(p(r#"{"type":"input","kind":"mouse_move","x":0.5,"y":0.25}"#), Some(Input::Move { x: 0.5, y: 0.25 }));
        assert_eq!(p(r#"{"type":"input","kind":"mouse_move","x":-3,"y":7}"#), Some(Input::Move { x: 0.0, y: 1.0 }));
        assert_eq!(p(r#"{"type":"input","kind":"mouse_move","x":0.5}"#), None);
        assert_eq!(p(r#"{"type":"input","kind":"mouse_move","x":"0.5","y":0.5}"#), None);
        assert_eq!(p(r#"{"type":"input","kind":"mouse_down","button":2,"x":0.1,"y":0.2}"#), Some(Input::Button { down: true, button: 2, at: Some((0.1, 0.2)) }));
        assert_eq!(p(r#"{"type":"input","kind":"mouse_up","button":0}"#), Some(Input::Button { down: false, button: 0, at: None }));
        assert_eq!(p(r#"{"type":"input","kind":"mouse_down","button":3,"x":0,"y":0}"#), None);
        assert_eq!(p(r#"{"type":"input","kind":"mouse_down","button":-1}"#), None);
        assert_eq!(p(r#"{"type":"input","kind":"mouse_down","button":1.5}"#), None);
        assert_eq!(p(r#"{"type":"input","kind":"wheel","dx":0.0,"dy":-120.0,"x":0.5,"y":0.5}"#), Some(Input::Wheel { dx: 0.0, dy: -120.0, at: Some((0.5, 0.5)) }));
        assert_eq!(p(r#"{"type":"input","kind":"wheel","dy":1e300}"#), Some(Input::Wheel { dx: 0.0, dy: MAX_WHEEL, at: None }));
        assert_eq!(
            p(r#"{"type":"input","kind":"key_down","code":"KeyA","repeat":true,"shift":true,"ctrl":false,"alt":false,"meta":false}"#),
            Some(Input::Key { down: true, scan: 0x1E, extended: false })
        );
        assert_eq!(p(r#"{"type":"input","kind":"key_up","code":"ControlRight"}"#), Some(Input::Key { down: false, scan: 0x1D, extended: true }));
        assert_eq!(p(r#"{"type":"input","kind":"key_down","code":"Hyper"}"#), None);
        assert_eq!(p(r#"{"type":"input","kind":"key_down"}"#), None);
        assert_eq!(p(r#"{"type":"input","kind":"teleport","x":0,"y":0}"#), None);
        assert_eq!(p(r#"{"type":"cursor","kind":"mouse_move","x":0,"y":0}"#), None);
        assert_eq!(p("not json"), None);
    }

    fn r(l: i32, t: i32, rr: i32, b: i32) -> Rect {
        Rect { left: l, top: t, right: rr, bottom: b }
    }

    /// How Windows turns absolute virtual-desktop units back into a pixel.
    fn windows_pixel(n: i32, desktop_lo: i32, desktop_len: i32) -> i32 {
        desktop_lo + (n as i64 * desktop_len as i64 / 65536) as i32
    }

    #[test]
    fn maps_to_virtual_desktop() {
        // Primary 2560×1440 at (0,0), second 1920×1080 to its left at (-1920, 200).
        let desktop = r(-1920, 0, 2560, 1440);
        let primary = r(0, 0, 2560, 1440);
        let left = r(-1920, 200, 0, 1280);
        let hit = |x: f64, y: f64, m: Rect| {
            let (ax, ay) = to_absolute(x, y, m, desktop);
            (windows_pixel(ax, desktop.left, desktop.width()), windows_pixel(ay, desktop.top, desktop.height()))
        };
        assert_eq!(hit(0.0, 0.0, primary), (0, 0));
        assert_eq!(hit(1.0, 1.0, primary), (2559, 1439));
        assert_eq!(hit(0.5, 0.5, primary), (1280, 720));
        assert_eq!(hit(0.0, 0.0, left), (-1920, 200));
        assert_eq!(hit(1.0, 1.0, left), (-1, 1279));
        for px in 0..2560 {
            let x = px as f64 / 2559.0;
            assert_eq!(hit(x, 0.0, primary).0, px);
        }
        let (ax, ay) = to_absolute(9.0, -9.0, primary, desktop);
        assert!((0..=65535).contains(&ax) && (0..=65535).contains(&ay));
        assert_eq!(to_absolute(0.5, 0.5, r(0, 0, 1, 1), r(0, 0, 1, 1)), (32768, 32768));
    }

    #[test]
    fn wheel_signs_and_fractions() {
        let mut w = WheelAccumulator::default();
        assert_eq!(w.take(0.0, -120.0), (0, 120)); // dy < 0 = scroll up = positive wheel data
        assert_eq!(w.take(-120.0, 0.0), (-120, 0)); // dx < 0 = left
        assert_eq!(w.take(0.0, 120.0), (0, -120));
        assert_eq!(w.take(0.4, -0.4), (0, 0));
        assert_eq!(w.take(0.4, -0.4), (0, 0));
        assert_eq!(w.take(0.4, -0.4), (1, 1)); // 1.2 adds up
    }

    #[test]
    fn bitrates() {
        assert_eq!(bitrate(Codec::H264, 2560, 1440, 60), 40_000_000);
        assert_eq!(bitrate(Codec::Hevc, 2560, 1440, 60), 28_000_000);
        assert_eq!(bitrate(Codec::H264, 2560, 1440, 120), 80_000_000);
        assert_eq!(bitrate(Codec::H264, 1920, 1080, 60), 22_500_000);
        assert_eq!(bitrate(Codec::H264, 640, 480, 30), 4_000_000);
        assert_eq!(bitrate(Codec::H264, 7680, 4320, 120), 150_000_000);
    }

    #[test]
    fn encode_sizes() {
        assert_eq!(encode_size(2560, 1440), (2560, 1440));
        assert_eq!(encode_size(3840, 2160), (3840, 2160));
        assert_eq!(encode_size(1366, 768), (1366, 768));
        assert_eq!(encode_size(1365, 767), (1364, 766));
        let (w, h) = encode_size(5120, 2880);
        assert!(w * h <= 3840 * 2160 && w % 2 == 0 && h % 2 == 0 && (w as f64 / h as f64 - 16.0 / 9.0).abs() < 0.01);
    }

    #[test]
    fn pacing_and_static_screen() {
        let mut p = Pacer::new(50); // 20 ms
        assert_eq!(p.wait_us(0), Some(0)); // first frame: keyframe pending
        p.captured();
        assert!(p.should_encode(0, 0));
        assert!(p.encoded(0), "first encode is a keyframe");
        assert_eq!(p.wait_us(5_000), Some(15_000)); // repeats pending, interval not over
        assert!(!p.should_encode(5_000, 0));
        // The screen stops changing: exactly STATIC_REPEATS re-encodes, then quiet.
        let mut t = 20_000;
        let mut repeats = 0;
        while p.should_encode(t, 0) {
            assert!(!p.encoded(t));
            repeats += 1;
            t += 20_000;
        }
        assert_eq!(repeats, STATIC_REPEATS);
        assert_eq!(p.wait_us(t), None);
        // request_keyframe on a quiet screen: one more encode, as a keyframe.
        p.keyframe();
        assert!(p.should_encode(t, 0));
        assert!(p.encoded(t));
        // A change restarts the repeats.
        t += 20_000;
        p.captured();
        assert!(p.should_encode(t, 0));
        assert!(!p.encoded(t));
        assert_eq!(p.repeats, STATIC_REPEATS);
    }

    #[test]
    fn skips_before_encoding_when_behind() {
        let mut p = Pacer::new(60);
        p.captured();
        assert!(p.should_encode(0, 0));
        assert!(p.should_encode(0, MAX_OUTSTANDING - 1));
        assert!(!p.should_encode(0, MAX_OUTSTANDING));
        // Newer captures while behind just keep the latest texture dirty: one encode once the socket drains.
        p.captured();
        p.captured();
        assert!(p.should_encode(0, 0));
        p.encoded(0);
        assert!(!p.dirty);
    }
}

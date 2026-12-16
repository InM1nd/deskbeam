//! DeskBeam Wire Protocol v2.3 JSON text messages (see `PROTOCOL.md`).

use base64::Engine;
use serde::Deserialize;
use serde_json::json;

pub const SERVICE_TYPE: &str = "_deskbeam._tcp.local.";
pub const DEFAULT_PORT: u16 = 57820;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    /// HEVC Main 10 (4:2:0, P010 decoder output).
    Hevc10,
}

impl Codec {
    pub fn as_str(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Hevc10 => "hevc10",
        }
    }

    /// Display name for the HUD, window title and settings card.
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Hevc10 => "HEVC10",
        }
    }

    /// `"hevc10"` → HEVC Main 10, `"hevc"`/`"h265"`/`"hvc1.…"`/`"hev1.…"` → HEVC, anything else (`"h264"`, `"avc1.…"`,
    /// unknown) → H.264.
    pub fn from_name(name: &str) -> Codec {
        let n = name.trim().to_ascii_lowercase();
        if n == "hevc10" {
            Codec::Hevc10
        } else if n == "hevc" || n == "h265" || n.starts_with("hvc1") || n.starts_with("hev1") {
            Codec::Hevc
        } else {
            Codec::H264
        }
    }
}

// ------------------------------------------------------------------ outbound (Windows → Mac)

pub fn hello_control(
    client_id: &str,
    client_name: &str,
    version: &str,
    screen_width: u32,
    screen_height: u32,
    device_pixel_ratio: f64,
    codecs: &[Codec],
) -> String {
    let codecs: Vec<&str> = codecs.iter().map(|c| c.as_str()).collect();
    json!({
        "type": "hello",
        "role": "control",
        "clientId": client_id,
        "clientName": client_name,
        "version": version,
        "screenWidth": screen_width,
        "screenHeight": screen_height,
        "devicePixelRatio": device_pixel_ratio,
        "codecs": codecs,
    })
    .to_string()
}

pub fn hello_video(session_token: &str, width: u32, height: u32) -> String {
    json!({ "type": "hello", "role": "video", "sessionToken": session_token, "width": width, "height": height }).to_string()
}

/// Protocol §4: dedicated audio socket, opened alongside the video socket with the same session token.
pub fn hello_audio(session_token: &str) -> String {
    json!({ "type": "hello", "role": "audio", "sessionToken": session_token }).to_string()
}

pub fn auth(hmac: &str, client_id: &str, client_name: &str) -> String {
    json!({ "type": "auth", "hmac": hmac, "clientId": client_id, "clientName": client_name }).to_string()
}

pub fn pair(code: &str, client_id: &str, client_name: &str) -> String {
    json!({ "type": "pair", "code": code, "clientId": client_id, "clientName": client_name }).to_string()
}

pub fn ping(ts_ms: u64) -> String {
    json!({ "type": "ping", "ts": ts_ms }).to_string()
}

pub fn display_info(width: u32, height: u32, device_pixel_ratio: f64) -> String {
    json!({ "type": "display_info", "width": width, "height": height, "devicePixelRatio": device_pixel_ratio }).to_string()
}

pub fn viewer_closed() -> String {
    r#"{"type":"viewer_closed"}"#.to_string()
}

pub fn request_keyframe() -> String {
    r#"{"type":"request_keyframe"}"#.to_string()
}

/// Protocol §5.2: highest frame `seq` decoded so far (drives the Mac's LTR recovery).
pub fn frame_ack(seq: u32) -> String {
    json!({ "type": "frame_ack", "seq": seq }).to_string()
}

/// Shared clipboard text (Protocol §2.8, either direction on the control channel).
pub fn clipboard(text: &str) -> String {
    json!({ "type": "clipboard", "text": text }).to_string()
}

/// True for a 6-digit numeric pairing code.
pub fn is_valid_pairing_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())
}

// ------------------------------------------------------------------ remote input (video channel)

/// Modifier state sent with key events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    /// Swap Ctrl ↔ Cmd: Windows Ctrl acts as Mac Cmd and Win acts as Ctrl.
    pub fn swapped(self) -> Modifiers {
        Modifiers { ctrl: self.meta, meta: self.ctrl, ..self }
    }
}

fn round5(v: f64) -> f64 {
    (v.clamp(0.0, 1.0) * 1e5).round() / 1e5
}

pub fn input_mouse_move(x: f64, y: f64) -> String {
    json!({ "type": "input", "kind": "mouse_move", "x": round5(x), "y": round5(y) }).to_string()
}

/// `button`: 0 = left, 1 = middle, 2 = right.
pub fn input_mouse_button(down: bool, button: u8, x: f64, y: f64) -> String {
    let kind = if down { "mouse_down" } else { "mouse_up" };
    json!({ "type": "input", "kind": kind, "button": button, "x": round5(x), "y": round5(y) }).to_string()
}

/// DOM pixel deltas; negative `dy` = scroll up.
pub fn input_wheel(dx: f64, dy: f64, x: f64, y: f64) -> String {
    json!({ "type": "input", "kind": "wheel", "dx": dx, "dy": dy, "x": round5(x), "y": round5(y) }).to_string()
}

pub fn input_key(down: bool, code: &str, repeat: bool, m: Modifiers) -> String {
    let kind = if down { "key_down" } else { "key_up" };
    json!({
        "type": "input", "kind": kind, "code": code, "repeat": repeat,
        "shift": m.shift, "ctrl": m.ctrl, "alt": m.alt, "meta": m.meta,
    })
    .to_string()
}

// ------------------------------------------------------------------ inbound (Mac → Windows)

/// Union of every Mac → Windows message: challenge, auth_ok, auth_required, pair_ok, pair_error, pong,
/// stream_start, stream_options, stream_stop, clipboard (control) and video_config / stream_options (video).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Inbound {
    #[serde(rename = "type")]
    pub kind: String,
    pub nonce: Option<String>,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub pairing_active: Option<bool>,
    pub shared_secret: Option<String>,
    pub reason: Option<String>,
    pub ts: Option<f64>,
    pub session_token: Option<String>,
    pub ws_port: Option<i64>,
    pub mode: Option<String>,
    pub codec: Option<String>,
    pub codec_type: Option<String>,
    pub fps: Option<f64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub audio: Option<bool>,
    pub control: Option<bool>,
    pub text: Option<String>,
    /// video_config: `10` for HEVC Main 10.
    pub bit_depth: Option<u8>,
}

impl Inbound {
    /// None unless the text is a JSON object with a non-empty string `type`.
    pub fn parse(text: &str) -> Option<Inbound> {
        serde_json::from_str::<Inbound>(text).ok().filter(|m| !m.kind.is_empty())
    }

    /// `codecType` when present, otherwise inferred from `codec` (`avc1.…` / `hvc1.…` / `hev1.…` / `h264` / `hevc`);
    /// HEVC with `bitDepth: 10` is HEVC Main 10.
    pub fn codec_kind(&self) -> Codec {
        match Codec::from_name(self.codec_type.as_deref().or(self.codec.as_deref()).unwrap_or("h264")) {
            Codec::Hevc if self.bit_depth == Some(10) => Codec::Hevc10,
            c => c,
        }
    }
}

// ------------------------------------------------------------------ cursor shape (Protocol §5.1, video channel)

/// Largest cursor bitmap the Mac sends (and the largest this receiver accepts).
pub const MAX_CURSOR_SIZE: u32 = 64;

fn yes() -> bool {
    true
}

/// `{"type":"cursor","visible":true,"hash":"…","width":32,"height":32,"hotX":4,"hotY":4,"rgba":"<base64>"}`;
/// `rgba` (and the size / hotspot) only the first time a `hash` is sent in a video session.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CursorMsg {
    #[serde(default = "yes")]
    pub visible: bool,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub hot_x: Option<u32>,
    #[serde(default)]
    pub hot_y: Option<u32>,
    #[serde(default)]
    pub rgba: Option<String>,
}

/// A validated cursor bitmap: straight (non-premultiplied) RGBA32, `width * height * 4` bytes, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorImage {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub rgba: Vec<u8>,
}

impl CursorMsg {
    /// None unless `text` is a `"cursor"` message.
    pub fn parse(text: &str) -> Option<CursorMsg> {
        #[derive(Deserialize)]
        struct Kind {
            #[serde(rename = "type")]
            kind: String,
        }
        let k: Kind = serde_json::from_str(text).ok()?;
        if k.kind != "cursor" {
            return None;
        }
        serde_json::from_str(text).ok()
    }

    /// The bitmap, when present and well-formed: size `1..=64` on both axes, exactly `width * height * 4` decoded
    /// bytes; the hotspot is clamped into the image.
    pub fn image(&self) -> Option<CursorImage> {
        let (width, height) = (self.width?, self.height?);
        if !(1..=MAX_CURSOR_SIZE).contains(&width) || !(1..=MAX_CURSOR_SIZE).contains(&height) {
            return None;
        }
        let rgba = base64::engine::general_purpose::STANDARD.decode(self.rgba.as_deref()?.trim()).ok()?;
        if rgba.len() != (width * height * 4) as usize {
            return None;
        }
        let hot_x = self.hot_x.unwrap_or(0).min(width - 1);
        let hot_y = self.hot_y.unwrap_or(0).min(height - 1);
        Some(CursorImage { width, height, hot_x, hot_y, rgba })
    }
}

impl CursorImage {
    /// Premultiplied BGRA32 for a 32-bpp top-down DIB (the cursor's color bitmap). Fully transparent pixels are
    /// black, so the AND mask alone keeps them invisible where alpha is ignored.
    pub fn premultiplied_bgra(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len());
        for p in self.rgba.chunks_exact(4) {
            let a = p[3] as u32;
            let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
            out.extend_from_slice(&[pm(p[2]), pm(p[1]), pm(p[0]), p[3]]);
        }
        out
    }

    /// Monochrome AND mask (1 = transparent where alpha == 0), rows padded to 16 bits as `CreateBitmap` expects.
    pub fn and_mask(&self) -> Vec<u8> {
        let stride = (self.width as usize).div_ceil(16) * 2;
        let mut mask = vec![0u8; stride * self.height as usize];
        for (i, p) in self.rgba.chunks_exact(4).enumerate() {
            if p[3] == 0 {
                let (x, y) = (i % self.width as usize, i / self.width as usize);
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
        mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn v(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn hello_control_shape() {
        let m = v(&hello_control("id", "PC", "1.0.0", 2560, 1440, 1.25, &[Codec::Hevc, Codec::H264]));
        assert_eq!(m["type"], "hello");
        assert_eq!(m["role"], "control");
        assert_eq!(m["clientId"], "id");
        assert_eq!(m["clientName"], "PC");
        assert_eq!(m["version"], "1.0.0");
        assert_eq!(m["screenWidth"], 2560);
        assert_eq!(m["screenHeight"], 1440);
        assert_eq!(m["devicePixelRatio"], 1.25);
        assert_eq!(m["codecs"], serde_json::json!(["hevc", "h264"]));
    }

    #[test]
    fn outbound_messages() {
        assert_eq!(v(&hello_video("tok", 1920, 1080)), serde_json::json!({"type":"hello","role":"video","sessionToken":"tok","width":1920,"height":1080}));
        assert_eq!(v(&hello_audio("tok")), serde_json::json!({"type":"hello","role":"audio","sessionToken":"tok"}));
        assert_eq!(v(&auth("h", "c", "n")), serde_json::json!({"type":"auth","hmac":"h","clientId":"c","clientName":"n"}));
        assert_eq!(v(&pair("123456", "c", "n")), serde_json::json!({"type":"pair","code":"123456","clientId":"c","clientName":"n"}));
        assert_eq!(v(&ping(1700000000000)), serde_json::json!({"type":"ping","ts":1700000000000u64}));
        assert_eq!(v(&display_info(3840, 2160, 2.0)), serde_json::json!({"type":"display_info","width":3840,"height":2160,"devicePixelRatio":2.0}));
        assert_eq!(v(&viewer_closed()), serde_json::json!({"type":"viewer_closed"}));
        assert_eq!(v(&request_keyframe()), serde_json::json!({"type":"request_keyframe"}));
        assert_eq!(v(&frame_ack(12345)), serde_json::json!({"type":"frame_ack","seq":12345}));
        assert_eq!(v(&frame_ack(u32::MAX)), serde_json::json!({"type":"frame_ack","seq":4294967295u32}));
        assert_eq!(v(&clipboard("a \"b\"\n€")), serde_json::json!({"type":"clipboard","text":"a \"b\"\n€"}));
    }

    #[test]
    fn parses_clipboard() {
        let m = Inbound::parse(r#"{"type":"clipboard","text":"hello from Mac\n✓"}"#).unwrap();
        assert_eq!(m.kind, "clipboard");
        assert_eq!(m.text.as_deref(), Some("hello from Mac\n✓"));
        assert_eq!(Inbound::parse(r#"{"type":"clipboard"}"#).unwrap().text, None);
    }

    #[test]
    fn input_messages() {
        assert_eq!(v(&input_mouse_move(0.123456789, 1.7)), serde_json::json!({"type":"input","kind":"mouse_move","x":0.12346,"y":1.0}));
        assert_eq!(v(&input_mouse_button(true, 2, 0.5, 0.5)), serde_json::json!({"type":"input","kind":"mouse_down","button":2,"x":0.5,"y":0.5}));
        assert_eq!(v(&input_mouse_button(false, 0, 0.0, 0.0))["kind"], "mouse_up");
        assert_eq!(v(&input_wheel(0.0, -120.0, 0.5, 0.25)), serde_json::json!({"type":"input","kind":"wheel","dx":0.0,"dy":-120.0,"x":0.5,"y":0.25}));
        let m = Modifiers { shift: true, ctrl: true, alt: false, meta: false };
        assert_eq!(
            v(&input_key(true, "KeyA", false, m)),
            serde_json::json!({"type":"input","kind":"key_down","code":"KeyA","repeat":false,"shift":true,"ctrl":true,"alt":false,"meta":false})
        );
        assert_eq!(m.swapped(), Modifiers { shift: true, ctrl: false, alt: false, meta: true });
    }

    #[test]
    fn parses_inbound() {
        let c = Inbound::parse(r#"{"type":"challenge","nonce":"ab","deviceId":"0a1b2c3d4e5f","deviceName":"MacBook","pairingActive":true}"#).unwrap();
        assert_eq!(c.kind, "challenge");
        assert_eq!(c.nonce.as_deref(), Some("ab"));
        assert_eq!(c.device_id.as_deref(), Some("0a1b2c3d4e5f"));
        assert_eq!(c.pairing_active, Some(true));

        let s = Inbound::parse(r#"{"type":"stream_start","sessionToken":"t","wsPort":57820,"mode":"extend","codec":"hevc","fps":60,"width":2560,"height":1440,"audio":true,"control":false,"extra":[1]}"#).unwrap();
        assert_eq!(s.ws_port, Some(57820));
        assert_eq!(s.codec_kind(), Codec::Hevc);
        assert_eq!(s.fps, Some(60.0));
        assert_eq!((s.audio, s.control), (Some(true), Some(false)));

        assert!(Inbound::parse("[]").is_none());
        assert!(Inbound::parse("{}").is_none());
        assert!(Inbound::parse("not json").is_none());
    }

    #[test]
    fn codec_inference() {
        let cfg = |j: &str| Inbound::parse(j).unwrap().codec_kind();
        assert_eq!(cfg(r#"{"type":"video_config","codec":"avc1.640033"}"#), Codec::H264);
        assert_eq!(cfg(r#"{"type":"video_config","codec":"hvc1.1.6.L150.90"}"#), Codec::Hevc);
        assert_eq!(cfg(r#"{"type":"video_config","codec":"hev1.1.6.L150.90"}"#), Codec::Hevc);
        assert_eq!(cfg(r#"{"type":"video_config","codec":"avc1.640033","codecType":"hevc"}"#), Codec::Hevc);
        assert_eq!(cfg(r#"{"type":"video_config"}"#), Codec::H264);
        assert_eq!(cfg(r#"{"type":"video_config","codec":"hvc1.2.4.L150.90","codecType":"hevc10","bitDepth":10}"#), Codec::Hevc10);
        assert_eq!(cfg(r#"{"type":"video_config","codecType":"hevc10"}"#), Codec::Hevc10);
        assert_eq!(cfg(r#"{"type":"video_config","codec":"hvc1.2.4.L150.90","bitDepth":10}"#), Codec::Hevc10);
        assert_eq!(cfg(r#"{"type":"video_config","codecType":"hevc","bitDepth":8}"#), Codec::Hevc);
        assert_eq!(cfg(r#"{"type":"video_config","codecType":"h264","bitDepth":10}"#), Codec::H264);
        assert_eq!(Inbound::parse(r#"{"type":"video_config","bitDepth":10}"#).unwrap().bit_depth, Some(10));
        assert_eq!(cfg(r#"{"type":"stream_start","codec":"hevc10"}"#), Codec::Hevc10);
    }

    #[test]
    fn codec_names() {
        for c in [Codec::H264, Codec::Hevc, Codec::Hevc10] {
            assert_eq!(Codec::from_name(c.as_str()), c);
        }
        assert_eq!(Codec::from_name(" HEVC10 "), Codec::Hevc10);
        assert_eq!((Codec::H264.label(), Codec::Hevc.label(), Codec::Hevc10.label()), ("H.264", "HEVC", "HEVC10"));
        let m = v(&hello_control("id", "PC", "1.3.0", 1920, 1080, 1.0, &[Codec::Hevc10, Codec::Hevc, Codec::H264]));
        assert_eq!(m["codecs"], serde_json::json!(["hevc10", "hevc", "h264"]));
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn parses_cursor_messages() {
        let rgba: Vec<u8> = (0..2 * 2 * 4).map(|i| i as u8).collect();
        let text = format!(r#"{{"type":"cursor","visible":true,"hash":"a1b2c3d4e5f60708","width":2,"height":2,"hotX":1,"hotY":0,"rgba":"{}"}}"#, b64(&rgba));
        let c = CursorMsg::parse(&text).unwrap();
        assert!(c.visible);
        assert_eq!(c.hash.as_deref(), Some("a1b2c3d4e5f60708"));
        assert_eq!((c.width, c.height, c.hot_x, c.hot_y), (Some(2), Some(2), Some(1), Some(0)));
        assert_eq!(c.image(), Some(CursorImage { width: 2, height: 2, hot_x: 1, hot_y: 0, rgba }));

        let hit = CursorMsg::parse(r#"{"type":"cursor","visible":true,"hash":"a1b2c3d4e5f60708"}"#).unwrap();
        assert_eq!(hit.hash.as_deref(), Some("a1b2c3d4e5f60708"));
        assert_eq!(hit.image(), None);

        let hidden = CursorMsg::parse(r#"{"type":"cursor","visible":false}"#).unwrap();
        assert!(!hidden.visible);
        assert_eq!(hidden.hash, None);

        assert!(CursorMsg::parse(r#"{"type":"cursor","hash":"ab"}"#).unwrap().visible); // visible defaults to true
        assert!(CursorMsg::parse(r#"{"type":"video_config","width":2}"#).is_none());
        assert!(CursorMsg::parse("not json").is_none());
        assert!(CursorMsg::parse(r#"{"type":"cursor","width":-1}"#).is_none());
    }

    #[test]
    fn cursor_image_validation() {
        let msg = |w: u32, h: u32, hx: u32, hy: u32, bytes: &[u8]| CursorMsg {
            visible: true,
            hash: Some("h".into()),
            width: Some(w),
            height: Some(h),
            hot_x: Some(hx),
            hot_y: Some(hy),
            rgba: Some(b64(bytes)),
        };
        assert!(msg(64, 64, 0, 0, &[0; 64 * 64 * 4]).image().is_some());
        assert!(msg(65, 1, 0, 0, &[0; 65 * 4]).image().is_none()); // over the 64 cap
        assert!(msg(0, 0, 0, 0, &[]).image().is_none());
        assert!(msg(2, 2, 0, 0, &[0; 15]).image().is_none()); // wrong length
        assert_eq!(msg(2, 3, 9, 9, &[0; 24]).image().map(|i| (i.hot_x, i.hot_y)), Some((1, 2))); // hotspot clamped
        let mut bad = msg(1, 1, 0, 0, &[0; 4]);
        bad.rgba = Some("@@@".into());
        assert!(bad.image().is_none());
        bad.rgba = None;
        assert!(bad.image().is_none());
    }

    #[test]
    fn cursor_bitmaps() {
        // 17 px wide: the AND mask row needs two 16-bit words (4 bytes).
        let mut rgba = vec![0u8; 17 * 2 * 4];
        let opaque_red = [255, 0, 0, 255];
        let half_white = [255, 255, 255, 128];
        let clear_green = [0, 255, 0, 0];
        rgba[0..4].copy_from_slice(&opaque_red);
        rgba[4..8].copy_from_slice(&half_white);
        rgba[8..12].copy_from_slice(&clear_green);
        for p in 3..17 * 2 {
            rgba[p * 4 + 3] = 255; // every other pixel opaque black
        }
        let img = CursorImage { width: 17, height: 2, hot_x: 0, hot_y: 0, rgba };
        let bgra = img.premultiplied_bgra();
        assert_eq!(&bgra[0..4], &[0, 0, 255, 255]);
        assert_eq!(&bgra[4..8], &[128, 128, 128, 128]);
        assert_eq!(&bgra[8..12], &[0, 0, 0, 0]);
        let mask = img.and_mask();
        assert_eq!(mask.len(), 4 * 2);
        assert_eq!(mask, vec![0b0010_0000, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn pairing_codes() {
        assert!(is_valid_pairing_code("482913"));
        assert!(!is_valid_pairing_code("48291"));
        assert!(!is_valid_pairing_code("48291a"));
        assert!(!is_valid_pairing_code("٤٨٢٩١٣")); // non-ASCII digits
    }
}

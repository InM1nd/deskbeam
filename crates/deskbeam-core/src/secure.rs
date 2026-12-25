//! Protocol v3 §1: the clear-text opening, `Noise_NNpsk0_25519_ChaChaPoly_SHA256` and the chunked transport
//! framing. Sans-IO: the Windows app (tokio) and `examples/fake_pc.rs` (blocking) drive the same code.
//!
//! Reads and writes of one socket run in different tasks, so the transport is snow's stateless mode with our
//! own counters: [`Sealer`] and [`Opener`] each own one direction. Counters are implicit (never on the wire),
//! so a message must be sealed only when it is about to be sent, in send order: sealing one and then
//! dropping it desynchronises the peer and the connection dies.

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use snow::{HandshakeState, StatelessTransportState};

pub const NOISE_PARAMS: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
pub const VERSION: u32 = 3;
const TAG: usize = 16;
/// Largest Noise message (ciphertext of one chunk).
pub const CHUNK: usize = 65535;
/// Plaintext carried by a full chunk.
pub const CHUNK_PLAIN: usize = CHUNK - TAG;
/// kind (1) + uint32 BE payload length (4).
pub const HEADER: usize = 5;
/// Largest plaintext (header included) either side accepts in one message.
pub const MAX_PLAINTEXT: usize = 16 << 20;
pub const KIND_JSON: u8 = 0;
pub const KIND_MEDIA: u8 = 1;

/// Pairing code alphabet: no 0 O 1 I L U.
pub const CODE_ALPHABET: &str = "23456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const CODE_LEN: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The peer speaks v1/v2 (answered `challenge`, or a `welcome` without `"v":3`).
    OldPeer,
    /// `noise_error` with its `reason` (`unknown_client`, `pairing_inactive`, `bad_key`, ...).
    Rejected(String),
    /// Malformed opening frame or transport message: close the connection.
    Protocol(String),
    /// A Noise message did not decrypt / authenticate: close the connection.
    Crypto,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::OldPeer => f.write_str("the peer does not speak protocol v3"),
            Error::Rejected(r) => write!(f, "rejected ({r})"),
            Error::Protocol(m) => write!(f, "protocol error: {m}"),
            Error::Crypto => f.write_str("decryption failed"),
        }
    }
}

impl From<snow::Error> for Error {
    fn from(_: snow::Error) -> Error {
        Error::Crypto
    }
}

// ------------------------------------------------------------------ keys

/// `DeskBeam/3|<deviceId>|<clientId>|<0 or 1>`.
pub fn prologue(device_id: &str, client_id: &str, pairing: bool) -> Vec<u8> {
    format!("DeskBeam/3|{device_id}|{client_id}|{}", if pairing { 1 } else { 0 }).into_bytes()
}

/// Paired PSK: the 32 bytes a 64-hex `sharedSecret` decodes to.
pub fn secret_psk(shared_secret: &str) -> Option<[u8; 32]> {
    let s = shared_secret.trim();
    if s.len() != 64 {
        return None;
    }
    hex::decode(s).ok()?.try_into().ok()
}

/// HKDF-SHA256 with one 32-byte output block (RFC 5869: PRK = HMAC(salt, ikm), T(1) = HMAC(PRK, info | 0x01)).
fn hkdf32(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    let mut extract = Hmac::<Sha256>::new_from_slice(salt).expect("any key length");
    extract.update(ikm);
    let prk = extract.finalize().into_bytes();
    let mut expand = Hmac::<Sha256>::new_from_slice(&prk).expect("any key length");
    expand.update(info);
    expand.update(&[1]);
    expand.finalize().into_bytes().into()
}

/// Pairing PSK for a normalised code (see [`normalize_code`]).
pub fn pairing_psk(code: &str) -> [u8; 32] {
    hkdf32(b"DeskBeam/3 pairing", code.as_bytes(), b"")
}

/// User input → the 12-character code, or None. Ignores case, whitespace and dashes (also the typographic ones a
/// paste may bring along).
pub fn normalize_code(input: &str) -> Option<String> {
    let code: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}'))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.chars().count() == CODE_LEN && code.chars().all(|c| CODE_ALPHABET.contains(c))).then_some(code)
}

/// True for a 12-character lowercase hex device id.
pub fn is_device_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// ------------------------------------------------------------------ opening (clear-text WebSocket text frames)

pub fn opening_hello() -> String {
    json!({ "type": "hello", "v": VERSION }).to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    pub device_id: String,
    pub device_name: String,
    pub pairing_active: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Opening {
    #[serde(rename = "type")]
    kind: String,
    v: Option<u32>,
    device_id: Option<String>,
    device_name: Option<String>,
    pairing_active: Option<bool>,
    msg: Option<String>,
    reason: Option<String>,
}

fn parse_opening(text: &str) -> Result<Opening, Error> {
    serde_json::from_str::<Opening>(text).map_err(|_| Error::Protocol("opening frame is not a JSON object".into()))
}

/// Mac → Windows step 2. A v2 Mac answers the hello with its `challenge`.
pub fn parse_welcome(text: &str) -> Result<Welcome, Error> {
    let m = parse_opening(text)?;
    match m.kind.as_str() {
        "challenge" => Err(Error::OldPeer),
        "welcome" if m.v != Some(VERSION) => Err(Error::OldPeer),
        "welcome" => {
            let device_id = m.device_id.unwrap_or_default().to_ascii_lowercase();
            if !is_device_id(&device_id) {
                return Err(Error::Protocol("welcome without a valid deviceId".into()));
            }
            let device_name = m.device_name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| device_id.clone());
            Ok(Welcome { device_id, device_name, pairing_active: m.pairing_active.unwrap_or(false) })
        }
        "noise_error" => Err(Error::Rejected(m.reason.unwrap_or_default())),
        other => Err(Error::Protocol(format!("unexpected {other:?} instead of welcome"))),
    }
}

/// Windows → Mac step 3.
pub fn noise_init(client_id: &str, pairing: bool, msg1: &[u8]) -> String {
    json!({ "type": "noise", "clientId": client_id, "pairing": pairing, "msg": B64.encode(msg1) }).to_string()
}

/// Mac → Windows step 4: Noise message 2, or the `noise_error` reason.
pub fn parse_noise_reply(text: &str) -> Result<Vec<u8>, Error> {
    let m = parse_opening(text)?;
    match m.kind.as_str() {
        "noise" => B64.decode(m.msg.unwrap_or_default().trim()).map_err(|_| Error::Protocol("noise.msg is not base64".into())),
        "noise_error" => Err(Error::Rejected(m.reason.unwrap_or_default())),
        "challenge" => Err(Error::OldPeer),
        other => Err(Error::Protocol(format!("unexpected {other:?} instead of noise"))),
    }
}

// ------------------------------------------------------------------ handshake

fn builder<'a>(psk: &'a [u8; 32], prologue: &'a [u8]) -> snow::Builder<'a> {
    snow::Builder::new(NOISE_PARAMS.parse().expect("valid Noise pattern")).psk(0, psk).prologue(prologue)
}

fn split(hs: HandshakeState) -> Result<(Sealer, Opener), Error> {
    let state = Arc::new(hs.into_stateless_transport_mode()?);
    Ok((Sealer { state: state.clone(), nonce: 0 }, Opener { state, nonce: 0 }))
}

/// Windows' half of the handshake between message 1 and message 2.
pub struct Initiator(HandshakeState);

impl Initiator {
    /// Returns the initiator and Noise message 1 (empty payload).
    pub fn start(psk: &[u8; 32], prologue: &[u8]) -> Result<(Initiator, Vec<u8>), Error> {
        Initiator::start_with(builder(psk, prologue))
    }

    fn start_with(b: snow::Builder<'_>) -> Result<(Initiator, Vec<u8>), Error> {
        let mut hs = b.build_initiator()?;
        let mut msg = vec![0u8; 128];
        let n = hs.write_message(&[], &mut msg)?;
        msg.truncate(n);
        Ok((Initiator(hs), msg))
    }

    /// Reads message 2 (its payload must be empty) and enters transport mode.
    pub fn finish(mut self, msg2: &[u8]) -> Result<(Sealer, Opener), Error> {
        if msg2.len() > 1024 {
            return Err(Error::Protocol("noise message 2 too long".into()));
        }
        let mut payload = vec![0u8; msg2.len()];
        if self.0.read_message(msg2, &mut payload)? != 0 {
            return Err(Error::Protocol("noise message 2 carries a payload".into()));
        }
        split(self.0)
    }
}

/// The Mac's half (tests and fake peers): reads message 1, returns message 2 and the transport.
pub fn respond(psk: &[u8; 32], prologue: &[u8], msg1: &[u8]) -> Result<(Vec<u8>, Sealer, Opener), Error> {
    respond_with(builder(psk, prologue), msg1)
}

fn respond_with(b: snow::Builder<'_>, msg1: &[u8]) -> Result<(Vec<u8>, Sealer, Opener), Error> {
    let mut hs = b.build_responder()?;
    if msg1.len() > 1024 {
        return Err(Error::Protocol("noise message 1 too long".into()));
    }
    let mut payload = vec![0u8; msg1.len()];
    if hs.read_message(msg1, &mut payload)? != 0 {
        return Err(Error::Protocol("noise message 1 carries a payload".into()));
    }
    let mut msg2 = vec![0u8; 128];
    let n = hs.write_message(&[], &mut msg2)?;
    msg2.truncate(n);
    let (s, o) = split(hs)?;
    Ok((msg2, s, o))
}

// ------------------------------------------------------------------ transport

/// Number of Noise messages a plaintext of `plain` bytes is split into (at least one).
fn chunks(plain: usize) -> usize {
    plain.div_ceil(CHUNK_PLAIN).max(1)
}

/// Ciphertext size of a message carrying `payload` bytes.
pub fn sealed_len(payload: usize) -> usize {
    let plain = HEADER + payload;
    plain + chunks(plain) * TAG
}

/// Largest WebSocket binary frame a peer may send: what [`MAX_PLAINTEXT`] seals to. Configure the WebSocket
/// library with it so an oversized frame is refused before it is buffered.
pub fn max_frame_len() -> usize {
    sealed_len(MAX_PLAINTEXT - HEADER)
}

/// Outgoing direction. One per socket, used by the task that writes to it.
pub struct Sealer {
    state: Arc<StatelessTransportState>,
    nonce: u64,
}

impl Sealer {
    /// One DeskBeam message → one WebSocket binary frame. Call only right before the frame is sent.
    pub fn seal(&mut self, kind: u8, payload: &[u8]) -> Result<Vec<u8>, Error> {
        if HEADER + payload.len() > MAX_PLAINTEXT {
            return Err(Error::Protocol("message over 16 MiB".into()));
        }
        let mut plain = Vec::with_capacity(HEADER + payload.len());
        plain.push(kind);
        plain.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        plain.extend_from_slice(payload);
        let mut out = vec![0u8; sealed_len(payload.len())];
        let mut at = 0;
        for chunk in plain.chunks(CHUNK_PLAIN) {
            at += self.state.write_message(self.nonce, chunk, &mut out[at..at + chunk.len() + TAG])?;
            self.nonce += 1;
        }
        debug_assert_eq!(at, out.len());
        Ok(out)
    }

    pub fn seal_json(&mut self, text: &str) -> Result<Vec<u8>, Error> {
        self.seal(KIND_JSON, text.as_bytes())
    }

    pub fn seal_media(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.seal(KIND_MEDIA, data)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Json(String),
    /// Section 3 header + payload.
    Media(Vec<u8>),
}

/// Incoming direction. One per socket, used by the task that reads from it.
pub struct Opener {
    state: Arc<StatelessTransportState>,
    nonce: u64,
}

impl Opener {
    /// One WebSocket binary frame → one message. Any error means: close the connection.
    pub fn open(&mut self, frame: &[u8]) -> Result<Message, Error> {
        // Limits first, so nothing oversized or malformed is decrypted.
        if frame.len() > max_frame_len() {
            return Err(Error::Protocol("message over 16 MiB".into()));
        }
        let rest = frame.len() % CHUNK;
        if frame.len() < HEADER + TAG || (rest != 0 && rest < TAG) {
            return Err(Error::Protocol("truncated message".into()));
        }
        let mut plain = vec![0u8; frame.len()];
        let mut n = 0;
        for chunk in frame.chunks(CHUNK) {
            n += self.state.read_message(self.nonce, chunk, &mut plain[n..])?;
            self.nonce += 1;
        }
        plain.truncate(n);
        if n < HEADER {
            return Err(Error::Protocol("truncated message".into()));
        }
        let len = u32::from_be_bytes(plain[1..5].try_into().unwrap()) as usize;
        if len != n - HEADER {
            return Err(Error::Protocol("payload length mismatch".into()));
        }
        let kind = plain[0];
        plain.drain(..HEADER);
        match kind {
            KIND_JSON => String::from_utf8(plain).map(Message::Json).map_err(|_| Error::Protocol("JSON message is not UTF-8".into())),
            KIND_MEDIA => Ok(Message::Media(plain)),
            k => Err(Error::Protocol(format!("unknown message kind {k}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE: &str = "a1b2c3d4e5f6";
    const CLIENT: &str = "11111111-2222-3333-4444-555555555555";

    fn psk() -> [u8; 32] {
        std::array::from_fn(|i| i as u8)
    }

    /// The fixed-ephemeral pair of §1.4.
    fn vector_pair() -> (Vec<u8>, Vec<u8>, Vec<u8>, (Sealer, Opener), (Sealer, Opener)) {
        let (psk, pro) = (psk(), prologue(DEVICE, CLIENT, false));
        let (ei, er) = ([0x11u8; 32], [0x22u8; 32]);
        let (init, msg1) = Initiator::start_with(builder(&psk, &pro).fixed_ephemeral_key_for_testing_only(&ei)).unwrap();
        let mut hs = builder(&psk, &pro).fixed_ephemeral_key_for_testing_only(&er).build_responder().unwrap();
        let mut buf = [0u8; 128];
        assert_eq!(hs.read_message(&msg1, &mut buf).unwrap(), 0);
        let n = hs.write_message(&[], &mut buf).unwrap();
        let msg2 = buf[..n].to_vec();
        let hash = hs.get_handshake_hash().to_vec();
        let responder = split(hs).unwrap();
        let initiator = init.finish(&msg2).unwrap();
        (msg1, msg2, hash, initiator, responder)
    }

    #[test]
    fn section_1_4_vectors() {
        let (msg1, msg2, hash, (mut is, mut io), (mut rs, mut ro)) = vector_pair();
        assert_eq!(hex::encode(&msg1), "7b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f13dbc910b9662e97085a33828df602684a");
        assert_eq!(hex::encode(&msg2), "0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f207a69bb22fb0fa939ed1d5a88251d1dff");
        assert_eq!(hex::encode(&hash), "535530bb03736507e468831115d58afcbab94f9f43ebcbc6b242beb016cf14ca");
        let ping = r#"{"type":"ping"}"#;
        let i0 = is.seal_json(ping).unwrap();
        let i1 = is.seal_json(ping).unwrap();
        assert_eq!(hex::encode(&i0), "082d88d4422c972b41e7ffa77a56d77d7f890c1ebfc234771b03855f71206e60ee72113b");
        assert_eq!(hex::encode(&i1), "43193a2b0ae5e77819c74a5b69d8d2e2d5c432084069c68a59bb3728b693d0872b44095f");
        let r0 = rs.seal_json(ping).unwrap();
        let r1 = rs.seal_json(ping).unwrap();
        assert_eq!(hex::encode(&r0), "d94a3bf4886ea966885372e550e4ba45157b6c3f4fe148f10c641a521a9c152ed4cdd441");
        assert_eq!(hex::encode(&r1), "471127a18eead68652092e30c276cd164106af634f8e9c41e2cd748b3f48a02d0973ab82");
        for frame in [&i0, &i1] {
            assert_eq!(ro.open(frame).unwrap(), Message::Json(ping.into()));
        }
        for frame in [&r0, &r1] {
            assert_eq!(io.open(frame).unwrap(), Message::Json(ping.into()));
        }
    }

    #[test]
    fn pairing_psk_vector() {
        assert_eq!(hex::encode(pairing_psk("K7QM2XWPD4NR")), "54b8858a6d5781aa99adaf4b156d3bc5e6ced76ba960074591231a0515181179");
    }

    #[test]
    fn hkdf_rfc5869_case_1() {
        // RFC 5869 A.1 (first 32 bytes of the 42-byte OKM).
        let ikm = [0x0bu8; 22];
        let salt: Vec<u8> = (0x00..=0x0c).collect();
        let info: Vec<u8> = (0xf0..=0xf9).collect();
        assert_eq!(hex::encode(hkdf32(&salt, &ikm, &info)), "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf");
    }

    #[test]
    fn code_input() {
        for ok in ["K7QM2XWPD4NR", "k7qm-2xwp-d4nr", " K7QM 2XWP D4NR\n", "K7QM\u{2013}2XWP\u{2013}D4NR", "k7QM-2xwp d4NR"] {
            assert_eq!(normalize_code(ok).as_deref(), Some("K7QM2XWPD4NR"), "{ok:?}");
        }
        for bad in ["", "K7QM2XWPD4N", "K7QM2XWPD4NRX", "K7QM2XWPD4N0", "O7QM2XWPD4NR", "I7QM2XWPD4NR", "L7QM2XWPD4NR", "U7QM2XWPD4NR", "K7QM2XWPD4N1", "K7QM_2XWP_D4NR", "Ｋ7QM2XWPD4NR", "123456"] {
            assert_eq!(normalize_code(bad), None, "{bad:?}");
        }
        assert_eq!(CODE_ALPHABET.len(), 30);
    }

    #[test]
    fn secrets_and_ids() {
        assert_eq!(secret_psk(&"0f".repeat(32)), Some([0x0f; 32]));
        assert_eq!(secret_psk(&"0f".repeat(31)), None);
        assert_eq!(secret_psk(&"zz".repeat(32)), None);
        assert!(is_device_id("a1b2c3d4e5f6"));
        assert!(!is_device_id("A1B2C3D4E5F6"));
        assert!(!is_device_id("a1b2c3d4e5f"));
        assert_eq!(prologue("a1b2c3d4e5f6", "c", true), b"DeskBeam/3|a1b2c3d4e5f6|c|1");
    }

    #[test]
    fn opening_frames() {
        assert_eq!(serde_json::from_str::<serde_json::Value>(&opening_hello()).unwrap(), json!({"type":"hello","v":3}));
        let w = parse_welcome(r#"{"type":"welcome","v":3,"deviceId":"A1B2C3D4E5F6","deviceName":"MacBook","pairingActive":true}"#).unwrap();
        assert_eq!(w, Welcome { device_id: "a1b2c3d4e5f6".into(), device_name: "MacBook".into(), pairing_active: true });
        assert_eq!(parse_welcome(r#"{"type":"challenge","nonce":"ab"}"#), Err(Error::OldPeer));
        assert_eq!(parse_welcome(r#"{"type":"welcome","deviceId":"a1b2c3d4e5f6"}"#), Err(Error::OldPeer));
        assert_eq!(parse_welcome(r#"{"type":"welcome","v":2,"deviceId":"a1b2c3d4e5f6"}"#), Err(Error::OldPeer));
        assert!(matches!(parse_welcome(r#"{"type":"welcome","v":3,"deviceId":"nope"}"#), Err(Error::Protocol(_))));
        assert!(matches!(parse_welcome("[]"), Err(Error::Protocol(_))));
        let n: serde_json::Value = serde_json::from_str(&noise_init(CLIENT, true, &[1, 2, 3])).unwrap();
        assert_eq!(n, json!({"type":"noise","clientId":CLIENT,"pairing":true,"msg":"AQID"}));
        assert_eq!(parse_noise_reply(r#"{"type":"noise","msg":"AQID"}"#), Ok(vec![1, 2, 3]));
        assert_eq!(parse_noise_reply(r#"{"type":"noise_error","reason":"bad_key"}"#), Err(Error::Rejected("bad_key".into())));
        assert!(matches!(parse_noise_reply(r#"{"type":"noise","msg":"@@"}"#), Err(Error::Protocol(_))));
    }

    fn pair_with(psk_i: [u8; 32], pro_i: Vec<u8>, psk_r: [u8; 32], pro_r: Vec<u8>) -> Result<((Sealer, Opener), (Sealer, Opener)), Error> {
        let (init, msg1) = Initiator::start(&psk_i, &pro_i)?;
        let (msg2, rs, ro) = respond(&psk_r, &pro_r, &msg1)?;
        Ok((init.finish(&msg2)?, (rs, ro)))
    }

    fn connected() -> ((Sealer, Opener), (Sealer, Opener)) {
        let pro = prologue(DEVICE, CLIENT, false);
        pair_with(psk(), pro.clone(), psk(), pro).unwrap()
    }

    #[test]
    fn multi_chunk_messages() {
        let ((mut s, _), (_, mut o)) = connected();
        for size in [0usize, 65514, 65515, 2 << 20] {
            let payload: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
            let frame = s.seal_media(&payload).unwrap();
            assert_eq!(frame.len(), sealed_len(size));
            let expected_chunks = if size <= 65514 { 1 } else { (size + HEADER).div_ceil(CHUNK_PLAIN) };
            assert_eq!(frame.len(), size + HEADER + expected_chunks * TAG, "{size}");
            assert_eq!(o.open(&frame).unwrap(), Message::Media(payload), "{size}");
        }
        assert_eq!(sealed_len(65514), CHUNK); // exactly one full chunk
        assert_eq!(sealed_len(65515), CHUNK + 1 + TAG);
    }

    #[test]
    fn wrong_psk_or_prologue_fails() {
        let pro = prologue(DEVICE, CLIENT, false);
        let other = [7u8; 32];
        assert_eq!(pair_with(psk(), pro.clone(), other, pro.clone()).err(), Some(Error::Crypto));
        assert_eq!(pair_with(psk(), pro.clone(), psk(), prologue(DEVICE, CLIENT, true)).err(), Some(Error::Crypto));
        assert_eq!(pair_with(psk(), pro, psk(), prologue("a1b2c3d4e5f7", CLIENT, false)).err(), Some(Error::Crypto));
    }

    #[test]
    fn tampering_is_rejected() {
        let ((mut s, _), (_, mut o)) = connected();
        let mut frame = s.seal_json(r#"{"type":"ping"}"#).unwrap();
        frame[7] ^= 1;
        assert_eq!(o.open(&frame), Err(Error::Crypto));
        // A tampered second chunk too.
        let ((mut s, _), (_, mut o)) = connected();
        let mut big = s.seal_media(&vec![0u8; 100_000]).unwrap();
        big[CHUNK + 3] ^= 0x80;
        assert_eq!(o.open(&big), Err(Error::Crypto));
    }

    #[test]
    fn reordering_and_replay_are_rejected() {
        let ((mut s, _), (_, mut o)) = connected();
        let _a = s.seal_json("{}").unwrap();
        let b = s.seal_json("[]").unwrap();
        assert_eq!(o.open(&b), Err(Error::Crypto));
        let ((mut s, _), (_, mut o)) = connected();
        let a2 = s.seal_json("{}").unwrap();
        assert_eq!(o.open(&a2).unwrap(), Message::Json("{}".into()));
        assert_eq!(o.open(&a2), Err(Error::Crypto)); // replay
        // Dropping a sealed message desynchronises the counters for good.
        let ((mut s, _), (_, mut o)) = connected();
        let _dropped = s.seal_json("{}").unwrap();
        assert_eq!(o.open(&s.seal_json("{}").unwrap()), Err(Error::Crypto));
    }

    #[test]
    fn truncation_is_rejected() {
        let ((mut s, _), (_, mut o)) = connected();
        let frame = s.seal_media(&vec![9u8; 200_000]).unwrap();
        // Cut exactly at a chunk boundary: the remaining chunks decrypt, but the length no longer matches.
        assert_eq!(o.open(&frame[..CHUNK * 2]), Err(Error::Protocol("payload length mismatch".into())));
        let ((mut s, _), (_, mut o)) = connected();
        let frame = s.seal_media(&vec![9u8; 200_000]).unwrap();
        assert_eq!(o.open(&frame[..CHUNK * 2 + 5]), Err(Error::Protocol("truncated message".into())));
        assert_eq!(o.open(&[0u8; 20]), Err(Error::Protocol("truncated message".into())));
        assert!(matches!(o.open(&vec![0u8; max_frame_len() + 1]), Err(Error::Protocol(_))));
    }

    #[test]
    fn bad_plaintext_is_rejected() {
        let ((mut s, _), (_, mut o)) = connected();
        assert_eq!(o.open(&s.seal(2, b"x").unwrap()), Err(Error::Protocol("unknown message kind 2".into())));
        assert_eq!(o.open(&s.seal(KIND_JSON, &[0xff, 0xfe]).unwrap()), Err(Error::Protocol("JSON message is not UTF-8".into())));
        assert!(s.seal_media(&vec![0u8; MAX_PLAINTEXT - HEADER + 1]).is_err());
        let max = s.seal_media(&vec![0u8; MAX_PLAINTEXT - HEADER]).unwrap();
        assert_eq!(max.len(), max_frame_len());
    }

    #[test]
    fn both_directions_are_independent() {
        let ((mut is, mut io), (mut rs, mut ro)) = connected();
        for i in 0..5 {
            let m = format!("{{\"n\":{i}}}");
            assert_eq!(ro.open(&is.seal_json(&m).unwrap()).unwrap(), Message::Json(m.clone()));
            assert_eq!(io.open(&rs.seal_json(&m).unwrap()).unwrap(), Message::Json(m));
        }
    }
}

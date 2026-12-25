//! Protocol v3 §1 on a tokio WebSocket. Every socket of every role (control, video, audio, pc_video, pc_audio)
//! is opened with [`connect_secure`]: clear-text hello / welcome / noise, then only Noise transport messages in
//! binary frames. Nothing from the opening is trusted until the handshake has succeeded.

use std::time::Duration;

use deskbeam_core::endpoint::ws_url;
use deskbeam_core::secure::{self, Initiator, Message as Plain, Opener, Sealer, Welcome};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_with_config, WebSocketStream};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Protocol §1.1: the whole opening has a 10 s deadline.
const OPENING_TIMEOUT: Duration = Duration::from_secs(10);

type Ws = WebSocketStream<TcpStream>;

/// Which PSK the handshake uses.
pub enum Key<'a> {
    /// Control socket: the stored secret of whichever Mac the welcome names (a manual address has no deviceId).
    Lookup(&'a (dyn Fn(&str) -> Option<[u8; 32]> + Sync)),
    /// Media sockets: the Mac of the control connection, nobody else.
    Paired { device_id: &'a str, psk: [u8; 32] },
    /// Pairing on the control socket with a normalised 12-character code.
    Pairing { code: &'a str },
}

#[derive(Debug)]
pub enum ConnectError {
    Io(String),
    /// The Mac does not speak v3 (it answered `challenge`): "Update Cyclop on your Mac".
    OldMac,
    /// No stored secret for this Mac.
    NotPaired(Welcome),
    /// `noise_error` (`unknown_client`, `pairing_inactive`, `bad_key`). Never a reason to delete a secret.
    Rejected { reason: String, welcome: Welcome },
    Protocol(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Io(e) | ConnectError::Protocol(e) => f.write_str(e),
            ConnectError::OldMac => f.write_str("the Mac runs an old Cyclop"),
            ConnectError::NotPaired(w) => write!(f, "not paired with {}", w.device_name),
            ConnectError::Rejected { reason, .. } => write!(f, "refused ({reason})"),
        }
    }
}

fn protocol(e: secure::Error) -> ConnectError {
    match e {
        secure::Error::OldPeer => ConnectError::OldMac,
        e => ConnectError::Protocol(e.to_string()),
    }
}

/// Writing half: seals each message right before it goes out, so the implicit counters stay in send order.
pub struct SecureTx {
    sink: SplitSink<Ws, Message>,
    sealer: Sealer,
}

impl SecureTx {
    pub async fn send_json(&mut self, text: &str) -> Result<(), String> {
        let frame = self.sealer.seal_json(text).map_err(|e| e.to_string())?;
        self.sink.send(Message::Binary(frame)).await.map_err(|e| e.to_string())
    }

    /// One media message (Protocol §1.3 kind 1): a §3 video or audio frame.
    pub async fn send_media(&mut self, data: &[u8]) -> Result<(), String> {
        let frame = self.sealer.seal_media(data).map_err(|e| e.to_string())?;
        self.sink.send(Message::Binary(frame)).await.map_err(|e| e.to_string())
    }

    pub async fn close(&mut self) {
        let _ = self.sink.close().await;
    }
}

/// Reading half.
pub struct SecureRx {
    stream: SplitStream<Ws>,
    opener: Opener,
}

impl SecureRx {
    /// Next message; None when the socket closed. An error means the connection must be dropped (bad frame,
    /// decryption failure, text frame after the opening). Cancel-safe: decryption happens after the only await.
    pub async fn recv(&mut self) -> Option<Result<Plain, String>> {
        loop {
            match self.stream.next().await? {
                Ok(Message::Binary(frame)) => return Some(self.opener.open(&frame).map_err(|e| e.to_string())),
                Ok(Message::Text(_)) => return Some(Err("text frame after the opening".into())),
                Ok(Message::Close(_)) => return None,
                Ok(_) => {} // ping / pong (tungstenite answers pings itself)
                Err(e) => return Some(Err(e.to_string())),
            }
        }
    }
}

/// TCP (TCP_NODELAY) + WebSocket, with frame limits so an oversized message is refused before it is buffered.
async fn connect_ws(host: &str, port: u16) -> Result<Ws, ConnectError> {
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| ConnectError::Io("timed out".into()))?
        .map_err(|e| ConnectError::Io(e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    let config = WebSocketConfig { max_message_size: Some(secure::max_frame_len()), max_frame_size: Some(secure::max_frame_len()), ..Default::default() };
    let (ws, _) = timeout(CONNECT_TIMEOUT, client_async_with_config(ws_url(host, port), tcp, Some(config)))
        .await
        .map_err(|_| ConnectError::Io("timed out".into()))?
        .map_err(|e| ConnectError::Io(e.to_string()))?;
    Ok(ws)
}

/// Next opening text frame (pings skipped).
async fn opening_text(stream: &mut SplitStream<Ws>) -> Result<String, ConnectError> {
    loop {
        match stream.next().await {
            Some(Ok(Message::Text(t))) => return Ok(t),
            Some(Ok(Message::Binary(_))) => return Err(ConnectError::Protocol("binary frame during the opening".into())),
            Some(Ok(Message::Close(_))) | None => return Err(ConnectError::Io("connection closed".into())),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(ConnectError::Io(e.to_string())),
        }
    }
}

/// Opens one secure socket to the Mac (Protocol §1.1 / §1.2). The first transport message (the role's `hello`)
/// is the caller's.
pub async fn connect_secure(host: &str, port: u16, client_id: &str, key: Key<'_>) -> Result<(SecureTx, SecureRx, Welcome), ConnectError> {
    let deadline = Instant::now() + OPENING_TIMEOUT;
    let timed_out = |_| ConnectError::Io("timed out".into());
    let ws = timeout_at(deadline, connect_ws(host, port)).await.map_err(timed_out)??;
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::Text(secure::opening_hello())).await.map_err(|e| ConnectError::Io(e.to_string()))?;
    let text = timeout_at(deadline, opening_text(&mut stream)).await.map_err(timed_out)??;
    let welcome = secure::parse_welcome(&text).map_err(protocol)?;

    let (psk, pairing) = match key {
        Key::Lookup(find) => match find(&welcome.device_id) {
            Some(psk) => (psk, false),
            None => return Err(ConnectError::NotPaired(welcome)),
        },
        Key::Paired { device_id, psk } => {
            if !device_id.eq_ignore_ascii_case(&welcome.device_id) {
                return Err(ConnectError::Protocol(format!("expected Mac {device_id}, {} answered", welcome.device_id)));
            }
            (psk, false)
        }
        Key::Pairing { code } => (secure::pairing_psk(code), true),
    };
    let prologue = secure::prologue(&welcome.device_id, client_id, pairing);
    let (initiator, msg1) = Initiator::start(&psk, &prologue).map_err(protocol)?;
    sink.send(Message::Text(secure::noise_init(client_id, pairing, &msg1))).await.map_err(|e| ConnectError::Io(e.to_string()))?;
    let text = timeout_at(deadline, opening_text(&mut stream)).await.map_err(timed_out)??;
    let msg2 = match secure::parse_noise_reply(&text) {
        Ok(m) => m,
        Err(secure::Error::Rejected(reason)) => return Err(ConnectError::Rejected { reason, welcome }),
        Err(e) => return Err(protocol(e)),
    };
    let (sealer, opener) = initiator.finish(&msg2).map_err(protocol)?;
    Ok((SecureTx { sink, sealer }, SecureRx { stream, opener }, welcome))
}

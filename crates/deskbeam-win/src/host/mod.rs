//! Open PC host (Protocol §6): this PC's screen, sound and input for a Mac, for one session; or its screen and sound
//! for a TV (§7).
//!
//! Self-contained on purpose: [`run`] takes everything it needs in [`Params`] (address, keys, session token,
//! `pc_start` options) and owns `pc_video` + `pc_audio`, capture, encoding, cursor and input until the session
//! ends. It never looks at tray or settings state, so the same code can run in a separate process.

mod boost;
pub mod capture;
pub mod encode;
pub mod input;
pub mod loopback;
pub mod selftest;
mod stream;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use deskbeam_core::config::Picture;
use deskbeam_core::layout::Rect;
use deskbeam_core::pc::{Input, PcStart};
use deskbeam_core::protocol::{self, Inbound};
use deskbeam_core::secure::Message as Plain;
use tokio::sync::{mpsc, oneshot};

pub use stream::Failure;
use stream::{Cmd, Out, Shared};

use crate::network::MediaAuth;
use crate::secure_ws::connect_secure;
use crate::storage::log;

pub struct Params {
    /// The Mac's address and control port (`pc_start.wsPort` overrides the port).
    pub host: String,
    pub port: u16,
    pub auth: MediaAuth,
    pub start: PcStart,
    /// `pc_config.secureDesktop`: whether this process can show the secure desktop.
    pub secure_desktop: bool,
    /// Whether sound is sent; may change at any time.
    pub audio: Arc<AtomicBool>,
    /// The PC itself is silent while its sound is sent; may change at any time.
    pub mute: Arc<AtomicBool>,
    /// A TV (§7) only watches: the pointer is in the picture, and nothing it sends reaches the keyboard or mouse.
    pub tv: Option<Arc<Watch>>,
}

/// What the user picked for a TV; may change at any time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// None = the primary one.
    pub monitor: Option<String>,
    pub picture: Picture,
}

/// A share to a TV, seen from outside.
pub struct Watch {
    pub choice: Mutex<Choice>,
    /// Size of the picture as it is sent.
    pub size: Mutex<(u32, u32)>,
    /// Frames the TV has shown, and bytes of video sent to it.
    pub shown: AtomicU32,
    pub bytes: AtomicU64,
}

impl Watch {
    pub fn new(choice: Choice) -> Watch {
        Watch { choice: Mutex::new(choice), size: Mutex::new((0, 0)), shown: AtomicU32::new(0), bytes: AtomicU64::new(0) }
    }
}

/// One session at a time: Windows duplicates an output only once per process.
struct Slot;

impl Slot {
    fn take() -> Option<Slot> {
        (!BUSY.swap(true, Ordering::AcqRel)).then_some(Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

static BUSY: AtomicBool = AtomicBool::new(false);

/// Joins a session thread off the async runtime.
async fn join(handle: Option<std::thread::JoinHandle<()>>) {
    if let Some(h) = handle {
        let _ = tokio::task::spawn_blocking(move || h.join()).await;
    }
}

/// One session: Ok when it ended normally (the Mac closed `pc_video`, or `stop` fired / was dropped), Err with
/// the `pc_error` to send otherwise. Every key and button is released before this returns.
pub async fn run(p: Params, stop: oneshot::Receiver<()>) -> Result<(), Failure> {
    let Some(_slot) = Slot::take() else {
        return Err(if p.tv.is_some() {
            Failure::new("disabled", crate::lang::t("A Mac has this PC open. End that session first.", "Этот компьютер открыт на Mac. Сначала закройте его там."))
        } else {
            Failure::new("internal", "This PC's screen is on a TV right now. Stop sharing it first.")
        });
    };
    let _boost = boost::Boost::new();
    let epoch = Instant::now();
    let shared = Arc::new(Shared { outstanding: AtomicU32::new(0), monitor: Arc::new(Mutex::new(Rect::default())) });
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    let video = {
        let (start, secure, tv, shared) = (p.start.clone(), p.secure_desktop, p.tv.clone(), shared.clone());
        std::thread::Builder::new()
            .name("deskbeam-capture".into())
            .spawn(move || unsafe {
                use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                stream::run(start, secure, tv, cmd_rx, out_tx, shared, epoch);
                CoUninitialize();
            })
            .map_err(|e| Failure::new("internal", format!("Starting capture failed: {e}")))?
    };
    let result = session(&p, stop, cmd_tx, out_rx, shared, epoch).await;
    join(Some(video)).await;
    input::release_all();
    result
}

async fn session(
    p: &Params,
    mut stop: oneshot::Receiver<()>,
    cmd_tx: std::sync::mpsc::Sender<Cmd>,
    mut out_rx: mpsc::UnboundedReceiver<Out>,
    shared: Arc<Shared>,
    epoch: Instant,
) -> Result<(), Failure> {
    let token = p.start.session_token.as_str();
    // Capture and encoder first: a PC that cannot stream answers pc_error without opening any socket.
    let config = tokio::select! {
        m = out_rx.recv() => match m {
            Some(Out::Config(json)) => json,
            Some(Out::Failed(f)) => return Err(f),
            _ => return Err(Failure::new("internal", "Capture ended before it started.")),
        },
        _ = &mut stop => return Ok(()),
    };
    let port = p.start.ws_port.unwrap_or(p.port);
    let socket = |role: &'static str| async move {
        let (mut tx, rx, _) = connect_secure(&p.host, port, &p.auth.client_id, p.auth.key())
            .await
            .map_err(|e| Failure::new("internal", format!("Opening {role} failed: {e}")))?;
        tx.send_json(&protocol::hello_pc(role, token)).await.map_err(|e| Failure::new("internal", format!("{role}: {e}")))?;
        Ok::<_, Failure>((tx, rx))
    };
    let (mut vtx, mut vrx) = socket("pc_video").await?;
    vtx.send_json(&config).await.map_err(|e| Failure::new("internal", format!("pc_video: {e}")))?;
    let (mut atx, mut arx) = socket("pc_audio").await?;
    log(&format!("host: session started for {}", p.auth.device_id));

    // Writers: video in the capture thread's order; audio on its own socket so it never waits behind a keyframe.
    let writer_shared = shared.clone();
    let watch = p.tv.clone();
    let mut video_writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            let sent = match m {
                Out::Config(j) | Out::Cursor(j) => vtx.send_json(&j).await,
                Out::Frame(f) => {
                    let r = vtx.send_media(&f).await;
                    writer_shared.outstanding.fetch_sub(1, Ordering::AcqRel);
                    if let Some(w) = &watch {
                        w.bytes.fetch_add(f.len() as u64, Ordering::Relaxed);
                    }
                    r
                }
                Out::Failed(f) => return Err(f),
            };
            if let Err(e) = sent {
                log(&format!("host: pc_video closed: {e}"));
                return Ok(());
            }
        }
        Ok(())
    });
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(32);
    let audio_writer = tokio::spawn(async move {
        while let Some(f) = audio_rx.recv().await {
            if atx.send_media(&f).await.is_err() {
                break;
            }
        }
    });
    let loopback = loopback::Loopback::spawn(p.audio.clone(), p.mute.clone(), epoch, move |f| {
        let _ = audio_tx.try_send(f); // a stalled socket drops sound rather than queueing it
    });
    let (in_tx, in_rx) = std::sync::mpsc::channel();
    let input_thread = {
        let monitor = shared.monitor.clone();
        std::thread::Builder::new().name("deskbeam-input".into()).spawn(move || input::run(in_rx, monitor)).ok()
    };

    let mut audio_open = true;
    let result = loop {
        tokio::select! {
            _ = &mut stop => break Ok(()),
            r = &mut video_writer => break r.unwrap_or(Ok(())),
            m = vrx.recv() => match m {
                Some(Ok(Plain::Json(text))) => {
                    let Some(msg) = Inbound::parse(&text) else { continue };
                    match msg.kind.as_str() {
                        "input" | "release_all" | "pc_options" if p.tv.is_some() => {}
                        "frame_ack" => if let Some(seq) = msg.seq {
                            if let Some(w) = &p.tv { w.shown.fetch_add(1, Ordering::Relaxed); }
                            let _ = cmd_tx.send(Cmd::Ack(seq));
                        },
                        "input" => match Input::parse(&text) {
                            Some(i) => { let _ = in_tx.send(input::Cmd::Input(i)); }
                            None => log("host: dropped a malformed input message"),
                        },
                        "request_keyframe" => { let _ = cmd_tx.send(Cmd::Keyframe); }
                        "pc_options" => {
                            if let Some(id) = msg.monitor { let _ = cmd_tx.send(Cmd::Monitor(id)); }
                            if let Some(on) = msg.audio { p.audio.store(on, Ordering::Relaxed); }
                        }
                        "release_all" => { let _ = in_tx.send(input::Cmd::ReleaseAll); }
                        _ => {}
                    }
                }
                Some(Ok(Plain::Media(_))) => {}
                Some(Err(e)) => { log(&format!("host: pc_video: {e}")); break Ok(()); }
                None => break Ok(()), // the Mac closed pc_video: the session is over (§6.1)
            },
            m = arx.recv(), if audio_open => if !matches!(m, Some(Ok(_))) { audio_open = false; },
        }
    };
    video_writer.abort();
    audio_writer.abort();
    drop(in_tx);
    join(input_thread).await;
    let _ = tokio::task::spawn_blocking(move || drop(loopback)).await;
    log(&format!("host: session ended ({})", result.as_ref().map(|_| "ok".to_string()).unwrap_or_else(|f| f.to_string())));
    result
}

//! The capture → convert → encode loop on its own thread, for one Open PC session. It owns the D3D11 device,
//! the duplication and the encoder, rebuilds them when the desktop changes under it (mode change, desktop switch,
//! another monitor), and emits `pc_config`, cursor messages and video frames in the order they must be sent.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskbeam_core::config::Picture;
use deskbeam_core::cursor;
use deskbeam_core::frames;
use deskbeam_core::layout::Rect;
use deskbeam_core::pc::{self, InFlight, Pacer, PcStart};
use deskbeam_core::protocol::{self, Codec, CursorImage, PcConfig};
use tokio::sync::mpsc::UnboundedSender;

use super::capture::{self, Converter, Device, Duplication, Next, Output, Pointer, WithPointer};
use super::encode::{Encoded, Encoder, Sink};
use super::Watch;
use crate::storage::log;

/// Why a session could not start or had to end (`pc_error.reason`, Protocol §6.1).
#[derive(Debug, Clone)]
pub struct Failure {
    pub reason: &'static str,
    pub message: String,
}

impl Failure {
    pub fn new(reason: &'static str, message: impl Into<String>) -> Failure {
        Failure { reason, message: message.into() }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.reason, self.message)
    }
}

/// For the `pc_video` writer, in send order.
pub enum Out {
    Config(String),
    Cursor(String),
    /// A complete §3 video frame (header + Annex B).
    Frame(Vec<u8>),
    Failed(Failure),
}

pub enum Cmd {
    Keyframe,
    Monitor(String),
    /// `frame_ack`: the receiver showed this frame.
    Ack(u32),
}

/// State shared with the session's other parts.
pub struct Shared {
    /// Frames handed to the writer and not yet on the socket (latest frame wins, Protocol §6.2.2).
    pub outstanding: AtomicU32,
    /// The captured monitor in desktop coordinates, for input mapping.
    pub monitor: Arc<Mutex<Rect>>,
}

/// A locked / secure desktop that does not come back within this long ends the session.
const LOCKED_LIMIT: Duration = Duration::from_secs(60);
/// Failures in a row (opening, capturing or encoding, without one encoded frame in between) before the session gives up.
const MAX_RETRIES: u32 = 5;
/// How long a new duplication may take to deliver its first picture before a black one is sent instead.
const FIRST_PICTURE: Duration = Duration::from_millis(250);

struct Pipeline {
    output: Output,
    dupl: Duplication,
    /// For a TV.
    pointer: Option<WithPointer>,
    conv: Converter,
    // Dropped last: joining its event thread flushes every frame it still had into the channel.
    enc: Encoder,
    _dev: Device,
    config: PcConfig,
}

/// Device on the output's adapter, duplication, converter and the first encoder the Mac can decode.
fn open(want: Option<&str>, start: &PcStart, secure_desktop: bool, tv: Option<Picture>, sink: &Sink) -> Result<Pipeline, Failure> {
    let list = capture::outputs().map_err(|e| Failure::new("capture_failed", format!("Listing displays failed: {e}")))?;
    let output = capture::pick(&list, want).ok_or_else(|| Failure::new("capture_failed", "No display is attached."))?.clone();
    let dev = capture::device_on(&output.adapter).map_err(|e| Failure::new("capture_failed", format!("Direct3D 11 on {} failed: {e}", output.adapter_name)))?;
    let dupl = Duplication::new(&dev, &output).map_err(|e| {
        if capture::is_denied(&e) {
            Failure::new("locked", "The PC is locked or shows a secure screen (sign-in, UAC prompt).")
        } else {
            Failure::new("capture_failed", format!("Desktop Duplication of {} failed: {e}", output.id))
        }
    })?;
    let max_size = match tv {
        Some(p) => start.max_size.map(|(w, h)| (w.min(p.height * 16 / 9), h.min(p.height))),
        None => start.max_size,
    };
    let (w, h) = pc::encode_size(output.rect.width().max(2) as u32, output.rect.height().max(2) as u32, max_size);
    let fps = start.fps.min(capture::refresh_hz(&output.id)).max(1);
    let conversion = |e| Failure::new("capture_failed", format!("Colour conversion failed: {e}"));
    let pointer = if tv.is_some() { Some(WithPointer::new(&dev, &dupl).map_err(conversion)?) } else { None };
    let conv = Converter::new(&dev, &dupl, pointer.as_ref(), w, h, fps).map_err(conversion)?;

    let (bitrate, fast) = (tv.map(|p| p.mbps * 1_000_000), tv.is_some_and(|p| !p.fine));
    let mut enc = None;
    for &codec in &start.codecs {
        match Encoder::open(codec, &dev, output.luid, w, h, fps, bitrate, fast, sink.clone()) {
            Ok(e) => {
                enc = Some(e);
                break;
            }
            Err(e) => log(&format!("host: no hardware {} encoder: {e}", codec.as_str())),
        }
    }
    if enc.is_none() && start.codecs.contains(&Codec::H264) {
        enc = Encoder::open_software(&dev, w, h, fps, bitrate, sink.clone()).inspect_err(|e| log(&format!("host: software H.264 failed: {e}"))).ok();
    }
    let enc = enc.ok_or_else(|| Failure::new("no_encoder", format!("No working encoder for {:?} on {}.", start.codecs, output.adapter_name)))?;
    log(&format!("host: {} {w}x{h}@{fps} {} on {} ({}, {} kbit/s)", output.id, enc.codec.as_str(), output.adapter_name, enc.name, enc.bitrate / 1000));
    let config = PcConfig {
        codec: enc.codec,
        width: w,
        height: h,
        fps,
        monitor: output.id.clone(),
        monitors: capture::monitors(&list),
        secure_desktop,
    };
    Ok(Pipeline { output, dupl, pointer, conv, enc, _dev: dev, config })
}

/// Cursor messages for §5.1: the bitmap goes with the first use of each hash on this socket only.
#[derive(Default)]
struct Cursor {
    sent: HashSet<String>,
    shape: Option<(String, CursorImage)>,
    visible: bool,
    last: Option<String>,
}

impl Cursor {
    fn update(&mut self, p: Pointer) -> Option<String> {
        match p {
            Pointer::Visible(v) => self.visible = v,
            Pointer::Shape(img) => {
                self.shape = Some((cursor::hash(&img), img));
                self.visible = true; // DXGI sends shapes for a pointer on this output
            }
        }
        let msg = match (&self.shape, self.visible) {
            (Some((hash, img)), true) => protocol::cursor(true, hash, (!self.sent.contains(hash)).then_some(img)),
            (_, false) => protocol::cursor(false, "", None),
            (None, true) => return None,
        };
        if let (Some((hash, _)), true) = (&self.shape, self.visible) {
            self.sent.insert(hash.clone());
        }
        // Only changes go out (the same shape and visibility again is nothing new).
        let key = match (&self.shape, self.visible) {
            (Some((h, _)), true) => h.clone(),
            _ => String::new(),
        };
        (self.last.as_ref() != Some(&key)).then(|| {
            self.last = Some(key);
            msg
        })
    }
}

/// Waits before a rebuild; a monitor chosen meanwhile is kept. False when the session is over.
fn pause(cmds: &Receiver<Cmd>, want: &mut Option<String>, time: Duration) -> bool {
    match cmds.recv_timeout(time) {
        Ok(Cmd::Monitor(id)) => *want = Some(id),
        Ok(Cmd::Keyframe | Cmd::Ack(_)) | Err(RecvTimeoutError::Timeout) => {} // a rebuild starts with a keyframe anyway
        Err(RecvTimeoutError::Disconnected) => return false,
    }
    true
}

fn micros(epoch: Instant) -> u64 {
    epoch.elapsed().as_micros() as u64
}

/// Runs until `cmds` is disconnected, the writer is gone, or the session fails (then `Out::Failed` is the last
/// message).
#[allow(clippy::too_many_arguments)]
pub fn run(start: PcStart, secure_desktop: bool, watch: Option<Arc<Watch>>, cmds: Receiver<Cmd>, out: UnboundedSender<Out>, shared: Arc<Shared>, epoch: Instant) {
    // Frames encoded so far (also the next sequence number).
    let seq = Arc::new(AtomicU32::new(0));
    let sink: Sink = {
        let (out, shared, seq) = (out.clone(), shared.clone(), seq.clone());
        Arc::new(move |e: Encoded| {
            let n = seq.fetch_add(1, Ordering::Relaxed);
            shared.outstanding.fetch_add(1, Ordering::AcqRel);
            if out.send(Out::Frame(frames::build_video(e.key, e.ts_us, n, &e.data))).is_err() {
                shared.outstanding.fetch_sub(1, Ordering::AcqRel);
            }
        })
    };
    let tv = watch.is_some();
    let mut want = start.monitor.clone();
    let mut sent_config: Option<PcConfig> = None;
    let mut cursor = Cursor::default();
    let mut flight = InFlight::default();
    let mut retries = 0u32;
    let mut fault: Option<Failure> = None;
    let mut denied_since: Option<Instant> = None;

    'rebuild: loop {
        if let Some(f) = fault.take() {
            retries += 1;
            if retries > MAX_RETRIES {
                let _ = out.send(Out::Failed(f));
                return;
            }
            if !pause(&cmds, &mut want, Duration::from_millis(250 * retries as u64)) {
                return;
            }
        }
        let choice = watch.as_ref().map(|w| w.choice.lock().unwrap().clone());
        if let Some(c) = &choice {
            want = c.monitor.clone();
        }
        let mut p = match open(want.as_deref(), &start, secure_desktop, choice.as_ref().map(|c| c.picture), &sink) {
            Ok(p) => p,
            Err(f) => {
                // At the start there is no session yet: report right away. Later the desktop may come back (the
                // secure desktop closes, a mode change settles): retry for a while first.
                let locked = f.reason == "locked";
                if sent_config.is_none() || (locked && denied_since.get_or_insert_with(Instant::now).elapsed() > LOCKED_LIMIT) {
                    let _ = out.send(Out::Failed(f));
                    return;
                }
                if !locked {
                    fault = Some(f);
                } else if !pause(&cmds, &mut want, Duration::from_millis(250)) {
                    return;
                }
                continue;
            }
        };
        denied_since = None;
        let (opened, first_seq) = (Instant::now(), seq.load(Ordering::Relaxed));
        let mut pictured = false;
        *shared.monitor.lock().unwrap() = p.output.rect;
        if let Some(w) = &watch {
            *w.size.lock().unwrap() = (p.config.width, p.config.height);
        }
        if sent_config.as_ref() != Some(&p.config) {
            if out.send(Out::Config(p.config.to_json())).is_err() {
                return;
            }
            sent_config = Some(p.config.clone());
        }
        let mut pacer = Pacer::new(p.config.fps);
        pacer.keyframe();
        flight.forget(first_seq, micros(epoch));
        let mut pointer = Vec::new();

        loop {
            loop {
                match cmds.try_recv() {
                    Ok(Cmd::Keyframe) => {
                        pacer.keyframe();
                        flight.forget(seq.load(Ordering::Relaxed), micros(epoch));
                    }
                    Ok(Cmd::Ack(n)) => flight.ack(n, micros(epoch)),
                    Ok(Cmd::Monitor(id)) => {
                        if !id.eq_ignore_ascii_case(&p.output.id) && p.config.monitors.iter().any(|m| m.id.eq_ignore_ascii_case(&id)) {
                            want = Some(id);
                            continue 'rebuild;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            if out.is_closed() {
                return;
            }
            if watch.as_ref().is_some_and(|w| Some(&*w.choice.lock().unwrap()) != choice.as_ref()) {
                continue 'rebuild; // another screen, size or bitrate was picked
            }
            if p.enc.failed() {
                log("host: encoder failed, rebuilding");
                fault = Some(Failure::new("no_encoder", format!("{} keeps failing.", p.enc.name)));
                continue 'rebuild;
            }
            // Opening alone proves nothing: only an encoded frame ends a run of failures.
            if retries > 0 && seq.load(Ordering::Relaxed) != first_seq {
                retries = 0;
            }
            // The texture is black until the duplication delivers its first picture: do not encode that.
            let hold = !pictured && opened.elapsed() < FIRST_PICTURE;
            let room = flight.room(seq.load(Ordering::Relaxed), micros(epoch));
            let can = !hold && room && p.enc.ready() && shared.outstanding.load(Ordering::Acquire) < pc::MAX_OUTSTANDING;
            let timeout_ms = match pacer.wait_us(micros(epoch)) {
                Some(0) if can => 0,
                Some(0) => 2, // due, but the socket or the encoder is behind: look again shortly
                Some(us) => us.div_ceil(1000).min(100) as u32,
                None => 100,
            };
            match p.dupl.next(timeout_ms, &mut pointer) {
                Ok(Next::Frame) => {
                    pictured = true;
                    pacer.captured();
                }
                Ok(Next::Pointer) if tv => pacer.captured(),
                Ok(Next::Idle | Next::Pointer) => {}
                Ok(Next::Lost) => continue 'rebuild,
                Err(e) => {
                    log(&format!("host: capture: {e}"));
                    fault = Some(Failure::new("capture_failed", format!("Screen capture keeps failing: {e}")));
                    continue 'rebuild;
                }
            }
            for ptr in pointer.drain(..).filter(|_| !tv) {
                if let Some(msg) = cursor.update(ptr) {
                    let _ = out.send(Out::Cursor(msg));
                }
            }
            let now = micros(epoch);
            let hold = !pictured && opened.elapsed() < FIRST_PICTURE;
            if !hold && room && pacer.should_encode(now, shared.outstanding.load(Ordering::Acquire)) && p.enc.ready() {
                let key = pacer.encoded(now);
                if let Some(with) = &mut p.pointer {
                    with.draw(&p.dupl, p.output.rect);
                }
                if let Err(e) = p.conv.convert().and_then(|nv12| p.enc.encode(&nv12, now, key)) {
                    log(&format!("host: encode: {e}"));
                    fault = Some(Failure::new("no_encoder", format!("{} keeps failing: {e}", p.enc.name)));
                    continue 'rebuild;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(seed: u8) -> CursorImage {
        CursorImage { width: 1, height: 1, hot_x: 0, hot_y: 0, rgba: vec![seed, 0, 0, 255] }
    }

    #[test]
    fn cursor_sends_bitmap_once_and_only_changes() {
        let mut c = Cursor::default();
        let a = c.update(Pointer::Shape(img(1))).unwrap();
        assert!(a.contains("rgba"));
        assert!(c.update(Pointer::Visible(true)).is_none());
        assert_eq!(c.update(Pointer::Visible(false)).unwrap(), r#"{"type":"cursor","visible":false}"#);
        let again = c.update(Pointer::Visible(true)).unwrap();
        assert!(!again.contains("rgba") && again.contains("hash"));
        assert!(c.update(Pointer::Shape(img(2))).unwrap().contains("rgba"));
        assert!(!c.update(Pointer::Shape(img(1))).unwrap().contains("rgba"));
    }
}

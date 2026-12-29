//! This PC's screen and sound on a TV that runs DeskBeam (Protocol §7). The TV listens and the PC dials, so Windows
//! needs no firewall rule and no Mac has to be on. The connection lives as long as the share.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use deskbeam_core::config::PairedMac;
use deskbeam_core::endpoint::format_host;
use deskbeam_core::pc::PcStart;
use deskbeam_core::protocol::{self, Inbound};
use deskbeam_core::secure::{self, Message as Plain};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::time::{interval, sleep, timeout, Instant};

use crate::host;
use crate::network::{client_name, now_ms, Discovery, MediaAuth};
use crate::secure_ws::{connect_secure, ConnectError, Key, SecureRx, SecureTx};
use crate::storage::{log, Store};
use crate::ui::{self, UiEvent};

/// A TV that is off, or shows something else, is waited for this long: "press here, then open DeskBeam there" works too.
const WAIT_FOR_TV: Duration = Duration::from_secs(120);
const RETRY: Duration = Duration::from_secs(1);
const ANSWER: Duration = Duration::from_secs(10);
const PING: Duration = Duration::from_secs(2);
const SILENCE: Duration = Duration::from_secs(7);
const LAST_WORD: Duration = Duration::from_millis(500);

pub enum Cmd {
    /// Start sharing the primary monitor, or stop what runs. Never a guess at another monitor: a messenger's picture
    /// viewer is a full-screen window too.
    Toggle,
    Pair { host: String, port: u16, code: String },
    /// Whether the TV plays the PC's sound.
    Sound(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    /// Looking for the TV with this name.
    Waiting(String),
    Sharing(String),
}

enum End {
    /// Stopped here or on the TV.
    Stopped,
    /// The TV did not answer or the connection broke: worth another try.
    Lost(String),
    /// Trying again would not help.
    Failed(String),
    /// The TV no longer knows this PC.
    Unpaired,
    /// The app is quitting.
    Quit,
}

struct Tv {
    store: Arc<Store>,
    disc: Arc<Discovery>,
    rx: UnboundedReceiver<Cmd>,
    sound: Arc<AtomicBool>,
}

pub fn start(rt: &tokio::runtime::Runtime, store: Arc<Store>, disc: Arc<Discovery>) -> UnboundedSender<Cmd> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let sound = Arc::new(AtomicBool::new(store.get().tv_sound));
    rt.spawn(Tv { store, disc, rx, sound }.run());
    tx
}

fn state(s: State) {
    ui::post(UiEvent::Tv(s));
}

/// The next message that is JSON.
async fn message(rx: &mut SecureRx) -> Result<(Inbound, String), String> {
    loop {
        match rx.recv().await {
            Some(Ok(Plain::Json(text))) => {
                if let Some(m) = Inbound::parse(&text) {
                    return Ok((m, text));
                }
            }
            Some(Ok(Plain::Media(_))) => {}
            Some(Err(e)) => return Err(e),
            None => return Err("connection closed".into()),
        }
    }
}

async fn answer(rx: &mut SecureRx, kind: &str) -> Result<Inbound, String> {
    timeout(ANSWER, async {
        loop {
            let (m, _) = message(rx).await?;
            if m.kind == kind {
                return Ok(m);
            }
            if m.kind == "pc_error" {
                return Err(m.message.unwrap_or_else(|| "the TV refused".into()));
            }
        }
    })
    .await
    .unwrap_or_else(|_| Err("the TV did not answer".into()))
}

impl Tv {
    async fn run(mut self) {
        while let Some(cmd) = self.rx.recv().await {
            match cmd {
                Cmd::Toggle => {
                    if !self.share().await {
                        return;
                    }
                }
                Cmd::Pair { host, port, code } => {
                    let (ok, message) = match self.pair(&host, port, &code).await {
                        Ok(name) => (true, format!("Paired with {name}. Ctrl+Alt+T stops and starts sharing.")),
                        Err(e) => (false, e),
                    };
                    ui::post(UiEvent::PairResult { ok, message });
                    // Pairing was only the way there.
                    if ok && !self.share().await {
                        return;
                    }
                }
                Cmd::Sound(on) => self.sound.store(on, Ordering::Relaxed),
            }
        }
    }

    /// Returns the TV's name.
    async fn pair(&self, host: &str, port: u16, code: &str) -> Result<String, String> {
        let Some(code) = secure::normalize_code(code) else { return Err("Enter the 12-character code shown on the TV.".into()) };
        let client_id = self.store.get().client_id;
        let (mut tx, mut rx, welcome) = connect_secure(host, port, &client_id, Key::Pairing { code: &code }).await.map_err(|e| match e {
            ConnectError::Rejected { reason, .. } if reason == "pairing_inactive" => "The TV shows no code. Choose Connect a PC on the TV first.".to_string(),
            ConnectError::Rejected { reason, .. } if reason == "bad_key" => "Wrong or expired code. Check the code on the TV and try again.".to_string(),
            e => format!("Could not reach the TV at {}:{port} ({e}). Is DeskBeam open on it?", format_host(host)),
        })?;
        tx.send_json(&protocol::hello_tv(&client_name(), crate::VERSION)).await?;
        let m = answer(&mut rx, "pair_ok").await?;
        let secret = m.shared_secret.map(|s| s.to_ascii_lowercase()).filter(|s| secure::secret_psk(s).is_some()).ok_or("The TV sent an invalid pairing response.")?;
        let encrypted_secret = crate::storage::protect(&secret).ok_or("Windows could not store the key.")?;
        let tv = PairedMac {
            device_id: welcome.device_id,
            device_name: welcome.device_name.clone(),
            encrypted_secret,
            last_host: Some(host.to_string()),
            last_port: port as i32,
            ..Default::default()
        };
        self.remember(tv);
        tx.close().await;
        Ok(welcome.device_name)
    }

    /// Last in the list is the last used.
    fn remember(&self, tv: PairedMac) {
        self.store.update(|c| {
            c.paired_tvs.retain(|t| !t.device_id.eq_ignore_ascii_case(&tv.device_id));
            c.paired_tvs.push(tv);
        });
    }

    /// The TV to share to and where it is: of the paired ones the last used that is in sight, else simply the last used.
    fn pick(&self) -> Option<(PairedMac, Option<(String, u16)>)> {
        let tvs = self.store.get().paired_tvs;
        let found = self.disc.discovered();
        let seen = tvs.iter().rev().find_map(|t| {
            let e = found.iter().find(|e| e.device_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&t.device_id)))?;
            Some((t.clone(), Some((e.host.clone(), e.port))))
        });
        seen.or_else(|| tvs.last().map(|t| (t.clone(), t.last_endpoint())))
    }

    /// One press of the button to the next (or to the TV's Back). False when the app is quitting.
    async fn share(&mut self) -> bool {
        let mut waiting_since = Instant::now();
        let end = loop {
            let Some((tv, endpoint)) = self.pick() else {
                ui::post(UiEvent::OpenTvPairDialog);
                return true;
            };
            state(State::Waiting(tv.device_name.clone()));
            let mut shared = false;
            let end = match endpoint {
                Some((host, port)) => self.session(&tv, &host, port, &mut shared).await,
                None => End::Lost("no address yet".into()),
            };
            if shared {
                waiting_since = Instant::now(); // it did work: a broken connection gets the full time again
            }
            let End::Lost(why) = &end else { break end };
            log(&format!("tv: {}: {why}", tv.device_name));
            if waiting_since.elapsed() > WAIT_FOR_TV {
                break End::Failed(format!("{} does not answer. Open DeskBeam on the TV and try again.", tv.device_name));
            }
            tokio::select! {
                _ = sleep(RETRY) => {}
                cmd = self.rx.recv() => if let Some(end) = self.command(cmd) { break end },
            }
        };
        state(State::Off);
        match end {
            End::Failed(message) => ui::post(UiEvent::TvFailed(message)),
            End::Unpaired => ui::post(UiEvent::OpenTvPairDialog),
            End::Quit => return false,
            End::Stopped | End::Lost(_) => {}
        }
        true
    }

    /// A command during a share: Some when it ends the share.
    fn command(&self, cmd: Option<Cmd>) -> Option<End> {
        match cmd {
            None => Some(End::Quit),
            Some(Cmd::Toggle) => Some(End::Stopped),
            Some(Cmd::Sound(on)) => {
                self.sound.store(on, Ordering::Relaxed);
                None
            }
            Some(Cmd::Pair { .. }) => {
                ui::post(UiEvent::PairResult { ok: false, message: "Stop sharing to the TV first.".into() });
                None
            }
        }
    }

    async fn session(&mut self, tv: &PairedMac, host: &str, port: u16, shared: &mut bool) -> End {
        let secret = crate::storage::unprotect(&tv.encrypted_secret).and_then(|s| secure::secret_psk(&s));
        let Some(psk) = secret else { return End::Unpaired };
        let auth = MediaAuth { client_id: self.store.get().client_id, device_id: tv.device_id.to_ascii_lowercase(), psk };
        // Connecting and asking, unless the user changes their mind meanwhile.
        let opening = open(host, port, auth.clone(), self.sound.load(Ordering::Relaxed));
        tokio::pin!(opening);
        let (mut tx, mut rx, mut start) = loop {
            tokio::select! {
                r = &mut opening => match r {
                    Ok(o) => break o,
                    Err(end) => return end,
                },
                cmd = self.rx.recv() => if let Some(end) = self.command(cmd) { return end },
            }
        };
        start.monitor = None; // the primary one, whatever the TV asks for
        self.remember(PairedMac { last_host: Some(host.to_string()), last_port: port as i32, ..tv.clone() });
        let params = host::Params { host: host.to_string(), port, auth, start, secure_desktop: false, audio: self.sound.clone(), tv: true };
        let (stop, stop_rx) = oneshot::channel();
        let mut running = tokio::spawn(host::run(params, stop_rx));
        state(State::Sharing(tv.device_name.clone()));
        *shared = true;

        let mut ping = interval(PING);
        let mut heard = Instant::now();
        let mut finished = false;
        let end = loop {
            tokio::select! {
                r = &mut running => {
                    finished = true;
                    break match r {
                        Ok(Ok(())) => End::Lost("the picture's connection closed".into()),
                        Ok(Err(f)) if f.reason == "internal" => End::Lost(f.to_string()), // a socket that did not open
                        Ok(Err(f)) => End::Failed(f.message),
                        Err(_) => End::Failed("The share ended unexpectedly.".into()),
                    };
                }
                m = message(&mut rx) => match m {
                    Err(e) => break End::Lost(e),
                    Ok((m, _)) => {
                        heard = Instant::now();
                        match m.kind.as_str() {
                            "pc_stop" => break End::Stopped,
                            "pc_error" => break End::Failed(m.message.unwrap_or_else(|| "The TV ended the share.".into())),
                            _ => {} // pong
                        }
                    }
                },
                _ = ping.tick() => {
                    if heard.elapsed() > SILENCE {
                        break End::Lost("no answer for 7 s".into());
                    }
                    if let Err(e) = tx.send_json(&protocol::ping(now_ms())).await {
                        break End::Lost(e);
                    }
                }
                cmd = self.rx.recv() => if let Some(end) = self.command(cmd) { break end },
            }
        };
        // Back on the TV closes the picture and says pc_stop, in either order: without this look a Back could pass for a
        // broken connection and the share would start again.
        let end = match end {
            End::Lost(why) if finished => {
                let stopped = async { while !matches!(message(&mut rx).await?.0.kind.as_str(), "pc_stop") {} Ok::<_, String>(()) };
                if matches!(timeout(LAST_WORD, stopped).await, Ok(Ok(()))) { End::Stopped } else { End::Lost(why) }
            }
            end => end,
        };
        if matches!(end, End::Stopped | End::Failed(_) | End::Quit) {
            let _ = timeout(Duration::from_secs(1), tx.send_json(&protocol::pc_stop())).await;
        }
        drop(stop);
        if !finished && timeout(Duration::from_secs(5), running).await.is_err() {
            log("tv: the session did not stop within 5 s");
        }
        let _ = timeout(Duration::from_secs(1), tx.close()).await;
        end
    }
}

async fn open(host: &str, port: u16, auth: MediaAuth, sound: bool) -> Result<(SecureTx, SecureRx, PcStart), End> {
    let (mut tx, mut rx, _) = connect_secure(host, port, &auth.client_id, auth.key()).await.map_err(|e| match e {
        ConnectError::Rejected { .. } => End::Unpaired,
        e => End::Lost(e.to_string()),
    })?;
    tx.send_json(&protocol::hello_tv(&client_name(), crate::VERSION)).await.map_err(End::Lost)?;
    answer(&mut rx, "auth_ok").await.map_err(End::Lost)?;
    tx.send_json(&protocol::share_start(sound)).await.map_err(End::Lost)?;
    let m = answer(&mut rx, "pc_start").await.map_err(End::Lost)?;
    let start = PcStart::from_inbound(&m).ok_or_else(|| End::Failed("The TV sent an invalid answer. Update DeskBeam on the TV.".into()))?;
    Ok((tx, rx, start))
}

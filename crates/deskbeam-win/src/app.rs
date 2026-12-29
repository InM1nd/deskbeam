//! The tray application: a hidden window owning the tray icon, the UI event queue drain, and the glue
//! between network events, the viewer, dialogs and the updater.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use deskbeam_core::endpoint::Endpoint;
use deskbeam_core::icon::TrayState;
use deskbeam_core::protocol::{SERVICE_TYPE, TV_SERVICE_TYPE};
use tokio::sync::mpsc::UnboundedSender;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{InitCommonControlsEx, ICC_STANDARD_CLASSES, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};
use windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::network::{self, Discovery, NetCmd};
use crate::storage::{self, Store};
use crate::tray::{self, Tray};
use crate::ui::{self, Status, UiEvent, WM_APP_EVENT, WM_TRAY};
use crate::updater::{self, UpdateInfo};
use crate::{clipboard, dialogs, display, tv, video, viewer};

const CLASS: PCWSTR = w!("DeskBeamApp");
const UPDATE_TIMER: usize = 1;
/// Ctrl+Alt+T: a game in full screen leaves no way to the tray.
const TV_HOTKEY: i32 = 1;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

enum BalloonAction {
    OpenPair,
    OpenTvPair,
    InstallUpdate(UpdateInfo),
}

struct App {
    store: Arc<Store>,
    disc: Arc<Discovery>,
    net: UnboundedSender<NetCmd>,
    tvs: Arc<Discovery>,
    tv: UnboundedSender<tv::Cmd>,
    tv_state: tv::State,
    rt: tokio::runtime::Runtime,
    tray: Tray,
    status: Status,
    status_text: String,
    pending_pair: Option<Endpoint>,
    balloon_action: Option<BalloonAction>,
    update_busy: bool,
    /// Decoders this PC advertises, for the Settings status card ("HEVC · H.264").
    codecs: String,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

pub fn run() {
    let hwnd = unsafe {
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_STANDARD_CLASSES | ICC_WIN95_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        let (icon, icon_small) = ui::app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hIcon: icon,
            hIconSm: icon_small,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::SeqCst);
        // A real (never shown) top-level window, so it also receives TaskbarCreated after Explorer restarts.
        match CreateWindowExW(WINDOW_EX_STYLE::default(), CLASS, w!("DeskBeam"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, GetModuleHandleW(None).unwrap_or_default(), None) {
            Ok(h) => h,
            Err(e) => {
                storage::log(&format!("app: cannot create the main window: {e}"));
                return;
            }
        }
    };
    ui::set_app_hwnd(hwnd);
    storage::log(&format!("DeskBeam {} starting", crate::VERSION));

    let store = Store::load();
    storage::refresh_autostart();
    let codecs = video::probe_codecs();
    let codecs_label = codecs.iter().map(|c| c.label()).collect::<Vec<_>>().join(" · ");
    clipboard::listen(hwnd);
    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            storage::log(&format!("app: tokio runtime: {e}"));
            return;
        }
    };
    let disc = Discovery::start(SERVICE_TYPE, UiEvent::Discovered);
    let tvs = Discovery::start(TV_SERVICE_TYPE, UiEvent::TvsDiscovered);
    let net = network::start(&rt, store.clone(), disc.clone(), codecs);
    let tv = tv::start(&rt, store.clone(), tvs.clone());
    unsafe {
        if let Err(e) = RegisterHotKey(hwnd, TV_HOTKEY, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, b'T' as u32) {
            storage::log(&format!("app: Ctrl+Alt+T is taken: {e}"));
        }
    }
    let tray = Tray::new(hwnd);

    let cfg = store.get();
    if cfg.paired_macs.is_empty() {
        ui::post(UiEvent::OpenPairDialog); // first run: guide straight to pairing
    }
    if cfg.auto_update_check {
        unsafe {
            SetTimer(hwnd, UPDATE_TIMER, 15_000, None);
        }
    }
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            store,
            disc,
            net,
            tvs,
            tv,
            tv_state: tv::State::Off,
            rt,
            tray,
            status: Status::Searching,
            status_text: "Starting…".into(),
            pending_pair: None,
            balloon_action: None,
            update_busy: false,
            codecs: codecs_label,
        })
    });

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if dialogs::is_dialog_message(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Shutdown: tell the Mac the viewer is gone before the sockets close.
    if viewer::is_open() {
        viewer::close(false);
        with(|a| {
            let _ = a.net.send(NetCmd::ViewerClosed);
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    // Likewise the TV.
    if with(|a| matches!(a.tv_state, tv::State::Sharing(_))).unwrap_or(false) {
        with(|a| {
            let _ = a.tv.send(tv::Cmd::Toggle);
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    // An Open PC session: pc_stop to the Mac, then the session releases its keys and closes its sockets.
    if with(|a| a.status == Status::Hosting).unwrap_or(false) {
        with(|a| {
            let _ = a.net.send(NetCmd::StopHost);
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    if let Some(app) = APP.with(|a| a.borrow_mut().take()) {
        let App { rt, tray, .. } = app;
        drop(tray);
        rt.shutdown_timeout(std::time::Duration::from_secs(1));
    }
    // Whatever happened above, no key or button stays held down by this process.
    crate::host::input::release_all();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Handles queued events and deferred jobs; nested calls (from inside a handler) leave the work to the outer loop.
fn drain() {
    loop {
        if APP.with(|a| a.try_borrow_mut().is_err()) {
            return;
        }
        if let Some(job) = ui::pop_deferred() {
            job();
            continue;
        }
        let Some(ev) = ui::pop_event() else { return };
        with(|a| a.handle(ev));
    }
}

fn tray_state(s: Status) -> TrayState {
    match s {
        Status::Streaming | Status::Hosting => TrayState::Streaming,
        Status::Connected => TrayState::Connected,
        _ => TrayState::Disconnected,
    }
}

fn quit() {
    unsafe { PostQuitMessage(0) };
}

impl App {
    fn balloon(&mut self, title: &str, text: &str, action: Option<BalloonAction>) {
        self.balloon_action = action;
        self.tray.balloon(title, text, false);
    }

    fn open_settings(&self) {
        dialogs::open_settings(self.store.clone(), self.status, &self.status_text, &self.codecs);
    }

    /// Clipboard sync is on and a Mac is authenticated.
    fn clipboard_live(&self) -> bool {
        matches!(self.status, Status::Connected | Status::Streaming | Status::Hosting) && self.store.get().sync_clipboard
    }

    fn open_pair(&self) {
        let net = self.net.clone();
        let pair = move |host, port, code| drop(net.send(NetCmd::Pair { host, port, code }));
        dialogs::open_pair(&dialogs::MAC, Box::new(pair), self.disc.discovered(), self.pending_pair.clone());
    }

    fn open_tv_pair(&self) {
        let tv = self.tv.clone();
        let pair = move |host, port, code| drop(tv.send(tv::Cmd::Pair { host, port, code }));
        dialogs::open_pair(&dialogs::TV, Box::new(pair), self.tvs.discovered(), None);
    }

    /// The tray shows the TV while there is something to say about it, the Mac otherwise.
    fn show_status(&mut self) {
        let (state, text) = match &self.tv_state {
            tv::State::Off => (tray_state(self.status), self.status_text.clone()),
            tv::State::Waiting(name) => (tray_state(self.status), format!("Open DeskBeam on {name}")),
            tv::State::Sharing(name) => (TrayState::Streaming, format!("Sharing the screen to {name}")),
        };
        self.tray.update(state, &text);
    }

    fn check_updates(&mut self, interactive: bool) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        self.rt.spawn(async move {
            let result = updater::check().await;
            ui::post(UiEvent::UpdateChecked { interactive, result });
        });
    }

    fn handle(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Status(status, text) => {
                self.status = status;
                dialogs::settings_status(status, &text);
                self.status_text = text;
                self.show_status();
            }
            UiEvent::PairingRequired { name, endpoint, notify } => {
                dialogs::pair_pending(&endpoint);
                self.pending_pair = Some(endpoint);
                if notify && !dialogs::pair_open() {
                    self.balloon(&format!("Pair with {name}"), "Click here and enter the 12-character code shown on your Mac.", Some(BalloonAction::OpenPair));
                }
            }
            UiEvent::PairResult { ok, message } => {
                if ok {
                    self.pending_pair = None;
                }
                dialogs::pair_result(ok, &message);
            }
            UiEvent::Discovered(list) => dialogs::pair_update_list(&dialogs::MAC, list),
            UiEvent::TvsDiscovered(list) => dialogs::pair_update_list(&dialogs::TV, list),
            UiEvent::Tv(state) => {
                // Nothing on this screen would tell that the TV has to be opened first.
                if let (tv::State::Off, tv::State::Waiting(name)) = (&self.tv_state, &state) {
                    if !self.tvs.discovered().iter().any(|e| e.name.as_ref() == Some(name)) {
                        self.balloon(&format!("Waiting for {name}"), "Open DeskBeam on the TV: sharing starts by itself.", None);
                    }
                }
                self.tv_state = state;
                self.show_status();
            }
            UiEvent::TvFailed(message) => self.balloon("Not sharing to the TV", &message, None),
            UiEvent::OpenTvPairDialog => {
                self.open_tv_pair();
                // Over a game the dialog may stay behind.
                self.balloon("Pair with your TV", "On the TV open DeskBeam and choose Connect a PC, then enter its code here.", Some(BalloonAction::OpenTvPair));
            }
            UiEvent::TvHotKey => {
                let _ = self.tv.send(tv::Cmd::Toggle);
            }
            UiEvent::StreamStarted(info) => {
                let cfg = self.store.get();
                let monitor = display::preferred(cfg.preferred_monitor.as_deref());
                viewer::open(info, self.rt.handle(), &self.store, &monitor);
            }
            UiEvent::StreamStopped => viewer::close(false),
            UiEvent::StreamOptions { audio, control } => viewer::apply_options(audio, control),
            UiEvent::VideoConfig { codec, width, height } => viewer::on_video_config(codec, width, height),
            UiEvent::Cursor { visible, hash, image } => viewer::on_cursor(visible, hash, image),
            UiEvent::ViewerClosed => {
                let _ = self.net.send(NetCmd::ViewerClosed);
            }
            UiEvent::Menu(cmd) => match cmd {
                tray::CMD_PAIR => self.open_pair(),
                tray::CMD_SETTINGS => self.open_settings(),
                tray::CMD_FILL => {
                    if !viewer::toggle_fill() {
                        self.store.update(|c| c.fill_mode = !c.fill_mode);
                    }
                }
                tray::CMD_UPDATES => self.check_updates(true),
                tray::CMD_QUIT => quit(),
                tray::CMD_STOP_HOST => {
                    let _ = self.net.send(NetCmd::StopHost);
                }
                tray::CMD_TV => {
                    let _ = self.tv.send(tv::Cmd::Toggle);
                }
                tray::CMD_TV_PAIR => self.open_tv_pair(),
                tray::CMD_TV_SOUND => {
                    let on = !self.store.get().tv_sound;
                    self.store.update(|c| c.tv_sound = on);
                    let _ = self.tv.send(tv::Cmd::Sound(on));
                }
                _ => {}
            },
            UiEvent::TrayDoubleClick => {
                if viewer::is_open() {
                    viewer::bring_to_front();
                } else if self.store.get().paired_macs.is_empty() || self.status == Status::PairingRequired {
                    self.open_pair();
                } else {
                    self.open_settings();
                }
            }
            UiEvent::BalloonClicked => match self.balloon_action.take() {
                Some(BalloonAction::OpenPair) => self.open_pair(),
                Some(BalloonAction::OpenTvPair) => self.open_tv_pair(),
                Some(BalloonAction::InstallUpdate(info)) => prompt_install(info),
                None => {}
            },
            UiEvent::SettingsSaved { monitor_changed, connection_changed, host_changed } => {
                if host_changed {
                    let _ = self.net.send(NetCmd::HostInfo);
                }
                if monitor_changed {
                    let _ = self.net.send(NetCmd::DisplayInfo);
                }
                if connection_changed {
                    let _ = self.net.send(NetCmd::Reconnect);
                }
            }
            UiEvent::CheckForUpdates { interactive } => self.check_updates(interactive),
            UiEvent::UpdateChecked { interactive, result } => {
                self.update_busy = false;
                match result {
                    Err(e) => {
                        if interactive {
                            ui::defer(move || {
                                ui::message_box(None, &format!("Could not check for updates:\n{e}"), MB_ICONWARNING | MB_OK);
                            });
                        }
                    }
                    Ok(None) => {
                        if interactive {
                            ui::defer(|| {
                                ui::message_box(None, &format!("DeskBeam {} is up to date.", crate::VERSION), MB_ICONINFORMATION | MB_OK);
                            });
                        }
                    }
                    Ok(Some(info)) => {
                        if interactive {
                            prompt_install(info);
                        } else {
                            let title = format!("DeskBeam {} is available", info.version);
                            self.balloon(&title, "Click here to install the update.", Some(BalloonAction::InstallUpdate(info)));
                        }
                    }
                }
            }
            UiEvent::InstallUpdate(info) => {
                if self.update_busy {
                    return;
                }
                self.update_busy = true;
                self.tray.update(tray_state(self.status), &format!("Downloading DeskBeam {}…", info.version));
                self.rt.spawn(async move {
                    let result = updater::download(&info).await;
                    ui::post(UiEvent::UpdateDownloaded(result));
                });
            }
            UiEvent::UpdateDownloaded(result) => {
                self.update_busy = false;
                self.show_status();
                match result.and_then(|path| updater::launch_swap(&path)) {
                    Ok(()) => quit(),
                    Err(e) => ui::defer(move || {
                        ui::message_box(None, &format!("The update failed:\n{e}"), MB_ICONERROR | MB_OK);
                    }),
                }
            }
            UiEvent::OpenPairDialog => self.open_pair(),
            UiEvent::ViewerPrefs { fill, muted } => self.store.update(|c| {
                c.fill_mode = fill;
                c.muted = muted;
            }),
            UiEvent::ClipboardFromMac(text) => {
                if self.clipboard_live() {
                    clipboard::apply_remote(ui::app_hwnd(), &text);
                }
            }
        }
    }
}

/// Yes/No prompt (modal, so it runs deferred outside the app borrow).
fn prompt_install(info: UpdateInfo) {
    ui::defer(move || {
        let text = format!(
            "DeskBeam {} is available (you have {}).\n\nDownload and install it now? DeskBeam will restart.",
            info.version,
            crate::VERSION
        );
        if ui::message_box(None, &text, MB_ICONINFORMATION | MB_YESNO) == IDYES {
            ui::post(UiEvent::InstallUpdate(info));
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_EVENT => {
            drain();
            LRESULT(0)
        }
        WM_TRAY => {
            match lparam.0 as u32 {
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let state = with(|a| {
                        let cfg = a.store.get();
                        let tv = (!cfg.paired_tvs.is_empty()).then(|| (a.tv_state.clone(), cfg.tv_sound));
                        (a.status_text.clone(), cfg.fill_mode, a.status == Status::Hosting, tv)
                    });
                    if let Some((status, fill, hosting, tv)) = state {
                        let cmd = tray::show_menu(hwnd, &status, fill, hosting, tv.as_ref().map(|(s, on)| (s, *on)));
                        if cmd != 0 {
                            ui::post(UiEvent::Menu(cmd));
                        }
                    }
                }
                WM_LBUTTONDBLCLK => ui::post(UiEvent::TrayDoubleClick),
                NIN_BALLOONUSERCLICK => ui::post(UiEvent::BalloonClicked),
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == TV_HOTKEY => {
            ui::post(UiEvent::TvHotKey);
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            if with(|a| a.clipboard_live()).unwrap_or(false) {
                if let Some(text) = clipboard::on_update(hwnd) {
                    with(|a| {
                        let _ = a.net.send(NetCmd::Clipboard(text));
                    });
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == UPDATE_TIMER => {
            let _ = KillTimer(hwnd, UPDATE_TIMER);
            ui::post(UiEvent::CheckForUpdates { interactive: false });
            LRESULT(0)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                quit();
            }
            LRESULT(0)
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            with(|a| a.tray.add());
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}


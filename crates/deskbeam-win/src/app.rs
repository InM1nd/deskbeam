//! The tray application: a hidden window owning the tray icon, the UI event queue drain, and the glue
//! between network events, the viewer, dialogs and the updater.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use deskbeam_core::endpoint::Endpoint;
use deskbeam_core::hotkey::Hotkey;
use deskbeam_core::icon::TrayState;
use deskbeam_core::protocol::{SERVICE_TYPE, TV_SERVICE_TYPE};
use tokio::sync::mpsc::UnboundedSender;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{InitCommonControlsEx, ICC_STANDARD_CLASSES, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT};
use windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::network::{self, Discovery, NetCmd};
use crate::storage::{self, Store};
use crate::tray::{self, Tray};
use crate::ui::{self, Status, UiEvent, WM_APP_EVENT, WM_TRAY};
use crate::updater::{self, UpdateInfo};
use crate::dialogs::{Peer, Update};
use crate::lang::{self, t, tf};
use crate::{clipboard, dialogs, display, host, tv, video, viewer};

const CLASS: PCWSTR = w!("DeskBeamApp");
const UPDATE_TIMER: usize = 1;
/// Ctrl+Alt+T or what the user picked: a game in full screen leaves no way to the tray.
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
    update: Update,
    tv_live: Option<tv::Live>,
    hotkey_taken: bool,
}

/// Makes `keys` start and stop sharing, in place of whatever did.
fn register_hotkey(hwnd: HWND, keys: Hotkey) -> bool {
    unsafe {
        let _ = UnregisterHotKey(hwnd, TV_HOTKEY);
        let done = RegisterHotKey(hwnd, TV_HOTKEY, HOT_KEY_MODIFIERS(keys.mods()) | MOD_NOREPEAT, keys.vk());
        if let Err(e) = &done {
            storage::log(&format!("app: {keys} is taken: {e}"));
        }
        done.is_ok()
    }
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
    std::panic::set_hook(Box::new(|p| storage::log(&format!("crash: {p}")))); // no console would show it

    let store = Store::load();
    lang::set(&store.get().language);
    ui::dark_menus();
    host::loopback::unmute_leftover();
    storage::refresh_autostart();
    let codecs = video::probe_codecs();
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
    let hotkey_taken = !register_hotkey(hwnd, store.get().tv_hotkey.parse().unwrap_or_default());
    let tray = Tray::new(hwnd);

    let cfg = store.get();
    if cfg.paired_macs.is_empty() && cfg.paired_tvs.is_empty() {
        ui::post(UiEvent::Menu(tray::CMD_SETTINGS)); // first run: the window says what to connect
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
            status_text: t("Starting…", "Запускаюсь…").into(),
            pending_pair: None,
            balloon_action: None,
            update: Update::Unknown,
            tv_live: None,
            hotkey_taken,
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

    fn view(&self) -> dialogs::View {
        dialogs::View {
            status: self.status,
            tv: self.tv_state.clone(),
            tvs_open: self.tvs.discovered().into_iter().filter_map(|e| e.device_id).collect(),
            live: self.tv_live,
            update: self.update.clone(),
            hotkey_taken: self.hotkey_taken,
        }
    }

    fn busy_updating(&self) -> bool {
        matches!(self.update, Update::Checking | Update::Downloading)
    }

    /// Clipboard sync is on and a Mac is authenticated.
    fn clipboard_live(&self) -> bool {
        matches!(self.status, Status::Connected | Status::Streaming | Status::Hosting) && self.store.get().sync_clipboard
    }

    fn open_pair(&self) {
        let net = self.net.clone();
        let pair = move |host, port, code| drop(net.send(NetCmd::Pair { host, port, code }));
        dialogs::open_pair(Peer::Mac, Box::new(pair), self.disc.discovered(), self.pending_pair.clone());
    }

    fn open_tv_pair(&self) {
        let tv = self.tv.clone();
        let pair = move |host, port, code| drop(tv.send(tv::Cmd::Pair { host, port, code }));
        dialogs::open_pair(Peer::Tv, Box::new(pair), self.tvs.discovered(), None);
    }

    /// The tray shows the TV while there is something to say about it, the Mac otherwise.
    fn show_status(&mut self) {
        let (status, text) = match &self.tv_state {
            tv::State::Off => (self.status, self.status_text.clone()),
            tv::State::Waiting(name) => (self.status, tf!("Open DeskBeam on {name}", "Откройте DeskBeam на {name}")),
            tv::State::Sharing(name) => (Status::Streaming, tf!("Showing the screen on {name}", "Экран показан на {name}")),
        };
        self.tray.update(tray_state(status), &text);
        dialogs::refresh(self.view());
    }

    fn check_updates(&mut self, interactive: bool) {
        if self.busy_updating() {
            return;
        }
        self.update = Update::Checking;
        dialogs::refresh(self.view());
        self.rt.spawn(async move {
            let result = updater::check().await;
            ui::post(UiEvent::UpdateChecked { interactive, result });
        });
    }

    fn handle(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Status(status, text) => {
                self.status = status;
                self.status_text = text;
                self.show_status();
            }
            UiEvent::PairingRequired { name, endpoint, notify } => {
                dialogs::pair_pending(&endpoint);
                self.pending_pair = Some(endpoint);
                if notify && !dialogs::pair_open() {
                    self.balloon(&tf!("Connect {name}", "Подключите {name}"), t("Click here and enter the 12-character code shown on your Mac.", "Нажмите здесь и введите 12 знаков кода с Mac."), Some(BalloonAction::OpenPair));
                }
            }
            UiEvent::PairResult { ok, message } => {
                if ok {
                    self.pending_pair = None;
                }
                dialogs::pair_result(ok, &message);
                if ok {
                    dialogs::rebuild();
                }
            }
            UiEvent::Discovered(list) => dialogs::pair_update_list(Peer::Mac, list),
            UiEvent::TvsDiscovered(list) => {
                dialogs::pair_update_list(Peer::Tv, list);
                dialogs::refresh(self.view());
            }
            UiEvent::Tv(state) => {
                // Nothing on this screen would tell that the TV has to be opened first.
                if let (tv::State::Off, tv::State::Waiting(name)) = (&self.tv_state, &state) {
                    if !self.tvs.discovered().iter().any(|e| e.name.as_ref() == Some(name)) {
                        self.balloon(&tf!("Waiting for {name}", "Жду {name}"), t("Open DeskBeam on the TV: the picture appears by itself.", "Откройте DeskBeam на телевизоре: показ начнётся сам."), None);
                    }
                }
                self.tv_state = state;
                self.tv_live = None;
                self.show_status();
            }
            UiEvent::TvFailed(message) => self.balloon(t("The TV shows nothing", "Показ не идёт"), &message, None),
            UiEvent::OpenTvPairDialog => {
                self.open_tv_pair();
                // Over a game the dialog may stay behind.
                self.balloon(t("Connect your TV", "Подключите телевизор"), t("On the TV open DeskBeam and choose Connect a PC, then enter its code here.", "Откройте DeskBeam на телевизоре, выберите «Подключить компьютер» и введите код здесь."), Some(BalloonAction::OpenTvPair));
            }
            UiEvent::ToggleTv => {
                let _ = self.tv.send(tv::Cmd::Toggle);
            }
            UiEvent::TvLive(live) => {
                if matches!(self.tv_state, tv::State::Sharing(_)) {
                    self.tv_live = Some(live);
                    dialogs::refresh(self.view());
                }
            }
            UiEvent::TvSettings => {
                let _ = self.tv.send(tv::Cmd::Settings);
            }
            UiEvent::ForgetTv(id) => {
                let _ = self.tv.send(tv::Cmd::Forget(id));
            }
            UiEvent::DevicesChanged => {
                self.show_status();
                dialogs::rebuild();
            }
            UiEvent::HotkeyRecording => {
                self.hotkey_taken = false;
                unsafe {
                    let _ = UnregisterHotKey(ui::app_hwnd(), TV_HOTKEY);
                }
            }
            UiEvent::HotkeyPicked(keys) => {
                let now = self.store.get().tv_hotkey.parse().unwrap_or_default();
                match keys {
                    Some(k) if register_hotkey(ui::app_hwnd(), k) => self.store.update(|c| c.tv_hotkey = k.to_string()),
                    _ => self.hotkey_taken = !register_hotkey(ui::app_hwnd(), now) || keys.is_some(),
                }
                dialogs::refresh(self.view());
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
                tray::CMD_SETTINGS => dialogs::open_main(self.store.clone(), self.view()),
                tray::CMD_FILL => {
                    if !viewer::toggle_fill() {
                        self.store.update(|c| c.fill_mode = !c.fill_mode);
                        dialogs::refresh(self.view());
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
                    let _ = self.tv.send(tv::Cmd::Settings);
                    dialogs::refresh(self.view());
                }
                _ => {}
            },
            UiEvent::TrayDoubleClick => {
                if viewer::is_open() {
                    viewer::bring_to_front();
                } else {
                    dialogs::open_main(self.store.clone(), self.view());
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
                self.update = match &result {
                    Ok(None) => Update::Latest,
                    Ok(Some(info)) => Update::Available(info.version.to_string()),
                    Err(_) => Update::Unknown,
                };
                dialogs::refresh(self.view());
                match result {
                    Err(e) => {
                        if interactive {
                            ui::defer(move || {
                                ui::message_box(None, &tf!("Could not check for updates:\n{e}", "Не удалось проверить обновления:\n{e}"), MB_ICONWARNING | MB_OK);
                            });
                        }
                    }
                    Ok(None) => {
                        if interactive && !dialogs::shows_updates() {
                            ui::defer(|| {
                                ui::message_box(None, &format!("DeskBeam {}: {}", crate::VERSION, t("this is the latest version.", "установлена последняя версия.")), MB_ICONINFORMATION | MB_OK);
                            });
                        }
                    }
                    Ok(Some(info)) => {
                        if interactive {
                            prompt_install(info);
                        } else {
                            let v = &info.version;
                            let title = tf!("DeskBeam {v} is available", "Вышел DeskBeam {v}");
                            self.balloon(&title, t("Click here to install the update.", "Нажмите здесь, чтобы обновить."), Some(BalloonAction::InstallUpdate(info)));
                        }
                    }
                }
            }
            UiEvent::InstallUpdate(info) => {
                if self.busy_updating() {
                    return;
                }
                self.update = Update::Downloading;
                dialogs::refresh(self.view());
                let v = &info.version;
                self.tray.update(tray_state(self.status), &tf!("Downloading DeskBeam {v}…", "Загружаю DeskBeam {v}…"));
                self.rt.spawn(async move {
                    let result = updater::download(&info).await;
                    ui::post(UiEvent::UpdateDownloaded(result));
                });
            }
            UiEvent::UpdateDownloaded(result) => {
                self.update = Update::Unknown;
                self.show_status();
                match result.and_then(|path| updater::launch_swap(&path)) {
                    Ok(()) => quit(),
                    Err(e) => ui::defer(move || {
                        ui::message_box(None, &tf!("The update failed:\n{e}", "Не удалось обновить:\n{e}"), MB_ICONERROR | MB_OK);
                    }),
                }
            }
            UiEvent::ViewerPrefs { fill, muted } => {
                self.store.update(|c| {
                    c.fill_mode = fill;
                    c.muted = muted;
                });
                dialogs::refresh(self.view());
            }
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
        let (new, old) = (&info.version, crate::VERSION);
        let text = tf!(
            "DeskBeam {new} is available (you have {old}).\n\nDownload and install it now? DeskBeam will restart.",
            "Вышел DeskBeam {new} (сейчас {old}).\n\nЗагрузить и установить? DeskBeam перезапустится."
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
                        (a.status_text.clone(), cfg.fill_mode, a.status == Status::Hosting, tv, cfg.tv_hotkey)
                    });
                    if let Some((status, fill, hosting, tv, hotkey)) = state {
                        let cmd = tray::show_menu(hwnd, &status, fill, hosting, tv.as_ref().map(|(s, on)| (s, *on)), &hotkey);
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
            ui::post(UiEvent::ToggleTv);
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


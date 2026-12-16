//! UI-thread plumbing: the event queue that background threads post into, deferred jobs
//! (modal message boxes run outside any state borrow), and small Win32 helpers.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use deskbeam_core::endpoint::Endpoint;
use deskbeam_core::protocol::Codec;
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateFontW, HFONT, CLEARTYPE_QUALITY, DEFAULT_CHARSET, FF_DONTCARE, FW_NORMAL, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, PostMessageW, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MB_SETFOREGROUND, MB_TOPMOST, WM_APP};

use crate::updater::UpdateInfo;

/// Posted to the app window whenever [`post`] queued an event.
pub const WM_APP_EVENT: u32 = WM_APP + 1;
/// Shell_NotifyIcon callback message.
pub const WM_TRAY: u32 = WM_APP + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Searching,
    Connecting,
    PairingRequired,
    Connected,
    Streaming,
}

#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub host: String,
    pub ws_port: u16,
    pub session_token: String,
    pub mac_name: String,
    pub mode: String,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub audio: bool,
    pub control: bool,
}

pub enum UiEvent {
    Status(Status, String),
    /// A reachable Mac that is not paired with this PC; `notify` only the first time per Mac.
    PairingRequired { name: String, endpoint: Endpoint, notify: bool },
    PairResult { ok: bool, message: String },
    Discovered(Vec<Endpoint>),
    StreamStarted(StreamInfo),
    StreamStopped,
    StreamOptions { audio: Option<bool>, control: Option<bool> },
    VideoConfig { codec: Codec, width: u32, height: u32 },
    /// The user closed the viewer window.
    ViewerClosed,
    Menu(u32),
    TrayDoubleClick,
    BalloonClicked,
    SettingsSaved { monitor_changed: bool, connection_changed: bool },
    CheckForUpdates { interactive: bool },
    UpdateChecked { interactive: bool, result: Result<Option<UpdateInfo>, String> },
    /// The user agreed to install this update: download + verify it.
    InstallUpdate(UpdateInfo),
    UpdateDownloaded(Result<PathBuf, String>),
    OpenPairDialog,
    /// Short feedback for a viewer hotkey while fullscreen (no title bar to show it in).
    Notify(String),
    /// The viewer changed the default Fit/Fill or mute state.
    ViewerPrefs { fill: bool, muted: bool },
}

static APP_HWND: AtomicIsize = AtomicIsize::new(0);
static QUEUE: Mutex<VecDeque<UiEvent>> = Mutex::new(VecDeque::new());

thread_local! {
    static DEFERRED: RefCell<VecDeque<Box<dyn FnOnce()>>> = RefCell::new(VecDeque::new());
}

pub fn set_app_hwnd(hwnd: HWND) {
    APP_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
}

pub fn app_hwnd() -> HWND {
    HWND(APP_HWND.load(Ordering::SeqCst) as *mut _)
}

/// Thread-safe: queue an event for the UI thread.
pub fn post(ev: UiEvent) {
    QUEUE.lock().unwrap().push_back(ev);
    let hwnd = app_hwnd();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(hwnd, WM_APP_EVENT, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn pop_event() -> Option<UiEvent> {
    QUEUE.lock().unwrap().pop_front()
}

/// UI thread: run `job` after the current event handler returned (outside every state borrow).
pub fn defer(job: impl FnOnce() + 'static) {
    DEFERRED.with(|d| d.borrow_mut().push_back(Box::new(job)));
    let hwnd = app_hwnd();
    unsafe {
        let _ = PostMessageW(hwnd, WM_APP_EVENT, WPARAM(0), LPARAM(0));
    }
}

pub fn pop_deferred() -> Option<Box<dyn FnOnce()>> {
    DEFERRED.with(|d| d.borrow_mut().pop_front())
}

pub fn message_box(owner: Option<HWND>, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(owner.unwrap_or_default(), &HSTRING::from(text), &HSTRING::from("DeskBeam"), style | MB_SETFOREGROUND | MB_TOPMOST) }
}

/// Segoe UI 9pt at `dpi`.
pub fn ui_font(dpi: u32, bold: bool) -> HFONT {
    let height = -((9 * dpi as i32 + 36) / 72);
    let weight = if bold { 600 } else { FW_NORMAL.0 as i32 };
    unsafe {
        CreateFontW(
            height, 0, 0, 0, weight, 0, 0, 0,
            DEFAULT_CHARSET.0 as u32, OUT_DEFAULT_PRECIS.0 as u32, CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32, FF_DONTCARE.0 as u32, &HSTRING::from("Segoe UI"),
        )
    }
}

pub fn loword(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}

pub fn hiword(v: usize) -> u16 {
    ((v >> 16) & 0xFFFF) as u16
}

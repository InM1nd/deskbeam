//! UI-thread plumbing: the event queue that background threads post into, deferred jobs
//! (modal message boxes run outside any state borrow), and small Win32 helpers.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use deskbeam_core::endpoint::Endpoint;
use deskbeam_core::hotkey::Hotkey;
use deskbeam_core::protocol::{Codec, CursorImage};
use std::sync::OnceLock;

use windows::core::{HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, GetTextFaceW, SelectObject, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, FF_DONTCARE, FONT_QUALITY,
    HDC, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadImageW, MessageBoxW, PostMessageW, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MB_SETFOREGROUND,
    MB_TOPMOST, SM_CXICON, SM_CXSMICON, WM_APP,
};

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
    /// The Mac runs a Cyclop without protocol v3.
    Outdated,
    /// A Mac controls this PC (Open PC).
    Hosting,
}

#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub host: String,
    pub ws_port: u16,
    pub session_token: String,
    pub auth: crate::network::MediaAuth,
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
    /// Mac cursor shape (Protocol §5.1): `image` only the first time a `hash` is sent (already validated).
    Cursor { visible: bool, hash: Option<String>, image: Option<CursorImage> },
    /// The user closed the viewer window.
    ViewerClosed,
    Menu(u32),
    TrayDoubleClick,
    BalloonClicked,
    SettingsSaved { monitor_changed: bool, connection_changed: bool, host_changed: bool },
    CheckForUpdates { interactive: bool },
    UpdateChecked { interactive: bool, result: Result<Option<UpdateInfo>, String> },
    /// The user agreed to install this update: download + verify it.
    InstallUpdate(UpdateInfo),
    UpdateDownloaded(Result<PathBuf, String>),
    /// The viewer changed the default Fit/Fill or mute state.
    ViewerPrefs { fill: bool, muted: bool },
    /// Clipboard text the Mac sent (Protocol §2.8).
    ClipboardFromMac(String),
    /// Sharing to a TV started, stopped or waits (Protocol §7).
    Tv(crate::tv::State),
    TvFailed(String),
    TvsDiscovered(Vec<Endpoint>),
    OpenTvPairDialog,
    /// The shortcut, or the button in the window.
    ToggleTv,
    /// Once a second during a share.
    TvLive(crate::tv::Live),
    /// Something about the share was changed in the window or the tray.
    TvSettings,
    ForgetTv(String),
    /// A device was added or forgotten.
    DevicesChanged,
    /// The next keys are for the window: the shortcut must not act on them.
    HotkeyRecording,
    /// What was pressed; None = never mind.
    HotkeyPicked(Option<Hotkey>),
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

/// `pt`-point font at `dpi`, the first installed face of `faces` (Windows 10 has no "Segoe UI Variable":
/// GDI would silently substitute another face, so every candidate is verified with GetTextFaceW).
pub fn font(dpi: u32, pt: f32, weight: i32, faces: &[&str], quality: FONT_QUALITY) -> HFONT {
    let height = -((pt * dpi as f32 / 72.0).round() as i32);
    unsafe {
        let dc = CreateCompatibleDC(HDC::default());
        let mut chosen = HFONT::default();
        for (i, face) in faces.iter().enumerate() {
            let f = CreateFontW(
                height, 0, 0, 0, weight, 0, 0, 0,
                DEFAULT_CHARSET.0 as u32, OUT_DEFAULT_PRECIS.0 as u32, CLIP_DEFAULT_PRECIS.0 as u32,
                quality.0 as u32, FF_DONTCARE.0 as u32, &HSTRING::from(*face),
            );
            let old = SelectObject(dc, f);
            let mut buf = [0u16; 64];
            GetTextFaceW(dc, Some(&mut buf));
            SelectObject(dc, old);
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let got = String::from_utf16_lossy(&buf[..n]);
            if got.eq_ignore_ascii_case(face) || i + 1 == faces.len() {
                chosen = f;
                break;
            }
            let _ = DeleteObject(f);
        }
        let _ = DeleteDC(dc);
        chosen
    }
}

pub const UI_FACES: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];
pub const DISPLAY_FACES: &[&str] = &["Segoe UI Variable Display", "Segoe UI"];
pub const ICON_FACES: &[&str] = &["Segoe Fluent Icons", "Segoe MDL2 Assets"];
pub const MONO_FACES: &[&str] = &["Cascadia Mono", "Consolas"];

/// The embedded application icon (resource 1 from build.rs) at the large and small system sizes. Loaded once,
/// kept for the life of the process.
pub fn app_icons() -> (HICON, HICON) {
    static ICONS: OnceLock<(isize, isize)> = OnceLock::new();
    let (big, small) = *ICONS.get_or_init(|| unsafe {
        let load = |cx: i32| {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            LoadImageW(inst, PCWSTR(1 as *const u16), IMAGE_ICON, cx, cx, LR_DEFAULTCOLOR).map(|h| h.0 as isize).unwrap_or(0)
        };
        (load(GetSystemMetrics(SM_CXICON)), load(GetSystemMetrics(SM_CXSMICON)))
    });
    (HICON(big as *mut _), HICON(small as *mut _))
}

fn dwm_set(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, value: u32) -> bool {
    unsafe { DwmSetWindowAttribute(hwnd, attr, &value as *const u32 as *const _, 4).is_ok() }
}

/// Popup menus as dark as the windows. Exported by number only (1903 and later); without it they stay light.
pub fn dark_menus() {
    const SET_PREFERRED_APP_MODE: usize = 135;
    const FORCE_DARK: i32 = 2;
    unsafe {
        let Ok(uxtheme) = LoadLibraryW(windows::core::w!("uxtheme.dll")) else { return };
        if let Some(f) = GetProcAddress(uxtheme, PCSTR(std::ptr::without_provenance(SET_PREFERRED_APP_MODE))) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(FORCE_DARK);
        }
    }
}

/// Windows 11 dark title bar in the app palette with rounded corners (each attribute is ignored where unsupported).
pub fn dark_frame(hwnd: HWND, caption: COLORREF, text: COLORREF) {
    // 20 = DWMWA_USE_IMMERSIVE_DARK_MODE (Windows 10 20H1+); 19 on older Windows 10 builds.
    if !dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1) {
        dwm_set(hwnd, DWMWINDOWATTRIBUTE(19), 1);
    }
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
    dwm_set(hwnd, DWMWA_CAPTION_COLOR, caption.0);
    dwm_set(hwnd, DWMWA_TEXT_COLOR, text.0);
}

pub fn loword(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}

pub fn hiword(v: usize) -> u16 {
    ((v >> 16) & 0xFFFF) as u16
}

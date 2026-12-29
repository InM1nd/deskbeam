//! The viewer window: borderless fullscreen (or a normal window) on the chosen monitor, showing the
//! Direct3D swap chain, plus direct Win32 mouse / keyboard capture for remote control of the Mac and the
//! floating HUD (see `hud.rs`). Hotkeys, HUD buttons and the tray menu all go through the same toggles.
//! With control ON the local hardware cursor takes the Mac's cursor shape (Protocol §5.1).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::Sender;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use deskbeam_core::keymap;
use deskbeam_core::layout::{self, Layout};
use deskbeam_core::protocol::{self, Codec, CursorImage, Modifiers};
use tokio::sync::mpsc::UnboundedSender;
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{BOOL, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetMonitorInfoW, MonitorFromWindow, ScreenToClient, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HBRUSH, HDC, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_F11, VK_F4, VK_LWIN, VK_MENU, VK_RMENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::audio::AudioPlayer;
use crate::display::Monitor;
use crate::hud::{self, HudCmd, HudState, WM_HUD_COMMAND};
use crate::lang::t;
use crate::paint::palette;
use crate::network::{self, VideoSink};
use crate::storage::Store;
use crate::ui::{self, StreamInfo, UiEvent};
use crate::video::{self, DecoderMsg, Stats};

const CLASS: windows::core::PCWSTR = w!("DeskBeamViewer");
const TITLE_TIMER: usize = 1;
/// Cached Mac cursor shapes per viewer.
const MAX_CURSORS: usize = 64;

fn arrow() -> HCURSOR {
    unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() }
}

/// Builds a Win32 cursor: premultiplied BGRA32 top-down DIB section as the color bitmap + monochrome AND mask.
fn create_cursor(img: &CursorImage) -> Option<HICON> {
    let (w, h) = (img.width as i32, img.height as i32);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down rows, as sent
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color = CreateDIBSection(HDC::default(), &bmi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0).ok()?;
        let mask_bits = img.and_mask();
        let mask = CreateBitmap(w, h, 1, 1, Some(mask_bits.as_ptr() as *const c_void));
        let icon = if bits.is_null() || mask.is_invalid() {
            None
        } else {
            let bgra = img.premultiplied_bgra();
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
            let info = ICONINFO { fIcon: BOOL(0), xHotspot: img.hot_x, yHotspot: img.hot_y, hbmMask: mask, hbmColor: color };
            CreateIconIndirect(&info).ok()
        };
        // CreateIconIndirect copied both bitmaps.
        let _ = DeleteObject(color);
        if !mask.is_invalid() {
            let _ = DeleteObject(mask);
        }
        icon
    }
}

/// Mac cursor shapes by hash (Protocol §5.1). Every HICON is destroyed on eviction or with the viewer.
#[derive(Default)]
struct RemoteCursors {
    icons: HashMap<String, HICON>,
    /// Last selected shape; None until the Mac sends one (the arrow stands in).
    active: Option<HICON>,
    hidden: bool,
}

impl RemoteCursors {
    fn insert(&mut self, hash: String, icon: HICON) {
        if self.icons.len() >= MAX_CURSORS {
            // ponytail: evicts an arbitrary inactive shape; an LRU if real sessions ever cycle through 64+ shapes.
            if let Some(old) = self.icons.keys().find(|k| self.active != self.icons.get(*k).copied()).cloned() {
                if let Some(i) = self.icons.remove(&old) {
                    unsafe {
                        let _ = DestroyIcon(i);
                    }
                }
            }
        }
        self.icons.insert(hash, icon);
    }

    /// What the pointer should look like over the picture while control is ON.
    fn cursor(&self) -> HCURSOR {
        match (self.hidden, self.active) {
            (true, _) => HCURSOR::default(),
            (false, Some(icon)) => HCURSOR(icon.0),
            (false, None) => arrow(),
        }
    }
}

impl Drop for RemoteCursors {
    fn drop(&mut self) {
        unsafe {
            if self.active.is_some() {
                SetCursor(arrow()); // never destroy the cursor that is on screen
            }
            for icon in self.icons.drain().map(|(_, i)| i) {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

/// The pointer is over this window's client area (not over the HUD or another window).
fn pointer_in_client(hwnd: HWND) -> bool {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || WindowFromPoint(pt) != hwnd || !ScreenToClient(hwnd, &mut pt).as_bool() {
            return false;
        }
    }
    let rc = client_rect(hwnd);
    pt.x >= rc.left && pt.y >= rc.top && pt.x < rc.right && pt.y < rc.bottom
}

struct Viewer {
    hwnd: HWND,
    info: StreamInfo,
    video_tx: Sender<DecoderMsg>,
    video_thread: Option<JoinHandle<()>>,
    input_tx: Option<UnboundedSender<String>>,
    audio: Option<AudioPlayer>,
    stats: Arc<Stats>,
    fullscreen: bool,
    windowed_rect: RECT,
    fill: bool,
    muted: bool,
    mac_audio: bool,
    mac_control: bool,
    control_on: bool,
    swap_ctrl_cmd: bool,
    codec: Codec,
    video_size: (u32, u32),
    layout: Option<Layout>,
    /// Local key (scan | extended << 8) → code sent to the Mac, so key-up always matches key-down.
    keys_held: HashMap<u16, &'static str>,
    buttons_held: u8,
    last_pos: (f64, f64),
    last_mouse: Instant,
    cursors: RemoteCursors,
}

thread_local! {
    static VIEWER: RefCell<Option<Viewer>> = const { RefCell::new(None) };
}

/// Runs `f` on the open viewer unless it is already borrowed (re-entrant message) or closed.
fn with<R>(f: impl FnOnce(&mut Viewer) -> R) -> Option<R> {
    VIEWER.with(|v| v.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

pub fn is_open() -> bool {
    VIEWER.with(|v| v.try_borrow().map(|g| g.is_some()).unwrap_or(true))
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

fn modifiers() -> Modifiers {
    Modifiers { shift: key_down(VK_SHIFT), ctrl: key_down(VK_CONTROL), alt: key_down(VK_MENU), meta: key_down(VK_LWIN) || key_down(VK_RWIN) }
}

fn client_rect(hwnd: HWND) -> RECT {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    rc
}

fn monitor_rect(hwnd: HWND) -> RECT {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        mi.rcMonitor
    }
}

fn register_class() {
    unsafe {
        let (icon, icon_small) = ui::app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hIcon: icon,
            hIconSm: icon_small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH::default(), // the swap chain paints everything
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly when already registered
    }
}

/// Opens the viewer for a stream_start (replacing an open one).
pub fn open(info: StreamInfo, rt: &tokio::runtime::Handle, store: &Arc<Store>, monitor: &Monitor) {
    close(false);
    register_class();
    let cfg = store.get();
    let r = monitor.rect;
    let (mw, mh) = (r.right - r.left, r.bottom - r.top);
    let windowed_rect = RECT { left: r.left + mw * 3 / 20, top: r.top + mh * 3 / 20, right: r.right - mw * 3 / 20, bottom: r.bottom - mh * 3 / 20 };
    let fullscreen = cfg.start_fullscreen;
    let (style, rc) = if fullscreen { (WS_POPUP, r) } else { (WS_OVERLAPPEDWINDOW, windowed_rect) };
    let title = HSTRING::from(format!("DeskBeam — {}", info.mac_name));
    let hwnd = unsafe {
        match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            &title,
            style,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            None,
            None,
            GetModuleHandleW(None).unwrap_or_default(),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                crate::storage::log(&format!("viewer: CreateWindowExW failed: {e}"));
                return;
            }
        }
    };

    ui::dark_frame(hwnd, palette::BG.colorref(), palette::TEXT.colorref());
    hud::create(hwnd);
    let stats = Arc::new(Stats::default());
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
    let (video_tx, video_thread) = video::spawn(hwnd, cfg.fill_mode, input_tx.clone(), stats.clone());
    let audio = AudioPlayer::start(cfg.muted);
    let sink = VideoSink { decoder: video_tx.clone(), audio: audio.buffer.clone() };
    rt.spawn(network::run_video(info.clone(), monitor.width, monitor.height, sink, input_rx));

    let viewer = Viewer {
        hwnd,
        video_tx,
        video_thread: Some(video_thread),
        input_tx: Some(input_tx),
        audio: Some(audio),
        stats,
        fullscreen,
        windowed_rect,
        fill: cfg.fill_mode,
        muted: cfg.muted,
        mac_audio: info.audio,
        mac_control: info.control,
        control_on: info.control,
        swap_ctrl_cmd: cfg.swap_ctrl_cmd,
        codec: info.codec,
        video_size: (info.width, info.height),
        layout: None,
        keys_held: HashMap::new(),
        buttons_held: 0,
        last_pos: (0.5, 0.5),
        last_mouse: Instant::now(),
        cursors: RemoteCursors::default(),
        info,
    };
    VIEWER.with(|v| *v.borrow_mut() = Some(viewer));
    with(|v| v.update_layout());

    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
        let after = if fullscreen { HWND_TOP } else { HWND_TOP };
        let _ = SetWindowPos(hwnd, after, rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        SetTimer(hwnd, TITLE_TIMER, 1000, None);
    }
    bring_to_front();
    with(|v| v.refresh_status());
}

/// Closes the viewer. `user`: the user closed it (the Mac gets viewer_closed via the app).
pub fn close(user: bool) {
    let Some(mut v) = VIEWER.with(|cell| cell.try_borrow_mut().ok().and_then(|mut g| g.take())) else { return };
    hud::destroy();
    v.release_all();
    let _ = v.video_tx.send(DecoderMsg::Stop);
    if let Some(t) = v.video_thread.take() {
        let _ = t.join();
    }
    v.input_tx = None; // the video task ends once its input channel closes (after flushing pending key-ups)
    v.audio = None;
    unsafe {
        let _ = KillTimer(v.hwnd, TITLE_TIMER);
        let _ = DestroyWindow(v.hwnd);
        SetThreadExecutionState(ES_CONTINUOUS);
    }
    if user {
        ui::post(UiEvent::ViewerClosed);
    }
}

pub fn bring_to_front() {
    let Some(hwnd) = with(|v| v.hwnd) else { return };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        // TopMost toggle: the reliable way to surface a window opened from a background tray app.
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
        let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
    }
}

/// stream_options / video_config flags from the Mac (None = unchanged).
pub fn apply_options(audio: Option<bool>, control: Option<bool>) {
    with(|v| {
        if let Some(a) = audio {
            if a != v.mac_audio {
                v.mac_audio = a;
                if !a {
                    if let Some(p) = &v.audio {
                        p.clear();
                    }
                }
            }
        }
        if let Some(c) = control {
            if c != v.mac_control {
                v.mac_control = c;
                v.set_control(c);
            }
        }
        v.refresh_status();
    });
}

pub fn on_video_config(codec: Codec, width: u32, height: u32) {
    with(|v| {
        v.codec = codec;
        if width > 0 && height > 0 {
            v.video_size = (width, height);
        }
        v.update_layout();
        v.refresh_status();
    });
}

/// Protocol §5.1 cursor message (image already validated by the network task).
pub fn on_cursor(visible: bool, hash: Option<String>, image: Option<CursorImage>) {
    with(|v| v.on_cursor(visible, hash, image));
}

/// Tray menu Fit / Fill toggle.
pub fn toggle_fill() -> bool {
    with(|v| {
        v.toggle_fill();
        true
    })
    .unwrap_or(false)
}

enum Action {
    Default,
    Handled,
    ToggleFullscreen,
    Close,
}

impl Viewer {
    fn send(&self, json: String) {
        if let Some(tx) = &self.input_tx {
            let _ = tx.send(json);
        }
    }

    fn update_layout(&mut self) {
        let rc = client_rect(self.hwnd);
        let (vw, vh) = self.video_size;
        self.layout = layout::compute(vw, vh, (rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32, self.fill);
    }

    /// `2560×1440 · 60 fps · HEVC · 4.2 ms · 38 Mb/s · +3 ms net` (plus ` · CPU` when decoding in software).
    /// `+N ms net`: worst network queueing delay in the last second (see `video::Stats::queue_us`).
    fn stats_line(&self) -> String {
        let st = &self.stats;
        let (w, h) = match (st.width.load(Ordering::Relaxed), st.height.load(Ordering::Relaxed)) {
            (0, _) | (_, 0) => self.video_size,
            s => s,
        };
        let mut line = format!(
            "{w}×{h} · {} fps · {} · {:.1} ms · {:.0} Mb/s · +{:.0} ms net",
            st.fps.load(Ordering::Relaxed),
            self.codec.label(),
            st.decode_us.load(Ordering::Relaxed) as f64 / 1000.0,
            st.kbps.load(Ordering::Relaxed) as f64 / 1000.0,
            st.queue_us.load(Ordering::Relaxed) as f64 / 1000.0,
        );
        if !st.hardware.load(Ordering::Relaxed) {
            line.push_str(" · CPU");
        }
        line
    }

    /// Window title + HUD, after any state change and once per second.
    fn refresh_status(&self) {
        hud::update(HudState {
            stats: self.stats_line(),
            fill: self.fill,
            muted: self.muted,
            audio: self.mac_audio,
            control_on: self.control_on,
            control_allowed: self.mac_control,
            fullscreen: self.fullscreen,
        });
        let fps = self.stats.fps.load(Ordering::Relaxed);
        let (w, h) = match (self.stats.width.load(Ordering::Relaxed), self.stats.height.load(Ordering::Relaxed)) {
            (0, _) | (_, 0) => self.video_size,
            s => s,
        };
        let gpu = if self.stats.hardware.load(Ordering::Relaxed) { "GPU" } else { "CPU" };
        let mode = if self.info.mode == "extend" { "Extend" } else { "Mirror" };
        let sound = if !self.mac_audio { t("No sound", "Без звука") } else if self.muted { t("Muted", "Звук выключен") } else { t("Sound", "Звук") };
        let control = if !self.mac_control { t("Control off on Mac", "Управление выключено на Mac") } else if self.control_on { t("Control ON", "Управление включено") } else { t("Control OFF", "Управление выключено") };
        let title = format!(
            "DeskBeam — {} · {w}×{h} · {fps} fps · {} {gpu} · {mode} · {} · {sound} · {control}",
            self.info.mac_name,
            self.codec.label(),
            if self.fill { "Fill" } else { "Fit" },
        );
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        }
    }

    fn feedback(&self, text: &str) {
        self.refresh_status();
        hud::flash(text);
    }

    /// Key/button up for everything the Mac still thinks is held.
    fn release_all(&mut self) {
        for code in std::mem::take(&mut self.keys_held).into_values() {
            self.send(protocol::input_key(false, code, false, Modifiers::default()));
        }
        for b in 0..3u8 {
            if self.buttons_held & (1 << b) != 0 {
                self.send(protocol::input_mouse_button(false, b, self.last_pos.0, self.last_pos.1));
            }
        }
        if self.buttons_held != 0 {
            self.buttons_held = 0;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn set_control(&mut self, on: bool) {
        let on = on && self.mac_control;
        if !on {
            self.release_all();
        }
        self.control_on = on;
        self.last_mouse = Instant::now();
        self.apply_cursor();
    }

    /// Shows the right pointer right away when it is over the picture (otherwise WM_SETCURSOR does it).
    fn apply_cursor(&self) {
        if pointer_in_client(self.hwnd) {
            unsafe {
                SetCursor(if self.control_on { self.cursors.cursor() } else { arrow() });
            }
        }
    }

    fn on_cursor(&mut self, visible: bool, hash: Option<String>, image: Option<CursorImage>) {
        self.cursors.hidden = !visible;
        if let (true, Some(hash)) = (visible, hash) {
            // A hash is a content hash: a bitmap re-sent after a video reconnect is the shape already cached.
            let icon = match self.cursors.icons.get(&hash) {
                Some(icon) => Some(*icon),
                None => image.as_ref().and_then(create_cursor).inspect(|icon| self.cursors.insert(hash, *icon)),
            };
            if icon.is_some() {
                self.cursors.active = icon; // unknown hash without a bitmap: keep the current shape
            }
        }
        if self.control_on {
            self.apply_cursor();
        }
    }

    fn toggle_mute(&mut self) {
        if !self.mac_audio {
            self.feedback(t("The Mac is not sending sound", "Mac не передаёт звук"));
            return;
        }
        self.muted = !self.muted;
        if let Some(a) = &self.audio {
            a.set_muted(self.muted);
        }
        ui::post(UiEvent::ViewerPrefs { fill: self.fill, muted: self.muted });
        self.feedback(if self.muted { t("Sound muted", "Звук выключен") } else { t("Sound on", "Звук включён") });
    }

    fn toggle_control(&mut self) {
        if !self.mac_control {
            self.feedback(t("Remote control is turned off on the Mac", "Управление выключено на Mac"));
        } else {
            self.set_control(!self.control_on);
            self.feedback(if self.control_on {
                t("Control ON · Ctrl+Alt+C to release · Ctrl+Alt+Q to close", "Управление включено · Ctrl+Alt+C отпустить · Ctrl+Alt+Q закрыть")
            } else {
                t("Control OFF · Esc to close", "Управление выключено · Esc закрыть")
            });
        }
    }

    fn toggle_fill(&mut self) {
        self.fill = !self.fill;
        let _ = self.video_tx.send(DecoderMsg::SetFill(self.fill));
        self.update_layout();
        ui::post(UiEvent::ViewerPrefs { fill: self.fill, muted: self.muted });
        self.feedback(if self.fill { t("Fill: edge to edge (cropped)", "Без чёрных полос, края обрезаны") } else { t("Fit: whole Mac screen", "Экран Mac целиком") });
    }

    fn on_key(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Action {
        let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let vk = VIRTUAL_KEY(wparam.0 as u16);
        let (scan, extended) = keymap::scan_from_lparam(lparam.0);
        let repeat = down && keymap::is_repeat_lparam(lparam.0);
        let m = modifiers();
        // AltGr reports Ctrl+Alt on Windows: never treat AltGr+C / AltGr+Q (e.g. "@" on German keyboards) as hotkeys.
        let ctrl_alt = m.ctrl && m.alt && !key_down(VK_RMENU) && !m.shift && !m.meta;

        if down && vk == VK_F11 {
            return if repeat { Action::Handled } else { Action::ToggleFullscreen };
        }
        if down && ctrl_alt {
            match vk.0 {
                0x43 /* C */ => {
                    if !repeat {
                        self.toggle_control();
                    }
                    return Action::Handled;
                }
                0x46 /* F */ => {
                    if !repeat {
                        self.toggle_fill();
                    }
                    return Action::Handled;
                }
                0x4D /* M */ => {
                    if !repeat {
                        self.toggle_mute();
                    }
                    return Action::Handled;
                }
                0x48 /* H */ => {
                    if !repeat {
                        hud::toggle();
                    }
                    return Action::Handled;
                }
                0x51 /* Q */ => return Action::Close,
                _ => {}
            }
        }

        if !self.control_on {
            return if down && vk == VK_ESCAPE { Action::Close } else { Action::Default };
        }
        if vk == VK_F4 && m.alt && !m.ctrl {
            return Action::Default; // Alt+F4 stays local: closes the viewer
        }
        let id = scan | ((extended as u16) << 8);
        if down {
            let code = match self.keys_held.get(&id) {
                Some(c) => *c,
                None => match keymap::map_key(scan, extended, self.swap_ctrl_cmd) {
                    Some(c) => c,
                    None => return Action::Handled,
                },
            };
            self.keys_held.insert(id, code);
            let mods = if self.swap_ctrl_cmd { m.swapped() } else { m };
            self.send(protocol::input_key(true, code, repeat, mods));
        } else if let Some(code) = self.keys_held.remove(&id) {
            let mods = if self.swap_ctrl_cmd { m.swapped() } else { m };
            self.send(protocol::input_key(false, code, false, mods));
        }
        Action::Handled
    }

    fn on_mouse(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Action {
        self.last_mouse = Instant::now();
        if !self.control_on {
            return if msg == WM_LBUTTONDBLCLK { Action::ToggleFullscreen } else { Action::Default };
        }
        let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        let is_wheel = msg == WM_MOUSEWHEEL || msg == WM_MOUSEHWHEEL;
        let prev = self.last_pos;
        if !is_wheel {
            if let Some(l) = &self.layout {
                self.last_pos = l.map_point(x, y);
            }
        }
        let (px, py) = self.last_pos;
        let button = match msg {
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK => Some(0u8),
            WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK => Some(1),
            WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK => Some(2),
            _ => None,
        };
        if msg == WM_MOUSEMOVE {
            // Sent straight away: Windows already coalesces WM_MOUSEMOVE to one per input-queue read, and no
            // timer means the resting position is never held back. Unchanged positions (sub-pixel) are skipped.
            if (px, py) != prev {
                self.send(protocol::input_mouse_move(px, py));
            }
            return Action::Handled;
        }
        match msg {
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as f64;
                self.send(protocol::input_wheel(0.0, -delta, px, py)); // wheel away = up = negative DOM dy
            }
            WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as f64;
                self.send(protocol::input_wheel(delta, 0.0, px, py));
            }
            WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN | WM_LBUTTONDBLCLK | WM_MBUTTONDBLCLK | WM_RBUTTONDBLCLK => {
                let b = button.unwrap();
                if self.buttons_held == 0 {
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                }
                self.buttons_held |= 1 << b;
                self.send(protocol::input_mouse_button(true, b, px, py));
            }
            WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP => {
                let b = button.unwrap();
                if self.buttons_held & (1 << b) != 0 {
                    self.buttons_held &= !(1 << b);
                    self.send(protocol::input_mouse_button(false, b, px, py));
                    if self.buttons_held == 0 {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                }
            }
            _ => return Action::Default,
        }
        Action::Handled
    }
}

/// F11: borderless fullscreen on the current monitor ↔ normal resizable window. Runs outside the state borrow
/// (SetWindowPos sends WM_SIZE synchronously).
fn toggle_fullscreen() {
    let Some((hwnd, was_full, saved)) = with(|v| (v.hwnd, v.fullscreen, v.windowed_rect)) else { return };
    unsafe {
        if was_full {
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize);
            let _ = SetWindowPos(hwnd, HWND_TOP, saved.left, saved.top, saved.right - saved.left, saved.bottom - saved.top, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        } else {
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            with(|v| v.windowed_rect = wr);
            apply_fullscreen_bounds(hwnd);
        }
    }
    with(|v| {
        v.fullscreen = !was_full;
        v.update_layout();
        v.refresh_status();
    });
    hud::reposition();
}

/// Exact monitor rectangle in physical pixels: edge to edge at any DPI scale or resolution.
fn apply_fullscreen_bounds(hwnd: HWND) {
    let r = monitor_rect(hwnd);
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
        let _ = SetWindowPos(hwnd, HWND_TOP, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let action = match msg {
        WM_SIZE => {
            with(|v| {
                let _ = v.video_tx.send(DecoderMsg::Resize);
                v.update_layout();
            });
            hud::reposition();
            Action::Default
        }
        WM_MOVE => {
            hud::reposition();
            Action::Default
        }
        WM_HUD_COMMAND => match HudCmd::from_wparam(wparam.0) {
            Some(HudCmd::Fill) => {
                with(|v| v.toggle_fill());
                Action::Handled
            }
            Some(HudCmd::Mute) => {
                with(|v| v.toggle_mute());
                Action::Handled
            }
            Some(HudCmd::Control) => {
                with(|v| v.toggle_control());
                Action::Handled
            }
            Some(HudCmd::Fullscreen) => Action::ToggleFullscreen,
            Some(HudCmd::Close) => Action::Close,
            None => Action::Handled,
        },
        WM_ERASEBKGND => return LRESULT(1),
        WM_DPICHANGED => {
            let full = with(|v| v.fullscreen).unwrap_or(false);
            if full {
                apply_fullscreen_bounds(hwnd);
            } else {
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => with(|v| v.on_key(msg, wparam, lparam)).unwrap_or(Action::Default),
        WM_SYSCHAR | WM_CHAR => {
            if with(|v| v.control_on).unwrap_or(false) {
                Action::Handled // no beeps / menu mnemonics while keys go to the Mac
            } else {
                Action::Default
            }
        }
        WM_SYSCOMMAND => {
            // Alt / F10 would enter the (invisible) window menu and swallow the next keys.
            if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU && with(|v| v.control_on).unwrap_or(false) {
                Action::Handled
            } else {
                Action::Default
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN
        | WM_MBUTTONUP | WM_MBUTTONDBLCLK | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => with(|v| v.on_mouse(msg, wparam, lparam)).unwrap_or(Action::Default),
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                // Control ON: the Mac's cursor shape (Protocol §5.1); OFF: the arrow (auto-hidden by WM_TIMER).
                let remote = with(|v| {
                    v.last_mouse = Instant::now();
                    v.control_on.then(|| v.cursors.cursor())
                })
                .flatten();
                SetCursor(remote.unwrap_or_else(arrow));
                return LRESULT(1);
            }
            Action::Default
        }
        WM_TIMER => {
            with(|v| {
                v.refresh_status();
                // Control OFF: hide the pointer after 2 s without mouse movement (it is in the Mac picture anyway).
                // Control ON: the Mac hides its own cursor in the stream, so this hardware cursor is the only,
                // zero-latency one: never hide it.
                if !v.control_on && v.last_mouse.elapsed().as_secs() >= 2 && pointer_in_client(v.hwnd) {
                    SetCursor(None);
                }
            });
            Action::Handled
        }
        WM_KILLFOCUS => {
            with(|v| v.release_all());
            Action::Default
        }
        WM_CLOSE => Action::Close,
        _ => Action::Default,
    };
    match action {
        Action::Handled => LRESULT(0),
        Action::ToggleFullscreen => {
            toggle_fullscreen();
            LRESULT(0)
        }
        Action::Close => {
            close(true);
            LRESULT(0)
        }
        Action::Default => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

//! "Pair with Mac" and "Settings" windows: plain Win32 controls (Segoe UI, system theme) built in code.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::Arc;

use deskbeam_core::endpoint::{parse_host_port, Endpoint, Source};
use deskbeam_core::protocol;
use tokio::sync::mpsc::UnboundedSender;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetSysColor, GetSysColorBrush, MonitorFromPoint, SetBkColor, COLOR_WINDOW, HDC, HFONT, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, EM_LIMITTEXT, EM_SETCUEBANNER};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::display;
use crate::network::NetCmd;
use crate::storage::{self, Store};
use crate::ui::{self, UiEvent};

const CLASS: PCWSTR = w!("DeskBeamDialog");
const ID_OK: i32 = 1; // IDOK: Enter
const ID_CANCEL: i32 = 2; // IDCANCEL: Esc
const ID_COMBO: i32 = 10;
const ID_HOST: i32 = 11;
const ID_CODE: i32 = 12;
const ID_STATUS: i32 = 13;
const ID_MONITOR: i32 = 20;
const ID_FULLSCREEN: i32 = 21;
const ID_FILL: i32 = 22;
const ID_SWAP: i32 = 23;
const ID_AUTOSTART: i32 = 24;
const ID_AUTOUPDATE: i32 = 25;
const ID_MANUAL: i32 = 26;
const ID_PAIRED: i32 = 27;
const ID_UNPAIR: i32 = 28;
const ID_UPDATES: i32 = 29;
const CLOSE_TIMER: usize = 1;

// ------------------------------------------------------------------ small Win32 control helpers

struct Builder {
    parent: HWND,
    font: HFONT,
    scale: f64,
}

impl Builder {
    fn px(&self, v: i32) -> i32 {
        (v as f64 * self.scale).round() as i32
    }

    #[allow(clippy::too_many_arguments)]
    fn add(&self, class: &str, text: &str, style: i32, ex: WINDOW_EX_STYLE, x: i32, y: i32, w: i32, h: i32, id: i32) -> HWND {
        unsafe {
            let hwnd = CreateWindowExW(
                ex,
                &HSTRING::from(class),
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style as u32),
                self.px(x),
                self.px(y),
                self.px(w),
                self.px(h),
                self.parent,
                HMENU(id as isize as *mut c_void),
                GetModuleHandleW(None).unwrap_or_default(),
                None,
            )
            .unwrap_or_default();
            SendMessageW(hwnd, WM_SETFONT, WPARAM(self.font.0 as usize), LPARAM(1));
            hwnd
        }
    }

    fn label(&self, text: &str, x: i32, y: i32, w: i32, h: i32, id: i32) -> HWND {
        self.add("STATIC", text, 0, WINDOW_EX_STYLE::default(), x, y, w, h, id)
    }

    fn button(&self, text: &str, x: i32, y: i32, w: i32, id: i32, default: bool) -> HWND {
        let style = WS_TABSTOP.0 as i32 | if default { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        self.add("BUTTON", text, style, WINDOW_EX_STYLE::default(), x, y, w, 28, id)
    }

    fn check(&self, text: &str, x: i32, y: i32, w: i32, id: i32, checked: bool) -> HWND {
        let h = self.add("BUTTON", text, WS_TABSTOP.0 as i32 | BS_AUTOCHECKBOX, WINDOW_EX_STYLE::default(), x, y, w, 22, id);
        set_check(h, checked);
        h
    }

    fn edit(&self, text: &str, style: i32, x: i32, y: i32, w: i32, id: i32) -> HWND {
        self.add("EDIT", text, WS_TABSTOP.0 as i32 | ES_AUTOHSCROLL | style, WS_EX_CLIENTEDGE, x, y, w, 24, id)
    }

    fn combo(&self, x: i32, y: i32, w: i32, id: i32) -> HWND {
        self.add("COMBOBOX", "", WS_TABSTOP.0 as i32 | WS_VSCROLL.0 as i32 | CBS_DROPDOWNLIST | CBS_HASSTRINGS, WINDOW_EX_STYLE::default(), x, y, w, 240, id)
    }
}

fn text_of(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

fn set_text(hwnd: HWND, text: &str) {
    unsafe {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(text));
    }
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { SendMessageW(hwnd, msg, WPARAM(wparam), LPARAM(lparam)).0 }
}

fn add_item(hwnd: HWND, msg: u32, text: &str) {
    let s = HSTRING::from(text);
    send(hwnd, msg, 0, s.as_ptr() as isize);
}

fn set_check(hwnd: HWND, on: bool) {
    send(hwnd, BM_SETCHECK, if on { BST_CHECKED.0 } else { BST_UNCHECKED.0 } as usize, 0);
}

fn is_checked(hwnd: HWND) -> bool {
    send(hwnd, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED.0
}

fn enable(hwnd: HWND, on: bool) {
    unsafe {
        let _ = EnableWindow(hwnd, on);
    }
}

fn register_class() {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

/// Top-level dialog window of `w`×`h` client size (96-DPI units), centered on the primary monitor at its DPI.
fn create_window(title: &str, w: i32, h: i32) -> Option<Builder> {
    register_class();
    unsafe {
        let mon = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let (mut dpi, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
        let scale = dpi.max(96) as f64 / 96.0;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex = WS_EX_CONTROLPARENT;
        let mut rc = RECT { left: 0, top: 0, right: (w as f64 * scale) as i32, bottom: (h as f64 * scale) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, ex, dpi);
        let m = display::preferred(None).rect;
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let x = m.left + ((m.right - m.left) - ww) / 2;
        let y = m.top + ((m.bottom - m.top) - wh) / 2;
        let hwnd = CreateWindowExW(ex, CLASS, &HSTRING::from(title), style, x, y, ww, wh, None, None, GetModuleHandleW(None).unwrap_or_default(), None).ok()?;
        Some(Builder { parent: hwnd, font: ui::ui_font(dpi.max(96), false), scale })
    }
}

fn show(hwnd: HWND, focus: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(focus);
    }
}

fn destroy(hwnd: HWND, font: HFONT) {
    unsafe {
        let _ = DestroyWindow(hwnd);
        let _ = DeleteObject(font);
    }
}

thread_local! {
    static PAIR_HWND: Cell<isize> = const { Cell::new(0) };
    static SETTINGS_HWND: Cell<isize> = const { Cell::new(0) };
    static PAIR: RefCell<Option<PairDialog>> = const { RefCell::new(None) };
    static SETTINGS: RefCell<Option<SettingsDialog>> = const { RefCell::new(None) };
}

/// Tab / Enter / Esc keyboard navigation for the open dialogs (call from the message loop).
pub fn is_dialog_message(msg: &MSG) -> bool {
    for h in [PAIR_HWND.with(Cell::get), SETTINGS_HWND.with(Cell::get)] {
        if h != 0 && unsafe { IsDialogMessageW(HWND(h as *mut c_void), msg).as_bool() } {
            return true;
        }
    }
    false
}

// ------------------------------------------------------------------ Pair with Mac

struct PairDialog {
    hwnd: HWND,
    font: HFONT,
    combo: HWND,
    host: HWND,
    code: HWND,
    status: HWND,
    pair: HWND,
    items: Vec<Endpoint>,
    net: UnboundedSender<NetCmd>,
    busy: bool,
}

pub fn pair_open() -> bool {
    PAIR_HWND.with(Cell::get) != 0
}

pub fn open_pair(net: UnboundedSender<NetCmd>, discovered: Vec<Endpoint>, pending: Option<Endpoint>) {
    let existing = PAIR_HWND.with(Cell::get);
    if existing != 0 {
        let h = HWND(existing as *mut c_void);
        show(h, h);
        return;
    }
    let Some(b) = create_window("Pair with Mac", 440, 238) else { return };
    b.label("Start pairing in DeskBeam on your Mac, then enter the 6-digit code it shows.", 16, 14, 408, 20, 0);
    b.label("Mac:", 16, 49, 100, 20, 0);
    let combo = b.combo(120, 45, 304, ID_COMBO);
    b.label("Or address:", 16, 85, 100, 20, 0);
    let host = b.edit("", 0, 120, 81, 304, ID_HOST);
    add_item(host, EM_SETCUEBANNER, "192.168.1.42:57820 or my-mac.tailnet.ts.net");
    b.label("Pairing code:", 16, 121, 100, 20, 0);
    let code = b.edit("", ES_NUMBER, 120, 117, 120, ID_CODE);
    send(code, EM_LIMITTEXT, 6, 0);
    let status = b.label("", 16, 156, 408, 36, ID_STATUS);
    let pair = b.button("Pair", 248, 198, 86, ID_OK, true);
    b.button("Close", 342, 198, 82, ID_CANCEL, false);

    let mut d = PairDialog { hwnd: b.parent, font: b.font, combo, host, code, status, pair, items: Vec::new(), net, busy: false };
    d.set_items(discovered, pending.as_ref());
    PAIR_HWND.with(|c| c.set(b.parent.0 as isize));
    PAIR.with(|p| *p.borrow_mut() = Some(d));
    show(b.parent, code);
}

fn with_pair<R>(f: impl FnOnce(&mut PairDialog) -> R) -> Option<R> {
    PAIR.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

impl PairDialog {
    fn set_items(&mut self, mut list: Vec<Endpoint>, prefer: Option<&Endpoint>) {
        let selected = prefer.map(Endpoint::key).or_else(|| {
            let i = send(self.combo, CB_GETCURSEL, 0, 0);
            (i >= 0).then(|| self.items.get(i as usize).map(Endpoint::key)).flatten()
        });
        if let Some(p) = prefer {
            if !list.iter().any(|e| e.key() == p.key()) {
                list.insert(0, p.clone());
            }
        }
        send(self.combo, CB_RESETCONTENT, 0, 0);
        for e in &list {
            add_item(self.combo, CB_ADDSTRING, &e.label());
        }
        let index = selected.and_then(|k| list.iter().position(|e| e.key() == k)).unwrap_or(0);
        if !list.is_empty() {
            send(self.combo, CB_SETCURSEL, index, 0);
        }
        self.items = list;
        if self.items.is_empty() && text_of(self.status).is_empty() {
            set_text(self.status, "Searching for Macs on this network… (or enter the address)");
        }
    }

    fn submit(&mut self) {
        if self.busy {
            return;
        }
        let code = text_of(self.code).trim().to_string();
        if !protocol::is_valid_pairing_code(&code) {
            set_text(self.status, "Enter the 6-digit code shown on your Mac.");
            return;
        }
        let manual = text_of(self.host);
        let target = if !manual.trim().is_empty() {
            match parse_host_port(&manual) {
                Some((h, p)) => Endpoint::new(&h, p, Source::Manual),
                None => {
                    set_text(self.status, "Invalid address. Use host or host:port, e.g. 192.168.1.42:57820.");
                    return;
                }
            }
        } else {
            let i = send(self.combo, CB_GETCURSEL, 0, 0);
            match (i >= 0).then(|| self.items.get(i as usize)).flatten() {
                Some(e) => e.clone(),
                None => {
                    set_text(self.status, "Choose a Mac or enter its address.");
                    return;
                }
            }
        };
        self.busy = true;
        enable(self.pair, false);
        set_text(self.status, &format!("Pairing with {}…", target.label()));
        let _ = self.net.send(NetCmd::Pair { host: target.host, port: target.port, code });
    }
}

pub fn pair_update_list(list: Vec<Endpoint>) {
    with_pair(|d| d.set_items(list, None));
}

pub fn pair_pending(endpoint: &Endpoint) {
    with_pair(|d| {
        let list = d.items.clone();
        d.set_items(list, Some(endpoint));
    });
}

pub fn pair_result(ok: bool, message: &str) {
    with_pair(|d| {
        d.busy = false;
        enable(d.pair, true);
        set_text(d.status, message);
        if ok {
            unsafe {
                SetTimer(d.hwnd, CLOSE_TIMER, 1500, None);
            }
        }
    });
}

fn close_pair() {
    PAIR_HWND.with(|c| c.set(0));
    if let Some(d) = PAIR.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.take())) {
        destroy(d.hwnd, d.font);
    }
}

// ------------------------------------------------------------------ Settings

struct SettingsDialog {
    hwnd: HWND,
    font: HFONT,
    store: Arc<Store>,
    monitors: Vec<display::Monitor>,
    monitor: HWND,
    fullscreen: HWND,
    fill: HWND,
    swap: HWND,
    autostart: HWND,
    autoupdate: HWND,
    manual: HWND,
    paired: HWND,
    paired_ids: Vec<String>,
    removed: Vec<String>,
}

pub fn open_settings(store: Arc<Store>) {
    let existing = SETTINGS_HWND.with(Cell::get);
    if existing != 0 {
        let h = HWND(existing as *mut c_void);
        show(h, h);
        return;
    }
    let cfg = store.get();
    let Some(b) = create_window("DeskBeam Settings", 480, 476) else { return };

    b.label("Viewer monitor:", 16, 18, 120, 20, 0);
    let monitor = b.combo(140, 14, 324, ID_MONITOR);
    let monitors = display::monitors();
    for (i, m) in monitors.iter().enumerate() {
        add_item(monitor, CB_ADDSTRING, &m.label(i));
    }
    let selected = cfg
        .preferred_monitor
        .as_deref()
        .and_then(|d| monitors.iter().position(|m| m.device.eq_ignore_ascii_case(d)))
        .or_else(|| monitors.iter().position(|m| m.primary))
        .unwrap_or(0);
    send(monitor, CB_SETCURSEL, selected, 0);

    let fullscreen = b.check("Start the viewer in fullscreen", 16, 52, 448, ID_FULLSCREEN, cfg.start_fullscreen);
    let fill = b.check("Fill the screen by default (crop instead of black bars)", 16, 78, 448, ID_FILL, cfg.fill_mode);
    let swap = b.check("Swap Ctrl ↔ Cmd for remote control (Ctrl+C acts as Cmd+C)", 16, 104, 448, ID_SWAP, cfg.swap_ctrl_cmd);
    let autostart = b.check("Start DeskBeam with Windows", 16, 130, 448, ID_AUTOSTART, storage::autostart_enabled());
    let autoupdate = b.check("Check for updates automatically", 16, 156, 448, ID_AUTOUPDATE, cfg.auto_update_check);

    b.label("Manual Mac address (when the Mac is not found automatically):", 16, 192, 448, 20, 0);
    let manual = b.edit(cfg.manual_host.as_deref().unwrap_or(""), 0, 16, 214, 448, ID_MANUAL);
    add_item(manual, EM_SETCUEBANNER, "192.168.1.42:57820 or my-mac.tailnet.ts.net");

    b.label("Paired Macs:", 16, 252, 448, 20, 0);
    let paired = b.add("LISTBOX", "", WS_TABSTOP.0 as i32 | WS_VSCROLL.0 as i32 | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT, WS_EX_CLIENTEDGE, 16, 274, 340, 88, ID_PAIRED);
    let mut paired_ids = Vec::new();
    for m in &cfg.paired_macs {
        let last = m.last_endpoint().map(|(h, p)| format!(" — {}:{p}", deskbeam_core::endpoint::format_host(&h))).unwrap_or_default();
        add_item(paired, LB_ADDSTRING, &format!("{}{last}", if m.device_name.is_empty() { &m.device_id } else { &m.device_name }));
        paired_ids.push(m.device_id.clone());
    }
    b.button("Unpair", 366, 274, 98, ID_UNPAIR, false);

    b.label(&format!("DeskBeam v{}", crate::VERSION), 16, 384, 200, 20, 0);
    b.button("Check for Updates…", 300, 378, 164, ID_UPDATES, false);
    b.button("Save", 282, 432, 86, ID_OK, true);
    b.button("Cancel", 378, 432, 86, ID_CANCEL, false);

    let d = SettingsDialog { hwnd: b.parent, font: b.font, store, monitors, monitor, fullscreen, fill, swap, autostart, autoupdate, manual, paired, paired_ids, removed: Vec::new() };
    SETTINGS_HWND.with(|c| c.set(b.parent.0 as isize));
    SETTINGS.with(|s| *s.borrow_mut() = Some(d));
    show(b.parent, monitor);
}

fn with_settings<R>(f: impl FnOnce(&mut SettingsDialog) -> R) -> Option<R> {
    SETTINGS.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

impl SettingsDialog {
    fn unpair_selected(&mut self) {
        let i = send(self.paired, LB_GETCURSEL, 0, 0);
        if i < 0 || i as usize >= self.paired_ids.len() {
            return;
        }
        self.removed.push(self.paired_ids.remove(i as usize));
        send(self.paired, LB_DELETESTRING, i as usize, 0);
    }

    /// Err(message) when the input is invalid; Ok(()) once saved.
    fn save(&mut self) -> Result<(), String> {
        let manual = text_of(self.manual).trim().to_string();
        if !manual.is_empty() && parse_host_port(&manual).is_none() {
            return Err("The manual Mac address is invalid. Use host or host:port, e.g. 192.168.1.42:57820.".into());
        }
        let i = send(self.monitor, CB_GETCURSEL, 0, 0);
        let device = (i >= 0).then(|| self.monitors.get(i as usize).map(|m| m.device.clone())).flatten();
        let before = self.store.get();
        let monitor_changed = device != before.preferred_monitor;
        let manual = (!manual.is_empty()).then_some(manual);
        let connection_changed = manual != before.manual_host || !self.removed.is_empty();
        let (fullscreen, fill, swap, autoupdate) = (is_checked(self.fullscreen), is_checked(self.fill), is_checked(self.swap), is_checked(self.autoupdate));
        let removed = std::mem::take(&mut self.removed);
        self.store.update(|c| {
            c.preferred_monitor = device;
            c.start_fullscreen = fullscreen;
            c.fill_mode = fill;
            c.swap_ctrl_cmd = swap;
            c.auto_update_check = autoupdate;
            c.manual_host = manual;
            c.paired_macs.retain(|m| !removed.iter().any(|r| r.eq_ignore_ascii_case(&m.device_id)));
        });
        storage::set_autostart(is_checked(self.autostart));
        ui::post(UiEvent::SettingsSaved { monitor_changed, connection_changed });
        Ok(())
    }
}

fn close_settings() {
    SETTINGS_HWND.with(|c| c.set(0));
    if let Some(d) = SETTINGS.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take())) {
        destroy(d.hwnd, d.font);
    }
}

// ------------------------------------------------------------------ window procedure (both dialogs)

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let is_pair = PAIR_HWND.with(Cell::get) == hwnd.0 as isize;
    let is_settings = SETTINGS_HWND.with(Cell::get) == hwnd.0 as isize;
    match msg {
        WM_COMMAND if ui::hiword(wparam.0) as u32 == BN_CLICKED => {
            let id = ui::loword(wparam.0) as i32;
            if is_pair {
                match id {
                    ID_OK => {
                        with_pair(PairDialog::submit);
                    }
                    ID_CANCEL => close_pair(),
                    _ => {}
                }
            } else if is_settings {
                match id {
                    ID_OK => match with_settings(SettingsDialog::save) {
                        Some(Err(e)) => {
                            ui::message_box(Some(hwnd), &e, MB_ICONWARNING | MB_OK);
                        }
                        _ => close_settings(),
                    },
                    ID_CANCEL => close_settings(),
                    ID_UNPAIR => {
                        with_settings(SettingsDialog::unpair_selected);
                    }
                    ID_UPDATES => ui::post(UiEvent::CheckForUpdates { interactive: true }),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == CLOSE_TIMER => {
            let _ = KillTimer(hwnd, CLOSE_TIMER);
            if is_pair {
                close_pair();
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            // Labels / checkboxes on the window background instead of the default dialog gray.
            SetBkColor(HDC(wparam.0 as *mut c_void), COLORREF(GetSysColor(COLOR_WINDOW)));
            LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
        }
        WM_CLOSE => {
            if is_pair {
                close_pair();
            } else if is_settings {
                close_settings();
            } else {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

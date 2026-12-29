//! "Pair with Mac / TV" and "Settings": dark Windows 11 (Fluent) windows built in code.
//!
//! The window paints its own background, rounded cards, text, badges and input fields (double-buffered,
//! anti-aliased via `paint::Canvas`). Pill toggles and buttons are owner-drawn BUTTON controls, so focus, Tab,
//! Space and Enter / Esc keep working through `IsDialogMessageW`; combo boxes use the system dark theme;
//! edits are borderless children inside painted fields. Dark title bar + rounded corners via DWM.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::Arc;

use deskbeam_core::endpoint::{format_host, parse_host_port, Endpoint, Source};
use deskbeam_core::protocol::{DEFAULT_PORT, TV_PORT};
use deskbeam_core::secure;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect, MonitorFromPoint, SetBkColor, SetTextColor, CLEARTYPE_QUALITY, DT_BOTTOM,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HBRUSH, HDC, HFONT, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    SetWindowTheme, DRAWITEMSTRUCT, EM_LIMITTEXT, EM_SETCUEBANNER, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::display;
use crate::paint::{palette, Canvas, Rgb};
use crate::storage::{self, Store};
use crate::ui::{self, Status, UiEvent};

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
const ID_CLIPBOARD: i32 = 27;
const ID_UPDATES: i32 = 29;
const ID_PAIR_MAC: i32 = 30;
const ID_OPEN_PC: i32 = 32;
const ID_HEADLINE: i32 = 31;
const ID_TV: i32 = 33;
const ID_FORGET: i32 = 100; // + paired Mac index
const ID_MAC_ROW: i32 = 200; // + paired Mac index
const CLOSE_TIMER: usize = 1;
const AMBER: Rgb = Rgb::hex(0xFBBF24);

// ------------------------------------------------------------------ form: painted surface + owner-drawn controls

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Primary,
    Surface,
    Toggle,
}

struct Ctl {
    id: i32,
    hwnd: HWND,
    look: Look,
    text: String,
    sub: String,
    on: bool,
    bg: Rgb,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Text {
    Title,
    Heading,
    Body,
    Small,
    Caption,
}

struct Label {
    id: i32,
    rect: (f32, f32, f32, f32),
    text: String,
    kind: Text,
    color: Rgb,
}

struct Field {
    rect: (f32, f32, f32, f32),
    edit: HWND,
}

struct Fonts {
    title: HFONT,
    heading: HFONT,
    body: HFONT,
    body_bold: HFONT,
    small: HFONT,
    caption: HFONT,
    mono: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        let f = |pt: f32, weight: i32, faces: &[&str]| ui::font(dpi, pt, weight, faces, CLEARTYPE_QUALITY);
        Fonts {
            title: f(15.0, 600, ui::DISPLAY_FACES),
            heading: f(11.0, 600, ui::UI_FACES),
            body: f(10.0, 400, ui::UI_FACES),
            body_bold: f(10.0, 600, ui::UI_FACES),
            small: f(8.5, 400, ui::UI_FACES),
            caption: f(8.0, 700, ui::UI_FACES),
            mono: f(20.0, 600, ui::MONO_FACES),
        }
    }

    fn of(&self, kind: Text) -> HFONT {
        match kind {
            Text::Title => self.title,
            Text::Heading => self.heading,
            Text::Body => self.body,
            Text::Small => self.small,
            Text::Caption => self.caption,
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.heading, self.body, self.body_bold, self.small, self.caption, self.mono] {
            unsafe {
                let _ = DeleteObject(f);
            }
        }
    }
}

struct Form {
    hwnd: HWND,
    scale: f32,
    fonts: Fonts,
    cards: Vec<(f32, f32, f32, f32)>,
    labels: Vec<Label>,
    fields: Vec<Field>,
    ctls: Vec<Ctl>,
    /// Status dot (centre x, centre y, colour) and badges (x, y, text) of the Settings status card.
    dot: Option<(f32, f32, Rgb)>,
    badges: Vec<(f32, f32, String)>,
    bg_brush: HBRUSH,
    field_brush: HBRUSH,
}

impl Drop for Form {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteObject(self.bg_brush);
            let _ = DeleteObject(self.field_brush);
        }
    }
}

thread_local! {
    /// The owner-drawn control under the pointer (one pointer, so one global).
    static HOVER: Cell<isize> = const { Cell::new(0) };
}

/// Hover tracking for owner-drawn buttons, and double-clicks treated as clicks (fast toggling).
unsafe extern "system" fn button_subclass(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let old = HOVER.with(|h| h.replace(hwnd.0 as isize));
            if old != hwnd.0 as isize {
                if old != 0 {
                    let _ = InvalidateRect(HWND(old as *mut c_void), None, false);
                }
                let _ = InvalidateRect(hwnd, None, false);
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        WM_MOUSELEAVE => {
            if HOVER.with(|h| h.get()) == hwnd.0 as isize {
                HOVER.with(|h| h.set(0));
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        WM_LBUTTONDBLCLK => return DefSubclassProc(hwnd, WM_LBUTTONDOWN, wparam, lparam),
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

impl Form {
    /// Top-level window of `w`×`h` client size (96-DPI units), centred on the primary monitor at its DPI.
    fn new(title: &str, w: f32, h: f32) -> Option<Form> {
        register_class();
        unsafe {
            let mon = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let (mut dpi, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
            let dpi = dpi.max(96);
            let scale = dpi as f32 / 96.0;
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
            let ex = WS_EX_CONTROLPARENT;
            let mut rc = RECT { left: 0, top: 0, right: (w * scale).round() as i32, bottom: (h * scale).round() as i32 };
            let _ = AdjustWindowRectExForDpi(&mut rc, style, false, ex, dpi);
            let m = display::preferred(None).rect;
            let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
            let x = m.left + ((m.right - m.left) - ww) / 2;
            let y = m.top + ((m.bottom - m.top) - wh) / 2;
            let hwnd = CreateWindowExW(ex, CLASS, &HSTRING::from(title), style, x, y, ww, wh, None, None, GetModuleHandleW(None).unwrap_or_default(), None).ok()?;
            ui::dark_frame(hwnd, palette::BG.colorref(), palette::TEXT.colorref());
            Some(Form {
                hwnd,
                scale,
                fonts: Fonts::new(dpi),
                cards: Vec::new(),
                labels: Vec::new(),
                fields: Vec::new(),
                ctls: Vec::new(),
                dot: None,
                badges: Vec::new(),
                bg_brush: CreateSolidBrush(palette::BG.colorref()),
                field_brush: CreateSolidBrush(palette::FIELD.colorref()),
            })
        }
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn rect(&self, (x, y, w, h): (f32, f32, f32, f32)) -> RECT {
        RECT { left: self.px(x), top: self.px(y), right: self.px(x + w), bottom: self.px(y + h) }
    }

    #[allow(clippy::too_many_arguments)]
    fn child(&self, class: PCWSTR, text: &str, style: u32, x: f32, y: f32, w: f32, h: f32, id: i32, font: HFONT) -> HWND {
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                self.px(x),
                self.px(y),
                self.px(w),
                self.px(h),
                self.hwnd,
                HMENU(id as isize as *mut c_void),
                GetModuleHandleW(None).unwrap_or_default(),
                None,
            )
            .unwrap_or_default();
            SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            hwnd
        }
    }

    fn card(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.cards.push((x, y, w, h));
    }

    fn label(&mut self, id: i32, x: f32, y: f32, w: f32, h: f32, text: &str, kind: Text, color: Rgb) {
        self.labels.push(Label { id, rect: (x, y, w, h), text: text.to_string(), kind, color });
    }

    fn set_label(&mut self, id: i32, text: &str, color: Rgb) {
        let mut dirty = None;
        if let Some(l) = self.labels.iter_mut().find(|l| l.id == id) {
            l.text = text.to_string();
            l.color = color;
            dirty = Some(l.rect);
        }
        if let Some(r) = dirty {
            let rc = self.rect(r);
            unsafe {
                let _ = InvalidateRect(self.hwnd, Some(&rc), false);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn control(&mut self, id: i32, look: Look, text: &str, sub: &str, on: bool, x: f32, y: f32, w: f32, h: f32, bg: Rgb) -> HWND {
        let hwnd = self.child(w!("BUTTON"), text, (WS_TABSTOP.0 as i32 | BS_OWNERDRAW) as u32, x, y, w, h, id, self.fonts.body);
        unsafe {
            let _ = SetWindowSubclass(hwnd, Some(button_subclass), 1, 0);
        }
        self.ctls.push(Ctl { id, hwnd, look, text: text.to_string(), sub: sub.to_string(), on, bg });
        hwnd
    }

    fn button(&mut self, id: i32, primary: bool, text: &str, x: f32, y: f32, w: f32, h: f32, bg: Rgb) -> HWND {
        self.control(id, if primary { Look::Primary } else { Look::Surface }, text, "", false, x, y, w, h, bg)
    }

    #[allow(clippy::too_many_arguments)]
    fn toggle(&mut self, id: i32, text: &str, sub: &str, on: bool, x: f32, y: f32, w: f32) -> HWND {
        self.control(id, Look::Toggle, text, sub, on, x, y, w, 44.0, palette::CARD)
    }

    /// Painted rounded field with a borderless edit inside, vertically centred.
    fn field(&mut self, id: i32, x: f32, y: f32, w: f32, h: f32, text: &str, cue: &str, style: i32, mono: bool) -> HWND {
        let font = if mono { self.fonts.mono } else { self.fonts.body };
        let text_h = Canvas::new(1, 1).map(|c| c.measure("Ag", font).1).unwrap_or(self.px(18.0)) as f32 / self.scale;
        let eh = text_h + 2.0;
        let edit = self.child(w!("EDIT"), text, (WS_TABSTOP.0 as i32 | ES_AUTOHSCROLL | style) as u32, x + 12.0, y + (h - eh) / 2.0, w - 24.0, eh, id, font);
        if !cue.is_empty() {
            let s = HSTRING::from(cue);
            send(edit, EM_SETCUEBANNER, 1, s.as_ptr() as isize);
        }
        self.fields.push(Field { rect: (x, y, w, h), edit });
        edit
    }

    fn combo(&mut self, id: i32, x: f32, y: f32, w: f32) -> HWND {
        let style = WS_TABSTOP.0 as i32 | WS_VSCROLL.0 as i32 | CBS_DROPDOWNLIST | CBS_HASSTRINGS;
        let combo = self.child(w!("COMBOBOX"), "", style as u32, x, y, w, 260.0, id, self.fonts.body);
        unsafe {
            let _ = SetWindowTheme(combo, w!("DarkMode_CFD"), PCWSTR::null());
        }
        send(combo, CB_SETITEMHEIGHT, usize::MAX, self.px(26.0) as isize); // selection field height (wparam -1)
        combo
    }

    fn ctl(&self, id: i32) -> Option<&Ctl> {
        self.ctls.iter().find(|c| c.id == id)
    }

    fn is_on(&self, id: i32) -> bool {
        self.ctl(id).is_some_and(|c| c.on)
    }

    fn flip(&mut self, id: i32) {
        if let Some(c) = self.ctls.iter_mut().find(|c| c.id == id && c.look == Look::Toggle) {
            c.on = !c.on;
            unsafe {
                let _ = InvalidateRect(c.hwnd, None, false);
            }
        }
    }

    fn set_ctl_text(&mut self, id: i32, text: &str) {
        if let Some(c) = self.ctls.iter_mut().find(|c| c.id == id) {
            c.text = text.to_string();
            unsafe {
                let _ = InvalidateRect(c.hwnd, None, false);
            }
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            if let Some(mut c) = Canvas::new(rc.right, rc.bottom) {
                c.clear(palette::BG);
                let s = self.scale;
                for &(x, y, w, h) in &self.cards {
                    c.card(x * s, y * s, w * s, h * s, 10.0 * s, palette::CARD, palette::BORDER, 1.0);
                }
                let focus = GetFocus();
                for f in &self.fields {
                    let (x, y, w, h) = f.rect;
                    let border = if focus == f.edit { palette::ACCENT } else { palette::BORDER };
                    c.card(x * s, y * s, w * s, h * s, 6.0 * s, palette::FIELD, border, if focus == f.edit { 1.5 } else { 1.0 });
                }
                if let Some((x, y, color)) = self.dot {
                    c.glow(x * s - 5.0 * s, y * s - 5.0 * s, 10.0 * s, 10.0 * s, 5.0 * s, 6.0 * s, color, 0.35);
                    c.circle(x * s, y * s, 5.0 * s, color, 1.0);
                }
                for (x, y, text) in &self.badges {
                    let (tw, _) = c.measure(text, self.fonts.small);
                    let (bw, bh) = (tw as f32 + 16.0 * s, 20.0 * s);
                    c.card(x * s, y * s, bw, bh, bh / 2.0, palette::SURFACE, palette::SURFACE_BORDER, 1.0);
                    let r = RECT { left: (x * s) as i32, top: (y * s) as i32, right: (x * s + bw) as i32, bottom: (y * s + bh) as i32 };
                    c.text(text, r, self.fonts.small, palette::MUTED, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
                for l in &self.labels {
                    let flags = match l.kind {
                        Text::Title | Text::Heading | Text::Caption => DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                        _ => DT_LEFT | DT_WORDBREAK,
                    };
                    c.text(&l.text, self.rect(l.rect), self.fonts.of(l.kind), l.color, flags | DT_NOPREFIX);
                }
                c.blit_to(hdc, 0, 0);
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn draw_item(&self, dis: &DRAWITEMSTRUCT) -> bool {
        let Some(ctl) = self.ctl(dis.CtlID as i32) else { return false };
        let r = dis.rcItem;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let Some(mut c) = Canvas::new(w, h) else { return false };
        let s = self.scale;
        let (wf, hf) = (w as f32, h as f32);
        let st = dis.itemState.0;
        let hover = HOVER.with(|v| v.get()) == ctl.hwnd.0 as isize;
        let pressed = st & ODS_SELECTED.0 != 0;
        let disabled = st & ODS_DISABLED.0 != 0;
        let focus_ring = st & ODS_FOCUS.0 != 0 && st & ODS_NOFOCUSRECT.0 == 0;
        c.clear(ctl.bg);
        let radius = 6.0 * s;
        if focus_ring {
            c.round_rect(0.0, 0.0, wf, hf, radius + 1.0, palette::ACCENT, 1.0);
            c.round_rect(2.0, 2.0, wf - 4.0, hf - 4.0, radius - 1.0, ctl.bg, 1.0);
        }
        match ctl.look {
            Look::Primary | Look::Surface => {
                let inset = if focus_ring { 3.0 } else { 0.0 };
                let (fill, border, fg) = match (ctl.look, disabled) {
                    (_, true) => (palette::SURFACE, palette::SURFACE_BORDER, palette::DISABLED),
                    (Look::Primary, _) => {
                        let f = if pressed { palette::ACCENT_PRESSED } else if hover { palette::ACCENT_HOVER } else { palette::ACCENT };
                        (f, f, palette::ON_ACCENT)
                    }
                    _ => {
                        let f = if pressed { palette::SURFACE } else if hover { palette::SURFACE_HOVER } else { palette::SURFACE };
                        (f, palette::SURFACE_BORDER, palette::TEXT)
                    }
                };
                c.card(inset, inset, wf - 2.0 * inset, hf - 2.0 * inset, radius, fill, border, 1.0);
                let font = if ctl.look == Look::Primary { self.fonts.body_bold } else { self.fonts.body };
                c.text(&ctl.text, RECT { left: 0, top: 0, right: w, bottom: h }, font, fg, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
            Look::Toggle => {
                if hover && !focus_ring {
                    c.round_rect(0.0, 0.0, wf, hf, radius, palette::ROW_HOVER, 1.0);
                }
                let pad = 12.0 * s;
                let (sw, sh) = (40.0 * s, 20.0 * s);
                let (sx, sy) = (wf - pad - sw, (hf - sh) / 2.0);
                let text_r = sx as i32 - (8.0 * s) as i32;
                let fg = if disabled { palette::DISABLED } else { palette::TEXT };
                let mid = h / 2;
                if ctl.sub.is_empty() {
                    c.text(&ctl.text, RECT { left: pad as i32, top: 0, right: text_r, bottom: h }, self.fonts.body, fg, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                } else {
                    c.text(&ctl.text, RECT { left: pad as i32, top: 0, right: text_r, bottom: mid + (1.0 * s) as i32 }, self.fonts.body, fg, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS | DT_BOTTOM);
                    c.text(&ctl.sub, RECT { left: pad as i32, top: mid + (2.0 * s) as i32, right: text_r, bottom: h }, self.fonts.small, palette::MUTED, DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                }
                if ctl.on {
                    let fill = if hover { palette::ACCENT_HOVER } else { palette::ACCENT };
                    c.round_rect(sx, sy, sw, sh, sh / 2.0, fill, 1.0);
                    c.circle(sx + sw - sh / 2.0, sy + sh / 2.0, 7.0 * s, palette::ON_ACCENT, 1.0);
                } else {
                    c.card(sx, sy, sw, sh, sh / 2.0, palette::TOGGLE_OFF, palette::SURFACE_BORDER.mix(palette::MUTED, if hover { 0.4 } else { 0.0 }), 1.0);
                    c.circle(sx + sh / 2.0, sy + sh / 2.0, 6.0 * s, palette::MUTED, 1.0);
                }
            }
        }
        c.blit_to(dis.hDC, r.left, r.top);
        true
    }
}

// ------------------------------------------------------------------ small Win32 helpers

fn text_of(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { SendMessageW(hwnd, msg, WPARAM(wparam), LPARAM(lparam)).0 }
}

fn add_item(hwnd: HWND, msg: u32, text: &str) {
    let s = HSTRING::from(text);
    send(hwnd, msg, 0, s.as_ptr() as isize);
}

fn enable(hwnd: HWND, on: bool) {
    unsafe {
        let _ = EnableWindow(hwnd, on);
    }
}

fn register_class() {
    unsafe {
        let (icon, icon_small) = ui::app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hIcon: icon,
            hIconSm: icon_small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

fn show(hwnd: HWND, focus: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(focus);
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

fn with_form<R>(hwnd: HWND, f: impl FnOnce(&mut Form) -> R) -> Option<R> {
    let raw = hwnd.0 as isize;
    if PAIR_HWND.with(Cell::get) == raw {
        PAIR.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|d| f(&mut d.form))))
    } else if SETTINGS_HWND.with(Cell::get) == raw {
        SETTINGS.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|d| f(&mut d.form))))
    } else {
        None
    }
}

// ------------------------------------------------------------------ Pair with Mac / TV

/// What the pairing dialog says about the device on the other side.
pub struct Peer {
    window: &'static str,
    title: &'static str,
    hint: &'static str,
    caption: &'static str,
    address: &'static str,
    searching: &'static str,
    choose: &'static str,
    port: u16,
}

pub static MAC: Peer = Peer {
    window: "Pair with Mac",
    title: "Pair with your Mac",
    hint: "In Cyclop on your Mac, start DeskBeam pairing, then enter the 12-character code it shows.",
    caption: "MAC",
    address: "192.168.1.42:57820 or my-mac.tailnet.ts.net",
    searching: "Searching for Macs on this network… (or enter the address)",
    choose: "Choose a Mac or enter its address.",
    port: DEFAULT_PORT,
};

pub static TV: Peer = Peer {
    window: "Pair with TV",
    title: "Share this screen to your TV",
    hint: "Open DeskBeam on the TV and choose Connect a PC, then enter the 12-character code it shows.",
    caption: "TV",
    address: "192.168.1.50",
    searching: "Searching for TVs with DeskBeam open… (or enter the address)",
    choose: "Choose a TV or enter its address.",
    port: TV_PORT,
};

struct PairDialog {
    form: Form,
    peer: &'static Peer,
    combo: HWND,
    host: HWND,
    code: HWND,
    pair: HWND,
    items: Vec<Endpoint>,
    /// Host, port, code.
    pair_with: Box<dyn Fn(String, u16, String)>,
    busy: bool,
}

pub fn pair_open() -> bool {
    PAIR_HWND.with(Cell::get) != 0
}

pub fn open_pair(peer: &'static Peer, pair_with: Box<dyn Fn(String, u16, String)>, discovered: Vec<Endpoint>, pending: Option<Endpoint>) {
    let existing = PAIR_HWND.with(Cell::get);
    if existing != 0 {
        if with_pair(|d| std::ptr::eq(d.peer, peer)).unwrap_or(true) {
            let h = HWND(existing as *mut c_void);
            show(h, h);
            return;
        }
        close_pair(); // it asks about the other kind of device
    }
    let Some(mut f) = Form::new(peer.window, 440.0, 452.0) else { return };
    f.label(0, 24.0, 20.0, 392.0, 30.0, peer.title, Text::Title, palette::TEXT);
    f.label(0, 24.0, 54.0, 392.0, 40.0, peer.hint, Text::Small, palette::MUTED);

    f.card(20.0, 100.0, 400.0, 240.0);
    f.label(0, 36.0, 114.0, 368.0, 16.0, peer.caption, Text::Caption, palette::MUTED);
    let combo = f.combo(ID_COMBO, 36.0, 134.0, 368.0);
    f.label(0, 36.0, 180.0, 368.0, 16.0, "OR ADDRESS", Text::Caption, palette::MUTED);
    let host = f.field(ID_HOST, 36.0, 200.0, 368.0, 36.0, "", peer.address, 0, false);
    f.label(0, 36.0, 248.0, 368.0, 16.0, "PAIRING CODE", Text::Caption, palette::MUTED);
    // Any case, spaces and dashes (typed or pasted) are accepted; secure::normalize_code checks the rest.
    let code = f.field(ID_CODE, 36.0, 268.0, 368.0, 56.0, "", "XXXX-XXXX-XXXX", ES_UPPERCASE | ES_CENTER, true);
    send(code, EM_LIMITTEXT, 32, 0);

    f.label(ID_STATUS, 24.0, 352.0, 392.0, 40.0, "", Text::Small, palette::MUTED);
    f.button(ID_CANCEL, false, "Close", 214.0, 398.0, 96.0, 36.0, palette::BG);
    let pair = f.button(ID_OK, true, "Pair", 320.0, 398.0, 100.0, 36.0, palette::BG);

    let hwnd = f.hwnd;
    let mut d = PairDialog { form: f, peer, combo, host, code, pair, items: Vec::new(), pair_with, busy: false };
    d.set_items(discovered, pending.as_ref());
    PAIR_HWND.with(|c| c.set(hwnd.0 as isize));
    PAIR.with(|p| *p.borrow_mut() = Some(d));
    show(hwnd, code);
}

fn with_pair<R>(f: impl FnOnce(&mut PairDialog) -> R) -> Option<R> {
    PAIR.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

impl PairDialog {
    fn status(&mut self, text: &str, color: Rgb) {
        self.form.set_label(ID_STATUS, text, color);
    }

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
        let empty_status = self.form.labels.iter().any(|l| l.id == ID_STATUS && l.text.is_empty());
        if self.items.is_empty() && empty_status {
            self.status(self.peer.searching, palette::MUTED);
        }
    }

    fn submit(&mut self) {
        if self.busy {
            return;
        }
        let Some(code) = secure::normalize_code(&text_of(self.code)) else {
            self.status("Enter the 12-character code, e.g. K7QM-2XWP-D4NR.", palette::DANGER);
            return;
        };
        let manual = text_of(self.host);
        let target = if !manual.trim().is_empty() {
            match parse_host_port(&manual) {
                // The parser fills in the Mac's port when none was typed.
                Some((h, p)) => Endpoint::new(&h, if p == DEFAULT_PORT { self.peer.port } else { p }, Source::Manual),
                None => {
                    self.status("Invalid address. Use host or host:port, e.g. 192.168.1.42:57820.", palette::DANGER);
                    return;
                }
            }
        } else {
            let i = send(self.combo, CB_GETCURSEL, 0, 0);
            match (i >= 0).then(|| self.items.get(i as usize)).flatten() {
                Some(e) => e.clone(),
                None => {
                    self.status(self.peer.choose, palette::DANGER);
                    return;
                }
            }
        };
        self.busy = true;
        enable(self.pair, false);
        self.status(&format!("Pairing with {}…", target.label()), palette::ACCENT);
        (self.pair_with)(target.host, target.port, code);
    }
}

pub fn pair_update_list(peer: &'static Peer, list: Vec<Endpoint>) {
    with_pair(|d| {
        if std::ptr::eq(d.peer, peer) {
            d.set_items(list, None);
        }
    });
}

pub fn pair_pending(endpoint: &Endpoint) {
    with_pair(|d| {
        if !std::ptr::eq(d.peer, &MAC) {
            return;
        }
        let list = d.items.clone();
        d.set_items(list, Some(endpoint));
    });
}

pub fn pair_result(ok: bool, message: &str) {
    with_pair(|d| {
        d.busy = false;
        enable(d.pair, true);
        d.status(message, if ok { palette::GREEN } else { palette::DANGER });
        if ok {
            unsafe {
                SetTimer(d.form.hwnd, CLOSE_TIMER, 1500, None);
            }
        }
    });
}

fn close_pair() {
    PAIR_HWND.with(|c| c.set(0));
    drop(PAIR.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.take())));
}

// ------------------------------------------------------------------ Settings

struct SettingsDialog {
    form: Form,
    store: Arc<Store>,
    monitors: Vec<display::Monitor>,
    monitor: HWND,
    manual: HWND,
    paired: Vec<(String, String)>,
    removed: Vec<bool>,
    codecs: String,
}

fn status_color(status: Status) -> Rgb {
    match status {
        Status::Streaming | Status::Hosting => palette::ACCENT,
        Status::Connected => palette::GREEN,
        Status::PairingRequired | Status::Outdated => AMBER,
        Status::Searching | Status::Connecting => palette::MUTED,
    }
}

pub fn open_settings(store: Arc<Store>, status: Status, status_text: &str, codecs: &str) {
    let existing = SETTINGS_HWND.with(Cell::get);
    if existing != 0 {
        let h = HWND(existing as *mut c_void);
        show(h, h);
        return;
    }
    let cfg = store.get();
    // ponytail: the window grows with the number of paired Macs; a scroll view if anyone ever pairs a dozen.
    let rows = cfg.paired_macs.len().clamp(1, 8) as f32;
    let paired_y = 398.0;
    let paired_h = 38.0 + rows * 40.0 + 74.0;
    let footer_y = paired_y + paired_h + 16.0;
    let Some(mut f) = Form::new("DeskBeam Settings", 720.0, footer_y + 36.0 + 20.0) else { return };

    // Status card
    f.card(20.0, 20.0, 680.0, 84.0);
    f.dot = Some((44.0, 46.0, status_color(status)));
    f.label(ID_HEADLINE, 60.0, 32.0, 380.0, 28.0, status_text, Text::Heading, palette::TEXT);
    f.button(ID_TV, true, "Share to TV", 448.0, 46.0, 128.0, 34.0, palette::CARD);
    f.button(ID_PAIR_MAC, false, "Pair Mac", 584.0, 46.0, 100.0, 34.0, palette::CARD);

    // Display card
    f.card(20.0, 116.0, 334.0, 270.0);
    f.label(0, 36.0, 130.0, 300.0, 16.0, "DISPLAY", Text::Caption, palette::MUTED);
    let monitor = f.combo(ID_MONITOR, 36.0, 154.0, 302.0);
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
    f.toggle(ID_FULLSCREEN, "Start fullscreen", "Open the viewer edge to edge", cfg.start_fullscreen, 28.0, 202.0, 318.0);
    f.toggle(ID_FILL, "Fill screen by default", "Crop instead of black bars (Fit)", cfg.fill_mode, 28.0, 250.0, 318.0);

    // Features card
    f.card(366.0, 116.0, 334.0, 270.0);
    f.label(0, 382.0, 130.0, 300.0, 16.0, "FEATURES", Text::Caption, palette::MUTED);
    f.toggle(ID_SWAP, "Swap Ctrl ↔ Cmd", "Ctrl+C acts as Cmd+C on the Mac", cfg.swap_ctrl_cmd, 374.0, 150.0, 318.0);
    f.toggle(ID_CLIPBOARD, "Sync clipboard", "Share copied text Mac ↔ Windows", cfg.sync_clipboard, 374.0, 194.0, 318.0);
    f.toggle(ID_AUTOSTART, "Start with Windows", "Wait quietly in the tray", storage::autostart_enabled(), 374.0, 238.0, 318.0);
    f.toggle(ID_AUTOUPDATE, "Check for updates", "Automatically, from GitHub Releases", cfg.auto_update_check, 374.0, 282.0, 318.0);
    f.toggle(ID_OPEN_PC, "Allow paired Macs to open this PC", "Screen, sound and input (Open PC)", cfg.allow_open_pc, 374.0, 326.0, 318.0);

    // Paired Macs card
    f.card(20.0, paired_y, 680.0, paired_h);
    f.label(0, 36.0, paired_y + 14.0, 400.0, 16.0, "PAIRED MACS", Text::Caption, palette::MUTED);
    let mut paired = Vec::new();
    for (i, m) in cfg.paired_macs.iter().take(8).enumerate() {
        let y = paired_y + 38.0 + i as f32 * 40.0;
        let name = if m.device_name.is_empty() { m.device_id.clone() } else { m.device_name.clone() };
        let addr = m.last_endpoint().map(|(h, p)| format!("{}:{p}", format_host(&h))).unwrap_or_else(|| "address not known yet".into());
        f.label(ID_MAC_ROW + i as i32, 36.0, y, 520.0, 20.0, &name, Text::Body, palette::TEXT);
        f.label(0, 36.0, y + 19.0, 520.0, 18.0, &addr, Text::Small, palette::MUTED);
        f.button(ID_FORGET + i as i32, false, "Forget", 600.0, y + 2.0, 84.0, 30.0, palette::CARD);
        paired.push((m.device_id.clone(), name));
    }
    if paired.is_empty() {
        f.label(0, 36.0, paired_y + 46.0, 640.0, 20.0, "No Mac paired yet — click Pair Mac above.", Text::Body, palette::MUTED);
    }
    let manual_y = paired_y + 38.0 + rows * 40.0 + 6.0;
    f.label(0, 36.0, manual_y, 640.0, 16.0, "MANUAL MAC ADDRESS (when it isn't found automatically)", Text::Caption, palette::MUTED);
    let manual = f.field(ID_MANUAL, 36.0, manual_y + 20.0, 648.0, 34.0, cfg.manual_host.as_deref().unwrap_or(""), "192.168.1.42:57820 or my-mac.tailnet.ts.net", 0, false);

    // Footer
    f.label(0, 24.0, footer_y, 200.0, 36.0, &format!("DeskBeam v{} · MIT", crate::VERSION), Text::Small, palette::MUTED);
    f.button(ID_UPDATES, false, "Check updates", 372.0, footer_y, 112.0, 36.0, palette::BG);
    f.button(ID_CANCEL, false, "Cancel", 492.0, footer_y, 96.0, 36.0, palette::BG);
    f.button(ID_OK, true, "Save", 596.0, footer_y, 104.0, 36.0, palette::BG);

    let hwnd = f.hwnd;
    let removed = vec![false; paired.len()];
    let d = SettingsDialog { form: f, store, monitors, monitor, manual, paired, removed, codecs: codecs.to_string() };
    SETTINGS_HWND.with(|c| c.set(hwnd.0 as isize));
    SETTINGS.with(|s| *s.borrow_mut() = Some(d));
    with_settings(|d| d.layout_badges());
    show(hwnd, monitor);
}

fn with_settings<R>(f: impl FnOnce(&mut SettingsDialog) -> R) -> Option<R> {
    SETTINGS.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Live status for the Settings status card, and what its TV button does now.
pub fn settings_status(status: Status, text: &str, tv_button: &str) {
    with_settings(|d| {
        d.form.set_ctl_text(ID_TV, tv_button);
        d.form.dot = d.form.dot.map(|(x, y, _)| (x, y, status_color(status)));
        d.form.set_label(ID_HEADLINE, text, palette::TEXT);
        d.form.invalidate();
    });
}

impl SettingsDialog {
    /// Version · codecs · paired-count badges, placed one after another by measured width.
    fn layout_badges(&mut self) {
        let n = self.paired.len();
        let texts = [format!("v{}", crate::VERSION), self.codecs.clone(), format!("{n} paired Mac{}", if n == 1 { "" } else { "s" })];
        let Some(c) = Canvas::new(1, 1) else { return };
        let mut x = 60.0;
        self.form.badges.clear();
        for t in texts.into_iter().filter(|t| !t.is_empty()) {
            let w = c.measure(&t, self.form.fonts.small).0 as f32 / self.form.scale + 16.0;
            self.form.badges.push((x, 66.0, t));
            x += w + 6.0;
        }
    }

    fn toggle_forget(&mut self, i: usize) {
        let Some(r) = self.removed.get_mut(i) else { return };
        *r = !*r;
        let (removed, name) = (*r, self.paired[i].1.clone());
        let id = ID_MAC_ROW + i as i32;
        if removed {
            self.form.set_label(id, &format!("{name} — will be forgotten when you save"), palette::DANGER);
            self.form.set_ctl_text(ID_FORGET + i as i32, "Undo");
        } else {
            self.form.set_label(id, &name, palette::TEXT);
            self.form.set_ctl_text(ID_FORGET + i as i32, "Forget");
        }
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
        let removed: Vec<String> = self.paired.iter().zip(&self.removed).filter(|(_, r)| **r).map(|((id, _), _)| id.clone()).collect();
        let connection_changed = manual != before.manual_host || !removed.is_empty();
        let f = &self.form;
        let (fullscreen, fill, swap, clip, autoupdate, open_pc) =
            (f.is_on(ID_FULLSCREEN), f.is_on(ID_FILL), f.is_on(ID_SWAP), f.is_on(ID_CLIPBOARD), f.is_on(ID_AUTOUPDATE), f.is_on(ID_OPEN_PC));
        let host_changed = open_pc != before.allow_open_pc;
        self.store.update(|c| {
            c.preferred_monitor = device;
            c.start_fullscreen = fullscreen;
            c.fill_mode = fill;
            c.swap_ctrl_cmd = swap;
            c.sync_clipboard = clip;
            c.auto_update_check = autoupdate;
            c.allow_open_pc = open_pc;
            c.manual_host = manual;
            c.paired_macs.retain(|m| !removed.iter().any(|r| r.eq_ignore_ascii_case(&m.device_id)));
        });
        storage::set_autostart(f.is_on(ID_AUTOSTART));
        ui::post(UiEvent::SettingsSaved { monitor_changed, connection_changed, host_changed });
        Ok(())
    }
}

fn close_settings() {
    SETTINGS_HWND.with(|c| c.set(0));
    drop(SETTINGS.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take())));
}

// ------------------------------------------------------------------ window procedure (both dialogs)

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let is_pair = PAIR_HWND.with(Cell::get) == hwnd.0 as isize;
    let is_settings = SETTINGS_HWND.with(Cell::get) == hwnd.0 as isize;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if with_form(hwnd, |f| f.paint()).is_none() {
                let _ = DefWindowProcW(hwnd, msg, wparam, lparam);
                let _ = InvalidateRect(hwnd, None, false); // busy: paint again once the handler returns
            }
            LRESULT(0)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            if !with_form(hwnd, |f| f.draw_item(dis)).unwrap_or(false) {
                let _ = InvalidateRect(dis.hwndItem, None, false);
            }
            LRESULT(1)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let hdc = HDC(wparam.0 as *mut c_void);
            SetTextColor(hdc, palette::TEXT.colorref());
            SetBkColor(hdc, palette::FIELD.colorref());
            LRESULT(with_form(hwnd, |f| f.field_brush.0 as isize).unwrap_or(0))
        }
        WM_CTLCOLORBTN | WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            SetTextColor(hdc, palette::TEXT.colorref());
            SetBkColor(hdc, palette::BG.colorref());
            LRESULT(with_form(hwnd, |f| f.bg_brush.0 as isize).unwrap_or(0))
        }
        WM_COMMAND => {
            let id = ui::loword(wparam.0) as i32;
            let code = ui::hiword(wparam.0) as u32;
            if code == EN_SETFOCUS || code == EN_KILLFOCUS {
                with_form(hwnd, |f| f.invalidate()); // focus ring of the painted field
                return LRESULT(0);
            }
            if code != BN_CLICKED {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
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
                    ID_UPDATES => ui::post(UiEvent::CheckForUpdates { interactive: true }),
                    ID_PAIR_MAC => ui::post(UiEvent::OpenPairDialog),
                    ID_TV => ui::post(UiEvent::ToggleTv),
                    ID_FULLSCREEN | ID_FILL | ID_SWAP | ID_CLIPBOARD | ID_AUTOSTART | ID_AUTOUPDATE | ID_OPEN_PC => {
                        with_settings(|d| d.form.flip(id));
                    }
                    _ if (ID_FORGET..ID_FORGET + 8).contains(&id) => {
                        with_settings(|d| d.toggle_forget((id - ID_FORGET) as usize));
                    }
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

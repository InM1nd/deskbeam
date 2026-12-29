//! What DeskBeam's own windows are made of. The window paints its background, cards, text and fields (double-buffered,
//! anti-aliased via `paint::Canvas`); everything that can be pressed is an owner-drawn BUTTON, so focus, Tab, Space and
//! Enter / Esc work through `IsDialogMessageW`. Coordinates are 96-DPI units.

use std::cell::Cell;
use std::ffi::c_void;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateSolidBrush, DeleteObject, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, RedrawWindow, CLEARTYPE_QUALITY,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HBRUSH, HFONT,
    MONITORINFO, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_INVALIDATE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETCUEBANNER, NMCUSTOMDRAW, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, TBM_GETCHANNELRECT,
    TBM_GETTHUMBRECT, TBM_SETLINESIZE, TBM_SETPAGESIZE, TBM_SETPOS, TBM_SETRANGE, TBM_SETTHUMBLENGTH, TBS_FIXEDLENGTH, TBS_NOTICKS, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::lang::t;
use crate::paint::{palette, Canvas, Rgb};
use crate::ui;

pub const CLASS: PCWSTR = w!("DeskBeamDialog");
const CHEVRON_DOWN: &str = "\u{E70D}";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Primary,
    Surface,
    /// Only an outline.
    Ghost,
    /// On or off; `text` names it for screen readers.
    Switch,
    /// A place to go: an icon of [`ui::ICON_FACES`], name and state.
    Tile(char),
    /// One of a few cards with a name and a line about it.
    Choice,
    /// One of the parts of a `segments` field.
    Segment,
    /// Opens a [`menu`].
    Select,
    /// A shortcut that can be changed.
    Key,
}

struct Ctl {
    id: i32,
    hwnd: HWND,
    look: Look,
    text: String,
    sub: String,
    on: bool,
    /// Green dot before `sub`.
    live: bool,
    bg: Rgb,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Text {
    Huge,
    Title,
    Strong,
    Body,
    Small,
    /// Several lines of `Small`.
    Note,
    Head,
    /// Next to a control.
    Value,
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
    wrong: bool,
}

struct Fonts {
    huge: HFONT,
    title: HFONT,
    strong: HFONT,
    body: HFONT,
    control: HFONT,
    small: HFONT,
    head: HFONT,
    mono: HFONT,
    icon: HFONT,
    chevron: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        let f = |px: f32, weight: i32, faces: &[&str]| ui::font(dpi, px * 0.75, weight, faces, CLEARTYPE_QUALITY);
        Fonts {
            huge: f(56.0, 600, ui::DISPLAY_FACES),
            title: f(18.0, 600, ui::DISPLAY_FACES),
            strong: f(14.0, 600, ui::UI_FACES),
            body: f(14.0, 400, ui::UI_FACES),
            control: f(13.0, 400, ui::UI_FACES),
            small: f(12.0, 400, ui::UI_FACES),
            head: f(12.0, 600, ui::UI_FACES),
            mono: f(26.0, 600, ui::MONO_FACES),
            icon: f(20.0, 400, ui::ICON_FACES),
            chevron: f(10.0, 400, ui::ICON_FACES),
        }
    }

    fn of(&self, kind: Text) -> HFONT {
        match kind {
            Text::Huge => self.huge,
            Text::Title => self.title,
            Text::Strong => self.strong,
            Text::Body => self.body,
            Text::Small | Text::Note => self.small,
            Text::Head => self.head,
            Text::Value => self.control,
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.huge, self.title, self.strong, self.body, self.control, self.small, self.head, self.mono, self.icon, self.chevron] {
            unsafe {
                let _ = DeleteObject(f);
            }
        }
    }
}

pub struct Form {
    pub hwnd: HWND,
    scale: f32,
    fonts: Fonts,
    cards: Vec<(f32, f32, f32, f32)>,
    /// x, y, width.
    lines: Vec<(f32, f32, f32)>,
    labels: Vec<Label>,
    fields: Vec<Field>,
    ctls: Vec<Ctl>,
    sliders: Vec<HWND>,
    pub bg_brush: HBRUSH,
    pub field_brush: HBRUSH,
    frozen: bool,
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
        WM_MOUSELEAVE | WM_NCDESTROY => {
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

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);

impl Form {
    /// Hidden top-level window of `w`×`h` client size, centred on the primary monitor at its DPI, or smaller where the
    /// monitor has no room for that.
    // ponytail: everything shrinks instead of scrolling; a scroll view if someone's screen makes it unreadable.
    pub fn new(title: &str, w: f32, h: f32, wndproc: WNDPROC) -> Option<Form> {
        register_class(wndproc);
        unsafe {
            let mon = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let (mut dpi, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
            let dpi = dpi.max(96);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut info);
            let work = info.rcWork;
            let mut frame = RECT::default();
            let _ = AdjustWindowRectExForDpi(&mut frame, STYLE, false, WS_EX_CONTROLPARENT, dpi);
            let room = (work.bottom - work.top - (frame.bottom - frame.top)) as f32;
            let scale = if room > 100.0 { (dpi as f32 / 96.0).min(room / h) } else { dpi as f32 / 96.0 };
            let (ww, wh) = ((w * scale).round() as i32 + frame.right - frame.left, (h * scale).round() as i32 + frame.bottom - frame.top);
            let x = work.left + (work.right - work.left - ww) / 2;
            let y = work.top + (work.bottom - work.top - wh) / 2;
            let hwnd =
                CreateWindowExW(WS_EX_CONTROLPARENT, CLASS, &HSTRING::from(title), STYLE, x, y, ww, wh, None, None, GetModuleHandleW(None).unwrap_or_default(), None).ok()?;
            ui::dark_frame(hwnd, palette::BG.colorref(), palette::TEXT.colorref());
            Some(Form {
                hwnd,
                scale,
                fonts: Fonts::new((scale * 96.0).round() as u32),
                cards: Vec::new(),
                lines: Vec::new(),
                labels: Vec::new(),
                fields: Vec::new(),
                ctls: Vec::new(),
                sliders: Vec::new(),
                bg_brush: CreateSolidBrush(palette::BG.colorref()),
                field_brush: CreateSolidBrush(palette::FIELD.colorref()),
                frozen: false,
            })
        }
    }

    /// Takes everything out, to be filled anew for a height of `h` and then shown with [`Form::rebuilt`]. Never from a
    /// handler of a control in here.
    pub fn rebuild(&mut self, h: f32) {
        unsafe {
            self.frozen = IsWindowVisible(self.hwnd).as_bool(); // for a hidden window, thawing would mean showing it
            if self.frozen {
                SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(0), LPARAM(0));
            }
            for hwnd in self.ctls.drain(..).map(|c| c.hwnd).chain(self.fields.drain(..).map(|f| f.edit)).chain(self.sliders.drain(..)) {
                let _ = DestroyWindow(hwnd);
            }
            self.cards.clear();
            self.lines.clear();
            self.labels.clear();
            let (mut outer, mut inner) = (RECT::default(), RECT::default());
            let _ = GetWindowRect(self.hwnd, &mut outer);
            let _ = GetClientRect(self.hwnd, &mut inner);
            let grow = self.px(h) - inner.bottom;
            if grow != 0 {
                let _ = SetWindowPos(self.hwnd, None, 0, 0, outer.right - outer.left, outer.bottom - outer.top + grow, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    pub fn rebuilt(&self) {
        if !self.frozen {
            return;
        }
        unsafe {
            SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(1), LPARAM(0));
            let _ = RedrawWindow(self.hwnd, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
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
        let r = self.rect((x, y, w, h));
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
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

    pub fn card(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.cards.push((x, y, w, h));
    }

    pub fn line(&mut self, x: f32, y: f32, w: f32) {
        self.lines.push((x, y, w));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn label(&mut self, id: i32, x: f32, y: f32, w: f32, h: f32, text: &str, kind: Text, color: Rgb) {
        self.labels.push(Label { id, rect: (x, y, w, h), text: text.to_string(), kind, color });
    }

    pub fn set_label(&mut self, id: i32, text: &str, color: Rgb) {
        let Some(l) = self.labels.iter_mut().find(|l| l.id == id && (l.text != text || l.color != color)) else { return };
        l.text = text.to_string();
        l.color = color;
        let rc = l.rect;
        let rc = self.rect(rc);
        unsafe {
            let _ = InvalidateRect(self.hwnd, Some(&rc), false);
        }
    }

    /// Of a control.
    pub fn text(&self, id: i32) -> &str {
        self.ctls.iter().find(|c| c.id == id).map(|c| c.text.as_str()).unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn button(&mut self, id: i32, look: Look, text: &str, x: f32, y: f32, w: f32, h: f32, bg: Rgb) -> HWND {
        let hwnd = self.child(w!("BUTTON"), text, BS_OWNERDRAW as u32, x, y, w, h, id, self.fonts.body);
        unsafe {
            let _ = SetWindowSubclass(hwnd, Some(button_subclass), 1, 0);
        }
        self.ctls.push(Ctl { id, hwnd, look, text: text.to_string(), sub: String::new(), on: false, live: false, bg });
        hwnd
    }

    /// A field with `names` side by side in it; their ids count up from `id`.
    pub fn segments(&mut self, id: i32, names: &[&str], x: f32, y: f32, w: f32) {
        self.fields.push(Field { rect: (x, y, w, 32.0), edit: HWND::default(), wrong: false });
        let part = (w - 4.0) / names.len() as f32;
        for (i, name) in names.iter().enumerate() {
            self.button(id + i as i32, Look::Segment, name, x + 2.0 + part * i as f32, y + 2.0, part, 28.0, palette::FIELD);
        }
    }

    /// Painted rounded field with a borderless edit inside, vertically centred.
    #[allow(clippy::too_many_arguments)]
    pub fn field(&mut self, id: i32, x: f32, y: f32, w: f32, h: f32, text: &str, cue: &str, style: i32, mono: bool) -> HWND {
        let font = if mono { self.fonts.mono } else { self.fonts.control };
        let text_h = Canvas::new(1, 1).map(|c| c.measure("Ag", font).1).unwrap_or(self.px(18.0)) as f32 / self.scale;
        let eh = text_h + 2.0;
        let edit = self.child(w!("EDIT"), text, (ES_AUTOHSCROLL | style) as u32, x + 10.0, y + (h - eh) / 2.0, w - 20.0, eh, id, font);
        if !cue.is_empty() {
            let s = HSTRING::from(cue);
            send(edit, EM_SETCUEBANNER, 1, s.as_ptr() as isize);
        }
        self.fields.push(Field { rect: (x, y, w, h), edit, wrong: false });
        edit
    }

    pub fn set_wrong(&mut self, edit: HWND, wrong: bool) {
        if let Some(f) = self.fields.iter_mut().find(|f| f.edit == edit && f.wrong != wrong) {
            f.wrong = wrong;
            self.invalidate();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn slider(&mut self, id: i32, name: &str, range: std::ops::RangeInclusive<u16>, value: u16, x: f32, y: f32, w: f32) -> HWND {
        let hwnd = self.child(w!("msctls_trackbar32"), name, TBS_NOTICKS | TBS_FIXEDLENGTH, x, y, w, 32.0, id, self.fonts.body);
        send(hwnd, TBM_SETTHUMBLENGTH, self.px(16.0) as usize, 0);
        send(hwnd, TBM_SETRANGE, 0, (*range.start() as isize) | (*range.end() as isize) << 16);
        send(hwnd, TBM_SETLINESIZE, 0, 1);
        send(hwnd, TBM_SETPAGESIZE, 0, 2);
        send(hwnd, TBM_SETPOS, 1, value as isize);
        self.sliders.push(hwnd);
        hwnd
    }

    pub fn find(&self, id: i32) -> HWND {
        self.ctls.iter().find(|c| c.id == id).map(|c| c.hwnd).unwrap_or_default()
    }

    fn change(&mut self, id: i32, f: impl FnOnce(&mut Ctl) -> bool) {
        if let Some(c) = self.ctls.iter_mut().find(|c| c.id == id) {
            if f(c) {
                unsafe {
                    let _ = InvalidateRect(c.hwnd, None, false);
                }
            }
        }
    }

    pub fn set_text(&mut self, id: i32, text: &str) {
        self.change(id, |c| {
            let new = c.text != text;
            if new {
                c.text = text.to_string();
                unsafe {
                    let _ = SetWindowTextW(c.hwnd, &HSTRING::from(text));
                }
            }
            new
        });
    }

    pub fn set_sub(&mut self, id: i32, sub: &str, live: bool) {
        self.change(id, |c| {
            let new = c.sub != sub || c.live != live;
            if new {
                c.sub = sub.to_string();
                c.live = live;
            }
            new
        });
    }

    pub fn set_look(&mut self, id: i32, look: Look) {
        self.change(id, |c| std::mem::replace(&mut c.look, look) != look);
    }

    pub fn set_on(&mut self, id: i32, on: bool) {
        self.change(id, |c| {
            if c.look == Look::Switch {
                // The state is only a picture otherwise.
                let name = format!("{}, {}", c.text, if on { t("on", "включено") } else { t("off", "выключено") });
                unsafe {
                    let _ = SetWindowTextW(c.hwnd, &HSTRING::from(name));
                }
            }
            std::mem::replace(&mut c.on, on) != on
        });
    }

    pub fn set_enabled(&mut self, id: i32, on: bool) {
        unsafe {
            let _ = EnableWindow(self.find(id), on);
        }
    }

    pub fn set_visible(&mut self, id: i32, on: bool) {
        unsafe {
            let _ = ShowWindow(self.find(id), if on { SW_SHOWNA } else { SW_HIDE });
        }
    }

    /// Width of `text`, in units.
    pub fn width(&self, text: &str, kind: Text) -> f32 {
        Canvas::new(1, 1).map(|c| c.measure(text, self.fonts.of(kind)).0 as f32 / self.scale).unwrap_or(0.0)
    }

    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    pub fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            if let Some(mut c) = Canvas::new(rc.right, rc.bottom) {
                c.clear(palette::BG);
                let s = self.scale;
                // Whole pixels: a card and the buttons on it must share their edges.
                let whole = |r| {
                    let r = self.rect(r);
                    (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
                };
                for &r in &self.cards {
                    let (x, y, w, h) = whole(r);
                    c.card(x, y, w, h, 10.0 * s, palette::CARD, palette::BORDER, 1.0);
                }
                for &(x, y, w) in &self.lines {
                    c.round_rect(self.px(x) as f32, self.px(y) as f32, self.px(w) as f32, 1.0, 0.0, palette::BORDER, 1.0);
                }
                let focus = GetFocus();
                for f in &self.fields {
                    let (x, y, w, h) = whole(f.rect);
                    let focused = !f.edit.0.is_null() && focus == f.edit;
                    let border = if f.wrong { palette::DANGER } else if focused { palette::ACCENT } else { palette::BORDER };
                    c.card(x, y, w, h, 8.0 * s, palette::FIELD, border, 1.0);
                }
                for l in &self.labels {
                    let flags = match l.kind {
                        Text::Note => DT_LEFT | DT_WORDBREAK,
                        Text::Value => DT_RIGHT | DT_SINGLELINE | DT_VCENTER,
                        _ => DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                    };
                    c.text(&l.text, self.rect(l.rect), self.fonts.of(l.kind), l.color, flags | DT_NOPREFIX);
                }
                c.blit_to(hdc, 0, 0);
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    pub fn draw_item(&self, dis: &DRAWITEMSTRUCT) -> bool {
        let Some(ctl) = self.ctls.iter().find(|c| c.id == dis.CtlID as i32) else { return false };
        let r = dis.rcItem;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let Some(mut c) = Canvas::new(w, h) else { return false };
        let s = self.scale;
        let (wf, hf) = (w as f32, h as f32);
        let st = dis.itemState.0;
        let hover = HOVER.with(|v| v.get()) == ctl.hwnd.0 as isize;
        let pressed = st & ODS_SELECTED.0 != 0;
        let disabled = st & ODS_DISABLED.0 != 0;
        let ring = st & ODS_FOCUS.0 != 0 && st & ODS_NOFOCUSRECT.0 == 0;
        c.clear(ctl.bg);
        let px = |v: f32| (v * s).round() as i32;
        let one_line = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
        let area = |x: i32, y: i32, right: i32, bottom: i32| RECT { left: x, top: y, right, bottom };
        let all = area(0, 0, w, h);
        // Name over `sub`, 20 and 16 units, in the middle.
        let two_lines = |c: &mut Canvas, x: i32, right: i32, name: Rgb, sub: Rgb| {
            let top = (h - px(36.0)) / 2;
            c.text(&ctl.text, area(x, top, right, top + px(20.0)), self.fonts.strong, name, DT_LEFT | one_line);
            let mut x = x;
            let y = top + px(20.0);
            if ctl.live {
                c.circle(x as f32 + 3.0 * s, y as f32 + 8.5 * s, 3.0 * s, palette::GREEN, 1.0);
                x += px(12.0);
            }
            c.text(&ctl.sub, area(x, y, right, y + px(16.0)), self.fonts.small, sub, DT_LEFT | one_line);
        };
        let radius = 8.0 * s;
        let inset = if ring { 3.0 } else { 0.0 };
        if ring && ctl.look != Look::Switch {
            c.round_rect(0.0, 0.0, wf, hf, radius + 1.0, palette::ACCENT, 1.0);
            c.round_rect(2.0, 2.0, wf - 4.0, hf - 4.0, radius - 1.0, ctl.bg, 1.0);
        }
        let body = |c: &mut Canvas, r: f32, fill: Rgb, border: Rgb, width: f32| c.card(inset, inset, wf - 2.0 * inset, hf - 2.0 * inset, r, fill, border, width);
        let ink = if disabled { palette::DISABLED } else { palette::TEXT };
        match ctl.look {
            Look::Primary if !disabled => {
                let f = if pressed { palette::ACCENT_PRESSED } else if hover { palette::ACCENT_HOVER } else { palette::ACCENT };
                body(&mut c, radius, f, f, 1.0);
                c.text(&ctl.text, all, self.fonts.strong, palette::ON_ACCENT, DT_CENTER | one_line);
            }
            Look::Primary | Look::Surface | Look::Ghost => {
                let ghost = ctl.look == Look::Ghost;
                let fill = if ghost { ctl.bg } else if hover && !pressed && !disabled { palette::SURFACE_HOVER } else { palette::SURFACE };
                body(&mut c, radius, fill, if ghost && !hover { palette::BORDER } else { palette::SURFACE_BORDER }, 1.0);
                let ink = if ghost && !hover { palette::MUTED } else { ink };
                c.text(&ctl.text, all, self.fonts.control, ink, DT_CENTER | one_line);
            }
            Look::Switch => {
                let (sw, sh) = (px(40.0) as f32, px(22.0) as f32);
                let (x, y) = (wf - px(4.0) as f32 - sw, ((hf - sh) / 2.0).round());
                if ring {
                    c.round_rect(x - 4.0, y - 4.0, sw + 8.0, sh + 8.0, sh, palette::ACCENT, 1.0);
                    c.round_rect(x - 2.0, y - 2.0, sw + 4.0, sh + 4.0, sh, ctl.bg, 1.0);
                }
                let (knob, mid) = (7.0 * s, y + sh / 2.0);
                if ctl.on {
                    c.round_rect(x, y, sw, sh, sh / 2.0, if hover { palette::ACCENT_HOVER } else { palette::ACCENT }, 1.0);
                    c.circle(x + sw - sh / 2.0, mid, knob, palette::ON_ACCENT, 1.0);
                } else {
                    c.card(x, y, sw, sh, sh / 2.0, palette::SURFACE, if hover { palette::MUTED } else { palette::SURFACE_BORDER }, 1.0);
                    c.circle(x + sh / 2.0, mid, knob, palette::MUTED, 1.0);
                }
            }
            Look::Tile(icon) => {
                if ctl.on {
                    body(&mut c, 10.0 * s, palette::CARD, palette::SURFACE_BORDER, 1.0);
                } else if hover {
                    body(&mut c, 10.0 * s, palette::CARD, palette::CARD, 1.0);
                }
                let (side, at) = (px(40.0), px(12.0));
                c.round_rect(at as f32, at as f32, side as f32, side as f32, radius, if ctl.on { palette::ACCENT } else { palette::SURFACE }, 1.0);
                let ink = if ctl.on { palette::ON_ACCENT } else { palette::MUTED };
                c.text(&icon.to_string(), area(at, at, at + side, at + side), self.fonts.icon, ink, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                two_lines(&mut c, at + side + px(12.0), w - px(8.0), palette::TEXT, palette::MUTED);
            }
            Look::Choice => {
                let (border, width) = if ctl.on { (palette::ACCENT, 2.0 * s) } else if hover { (palette::SURFACE_BORDER, 1.0) } else { (palette::BORDER, 1.0) };
                body(&mut c, 10.0 * s, palette::CARD, border, width.round());
                two_lines(&mut c, px(14.0), w - px(8.0), palette::TEXT, palette::MUTED);
            }
            Look::Segment => {
                if ctl.on {
                    body(&mut c, 6.0 * s, palette::SURFACE_BORDER, palette::SURFACE_BORDER, 1.0);
                }
                let ink = if ctl.on || (hover && !disabled) || disabled { ink } else { palette::MUTED };
                c.text(&ctl.text, all, self.fonts.control, ink, DT_CENTER | one_line);
            }
            Look::Select | Look::Key => {
                body(&mut c, radius, palette::FIELD, if hover { palette::SURFACE_BORDER } else { palette::BORDER }, 1.0);
                let (left, right) = (px(10.0), w - px(10.0));
                let mut room = right;
                if ctl.look == Look::Select {
                    c.text(CHEVRON_DOWN, area(right - px(12.0), 0, right, h), self.fonts.chevron, palette::MUTED, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
                    room -= px(18.0);
                } else {
                    c.text(&ctl.sub, area(left, 0, right, h), self.fonts.control, palette::MUTED, DT_RIGHT | one_line);
                }
                c.text(&ctl.text, area(left, 0, room, h), self.fonts.control, if ctl.on { palette::MUTED } else { ink }, DT_LEFT | one_line);
            }
        }
        c.blit_to(dis.hDC, r.left, r.top);
        true
    }

    /// NM_CUSTOMDRAW of a slider, before it paints anything itself.
    pub fn draw_slider(&self, cd: &NMCUSTOMDRAW) {
        let hwnd = cd.hdr.hwndFrom;
        let (mut all, mut channel, mut thumb) = (RECT::default(), RECT::default(), RECT::default());
        unsafe {
            let _ = GetClientRect(hwnd, &mut all);
        }
        send(hwnd, TBM_GETCHANNELRECT, 0, &mut channel as *mut _ as isize);
        send(hwnd, TBM_GETTHUMBRECT, 0, &mut thumb as *mut _ as isize);
        let Some(mut c) = Canvas::new(all.right, all.bottom) else { return };
        let s = self.scale;
        c.clear(palette::CARD);
        let (mid, bar) = ((all.bottom as f32 / 2.0).round(), (4.0 * s).round());
        let x = (thumb.left + thumb.right) as f32 / 2.0;
        let (left, right) = (channel.left as f32, channel.right as f32);
        c.round_rect(left, mid - bar / 2.0, right - left, bar, bar / 2.0, palette::SURFACE_BORDER, 1.0);
        c.round_rect(left, mid - bar / 2.0, x - left, bar, bar / 2.0, palette::MUTED, 1.0);
        let focused = unsafe { GetFocus() } == hwnd && send(hwnd, WM_QUERYUISTATE, 0, 0) & 1 == 0;
        if focused {
            c.circle(x, mid, 11.0 * s, palette::ACCENT, 1.0);
            c.circle(x, mid, 9.0 * s, palette::CARD, 1.0);
        }
        c.circle(x, mid, if focused { 7.0 } else { 8.0 } * s, palette::ACCENT, 1.0);
        c.blit_to(cd.hdc, 0, 0);
    }
}

// ------------------------------------------------------------------ small Win32 helpers

pub fn slider_value(hwnd: HWND) -> u16 {
    const TBM_GETPOS: u32 = WM_USER;
    send(hwnd, TBM_GETPOS, 0, 0) as u16
}

pub fn text_of(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

pub fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { SendMessageW(hwnd, msg, WPARAM(wparam), LPARAM(lparam)).0 }
}

/// Lets the user pick one of `items` in a menu under `button`. Modal: outside every state borrow only.
pub fn menu(owner: HWND, button: HWND, items: &[String], chosen: Option<usize>) -> Option<usize> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, item) in items.iter().enumerate() {
            let flags = if chosen == Some(i) { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, i + 1, &HSTRING::from(item.replace('&', "&&")));
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(button, &mut rc);
        let mut at = POINT { x: 0, y: rc.bottom + 2 };
        let _ = ClientToScreen(button, &mut at);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN, at.x, at.y, 0, owner, None);
        let _ = DestroyMenu(menu);
        (cmd.0 as usize).checked_sub(1)
    }
}

fn register_class(wndproc: WNDPROC) {
    unsafe {
        let (icon, icon_small) = ui::app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: wndproc,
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

pub fn show(hwnd: HWND, focus: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
        if !focus.0.is_null() {
            let _ = SetFocus(focus);
        }
    }
}

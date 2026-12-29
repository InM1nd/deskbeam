//! Floating viewer HUD: a compact dark pill at the top centre of the viewer with live stats
//! (`2560×1440 · 60 fps · HEVC · 4.2 ms`) and one-click Fit/Fill, Sound, Control, Window/Full screen and ✕.
//!
//! It is an owned `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` popup painted from a premultiplied ARGB
//! DIB with `UpdateLayeredWindow` (per-pixel anti-aliased corners, translucency, soft shadow), so it composites
//! over the D3D11 swap chain without flicker and never takes focus from the viewer. It appears when the pointer
//! rests on the top edge (after 350 ms while remote control is on, so the Mac menu bar stays usable; at once
//! otherwise), on Ctrl+Alt+H, or briefly after a hotkey, and hides 2.5 s after the pointer leaves.
//! Button clicks are posted to the viewer as [`WM_HUD_COMMAND`]; the viewer pushes its state back with [`update`].

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, DeleteObject, ANTIALIASED_QUALITY, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, HDC, HFONT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::lang::t;
use crate::paint::{palette, Canvas, Rgb};
use crate::ui;

/// Posted to the viewer window: `wparam` = [`HudCmd`] as usize.
pub const WM_HUD_COMMAND: u32 = WM_APP + 20;

const CLASS: PCWSTR = w!("DeskBeamHud");
const POLL_TIMER: usize = 1;
const FADE_TIMER: usize = 2;
const HIDE_AFTER: Duration = Duration::from_millis(2500);
const HOVER_DELAY_CONTROL: Duration = Duration::from_millis(350);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudCmd {
    Fill = 1,
    Mute = 2,
    Control = 3,
    Fullscreen = 4,
    Close = 5,
}

impl HudCmd {
    pub fn from_wparam(v: usize) -> Option<HudCmd> {
        [HudCmd::Fill, HudCmd::Mute, HudCmd::Control, HudCmd::Fullscreen, HudCmd::Close].into_iter().find(|c| *c as usize == v)
    }
}

/// Everything the HUD shows, pushed by the viewer whenever it changes (and once per second for the stats).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HudState {
    pub stats: String,
    pub fill: bool,
    pub muted: bool,
    pub audio: bool,
    pub control_on: bool,
    pub control_allowed: bool,
    pub fullscreen: bool,
}

struct Button {
    cmd: HudCmd,
    rect: RECT,
}

struct Hud {
    hwnd: HWND,
    owner: HWND,
    state: HudState,
    toast: Option<(String, Instant)>,
    visible: bool,
    alpha: u8,
    fading_in: bool,
    hide_at: Instant,
    hover_since: Option<Instant>,
    hover: Option<HudCmd>,
    buttons: Vec<Button>,
    canvas: Option<Canvas>,
    dpi: u32,
    font: HFONT,
    font_bold: HFONT,
}

thread_local! {
    static HUD: RefCell<Option<Hud>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Hud) -> R) -> Option<R> {
    HUD.with(|h| h.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn register_class() {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

fn fonts(dpi: u32) -> (HFONT, HFONT) {
    (ui::font(dpi, 9.0, 400, ui::UI_FACES, ANTIALIASED_QUALITY), ui::font(dpi, 9.0, 600, ui::UI_FACES, ANTIALIASED_QUALITY))
}

/// Creates the (hidden) HUD for the viewer `owner`.
pub fn create(owner: HWND) {
    destroy();
    register_class();
    let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let Ok(hwnd) = (unsafe { CreateWindowExW(ex, CLASS, w!(""), WS_POPUP, 0, 0, 0, 0, owner, None, GetModuleHandleW(None).unwrap_or_default(), None) })
    else {
        return;
    };
    let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
    let (font, font_bold) = fonts(dpi);
    let hud = Hud {
        hwnd,
        owner,
        state: HudState::default(),
        toast: None,
        visible: false,
        alpha: 0,
        fading_in: false,
        hide_at: Instant::now(),
        hover_since: None,
        hover: None,
        buttons: Vec::new(),
        canvas: None,
        dpi,
        font,
        font_bold,
    };
    HUD.with(|h| *h.borrow_mut() = Some(hud));
    unsafe {
        SetTimer(hwnd, POLL_TIMER, 50, None);
    }
}

pub fn destroy() {
    if let Some(h) = HUD.with(|h| h.try_borrow_mut().ok().and_then(|mut g| g.take())) {
        unsafe {
            let _ = DestroyWindow(h.hwnd);
            let _ = DeleteObject(h.font);
            let _ = DeleteObject(h.font_bold);
        }
    }
}

pub fn update(state: HudState) {
    with(|h| {
        if h.state != state {
            h.state = state;
            if h.visible {
                h.render();
            }
        }
    });
}

/// Ctrl+Alt+H.
pub fn toggle() {
    with(|h| if h.visible && h.fading_in { h.hide() } else { h.show() });
}

/// Shows `msg` in place of the stats for a moment (hotkey feedback, mainly in fullscreen).
pub fn flash(msg: &str) {
    with(|h| {
        h.toast = Some((msg.to_string(), Instant::now() + HIDE_AFTER));
        h.show();
    });
}

/// The viewer moved / resized / changed DPI.
pub fn reposition() {
    with(|h| {
        if h.visible {
            h.render();
        }
    });
}

impl Hud {
    fn px(&self, v: f32) -> f32 {
        v * self.dpi as f32 / 96.0
    }

    fn show(&mut self) {
        self.hide_at = Instant::now() + HIDE_AFTER;
        self.fading_in = true;
        self.render();
        if !self.visible {
            self.visible = true;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
        unsafe {
            SetTimer(self.hwnd, FADE_TIMER, 15, None);
        }
    }

    fn hide(&mut self) {
        self.fading_in = false;
        self.hover = None;
        unsafe {
            SetTimer(self.hwnd, FADE_TIMER, 15, None);
        }
    }

    fn fade_step(&mut self) {
        let a = if self.fading_in { self.alpha.saturating_add(64) } else { self.alpha.saturating_sub(64) };
        self.set_alpha(a);
        if (self.fading_in && a == 255) || (!self.fading_in && a == 0) {
            unsafe {
                let _ = KillTimer(self.hwnd, FADE_TIMER);
                if a == 0 {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                    self.visible = false;
                    self.toast = None;
                }
            }
        }
    }

    fn blend(&self) -> BLENDFUNCTION {
        BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: self.alpha, AlphaFormat: AC_SRC_ALPHA as u8 }
    }

    fn set_alpha(&mut self, a: u8) {
        self.alpha = a;
        let blend = self.blend();
        unsafe {
            // Same surface, new constant alpha: no hdcSrc needed.
            let _ = UpdateLayeredWindow(self.hwnd, HDC::default(), None, None, HDC::default(), None, COLORREF(0), Some(&blend), ULW_ALPHA);
        }
    }

    fn labels(&self) -> Vec<(HudCmd, &'static str)> {
        let s = &self.state;
        vec![
            (HudCmd::Fill, if s.fill { t("Fill", "Без полос") } else { t("Fit", "Целиком") }),
            (HudCmd::Mute, if !s.audio { t("No sound", "Без звука") } else if s.muted { t("Muted", "Звук выкл.") } else { t("Sound", "Звук") }),
            (HudCmd::Control, t("Control", "Управление")),
            (HudCmd::Fullscreen, if s.fullscreen { t("Full screen", "Весь экран") } else { t("Window", "Окно") }),
            (HudCmd::Close, ""),
        ]
    }

    /// Lays out, paints and places the HUD.
    fn render(&mut self) {
        self.dpi = unsafe { GetDpiForWindow(self.owner) }.max(96);
        let (margin, pill_h, btn_h, pad) = (self.px(10.0).round(), self.px(40.0).round(), self.px(28.0).round(), self.px(6.0).round());
        let text = match &self.toast {
            Some((t, until)) if *until > Instant::now() => t.clone(),
            _ => {
                self.toast = None;
                self.state.stats.clone()
            }
        };
        // Measure with a throw-away canvas DC.
        let Some(probe) = Canvas::new(1, 1) else { return };
        let (text_w, _) = probe.measure(&text, self.font_bold);
        let labels = self.labels();
        let widths: Vec<f32> = labels
            .iter()
            .map(|(cmd, l)| if *cmd == HudCmd::Close { btn_h } else { probe.measure(l, self.font).0 as f32 + self.px(24.0) })
            .collect();
        drop(probe);
        let gap = self.px(4.0).round();
        let buttons_w: f32 = widths.iter().sum::<f32>() + gap * (widths.len() as f32 - 1.0);
        let lead = self.px(16.0).round();
        let sep_gap = self.px(12.0).round();
        let pill_w = lead + text_w as f32 + sep_gap * 2.0 + 1.0 + buttons_w + pad;
        let (w, h) = ((pill_w + margin * 2.0).ceil() as i32, (pill_h + margin * 2.0).ceil() as i32);
        let Some(mut c) = Canvas::new(w, h) else { return };

        // Shadow, frosted body, hairline border.
        let r = pill_h / 2.0;
        c.glow(margin, margin + self.px(2.0), pill_w, pill_h, r, margin, Rgb(0, 0, 0), 0.45);
        c.round_rect(margin, margin, pill_w, pill_h, r, Rgb(0xFF, 0xFF, 0xFF), 0.10);
        c.round_rect(margin + 1.0, margin + 1.0, pill_w - 2.0, pill_h - 2.0, r - 1.0, palette::BG, 0.90);

        let mid = margin + pill_h / 2.0;
        let text_rc = RECT { left: (margin + lead) as i32, top: margin as i32, right: (margin + lead) as i32 + text_w + 2, bottom: (margin + pill_h) as i32 };
        let toast = self.toast.is_some();
        c.text_alpha(&text, text_rc, self.font_bold, if toast { palette::ACCENT } else { palette::TEXT }, 1.0, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        let sep_x = margin + lead + text_w as f32 + sep_gap;
        c.round_rect(sep_x, mid - self.px(10.0), 1.0, self.px(20.0), 0.0, palette::MUTED, 0.35);

        self.buttons.clear();
        let mut x = sep_x + 1.0 + sep_gap;
        let top = mid - btn_h / 2.0;
        for ((cmd, label), bw) in labels.into_iter().zip(widths) {
            let s = &self.state;
            let enabled = match cmd {
                HudCmd::Mute => s.audio,
                HudCmd::Control => s.control_allowed,
                _ => true,
            };
            let active = match cmd {
                HudCmd::Control => s.control_on,
                HudCmd::Fill => s.fill,
                _ => false,
            };
            let hovered = enabled && self.hover == Some(cmd);
            let (bg, bg_a, fg) = if cmd == HudCmd::Close {
                if hovered { (palette::DANGER, 0.9, palette::ON_ACCENT) } else { (Rgb(0xFF, 0xFF, 0xFF), 0.0, palette::TEXT) }
            } else if !enabled {
                (Rgb(0xFF, 0xFF, 0xFF), 0.0, palette::DISABLED)
            } else if active {
                (if hovered { palette::ACCENT_HOVER } else { palette::ACCENT }, 1.0, palette::ON_ACCENT)
            } else if cmd == HudCmd::Mute && s.muted {
                (palette::DANGER, if hovered { 0.32 } else { 0.22 }, palette::DANGER)
            } else {
                (Rgb(0xFF, 0xFF, 0xFF), if hovered { 0.12 } else { 0.06 }, palette::TEXT)
            };
            c.round_rect(x, top, bw, btn_h, btn_h / 2.0, bg, bg_a);
            let rect = RECT { left: x as i32, top: top as i32, right: (x + bw) as i32, bottom: (top + btn_h) as i32 };
            if cmd == HudCmd::Close {
                let (cx, cy, k) = (x + bw / 2.0, mid, self.px(4.5));
                c.line(cx - k, cy - k, cx + k, cy + k, self.px(1.6), fg, 1.0);
                c.line(cx - k, cy + k, cx + k, cy - k, self.px(1.6), fg, 1.0);
            } else {
                c.text_alpha(label, rect, self.font, fg, 1.0, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            }
            if enabled {
                self.buttons.push(Button { cmd, rect });
            }
            x += bw + gap;
        }

        // Top centre of the viewer's client area.
        let mut rc = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            let _ = GetClientRect(self.owner, &mut rc);
            let _ = ClientToScreen(self.owner, &mut origin);
        }
        let pos = POINT { x: origin.x + (rc.right - w) / 2, y: origin.y + self.px(8.0) as i32 - margin as i32 };
        let size = SIZE { cx: w, cy: h };
        let src = POINT::default();
        let blend = self.blend();
        unsafe {
            let _ = UpdateLayeredWindow(self.hwnd, HDC::default(), Some(&pos), Some(&size), c.dc, Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
        self.canvas = Some(c);
    }

    fn hit(&self, x: i32, y: i32) -> Option<HudCmd> {
        self.buttons.iter().find(|b| x >= b.rect.left && x < b.rect.right && y >= b.rect.top && y < b.rect.bottom).map(|b| b.cmd)
    }

    /// 20 Hz: top-edge hover, auto-hide and toast expiry.
    fn poll(&mut self) {
        let now = Instant::now();
        let mut pt = POINT::default();
        let (mut win, mut client, mut origin) = (RECT::default(), RECT::default(), POINT::default());
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = GetWindowRect(self.hwnd, &mut win);
            let _ = GetClientRect(self.owner, &mut client);
            let _ = ClientToScreen(self.owner, &mut origin);
        }
        let inside = |r: &RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
        let over_hud = self.visible && self.fading_in && inside(&win);
        let owner_rc = RECT { left: origin.x, top: origin.y, right: origin.x + client.right, bottom: origin.y + client.bottom };
        let top_window = unsafe { WindowFromPoint(pt) };
        let zone = self.px(if self.state.control_on { 3.0 } else { 56.0 }) as i32;
        let in_zone = inside(&owner_rc) && pt.y < owner_rc.top + zone && (top_window == self.owner || top_window == self.hwnd);

        if over_hud || in_zone {
            if self.visible && self.fading_in {
                self.hide_at = now + HIDE_AFTER;
            } else {
                let since = *self.hover_since.get_or_insert(now);
                let delay = if self.state.control_on { HOVER_DELAY_CONTROL } else { Duration::ZERO };
                if now - since >= delay {
                    self.show();
                }
            }
        } else {
            self.hover_since = None;
        }
        if self.visible && self.fading_in && !over_hud && now >= self.hide_at {
            self.hide();
        }
        if self.toast.as_ref().is_some_and(|(_, until)| *until <= now) && self.visible {
            self.render();
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => {
            match wparam.0 {
                POLL_TIMER => {
                    with(Hud::poll);
                }
                FADE_TIMER => {
                    with(Hud::fade_step);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            with(|h| {
                let hover = h.hit(x, y);
                if hover != h.hover {
                    h.hover = hover;
                    h.render();
                }
            });
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut tme);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|h| {
                if h.hover.take().is_some() && h.visible {
                    h.render();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            if let Some((cmd, owner)) = with(|h| h.hit(x, y).map(|c| (c, h.owner))).flatten() {
                // Posted, not called: the viewer may be mid-message, and ✕ destroys this window with its owner.
                let _ = PostMessageW(owner, WM_HUD_COMMAND, WPARAM(cmd as usize), LPARAM(0));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

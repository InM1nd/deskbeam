//! DeskBeam's two windows: the main one (devices on the left, everything about the chosen one on the right; what is
//! changed there applies at once) and the one that asks for a pairing code.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::Arc;

use deskbeam_core::config::Picture;
use deskbeam_core::endpoint::{parse_host_port, Endpoint, Source};
use deskbeam_core::hotkey::{self, Hotkey};
use deskbeam_core::protocol::{DEFAULT_PORT, TV_PORT};
use deskbeam_core::secure;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, SetBkColor, SetTextColor, HDC};
use windows::Win32::UI::Controls::{CDDS_PREPAINT, CDRF_SKIPDEFAULT, DRAWITEMSTRUCT, EM_LIMITTEXT, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::display::{self, Monitor};
use crate::form::{self, send, show, slider_value, text_of, Form, Look, Text};
use crate::lang::{self, t, tf};
use crate::paint::{palette, Rgb};
use crate::storage::{self, Store};
use crate::tray;
use crate::tv;
use crate::ui::{self, Status, UiEvent};

const ID_OK: i32 = 1; // IDOK: Enter
const ID_CANCEL: i32 = 2; // IDCANCEL: Esc
const CLOSE_TIMER: usize = 1;

thread_local! {
    static PAIR_HWND: Cell<isize> = const { Cell::new(0) };
    static MAIN_HWND: Cell<isize> = const { Cell::new(0) };
    static PAIR: RefCell<Option<PairDialog>> = const { RefCell::new(None) };
    static MAIN: RefCell<Option<Main>> = const { RefCell::new(None) };
    /// The next keys are a new shortcut.
    static RECORDING: Cell<bool> = const { Cell::new(false) };
}

/// Tab / Enter / Esc keyboard navigation for the open dialogs (call from the message loop).
pub fn is_dialog_message(msg: &MSG) -> bool {
    if RECORDING.with(Cell::get) && (WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) {
        if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
            with_main(|d| d.record(msg.wParam.0 as u32));
        }
        return true;
    }
    for h in [PAIR_HWND.with(Cell::get), MAIN_HWND.with(Cell::get)] {
        if h != 0 && unsafe { IsDialogMessageW(HWND(h as *mut c_void), msg).as_bool() } {
            return true;
        }
    }
    false
}

fn with_form<R>(hwnd: HWND, f: impl FnOnce(&mut Form) -> R) -> Option<R> {
    let raw = hwnd.0 as isize;
    if PAIR_HWND.with(Cell::get) == raw {
        with_pair(|d| f(&mut d.form))
    } else if MAIN_HWND.with(Cell::get) == raw {
        with_main(|d| f(&mut d.form))
    } else {
        None
    }
}

// ------------------------------------------------------------------ Pairing

const ID_DEVICE: i32 = 10;
const ID_HOST: i32 = 11;
const ID_CODE: i32 = 12;
const ID_STATUS: i32 = 13;

/// The device on the other side.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Peer {
    Mac,
    Tv,
}

impl Peer {
    fn text(self, mac: (&'static str, &'static str), tv: (&'static str, &'static str)) -> &'static str {
        let (en, ru) = if self == Peer::Mac { mac } else { tv };
        t(en, ru)
    }

    fn port(self) -> u16 {
        if self == Peer::Mac { DEFAULT_PORT } else { TV_PORT }
    }
}

struct PairDialog {
    form: Form,
    peer: Peer,
    host: HWND,
    code: HWND,
    items: Vec<Endpoint>,
    chosen: usize,
    /// Host, port, code.
    pair_with: Box<dyn Fn(String, u16, String)>,
    busy: bool,
}

pub fn pair_open() -> bool {
    PAIR_HWND.with(Cell::get) != 0
}

pub fn open_pair(peer: Peer, pair_with: Box<dyn Fn(String, u16, String)>, discovered: Vec<Endpoint>, pending: Option<Endpoint>) {
    let existing = PAIR_HWND.with(Cell::get);
    if existing != 0 {
        if with_pair(|d| d.peer == peer).unwrap_or(true) {
            show(HWND(existing as *mut c_void), HWND::default());
            return;
        }
        close_pair(); // it asks about the other kind of device
    }
    let title = peer.text(("Connect a Mac", "Подключение Mac"), ("Connect a TV", "Подключение телевизора"));
    let Some(mut f) = Form::new(title, 440.0, 440.0, Some(wndproc)) else { return };
    let hint = peer.text(
        ("In Cyclop on your Mac press Pair, then enter the code it shows.", "Нажмите «Связать» в Cyclop на Mac и введите код, который он покажет."),
        ("On the TV open DeskBeam and choose Connect a PC, then enter the code it shows.", "Откройте на телевизоре DeskBeam, выберите «Подключить компьютер» и введите код, который он покажет."),
    );
    f.label(0, 20.0, 12.0, 400.0, 24.0, title, Text::Title, palette::TEXT);
    f.label(0, 20.0, 42.0, 400.0, 36.0, hint, Text::Note, palette::MUTED);
    f.card(16.0, 88.0, 408.0, 248.0);
    f.label(0, 32.0, 102.0, 376.0, 16.0, t("Code", "Код"), Text::Head, palette::MUTED);
    // Any case, spaces and dashes (typed or pasted) are accepted; secure::normalize_code checks the rest.
    let code = f.field(ID_CODE, 32.0, 124.0, 376.0, 56.0, "", "XXXX-XXXX-XXXX", ES_UPPERCASE | ES_CENTER, true);
    send(code, EM_LIMITTEXT, 32, 0);
    f.label(0, 32.0, 196.0, 376.0, 16.0, t("Device", "Устройство"), Text::Head, palette::MUTED);
    f.button(ID_DEVICE, Look::Select, "", 32.0, 218.0, 376.0, 32.0, palette::CARD);
    f.label(0, 32.0, 266.0, 376.0, 16.0, t("Or its address", "Или его адрес"), Text::Head, palette::MUTED);
    let host = f.field(ID_HOST, 32.0, 288.0, 376.0, 32.0, "", "192.168.1.42", 0, false);
    f.label(ID_STATUS, 20.0, 346.0, 400.0, 34.0, "", Text::Note, palette::MUTED);
    f.button(ID_CANCEL, Look::Surface, t("Close", "Закрыть"), 176.0, 384.0, 120.0, 40.0, palette::BG);
    f.button(ID_OK, Look::Primary, t("Connect", "Подключить"), 304.0, 384.0, 120.0, 40.0, palette::BG);

    let hwnd = f.hwnd;
    let mut d = PairDialog { form: f, peer, host, code, items: Vec::new(), chosen: 0, pair_with, busy: false };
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
        let selected = prefer.map(Endpoint::key).or_else(|| self.items.get(self.chosen).map(Endpoint::key));
        if let Some(p) = prefer {
            if !list.iter().any(|e| e.key() == p.key()) {
                list.insert(0, p.clone());
            }
        }
        self.items = list;
        self.choose(selected.and_then(|k| self.items.iter().position(|e| e.key() == k)).unwrap_or(0));
    }

    fn choose(&mut self, i: usize) {
        self.chosen = i;
        let text = match self.items.get(i) {
            Some(e) => e.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| e.label()),
            None => self.peer.text(("Looking for Macs on this network…", "Ищу Mac в этой сети…"), ("Looking for TVs with DeskBeam open…", "Ищу телевизоры с открытым DeskBeam…")).to_string(),
        };
        self.form.set_text(ID_DEVICE, &text);
        self.form.set_on(ID_DEVICE, self.items.is_empty());
        self.form.set_enabled(ID_DEVICE, !self.items.is_empty());
    }

    fn submit(&mut self) {
        if self.busy {
            return;
        }
        let Some(code) = secure::normalize_code(&text_of(self.code)) else {
            self.status(t("Enter all 12 characters of the code, like K7QM-2XWP-D4NR.", "Введите все 12 знаков кода, например K7QM-2XWP-D4NR."), palette::DANGER);
            return;
        };
        let manual = text_of(self.host);
        let target = if !manual.trim().is_empty() {
            match parse_host_port(&manual) {
                // The parser fills in the Mac's port when none was typed.
                Some((h, p)) => Endpoint::new(&h, if p == DEFAULT_PORT { self.peer.port() } else { p }, Source::Manual),
                None => {
                    self.status(t("This address does not look right. Example: 192.168.1.42", "Адрес записан неверно. Пример: 192.168.1.42"), palette::DANGER);
                    return;
                }
            }
        } else {
            match self.items.get(self.chosen) {
                Some(e) => e.clone(),
                None => {
                    let text = self.peer.text(
                        ("No Mac found yet. Wait a moment or enter its address.", "Mac пока не найден. Подождите немного или введите его адрес."),
                        ("No TV found yet. Open DeskBeam on it or enter its address.", "Телевизор пока не найден. Откройте на нём DeskBeam или введите его адрес."),
                    );
                    self.status(text, palette::DANGER);
                    return;
                }
            }
        };
        self.busy = true;
        self.form.set_enabled(ID_OK, false);
        self.status(t("Connecting…", "Подключаюсь…"), palette::MUTED);
        (self.pair_with)(target.host, target.port, code);
    }
}

pub fn pair_update_list(peer: Peer, list: Vec<Endpoint>) {
    with_pair(|d| {
        if d.peer == peer {
            d.set_items(list, None);
        }
    });
}

pub fn pair_pending(endpoint: &Endpoint) {
    with_pair(|d| {
        if d.peer == Peer::Mac {
            let list = d.items.clone();
            d.set_items(list, Some(endpoint));
        }
    });
}

pub fn pair_result(ok: bool, message: &str) {
    with_pair(|d| {
        d.busy = false;
        d.form.set_enabled(ID_OK, true);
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

// ------------------------------------------------------------------ The main window

const ID_PAGE: i32 = 20; // + Page
const ID_ADD: i32 = 23;
const ID_HERO: i32 = 24;
const ID_NUMBER: i32 = 25;
const ID_NUMBER_TITLE: i32 = 26;
const ID_NUMBER_SUB: i32 = 27;
const ID_TITLE: i32 = 28;
const ID_SUB: i32 = 29;
const ID_PRESET: i32 = 30; // + index in PRESETS
const ID_TV_MONITOR: i32 = 40;
const ID_HEIGHT: i32 = 41; // + index in Picture::HEIGHTS
const ID_HEIGHT_HINT: i32 = 44;
const ID_MBPS: i32 = 45;
const ID_MBPS_VALUE: i32 = 46;
const ID_FINE: i32 = 47; // quick, fine
const ID_SOUND: i32 = 50; // TV, PC, both
const ID_HOTKEY: i32 = 53;
const ID_HOTKEY_HINT: i32 = 54;
const ID_STATS: i32 = 55;
const ID_MONITOR: i32 = 60;
const ID_FULLSCREEN: i32 = 61;
const ID_FILL: i32 = 62;
const ID_SWAP: i32 = 63;
const ID_CLIPBOARD: i32 = 64;
const ID_OPEN_PC: i32 = 65;
const ID_MANUAL: i32 = 66;
const ID_MANUAL_HINT: i32 = 67;
const ID_AUTOSTART: i32 = 70;
const ID_AUTOUPDATE: i32 = 71;
const ID_LANGUAGE: i32 = 72;
const ID_LOG: i32 = 73;
const ID_CONNECT: i32 = 74;
const ID_FORGET: i32 = 100; // + index of the device

const PRESETS: [Picture; 3] = [Picture::GAME, Picture::QUALITY, Picture::WEAK_WIFI];
const LANGUAGES: [&str; 3] = ["", "ru", "en"];

// The grid: 16 around, a column of 192 for the devices, cards of 472 whose text and controls keep 16 from their edges.
const WIDTH: f32 = 712.0;
const GAP: f32 = 12.0;
const TOP: f32 = 4.0;
const LEFT: f32 = 224.0;
const CARD_W: f32 = 472.0;
const IN_LEFT: f32 = LEFT + 16.0;
const IN_RIGHT: f32 = LEFT + CARD_W - 16.0;
const CONTROL_W: f32 = 224.0;
const HERO_H: f32 = 96.0;
const PRESET_H: f32 = 72.0;
const ROW_H: f32 = 52.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Tv,
    Mac,
    App,
}

const PAGES: [(Page, char); 3] = [(Page::Tv, '\u{E7F4}'), (Page::Mac, '\u{E7F8}'), (Page::App, '\u{E9E9}')];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Unknown,
    Checking,
    Latest,
    /// Its version.
    Available(String),
    Downloading,
}

/// What the window tells about, apart from the settings.
#[derive(Clone)]
pub struct View {
    pub status: Status,
    pub tv: tv::State,
    /// Ids of the TVs that have DeskBeam open.
    pub tvs_open: Vec<String>,
    pub live: Option<tv::Live>,
    pub update: Update,
    /// Another program has the shortcut that was to be ours.
    pub hotkey_taken: bool,
}

struct Main {
    form: Form,
    store: Arc<Store>,
    page: Page,
    view: View,
    monitors: Vec<Monitor>,
    slider: HWND,
    manual: HWND,
}

fn with_main<R>(f: impl FnOnce(&mut Main) -> R) -> Option<R> {
    MAIN.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

pub fn open_main(store: Arc<Store>, view: View) {
    let existing = MAIN_HWND.with(Cell::get);
    if existing != 0 {
        show(HWND(existing as *mut c_void), HWND::default());
        return;
    }
    let cfg = store.get();
    let page = if cfg.paired_tvs.is_empty() && !cfg.paired_macs.is_empty() { Page::Mac } else { Page::Tv };
    let Some(form) = Form::new("DeskBeam", WIDTH, height(cfg.paired_tvs.len(), cfg.paired_macs.len()), Some(wndproc)) else { return };
    let hwnd = form.hwnd;
    let d = Main { form, store, page, view, monitors: Vec::new(), slider: HWND::default(), manual: HWND::default() };
    MAIN_HWND.with(|c| c.set(hwnd.0 as isize));
    MAIN.with(|s| *s.borrow_mut() = Some(d));
    let focus = with_main(|d| {
        d.layout();
        d.form.find(ID_HERO)
    });
    show(hwnd, focus.unwrap_or_default());
}

/// The app has news, or a setting was changed outside of the window.
pub fn refresh(view: View) {
    with_main(|d| {
        d.view = view;
        d.sync();
    });
}

/// Devices were added or forgotten, or the language changed.
pub fn rebuild() {
    // Not now: a control of this window may have asked for it.
    ui::defer(|| {
        with_main(Main::layout);
    });
}

/// The update check was asked for here: its answer belongs here too.
pub fn shows_updates() -> bool {
    with_main(|d| d.page == Page::App && unsafe { !IsIconic(d.form.hwnd).as_bool() }).unwrap_or(false)
}

fn close_main() {
    with_main(|d| {
        d.commit_address();
        d.stop_recording(None);
    });
    MAIN_HWND.with(|c| c.set(0));
    drop(MAIN.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.take())));
}

fn group_height(rows: usize) -> f32 {
    36.0 + ROW_H * rows as f32 + 4.0
}

/// Of the window: the same on every page, for the longest of them.
fn height(tvs: usize, macs: usize) -> f32 {
    let tv = PRESET_H + group_height(4) + group_height(3) + group_height(tvs.max(1)) + 4.0 * GAP;
    let mac = group_height(3) * 2.0 + group_height(macs.max(1) + 1) + 3.0 * GAP;
    TOP + HERO_H + tv.max(mac) + 16.0
}

fn monitor_name(i: usize, m: &Monitor) -> String {
    let (w, h, n) = (m.width, m.height, i + 1);
    if m.primary {
        tf!("Main, {w} × {h}", "Главный, {w} × {h}")
    } else {
        tf!("Screen {n}, {w} × {h}", "Экран {n}, {w} × {h}")
    }
}

fn hotkey_text(s: &str) -> String {
    s.replace('+', " + ")
}

impl Main {
    // Building a page

    /// A card with a heading; returns where its first row starts.
    fn group(&mut self, y: f32, title: &str, rows: usize) -> f32 {
        self.form.card(LEFT, y, CARD_W, group_height(rows));
        self.form.label(0, IN_LEFT, y + 14.0, 300.0, 16.0, title, Text::Head, palette::MUTED);
        y + 36.0
    }

    /// The text of row `i`; returns the row's own y. `room` is what the control leaves.
    fn row(&mut self, first: f32, i: usize, title: &str, hint_id: i32, hint: &str, room: f32) -> f32 {
        let y = first + ROW_H * i as f32;
        if i > 0 {
            self.form.line(IN_LEFT, y, CARD_W - 32.0);
        }
        self.form.label(0, IN_LEFT, y + 8.0, room, 20.0, title, Text::Body, palette::TEXT);
        self.form.label(hint_id, IN_LEFT, y + 28.0, room, 16.0, hint, Text::Small, palette::MUTED);
        y
    }

    const BESIDE_CONTROL: f32 = CARD_W - 32.0 - CONTROL_W - 8.0;

    fn row_switch(&mut self, first: f32, i: usize, id: i32, title: &str, hint: &str) {
        let y = self.row(first, i, title, 0, hint, 380.0);
        self.form.button(id, Look::Switch, title, IN_RIGHT - 44.0, y + 11.0, 48.0, 30.0, palette::CARD);
    }

    fn row_select(&mut self, first: f32, i: usize, id: i32, title: &str, hint: &str) {
        let y = self.row(first, i, title, 0, hint, Self::BESIDE_CONTROL);
        self.form.button(id, Look::Select, "", IN_RIGHT - CONTROL_W, y + 10.0, CONTROL_W, 32.0, palette::CARD);
    }

    fn row_segments(&mut self, first: f32, i: usize, id: i32, title: &str, hint_id: i32, hint: &str, names: &[&str]) {
        let y = self.row(first, i, title, hint_id, hint, Self::BESIDE_CONTROL);
        self.form.segments(id, names, IN_RIGHT - CONTROL_W, y + 10.0, CONTROL_W);
    }

    fn row_button(&mut self, first: f32, i: usize, id: i32, title: &str, hint: &str, text: &str) {
        let y = self.row(first, i, title, 0, hint, 310.0);
        self.form.button(id, Look::Surface, text, IN_RIGHT - 112.0, y + 10.0, 112.0, 32.0, palette::CARD);
    }

    fn layout(&mut self) {
        self.commit_address();
        self.stop_recording(None);
        let cfg = self.store.get();
        let focus = unsafe { GetDlgCtrlID(GetFocus()) };
        self.monitors = display::monitors();
        (self.manual, self.slider) = (HWND::default(), HWND::default());
        let h = height(cfg.paired_tvs.len(), cfg.paired_macs.len());
        self.form.rebuild(h);

        for (i, (_, icon)) in PAGES.into_iter().enumerate() {
            self.form.button(ID_PAGE + i as i32, Look::Tile(icon), "", 16.0, TOP + 72.0 * i as f32, 192.0, 64.0, palette::BG);
        }
        self.form.button(ID_ADD, Look::Ghost, t("+ Add a device", "+ Добавить устройство"), 16.0, h - 56.0, 192.0, 40.0, palette::BG);

        self.form.card(LEFT, TOP, CARD_W, HERO_H);
        let number = self.form.width("60", Text::Huge).ceil() + 16.0;
        self.form.label(ID_NUMBER, IN_LEFT, TOP + 18.0, number, 60.0, "", Text::Huge, palette::TEXT);
        self.form.label(ID_NUMBER_TITLE, IN_LEFT + number, TOP + 29.0, 210.0, 20.0, "", Text::Strong, palette::TEXT);
        self.form.label(ID_NUMBER_SUB, IN_LEFT + number, TOP + 50.0, 210.0, 16.0, "", Text::Small, palette::MUTED);
        self.form.label(ID_TITLE, IN_LEFT, TOP + 25.0, 284.0, 24.0, "", Text::Title, palette::TEXT);
        self.form.label(ID_SUB, IN_LEFT, TOP + 52.0, 284.0, 16.0, "", Text::Small, palette::MUTED);
        self.form.button(ID_HERO, Look::Primary, "", IN_RIGHT - 144.0, TOP + 28.0, 144.0, 40.0, palette::CARD);

        let y = TOP + HERO_H + GAP;
        match self.page {
            Page::Tv => self.layout_tv(y),
            Page::Mac => self.layout_mac(y),
            Page::App => self.layout_app(y),
        }
        self.sync();
        self.form.rebuilt();
        let focus = self.form.find(focus);
        if !focus.0.is_null() {
            unsafe {
                let _ = SetFocus(focus);
            }
        }
    }

    fn layout_tv(&mut self, y: f32) {
        let names = [
            (t("Game", "Игра"), t("Quick response", "Быстрый отклик")),
            (t("Quality", "Качество"), t("Sharp picture", "Чёткая картинка")),
            (t("Weak Wi-Fi", "Слабый Wi-Fi"), t("Fewer hitches", "Меньше рывков")),
        ];
        let w = (CARD_W - 16.0) / 3.0;
        for (i, (name, about)) in names.into_iter().enumerate() {
            let id = ID_PRESET + i as i32;
            self.form.button(id, Look::Choice, name, LEFT + (w + 8.0) * i as f32, y, w, PRESET_H, palette::BG);
            self.form.set_sub(id, about, false);
        }

        let y = y + PRESET_H + GAP;
        let r = self.group(y, t("Picture", "Картинка"), 4);
        self.row_select(r, 0, ID_TV_MONITOR, t("Screen", "Экран"), t("What the TV shows", "Что видно на телевизоре"));
        self.row_segments(r, 1, ID_HEIGHT, t("Resolution", "Разрешение"), ID_HEIGHT_HINT, "", &["1080p", "1440p", "4K"]);
        let title = t("Data rate", "Скорость передачи");
        let at = self.row(r, 2, title, 0, t("More is sharper", "Чем больше, тем чётче"), Self::BESIDE_CONTROL);
        let steps = (*Picture::MBPS.start() / 5) as u16..=(*Picture::MBPS.end() / 5) as u16;
        self.slider = self.form.slider(ID_MBPS, title, steps, (self.store.get().tv_picture.mbps / 5) as u16, IN_RIGHT - CONTROL_W - 8.0, at + 10.0, 152.0);
        self.form.label(ID_MBPS_VALUE, IN_RIGHT - 76.0, at + 16.0, 76.0, 20.0, "", Text::Value, palette::TEXT);
        self.row_segments(r, 3, ID_FINE, t("What matters more", "Что важнее"), 0, t("For games, response", "Для игр лучше отклик"), &[t("Response", "Отклик"), t("Sharpness", "Чёткость")]);

        let y = y + group_height(4) + GAP;
        let r = self.group(y, t("Sound and control", "Звук и управление"), 3);
        self.row_segments(r, 0, ID_SOUND, t("Sound plays", "Где играет звук"), 0, t("Can be changed any time", "Можно менять во время показа"), &[t("On TV", "На ТВ"), t("On PC", "На ПК"), t("Both", "Везде")]);
        let at = self.row(r, 1, t("Start and stop", "Начать и остановить"), ID_HOTKEY_HINT, "", Self::BESIDE_CONTROL);
        self.form.button(ID_HOTKEY, Look::Key, "", IN_RIGHT - CONTROL_W, at + 10.0, CONTROL_W, 32.0, palette::CARD);
        self.row_switch(r, 2, ID_STATS, t("Numbers over the picture", "Цифры поверх картинки"), t("Frames, data rate and decoding time", "Кадры, скорость и время обработки"));

        let tvs = self.store.get().paired_tvs;
        let y = y + group_height(3) + GAP;
        let r = self.group(y, t("Connection", "Подключение"), tvs.len().max(1));
        for (i, tv) in tvs.iter().enumerate() {
            self.row_button(r, i, ID_FORGET + i as i32, &tv.device_name, "Android TV", t("Forget", "Забыть"));
        }
        if tvs.is_empty() {
            self.row_button(r, 0, ID_CONNECT, t("No TV yet", "Телевизора пока нет"), t("DeskBeam has to be installed on it", "На нём должен быть установлен DeskBeam"), t("Connect", "Подключить"));
        }
    }

    fn layout_mac(&mut self, y: f32) {
        let r = self.group(y, t("The window with the Mac's screen", "Окно с экраном Mac"), 3);
        self.row_select(r, 0, ID_MONITOR, t("Screen", "Экран"), t("Where the window opens", "Где открывать окно"));
        self.row_switch(r, 1, ID_FULLSCREEN, t("Open in full screen", "Сразу на весь экран"), t("F11 switches to a normal window", "F11 возвращает обычное окно"));
        self.row_switch(r, 2, ID_FILL, t("No black bars", "Без чёрных полос"), t("Cuts a little off the edges", "Края картинки немного обрежутся"));

        let y = y + group_height(3) + GAP;
        let r = self.group(y, t("Control", "Управление"), 3);
        self.row_switch(r, 0, ID_SWAP, t("Ctrl works as Cmd", "Ctrl работает как Cmd"), t("Ctrl + C copies on the Mac too", "Ctrl + C копирует и на Mac"));
        self.row_switch(r, 1, ID_CLIPBOARD, t("Shared clipboard", "Общий буфер обмена"), t("Copy here, paste on the Mac", "Скопировали здесь, вставили на Mac"));
        self.row_switch(r, 2, ID_OPEN_PC, t("Access to this computer", "Доступ к этому компьютеру"), t("The Mac may see its screen and control it", "Mac может видеть экран и управлять"));

        let macs = self.store.get().paired_macs;
        let y = y + group_height(3) + GAP;
        let r = self.group(y, t("Connection", "Подключение"), macs.len().max(1) + 1);
        for (i, m) in macs.iter().enumerate() {
            let name = if m.device_name.is_empty() { &m.device_id } else { &m.device_name };
            let address = m.last_endpoint().map(|(h, _)| h).unwrap_or_default();
            self.row_button(r, i, ID_FORGET + i as i32, name, &address, t("Forget", "Забыть"));
        }
        if macs.is_empty() {
            self.row_button(r, 0, ID_CONNECT, t("No Mac yet", "Mac пока нет"), t("It needs Cyclop", "На нём нужен Cyclop"), t("Connect", "Подключить"));
        }
        let at = self.row(r, macs.len().max(1), t("Address", "Адрес вручную"), ID_MANUAL_HINT, "", Self::BESIDE_CONTROL);
        let now = self.store.get().manual_host.unwrap_or_default();
        self.manual = self.form.field(ID_MANUAL, IN_RIGHT - CONTROL_W, at + 10.0, CONTROL_W, 32.0, &now, "192.168.1.42", 0, false);
        self.address_hint(true);
    }

    fn layout_app(&mut self, y: f32) {
        let r = self.group(y, t("Start", "Запуск"), 2);
        self.row_switch(r, 0, ID_AUTOSTART, t("Start with Windows", "Запускать вместе с Windows"), t("Waits quietly next to the clock", "Тихо ждёт в области у часов"));
        self.row_switch(r, 1, ID_AUTOUPDATE, t("Look for updates", "Искать обновления"), t("Asks before it installs one", "Перед установкой спросит"));
        let y = y + group_height(2) + GAP;
        let r = self.group(y, t("Application", "Программа"), 2);
        self.row_select(r, 0, ID_LANGUAGE, t("Language", "Язык"), t("Changes at once", "Меняется сразу"));
        self.row_button(r, 1, ID_LOG, t("Log", "Журнал работы"), t("Helps when something does not work", "Пригодится, если что-то сломалось"), t("Open", "Открыть"));
    }

    // What the controls show

    /// Everything that can change, from the settings and the app's state.
    fn sync(&mut self) {
        let cfg = self.store.get();
        let idle_tv = match (&self.view.tv, cfg.paired_tvs.is_empty()) {
            (tv::State::Sharing(_), _) => t("Showing the screen", "Идёт показ"),
            (tv::State::Waiting(_), _) => t("Waiting for the TV", "Жду телевизор"),
            (_, true) => t("Not connected", "Не подключён"),
            _ if self.tv_open() => t("Ready", "Готов"),
            _ => t("App is closed", "Приложение закрыто"),
        };
        let tv_name = match &self.view.tv {
            tv::State::Sharing(name) | tv::State::Waiting(name) => name.clone(),
            tv::State::Off => cfg.paired_tvs.last().map(|t| t.device_name.clone()).unwrap_or_else(|| t("TV", "Телевизор").into()),
        };
        let mac_name = match cfg.paired_macs.as_slice() {
            [one] if !one.device_name.is_empty() => one.device_name.clone(),
            _ => "Mac".into(),
        };
        let (mac_state, mac_live) = match self.view.status {
            Status::Connected => (t("Connected", "Подключён"), true),
            Status::Streaming => (t("Its screen is here", "Экран показан здесь"), true),
            Status::Hosting => (t("Controls this PC", "Управляет этим ПК"), true),
            Status::PairingRequired => (t("Needs a code", "Нужен код"), false),
            Status::Outdated => (t("Update Cyclop", "Обновите Cyclop"), false),
            _ if cfg.paired_macs.is_empty() => (t("Not connected", "Не подключён"), false),
            // It tries again and again: two words taking turns would only flicker.
            Status::Connecting | Status::Searching => (t("Not on the network", "Не в сети"), false),
        };
        let tiles = [
            (tv_name, idle_tv, matches!(self.view.tv, tv::State::Sharing(_))),
            (mac_name, mac_state, mac_live),
            (t("Application", "Программа").to_string(), t("Language, updates", "Язык, обновления"), false),
        ];
        for (i, (name, state, live)) in tiles.into_iter().enumerate() {
            let id = ID_PAGE + i as i32;
            self.form.set_text(id, &name);
            self.form.set_sub(id, state, live);
            self.form.set_on(id, PAGES[i].0 == self.page);
        }
        match self.page {
            Page::Tv => self.sync_tv(&cfg),
            Page::Mac => self.sync_mac(&cfg),
            Page::App => self.sync_app(&cfg),
        }
    }

    fn tv_open(&self) -> bool {
        self.store.get().paired_tvs.iter().any(|t| self.view.tvs_open.iter().any(|id| id.eq_ignore_ascii_case(&t.device_id)))
    }

    /// `button`: its text, and whether it is what one would press here.
    fn hero(&mut self, number: Option<(u32, &str)>, title: &str, sub: &str, button: Option<(&str, bool)>) {
        let (big, big_title, big_sub, title, sub) = match number {
            Some((n, about)) => (n.to_string(), title, about, "", ""),
            None => (String::new(), "", "", title, sub),
        };
        self.form.set_label(ID_NUMBER, &big, palette::TEXT);
        self.form.set_label(ID_NUMBER_TITLE, big_title, palette::TEXT);
        self.form.set_label(ID_NUMBER_SUB, big_sub, palette::MUTED);
        self.form.set_label(ID_TITLE, title, palette::TEXT);
        self.form.set_label(ID_SUB, sub, palette::MUTED);
        if let Some((text, primary)) = button {
            self.form.set_text(ID_HERO, text);
            self.form.set_look(ID_HERO, if primary { Look::Primary } else { Look::Surface });
        }
        self.form.set_visible(ID_HERO, button.is_some());
    }

    /// The monitor that goes to the TV, as the host picks it.
    fn tv_monitor(&self, cfg: &deskbeam_core::config::Config) -> usize {
        let named = cfg.tv_monitor.as_deref().and_then(|d| self.monitors.iter().position(|m| m.device.eq_ignore_ascii_case(d)));
        named.or_else(|| self.monitors.iter().position(|m| m.primary)).unwrap_or(0)
    }

    fn sync_tv(&mut self, cfg: &deskbeam_core::config::Config) {
        let keys = hotkey_text(&cfg.tv_hotkey);
        match (self.view.tv.clone(), self.view.live) {
            (tv::State::Sharing(_), Some(live)) => {
                let (w, h) = live.size;
                let size = if w * 9 == h * 16 { format!("{h}p") } else { format!("{w} × {h}") };
                let mbps = live.mbps.round() as u32;
                let about = if live.fps < 10 {
                    t("Almost nothing moves on the screen", "На экране почти ничего не меняется").to_string()
                } else {
                    tf!("{size}, {mbps} Mbit/s", "{size}, {mbps} Мбит/с")
                };
                self.hero(Some((live.fps, &about)), t("frames a second", "кадров в секунду"), "", Some((t("Stop", "Остановить"), false)));
            }
            (tv::State::Sharing(name), None) => {
                self.hero(None, t("Showing the screen", "Идёт показ"), &name, Some((t("Stop", "Остановить"), false)));
            }
            (tv::State::Waiting(name), _) => {
                let sub = tf!("Open DeskBeam on {name}", "Откройте DeskBeam на {name}");
                self.hero(None, t("Waiting for the TV", "Жду телевизор"), &sub, Some((t("Cancel", "Отменить"), false)));
            }
            (tv::State::Off, _) if cfg.paired_tvs.is_empty() => {
                let sub = t("The PC's screen and sound, over Wi-Fi", "Экран и звук этого ПК по Wi-Fi");
                self.hero(None, t("Show the PC on a TV", "Показ на телевизоре"), sub, Some((t("Connect", "Подключить"), true)));
            }
            (tv::State::Off, _) => {
                let (title, sub) = if self.tv_open() {
                    (t("Ready", "Готов к показу"), tf!("Press the button or {keys}", "Нажмите кнопку или {keys}"))
                } else {
                    (t("Open DeskBeam on the TV", "Откройте DeskBeam на ТВ"), t("You can start now: the TV joins by itself", "Можно начать и сейчас, ТВ подключится сам").to_string())
                };
                self.hero(None, title, &sub, Some((t("Start", "Начать показ"), true)));
            }
        }

        let monitor = self.tv_monitor(cfg);
        let lines = self.monitors.get(monitor).map(|m| m.height).unwrap_or(1080);
        let now = cfg.tv_picture.on(lines);
        for (i, p) in PRESETS.into_iter().enumerate() {
            self.form.set_on(ID_PRESET + i as i32, p.on(lines) == now);
        }
        let name = self.monitors.get(monitor).map(|m| monitor_name(monitor, m)).unwrap_or_default();
        self.form.set_text(ID_TV_MONITOR, &name);
        let most = Picture { height: 2160, ..now }.on(lines).height;
        for (i, h) in Picture::HEIGHTS.into_iter().enumerate() {
            self.form.set_on(ID_HEIGHT + i as i32, h == now.height);
            self.form.set_enabled(ID_HEIGHT + i as i32, h <= most);
        }
        let hint = match most {
            2160 => t("How detailed the picture is", "Насколько подробная картинка"),
            1440 => t("4K needs a 4K screen", "4K доступно с экраном 4K"),
            _ => t("No more than the screen has", "Не больше, чем у экрана"),
        };
        self.form.set_label(ID_HEIGHT_HINT, hint, palette::MUTED);
        if slider_value(self.slider) as u32 != now.mbps / 5 {
            send(self.slider, windows::Win32::UI::Controls::TBM_SETPOS, 1, (now.mbps / 5) as isize);
        }
        self.show_mbps(now.mbps);
        self.form.set_on(ID_FINE, !now.fine);
        self.form.set_on(ID_FINE + 1, now.fine);
        let sound = if !cfg.tv_sound { 1 } else if cfg.tv_mute_pc { 0 } else { 2 };
        for i in 0..3 {
            self.form.set_on(ID_SOUND + i, i == sound);
        }
        if !RECORDING.with(Cell::get) {
            self.form.set_text(ID_HOTKEY, &keys);
            self.form.set_sub(ID_HOTKEY, t("Change", "Изменить"), false);
            self.form.set_on(ID_HOTKEY, false);
            if self.view.hotkey_taken {
                self.form.set_label(ID_HOTKEY_HINT, t("Another program uses these keys", "Эти клавиши заняты"), palette::DANGER);
            } else {
                self.form.set_label(ID_HOTKEY_HINT, t("Works inside a game too", "Работает и внутри игры"), palette::MUTED);
            }
        }
        self.form.set_on(ID_STATS, cfg.tv_stats);
    }

    fn show_mbps(&mut self, mbps: u32) {
        self.form.set_label(ID_MBPS_VALUE, &tf!("{mbps} Mbit/s", "{mbps} Мбит/с"), palette::TEXT);
    }

    fn sync_mac(&mut self, cfg: &deskbeam_core::config::Config) {
        let connect = Some((t("Connect", "Подключить"), true));
        let (title, sub, button) = match self.view.status {
            Status::Connected => (t("Connected", "Подключён"), t("Its screen is started in Cyclop on the Mac", "Показ экрана включается на Mac, в Cyclop"), None),
            Status::Streaming => (t("The Mac's screen is here", "Экран Mac показан здесь"), t("Ctrl + Alt + Q closes it", "Ctrl + Alt + Q закрывает его"), None),
            Status::Hosting => (t("The Mac controls this PC", "Mac управляет этим ПК"), t("It sees the screen and hears the sound", "Он видит экран и слышит звук"), Some((t("End", "Завершить"), false))),
            Status::Outdated => (t("Update Cyclop on the Mac", "Обновите Cyclop на Mac"), t("This DeskBeam does not work with the old one", "Со старой версией DeskBeam не работает"), None),
            Status::PairingRequired => (t("A Mac is nearby", "Mac рядом"), t("Press Pair in Cyclop and enter its code", "Нажмите «Связать» в Cyclop и введите код"), connect),
            _ if cfg.paired_macs.is_empty() => (t("The Mac's screen on this PC", "Экран Mac на этом ПК"), t("And this PC on the Mac. Needs Cyclop there", "И этот ПК на Mac. На нём нужен Cyclop"), connect),
            Status::Connecting | Status::Searching => (t("Looking for the Mac", "Ищу Mac"), t("It has to be on, with Cyclop running", "Он должен быть включён, а Cyclop запущен"), None),
        };
        self.hero(None, title, sub, button);
        let device = cfg.preferred_monitor.as_deref();
        let i = device.and_then(|d| self.monitors.iter().position(|m| m.device.eq_ignore_ascii_case(d)));
        let i = i.or_else(|| self.monitors.iter().position(|m| m.primary)).unwrap_or(0);
        let name = self.monitors.get(i).map(|m| monitor_name(i, m)).unwrap_or_default();
        self.form.set_text(ID_MONITOR, &name);
        for (id, on) in [
            (ID_FULLSCREEN, cfg.start_fullscreen),
            (ID_FILL, cfg.fill_mode),
            (ID_SWAP, cfg.swap_ctrl_cmd),
            (ID_CLIPBOARD, cfg.sync_clipboard),
            (ID_OPEN_PC, cfg.allow_open_pc),
        ] {
            self.form.set_on(id, on);
        }
    }

    fn sync_app(&mut self, cfg: &deskbeam_core::config::Config) {
        let title = format!("DeskBeam {}", crate::VERSION);
        let check = (t("Check", "Проверить"), false);
        let (sub, button) = match &self.view.update {
            Update::Unknown => (t("Mac and TV without wires", "Mac и телевизор без проводов").to_string(), check),
            Update::Checking => (t("Looking for a newer version…", "Ищу новую версию…").to_string(), check),
            Update::Latest => (t("This is the latest version", "Установлена последняя версия").to_string(), check),
            Update::Available(v) => (tf!("Version {v} is out", "Вышла версия {v}"), (t("Update", "Обновить"), true)),
            Update::Downloading => (t("Downloading the new version…", "Загружаю новую версию…").to_string(), check),
        };
        self.hero(None, &title, &sub, Some(button));
        self.form.set_enabled(ID_HERO, !matches!(self.view.update, Update::Checking | Update::Downloading));
        self.form.set_on(ID_AUTOSTART, storage::autostart_enabled());
        self.form.set_on(ID_AUTOUPDATE, cfg.auto_update_check);
        let i = LANGUAGES.iter().position(|l| *l == cfg.language).unwrap_or(0);
        self.form.set_text(ID_LANGUAGE, language_names()[i]);
    }

    // What the controls do

    fn change(&mut self, event: UiEvent, f: impl FnOnce(&mut deskbeam_core::config::Config)) {
        self.store.update(f);
        ui::post(event);
        self.sync();
    }

    fn change_picture(&mut self, f: impl FnOnce(&mut Picture)) {
        self.change(UiEvent::TvSettings, |c| f(&mut c.tv_picture));
    }

    fn click(&mut self, id: i32) {
        const NOTHING: UiEvent = UiEvent::SettingsSaved { monitor_changed: false, connection_changed: false, host_changed: false };
        if id != ID_HOTKEY {
            self.stop_recording(None);
        }
        match id {
            ID_OK => self.commit_address(),
            _ if (ID_PAGE..ID_PAGE + 3).contains(&id) => {
                let page = PAGES[(id - ID_PAGE) as usize].0;
                if page != self.page {
                    ui::defer(move || {
                        with_main(|d| {
                            d.commit_address();
                            d.page = page;
                            d.layout();
                        });
                    });
                }
            }
            ID_HERO => ui::post(match (self.page, self.view.status) {
                (Page::Tv, _) => UiEvent::ToggleTv,
                (Page::Mac, Status::Hosting) => UiEvent::Menu(tray::CMD_STOP_HOST),
                (Page::Mac, _) => UiEvent::Menu(tray::CMD_PAIR),
                (Page::App, _) => UiEvent::CheckForUpdates { interactive: true },
            }),
            ID_CONNECT => ui::post(UiEvent::Menu(if self.page == Page::Tv { tray::CMD_TV_PAIR } else { tray::CMD_PAIR })),
            _ if (ID_PRESET..ID_PRESET + 3).contains(&id) => self.change_picture(|p| *p = PRESETS[(id - ID_PRESET) as usize]),
            _ if (ID_HEIGHT..ID_HEIGHT + 3).contains(&id) => self.change_picture(|p| p.height = Picture::HEIGHTS[(id - ID_HEIGHT) as usize]),
            ID_FINE => self.change_picture(|p| p.fine = false),
            _ if id == ID_FINE + 1 => self.change_picture(|p| p.fine = true),
            _ if (ID_SOUND..ID_SOUND + 3).contains(&id) => self.change(UiEvent::TvSettings, |c| {
                c.tv_sound = id != ID_SOUND + 1;
                c.tv_mute_pc = id == ID_SOUND;
            }),
            ID_STATS => self.change(UiEvent::TvSettings, |c| c.tv_stats = !c.tv_stats),
            ID_HOTKEY => self.start_recording(),
            ID_FULLSCREEN => self.change(NOTHING, |c| c.start_fullscreen = !c.start_fullscreen),
            ID_FILL => self.change(NOTHING, |c| c.fill_mode = !c.fill_mode),
            ID_SWAP => self.change(NOTHING, |c| c.swap_ctrl_cmd = !c.swap_ctrl_cmd),
            ID_CLIPBOARD => self.change(NOTHING, |c| c.sync_clipboard = !c.sync_clipboard),
            ID_OPEN_PC => {
                self.change(UiEvent::SettingsSaved { monitor_changed: false, connection_changed: false, host_changed: true }, |c| c.allow_open_pc = !c.allow_open_pc)
            }
            ID_AUTOSTART => {
                storage::set_autostart(!storage::autostart_enabled());
                self.sync();
            }
            ID_AUTOUPDATE => self.change(NOTHING, |c| c.auto_update_check = !c.auto_update_check),
            ID_LOG => {
                let path = HSTRING::from(storage::data_dir().join("deskbeam.log").as_os_str());
                ui::defer(move || unsafe {
                    ShellExecuteW(None, w!("open"), &path, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
                });
            }
            ID_ADD | ID_TV_MONITOR | ID_MONITOR | ID_LANGUAGE => self.open_menu(id),
            _ if id >= ID_FORGET => self.ask_to_forget((id - ID_FORGET) as usize),
            _ => {}
        }
    }

    /// The menu runs a message loop of its own: after this, outside the borrow.
    fn open_menu(&mut self, id: i32) {
        let cfg = self.store.get();
        self.monitors = display::monitors(); // one may have come or gone since
        let screens: Vec<String> = self.monitors.iter().enumerate().map(|(i, m)| monitor_name(i, m)).collect();
        let (items, chosen) = match id {
            ID_TV_MONITOR => (screens, Some(self.tv_monitor(&cfg))),
            ID_MONITOR => {
                let shown = self.monitors.iter().enumerate().position(|(i, m)| monitor_name(i, m) == self.form.text(ID_MONITOR));
                (screens, shown)
            }
            ID_LANGUAGE => (language_names().map(String::from).to_vec(), LANGUAGES.iter().position(|l| *l == cfg.language)),
            _ => (vec![t("TV", "Телевизор").to_string(), "Mac".to_string()], None),
        };
        let (owner, button) = (self.form.hwnd, self.form.find(id));
        ui::defer(move || {
            if let Some(i) = form::menu(owner, button, &items, chosen) {
                with_main(|d| d.picked(id, i));
            }
        });
    }

    fn picked(&mut self, id: i32, i: usize) {
        let device = self.monitors.get(i).filter(|m| !m.primary).map(|m| m.device.clone());
        match id {
            ID_TV_MONITOR => self.change(UiEvent::TvSettings, |c| c.tv_monitor = device),
            ID_MONITOR => {
                self.change(UiEvent::SettingsSaved { monitor_changed: true, connection_changed: false, host_changed: false }, |c| c.preferred_monitor = device)
            }
            ID_LANGUAGE => {
                self.store.update(|c| c.language = LANGUAGES[i].into());
                lang::set(LANGUAGES[i]);
                ui::post(UiEvent::DevicesChanged);
            }
            _ => ui::post(UiEvent::Menu(if i == 0 { tray::CMD_TV_PAIR } else { tray::CMD_PAIR })),
        }
    }

    fn ask_to_forget(&mut self, i: usize) {
        let cfg = self.store.get();
        let tv = self.page == Page::Tv;
        let Some(device) = (if tv { &cfg.paired_tvs } else { &cfg.paired_macs }).get(i).cloned() else { return };
        let (owner, store) = (self.form.hwnd, self.store.clone());
        ui::defer(move || {
            let (name, id) = (device.device_name, device.device_id);
            let text = tf!("Forget {name}?\n\nTo connect it again you will need a new code.", "Забыть {name}?\n\nЧтобы подключить снова, понадобится новый код.");
            if ui::message_box(Some(owner), &text, MB_ICONQUESTION | MB_YESNO | MB_DEFBUTTON2) != IDYES {
                return;
            }
            if tv {
                ui::post(UiEvent::ForgetTv(id)); // a share to it has to end first
            } else {
                store.update(|c| c.paired_macs.retain(|m| !m.device_id.eq_ignore_ascii_case(&id)));
                ui::post(UiEvent::SettingsSaved { monitor_changed: false, connection_changed: true, host_changed: false });
                ui::post(UiEvent::DevicesChanged);
            }
        });
    }

    fn slide(&mut self, done: bool) {
        let mbps = slider_value(self.slider) as u32 * 5;
        self.show_mbps(mbps);
        if done && mbps != self.store.get().tv_picture.mbps {
            self.change_picture(|p| p.mbps = mbps); // a new encoder each time: not while it is being dragged
        }
    }

    fn address_hint(&mut self, fine: bool) {
        self.form.set_wrong(self.manual, !fine);
        if fine {
            self.form.set_label(ID_MANUAL_HINT, t("If the Mac is not found by itself", "Если Mac не находится сам"), palette::MUTED);
        } else {
            self.form.set_label(ID_MANUAL_HINT, t("Example: 192.168.1.42", "Пример: 192.168.1.42"), palette::DANGER);
        }
    }

    /// Takes the typed address, unless it is none.
    fn commit_address(&mut self) {
        if self.manual.0.is_null() {
            return;
        }
        let text = text_of(self.manual).trim().to_string();
        let fine = text.is_empty() || parse_host_port(&text).is_some();
        self.address_hint(fine);
        let new = (!text.is_empty()).then_some(text);
        if fine && new != self.store.get().manual_host {
            self.store.update(|c| c.manual_host = new);
            ui::post(UiEvent::SettingsSaved { monitor_changed: false, connection_changed: true, host_changed: false });
        }
    }

    // A new shortcut

    fn start_recording(&mut self) {
        if RECORDING.with(|r| r.replace(true)) {
            self.stop_recording(None);
            return;
        }
        ui::post(UiEvent::HotkeyRecording);
        self.form.set_text(ID_HOTKEY, t("Press the keys…", "Нажмите клавиши…"));
        self.form.set_sub(ID_HOTKEY, "Esc", false);
        self.form.set_on(ID_HOTKEY, true);
        self.form.set_label(ID_HOTKEY_HINT, t("For example Ctrl + Alt + T", "Например, Ctrl + Alt + T"), palette::MUTED);
    }

    fn record(&mut self, vk: u32) {
        let held = |vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| unsafe { GetKeyState(vk.0 as i32) } < 0;
        if vk == VK_ESCAPE.0 as u32 {
            return self.stop_recording(None);
        }
        if [VK_CONTROL, VK_MENU, VK_SHIFT].iter().any(|k| k.0 as u32 == vk) {
            return; // the rest is still to come
        }
        let mods = [(VK_CONTROL, hotkey::CTRL), (VK_MENU, hotkey::ALT), (VK_SHIFT, hotkey::SHIFT)].into_iter().filter(|(k, _)| held(*k)).map(|(_, m)| m).sum();
        match Hotkey::new(mods, vk) {
            Some(keys) => self.stop_recording(Some(keys)),
            None => self.form.set_label(ID_HOTKEY_HINT, t("Ctrl or Alt with a letter, digit or F-key", "Ctrl или Alt и буква или цифра"), palette::DANGER),
        }
    }

    fn stop_recording(&mut self, keys: Option<Hotkey>) {
        if RECORDING.with(|r| r.replace(false)) {
            ui::post(UiEvent::HotkeyPicked(keys));
            if self.page == Page::Tv {
                self.sync();
            }
        }
    }
}

fn language_names() -> [&'static str; 3] {
    [t("As Windows", "Как в Windows"), "Русский", "English"]
}

// ------------------------------------------------------------------ window procedure (both windows)

pub unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let is_pair = PAIR_HWND.with(Cell::get) == hwnd.0 as isize;
    let is_main = MAIN_HWND.with(Cell::get) == hwnd.0 as isize;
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
        WM_NOTIFY => {
            let hdr = &*(lparam.0 as *const NMHDR);
            if hdr.code == NM_CUSTOMDRAW {
                let cd = &*(lparam.0 as *const NMCUSTOMDRAW);
                if cd.dwDrawStage == CDDS_PREPAINT && with_form(hwnd, |f| f.draw_slider(cd)).is_some() {
                    return LRESULT(CDRF_SKIPDEFAULT as isize);
                }
            }
            LRESULT(0)
        }
        WM_HSCROLL => {
            const TB_ENDTRACK: u16 = 8;
            with_main(|d| d.slide(ui::loword(wparam.0) == TB_ENDTRACK));
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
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
                if id == ID_MANUAL && code == EN_KILLFOCUS {
                    with_main(Main::commit_address);
                }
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
                    ID_DEVICE => {
                        let asked = with_pair(|d| (d.form.find(ID_DEVICE), d.items.iter().map(Endpoint::label).collect::<Vec<_>>(), d.chosen));
                        if let Some((button, items, chosen)) = asked {
                            ui::defer(move || {
                                if let Some(i) = form::menu(hwnd, button, &items, Some(chosen)) {
                                    with_pair(|d| d.choose(i.min(d.items.len().saturating_sub(1))));
                                }
                            });
                        }
                    }
                    _ => {}
                }
            } else if is_main {
                if id == ID_CANCEL {
                    close_main();
                } else {
                    with_main(|d| d.click(id));
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if is_main && ui::loword(wparam.0) == 0 {
                with_main(|d| d.stop_recording(None));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        // A monitor came, went or changed: the lists and the possible resolutions with it.
        WM_DISPLAYCHANGE => {
            if is_main {
                rebuild();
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
            } else if is_main {
                close_main();
            } else {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

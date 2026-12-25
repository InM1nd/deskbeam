//! The Mac's keyboard and mouse (Protocol §6.2.4) → `SendInput` on one thread for the whole session. Keys go
//! by scan code (layout-independent, like a physical keyboard), the mouse as absolute virtual-desktop positions on
//! the current monitor. Every key and button held down is tracked and released on `release_all`, at the end of the
//! session and on the way out of the process.

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use deskbeam_core::layout::Rect;
use deskbeam_core::pc::{self, Input, WheelAccumulator};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};

pub enum Cmd {
    Input(Input),
    ReleaseAll,
}

/// Keys (scan, extended) and buttons (left, middle, right) this process holds down.
type Held = (Vec<(u16, bool)>, [bool; 3]);

/// Global, so that [`release_all`] works from anywhere, including the shutdown path.
static HELD: Mutex<Held> = Mutex::new((Vec::new(), [false; 3]));

/// Pause has no single scan code that `SendInput` maps back to VK_PAUSE (it is E1 1D 45): it goes as a virtual key.
const PAUSE: (u16, bool) = (0x45, false);

fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    }
}

fn key(scan: u16, extended: bool, down: bool) -> INPUT {
    let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    let ki = if (scan, extended) == PAUSE {
        KEYBDINPUT { wVk: VK_PAUSE, wScan: 0, dwFlags: up, time: 0, dwExtraInfo: 0 }
    } else {
        let ext = if extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
        KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: scan, dwFlags: KEYEVENTF_SCANCODE | ext | up, time: 0, dwExtraInfo: 0 }
    };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    let mi = MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 };
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } }
}

fn button_flag(button: u8, down: bool) -> MOUSE_EVENT_FLAGS {
    match (button, down) {
        (0, true) => MOUSEEVENTF_LEFTDOWN,
        (0, false) => MOUSEEVENTF_LEFTUP,
        (1, true) => MOUSEEVENTF_MIDDLEDOWN,
        (1, false) => MOUSEEVENTF_MIDDLEUP,
        (_, true) => MOUSEEVENTF_RIGHTDOWN,
        (_, false) => MOUSEEVENTF_RIGHTUP,
    }
}

/// Releases everything held down. Safe to call at any time, any number of times.
pub fn release_all() {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let mut inputs: Vec<INPUT> = held.0.drain(..).map(|(s, e)| key(s, e, false)).collect();
    for (b, down) in held.1.iter_mut().enumerate() {
        if std::mem::take(down) {
            inputs.push(mouse(0, 0, 0, button_flag(b as u8, false)));
        }
    }
    send(&inputs);
}

fn virtual_desktop() -> Rect {
    unsafe {
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        Rect { left: x, top: y, right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
    }
}

fn move_to(x: f64, y: f64, monitor: Rect) -> INPUT {
    let (ax, ay) = pc::to_absolute(x, y, monitor, virtual_desktop());
    mouse(ax, ay, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)
}

/// Runs until the sender is dropped. `monitor`: the captured monitor in desktop coordinates (physical pixels),
/// updated by the video thread.
pub fn run(rx: Receiver<Cmd>, monitor: Arc<Mutex<Rect>>) {
    unsafe {
        // Keep the PC and its display awake for the session; a zero mouse move wakes a display that is off.
        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
    }
    send(&[mouse(0, 0, 0, MOUSEEVENTF_MOVE)]);
    let mut wheel = WheelAccumulator::default();
    while let Ok(cmd) = rx.recv() {
        let input = match cmd {
            Cmd::ReleaseAll => {
                release_all();
                continue;
            }
            Cmd::Input(i) => i,
        };
        let m = *monitor.lock().unwrap_or_else(|e| e.into_inner());
        match input {
            Input::Move { x, y } => send(&[move_to(x, y, m)]),
            Input::Button { down, button, at } => {
                let mut v: Vec<INPUT> = at.map(|(x, y)| move_to(x, y, m)).into_iter().collect();
                v.push(mouse(0, 0, 0, button_flag(button, down)));
                HELD.lock().unwrap_or_else(|e| e.into_inner()).1[button.min(2) as usize] = down;
                send(&v);
            }
            Input::Wheel { dx, dy, at } => {
                let (h, w) = wheel.take(dx, dy);
                let mut v: Vec<INPUT> = at.map(|(x, y)| move_to(x, y, m)).into_iter().collect();
                if w != 0 {
                    v.push(mouse(0, 0, w, MOUSEEVENTF_WHEEL));
                }
                if h != 0 {
                    v.push(mouse(0, 0, h, MOUSEEVENTF_HWHEEL));
                }
                send(&v);
            }
            Input::Key { down, scan, extended } => {
                {
                    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
                    held.0.retain(|k| *k != (scan, extended));
                    if down {
                        held.0.push((scan, extended));
                    }
                }
                send(&[key(scan, extended, down)]);
            }
        }
    }
    release_all();
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS);
    }
}

//! Notification-area icon (the DeskBeam artwork drawn in code with a status dot, one per connection state, at the
//! exact small-icon size of the current DPI), tooltip, balloons and the context menu.

use deskbeam_core::icon::{self, TrayState};
use windows::core::HSTRING;
use windows::Win32::Foundation::{BOOL, HWND, POINT, WPARAM, LPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics, PostMessageW, SetForegroundWindow, TrackPopupMenu, HICON,
    ICONINFO, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, SM_CXSMICON, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL,
};

use crate::lang::{t, tf};
use crate::tv;
use crate::ui::WM_TRAY;

pub const CMD_PAIR: u32 = 101;
pub const CMD_SETTINGS: u32 = 102;
pub const CMD_FILL: u32 = 103;
pub const CMD_UPDATES: u32 = 104;
pub const CMD_QUIT: u32 = 105;
pub const CMD_STOP_HOST: u32 = 106;
pub const CMD_TV: u32 = 107;
pub const CMD_TV_PAIR: u32 = 108;
pub const CMD_TV_SOUND: u32 = 109;

fn copy_wide(dst: &mut [u16], text: &str) {
    let w: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

/// Premultiplied ARGB icon via CreateIconIndirect, rendered at the system small-icon size (16 px at 100 %,
/// 24 px at 150 %, ...) so the shell never rescales it.
fn make_icon(state: TrayState) -> HICON {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
    let pixels = icon::render(state, size as u32);
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(HDC::default(), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else { return HICON::default() };
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
        let mask_bits = vec![0u8; ((size + 15) / 16 * 2 * size) as usize]; // all-zero AND mask (WORD-aligned rows): alpha decides
        let mask = CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr() as *const _));
        let info = ICONINFO { fIcon: BOOL(1), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color);
        let _ = DeleteObject(mask);
        icon
    }
}

pub struct Tray {
    hwnd: HWND,
    icons: [HICON; 3],
    state: TrayState,
    tip: String,
}

fn index(s: TrayState) -> usize {
    match s {
        TrayState::Disconnected => 0,
        TrayState::Connected => 1,
        TrayState::Streaming => 2,
    }
}

impl Tray {
    pub fn new(hwnd: HWND) -> Tray {
        let icons = [make_icon(TrayState::Disconnected), make_icon(TrayState::Connected), make_icon(TrayState::Streaming)];
        let tray = Tray { hwnd, icons, state: TrayState::Disconnected, tip: "DeskBeam".into() };
        tray.add();
        tray
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icons[index(self.state)],
            ..Default::default()
        };
        copy_wide(&mut d.szTip, &self.tip);
        d
    }

    /// Also called when Explorer restarts (TaskbarCreated).
    pub fn add(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &self.data());
        }
    }

    pub fn update(&mut self, state: TrayState, tip: &str) {
        self.state = state;
        self.tip = format!("DeskBeam — {tip}");
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &self.data());
        }
    }

    pub fn balloon(&self, title: &str, text: &str, quiet: bool) {
        let mut d = self.data();
        d.uFlags |= NIF_INFO;
        d.dwInfoFlags = if quiet { NIIF_INFO | NIIF_NOSOUND } else { NIIF_INFO };
        copy_wide(&mut d.szInfoTitle, title);
        copy_wide(&mut d.szInfo, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    pub fn remove(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
        for i in self.icons {
            unsafe {
                let _ = DestroyIcon(i);
            }
        }
    }
}

/// Shows the context menu at the cursor and returns the chosen command (0 = dismissed). Modal: call it
/// outside every state borrow. `hosting`: a Mac controls this PC, offer to stop that first. `tv`: the state and whether
/// the sound goes along, once a TV is paired.
pub fn show_menu(hwnd: HWND, status: &str, fill: bool, hosting: bool, tv: Option<(&tv::State, bool)>, hotkey: &str) -> u32 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 1, &HSTRING::from(status));
        if hosting {
            let _ = AppendMenuW(menu, MF_STRING, CMD_STOP_HOST as usize, &HSTRING::from(t("Stop remote session", "Завершить доступ с Mac")));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let item = |id: u32, checked: bool, text: &str| {
            let _ = AppendMenuW(menu, if checked { MF_STRING | MF_CHECKED } else { MF_STRING }, id as usize, &HSTRING::from(text));
        };
        match tv {
            None => item(CMD_TV_PAIR, false, t("Show the screen on a TV…", "Показать экран на телевизоре…")),
            Some((state, sound)) => {
                item(CMD_TV, false, &match state {
                    tv::State::Off => format!("{}\t{hotkey}", t("Show the screen on the TV", "Показать экран на телевизоре")),
                    tv::State::Waiting(name) => tf!("Cancel: waiting for {name}…\t{hotkey}", "Отменить: жду {name}…\t{hotkey}"),
                    tv::State::Sharing(name) => tf!("Stop showing on {name}\t{hotkey}", "Остановить показ на {name}\t{hotkey}"),
                });
                item(CMD_TV_SOUND, sound, t("Sound on the TV", "Звук на телевизоре"));
                item(CMD_TV_PAIR, false, t("Connect another TV…", "Подключить другой телевизор…"));
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_PAIR as usize, &HSTRING::from(t("Connect a Mac…", "Подключить Mac…")));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS as usize, &HSTRING::from(t("Open DeskBeam", "Открыть DeskBeam")));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let fill_flags = if fill { MF_STRING | MF_CHECKED } else { MF_STRING };
        let _ = AppendMenuW(menu, fill_flags, CMD_FILL as usize, &HSTRING::from(t("Mac picture without black bars\tCtrl+Alt+F", "Экран Mac без чёрных полос\tCtrl+Alt+F")));
        let _ = AppendMenuW(menu, MF_STRING, CMD_UPDATES as usize, &HSTRING::from(t("Check for updates…", "Проверить обновления…")));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, &HSTRING::from(t("Quit DeskBeam", "Закрыть DeskBeam")));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd); // otherwise the menu doesn't close when clicking elsewhere
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None);
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0 as u32
    }
}

//! Monitors in true physical pixels (the process is PerMonitorV2 DPI aware).

use std::mem::size_of;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW, ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

#[derive(Clone, Debug)]
pub struct Monitor {
    /// `\\.\DISPLAYn`
    pub device: String,
    /// Desktop rectangle in physical pixels (for window placement).
    pub rect: RECT,
    /// Current display mode (physical resolution reported to the Mac).
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub dpi: u32,
}

impl Monitor {
    pub fn scale(&self) -> f64 {
        self.dpi as f64 / 96.0
    }

    pub fn label(&self, index: usize) -> String {
        let name = self.device.trim_start_matches("\\\\.\\");
        let primary = if self.primary { " (primary)" } else { "" };
        format!("{}. {name} — {}×{} @ {}%{primary}", index + 1, self.width, self.height, (self.scale() * 100.0).round())
    }
}

unsafe extern "system" fn enum_proc(hmon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<Monitor>);
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
        let device = String::from_utf16_lossy(&mi.szDevice[..len]);
        let r = mi.monitorInfo.rcMonitor;
        let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        let (width, height) = if EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            (dm.dmPelsWidth, dm.dmPelsHeight)
        } else {
            ((r.right - r.left) as u32, (r.bottom - r.top) as u32)
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        list.push(Monitor { device, rect: r, width, height, primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0, dpi: dx.max(96) });
    }
    true.into()
}

pub fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(enum_proc), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// The configured monitor, else the primary one.
pub fn preferred(device: Option<&str>) -> Monitor {
    let list = monitors();
    device
        .and_then(|d| list.iter().find(|m| m.device.eq_ignore_ascii_case(d)))
        .or_else(|| list.iter().find(|m| m.primary))
        .or(list.first())
        .cloned()
        .unwrap_or(Monitor { device: String::new(), rect: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, width: 1920, height: 1080, primary: true, dpi: 96 })
}

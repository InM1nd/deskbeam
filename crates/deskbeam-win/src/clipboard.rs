//! Shared clipboard on the Windows side (Protocol §2.8): listens for clipboard changes on the hidden app window,
//! reads / writes CF_UNICODETEXT, and uses `deskbeam_core::clipboard::ClipboardSync` against echo loops.

use std::cell::RefCell;

use deskbeam_core::clipboard::{ClipboardSync, MAX_BYTES};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

use crate::storage::log;

const CF_UNICODETEXT: u32 = 13;

thread_local! {
    static SYNC: RefCell<ClipboardSync> = RefCell::new(ClipboardSync::default());
}

/// Start receiving WM_CLIPBOARDUPDATE on `hwnd`.
pub fn listen(hwnd: HWND) {
    unsafe {
        if let Err(e) = AddClipboardFormatListener(hwnd) {
            log(&format!("clipboard: AddClipboardFormatListener failed: {e}"));
        }
    }
}

/// Another process may hold the clipboard for a moment: retry briefly.
fn open(hwnd: HWND) -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(hwnd) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

fn read_text(hwnd: HWND) -> Option<String> {
    unsafe {
        IsClipboardFormatAvailable(CF_UNICODETEXT).ok()?;
        if !open(hwnd) {
            return None;
        }
        let text = (|| {
            let h = GetClipboardData(CF_UNICODETEXT).ok()?;
            let mem = HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u16;
            if p.is_null() {
                return None;
            }
            let units = GlobalSize(mem) / 2;
            let all = std::slice::from_raw_parts(p, units);
            let len = all.iter().position(|&c| c == 0).unwrap_or(units);
            // Each UTF-16 unit is at least one UTF-8 byte: anything longer is over the limit anyway.
            let s = (len <= MAX_BYTES).then(|| String::from_utf16_lossy(&all[..len]));
            let _ = GlobalUnlock(mem);
            s
        })();
        let _ = CloseClipboard();
        text
    }
}

fn write_text(hwnd: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else { return false };
        let p = GlobalLock(mem) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(mem);
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        let _ = GlobalUnlock(mem);
        if !open(hwnd) {
            let _ = GlobalFree(mem);
            return false;
        }
        let _ = EmptyClipboard();
        let ok = SetClipboardData(CF_UNICODETEXT, HANDLE(mem.0)).is_ok();
        if !ok {
            let _ = GlobalFree(mem); // ownership passes to the system only on success
        }
        let _ = CloseClipboard();
        ok
    }
}

/// WM_CLIPBOARDUPDATE: the text to send to the Mac, if it is new local text.
pub fn on_update(hwnd: HWND) -> Option<String> {
    if unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == hwnd) {
        return None; // our own write of the Mac's text
    }
    let text = read_text(hwnd)?;
    SYNC.with(|s| s.borrow_mut().local_changed(&text))
}

/// Text from the Mac: put it on the Windows clipboard unless it is what we already have.
pub fn apply_remote(hwnd: HWND, text: &str) {
    let Some(windows_text) = SYNC.with(|s| s.borrow_mut().remote_received(text)) else { return };
    if !write_text(hwnd, &windows_text) {
        log("clipboard: could not write the Mac's text to the clipboard");
    }
}

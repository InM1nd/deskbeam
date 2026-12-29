//! DeskBeam — native Windows app for the DeskBeam Wire Protocol v3 (see PROTOCOL.md).
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod display;
#[cfg(windows)]
mod form;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod hud;
#[cfg(windows)]
mod lang;
#[cfg(windows)]
mod network;
#[cfg(windows)]
mod paint;
#[cfg(windows)]
mod secure_ws;
#[cfg(windows)]
mod storage;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod tv;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod updater;
#[cfg(windows)]
mod video;
#[cfg(windows)]
mod viewer;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(not(windows))]
fn main() {
    eprintln!("DeskBeam {VERSION} is a Windows application.");
}

#[cfg(windows)]
fn main() {
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MF_VERSION};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

    unsafe {
        // Before any window exists (the manifest says the same; this covers a stripped manifest).
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // Headless diagnostics: no window, no single-instance lock, nothing saved (see host::selftest).
        if std::env::args().nth(1).as_deref() == Some("--selftest-host") {
            use windows::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE};
            // A GUI-subsystem exe has no console: borrow the parent's, unless stdout is already redirected.
            if GetStdHandle(STD_OUTPUT_HANDLE).map_or(true, |h| h.is_invalid() || h.0.is_null()) {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
            let code = host::selftest::run();
            let _ = MFShutdown();
            std::process::exit(code);
        }

        let Ok(mutex) = CreateMutexW(None, true, w!("Local\\DeskBeam_SingleInstance")) else { return };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(mutex);
            return; // another DeskBeam already runs in this session
        }

        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);

        app::run();

        let _ = MFShutdown();
        CoUninitialize();
        let _ = CloseHandle(mutex);
    }
}

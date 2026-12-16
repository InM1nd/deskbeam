//! Windows resources for DeskBeam.exe, compiled with `winresource` (rc.exe from the Windows SDK; llvm-rc when
//! cross-compiling from macOS/Linux):
//! - `assets/DeskBeam.ico` as icon resource 1 (Explorer, taskbar, Alt+Tab, window class icons),
//! - VERSIONINFO (ProductName, FileDescription, FileVersion from the workspace version),
//! - `DeskBeam.manifest` as the RT_MANIFEST resource (PerMonitorV2 DPI awareness, Common Controls v6, asInvoker).
//!
//! The manifest goes in through the resource file only (no `/MANIFEST:EMBED` linker flag), so there is a single
//! RT_MANIFEST resource and no duplicate-resource link error. A resource-compiler failure fails the build: a
//! release must never silently ship without its icon or manifest. (Cross-checking from macOS / Linux needs
//! `llvm-rc` on PATH.)

fn main() {
    println!("cargo:rerun-if-changed=DeskBeam.manifest");
    println!("cargo:rerun-if-changed=assets/DeskBeam.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return; // non-Windows builds are a stub binary
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/DeskBeam.ico")
        .set_manifest_file("DeskBeam.manifest")
        .set("ProductName", "DeskBeam")
        .set("FileDescription", "DeskBeam — Mac to Windows Screen Share")
        .set("CompanyName", "InM1nd")
        .set("LegalCopyright", "MIT License")
        .set("OriginalFilename", "DeskBeam.exe")
        .set("InternalName", "DeskBeam")
        .set("FileVersion", &version)
        .set("ProductVersion", &version);
    res.compile().expect("compile Windows resources (icon, VERSIONINFO, manifest)");
}

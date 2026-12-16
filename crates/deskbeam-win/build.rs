//! Embeds the application manifest (PerMonitorV2 DPI awareness, Common Controls v6 visual styles,
//! asInvoker) through the MSVC linker, so no resource compiler is needed.

fn main() {
    println!("cargo:rerun-if-changed=DeskBeam.manifest");
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows") && target.contains("msvc") {
        let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("DeskBeam.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    }
}

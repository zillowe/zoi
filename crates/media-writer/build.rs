//! Gives the Windows program its icon and version, and tells the linker where
//! its libraries may be.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=data/icon.ico");
    let is = |name: &str, value: &str| {
        std::env::var(name).is_ok_and(|is| is == value)
    };
    // The program also runs as an administrator, from wherever it was saved:
    // it must not load a library that somebody put beside it. This is
    // LOAD_LIBRARY_SEARCH_SYSTEM32, for those it is linked with.
    if is("CARGO_CFG_TARGET_OS", "windows")
        && is("CARGO_CFG_TARGET_ENV", "msvc")
    {
        println!("cargo::rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    #[cfg(windows)]
    if let Err(error) = resources() {
        println!("cargo::error=cannot add the icon and version: {error}");
    }
}

/// Compiles the icon and the version into the program. Its manifest comes
/// from GPUI, and a second one could not be linked; `scripts/media-writer.ps1`
/// puts ours in its place for a release.
#[cfg(windows)]
fn resources() -> std::io::Result<()> {
    winresource::WindowsResource::new()
        .set("ProductName", "ZoiOS Media Writer")
        .set("FileDescription", "ZoiOS Media Writer")
        .set("CompanyName", "Zillowe Foundation")
        .set("LegalCopyright", "Zillowe Foundation, Apache-2.0")
        .set("OriginalFilename", "zoios-media-writer.exe")
        .set_icon("data/icon.ico")
        .compile_for("zoios-media-writer")
}

//! Gives the Windows program its icon, and its manifest: without one, Windows
//! starts it with the old common controls, which lack the dialogs GPUI shows.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=data/icon.ico");
    println!("cargo:rerun-if-changed=data/windows.manifest");
    #[cfg(windows)]
    if let Err(error) = resources() {
        println!("cargo:error=cannot add the icon and manifest: {error}");
    }
}

/// Compiles the icon and the manifest into the program.
#[cfg(windows)]
fn resources() -> std::io::Result<()> {
    winresource::WindowsResource::new()
        .set("ProductName", "Software Center")
        .set("FileDescription", "Software Center")
        .set_icon("data/icon.ico")
        .set_manifest_file("data/windows.manifest")
        .compile()
}

//! Gives the Windows program as much stack as Linux does.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let is = |name: &str, value: &str| {
        std::env::var(name).is_ok_and(|is| is == value)
    };
    // Windows takes the size of the main thread's stack from the program, 1 or
    // 2 MB by default. Building all the commands' arguments takes more than
    // that without optimizations.
    if is("CARGO_CFG_TARGET_OS", "windows") {
        let argument = if is("CARGO_CFG_TARGET_ENV", "msvc") {
            "/STACK:8388608"
        } else {
            "-Wl,--stack,8388608"
        };
        println!("cargo::rustc-link-arg-bins={argument}");
    }
}

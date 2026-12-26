//! Embeds the distribution files of `distributions/`, and fails the build
//! when one of them is not right: nobody should find out from a released
//! program.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// The files' format, shared with the crate itself.
#[allow(dead_code, unreachable_pub)]
#[path = "src/distribution.rs"]
mod distribution;

use distribution::Distribution;

/// The largest logo, in bytes.
const MAX_LOGO: usize = 200_000;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/distribution.rs");
    println!("cargo:rerun-if-changed=distributions");
    match embed() {
        Ok(code) => {
            let out = env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
            fs::write(Path::new(&out).join("distributions.rs"), code)
                .expect("the generated file is written");
        }
        Err(e) => println!("cargo:error={e}")
    }
}

/// The code with every distribution file and logo in it.
fn embed() -> Result<String, String> {
    let dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").ok_or("no CARGO_MANIFEST_DIR")?
    )
    .join("distributions");
    let read = |path: &Path| {
        fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|ext| ext == "toml") {
            files.push(path);
        }
    }
    files.sort();
    if files.is_empty() {
        return Err("distributions/ has no distribution".to_string());
    }

    let mut texts = String::new();
    let mut logos = String::new();
    for path in files {
        let wrong = |e: String| format!("{}: {e}", path.display());
        let text = String::from_utf8(read(&path)?)
            .map_err(|e| wrong(e.to_string()))?;
        let distribution = Distribution::parse(&text).map_err(wrong)?;
        // Which also makes them unique.
        if path.file_stem().and_then(|s| s.to_str())
            != Some(distribution.id.as_str())
        {
            return Err(wrong("its id is not its file name".to_string()));
        }
        writeln!(texts, "    {text:?},").map_err(|e| e.to_string())?;
        for logo in [Some(&distribution.logo), distribution.logo_dark.as_ref()]
            .into_iter()
            .flatten()
        {
            let file = dir.join(logo);
            if read(&file)?.len() > MAX_LOGO {
                return Err(wrong(format!("{logo} is over {MAX_LOGO} bytes")));
            }
            writeln!(
                logos,
                "    ({logo:?}, include_bytes!({:?})),",
                file.display().to_string()
            )
            .map_err(|e| e.to_string())?;
        }
    }
    Ok(format!(
        "/// The distribution files.\nstatic FILES: &[&str] = \
         &[\n{texts}];\n\n/// The logos: file name and content.\nstatic \
         LOGOS: &[(&str, &[u8])] = &[\n{logos}];\n"
    ))
}

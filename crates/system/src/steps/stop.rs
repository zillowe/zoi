//! The program systemd-boot starts when nothing is left to start.
//!
//! systemd-boot has no entry that only opens its menu, but it opens the menu,
//! and waits there, when a program it started returns without an error. This
//! is the smallest one: `return EFI_SUCCESS`.

/// Where its one section starts, in memory and (as firmware wants both to be
/// a whole page) in the file.
const PAGE: u32 = 0x1000;

/// The processor type and code for the architecture `arch`.
fn code(arch: &str) -> Option<(u16, &'static [u8])> {
    match arch {
        // xor eax, eax; ret
        "x86_64" => Some((0x8664, &[0x31, 0xc0, 0xc3])),
        // mov x0, #0; ret
        "aarch64" => {
            Some((0xaa64, &[0x00, 0x00, 0x80, 0xd2, 0xc0, 0x03, 0x5f, 0xd6]))
        }
        _ => None
    }
}

/// The program for the architecture `arch`, a PE32+ image.
#[must_use]
pub(crate) fn image(arch: &str) -> Option<Vec<u8>> {
    let (machine, code) = code(arch)?;
    let mut out: Vec<u8> = Vec::new();
    let u16s = |out: &mut Vec<u8>, values: &[u16]| {
        for value in values {
            out.extend(value.to_le_bytes());
        }
    };
    let u32s = |out: &mut Vec<u8>, values: &[u32]| {
        for value in values {
            out.extend(value.to_le_bytes());
        }
    };
    // The DOS header: only its magic and where the PE header is.
    out.extend(b"MZ");
    out.resize(0x3c, 0);
    u32s(&mut out, &[0x40]);
    out.extend(b"PE\0\0");
    // COFF: one section, no symbols, a 240 byte optional header; executable,
    // for large addresses, without line numbers and debugging information.
    u16s(&mut out, &[machine, 1]);
    u32s(&mut out, &[0, 0, 0]);
    u16s(&mut out, &[240, 0x022e]);
    // Optional header: PE32+, and the sizes of code and data.
    u16s(&mut out, &[0x20b, 0]);
    u32s(&mut out, &[PAGE, 0, 0, PAGE, PAGE]);
    out.extend(0u64.to_le_bytes());
    // Alignment in memory and in the file; versions.
    u32s(&mut out, &[PAGE, PAGE]);
    u16s(&mut out, &[0, 0, 0, 0, 0, 0]);
    // Reserved, the sizes of the image and headers, no checksum; an EFI
    // application whose data is not executable (NX).
    u32s(&mut out, &[0, 2 * PAGE, PAGE, 0]);
    u16s(&mut out, &[10, 0x0100]);
    // Stack and heap, which firmware ignores.
    for _ in 0..4 {
        out.extend(0u64.to_le_bytes());
    }
    // 16 empty data directories: among them the signature's, which signing
    // fills in.
    u32s(&mut out, &[0, 16]);
    out.resize(out.len() + 16 * 8, 0);
    // The section: code, executable and readable.
    out.extend(b".text\0\0\0");
    u32s(&mut out, &[PAGE, PAGE, PAGE, PAGE, 0, 0, 0, 0x6000_0020]);
    out.resize(PAGE as usize, 0);
    out.extend(code);
    out.resize(2 * PAGE as usize, 0);
    Some(out)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn it_is_a_whole_program_for_each_processor() {
        for (arch, machine) in [("x86_64", 0x8664_u16), ("aarch64", 0xaa64)] {
            let image = image(arch).expect("known");
            let at = |from: usize, len: usize| {
                image.get(from..from + len).expect("inside").to_vec()
            };
            assert_eq!(at(0, 2), b"MZ");
            assert_eq!(at(0x40, 4), b"PE\0\0");
            assert_eq!(at(0x44, 2), machine.to_le_bytes());
            // The section header follows the optional header.
            assert_eq!(at(0x58 + 240, 5), b".text");
            // It is an EFI application, and its first instruction is there.
            assert_eq!(at(0x58 + 68, 2), 10_u16.to_le_bytes());
            assert_ne!(at(0x1000, 8), [0; 8]);
            assert_eq!(image.len(), 0x2000);
        }
        assert_eq!(super::image("riscv64"), None);
    }

    /// `objdump` reads it as a program, where it is installed.
    #[test]
    fn other_tools_read_it() {
        let file = tempfile::NamedTempFile::new().expect("file");
        std::fs::write(file.path(), image("x86_64").expect("image"))
            .expect("write");
        let Ok(out) = std::process::Command::new("objdump")
            .args(["-d", "-m", "i386:x86-64"])
            .arg(file.path())
            .output()
        else {
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        // A binutils without EFI support knows nothing about it.
        assert!(!out.status.success() || text.contains("ret"), "{text}");
    }
}

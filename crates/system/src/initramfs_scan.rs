//! Whether an initramfs can put a throw-away layer over `/`
//! (`systemd.volatile=overlay`), read from the image itself.
//!
//! Which tool makes them now is no proof: the images kept for old snapshots
//! may be another one's, or an older version's. An entry that asks for the
//! layer from an image without it ends in the emergency shell, so whatever is
//! not understood here counts as "cannot".

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use flate2::bufread::MultiGzDecoder;
use liblzma::bufread::XzDecoder;
use zstd::stream::read::Decoder as ZstdDecoder;

/// The length of the header of a file in a cpio archive.
const HEADER: usize = 110;

/// The longest file name that is read.
const MAX_NAME: u64 = 8192;

/// The longest list of built-in modules that is read.
const MAX_LIST: u64 = 1 << 20;

/// The module of overlayfs, in a module tree and in `modules.builtin`.
const MODULE: &str = "kernel/fs/overlayfs/overlay.ko";

/// What of the throw-away layer an image has.
#[derive(Default)]
struct Found {
    /// The program that mounts it.
    program: bool,
    /// The unit that runs the program, which systemd's generator asks for.
    unit: bool,
    /// overlayfs, as a module or in the kernel.
    module: bool
}

impl Found {
    /// Whether nothing is missing.
    fn all(&self) -> bool {
        self.program && self.unit && self.module
    }
}

/// Whether the initramfs `image` can put a throw-away layer over `/`; not if
/// it cannot be read.
pub(crate) fn can_overlay(image: &Path) -> bool {
    scan(image).unwrap_or(false)
}

/// Looks through `image`: cpio archives, of which the last may be compressed.
fn scan(image: &Path) -> io::Result<bool> {
    let mut file = BufReader::with_capacity(1 << 16, File::open(image)?);
    let mut found = Found::default();
    // The archives with microcode come first, uncompressed.
    while skip_padding(&mut file)? {
        let mut magic = [0_u8; 6];
        file.read_exact(&mut magic)?;
        file.seek_relative(-6)?;
        if is_cpio(&magic) {
            read_archive(&mut file, &mut found)?;
            if found.all() {
                return Ok(true);
            }
            continue;
        }
        let content: Box<dyn Read> = match magic {
            [0x28, 0xb5, 0x2f, 0xfd, ..] => {
                Box::new(ZstdDecoder::with_buffer(file)?)
            }
            [0x1f, 0x8b, ..] => Box::new(MultiGzDecoder::new(file)),
            [0xfd, b'7', b'z', b'X', b'Z', 0] => {
                Box::new(XzDecoder::new_multi_decoder(file))
            }
            _ => return Ok(false)
        };
        let mut content = BufReader::with_capacity(1 << 16, content);
        while !found.all() && skip_padding(&mut content)? {
            read_archive(&mut content, &mut found)?;
        }
        break;
    }
    Ok(found.all())
}

/// Whether `magic` starts a cpio archive of the kind the kernel takes.
fn is_cpio(magic: &[u8]) -> bool {
    magic.starts_with(b"070701") || magic.starts_with(b"070702")
}

/// Skips the zeros between archives; whether something follows them.
fn skip_padding(from: &mut impl BufRead) -> io::Result<bool> {
    loop {
        let buffer = from.fill_buf()?;
        if buffer.is_empty() {
            return Ok(false);
        }
        let zeros = buffer.iter().take_while(|byte| **byte == 0).count();
        let more = zeros < buffer.len();
        from.consume(zeros);
        if more {
            return Ok(true);
        }
    }
}

/// Notes what the cpio archive at `from` has, until its end or until nothing
/// is missing.
fn read_archive(from: &mut impl Read, found: &mut Found) -> io::Result<()> {
    loop {
        let mut header = [0_u8; HEADER];
        from.read_exact(&mut header)?;
        if !is_cpio(&header) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let size = field(&header, 6)?;
        let name_size = field(&header, 11)?;
        if name_size > MAX_NAME {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let name = read_padded(from, name_size, HEADER as u64)?;
        // dracut fills names with zeros, to align what follows them.
        let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
        let name = String::from_utf8_lossy(name);
        if name == "TRAILER!!!" {
            return Ok(());
        }
        found.program |= name.ends_with("lib/systemd/systemd-volatile-root");
        found.unit |=
            name.ends_with("lib/systemd/system/systemd-volatile-root.service");
        found.module |= name.contains(MODULE);
        if name.ends_with("/modules.builtin") && size <= MAX_LIST {
            let list = read_padded(from, size, 0)?;
            found.module |= String::from_utf8_lossy(&list)
                .lines()
                .any(|module| module == MODULE);
        } else {
            let whole = size.next_multiple_of(4);
            if io::copy(&mut from.by_ref().take(whole), &mut io::sink())?
                != whole
            {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        if found.all() {
            return Ok(());
        }
    }
}

/// The number in the field `index` of `header`, after the magic.
fn field(header: &[u8], index: usize) -> io::Result<u64> {
    let start = 6 + index * 8;
    header
        .get(start..start + 8)
        .and_then(|digits| std::str::from_utf8(digits).ok())
        .and_then(|digits| u64::from_str_radix(digits, 16).ok())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// Reads `size` bytes, and what fills them, `before` that count too, to a
/// multiple of four.
fn read_padded(
    from: &mut impl Read,
    size: u64,
    before: u64
) -> io::Result<Vec<u8>> {
    let whole = (before + size).next_multiple_of(4) - before;
    let mut bytes = Vec::new();
    if from.take(whole).read_to_end(&mut bytes)? as u64 != whole {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    bytes.truncate(usize::try_from(size).unwrap_or(usize::MAX));
    Ok(bytes)
}

/// Images for the tests.
#[cfg(test)]
pub(crate) mod samples {
    /// The files of an image that can put a layer over `/`.
    pub(crate) const CAPABLE: [(&str, &str); 4] = [
        ("init", "x"),
        ("usr/lib/systemd/systemd-volatile-root", "program"),
        (
            "usr/lib/systemd/system/systemd-volatile-root.service",
            "[Unit]"
        ),
        (
            "usr/lib/modules/6.12.1/kernel/fs/overlayfs/overlay.ko.zst",
            "module"
        )
    ];

    /// A cpio archive of `files`: their names and what is in them.
    pub(crate) fn archive(files: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, content) in files.iter().chain(&[("TRAILER!!!", "")]) {
            let mut fields = [0; 13];
            for (index, value) in [(6, content.len()), (11, name.len() + 1)] {
                if let Some(field) = fields.get_mut(index) {
                    *field = value;
                }
            }
            out.extend(b"070701");
            for value in fields {
                out.extend(format!("{value:08x}").as_bytes());
            }
            out.extend(name.as_bytes());
            out.push(0);
            out.resize(out.len().next_multiple_of(4), 0);
            out.extend(content.as_bytes());
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out.resize(out.len().next_multiple_of(512), 0);
        out
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::samples::{CAPABLE, archive};
    use super::*;

    /// Whether an image of `bytes` can.
    fn can(bytes: &[u8]) -> bool {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = dir.path().join("initramfs.img");
        std::fs::write(&image, bytes).expect("write");
        can_overlay(&image)
    }

    #[test]
    fn compressed_images_behind_microcode_are_read() {
        let microcode = archive(&[("kernel/x86/microcode/a.bin", "code")]);
        let main = archive(&CAPABLE);
        let mut gzip = flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast()
        );
        gzip.write_all(&main).expect("gzip");
        let mut xz = liblzma::write::XzEncoder::new(Vec::new(), 1);
        xz.write_all(&main).expect("xz");
        for (kind, packed) in [
            ("none", main.clone()),
            ("gzip", gzip.finish().expect("gzip")),
            ("xz", xz.finish().expect("xz")),
            (
                "zstd",
                zstd::stream::encode_all(main.as_slice(), 1).expect("zstd")
            )
        ] {
            assert!(can(&packed), "{kind}");
            assert!(can(&[microcode.clone(), packed].concat()), "{kind}");
        }
        assert!(!can(&microcode));
    }

    #[test]
    fn every_part_is_needed() {
        for missing in 1..CAPABLE.len() {
            let mut files = CAPABLE.to_vec();
            files.remove(missing);
            assert!(!can(&archive(&files)), "{missing}");
        }
        // Built into the kernel is as good as a module.
        let mut files = CAPABLE.to_vec();
        files.pop();
        let list = "usr/lib/modules/6.12.1/modules.builtin";
        files.push((list, "kernel/fs/ext4/ext4.ko\n"));
        assert!(!can(&archive(&files)));
        files.push((list, "kernel/fs/overlayfs/overlay.ko\nkernel/a.ko\n"));
        assert!(can(&archive(&files)));
    }

    #[test]
    fn what_is_not_understood_cannot() {
        assert!(!can(b""));
        assert!(!can(b"lz4 or anything else"));
        assert!(!can_overlay(Path::new("/nonexistent/initramfs.img")));
        let whole = archive(&CAPABLE);
        assert!(!can(whole.get(..300).expect("longer")));
        assert!(!can(whole.get(4..).expect("longer")));
    }
}

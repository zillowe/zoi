//! What an initramfs says about itself: whether it can put a throw-away layer
//! over `/` (`systemd.volatile=overlay`), and whether it is whole.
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

/// How images start that are packed in a way that is not read here: LZ4, LZO,
/// bzip2 and LZMA.
const OTHERS: [&[u8]; 4] = [
    &[0x02, 0x21, 0x4c, 0x18],
    &[0x89, b'L', b'Z', b'O'],
    b"BZh",
    &[0x5d, 0, 0]
];

/// What of the throw-away layer an image has.
#[derive(Default)]
struct Found {
    /// The program that mounts it.
    program: bool,
    /// The unit that runs the program, which systemd's generator asks for.
    unit: bool,
    /// overlayfs, as a module or in the kernel.
    module: bool,
    /// The program the kernel starts.
    init: bool,
    /// Whether the image is read to its end, whatever it has.
    to_the_end: bool
}

impl Found {
    /// Whether nothing is missing, and the rest need not be read.
    fn all(&self) -> bool {
        self.program && self.unit && self.module && !self.to_the_end
    }
}

/// Whether the initramfs `image` can put a throw-away layer over `/`; not if
/// it cannot be read.
pub(crate) fn can_overlay(image: &Path) -> bool {
    let mut found = Found::default();
    scan(image, &mut found).is_ok() && found.all()
}

/// Whether the initramfs `image` can be read to its end. Not every damage is
/// found, but one that was cut short or overwritten is. One that is packed in
/// a way that is not read here counts as whole.
pub(crate) fn is_whole(image: &Path) -> bool {
    let mut found = Found {
        to_the_end: true,
        ..Found::default()
    };
    scan(image, &mut found).is_ok_and(|read| !read || found.init)
}

/// Looks through `image` for what `found` misses: cpio archives, of which the
/// last may be compressed. Returns `false` when it is packed in a way that is
/// not read here.
fn scan(image: &Path, found: &mut Found) -> io::Result<bool> {
    let mut file = BufReader::with_capacity(1 << 16, File::open(image)?);
    // The archives with microcode come first, uncompressed.
    while skip_padding(&mut file)? {
        let mut magic = [0_u8; 6];
        file.read_exact(&mut magic)?;
        file.seek_relative(-6)?;
        if is_cpio(&magic) {
            read_archive(&mut file, found)?;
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
            _ if OTHERS.iter().any(|other| magic.starts_with(other)) => {
                return Ok(false);
            }
            _ => return Err(io::ErrorKind::InvalidData.into())
        };
        let mut content = BufReader::with_capacity(1 << 16, content);
        while !found.all() && skip_padding(&mut content)? {
            read_archive(&mut content, found)?;
        }
        break;
    }
    Ok(true)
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
        found.init |= name.trim_start_matches("./") == "init";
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
    fn an_image_that_was_cut_short_or_overwritten_is_not_whole() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = dir.path().join("initramfs.img");
        let whole = |bytes: &[u8]| {
            std::fs::write(&image, bytes).expect("write");
            is_whole(&image)
        };
        let microcode = archive(&[("kernel/x86/microcode/a.bin", "code")]);
        let main = archive(&CAPABLE);
        let packed =
            zstd::stream::encode_all(main.as_slice(), 1).expect("zstd");
        let both = [microcode, packed].concat();
        assert!(whole(&main));
        assert!(whole(&both));
        for (bytes, length) in [(&main, 512), (&both, both.len() - 20)] {
            assert!(!whole(bytes.get(..length).expect("longer")));
        }
        // Only the microcode is left.
        assert!(!whole(both.get(..512).expect("longer")));
        let mut overwritten = both.clone();
        if let Some(end) = overwritten.last_chunk_mut::<40>() {
            *end = [0; 40];
        }
        assert!(!whole(&overwritten));
        assert!(!whole(b""));
        assert!(!whole(&[0; 512]));
        assert!(!whole(b"anything else"));
        // LZ4, which is not read here.
        assert!(whole(&[0x02, 0x21, 0x4c, 0x18, 1, 2, 3, 4]));
        assert!(!is_whole(&dir.path().join("none.img")));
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

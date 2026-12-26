//! A made-up distribution, made-up drives and folders that go away again,
//! for the tests of the window. Nothing here touches a real drive.

use std::path::PathBuf;
use std::sync::Arc;

use tempfile::TempDir;
use zoi_media::download::Cache;
use zoi_media::testing::{FakeDrives, Publisher, stick};
use zoios_media_writer::app::Options;

/// A billion bytes.
pub(crate) const GB: u64 = 1_000_000_000;

/// The release that is offered.
pub(crate) const NEWEST: &str = "2027.02.01";

/// Where the first stick is.
pub(crate) const STICK: &str = "/dev/fake-a";

/// What a window is started on.
pub(crate) struct Stage {
    /// Parlex on a server on this computer.
    pub(crate) publisher: Publisher,
    /// The drives.
    pub(crate) drives: FakeDrives,
    /// Where the window keeps its files.
    pub(crate) dir: TempDir
}

impl Stage {
    /// Two releases in two editions, and a stick.
    pub(crate) fn new() -> Self {
        let publisher = Publisher::new();
        let images = |id: &str| {
            ["plasma", "minimal"]
                .map(|p| (p, "amd64", iso(&format!("PARLEX_{p}_{id}"), true)))
        };
        for id in ["2027.01.15", NEWEST] {
            publisher.release(id, "beta", &images(id));
        }
        let drives = FakeDrives::new();
        drives.plug(stick("a", "SanDisk", "Ultra", 32 * GB));
        drives.change(STICK, |d| d.contents = vec!["PHOTOS".to_string()]);
        Self {
            publisher,
            drives,
            dir: tempfile::tempdir().expect("a folder")
        }
    }

    /// How a window on it is started.
    pub(crate) fn options(&self) -> Options {
        let dir = self.dir.path();
        Options {
            sources: vec![self.publisher.source()],
            drives: Arc::new(self.drives.clone()),
            cache: Cache::new(dir.join("images")),
            seen: dir.join("seen.json"),
            settings: Some(dir.join("settings.json")),
            today: jiff::civil::date(2027, 2, 4)
        }
    }

    /// The user's own file `name` with `data`.
    pub(crate) fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, data).expect("the file");
        path
    }
}

/// An ISO of 3 MiB called `label`, that starts like a disk if `disk`.
pub(crate) fn iso(label: &str, disk: bool) -> Vec<u8> {
    /// Where an ISO describes itself.
    const DESCRIPTOR: usize = 16 * 2048;
    let mut data: Vec<u8> = (0..3_u32 << 20)
        .map(|at| u8::try_from(at.wrapping_mul(31) >> 7 & 0xff).unwrap_or(0))
        .collect();
    let mut put = |at: usize, bytes: &[u8]| {
        data.get_mut(at..at + bytes.len())
            .expect("it is long enough")
            .copy_from_slice(bytes);
    };
    put(510, if disk { &[0x55, 0xaa] } else { &[0, 0] });
    put(DESCRIPTOR, b"\x01CD001\x01\x00");
    put(DESCRIPTOR + 40, format!("{label:<32.32}").as_bytes());
    data
}

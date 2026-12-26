//! Downloading images from a server on this computer.

use std::path::PathBuf;
use std::time::Duration;

use tempfile::TempDir;
use zoi_media::Error;
use zoi_media::download::Cache;
use zoi_media::job::Job;
use zoi_media::release::Image;
use zoi_media::testing::{Page, Publisher};

/// The edition the tests download.
const FILE: &str = "parlex-plasma-2027.01.15-amd64.iso";

/// A release with one image of `size` bytes, an empty cache, and the image's
/// bytes.
struct Setting {
    /// The server.
    publisher: Publisher,
    /// The image.
    image: Image,
    /// Its bytes.
    bytes: Vec<u8>,
    /// The cache.
    cache: Cache,
    /// The cache's folder.
    dir: TempDir
}

/// Sets everything up.
fn setting(size: usize) -> Setting {
    let bytes: Vec<u8> = (0..size)
        .map(|at| u8::try_from(at % 253).unwrap_or(0))
        .collect();
    let publisher = Publisher::new();
    publisher.release(
        "2027.01.15",
        "beta",
        &[("plasma", "amd64", bytes.clone())]
    );
    let image = publisher
        .source()
        .offers()
        .expect("offers")
        .best
        .image("plasma", "amd64")
        .expect("the image")
        .clone();
    let dir = tempfile::tempdir().expect("a folder");
    Setting {
        publisher,
        image,
        bytes,
        cache: Cache::new(dir.path().join("images")),
        dir
    }
}

impl Setting {
    /// Gets the image.
    fn get(&self, job: &Job) -> Result<PathBuf, Error> {
        self.cache.get(
            self.publisher.source().web(),
            "parlex",
            &self.image,
            job
        )
    }

    /// The `Range`s that were asked for, one for each request.
    fn ranges(&self) -> Vec<Option<String>> {
        self.publisher
            .server
            .asked()
            .into_iter()
            .filter(|(path, _)| path.ends_with(FILE))
            .map(|(_, range)| range)
            .collect()
    }

    /// Where the image is on the server.
    fn path() -> String {
        Publisher::path("2027.01.15", FILE)
    }
}

#[test]
fn an_image_is_downloaded_once() {
    let s = setting(300_000);
    let path = s.get(&Job::new()).expect("downloaded");
    assert!(path.ends_with(format!("parlex/plasma-amd64/{FILE}")));
    assert_eq!(std::fs::read(&path).expect("read"), s.bytes);
    assert!(s.cache.has("parlex", &s.image));
    assert_eq!(s.cache.size(), 300_000);
    s.get(&Job::new()).expect("it is there");
    assert_eq!(s.ranges().len(), 1);

    // One that was changed since is not used.
    std::fs::write(&path, vec![0; s.bytes.len()]).expect("changed");
    s.get(&Job::new()).expect("downloaded again");
    assert_eq!(std::fs::read(&path).expect("read"), s.bytes);
    assert_eq!(s.ranges().len(), 2);

    s.cache.clear().expect("deleted");
    assert_eq!(s.cache.size(), 0);
    assert!(s.dir.path().is_dir());
    s.cache.clear().expect("there is nothing");
}

#[test]
fn a_wrong_image_is_deleted() {
    // Of the same size, longer, and shorter.
    for change in [
        (|body| body.fill(1)) as fn(&mut Vec<u8>),
        |body| body.extend(vec![7; 2_000_000]),
        |body| body.truncate(100_000)
    ] {
        let s = setting(300_000);
        s.publisher
            .server
            .change(&Setting::path(), |page| change(&mut page.body));
        assert_eq!(
            s.get(&Job::new()),
            Err(Error::WrongChecksum {
                file: FILE.to_string()
            })
        );
        assert_eq!(s.cache.size(), 0, "something is left");
    }
}

#[test]
fn a_mirror_helps_out_but_is_not_trusted() {
    let mut s = setting(300_000);
    s.publisher.server.put("/mirror/good.iso", {
        let mut page = Page::new(s.bytes.clone());
        page.etag = "\"mirror\"".to_string();
        page
    });
    s.publisher
        .server
        .put("/mirror/bad.iso", Page::new(vec![1; 300_000]));
    let url = |name: &str| format!("{}/mirror/{name}", s.publisher.server.url);
    let own = s.image.urls.clone();

    s.image.urls = vec![url("none.iso"), url("bad.iso"), url("good.iso")];
    let path = s.get(&Job::new()).expect("the good one");
    assert_eq!(std::fs::read(&path).expect("read"), s.bytes);

    s.cache.clear().expect("deleted");
    s.image.urls = vec![url("bad.iso")];
    assert!(matches!(
        s.get(&Job::new()),
        Err(Error::WrongChecksum { .. })
    ));
    s.image.urls = own;
    s.get(&Job::new()).expect("the server's own");
}

#[test]
fn a_connection_that_breaks_is_taken_up_again() {
    let s = setting(3_000_000);
    s.publisher.server.change(&Setting::path(), |page| {
        page.breaks_after = Some(1_000_000);
    });
    let path = s.get(&Job::new()).expect("downloaded");
    assert_eq!(std::fs::read(path).expect("read"), s.bytes);
    let ranges = s.ranges();
    assert_eq!(ranges.first(), Some(&None));
    assert!(ranges.get(1).is_some_and(Option::is_some), "{ranges:?}");
}

/// Stops a slow download of `s` once some of it is there.
fn stop_midway(s: &Setting) {
    s.publisher.server.change(&Setting::path(), |page| {
        page.slow = Duration::from_millis(10);
    });
    let job = Job::new();
    std::thread::scope(|scope| {
        let watched = job.clone();
        scope.spawn(move || {
            while watched.progress().done < 500_000 {
                std::thread::sleep(Duration::from_millis(2));
            }
            watched.stop();
        });
        assert_eq!(s.get(&job), Err(Error::Cancelled));
    });
    s.publisher.server.change(&Setting::path(), |page| {
        page.slow = Duration::ZERO;
    });
}

#[test]
fn a_stopped_download_goes_on_later() {
    let s = setting(6_000_000);
    stop_midway(&s);
    assert!(!s.cache.has("parlex", &s.image));
    assert!(s.cache.size() >= 500_000);
    let path = s.get(&Job::new()).expect("downloaded");
    assert_eq!(std::fs::read(path).expect("read"), s.bytes);
    assert!(s.ranges().last().is_some_and(Option::is_some));
}

#[test]
fn a_file_that_changed_on_the_server_starts_over() {
    let s = setting(6_000_000);
    // What it stopped with is of another file under the same name.
    s.publisher.server.change(&Setting::path(), |page| {
        page.body.fill(9);
        page.etag = "\"before\"".to_string();
    });
    stop_midway(&s);
    s.publisher
        .server
        .put(&Setting::path(), Page::new(s.bytes.clone()));
    let path = s.get(&Job::new()).expect("downloaded");
    assert_eq!(std::fs::read(path).expect("read"), s.bytes);
}

#[test]
fn stopping_does_not_wait_for_the_next_attempt() {
    let s = setting(1000);
    s.publisher.server.put(
        &Setting::path(),
        Page {
            retry_after: Some(20),
            ..Page::status(503)
        }
    );
    let job = Job::new();
    let start = std::time::Instant::now();
    std::thread::scope(|scope| {
        let stop = job.clone();
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            stop.stop();
        });
        assert_eq!(s.get(&job), Err(Error::Cancelled));
    });
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_full_disk_is_told_before_the_download() {
    let mut s = setting(1000);
    s.image.size = Some(1 << 60);
    assert!(matches!(s.get(&Job::new()), Err(Error::NoSpace { .. })));
    assert_eq!(s.ranges().len(), 0);
}

#[test]
fn only_the_last_image_of_an_edition_is_kept() {
    let s = setting(1000);
    let old = s.get(&Job::new()).expect("downloaded");
    s.publisher.release(
        "2027.02.01",
        "beta",
        &[
            ("plasma", "amd64", b"new plasma".to_vec()),
            ("minimal", "amd64", b"minimal".to_vec())
        ]
    );
    let source = s.publisher.source();
    let best = source.offers().expect("offers").best;
    for profile in ["minimal", "plasma"] {
        assert!(profile == "minimal" || old.exists());
        s.cache
            .get(
                source.web(),
                "parlex",
                best.image(profile, "amd64").expect("the image"),
                &Job::new()
            )
            .expect("downloaded");
    }
    assert!(!old.exists());
    assert_eq!(s.cache.size(), 17);
}

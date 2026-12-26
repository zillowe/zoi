//! Made-up drives and a server on this computer, for the tests of the engine
//! and of the window. Nothing here touches a real drive.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::json;
use sha2::{Digest as _, Sha256, Sha512};
use zoi_core::pgp;
use zoi_core::pgp::sequoia_openpgp::Cert;
use zoi_core::pgp::sequoia_openpgp::parse::Parse as _;

use crate::Trust;
use crate::distribution::Distribution;
use crate::drive::{Bus, Drive, DriveError, Drives, Identity, OpenDrive};
use crate::job::Job;
use crate::release::Source;
use crate::web::Web;

/// Locks `mutex`, also after a test that failed with it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Something that was done with the made-up drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// A drive was opened for writing.
    Open(String),
    /// Bytes were written: where, how many, and whether all were zero.
    Write(u64, usize, bool),
    /// Bytes were read: where and how many.
    Read(u64, usize),
    /// The drive was asked to keep everything.
    Flush,
    /// The drive was ejected.
    Eject,
    /// The drive was formatted, with this label.
    Format(String)
}

/// Something that goes wrong with a made-up drive.
#[derive(Debug, Clone)]
pub enum Fault {
    /// It is unplugged at the write with this number, from 0.
    VanishAtWrite(usize),
    /// It is unplugged at the read with this number.
    VanishAtRead(usize),
    /// The write with this number fails.
    FailAtWrite(usize),
    /// The byte here never keeps what is written.
    Rot(u64),
    /// It is another drive by the time it is opened.
    BecomesOnOpen(Box<Identity>),
    /// The system asks for the password this long before it is opened.
    AsksFor(Duration),
    /// It cannot be opened.
    RefuseOpen(DriveError),
    /// The user stops this job at the write with this number.
    StopAtWrite(usize, Job),
    /// The user stops this job at the read with this number.
    StopAtRead(usize, Job),
    /// It cannot be ejected.
    NoEject,
    /// Every write and read takes this long.
    Slow(Duration)
}

/// A made-up drive.
struct FakeDrive {
    /// What it says of itself.
    drive: Drive,
    /// Its bytes.
    file: File,
    /// What goes wrong with it.
    faults: Vec<Fault>
}

/// What the made-up drives share.
#[derive(Default)]
struct Shared {
    /// The drives that are plugged in.
    drives: Vec<FakeDrive>,
    /// What was done with them.
    done: Vec<Done>,
    /// Why they cannot be listed.
    broken: Option<DriveError>
}

/// Made-up drives. Clones are the same drives.
#[derive(Clone, Default)]
pub struct FakeDrives(Arc<Mutex<Shared>>);

/// A USB stick with `size` bytes, as `/dev/fake-NAME`.
#[must_use]
pub fn stick(name: &str, vendor: &str, model: &str, size: u64) -> Drive {
    Drive {
        identity: Identity {
            path: format!("/dev/fake-{name}"),
            sequence: Some(7),
            vendor: vendor.to_string(),
            model: model.to_string(),
            serial: format!("serial-{name}"),
            size,
            bus: Bus::Usb
        },
        removable: true,
        read_only: false,
        sector: 512,
        system: false,
        holds_image: false,
        contents: Vec::new()
    }
}

impl FakeDrives {
    /// No drives yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Plugs `drive` in. Its first and last MiB hold something old.
    ///
    /// # Panics
    ///
    /// Panics if there is no space for temporary files.
    pub fn plug(&self, drive: Drive) {
        let mut file = tempfile::tempfile().expect("a temporary file");
        let size = drive.identity.size;
        file.set_len(size).expect("its size");
        if size >= 2 * crate::write::HEAD {
            let old = [0xee; 4096];
            file.write_all(&old).expect("the old start");
            file.seek(SeekFrom::Start(size - 4096)).expect("the end");
            file.write_all(&old).expect("the old end");
        }
        lock(&self.0).drives.push(FakeDrive {
            drive,
            file,
            faults: Vec::new()
        });
    }

    /// Unplugs the drive at `path`.
    pub fn unplug(&self, path: &str) {
        lock(&self.0)
            .drives
            .retain(|drive| drive.drive.identity.path != path);
    }

    /// Changes what the drive at `path` says of itself.
    pub fn change(&self, path: &str, change: impl FnOnce(&mut Drive)) {
        if let Some(drive) = lock(&self.0).find(path) {
            change(&mut drive.drive);
        }
    }

    /// Has `fault` happen to the drive at `path`.
    pub fn fault(&self, path: &str, fault: Fault) {
        if let Some(drive) = lock(&self.0).find(path) {
            drive.faults.push(fault);
        }
    }

    /// Ends all faults of the drive at `path`.
    pub fn repair(&self, path: &str) {
        if let Some(drive) = lock(&self.0).find(path) {
            drive.faults.clear();
        }
    }

    /// Has listing the drives fail, or work again.
    pub fn set_broken(&self, broken: Option<DriveError>) {
        lock(&self.0).broken = broken;
    }

    /// What was done with the drives so far.
    #[must_use]
    pub fn done(&self) -> Vec<Done> {
        lock(&self.0).done.clone()
    }

    /// `len` bytes at `offset` of the drive at `path`.
    ///
    /// # Panics
    ///
    /// Panics if there is no such drive, or it is smaller.
    #[must_use]
    pub fn bytes(&self, path: &str, offset: u64, len: usize) -> Vec<u8> {
        let mut shared = lock(&self.0);
        let drive = shared.find(path).expect("the drive is plugged in");
        drive.file.seek(SeekFrom::Start(offset)).expect("the place");
        let mut bytes = vec![0; len];
        drive.file.read_exact(&mut bytes).expect("the bytes");
        bytes
    }
}

impl Shared {
    /// The drive at `path`.
    fn find(&mut self, path: &str) -> Option<&mut FakeDrive> {
        self.drives
            .iter_mut()
            .find(|drive| drive.drive.identity.path == path)
    }
}

impl Drives for FakeDrives {
    fn list(&self, _image: Option<&Path>) -> Result<Vec<Drive>, DriveError> {
        let shared = lock(&self.0);
        if let Some(error) = &shared.broken {
            return Err(error.clone());
        }
        Ok(shared.drives.iter().map(|d| d.drive.clone()).collect())
    }

    fn open_for_writing(
        &self,
        wanted: &Identity
    ) -> Result<Box<dyn OpenDrive>, DriveError> {
        let asks = lock(&self.0).find(&wanted.path).and_then(|drive| {
            drive.faults.iter().find_map(|fault| match fault {
                Fault::AsksFor(time) => Some(*time),
                _ => None
            })
        });
        std::thread::sleep(asks.unwrap_or_default());
        let mut shared = lock(&self.0);
        shared.done.push(Done::Open(wanted.path.clone()));
        let drive = shared.find(&wanted.path).ok_or(DriveError::Gone)?;
        for fault in drive.faults.clone() {
            match fault {
                Fault::RefuseOpen(error) => return Err(error),
                Fault::BecomesOnOpen(other) => drive.drive.identity = *other,
                _ => {}
            }
        }
        Ok(Box::new(FakeOpen {
            shared: Arc::clone(&self.0),
            path: drive.drive.identity.path.clone(),
            writes: 0,
            reads: 0
        }))
    }

    fn eject(&self, wanted: &Identity) -> Result<(), DriveError> {
        let mut shared = lock(&self.0);
        shared.done.push(Done::Eject);
        let drive = shared.find(&wanted.path).ok_or(DriveError::Gone)?;
        if drive.faults.iter().any(|f| matches!(f, Fault::NoEject)) {
            return Err(DriveError::Failed("it stays".to_string()));
        }
        Ok(())
    }

    fn format(&self, wanted: &Identity, label: &str) -> Result<(), DriveError> {
        let mut shared = lock(&self.0);
        shared.done.push(Done::Format(label.to_string()));
        let drive = shared.find(&wanted.path).ok_or(DriveError::Gone)?;
        drive.drive.contents = vec![label.to_string()];
        Ok(())
    }
}

/// A made-up drive that is open.
struct FakeOpen {
    /// The drives.
    shared: Arc<Mutex<Shared>>,
    /// Which of them it is.
    path: String,
    /// The writes so far.
    writes: usize,
    /// The reads so far.
    reads: usize
}

/// The error of a drive that was unplugged.
fn gone() -> std::io::Error {
    std::io::Error::other("Input/output error")
}

/// Checks that `offset` and `memory` are what a real drive takes without the
/// system's cache.
fn check_aligned(offset: u64, memory: &[u8]) {
    assert_eq!(offset % 4096, 0, "the offset {offset} is not aligned");
    assert_eq!(memory.len() % 512, 0, "{} bytes", memory.len());
    assert_eq!(memory.as_ptr().align_offset(4096), 0, "the buffer");
}

impl FakeOpen {
    /// The drive, after the faults that `happens` picks; an error when one
    /// of them says so.
    fn after_faults(
        &self,
        shared: &mut Shared,
        happens: impl Fn(&Fault) -> bool
    ) -> std::io::Result<()> {
        let faults = shared.find(&self.path).ok_or_else(gone)?.faults.clone();
        for fault in faults {
            if let Fault::Slow(time) = fault {
                std::thread::sleep(time);
            }
            if !happens(&fault) {
                continue;
            }
            match fault {
                Fault::VanishAtWrite(_) | Fault::VanishAtRead(_) => {
                    let path = self.path.as_str();
                    shared.drives.retain(|d| d.drive.identity.path != path);
                    return Err(gone());
                }
                Fault::FailAtWrite(_) => {
                    return Err(std::io::Error::other("it wrote less"));
                }
                Fault::StopAtWrite(_, job) | Fault::StopAtRead(_, job) => {
                    job.stop();
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl OpenDrive for FakeOpen {
    fn identity(&mut self) -> Result<Identity, DriveError> {
        lock(&self.shared)
            .find(&self.path)
            .map(|drive| drive.drive.identity.clone())
            .ok_or(DriveError::Gone)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        check_aligned(offset, data);
        let shared = Arc::clone(&self.shared);
        let mut shared = lock(&shared);
        let number = self.writes;
        self.writes += 1;
        self.after_faults(&mut shared, |fault| {
            matches!(
                fault,
                Fault::VanishAtWrite(at)
                    | Fault::FailAtWrite(at)
                    | Fault::StopAtWrite(at, _) if *at == number
            )
        })?;
        shared.done.push(Done::Write(
            offset,
            data.len(),
            data.iter().all(|byte| *byte == 0)
        ));
        let drive = shared.find(&self.path).ok_or_else(gone)?;
        assert!(
            offset + data.len() as u64 <= drive.drive.identity.size,
            "written over the end"
        );
        drive.file.seek(SeekFrom::Start(offset))?;
        drive.file.write_all(data)?;
        for fault in &drive.faults {
            if let Fault::Rot(at) = fault
                && (offset..offset + data.len() as u64).contains(at)
            {
                let kept = usize::try_from(at - offset)
                    .ok()
                    .and_then(|at| data.get(at))
                    .map_or(0, |byte| !byte);
                drive.file.seek(SeekFrom::Start(*at))?;
                drive.file.write_all(&[kept])?;
            }
        }
        Ok(())
    }

    fn read_at(
        &mut self,
        offset: u64,
        buffer: &mut [u8]
    ) -> std::io::Result<()> {
        check_aligned(offset, buffer);
        let shared = Arc::clone(&self.shared);
        let mut shared = lock(&shared);
        let number = self.reads;
        self.reads += 1;
        self.after_faults(&mut shared, |fault| {
            matches!(
                fault,
                Fault::VanishAtRead(at) | Fault::StopAtRead(at, _)
                    if *at == number
            )
        })?;
        shared.done.push(Done::Read(offset, buffer.len()));
        let drive = shared.find(&self.path).ok_or_else(gone)?;
        drive.file.seek(SeekFrom::Start(offset))?;
        drive.file.read_exact(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        lock(&self.shared).done.push(Done::Flush);
        Ok(())
    }
}

/// A file on the made-up server.
#[derive(Debug, Clone)]
pub struct Page {
    /// The status it answers with.
    pub status: u16,
    /// The content.
    pub body: Vec<u8>,
    /// Its `ETag`.
    pub etag: String,
    /// After how many bytes the connection breaks, once.
    pub breaks_after: Option<usize>,
    /// How long it waits after every 64 KiB.
    pub slow: Duration,
    /// In how many seconds it says to ask again.
    pub retry_after: Option<u32>
}

impl Page {
    /// One that is simply there.
    #[must_use]
    pub fn new(body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        Self {
            status: 200,
            etag: format!("\"{}\"", hex::encode(Sha256::digest(&body))),
            body,
            breaks_after: None,
            slow: Duration::ZERO,
            retry_after: None
        }
    }

    /// An answer that is only a status.
    #[must_use]
    pub fn status(status: u16) -> Self {
        Self {
            status,
            ..Self::new("")
        }
    }
}

/// What was asked of the server: the path, and the `Range` if there was one.
pub type Asked = (String, Option<String>);

/// What the server and the test share.
#[derive(Default)]
struct Site {
    /// The files by their path.
    pages: HashMap<String, Page>,
    /// What was asked for.
    asked: Vec<Asked>
}

/// A server on this computer. Clones are the same server.
#[derive(Clone)]
pub struct Server {
    /// Its address, without a slash at the end.
    pub url: String,
    /// Its files.
    site: Arc<Mutex<Site>>
}

impl Server {
    /// Starts one, which runs until the program ends.
    ///
    /// # Panics
    ///
    /// Panics if no port is free.
    #[must_use]
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("its address");
        let site = Arc::new(Mutex::new(Site::default()));
        let served = Arc::clone(&site);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let site = Arc::clone(&served);
                std::thread::spawn(move || {
                    // A client that leaves is its own business.
                    answer(&stream, &site).ok();
                });
            }
        });
        Self {
            url: format!("http://{address}"),
            site
        }
    }

    /// Serves `page` at `path`.
    pub fn put(&self, path: &str, page: Page) {
        lock(&self.site).pages.insert(path.to_string(), page);
    }

    /// Changes the page at `path`.
    pub fn change(&self, path: &str, change: impl FnOnce(&mut Page)) {
        if let Some(page) = lock(&self.site).pages.get_mut(path) {
            change(page);
        }
    }

    /// Serves nothing at `path` any more.
    pub fn remove(&self, path: &str) {
        lock(&self.site).pages.remove(path);
    }

    /// What was asked for so far.
    #[must_use]
    pub fn asked(&self) -> Vec<Asked> {
        lock(&self.site).asked.clone()
    }
}

/// Reads a request from `stream` and answers it.
fn answer(mut stream: &TcpStream, site: &Mutex<Site>) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream).lines();
    let first = lines.next().ok_or_else(gone)??;
    let path = first.split(' ').nth(1).unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        let line = line?;
        let Some((name, value)) = line.split_once(':') else {
            break;
        };
        headers.insert(name.to_lowercase(), value.trim().to_string());
    }
    let range = headers.get("range").cloned();
    let page = {
        let mut site = lock(site);
        site.asked.push((path.clone(), range.clone()));
        let page = site.pages.get_mut(&path);
        let copy = page
            .as_deref()
            .cloned()
            .unwrap_or_else(|| Page::status(404));
        if let Some(page) = page {
            page.breaks_after = None;
        }
        copy
    };
    let start = range
        .filter(|_| headers.get("if-range") == Some(&page.etag))
        .and_then(|range| {
            range
                .strip_prefix("bytes=")?
                .strip_suffix('-')?
                .parse::<usize>()
                .ok()
        })
        .filter(|start| *start < page.body.len());
    let status = if start.is_some() { 206 } else { page.status };
    let body = page.body.get(start.unwrap_or(0)..).unwrap_or_default();
    let retry_after = page
        .retry_after
        .map(|seconds| format!("Retry-After: {seconds}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nETag: \
         {}\r\n{retry_after}Connection: close\r\n\r\n",
        body.len(),
        page.etag
    )?;
    let sent = page.breaks_after.unwrap_or(body.len()).min(body.len());
    for piece in body.get(..sent).unwrap_or_default().chunks(64 * 1024) {
        stream.write_all(piece)?;
        if !page.slow.is_zero() {
            std::thread::sleep(page.slow);
        }
    }
    stream.flush()
}

/// A key that signs releases in tests.
pub struct Signer {
    /// The secret key, armored.
    secret: Vec<u8>,
    /// The public key.
    pub cert: Cert
}

impl Signer {
    /// A new classical key.
    ///
    /// # Panics
    ///
    /// Panics if the key cannot be made.
    #[must_use]
    pub fn classical() -> Self {
        use pgp::sequoia_openpgp::cert::CertBuilder;
        use pgp::sequoia_openpgp::serialize::SerializeInto as _;
        let (cert, _) = CertBuilder::new()
            .add_userid("Test")
            .add_signing_subkey()
            .generate()
            .expect("a key");
        let secret = cert.as_tsk().armored().to_vec().expect("its text");
        Self { secret, cert }
    }

    /// A new post-quantum key.
    ///
    /// # Panics
    ///
    /// Panics if this build cannot make one.
    #[must_use]
    pub fn post_quantum() -> Self {
        let key = pgp::generate_post_quantum_key("Test", None)
            .expect("a post-quantum key");
        Self {
            cert: Cert::from_bytes(&key.public_key).expect("the key"),
            secret: key.secret_key
        }
    }

    /// The signature over `data`.
    ///
    /// # Panics
    ///
    /// Panics if signing fails.
    #[must_use]
    pub fn sign(&self, data: &[u8]) -> Vec<u8> {
        let mut file = tempfile::NamedTempFile::new().expect("a file");
        file.write_all(&self.secret).expect("the key is written");
        let path = file.path().to_str().expect("its path");
        pgp::sign_reader(&mut &*data, path, None, false).expect("signed")
    }
}

/// An image of a made-up release: the edition, the computers, the content.
pub type FakeImage<'a> = (&'a str, &'a str, Vec<u8>);

/// A made-up distribution with its own server and keys.
pub struct Publisher {
    /// The server.
    pub server: Server,
    /// The post-quantum key.
    pub post_quantum: Signer,
    /// The classical key.
    pub pgp: Signer,
    /// The releases, by their name.
    releases: Mutex<BTreeMap<String, Vec<String>>>,
    /// The distribution: Parlex, on that server.
    pub distribution: Distribution
}

impl Default for Publisher {
    fn default() -> Self {
        Self::new()
    }
}

impl Publisher {
    /// One without releases.
    ///
    /// # Panics
    ///
    /// Panics if there are no distributions, or no port is free.
    #[must_use]
    pub fn new() -> Self {
        let server = Server::start();
        let mut distribution = crate::distributions()
            .into_iter()
            .find(|d| d.id == "parlex")
            .expect("Parlex");
        distribution.release.host.clone_from(&server.url);
        let publisher = Self {
            server,
            post_quantum: Signer::post_quantum(),
            pgp: Signer::classical(),
            releases: Mutex::default(),
            distribution
        };
        publisher.publish();
        publisher
    }

    /// The distribution as the program sees it.
    ///
    /// # Panics
    ///
    /// Panics if there is no connection to be had.
    #[must_use]
    pub fn source(&self) -> Source {
        Source::in_tests(
            self.distribution.clone(),
            Web::insecure().expect("a client"),
            Trust::in_tests(
                Some(self.post_quantum.cert.clone()),
                self.pgp.cert.clone()
            )
        )
    }

    /// The path of `file` of the release `id` on the server.
    #[must_use]
    pub fn path(id: &str, file: &str) -> String {
        format!("/{id}/{file}")
    }

    /// Serves `data` as `file` of the release `id`.
    pub fn file(&self, id: &str, file: &str, data: impl Into<Vec<u8>>) {
        self.server.put(&Self::path(id, file), Page::new(data));
        let mut releases = lock(&self.releases);
        let files = releases.entry(id.to_string()).or_default();
        if !files.iter().any(|f| f == file) {
            files.push(file.to_string());
        }
        drop(releases);
        self.publish();
    }

    /// Serves `data` as `file` of the release `id`, with both signatures.
    pub fn signed(&self, id: &str, file: &str, data: &[u8]) {
        self.file(id, file, data);
        self.file(id, &format!("{file}.sig.pq"), self.post_quantum.sign(data));
        self.file(id, &format!("{file}.asc"), self.pgp.sign(data));
    }

    /// Takes the release `id` back: the server does not list it any more.
    pub fn withdraw(&self, id: &str) {
        lock(&self.releases).remove(id);
        self.publish();
    }

    /// Makes the release `id` of `channel` with `images`, as Parlex's own
    /// release job does.
    pub fn release(&self, id: &str, channel: &str, images: &[FakeImage<'_>]) {
        let mut sums = Vec::new();
        let mut described = vec![json!({
            // A type of image from the future.
            "type": "raw", "arch": "riscv64", "board": 7
        })];
        for (profile, arch, data) in images {
            let file = format!("parlex-{profile}-{id}-{arch}.iso");
            let sha512 = hex::encode(Sha512::digest(data));
            sums.push(format!("{sha512}  {file}\n"));
            described.push(json!({
                "type": "iso",
                "profile": profile,
                "arch": arch,
                "url": format!("{}{}", self.server.url, Self::path(id, &file)),
                "file": file,
                "size": data.len(),
                "sha512": sha512,
                "sha256": hex::encode(Sha256::digest(data)),
                "min_usb_size": 8_000_000,
                "surprise": true
            }));
            self.file(id, &file, data.clone());
        }
        let date: Vec<&str> = id.split('.').take(3).collect();
        let manifest = json!({
            "schema": 1,
            "id": "parlex",
            "name": "Parlex Linux",
            "version": if channel == "beta" { "1.0 Beta" } else { "1.0" },
            "release": id,
            "date": date.join("-"),
            "channel": channel,
            "images": described
        });
        self.signed(id, "release.json", manifest.to_string().as_bytes());
        self.signed(id, "SHA512SUMS", sums.concat().as_bytes());
    }

    /// Writes the server's list of releases.
    fn publish(&self) {
        let releases: Vec<_> = lock(&self.releases)
            .iter()
            .map(|(id, files)| {
                let links: Vec<_> = files
                    .iter()
                    .map(|file| {
                        json!({
                            "name": file,
                            "url": format!(
                                "{}{}",
                                self.server.url,
                                Self::path(id, file)
                            )
                        })
                    })
                    .collect();
                json!({
                    "tag_name": format!("v{id}"),
                    "upcoming_release": false,
                    "assets": { "links": links }
                })
            })
            .collect();
        self.server.put(
            &format!(
                "/api/v4/projects/{}/releases?per_page=50",
                self.distribution.release.project
            ),
            Page::new(serde_json::Value::from(releases).to_string())
        );
    }
}

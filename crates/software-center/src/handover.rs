//! One window for each desktop: what a second start was given is handed over
//! to the window that is open already.

use std::fs::{self, File, TryLockError};
use std::io::{
    self, BufRead as _, BufReader, ErrorKind, Read as _, Write as _
};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_channel::{Receiver, Sender, unbounded};
use gpui_kit::Window;
use serde::{Deserialize, Serialize};

use crate::Args;
use crate::flatpak::links::Link;

/// How long the other side may take to read or answer.
const PATIENCE: Duration = Duration::from_secs(2);

/// How often it is tried while another one starts or ends, and how long is
/// waited in between.
const TRIES: (usize, Duration) = (20, Duration::from_millis(100));

/// The longest that can be handed over, in bytes.
const LONGEST: u64 = 64 * 1024;

/// What says that it was taken.
const TAKEN: &str = "ok\n";

/// What the program was started for.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    /// What to show: a package, a file or a link.
    pub show: Option<String>,
    /// What to search for.
    pub search: Option<String>,
    /// Whether to show the updates.
    pub updates: bool,
    /// What lets a window come to the front, from the desktop.
    pub token: Option<String>
}

impl Request {
    /// What `args` ask for.
    #[must_use]
    pub fn new(args: &Args) -> Self {
        let show = args.package.as_ref().map(|text| match Link::read(text) {
            // The window that is open is in another directory.
            Link::File(path) => std::path::absolute(&path)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned(),
            _ => text.clone()
        });
        Self {
            show,
            search: args.search.clone(),
            updates: args.updates,
            token: std::env::var("XDG_ACTIVATION_TOKEN")
                .ok()
                .filter(|token| !token.is_empty())
        }
    }
}

/// What to do after a start.
#[derive(Debug)]
pub(crate) enum Start {
    /// Nothing: the window that is open has it.
    HandedOver,
    /// Open a window, which gets what later starts ask for, if they can.
    Open(Option<Receiver<Request>>)
}

/// Where the window of this desktop listens. Another desktop of the same
/// user has its own.
pub(crate) fn socket() -> Option<PathBuf> {
    let desktop = ["WAYLAND_DISPLAY", "DISPLAY"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))?;
    let desktop: String = desktop
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let name = format!("zoi-software-center-{desktop}.sock");
    // Only the user can get in there.
    Some(dirs::runtime_dir()?.join(name))
}

/// Hands `request` over to the window that listens at `socket`, or listens
/// there for the one to be opened.
pub(crate) fn start(socket: &Path, request: &Request) -> Start {
    let (tries, pause) = TRIES;
    for _ in 0..tries {
        match hand_over(socket, request) {
            Ok(()) => return Start::HandedOver,
            // It hangs. A window that does not is better than none.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::TimedOut | ErrorKind::WouldBlock
                ) =>
            {
                return Start::Open(None);
            }
            Err(_) => {}
        }
        match listen(socket) {
            Ok(Some(requests)) => return Start::Open(Some(requests)),
            Ok(None) => std::thread::sleep(pause),
            Err(_) => return Start::Open(None)
        }
    }
    Start::Open(None)
}

/// Hands `request` over to who listens at `socket`.
fn hand_over(socket: &Path, request: &Request) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    let mut answer = String::new();
    BufReader::new(stream.take(LONGEST)).read_line(&mut answer)?;
    if answer == TAKEN {
        Ok(())
    } else {
        Err(ErrorKind::UnexpectedEof.into())
    }
}

/// Listens at `socket`, unless another one does.
fn listen(socket: &Path) -> io::Result<Option<Receiver<Request>>> {
    let lock = File::create(socket.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(e)) => return Err(e)
    }
    // It is of one that ended.
    match fs::remove_file(socket) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    let (tell, told) = unbounded();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if !take(&stream, &tell) {
                break;
            }
        }
        // Nobody may connect any more once another one can listen.
        drop(listener);
        drop(lock);
    });
    Ok(Some(told))
}

/// Passes on what comes from `stream`; `false` once there is no window.
fn take(stream: &UnixStream, tell: &Sender<Request>) -> bool {
    let read = || -> io::Result<Request> {
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        let mut line = String::new();
        BufReader::new(stream.take(LONGEST)).read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    };
    let Ok(request) = read() else {
        return true;
    };
    if tell.try_send(request).is_err() {
        return false;
    }
    // It has it, whether or not it still waits for the answer.
    let mut answer = stream;
    let _ = answer.write_all(TAKEN.as_bytes());
    true
}

/// Brings `window` to the front, with the `token` the desktop gave to who
/// asked for that. Without one, the desktop may only point at the window.
pub(crate) fn raise(window: &Window, token: Option<&str>) {
    let is_raised =
        token.is_some_and(|token| wayland::activate(window, token).is_some());
    if !is_raised {
        window.activate_window();
    }
}

/// Raising a window on Wayland with a token from outside, which GPUI only
/// does for the first window.
mod wayland {
    use gpui_kit::Window;
    use raw_window_handle::{
        HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle
    };
    use wayland_client::backend::{Backend, ObjectId};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{
        Connection, Dispatch, Proxy as _, QueueHandle, delegate_noop
    };
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

    /// It waits for no events.
    struct Deaf;

    impl Dispatch<WlRegistry, GlobalListContents> for Deaf {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>
        ) {
        }
    }

    delegate_noop!(Deaf: XdgActivationV1);

    /// Raises `window` with `token`; `None` where that cannot be asked for.
    pub(super) fn activate(window: &Window, token: &str) -> Option<()> {
        let display = HasDisplayHandle::display_handle(window).ok()?.as_raw();
        let handle = HasWindowHandle::window_handle(window).ok()?.as_raw();
        let (
            RawDisplayHandle::Wayland(display),
            RawWindowHandle::Wayland(handle)
        ) = (display, handle)
        else {
            return None;
        };
        // SAFETY: GPUI's connection stays open as long as `window`, which is
        // borrowed until this returns, and nothing made of it is kept.
        let backend = unsafe {
            Backend::from_foreign_display(display.display.as_ptr().cast())
        };
        let connection = Connection::from_backend(backend);
        // SAFETY: it is the surface of `window`, as above.
        let id = unsafe {
            ObjectId::from_ptr(
                WlSurface::interface(),
                handle.surface.as_ptr().cast()
            )
        }
        .ok()?;
        let surface = WlSurface::from_id(&connection, id).ok()?;
        let (globals, queue) = registry_queue_init::<Deaf>(&connection).ok()?;
        let activation: Option<XdgActivationV1> =
            globals.bind(&queue.handle(), 1..=1, ()).ok();
        if let Some(activation) = &activation {
            activation.activate(token.to_string(), &surface);
            activation.destroy();
        }
        globals.destroy();
        let flushed = connection.flush().ok();
        activation.and(flushed)
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use tempfile::tempdir;

    use super::*;

    /// A request to show `what`.
    fn show(what: &str) -> Request {
        Request {
            show: Some(what.to_string()),
            token: Some("token".to_string()),
            ..Request::default()
        }
    }

    /// What the first start listens to.
    fn first(socket: &Path) -> Receiver<Request> {
        match start(socket, &Request::default()) {
            Start::Open(Some(requests)) => requests,
            other => panic!("{other:?}")
        }
    }

    #[test]
    fn a_second_start_opens_no_window() {
        let dir = tempdir().expect("a directory");
        let socket = dir.path().join("window.sock");
        let requests = first(&socket);
        for what in ["/a file.flatpakref", "appstream:org.gimp.GIMP"] {
            let second = start(&socket, &show(what));
            assert!(matches!(second, Start::HandedOver), "{second:?}");
            assert_eq!(requests.try_recv().ok(), Some(show(what)));
        }
    }

    #[test]
    fn one_that_ended_is_followed_by_a_new_window() {
        let dir = tempdir().expect("a directory");
        let socket = dir.path().join("window.sock");
        // As after a crash.
        drop(UnixListener::bind(&socket).expect("a socket"));
        let requests = first(&socket);
        // It ends while it is asked.
        drop(requests);
        let requests = first(&socket);
        assert!(matches!(start(&socket, &show("btop")), Start::HandedOver));
        assert_eq!(requests.try_recv().ok(), Some(show("btop")));
    }

    #[test]
    fn nonsense_does_not_end_it() {
        let dir = tempdir().expect("a directory");
        let socket = dir.path().join("window.sock");
        let requests = first(&socket);
        let mut stream = UnixStream::connect(&socket).expect("it listens");
        stream.write_all(b"hello\n").expect("it reads");
        drop(stream);
        assert!(matches!(start(&socket, &show("btop")), Start::HandedOver));
        assert_eq!(requests.try_recv().ok(), Some(show("btop")));
    }

    #[test]
    fn a_file_is_found_from_any_directory() {
        let of = |text: &str| {
            Request::new(&Args::parse_from(["zoi-software-center", text])).show
        };
        let here = std::env::current_dir().expect("a directory");
        let file = here.join("app.flatpakref").to_string_lossy().into_owned();
        assert_eq!(of("app.flatpakref"), Some(file));
        for text in ["main/btop", "appstream:org.gimp.GIMP", "https://a.b/c"] {
            assert_eq!(of(text).as_deref(), Some(text));
        }
    }
}

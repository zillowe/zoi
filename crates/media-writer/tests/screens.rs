//! Renders every page offscreen, in the light and in the dark theme, on
//! made-up drives and a made-up distribution, and saves each as a PNG in
//! `$ZOI_SCREENS_DIR` (nothing is rendered without it). It needs GPUI's
//! offscreen renderer (WGPU, so a Vulkan driver such as Mesa's lavapipe) and
//! the main thread: it is a test target without the standard harness.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{GB, NEWEST, STICK, Stage, iso};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext,
    Window, px, size
};
use zoi_media::drive::{Bus, Drive, DriveError};
use zoi_media::job::{Progress, Step};
use zoi_media::testing::{Page, Publisher, Signer, stick};
use zoi_media::write::WriteError;
use zoi_media::{Error, Fallback, SignedBy};
use zoios_media_writer::app::{
    Load, MediaWriter, NoImage, Purpose, Question, Screen, Subject
};
use zoios_media_writer::settings::Appearance;
use zoios_media_writer::{ASSETS, theme};

/// What takes the window one step further. All that this begins has ended
/// before the next one.
type Go = fn(&mut MediaWriter, &mut Window, &mut Context<MediaWriter>);

/// The size of a real image.
const IMAGE: u64 = 2_900_000_000;

/// The output of a task already run to completion.
fn ready<T: 'static>(task: gpui_kit::Task<T>) -> T {
    use std::future::Future as _;
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the task has not finished")
    }
}

/// The screenshots' context: a headless app with the real renderer.
struct Shots {
    /// The app.
    cx: HeadlessAppContext,
    /// Where the PNG files go.
    dir: PathBuf
}

impl Shots {
    /// Opens a window on `stage`, takes it through `steps` with `file` as
    /// the user's own, and saves what it shows in every theme.
    fn shot(
        &mut self,
        name: &str,
        stage: &Stage,
        file: Option<&PathBuf>,
        steps: &[Go]
    ) {
        for (theme, appearance) in [
            ("light", Appearance::Light),
            ("dark", Appearance::Dark),
            ("night", Appearance::Night)
        ] {
            let mut options = stage.options();
            // Each window is the first.
            options.settings = None;
            let opening = self.cx.update(|cx| {
                gpui_kit::open_window(
                    gpui_kit::WindowOptions {
                        window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                            gpui_kit::Bounds {
                                origin: gpui_kit::Point::default(),
                                size: size(px(860.), px(720.))
                            }
                        )),
                        focus: true,
                        show: false,
                        ..Default::default()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| {
                            let mut writer =
                                MediaWriter::new(options, window, cx);
                            writer.settings.appearance = appearance;
                            writer.apply_appearance(window, cx);
                            writer
                        })
                    }
                )
            });
            self.cx.run_until_parked();
            let (handle, view): (AnyWindowHandle, Entity<MediaWriter>) =
                ready(opening).expect("the window opens");
            if let Some(file) = file.cloned() {
                view.update(&mut self.cx, |w, cx| w.take_file(file, cx));
                self.cx.run_until_parked();
            }
            for step in steps {
                self.cx
                    .update_window(handle, |_, window, cx| {
                        view.update(cx, |w, cx| step(w, window, cx));
                    })
                    .expect("the window updates");
                self.cx.run_until_parked();
            }
            for _ in 0..4 {
                self.cx
                    .update_window(handle, |_, window, cx| {
                        window.render_frame(cx);
                    })
                    .expect("the window renders");
                self.cx.run_until_parked();
            }
            let image = self
                .cx
                .capture_screenshot(handle)
                .expect("offscreen rendering must be available");
            let path = self.dir.join(format!("{name}-{theme}.png"));
            image.save(&path).expect("the screenshot is written");
            println!("wrote {}", path.display());
            self.cx
                .update_window(handle, |_, window, _| window.remove_window())
                .expect("the window closes");
            self.cx.run_until_parked();
        }
    }
}

/// A stick that the system calls `name`.
fn drive(name: &str, vendor: &str, model: &str, size: u64) -> Drive {
    let mut drive = stick(name, vendor, model, size);
    drive.identity.path = format!("/dev/{name}");
    drive
}

/// Chooses Parlex Linux.
fn parlex(w: &mut MediaWriter, _: &mut Window, cx: &mut Context<MediaWriter>) {
    w.choose_distribution(0, cx);
}

/// Makes the made-up images as large as real ones.
fn real_sizes(
    w: &mut MediaWriter,
    _: &mut Window,
    _: &mut Context<MediaWriter>
) {
    if let Load::Ready(offers) = &mut w.offers {
        for image in &mut offers.best.images {
            image.size = Some(IMAGE);
            image.min_drive = 4 * GB;
        }
    }
}

/// Gets the image.
fn get(w: &mut MediaWriter, _: &mut Window, cx: &mut Context<MediaWriter>) {
    w.get_image(cx);
}

/// Makes the image that was got as large as a real one.
fn real_size(
    w: &mut MediaWriter,
    _: &mut Window,
    _: &mut Context<MediaWriter>
) {
    if let Load::Ready(checked) = &mut w.checked {
        checked.size = IMAGE;
    }
}

/// Goes to the drives.
fn drives(w: &mut MediaWriter, _: &mut Window, cx: &mut Context<MediaWriter>) {
    w.choose_drive_for(Purpose::Write, cx);
}

/// Chooses the first drive.
fn first(w: &mut MediaWriter, _: &mut Window, cx: &mut Context<MediaWriter>) {
    w.choose_drive(0, cx);
}

/// Has a job run at `step` for some seconds.
fn runs(w: &mut MediaWriter, step: Step, done: u64, speed: u64) {
    let start = Instant::now();
    for second in 0..=8 {
        w.pace.note(
            start + Duration::from_secs(second),
            Progress {
                step,
                done: done + second * speed,
                total: IMAGE
            }
        );
    }
}

/// How the steps to a chosen drive begin.
const TO_DRIVE: [Go; 6] = [parlex, real_sizes, get, real_size, drives, first];

/// `TO_DRIVE` and then `more`.
fn then(more: Go) -> Vec<Go> {
    TO_DRIVE.into_iter().chain([more]).collect()
}

/// The first pages.
fn shoot_images(shots: &mut Shots) {
    let stage = Stage::new();
    shots.shot("start", &stage, None, &[]);
    shots.shot(
        "release-loading",
        &stage,
        None,
        &[|w, _, cx| {
            w.go(Screen::Release, cx);
        }]
    );
    shots.shot("release", &stage, None, &[parlex, real_sizes]);
    shots.shot(
        "release-others",
        &stage,
        None,
        &[parlex, real_sizes, |w, _, _| w.lists_others = true]
    );
    shots.shot(
        "release-older",
        &stage,
        None,
        &[parlex, real_sizes, |w, _, _| {
            w.newer = zoi_media::release::ReleaseId::parse("2027.02.08");
        }]
    );
    shots.shot(
        "release-offline",
        &stage,
        None,
        &[parlex, |w, _, _| {
            w.offers = Load::Failed(Error::Unreachable {
                host: "gitlab.com".to_string(),
                detail: "no address was found for gitlab.com".to_string()
            });
        }]
    );
    shots.shot(
        "downloading",
        &stage,
        None,
        &[parlex, real_sizes, get, |w, _, _| {
            w.checked = Load::Loading;
            w.getting = true;
            runs(w, Step::Downloading, 1_100_000_000, 11_000_000);
        }]
    );
    shots.shot(
        "image-ready",
        &stage,
        None,
        &[parlex, real_sizes, get, real_size]
    );
    shots.shot(
        "image-older-signature",
        &stage,
        None,
        &[parlex, real_sizes, get, real_size, |w, _, _| {
            if let Some(Subject::Release { signed_by, .. }) = &mut w.subject {
                *signed_by = SignedBy::Pgp(Some(Fallback::Missing));
            }
        }]
    );
    shots.shot(
        "image-damaged",
        &stage,
        None,
        &[parlex, get, |w, _, _| {
            w.checked = Load::Failed(NoImage::Error(Error::WrongChecksum {
                file: format!("parlex-plasma-{NEWEST}-amd64.iso")
            }));
        }]
    );
    let known = iso(&format!("PARLEX_plasma_{NEWEST}"), true);
    let known = stage.file("parlex.iso", &known);
    shots.shot("file-known", &stage, Some(&known), &[real_size]);
    let unknown = stage.file("other-linux.iso", &iso("OTHER_LINUX", true));
    shots.shot("file-unknown", &stage, Some(&unknown), &[real_size]);
    let pretends = iso("PARLEX_PLASMA_2099", false);
    let pretends = stage.file("parlex-2099.iso", &pretends);
    shots.shot("file-pretends", &stage, Some(&pretends), &[real_size]);
    let letter = stage.file("letter.iso", b"Dear reader");
    shots.shot("file-other", &stage, Some(&letter), &[]);
    shots.shot(
        "settings",
        &stage,
        None,
        &[|w, _, cx| {
            w.open_settings(cx);
            w.cached = IMAGE;
        }]
    );

    let forged = Stage::new();
    let path = Publisher::path(NEWEST, "release.json.sig.pq");
    let other = Signer::post_quantum().sign(b"something");
    forged.publisher.server.put(&path, Page::new(other));
    shots.shot("release-forged", &forged, None, &[parlex]);
}

/// The pages about drives.
fn shoot_drives(shots: &mut Shots) {
    let stage = Stage::new();
    stage
        .drives
        .change(STICK, |d| d.identity.path = "/dev/sdb".to_string());
    let mut card = drive("sdc", "Generic", "SD Reader", 64 * GB);
    card.identity.bus = Bus::Card;
    stage.drives.plug(card);
    stage.drives.plug(drive("sdd", "Old", "Stick", 2 * GB));
    stage.drives.plug(drive("sde", "WD", "Passport", 2000 * GB));
    let mut locked = drive("sdf", "Locked", "Stick", 8 * GB);
    locked.read_only = true;
    stage.drives.plug(locked);
    shots.shot("drives", &stage, None, &TO_DRIVE);
    shots.shot(
        "drives-all",
        &stage,
        None,
        &then(|w, _, cx| w.show_all_drives(true, cx))
    );
    shots.shot(
        "drive-gone",
        &stage,
        None,
        &then(|w, _, _| {
            w.drive = None;
            w.drive_gone = true;
        })
    );
    shots.shot("erase", &stage, None, &then(|w, _, cx| w.ask_to_erase(cx)));
    shots.shot(
        "writing",
        &stage,
        None,
        &then(|w, _, cx| {
            w.go(Screen::Work, cx);
            runs(w, Step::Writing, 1_200_000_000, 24_000_000);
        })
    );
    shots.shot(
        "reading-back",
        &stage,
        None,
        &then(|w, _, cx| {
            w.go(Screen::Work, cx);
            runs(w, Step::ReadingBack, 700_000_000, 90_000_000);
        })
    );
    shots.shot(
        "stop",
        &stage,
        None,
        &then(|w, _, cx| {
            w.go(Screen::Work, cx);
            runs(w, Step::Writing, 1_200_000_000, 24_000_000);
            w.ask(Question::Stop, cx);
        })
    );
    shots.shot(
        "done",
        &stage,
        None,
        &then(|w, _, cx| {
            w.take_outcome(Ok(()), cx);
        })
    );
    shots.shot(
        "read-back-wrong",
        &stage,
        None,
        &then(|w, _, cx| {
            w.take_outcome(Err(WriteError::ReadBack), cx);
        })
    );
    shots.shot(
        "in-use",
        &stage,
        None,
        &then(|w, _, cx| {
            let detail = "/dev/sdb1 is mounted at /run/media/ana/PHOTOS";
            let error = DriveError::InUse(detail.to_string());
            w.take_outcome(Err(WriteError::Drive(error)), cx);
        })
    );
    let restore: Go = |w, _, cx| {
        w.ejected =
            Some(stick("b", "Kingston", "DataTraveler", 16 * GB).identity);
        w.choose_drive_for(Purpose::Restore, cx);
    };
    shots.shot("restore", &stage, None, &[restore, first]);
    shots.shot(
        "restored",
        &stage,
        None,
        &[restore, first, |w, _, cx| {
            w.take_outcome(Ok(()), cx);
        }]
    );
    stage.drives.set_broken(Some(DriveError::NoService(
        "org.freedesktop.UDisks2 is not there".to_string()
    )));
    shots.shot("drives-no-service", &stage, None, &[restore]);
    let none = Stage::new();
    none.drives.unplug(STICK);
    shots.shot("drives-none", &none, None, &TO_DRIVE);
}

/// A context to draw in.
fn context() -> HeadlessAppContext {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(ASSETS),
        gpui_kit::platform::current_headless_renderer
    );
    cx.update(|cx| {
        theme::install(napled::ThemeMode::Dark, cx);
        // What opens is there at once.
        cx.set_reduce_motion(true);
    });
    cx
}

fn main() {
    let Some(dir) = std::env::var_os("ZOI_SCREENS_DIR").map(PathBuf::from)
    else {
        println!(
            "screens: skipped; set ZOI_SCREENS_DIR to render every page there"
        );
        return;
    };
    std::fs::create_dir_all(&dir).expect("the screenshots' directory");
    let mut shots = Shots { cx: context(), dir };
    shoot_images(&mut shots);
    shoot_drives(&mut shots);
}

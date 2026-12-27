//! The window driven by clicking and typing, on made-up drives and a made-up
//! distribution: where it goes, what it says, and what it does to a drive.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{GB, NEWEST, STICK, Stage, iso};
use gpui_kit::base::Root;
use gpui_kit::base::test_support::snapshots;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, ElementId, Entity, KeyDownEvent, KeyUpEvent,
    Keystroke, Role, SharedString, TestAppContext, VisualTestContext, Window,
    WindowHandle, px, size
};
use napled::ThemeMode;
use zoi_media::drive::DriveError;
use zoi_media::job::{Progress, Step};
use zoi_media::own_file::Verdict;
use zoi_media::release::ReleaseId;
use zoi_media::testing::{Done, Fault, Page, Publisher, Signer, stick};
use zoi_media::write::{HEAD, WriteError};
use zoi_media::{Error, Fallback, SignedBy};
use zoios_media_writer::app::{
    Checked, Load, MediaWriter, NoImage, Purpose, Question, Screen, Subject
};
use zoios_media_writer::settings::{Appearance, Settings};
use zoios_media_writer::theme;

/// An open window.
struct Opened {
    /// The window.
    window: WindowHandle<Root>,
    /// What is in it.
    writer: Entity<MediaWriter>
}

impl Opened {
    /// Changes the writer and draws a frame, and leaves what it began in the
    /// background waiting.
    fn update_only<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(
            &mut MediaWriter,
            &mut Window,
            &mut Context<MediaWriter>
        ) -> R
    ) -> R {
        let writer = self.writer.clone();
        cx.update_window(self.window.into(), |_, window, cx| {
            let result = writer.update(cx, |w, cx| f(w, window, cx));
            window.render_frame(cx);
            result
        })
        .expect("the window is open")
    }

    /// Changes the writer, draws a frame, and waits until all is done.
    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(
            &mut MediaWriter,
            &mut Window,
            &mut Context<MediaWriter>
        ) -> R
    ) -> R {
        let result = self.update_only(cx, f);
        cx.run_until_parked();
        result
    }

    /// Runs `f` on the window (clicks, typing), after a fresh frame.
    fn window<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R
    ) -> R {
        let result = cx
            .update_window(self.window.into(), |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .expect("the window is open");
        cx.run_until_parked();
        result
    }

    /// Clicks `id`.
    fn click(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
        self.window(cx, |window, cx| window.click(id, cx));
    }

    /// Clicks the choice at `at` of `list`.
    fn choose(&self, cx: &mut TestAppContext, list: &'static str, at: usize) {
        self.click(cx, choice(list, at));
    }

    /// Presses `keys`.
    fn press(&self, cx: &mut TestAppContext, keys: &'static str) {
        self.window(cx, |window, cx| window.press(keys, cx));
    }

    /// Presses Tab until `id` has the focus.
    fn tab_to(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
        let id = id.into();
        for _ in 0..30 {
            if self.has_focus(cx, id.clone()) {
                return;
            }
            self.press(cx, "tab");
        }
        panic!("Tab does not get to {id:?}");
    }

    /// Whether `id` has the focus.
    fn has_focus(
        &self,
        cx: &mut TestAppContext,
        id: impl Into<ElementId>
    ) -> bool {
        self.window(cx, |window, _| {
            window
                .try_find(id)
                .is_some_and(|found| found.focused() == Some(true))
        })
    }

    /// Whether `id` is shown.
    fn shows(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) -> bool {
        self.window(cx, |window, _| window.try_find(id).is_some())
    }

    /// Whether the button `id` is there and can be pressed.
    fn can_press(&self, cx: &mut TestAppContext, id: &'static str) -> bool {
        self.window(cx, |window, _| {
            window
                .try_find(id)
                .is_some_and(|found| found.disabled() != Some(true))
        })
    }

    /// What a screen reader says of `id`.
    fn label(&self, cx: &mut TestAppContext, id: &'static str) -> String {
        self.window(cx, |window, _| {
            window.find(id).label().unwrap_or_default().to_string()
        })
    }

    /// What the writer holds.
    fn read<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&MediaWriter) -> R
    ) -> R {
        self.writer.read_with(cx, |w, _| f(w))
    }

    /// Where it is.
    fn screen(&self, cx: &mut TestAppContext) -> Screen {
        self.read(cx, |w| w.screen)
    }

    /// Goes to the drives with the newest release.
    fn go_to_drives(&self, cx: &mut TestAppContext) {
        self.click(cx, "distribution-parlex");
        self.click(cx, "get");
        self.click(cx, "next");
        assert_eq!(self.screen(cx), Screen::Drive);
    }

    /// Lets the time pass after which it looks for drives again.
    fn wait(cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
    }
}

/// The id of the choice at `at` of `list`.
fn choice(list: &'static str, at: usize) -> ElementId {
    (ElementId::from(list), SharedString::from(at.to_string())).into()
}

/// Opens a window on `stage`.
fn open(stage: &Stage, cx: &mut TestAppContext) -> Opened {
    cx.update(|cx| {
        theme::install(ThemeMode::Dark, cx);
        // What opens is there at once.
        cx.set_reduce_motion(true);
    });
    let mut built = None;
    let options = stage.options();
    let window = cx.open_window(size(px(860.), px(1400.)), |window, cx| {
        let writer = cx.new(|cx| MediaWriter::new(options, window, cx));
        built = Some(writer.clone());
        Root::new(writer, window, cx)
    });
    let writer = built.expect("the window ran its builder");
    cx.run_until_parked();
    Opened { window, writer }
}

/// Whether nothing was done to a drive that changes it.
fn untouched(stage: &Stage) -> bool {
    stage.drives.done() == Vec::new()
}

#[gpui_kit::test]
fn a_release_gets_on_a_drive_and_off_again(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.click(cx, "distribution-parlex");
    assert_eq!(opened.screen(cx), Screen::Release);
    // KDE Plasma for PCs of the newest release, without a choice made.
    let chosen = opened.read(cx, |w| {
        (
            w.release.clone().map(|id| id.to_string()),
            w.profile.clone(),
            w.arch.clone()
        )
    });
    assert_eq!(
        chosen,
        (
            Some(NEWEST.to_string()),
            "plasma".to_string(),
            "amd64".to_string()
        )
    );
    opened.click(cx, "get");
    assert_eq!(opened.screen(cx), Screen::Check);
    assert!(opened.shows(cx, "checksum"));
    assert_eq!(
        opened.label(cx, "signed"),
        "Signed by Zillowe (post-quantum signature)"
    );
    assert!(!opened.shows(cx, "fallback"));
    opened.click(cx, "next");
    // The only drive is not chosen by itself.
    assert_eq!(opened.read(cx, |w| w.drive.clone()), None);
    assert!(!opened.can_press(cx, "write"));
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    assert_eq!(opened.label(cx, "question"), "Erase SanDisk Ultra (32 GB)?");
    assert!(untouched(&stage));
    opened.click(cx, "yes");
    assert_eq!(opened.screen(cx), Screen::End);
    assert_eq!(opened.read(cx, |w| w.outcome.clone()), Ok(()));
    let image = iso(&format!("PARLEX_plasma_{NEWEST}"), true);
    assert!(stage.drives.bytes(STICK, 0, image.len()) == image);
    assert_eq!(stage.drives.done().last(), Some(&Done::Eject));

    // It was ejected: it has to be plugged in again.
    stage.drives.unplug(STICK);
    opened.click(cx, "make-normal");
    assert!(opened.shows(cx, "replug"));
    // Another drive is not that one.
    stage
        .drives
        .plug(stick("b", "Kingston", "DataTraveler", 16 * GB));
    Opened::wait(cx);
    assert!(opened.shows(cx, "replug"));
    stage.drives.unplug("/dev/fake-b");
    // It gets another number, and maybe another name.
    let mut again = stick("a", "SanDisk", "Ultra", 32 * GB);
    again.identity.sequence = Some(8);
    stage.drives.plug(again);
    Opened::wait(cx);
    assert!(!opened.shows(cx, "replug"));
    assert_eq!(opened.read(cx, |w| w.purpose), Purpose::Restore);
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    opened.click(cx, "yes");
    assert!(opened.shows(cx, "restored"));
    assert!(
        stage
            .drives
            .done()
            .contains(&Done::Format("USB".to_string()))
    );
    opened.click(cx, "restart");
    assert_eq!(opened.screen(cx), Screen::Start);
}

#[gpui_kit::test]
fn all_of_it_works_with_the_keyboard(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.tab_to(cx, "distribution-parlex");
    opened.press(cx, "enter");
    assert_eq!(opened.screen(cx), Screen::Release);
    // The arrows choose, as in every group of choices.
    opened.tab_to(cx, choice("profiles", 0));
    opened.press(cx, "down");
    assert_eq!(opened.read(cx, |w| w.profile.clone()), "minimal");
    opened.tab_to(cx, "get");
    opened.press(cx, "enter");
    opened.tab_to(cx, "next");
    opened.press(cx, "enter");
    opened.tab_to(cx, choice("drives", 0));
    opened.press(cx, "space");
    assert!(opened.read(cx, |w| w.drive.is_some()));
    opened.tab_to(cx, "write");
    opened.press(cx, "enter");
    assert!(
        opened.has_focus(cx, "no"),
        "the harmless answer comes first"
    );
    opened.press(cx, "tab");
    assert!(opened.has_focus(cx, "yes"));
    opened.press(cx, "enter");
    assert_eq!(opened.screen(cx), Screen::End);
    assert_eq!(opened.read(cx, |w| w.outcome.clone()), Ok(()));
}

#[gpui_kit::test]
fn nothing_is_written_without_a_yes(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    opened.choose(cx, "drives", 0);
    // Without a question there is nothing to say yes to.
    opened.update(cx, |w, _, cx| w.answer_yes(cx));
    for no in ["enter", "escape", "click"] {
        opened.click(cx, "write");
        assert_eq!(opened.read(cx, |w| w.question), Some(Question::Erase));
        if no == "click" {
            opened.click(cx, "no");
        } else {
            opened.press(cx, no);
        }
        assert_eq!(opened.read(cx, |w| w.question), None, "{no}");
        assert_eq!(opened.screen(cx), Screen::Drive, "{no}");
        assert!(untouched(&stage), "{no}");
        assert!(opened.has_focus(cx, "write"), "{no}: the focus goes back");
    }
}

#[gpui_kit::test]
fn tab_stays_in_the_question(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    for keys in ["tab", "shift-tab"] {
        for _ in 0..5 {
            opened.press(cx, keys);
            let inside = opened.update(cx, |w, window, cx| {
                w.over.contains_focused(window, cx)
            });
            assert!(inside, "{keys} left the question");
        }
    }
}

#[gpui_kit::test]
fn an_unplugged_drive_takes_the_question_with_it(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    stage.drives.unplug(STICK);
    Opened::wait(cx);
    assert_eq!(opened.read(cx, |w| w.question), None);
    assert!(opened.shows(cx, "gone"));
    assert!(!opened.can_press(cx, "write"));

    // One that comes in its place is not the one that was chosen.
    stage.drives.plug(stick("a", "SanDisk", "Ultra", 32 * GB));
    Opened::wait(cx);
    opened.choose(cx, "drives", 0);
    assert!(!opened.shows(cx, "gone"));
    opened.click(cx, "write");
    stage.drives.unplug(STICK);
    let mut other = stick("a", "SanDisk", "Ultra", 32 * GB);
    other.identity.serial = "another".to_string();
    stage.drives.plug(other);
    Opened::wait(cx);
    assert_eq!(
        opened.read(cx, |w| (w.question, w.drive.clone())),
        (None, None)
    );
    assert!(untouched(&stage));
}

#[gpui_kit::test]
fn drives_show_up_by_themselves(cx: &mut TestAppContext) {
    let stage = Stage::new();
    stage.drives.unplug(STICK);
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    assert!(!opened.shows(cx, choice("drives", 0)));
    stage
        .drives
        .plug(stick("b", "Kingston", "DataTraveler", 16 * GB));
    Opened::wait(cx);
    assert!(opened.shows(cx, choice("drives", 0)));
    // The service for them goes away and comes back.
    stage
        .drives
        .set_broken(Some(DriveError::NoService("no".to_string())));
    Opened::wait(cx);
    assert!(opened.shows(cx, "trouble"));
    stage.drives.set_broken(None);
    opened.click(cx, "again");
    assert!(opened.shows(cx, choice("drives", 0)));
}

#[gpui_kit::test]
fn a_drive_that_is_too_small_cannot_be_chosen(cx: &mut TestAppContext) {
    let stage = Stage::new();
    stage.drives.plug(stick("b", "Old", "Stick", 3 << 20));
    stage
        .drives
        .plug(stick("c", "Older", "Stick", (3 << 20) - 512));
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    let at = |opened: &Opened, cx: &mut TestAppContext, model: &str| {
        opened.read(cx, |w| {
            w.choices()
                .drives
                .iter()
                .position(|d| d.identity.vendor == model)
                .expect("it is listed")
        })
    };
    let (small, exact) = (at(&opened, cx, "Older"), at(&opened, cx, "Old"));
    opened.choose(cx, "drives", small);
    opened.update(cx, |w, _, cx| w.choose_drive(small, cx));
    assert_eq!(opened.read(cx, |w| w.drive.clone()), None);
    opened.choose(cx, "drives", exact);
    assert!(opened.read(cx, |w| w.drive.is_some()));
}

#[gpui_kit::test]
fn large_drives_are_behind_a_switch(cx: &mut TestAppContext) {
    let stage = Stage::new();
    stage.drives.plug(stick("b", "WD", "Passport", 2000 * GB));
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    assert_eq!(opened.read(cx, |w| w.choices().drives.len()), 1);
    opened.click(cx, "all-drives");
    let large = opened.read(cx, |w| {
        w.choices()
            .drives
            .iter()
            .position(|d| d.identity.vendor == "WD")
            .expect("it is listed now")
    });
    opened.choose(cx, "drives", large);
    opened.click(cx, "write");
    let said = opened.window(cx, |window, _| {
        let question = window.find("question");
        question.description().unwrap_or_default().to_string()
    });
    assert!(said.contains("looks like a hard drive"), "{said}");
    opened.click(cx, "no");
    // Hidden again, it is not chosen any more, and did not go away.
    opened.click(cx, "all-drives");
    assert_eq!(opened.read(cx, |w| w.drive.clone()), None);
    assert!(!opened.shows(cx, "gone"));
    assert!(!opened.can_press(cx, "write"));
}

#[gpui_kit::test]
fn a_wrong_signature_ends_it(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let list = Publisher::path(NEWEST, "release.json.sig.pq");
    let other = Signer::post_quantum().sign(b"something");
    stage.publisher.server.put(&list, Page::new(other));
    let opened = open(&stage, cx);
    opened.click(cx, "distribution-parlex");
    assert!(opened.read(cx, |w| matches!(
        w.offers,
        Load::Failed(Error::WrongSignature { .. })
    )));
    assert!(opened.shows(cx, "trouble"));
    // Neither again nor on.
    assert!(!opened.shows(cx, "again"));
    assert!(!opened.shows(cx, "get"));
}

#[gpui_kit::test]
fn a_damaged_download_is_got_again(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let path =
        Publisher::path(NEWEST, &format!("parlex-plasma-{NEWEST}-amd64.iso"));
    let good = iso(&format!("PARLEX_plasma_{NEWEST}"), true);
    let mut bad = good.clone();
    bad.reverse();
    stage.publisher.server.put(&path, Page::new(bad));
    let opened = open(&stage, cx);
    opened.click(cx, "distribution-parlex");
    opened.click(cx, "get");
    assert!(opened.shows(cx, "trouble"));
    assert!(!opened.shows(cx, "next"));
    opened.update(cx, |w, _, cx| w.choose_drive_for(Purpose::Write, cx));
    assert_eq!(
        opened.screen(cx),
        Screen::Check,
        "there is nothing to write"
    );
    stage.publisher.server.put(&path, Page::new(good));
    opened.click(cx, "again");
    assert!(opened.shows(cx, "checksum"));
}

#[gpui_kit::test]
fn an_older_release_than_before_is_agreed_to(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.click(cx, "distribution-parlex");
    assert!(!opened.shows(cx, "older"));
    opened.click(cx, "back");
    stage.publisher.withdraw(NEWEST);
    opened.click(cx, "distribution-parlex");
    assert!(opened.shows(cx, "older"));
    assert!(!opened.can_press(cx, "get"));
    opened.update(cx, |w, _, cx| w.get_image(cx));
    assert_eq!(opened.screen(cx), Screen::Release);
    // It is not forgotten by looking again.
    opened.click(cx, "back");
    opened.click(cx, "distribution-parlex");
    assert!(opened.shows(cx, "older"));
    opened.click(cx, "accept-older");
    assert!(!opened.shows(cx, "older"));
    opened.click(cx, "back");
    opened.click(cx, "distribution-parlex");
    assert!(!opened.shows(cx, "older"), "it was agreed to");
    opened.click(cx, "get");
    assert!(opened.shows(cx, "checksum"));
}

#[gpui_kit::test]
fn the_older_signature_is_enough_and_said(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let path = Publisher::path(NEWEST, "release.json.sig.pq");
    stage.publisher.server.put(&path, Page::status(404));
    let opened = open(&stage, cx);
    opened.click(cx, "distribution-parlex");
    opened.click(cx, "get");
    assert!(opened.shows(cx, "fallback"));
    assert_eq!(
        opened.label(cx, "signed"),
        "Signed by Zillowe (PGP signature)"
    );
    // The other reason for it is said, too.
    opened.update(cx, |w, _, _| {
        if let Some(Subject::Release { signed_by, .. }) = &mut w.subject {
            assert_eq!(*signed_by, SignedBy::Pgp(Some(Fallback::Missing)));
            *signed_by = SignedBy::Pgp(Some(Fallback::CannotCheck));
        }
    });
    assert!(opened.shows(cx, "fallback"));
    assert!(opened.can_press(cx, "next"));
}

#[gpui_kit::test]
fn other_versions_can_be_chosen(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.click(cx, "distribution-parlex");
    assert!(!opened.shows(cx, choice("releases", 1)));
    opened.choose(cx, "profiles", 1);
    opened.click(cx, "others");
    opened.choose(cx, "releases", 1);
    let chosen = opened.read(cx, |w| {
        (
            w.release.clone(),
            w.chosen_image().map(|image| image.file.clone())
        )
    });
    // The desktop that was chosen stays.
    assert_eq!(
        chosen,
        (
            ReleaseId::parse("2027.01.15"),
            Some("parlex-minimal-2027.01.15-amd64.iso".to_string())
        )
    );
    assert!(!opened.shows(cx, "old"));
    opened.update(cx, |w, _, _| {
        w.options.today = jiff::civil::date(2027, 9, 1);
    });
    assert!(opened.shows(cx, "old"));
}

/// Takes `file` and returns what was found out about it.
fn take(
    opened: &Opened,
    cx: &mut TestAppContext,
    file: PathBuf
) -> Load<Checked, NoImage> {
    opened.update(cx, |w, _, cx| w.take_file(file, cx));
    assert_eq!(opened.screen(cx), Screen::Check);
    opened.read(cx, |w| w.checked.clone())
}

/// The verdict on a file that was taken.
fn verdict(checked: Load<Checked, NoImage>) -> Verdict {
    match checked {
        Load::Ready(Checked { own: Some(own), .. }) => own.verdict,
        other => panic!("no verdict: {other:?}")
    }
}

#[gpui_kit::test]
fn the_users_own_file_is_looked_at(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    // One of the releases, under another name.
    let known = iso(&format!("PARLEX_plasma_{NEWEST}"), true);
    let known = stage.file("something.iso", &known);
    assert!(matches!(
        verdict(take(&opened, cx, known)),
        Verdict::Known { .. }
    ));
    assert!(opened.shows(cx, "known"));
    assert_eq!(opened.label(cx, "next"), "Next");

    let mut changed = iso(&format!("PARLEX_plasma_{NEWEST}"), true);
    changed.reverse();
    let start = iso(&format!("PARLEX_plasma_{NEWEST}"), true);
    changed.splice(..1 << 20, start.into_iter().take(1 << 20));
    let changed = stage.file("parlex.iso", &changed);
    assert!(matches!(
        verdict(take(&opened, cx, changed)),
        Verdict::Pretends { .. }
    ));
    assert!(opened.shows(cx, "pretends"));
    assert_eq!(opened.label(cx, "next"), "Use it anyway");

    let unknown = stage.file("other.iso", &iso("OTHER_LINUX", false));
    assert_eq!(verdict(take(&opened, cx, unknown)), Verdict::Unknown);
    assert!(opened.shows(cx, "unknown"));
    assert!(opened.shows(cx, "no-disk"));
    assert_eq!(opened.label(cx, "next"), "Use it anyway");

    // Neither a document nor a packed image goes on a drive.
    let letter = stage.file("letter.iso", b"Dear reader");
    assert_eq!(take(&opened, cx, letter), Load::Failed(NoImage::OtherFile));
    assert!(opened.shows(cx, "trouble"));
    assert!(!opened.shows(cx, "next"));
    let gone = stage.dir.path().join("gone.iso");
    assert!(matches!(
        take(&opened, cx, gone),
        Load::Failed(NoImage::Error(Error::File { .. }))
    ));
    opened.click(cx, "back");
    assert_eq!(opened.screen(cx), Screen::Start);
}

#[gpui_kit::test]
fn a_file_that_changed_is_not_written(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    let file = stage.file("other.iso", &iso("OTHER_LINUX", true));
    take(&opened, cx, file);
    opened.click(cx, "next");
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    stage.file("other.iso", &iso("ANOTHER_ONE", true));
    opened.click(cx, "yes");
    assert_eq!(
        opened.read(cx, |w| w.outcome.clone()),
        Err(WriteError::ImageChanged)
    );
    // Trying again cannot help: the file has to be looked at first.
    assert!(!opened.shows(cx, "again"));
    let start = usize::try_from(HEAD).expect("small");
    assert!(stage.drives.bytes(STICK, 0, start) == vec![0; start]);
}

#[gpui_kit::test]
fn the_window_asks_for_a_file(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.click(cx, "own-file");
    assert!(cx.did_prompt_for_paths());
    let file = stage.file("other.iso", &iso("OTHER_LINUX", true));
    cx.simulate_path_prompt_response(|_| Some(vec![file]));
    cx.run_until_parked();
    assert_eq!(opened.screen(cx), Screen::Check);
    assert!(opened.shows(cx, "unknown"));
}

#[gpui_kit::test]
fn a_desktop_without_a_window_for_files_is_said(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    let fails = |opened: &Opened, cx: &mut TestAppContext| {
        opened.update_only(cx, |w, _, cx| {
            w.take_picked(Err(anyhow::anyhow!("no portal")), cx);
        });
    };
    fails(&opened, cx);
    assert!(opened.shows(cx, "no-file-window"));
    // It is asked again, and the user chooses nothing.
    opened.click(cx, "own-file");
    assert!(!opened.shows(cx, "no-file-window"));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert_eq!(opened.screen(cx), Screen::Start);
    // A file that is dropped works, and an old answer does not get in its way.
    fails(&opened, cx);
    let file = stage.file("other.iso", &iso("OTHER_LINUX", true));
    take(&opened, cx, file);
    assert_eq!(opened.screen(cx), Screen::Check);
    fails(&opened, cx);
    opened.click(cx, "back");
    assert!(!opened.shows(cx, "no-file-window"));
}

#[gpui_kit::test]
fn what_was_stopped_does_not_come_back(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.click(cx, "distribution-parlex");
    opened.update_only(cx, |w, _, cx| {
        w.get_image(cx);
        assert!(w.getting);
        w.back(cx);
        assert!(w.job.is_stopped());
    });
    cx.run_until_parked();
    assert_eq!(opened.screen(cx), Screen::Release);
    assert_eq!(opened.read(cx, |w| w.checked.clone()), Load::Loading);
    // Nor do the releases of a page that was left.
    opened.click(cx, "back");
    opened.update_only(cx, |w, _, cx| {
        w.choose_distribution(0, cx);
        w.look_for_releases(cx);
        w.take_file(PathBuf::from("/nowhere"), cx);
        w.offers = Load::Loading;
    });
    cx.run_until_parked();
    assert_eq!(opened.read(cx, |w| w.offers.clone()), Load::Loading);
}

#[gpui_kit::test]
fn closing_while_writing_asks(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    opened.update_only(cx, |w, _, cx| {
        w.answer_yes(cx);
        assert!(w.is_writing());
        assert!(!w.may_close(cx));
        assert_eq!(w.question, Some(Question::Leave));
        w.answer_no(cx);
        assert!(!w.job.is_stopped());
        // Neither the settings nor a file that is dropped get in the way.
        w.open_settings(cx);
        w.take_file(PathBuf::from("/nowhere"), cx);
        w.back(cx);
        assert_eq!(w.screen, Screen::Work);
        assert!(!w.may_close(cx));
        w.answer_yes(cx);
        assert!(w.is_stopping());
        assert!(!w.may_close(cx), "it stops first");
        assert_eq!(w.question, None, "it was answered");
    });
    cx.run_until_parked();
    assert_eq!(
        opened.read(cx, |w| w.outcome.clone()),
        Err(WriteError::Cancelled)
    );
    assert!(opened.update(cx, |w, _, cx| w.may_close(cx)));
}

#[gpui_kit::test]
fn the_desktop_asks_before_it_closes_the_window(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    let close = |cx: &TestAppContext| {
        VisualTestContext::from_window(opened.window.into(), cx)
            .simulate_close()
    };
    opened.update_only(cx, |w, _, _| w.screen = Screen::Work);
    assert!(!close(cx));
    assert_eq!(opened.read(cx, |w| w.question), Some(Question::Leave));
    opened.update_only(cx, |w, _, cx| w.go(Screen::Start, cx));
    assert!(close(cx));
}

#[gpui_kit::test]
fn writing_can_be_stopped(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    opened.update_only(cx, |w, window, cx| {
        w.answer_yes(cx);
        w.ask(Question::Stop, cx);
        let _ = window;
    });
    opened.update_only(cx, |w, _, cx| {
        assert_eq!(w.question, Some(Question::Stop));
        w.answer_yes(cx);
    });
    cx.run_until_parked();
    assert_eq!(opened.screen(cx), Screen::End);
    assert_eq!(
        opened.read(cx, |w| w.outcome.clone()),
        Err(WriteError::Cancelled)
    );
}

#[gpui_kit::test]
fn what_goes_wrong_with_a_drive_can_be_tried_again(cx: &mut TestAppContext) {
    for (fault, error) in [
        (
            Fault::RefuseOpen(DriveError::NotAllowed),
            WriteError::Drive(DriveError::NotAllowed)
        ),
        (
            Fault::RefuseOpen(DriveError::InUse("busy".to_string())),
            WriteError::Drive(DriveError::InUse("busy".to_string()))
        ),
        (Fault::VanishAtWrite(3), WriteError::Drive(DriveError::Gone)),
        (Fault::Rot(2 << 20), WriteError::ReadBack)
    ] {
        let stage = Stage::new();
        stage.drives.fault(STICK, fault);
        let opened = open(&stage, cx);
        opened.go_to_drives(cx);
        opened.choose(cx, "drives", 0);
        opened.click(cx, "write");
        opened.click(cx, "yes");
        assert_eq!(opened.screen(cx), Screen::End);
        assert_eq!(opened.read(cx, |w| w.outcome.clone()), Err(error));
        assert!(opened.shows(cx, "trouble"));
        assert!(!opened.shows(cx, "read-back"));
        // The drive is chosen and confirmed once more.
        opened.click(cx, "again");
        assert_eq!(opened.screen(cx), Screen::Drive);
        assert_eq!(opened.read(cx, |w| w.drive.clone()), None);
        assert!(opened.read(cx, |w| w.checked.ready().is_some()));
    }
}

#[gpui_kit::test]
fn the_settings_are_kept(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    opened.click(cx, "settings");
    opened.click(cx, "theme-light");
    let kept = Settings::load(stage.options().settings.as_deref());
    assert_eq!(kept.appearance, Appearance::Light);
    assert!(!theme::is_dark());
    opened.click(cx, "theme-night");
    let kept = Settings::load(stage.options().settings.as_deref());
    assert_eq!(kept.appearance, Appearance::Night);
    assert!(theme::is_dark());
    assert_eq!(theme::palette().background, gpui_kit::black());
    // Back is where one came from.
    opened.click(cx, "back");
    assert_eq!(opened.screen(cx), Screen::Drive);
    opened.click(cx, "settings");
    assert!(opened.can_press(cx, "delete-downloads"));
    opened.click(cx, "delete-downloads");
    assert_eq!(stage.options().cache.size(), 0);
    assert!(!opened.can_press(cx, "delete-downloads"));
    // What would be written is gone.
    opened.click(cx, "back");
    assert_eq!(opened.screen(cx), Screen::Start);
}

#[gpui_kit::test]
fn escape_held_down_only_closes_the_question(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    opened.choose(cx, "drives", 0);
    opened.click(cx, "write");
    let keystroke = Keystroke::parse("escape").expect("a key");
    let down = |is_held| KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held,
        prefer_character_input: false
    };
    // Wayland marks the repeated ones, X11 does not.
    for is_held in [false, true, false] {
        opened.update_only(cx, |w, _, cx| w.on_key(&down(is_held), cx));
        assert_eq!(opened.read(cx, |w| w.question), None);
        assert_eq!(opened.screen(cx), Screen::Drive);
    }
    // Let go in the window, it works again.
    let up = KeyUpEvent {
        keystroke: keystroke.clone()
    };
    VisualTestContext::from_window(opened.window.into(), cx).simulate_event(up);
    opened.update_only(cx, |w, _, cx| w.on_key(&down(false), cx));
    assert_eq!(opened.screen(cx), Screen::Check);
}

#[gpui_kit::test]
fn escape_and_back_go_one_page_back(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    opened.go_to_drives(cx);
    for screen in [Screen::Check, Screen::Release, Screen::Start] {
        opened.press(cx, "escape");
        assert_eq!(opened.screen(cx), screen);
    }
    opened.press(cx, "escape");
    assert_eq!(opened.screen(cx), Screen::Start);
    opened.click(cx, "restore");
    assert!(!opened.shows(cx, "replug"), "none was ejected");
    opened.press(cx, "alt-left");
    assert_eq!(opened.screen(cx), Screen::Start);
}

#[gpui_kit::test]
fn how_far_it_is_is_said_now_and_then(cx: &mut TestAppContext) {
    let stage = Stage::new();
    let opened = open(&stage, cx);
    let said = |cx: &mut TestAppContext, done: u64| {
        opened.update_only(cx, |w, _, _| {
            w.screen = Screen::Work;
            w.pace.note(
                Instant::now(),
                Progress {
                    step: Step::Writing,
                    done,
                    total: 100
                }
            );
            w.said()
        })
    };
    assert_eq!(said(cx, 3), "Writing");
    assert_eq!(said(cx, 41), "Writing, 40%");
    // The same again is not said again.
    assert_eq!(said(cx, 49), "Writing, 40%");
    assert_eq!(said(cx, 100), "Writing, 100%");
}

/// Checks that what can be pressed on the page has a name.
fn check_names(opened: &Opened, cx: &mut TestAppContext, page: &str) {
    let nameless = opened.window(cx, |window, _| {
        let all = snapshots(window);
        assert!(
            all.iter().any(|e| e.role() == Some(Role::Heading)),
            "{page} has no heading"
        );
        all.iter()
            .filter(|e| {
                matches!(
                    e.role(),
                    Some(
                        Role::Button
                            | Role::Link
                            | Role::RadioButton
                            | Role::RadioGroup
                            | Role::Switch
                            | Role::AlertDialog
                    )
                )
            })
            .filter(|e| e.label().is_none_or(str::is_empty))
            .map(|e| format!("{:?}", e.path()))
            .collect::<Vec<_>>()
    });
    assert_eq!(nameless, Vec::<String>::new(), "{page}");
}

#[gpui_kit::test]
fn everything_has_a_name_for_screen_readers(cx: &mut TestAppContext) {
    let stage = Stage::new();
    stage.drives.plug(stick("b", "WD", "Passport", 2000 * GB));
    let opened = open(&stage, cx);
    check_names(&opened, cx, "start");
    opened.click(cx, "distribution-parlex");
    opened.click(cx, "others");
    check_names(&opened, cx, "release");
    opened.click(cx, "get");
    check_names(&opened, cx, "check");
    opened.click(cx, "next");
    opened.choose(cx, "drives", 0);
    check_names(&opened, cx, "drive");
    opened.click(cx, "write");
    check_names(&opened, cx, "question");
    opened.click(cx, "yes");
    check_names(&opened, cx, "end");
    opened.click(cx, "settings");
    check_names(&opened, cx, "settings");
    let file = stage.file("other.iso", &iso("OTHER_LINUX", true));
    take(&opened, cx, file);
    check_names(&opened, cx, "own file");
}

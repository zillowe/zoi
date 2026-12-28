//! What the user answered when an application asked for something while it
//! ran, such as the camera. The desktop keeps that, not Flatpak.

use anyhow::{Result, ensure};

use super::{Flatpak, is_id};
use crate::process::plain;

/// An answer that is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The table it is in (`devices`).
    pub table: String,
    /// What it is about (`camera`).
    pub object: String,
    /// The answer: `yes`, `no`, `ask`, or what else that table has.
    pub says: String
}

/// Something that is asked for, with what it is called here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    /// Its table.
    pub table: &'static str,
    /// What in that.
    pub object: &'static str,
    /// Its name.
    pub title: &'static str,
    /// What it lets an application do.
    pub about: &'static str
}

/// What is answered with yes or no.
pub const ASKED: [Asked; 6] = [
    Asked {
        table: "notifications",
        object: "notification",
        title: "Notifications",
        about: "Show messages, also when its window is closed."
    },
    Asked {
        table: "background",
        object: "background",
        title: "Run in the background",
        about: "Go on without a window, and start when you log in."
    },
    Asked {
        table: "devices",
        object: "camera",
        title: "Camera",
        about: "Use the camera."
    },
    Asked {
        table: "devices",
        object: "microphone",
        title: "Microphone",
        about: "Record sound. Those that may play sound without asking can do \
                that too."
    },
    Asked {
        table: "screenshot",
        object: "screenshot",
        title: "Screenshots",
        about: "Take pictures of the whole screen without showing you first."
    },
    Asked {
        table: "wallpaper",
        object: "wallpaper",
        title: "Wallpaper",
        about: "Change the picture of the desktop without showing you first."
    }
];

impl Answer {
    /// What it is about, for one that is not answered with yes or no.
    #[must_use]
    pub fn title(&self) -> String {
        match self.table.as_str() {
            "location" => "Your location".to_string(),
            "screencast" => "Record the screen again".to_string(),
            "remote-desktop" => "Control the desktop again".to_string(),
            "desktop-used-apps" => {
                format!("What opens {}", self.object)
            }
            "inhibit" => "Keep the computer awake".to_string(),
            table => format!("{table}: {}", self.object)
        }
    }

    /// Whether it is one of those answered with yes or no.
    #[must_use]
    pub fn is_asked(&self) -> bool {
        ASKED
            .iter()
            .any(|one| one.table == self.table && one.object == self.object)
    }
}

/// Whether `text` can be given to Flatpak as the name of a table or of
/// something in one: not as an option.
#[must_use]
pub(super) fn is_key(text: &str) -> bool {
    !text.is_empty() && !text.starts_with('-') && text == plain(text)
}

/// The answers in what `flatpak permission-show` prints: the table, what it
/// is about, the application, the answers and further data. The files it was
/// given are there too, but not as they are now: see [`super::documents`].
fn read(printed: &str, id: &str) -> Vec<Answer> {
    printed
        .lines()
        .filter_map(|line| {
            let mut cells = line.splitn(5, '\t');
            let table = cells.next()?;
            let object = cells.next()?;
            let of = cells.next()?;
            let says = cells.next()?;
            let is_one = of == id && table != "documents";
            (is_one && is_key(table) && is_key(object)).then(|| Answer {
                table: table.to_string(),
                object: object.to_string(),
                says: plain(says)
            })
        })
        .collect()
}

impl Flatpak {
    /// What the user answered the application `id`.
    ///
    /// # Errors
    ///
    /// Returns why that cannot be told: not every desktop keeps it.
    pub fn answers(&self, id: &str) -> Result<Vec<Answer>> {
        ensure!(is_id(id), "This is not the ID of an application.");
        Ok(read(&self.ask(&["permission-show", id])?, id))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_answers_are_read() {
        let printed = concat!(
            "devices\tcamera\torg.a.App\tyes\t0x00\n",
            "screencast\ttab_C1\torg.a.App\tyes\t('KDE', 1, <[]>)\n",
            "notifications\tnotification\torg.a.Other\tno\t\n",
            "documents\t1f2e\torg.a.App\tread\t(b'/a', 1, 2, 0)\n",
            "devices\t--all\torg.a.App\tyes\t\n\nbroken\n"
        );
        let answers = read(printed, "org.a.App");
        let [camera, screen] = answers.as_slice() else {
            panic!("{answers:?}");
        };
        assert_eq!(camera.object, "camera");
        assert_eq!(camera.says, "yes");
        assert!(camera.is_asked() && !screen.is_asked());
        assert_eq!(screen.title(), "Record the screen again");
    }
}

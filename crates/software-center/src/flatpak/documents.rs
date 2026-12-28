//! The files that applications were given: those that people opened with one,
//! or chose in it. The desktop keeps them, not Flatpak.

use anyhow::{Result, ensure};

use super::protocol::{Document, Message, Request};
use super::{Flatpak, HERE, is_id};
use crate::process::{Stopper, plain};

impl Document {
    /// The name of the file, and the folder it is in.
    #[must_use]
    pub fn place(&self) -> (String, String) {
        let path = plain(&self.path);
        match path.trim_end_matches('/').rsplit_once('/') {
            Some(("", name)) => (name.to_string(), "/".to_string()),
            Some((folder, name)) => (name.to_string(), folder.to_string()),
            None => (path, String::new())
        }
    }
}

impl Flatpak {
    /// The files that the application `id` was given, by where they are.
    ///
    /// # Errors
    ///
    /// Returns why that cannot be told.
    pub fn documents(&self, id: &str) -> Result<Vec<Document>> {
        ensure!(is_id(id), "This is not the ID of an application.");
        let request = Request::Documents {
            app: id.to_string()
        };
        let mut all: Vec<Document> = self
            .told(&request, HERE)?
            .into_iter()
            .filter_map(|message| match message {
                Message::Document(one) => Some(one),
                _ => None
            })
            .collect();
        all.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(all)
    }

    /// Takes `documents` back from the application `id`, and from no other.
    /// The files themselves stay as they are.
    ///
    /// # Errors
    ///
    /// Returns why not all of them were taken back.
    pub fn take_back(&self, id: &str, documents: &[Document]) -> Result<()> {
        ensure!(is_id(id), "This is not the ID of an application.");
        if documents.is_empty() {
            return Ok(());
        }
        let request = Request::TakeBack {
            app: id.to_string(),
            documents: documents.iter().map(|one| one.id.clone()).collect()
        };
        self.talk(&request, Some(HERE), &Stopper::default(), &mut |_| None)
    }

    /// Takes every file back that the application `id` was given.
    pub(super) fn take_all_back(&self, id: &str) -> Result<()> {
        self.take_back(id, &self.documents(id)?)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::flatpak::Change;
    use crate::testing::fake::Fake;

    /// A file that was given.
    fn given(id: &str, path: &str, writes: bool) -> Document {
        Document {
            id: id.to_string(),
            path: path.to_string(),
            writes
        }
    }

    #[test]
    fn a_file_is_named_with_its_folder() {
        for (path, name, folder) in [
            ("/home/ada/a b.png", "a b.png", "/home/ada"),
            ("/home/ada/Pictures/", "Pictures", "/home/ada"),
            ("/notes", "notes", "/"),
            ("odd", "odd", "")
        ] {
            let place = given("1", path, false).place();
            assert_eq!(place, (name.to_string(), folder.to_string()));
        }
    }

    #[test]
    fn files_are_told_and_taken_back() {
        let fake = Fake::new();
        let flatpak = fake.flatpak();
        assert_eq!(flatpak.documents("org.a.App").expect("none"), []);
        assert!(flatpak.documents("--all").is_err());

        let (one, other) =
            (given("b2", "/a/x", true), given("a1", "/b/y", false));
        fake.gives("org.a.App", &[other.clone(), one.clone()]);
        let all = flatpak.documents("org.a.App").expect("two");
        assert_eq!(all, [one.clone(), other]);
        flatpak.take_back("org.a.App", &[one]).expect("it goes");
        let asked = fake.asked();
        assert_eq!(
            asked.last().map(String::as_str),
            Some(r#"{"take-back":{"app":"org.a.App","documents":["b2"]}}"#)
        );
        // Nothing to take back is nothing to ask for.
        flatpak.take_back("org.a.App", &[]).expect("nothing");
        assert_eq!(fake.asked().len(), asked.len());
    }

    /// The portal does not notice what `flatpak permission-reset` does.
    #[test]
    fn what_was_allowed_is_forgotten_with_the_files() {
        let fake = Fake::new();
        fake.answer("permission-reset", "", 0);
        fake.gives("org.a.App", &[given("b2", "/a/x", true)]);
        let change = Change::ResetPermissions {
            id: "org.a.App".to_string()
        };
        fake.flatpak()
            .carry_out(&change.into(), &Stopper::default(), &|_| {})
            .expect("it is forgotten");
        let asked = fake.asked();
        let at = |start: &str| asked.iter().position(|a| a.starts_with(start));
        let (files, rest) = (at(r#"{"take-back""#), at("permission-reset"));
        assert!(files.is_some() && files < rest, "{asked:?}");
    }
}

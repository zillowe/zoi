//! "App Details" in the menus of GNOME's Shell. The Shell shows it where
//! there is a desktop entry of GNOME Software, and calls that by its name on
//! the bus. The two files in `data/gnome/app-details` lead both here. They are
//! only for where GNOME Software is not installed, so nothing puts them in
//! place by itself.

// D-Bus gives its arguments owned.
#![allow(clippy::needless_pass_by_value, clippy::used_underscore_binding)]

use std::collections::HashMap;
use std::fs;
use std::sync::mpsc::Sender;

use zbus::{OwnedVariant, Variant};
use zoi_core::types::InstallManifest;

use super::open_window;
use crate::launch::{entry, value};
use crate::zoi;

/// GNOME Software's name on the bus.
pub const NAME: &str = "org.gnome.Software";

/// Where it is there.
pub const PATH: &str = "/org/gnome/Software";

/// The actions of GNOME Software, of which the Shell uses one.
pub struct Details {
    /// Told whenever something is asked.
    asked: Sender<()>
}

impl Details {
    /// The actions, which tell `asked` when they are used.
    #[must_use]
    pub fn new(asked: Sender<()>) -> Self {
        Self { asked }
    }
}

#[zbus::interface(name = "org.gtk.Actions")]
impl Details {
    /// Does `action`: `details` shows the page of an application.
    fn activate(
        &self,
        action: String,
        parameter: Vec<OwnedVariant>,
        _platform: HashMap<String, OwnedVariant>
    ) -> zbus::fdo::Result<()> {
        let _ = self.asked.send(());
        let Some(id) = wanted(&action, &parameter) else {
            return Err(zbus::fdo::Error::NotSupported(format!(
                "The Software Center has no action '{action}' of this kind."
            )));
        };
        let installed =
            zoi_resolver::local::get_installed_packages().unwrap_or_default();
        let text = entry(id)
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default();
        open_window(&["--", &page_of(id, &text, &installed)]);
        Ok(())
    }
}

/// The desktop entry whose application `action` is to show, when that is what
/// it does: `details` has its name and what to search for otherwise, which the
/// Shell leaves empty.
fn wanted<'a>(action: &str, parameter: &'a [OwnedVariant]) -> Option<&'a str> {
    let [parameter] = parameter else {
        return None;
    };
    let Variant::Structure(parts) = &**parameter else {
        return None;
    };
    match parts.fields() {
        [Variant::Str(id), Variant::Str(_)] if action == "details" => {
            Some(id.as_str()).filter(|id| !id.is_empty())
        }
        _ => None
    }
}

/// What the program is given to show the application with the desktop entry
/// `id`, which has `text` in it: the one of the `installed` packages that
/// brought it, else what Flatpak or snapd wrote there, else its ID.
fn page_of(id: &str, text: &str, installed: &[InstallManifest]) -> String {
    zoi::with_entry(id, installed)
        .or_else(|| {
            value(text, "X-Flatpak").map(|id| format!("appstream:{id}"))
        })
        .or_else(|| {
            value(text, "X-SnapInstanceName")
                .map(|name| format!("snap://{name}"))
        })
        .unwrap_or_else(|| format!("appstream:{id}"))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use zbus::{Str, Structure};

    use super::*;

    /// A variant with these texts, as the Shell sends them.
    fn texts(all: (&str, &str)) -> OwnedVariant {
        let all = (Str::from(all.0), Str::from(all.1));
        OwnedVariant::try_from(Variant::Structure(Structure::from(all)))
            .expect("a variant")
    }

    #[test]
    fn only_details_are_shown() {
        let one = [texts(("org.example.Paint.desktop", ""))];
        assert_eq!(wanted("details", &one), Some("org.example.Paint.desktop"));
        assert_eq!(wanted("details-pkg", &one), None);
        assert_eq!(wanted("details", &[texts(("", ""))]), None);
        assert_eq!(wanted("details", &[]), None);
        let other = [OwnedVariant::from(Str::from("org.example.Paint"))];
        assert_eq!(wanted("details", &other), None);
    }

    #[test]
    fn an_application_is_shown_by_who_installed_it() {
        let manifest = |sub: Option<&str>, scope: &str, file: &str| {
            serde_json::from_value::<InstallManifest>(serde_json::json!({
                "name": "office", "version": "1.0", "repo": "main",
                "registry_handle": "zoidberg", "package_type": "package",
                "reason": "Direct", "scope": scope, "sub_package": sub,
                "installed_at": "2026-12-22T00:00:00Z",
                "installed_files": [file]
            }))
            .expect("a manifest")
        };
        let installed = [
            manifest(None, "project", "/p/share/applications/draw.desktop"),
            manifest(
                Some("draw"),
                "system",
                "/usr/share/applications/draw.desktop"
            ),
            manifest(None, "user", "/home/me/share/applications/write.desktop")
        ];
        let page = |id: &str, text: &str| page_of(id, text, &installed);
        assert_eq!(page("draw.desktop", ""), "#zoidberg@main/office:draw");
        assert_eq!(page("write.desktop", ""), "#zoidberg@main/office");
        // Only the whole name counts.
        assert_eq!(page("raw.desktop", ""), "appstream:raw.desktop");
        assert_eq!(
            page(
                "org.example.Mail.Write.desktop",
                "[Desktop Entry]\nX-Flatpak=org.example.Mail\n"
            ),
            "appstream:org.example.Mail"
        );
        assert_eq!(
            page(
                "tune-box_tunes.desktop",
                "[Desktop Entry]\nX-SnapInstanceName=tune-box\n"
            ),
            "snap://tune-box"
        );
    }

    /// The Shell calls exactly this, and says nothing when it is another.
    #[test]
    fn it_is_what_the_shell_calls() {
        let (tell, _told) = channel();
        let found = super::super::methods(&Details::new(tell));
        assert_eq!(found, [("Activate", "s av a{sv}")].map(super::super::own));
    }

    #[test]
    fn its_files_name_it_and_are_hidden() {
        let service = include_str!(
            "../../data/gnome/app-details/org.gnome.Software.service"
        );
        assert!(service.contains(&format!("\nName={NAME}\n")));
        assert!(service.contains(" --serve app-details\n"));
        let entry = include_str!(
            "../../data/gnome/app-details/org.gnome.Software.desktop"
        );
        assert_eq!(value(entry, "NoDisplay"), Some("true"));
    }
}

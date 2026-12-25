//! What the computer starts with, on `ZoiOS`.

use gpui_kit::{AnyElement, Context};
use zoi_core::types::Scope;

use crate::app::SoftwareCenter;
use crate::pages::chores::{Chore, Does};

/// What can be done about it.
#[rustfmt::skip]
const CHORES: &[Chore] = &[
    Chore { title: "Startup files", about: "Makes them again, when an update could not finish them.",
        buttons: &[("boot", "Make again", Does::Change(Scope::System, &["system", "boot", "regenerate"], "The files this computer starts with are made again. Do not switch it off meanwhile."))] },
    Chore { title: "Secure Boot", about: "Whether it is on, and which files are signed.",
        buttons: &[
            ("secure-boot", "Show", Does::ShowSystem(&["system", "secure-boot", "status"])),
            ("secure-boot-sign", "Sign again", Does::Change(Scope::System, &["system", "secure-boot", "sign"], "The files this computer starts with are signed again with its key.")),
        ] },
];

impl SoftwareCenter {
    /// The tab.
    pub(super) fn render_startup(cx: &mut Context<Self>) -> AnyElement {
        Self::render_chores(None, CHORES, cx)
    }
}

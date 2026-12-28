//! Changing what Flatpak's applications may do: reading it, noting what is to
//! be another, showing all of that, and writing it.

use gpui_kit::{AppContext as _, Context};

use crate::app::{Dialog, Load, SoftwareCenter, View};
use crate::failure::Failure;
use crate::flatpak::answers::Answer;
use crate::flatpak::overrides::{Drafts, Hold, Kind, Overview, Whose};
use crate::flatpak::protocol::Document;
use crate::flatpak::{Change, Flatpak, Installation};
use crate::model::Action;

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// What holds, and what of that was changed.
    pub overview: Overview,
    /// What the user answered it.
    pub answers: Vec<Answer>,
    /// The files it was given, or why they are not known.
    pub documents: Result<Vec<Document>, String>
}

/// Changes as they are shown before they are written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// How it is.
    pub before: Overview,
    /// How it is then.
    pub after: Overview
}

/// Whose rights are changed, and whether for everyone: there is a file for
/// each.
pub type Of = (Whose, bool);

/// Which file `overview` is about.
fn of(overview: &Overview) -> Of {
    (overview.whose.clone(), overview.everyone)
}

impl SoftwareCenter {
    /// Reads what the open page is about, if that is what something may do.
    pub(crate) fn look_at_rights(&mut self, cx: &mut Context<Self>) {
        let View::Rights(copy) = &self.view else {
            return;
        };
        if !self.options.live {
            return;
        }
        let Some(flatpak) = self.flatpak.found.ready().cloned() else {
            return;
        };
        let (copy, everyone) = (copy.clone(), self.rights_everyone);
        cx.spawn(async move |this, cx| {
            let of = copy.clone();
            let shown = cx
                .background_spawn(async move {
                    let overview =
                        flatpak.overview(copy.as_deref(), everyone)?;
                    let (answers, documents) = match &overview.whose {
                        Whose::App(id) => (
                            // Not every desktop keeps any.
                            flatpak.answers(id).unwrap_or_default(),
                            flatpak.documents(id).map_err(|e| format!("{e:#}"))
                        ),
                        Whose::All => (Vec::new(), Ok(Vec::new()))
                    };
                    anyhow::Ok(Shown {
                        overview,
                        answers,
                        documents
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Another page can be open by now.
                if this.view != View::Rights(of)
                    || this.rights_everyone != everyone
                {
                    return;
                }
                this.rights = match shown {
                    Ok(shown) => Load::Ready(shown),
                    Err(e) => Load::Failed(format!("{e:#}"))
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether what holds for everyone can be changed on the open page.
    #[must_use]
    pub fn can_change_everyones(&self) -> bool {
        let is_for_all = match &self.view {
            // The administrator's do not count for what is the user's own.
            View::Rights(Some(copy)) => copy.installation != Installation::User,
            View::Rights(None) => true,
            _ => false
        };
        is_for_all
            && (!self.options.live
                || self
                    .flatpak
                    .found
                    .ready()
                    .is_some_and(Flatpak::can_change_everyones))
    }

    /// Has the open page be about what holds for `everyone`, or for the user.
    pub fn turn_rights(&mut self, everyone: bool, cx: &mut Context<Self>) {
        if self.rights_everyone == everyone {
            return;
        }
        self.rights_everyone = everyone;
        if self.options.live {
            self.rights = Load::Loading;
            self.look_at_rights(cx);
        } else if let Load::Ready(shown) = &mut self.rights {
            shown.overview.everyone = everyone;
        }
        cx.notify();
    }

    /// What is changed on the open page and not saved yet.
    #[must_use]
    pub fn right_drafts(&self) -> Option<&Drafts> {
        let shown = self.rights.ready()?;
        self.right_drafts.get(&of(&shown.overview))
    }

    /// Notes that `hold` is to hold for `name`, or with `None` what holds
    /// without a change. Nothing is written yet.
    pub fn draft_right(
        &mut self,
        kind: Kind,
        name: String,
        hold: Option<Hold>,
        cx: &mut Context<Self>
    ) {
        let Load::Ready(shown) = &self.rights else {
            return;
        };
        if self.saves_rights {
            return;
        }
        let is_saved = shown.overview.own.get(kind, &name) == hold.as_ref();
        let of = of(&shown.overview);
        let drafts = self.right_drafts.entry(of.clone()).or_default();
        if is_saved {
            drafts.remove(&(kind, name));
        } else {
            drafts.insert((kind, name), hold);
        }
        if drafts.is_empty() {
            self.right_drafts.remove(&of);
        }
        cx.notify();
    }

    /// Notes that everything that was changed here is to be as without it.
    pub fn reset_rights(&mut self, cx: &mut Context<Self>) {
        let Load::Ready(shown) = &self.rights else {
            return;
        };
        if self.saves_rights {
            return;
        }
        let of = of(&shown.overview);
        let all: Drafts = shown
            .overview
            .own
            .told()
            .map(|one| (one.clone(), None))
            .collect();
        if all.is_empty() {
            self.right_drafts.remove(&of);
        } else {
            self.right_drafts.insert(of, all);
        }
        cx.notify();
    }

    /// Forgets what is not saved yet on the open page.
    pub fn discard_rights(&mut self, cx: &mut Context<Self>) {
        if let Load::Ready(shown) = &self.rights
            && !self.saves_rights
        {
            self.right_drafts.remove(&of(&shown.overview));
            cx.notify();
        }
    }

    /// Shows what saving the changes of the open page does.
    pub fn review_rights(&mut self, cx: &mut Context<Self>) {
        let Some(drafts) = self.right_drafts() else {
            return;
        };
        let Load::Ready(shown) = &self.rights else {
            return;
        };
        let before = shown.overview.clone();
        let after = before.with(drafts);
        self.show_over(Dialog::Rights(Box::new(Review { before, after })), cx);
    }

    /// Writes exactly what `review` showed.
    pub fn save_rights(&mut self, review: Review, cx: &mut Context<Self>) {
        if self.saves_rights {
            return;
        }
        if !self.options.live {
            self.rights_are_saved(review.after, cx);
            return;
        }
        let Some(flatpak) = self.flatpak.found.ready().cloned() else {
            return;
        };
        self.saves_rights = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let Review { before, after } = review;
            let done = cx
                .background_spawn(async move {
                    flatpak.save_rights(&before, &after).map(|()| after)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saves_rights = false;
                match done {
                    Ok(after) => this.rights_are_saved(after, cx),
                    // What was not saved is still there to be tried again.
                    Err(e) => {
                        let failure = Failure::new(
                            "Your changes were not saved",
                            format!("{e:#}")
                        );
                        this.show_over(Dialog::Failure(failure), cx);
                    }
                }
                this.look_at_rights(cx);
            });
        })
        .detach();
    }

    /// Shows that it is as in `after` now.
    fn rights_are_saved(&mut self, after: Overview, cx: &mut Context<Self>) {
        let saved = of(&after);
        self.right_drafts.remove(&saved);
        if let Load::Ready(shown) = &mut self.rights
            && of(&shown.overview) == saved
        {
            shown.overview = after;
        }
        cx.notify();
    }

    /// Has the desktop keep `says` as the answer to the application `id`, or
    /// none, so that it asks again.
    pub fn answer(
        &mut self,
        id: &str,
        table: &str,
        object: &str,
        says: Option<&str>,
        cx: &mut Context<Self>
    ) {
        let change = Change::Answer {
            id: id.to_string(),
            table: table.to_string(),
            object: object.to_string(),
            says: says.map(ToString::to_string)
        };
        self.start(Action::Flatpak(change.into()), cx);
    }

    /// Takes `documents` back from the application `id`: it cannot open them
    /// any more, until somebody opens them with it again.
    pub fn take_back(
        &mut self,
        id: &str,
        documents: Vec<Document>,
        cx: &mut Context<Self>
    ) {
        if self.takes_back {
            return;
        }
        if !self.options.live {
            if let Load::Ready(shown) = &mut self.rights
                && let Ok(all) = &mut shown.documents
            {
                all.retain(|one| !documents.contains(one));
            }
            cx.notify();
            return;
        }
        let Some(flatpak) = self.flatpak.found.ready().cloned() else {
            return;
        };
        self.takes_back = true;
        cx.notify();
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(
                    async move { flatpak.take_back(&id, &documents) }
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                this.takes_back = false;
                if let Err(e) = done {
                    let failure = Failure::new(
                        "Not every file was taken back",
                        format!("{e:#}")
                    );
                    this.show_over(Dialog::Failure(failure), cx);
                }
                this.look_at_rights(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

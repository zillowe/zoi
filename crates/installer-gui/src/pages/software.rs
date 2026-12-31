//! Software: the profile, kernel, additional packages, where the packages
//! come from, additional registries and firmware.

use std::fmt::Write as _;

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled,
    Window, div, px
};
use zoios_installer::config::{Firmware, NO_FALLBACK};

use crate::app::{Installer, Screen};
use crate::pages::grid;
use crate::summary::Page;
use crate::widgets::{
    button, check_row, choice, choices, column, columns, field, hint, info_box,
    row
};

impl Installer {
    /// Sets up a software page.
    pub fn setup_software(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match page {
            Page::Packages => {
                let list = self.config.packages.join(" ");
                self.input(
                    "packages",
                    &list,
                    "@main/htop @core/rsync",
                    false,
                    window,
                    cx
                );
            }
            Page::Registries => {
                let list = self.config.registries.join(" ");
                self.input(
                    "registries",
                    &list,
                    "https://example.org/registry.git",
                    false,
                    window,
                    cx
                );
            }
            Page::Firmware => {
                let spec = self
                    .config
                    .drivers
                    .clone()
                    .or_else(|| self.facts.drivers.clone())
                    .unwrap_or_default();
                self.input(
                    "drivers",
                    &spec,
                    "/run/media/stick/drivers or LABEL=ZOIOS-DRV",
                    false,
                    window,
                    cx
                );
            }
            Page::Source => {
                let spec = self.config.offline_packages.clone();
                if let Some(draft) = &mut self.draft {
                    // Another folder, until the sets are found.
                    draft.option = usize::from(spec.is_some());
                }
                let typed = spec.unwrap_or_default();
                self.look_for_sets(window, cx);
                self.input(
                    "folder",
                    &typed,
                    "/run/media/ZOIOS-PKGS/set or LABEL=ZOIOS-PKGS/set",
                    false,
                    window,
                    cx
                );
            }
            _ => {}
        }
    }

    /// Looks for offline package sets, in the background: it mounts volumes.
    /// When that still goes on from an earlier visit of the page, this one
    /// gets what it finds.
    fn look_for_sets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else { return };
        draft.looking = true;
        if std::mem::replace(&mut self.looking_for_sets, true) {
            return;
        }
        let look = self.facts.offline.clone();
        let work = cx.background_executor().spawn(async move { look() });
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.looking_for_sets = false;
                this.take_sets(found, window, cx);
            });
        })
        .detach();
    }

    /// Lists the package sets `found`, and picks the one whose folder is in
    /// the field.
    fn take_sets(
        &mut self,
        found: Vec<zoios_installer::offline::Candidate>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if self.screen != Screen::Detail(Page::Source) {
            return;
        }
        let typed = self.value("folder", cx).trim().to_string();
        let Some(draft) = &mut self.draft else { return };
        if !std::mem::take(&mut draft.looking) {
            return;
        }
        cx.notify();
        let position = found
            .iter()
            .position(|c| c.path.to_string_lossy() == typed.as_str());
        let other = found.len() + 1;
        draft.candidates = found;
        if draft.option == 0 {
            return;
        }
        draft.option = position.map_or(other, |i| i + 1);
        if position.is_some() {
            self.set_value("folder", "", window, cx);
        }
    }

    /// Draws a software page.
    pub fn render_software(
        &mut self,
        page: Page,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        match page {
            Page::Profile => {
                let cards = self
                    .distro()
                    .profiles
                    .iter()
                    .map(|p| {
                        let name = p.name.clone();
                        let mut description = p.description.clone();
                        if !p.services.is_empty() {
                            let _ = write!(
                                description,
                                " · starts {}",
                                p.services.len()
                            );
                            description.push_str(if p.services.len() == 1 {
                                " service"
                            } else {
                                " services"
                            });
                        }
                        (name.clone(), choice(name, description))
                    })
                    .collect();
                let chosen = draft.config.profile.clone();
                let apps = self.app_groups(cx);
                let screenshots =
                    self.render_screenshots(&draft.config.profile, cx);
                column()
                    .child(Self::heading(
                        "Profile",
                        "What kind of system to install: its packages and the \
                         services it starts."
                    ))
                    .child(
                        columns(
                            choices(
                                "profile",
                                "Profile",
                                cards,
                                |name| *name == chosen,
                                |this, name, cx| {
                                    if let Some(draft) = &mut this.draft {
                                        // A profile's network (a desktop's
                                        // NetworkManager) replaces the
                                        // current choice; Network still
                                        // changes it.
                                        draft.config.choose_profile(
                                            &this.options.distro,
                                            &name
                                        );
                                    }
                                    cx.notify();
                                },
                                cx
                            ),
                            2
                        )
                        .mt(px(18.))
                    )
                    .children(screenshots)
                    .children(apps)
                    .into_any_element()
            }
            Page::Kernel => {
                let chosen = self
                    .distro()
                    .chosen_kernel(draft.config.kernel.as_deref())
                    .map(|k| k.name.clone());
                let fallback = draft
                    .config
                    .fallback_kernel(self.distro())
                    .map_or(NO_FALLBACK, |k| k.name.as_str())
                    .to_string();
                let kernels = || {
                    self.distro().kernels.iter().map(|k| {
                        let name = k.name.clone();
                        (name.clone(), choice(name, k.description.clone()))
                    })
                };
                let cards = kernels().collect();
                let fallbacks = std::iter::once((
                    NO_FALLBACK.to_string(),
                    choice("None", "Only the kernel above")
                ))
                .chain(
                    kernels().filter(|(name, _)| Some(name) != chosen.as_ref())
                )
                .collect();
                column()
                    .child(Self::heading(
                        "Kernel",
                        "The Linux kernel the new system boots."
                    ))
                    .child(
                        columns(
                            choices(
                                "kernel",
                                "Kernel",
                                cards,
                                |name| Some(name) == chosen.as_ref(),
                                |this, name, cx| {
                                    if let Some(draft) = &mut this.draft {
                                        draft.config.kernel = Some(name);
                                    }
                                    cx.notify();
                                },
                                cx
                            ),
                            2
                        )
                        .mt(px(18.))
                    )
                    .child(div().mt(px(24.)).child(Self::heading(
                        "Fallback kernel",
                        "A second kernel, started by itself when the first \
                         one does not start."
                    )))
                    .child(
                        columns(
                            choices(
                                "fallback-kernel",
                                "Fallback kernel",
                                fallbacks,
                                |name| *name == fallback,
                                |this, name, cx| {
                                    if let Some(draft) = &mut this.draft {
                                        draft.config.fallback_kernel =
                                            Some(name);
                                    }
                                    cx.notify();
                                },
                                cx
                            ),
                            2
                        )
                        .mt(px(18.))
                    )
                    .into_any_element()
            }
            Page::Packages => column()
                .child(Self::heading(
                    "Additional packages",
                    "Installed beside the profile's packages."
                ))
                .child(
                    column()
                        .mt(px(18.))
                        .gap(px(6.))
                        .child(field("Packages", self.text_field("packages")))
                        .child(hint(
                            "Space-separated, as zoi install takes them: \
                             @main/htop @core/rsync"
                        ))
                )
                .into_any_element(),
            Page::Registries => column()
                .child(Self::heading(
                    "Registries",
                    "Package registries the new system uses beside the \
                     official one."
                ))
                .child(
                    column()
                        .mt(px(18.))
                        .gap(px(6.))
                        .child(field(
                            "Additional registries",
                            self.text_field("registries")
                        ))
                        .child(hint(
                            "Space-separated registry URLs (zoi sync add \
                             takes them). Their signing keys are pinned on \
                             the first sync."
                        ))
                )
                .into_any_element(),
            Page::Source => self.render_source(cx),
            _ => {
                let detected = if self.facts.firmware.is_empty() {
                    "nothing".to_string()
                } else {
                    self.facts.firmware.join(" ")
                };
                let firmware = draft.config.firmware;
                column()
                    .child(Self::heading(
                        "Firmware",
                        "Firmware for the machine's devices, and microcode \
                         for its processor."
                    ))
                    .child(
                        choices(
                            "firmware",
                            "Firmware",
                            vec![
                                (
                                    Firmware::Detect,
                                    choice(
                                        format!(
                                            "What this machine needs: \
                                             {detected}"
                                        ),
                                        "Detected from its devices and \
                                         processor."
                                    )
                                ),
                                (
                                    Firmware::All,
                                    choice(
                                        "All firmware",
                                        "For a disk that moves between \
                                         machines."
                                    )
                                ),
                                (
                                    Firmware::None,
                                    choice("None", "A virtual machine.")
                                ),
                            ],
                            |value| *value == firmware,
                            |this, value, cx| {
                                if let Some(draft) = &mut this.draft {
                                    draft.config.firmware = value;
                                }
                                cx.notify();
                            },
                            cx
                        )
                        .mt(px(18.))
                    )
                    .child(self.render_drivers(cx))
                    .into_any_element()
            }
        }
    }

    /// The groups of applications to add to the profile, if it has any.
    pub fn app_groups(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let draft = self.draft.as_ref()?;
        let groups: Vec<AnyElement> = self
            .distro()
            .app_groups_for(&draft.config.profile)
            .map(|group| {
                let name = group.name.clone();
                check_row(
                    SharedString::from(format!("apps-{name}")),
                    group.title().to_string(),
                    group.description.clone(),
                    draft.config.app_groups.contains(&name)
                )
                .on_change(cx.listener(move |this, _, _, cx| {
                    this.change_draft(|d| d.config.toggle_app_group(&name), cx);
                }))
                .into_any_element()
            })
            .collect();
        (!groups.is_empty()).then(|| {
            column()
                .mt(px(18.))
                .gap(px(10.))
                .child(field("Applications to add", grid(2, 10., groups)))
                .into_any_element()
        })
    }

    /// The field loading drivers from a USB stick.
    fn render_drivers(&self, cx: &mut Context<Self>) -> AnyElement {
        let loading = self.loading_drivers;
        let loaded = self.config.drivers.as_ref();
        column()
            .mt(px(18.))
            .gap(px(6.))
            .child(field(
                "Extra drivers from a USB stick",
                row()
                    .gap(px(10.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.text_field("drivers"))
                    )
                    .child(
                        button(
                            "load-drivers",
                            if loading { "Loading…" } else { "Load" }
                        )
                        .on_click(cx.listener(
                            |this, _, window, cx| {
                                this.load_drivers(window, cx);
                            }
                        ))
                    )
            ))
            .child(hint(loaded.map_or_else(
                || zoios_installer::drivers::HELP.to_string(),
                |spec| {
                    format!(
                        "Loaded from {spec}, and copied into the new system."
                    )
                }
            )))
            .into_any_element()
    }

    /// Loads the drivers in the folder typed, in the background, and lists
    /// the disks again. An empty field forgets them.
    pub fn load_drivers(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let spec = self.value("drivers", cx).trim().to_string();
        if self.loading_drivers {
            return;
        }
        let Some(draft) = &mut self.draft else { return };
        self.notice = None;
        cx.notify();
        if spec.is_empty() {
            draft.config.drivers = None;
            self.config.drivers = None;
            return;
        }
        if !zoios_installer::offline::valid_spec(&spec) {
            self.notice = Some(format!("'{spec}' names no folder."));
            return;
        }
        self.load_drivers_from(spec, cx);
    }

    /// Loads the drivers in the folder `spec`, in the background, and lists
    /// the disks again.
    fn load_drivers_from(&mut self, spec: String, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.loading_drivers, true) {
            return;
        }
        cx.notify();
        let load = self.facts.load_drivers.clone();
        let wanted = spec.clone();
        let work = cx.background_executor().spawn(async move { load(&wanted) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.loading_drivers = false;
                match result {
                    Ok(disks) => {
                        this.set_disks(disks);
                        // They stay loaded whatever becomes of the page.
                        this.config.drivers = Some(spec.clone());
                        if let Some(draft) = &mut this.draft {
                            draft.config.drivers = Some(spec);
                        }
                    }
                    // Only the pages with a footer note show it there.
                    Err(e) if matches!(this.screen, Screen::Detail(_)) => {
                        this.notice = Some(format!("{e}."));
                    }
                    Err(e) => {
                        let text = format!("{e}.");
                        this.message("The drivers were not loaded", &text, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The drivers found on a volume that is plugged in and not loaded:
    /// they may be what a missing disk needs. A dry run loads none.
    #[must_use]
    pub fn found_drivers(&self) -> Option<&str> {
        self.facts
            .drivers
            .as_deref()
            .filter(|_| self.config.drivers.is_none() && !self.options.dry_run)
    }

    /// The offer to load the drivers found, if there are any.
    pub fn drivers_offer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let spec = self.found_drivers()?.to_string();
        Some(
            row()
                .gap(px(10.))
                .items_center()
                .child(hint(format!(
                    "Extra drivers are plugged in ({spec}). They run as part \
                     of the system: only load those you trust."
                )))
                .child(
                    button(
                        "load-found-drivers",
                        if self.loading_drivers {
                            "Loading…"
                        } else {
                            "Load the drivers"
                        }
                    )
                    .disabled(self.loading_drivers)
                    .on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.load_drivers_from(spec.clone(), cx);
                        }
                    ))
                )
                .into_any_element()
        )
    }

    /// The package source page.
    fn render_source(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let option = draft.option;
        let looking = draft.looking;
        let other = draft.candidates.len() + 1;
        let mut cards =
            vec![choice("The network", "Download from the registries.")];
        cards.extend(
            draft
                .candidates
                .iter()
                .map(|found| choice("Offline", found.describe()))
        );
        cards.push(choice(
            "Offline: another folder",
            "Or LABEL=<volume label>[/<folder>], for a volume mounted when \
             installing."
        ));
        column()
            .child(Self::heading(
                "Installation source",
                "Where the packages come from."
            ))
            .child(div().mt(px(14.)).child(info_box(format!(
                "Offline install (packages from a folder or USB stick): a \
                 package set made with 'zoi sync --output' and 'zoi download \
                 --deps --db' on any machine with Zoi. Volumes labelled {} \
                 are looked at too.",
                zoios_installer::offline::LABEL
            ))))
            .child(
                choices(
                    "source",
                    "Installation source",
                    cards.into_iter().enumerate().collect(),
                    |index| *index == option,
                    Self::pick_option,
                    cx
                )
                .mt(px(14.))
            )
            .when(looking, |c| {
                c.child(
                    div().mt(px(8.)).child(hint("Looking for package sets…"))
                )
            })
            .when(option == other, |c| {
                c.child(
                    div().mt(px(12.)).child(field(
                        "Package folder",
                        self.text_field("folder")
                    ))
                )
            })
            .into_any_element()
    }

    /// Picks option `index` of the page.
    pub fn pick_option(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.draft {
            draft.option = index;
        }
        cx.notify();
    }

    /// Keeps a software page.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_software(
        &mut self,
        page: Page,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        let packages = self.value("packages", cx);
        let registries = self.value("registries", cx);
        let folder = self.value("folder", cx);
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        match page {
            Page::Packages => {
                draft.config.packages =
                    packages.split_whitespace().map(String::from).collect();
            }
            Page::Registries => {
                draft.config.registries =
                    registries.split_whitespace().map(String::from).collect();
            }
            Page::Source => {
                let spec = if draft.option == 0 {
                    None
                } else if let Some(candidate) =
                    draft.candidates.get(draft.option - 1)
                {
                    let platform =
                        zoi_core::utils::get_platform().unwrap_or_default();
                    zoios_installer::offline::check(candidate, &platform)
                        .map_err(|e| format!("{e:#}"))?;
                    Some(candidate.path.to_string_lossy().into_owned())
                } else {
                    let spec = folder.trim().to_string();
                    if !zoios_installer::offline::valid_spec(&spec) {
                        return Err(format!(
                            "'{spec}' is neither an absolute path nor \
                             LABEL=..."
                        ));
                    }
                    Some(spec)
                };
                draft.config.offline_packages = spec;
            }
            _ => {}
        }
        // A profile's bootloader (a desktop's GRUB) replaces the default.
        if page == Page::Profile {
            self.refresh_bootloader();
        }
        Ok(())
    }
}

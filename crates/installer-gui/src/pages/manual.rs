//! Partitioning by hand: cfdisk in a terminal window, then what each
//! partition is for, checked as the TUI checks it ([`manual::validate`]).

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px
};
use zoios_installer::beside::{DiskDetails, TablePartition};
use zoios_installer::config::{
    Bootloader, DiskConfig, Filesystem, ManualLayout, ManualMount,
    ManualPartition
};
use zoios_installer::manual;
use zoios_installer::review::Severity;

use crate::app::Installer;
use crate::theme;
use crate::widgets::{
    Tone, button, check_row, column, field, findings_box, note_line, panel,
    reachable, row, tag
};

/// `bytes` in GiB or MiB.
fn size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let gib = bytes as f64 / f64::from(1u32 << 30);
    if gib >= 1. {
        format!("{gib:.1} GiB")
    } else {
        format!("{} MiB", bytes >> 20)
    }
}

/// The value of a partition's use in its select.
fn use_value(mount: Option<ManualMount>) -> String {
    mount.map_or_else(|| "none".to_string(), |m| m.path().to_string())
}

/// What the formatting of `part`, used as `used` in `layout`, does to it,
/// and whether that cannot be turned off.
fn format_note(
    layout: &ManualLayout,
    details: &DiskDetails,
    part: &TablePartition,
    used: &ManualPartition
) -> (String, bool) {
    let (fstype, label) = manual::filesystem_of(details, part);
    let empty = fstype.is_empty();
    let var = used.mount == ManualMount::Var;
    let forced =
        empty || var || (used.mount == ManualMount::Root && layout.encrypt);
    let mut text = if empty {
        "It holds no filesystem yet.".to_string()
    } else if var {
        format!(
            "It holds {fstype}, which is erased: /var records which packages \
             are installed."
        )
    } else if forced {
        "Encrypting / formats it.".to_string()
    } else {
        let label = if label.is_empty() {
            String::new()
        } else {
            format!(" \"{label}\"")
        };
        format!(
            "It holds {fstype}{label}, which formatting erases; else it is \
             kept as it is."
        )
    };
    if manual::random_key_swap(layout, details, used).is_some() {
        text.push_str(
            " The swap is encrypted with a new random key at each start."
        );
    }
    (text, forced)
}

impl Installer {
    /// The bootloader the layout is checked for.
    fn manual_bootloader(&self) -> Bootloader {
        self.draft.as_ref().map_or(Bootloader::SystemdBoot, |d| {
            d.config.bootloader.as_ref().map_or_else(
                || {
                    d.config
                        .default_bootloader(self.distro(), self.facts.uefi)
                        .kind
                },
                |b| b.kind
            )
        })
    }

    /// Sets up the manual page: reads the disk and gives its partitions
    /// the uses their types suggest, keeping earlier choices.
    pub fn setup_manual(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let previous = match &self.config.disk {
            Some(DiskConfig::Manual(m)) if !m.keep_home => Some(m.clone()),
            _ => None
        };
        let device = self
            .pending_device
            .take()
            .or_else(|| previous.as_ref().map(|m| m.device.clone()));
        self.default_bootloader();
        let Some(device) = device else {
            return;
        };
        if let Some(draft) = &mut self.draft {
            draft.disk.device = Some(device.clone());
            draft.disk.manual = previous.filter(|m| m.device == device);
        }
        let first =
            self.draft.as_ref().is_some_and(|d| d.disk.manual.is_none());
        self.reread_manual(window, cx);
        if first {
            let details = self
                .draft
                .as_ref()
                .and_then(|d| d.disk.details.clone())
                .and_then(Result::ok);
            let text = manual::instructions(&manual::Situation {
                device: &device,
                uefi: self.facts.uefi,
                bootloader: self.manual_bootloader(),
                details: details.as_ref(),
                encrypt: false,
                own: &self.options.distro.id
            });
            self.message("Partition manually", &text, cx);
        }
    }

    /// Reads the disk again and rebuilds the uses and their selects.
    pub fn reread_manual(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let bootloader = self.manual_bootloader();
        let inspect = self.facts.inspect.clone();
        let Some(draft) = &mut self.draft else { return };
        let Some(device) = draft.disk.device.clone() else {
            return;
        };
        let details = inspect(&device);
        if let Ok(details) = &details {
            // Earlier choices stay for the partitions still there.
            let mut current = manual::prefill(details, bootloader);
            if let Some(old) = &draft.disk.manual {
                current.encrypt = old.encrypt;
                current.unlock = old.unlock;
                current.compress = old.compress;
                for part in &old.partitions {
                    if let Some(kept) = manual::find(details, &part.partition) {
                        // The same one can be named in two ways.
                        current.partitions.retain(|p| {
                            manual::find(details, &p.partition)
                                .is_none_or(|t| t.node != kept.node)
                        });
                        current.partitions.push(part.clone());
                    }
                }
            }
            draft.disk.manual = Some(current);
        }
        draft.disk.details = Some(details);
        draft.disk.selected = None;
        self.rebuild_manual_form(window, cx);
        cx.notify();
    }

    /// The selects of the partitions' uses.
    fn rebuild_manual_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.form = crate::app::Form::default();
        let Some(draft) = &self.draft else { return };
        let Some(Ok(details)) = draft.disk.details.clone() else {
            return;
        };
        let layout = draft.disk.manual.clone();
        for (i, part) in details.table.partitions.iter().enumerate() {
            let mut options: Vec<(String, String)> = ManualMount::ALL
                .iter()
                .map(|m| (m.path().to_string(), m.path().to_string()))
                .collect();
            options.push(("none".to_string(), "not used".to_string()));
            let current = layout
                .as_ref()
                .and_then(|l| Self::use_of(l, &details, part))
                .map(|p| p.mount);
            self.choice(
                &format!("use-{i}"),
                options,
                &use_value(current),
                false,
                window,
                cx
            );
        }
        let fs_options = Filesystem::ALL
            .iter()
            .map(|f| (f.name().to_string(), f.name().to_string()))
            .collect();
        self.choice("part-fs", fs_options, "", false, window, cx);
    }

    /// The use `layout` gives `part`.
    fn use_of<'a>(
        layout: &'a ManualLayout,
        details: &DiskDetails,
        part: &TablePartition
    ) -> Option<&'a ManualPartition> {
        layout.partitions.iter().find(|p| {
            manual::find(details, &p.partition)
                .is_some_and(|t| t.node == part.node)
        })
    }

    /// Called when a select of the manual page changes.
    pub fn manual_choice(
        &mut self,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let own = self.options.distro.id.clone();
        let Some(draft) = &mut self.draft else { return };
        let Some(Ok(details)) = draft.disk.details.clone() else {
            return;
        };
        let Some(layout) = &mut draft.disk.manual else {
            return;
        };
        if let Some(index) = key
            .strip_prefix("use-")
            .and_then(|i| i.parse::<usize>().ok())
        {
            let Some(part) = details.table.partitions.get(index) else {
                return;
            };
            layout.partitions.retain(|p| {
                manual::find(&details, &p.partition)
                    .is_none_or(|t| t.node != part.node)
            });
            draft.disk.selected = Some(index);
            if let Some(mount) =
                ManualMount::ALL.into_iter().find(|m| m.path() == value)
            {
                let (fstype, _) = manual::filesystem_of(&details, part);
                let filesystem = mount.takes_filesystem().then(|| {
                    Filesystem::ALL
                        .into_iter()
                        .find(|f| f.name() == fstype)
                        .unwrap_or_else(|| Filesystem::suggested(mount))
                });
                // Formatting is chosen below; a partition without a
                // filesystem has to be, and so does /var.
                let format = fstype.is_empty()
                    || mount == ManualMount::Var
                    || (mount == ManualMount::Root && layout.encrypt);
                let _ = own;
                layout.partitions.push(ManualPartition {
                    partition: manual::reference(part),
                    mount,
                    filesystem,
                    format,
                    format_anyway: false
                });
                if let Some(fs) = filesystem {
                    let name = fs.name().to_string();
                    if let Some((state, values)) =
                        self.form.selects.get("part-fs")
                    {
                        let index = values.iter().position(|v| *v == name);
                        state.update(cx, |state, cx| {
                            state.set_selected_index(
                                index.map(gpui_kit::component::IndexPath::new),
                                window,
                                cx
                            );
                        });
                    }
                }
            }
        } else if key == "part-fs"
            && let Some(index) = draft.disk.selected
            && let Some(part) = details.table.partitions.get(index)
            && let Some(entry) = layout.partitions.iter_mut().find(|p| {
                manual::find(&details, &p.partition)
                    .is_some_and(|t| t.node == part.node)
            })
        {
            entry.filesystem =
                Filesystem::ALL.into_iter().find(|f| f.name() == value);
        }
        cx.notify();
    }

    /// Changes the layout with `change`.
    fn change_manual(
        &mut self,
        change: impl FnOnce(&mut ManualLayout, &DiskDetails, Option<usize>),
        cx: &mut Context<Self>
    ) {
        if let Some(draft) = &mut self.draft
            && let Some(Ok(details)) = draft.disk.details.clone()
            && let Some(layout) = &mut draft.disk.manual
        {
            change(layout, &details, draft.disk.selected);
        }
        cx.notify();
    }

    /// Selects partition `index` (its details show below the table).
    fn select_partition(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let mut filesystem = None;
        if let Some(draft) = &mut self.draft {
            draft.disk.selected = Some(index);
            if let (Some(Ok(details)), Some(layout)) =
                (&draft.disk.details, &draft.disk.manual)
                && let Some(part) = details.table.partitions.get(index)
            {
                filesystem = Self::use_of(layout, details, part)
                    .and_then(|p| p.filesystem);
            }
        }
        if let Some((state, values)) = self.form.selects.get("part-fs") {
            let index = filesystem
                .and_then(|f| values.iter().position(|v| v == f.name()));
            state.update(cx, |state, cx| {
                state.set_selected_index(
                    index.map(gpui_kit::component::IndexPath::new),
                    window,
                    cx
                );
            });
        }
        cx.notify();
    }

    /// Opens cfdisk on the disk in a terminal window, and reads the table
    /// again when it closes.
    fn open_cfdisk(&mut self, cx: &mut Context<Self>) {
        let Some(device) =
            self.draft.as_ref().and_then(|d| d.disk.device.clone())
        else {
            return;
        };
        if zoios_installer::tui::find_program("cfdisk").is_none() {
            self.message(
                "cfdisk is missing",
                &format!(
                    "cfdisk is not on this live system. Partition {device} \
                     with fdisk, gdisk or parted in a terminal, then read the \
                     table again."
                ),
                cx
            );
            return;
        }
        self.terminal_open = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let result =
                crate::system::run_in_terminal("cfdisk", &[device.as_str()])
                    .and_then(|status| {
                        if status.success() {
                            Ok(())
                        } else {
                            Err(format!("cfdisk stopped with {status}."))
                        }
                    });
            // The kernel learns of the new partitions, whatever cfdisk did.
            let _ = std::process::Command::new("partprobe")
                .arg(&device)
                .status();
            let _ =
                std::process::Command::new("udevadm").arg("settle").status();
            result
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.terminal_open = false;
                if let Err(e) = result {
                    this.message("cfdisk", &e, cx);
                }
                this.reread_pending = true;
                // What the disks hold may be something else now.
                this.rescan(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// The manual page.
    pub fn render_manual(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let device = draft.disk.device.clone().unwrap_or_default();
        let selected = draft.disk.selected;
        let heading = Self::heading(
            "Partition manually",
            format!(
                "Choose what each partition of {device} is for. The partition \
                 table is not changed here."
            )
        );
        let actions = row()
            .mt(px(14.))
            .gap(px(10.))
            .child(
                button("cfdisk", format!("Open cfdisk on {device}"))
                    .icon(IconName::SquareTerminal)
                    .disabled(self.terminal_open)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.open_cfdisk(cx))
                    )
            )
            .child(
                button("reread", "Read the table again")
                    .ghost()
                    .icon(IconName::RotateCcw)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reread_manual(window, cx);
                    }))
            )
            .child(
                button("how", "How to partition")
                    .ghost()
                    .icon(IconName::Info)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_manual_instructions(cx);
                    }))
            );
        let details = match &draft.disk.details {
            Some(Ok(details)) => details.clone(),
            Some(Err(e)) => {
                return column()
                    .child(heading)
                    .child(actions)
                    .child(div().mt(px(12.)).child(findings_box(
                        "manual-error",
                        &format!("Cannot read the partition table of {device}"),
                        &[
                            e.clone(),
                            "Open cfdisk and write a GPT.".to_string()
                        ],
                        true
                    )))
                    .into_any_element();
            }
            None => {
                return column()
                    .child(heading)
                    .child(actions)
                    .into_any_element();
            }
        };
        let layout =
            draft.disk.manual.clone().unwrap_or_else(|| ManualLayout {
                device: device.clone(),
                partitions: Vec::new(),
                encrypt: false,
                unlock: zoios_installer::config::Unlock::Passphrase,
                compress: true,
                keep_home: false
            });
        let header = row()
            .px(px(12.))
            .py(px(9.))
            .border_b_1()
            .border_color(theme::border())
            .text_size(px(11.5))
            .font_weight(theme::heading())
            .text_color(theme::muted_foreground())
            .child(div().w(px(136.)).child("PARTITION"))
            .child(div().w(px(110.)).child("SIZE"))
            .child(div().flex_1().child("TYPE"))
            .child(div().w(px(150.)).child("HOLDS"))
            .child(div().w(px(150.)).child("USE"))
            .child(div().w(px(130.)));
        let rows: Vec<AnyElement> = details
            .table
            .partitions
            .iter()
            .enumerate()
            .map(|(i, part)| {
                let (fstype, label) = manual::filesystem_of(&details, part);
                let used = Self::use_of(&layout, &details, part);
                let state = used.map(|p| {
                    if p.format {
                        let fs = match p.mount {
                            ManualMount::Swap => "swap",
                            m if m.takes_filesystem() => {
                                p.filesystem.map_or("", Filesystem::name)
                            }
                            _ => "vfat"
                        };
                        tag(format!("FORMAT {fs}"), Tone::Danger)
                    } else {
                        tag("keep", Tone::Neutral)
                    }
                });
                let line = row().id(SharedString::from(format!("part-{i}")));
                reachable(line)
                    .role(gpui_kit::Role::Button)
                    .aria_label(part.node.clone())
                    .items_center()
                    .px(px(12.))
                    .py(px(7.))
                    .text_size(px(13.))
                    .border_b_1()
                    .border_color(theme::hairline())
                    .cursor_pointer()
                    .when(selected == Some(i), |r| {
                        r.bg(theme::primary_tint(0.12))
                    })
                    .child(
                        div()
                            .w(px(136.))
                            .font_family(theme::mono())
                            .text_size(px(12.5))
                            .child(
                                part.node
                                    .trim_start_matches("/dev/")
                                    .to_string()
                            )
                    )
                    .child(
                        div()
                            .w(px(110.))
                            .child(size(details.table.bytes(part.size)))
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(manual::type_name(&part.kind))
                    )
                    .child(
                        div()
                            .w(px(150.))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(theme::muted_foreground())
                            .child(
                                format!("{fstype} {label}").trim().to_string()
                            )
                    )
                    .child(
                        div()
                            .w(px(150.))
                            .pr(px(12.))
                            .child(self.select_field(&format!("use-{i}")))
                    )
                    .child(div().w(px(130.)).flex().children(state))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_partition(i, window, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let table = panel()
            .mt(px(12.))
            .overflow_hidden()
            .child(header)
            .children(rows);
        let findings = manual::validate(
            &layout,
            &details,
            self.facts.uefi,
            self.manual_bootloader(),
            &self.options.distro.id
        );
        let errors: Vec<String> = findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
            .map(|f| f.text.clone())
            .collect();
        let warnings: Vec<String> = findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .map(|f| f.text.clone())
            .collect();
        let mut content = column().child(heading).child(actions).child(table);
        if let Some(index) = selected
            && let Some(part) = details.table.partitions.get(index)
            && let Some(used) = Self::use_of(&layout, &details, part)
        {
            content = content.child(
                self.render_partition_panel(&details, part, used, &layout, cx)
            );
        }
        if layout
            .partitions
            .iter()
            .any(|p| p.mount == ManualMount::Root)
            && selected.is_none()
        {
            content = content.child(
                panel().mt(px(12.)).px(px(14.)).py(px(12.)).child(
                    check_row(
                        "manual-encrypt",
                        "Encrypt / (LUKS2)",
                        "It is formatted; the passphrase is set under \
                         Encryption.",
                        layout.encrypt
                    )
                    .on_change(cx.listener(
                        |this, _, _, cx| {
                            this.change_manual(
                                |layout, _, _| {
                                    layout.encrypt = !layout.encrypt;
                                    if layout.encrypt
                                        && let Some(root) = layout
                                            .partitions
                                            .iter_mut()
                                            .find(|p| {
                                                p.mount == ManualMount::Root
                                            })
                                    {
                                        root.format = true;
                                    }
                                },
                                cx
                            );
                        }
                    ))
                )
            );
        }
        content = content.child(
            column()
                .mt(px(12.))
                .gap(px(8.))
                .when(!errors.is_empty(), |c| {
                    c.child(findings_box(
                        "manual-errors",
                        "Fix these first",
                        &errors,
                        true
                    ))
                })
                .when(!warnings.is_empty(), |c| {
                    c.child(findings_box(
                        "manual-warnings",
                        "Before you go on",
                        &warnings,
                        false
                    ))
                })
                .when(errors.is_empty() && warnings.is_empty(), |c| {
                    c.child(note_line(
                        IconName::CircleCheck,
                        theme::success(),
                        "Every partition has a use that works."
                    ))
                })
        );
        content.into_any_element()
    }

    /// The selected partition: its filesystem, and whether it is
    /// formatted.
    fn render_partition_panel(
        &self,
        details: &DiskDetails,
        part: &TablePartition,
        used: &ManualPartition,
        layout: &ManualLayout,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let encrypt = layout.encrypt;
        let node = part.node.trim_start_matches("/dev/").to_string();
        let (description, forced) = format_note(layout, details, part, used);
        let loaders = zoios_installer::beside::other_loaders(
            &details.esp_files,
            &self.options.distro.id
        );
        let esp = zoios_installer::parttype::is(
            &part.kind,
            zoios_installer::parttype::ESP
        );
        let show_anyway = used.format && esp && !loaders.is_empty();
        let format = used.format;
        panel()
            .mt(px(12.))
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_row()
            .gap(px(20.))
            .items_center()
            .when(used.mount.takes_filesystem(), |p| {
                p.child(div().w(px(200.)).child(field(
                    format!("Filesystem for {}", used.mount.path()),
                    self.select_field("part-fs")
                )))
            })
            .child(
                div().flex_1().child(
                    check_row(
                        "part-format",
                        format!("Format {node}"),
                        description,
                        format
                    )
                    .on_change(cx.listener(
                        move |this, _, _, cx| {
                            if forced {
                                return;
                            }
                            this.change_manual(
                                |layout, details, selected| {
                                    if let Some(part) = selected.and_then(|i| {
                                        details.table.partitions.get(i)
                                    }) && let Some(entry) =
                                        layout.partitions.iter_mut().find(|p| {
                                            manual::find(details, &p.partition)
                                                .is_some_and(|t| {
                                                    t.node == part.node
                                                })
                                        })
                                    {
                                        entry.format = !entry.format;
                                        if !entry.format {
                                            entry.format_anyway = false;
                                        }
                                    }
                                },
                                cx
                            );
                        }
                    ))
                )
            )
            .when(show_anyway, |p| {
                p.child(
                    div().flex_1().child(
                        check_row(
                            "part-format-anyway",
                            "Format it anyway",
                            format!(
                                "It holds the boot loaders of {}: formatting \
                                 it makes them unbootable.",
                                loaders
                                    .iter()
                                    .map(|l| l.title.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            used.format_anyway
                        )
                        .on_change(cx.listener(
                            |this, _, _, cx| {
                                this.change_manual(
                                    |layout, details, selected| {
                                        if let Some(part) =
                                            selected.and_then(|i| {
                                                details.table.partitions.get(i)
                                            })
                                            && let Some(entry) = layout
                                                .partitions
                                                .iter_mut()
                                                .find(|p| {
                                                    manual::find(
                                                        details,
                                                        &p.partition
                                                    )
                                                    .is_some_and(|t| {
                                                        t.node == part.node
                                                    })
                                                })
                                        {
                                            entry.format_anyway =
                                                !entry.format_anyway;
                                        }
                                    },
                                    cx
                                );
                            }
                        ))
                    )
                )
            })
            .when(used.mount == ManualMount::Root, |p| {
                p.child(
                    div().flex_1().child(
                        check_row(
                            "manual-encrypt",
                            "Encrypt / (LUKS2)",
                            "Formats it; set up under Encryption.",
                            encrypt
                        )
                        .on_change(cx.listener(
                            |this, _, _, cx| {
                                this.change_manual(
                                    |layout, _, _| {
                                        layout.encrypt = !layout.encrypt;
                                        if layout.encrypt
                                            && let Some(root) = layout
                                                .partitions
                                                .iter_mut()
                                                .find(|p| {
                                                    p.mount == ManualMount::Root
                                                })
                                        {
                                            root.format = true;
                                        }
                                    },
                                    cx
                                );
                            }
                        ))
                    )
                )
            })
            .into_any_element()
    }

    /// Shows how to partition the disk.
    fn show_manual_instructions(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else { return };
        let Some(device) = draft.disk.device.clone() else {
            return;
        };
        let details = draft.disk.details.clone().and_then(Result::ok);
        let encrypt = draft.disk.manual.as_ref().is_some_and(|m| m.encrypt);
        let text = manual::instructions(&manual::Situation {
            device: &device,
            uefi: self.facts.uefi,
            bootloader: self.manual_bootloader(),
            details: details.as_ref(),
            encrypt,
            own: &self.options.distro.id
        });
        self.message("Partition manually", &text, cx);
    }

    /// Keeps the manual page.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_manual(
        &mut self,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        let _ = cx;
        let bootloader = self.manual_bootloader();
        let uefi = self.facts.uefi;
        let own = self.options.distro.id.clone();
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        let Some(Ok(details)) = &draft.disk.details else {
            return Err("The partition table was not read.".to_string());
        };
        let Some(layout) = draft.disk.manual.clone() else {
            return Err("The partition table was not read.".to_string());
        };
        let errors: Vec<String> =
            manual::validate(&layout, details, uefi, bootloader, &own)
                .into_iter()
                .filter(|f| f.severity == Severity::Error)
                .map(|f| f.text)
                .collect();
        if let Some(first) = errors.first() {
            return Err(format!("Fix these first: {first}"));
        }
        let disk = DiskConfig::Manual(layout);
        if disk
            .root_filesystem()
            .is_some_and(|f| f != Filesystem::Btrfs)
        {
            draft.config.btrfs_scrub = None;
        }
        draft.config.disk = Some(disk);
        Ok(())
    }
}

/// What is said about the partitions.
#[cfg(test)]
mod tests {
    use super::*;

    /// A new swap beside an encrypted `/` is encrypted, and said to be.
    #[test]
    fn a_swap_with_a_random_key_says_so() {
        let details =
            crate::testing::inspect("/dev/nvme0n1").expect("the disk");
        let part = details.table.partitions.get(3).expect("a partition");
        let used = ManualPartition {
            partition: manual::reference(part),
            mount: ManualMount::Swap,
            filesystem: None,
            format: true,
            format_anyway: false
        };
        let mut layout = ManualLayout {
            device: "/dev/nvme0n1".to_string(),
            partitions: vec![used.clone()],
            encrypt: false,
            unlock: zoios_installer::config::Unlock::Passphrase,
            compress: true,
            keep_home: false
        };
        let (text, forced) = format_note(&layout, &details, part, &used);
        assert!(forced);
        assert!(!text.contains("random key"), "{text}");
        layout.encrypt = true;
        let (text, _) = format_note(&layout, &details, part, &used);
        assert!(text.contains("a new random key at each start"), "{text}");
    }
}

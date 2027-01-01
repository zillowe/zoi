//! System: swap, the bootloader, Secure Boot, access control, and the network
//! and host name.

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled,
    Window, div, px
};
use zoi_system::dns::{Dns, DnsSetting};
use zoios_installer::config::{
    Bootloader, BootloaderConfig, Firewall, Network, StaticNetwork, Swap, Zram,
    ZramAlgorithm
};
use zoios_installer::{netlink, secureboot};

use crate::app::Installer;
use crate::pages::section;
use crate::summary::{Page, capitalized};
use crate::theme;
use crate::widgets::{
    button, check_row, choice, choices, column, columns, field, hint, info_box,
    row
};

impl Installer {
    /// Sets up a system page.
    pub fn setup_system(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match page {
            Page::Swap => {
                let size = self
                    .config
                    .swap_file_gib(self.facts.memory_kib)
                    .unwrap_or_else(|| {
                        zoios_installer::config::default_swap_gib(
                            self.facts.memory_kib
                        )
                    });
                self.input(
                    "swap-size",
                    &size.to_string(),
                    "GiB",
                    false,
                    window,
                    cx
                );
                let zram = self.config.zram.unwrap_or_default();
                let size =
                    zram.size_gib.map_or_else(String::new, |g| g.to_string());
                self.input(
                    "zram-size",
                    &size,
                    "Half the RAM",
                    false,
                    window,
                    cx
                );
                let algorithms = ZramAlgorithm::ALL
                    .iter()
                    .map(|a| (a.name().to_string(), a.title().to_string()))
                    .collect();
                self.choice(
                    "zram-algorithm",
                    algorithms,
                    zram.algorithm.name(),
                    false,
                    window,
                    cx
                );
            }
            Page::SecureBoot => {
                let choices = self.secure_boot_choices();
                let option =
                    secureboot::chosen(&choices, self.config.secure_boot);
                if let Some(draft) = &mut self.draft {
                    draft.option = option;
                }
                let password =
                    self.credentials.mok_password.clone().unwrap_or_default();
                for (key, hint) in [
                    ("mok-pass1", "8 or more digits"),
                    ("mok-pass2", "The same again")
                ] {
                    self.input(key, &password, hint, true, window, cx);
                }
            }
            Page::Tailscale => {
                let settings = self.config.tailscale.clone();
                if let Some(draft) = &mut self.draft {
                    draft.option = usize::from(settings.is_some());
                }
                let server = settings
                    .and_then(|settings| settings.login_server)
                    .unwrap_or_default();
                let key =
                    self.credentials.tailscale_key.clone().unwrap_or_default();
                for (name, value, hint, secret) in [
                    ("tailscale-server", &server, "Tailscale's own", false),
                    ("tailscale-key", &key, "None: open a link", true)
                ] {
                    self.input(name, value, hint, secret, window, cx);
                }
            }
            Page::Battery => {
                let limited =
                    zoios_installer::machine::limits_charge(&self.config);
                if let Some(draft) = &mut self.draft {
                    draft.option = usize::from(limited);
                }
            }
            Page::Network => {
                let hostname = self.config.hostname.clone();
                self.input(
                    "hostname",
                    &hostname,
                    "Host name",
                    false,
                    window,
                    cx
                );
                let (interface, address, gateway, dns) =
                    match &self.config.network {
                        Network::Static(n) => (
                            n.interface.clone(),
                            n.address.clone(),
                            n.gateway.clone().unwrap_or_default(),
                            n.dns.join(" ")
                        ),
                        _ => Default::default()
                    };
                self.interface_choice(&interface, window, cx);
                self.input(
                    "address",
                    &address,
                    "192.168.1.15/24",
                    false,
                    window,
                    cx
                );
                self.input(
                    "gateway",
                    &gateway,
                    "Empty for none",
                    false,
                    window,
                    cx
                );
                self.input("dns", &dns, "Space-separated", false, window, cx);
                let own = match &self.config.dns {
                    Some(Dns::Custom(servers)) => servers.join(" "),
                    _ => String::new()
                };
                self.input(
                    "own-dns",
                    &own,
                    "194.242.2.2#dns.mullvad.net 192.168.1.1",
                    false,
                    window,
                    cx
                );
                let links = netlink::text(&self.config.links);
                self.input(
                    "links",
                    &links,
                    "bridge=br0:enp1s0",
                    false,
                    window,
                    cx
                );
                let proxy = self.config.proxy.clone().unwrap_or_default();
                self.input(
                    "proxy",
                    &proxy,
                    "http://proxy.example.org:3128",
                    false,
                    window,
                    cx
                );
                let domain = self.config.domain.clone().unwrap_or_default();
                let password = self
                    .credentials
                    .domain_password
                    .clone()
                    .unwrap_or_default();
                let ou = domain.computer_ou.unwrap_or_default();
                for (key, value, example, secret) in [
                    ("domain", &domain.name, "ad.example.org", false),
                    ("domain-user", &domain.user, "Administrator", false),
                    ("domain-password", &password, "Its password", true),
                    ("domain-ou", &ou, "The domain's default", false)
                ] {
                    self.input(key, value, example, secret, window, cx);
                }
                let option = match self.config.network {
                    Network::Networkd => 0,
                    Network::NetworkManager => 1,
                    Network::Static(_) => 2,
                    Network::None => 3
                };
                if let Some(draft) = &mut self.draft {
                    draft.option = option;
                }
            }
            _ => {}
        }
    }

    /// Adds the field of the network interface, on `current` (empty: the
    /// first): a select of those there are, or an input without any.
    pub fn interface_choice(
        &mut self,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if self.facts.interfaces.is_empty() {
            self.form.selects.remove("interface");
            self.input("interface", current, "enp1s0", false, window, cx);
            return;
        }
        self.form.inputs.remove("interface");
        let options = self
            .facts
            .interfaces
            .iter()
            .map(|i| (i.clone(), i.clone()))
            .collect();
        let current = if current.is_empty() {
            self.facts.interfaces.first().cloned().unwrap_or_default()
        } else {
            current.to_string()
        };
        self.choice("interface", options, &current, false, window, cx);
    }

    /// Called when a select of the network page changes.
    pub fn network_choice(&mut self, _key: &str, _value: &str) {}

    /// Changes the draft with `change`.
    pub fn change_draft(
        &mut self,
        change: impl FnOnce(&mut crate::app::Draft),
        cx: &mut Context<Self>
    ) {
        if let Some(draft) = &mut self.draft {
            change(draft);
        }
        cx.notify();
    }

    /// Turns hibernation on or off in the draft, with the swap file size
    /// that goes with it.
    fn toggle_hibernation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let memory = self.facts.memory_kib;
        let Some(draft) = &mut self.draft else {
            return;
        };
        draft.config.hibernate = !draft.config.hibernate;
        let size = if draft.config.hibernate {
            zoios_installer::config::hibernation_gib(memory)
        } else {
            zoios_installer::config::default_swap_gib(memory)
        };
        self.set_value("swap-size", &size.to_string(), window, cx);
        cx.notify();
    }

    /// Keeps the compression chosen for zram in the draft.
    pub fn zram_choice(&mut self, value: &str) {
        let algorithm =
            ZramAlgorithm::ALL.into_iter().find(|a| a.name() == value);
        if let Some(algorithm) = algorithm
            && let Some(draft) = &mut self.draft
        {
            draft
                .config
                .zram
                .get_or_insert_with(Zram::default)
                .algorithm = algorithm;
        }
    }

    /// The size and compression of zram.
    fn zram_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let memory =
            zoios_installer::config::hibernation_gib(self.facts.memory_kib);
        column()
            .mt(px(12.))
            .w(px(560.))
            .gap(px(6.))
            .child(
                row()
                    .gap(px(12.))
                    .child(div().w(px(220.)).child(field(
                        "zram size (GiB)",
                        self.text_field("zram-size")
                    )))
                    .child(div().flex_1().child(field(
                        "Compression",
                        self.select_field("zram-algorithm")
                    )))
            )
            .child(
                row().child(
                    button(
                        "zram-as-ram",
                        format!("As large as the RAM ({memory} GiB)")
                    )
                    .on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.set_value(
                                "zram-size",
                                &memory.to_string(),
                                window,
                                cx
                            );
                            cx.notify();
                        }
                    ))
                )
            )
            .child(hint(
                "The size is how much memory it can take in; compressed, that \
                 uses about a third of it. Empty: half the RAM, up to 8 GiB."
            ))
            .into_any_element()
    }

    /// The privacy and security page.
    fn render_hardening(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let rows: Vec<AnyElement> = draft
            .config
            .hardening_offered(self.distro())
            .into_iter()
            .map(|option| {
                let name = option.name.clone();
                check_row(
                    SharedString::from(format!("hardening-{name}")),
                    option.title().to_string(),
                    option.description_for(self.facts.memory_kib),
                    draft.config.hardening.contains(&name)
                )
                .on_change(cx.listener(move |this, _, _, cx| {
                    this.change_draft(|d| d.config.toggle_hardening(&name), cx);
                }))
                .into_any_element()
            })
            .collect();
        column()
            .child(Self::heading(
                "Privacy & security",
                "Stricter than most computers need, and each has a cost. They \
                 can be changed later as well."
            ))
            .child(column().mt(px(18.)).gap(px(14.)).children(rows))
            .into_any_element()
    }

    /// The boot screen page.
    fn render_boot_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let current = draft
            .config
            .boot_screen(self.distro())
            .map(|s| s.name.clone());
        let cards = self
            .distro()
            .boot_screens
            .iter()
            .map(|s| {
                let card = choice(s.title().to_string(), s.description.clone());
                (s.name.clone(), card)
            })
            .collect();
        column()
            .child(Self::heading(
                "Boot screen",
                "What the computer shows while it starts. It can be changed \
                 later as well."
            ))
            .child(
                choices(
                    "boot-screen",
                    "Boot screen",
                    cards,
                    |name| Some(name) == current.as_ref(),
                    |this, name: String, cx| {
                        let distro = this.distro().clone();
                        this.change_draft(
                            |d| d.config.choose_boot_screen(&distro, &name),
                            cx
                        );
                    },
                    cx
                )
                .mt(px(18.))
            )
            .into_any_element()
    }

    /// The firewall page.
    fn render_firewall(
        current: Firewall,
        ssh: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let cards = Firewall::ALL
            .into_iter()
            .map(|firewall| {
                let description = match firewall {
                    Firewall::Firewalld => {
                        "Zones for each network, as the profile sets them up. \
                         Suggested."
                    }
                    Firewall::Ufw if ssh => {
                        "Simple rules on the command line. Refuses what comes \
                         in, but SSH."
                    }
                    Firewall::Ufw => {
                        "Simple rules on the command line. Refuses what comes \
                         in."
                    }
                };
                (firewall, choice(firewall.name(), description))
            })
            .collect();
        column()
            .child(Self::heading(
                "Firewall",
                "Decides what other computers may connect to."
            ))
            .child(
                choices(
                    "firewall",
                    "Firewall",
                    cards,
                    |firewall| *firewall == current,
                    |this, firewall, cx| {
                        this.change_draft(|d| d.config.firewall = firewall, cx);
                    },
                    cx
                )
                .mt(px(18.))
            )
            .into_any_element()
    }

    /// Draws a system page.
    pub fn render_system(
        &mut self,
        page: Page,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        match page {
            Page::Swap => {
                let swap = draft.config.swap;
                let hibernate = draft.config.hibernate;
                column()
                    .child(Self::heading(
                        "Swap",
                        "Room the system can move memory to when RAM runs \
                         short."
                    ))
                    .child(
                        choices(
                            "swap",
                            "Swap",
                            vec![
                                (
                                    Swap::Zram,
                                    choice(
                                        "zram",
                                        "Compressed swap in RAM: fast, and no \
                                         wear on the disk."
                                    )
                                ),
                                (
                                    Swap::File,
                                    choice(
                                        "A swap file",
                                        "On the root filesystem (on btrfs, in \
                                         its own subvolume)."
                                    )
                                ),
                                (
                                    Swap::ZramAndFile,
                                    choice(
                                        "zram and a swap file",
                                        "The file is used once zram is full."
                                    )
                                ),
                                (
                                    Swap::None,
                                    choice("No swap", "Nothing is set up.")
                                ),
                            ],
                            |kind| *kind == swap,
                            |this, kind, cx| {
                                this.change_draft(
                                    |d| {
                                        d.config.swap = kind;
                                        if kind == Swap::None {
                                            d.config.hibernate = false;
                                        }
                                    },
                                    cx
                                );
                            },
                            cx
                        )
                        .mt(px(18.))
                    )
                    .when(swap.has_zram(), |c| c.child(self.zram_fields(cx)))
                    .when(swap != Swap::None, |c| {
                        c.child(
                            div().mt(px(14.)).w(px(560.)).child(
                                check_row(
                                    "hibernate",
                                    "Hibernate",
                                    "The computer can switch off with \
                                     everything still open. Makes a swap file \
                                     as large as the RAM. Does not work with \
                                     Secure Boot.",
                                    hibernate
                                )
                                .on_change(
                                    cx.listener(|this, _, window, cx| {
                                        this.toggle_hibernation(window, cx);
                                    })
                                )
                            )
                        )
                    })
                    .when(draft.config.has_swap_file(), |c| {
                        c.child(
                            column()
                                .mt(px(12.))
                                .w(px(220.))
                                .gap(px(6.))
                                .child(field(
                                    "Swap file size (GiB)",
                                    self.text_field("swap-size")
                                ))
                                .child(hint(if hibernate {
                                    "As much as the RAM, to hibernate with the \
                                     memory full."
                                } else {
                                    "As much as the RAM (up to 8 GiB) unless \
                                     changed."
                                }))
                        )
                    })
                    .into_any_element()
            }
            Page::Bootloader => self.render_bootloader(cx),
            Page::SecureBoot => {
                let state = self.facts.secure_boot;
                let option = draft.option;
                let shim =
                    secureboot::ShimOffer::new(&self.config, self.distro());
                let offered = self.secure_boot_choices();
                let through_shim = offered
                    .get(option)
                    .and_then(|c| c.setup)
                    .is_some_and(|s| s.shim);
                let cards = offered
                    .into_iter()
                    .enumerate()
                    .map(|(i, c)| (i, choice(c.title, c.description)))
                    .collect();
                column()
                    .child(Self::heading(
                        "Secure Boot",
                        row()
                            .child("The firmware's Secure Boot: ")
                            .child(
                                div()
                                    .font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_color(theme::strong())
                                    .child(state.label())
                            )
                            .child(".")
                    ))
                    .child(
                        div()
                            .mt(px(14.))
                            .child(info_box(secureboot::advice(state, shim)))
                    )
                    .child(
                        choices(
                            "secure-boot",
                            "Secure Boot",
                            cards,
                            |i| *i == option,
                            Self::pick_option,
                            cx
                        )
                        .mt(px(14.))
                    )
                    .when(through_shim, |page| {
                        page.child(
                            row()
                                .mt(px(14.))
                                .gap(px(12.))
                                .child(div().flex_1().child(field(
                                    "One-time password",
                                    self.text_field("mok-pass1")
                                )))
                                .child(div().flex_1().child(field(
                                    "Repeat it",
                                    self.text_field("mok-pass2")
                                )))
                        )
                        .child(hint(secureboot::MOK_PASSWORD_HELP))
                    })
                    .into_any_element()
            }
            Page::AccessControl => {
                let current = draft.config.access_control(self.distro());
                let cards = self
                    .distro()
                    .access_controls()
                    .into_iter()
                    .map(|kind| {
                        let help =
                            zoios_installer::config::access_control_help(kind);
                        (kind, choice(kind.label(), help))
                    })
                    .collect();
                column()
                    .child(Self::heading(
                        "Access control",
                        "Limits what programs can reach, even when someone \
                         breaks into one."
                    ))
                    .child(
                        choices(
                            "access-control",
                            "Access control",
                            cards,
                            |kind| *kind == current,
                            |this, kind, cx| {
                                this.change_draft(
                                    |d| d.config.access_control = Some(kind),
                                    cx
                                );
                            },
                            cx
                        )
                        .mt(px(18.))
                    )
                    .into_any_element()
            }
            Page::Hardening => self.render_hardening(cx),
            Page::BootScreen => self.render_boot_screen(cx),
            Page::Firewall => Self::render_firewall(
                draft.config.firewall,
                draft.config.runs_ssh(self.distro()),
                cx
            ),
            Page::Tailscale => {
                let option = draft.option;
                self.render_tailscale(option, cx)
            }
            Page::Battery => Self::render_battery(draft.option, cx),
            _ => self.render_network(cx)
        }
    }

    /// The page of the battery, with the choice `option`: 1 is a limit.
    fn render_battery(option: usize, cx: &mut Context<Self>) -> AnyElement {
        use zoios_installer::machine::{CHARGE_LIMIT, CHARGE_LIMIT_HELP};

        let limit = format!("Stop charging at {CHARGE_LIMIT} %");
        let cards = vec![
            (
                0,
                choice(
                    "Charge it all the way",
                    "It lasts longest away from a plug."
                )
            ),
            (
                1,
                choice(
                    limit,
                    "For a computer that is plugged in most of the time."
                )
            ),
        ];
        column()
            .child(Self::heading("Battery", CHARGE_LIMIT_HELP))
            .child(
                choices(
                    "battery",
                    "How far it is charged",
                    cards,
                    |i| *i == option,
                    Self::pick_option,
                    cx
                )
                .mt(px(18.))
            )
            .into_any_element()
    }

    /// The page of Tailscale, with the choice `option`: 1 is on.
    fn render_tailscale(
        &self,
        option: usize,
        cx: &mut Context<Self>
    ) -> AnyElement {
        use zoios_installer::tailscale::{HELP, KEY_HELP, SERVER_HELP};

        let cards = vec![
            (
                0,
                choice(
                    "SSH answers every network",
                    "As far as the firewall lets it."
                )
            ),
            (
                1,
                choice(
                    "Reach this server only through Tailscale",
                    "SSH answers the computers of your Tailscale network."
                )
            ),
        ];
        column()
            .child(Self::heading(
                "Tailscale",
                "A private network between your own computers, wherever they \
                 are."
            ))
            .child(
                choices(
                    "tailscale",
                    "Who reaches SSH",
                    cards,
                    |i| *i == option,
                    Self::pick_option,
                    cx
                )
                .mt(px(18.))
            )
            .when(option == 1, |page| {
                page.child(div().mt(px(14.)).child(info_box(HELP)))
                    .child(
                        field("Auth key", self.text_field("tailscale-key"))
                            .mt(px(14.))
                    )
                    .child(hint(KEY_HELP))
                    .child(
                        field(
                            "Control server",
                            self.text_field("tailscale-server")
                        )
                        .mt(px(14.))
                    )
                    .child(hint(SERVER_HELP))
            })
            .into_any_element()
    }

    /// The bootloader page.
    fn render_bootloader(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let uefi = self.facts.uefi;
        let current = draft.config.bootloader.clone();
        let mut kinds = Vec::new();
        if uefi {
            kinds.push(Bootloader::SystemdBoot);
        }
        kinds.push(Bootloader::Grub);
        kinds.push(Bootloader::Limine);
        let cards = kinds
            .into_iter()
            .map(|kind| {
                let (title, description) = match kind {
                    Bootloader::SystemdBoot => {
                        ("systemd-boot", "The EFI system partition is /boot.")
                    }
                    Bootloader::Grub if uefi => {
                        ("GRUB", "The EFI system partition is /boot/efi.")
                    }
                    Bootloader::Grub => {
                        ("GRUB", "For machines started in BIOS mode.")
                    }
                    Bootloader::Limine => {
                        ("Limine", "/boot is a FAT partition.")
                    }
                };
                (kind, choice(title, description))
            })
            .collect();
        let systemd_boot = current
            .as_ref()
            .is_some_and(|b| b.kind == Bootloader::SystemdBoot);
        let uki_offered =
            systemd_boot && self.distro().features.contains_key("uki");
        let uki = current.as_ref().is_some_and(|b| b.uki);
        let removable = current.as_ref().is_some_and(|b| b.removable);
        column()
            .child(Self::heading(
                "Bootloader",
                if uefi {
                    "This machine started with UEFI."
                } else {
                    "This machine started in BIOS mode, so GRUB or Limine can \
                     boot it."
                }
            ))
            .child(
                columns(
                    choices(
                        "bootloader",
                        "Bootloader",
                        cards,
                        |kind| {
                            current.as_ref().is_some_and(|b| b.kind == *kind)
                        },
                        Self::pick_bootloader,
                        cx
                    ),
                    3
                )
                .mt(px(18.))
            )
            .child(
                column()
                    .mt(px(16.))
                    .gap(px(12.))
                    .when(uki_offered, |c| {
                        c.child(
                            check_row(
                                "uki",
                                "Boot unified kernel images",
                                "Kernel, initramfs and command line in one \
                                 EFI file, rebuilt on every update.",
                                uki
                            )
                            .on_change(
                                cx.listener(|this, _, _, cx| {
                                    this.change_draft(
                                        |d| {
                                            if let Some(b) =
                                                &mut d.config.bootloader
                                            {
                                                b.uki = !b.uki;
                                            }
                                        },
                                        cx
                                    );
                                })
                            )
                        )
                    })
                    .when(uefi && self.advanced, |c| {
                        c.child(
                            check_row(
                                "removable",
                                "Install to the removable-media path",
                                "Without an EFI boot entry, for firmware that \
                                 forgets entries or a disk that moves between \
                                 machines.",
                                removable
                            )
                            .on_change(
                                cx.listener(|this, _, _, cx| {
                                    this.change_draft(
                                        |d| {
                                            if let Some(b) =
                                                &mut d.config.bootloader
                                            {
                                                b.removable = !b.removable;
                                            }
                                        },
                                        cx
                                    );
                                })
                            )
                        )
                    })
            )
            .into_any_element()
    }

    /// A host name made of the first user's name and the machine's model.
    fn suggested_hostname(&self) -> Option<String> {
        let user = self.config.users.first();
        zoios_installer::guess::hostname(
            user.map(|u| u.full_name.as_deref().unwrap_or(&u.name)),
            self.facts.product.as_deref()
        )
    }

    /// Takes the bootloader `kind`, with what was set of the one before.
    fn pick_bootloader(&mut self, kind: Bootloader, cx: &mut Context<Self>) {
        self.change_draft(
            |d| {
                let previous = d.config.bootloader.take();
                let previous = previous.as_ref();
                d.config.bootloader = Some(BootloaderConfig {
                    kind,
                    removable: previous.is_some_and(|b| b.removable),
                    timeout: previous.and_then(|b| b.timeout).or(Some(3)),
                    uki: kind == Bootloader::SystemdBoot
                        && previous.is_some_and(|b| b.uki)
                });
            },
            cx
        );
    }

    /// The network page.
    fn render_network(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let option = draft.option;
        let cards = vec![
            (
                1,
                choice(
                    "NetworkManager",
                    "Wired, Wi-Fi and VPNs from the desktop (nmcli)."
                )
            ),
            (
                0,
                choice(
                    "systemd-networkd",
                    "DHCP, and iwd for Wi-Fi. The live system's Wi-Fi \
                     networks are copied."
                )
            ),
            (
                2,
                choice(
                    "A fixed address",
                    "Set the address, gateway and DNS yourself."
                )
            ),
            (3, choice("None", "Set it up after booting.")),
        ];
        let dns = draft
            .config
            .dns
            .clone()
            .unwrap_or_else(|| self.distro().defaults.dns.clone());
        let own_dns = matches!(dns, Dns::Custom(_));
        let dns_cards = Dns::NAMED
            .into_iter()
            .chain([Dns::Custom(Vec::new())])
            .map(|dns| {
                let card = choice(dns.title(), dns.description());
                (dns, card)
            })
            .collect::<Vec<_>>();
        let interface = if self.facts.interfaces.is_empty() {
            self.text_field("interface")
        } else {
            self.select_field("interface")
        };
        let hostname = self.value("hostname", cx);
        let domains = self.distro().features.contains_key("domain");
        column()
            .child(Self::heading(
                "Network & hostname",
                "How the new system connects, and its name on the network."
            ))
            .child(
                column()
                    .mt(px(16.))
                    .w(px(420.))
                    .gap(px(6.))
                    .child(field("Hostname", self.text_field("hostname")))
                    .child(
                        if zoios_installer::config::valid_hostname(
                            hostname.trim()
                        ) || hostname.is_empty()
                        {
                            hint(
                                "1–63 letters, digits or -, not starting or \
                                 ending with -."
                            )
                            .into_any_element()
                        } else {
                            crate::widgets::error_line(
                                "hostname-error",
                                "1–63 letters, digits or -, not starting or \
                                 ending with -."
                            )
                            .into_any_element()
                        }
                    )
                    .when_some(
                        self.suggested_hostname()
                            .filter(|s| s != hostname.trim()),
                        |c, suggested| {
                            c.child(
                                row()
                                    .gap(px(10.))
                                    .items_center()
                                    .child(
                                        button(
                                            "use-hostname",
                                            format!("Use {suggested}")
                                        )
                                        .on_click(cx.listener(
                                            move |this, _, window, cx| {
                                                this.set_value(
                                                    "hostname", &suggested,
                                                    window, cx
                                                );
                                                cx.notify();
                                            }
                                        ))
                                    )
                                    .child(hint(
                                        "The networks you join see the name."
                                    ))
                            )
                        }
                    )
            )
            .child(section(
                "Network",
                columns(
                    choices(
                        "network",
                        "Network",
                        cards,
                        |index| *index == option,
                        Self::pick_option,
                        cx
                    ),
                    2
                )
            ))
            .child(
                div()
                    .mt(px(12.))
                    .bg(theme::card())
                    .rounded(theme::radius())
                    .border_1()
                    .border_color(theme::hairline())
                    .p(px(14.))
                    .when(option != 2, |p| p.opacity(0.5))
                    .child(
                        row()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(150.))
                                    .child(field("Interface", interface))
                            )
                            .child(div().flex_1().child(field(
                                "Address",
                                self.text_field("address")
                            )))
                            .child(div().flex_1().child(field(
                                "Gateway",
                                self.text_field("gateway")
                            )))
                            .child(div().flex_1().child(field(
                                "DNS servers",
                                self.text_field("dns")
                            )))
                    )
            )
            .when(option != 3, |c| {
                c.child(section(
                    "DNS",
                    columns(
                        choices(
                            "dns-servers",
                            "DNS",
                            dns_cards,
                            |choice| choice.name() == dns.name(),
                            |this, choice, cx| {
                                this.change_draft(
                                    |d| d.config.dns = Some(choice),
                                    cx
                                );
                            },
                            cx
                        ),
                        2
                    )
                ))
                .when(own_dns, |c| {
                    c.child(div().mt(px(10.)).child(field(
                        "Your own servers (add #NAME to ask one over TLS)",
                        self.text_field("own-dns")
                    )))
                })
                .child(div().mt(px(8.)).child(hint(
                    "Who looks up the addresses of websites. The encrypted \
                     ones need port 853, which some company, school and hotel \
                     networks block. DNS servers given with a fixed address \
                     are used instead."
                )))
            })
            .when(self.advanced, |c| {
                c.child(section(
                    "Advanced",
                    column()
                        .gap(px(6.))
                        .child(field(
                            "VLANs, bonds and bridges",
                            self.text_field("links")
                        ))
                        .child(hint(netlink::HELP))
                        .child(div().h(px(6.)))
                        .child(field("Proxy", self.text_field("proxy")))
                        .child(hint(
                            "What the network needs to reach the internet, \
                             used now and by the new system. Empty for none."
                        ))
                        .when(domains, |c| {
                            c.child(div().h(px(6.)))
                                .child(
                                    row()
                                        .gap(px(10.))
                                        .child(div().flex_1().child(field(
                                            "Join the domain",
                                            self.text_field("domain")
                                        )))
                                        .child(div().flex_1().child(field(
                                            "As",
                                            self.text_field("domain-user")
                                        )))
                                        .child(div().flex_1().child(field(
                                            "Password",
                                            self.text_field("domain-password")
                                        )))
                                        .child(div().flex_1().child(field(
                                            "In",
                                            self.text_field("domain-ou")
                                        )))
                                )
                                .child(hint(
                                    "Active Directory: the domain's users can \
                                     log in. The account may add computers to \
                                     it; its password is used once and not \
                                     kept. Empty for none."
                                ))
                        })
                ))
            })
            .into_any_element()
    }

    /// The ways to set up Secure Boot on this machine.
    fn secure_boot_choices(&self) -> Vec<secureboot::Choice> {
        secureboot::choices(
            self.facts.secure_boot,
            secureboot::ShimOffer::new(&self.config, self.distro())
        )
    }

    /// Keeps a system page.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_system(
        &mut self,
        page: Page,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        match page {
            Page::Swap => {
                let size = self.value("swap-size", cx);
                let zram_size = self.value("zram-size", cx);
                let Some(draft) = &mut self.draft else {
                    return Ok(());
                };
                if draft.config.has_swap_file() {
                    let gib = size
                        .trim()
                        .parse::<u64>()
                        .ok()
                        .filter(|g| *g > 0)
                        .ok_or_else(|| {
                            "The swap file needs a size of 1 GiB or more."
                                .to_string()
                        })?;
                    draft.config.swap_size_gib = Some(gib);
                } else {
                    draft.config.swap_size_gib = None;
                }
                let mut zram = draft.config.zram.unwrap_or_default();
                if draft.config.swap.has_zram() {
                    zram.size_gib = match zram_size.trim() {
                        "" => None,
                        typed => Some(
                            typed
                                .parse::<u64>()
                                .ok()
                                .filter(|g| *g > 0)
                                .ok_or_else(|| {
                                    "zram needs a size of 1 GiB or more, or \
                                     none."
                                        .to_string()
                                })?
                        )
                    };
                } else {
                    zram = Zram::default();
                }
                draft.config.zram = (zram != Zram::default()).then_some(zram);
            }
            Page::Bootloader => {
                if self
                    .draft
                    .as_ref()
                    .is_some_and(|d| d.config.bootloader.is_none())
                {
                    return Err("Choose a bootloader.".to_string());
                }
            }
            Page::SecureBoot => {
                let choices = self.secure_boot_choices();
                let password = self.value("mok-pass1", cx);
                let again = self.value("mok-pass2", cx);
                if let Some(draft) = &mut self.draft {
                    let current =
                        secureboot::chosen(&choices, draft.config.secure_boot);
                    // The same choice again keeps what a configuration says.
                    if draft.option != current {
                        draft.config.secure_boot =
                            choices.get(draft.option).and_then(|c| c.setup);
                    }
                    draft.credentials.mok_password = None;
                    if draft.config.secure_boot.is_some_and(|s| s.shim) {
                        if let Some(problem) =
                            secureboot::mok_password_problem(&password)
                        {
                            return Err(format!("{}.", capitalized(problem)));
                        }
                        if password != again {
                            return Err("The one-time passwords are not the \
                                        same."
                                .to_string());
                        }
                        draft.credentials.mok_password = Some(password);
                    }
                }
            }
            Page::Tailscale => {
                let server =
                    self.value("tailscale-server", cx).trim().to_string();
                let key = self.value("tailscale-key", cx).trim().to_string();
                let Some(draft) = &mut self.draft else {
                    return Ok(());
                };
                if draft.option == 0 {
                    draft.config.tailscale = None;
                    draft.credentials.tailscale_key = None;
                    return Ok(());
                }
                let server = (!server.is_empty()).then_some(server);
                let key = (!key.is_empty()).then_some(key);
                let problem = server
                    .as_deref()
                    .and_then(zoi_system::tailscale::login_server_problem)
                    .or_else(|| {
                        key.as_deref()
                            .and_then(zoios_installer::tailscale::key_problem)
                            .map(str::to_string)
                    });
                if let Some(problem) = problem {
                    return Err(format!("{}.", capitalized(&problem)));
                }
                draft.config.tailscale =
                    Some(zoi_system::config::TailscaleConfig {
                        ssh_only: true,
                        login_server: server
                    });
                draft.credentials.tailscale_key = key;
            }
            Page::Battery => {
                if let Some(draft) = &mut self.draft {
                    zoios_installer::machine::limit_charge(
                        &mut draft.config,
                        draft.option == 1
                    );
                }
            }
            Page::Network => {
                let hostname = self.value("hostname", cx).trim().to_string();
                if !zoios_installer::config::valid_hostname(&hostname) {
                    return Err(format!(
                        "The host name '{hostname}' must be 1-63 letters, \
                         digits or -, not starting or ending with -."
                    ));
                }
                let interface = self
                    .chosen("interface", cx)
                    .unwrap_or_else(|| self.value("interface", cx))
                    .trim()
                    .to_string();
                let address = self.value("address", cx).trim().to_string();
                let own_dns = self.value("own-dns", cx);
                let links = self.value("links", cx);
                let domain = self.value("domain", cx).trim().to_string();
                let domain_user = self.value("domain-user", cx);
                let domain_password = self.value("domain-password", cx);
                let domain_ou = self.value("domain-ou", cx).trim().to_string();
                let proxy = Some(self.value("proxy", cx).trim().to_string())
                    .filter(|p| !p.is_empty());
                let gateway = self.value("gateway", cx).trim().to_string();
                let dns: Vec<String> = self
                    .value("dns", cx)
                    .split_whitespace()
                    .map(String::from)
                    .collect();
                let Some(draft) = &mut self.draft else {
                    return Ok(());
                };
                if matches!(draft.config.dns, Some(Dns::Custom(_))) {
                    let servers =
                        own_dns.split_whitespace().map(String::from).collect();
                    let dns = Dns::try_from(DnsSetting::Servers(servers))
                        .map_err(|e| format!("{e}."));
                    // Without a network they are not shown, so nothing is
                    // wrong with them: they are only left out.
                    draft.config.dns = if draft.option == 3 {
                        dns.ok()
                    } else {
                        Some(dns?)
                    };
                }
                draft.config.links =
                    netlink::parse(&links).map_err(|e| format!("{e}."))?;
                if let Some(problem) =
                    proxy.as_deref().and_then(netlink::proxy_problem)
                {
                    return Err(format!("{problem}."));
                }
                draft.config.proxy = proxy;
                if domain.is_empty() {
                    draft.config.domain = None;
                    draft.credentials.domain_password = None;
                } else {
                    let domain = zoios_installer::domain::Domain {
                        name: domain,
                        user: domain_user.trim().to_string(),
                        computer_ou: (!domain_ou.is_empty())
                            .then_some(domain_ou)
                    };
                    if let Some(problem) = domain.problem(&hostname) {
                        return Err(format!("{problem}."));
                    }
                    if domain_password.is_empty() {
                        return Err(format!(
                            "Joining {} needs the password of {}.",
                            domain.name, domain.user
                        ));
                    }
                    draft.config.domain = Some(domain);
                    draft.credentials.domain_password = Some(domain_password);
                }
                draft.config.hostname = hostname;
                draft.config.network = match draft.option {
                    0 => Network::Networkd,
                    1 => Network::NetworkManager,
                    2 => {
                        if interface.is_empty() || !address.contains('/') {
                            return Err("A fixed address needs an interface \
                                        name and an address with its prefix \
                                        length (192.168.1.15/24)."
                                .to_string());
                        }
                        Network::Static(StaticNetwork {
                            interface,
                            address,
                            gateway: (!gateway.is_empty()).then_some(gateway),
                            dns
                        })
                    }
                    _ => Network::None
                };
            }
            _ => {}
        }
        Ok(())
    }
}

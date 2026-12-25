//! User settings: the root account, user accounts and custom commands.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div, px
};
use zoios_installer::autologin::DisplayManager;
use zoios_installer::config::{
    InstallConfig, User, system_account, valid_username
};
use zoios_installer::strength::{Rules, strength};

use crate::app::{Installer, Screen};
use crate::pages::destination::strength_look;
use crate::pages::section;
use crate::summary::Page;
use crate::theme;
use crate::widgets::{
    Tone, badge, button, check_row, column, error_line, field, hint, label,
    meter, panel, radio_card, reachable, row
};

/// What the password fields say: the strength meter, a mismatch, and a
/// weak password's warning.
pub fn password_feedback(
    rules: &Rules,
    id: &str,
    first: &str,
    second: &str,
    account: Option<&str>
) -> AnyElement {
    if first.is_empty() && second.is_empty() {
        return div().into_any_element();
    }
    let level = strength(first, account);
    let (text, color, fill) = strength_look(level);
    column()
        .gap(px(8.))
        .child(
            row()
                .items_center()
                .gap(px(10.))
                .child(div().flex_1().child(meter(fill, color, 6.)))
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-strength")))
                        .aria_label(text)
                        .text_size(px(12.5))
                        .text_color(color)
                        .child(text)
                        .test_support()
                )
        )
        .when(!second.is_empty() && first != second, |c| {
            c.child(error_line(
                SharedString::from(format!("{id}-mismatch")),
                "The two passwords differ."
            ))
        })
        .when_some(
            rules.warning(first, account).filter(|_| !first.is_empty()),
            |c, warning| {
                c.child(hint(format!("{warning} You can still use it.")))
            }
        )
        .into_any_element()
}

/// Whether a user can be called `name`.
pub fn addable(name: &str) -> bool {
    valid_username(name) && !system_account(name)
}

/// The password typed in `first` and `second`, checked: `Ok(None)` when
/// both are empty.
fn typed(first: &str, second: &str) -> Result<Option<String>, String> {
    if first.is_empty() && second.is_empty() {
        return Ok(None);
    }
    if first != second {
        return Err("The two passwords differ.".to_string());
    }
    Ok(Some(first.to_string()))
}

/// Adds the `more` keys that are not in `keys` yet.
fn add_new(keys: &mut Vec<String>, more: Vec<String>) {
    for key in more {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
}

/// The commands of `config` that input `key` adds to.
fn commands<'a>(config: &'a InstallConfig, key: &str) -> &'a [String] {
    match key {
        "pre-command" => &config.pre_commands,
        "error-command" => &config.error_commands,
        _ => &config.custom_commands
    }
}

/// [`commands`], to change.
fn commands_mut<'a>(
    config: &'a mut InstallConfig,
    key: &str
) -> &'a mut Vec<String> {
    match key {
        "pre-command" => &mut config.pre_commands,
        "error-command" => &mut config.error_commands,
        _ => &mut config.custom_commands
    }
}

/// Why a page is not left while keys are read.
const READING_KEYS: &str = "The SSH keys are still being read.";

/// Adds what is left in the SSH keys field to `keys`: a key typed is kept
/// without Add; anything else has to be read.
fn keep_typed_key(keys: &mut Vec<String>, typed: String) -> Result<(), String> {
    if zoi_system::account::valid_ssh_key(&typed) {
        add_new(keys, vec![typed]);
    } else if !typed.is_empty() {
        return Err(format!(
            "Press Add to read the SSH keys of '{typed}', or empty that field."
        ));
    }
    Ok(())
}

/// Hashes `password` for the shadow file.
fn hash(password: &str) -> Result<String, String> {
    zoi_system::secret::hash_password(password).map_err(|e| format!("{e:#}"))
}

impl Installer {
    /// Sets up a user settings page.
    pub fn setup_users(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match page {
            Page::Root | Page::Users => {
                self.input("root1", "", "Root password", true, window, cx);
                self.input("root2", "", "Repeat it", true, window, cx);
                self.input(
                    "user-ssh",
                    "",
                    "gh:NAME, gl:NAME, a URL, a file or a key",
                    false,
                    window,
                    cx
                );
                if page == Page::Users {
                    self.input(
                        "user-name",
                        "",
                        "Login name",
                        false,
                        window,
                        cx
                    );
                    self.input(
                        "user-full-name",
                        "",
                        "Shown on the login screen",
                        false,
                        window,
                        cx
                    );
                    self.input("user-pass1", "", "Password", true, window, cx);
                    self.input("user-pass2", "", "Repeat it", true, window, cx);
                    self.input(
                        "user-groups",
                        "",
                        "Add groups: video audio input",
                        false,
                        window,
                        cx
                    );
                    let first = (!self.config.users.is_empty()).then_some(0);
                    self.load_user(first, window, cx);
                    if self.simple {
                        let host = self.config.hostname.clone();
                        self.input(
                            "hostname",
                            &host,
                            "Computer name",
                            false,
                            window,
                            cx
                        );
                    }
                } else if let Some(draft) = &mut self.draft {
                    draft.ssh_keys.clone_from(&draft.config.root_ssh_keys);
                }
            }
            _ => {
                let server = self.config.log_server.clone().unwrap_or_default();
                for (key, value, example) in [
                    ("pre-command", "", "modprobe -r pcspkr"),
                    ("command", "", "systemctl enable fstrim.timer"),
                    ("error-command", "", "cp \"$ZOIOS_LOG\" /run/media/usb/"),
                    ("log-server", server.as_str(), "logs.lan:514")
                ] {
                    self.input(key, value, example, false, window, cx);
                }
            }
        }
    }

    /// Shows user `index` (or a new one) in the editor.
    fn load_user(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let user = index.and_then(|i| {
            self.draft
                .as_ref()
                .and_then(|d| d.config.users.get(i).cloned())
        });
        let (name, full_name, groups, admin, ssh_keys) = user.map_or_else(
            || {
                let groups = "video audio".to_string();
                (String::new(), None, groups, true, Vec::new())
            },
            |u| {
                let groups = u.groups.join(" ");
                (u.name, u.full_name, groups, u.sudo, u.ssh_keys)
            }
        );
        let full_name = full_name.unwrap_or_default();
        self.set_value("user-full-name", &full_name, window, cx);
        self.set_value("user-name", &name, window, cx);
        self.set_value("user-pass1", "", window, cx);
        self.set_value("user-pass2", "", window, cx);
        self.set_value("user-groups", &groups, window, cx);
        self.set_value("user-ssh", "", window, cx);
        if let Some(draft) = &mut self.draft {
            draft.user = index;
            draft.autologin = !name.is_empty()
                && draft.config.autologin.as_ref() == Some(&name);
            draft.admin = admin;
            draft.ssh_keys = ssh_keys;
            draft.reading_keys = false;
        }
        cx.notify();
    }

    /// Keeps the user in the editor in the draft. Nothing is kept from an
    /// untouched new user.
    fn apply_user(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let name = self.value("user-name", cx).trim().to_string();
        let full_name = self.value("user-full-name", cx).trim().to_string();
        let first = self.value("user-pass1", cx);
        let second = self.value("user-pass2", cx);
        let groups: Vec<String> = self
            .value("user-groups", cx)
            .split_whitespace()
            .map(String::from)
            .collect();
        let typed_key = self.value("user-ssh", cx).trim().to_string();
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        let index = draft.user;
        if index.is_none()
            && name.is_empty()
            && typed_key.is_empty()
            && draft.ssh_keys.is_empty()
            && first.is_empty()
            && second.is_empty()
        {
            return Ok(());
        }
        if !addable(&name) {
            return Err(format!("'{name}' is not a user name to add."));
        }
        if draft
            .config
            .users
            .iter()
            .enumerate()
            .any(|(i, u)| u.name == name && Some(i) != index)
        {
            return Err(format!(
                "There is a user {name} already: choose it in the list to \
                 change it."
            ));
        }
        if let Some(bad) = groups.iter().find(|g| !valid_username(g)) {
            return Err(format!("'{bad}' is not a group name."));
        }
        if !zoi_system::account::valid_full_name(&full_name) {
            return Err("A full name cannot contain ':' or ','.".to_string());
        }
        if draft.reading_keys {
            return Err(READING_KEYS.to_string());
        }
        keep_typed_key(&mut draft.ssh_keys, typed_key)?;
        let password = typed(&first, &second)?;
        let old = index.and_then(|i| draft.config.users.get(i).cloned());
        let old_hash = old
            .as_ref()
            .and_then(|u| draft.credentials.users.get(&u.name).cloned())
            .filter(|hash| !hash.is_empty());
        let hashed = match (password, old_hash) {
            (Some(password), _) => Some(hash(&password)?),
            (None, Some(hash)) => Some(hash),
            // One from a configuration can be without, as the review says.
            (None, None) if old.is_some() => None,
            (None, None) => {
                return Err(format!("Type a password for {name}, twice."));
            }
        };
        if let Some(old) = &old {
            draft.credentials.users.remove(&old.name);
        }
        if let Some(hashed) = hashed {
            draft.credentials.users.insert(name.clone(), hashed);
        }
        let was = old
            .as_ref()
            .is_some_and(|u| draft.config.autologin.as_ref() == Some(&u.name));
        if draft.autologin {
            draft.config.autologin = Some(name.clone());
        } else if was {
            draft.config.autologin = None;
        }
        let user = User {
            name,
            sudo: draft.admin,
            shell: old.as_ref().and_then(|u| u.shell.clone()),
            groups,
            full_name: (!full_name.is_empty()).then_some(full_name),
            ssh_keys: draft.ssh_keys.clone()
        };
        if let Some(slot) = index.and_then(|i| draft.config.users.get_mut(i)) {
            *slot = user;
        } else {
            draft.config.users.push(user);
            draft.user = Some(draft.config.users.len() - 1);
        }
        Ok(())
    }

    /// Whether the user in the editor has a password already.
    pub fn has_kept_password(&self) -> bool {
        self.draft.as_ref().is_some_and(|draft| {
            draft
                .user
                .and_then(|i| draft.config.users.get(i))
                .is_some_and(|u| draft.credentials.has_password(&u.name))
        })
    }

    /// Whether the page has the SSH keys field: a user's, or root's.
    fn edits_ssh_keys(&self) -> bool {
        matches!(self.screen, Screen::Detail(Page::Users | Page::Root))
    }

    /// Adds the SSH keys the field names to the user in the editor. An
    /// account's, a URL's or a file's are read in the background.
    pub fn add_ssh_keys(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if !self.edits_ssh_keys() {
            return;
        }
        let source = self.value("user-ssh", cx).trim().to_string();
        let Some(draft) = &mut self.draft else {
            return;
        };
        if source.is_empty() || draft.reading_keys {
            return;
        }
        self.notice = None;
        draft.reading_keys = true;
        let user = draft.user;
        let proxy = draft.config.proxy.clone();
        cx.notify();
        let read = cx.background_executor().spawn(async move {
            zoios_installer::config::read_ssh_keys_through(
                &source,
                proxy.as_deref()
            )
            .map_err(|e| format!("{e:#}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.take_ssh_keys(user, result, window, cx);
            });
        })
        .detach();
    }

    /// Takes in the SSH keys read for `user`, unless another one is in the
    /// editor by now.
    fn take_ssh_keys(
        &mut self,
        user: Option<usize>,
        result: Result<Vec<String>, String>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if !self.edits_ssh_keys() {
            return;
        }
        let Some(draft) = &mut self.draft else {
            return;
        };
        if !draft.reading_keys || draft.user != user {
            return;
        }
        draft.reading_keys = false;
        match result {
            Ok(keys) => {
                add_new(&mut draft.ssh_keys, keys);
                self.set_value("user-ssh", "", window, cx);
            }
            Err(e) => self.notice = Some(e)
        }
        cx.notify();
    }

    /// The SSH keys of the user in the editor, and the field adding more.
    fn ssh_keys_field(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let keys = draft.ssh_keys.iter().enumerate().map(|(i, key)| {
            let short = zoios_installer::review::short_key(key);
            row()
                .id(SharedString::from(format!("ssh-key-{i}")))
                .aria_label(SharedString::from(short.clone()))
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(theme::mono())
                        .text_size(px(12.5))
                        .child(short)
                )
                .child(
                    button(
                        SharedString::from(format!("remove-ssh-key-{i}")),
                        "Remove"
                    )
                    .ghost()
                    .icon(IconName::Trash)
                    .on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(d) = &mut this.draft
                                && i < d.ssh_keys.len()
                            {
                                d.ssh_keys.remove(i);
                            }
                            cx.notify();
                        }
                    ))
                )
                .test_support()
        });
        column()
            .gap(px(6.))
            .child(
                row()
                    .gap(px(10.))
                    .items_end()
                    .child(
                        div().flex_1().min_w_0().child(field(
                            "SSH keys",
                            self.text_field("user-ssh")
                        ))
                    )
                    .child(
                        button(
                            "add-ssh-keys",
                            if draft.reading_keys {
                                "Reading…"
                            } else {
                                "Add"
                            }
                        )
                        .icon(IconName::Plus)
                        .on_click(cx.listener(
                            |this, _, window, cx| {
                                this.add_ssh_keys(window, cx);
                            }
                        ))
                    )
            )
            .children(keys)
            .child(hint(
                "To log in over SSH without the password. gh:NAME and gl:NAME \
                 are the keys of a GitHub or GitLab account. The SSH server \
                 runs with the Server profile, or once sshd.service is \
                 enabled."
            ))
            .into_any_element()
    }

    /// Switches the editor to user `index` (or a new one), keeping the
    /// current one first.
    fn switch_user(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match self.apply_user(cx) {
            Ok(()) => {
                self.notice = None;
                self.load_user(index, window, cx);
            }
            Err(e) => {
                self.notice = Some(e);
                cx.notify();
            }
        }
    }

    /// Removes the user in the editor.
    fn remove_user(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.draft
            && let Some(index) = draft.user
            && index < draft.config.users.len()
        {
            let removed = draft.config.users.remove(index);
            draft.credentials.users.remove(&removed.name);
            if draft.config.autologin.as_ref() == Some(&removed.name) {
                draft.config.autologin = None;
            }
        }
        let first = self
            .draft
            .as_ref()
            .and_then(|d| (!d.config.users.is_empty()).then_some(0));
        self.load_user(first, window, cx);
    }

    /// The root account radios, with its password fields when it gets one.
    fn root_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let set = draft.root_password;
        let has_hash = draft.credentials.root_password_hash.is_some();
        let first = self.value("root1", cx);
        let second = self.value("root2", cx);
        column()
            .gap(px(8.))
            .child(
                radio_card(
                    "root-lock",
                    "Lock root",
                    "Administer the system with sudo.",
                    !set
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(d) = &mut this.draft {
                        d.root_password = false;
                    }
                    cx.notify();
                }))
            )
            .child(
                radio_card(
                    "root-set",
                    "Set a root password",
                    "Root can log in with a password.",
                    set
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(d) = &mut this.draft {
                        d.root_password = true;
                    }
                    cx.notify();
                }))
            )
            .when(set, |c| {
                c.child(self.text_field("root1"))
                    .child(self.text_field("root2"))
                    .child(password_feedback(
                        &self.distro().passwords,
                        "root",
                        &first,
                        &second,
                        Some("root")
                    ))
                    .when(has_hash && first.is_empty(), |c| {
                        c.child(hint(
                            "A password is set; leave these empty to keep it."
                        ))
                    })
            })
            .into_any_element()
    }

    /// Keeps the root account's choice.
    fn apply_root(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let first = self.value("root1", cx);
        let second = self.value("root2", cx);
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        if !draft.root_password {
            draft.credentials.root_password_hash = None;
            return Ok(());
        }
        match typed(&first, &second)? {
            Some(password) => {
                draft.credentials.root_password_hash = Some(hash(&password)?);
            }
            None if draft.credentials.root_password_hash.is_some() => {}
            None => return Err("Type the root password, twice.".to_string())
        }
        Ok(())
    }

    /// Draws a user settings page.
    pub fn render_users(
        &mut self,
        page: Page,
        cx: &mut Context<Self>
    ) -> AnyElement {
        match page {
            Page::Root => column()
                .child(Self::heading(
                    "Root account",
                    "The system administrator's account."
                ))
                .child(
                    div().mt(px(18.)).w(px(460.)).child(self.root_choice(cx))
                )
                .child(
                    div()
                        .mt(px(18.))
                        .w(px(460.))
                        .child(self.ssh_keys_field(cx))
                )
                .into_any_element(),
            Page::Users => self.render_user_page(cx),
            _ => self.render_commands(cx)
        }
    }

    /// The users page.
    fn render_user_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let selected = draft.user;
        let admin = draft.admin;
        let autologin = draft.autologin;
        let no_users = draft.config.users.is_empty();
        let first_boot_user = no_users && draft.config.first_boot_user;
        let graphical =
            DisplayManager::installed(self.distro(), &draft.config).is_some();
        let users: Vec<AnyElement> = draft
            .config
            .users
            .iter()
            .enumerate()
            .map(|(i, user)| {
                let on = selected == Some(i);
                let locked = !draft.credentials.has_password(&user.name);
                let initial = user
                    .name
                    .chars()
                    .next()
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_default();
                let line = row().id(SharedString::from(format!("user-{i}")));
                reachable(line)
                    .role(gpui_kit::Role::Button)
                    .aria_label(zoios_installer::tui::user_line(user, !locked))
                    .items_center()
                    .justify_between()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(theme::separator())
                    .cursor_pointer()
                    .when(on, |r| {
                        r.bg(theme::primary_tint(0.16))
                            .border_l(px(3.))
                            .border_color(theme::primary())
                            .pl(px(9.))
                    })
                    .child(
                        row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .size(px(28.))
                                    .rounded_full()
                                    .bg(theme::primary())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.))
                                    .font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_color(theme::on_primary())
                                    .child(initial)
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .child(user.name.clone())
                            )
                    )
                    .child(
                        row()
                            .gap(px(6.))
                            .when(user.sudo, |r| {
                                r.child(badge("sudo", Tone::Neutral))
                            })
                            .when(locked, |r| {
                                r.child(badge("no password", Tone::Neutral))
                            })
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.switch_user(Some(i), window, cx);
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let first = self.value("user-pass1", cx);
        let second = self.value("user-pass2", cx);
        let name = self.value("user-name", cx);
        let name_ok = name.trim().is_empty() || addable(name.trim());
        let kept_password = self.has_kept_password();
        let left = panel()
            .w(px(300.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .pt(px(12.))
                    .px(px(14.))
                    .pb(px(6.))
                    .child(label("Users"))
            )
            .children(users)
            .when(selected.is_none() && !name.trim().is_empty(), |p| {
                p.child(
                    row()
                        .px(px(12.))
                        .py(px(8.))
                        .gap(px(10.))
                        .items_center()
                        .bg(theme::primary_tint(0.16))
                        .text_size(px(13.5))
                        .child(name.trim().to_string())
                        .child(badge("new", Tone::New))
                )
            })
            .child(
                div().p(px(10.)).child(
                    button("add-user", "Add a user")
                        .icon(IconName::UserPlus)
                        .w_full()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.switch_user(None, window, cx);
                        }))
                )
            )
            .child(
                column()
                    .border_t_1()
                    .border_color(theme::border())
                    .px(px(14.))
                    .py(px(12.))
                    .gap(px(8.))
                    .child(label("Root account"))
                    .child(self.root_choice(cx))
            );
        let editor = panel()
            .flex_1()
            .min_w_0()
            .p(px(18.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                column()
                    .gap(px(6.))
                    .child(field("User name", self.text_field("user-name")))
                    .child(if name_ok {
                        hint("Lowercase letters, digits, _ and -.")
                            .into_any_element()
                    } else {
                        error_line(
                            "user-name-error",
                            format!(
                                "'{}' is not a user name to add.",
                                name.trim()
                            )
                        )
                        .into_any_element()
                    })
            )
            .child(field("Full name", self.text_field("user-full-name")))
            .child(
                row()
                    .gap(px(12.))
                    .child(div().flex_1().child(field(
                        "Password",
                        self.text_field("user-pass1")
                    )))
                    .child(div().flex_1().child(field(
                        "Confirm password",
                        self.text_field("user-pass2")
                    )))
            )
            .child(password_feedback(
                &self.distro().passwords,
                "user",
                &first,
                &second,
                Some(name.trim())
            ))
            .when(selected.is_some() && first.is_empty(), |c| {
                c.child(hint(if kept_password {
                    "A password is set; leave these empty to keep it."
                } else {
                    "This user has no password."
                }))
            })
            .child(
                check_row(
                    "admin",
                    "May use sudo (administrator)",
                    "Adds the user to the group wheel.",
                    admin
                )
                .on_change(cx.listener(|this, _, _, cx| {
                    if let Some(d) = &mut this.draft {
                        d.admin = !d.admin;
                    }
                    cx.notify();
                }))
            )
            .when(graphical, |c| {
                c.child(
                    check_row(
                        "autologin",
                        "Log in automatically",
                        "Whoever starts the computer is logged in as this \
                         user. The password still unlocks the screen.",
                        autologin
                    )
                    .on_change(cx.listener(
                        |this, _, _, cx| {
                            if let Some(d) = &mut this.draft {
                                d.autologin = !d.autologin;
                            }
                            cx.notify();
                        }
                    ))
                )
            })
            .child(
                column()
                    .gap(px(6.))
                    .child(field(
                        "Other groups",
                        self.text_field("user-groups")
                    ))
                    .child(hint(
                        "Space-separated. A group no package creates is \
                         created."
                    ))
            )
            .child(self.ssh_keys_field(cx))
            .when(selected.is_some(), |c| {
                c.child(
                    row().child(
                        button("remove-user", "Remove this user")
                            .ghost()
                            .icon(IconName::Trash)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.remove_user(window, cx);
                            }))
                    )
                )
            });
        column()
            .child(Self::heading(
                "User accounts",
                "The accounts on the new system. At least one administrator \
                 (or a root password) is needed."
            ))
            .when(no_users, |c| {
                c.child(
                    div().mt(px(14.)).child(
                        check_row(
                            "first-boot-user",
                            "Ask for the user at the first start",
                            "For a computer you sell or give away, or a disk \
                             you copy: whoever starts it first makes their \
                             own account. If you encrypt the disk, its \
                             passphrase has to be passed on.",
                            first_boot_user
                        )
                        .on_change(cx.listener(
                            |this, _, _, cx| {
                                if let Some(d) = &mut this.draft {
                                    d.config.first_boot_user =
                                        !d.config.first_boot_user;
                                }
                                cx.notify();
                            }
                        ))
                    )
                )
            })
            .child(
                row()
                    .when(first_boot_user, |r| r.opacity(0.5))
                    .mt(px(18.))
                    .gap(px(14.))
                    .items_start()
                    .child(left)
                    .child(editor)
            )
            .into_any_element()
    }

    /// The custom commands page: the commands run before the installation,
    /// those run in the new system, those run when the installation fails,
    /// and where the log is sent.
    fn render_commands(&mut self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .child(Self::heading(
                "Custom commands",
                "Run as root, in order, during the installation."
            ))
            .child(section(
                "In this live system, before anything is changed",
                self.command_list("pre-command", cx)
            ))
            .child(section(
                "In the new system, once it is installed",
                self.command_list("command", cx)
            ))
            .child(section(
                "In this live system, when the installation stops",
                column()
                    .gap(px(6.))
                    .child(self.command_list("error-command", cx))
                    .child(hint(
                        "$ZOIOS_ERROR says why it stopped, $ZOIOS_LOG is the \
                         log's path."
                    ))
            ))
            .child(section(
                "Send the log to another machine",
                column()
                    .gap(px(6.))
                    .child(self.text_field("log-server"))
                    .child(hint(
                        "A machine that takes syslog over TCP, and maybe a \
                         port. It is sent as it is written, unencrypted."
                    ))
            ))
            .into_any_element()
    }

    /// The commands added with input `key` (`pre-command`, `command` or
    /// `error-command`), and the input.
    fn command_list(
        &self,
        key: &'static str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let rows: Vec<AnyElement> = commands(&draft.config, key)
            .iter()
            .enumerate()
            .map(|(i, command)| {
                row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(theme::separator())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme::mono())
                            .text_size(px(12.5))
                            .child(command.clone())
                    )
                    .child(
                        button(
                            SharedString::from(format!("remove-{key}-{i}")),
                            "Remove"
                        )
                        .ghost()
                        .icon(IconName::Trash)
                        .on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(d) = &mut this.draft {
                                    let list = commands_mut(&mut d.config, key);
                                    if i < list.len() {
                                        list.remove(i);
                                    }
                                }
                                cx.notify();
                            }
                        ))
                    )
                    .into_any_element()
            })
            .collect();
        column()
            .child(
                panel()
                    .when(rows.is_empty(), |p| {
                        p.child(
                            div()
                                .px(px(12.))
                                .py(px(10.))
                                .text_size(px(13.))
                                .text_color(theme::muted_foreground())
                                .child("No commands.")
                        )
                    })
                    .children(rows)
            )
            .child(
                row()
                    .mt(px(8.))
                    .gap(px(10.))
                    .items_center()
                    .child(div().flex_1().child(self.text_field(key)))
                    .child(
                        button(SharedString::from(format!("add-{key}")), "Add")
                            .icon(IconName::Plus)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.add_command(key, window, cx);
                                }
                            ))
                    )
            )
            .into_any_element()
    }

    /// Adds the command typed in input `key`.
    pub fn add_command(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if self.screen != Screen::Detail(Page::Commands) {
            return;
        }
        let command = self.value(key, cx).trim().to_string();
        if command.is_empty() {
            return;
        }
        if let Some(d) = &mut self.draft {
            commands_mut(&mut d.config, key).push(command);
        }
        self.set_value(key, "", window, cx);
        cx.notify();
    }

    /// Keeps a user settings page.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_users(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        match page {
            Page::Root => {
                self.apply_root(cx)?;
                let typed_key = self.value("user-ssh", cx).trim().to_string();
                if let Some(draft) = &mut self.draft {
                    if draft.reading_keys {
                        return Err(READING_KEYS.to_string());
                    }
                    keep_typed_key(&mut draft.ssh_keys, typed_key)?;
                    draft.config.root_ssh_keys.clone_from(&draft.ssh_keys);
                }
                Ok(())
            }
            Page::Users => {
                if self.simple {
                    self.check_simple_account(cx)?;
                }
                self.apply_user(cx)?;
                if let Some(d) = &mut self.draft
                    && !d.config.users.is_empty()
                {
                    d.config.first_boot_user = false;
                }
                self.apply_root(cx)
            }
            _ => {
                for key in ["pre-command", "command", "error-command"] {
                    self.add_command(key, window, cx);
                }
                let server = self.value("log-server", cx).trim().to_string();
                if !server.is_empty()
                    && !zoios_installer::remote_log::valid_server(&server)
                {
                    return Err(format!(
                        "'{server}' is not a machine's name or address, with \
                         a port or without."
                    ));
                }
                if let Some(d) = &mut self.draft {
                    d.config.log_server =
                        (!server.is_empty()).then_some(server);
                }
                Ok(())
            }
        }
    }
}

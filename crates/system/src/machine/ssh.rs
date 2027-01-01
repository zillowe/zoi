//! Logins over SSH with a key only: `machine({ ssh_passwords = false })`.
//!
//! Before passwords are turned off, [`check`] makes sure that somebody can
//! log in with a key and become root. What it cannot judge (a limit on who
//! may log in, for example) counts as no: passwords then stay on.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::works;
use crate::account::{AdminAccount, admin_accounts, place_in, valid_ssh_key};

/// The file that turns passwords off. sshd uses the first value it reads, and
/// reads these files in the order of their names, so it comes before those of
/// others (`50-cloud-init.conf`).
pub(super) const FILE: &str = "/etc/ssh/sshd_config.d/00-zoi-passwords.conf";

/// Its text. Without the second option, PAM asks for the password instead.
pub(super) const TEXT: &str = "\
# Written by Zoi from machine({ ssh_passwords = false }) in system.lua.
# sshd uses the first value it reads, so this file comes before the others.
PasswordAuthentication no
KbdInteractiveAuthentication no
";

/// sshd's configuration.
const CONFIG: &str = "/etc/ssh/sshd_config";

/// Options that limit who can log in, or how, in ways not looked into here.
const LIMITS: &[&str] = &[
    "allowusers",
    "allowgroups",
    "denyusers",
    "denygroups",
    "authenticationmethods"
];

/// Options that change who can log in with a key. For some logins only (after
/// a `Match`), what they do to an administrator is not known.
const KEY_OPTIONS: &[&str] = &[
    "pubkeyauthentication",
    "authorizedkeysfile",
    "permitrootlogin",
    "pubkeyacceptedalgorithms",
    "requiredrsasize"
];

/// How deep files may include others, as in sshd.
const MAX_DEPTH: u32 = 16;

/// One option of sshd's configuration.
#[derive(Debug)]
struct Setting {
    /// The file it is in, inside the system.
    file: String,
    /// Its name, in lower case.
    name: String,
    /// Its values.
    values: Vec<String>,
    /// Whether it is only for some logins (after a `Match`).
    some_only: bool
}

/// The configuration sshd would read, in its order, with [`FILE`] in place.
#[derive(Debug, Default)]
struct Settings(Vec<Setting>);

impl Settings {
    /// Reads the configuration of the system under `root`.
    fn read(root: &Path) -> Result<Self> {
        let mut settings = Self::default();
        settings.add_file(root, CONFIG, false, 0)?;
        Ok(settings)
    }

    /// Adds the file `path`, all of it for some logins only with `some_only`.
    fn add_file(
        &mut self,
        root: &Path,
        path: &str,
        some_only: bool,
        depth: u32
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            bail!("the files of sshd include each other");
        }
        let text = if path == FILE {
            TEXT.to_string()
        } else {
            let place = place_in(root, Path::new(path))
                .with_context(|| format!("{path} links to itself"))?;
            fs::read_to_string(place)
                .with_context(|| format!("{path} cannot be read"))?
        };
        // A `Match` ends with its file.
        let mut some_only = some_only;
        for line in text.lines() {
            let mut words = words(line).into_iter();
            let Some(name) = words.next() else {
                continue;
            };
            let name = name.to_ascii_lowercase();
            let values: Vec<String> = words.collect();
            match name.as_str() {
                "match" => some_only = true,
                "include" => {
                    for file in
                        values.iter().flat_map(|what| included(root, what))
                    {
                        self.add_file(root, &file, some_only, depth + 1)?;
                    }
                }
                // Its old name.
                "challengeresponseauthentication" => self.0.push(Setting {
                    file: path.to_string(),
                    name: "kbdinteractiveauthentication".to_string(),
                    values,
                    some_only
                }),
                _ => self.0.push(Setting {
                    file: path.to_string(),
                    name,
                    values,
                    some_only
                })
            }
        }
        Ok(())
    }

    /// The setting of the option `name` that counts for everybody: the first.
    fn first(&self, name: &str) -> Option<&Setting> {
        self.0.iter().find(|s| !s.some_only && s.name == name)
    }

    /// The first value of the option `name`, in lower case.
    fn value(&self, name: &str) -> Option<String> {
        self.first(name)?
            .values
            .first()
            .map(|value| value.to_ascii_lowercase())
    }
}

/// The words of a line of sshd's configuration, without its comment.
fn words(line: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted && word.is_empty() => break,
            // Between the name of an option and its value.
            c if !quoted
                && (c.is_whitespace() || (c == '=' && words.is_empty())) =>
            {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c)
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    // `Name = value`.
    if words.get(1).is_some_and(|word| word == "=") {
        words.remove(1);
    }
    words
}

/// Whether `name` is what `pattern`, with `*` and `?`, stands for.
fn is_like(name: &str, pattern: &str) -> bool {
    let Some(first) = pattern.chars().next() else {
        return name.is_empty();
    };
    let rest = pattern.get(first.len_utf8()..).unwrap_or_default();
    if first == '*' {
        return name
            .char_indices()
            .map(|(at, _)| at)
            .chain([name.len()])
            .any(|at| is_like(name.get(at..).unwrap_or_default(), rest));
    }
    let Some(c) = name.chars().next() else {
        return false;
    };
    (first == '?' || first == c)
        && is_like(name.get(c.len_utf8()..).unwrap_or_default(), rest)
}

/// The files `Include what` reads, in order, with [`FILE`] if it is one.
fn included(root: &Path, what: &str) -> Vec<String> {
    let what = if what.starts_with('/') {
        what.to_string()
    } else {
        format!("/etc/ssh/{what}")
    };
    let Some((dir, pattern)) = what.rsplit_once('/') else {
        return Vec::new();
    };
    let mut names: Vec<String> = place_in(root, Path::new(dir))
        .and_then(|dir| fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    let own = FILE.rsplit_once('/');
    names.extend(
        own.filter(|(own_dir, _)| *own_dir == dir)
            .map(|(_, name)| name.to_string())
    );
    names.retain(|name| {
        is_like(name, pattern)
            && (!name.starts_with('.') || pattern.starts_with('.'))
    });
    names.sort();
    names.dedup();
    names.iter().map(|name| format!("{dir}/{name}")).collect()
}

/// Whether passwords can be turned off in the system under `root`: an
/// administrator can log in with a key then, and [`FILE`] is what counts.
///
/// # Errors
///
/// Returns an error saying why not.
pub(super) fn check(root: &Path) -> Result<()> {
    let settings = Settings::read(root)?;
    for name in ["passwordauthentication", "kbdinteractiveauthentication"] {
        match settings.first(name) {
            Some(setting) if setting.file == FILE => {}
            Some(setting) => bail!(
                "{} sets {name} before {FILE} is read, and sshd uses the \
                 first value. Remove it there",
                setting.file
            ),
            None => bail!(
                "{CONFIG} does not read /etc/ssh/sshd_config.d. Add the line \
                 `Include /etc/ssh/sshd_config.d/*.conf` at its beginning"
            )
        }
    }
    if settings.value("pubkeyauthentication").as_deref() == Some("no") {
        bail!("PubkeyAuthentication is off, so keys do not work");
    }
    let unclear = settings.0.iter().find(|setting| {
        let name = setting.name.as_str();
        LIMITS.contains(&name)
            || (setting.some_only && KEY_OPTIONS.contains(&name))
    });
    if let Some(setting) = unclear {
        bail!(
            "{} has {}, and Zoi cannot tell whether an administrator can log \
             in with a key then. To turn passwords off all the same, write \
             `PasswordAuthentication no` into a file of your own",
            setting.file,
            setting.name
        );
    }

    let mut reasons = Vec::new();
    for account in admin_accounts(root)? {
        match obstacle(root, &settings, &account) {
            None => return Ok(()),
            Some(why) => reasons.push(format!("{} {why}", account.name))
        }
    }
    if reasons.is_empty() {
        bail!("there is no administrator");
    }
    bail!(
        "no administrator can log in with a key and become root ({})",
        reasons.join("; ")
    )
}

/// The administrators of the system under `root` who have a password, but no
/// key that works. Root is left out: it can rarely use its password over SSH.
pub(super) fn only_with_password(root: &Path) -> Result<Vec<String>> {
    let settings = Settings::read(root)?;
    let found = admin_accounts(root)?
        .into_iter()
        .filter(|account| !account.is_root && account.has_password)
        .filter(|account| !has_key(root, &settings, account))
        .map(|account| account.name)
        .collect();
    Ok(found)
}

/// What keeps `account` from logging in with a key and becoming root, for
/// people.
fn obstacle(
    root: &Path,
    settings: &Settings,
    account: &AdminAccount
) -> Option<String> {
    if !has_key(root, settings, account) {
        return Some("has no key that works".to_string());
    }
    // Without PAM, sshd refuses locked accounts.
    if !account.has_password
        && settings.value("usepam").as_deref() != Some("yes")
    {
        return Some("is locked, and UsePAM is off".to_string());
    }
    if account.is_root {
        let allowed = settings.value("permitrootlogin").is_none_or(|value| {
            ["yes", "prohibit-password", "without-password"]
                .contains(&value.as_str())
        });
        return (!allowed)
            .then(|| "may not log in (PermitRootLogin)".to_string());
    }
    match sudo_rule(root, account) {
        None => Some("may not use sudo".to_string()),
        Some(Sudo::Password) if !account.has_password => {
            Some("has no password, which sudo asks for".to_string())
        }
        Some(_) => None
    }
}

/// How sudo lets somebody become root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sudo {
    /// With their password.
    Password,
    /// Without.
    Free
}

/// How `account` may run everything as root with sudo, in the system under
/// `root`.
fn sudo_rule(root: &Path, account: &AdminAccount) -> Option<Sudo> {
    if !place_in(root, Path::new("/usr/bin/sudo"))?.is_file() {
        return None;
    }
    let mut files = vec![root.join("etc/sudoers")];
    files.extend(
        fs::read_dir(root.join("etc/sudoers.d"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                // As sudo leaves them out.
                let name = entry.file_name();
                let name = name.to_string_lossy();
                !name.contains('.') && !name.ends_with('~')
            })
            .map(|entry| entry.path())
    );
    // The last rule counts.
    files.sort();
    let mut found = None;
    for text in files
        .iter()
        .filter_map(|file| fs::read_to_string(file).ok())
    {
        for line in text.lines() {
            let mut words = line.split_whitespace();
            let who = words.next().unwrap_or_default();
            let theirs = who == account.name
                || who.strip_prefix('%').is_some_and(|group| {
                    account.groups.iter().any(|g| g == group)
                });
            let everything = words
                .next_back()
                .is_some_and(|last| last == "ALL" || last.ends_with(":ALL"));
            if !theirs || !everything || !line.contains('=') {
                continue;
            }
            found = Some(if line.contains("NOPASSWD:") {
                Sudo::Free
            } else {
                Sudo::Password
            });
        }
    }
    found
}

/// Whether one of the files sshd reads for `account` has a key that works.
fn has_key(root: &Path, settings: &Settings, account: &AdminAccount) -> bool {
    let usual = [
        ".ssh/authorized_keys".to_string(),
        ".ssh/authorized_keys2".to_string()
    ];
    let files = settings
        .first("authorizedkeysfile")
        .map_or(usual.as_slice(), |setting| setting.values.as_slice());
    files.iter().any(|file| {
        let file = file
            .replace("%h", &account.home)
            .replace("%u", &account.name)
            .replace("%U", &account.uid.to_string());
        let file = Path::new(&account.home).join(file);
        let Some(place) = place_in(root, &file) else {
            return false;
        };
        fs::read_to_string(&place).is_ok_and(|text| {
            text.lines().any(|line| is_accepted(line, settings))
        }) && is_private(root, &place, account)
    })
}

/// Whether sshd takes the key in `line` for an ordinary login.
fn is_accepted(line: &str, settings: &Settings) -> bool {
    if !valid_ssh_key(line) {
        return false;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some((options, kind, data)) =
        words.windows(2).enumerate().find_map(|(at, pair)| {
            let [kind, data] = pair else {
                return None;
            };
            let options = words.get(..at).unwrap_or_default().join(" ");
            data.starts_with("AAAA").then_some((options, *kind, *data))
        })
    else {
        return false;
    };
    // It is for one command, from some places or for some time only.
    let options = options.to_ascii_lowercase();
    if [
        "command=",
        "from=",
        "expiry-time=",
        "restrict",
        "no-pty",
        "cert-"
    ]
    .iter()
    .any(|limit| options.contains(limit))
    {
        return false;
    }
    if kind == "ssh-dss" {
        return false;
    }
    if kind == "ssh-rsa" {
        let bits: usize = settings
            .value("requiredrsasize")
            .and_then(|bits| bits.parse().ok())
            .unwrap_or(1024);
        // In base64: 4 characters are 3 bytes.
        if data.len() * 3 / 4 < bits / 8 {
            return false;
        }
    }
    let Some(list) = settings.value("pubkeyacceptedalgorithms") else {
        return true;
    };
    let names = match kind {
        "ssh-rsa" => vec!["rsa-sha2-256", "rsa-sha2-512"],
        kind => vec![kind]
    };
    let listed = |list: &str| {
        list.split(',')
            .any(|entry| names.iter().any(|name| is_like(name, entry)))
    };
    if let Some(without) = list.strip_prefix('-') {
        return !listed(without);
    }
    // These two add to what is accepted anyway.
    list.starts_with(['+', '^']) || listed(&list)
}

/// Whether nobody but `account` and root can change the file at `place` or
/// its folders: sshd does not use its keys otherwise (`StrictModes`).
#[cfg(unix)]
fn is_private(root: &Path, place: &Path, account: &AdminAccount) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let home = place_in(root, Path::new(&account.home));
    let mut path = place.to_path_buf();
    loop {
        let fine = fs::metadata(&path).is_ok_and(|meta| {
            (meta.uid() == 0 || meta.uid() == account.uid)
                && meta.mode() & 0o022 == 0
        });
        if !fine {
            return false;
        }
        if Some(&path) == home.as_ref() || !path.pop() || path == root {
            return true;
        }
    }
}

/// There is no sshd to ask elsewhere.
#[cfg(not(unix))]
fn is_private(_root: &Path, _place: &Path, _account: &AdminAccount) -> bool {
    true
}

/// Has the running server read its configuration again, unless it has a
/// mistake, which would end it. Returns what to tell.
pub(super) fn reload() -> Option<String> {
    if !works("systemctl", &["--quiet", "is-active", "sshd.service"]) {
        return None;
    }
    if !works("sshd", &["-t"]) {
        return Some(
            "The SSH server still uses its old settings, as there is a \
             mistake in the new ones: `sudo sshd -t` shows it"
                .to_string()
        );
    }
    (!works("systemctl", &["reload-or-restart", "sshd.service"])).then(|| {
        "The SSH server could not read its new settings: run `sudo systemctl \
         restart sshd`"
            .to_string()
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// An SSH key.
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8vVlnZzT0pX5hG3nUu3Xw0m0QnF a@b";

    /// A password's hash.
    const HASH: &str = "$y$j9T$F5Jx5fExrKuPp53xLKQ..1$X3DX6M94c7o.\
                        9agCG9G317fhZg9SqC.5i5rd.RhAtQ7";

    /// A system with an SSH server.
    struct Server(tempfile::TempDir);

    impl Server {
        /// One whose administrator alex has a password, `sudo` and a key.
        fn new() -> Self {
            let server = Self(tempfile::tempdir().expect("tempdir"));
            // The files belong to whoever runs the tests.
            let uid = fs::metadata(server.root())
                .map(|meta| std::os::unix::fs::MetadataExt::uid(&meta))
                .expect("owner");
            let uid = if uid == 0 { 1000 } else { uid };
            server.put(
                "etc/passwd",
                &format!(
                    "root:x:0:0::/root:/usr/bin/bash\nalex:x:{uid}:1000::/\
                     home/alex:/usr/bin/bash\n"
                )
            );
            server.put(
                "etc/shadow",
                &format!("root:!:1::::::\nalex:{HASH}:1::::::\n")
            );
            server.put("etc/group", "root:x:0:\nwheel:x:10:alex\n");
            server.put("etc/sudoers", "root ALL=(ALL:ALL) ALL\n");
            server.put("etc/sudoers.d/10-wheel", "%wheel ALL=(ALL:ALL) ALL\n");
            server.put(
                "etc/ssh/sshd_config",
                "# Include drop-in configurations\nInclude \
                 /etc/ssh/sshd_config.d/*.conf\nAuthorizedKeysFile \
                 .ssh/authorized_keys\n"
            );
            server.put(
                "etc/ssh/sshd_config.d/99-parlex.conf",
                "KbdInteractiveAuthentication no\nUsePAM yes\n"
            );
            server.put("home/alex/.ssh/authorized_keys", KEY);
            for program in ["usr/bin/bash", "usr/bin/sudo"] {
                server.put(program, "");
                server.mode(program, 0o755);
            }
            server
        }

        /// Its root.
        fn root(&self) -> &Path {
            self.0.path()
        }

        /// Writes `text` into `path`.
        fn put(&self, path: &str, text: &str) {
            let path = self.root().join(path);
            let dir = path.parent().expect("parent");
            fs::create_dir_all(dir).expect("dir");
            fs::write(&path, text).expect("write");
            // Whatever the tester's umask is.
            for path in path.ancestors().take_while(|p| *p != self.root()) {
                let mode = fs::metadata(path).expect("there").permissions();
                let mode = mode.mode() & 0o755;
                fs::set_permissions(path, fs::Permissions::from_mode(mode))
                    .expect("mode");
            }
        }

        /// Sets the permissions of `path`.
        fn mode(&self, path: &str, mode: u32) {
            fs::set_permissions(
                self.root().join(path),
                fs::Permissions::from_mode(mode)
            )
            .expect("mode");
        }

        /// Why passwords stay on; empty when they can go.
        fn reason(&self) -> String {
            check(self.root())
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default()
        }
    }

    #[test]
    fn an_administrator_with_a_key_is_enough() {
        assert_eq!(Server::new().reason(), "");
    }

    #[test]
    fn the_keys_of_system_lua_count() {
        let server = Server::new();
        fs::remove_file(server.root().join("home/alex/.ssh/authorized_keys"))
            .expect("remove");
        assert!(server.reason().contains("alex has no key"));
        server.put("etc/ssh/authorized_keys.d/alex", KEY);
        assert!(server.reason().contains("alex has no key"), "not read");
        server.put(
            "etc/ssh/sshd_config.d/10-zoi-authorized-keys.conf",
            "AuthorizedKeysFile .ssh/authorized_keys \
             /etc/ssh/authorized_keys.d/%u\n"
        );
        // That folder has to be root's or theirs up to the root.
        assert_eq!(server.reason(), "");
    }

    #[test]
    fn who_cannot_become_root_does_not_count() {
        let server = Server::new();
        server.put("etc/shadow", "root:!:1::::::\nalex:!:1::::::\n");
        assert!(server.reason().contains("which sudo asks for"));
        server.put("etc/sudoers.d/90-cloud", "alex ALL=(ALL) NOPASSWD:ALL\n");
        assert_eq!(server.reason(), "");

        let server = Server::new();
        server.put("etc/sudoers.d/10-wheel", "# %wheel ALL=(ALL) ALL\n");
        assert!(server.reason().contains("may not use sudo"));

        let server = Server::new();
        fs::remove_file(server.root().join("usr/bin/sudo")).expect("remove");
        assert!(server.reason().contains("may not use sudo"));

        let server = Server::new();
        server.put("etc/group", "root:x:0:\nwheel:x:10:\n");
        assert!(server.reason().contains("root has no key"));
    }

    #[test]
    fn a_key_that_sshd_refuses_does_not_count() {
        let keys = "home/alex/.ssh/authorized_keys";
        for bad in [
            String::new(),
            format!("# {KEY}"),
            format!("command=\"backup\" {KEY}"),
            format!("from=\"10.0.0.1\" {KEY}"),
            KEY.replace("ssh-ed25519", "ssh-dss")
        ] {
            let server = Server::new();
            server.put(keys, &bad);
            assert!(server.reason().contains("has no key"), "{bad}");
        }
        let server = Server::new();
        server.put(keys, &format!("no-agent-forwarding {KEY}"));
        assert_eq!(server.reason(), "");
        server.mode(keys, 0o664);
        assert!(server.reason().contains("has no key"), "others write it");
        server.mode(keys, 0o600);
        server.mode("home/alex", 0o777);
        assert!(server.reason().contains("has no key"), "or its folder");
    }

    #[test]
    fn a_policy_without_the_key_s_kind_counts() {
        let server = Server::new();
        let policy = "etc/ssh/sshd_config.d/60-policy.conf";
        server.put(policy, "PubkeyAcceptedAlgorithms rsa-sha2-256\n");
        assert!(server.reason().contains("has no key"));
        server.put(policy, "PubkeyAcceptedAlgorithms ssh-ed25519,rsa-sha2-*\n");
        assert_eq!(server.reason(), "");
        server.put(policy, "PubkeyAcceptedAlgorithms -ssh-ed25519*\n");
        assert!(server.reason().contains("has no key"));
        let rsa = format!("ssh-rsa AAAA{} a@b", "B".repeat(360));
        server.put("home/alex/.ssh/authorized_keys", &rsa);
        server.put(policy, "RequiredRSASize 2048\n");
        assert_eq!(server.reason(), "");
        server.put(policy, "RequiredRSASize 3072\n");
        assert!(server.reason().contains("has no key"));
    }

    #[test]
    fn cloud_init_does_not_turn_passwords_on_again() {
        let server = Server::new();
        let dir = "etc/ssh/sshd_config.d";
        let on = "PasswordAuthentication yes\n";
        server.put(&format!("{dir}/50-cloud-init.conf"), on);
        assert_eq!(server.reason(), "");
        server.put(&format!("{dir}/00-a.conf"), on);
        assert!(server.reason().contains("00-a.conf sets"));
    }

    #[test]
    fn what_comes_before_the_include_counts() {
        let server = Server::new();
        let config = "etc/ssh/sshd_config";
        server.put(config, "UsePAM yes\n");
        assert!(server.reason().contains("does not read"));
        server.put(
            config,
            "passwordauthentication=yes\nInclude sshd_config.d/*.conf\n"
        );
        assert!(server.reason().contains("sshd_config sets"));
        server.put(config, "Include \"sshd_config.d/*.conf\"\n");
        assert_eq!(server.reason(), "");
    }

    #[test]
    fn what_cannot_be_judged_leaves_passwords_on() {
        for (limit, name) in [
            ("AllowUsers alex", "allowusers"),
            ("Match Group sftp\n  DenyUsers bob", "denyusers"),
            (
                "Match all\n PubkeyAuthentication no",
                "pubkeyauthentication"
            )
        ] {
            let server = Server::new();
            server.put("etc/ssh/sshd_config.d/70-own.conf", limit);
            assert!(server.reason().contains(name), "{limit}");
        }
        let server = Server::new();
        server.put(
            "etc/ssh/sshd_config.d/70-own.conf",
            "Match Group sftp\n  ForceCommand internal-sftp\n"
        );
        assert_eq!(server.reason(), "");
        server.put(
            "etc/ssh/sshd_config.d/70-own.conf",
            "PubkeyAuthentication no\n"
        );
        assert!(server.reason().contains("keys do not work"));
    }

    #[test]
    fn root_counts_when_it_may_log_in() {
        let server = Server::new();
        // Root's files are its own or root's: here, the tester's.
        if fs::metadata(server.root())
            .is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) != 0)
        {
            return;
        }
        server.put("etc/group", "root:x:0:\nwheel:x:10:\n");
        server.put("root/.ssh/authorized_keys", KEY);
        assert_eq!(server.reason(), "");
        server.put("etc/ssh/sshd_config.d/70-own.conf", "PermitRootLogin no\n");
        assert!(server.reason().contains("PermitRootLogin"));
    }

    #[test]
    fn patterns_are_those_of_a_shell() {
        assert!(is_like("50-a.conf", "*.conf"));
        assert!(is_like("a", "?"));
        assert!(!is_like("50-a.conf.bak", "*.conf"));
        assert!(!is_like("", "?"));
        assert_eq!(words("Port = 22 # old"), ["Port", "22"]);
        assert_eq!(words("  A \"b c\"=d"), ["A", "b c=d"]);
    }
}

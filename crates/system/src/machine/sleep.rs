//! A computer that stays on: `machine({ sleep = false })`.

use super::works;

/// What systemd may do to sleep. Settings of the same name in a file that
/// sorts later win, so the user can still have their own.
pub(super) const FILE: &str = "/etc/systemd/sleep.conf.d/50-zoi.conf";

/// Its text.
pub(super) const TEXT: &str = "\
# Written by Zoi from machine({ sleep = false }) in system.lua.
[Sleep]
AllowSuspend=no
AllowHibernation=no
AllowHybridSleep=no
AllowSuspendThenHibernate=no
";

/// What the lid and the keys for sleep do.
pub(super) const LOGIN_FILE: &str = "/etc/systemd/logind.conf.d/50-zoi.conf";

/// Its text. Sleep is not possible then, but logind would log that at every
/// turn of the lid.
pub(super) const LOGIN_TEXT: &str = "\
# Written by Zoi from machine({ sleep = false }) in system.lua.
[Login]
HandleLidSwitch=ignore
HandleLidSwitchExternalPower=ignore
HandleLidSwitchDocked=ignore
HandleSuspendKey=ignore
HandleHibernateKey=ignore
IdleAction=ignore
";

/// Has the running logind read its file again; the other one is read each
/// time. Returns what to tell.
pub(super) fn reload() -> Option<String> {
    let unit = "systemd-logind.service";
    (works("systemctl", &["--quiet", "is-active", unit])
        && !works("systemctl", &["reload", unit]))
    .then(|| {
        "What the lid does changes at the next start: systemd-logind could not \
         be reloaded"
            .to_string()
    })
}

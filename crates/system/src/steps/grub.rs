//! The steps' counts for GRUB: variables in its environment file.
//!
//! What GRUB runs is written here, for the menu `grub-mkconfig` makes and for
//! the one inside a signed image alike: the choice of what starts
//! ([`selection`]), and a function for each step that counts a start of it,
//! which its entry calls ([`try_function`]).
//!
//! GRUB cannot calculate, so a count is as many `x`. Only a start that took a
//! try is restarted when it hangs: the kernel parameters for that, `zoi_watch`,
//! are only set when the entry is the one chosen here, had a try left, and the
//! count was written. Whatever else is in the variable is no try left.
//!
//! What the user chose comes first and is not counted: `next_entry`
//! (`grub-reboot`, `zoi system boot once`), then `GRUB_DEFAULT`.

use std::fmt::Write as _;

/// A step in GRUB's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Its id.
    pub id: String,
    /// The submenu its entry is in.
    pub submenu: Option<String>
}

/// `id` as part of the name of a variable or function.
fn name(id: &str) -> String {
    id.strip_prefix("zoios-")
        .unwrap_or(id)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// The variable with the count of the step `id`.
#[must_use]
pub fn variable(id: &str) -> String {
    format!("zoi_t_{}", name(id))
}

/// Whether `variable` in the environment file is a count.
#[must_use]
pub fn is_count(variable: &str) -> bool {
    variable.starts_with("zoi_t_")
}

/// The function that counts a start of the step `id`.
#[must_use]
pub fn try_function(id: &str) -> String {
    format!("zoi_try_{}", name(id))
}

/// The variable that is `1` while the computer hibernates: nothing is written
/// to its disks then.
pub const ASLEEP: &str = "zoi_asleep";

/// How the menu shows, and the kernel parameters of what it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Menu<'a> {
    /// It is hidden while nothing has failed.
    pub hidden: bool,
    /// The parameters of a start that took a try.
    pub counted: &'a str,
    /// Those of another start of a step.
    pub not_counted: &'a str
}

/// The commands that choose what starts, of `steps` with `tries` each, by the
/// environment file in the variable `zoi_grubenv`. `zoi_default` says before
/// them whose `GRUB_DEFAULT` it is: `zoi`, `saved` or `user`.
///
/// A single step is not counted: there is nothing to go back to.
#[must_use]
pub fn selection(steps: &[Step], tries: u32, menu: Menu) -> String {
    let mut out = String::new();
    let counted = steps.len() > 1 && tries > 0;
    let steps = if counted { steps } else { &[] };
    let variables: Vec<String> =
        steps.iter().map(|step| variable(&step.id)).collect();
    let all = variables.join(" ");
    let _ = writeln!(
        out,
        "set {ASLEEP}=\nif [ -f \"${{zoi_grubenv}}\" ]; then\n  load_env -f \
         \"${{zoi_grubenv}}\" {ASLEEP} {all}\nfi\nset zoi_choice=\nexport \
         zoi_grubenv zoi_choice {ASLEEP} {all}"
    );
    for (step, variable) in steps.iter().zip(&variables) {
        let _ = writeln!(
            out,
            "function {} {{\n  set zoi_watch=\"{}\"\n  set zoi_counted=\n  if \
             [ \"${{chosen}}\" = \"${{zoi_choice}}\" -a \"${{{ASLEEP}}}\" != \
             \"1\" ]; then\n    if {}; then\n      set \
             {variable}=\"${{{variable}}}x\"\n      if save_env -f \
             \"${{zoi_grubenv}}\" {variable}; then\n        set \
             zoi_watch=\"{}\"\n        set zoi_counted={}\n      fi\n    fi\n  \
             fi\n}}",
            try_function(&step.id),
            menu.not_counted,
            has_tries(variable, tries),
            menu.counted,
            if menu.counted.is_empty() { "" } else { "1" }
        );
    }
    out.push_str(USERS_CHOICE);
    out.push_str(&choice(steps, &variables, tries));
    // After a start that failed the menu shows, and it waits for the user when
    // nothing is left to start.
    let failed = variables.first().map_or_else(
        || "[ \"0\" = \"1\" ]".to_string(),
        |first| format!("[ -n \"${{{first}}}\" ]")
    );
    let _ = writeln!(
        out,
        "if [ \"${{zoi_stopped}}\" = \"1\" ]; then\n  set \
         timeout_style=menu\n  set timeout=-1\nelif [ \"${{boot_once}}\" = \
         \"true\" ]; then\n  set zoi_stopped=\nelif {failed}; then\n  set \
         timeout_style=menu\n  if [ \"${{timeout}}\" = \"0\" ]; then\n    set \
         timeout=5\n  fi"
    );
    if menu.hidden {
        out.push_str("else\n  set timeout_style=hidden\n  set timeout=1\n");
    }
    out.push_str("fi\n");
    out
}

/// The condition that the count in `variable` is less than `tries`. Anything
/// else in it, also something damaged, is not.
fn has_tries(variable: &str, tries: u32) -> String {
    let left: Vec<String> = (0..tries as usize)
        .map(|used| format!("\"${{{variable}}}\" = \"{}\"", "x".repeat(used)))
        .collect();
    format!("[ {} ]", left.join(" -o "))
}

/// The commands that set `default` to the first of `steps` (with their counts
/// in `variables`) with one of `tries` left, unless the user chose. When GRUB
/// cannot load that one, it goes on with the kernels after it: `fallback` are
/// their places in the menu, whose first entries they are.
fn choice(steps: &[Step], variables: &[String], tries: u32) -> String {
    let mut out = String::new();
    if steps.is_empty() {
        return out;
    }
    out.push_str(
        "if [ \"${zoi_default}\" != \"user\" -a \"${boot_once}\" != \"true\" \
         ]; then\n"
    );
    let kernels = steps.iter().filter(|step| step.submenu.is_none()).count();
    for (at, (step, variable)) in steps.iter().zip(variables).enumerate() {
        let entry = step.submenu.as_ref().map_or_else(
            || step.id.clone(),
            |submenu| format!("{submenu}>{}", step.id)
        );
        let after: Vec<String> =
            (at + 1..kernels).map(|place| place.to_string()).collect();
        let _ = writeln!(
            out,
            "  {} {}; then\n    set default=\"{entry}\"\n    set \
             fallback=\"{}\"",
            if at == 0 { "if" } else { "elif" },
            has_tries(variable, tries),
            after.join(" ")
        );
    }
    let _ = writeln!(
        out,
        "  else\n    set default=\"{}\"\n    set zoi_stopped=1\n  fi\n  set \
         zoi_choice=\"${{default}}\"\nfi",
        super::STOP_ID
    );
    out
}

/// What the user chose starts, whatever has failed: `next_entry` in the
/// environment file, once, and `saved_entry` with `GRUB_DEFAULT=saved`.
/// `00_header` does both with GRUB's own file, which GRUB cannot write
/// everywhere.
const USERS_CHOICE: &str = r#"set next_entry=
if [ -f "${zoi_grubenv}" -a "${zoi_asleep}" != "1" ]; then
  load_env -f "${zoi_grubenv}" next_entry
fi
if [ -n "${next_entry}" ]; then
  set default="${next_entry}"
  set next_entry=
  save_env -f "${zoi_grubenv}" next_entry
  set boot_once=true
  set timeout_style=hidden
  set timeout=0
fi
if [ "${zoi_default}" = "saved" -a "${boot_once}" != "true" ]; then
  if [ -f "${zoi_grubenv}" ]; then
    load_env -f "${zoi_grubenv}" saved_entry
  fi
  if [ -n "${saved_entry}" ]; then
    set default="${saved_entry}"
    set zoi_default=user
  fi
fi
"#;

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The menu most systems have.
    const HIDDEN: Menu = Menu {
        hidden: true,
        counted: "zoi.boot.counted",
        not_counted: "panic=0"
    };

    /// The ids of [`steps`], as `default` names them.
    const IDS: [&str; 3] = [
        "zoios-7.3.1-1",
        "zoios-6.18.2-1",
        "zoios-snapshots>zoios-snapshot-9"
    ];

    /// Two kernels and a snapshot.
    fn steps() -> Vec<Step> {
        let step = |id: &str, submenu: Option<&str>| Step {
            id: id.to_string(),
            submenu: submenu.map(str::to_string)
        };
        vec![
            step("zoios-7.3.1-1", None),
            step("zoios-6.18.2-1", None),
            step("zoios-snapshot-9", Some("zoios-snapshots")),
        ]
    }

    /// GRUB's commands, for a shell: `load_env -f`, and `save_env -f`, which
    /// fails when the file is read-only.
    const COMMANDS: &str = r#"
load_env() {
  file=$2; shift 2
  while IFS='=' read -r key value; do
    for name in "$@"; do
      [ "$name" != "$key" ] || printf -v "$key" %s "$value"
    done
  done <"$file"
}
save_env() {
  file=$2; shift 2
  [ -n "$(find "$file" -perm -200)" ] || return 1
  for name in "$@"; do
    kept=$(grep -v "^$name=" "$file")
    printf '%s\n%s=%s\n' "$kept" "$name" "${!name}" >"$file"
  done
}
zoi_grubenv=$1
timeout=3
"#;

    /// A start.
    #[derive(Debug, PartialEq, Eq)]
    struct Start {
        /// The entry.
        entry: String,
        /// The kernel parameters for it.
        watch: String,
        /// How the menu shows, and for how long.
        menu: String,
        /// What starts when the entry cannot be loaded.
        fallback: String
    }

    /// Starts what `text`, GRUB commands, choose with the environment file
    /// `env`, or `pick`. `before` is what came before them.
    fn start(
        text: &str,
        env: &std::path::Path,
        before: &str,
        pick: &str
    ) -> Start {
        let mut script = format!("{COMMANDS}{before}\n");
        for line in text.lines() {
            let line = line.trim_start();
            script.push_str(line.strip_prefix("set ").unwrap_or(line));
            script.push('\n');
        }
        script.push_str(
            "chosen=${2:-$default}\nrun=zoi_try_$(echo \
             \"${chosen##*>zoios-}\" | sed 's/^zoios-//; \
             s/[^A-Za-z0-9]/_/g')\n! declare -F \"$run\" >/dev/null || \
             \"$run\"\necho \"$chosen|$zoi_watch|$timeout_style \
             $timeout|$fallback\"\n"
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script, "grub"])
            .arg(env)
            .arg(pick)
            .output()
            .expect("bash");
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let parts: Vec<&str> = text.split('|').collect();
        let [entry, watch, menu, fallback] = parts.as_slice() else {
            panic!("no answer: {out:?}\n{script}");
        };
        Start {
            entry: (*entry).to_string(),
            watch: (*watch).to_string(),
            menu: (*menu).to_string(),
            fallback: (*fallback).to_string()
        }
    }

    /// An environment file with `counts` of [`steps`] and the lines `more`.
    fn env(counts: [&str; 3], more: &str) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().expect("file");
        let mut text = more.to_string();
        for (step, count) in steps().iter().zip(counts) {
            if !count.is_empty() {
                let _ = writeln!(text, "{}={count}", variable(&step.id));
            }
        }
        std::fs::write(file.path(), text).expect("write");
        file
    }

    #[test]
    fn the_first_step_with_tries_left_starts() {
        let text = selection(&steps(), 2, HIDDEN);
        let [one, two, three] = IDS;
        for (counts, entry, menu, fallback) in [
            (["", "", ""], one, "hidden 1", "1"),
            (["x", "", ""], one, "menu 3", "1"),
            (["xx", "", ""], two, "menu 3", ""),
            (["xx", "x", ""], two, "menu 3", ""),
            (["xx", "xx", ""], three, "menu 3", ""),
            (["xx", "xx", "xx"], "zoios-stop", "menu -1", ""),
            // More than there are now, or not a count at all.
            (["xxx", "", ""], two, "menu 3", ""),
            (["?", "", ""], two, "menu 3", "")
        ] {
            let env = env(counts, "");
            let start = start(&text, env.path(), "", "");
            let counted = entry != "zoios-stop";
            assert_eq!(
                start,
                Start {
                    entry: entry.to_string(),
                    watch: if counted { "zoi.boot.counted" } else { "" }
                        .to_string(),
                    menu: menu.to_string(),
                    fallback: fallback.to_string()
                },
                "{counts:?}"
            );
        }
    }

    /// Whatever the counts are, a computer on which nothing starts restarts
    /// by itself only as often as there are tries.
    #[test]
    fn a_computer_on_which_nothing_starts_comes_to_rest() {
        let text = selection(&steps(), 2, HIDDEN);
        let states = ["", "x", "xx", "xxxx", "damaged"];
        for one in states {
            for two in states {
                for three in ["", "xx", "damaged"] {
                    let env = env([one, two, three], "");
                    let mut restarts = 0;
                    while start(&text, env.path(), "", "").watch
                        == HIDDEN.counted
                    {
                        restarts += 1;
                        assert!(restarts <= 6, "{one} {two} {three}");
                    }
                    let last = start(&text, env.path(), "", "");
                    assert_eq!(last.entry, "zoios-stop");
                }
            }
        }
    }

    #[test]
    fn what_the_user_chose_starts_and_is_not_counted() {
        let text = selection(&steps(), 2, HIDDEN);
        let [one, two, _] = IDS;
        let read = |env: &tempfile::NamedTempFile| {
            std::fs::read_to_string(env.path()).expect("env")
        };
        // In the menu.
        let picked = env(["xx", "", ""], "");
        let before = read(&picked);
        assert_eq!(start(&text, picked.path(), "", one).watch, "panic=0");
        assert_eq!(read(&picked), before);
        // Once: with Zoi's file, or GRUB's own, which 00_header has read.
        let chosen = env(["", "", ""], "next_entry=zoios-6.18.2-1\n");
        let first = start(&text, chosen.path(), "", "");
        assert_eq!((first.entry.as_str(), first.menu.as_str()), {
            (two, "hidden 0")
        });
        assert_eq!(first.watch, "panic=0");
        assert_eq!(start(&text, chosen.path(), "", "").entry, one);
        let own = "boot_once=true\ndefault=zoios-6.18.2-1\n";
        let header = start(&text, env(["", "", ""], "").path(), own, "");
        assert_eq!((header.entry.as_str(), header.watch.as_str()), {
            (two, "panic=0")
        });
        // GRUB_DEFAULT names it, or something is saved.
        let named = "zoi_default=user\ndefault=zoios-6.18.2-1\n";
        let saved = "zoi_default=saved\n";
        for (before, more) in [
            (named, ""),
            (saved, "saved_entry=zoios-6.18.2-1\n"),
            ("zoi_default=saved\nsaved_entry=zoios-6.18.2-1\n", "")
        ] {
            let env = env(["", "xx", ""], more);
            let start = start(&text, env.path(), before, "");
            assert_eq!((start.entry.as_str(), start.watch.as_str()), {
                (two, "panic=0")
            });
        }
        // Nothing is saved yet.
        let start = start(&text, env(["", "", ""], "").path(), saved, "");
        assert_eq!((start.entry.as_str(), start.watch.as_str()), {
            (one, "zoi.boot.counted")
        });
    }

    #[test]
    fn nothing_is_written_while_the_computer_hibernates() {
        use std::os::unix::fs::PermissionsExt;

        let text = selection(&steps(), 2, HIDDEN);
        let asleep = env(["x", "", ""], "zoi_asleep=1\nnext_entry=other\n");
        let before = std::fs::read_to_string(asleep.path()).expect("env");
        let first = start(&text, asleep.path(), "", "");
        assert_eq!((first.entry.as_str(), first.watch.as_str()), {
            (IDS[0], "panic=0")
        });
        assert_eq!(
            std::fs::read_to_string(asleep.path()).expect("env"),
            before
        );
        // Nor is a start restarted that could not be written down.
        let fixed = env(["", "", ""], "");
        std::fs::set_permissions(
            fixed.path(),
            std::fs::Permissions::from_mode(0o444)
        )
        .expect("chmod");
        assert_eq!(start(&text, fixed.path(), "", "").watch, "panic=0");
        let gone = std::path::Path::new("/nonexistent/grubenv");
        assert_eq!(start(&text, gone, "", "").watch, "panic=0");
    }

    #[test]
    fn a_single_step_is_not_counted() {
        let single = steps().into_iter().take(1).collect::<Vec<Step>>();
        for text in [
            selection(&single, 2, HIDDEN),
            selection(&steps(), 0, HIDDEN),
            selection(&[], 2, HIDDEN)
        ] {
            assert!(!text.contains("zoi_t_"), "{text}");
            let env = env(["xx", "", ""], "next_entry=y\n");
            assert_eq!(start(&text, env.path(), "default=0", "").entry, "y");
            let start = start(&text, env.path(), "default=0", "");
            assert_eq!((start.entry.as_str(), start.menu.as_str()), {
                ("0", "hidden 1")
            });
        }
    }

    #[test]
    fn grub_takes_what_is_written() {
        for hidden in [true, false] {
            let menu = Menu { hidden, ..HIDDEN };
            check(&selection(&steps(), 3, menu));
            check(&selection(&[], 0, menu));
        }
    }

    /// Checks `text` with GRUB's own checker, where it is installed.
    fn check(text: &str) {
        let file = tempfile::NamedTempFile::new().expect("file");
        std::fs::write(file.path(), text).expect("write");
        for tool in ["grub-script-check", "grub2-script-check"] {
            if let Ok(status) =
                std::process::Command::new(tool).arg(file.path()).status()
            {
                assert!(status.success(), "{text}");
            }
        }
    }
}

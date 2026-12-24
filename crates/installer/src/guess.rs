//! Answers the installer can guess: the console keymap of a language, the
//! time zone of its country, and a login and a host name from the person's
//! name (and the machine's model).
//!
//! A guess is only offered: a keymap or time zone the user (or a
//! configuration) chose is never replaced, and a host name is suggested, not
//! set, since every network the machine joins sees it.

use std::path::Path;

/// Console keymaps by locale: `language_REGION` where the region decides,
/// else the language. The first that matches wins, so regions come first.
const KEYMAPS: &[(&str, &str)] = &[
    ("de_CH", "de_CH-latin1"),
    ("de_LI", "de_CH-latin1"),
    ("de_BE", "be-latin1"),
    ("fr_CH", "fr_CH"),
    ("fr_BE", "be-latin1"),
    ("fr_CA", "cf"),
    ("it_CH", "fr_CH"),
    ("nl_BE", "be-latin1"),
    ("en_GB", "uk"),
    ("en_IE", "ie"),
    ("en_ZA", "us"),
    ("pt_BR", "br-abnt2"),
    ("es_ES", "es"),
    ("sr_RS@latin", "sr-latin"),
    ("ar", "ara"),
    ("be", "by"),
    ("bg", "bg_bds-utf8"),
    ("br", "fr"),
    ("bs", "croat"),
    ("ca", "es"),
    ("cs", "cz"),
    ("da", "dk"),
    ("de", "de-latin1"),
    ("el", "gr"),
    ("es", "la-latin1"),
    ("et", "et"),
    ("eu", "es"),
    ("fa", "fa"),
    ("fi", "fi"),
    ("fo", "dk"),
    ("fr", "fr"),
    ("fy", "nl"),
    ("ga", "ie"),
    ("gl", "es"),
    ("he", "il"),
    ("hr", "croat"),
    ("hu", "hu"),
    ("is", "is-latin1"),
    ("it", "it"),
    ("ja", "jp106"),
    ("ka", "ge"),
    ("kk", "kazakh"),
    ("ko", "ko"),
    ("ky", "kyrgyz"),
    ("lb", "fr_CH"),
    ("lt", "lt"),
    ("lv", "lv"),
    ("mk", "mk"),
    ("nb", "no"),
    ("nl", "nl"),
    ("nn", "no"),
    ("oc", "fr"),
    ("pl", "pl"),
    ("pt", "pt-latin1"),
    ("ro", "ro"),
    ("ru", "ru"),
    ("se", "no"),
    ("sk", "sk-qwertz"),
    ("sl", "slovene"),
    ("sr", "sr-cy"),
    ("sv", "sv-latin1"),
    ("tg", "tj_alt-UTF8"),
    ("tr", "trq"),
    ("tt", "ttwin_alt-UTF-8"),
    ("uk", "ua-utf"),
    ("wa", "be-latin1")
];

/// The keymap people writing in `locale` mostly have, if it is one of
/// `available`; languages without one of their own get `us`.
#[must_use]
pub fn keymap(locale: &str, available: &[String]) -> Option<String> {
    let (base, modifier) = locale.split_once('@').unwrap_or((locale, ""));
    let base = base.split('.').next().unwrap_or(base);
    let with_modifier = format!("{base}@{modifier}");
    let language = base.split('_').next().unwrap_or(base);
    let named = KEYMAPS
        .iter()
        .find(|(l, _)| *l == with_modifier || *l == base || *l == language)
        .map_or("us", |(_, k)| *k);
    [named, "us"]
        .iter()
        .find(|k| available.iter().any(|a| a == *k))
        .map(|k| (*k).to_string())
}

/// The time zones by country, on the live system.
pub const ZONE_TAB: &str = "/usr/share/zoneinfo/zone.tab";

/// The zone most people live in, for the countries whose first one in
/// `zone.tab` is another.
const MAIN_ZONES: &[(&str, &str)] = &[
    ("AU", "Australia/Sydney"),
    ("BR", "America/Sao_Paulo"),
    ("CA", "America/Toronto"),
    ("RU", "Europe/Moscow"),
    ("UA", "Europe/Kyiv")
];

/// The time zone most people of `locale`'s country are in, from the text of
/// [`ZONE_TAB`], if it is one of `available`. `None` for a locale without a
/// country (`C.UTF-8`).
#[must_use]
pub fn time_zone(
    locale: &str,
    zone_tab: &str,
    available: &[String]
) -> Option<String> {
    let base = locale.split(['.', '@']).next().unwrap_or(locale);
    let country = base.split_once('_')?.1;
    let main = MAIN_ZONES
        .iter()
        .filter(|(c, _)| *c == country)
        .map(|(_, zone)| *zone);
    let listed = zone_tab
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let code = fields.next()?;
            let zone = fields.nth(1)?;
            (code == country).then_some(zone)
        });
    main.chain(listed)
        .find(|zone| available.iter().any(|a| a == zone))
        .map(str::to_string)
}

/// A login name for the person `full_name`: the first name in lowercase
/// letters (`alex`). `None` when it has others than the ones a login name
/// takes.
#[must_use]
pub fn username(full_name: &str) -> Option<String> {
    let name = full_name.split_whitespace().next()?.to_lowercase();
    (crate::config::valid_username(&name) && name != "root").then_some(name)
}

/// Product names firmware makers leave unfilled.
const NOT_A_PRODUCT: &[&str] = &[
    "o.e.m",
    "oem",
    "default string",
    "system product name",
    "system name",
    "system version",
    "not applicable",
    "not specified",
    "invalid",
    "none",
    "unknown",
    "undefined"
];

/// What the machine is called, from its firmware's DMI files in `dmi`
/// (`/sys/class/dmi/id`): its product name, or for Lenovo's (whose product
/// name is a number) its product version; `vm` for a virtual machine,
/// `None` when the maker did not say.
#[must_use]
pub fn product(dmi: &Path) -> Option<String> {
    let read = |name: &str| {
        std::fs::read_to_string(dmi.join(name))
            .map(|t| t.trim().to_string())
            .unwrap_or_default()
    };
    let vendor = read("sys_vendor").to_lowercase();
    let name = read("product_name");
    let virtual_machine = ["qemu", "vmware", "innotek", "xen", "bochs"]
        .iter()
        .any(|v| vendor.contains(v))
        || ["virtual machine", "virtualbox", "kvm"]
            .iter()
            .any(|v| name.to_lowercase().contains(v));
    if virtual_machine {
        return Some("vm".to_string());
    }
    let product = if vendor == "lenovo" {
        read("product_version")
    } else {
        name
    };
    let lower = product.to_lowercase();
    (!product.is_empty() && !NOT_A_PRODUCT.iter().any(|n| lower.contains(n)))
        .then_some(product)
}

/// `text` as part of a host name: lowercase letters and digits, words
/// joined with `-`, at most `words` of them.
fn host_label(text: &str, words: usize) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(words)
        .collect::<Vec<_>>()
        .join("-")
}

/// A host name for the machine `product` of the person `name` (a full or a
/// login name): the first name and the model's first words
/// (`alex-thinkpad-x1`). `None` when neither says anything usable.
#[must_use]
pub fn hostname(name: Option<&str>, product: Option<&str>) -> Option<String> {
    let first = name
        .and_then(|n| n.split_whitespace().next())
        .map(|n| host_label(n, 1))
        .filter(|n| !n.is_empty());
    let model = product.map(|p| host_label(p, 2)).filter(|p| !p.is_empty());
    let mut host = match (first, model) {
        (Some(first), Some(model)) => format!("{first}-{model}"),
        (Some(first), None) => format!("{first}-pc"),
        (None, Some(model)) => model,
        (None, None) => return None
    };
    host.truncate(40);
    let host = host.trim_matches('-').to_string();
    crate::config::valid_hostname(&host).then_some(host)
}

/// [`hostname`] for this machine and the first user of `config`.
#[must_use]
pub fn suggested_hostname(
    config: &crate::config::InstallConfig
) -> Option<String> {
    let user = config.users.first();
    hostname(
        user.map(|u| u.full_name.as_deref().unwrap_or(&u.name)),
        product(Path::new("/sys/class/dmi/id")).as_deref()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every keymap the table names, as a machine with all of them has.
    fn all() -> Vec<String> {
        KEYMAPS
            .iter()
            .map(|(_, k)| (*k).to_string())
            .chain(["us".to_string()])
            .collect()
    }

    #[test]
    fn a_keymap_follows_the_region_then_the_language() {
        for (locale, expected) in [
            ("de_DE.UTF-8", "de-latin1"),
            ("de_CH.UTF-8", "de_CH-latin1"),
            ("fr_CA.UTF-8", "cf"),
            ("en_GB.UTF-8", "uk"),
            ("en_US.UTF-8", "us"),
            ("es_MX.UTF-8", "la-latin1"),
            ("es_ES@euro", "es"),
            ("sr_RS.UTF-8@latin", "sr-latin"),
            ("sr_RS.UTF-8", "sr-cy"),
            ("zh_CN.UTF-8", "us"),
            ("C.UTF-8", "us")
        ] {
            assert_eq!(keymap(locale, &all()).as_deref(), Some(expected));
        }
    }

    #[test]
    fn a_keymap_that_is_not_there_is_not_guessed() {
        let us = ["us".to_string()];
        assert_eq!(keymap("de_DE.UTF-8", &us).as_deref(), Some("us"));
        assert_eq!(keymap("de_DE.UTF-8", &[]), None);
    }

    #[test]
    fn a_time_zone_follows_the_country() {
        let tab = [
            "# comment",
            "DE\t+5230+01322\tEurope/Berlin\tmost of Germany",
            "DE\t+4742+00841\tEurope/Busingen\tBusingen",
            "JO\t+3157+03556\tAsia/Amman",
            "RU\t+5443+02030\tEurope/Kaliningrad\tMSK-01",
            "RU\t+554521+0373704\tEurope/Moscow\tMSK+00"
        ]
        .join("\n");
        let zones: Vec<String> = [
            "Asia/Amman",
            "Europe/Berlin",
            "Europe/Kaliningrad",
            "Europe/Moscow"
        ]
        .iter()
        .map(|z| (*z).to_string())
        .collect();
        for (locale, expected) in [
            ("de_DE.UTF-8", Some("Europe/Berlin")),
            ("de_DE@euro", Some("Europe/Berlin")),
            ("ar_JO.UTF-8", Some("Asia/Amman")),
            ("ru_RU.UTF-8", Some("Europe/Moscow")),
            ("en_AU.UTF-8", None),
            ("C.UTF-8", None),
            ("eo", None)
        ] {
            assert_eq!(time_zone(locale, &tab, &zones).as_deref(), expected);
        }
    }

    #[test]
    fn a_login_name_is_the_first_name() {
        assert_eq!(username("Alex Doe").as_deref(), Some("alex"));
        assert_eq!(username("  sam ").as_deref(), Some("sam"));
        for name in ["", "Zoë Doe", "زيد", "Root", "3PO", "O'Neil"] {
            assert_eq!(username(name), None, "{name}");
        }
    }

    #[test]
    fn a_host_name_joins_the_first_name_and_the_model() {
        let host = |n, p| hostname(n, p);
        assert_eq!(
            host(Some("Alex Doe"), Some("ThinkPad X1 Carbon Gen 10"))
                .as_deref(),
            Some("alex-thinkpad-x1")
        );
        assert_eq!(host(Some("alex"), None).as_deref(), Some("alex-pc"));
        assert_eq!(host(None, Some("XPS 13 9340")).as_deref(), Some("xps-13"));
        // Nothing in ASCII to make a name of.
        assert_eq!(host(Some("زيد"), None), None);
        assert_eq!(host(None, None), None);
    }

    #[test]
    fn the_product_is_read_from_the_firmware() {
        let dmi = tempfile::tempdir().expect("temporary directory");
        let write = |vendor: &str, name: &str, version: &str| {
            for (file, text) in [
                ("sys_vendor", vendor),
                ("product_name", name),
                ("product_version", version)
            ] {
                std::fs::write(dmi.path().join(file), format!("{text}\n"))
                    .expect("a DMI file");
            }
            product(dmi.path())
        };
        assert_eq!(
            write("LENOVO", "21CBCTO1WW", "ThinkPad X1").as_deref(),
            Some("ThinkPad X1")
        );
        assert_eq!(
            write("Dell Inc.", "XPS 13 9340", "").as_deref(),
            Some("XPS 13 9340")
        );
        assert_eq!(
            write("QEMU", "Standard PC (Q35)", "").as_deref(),
            Some("vm")
        );
        assert_eq!(write("ASUS", "System Product Name", ""), None);
        assert_eq!(write("X", "To Be Filled By O.E.M.", ""), None);
    }
}

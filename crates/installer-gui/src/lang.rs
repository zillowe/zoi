//! Names of languages, regions and keymaps, for people.
//!
//! The lists themselves are the live system's (`/usr/share/i18n/SUPPORTED`,
//! the console keymaps); these tables only give the common ones readable
//! names. Anything not listed is shown by its code.

/// Splits `en_US.UTF-8` into `en` and `Some("US")`.
#[must_use]
pub fn split(locale: &str) -> (&str, Option<&str>) {
    let base = locale.split(['.', '@']).next().unwrap_or(locale);
    match base.split_once('_') {
        Some((language, region)) => (language, Some(region)),
        None => (base, None)
    }
}

/// Languages: code, English name, name in the language.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("af", "Afrikaans", "Afrikaans"),
    ("ar", "Arabic", "العربية"),
    ("ast", "Asturian", "Asturianu"),
    ("be", "Belarusian", "Беларуская"),
    ("bg", "Bulgarian", "Български"),
    ("bn", "Bengali", "বাংলা"),
    ("bs", "Bosnian", "Bosanski"),
    ("ca", "Catalan", "Català"),
    ("cs", "Czech", "Čeština"),
    ("cy", "Welsh", "Cymraeg"),
    ("da", "Danish", "Dansk"),
    ("de", "German", "Deutsch"),
    ("el", "Greek", "Ελληνικά"),
    ("en", "English", "English"),
    ("eo", "Esperanto", "Esperanto"),
    ("es", "Spanish", "Español"),
    ("et", "Estonian", "Eesti"),
    ("eu", "Basque", "Euskara"),
    ("fa", "Persian", "فارسی"),
    ("fi", "Finnish", "Suomi"),
    ("fil", "Filipino", "Filipino"),
    ("fr", "French", "Français"),
    ("ga", "Irish", "Gaeilge"),
    ("gl", "Galician", "Galego"),
    ("he", "Hebrew", "עברית"),
    ("hi", "Hindi", "हिन्दी"),
    ("hr", "Croatian", "Hrvatski"),
    ("hu", "Hungarian", "Magyar"),
    ("hy", "Armenian", "Հայերեն"),
    ("id", "Indonesian", "Bahasa Indonesia"),
    ("is", "Icelandic", "Íslenska"),
    ("it", "Italian", "Italiano"),
    ("ja", "Japanese", "日本語"),
    ("ka", "Georgian", "ქართული"),
    ("kk", "Kazakh", "Қазақ тілі"),
    ("km", "Khmer", "ខ្មែរ"),
    ("ko", "Korean", "한국어"),
    ("ku", "Kurdish", "Kurdî"),
    ("lt", "Lithuanian", "Lietuvių"),
    ("lv", "Latvian", "Latviešu"),
    ("mk", "Macedonian", "Македонски"),
    ("ml", "Malayalam", "മലയാളം"),
    ("mn", "Mongolian", "Монгол"),
    ("mr", "Marathi", "मराठी"),
    ("ms", "Malay", "Bahasa Melayu"),
    ("nb", "Norwegian Bokmål", "Norsk bokmål"),
    ("ne", "Nepali", "नेपाली"),
    ("nl", "Dutch", "Nederlands"),
    ("nn", "Norwegian Nynorsk", "Norsk nynorsk"),
    ("pa", "Punjabi", "ਪੰਜਾਬੀ"),
    ("pl", "Polish", "Polski"),
    ("pt", "Portuguese", "Português"),
    ("ro", "Romanian", "Română"),
    ("ru", "Russian", "Русский"),
    ("si", "Sinhala", "සිංහල"),
    ("sk", "Slovak", "Slovenčina"),
    ("sl", "Slovenian", "Slovenščina"),
    ("sq", "Albanian", "Shqip"),
    ("sr", "Serbian", "Српски"),
    ("sv", "Swedish", "Svenska"),
    ("sw", "Swahili", "Kiswahili"),
    ("ta", "Tamil", "தமிழ்"),
    ("te", "Telugu", "తెలుగు"),
    ("th", "Thai", "ไทย"),
    ("tr", "Turkish", "Türkçe"),
    ("uk", "Ukrainian", "Українська"),
    ("ur", "Urdu", "اردو"),
    ("uz", "Uzbek", "Oʻzbek"),
    ("vi", "Vietnamese", "Tiếng Việt"),
    ("zh", "Chinese", "中文")
];

/// The English name and the native name of the language `code`.
#[must_use]
pub fn language_name(code: &str) -> Option<(&'static str, &'static str)> {
    LANGUAGES
        .iter()
        .find(|(c, _, _)| *c == code)
        .map(|(_, english, native)| (*english, *native))
}

/// Regions: ISO 3166 code and name.
const REGIONS: &[(&str, &str)] = &[
    ("AE", "United Arab Emirates"),
    ("AR", "Argentina"),
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("BE", "Belgium"),
    ("BG", "Bulgaria"),
    ("BH", "Bahrain"),
    ("BR", "Brazil"),
    ("BY", "Belarus"),
    ("CA", "Canada"),
    ("CH", "Switzerland"),
    ("CL", "Chile"),
    ("CN", "China"),
    ("CO", "Colombia"),
    ("CZ", "Czechia"),
    ("DE", "Germany"),
    ("DK", "Denmark"),
    ("DZ", "Algeria"),
    ("EE", "Estonia"),
    ("EG", "Egypt"),
    ("ES", "Spain"),
    ("FI", "Finland"),
    ("FR", "France"),
    ("GB", "United Kingdom"),
    ("GR", "Greece"),
    ("HK", "Hong Kong"),
    ("HR", "Croatia"),
    ("HU", "Hungary"),
    ("ID", "Indonesia"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IN", "India"),
    ("IQ", "Iraq"),
    ("IR", "Iran"),
    ("IS", "Iceland"),
    ("IT", "Italy"),
    ("JO", "Jordan"),
    ("JP", "Japan"),
    ("KR", "South Korea"),
    ("KW", "Kuwait"),
    ("LB", "Lebanon"),
    ("LT", "Lithuania"),
    ("LU", "Luxembourg"),
    ("LV", "Latvia"),
    ("LY", "Libya"),
    ("MA", "Morocco"),
    ("MX", "Mexico"),
    ("MY", "Malaysia"),
    ("NG", "Nigeria"),
    ("NL", "Netherlands"),
    ("NO", "Norway"),
    ("NZ", "New Zealand"),
    ("OM", "Oman"),
    ("PE", "Peru"),
    ("PH", "Philippines"),
    ("PK", "Pakistan"),
    ("PL", "Poland"),
    ("PS", "Palestine"),
    ("PT", "Portugal"),
    ("QA", "Qatar"),
    ("RO", "Romania"),
    ("RS", "Serbia"),
    ("RU", "Russia"),
    ("SA", "Saudi Arabia"),
    ("SD", "Sudan"),
    ("SE", "Sweden"),
    ("SG", "Singapore"),
    ("SI", "Slovenia"),
    ("SK", "Slovakia"),
    ("SY", "Syria"),
    ("TH", "Thailand"),
    ("TN", "Tunisia"),
    ("TR", "Türkiye"),
    ("TW", "Taiwan"),
    ("UA", "Ukraine"),
    ("US", "United States"),
    ("UY", "Uruguay"),
    ("VE", "Venezuela"),
    ("VN", "Vietnam"),
    ("YE", "Yemen"),
    ("ZA", "South Africa")
];

/// The name of the region `code`.
#[must_use]
pub fn region_name(code: &str) -> Option<&'static str> {
    REGIONS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, name)| *name)
}

/// Console keymaps: name and what they are for.
const KEYMAPS: &[(&str, &str)] = &[
    ("ar", "Arabic"),
    ("be-latin1", "Belgian"),
    ("br-abnt2", "Portuguese (Brazil)"),
    ("by", "Belarusian"),
    ("cf", "French (Canada)"),
    ("croat", "Croatian"),
    ("cz", "Czech"),
    ("de", "German"),
    ("de-latin1", "German (Latin-1)"),
    ("de_CH-latin1", "German (Switzerland)"),
    ("dk", "Danish"),
    ("dvorak", "English (Dvorak)"),
    ("es", "Spanish"),
    ("et", "Estonian"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("fr-latin1", "French (Latin-1)"),
    ("fr_CH", "French (Switzerland)"),
    ("gr", "Greek"),
    ("hu", "Hungarian"),
    ("il", "Hebrew"),
    ("is-latin1", "Icelandic"),
    ("it", "Italian"),
    ("jp106", "Japanese"),
    ("ko", "Korean"),
    ("la-latin1", "Spanish (Latin America)"),
    ("lt", "Lithuanian"),
    ("lv", "Latvian"),
    ("mk", "Macedonian"),
    ("nl", "Dutch"),
    ("no", "Norwegian"),
    ("pl", "Polish"),
    ("pl2", "Polish (programmer)"),
    ("pt-latin1", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("se-lat6", "Swedish"),
    ("sk-qwerty", "Slovak (QWERTY)"),
    ("slovene", "Slovenian"),
    ("sr-cy", "Serbian (Cyrillic)"),
    ("sv-latin1", "Swedish (Latin-1)"),
    ("trq", "Turkish (Q)"),
    ("trf", "Turkish (F)"),
    ("ua", "Ukrainian"),
    ("uk", "English (UK)"),
    ("us", "English (US)"),
    ("us-acentos", "English (US, international)")
];

/// What the keymap `name` is for.
#[must_use]
pub fn keymap_name(name: &str) -> Option<&'static str> {
    KEYMAPS
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, label)| *label)
}

/// A language the locales offer, with its locales.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
    /// Its code (`en`).
    pub code: String,
    /// Its English name, or the code.
    pub english: String,
    /// Its name in itself, or the code.
    pub native: String,
    /// Its locales (`en_US.UTF-8`, ...), the common ones first.
    pub locales: Vec<String>
}

/// The languages of `locales`, English first, then by English name.
#[must_use]
pub fn languages(locales: &[String]) -> Vec<Language> {
    let mut found: Vec<Language> = Vec::new();
    for locale in locales {
        let (code, _) = split(locale);
        if let Some(language) = found.iter_mut().find(|l| l.code == code) {
            language.locales.push(locale.clone());
        } else {
            let (english, native) = language_name(code).map_or_else(
                || (code.to_string(), code.to_string()),
                |(e, n)| (e.to_string(), n.to_string())
            );
            found.push(Language {
                code: code.to_string(),
                english,
                native,
                locales: vec![locale.clone()]
            });
        }
    }
    for language in &mut found {
        // The language's own country first (de_DE before de_AT), then
        // the United States for English.
        let own = language.code.to_uppercase();
        language.locales.sort_by_key(|l| {
            let region = split(l).1.unwrap_or_default().to_string();
            (
                region != own && region != "US",
                region_name(&region).is_none(),
                l.clone()
            )
        });
    }
    found.sort_by(|a, b| {
        (a.code != "en", a.english.to_lowercase())
            .cmp(&(b.code != "en", b.english.to_lowercase()))
    });
    found
}

/// A locale's region for people (`English (United Kingdom)`), or the
/// locale.
#[must_use]
pub fn region_label(locale: &str) -> String {
    let (code, region) = split(locale);
    let language = language_name(code)
        .map_or_else(|| code.to_string(), |(e, _)| e.to_string());
    match region {
        Some(region) => match region_name(region) {
            Some(name) => format!("{language} ({name})"),
            None => format!("{language} ({region})")
        },
        None => language
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_group_into_languages() {
        let locales: Vec<String> = [
            "de_AT.UTF-8",
            "en_GB.UTF-8",
            "de_DE.UTF-8",
            "en_US.UTF-8",
            "xx_YY.UTF-8"
        ]
        .map(String::from)
        .to_vec();
        let languages = languages(&locales);
        let codes: Vec<&str> =
            languages.iter().map(|l| l.code.as_str()).collect();
        assert_eq!(codes, ["en", "de", "xx"]);
        assert_eq!(
            languages.first().map(|l| l.locales.clone()),
            Some(vec!["en_US.UTF-8".to_string(), "en_GB.UTF-8".to_string()])
        );
        assert_eq!(
            languages.get(1).and_then(|l| l.locales.first().cloned()),
            Some("de_DE.UTF-8".to_string())
        );
        assert_eq!(region_label("en_GB.UTF-8"), "English (United Kingdom)");
        assert_eq!(split("sr_RS@latin"), ("sr", Some("RS")));
    }
}

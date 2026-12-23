//! How strong a password is, shown while it is typed (as archinstall and
//! Anaconda do), so a weak one is a choice rather than an accident.
//!
//! The estimate is the entropy of a random password of the same length
//! drawn from the kinds of characters used (lowercase, uppercase, digits,
//! symbols, others). Repeats count once, and a few well-known passwords and
//! the account's own name are very weak whatever their length.

use serde::{Deserialize, Serialize};

/// How strong a password is.
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "kebab-case")]
pub enum Strength {
    /// Guessed at once.
    VeryWeak,
    /// Guessed with little effort.
    Weak,
    /// Fine for most uses.
    Moderate,
    /// Hard to guess.
    Strong
}

impl Strength {
    /// Its name, for people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::VeryWeak => "very weak",
            Self::Weak => "weak",
            Self::Moderate => "moderate",
            Self::Strong => "strong"
        }
    }
}

/// What a distribution wants of passwords. One that falls short can still
/// be used, after a warning.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rules {
    /// The least characters.
    #[serde(default)]
    pub min_length: usize,
    /// The least strength.
    #[serde(default = "moderate")]
    pub min_strength: Strength
}

/// [`Strength::Moderate`], as a serde default.
fn moderate() -> Strength {
    Strength::Moderate
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            min_length: 0,
            min_strength: moderate()
        }
    }
}

impl Rules {
    /// What to say about `password` for the account `account` before taking
    /// it; `None` when it meets the rules.
    #[must_use]
    pub fn warning(
        &self,
        password: &str,
        account: Option<&str>
    ) -> Option<String> {
        let level = strength(password, account);
        if password.chars().count() < self.min_length {
            Some(format!(
                "This password is shorter than the {} characters recommended.",
                self.min_length
            ))
        } else if level <= Strength::Weak && level < self.min_strength {
            Some(format!(
                "This password is {}: it is short, common or easy to guess.",
                level.label()
            ))
        } else if level < self.min_strength {
            Some(format!(
                "This password is {}, and a {} one is recommended.",
                level.label(),
                self.min_strength.label()
            ))
        } else {
            None
        }
    }
}

/// Passwords tried first by anyone guessing.
const COMMON: &[&str] = &[
    "password",
    "passw0rd",
    "123456",
    "12345678",
    "123456789",
    "1234567890",
    "qwerty",
    "qwertyuiop",
    "letmein",
    "welcome",
    "admin",
    "root",
    "toor",
    "changeme",
    "iloveyou",
    "monkey",
    "dragon",
    "abc123",
    "111111",
    "000000",
    "linux",
    "parlex",
    "zoios"
];

/// How strong `password` is for the account `account` (its own name is a
/// very weak password).
#[must_use]
pub fn strength(password: &str, account: Option<&str>) -> Strength {
    let lower = password.to_lowercase();
    if password.is_empty()
        || COMMON.contains(&lower.as_str())
        || account.is_some_and(|a| lower.contains(&a.to_lowercase()))
    {
        return Strength::VeryWeak;
    }
    let mut pool = 0u32;
    if password.chars().any(|c| c.is_ascii_lowercase()) {
        pool += 26;
    }
    if password.chars().any(|c| c.is_ascii_uppercase()) {
        pool += 26;
    }
    if password.chars().any(|c| c.is_ascii_digit()) {
        pool += 10;
    }
    if password
        .chars()
        .any(|c| c.is_ascii_punctuation() || c == ' ')
    {
        pool += 33;
    }
    if !password.is_ascii() {
        pool += 100;
    }
    let mut distinct: Vec<char> = password.chars().collect();
    distinct.sort_unstable();
    distinct.dedup();
    // Repeating characters adds little: count each at most twice.
    let length = password.chars().count().min(distinct.len() * 2);
    #[allow(clippy::cast_precision_loss)]
    let bits = length as f64 * f64::from(pool.max(1)).log2();
    match bits {
        b if b < 28.0 => Strength::VeryWeak,
        b if b < 40.0 => Strength::Weak,
        b if b < 64.0 => Strength::Moderate,
        _ => Strength::Strong
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_grows_with_length_and_variety() {
        assert_eq!(strength("", None), Strength::VeryWeak);
        assert_eq!(strength("abc", None), Strength::VeryWeak);
        assert_eq!(strength("hunter2", None), Strength::Weak);
        assert_eq!(strength("correcthorse", None), Strength::Moderate);
        assert_eq!(strength("Tr0ub4dor&3x", None), Strength::Strong);
        assert_eq!(
            strength("correct horse battery staple", None),
            Strength::Strong
        );
    }

    #[test]
    fn known_and_repeated_passwords_are_weak() {
        assert_eq!(strength("Password", None), Strength::VeryWeak);
        assert_eq!(strength("aaaaaaaaaaaaaaaaaaaa", None), Strength::VeryWeak);
        assert_eq!(strength("zaid1990!", Some("zaid")), Strength::VeryWeak);
        let rules = Rules::default();
        assert!(rules.warning("abc", None).is_some());
        assert_eq!(rules.warning("correct horse battery", None), None);
    }

    #[test]
    fn a_distribution_s_rules_only_change_the_warning() {
        let rules = Rules {
            min_length: 12,
            min_strength: Strength::Strong
        };
        assert!(
            rules
                .warning("Xk9#pQ2!", None)
                .is_some_and(|w| w.contains("12 characters"))
        );
        assert!(
            rules
                .warning("abcdefghijkl", None)
                .is_some_and(|w| w.contains("strong one"))
        );
        assert_eq!(rules.warning("Xk9#pQ2!vB7$", None), None);
    }
}

//! How strong a password is, shown while it is typed (as archinstall and
//! Anaconda do), so a weak one is a choice rather than an accident.
//!
//! The estimate is the entropy of a random password of the same length
//! drawn from the kinds of characters used (lowercase, uppercase, digits,
//! symbols, others). Repeats count once, and a few well-known passwords and
//! the account's own name are very weak whatever their length.

/// How strong a password is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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

    /// Whether to ask before accepting it.
    #[must_use]
    pub fn is_weak(self) -> bool {
        self <= Self::Weak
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
        assert!(Strength::Weak.is_weak());
        assert!(!Strength::Moderate.is_weak());
    }
}

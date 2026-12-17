//! Encrypting a saved credentials file with a password, as archinstall
//! offers for `user_credentials.json`.
//!
//! The account passwords in it are already hashes, but the disk encryption
//! passphrase cannot be, so the whole file can be sealed: the key is
//! derived from the password with Argon2id and the JSON encrypted with
//! AES-256-GCM. A sealed file is still JSON:
//!
//! ```json
//! {"encrypted": {"kdf": "argon2id", "m_cost": 19456, "t_cost": 2,
//!   "p_cost": 1, "cipher": "aes-256-gcm", "salt": "...", "nonce": "...",
//!   "ciphertext": "..."}}
//! ```
//!
//! with the binary fields in base64. The Argon2 costs are stored, so they
//! can be raised later without breaking files sealed before.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rand::{Rng, rng};
use serde::{Deserialize, Serialize};

/// A sealed file.
#[derive(Debug, Serialize, Deserialize)]
struct Sealed {
    /// What is in it.
    encrypted: Envelope
}

/// The encrypted contents and how to decrypt them.
#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    /// The key derivation (`argon2id`).
    kdf: String,
    /// Argon2 memory cost in KiB.
    m_cost: u32,
    /// Argon2 passes.
    t_cost: u32,
    /// Argon2 lanes.
    p_cost: u32,
    /// The cipher (`aes-256-gcm`).
    cipher: String,
    /// The Argon2 salt, base64.
    salt: String,
    /// The AES-GCM nonce, base64.
    nonce: String,
    /// The encrypted text with its tag, base64.
    ciphertext: String
}

/// The key derivation sealed files use.
const KDF: &str = "argon2id";

/// The cipher sealed files use.
const CIPHER: &str = "aes-256-gcm";

/// The 32-byte key `password` and `salt` derive with these costs.
fn derive_key(
    password: &str,
    salt: &[u8],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32
) -> Result<[u8; 32]> {
    let params = Params::new(m_cost, t_cost, p_cost, Some(32))
        .map_err(|e| anyhow!("bad Argon2 parameters: {e}"))?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| anyhow!("deriving the key: {e}"))?;
    Ok(key)
}

/// `plaintext` sealed with `password`, as JSON.
///
/// # Errors
///
/// Returns an error if encryption fails.
pub fn seal(plaintext: &str, password: &str) -> Result<String> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    rng().fill_bytes(&mut salt);
    rng().fill_bytes(&mut nonce);
    let (m_cost, t_cost, p_cost) = (
        Params::DEFAULT_M_COST,
        Params::DEFAULT_T_COST,
        Params::DEFAULT_P_COST
    );
    let key = derive_key(password, &salt, m_cost, t_cost, p_cost)?;
    let cipher = Aes256Gcm::new_from_slice(&key)?;
    let nonce_value =
        Nonce::try_from(&nonce[..]).map_err(|e| anyhow!("nonce: {e}"))?;
    let ciphertext = cipher
        .encrypt(&nonce_value, plaintext.as_bytes())
        .map_err(|e| anyhow!("encrypting: {e}"))?;
    let sealed = Sealed {
        encrypted: Envelope {
            kdf: KDF.to_string(),
            m_cost,
            t_cost,
            p_cost,
            cipher: CIPHER.to_string(),
            salt: STANDARD.encode(salt),
            nonce: STANDARD.encode(nonce),
            ciphertext: STANDARD.encode(ciphertext)
        }
    };
    Ok(serde_json::to_string_pretty(&sealed)?)
}

/// Whether `text` is a sealed file.
#[must_use]
pub fn is_sealed(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| {
        v.get("encrypted").is_some_and(serde_json::Value::is_object)
    })
}

/// The text `text` (a sealed file) holds.
///
/// # Errors
///
/// Returns an error if it is not a sealed file this installer knows, or
/// `password` is wrong.
pub fn unseal(text: &str, password: &str) -> Result<String> {
    let sealed: Sealed =
        serde_json::from_str(text).context("reading the sealed file")?;
    let e = sealed.encrypted;
    if e.kdf != KDF || e.cipher != CIPHER {
        return Err(anyhow!(
            "the file is sealed with {} and {}, which this installer cannot \
             open",
            e.kdf,
            e.cipher
        ));
    }
    let decode = |field: &str, value: &str| {
        STANDARD
            .decode(value)
            .map_err(|err| anyhow!("the sealed file's {field}: {err}"))
    };
    let salt = decode("salt", &e.salt)?;
    let nonce = decode("nonce", &e.nonce)?;
    let ciphertext = decode("ciphertext", &e.ciphertext)?;
    let key = derive_key(password, &salt, e.m_cost, e.t_cost, e.p_cost)?;
    let cipher = Aes256Gcm::new_from_slice(&key)?;
    let nonce = Nonce::try_from(nonce.as_slice())
        .map_err(|err| anyhow!("the sealed file's nonce: {err}"))?;
    let plain = cipher
        .decrypt(&nonce, ciphertext.as_slice())
        .map_err(|_| anyhow!("wrong password for the credentials file"))?;
    Ok(String::from_utf8(plain)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_text_opens_with_its_password_only() {
        let text = r#"{"encryption_password": "disk secret"}"#;
        let sealed = seal(text, "hunter22").expect("seals");
        assert!(is_sealed(&sealed));
        assert!(!is_sealed(text));
        assert!(!sealed.contains("disk secret"), "{sealed}");
        assert_eq!(unseal(&sealed, "hunter22").expect("opens"), text);
        let wrong = unseal(&sealed, "hunter23").expect_err("wrong password");
        assert!(wrong.to_string().contains("wrong password"), "{wrong}");
        // Each seal is salted afresh.
        assert_ne!(seal(text, "hunter22").expect("seals"), sealed);
    }
}

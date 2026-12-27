//! The servers fwupd takes firmware from ("remotes"): where their files are,
//! and what their signatures say.
//!
//! This is what fwupd leaves to its clients, done as its own library does it.
//! The signatures themselves are checked by fwupd.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use reqwest::Url;
use serde::Deserialize;

use super::{FirmwareError, Result};

/// The most a signature file may unpack to.
const JCAT_LIMIT: u64 = 16 * 1024 * 1024;

/// The kind of a checksum with SHA-256 in a signature file.
const JCAT_SHA256: u64 = 1;

/// The flag of a text in a signature file; anything else is in Base64.
const JCAT_IS_TEXT: u64 = 1;

/// Where a remote's list of firmware comes from (`FwupdRemoteKind`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Kind {
    /// Anything else.
    #[default]
    Unknown,
    /// A server.
    Download,
    /// A file on this computer.
    Local,
    /// A folder on this computer.
    Directory
}

/// A place fwupd takes firmware from.
#[derive(Debug, Clone, Default)]
pub(super) struct Remote {
    /// What fwupd calls it.
    pub(super) id: String,
    /// Its name.
    pub(super) title: String,
    /// What it is.
    pub(super) kind: Kind,
    /// Whether it is used.
    pub(super) enabled: bool,
    /// Whether it only answers to a user it knows.
    pub(super) needs_login: bool,
    /// Where its list of firmware is.
    pub(super) uri: String,
    /// Where its firmware is, if not where the list says.
    pub(super) firmware_uri: Option<String>,
    /// Where fwupd keeps its list.
    pub(super) cache: String,
    /// The checksum of the signature of the list fwupd has.
    pub(super) checksum: Option<String>,
    /// The user to log in as.
    pub(super) username: Option<String>,
    /// The user's password.
    pub(super) password: Option<String>,
    /// When fwupd's list is from, in seconds since 1970; the largest number
    /// without one.
    pub(super) modified: u64,
    /// After how many seconds it is old.
    pub(super) interval: u64
}

impl Remote {
    /// Whether its list has to be fetched again at the time `now`.
    pub(super) fn is_old(&self, now: u64) -> bool {
        self.enabled
            && self.kind == Kind::Download
            && (!self.needs_login || self.has_login())
            && now
                .checked_sub(self.modified)
                .is_none_or(|age| age > self.interval)
    }

    /// Whether there is a user to log in as.
    fn has_login(&self) -> bool {
        self.username.is_some() || self.password.is_some()
    }

    /// `address` with the user, at the server's place for users.
    fn with_login(&self, address: &str) -> Result<Url> {
        let mut address = address.to_string();
        if self.has_login() && !address.ends_with("/auth") {
            address = format!("{}/auth", address.trim_end_matches('/'));
        }
        let mut url = web(&address)?;
        let unusable = |()| strange(&address);
        if let Some(name) = &self.username {
            url.set_username(name).map_err(unusable)?;
        }
        if let Some(password) = &self.password {
            url.set_password(Some(password)).map_err(unusable)?;
        }
        Ok(url)
    }

    /// Where the signature of its list is.
    pub(super) fn signature_url(&self) -> Result<Url> {
        self.with_login(&format!("{}.jcat", self.uri))
    }

    /// Where its list named `name` is: next to the one it names itself.
    pub(super) fn list_url(&self, name: &str) -> Result<Url> {
        let folder = self.uri.rsplit_once('/').map_or("", |(folder, _)| folder);
        self.with_login(&format!("{folder}/{name}"))
    }

    /// Where the firmware its list says is at `location` can be downloaded.
    pub(super) fn firmware_url(&self, location: &str) -> Result<Url> {
        let place = match &self.firmware_uri {
            Some(folder) => {
                let url = web(location)?;
                let name = last_part(url.path());
                format!("{}/{name}", folder.trim_end_matches('/'))
            }
            None => location.to_string()
        };
        self.with_login(&place)
    }

    /// The file on this computer that is the firmware at `location`, if this
    /// remote is not a server.
    pub(super) fn local_file(&self, location: &str) -> Option<PathBuf> {
        match self.kind {
            Kind::Local if web(location).is_err() => {
                Some(Path::new(&self.cache).parent()?.join(location))
            }
            Kind::Directory => {
                location.strip_prefix("file://").map(PathBuf::from)
            }
            _ => None
        }
    }
}

/// The error of an address that is none.
fn strange(address: &str) -> FirmwareError {
    FirmwareError::Failed(format!(
        "fwupd names an address that cannot be used: {address}"
    ))
}

/// `address`, if it is one of the web.
pub(super) fn web(address: &str) -> Result<Url> {
    Url::parse(address)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| strange(address))
}

/// What is after the last slash of `path`.
fn last_part(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

/// A signature file, as far as it is read here.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Jcat {
    /// The files it is about.
    #[serde(default)]
    items: Vec<JcatItem>
}

/// A file a signature file is about.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JcatItem {
    /// Its name.
    id: String,
    /// Other names of it.
    #[serde(default)]
    alias_ids: Vec<String>,
    /// Its signatures and checksums.
    #[serde(default)]
    blobs: Vec<JcatBlob>
}

/// A signature or checksum.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct JcatBlob {
    /// What it is.
    kind: u64,
    /// How it is written.
    flags: u64,
    /// Itself.
    data: String
}

/// The list a signature is for.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Signed {
    /// The name of its file.
    pub(super) name: String,
    /// Its checksum, if the signature file has it.
    pub(super) checksum: Option<String>
}

/// What the signature file `data` says about the list at `uri`, which may
/// have another name by now.
pub(super) fn read_signature(data: &[u8], uri: &str) -> Result<Signed> {
    let failed = |e: &dyn std::fmt::Display| {
        FirmwareError::Failed(format!("the signature of {uri} is broken: {e}"))
    };
    let mut text = String::new();
    flate2::read::GzDecoder::new(data)
        .take(JCAT_LIMIT)
        .read_to_string(&mut text)
        .map_err(|e| failed(&e))?;
    let jcat: Jcat = serde_json::from_str(&text).map_err(|e| failed(&e))?;
    let wanted = last_part(uri);
    let item = jcat
        .items
        .iter()
        .find(|item| item.id == wanted)
        .or_else(|| {
            jcat.items
                .iter()
                .find(|item| item.alias_ids.iter().any(|id| id == wanted))
        })
        .or(match jcat.items.as_slice() {
            [only] => Some(only),
            _ => None
        })
        .ok_or_else(|| failed(&"it is for other files"))?;
    Ok(Signed {
        name: last_part(&item.id).to_string(),
        checksum: item
            .blobs
            .iter()
            .find(|blob| {
                blob.kind == JCAT_SHA256 && blob.flags & JCAT_IS_TEXT != 0
            })
            .map(|blob| blob.data.trim().to_lowercase())
    })
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Write as _;

    use super::*;

    /// A signature file with the text `json`.
    pub(in crate::firmware) fn jcat(json: &str) -> Vec<u8> {
        let mut file = flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default()
        );
        file.write_all(json.as_bytes()).expect("packed");
        file.finish().expect("packed")
    }

    /// The LVFS, as fwupd describes it.
    fn lvfs() -> Remote {
        Remote {
            id: "lvfs".to_string(),
            kind: Kind::Download,
            enabled: true,
            uri: "https://cdn.fwupd.org/downloads/firmware.xml.zst".to_string(),
            firmware_uri: Some("https://fwupd.org/downloads".to_string()),
            modified: 1_000_000,
            interval: 86_400,
            ..Remote::default()
        }
    }

    #[test]
    fn addresses_are_made_as_fwupd_does() {
        let mut remote = lvfs();
        let file = "https://elsewhere.example/a/b/bios.cab";
        let url = |url: Result<Url>| url.expect("an address").to_string();
        assert_eq!(
            url(remote.signature_url()),
            "https://cdn.fwupd.org/downloads/firmware.xml.zst.jcat"
        );
        assert_eq!(
            url(remote.list_url("firmware-1.xml.zst")),
            "https://cdn.fwupd.org/downloads/firmware-1.xml.zst"
        );
        assert_eq!(
            url(remote.firmware_url(file)),
            "https://fwupd.org/downloads/bios.cab"
        );
        remote.username = Some("me@example.org".to_string());
        remote.password = Some("a b".to_string());
        assert_eq!(
            url(remote.firmware_url(file)),
            "https://me%40example.org:a%20b@fwupd.org/downloads/bios.cab/auth"
        );
        remote = Remote {
            firmware_uri: None,
            ..lvfs()
        };
        assert_eq!(url(remote.firmware_url(file)), file);
        assert!(remote.firmware_url("ipfs://bafy").is_err());
    }

    #[test]
    fn firmware_on_this_computer_is_not_downloaded() {
        let mut remote = Remote {
            cache: "/usr/share/fwupd/remotes.d/vendor/firmware.xml".to_string(),
            kind: Kind::Local,
            ..Remote::default()
        };
        assert_eq!(
            remote.local_file("bios.cab"),
            Some("/usr/share/fwupd/remotes.d/vendor/bios.cab".into())
        );
        assert_eq!(remote.local_file("https://a.example/bios.cab"), None);
        remote.kind = Kind::Directory;
        assert_eq!(
            remote.local_file("file:///srv/bios.cab"),
            Some("/srv/bios.cab".into())
        );
        assert_eq!(lvfs().local_file("file:///srv/bios.cab"), None);
    }

    #[test]
    fn only_old_lists_of_servers_in_use_are_fetched() {
        let remote = lvfs();
        assert!(!remote.is_old(1_086_400));
        assert!(remote.is_old(1_086_401));
        // A list from the future, or none at all.
        assert!(remote.is_old(999_999));
        let never = Remote {
            modified: u64::MAX,
            ..lvfs()
        };
        assert!(never.is_old(1_000_000));
        for remote in [
            Remote {
                enabled: false,
                ..never.clone()
            },
            Remote {
                kind: Kind::Directory,
                ..never.clone()
            },
            Remote {
                needs_login: true,
                ..never
            }
        ] {
            assert!(!remote.is_old(1_000_000), "{remote:?}");
        }
    }

    #[test]
    fn a_signature_names_the_list_and_its_checksum() {
        let uri = "https://cdn.fwupd.org/downloads/firmware.xml.zst";
        let file = jcat(
            r#"{"JcatVersionMajor":0,"JcatVersionMinor":1,"Items":[
            {"Id":"other.xml","Blobs":[]},
            {"Id":"firmware-07.xml.zst","AliasIds":["firmware.xml.zst"],
             "Blobs":[{"Kind":2,"Flags":1,"Data":"-----BEGIN"},
                      {"Kind":1,"Flags":1,"Data":"ABCD"}]}]}"#
        );
        assert_eq!(
            read_signature(&file, uri).expect("read"),
            Signed {
                name: "firmware-07.xml.zst".to_string(),
                checksum: Some("abcd".to_string())
            }
        );
        // Never a path out of the server's folder.
        let file = jcat(r#"{"Items":[{"Id":"../../evil.xml"}]}"#);
        assert_eq!(read_signature(&file, uri).expect("read").name, "evil.xml");
        for broken in [jcat(r#"{"Items":[]}"#), jcat("{"), b"text".to_vec()] {
            assert!(read_signature(&broken, uri).is_err());
        }
    }
}

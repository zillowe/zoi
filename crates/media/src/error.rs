//! What can go wrong before a drive is written.

/// Why a release or an image is not there to be written.
///
/// The text is for logs and details; the program has its own words for each.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The user stopped it.
    #[error("it was stopped")]
    Cancelled,
    /// The server does not answer, or not with what was asked for.
    #[error("cannot reach {host}: {detail}")]
    Unreachable {
        /// The server's name.
        host: String,
        /// Why.
        detail: String
    },
    /// A signature is there and wrong. Nothing gets past this.
    #[error("the signature of {file} is wrong: {detail}")]
    WrongSignature {
        /// The signed file.
        file: String,
        /// Why.
        detail: String
    },
    /// A signed file is not what it should be: of another release, or
    /// unreadable.
    #[error("{file} is not right: {detail}")]
    WrongContent {
        /// The file.
        file: String,
        /// Why.
        detail: String
    },
    /// The distribution has no release that can be offered.
    #[error("there is no release to offer")]
    NothingOffered,
    /// The image is not what the signed list says. It was deleted.
    #[error("the checksum of {file} is wrong")]
    WrongChecksum {
        /// The image.
        file: String
    },
    /// The disk is too full for the download.
    #[error("{needed} bytes are needed, and {free} are free")]
    NoSpace {
        /// The bytes needed.
        needed: u64,
        /// The bytes free.
        free: u64
    },
    /// A file on this computer cannot be read or written.
    #[error("{file}: {detail}")]
    File {
        /// The file.
        file: String,
        /// Why.
        detail: String
    },
    /// A key that is built in is not the one a distribution file names.
    #[error("the key {0} is not built into this program")]
    MissingKey(String)
}

impl Error {
    /// The error of a file at `path`.
    pub(crate) fn file(path: &std::path::Path, error: &std::io::Error) -> Self {
        Self::File {
            file: path.display().to_string(),
            detail: error.to_string()
        }
    }
}

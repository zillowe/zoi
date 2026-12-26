//! Who signed a file: the post-quantum signature first, the classical one
//! only when the other is missing or this build cannot check it.

use zoi_core::pgp::sequoia_openpgp::Cert;
use zoi_core::pgp::{self, SignatureCheck};

use crate::Error;
use crate::distribution::{Distribution, Signature};
use crate::web::Answer;

/// Why the classical signature had to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// The release has no post-quantum signature.
    Missing,
    /// This build cannot check post-quantum signatures.
    CannotCheck
}

/// Which signature was good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedBy {
    /// The post-quantum one.
    PostQuantum,
    /// The classical one. People are told why, when there should have been
    /// another.
    Pgp(Option<Fallback>)
}

/// One of the signatures a distribution's files have, with its key.
#[derive(Debug, Clone)]
struct Signer {
    /// What its file's name has after the signed file's.
    suffix: String,
    /// The key.
    cert: Cert
}

/// The keys that a distribution's files must be signed with. They come from
/// this program, never from the user's keyring or a server.
#[derive(Debug, Clone)]
pub struct Trust {
    /// The post-quantum one.
    post_quantum: Option<Signer>,
    /// The classical one.
    pgp: Signer
}

impl Trust {
    /// The keys of `distribution`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MissingKey`] if one is not built in, or has another
    /// fingerprint than the distribution says.
    pub fn of(distribution: &Distribution) -> Result<Self, Error> {
        let signer = |signature: &Signature| {
            pgp::builtin_cert(&signature.key)
                .ok()
                .filter(|cert| {
                    cert.fingerprint().to_hex() == signature.fingerprint
                })
                .map(|cert| Signer {
                    suffix: signature.suffix.clone(),
                    cert
                })
                .ok_or_else(|| Error::MissingKey(signature.key.clone()))
        };
        Ok(Self {
            post_quantum: distribution
                .signatures
                .post_quantum
                .as_ref()
                .map(signer)
                .transpose()?,
            pgp: signer(&distribution.signatures.pgp)?
        })
    }

    /// Other keys than those built in, for tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn in_tests(post_quantum: Option<Cert>, pgp: Cert) -> Self {
        Self {
            post_quantum: post_quantum.map(|cert| Signer {
                suffix: ".sig.pq".to_string(),
                cert
            }),
            pgp: Signer {
                suffix: ".asc".to_string(),
                cert: pgp
            }
        }
    }

    /// Checks who signed `data`, which is called `file`. `fetch` gets the
    /// signature with a name.
    ///
    /// A signature that is there and wrong ends it, whatever the other one
    /// says.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongSignature`] if a signature is wrong, or none is
    /// there, and the errors of `fetch`.
    pub(crate) fn check(
        &self,
        file: &str,
        data: &[u8],
        fetch: impl Fn(&str) -> Result<Answer, Error>
    ) -> Result<SignedBy, Error> {
        let wrong = |detail: String| Error::WrongSignature {
            file: file.to_string(),
            detail
        };
        let check = |signer: &Signer, post_quantum: bool| {
            let name = format!("{file}{}", signer.suffix);
            Ok(match fetch(&name)? {
                Answer::Missing => None,
                Answer::Found(signature) => Some(pgp::check_detached(
                    data,
                    &signature,
                    &signer.cert,
                    post_quantum
                ))
            })
        };

        let fallback = match &self.post_quantum {
            None => None,
            Some(signer) => match check(signer, true)? {
                Some(SignatureCheck::Good) => {
                    return Ok(SignedBy::PostQuantum);
                }
                Some(SignatureCheck::Wrong(why)) => {
                    return Err(wrong(format!("post-quantum: {why}")));
                }
                Some(SignatureCheck::CannotCheck(_)) => {
                    Some(Fallback::CannotCheck)
                }
                None => Some(Fallback::Missing)
            }
        };
        match check(&self.pgp, false)? {
            Some(SignatureCheck::Good) => Ok(SignedBy::Pgp(fallback)),
            Some(SignatureCheck::Wrong(why)) => {
                Err(wrong(format!("PGP: {why}")))
            }
            Some(SignatureCheck::CannotCheck(algorithm)) => Err(wrong(
                format!("PGP: this program cannot check {algorithm}")
            )),
            None => Err(wrong("there is no signature".to_string()))
        }
    }
}

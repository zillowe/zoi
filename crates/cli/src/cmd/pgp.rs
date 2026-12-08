//! PGP key management commands for the Zoi CLI.
//!
//! These commands allow users to manage PGP keys used for verifying package
//! signatures, ensuring the authenticity and integrity of installed software.

use std::path::Path;

use anyhow::{Result, anyhow};
use clap::{ArgGroup, Parser, Subcommand};

use crate::pkg;

/// The root PGP management command.
#[derive(Parser, Debug)]
#[command(long_about = "Manages PGP keys for package signature verification.")]
pub struct PgpCommand {
    /// The specific PGP subcommand to execute.
    #[command(subcommand)]
    pub command: PgpCommands
}

/// Available PGP subcommands.
#[derive(Subcommand, Debug)]
pub enum PgpCommands {
    /// Add a PGP key from a file, URL, or a keyserver
    Add(AddKey),
    /// Remove a PGP key
    #[command(alias = "rm")]
    Remove(RemoveKey),
    /// List all imported PGP keys
    #[command(alias = "ls")]
    List,
    /// Search for a PGP key by user ID or fingerprint
    Search(SearchKey),
    /// Show the public key of a stored PGP key
    Show(ShowKey),
    /// Verify a file's detached signature
    Verify(VerifySig),
    /// Generate a post-quantum (ML-DSA-87+Ed448) signing key
    Generate(GenerateKey),
    /// Sign a file with one or more secret keys (detached signature)
    Sign(SignFile)
}

/// Arguments for the add-key command.
#[derive(Parser, Debug)]
#[command(group(
    ArgGroup::new("source")
        .required(true)
        .args(["path", "fingerprint", "url"]),
))]
pub struct AddKey {
    /// Path to the PGP key file (.asc)
    #[arg(long)]
    pub path: Option<String>,

    /// Fingerprint of the PGP key to fetch from keys.openpgp.org
    #[arg(long)]
    pub fingerprint: Option<String>,

    /// URL of the PGP key to import
    #[arg(long)]
    pub url: Option<String>,

    /// Name to associate with the key (defaults to filename if adding from
    /// path/url)
    #[arg(long)]
    pub name: Option<String>
}

/// Arguments for the remove-key command.
#[derive(Parser, Debug)]
#[command(group(
    ArgGroup::new("key_id")
        .required(true)
        .args(["name", "fingerprint"]),
))]
pub struct RemoveKey {
    /// Name of the key to remove
    pub name: Option<String>,

    /// Fingerprint of the key to remove
    #[arg(long)]
    pub fingerprint: Option<String>
}

/// Arguments for the search-key command.
#[derive(Parser, Debug)]
pub struct SearchKey {
    /// The user ID (name, email) or fingerprint to search for
    #[arg(required = true)]
    pub term: String
}

/// Arguments for the show-key command.
#[derive(Parser, Debug)]
pub struct ShowKey {
    /// The name of the key to show
    #[arg(required = true)]
    pub name: String
}

/// Arguments for the verify-signature command.
#[derive(Parser, Debug)]
pub struct VerifySig {
    /// Path to the file to verify
    #[arg(long)]
    pub file: String,

    /// Path to the detached signature file
    #[arg(long)]
    pub sig: String,

    /// Name of the key in the local store to use for verification
    #[arg(long)]
    pub key: String
}

/// Arguments for the generate-key command.
#[derive(Parser, Debug)]
pub struct GenerateKey {
    /// User ID of the key, e.g. "Zoidberg Signing <signing@example.org>"
    #[arg(required = true)]
    pub userid: String,

    /// Directory to write the key files to
    #[arg(long, default_value = ".")]
    pub output: String,

    /// Base name of the key files (defaults to "zoi-signing")
    #[arg(long, default_value = "zoi-signing")]
    pub name: String,

    /// Leave the secret key unencrypted instead of protecting it with the
    /// passphrase in `ZOI_SIGNING_PASSWORD`
    #[arg(long)]
    pub no_passphrase: bool
}

/// Arguments for the sign command.
#[derive(Parser, Debug)]
pub struct SignFile {
    /// Path to the file to sign (`-`: standard input)
    #[arg(long)]
    pub file: String,

    /// Secret key file(s) to sign with, comma-separated (or env:VAR); add
    /// `#VAR` to a key whose passphrase is in VAR instead of
    /// `ZOI_SIGNING_PASSWORD`
    #[arg(long)]
    pub key: String,

    /// Where to write the detached signature (defaults to <FILE>.sig; `-`:
    /// standard output, the default when signing standard input)
    #[arg(long, short = 'o')]
    pub output: Option<String>,

    /// Write an ASCII-armored signature (as Git stores commit signatures)
    /// instead of a binary one
    #[arg(long, short = 'a')]
    pub armor: bool
}

/// Run the PGP management command.
///
/// # Errors
///
/// Returns an error if the PGP operation (key generation, signing, etc.) fails.
pub fn run(args: PgpCommand) -> Result<()> {
    match args.command {
        PgpCommands::Add(add_args) => {
            if let Some(path) = add_args.path {
                pkg::pgp::add_key_from_path(
                    &path,
                    add_args.name.as_deref(),
                    false
                )?;
            } else if let Some(fingerprint) = add_args.fingerprint {
                if let Some(name) = add_args.name {
                    pkg::pgp::add_key_from_fingerprint(
                        &fingerprint,
                        &name,
                        false
                    )?;
                } else {
                    return Err(anyhow!(
                        "A name must be provided when adding a key by \
                         fingerprint."
                    ));
                }
            } else if let Some(url) = add_args.url {
                let name = if let Some(n) = add_args.name {
                    n
                } else {
                    Path::new(&url)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .ok_or(anyhow!("Could not derive name from URL"))?
                        .to_string()
                };
                pkg::pgp::add_key_from_url(&url, &name, false)?;
            }
        }
        PgpCommands::Remove(remove_args) => {
            if let Some(name) = remove_args.name {
                pkg::pgp::remove_key_by_name(&name)?;
            } else if let Some(fingerprint) = remove_args.fingerprint {
                pkg::pgp::remove_key_by_fingerprint(&fingerprint)?;
            }
        }
        PgpCommands::List => {
            pkg::pgp::list_keys()?;
        }
        PgpCommands::Search(search_args) => {
            pkg::pgp::search_keys(&search_args.term)?;
        }
        PgpCommands::Show(show_args) => {
            pkg::pgp::show_key(&show_args.name)?;
        }
        PgpCommands::Verify(verify_args) => {
            pkg::pgp::cli_verify_signature(
                &verify_args.file,
                &verify_args.sig,
                &verify_args.key
            )?;
        }
        PgpCommands::Generate(generate_args) => {
            generate_key(&generate_args)?;
        }
        PgpCommands::Sign(sign_args) => sign_file(&sign_args)?
    }
    Ok(())
}

/// Signs a file, or standard input, for `zoi pgp sign`. A signature written
/// to standard output is all that is printed there, so programs (Git's
/// `gpg.program`) can read it.
fn sign_file(args: &SignFile) -> Result<()> {
    use std::io::Write as _;

    let output = args.output.clone().unwrap_or_else(|| {
        if args.file == "-" {
            "-".to_string()
        } else {
            format!("{}.sig", args.file)
        }
    });
    let mut input: Box<dyn std::io::Read> = if args.file == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(&args.file).map_err(|e| {
            anyhow::anyhow!("Failed to open '{}' for signing: {e}", args.file)
        })?)
    };
    let signature = pkg::pgp::sign_reader(
        &mut input,
        &args.key,
        pkg::pgp::signing_password().as_deref(),
        args.armor
    )?;
    if output == "-" {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&signature)?;
        stdout.flush()?;
    } else {
        std::fs::write(&output, signature).map_err(|e| {
            anyhow::anyhow!("Failed to write signature '{output}': {e}")
        })?;
        println!("Signed {} -> {output}", args.file);
    }
    Ok(())
}

/// Generates a post-quantum signing key and writes its secret key, public
/// key and revocation signature next to each other.
fn generate_key(args: &GenerateKey) -> Result<()> {
    let password = if args.no_passphrase {
        None
    } else {
        Some(std::env::var(pkg::pgp::SIGNING_PASSWORD_ENV).map_err(|_| {
            anyhow!(
                "Set {} to the passphrase that should protect the secret key, \
                 or pass --no-passphrase.",
                pkg::pgp::SIGNING_PASSWORD_ENV
            )
        })?)
    };

    let dir = Path::new(&args.output);
    std::fs::create_dir_all(dir)?;
    let secret_path = dir.join(format!("{}.secret.asc", args.name));
    let public_path = dir.join(format!("{}.asc", args.name));
    let revocation_path = dir.join(format!("{}.rev.asc", args.name));
    for path in [&secret_path, &public_path, &revocation_path] {
        if path.exists() {
            return Err(anyhow!(
                "{} already exists; not overwriting it.",
                path.display()
            ));
        }
    }

    println!("Generating an ML-DSA-87+Ed448 key (v6, RFC 9980)...");
    let key =
        pkg::pgp::generate_post_quantum_key(&args.userid, password.as_deref())?;

    write_private(&secret_path, &key.secret_key)?;
    std::fs::write(&public_path, &key.public_key)?;
    write_private(&revocation_path, &key.revocation)?;

    println!("Fingerprint: {}", key.fingerprint);
    println!("Secret key:  {}", secret_path.display());
    println!("Public key:  {}", public_path.display());
    println!("Revocation:  {}", revocation_path.display());
    println!(
        "Keep the secret key and the revocation signature private. Sign with \
         `--sign {}` (several keys can be given, separated by commas).",
        secret_path.display()
    );
    Ok(())
}

/// Writes `contents` to a new file that only its owner can read.
fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    Ok(())
}

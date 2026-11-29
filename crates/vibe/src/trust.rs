//! The certificate authorities the program trusts for the HTTPS connections
//! it makes itself (blackbox/CONTRACT.md, "The tool reaches an installation
//! over HTTPS: A company's own certificate authority"): the public ones
//! built into it (webpki-roots) and those of the PEM file `VIBE_CA_FILE`
//! names, beside them.
//!
//! [`client_config`] is the one place the trust store is built, for all
//! three that use it: the tool to the installation
//! (crate::tool::client), the platform to the identity provider
//! (crate::oidc::http), the local run's download of Postgres. It is built
//! once in a process, the first time it is asked for, and kept: `vibe serve`
//! and `vibe setup` ask for it at start, so a file that cannot be used is a
//! start-up failure and a changed file counts from the next start.
//!
//! **Bounds.** The file is opened, looked at (a regular file, at most
//! [`MAX_FILE_BYTES`]) and read through a `take` of one byte more than the
//! bound, so no more than that is ever read. Only `CERTIFICATE` sections
//! are taken from it; a private key in it is skipped, never read as a key.
//!
//! The file is not a secret: its path may be in a message.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls::{CertificateError, ClientConfig, RootCertStore};

/// The variable that names the file.
pub const VARIABLE: &str = "VIBE_CA_FILE";

/// The largest file taken.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// What was built, once in a process.
static BUILT: OnceLock<Result<Arc<ClientConfig>, ConfigError>> = OnceLock::new();

/// Why the trust store could not be built: a message for a person that names
/// `VIBE_CA_FILE` and the path.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file `VIBE_CA_FILE` names cannot be used; the whole sentence.
    #[error("{0}")]
    CaFile(String),
    /// TLS itself cannot be set up.
    #[error("TLS cannot be set up ({0})")]
    Tls(rustls::Error),
}

// TRANSITIONAL: `main.rs` still has a `String` for its error and uses `?` on
// `client_config`; this goes when `main.rs` is retyped.
impl From<ConfigError> for String {
    fn from(error: ConfigError) -> Self {
        error.to_string()
    }
}

/// What is wrong with the file, as the words that complete "which ...".
#[derive(Debug, thiserror::Error)]
enum FileProblem {
    #[error("is not there")]
    NotThere,
    #[error("cannot be read ({0})")]
    Unreadable(std::io::Error),
    #[error("is not a file")]
    NotAFile,
    #[error("is larger than 1 MiB")]
    TooLarge,
    #[error("is not PEM that can be read ({0})")]
    NotPem(rustls::pki_types::pem::Error),
    #[error("holds no certificate (a PEM section BEGIN CERTIFICATE)")]
    NoCertificate,
    #[error("holds a certificate that cannot be used ({0})")]
    Unusable(rustls::Error),
}

impl FileProblem {
    /// The whole sentence for the file at `path`.
    fn at(&self, path: &Path) -> ConfigError {
        ConfigError::CaFile(format!(
            "{VARIABLE} names {}, which {self}: name a file of certificates in PEM form (at most 1 MiB), or unset {VARIABLE}",
            path.display()
        ))
    }
}

/// The TLS client configuration of every HTTPS connection the program
/// makes: ring, TLS 1.2 or later, the built-in authorities and those of
/// `VIBE_CA_FILE`. The error is a message for a person that names
/// `VIBE_CA_FILE` and the path.
pub fn client_config() -> Result<Arc<ClientConfig>, ConfigError> {
    match BUILT.get_or_init(build) {
        Ok(config) => Ok(Arc::clone(config)),
        Err(error) => Err(error.clone()),
    }
}

fn build() -> Result<Arc<ClientConfig>, ConfigError> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = std::env::var_os(VARIABLE).filter(|v| !v.is_empty()) {
        let path = Path::new(&path);
        for certificate in read_certificates(path).map_err(|what| what.at(path))? {
            roots
                .add(certificate)
                .map_err(|e| FileProblem::Unusable(e).at(path))?;
        }
    }
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(ConfigError::Tls)?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(Arc::new(config))
}

/// The certificates of the file at `path`; what is wrong with it otherwise.
fn read_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, FileProblem> {
    let file = File::open(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => FileProblem::NotThere,
        _ => FileProblem::Unreadable(e),
    })?;
    let meta = file.metadata().map_err(FileProblem::Unreadable)?;
    if !meta.is_file() {
        return Err(FileProblem::NotAFile);
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(FileProblem::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(FileProblem::Unreadable)?;
    if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_FILE_BYTES) {
        return Err(FileProblem::TooLarge);
    }
    let mut certificates = Vec::new();
    for section in CertificateDer::pem_slice_iter(&bytes) {
        let certificate = section.map_err(FileProblem::NotPem)?;
        certificates.push(certificate);
    }
    if certificates.is_empty() {
        return Err(FileProblem::NoCertificate);
    }
    Ok(certificates)
}

/// Why a server's certificate was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// It is not for the name asked for.
    #[error("the certificate is not for the name asked for")]
    OtherName,
    /// Its authority is none the program trusts.
    #[error("the certificate's authority is none the program trusts")]
    UnknownAuthority,
    /// Its time is over.
    #[error("the certificate's time is over")]
    Expired,
    /// Its time has not begun.
    #[error("the certificate's time has not begun")]
    NotValidYet,
    /// Anything else about the certificate.
    #[error("the certificate was not taken")]
    Other,
}

/// What a failed TLS handshake (`error`, as tokio-rustls gives it) says of
/// the server's certificate, read from rustls's own error by its type:
/// `None` when the handshake failed for another reason.
pub fn refusal(error: &std::io::Error) -> Option<Refusal> {
    let tls = error.get_ref()?.downcast_ref::<rustls::Error>()?;
    let rustls::Error::InvalidCertificate(certificate) = tls else {
        return None;
    };
    Some(match certificate {
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            Refusal::OtherName
        }
        CertificateError::UnknownIssuer => Refusal::UnknownAuthority,
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => Refusal::Expired,
        CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
            Refusal::NotValidYet
        }
        _ => Refusal::Other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // The sentences are the literals of the code before `ConfigError` existed.
    #[test]
    fn the_sentences_about_the_file_are_the_old_ones() {
        let at = |what: FileProblem| match what.at(Path::new("/x/ca.pem")) {
            ConfigError::CaFile(text) => text,
            ConfigError::Tls(_) => String::new(),
        };
        let tail =
            ": name a file of certificates in PEM form (at most 1 MiB), or unset VIBE_CA_FILE";
        assert_eq!(
            at(FileProblem::NotThere),
            format!("VIBE_CA_FILE names /x/ca.pem, which is not there{tail}")
        );
        assert_eq!(
            at(FileProblem::NotAFile),
            format!("VIBE_CA_FILE names /x/ca.pem, which is not a file{tail}")
        );
        assert_eq!(
            at(FileProblem::TooLarge),
            format!("VIBE_CA_FILE names /x/ca.pem, which is larger than 1 MiB{tail}")
        );
        assert_eq!(
            at(FileProblem::NoCertificate),
            format!(
                "VIBE_CA_FILE names /x/ca.pem, which holds no certificate (a PEM section BEGIN CERTIFICATE){tail}"
            )
        );
        assert_eq!(
            at(FileProblem::Unreadable(std::io::Error::other("boom"))),
            format!("VIBE_CA_FILE names /x/ca.pem, which cannot be read (boom){tail}")
        );
        assert_eq!(
            at(FileProblem::Unusable(rustls::Error::HandshakeNotComplete)),
            format!(
                "VIBE_CA_FILE names /x/ca.pem, which holds a certificate that cannot be used ({}){tail}",
                rustls::Error::HandshakeNotComplete
            )
        );
    }

    #[test]
    fn a_missing_file_and_a_folder_read_as_before() {
        let missing = read_certificates(Path::new("/nonexistent-vibe-ca-file.pem"));
        assert_eq!(
            missing.err().map(|e| e.to_string()).as_deref(),
            Some("is not there")
        );
        let folder = read_certificates(Path::new(env!("CARGO_MANIFEST_DIR")));
        assert_eq!(
            folder.err().map(|e| e.to_string()).as_deref(),
            Some("is not a file")
        );
    }

    #[test]
    fn tls_setup_and_the_shim_say_the_same_words() {
        let error = ConfigError::Tls(rustls::Error::HandshakeNotComplete);
        assert_eq!(
            error.to_string(),
            format!(
                "TLS cannot be set up ({})",
                rustls::Error::HandshakeNotComplete
            )
        );
        assert_eq!(String::from(error.clone()), error.to_string());
    }
}

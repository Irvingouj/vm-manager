//! The program serves TLS itself (blackbox/CONTRACT.md, "The program serves
//! TLS itself"): with the wildcard certificate and the key the Platform
//! administrator supplies in the files `VIBE_TLS_CERT_FILE` and
//! `VIBE_TLS_KEY_FILE` name, `vibe serve` serves HTTPS only on its
//! listening address.
//!
//! - [`Files::from_environment`] reads the two variables: both or neither.
//! - [`load`] reads the two files and checks them (the checks at start): a
//!   [`Loaded`] pair, or the words of what is wrong, naming the variable and
//!   the path.
//! - [`InUse`] holds the pair new connections are given; it is the server
//!   configuration's certificate resolver. [`server_config`] builds that
//!   configuration once: TLS 1.3 and 1.2, ALPN `http/1.1` alone, no client
//!   certificate.
//! - [`watch`] looks at the two files every [`LOOK_EVERY`] and puts a
//!   changed pair that passes in use; one that does not is logged once.
//!
//! **The key.** It is read into a [`KeyBytes`] (a [`Hidden`]: no `Display`, a
//! `Debug` that shows nothing, overwritten when dropped), decoded by rustls's PEM reader and handed to
//! rustls's ring provider, which keeps it as a signing key inside a
//! `CertifiedKey`; no type of this module that holds it prints. No message
//! made here holds a byte of the key's file: a PEM error of that file is
//! never formatted, only said in words of our own.
//!
//! **Bounds.** Each file is opened, looked at (a regular file, at most
//! [`MAX_FILE_BYTES`]) and read through a `take` of one byte more than the
//! bound. The watcher reads them on tokio's blocking pool, one read at a
//! time, waited for at most [`READ_LIMIT`] (a read still running then is
//! waited for at the next look; no second one is started beside it).

use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::{PemObject, SectionKind};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use sha2::{Digest, Sha256};
use tokio::task::JoinSet;
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate, X509Error};
use zeroize::Zeroizing;

use crate::calendar::{Seconds, Timestamp};
use crate::hidden::Hidden;
use crate::log;

/// The variable that names the certificate file.
pub const CERT_VARIABLE: &str = crate::config::Variable::TlsCertFile.name();

/// The variable that names the key file.
pub const KEY_VARIABLE: &str = crate::config::Variable::TlsKeyFile.name();

/// The largest file taken, of either.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The most certificates the certificate file may hold: the installation's
/// and its chain.
pub const MAX_CERTIFICATES: usize = 10;

/// How often the two files are looked at.
pub const LOOK_EVERY: Duration = Duration::from_secs(5);

/// The longest a handshake may take, from the connection's accept.
pub const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);

/// The longest the watcher waits for one read of the two files.
pub const READ_LIMIT: Duration = Duration::from_secs(5);

/// The most of the certificate's names a message lists.
const NAMES_LISTED: usize = 10;

/// The two files' paths, as the two variables name them.
#[derive(Clone, Debug)]
pub struct Files {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// Why the certificate and its key cannot be served: the words of a
/// start-up failure, or of a `tls-certificate-refused` record. Never a byte
/// of either file.
#[derive(Debug, thiserror::Error)]
pub enum Problem {
    /// One of the two variables is set and the other is not.
    #[error(
        "{set} is set and {missing} is not: to serve HTTPS itself the program needs both, {CERT_VARIABLE} naming the certificate file and {KEY_VARIABLE} naming its key's file; set {missing}, or unset {set} to serve plain HTTP behind a reverse proxy"
    )]
    OneWithoutTheOther {
        set: &'static str,
        missing: &'static str,
    },
    /// A variable names a file that is wrong: `what` completes "which ...".
    #[error("{variable} names {}, which {what}: {fix}", path.display())]
    Names {
        variable: &'static str,
        path: PathBuf,
        what: String,
        fix: &'static str,
    },
    /// A sentence about the pair, or about a file, that names its parts
    /// itself.
    #[error("{0}")]
    Pair(String),
    /// TLS itself cannot be set up.
    #[error("TLS cannot be set up ({0})")]
    Tls(rustls::Error),
}

/// What is wrong with a file read: the words that complete "which ...".
#[derive(Debug, thiserror::Error)]
enum FileProblem {
    #[error("is not there (no such file)")]
    NotThere,
    #[error("cannot be read ({0})")]
    Unreadable(std::io::Error),
    #[error("is not a file")]
    NotAFile,
    #[error("is larger than 1 MiB")]
    TooLarge,
    #[error("is empty")]
    Empty,
}

/// What is wrong with the key file's text: the words that complete
/// "which ...", holding nothing of the file.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum KeyFileProblem {
    #[error(
        "holds more than one key ({keys} PEM sections of a private key): it must hold only one, the certificate's"
    )]
    MoreThanOne { keys: usize },
    #[error(
        "holds a key that is encrypted: a passphrase is not supported; write the key out unencrypted (for example `openssl pkey -in <encrypted> -out <key>`) and keep the file readable only by the program"
    )]
    Encrypted,
    #[error("holds a key of a kind that is not supported: {KINDS_TAKEN}")]
    OtherKind,
    #[error(
        "holds no private key (a PEM section BEGIN PRIVATE KEY, RSA PRIVATE KEY or EC PRIVATE KEY)"
    )]
    NoKey,
    #[error("{KEY_BROKEN}")]
    Broken,
}

impl Files {
    /// The two variables, read once by `crate::config`: `None` when neither is set (an empty value
    /// counts as not set), the two paths when both are, and a message
    /// naming the missing one when only one is.
    pub fn from_environment() -> Result<Option<Self>, Problem> {
        match &crate::config::settings().tls {
            Ok(None) => Ok(None),
            // Copied: two paths, once, at start.
            Ok(Some(files)) => Ok(Some(Self {
                cert: files.cert.clone(),
                key: files.key.clone(),
            })),
            Err(crate::config::ConfigError::OneWithoutTheOther { set, missing }) => {
                Err(one_without_the_other(set, missing))
            }
            Err(other) => Err(Problem::Pair(other.to_string())),
        }
    }
}

fn one_without_the_other(set: &'static str, missing: &'static str) -> Problem {
    Problem::OneWithoutTheOther { set, missing }
}

/// The bytes of the key's file. Never printed; overwritten when dropped
/// ([`Hidden`]).
type KeyBytes = Hidden<Vec<u8>>;

/// What the two files held at one look.
struct Contents {
    cert: Vec<u8>,
    key: KeyBytes,
}

impl Contents {
    /// A digest of both files' bytes, to tell a change: never shown.
    fn digest(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(Sha256::digest(&self.cert));
        hasher.update(Sha256::digest(self.key.expose()));
        hasher.finalize().into()
    }
}

log::record_type! {
    /// A pair of certificate and key was loaded: what the certificate says,
    /// nothing of the key.
    TlsCertificateLoaded = "tls-certificate-loaded", Info {
        names: Vec<String>,
        not_before: Seconds,
        not_after: Seconds,
        fingerprint_sha256: String,
        valid_now: bool,
    }
}

log::record_type! {
    /// A changed pair was refused; the one in use stays.
    TlsCertificateRefused = "tls-certificate-refused", Warn { reason: String }
}

/// A pair that passed every check.
pub struct Loaded {
    certified: Arc<CertifiedKey>,
    /// What the two files held: to tell a change, never shown.
    digest: [u8; 32],
    /// The `tls-certificate-loaded` record's fields: nothing of the key.
    record: TlsCertificateLoaded,
}

impl Loaded {
    /// Writes the `tls-certificate-loaded` record.
    pub fn log(&self) {
        log::report(&self.record);
    }

    /// What the two files held, for [`watch`].
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
}

/// Reads the two files and checks them for `domain` (lower case, no
/// trailing dot): the pair, or the words of the start-up failure.
pub fn load(files: &Files, domain: &str) -> Result<Loaded, Problem> {
    let read = read_both(files)?;
    check(files, domain, &read)
}

fn read_both(files: &Files) -> Result<Contents, Problem> {
    let cert = read_file(&files.cert)
        .map(|mut bytes| std::mem::take(&mut *bytes))
        .map_err(|what| about(CERT_VARIABLE, &files.cert, &what.to_string(), CERT_FIX))?;
    let key = read_file(&files.key)
        .map(KeyBytes::from)
        .map_err(|what| about(KEY_VARIABLE, &files.key, &what.to_string(), KEY_FIX))?;
    Ok(Contents { cert, key })
}

const CERT_FIX: &str = "name a file of the installation's certificate for *.<domain> in PEM, its chain after it (at most ten certificates, at most 1 MiB)";
const KEY_FIX: &str = "name the file of the certificate's private key in PEM (PRIVATE KEY, RSA PRIVATE KEY or EC PRIVATE KEY; not encrypted; at most 1 MiB)";

/// `<variable> names <path>, which <what>: <fix>`.
fn about(variable: &'static str, path: &Path, what: &str, fix: &'static str) -> Problem {
    Problem::Names {
        variable,
        path: path.to_path_buf(),
        what: what.to_owned(),
        fix,
    }
}

/// The bytes of the file at `path`, at most [`MAX_FILE_BYTES`]; what is
/// wrong otherwise. The words never hold a byte of the file.
fn read_file(path: &Path) -> Result<Zeroizing<Vec<u8>>, FileProblem> {
    // Follow replacements by symlink, but never wait for a FIFO writer.
    // Check the opened descriptor, not the path before a possible swap.
    use rustix::fs::{Mode, OFlags};
    let file = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(std::io::Error::from)
    .map_err(|e| match e.kind() {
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
    // Room for the whole file and the one byte that tells it grew.
    let room = usize::try_from(meta.len().saturating_add(1)).unwrap_or(0);
    // Overwritten when dropped, on every way out: the file may be a key.
    let mut bytes = Zeroizing::new(Vec::with_capacity(room));
    let mut file = file.take(MAX_FILE_BYTES + 1);
    if let Err(e) = file.read_to_end(&mut bytes) {
        return Err(FileProblem::Unreadable(e));
    }
    if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_FILE_BYTES) {
        return Err(FileProblem::TooLarge);
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(FileProblem::Empty);
    }
    Ok(bytes)
}

/// Every check of the contract's "What is checked at start", on what was
/// read.
fn check(files: &Files, domain: &str, read: &Contents) -> Result<Loaded, Problem> {
    let cert_problem = |what: &str| about(CERT_VARIABLE, &files.cert, what, CERT_FIX);
    let key_problem = |what: &str| about(KEY_VARIABLE, &files.key, what, KEY_FIX);

    // The certificates.
    let mut chain: Vec<CertificateDer<'static>> = Vec::new();
    for section in CertificateDer::pem_slice_iter(&read.cert) {
        // The error is not formatted: the file may hold a key by mistake.
        let certificate = section
            .map_err(|_| cert_problem("is not PEM that can be read (a section is broken)"))?;
        chain.push(certificate);
        if chain.len() > MAX_CERTIFICATES {
            let count = CertificateDer::pem_slice_iter(&read.cert).count();
            return Err(cert_problem(&format!(
                "holds {count} certificates: at most ten are taken (the installation's certificate, then its chain)"
            )));
        }
    }
    let Some(first) = chain.first() else {
        return Err(cert_problem(
            "holds no certificate (a PEM section BEGIN CERTIFICATE)",
        ));
    };
    let parsed = match X509Certificate::from_der(first.as_ref()) {
        Ok(([], parsed)) => parsed,
        Ok(_) => {
            return Err(cert_problem(
                "holds a first certificate that cannot be parsed (bytes follow it)",
            ));
        }
        Err(e) => {
            return Err(cert_problem(&format!(
                "holds a first certificate that cannot be parsed ({e})"
            )));
        }
    };
    let names = dns_names(&parsed).map_err(|e| {
        cert_problem(&format!(
            "holds a first certificate whose names cannot be read ({e})"
        ))
    })?;
    let validity = parsed.validity();
    let not_before = Timestamp::from_unix_seconds(validity.not_before.timestamp());
    let not_after = Timestamp::from_unix_seconds(validity.not_after.timestamp());
    let fingerprint = crate::hex::sha256(first.as_ref());
    drop(parsed);

    // The key.
    let key = private_key(read.key.expose()).map_err(|what| key_problem(&what.to_string()))?;
    let provider = provider();
    // What the key's DER says it is, read before ring takes the key: ring's
    // refusal does not say whether the kind is not taken or the key is
    // damaged.
    let kind = key_kind(&key);
    let signing = provider
        .key_provider
        .load_private_key(key)
        .map_err(|_| match kind {
            KeyKind::NotTaken(what) => key_problem(&format!(
                "holds {what}, a kind of key that is not supported: {KINDS_TAKEN}"
            )),
            KeyKind::Taken | KeyKind::Unreadable => key_problem(KEY_UNREADABLE),
        })?;

    // The names.
    let wildcard = format!("*.{domain}");
    if !names.iter().any(|n| n.eq_ignore_ascii_case(&wildcard)) {
        let listed: Vec<&str> = names
            .iter()
            .take(NAMES_LISTED)
            .map(String::as_str)
            .collect();
        let has = match names.len() {
            0 => "it has no DNS name".to_owned(),
            n if n > NAMES_LISTED => format!(
                "its DNS names are {} and {} more",
                listed.join(", "),
                n - NAMES_LISTED
            ),
            _ => format!("its DNS names are {}", listed.join(", ")),
        };
        return Err(Problem::Pair(format!(
            "{CERT_VARIABLE} names {}, whose first certificate does not cover {wildcard}: none of its DNS names (subject alternative names; the common name is not looked at) is {wildcard}, and {has}. Name a certificate for {wildcard}, or give the --domain it is for",
            files.cert.display()
        )));
    }

    // The two together.
    let certified = CertifiedKey::new(chain, signing);
    if certified.keys_match().is_err() {
        return Err(Problem::Pair(format!(
            "the key of {KEY_VARIABLE} ({}) and the certificate of {CERT_VARIABLE} ({}) do not belong together: the key is not the key of the first certificate. Name the key the certificate was made for",
            files.key.display(),
            files.cert.display()
        )));
    }

    // Only a report (`valid_now`): a clock that cannot be read reads 0, and
    // no certificate is then valid now.
    let now = Timestamp::now().unwrap_or(Timestamp::from_unix_seconds(0));
    let record = TlsCertificateLoaded {
        names,
        not_before: Seconds(not_before),
        not_after: Seconds(not_after),
        fingerprint_sha256: fingerprint,
        valid_now: not_before <= now && now <= not_after,
    };
    Ok(Loaded {
        certified: Arc::new(certified),
        digest: read.digest(),
        record,
    })
}

const KINDS_TAKEN: &str =
    "an RSA key of 2048 to 4096 bits, an ECDSA key on P-256 or P-384, or an Ed25519 key is taken";
const KEY_UNREADABLE: &str = "holds a key that cannot be read: its PEM section is whole, but what it holds is damaged, not a key of its label (PRIVATE KEY, RSA PRIVATE KEY or EC PRIVATE KEY)";

/// The DNS names among the certificate's subject alternative names.
fn dns_names(certificate: &X509Certificate<'_>) -> Result<Vec<String>, X509Error> {
    let Some(names) = certificate.subject_alternative_name()? else {
        return Ok(Vec::new());
    };
    Ok(names
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::DNSName(name) => Some((*name).to_owned()),
            _ => None,
        })
        .collect())
}

/// The one private key of the key file's text; what is wrong otherwise, in
/// words that hold nothing of the file.
fn private_key(text: &[u8]) -> Result<PrivateKeyDer<'static>, KeyFileProblem> {
    // The labels of the sections, and whether one is encrypted, from the
    // lines that begin a section or are a header of one: never a line of a
    // key's body.
    let mut keys = 0_usize;
    let mut encrypted = false;
    let mut other_kind = false;
    for line in text.split(|b| *b == b'\n' || *b == b'\r') {
        let line = line.trim_ascii();
        if let Some(label) = line
            .strip_prefix(b"-----BEGIN ")
            .and_then(|rest| rest.strip_suffix(b"-----"))
        {
            if label.ends_with(b"PRIVATE KEY") {
                keys += 1;
                match label {
                    b"PRIVATE KEY" | b"RSA PRIVATE KEY" | b"EC PRIVATE KEY" => {}
                    b"ENCRYPTED PRIVATE KEY" => encrypted = true,
                    _ => other_kind = true,
                }
            }
        } else if line.starts_with(b"Proc-Type:") && line.ends_with(b"ENCRYPTED") {
            encrypted = true;
        }
    }
    if keys > 1 {
        return Err(KeyFileProblem::MoreThanOne { keys });
    }
    if encrypted {
        return Err(KeyFileProblem::Encrypted);
    }
    if other_kind {
        return Err(KeyFileProblem::OtherKind);
    }
    if keys == 0 {
        return Err(KeyFileProblem::NoKey);
    }
    for section in <(SectionKind, Vec<u8>)>::pem_slice_iter(text) {
        // The error is not formatted: it may quote the file.
        let Ok((kind, der)) = section else {
            return Err(KeyFileProblem::Broken);
        };
        let key = match kind {
            SectionKind::PrivateKey => PrivateKeyDer::from(PrivatePkcs8KeyDer::from(der)),
            SectionKind::RsaPrivateKey => PrivateKeyDer::from(PrivatePkcs1KeyDer::from(der)),
            SectionKind::EcPrivateKey => PrivateKeyDer::from(PrivateSec1KeyDer::from(der)),
            _ => continue,
        };
        return Ok(key);
    }
    Err(KeyFileProblem::Broken)
}

const KEY_BROKEN: &str =
    "holds a key that cannot be read: its PEM section is broken (not base64, or never ended)";

/// What a key's DER says it is. Nothing of the key is kept: only the kind.
enum KeyKind {
    /// A kind ring takes (whether ring then takes this key or not).
    Taken,
    /// A kind that is not taken, in words: "an ECDSA key on P-521".
    NotTaken(&'static str),
    /// The DER is not a key of its label.
    Unreadable,
}

/// The OIDs, as their DER contents.
const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
const OID_ED448: &[u8] = &[0x2b, 0x65, 0x71];
const OID_DSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const OID_P521: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x23];
const OID_SECP256K1: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x0a];

/// DER tags read here.
const SEQUENCE: u8 = 0x30;
const INTEGER: u8 = 0x02;
const OCTET_STRING: u8 = 0x04;
const OID: u8 = 0x06;
const NULL: u8 = 0x05;
/// SEC 1's `[0] parameters`, constructed.
const CONTEXT_0: u8 = 0xa0;

/// The key's kind from its DER, by its label: PKCS #8 (`PRIVATE KEY`),
/// PKCS #1 (`RSA PRIVATE KEY`) or SEC 1 (`EC PRIVATE KEY`).
fn key_kind(key: &PrivateKeyDer<'_>) -> KeyKind {
    let kind = match key {
        PrivateKeyDer::Pkcs8(k) => pkcs8_kind(k.secret_pkcs8_der()),
        PrivateKeyDer::Pkcs1(k) => rsa_kind(k.secret_pkcs1_der()),
        PrivateKeyDer::Sec1(k) => sec1_kind(k.secret_sec1_der()),
        _ => None,
    };
    kind.unwrap_or(KeyKind::Unreadable)
}

/// PKCS #8: SEQUENCE { INTEGER version, SEQUENCE { OID algorithm,
/// parameters }, OCTET STRING privateKey, ... }.
fn pkcs8_kind(der: &[u8]) -> Option<KeyKind> {
    let mut info = Der::whole(der, SEQUENCE)?;
    info.next(INTEGER)?;
    let mut algorithm = Der::new(info.next(SEQUENCE)?);
    let oid = algorithm.next(OID)?;
    let private = info.next(OCTET_STRING)?;
    Some(match oid {
        OID_RSA => {
            // parameters NULL, or absent.
            if !algorithm.is_empty() {
                algorithm.next(NULL)?;
            }
            rsa_kind(private)?
        }
        OID_EC => {
            let kind = named_or_written_out(&mut algorithm)?;
            if matches!(kind, KeyKind::Taken) {
                // The key itself must be a SEC 1 structure.
                sec1_kind(private)?;
            }
            kind
        }
        OID_ED25519 => {
            // CurvePrivateKey ::= OCTET STRING of 32 bytes.
            let seed = Der::whole(private, OCTET_STRING)?.rest;
            if seed.len() != 32 {
                return None;
            }
            KeyKind::Taken
        }
        OID_ED448 => KeyKind::NotTaken("an Ed448 key"),
        OID_DSA => KeyKind::NotTaken("a DSA key"),
        _ => KeyKind::NotTaken("a key of an algorithm that is not RSA, ECDSA or Ed25519"),
    })
}

/// PKCS #1: SEQUENCE { INTEGER version, INTEGER modulus, ... }.
fn rsa_kind(der: &[u8]) -> Option<KeyKind> {
    let mut key = Der::whole(der, SEQUENCE)?;
    key.next(INTEGER)?;
    let modulus = key.next(INTEGER)?;
    // Its other seven integers must be there.
    for _ in 0..7 {
        key.next(INTEGER)?;
    }
    // The modulus's length in bits: its bytes without the sign's zero.
    let digits = modulus.get(modulus.iter().position(|b| *b != 0)?..)?;
    let top = digits.first()?;
    let bits = (digits.len() - 1) * 8 + (8 - usize::try_from(top.leading_zeros()).ok()?);
    Some(if bits < 2048 {
        KeyKind::NotTaken("an RSA key of fewer than 2048 bits")
    } else if bits > 4096 {
        KeyKind::NotTaken("an RSA key of more than 4096 bits")
    } else {
        KeyKind::Taken
    })
}

/// SEC 1: SEQUENCE { INTEGER 1, OCTET STRING privateKey, [0] OID curve
/// (optional), [1] publicKey (optional) }.
fn sec1_kind(der: &[u8]) -> Option<KeyKind> {
    let mut key = Der::whole(der, SEQUENCE)?;
    key.next(INTEGER)?;
    key.next(OCTET_STRING)?;
    if key.is_empty() {
        // No curve named: within PKCS #8 the algorithm names it.
        return Some(KeyKind::Taken);
    }
    match key.peek() {
        Some(CONTEXT_0) => {
            let mut parameters = Der::new(key.next(CONTEXT_0)?);
            let kind = named_or_written_out(&mut parameters)?;
            parameters.is_empty().then_some(kind)
        }
        _ => Some(KeyKind::Taken),
    }
}

/// An EC key's parameters: the curve named by its OID, or written out as a
/// SEQUENCE of its parameters (a kind not taken: ring takes named curves
/// only).
fn named_or_written_out(parameters: &mut Der<'_>) -> Option<KeyKind> {
    match parameters.peek()? {
        OID => Some(curve_kind(parameters.next(OID)?)),
        SEQUENCE => {
            parameters.next(SEQUENCE)?;
            Some(KeyKind::NotTaken(
                "an ECDSA key whose curve is written out as parameters instead of named",
            ))
        }
        _ => None,
    }
}

fn curve_kind(oid: &[u8]) -> KeyKind {
    match oid {
        OID_P256 | OID_P384 => KeyKind::Taken,
        OID_P521 => KeyKind::NotTaken("an ECDSA key on P-521"),
        OID_SECP256K1 => KeyKind::NotTaken("an ECDSA key on secp256k1"),
        _ => KeyKind::NotTaken("an ECDSA key on a curve that is not P-256 or P-384"),
    }
}

/// A reader of DER elements, one after the other, with no recursion: each
/// caller goes one level down by hand. Ours, and not `der-parser`'s
/// `parse_der` (der-parser 10.0.0 and asn1-rs 0.7.2 were looked at): the
/// crate reads a length of up to eight bytes (`asn1-rs` `header.rs`,
/// `Header::from_der`, `bytes_to_u64`), where this refuses one of more than
/// four, and the structure that is then `Unreadable` would be read as a key
/// of a kind, so the words an operator reads for a damaged key would change
/// (`own_tls::tests::a_five_byte_length_is_read_by_der_parser_and_not_by_the_hand_reader`). It never indexes; a length past the
/// end, or a form DER does not allow, is `None`.
struct Der<'a> {
    rest: &'a [u8],
}

impl<'a> Der<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    /// The contents of the one element `tag` that is the whole of `bytes`.
    fn whole(bytes: &'a [u8], tag: u8) -> Option<Self> {
        let mut outer = Self::new(bytes);
        let inner = outer.next(tag)?;
        outer.is_empty().then(|| Self::new(inner))
    }

    fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    fn peek(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    /// The contents of the next element, which must be of `tag`.
    fn next(&mut self, tag: u8) -> Option<&'a [u8]> {
        let (&found, rest) = self.rest.split_first()?;
        if found != tag {
            return None;
        }
        let (&first, rest) = rest.split_first()?;
        let (length, rest) = if first < 0x80 {
            (usize::from(first), rest)
        } else {
            // Long form: one to four bytes of length (never indefinite).
            let count = usize::from(first & 0x7f);
            if count == 0 || count > 4 {
                return None;
            }
            let (bytes, rest) = rest.split_at_checked(count)?;
            let length = bytes
                .iter()
                .fold(0_usize, |n, b| (n << 8) | usize::from(*b));
            (length, rest)
        };
        let (contents, rest) = rest.split_at_checked(length)?;
        self.rest = rest;
        Some(contents)
    }
}

/// The cryptography of the program's TLS: ring's.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The pair new connections are given. The lock is taken only to clone or
/// to replace the `Arc`, never across an await.
pub struct InUse {
    current: RwLock<Arc<CertifiedKey>>,
}

impl fmt::Debug for InUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Nothing of the key, nor of the certificate.
        f.write_str("InUse")
    }
}

impl InUse {
    pub fn new(loaded: &Loaded) -> Arc<Self> {
        Arc::new(Self {
            current: RwLock::new(Arc::clone(&loaded.certified)),
        })
    }

    fn get(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.current.read())
    }

    fn put(&self, loaded: &Loaded) {
        *self.current.write() = Arc::clone(&loaded.certified);
    }
}

impl ResolvesServerCert for InUse {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        // The same certificate whatever server name is asked for.
        Some(self.get())
    }
}

/// The server configuration, built once: TLS 1.3 and 1.2, ALPN `http/1.1`
/// alone, no client certificate, the certificate of `in_use`.
pub fn server_config(in_use: &Arc<InUse>) -> Result<Arc<ServerConfig>, Problem> {
    let resolver: Arc<dyn ResolvesServerCert> = Arc::<InUse>::clone(in_use);
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(Problem::Tls)?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// What one look at the two files found.
enum Look {
    /// What they hold is what the last look found.
    Same,
    /// They hold something else: the pair, or why it is not taken.
    Changed {
        digest: [u8; 32],
        outcome: Result<Loaded, Problem>,
    },
}

/// One look, on a blocking thread: the files read, and checked when what
/// they hold is not `seen`.
fn look(files: &Files, domain: &str, seen: [u8; 32]) -> Look {
    let (digest, outcome) = match read_both(files) {
        Ok(contents) => {
            let digest = contents.digest();
            if digest == seen {
                return Look::Same;
            }
            (digest, check(files, domain, &contents))
        }
        Err(problem) => {
            // A file that cannot be read is said once for that reason.
            let digest: [u8; 32] = Sha256::digest(problem.to_string().as_bytes()).into();
            if digest == seen {
                return Look::Same;
            }
            (digest, Err(problem))
        }
    };
    Look::Changed { digest, outcome }
}

/// Looks at the two files every [`LOOK_EVERY`] until dropped (its owner
/// holds its task's handle and ends it): a changed pair that passes is put
/// in use and logged; one that does not is logged once for that content.
/// `first` is the pair loaded at start, in use already.
pub async fn watch(files: Files, domain: Arc<str>, in_use: Arc<InUse>, first: [u8; 32]) {
    let files = Arc::new(files);
    // What the files held at the last look, and what the pair in use was
    // made of.
    let mut seen = first;
    let mut in_use_digest = first;
    // The one look running (waited for at most READ_LIMIT at a time; one
    // still running then is waited for again at the next tick, and no
    // second is started beside it).
    let mut looking = JoinSet::new();
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + LOOK_EVERY, LOOK_EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if looking.is_empty() {
            let files = Arc::clone(&files);
            let domain = Arc::clone(&domain);
            #[expect(
                clippy::disallowed_methods,
                reason = "owner: TLS watcher; bound: one look retained across ticks"
            )]
            let _worker = looking.spawn_blocking(move || look(&files, &domain, seen));
        }
        let Ok(Some(joined)) = tokio::time::timeout(READ_LIMIT, looking.join_next()).await else {
            continue;
        };
        // A look that ended without an answer is made again at the next tick.
        let Ok(Look::Changed { digest, outcome }) = joined else {
            continue;
        };
        seen = digest;
        if digest == in_use_digest {
            // Back to what is in use.
            continue;
        }
        match outcome {
            Ok(loaded) => {
                in_use.put(&loaded);
                in_use_digest = digest;
                loaded.log();
            }
            Err(reason) => {
                log::report(&TlsCertificateRefused {
                    reason: reason.to_string(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::{Severity, pin};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

    #[test]
    fn the_records_are_written_as_the_by_name_code_wrote_them() {
        pin(
            &TlsCertificateLoaded {
                names: vec!["*.vibe.test".into(), "vibe.test".into()],
                not_before: Seconds(Timestamp::test("2026-01-01T00:00:00Z")),
                not_after: Seconds(Timestamp::test("2027-01-01T00:00:00Z")),
                fingerprint_sha256: "ab".into(),
                valid_now: true,
            },
            Severity::Info,
            r#"{"event":"tls-certificate-loaded","fingerprint_sha256":"ab","names":["*.vibe.test","vibe.test"],"not_after":"2027-01-01T00:00:00Z","not_before":"2026-01-01T00:00:00Z","time_ms":0,"valid_now":true}"#,
        );
        pin(
            &TlsCertificateRefused { reason: "r".into() },
            Severity::Warn,
            r#"{"event":"tls-certificate-refused","reason":"r","time_ms":0}"#,
        );
    }

    fn contents(cert: &str, key: &str) -> Contents {
        Contents {
            cert: cert.as_bytes().to_vec(),
            key: KeyBytes::new(key.as_bytes().to_vec()),
        }
    }

    fn files() -> Files {
        Files {
            cert: PathBuf::from("/x/cert.pem"),
            key: PathBuf::from("/x/key.pem"),
        }
    }

    fn said(result: Result<Loaded, Problem>) -> String {
        result.err().map(|p| p.to_string()).unwrap_or_default()
    }

    // The literals below are those of the code before `Problem` existed.
    #[test]
    fn one_variable_without_the_other_says_the_old_sentence() {
        assert_eq!(
            one_without_the_other(CERT_VARIABLE, KEY_VARIABLE).to_string(),
            format!(
                "{CERT_VARIABLE} is set and {KEY_VARIABLE} is not: to serve HTTPS itself the program needs both, {CERT_VARIABLE} naming the certificate file and {KEY_VARIABLE} naming its key's file; set {KEY_VARIABLE}, or unset {CERT_VARIABLE} to serve plain HTTP behind a reverse proxy"
            )
        );
        assert!(
            one_without_the_other(KEY_VARIABLE, CERT_VARIABLE)
                .to_string()
                .starts_with(&format!(
                    "{KEY_VARIABLE} is set and {CERT_VARIABLE} is not: "
                ))
        );
    }

    #[test]
    fn the_file_words_are_the_old_ones() {
        let missing = read_file(Path::new("/nonexistent-vibe-own-tls.pem"));
        assert_eq!(
            missing.err().map(|e| e.to_string()).as_deref(),
            Some("is not there (no such file)")
        );
        let folder = read_file(Path::new(env!("CARGO_MANIFEST_DIR")));
        assert_eq!(
            folder.err().map(|e| e.to_string()).as_deref(),
            Some("is not a file")
        );
        assert_eq!(FileProblem::TooLarge.to_string(), "is larger than 1 MiB");
        assert_eq!(FileProblem::Empty.to_string(), "is empty");
        assert_eq!(
            FileProblem::Unreadable(std::io::Error::other("boom")).to_string(),
            "cannot be read (boom)"
        );
        let empty = crate::config::settings()
            .temp_dir
            .join(format!("vibe-own-tls-empty-{}", std::process::id()));
        std::fs::write(&empty, " \n").unwrap();
        let read = read_file(&empty);
        std::fs::remove_file(&empty).unwrap();
        assert_eq!(
            read.err().map(|e| e.to_string()).as_deref(),
            Some("is empty")
        );
    }

    #[test]
    fn a_file_that_is_wrong_is_named_with_its_variable_and_its_fix() {
        let said = about(
            CERT_VARIABLE,
            Path::new("/x/cert.pem"),
            &FileProblem::NotThere.to_string(),
            CERT_FIX,
        )
        .to_string();
        assert_eq!(
            said,
            format!(
                "{CERT_VARIABLE} names /x/cert.pem, which is not there (no such file): name a file of the installation's certificate for *.<domain> in PEM, its chain after it (at most ten certificates, at most 1 MiB)"
            )
        );
        let key = about(KEY_VARIABLE, Path::new("/x/key.pem"), "is empty", KEY_FIX).to_string();
        assert_eq!(
            key,
            format!(
                "{KEY_VARIABLE} names /x/key.pem, which is empty: name the file of the certificate's private key in PEM (PRIVATE KEY, RSA PRIVATE KEY or EC PRIVATE KEY; not encrypted; at most 1 MiB)"
            )
        );
    }

    #[test]
    fn the_certificate_checks_say_the_old_words() {
        let tail = " name a file of the installation's certificate for *.<domain> in PEM, its chain after it (at most ten certificates, at most 1 MiB)";
        let head = format!("{CERT_VARIABLE} names /x/cert.pem, which ");
        let check = |cert: &str| said(check(&files(), "example.com", &contents(cert, "")));
        assert_eq!(
            check("nothing here"),
            format!("{head}holds no certificate (a PEM section BEGIN CERTIFICATE):{tail}")
        );
        assert_eq!(
            check("-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n"),
            format!("{head}is not PEM that can be read (a section is broken):{tail}")
        );
        let section = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        assert_eq!(
            check(&section.repeat(11)),
            format!(
                "{head}holds 11 certificates: at most ten are taken (the installation's certificate, then its chain):{tail}"
            )
        );
        let parse = X509Certificate::from_der(&[0, 0, 0])
            .err()
            .map(|e| e.to_string());
        let parsed = check(section);
        assert_eq!(
            parse.is_some(),
            parsed.contains("cannot be parsed ("),
            "{parsed}"
        );
        assert!(
            parsed.starts_with(&format!(
                "{head}holds a first certificate that cannot be parsed ("
            )),
            "{parsed}"
        );
    }

    #[test]
    fn the_key_words_are_the_old_ones() {
        let key = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n";
        let says = |text: &str| private_key(text.as_bytes()).err().map(|e| e.to_string());
        assert_eq!(
            says(&key.repeat(2)).as_deref(),
            Some(
                "holds more than one key (2 PEM sections of a private key): it must hold only one, the certificate's"
            )
        );
        assert_eq!(
            says(
                "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n"
            )
            .as_deref(),
            Some(
                "holds a key that is encrypted: a passphrase is not supported; write the key out unencrypted (for example `openssl pkey -in <encrypted> -out <key>`) and keep the file readable only by the program"
            )
        );
        assert_eq!(
            says("-----BEGIN DSA PRIVATE KEY-----\nAAAA\n-----END DSA PRIVATE KEY-----\n")
                .as_deref(),
            Some(
                "holds a key of a kind that is not supported: an RSA key of 2048 to 4096 bits, an ECDSA key on P-256 or P-384, or an Ed25519 key is taken"
            )
        );
        assert_eq!(
            says("nothing").as_deref(),
            Some(
                "holds no private key (a PEM section BEGIN PRIVATE KEY, RSA PRIVATE KEY or EC PRIVATE KEY)"
            )
        );
        assert_eq!(
            says("-----BEGIN PRIVATE KEY-----\n!!!\n-----END PRIVATE KEY-----\n").as_deref(),
            Some(
                "holds a key that cannot be read: its PEM section is broken (not base64, or never ended)"
            )
        );
    }

    #[test]
    fn tls_setup_and_the_shim_say_the_old_words() {
        let problem = Problem::Tls(rustls::Error::HandshakeNotComplete);
        assert_eq!(
            problem.to_string(),
            format!(
                "TLS cannot be set up ({})",
                rustls::Error::HandshakeNotComplete
            )
        );
        assert_eq!(
            problem.to_string(),
            "TLS cannot be set up (handshake not complete)"
        );
    }

    /// SEQUENCE of length zero, the length written in five bytes.
    const FIVE_BYTE_LENGTH: &[u8] = &[0x30, 0x85, 0, 0, 0, 0, 0];

    #[test]
    fn a_five_byte_length_is_read_by_der_parser_and_not_by_the_hand_reader() {
        assert!(x509_parser::der_parser::der::parse_der(FIVE_BYTE_LENGTH).is_ok());
        assert!(Der::whole(FIVE_BYTE_LENGTH, SEQUENCE).is_none());
    }

    #[test]
    fn a_pkcs8_key_that_is_not_a_structure_is_unreadable() {
        for bytes in [
            &[][..],
            &[0x30][..],
            &[0x30, 0x03, 0x02, 0x01][..],
            FIVE_BYTE_LENGTH,
        ] {
            let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(bytes.to_vec()));
            assert!(matches!(key_kind(&key), KeyKind::Unreadable), "{bytes:?}");
        }
    }

    #[test]
    fn an_ed448_pkcs8_key_is_a_kind_not_taken() {
        // SEQUENCE { INTEGER 0, SEQUENCE { OID 1.3.101.113 }, OCTET STRING {} }.
        let der = [
            0x30, 0x0c, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x71, 0x04, 0x00,
        ];
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(der.to_vec()));
        assert!(matches!(key_kind(&key), KeyKind::NotTaken("an Ed448 key")));
    }
}

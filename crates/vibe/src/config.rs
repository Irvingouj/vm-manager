//! The program's one configuration: what its environment says, read once
//! and typed (AGENTS.md, rule 26; docs/adr/0034).
//!
//! [`Settings`] is built once from the process environment, the first time
//! [`settings`] is called, and every member is a type: a path, a key that
//! does not print ([`Hidden`]), a level, a pair of files. A setting that can
//! be malformed holds a `Result` with a [`ConfigError`] that names the
//! variable and what was wrong, never its value. The module that needs a
//! setting takes it from here and says the error in its own words; nothing
//! else in the program reads the environment or the command line's raw
//! words (clap does the arguments, and `main.rs` hands them on as types).
//!
//! The members are checked when a role takes them, not all together:
//! `vibe serve` takes the trust, the key and the TLS pair at start, in that
//! order, and stops with the first that is wrong; the tool takes its own and
//! is never stopped by a variable only the platform reads.
//!
//! A value of the environment that is a secret is kept in a [`Hidden`] and
//! is never in an error. The environment itself is read through one
//! function ([`Settings::read_with`] takes the reader, so that a test gives
//! it a table and sets nothing in the process).

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::hidden::{Hidden, HiddenKey, HiddenText};

/// The file of certificates the program trusts besides the built-in ones.
pub const CA_FILE: &str = "VIBE_CA_FILE";
/// The installation's key: 32 random bytes in base64.
pub const SECRET_KEY: &str = "VIBE_SECRET_KEY";
/// The certificate file of the program's own TLS.
pub const TLS_CERT_FILE: &str = "VIBE_TLS_CERT_FILE";
/// The private key file of the program's own TLS.
pub const TLS_KEY_FILE: &str = "VIBE_TLS_KEY_FILE";
/// The least level of the log written.
pub const LOG: &str = "VIBE_LOG";
/// The folder of a Postgres the local run uses.
pub const LOCAL_POSTGRES_BIN: &str = "VIBE_LOCAL_POSTGRES_BIN";
/// The mirror the local run downloads Postgres from.
pub const LOCAL_POSTGRES_MIRROR: &str = "VIBE_LOCAL_POSTGRES_MIRROR";
/// The identity provider's client secret, for `vibe admin connect-oidc`.
pub const OIDC_CLIENT_SECRET: &str = "VIBE_OIDC_CLIENT_SECRET";
/// The setup credential, for `vibe admin connect-oidc`.
pub const SETUP_CREDENTIAL: &str = "VIBE_SETUP_CREDENTIAL";
/// The tool's browser.
pub const BROWSER: &str = "BROWSER";

/// The bytes of the installation's key.
pub const KEY_BYTES: usize = 32;

/// Why a setting cannot be used: the variable, and what is wrong with it.
/// Never the value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// The variable is not text (UTF-8).
    #[error("{variable} is not UTF-8: set it to text")]
    NotUtf8 { variable: &'static str },
    /// `VIBE_SECRET_KEY` is set to something that is not a key.
    #[error(
        "{SECRET_KEY} is not an installation's key: it must be 32 random bytes in base64, as `openssl rand -base64 32` makes them"
    )]
    NotAKey,
    /// One of the two files of the program's own TLS is named, the other not.
    #[error("{set} is set and {missing} is not")]
    OneWithoutTheOther {
        set: &'static str,
        missing: &'static str,
    },
}

/// The levels of the log a person can ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

/// What `VIBE_LOG` says: the least level written, and the value that was
/// none of the four (the program writes one record about it and goes on at
/// `debug`: blackbox/CONTRACT.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSetting {
    pub least: LogLevel,
    pub unreadable: Option<String>,
}

impl LogSetting {
    /// Unset: everything, `debug`.
    pub fn read(given: Option<&OsStr>) -> Self {
        let level = |least| Self {
            least,
            unreadable: None,
        };
        match given.map(OsStr::to_str) {
            None | Some(Some("debug")) => level(LogLevel::Debug),
            Some(Some("error")) => level(LogLevel::Error),
            Some(Some("warn")) => level(LogLevel::Warn),
            Some(Some("info")) => level(LogLevel::Info),
            Some(_) => Self {
                least: LogLevel::Debug,
                unreadable: given.map(|value| value.to_string_lossy().into_owned()),
            },
        }
    }
}

/// The two files of the program's own TLS, as the two variables name them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsFiles {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// A login's role of a database Resource: each has its password's variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    Read,
    Write,
    Structure,
}

impl Login {
    /// The variable that holds the password of this role's login.
    pub const fn variable(self) -> &'static str {
        match self {
            Self::Read => "VIBE_RESOURCE_READ_PASSWORD",
            Self::Write => "VIBE_RESOURCE_WRITE_PASSWORD",
            Self::Structure => "VIBE_RESOURCE_STRUCTURE_PASSWORD",
        }
    }
}

/// A secret of the environment: not set (or empty), or text; the
/// variable's name is in the error when it is not text.
pub type SecretText = Result<Option<HiddenText>, ConfigError>;

/// The configuration, read once.
#[derive(Debug)]
pub struct Settings {
    /// `VIBE_CA_FILE`: empty counts as not set. The file itself is read and
    /// judged by `crate::trust`, which says the words.
    pub ca_file: Option<PathBuf>,
    /// `VIBE_SECRET_KEY`: not set is `None`; anything but 32 bytes in
    /// base64 (empty included) is an error.
    pub secret_key: Result<Option<HiddenKey<KEY_BYTES>>, ConfigError>,
    /// `VIBE_TLS_CERT_FILE` and `VIBE_TLS_KEY_FILE`: both or neither, empty
    /// counting as not set.
    pub tls: Result<Option<TlsFiles>, ConfigError>,
    /// `VIBE_LOG`.
    pub log: LogSetting,
    /// `VIBE_LOCAL_POSTGRES_BIN`: empty counts as not set.
    pub local_postgres_bin: Option<PathBuf>,
    /// `VIBE_LOCAL_POSTGRES_MIRROR`: the base address, empty counting as
    /// not set; the download judges the address when it connects.
    pub local_postgres_mirror: Result<Option<String>, ConfigError>,
    /// `VIBE_OIDC_CLIENT_SECRET`.
    pub oidc_client_secret: SecretText,
    /// `VIBE_SETUP_CREDENTIAL`.
    pub setup_credential: SecretText,
    /// The passwords of a database Resource's logins, by role.
    read_password: SecretText,
    write_password: SecretText,
    structure_password: SecretText,
    /// `BROWSER`'s words: empty when not set or blank.
    pub browser: Vec<String>,
    /// Whether the machine has a display (`DISPLAY` or `WAYLAND_DISPLAY`).
    pub display: bool,
    /// `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `HOME`, each when absolute.
    config_home: Option<PathBuf>,
    data_home: Option<PathBuf>,
    home: Option<PathBuf>,
}

/// The process's configuration, read from its environment the first time it
/// is asked for.
pub fn settings() -> &'static Settings {
    static READ: OnceLock<Settings> = OnceLock::new();
    READ.get_or_init(|| Settings::read_with(&from_process))
}

/// The one read of the process's environment.
fn from_process(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// A value that is set and not empty.
fn given(read: &dyn Fn(&str) -> Option<OsString>, name: &str) -> Option<OsString> {
    read(name).filter(|value| !value.is_empty())
}

/// A secret text: set and not empty, as UTF-8.
fn secret_text(read: &dyn Fn(&str) -> Option<OsString>, variable: &'static str) -> SecretText {
    given(read, variable)
        .map(|value| {
            value
                .into_string()
                .map(Hidden::new)
                .map_err(|_| ConfigError::NotUtf8 { variable })
        })
        .transpose()
}

/// An absolute path of the environment.
fn absolute(read: &dyn Fn(&str) -> Option<OsString>, name: &str) -> Option<PathBuf> {
    read(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// The key 32 bytes in base64 say; `None` for anything else. The one decoder
/// of the installation's key's text (the environment's and a file's).
pub fn key_from_base64(text: &str) -> Option<HiddenKey<KEY_BYTES>> {
    let bytes = STANDARD.decode(text.trim()).ok()?;
    let key = <[u8; KEY_BYTES]>::try_from(bytes.as_slice()).ok()?;
    Some(Hidden::new(key))
}

impl Settings {
    /// The settings `read` gives, a variable's name to its value.
    pub fn read_with(read: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let secret_key = read(SECRET_KEY)
            .map(|value| {
                value
                    .into_string()
                    .ok()
                    .and_then(|text| key_from_base64(&text))
                    .ok_or(ConfigError::NotAKey)
            })
            .transpose();
        let tls = match (given(read, TLS_CERT_FILE), given(read, TLS_KEY_FILE)) {
            (None, None) => Ok(None),
            (Some(cert), Some(key)) => Ok(Some(TlsFiles {
                cert: PathBuf::from(cert),
                key: PathBuf::from(key),
            })),
            (Some(_), None) => Err(ConfigError::OneWithoutTheOther {
                set: TLS_CERT_FILE,
                missing: TLS_KEY_FILE,
            }),
            (None, Some(_)) => Err(ConfigError::OneWithoutTheOther {
                set: TLS_KEY_FILE,
                missing: TLS_CERT_FILE,
            }),
        };
        let local_postgres_mirror = given(read, LOCAL_POSTGRES_MIRROR)
            .map(OsString::into_string)
            .transpose()
            .map_err(|_| ConfigError::NotUtf8 {
                variable: LOCAL_POSTGRES_MIRROR,
            });
        let browser = read(BROWSER)
            .map(|value| {
                value
                    .to_string_lossy()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            ca_file: given(read, CA_FILE).map(PathBuf::from),
            secret_key,
            tls,
            log: LogSetting::read(read(LOG).as_deref()),
            local_postgres_bin: given(read, LOCAL_POSTGRES_BIN).map(PathBuf::from),
            local_postgres_mirror,
            oidc_client_secret: secret_text(read, OIDC_CLIENT_SECRET),
            setup_credential: secret_text(read, SETUP_CREDENTIAL),
            read_password: secret_text(read, Login::Read.variable()),
            write_password: secret_text(read, Login::Write.variable()),
            structure_password: secret_text(read, Login::Structure.variable()),
            browser,
            display: ["DISPLAY", "WAYLAND_DISPLAY"]
                .iter()
                .any(|name| given(read, name).is_some()),
            config_home: absolute(read, "XDG_CONFIG_HOME"),
            data_home: absolute(read, "XDG_DATA_HOME"),
            home: absolute(read, "HOME"),
        }
    }

    /// The password of a login's role.
    pub fn password(&self, login: Login) -> &SecretText {
        match login {
            Login::Read => &self.read_password,
            Login::Write => &self.write_password,
            Login::Structure => &self.structure_password,
        }
    }

    /// The user's configuration folder: `XDG_CONFIG_HOME` when absolute,
    /// else `.config` below `HOME` when that is absolute; none when
    /// neither is.
    pub fn config_folder(&self) -> Option<PathBuf> {
        folder(self.config_home.as_ref(), self.home.as_ref(), ".config")
    }

    /// The user's data folder: `XDG_DATA_HOME`, else `.local/share` below
    /// `HOME`, as above.
    pub fn data_folder(&self) -> Option<PathBuf> {
        folder(self.data_home.as_ref(), self.home.as_ref(), ".local/share")
    }
}

fn folder(xdg: Option<&PathBuf>, home: Option<&PathBuf>, under_home: &str) -> Option<PathBuf> {
    xdg.cloned()
        .or_else(|| home.map(|home| home.join(under_home)))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn settings_of(pairs: &[(&str, &str)]) -> Settings {
        let table: BTreeMap<String, OsString> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), OsString::from(*value)))
            .collect();
        Settings::read_with(&|name| table.get(name).cloned())
    }

    #[test]
    fn nothing_set_is_the_defaults() {
        let s = settings_of(&[]);
        assert_eq!(s.ca_file, None);
        assert!(matches!(s.secret_key, Ok(None)));
        assert_eq!(s.tls, Ok(None));
        assert_eq!(s.log, LogSetting::read(None));
        assert_eq!(s.log.least, LogLevel::Debug);
        assert!(s.browser.is_empty() && !s.display);
        assert_eq!(s.config_folder(), None);
    }

    #[test]
    fn a_key_is_32_bytes_in_base64_and_nothing_else_and_is_never_shown() {
        let good = STANDARD.encode([7_u8; KEY_BYTES]);
        let s = settings_of(&[(SECRET_KEY, &good)]);
        let key = s.secret_key.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(key.expose(), &[7_u8; KEY_BYTES]);
        assert!(!format!("{s:?}").contains(&good));
        for bad in ["", "not base64 !!", "aGVsbG8="] {
            let s = settings_of(&[(SECRET_KEY, bad)]);
            assert_eq!(s.secret_key.as_ref().err(), Some(&ConfigError::NotAKey));
            assert!(!s.secret_key.unwrap_err().to_string().contains("aGVsbG8"));
        }
    }

    #[test]
    fn the_tls_files_are_both_or_neither_and_empty_is_not_set() {
        assert_eq!(
            settings_of(&[(TLS_CERT_FILE, ""), (TLS_KEY_FILE, "")]).tls,
            Ok(None)
        );
        let both = settings_of(&[(TLS_CERT_FILE, "/c"), (TLS_KEY_FILE, "/k")]).tls;
        assert_eq!(
            both,
            Ok(Some(TlsFiles {
                cert: "/c".into(),
                key: "/k".into()
            }))
        );
        assert_eq!(
            settings_of(&[(TLS_CERT_FILE, "/c")]).tls,
            Err(ConfigError::OneWithoutTheOther {
                set: TLS_CERT_FILE,
                missing: TLS_KEY_FILE
            })
        );
        assert_eq!(
            settings_of(&[(TLS_KEY_FILE, "/k")]).tls,
            Err(ConfigError::OneWithoutTheOther {
                set: TLS_KEY_FILE,
                missing: TLS_CERT_FILE
            })
        );
    }

    #[test]
    fn the_log_level_is_one_of_four_or_debug_with_the_word_kept() {
        for (given, level) in [
            ("error", LogLevel::Error),
            ("warn", LogLevel::Warn),
            ("info", LogLevel::Info),
            ("debug", LogLevel::Debug),
        ] {
            let log = LogSetting::read(Some(OsStr::new(given)));
            assert_eq!((log.least, log.unreadable), (level, None));
        }
        for given in ["loud", ""] {
            let log = LogSetting::read(Some(OsStr::new(given)));
            assert_eq!(log.least, LogLevel::Debug);
            assert_eq!(log.unreadable.as_deref(), Some(given));
        }
    }

    #[test]
    fn a_secret_is_text_set_and_not_empty_and_the_error_names_only_the_variable() {
        let s = settings_of(&[(OIDC_CLIENT_SECRET, "hunter2")]);
        let secret = s.oidc_client_secret.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(secret.as_str(), "hunter2");
        assert!(!format!("{s:?}").contains("hunter2"));
        assert!(matches!(
            settings_of(&[(SETUP_CREDENTIAL, "")]).setup_credential,
            Ok(None)
        ));
        let not_text =
            Settings::read_with(&|name| (name == Login::Write.variable()).then(non_utf8));
        assert_eq!(
            not_text.password(Login::Write).as_ref().err(),
            Some(&ConfigError::NotUtf8 {
                variable: "VIBE_RESOURCE_WRITE_PASSWORD"
            })
        );
        assert!(matches!(not_text.password(Login::Read), Ok(None)));
    }

    #[cfg(unix)]
    fn non_utf8() -> OsString {
        std::os::unix::ffi::OsStringExt::from_vec(vec![0xff, 0xfe])
    }

    #[cfg(not(unix))]
    fn non_utf8() -> OsString {
        OsString::from("x")
    }

    #[test]
    fn the_user_folders_are_xdg_when_absolute_else_below_home_when_that_is_absolute() {
        let s = settings_of(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")]);
        assert_eq!(s.config_folder(), Some("/x".into()));
        assert_eq!(s.data_folder(), Some("/h/.local/share".into()));
        let s = settings_of(&[("XDG_CONFIG_HOME", "relative"), ("HOME", "/h")]);
        assert_eq!(s.config_folder(), Some("/h/.config".into()));
        assert_eq!(settings_of(&[("HOME", "h")]).data_folder(), None);
    }

    #[test]
    fn the_browser_is_its_words_and_a_display_is_either_variable() {
        let s = settings_of(&[(BROWSER, " firefox  --new-tab "), ("WAYLAND_DISPLAY", "w")]);
        assert_eq!(s.browser, ["firefox", "--new-tab"]);
        assert!(s.display);
        assert!(!settings_of(&[("DISPLAY", "")]).display);
    }

    #[test]
    fn the_mirror_and_the_postgres_folder_are_empty_when_blank_and_the_mirror_is_text() {
        let s = settings_of(&[(LOCAL_POSTGRES_BIN, ""), (LOCAL_POSTGRES_MIRROR, "")]);
        assert_eq!(
            (s.local_postgres_bin, s.local_postgres_mirror),
            (None, Ok(None))
        );
        let s = settings_of(&[(LOCAL_POSTGRES_MIRROR, "https://m.example")]);
        assert_eq!(
            s.local_postgres_mirror,
            Ok(Some("https://m.example".to_owned()))
        );
        let s = Settings::read_with(&|name| (name == LOCAL_POSTGRES_MIRROR).then(non_utf8));
        assert_eq!(
            s.local_postgres_mirror,
            Err(ConfigError::NotUtf8 {
                variable: LOCAL_POSTGRES_MIRROR
            })
        );
    }
}

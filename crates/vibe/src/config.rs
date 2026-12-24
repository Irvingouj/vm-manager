//! The program's one configuration: what its environment says, typed
//! (AGENTS.md, rule 27; docs/adr/0035).
//!
//! The environment is a closed set: [`Variable`] has one variant for each
//! variable the program reads, its name written once, and the one reader
//! ([`from_process`]) takes a `Variable`, so reading a new variable means
//! adding a variant here (and a name in `blackbox/tests/structure_config.rs`).
//!
//! Two kinds of setting, by what they are:
//!
//! - **What is not a secret** is [`Settings`], built once, the first time
//!   [`settings`] is called, from the environment: a path, a level, a pair of
//!   files. A member that can be wrong holds a `Result` with a
//!   [`ConfigError`] that names the variable and never its value.
//! - **A secret** (the installation's key, the client secret, the setup
//!   credential, a login's password, the database address) is not kept in
//!   `Settings` or in any `static`: it is read when its caller takes it
//!   ([`secret`], [`installation_key`]), handed over as a [`Hidden`], and
//!   wiped when the caller drops it. `vibe serve` never holds the passwords
//!   of `vibe admin resource register`.
//!
//! The members are checked when a role takes them, not all together: the
//! tool takes its own and is never stopped by a variable only the platform
//! reads. [`for_serve`] is what `vibe serve` takes at start, in the order of
//! its start-up failures, for `main.rs` to call first.
//!
//! The environment is read through one call; [`Settings::read_with`] and
//! the `_with` functions take the reader, so a test gives it a table and
//! sets nothing in the process (tests do not set variables either).

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::hidden::{Hidden, HiddenKey, HiddenText};

macro_rules! variables {
    ($($variant:ident = $name:literal,)*) => {
        /// A variable of the environment the program reads: the whole set.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Variable {
            $($variant,)*
        }

        impl Variable {
            /// Every variable, once.
            pub const ALL: &'static [Variable] = &[$(Self::$variant,)*];

            /// The variable's name.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }
        }
    };
}

variables! {
    CaFile = "VIBE_CA_FILE",
    GitBindings = "VIBE_GIT_BINDINGS",
    SecretKey = "VIBE_SECRET_KEY",
    TlsCertFile = "VIBE_TLS_CERT_FILE",
    TlsKeyFile = "VIBE_TLS_KEY_FILE",
    DatabaseUrl = "VIBE_DATABASE_URL",
    Log = "VIBE_LOG",
    LocalPostgresBin = "VIBE_LOCAL_POSTGRES_BIN",
    LocalPostgresMirror = "VIBE_LOCAL_POSTGRES_MIRROR",
    OidcClientSecret = "VIBE_OIDC_CLIENT_SECRET",
    SetupCredential = "VIBE_SETUP_CREDENTIAL",
    ResourceReadPassword = "VIBE_RESOURCE_READ_PASSWORD",
    ResourceWritePassword = "VIBE_RESOURCE_WRITE_PASSWORD",
    ResourceStructurePassword = "VIBE_RESOURCE_STRUCTURE_PASSWORD",
    Browser = "BROWSER",
    Display = "DISPLAY",
    WaylandDisplay = "WAYLAND_DISPLAY",
    XdgConfigHome = "XDG_CONFIG_HOME",
    XdgDataHome = "XDG_DATA_HOME",
    Home = "HOME",
    TmpDir = "TMPDIR",
    Path = "PATH",
}

/// The bytes of the installation's key.
pub const KEY_BYTES: usize = 32;

/// Why a setting cannot be used: the variable, and what is wrong with it.
/// Never the value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// The variable is not text (UTF-8).
    #[error("{variable} is not UTF-8: set it to text")]
    NotUtf8 { variable: &'static str },
    /// The variable is not set (or empty) and the role needs it.
    #[error("{variable} is not set")]
    NotSet { variable: &'static str },
    /// `VIBE_SECRET_KEY` is set to something that is not a key.
    #[error(
        "VIBE_SECRET_KEY is not an installation's key: it must be 32 random bytes in base64, as `openssl rand -base64 32` makes them"
    )]
    NotAKey,
    /// One of the two files of the program's own TLS is named, the other not.
    #[error("{set} is set and {missing} is not")]
    OneWithoutTheOther {
        set: &'static str,
        missing: &'static str,
    },
    /// The variable is not an http:// or https:// address with a host.
    #[error("{variable} is not an http:// or https:// address with a host")]
    NotAnAddress { variable: &'static str },
}

words! {
    /// The levels of the log a person can ask for, as `VIBE_LOG` says them.
    LogLevel {
        Error => "error",
        Warn => "warn",
        Info => "info",
        Debug => "debug",
    }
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
        let Some(given) = given else {
            return level(LogLevel::Debug);
        };
        match given.to_str().and_then(LogLevel::of) {
            Some(least) => level(least),
            None => Self {
                least: LogLevel::Debug,
                unreadable: Some(given.to_string_lossy().into_owned()),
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
    fn variable_of(self) -> Variable {
        match self {
            Self::Read => Variable::ResourceReadPassword,
            Self::Write => Variable::ResourceWritePassword,
            Self::Structure => Variable::ResourceStructurePassword,
        }
    }

    /// The name of the variable that holds the password of this role's login.
    pub const fn variable(self) -> &'static str {
        match self {
            Self::Read => Variable::ResourceReadPassword.name(),
            Self::Write => Variable::ResourceWritePassword.name(),
            Self::Structure => Variable::ResourceStructurePassword.name(),
        }
    }
}

/// The secrets that are text, each read when it is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    /// `VIBE_OIDC_CLIENT_SECRET`.
    OidcClientSecret,
    /// `VIBE_SETUP_CREDENTIAL`.
    SetupCredential,
    /// A login's password.
    Password(Login),
    /// `VIBE_DATABASE_URL`: its address holds the password.
    DatabaseUrl,
}

impl Secret {
    fn variable(self) -> Variable {
        match self {
            Self::OidcClientSecret => Variable::OidcClientSecret,
            Self::SetupCredential => Variable::SetupCredential,
            Self::Password(login) => login.variable_of(),
            Self::DatabaseUrl => Variable::DatabaseUrl,
        }
    }
}

/// The non-secret configuration, read once.
#[derive(Debug)]
pub struct Settings {
    /// `VIBE_CA_FILE`: empty counts as not set. The file itself is read and
    /// judged by `crate::trust`, which says the words.
    pub ca_file: Option<PathBuf>,
    /// Installer-owned external Git destinations; an empty path is invalid.
    pub git_bindings: Option<PathBuf>,
    /// `VIBE_TLS_CERT_FILE` and `VIBE_TLS_KEY_FILE`: both or neither, empty
    /// counting as not set.
    pub tls: Result<Option<TlsFiles>, ConfigError>,
    /// `VIBE_LOG`.
    pub log: LogSetting,
    /// `VIBE_LOCAL_POSTGRES_BIN`: empty counts as not set.
    pub local_postgres_bin: Option<PathBuf>,
    /// `VIBE_LOCAL_POSTGRES_MIRROR`: the base address, empty counting as
    /// not set; text, and an http:// or https:// address with a host.
    // A `String`, not a `Url`: the download builds its addresses from the
    // text and judges each as it fetches it.
    pub local_postgres_mirror: Result<Option<String>, ConfigError>,
    /// `BROWSER`'s words: empty when not set or blank.
    pub browser: Vec<String>,
    /// Whether the machine has a display (`DISPLAY` or `WAYLAND_DISPLAY`).
    pub display: bool,
    /// `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `HOME`, each when absolute.
    config_home: Option<PathBuf>,
    data_home: Option<PathBuf>,
    home: Option<PathBuf>,
    /// The system's temporary folder: `TMPDIR` as it is set, else `/tmp`
    /// (the rule of `std::env::temp_dir` on Unix, which this replaces).
    pub temp_dir: PathBuf,
    /// Absolute search directories only: npm runs from a fresh directory.
    pub tool_path: Option<Box<OsStr>>,
}

type Reader<'a> = &'a dyn Fn(Variable) -> Option<OsString>;

/// The process's non-secret configuration, read from its environment the
/// first time it is asked for.
pub fn settings() -> &'static Settings {
    static READ: OnceLock<Settings> = OnceLock::new();
    READ.get_or_init(|| Settings::read_with(&from_process))
}

/// The one read of the process's environment.
#[expect(
    clippy::disallowed_methods,
    reason = "the one home of the environment's reading (AGENTS.md, rule 27)"
)]
fn from_process(variable: Variable) -> Option<OsString> {
    std::env::var_os(variable.name())
}

/// A value that is set and not empty.
fn given(read: Reader<'_>, variable: Variable) -> Option<OsString> {
    read(variable).filter(|value| !value.is_empty())
}

/// An absolute path of the environment.
fn absolute(read: Reader<'_>, variable: Variable) -> Option<PathBuf> {
    read(variable)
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

/// A secret text: set and not empty, as UTF-8; read now, held by the caller.
pub fn secret(secret: Secret) -> Result<Option<HiddenText>, ConfigError> {
    secret_with(&from_process, secret)
}

/// [`secret`] from a reader.
pub fn secret_with(
    read: &dyn Fn(Variable) -> Option<OsString>,
    secret: Secret,
) -> Result<Option<HiddenText>, ConfigError> {
    let variable = secret.variable();
    given(read, variable)
        .map(|value| {
            value
                .into_string()
                .map(Hidden::new)
                .map_err(|_| ConfigError::NotUtf8 {
                    variable: variable.name(),
                })
        })
        .transpose()
}

/// The installation's key, read when it is taken: `None` when not set;
/// anything but 32 bytes in base64 (empty included) is an error.
pub fn installation_key() -> Result<Option<HiddenKey<KEY_BYTES>>, ConfigError> {
    installation_key_with(&from_process)
}

/// [`installation_key`] from a reader.
pub fn installation_key_with(
    read: &dyn Fn(Variable) -> Option<OsString>,
) -> Result<Option<HiddenKey<KEY_BYTES>>, ConfigError> {
    read(Variable::SecretKey)
        .map(|value| {
            value
                .into_string()
                .ok()
                .and_then(|text| key_from_base64(&text))
                .ok_or(ConfigError::NotAKey)
        })
        .transpose()
}

/// What `vibe serve` takes of the environment at start, in the order of its
/// start-up failures: the program's own TLS pair, the installation's key,
/// the platform database's address (set and text; `platform_db` judges its
/// form). The first that is wrong is the error. The trust file is judged by
/// `crate::trust`, which reads it. `main.rs` calls this first.
pub fn for_serve() -> Result<(), ConfigError> {
    for_serve_with(&from_process)
}

/// [`for_serve`] from a reader.
pub fn for_serve_with(read: Reader<'_>) -> Result<(), ConfigError> {
    Settings::read_with(read).tls?;
    installation_key_with(read)?;
    match secret_with(read, Secret::DatabaseUrl)? {
        Some(_) => Ok(()),
        None => Err(ConfigError::NotSet {
            variable: Variable::DatabaseUrl.name(),
        }),
    }
}

impl Settings {
    /// The settings `read` gives.
    pub fn read_with(read: Reader<'_>) -> Self {
        let tls = match (
            given(read, Variable::TlsCertFile),
            given(read, Variable::TlsKeyFile),
        ) {
            (None, None) => Ok(None),
            (Some(cert), Some(key)) => Ok(Some(TlsFiles {
                cert: PathBuf::from(cert),
                key: PathBuf::from(key),
            })),
            (Some(_), None) => Err(ConfigError::OneWithoutTheOther {
                set: Variable::TlsCertFile.name(),
                missing: Variable::TlsKeyFile.name(),
            }),
            (None, Some(_)) => Err(ConfigError::OneWithoutTheOther {
                set: Variable::TlsKeyFile.name(),
                missing: Variable::TlsCertFile.name(),
            }),
        };
        let browser = read(Variable::Browser)
            .map(|value| {
                value
                    .to_string_lossy()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            ca_file: given(read, Variable::CaFile).map(PathBuf::from),
            git_bindings: read(Variable::GitBindings).map(PathBuf::from),
            tls,
            log: LogSetting::read(read(Variable::Log).as_deref()),
            local_postgres_bin: given(read, Variable::LocalPostgresBin).map(PathBuf::from),
            local_postgres_mirror: mirror(read),
            browser,
            display: [Variable::Display, Variable::WaylandDisplay]
                .into_iter()
                .any(|variable| given(read, variable).is_some()),
            config_home: absolute(read, Variable::XdgConfigHome),
            data_home: absolute(read, Variable::XdgDataHome),
            home: absolute(read, Variable::Home),
            temp_dir: read(Variable::TmpDir).map_or_else(|| PathBuf::from("/tmp"), PathBuf::from),
            tool_path: read(Variable::Path).and_then(|paths| {
                std::env::join_paths(std::env::split_paths(&paths).filter(|p| p.is_absolute()))
                    .ok()
                    .filter(|path| !path.is_empty())
                    .map(OsString::into_boxed_os_str)
            }),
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

/// The address of `path` below the mirror `base`: the base's path without
/// its trailing slashes, then the path's segments, added as segments so that
/// nothing in the base can become part of the path. `None` when `base` is no
/// address a path can be put below. The one construction: the download
/// uses it, and [`mirror`] checks with it.
pub fn below_mirror(base: &str, path: &str) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    let trimmed = url.path().trim_end_matches('/').to_owned();
    url.set_path(&trimmed);
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(path.split('/'));
    Some(url.into())
}

/// The mirror: text, and an `http://` or `https://` address with a host,
/// with no fragment (it is never sent), such that the address of a file
/// below it is one the download can use (`hyper::Uri` reads it): what the
/// later steps cannot use is refused here, before any work begins, naming
/// the variable.
fn mirror(read: Reader<'_>) -> Result<Option<String>, ConfigError> {
    let variable = Variable::LocalPostgresMirror.name();
    let Some(value) = given(read, Variable::LocalPostgresMirror) else {
        return Ok(None);
    };
    let text = value
        .into_string()
        .map_err(|_| ConfigError::NotUtf8 { variable })?;
    let usable = match url::Url::parse(&text) {
        Ok(url) => {
            crate::scheme::Scheme::of(url.scheme()).is_some()
                && url.has_host()
                && url.fragment().is_none()
                && below_mirror(&text, "a/b")
                    .is_some_and(|below| below.parse::<hyper::Uri>().is_ok())
        }
        Err(_) => false,
    };
    if usable {
        Ok(Some(text))
    } else {
        Err(ConfigError::NotAnAddress { variable })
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

    fn table(pairs: &[(&str, &str)]) -> BTreeMap<String, OsString> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), OsString::from(*value)))
            .collect()
    }

    fn settings_of(pairs: &[(&str, &str)]) -> Settings {
        let table = table(pairs);
        Settings::read_with(&|variable| table.get(variable.name()).cloned())
    }

    fn serve_of(pairs: &[(&str, &str)]) -> Result<(), ConfigError> {
        let table = table(pairs);
        for_serve_with(&|variable| table.get(variable.name()).cloned())
    }

    fn secret_of(pairs: &[(&str, &str)], which: Secret) -> Result<Option<HiddenText>, ConfigError> {
        let table = table(pairs);
        secret_with(&|variable| table.get(variable.name()).cloned(), which)
    }

    fn key_of(pairs: &[(&str, &str)]) -> Result<Option<HiddenKey<KEY_BYTES>>, ConfigError> {
        let table = table(pairs);
        installation_key_with(&|variable| table.get(variable.name()).cloned())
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
    fn the_names_are_each_written_once_and_are_the_closed_set() {
        let mut names: Vec<&str> = Variable::ALL.iter().map(|v| v.name()).collect();
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all);
        assert_eq!(Login::Write.variable(), "VIBE_RESOURCE_WRITE_PASSWORD");
    }

    #[test]
    fn nothing_set_is_the_defaults() {
        let s = settings_of(&[]);
        assert_eq!(s.ca_file, None);
        assert_eq!(s.tls, Ok(None));
        assert_eq!(s.log, LogSetting::read(None));
        assert_eq!(s.log.least, LogLevel::Debug);
        assert!(s.browser.is_empty() && !s.display);
        assert_eq!(s.config_folder(), None);
        assert!(matches!(key_of(&[]), Ok(None)));
    }

    #[test]
    fn git_bindings_are_read_from_the_installation_environment() {
        for pairs in [
            &[][..],
            &[("VIBE_GIT_BINDINGS", "/private/git-bindings.json")][..],
        ] {
            let values = table(pairs);
            let observed = std::cell::Cell::new(None);
            let _settings = Settings::read_with(&|variable| {
                let value = values.get(variable.name());
                if variable.name() == "VIBE_GIT_BINDINGS" {
                    assert!(observed.replace(Some(value)).is_none());
                }
                value.cloned()
            });
            assert_eq!(observed.get(), Some(values.get("VIBE_GIT_BINDINGS")));
        }
    }

    #[test]
    fn tool_path_preserves_the_search_order_when_set() {
        for (pairs, expected) in [
            (&[][..], None),
            (&[("PATH", ":.:relative")][..], None),
            (&[("PATH", ".:/bin::other")][..], Some("/bin")),
            (&[("PATH", "/bin")][..], Some("/bin")),
            (&[("PATH", "/tools/bin:/bin")][..], Some("/tools/bin:/bin")),
        ] {
            assert_eq!(
                settings_of(pairs).tool_path.as_deref(),
                expected.map(OsStr::new)
            );
        }
    }

    #[test]
    fn a_key_is_32_bytes_in_base64_and_nothing_else_and_is_never_shown() {
        let good = STANDARD.encode([7_u8; KEY_BYTES]);
        let key = key_of(&[("VIBE_SECRET_KEY", &good)]).unwrap().unwrap();
        assert_eq!(key.expose(), &[7_u8; KEY_BYTES]);
        assert!(!format!("{key:?}").contains(&good));
        for bad in ["", "not base64 !!", "aGVsbG8="] {
            let problem = key_of(&[("VIBE_SECRET_KEY", bad)]).unwrap_err();
            assert_eq!(problem, ConfigError::NotAKey);
            assert!(!problem.to_string().contains("aGVsbG8"));
        }
    }

    #[test]
    fn the_tls_files_are_both_or_neither_and_empty_is_not_set() {
        assert_eq!(
            settings_of(&[("VIBE_TLS_CERT_FILE", ""), ("VIBE_TLS_KEY_FILE", "")]).tls,
            Ok(None)
        );
        let both = settings_of(&[("VIBE_TLS_CERT_FILE", "/c"), ("VIBE_TLS_KEY_FILE", "/k")]).tls;
        assert_eq!(
            both,
            Ok(Some(TlsFiles {
                cert: "/c".into(),
                key: "/k".into()
            }))
        );
        assert_eq!(
            settings_of(&[("VIBE_TLS_CERT_FILE", "/c")]).tls,
            Err(ConfigError::OneWithoutTheOther {
                set: "VIBE_TLS_CERT_FILE",
                missing: "VIBE_TLS_KEY_FILE"
            })
        );
        assert_eq!(
            settings_of(&[("VIBE_TLS_KEY_FILE", "/k")]).tls,
            Err(ConfigError::OneWithoutTheOther {
                set: "VIBE_TLS_KEY_FILE",
                missing: "VIBE_TLS_CERT_FILE"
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
        let secret = secret_of(
            &[("VIBE_OIDC_CLIENT_SECRET", "hunter2")],
            Secret::OidcClientSecret,
        )
        .unwrap()
        .unwrap();
        assert_eq!(secret.as_str(), "hunter2");
        assert!(!format!("{secret:?}").contains("hunter2"));
        assert!(matches!(
            secret_of(&[("VIBE_SETUP_CREDENTIAL", "")], Secret::SetupCredential),
            Ok(None)
        ));
        let read =
            |variable: Variable| (variable == Variable::ResourceWritePassword).then(non_utf8);
        let problem = secret_with(&read, Secret::Password(Login::Write)).unwrap_err();
        assert_eq!(
            problem,
            ConfigError::NotUtf8 {
                variable: "VIBE_RESOURCE_WRITE_PASSWORD"
            }
        );
        assert!(matches!(
            secret_with(&read, Secret::Password(Login::Read)),
            Ok(None)
        ));
    }

    #[test]
    fn serve_takes_the_tls_pair_then_the_key_then_the_database_in_that_order() {
        let url = ("VIBE_DATABASE_URL", "postgres://u:p@h/d");
        assert_eq!(serve_of(&[url]), Ok(()));
        assert_eq!(
            serve_of(&[]),
            Err(ConfigError::NotSet {
                variable: "VIBE_DATABASE_URL"
            })
        );
        assert_eq!(
            serve_of(&[("VIBE_SECRET_KEY", "no")]),
            Err(ConfigError::NotAKey)
        );
        assert!(matches!(
            serve_of(&[("VIBE_TLS_KEY_FILE", "/k"), ("VIBE_SECRET_KEY", "no")]),
            Err(ConfigError::OneWithoutTheOther { .. })
        ));
        let good = STANDARD.encode([1_u8; KEY_BYTES]);
        assert_eq!(serve_of(&[url, ("VIBE_SECRET_KEY", &good)]), Ok(()));
        let problem = serve_of(&[
            ("VIBE_DATABASE_URL", "postgres://u:hunter2@h/d"),
            ("VIBE_SECRET_KEY", "no"),
        ]);
        assert!(!format!("{problem:?}").contains("hunter2"));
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
    fn the_temporary_folder_is_tmpdir_as_set_else_tmp() {
        assert_eq!(settings_of(&[]).temp_dir, PathBuf::from("/tmp"));
        assert_eq!(
            settings_of(&[("TMPDIR", "/var/scratch")]).temp_dir,
            PathBuf::from("/var/scratch")
        );
        // As `std::env::temp_dir` takes it: set is set, even when empty.
        assert_eq!(settings_of(&[("TMPDIR", "")]).temp_dir, PathBuf::new());
    }

    #[test]
    fn the_browser_is_its_words_and_a_display_is_either_variable() {
        let s = settings_of(&[
            ("BROWSER", " firefox  --new-tab "),
            ("WAYLAND_DISPLAY", "w"),
        ]);
        assert_eq!(s.browser, ["firefox", "--new-tab"]);
        assert!(s.display);
        assert!(!settings_of(&[("DISPLAY", "")]).display);
    }

    #[test]
    fn a_mirror_the_download_cannot_use_is_refused_before_any_work() {
        // What `url::Url` takes as an address and what the download can use
        // (`hyper::Uri` reads the address of a file below it, and it has no
        // fragment) are not the same set: the first step is the narrower.
        let candidates = [
            "https://m.example/maven",
            "https://m.example/maven/",
            "https://m.example",
            "http://127.0.0.1:8080/m",
            "http://[::1]:9000/m",
            "https://u:p@m.example/m",
            "https://m.example/a%20b",
            "https://m.example/a b",
            "https://m.example/a|b",
            "https://m.example/a{b}",
            "https://m.example/a^b",
            "https://m.example/a`b",
            "https://m.example/\u{e9}",
            "https://m.example/%zz",
            "https://m.example/m#frag",
            "https://m.example/m#",
            "https://m.example/m?x=1",
            "https://m.example/m?x=1#f",
            "https://m_x.example/m",
            "https://m.example:0/m",
            "https://m.example./m",
            "https://\u{e9}.example/m",
            "https://m.example/m\\n",
            "https://m.example\\m",
            "https://a.example/m/../n",
        ];
        let mut refused_by_the_later_steps = Vec::new();
        for text in candidates {
            let url_takes = url::Url::parse(text).is_ok_and(|u| u.has_host());
            let settings = settings_of(&[("VIBE_LOCAL_POSTGRES_MIRROR", text)]);
            let accepted = settings.local_postgres_mirror == Ok(Some(text.to_owned()));
            if accepted {
                // Whatever is accepted is an address the later steps read.
                let below = below_mirror(text, "io/zonky/a.jar").unwrap();
                assert!(below.parse::<hyper::Uri>().is_ok(), "{text}");
                assert!(!below.contains('#'), "{text}");
            } else if url_takes {
                refused_by_the_later_steps.push(text);
            }
        }
        // The table's own claim: a fragment is refused, and so is every
        // other text `Url` takes and `Uri` does not.
        // Of these 25, the only texts `Url` takes that are refused are the
        // three with a fragment: `Url` writes every other one (a space, `|`,
        // `{`, a non-ASCII letter, an underscore in the host) in a form `Uri`
        // reads.
        assert_eq!(
            refused_by_the_later_steps,
            [
                "https://m.example/m#frag",
                "https://m.example/m#",
                "https://m.example/m?x=1#f"
            ]
        );
    }

    #[test]
    fn the_mirror_is_text_and_an_http_address_with_a_host_and_empty_is_not_set() {
        let s = settings_of(&[
            ("VIBE_LOCAL_POSTGRES_BIN", ""),
            ("VIBE_LOCAL_POSTGRES_MIRROR", ""),
        ]);
        assert_eq!(
            (s.local_postgres_bin, s.local_postgres_mirror),
            (None, Ok(None))
        );
        let s = settings_of(&[("VIBE_LOCAL_POSTGRES_MIRROR", "https://m.example/maven")]);
        assert_eq!(
            s.local_postgres_mirror,
            Ok(Some("https://m.example/maven".to_owned()))
        );
        for bad in ["m.example", "ftp://m.example", "https://", "not a url"] {
            let s = settings_of(&[("VIBE_LOCAL_POSTGRES_MIRROR", bad)]);
            assert_eq!(
                s.local_postgres_mirror,
                Err(ConfigError::NotAnAddress {
                    variable: "VIBE_LOCAL_POSTGRES_MIRROR"
                }),
                "{bad}"
            );
        }
        let s = Settings::read_with(&|variable| {
            (variable == Variable::LocalPostgresMirror).then(non_utf8)
        });
        assert_eq!(
            s.local_postgres_mirror,
            Err(ConfigError::NotUtf8 {
                variable: "VIBE_LOCAL_POSTGRES_MIRROR"
            })
        );
    }
}

//! The credential file on the Builder's machine (blackbox/CONTRACT.md, "The
//! tool: The credential").
//!
//! - The folder is `$XDG_CONFIG_HOME/vibe/` when that variable holds an
//!   absolute path, else `$HOME/.config/vibe/`. When it is not there it is made
//!   with mode `0700` (set again after making, whatever the umask).
//! - The file is written whole to a file of its own in the folder, made new
//!   with mode `0600` (set again on the open file, whatever the umask),
//!   synced, then renamed over the old one: a crash leaves the old file or
//!   the new one, never half of one, and the file is never readable by
//!   anyone else, whatever mode an earlier file had.
//! - The credential is a [`Secret`], which does not print. Problems name
//!   the path and never repeat what the file holds.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::client::{Installation, Route};
use super::theirs::Theirs;
use crate::registry::is_dns_label;

/// The file's name in the folder.
const FILE_NAME: &str = "tool-credential.json";

/// What the file is written to first, in the same folder.
const TEMPORARY_NAME: &str = "tool-credential.json.new";

/// The form of the file this program writes.
const FORM: u32 = 1;

/// The largest file read: far above what the tool writes.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// The shortest and longest credential text taken from the installation or
/// the file.
const CREDENTIAL_LENGTH: std::ops::RangeInclusive<usize> = 43..=512;

/// A tool credential's text on the Builder's machine. No `Debug`, no
/// `Display`: it is read only to be sent, through [`Secret::expose`].
pub struct Secret(String);

impl Secret {
    /// The text, if it can be a credential: 43 to 512 characters of
    /// letters, digits, `-` and `_`.
    pub fn new(text: String) -> Option<Self> {
        let fits = CREDENTIAL_LENGTH.contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        fits.then_some(Self(text))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// What the tool keeps after signing in.
pub struct Kept {
    /// Checked: DNS labels joined by dots.
    pub domain: String,
    /// How the installation is reached: kept so that every later command
    /// reaches it the same way.
    pub route: Route,
    /// As the installation said.
    pub user: Theirs,
    pub groups: Vec<Theirs>,
    pub credential: Secret,
    /// RFC 3339, as the installation said.
    pub expires_at: Theirs,
    /// Signed in through the browser (OIDC), not with the stand-in.
    pub through_browser: bool,
}

impl Kept {
    /// The installation this is kept for.
    pub fn at(&self) -> Installation<'_> {
        Installation {
            domain: &self.domain,
            route: self.route,
        }
    }
}

/// How an installation is reached over HTTPS, in the file.
#[derive(Serialize, Deserialize)]
struct Https {
    port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resolve: Option<IpAddr>,
}

/// The file as written, borrowed from what is kept.
#[derive(Serialize)]
struct Written<'a> {
    form: u32,
    domain: &'a str,
    /// Plain HTTP to this loopback address; or, without it, [`Https`].
    #[serde(skip_serializing_if = "Option::is_none")]
    connect: Option<SocketAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    https: Option<Https>,
    user: &'a Theirs,
    groups: &'a [Theirs],
    credential: &'a str,
    expires_at: &'a Theirs,
    through_browser: bool,
}

/// The file as read.
#[derive(Deserialize)]
struct OnDisk {
    form: u32,
    domain: String,
    /// A file written before HTTPS has this alone.
    #[serde(default)]
    connect: Option<SocketAddr>,
    #[serde(default)]
    https: Option<Https>,
    user: Theirs,
    groups: Vec<Theirs>,
    credential: String,
    expires_at: Theirs,
    /// Absent in a file written before the sign-in through the browser.
    #[serde(default)]
    through_browser: bool,
}

/// What reading found.
pub enum Found {
    /// No file: not signed in.
    Nothing,
    Kept(Kept),
}

/// Why the credential file or its folder cannot be used. Each sentence says
/// what to do next; none holds the credential.
#[derive(Debug, thiserror::Error)]
pub enum Problem {
    #[error(
        "neither XDG_CONFIG_HOME nor HOME is an absolute path, so the tool has no folder to keep its credential in: set HOME, then run the command again"
    )]
    NoFolder,
    #[error(
        "the credential file {} cannot be read ({error}): make it readable by you, or remove it and run `vibe sign-in` again",
        path.display()
    )]
    CannotRead { path: PathBuf, error: io::Error },
    #[error(
        "the credential file {} does not hold what `vibe sign-in` wrote there: remove it, then run `vibe sign-in` again",
        path.display()
    )]
    Garbled { path: PathBuf },
    #[error(
        "the credential folder {} {what} ({error}): make it a folder you can write, then run `vibe sign-in` again",
        folder.display()
    )]
    Folder {
        folder: PathBuf,
        what: &'static str,
        error: io::Error,
    },
    #[error(
        "the credential folder {} cannot be made: something that is not a folder is there; move it away, then run `vibe sign-in` again",
        folder.display()
    )]
    NotAFolder { folder: PathBuf },
    #[error(
        "the credential file {} cannot be written ({error}): make its folder writable by you, then run `vibe sign-in` again",
        path.display()
    )]
    CannotWrite { path: PathBuf, error: io::Error },
    #[error(
        "the credential file {} cannot be removed ({error}): make its folder writable by you, then run `vibe sign-out` again",
        path.display()
    )]
    CannotRemove { path: PathBuf, error: io::Error },
}

/// Where the credential is kept.
pub struct Place {
    folder: PathBuf,
}

impl Place {
    /// The folder from the environment; a message when there is none.
    pub fn from_environment() -> Result<Self, Problem> {
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
            let config = PathBuf::from(config);
            if config.is_absolute() {
                return Ok(Self {
                    folder: config.join("vibe"),
                });
            }
        }
        match std::env::var_os("HOME").map(PathBuf::from) {
            Some(home) if home.is_absolute() => Ok(Self {
                folder: home.join(".config").join("vibe"),
            }),
            _ => Err(Problem::NoFolder),
        }
    }

    pub fn file(&self) -> PathBuf {
        self.folder.join(FILE_NAME)
    }

    /// Reads what is kept.
    pub fn read(&self) -> Result<Found, Problem> {
        let path = self.file();
        let mut bytes = Vec::new();
        let read = File::open(&path).and_then(|file| {
            file.take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map(drop)
        });
        match read {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Found::Nothing),
            Err(error) => {
                return Err(Problem::CannotRead { path, error });
            }
        }
        let garbled = || Problem::Garbled { path: path.clone() };
        if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_FILE_BYTES) {
            return Err(garbled());
        }
        let on_disk: OnDisk = serde_json::from_slice(&bytes).map_err(|_| garbled())?;
        let route = match (on_disk.connect, on_disk.https) {
            (Some(connect), None) if connect.ip().is_loopback() && connect.port() != 0 => {
                Route::Plain(connect)
            }
            (None, Some(Https { port, resolve })) if port != 0 => Route::Https { port, resolve },
            _ => return Err(garbled()),
        };
        if on_disk.form != FORM
            || on_disk.domain.is_empty()
            || !on_disk.domain.split('.').all(is_dns_label)
        {
            return Err(garbled());
        }
        let credential = Secret::new(on_disk.credential).ok_or_else(garbled)?;
        Ok(Found::Kept(Kept {
            domain: on_disk.domain,
            route,
            user: on_disk.user,
            groups: on_disk.groups,
            credential,
            expires_at: on_disk.expires_at,
            through_browser: on_disk.through_browser,
        }))
    }

    /// Makes the folder if it is not there; a message naming it otherwise.
    pub fn prepare(&self) -> Result<(), Problem> {
        let folder = &self.folder;
        let problem = |what: &'static str, error: io::Error| Problem::Folder {
            folder: folder.clone(),
            what,
            error,
        };
        match fs::metadata(folder) {
            Ok(meta) if meta.is_dir() => Ok(()),
            Ok(_) => Err(Problem::NotAFolder {
                folder: folder.clone(),
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(folder)
                    .map_err(|e| problem("cannot be made", e))?;
                fs::set_permissions(folder, Permissions::from_mode(0o700))
                    .map_err(|e| problem("cannot be made private", e))
            }
            Err(error) => Err(problem("cannot be reached", error)),
        }
    }

    /// Writes `kept` in place of what was kept, whole or not at all. The
    /// folder must have been prepared.
    pub fn write(&self, kept: &Kept) -> Result<(), Problem> {
        let path = self.file();
        let temporary = self.folder.join(TEMPORARY_NAME);
        let problem = |error: io::Error| Problem::CannotWrite {
            path: path.clone(),
            error,
        };
        let mut text = serde_json::to_vec(&Written {
            form: FORM,
            domain: &kept.domain,
            connect: match kept.route {
                Route::Plain(connect) => Some(connect),
                Route::Https { .. } => None,
            },
            https: match kept.route {
                Route::Plain(_) => None,
                Route::Https { port, resolve } => Some(Https { port, resolve }),
            },
            user: &kept.user,
            groups: &kept.groups,
            credential: kept.credential.expose(),
            expires_at: &kept.expires_at,
            through_browser: kept.through_browser,
        })
        .map_err(|e| problem(io::Error::other(e.to_string())))?;
        text.push(b'\n');
        // What a crash between writing and renaming left.
        match fs::remove_file(&temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(problem(error)),
        }
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut file| {
                file.set_permissions(Permissions::from_mode(0o600))?;
                file.write_all(&text)?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&temporary, &path));
        if let Err(error) = written {
            drop(fs::remove_file(&temporary));
            return Err(problem(error));
        }
        // The rename itself made lasting; a folder that cannot be synced
        // leaves the file written all the same.
        if let Ok(folder) = File::open(&self.folder) {
            drop(folder.sync_all());
        }
        Ok(())
    }

    /// Removes what is kept; `false` when there was nothing.
    pub fn remove(&self) -> Result<bool, Problem> {
        let path = self.file();
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(Problem::CannotRemove { path, error }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;

    use super::Problem;

    /// The sentences are those the HEAD readers returned as `String`s.
    #[test]
    fn each_problem_is_the_sentence_it_was() {
        let path = PathBuf::from("/h/vibe/tool-credential.json");
        let folder = PathBuf::from("/h/vibe");
        let io_error = || io::Error::other("disk said no");
        let cases = [
            (
                Problem::NoFolder,
                "neither XDG_CONFIG_HOME nor HOME is an absolute path, so the tool has no folder to keep its credential in: set HOME, then run the command again",
            ),
            (
                Problem::CannotRead {
                    path: path.clone(),
                    error: io_error(),
                },
                "the credential file /h/vibe/tool-credential.json cannot be read (disk said no): make it readable by you, or remove it and run `vibe sign-in` again",
            ),
            (
                Problem::Garbled { path: path.clone() },
                "the credential file /h/vibe/tool-credential.json does not hold what `vibe sign-in` wrote there: remove it, then run `vibe sign-in` again",
            ),
            (
                Problem::Folder {
                    folder: folder.clone(),
                    what: "cannot be made",
                    error: io_error(),
                },
                "the credential folder /h/vibe cannot be made (disk said no): make it a folder you can write, then run `vibe sign-in` again",
            ),
            (
                Problem::NotAFolder { folder },
                "the credential folder /h/vibe cannot be made: something that is not a folder is there; move it away, then run `vibe sign-in` again",
            ),
            (
                Problem::CannotWrite {
                    path: path.clone(),
                    error: io_error(),
                },
                "the credential file /h/vibe/tool-credential.json cannot be written (disk said no): make its folder writable by you, then run `vibe sign-in` again",
            ),
            (
                Problem::CannotRemove {
                    path,
                    error: io_error(),
                },
                "the credential file /h/vibe/tool-credential.json cannot be removed (disk said no): make its folder writable by you, then run `vibe sign-out` again",
            ),
        ];
        for (problem, expected) in cases {
            assert_eq!(problem.to_string(), expected);
        }
    }
}

//! The load of a project's bundle as the tool says it (blackbox/CONTRACT.md,
//! "A Version is made only of a bundle that loads"): `vibe check`'s `load`
//! check, which builds the project as `vibe deploy` builds it and loads the
//! bundle once in an engine process on the Builder's machine, and the places
//! of a refused load in the project, through the source map the tooling
//! wrote beside the bundle (kept on the Builder's machine, never sent), for
//! the check, `vibe deploy` and the local run alike. A project whose SDK is
//! from before that ticket ([`Places::BundleOnly`]) is asked for no map and
//! no positions, and its refusals say the bundle's places only.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::Ending;
use super::check::{Found, Manifest, Packages, Places};
use super::child::Kept as KeptOutput;
use super::deploy::{self, Bundled};
use super::project_tools::{Cx, TEXT_BYTES, Who, tool_failed};
use super::theirs::Theirs;
use super::wire::Notice;
use crate::boundary::{LoadLimit, LoadReason};
use crate::gateway::{Gateway, NoRequestGateway};
use crate::load::{LoadMembers, Loading, PrintedLine, Refusal};
use crate::open::Open;
use crate::registry::ApplicationName;
use crate::runner::{self, RequestRunner};
use crate::user::{User, UserId};

/// The check that loads the bundle.
pub(super) const CHECK: &str = "load";

/// The name of the source map in a command's own folder.
const MAP_FILE: &str = "bundle.map.json";

/// How long the engine processes of the check are given to end.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// The most the tooling's `positions` command is given to map a place.
pub(super) const MAPPING_TIMEOUT: Duration = Duration::from_secs(10);

/// The user the check loads the bundle as: nobody of the installation (no
/// request is made, and every call is refused).
const LOADED_BY: &str = "builder";

/// Where the source map of a bundle built in the command's own folder `own`
/// goes; none when the project's SDK makes none.
pub(super) fn source_map(packages: &Packages, own: &Path) -> Option<PathBuf> {
    match packages.places {
        Places::InProject => Some(own.join(MAP_FILE)),
        Places::BundleOnly => None,
    }
}

/// A bundle built, with its source map when the SDK makes one.
pub(super) struct Built {
    pub bundle: String,
    /// In the command's own folder.
    pub map: Option<PathBuf>,
}

/// What maps a bundle's places to the project's: the tooling and the map
/// (none: the SDK maps no place, and the bundle's places are said).
pub(super) struct Mapper<'a> {
    pub cx: &'a Cx<'a>,
    pub tooling: &'a Path,
    pub map: Option<&'a Path>,
    /// The limit on one mapping call; none when the caller's own limit
    /// covers it.
    pub timeout: Option<Duration>,
}

/// The project built, with its source map in the command's own folder when
/// the SDK makes one; a project that does not build is the `build-failed`
/// problems of `load` in `found`, one for each of the tooling's errors.
async fn build(
    cx: &Cx<'_>,
    packages: &Packages,
    found: &mut Found,
    who: &Who,
) -> Result<Option<Built>, Ending> {
    let map = source_map(packages, cx.own);
    match deploy::bundled(cx, packages, map.as_deref(), who).await? {
        Bundled::Built(bundle) => Ok(Some(Built { bundle, map })),
        Bundled::BuildFailed { said, errors } => {
            let message = format!(
                "{}: esbuild cannot bundle it; correct what the error names, then run {} again",
                said.as_deref().unwrap_or("The project does not build"),
                who.command
            );
            if errors.is_empty() {
                found.problems.push(
                    Notice::new("build-failed", message.as_str())
                        .found_by(CHECK)
                        .with_all(&BuildPlace::default()),
                );
            }
            for error in errors {
                let read: BuildError = error.to().unwrap_or_default();
                found.problems.push(
                    Notice::new("build-failed", format!("{message} ({})", read.message))
                        .found_by(CHECK)
                        .with_all(&BuildPlace {
                            file: read.file,
                            line: read.line,
                            column: None,
                        }),
                );
            }
            Ok(None)
        }
    }
}

/// One error of the tooling's build, as it gives it.
#[derive(Default, Deserialize)]
struct BuildError {
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    line: Option<u64>,
    #[serde(default)]
    message: String,
}

/// The place of a `build-failed` problem: the tooling's, which has no
/// column.
#[derive(Default, Serialize)]
struct BuildPlace {
    file: Option<String>,
    line: Option<u64>,
    column: Option<u64>,
}

/// The `load` check: the project built (its `build-failed` problems when it
/// does not build) and its bundle loaded here, in an engine process, under
/// the limits of a request; a bundle that does not load is one problem.
/// What it built is given back, for `vibe deploy` to send.
pub(super) async fn check(
    cx: &Cx<'_>,
    packages: &Packages,
    manifest: &Manifest,
    found: &mut Found,
    who: &Who,
) -> Result<Option<Built>, Ending> {
    let Some(built) = build(cx, packages, found, who).await? else {
        return Ok(None);
    };
    // The records of the engine processes go to the command's own folder,
    // never to the terminal or the project.
    if let Ok(file) = crate::disk::private_file(OpenOptions::new().create(true).append(true))
        .open(cx.own.join("vibe.log"))
    {
        crate::log::to_file(file);
    }
    let loading = load_here(manifest, &built.bundle, who).await?;
    match loading {
        Loading::Loaded => {}
        Loading::Refused(refusal) => {
            let mapper = Mapper {
                cx,
                tooling: &packages.tooling,
                map: built.map.as_deref(),
                timeout: None,
            };
            found.problems.push(problem(&mapper, &refusal).await);
            return Ok(None);
        }
        Loading::Unavailable => {
            return Err(tool_failed(
                who.command,
                "could not start an engine process to load the bundle",
                who,
            ));
        }
    }
    Ok(Some(built))
}

/// `bundle` loaded once in an engine process started here, as the local run
/// starts one.
async fn load_here(manifest: &Manifest, bundle: &str, who: &Who) -> Result<Loading, Ending> {
    let failed = |what: &str| tool_failed(who.command, what, who);
    let name = ApplicationName::shaped(&manifest.name)
        .map_err(|_| failed("has a Manifest whose name the platform does not take"))?;
    let user = User::new(
        UserId::new(LOADED_BY).map_err(|_| failed("has no user to load the bundle as"))?,
        Vec::new(),
    );
    let gateway: Arc<dyn Gateway> = Arc::new(NoRequestGateway);
    // The `load` check runs under the defaults (blackbox/CONTRACT.md,
    // "Limits per request: The local run").
    let runner = RequestRunner::start(
        &runner::Limits::for_one_load(),
        crate::limits::Current::fixed(crate::limits::LimitSet::DEFAULTS),
        &gateway,
        Arc::new(crate::shares::Mentions::default()),
    )
    .map_err(|error| failed(&format!("cannot start an engine process ({error})")))?;
    let loading = runner.load_bundle(&name, None, &user, bundle).await;
    runner.stop(STOP_WAIT).await;
    Ok(loading)
}

/// What the tooling's `positions` answers: the place in the project and the
/// error with the project's places; nothing when it cannot say.
#[derive(Default, Deserialize)]
struct Mapped {
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    line: Option<u64>,
    #[serde(default)]
    column: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

/// What `positions` is asked.
#[derive(Serialize)]
struct Asked<'a> {
    line: Option<u64>,
    column: Option<u64>,
    error: Option<&'a str>,
}

impl Mapper<'_> {
    /// The bundle's place and the error's stack mapped to the project's;
    /// nothing mapped when the SDK maps no place or the tooling cannot say.
    async fn mapped(&self, asked: &Asked<'_>) -> Mapped {
        let Some(map) = self.map else {
            return Mapped::default();
        };
        let Ok(asked) = serde_json::to_string(asked) else {
            return Mapped::default();
        };
        let args = [
            self.tooling.as_os_str(),
            OsStr::new("positions"),
            map.as_os_str(),
            OsStr::new(&asked),
        ];
        let running = self.cx.run(
            &args,
            KeptOutput::up_to(TEXT_BYTES),
            KeptOutput::up_to(TEXT_BYTES),
        );
        let ran = match self.timeout {
            Some(limit) => match tokio::time::timeout(limit, running).await {
                Ok(ran) => ran,
                Err(_) => return Mapped::default(),
            },
            None => running.await,
        };
        match ran {
            Ok(ran) if ran.status.success() => Open::read(ran.out.bytes())
                .ok()
                .and_then(|open| open.to::<Mapped>().ok())
                .unwrap_or_default(),
            _ => Mapped::default(),
        }
    }
}

/// The members of a refused load as the tool says them: `file`, `line` and
/// `column` in the project (null when there is no place, or it cannot be
/// mapped), the refusal's own members (`error` with the project's places,
/// `name`, `limit`, `printed`), and the bundle's place as `bundle_line` and
/// `bundle_column`. A problem of the check and the ending of a refusal are
/// both this, written as it is.
#[derive(Serialize)]
pub(super) struct Placed<'a> {
    file: Option<String>,
    line: Option<u64>,
    column: Option<u64>,
    #[serde(flatten)]
    of: PlacedOf<'a>,
    printed: &'a [PrintedLine],
    /// Whether the project's SDK maps places (not written).
    #[serde(skip)]
    places: Places,
}

/// The members of [`Placed`] that its reason has.
#[derive(Serialize)]
#[serde(untagged)]
enum PlacedOf<'a> {
    /// `load-syntax-error` and `load-threw`.
    Thrown {
        error: String,
        bundle_line: Option<u64>,
        bundle_column: Option<u64>,
    },
    /// `load-not-defined`.
    NotDefined {
        error: String,
        name: Option<&'a str>,
        bundle_line: Option<u64>,
        bundle_column: Option<u64>,
    },
    /// `load-not-finished`.
    NotFinished { limit: LoadLimit },
    /// `load-no-handler`.
    NoHandler {},
}

/// A refusal's error and its place in the bundle, as the API gave them.
struct InTheBundle<'a> {
    error: &'a str,
    line: Option<u64>,
    column: Option<u64>,
}

/// The members of a refused load placed in the project.
async fn placed<'a>(mapper: &Mapper<'_>, members: &'a LoadMembers) -> Placed<'a> {
    let thrown = match members {
        LoadMembers::Thrown(m) => Some(InTheBundle {
            error: &m.error,
            line: m.line,
            column: m.column,
        }),
        LoadMembers::NotDefined(m) => Some(InTheBundle {
            error: &m.error,
            line: m.line,
            column: m.column,
        }),
        LoadMembers::NotFinished(_) | LoadMembers::NoHandler(_) => None,
    };
    let mapped = match &thrown {
        Some(at) => {
            mapper
                .mapped(&Asked {
                    line: at.line,
                    column: at.column,
                    error: Some(at.error),
                })
                .await
        }
        None => Mapped::default(),
    };
    // A place in the project is said whole, or not at all.
    let whole = mapped.file.is_some() && mapped.line.is_some() && mapped.column.is_some();
    let Mapped {
        file,
        line,
        column,
        error: mapped_error,
    } = mapped;
    let error = |at: &InTheBundle<'_>| mapped_error.clone().unwrap_or_else(|| at.error.to_owned());
    let of = match (members, &thrown) {
        (LoadMembers::NotDefined(m), Some(at)) => PlacedOf::NotDefined {
            error: error(at),
            name: m.name.as_deref(),
            bundle_line: at.line,
            bundle_column: at.column,
        },
        (_, Some(at)) => PlacedOf::Thrown {
            error: error(at),
            bundle_line: at.line,
            bundle_column: at.column,
        },
        (LoadMembers::NotFinished(m), None) => PlacedOf::NotFinished { limit: m.limit },
        (_, None) => PlacedOf::NoHandler {},
    };
    Placed {
        file: file.filter(|_| whole),
        line: line.filter(|_| whole),
        column: column.filter(|_| whole),
        of,
        printed: members.printed(),
        places: if mapper.map.is_some() {
            Places::InProject
        } else {
            Places::BundleOnly
        },
    }
}

/// `vibe check`'s problem of a refused load.
pub(super) async fn problem(mapper: &Mapper<'_>, refusal: &Refusal) -> Notice {
    let members = refusal.members();
    let placed = placed(mapper, &members).await;
    let mut notice = Notice::new(refusal.reason().word(), refusal.message())
        .found_by(CHECK)
        .with_all(&placed);
    notice.said = Some(details(&placed));
    notice
}

/// The ending of a refused load (the installation's refusal in `vibe
/// deploy`, the local run's in `vibe request`): exit code 1, the refusal's
/// reason and message, and the members a problem of the check has.
pub(super) async fn refused(
    mapper: &Mapper<'_>,
    reason: LoadReason,
    message: &str,
    members: &LoadMembers,
) -> Ending {
    let placed = placed(mapper, members).await;
    let text = format!("{}\n{}", Theirs::from(message), details(&placed));
    deploy::detailed(super::Exit::Failed, reason.word(), message, &placed, text)
}

/// The words below a refused load's sentence: the error's message,
/// `file:line:column` (or the bundle's line and column, and, for an SDK that
/// maps no place, that it is from before the places in the project), and the
/// lines the load printed.
fn details(placed: &Placed<'_>) -> String {
    let mut text = String::new();
    let (error, bundle) = match &placed.of {
        PlacedOf::Thrown {
            error,
            bundle_line,
            bundle_column,
        }
        | PlacedOf::NotDefined {
            error,
            bundle_line,
            bundle_column,
            ..
        } => (Some(error.as_str()), bundle_line.zip(*bundle_column)),
        PlacedOf::NotFinished { .. } | PlacedOf::NoHandler {} => (None, None),
    };
    if let Some(error) = error {
        let first = error.lines().next().unwrap_or_default();
        text.push_str(&format!("  {}\n", Theirs::from(first)));
    }
    match (&placed.file, placed.line, placed.column) {
        (Some(file), Some(line), Some(column)) => text.push_str(&format!(
            "  at {}:{line}:{column}\n",
            Theirs::from(file.as_str())
        )),
        _ => {
            if let Some((line, column)) = bundle {
                text.push_str(&format!("  at the bundle's line {line}, column {column}\n"));
                if placed.places == Places::BundleOnly {
                    text.push_str(&format!(
                        "  The project's SDK (@vm/sdk) is from before the places in the project, so the bundle's are said; the SDK this vibe carries maps them. {}\n",
                        super::sdk::UPDATE
                    ));
                }
            }
        }
    }
    if !placed.printed.is_empty() {
        text.push_str("  What it printed while it loaded:\n");
        for line in placed.printed {
            text.push_str(&format!(
                "    [{}] {}\n",
                line.level.word(),
                Theirs::from(line.message.as_str())
            ));
        }
    }
    text
}

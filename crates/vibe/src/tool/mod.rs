//! The tool: the same program run on a Builder's machine by their Coding
//! agent (ADR 0006, ADR 0015; blackbox/CONTRACT.md, "The tool").
//!
//! `vibe sign-in` (through the browser: [`browser`]), `vibe admin
//! connect-oidc` ([`admin`]), `vibe sign-out`, `vibe whoami`, `vibe resources`, `vibe
//! applications`, `vibe pull` ([`pull`]), `vibe new` ([`new`]), `vibe check`
//! ([`check`]), `vibe generate` ([`generate`]), `vibe deploy` ([`deploy`]),
//! `vibe versions` and `vibe go-back` ([`versions`]), `vibe logs` ([`logs`]),
//! `vibe show`, `vibe share`, `vibe unshare` and `vibe contributors` ([`sharing`]),
//! each with `--json`. Each command is one short run on one
//! thread: a current-thread runtime, at most a few requests to the
//! installation ([`client`]), the credential file ([`credential_file`]), and
//! an [`Ending`] whose exit code says what kind of ending it was:
//!
//! - `0` done; `1` failed; `2` the command line is wrong (clap's, and the
//!   checks below); `3` refused, or waiting for the Builder; `4` not signed
//!   in.
//!
//! Every message says what to do next. None holds the credential. Without
//! `--json`, text that came from the installation reaches words only through
//! [`Theirs`], which escapes control characters. Output is written through
//! handles whose errors are taken: a closed standard output or standard
//! error ends the command, never with a panic.

/// Appends a formatted line to a `String`.
macro_rules! say {
    ($text:expr, $($arg:tt)*) => {{
        $text.push_str(&format!($($arg)*));
        $text.push('\n');
    }};
}

/// Appends formatted text to a `String`.
macro_rules! put {
    ($text:expr, $($arg:tt)*) => {
        $text.push_str(&format!($($arg)*))
    };
}

mod admin;
mod administrators;
mod argument;
mod browser;
mod capabilities;
mod check;
use crate::child;
mod client;
mod credential_file;
mod data_loss;
mod deploy;
mod docs;
mod drift;
mod drizzle;
mod generate;
mod groups;
mod jobs;
mod limits;
mod load;
mod local;
mod logs;
pub mod mcp;
mod new;
mod outbound;
mod project_tools;
mod pull;
mod retention;
mod sdk;
mod secrets;
mod sharing;
mod source;
mod static_build;
mod static_folder;
mod template;
mod test_users;
mod theirs;
mod versions;
mod wire;

pub use admin::{AdminArgs, usage_problem as admin_usage_problem};
pub use administrators::WhoArgs;
pub use check::CheckArgs;
pub use child::{
    GUARD_CHILDREN_FLAG, PROCESS_GUARD_FLAG, guard_children_in_this_process, run_process_guard,
};
pub use deploy::DeployArgs;
pub use generate::GenerateArgs;
pub use jobs::JobsArgs;
pub use limits::{LimitResetArgs, LimitSetArgs, LimitsAdminArgs, LimitsAdminCommand, LimitsArgs};
pub use local::{
    ChangeHistoryArgs, DevArgs, LocalArgs, LocalCommand, OperationLogArgs, RequestArgs, ResetArgs,
};
pub use logs::LogsArgs;
pub use new::NewArgs;
pub use outbound::{OutboundAdminArgs, OutboundAdminCommand, OutboundArgs, OutboundChangeArgs};
pub use pull::PullArgs;
pub use retention::{
    RetentionAdminArgs, RetentionAdminCommand, RetentionArgs, RetentionResetArgs, RetentionSetArgs,
};
pub use sdk::{SdkArgs, SdkCommand};
pub use secrets::SecretsArgs;
pub use sharing::{ChangeArgs, ContributorsArgs, ContributorsCommand, SharedWith, ShowArgs};
pub use versions::{GoBackArgs, VersionsArgs};

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bytes::Bytes;
use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};

use self::wire::{ListedResourceOutput, ResourcesOutput};
use crate::answer::{ErrorBody, ErrorWords, NoExtras};
use crate::api::wire::{ListedApplicationsView, Refusal, ResourcesView};
use crate::api_path::{ApiPath, ApiTarget};
use crate::hidden::HiddenText;
use crate::oidc::directory::NamedGroup;
use crate::open::{Open, OpenError};
use crate::origin::HTTPS_PORT;
use crate::resources::ResourceKind;
use crate::user::GroupsNotice;
use argument::Rejected;
use authz::AccessLevel;
use client::{Failure, Installation, Reply, Route, Sign};
use credential_file::{Found, Kept, Place, Secret};
use theirs::Theirs;
use wire::{Amendable, Report};

use crate::registry::is_dns_label;
use crate::sign_in::{MAX_STAND_IN_VALUE_BYTES, SignInWay};

/// What `vibe --help` says about exit codes.
pub const EXIT_CODES: &str = "\
Exit codes:
  0  done
  1  failed: the installation cannot be reached, it answered something unexpected, or a file cannot be read or written
  2  the command line is wrong
  3  refused, or waiting for the Builder: the platform said no, or the next step is a person's (the message says whose and what)
  4  not signed in (no credential, or one that expired or was signed out): run vibe sign-in, then the command again

With --json, standard output is one JSON object; a command that does not end with 0 prints { \"error\": { \"reason\", \"message\" } } there.";

/// `--json`, which every command of the tool takes. The flag is the command
/// line's contract; what is read after parsing is [`Output::format`].
#[derive(clap::Args)]
pub struct Output {
    /// Print exactly one JSON object on standard output.
    #[arg(long)]
    pub json: bool,
}

/// What a command prints on standard output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Words for a person.
    Words,
    /// JSON.
    Json,
}

impl Output {
    pub fn format(&self) -> Format {
        if self.json {
            Format::Json
        } else {
            Format::Words
        }
    }
}

/// `vibe sign-in`.
#[derive(clap::Args)]
pub struct SignInArgs {
    /// The installation's domain: the tool speaks HTTPS to api.<domain>.
    #[arg(long, value_parser = domain)]
    pub domain: String,
    #[command(flatten)]
    pub reach: Reach,
    /// Development only, while sign-in is the stand-in: the User to sign in
    /// as.
    #[arg(long, value_parser = stand_in_value)]
    pub stand_in_user: Option<String>,
    /// Development only: the User's Groups, comma-separated.
    #[arg(long, value_parser = stand_in_value, requires = "stand_in_user")]
    pub stand_in_groups: Option<String>,
    /// Do not open a browser here: show an address to open on any device,
    /// and a check code to type there.
    #[arg(long)]
    pub no_browser: bool,
    /// How long to wait for the sign-in in the browser, in seconds.
    #[arg(
        long,
        default_value = "300",
        value_parser = clap::builder::TypedValueParser::map(clap::value_parser!(u64).range(10..=600), std::time::Duration::from_secs)
    )]
    pub timeout: std::time::Duration,
    #[command(flatten)]
    pub output: Output,
}

/// Where the installation is beside its domain: HTTPS (`--port`,
/// `--resolve`), or plain HTTP to a loopback address (`--connect`).
#[derive(clap::Args)]
pub struct Reach {
    /// The port of HTTPS (443 when not given).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    pub port: Option<u16>,
    /// Connect to this IP address (IPv4 or IPv6, written alone) in place of
    /// what the system resolves api.<domain> to; nothing else changes: the
    /// certificate is checked for api.<domain>.
    #[arg(long, value_parser = ip_alone)]
    pub resolve: Option<IpAddr>,
    /// Plain HTTP instead, to an installation on this machine: a loopback
    /// address and port, such as 127.0.0.1:8080 or [::1]:8080.
    #[arg(long, value_parser = loopback, conflicts_with_all = ["port", "resolve"])]
    pub connect: Option<SocketAddr>,
}

impl Reach {
    /// How the installation is reached.
    pub fn route(&self) -> Route {
        match self.connect {
            Some(connect) => Route::Plain(connect),
            None => Route::Https {
                port: self.port.unwrap_or(HTTPS_PORT),
                resolve: self.resolve,
            },
        }
    }

    /// Whether any of the options is given.
    pub fn given(&self) -> bool {
        self.port.is_some() || self.resolve.is_some() || self.connect.is_some()
    }
}

// Clap flattens these commands into the root. A doc comment here would
// appear above Usage in the root help.
#[derive(clap::Subcommand)]
pub enum ToolCommand {
    /// Commands for Platform administrators: connect OIDC, see and disable
    /// Applications, read the Operation log, and keep the outbound hosts, the
    /// Resources and their Grants.
    Admin(AdminArgs),
    /// Sign the tool in to an installation, and keep its credential in your
    /// own configuration folder.
    SignIn(SignInArgs),
    /// End the tool's credential at the installation and remove it from
    /// this machine.
    SignOut(Output),
    /// Who the tool is signed in as: the User, their Groups, the
    /// installation.
    Whoami(Output),
    /// Show bundled SDK support, local simulation, installation limits and your Resource access.
    Capabilities(Output),
    /// Every registered Resource: its description, your Access level, and
    /// whom to ask.
    Resources(Output),
    /// The Groups of the platform, by name, with their descriptions: the
    /// Groups Platform administrators keep here, which can be named where
    /// access is given.
    Groups(Output),
    /// The hosts Applications may call, as the Platform administrators
    /// listed them, and who added each.
    Outbound(OutboundArgs),
    /// List an Application's Secret names, destinations and schemes.
    Secrets(SecretsArgs),
    /// Run, schedule and manage your own Jobs.
    Jobs(JobsArgs),
    /// The limits of every request here (its time, CPU, memory, calls,
    /// response and statements), each with its unit and default, and who
    /// set it.
    Limits(LimitsArgs),
    /// The retention period for future deletions: 30 days by default, and
    /// who set the period now.
    Retention(RetentionArgs),
    /// The Applications you contribute to and those shared with you: name,
    /// description, address, and which is which.
    Applications(Output),
    /// An Application: its address, serving Version, Contributors and whom
    /// it is shared with.
    Show(ShowArgs),
    /// Share the Application: let people, Groups or everyone signed in open
    /// it (--user, --email, --group, --everyone; each as often as needed).
    Share(ChangeArgs<SharedWith>),
    /// Stop sharing the Application with people, Groups or everyone.
    Unshare(ChangeArgs<SharedWith>),
    /// Change who maintains the Application: vibe contributors add|remove.
    Contributors(ContributorsArgs),
    /// Pull a Resource's structure into the project, as a typed Drizzle
    /// definition (resources/<name>/schema.ts) and its link
    /// (resources/<name>/index.ts).
    Pull(PullArgs),
    /// Make a new Application with a simple page or a Vite and TypeScript frontend.
    New(NewArgs),
    /// Manage the project's SDK.
    Sdk(SdkArgs),
    /// Check whether the project will deploy: its Manifest, its Resources,
    /// its migrations, its types and whether it loads, every problem with
    /// its fix.
    Check(CheckArgs),
    /// Generate the next migration from src/db/schema.ts into migrations/,
    /// stopping before one that destroys data.
    Generate(GenerateArgs),
    /// Browse or search the offline Builder reference bundled with this tool.
    Docs(docs::DocsArgs),
    /// Deploy the project: build it on this machine from its last commit,
    /// check it, and send it as the Application's new Version, which goes
    /// live at its address.
    Deploy(DeployArgs),
    /// Check out an Application's hosted Git history in a new directory.
    Clone(source::CloneArgs),
    /// Preview the Git destination and confirmation. Ask the Builder before each upload.
    SourceTarget(source::TargetArgs),
    /// Publish committed HEAD for Contributors without deploying.
    Push(source::PushArgs),
    /// List the latest 50 signed-in pushes, newest first.
    Pushes(source::PushesArgs),
    /// The Application's Versions: each one's commit, when and by whom it
    /// was deployed, and which one serves.
    Versions(VersionsArgs),
    /// Compare the serving Version with the last pull of each shared database.
    ///
    /// Contributors need a current Grant for details. Removed or retyped
    /// tables and columns are breaking. The report never stops serving.
    Drift(drift::ApplicationArgs),
    /// Delete an Application. Ask the Builder first.
    ///
    /// For every invocation, ask the Builder first and get explicit agreement
    /// for that deletion before repeating the exact name with --confirm.
    /// Serving stops immediately and the Application disappears from lists.
    ///
    /// Only a Platform administrator can restore it with vibe admin restore
    /// <application> within the 30-day retention period; the period is 30
    /// days by default, and a Platform administrator can set another period
    /// for future deletions. Restoration is unavailable through MCP. When the
    /// retention period ends, cleanup permanently removes the own database,
    /// Application private Storage, Secrets, Jobs and their history,
    /// Application Logs, Change history, Versions, static files and staged
    /// pieces, permissions, and the local hosted Git repository and its push
    /// records, including platform records of external Git pushes. External
    /// Git repositories themselves are untouched. Backups may still contain
    /// copies made before removal.
    Delete(admin::DeleteArgs),
    /// Serve an earlier Version again, at once: the one before the serving
    /// Version, or --to <number>. Migrations are not undone.
    GoBack(GoBackArgs),
    /// What the Application printed and the errors it did not catch,
    /// request by request; --follow prints new entries as they come.
    Logs(LogsArgs),
    /// Run the project on this machine, beside a private Postgres with an
    /// empty stand-in of each pulled Resource, and send it one request as a
    /// test User of vibe.dev.json (--as builder, --as outsider, ...).
    Request(RequestArgs),
    /// Keep the project running on this machine and serve it to your
    /// browser at http://<name>.localhost:7480/, as the test User you choose
    /// there; rebuilt when the project changes, until interrupted.
    Dev(DevArgs),
    /// The project's local runs: what they recorded (operation-log,
    /// change-history), and reset, which starts the local databases over.
    Local(LocalArgs),
}

pub use ToolCommand as Command;

/// A message: the tool's own words, or the installation's (a refusal's
/// `message`), which are escaped when printed as words.
enum Said {
    Ours(String),
    Theirs(Theirs),
}

impl Said {
    fn words(&self) -> String {
        match self {
            Self::Ours(text) => text.clone(),
            Self::Theirs(text) => text.to_string(),
        }
    }

    /// The text as it is, for JSON only.
    fn for_json(&self) -> &str {
        match self {
            Self::Ours(text) => text,
            Self::Theirs(text) => text.for_json(),
        }
    }
}

/// What kind of ending a command that did not end with `0` had: the
/// tool's exit codes, as `blackbox/CONTRACT.md` ("The tool: Every
/// command", "Exit codes") names them. `0` is done and has no variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    /// `1`: failed (the installation cannot be reached, it answered
    /// something unexpected, a file cannot be read or written).
    Failed,
    /// `2`: the command line is wrong.
    Usage,
    /// `3`: refused, or waiting for the Builder (the platform said no, or
    /// the next step is a person's).
    Refused,
    /// `4`: not signed in (no credential, or one that has expired or was
    /// revoked).
    NotSignedIn,
}

impl Exit {
    /// The number the command exits with.
    const fn number(self) -> u8 {
        match self {
            Self::Failed => 1,
            Self::Usage => 2,
            Self::Refused => 3,
            Self::NotSignedIn => 4,
        }
    }
}

/// How a command that did not end with `0` ended.
struct Ending {
    code: u8,
    /// Only ever printed in JSON, and compared.
    reason: String,
    message: Said,
    /// What is printed instead of the error alone: with `--json` this
    /// object (which holds the `error`), else these words.
    detail: Option<Box<Done>>,
}

impl Ending {
    /// A forwarded local report or a newer installation can supply an exit
    /// code independently of its reason. Usage still goes to standard error.
    fn is_usage(&self) -> bool {
        self.reason == "usage"
    }

    /// Whether the installation refused for `reason` (a word a newer
    /// installation writes is none of them).
    fn refused_for(&self, reason: crate::answer::RefusalReason) -> bool {
        crate::answer::RefusalReason::of(&self.reason) == Some(reason)
    }

    fn new(code: Exit, reason: &str, message: String) -> Self {
        Self {
            code: code.number(),
            reason: reason.to_owned(),
            message: Said::Ours(message),
            detail: None,
        }
    }

    /// A check that found problems: `message` holds text of the project's
    /// and the installation's, and `report` is what is printed.
    fn check_failed(message: &str, report: Done) -> Self {
        Self::detailed(Exit::Failed, "check-failed", message, report)
    }

    /// An ending that prints more than its error: `detail` (whose JSON
    /// holds the `error`, with `reason` and `message`). `message` may hold
    /// text of the project's.
    fn detailed(code: Exit, reason: &str, message: &str, detail: Done) -> Self {
        Self {
            code: code.number(),
            reason: reason.to_owned(),
            message: Said::Theirs(Theirs::from(message)),
            detail: Some(Box::new(detail)),
        }
    }

    /// An ending whose `message` holds text of the installation's or of
    /// the project's: escaped when printed as words, as it is in JSON.
    fn theirs(code: Exit, reason: &str, message: &str) -> Self {
        Self {
            code: code.number(),
            reason: reason.to_owned(),
            message: Said::Theirs(Theirs::from(message)),
            detail: None,
        }
    }

    /// This ending's error alone, as `--json` prints it. The reason and the
    /// message are copied into the envelope: an ending is made once, at the
    /// end of a command.
    fn body(&self) -> Result<Open, OpenError> {
        Open::from_typed(&ErrorBody {
            error: ErrorWords {
                reason: self.reason.clone(),
                message: self.message.for_json().to_owned(),
                extras: NoExtras {},
            },
        })
    }

    /// The same ending with `sentence` (the tool's own words) after its
    /// message, and `field: value` beside its reason in the JSON error. When
    /// the amended JSON cannot be written (`value` is a type serde cannot
    /// write) the original ending is returned as it was, with its own reason
    /// and exit code.
    fn amended(self, sentence: &str, field: &str, value: &impl Serialize) -> Self {
        let Ok(value) = Open::from_typed(value) else {
            return self;
        };
        self.with_sentence(sentence, Some((field, value)))
    }

    fn with_sentence(self, sentence: &str, extra: Option<(&str, Open)>) -> Self {
        match self.amended_detail(sentence, extra) {
            Ok(detail) => Self {
                detail: Some(Box::new(detail)),
                ..self
            },
            Err(_) => self,
        }
    }

    /// What [`Ending::amended`] prints: this ending's detail (or its error
    /// alone) with the sentence after its message and the field beside its
    /// reason. What is not an error's JSON has nothing to amend; a message
    /// that was not there stays not there.
    fn amended_detail(
        &self,
        sentence: &str,
        extra: Option<(&str, Open)>,
    ) -> Result<Done, OpenError> {
        let join = |message: &str| {
            let message = message.trim_end();
            let ended = if message.is_empty() || message.ends_with('.') {
                ""
            } else {
                "."
            };
            format!("{message}{ended} {sentence}")
        };
        let (json, text) = match &self.detail {
            Some(detail) => (detail.json.clone(), join(&detail.text)),
            None => (self.body()?, join(&self.message.words())),
        };
        let json = match json.to_object::<Amendable>() {
            Ok(mut report) => {
                report.error.message = report.error.message.map(|message| join(&message));
                if let Some((field, value)) = extra {
                    report.error.extras.insert(field.to_owned(), value);
                }
                Open::from_typed(&report)?
            }
            Err(_) => json,
        };
        Ok(Done {
            json,
            text: format!("{text}\n"),
        })
    }

    /// What [`run`] prints of this ending: its exit code, the JSON (with
    /// `--json`, on standard output) and the words (on standard error).
    fn printed(self) -> (u8, Done) {
        match self.detail {
            Some(report) => (self.code, *report),
            None => {
                let text = format!("{}\n", self.message.words());
                match self.body() {
                    Ok(json) => (self.code, Done { json, text }),
                    // Not a thing that can happen to a body of two texts:
                    // the words are still printed, and the JSON says
                    // nothing rather than something else.
                    Err(error) => (
                        self.code,
                        Done {
                            json: Open::default(),
                            text: format!("{text}{error}\n"),
                        },
                    ),
                }
            }
        }
    }

    /// The ending that prints `report` with exit code `code`: one
    /// [`Ending::printed`] gave, sent from elsewhere (a `vibe dev` that
    /// answered the command).
    fn from_printed(code: u8, report: Done) -> Self {
        let reason = report
            .json
            .to::<Report>()
            .map(|report| report.error.reason)
            .unwrap_or_default();
        Self {
            code,
            reason,
            message: Said::Ours(String::new()),
            detail: Some(Box::new(report)),
        }
    }

    fn credential_file(problem: &credential_file::Problem) -> Self {
        Self::new(Exit::Failed, "credential-file", problem.to_string())
    }
}

/// A typed value of the tool's own that could not be written as JSON ends
/// the command: the tool made something it cannot say. That happens only
/// for a value whose type serde cannot write (a map with keys that are not
/// text): none of the tool's types is one today, so this ending is not seen.
/// Where an ending was being amended, the original ending is kept instead
/// (see [`Ending::amended`]).
impl From<OpenError> for Ending {
    fn from(error: OpenError) -> Self {
        Self::new(
            Exit::Failed,
            "output-not-written",
            format!(
                "the tool could not write its own output ({error}): tell whoever maintains the tool"
            ),
        )
    }
}

/// What a command printed when it ended with `0`.
struct Done {
    json: Open,
    text: String,
}

impl Done {
    /// What the command printed, `json` being content the tool did not make
    /// (the API's answer as it came) or that a later batch of ADR 0029 has
    /// still to type.
    fn passing(json: impl Into<Open>, text: String) -> Self {
        Self {
            json: json.into(),
            text,
        }
    }

    /// What the command printed, `value` being a type of the tool's own.
    fn of(value: &impl Serialize, text: String) -> Result<Self, OpenError> {
        Ok(Self {
            json: Open::from_typed(value)?,
            text,
        })
    }

    /// A command that printed as it went (`vibe logs --follow`): nothing more
    /// is printed at its end.
    fn printed() -> Self {
        Self {
            json: Open::default(),
            text: String::new(),
        }
    }
}

/// The longest the end of a command waits for a blocking task of its own.
const RUNTIME_END_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Each leaf selects the output that belongs to its arguments, even
/// if the runtime cannot start. Streaming commands also use it as they run.
pub fn run(command: ToolCommand) -> ExitCode {
    match command {
        ToolCommand::Admin(args) => args.dispatch(),
        ToolCommand::SignIn(args) => args.output.run(sign_in(&args)),
        ToolCommand::SignOut(output) => output.run(sign_out()),
        ToolCommand::Whoami(output) => output.run(whoami()),
        ToolCommand::Resources(output) => output.run(resources()),
        ToolCommand::Capabilities(output) => output.run(capabilities::run()),
        ToolCommand::Groups(output) => output.run(groups::list()),
        ToolCommand::Outbound(args) => args.output.run(outbound::list(&args)),
        ToolCommand::Secrets(args) => args.output.run(secrets::list(&args)),
        ToolCommand::Jobs(args) => Output { json: args.json }.run(args.run()),
        ToolCommand::Limits(args) => args.output.run(limits::list(&args)),
        ToolCommand::Retention(args) => args.output.run(retention::list(&args)),
        ToolCommand::Applications(output) => output.run(applications()),
        ToolCommand::Show(args) => args.output.run(sharing::show(&args)),
        ToolCommand::Share(args) => args.share(),
        ToolCommand::Unshare(args) => args.unshare(),
        ToolCommand::Contributors(args) => args.dispatch(),
        ToolCommand::Pull(args) => args.output.run(pull::pull(&args)),
        ToolCommand::New(args) => args.output.run(async { new::new(&args) }),
        ToolCommand::Sdk(args) => match args.command {
            SdkCommand::Update(args) => args.output.run(sdk::update(&args)),
        },
        ToolCommand::Check(args) => args.output.run(check::check(&args)),
        ToolCommand::Docs(args) => args.output.run(docs::docs(&args)),
        ToolCommand::Generate(args) => args.output.run(generate::generate(&args)),
        ToolCommand::Deploy(args) => args.output.run(deploy::deploy(&args)),
        ToolCommand::Clone(args) => args.output.run(source::checkout(&args)),
        ToolCommand::SourceTarget(args) => args.output.run(source::preview(&args)),
        ToolCommand::Push(args) => args.output.run(source::push(&args)),
        ToolCommand::Pushes(args) => args.output.run(source::pushes(&args)),
        ToolCommand::Versions(args) => args.output.run(versions::versions(&args)),
        ToolCommand::Delete(args) => args
            .output
            .run(admin::delete(&args.application, args.confirm)),
        ToolCommand::Drift(args) => args.page.run(Some(&args.application)),
        ToolCommand::GoBack(args) => args.output.run_with_order(
            versions::go_back(&args),
            Some(&[
                "application",
                "address",
                "serving_version",
                "was",
                "migrations_not_undone",
                "disabled",
                "warnings",
            ]),
        ),
        ToolCommand::Logs(args) => args.output.run(logs::logs(&args)),
        ToolCommand::Request(args) => args.output.run(local::request(&args)),
        ToolCommand::Dev(args) => args.output.run(local::dev(&args)),
        ToolCommand::Local(args) => args.dispatch(),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, Ending> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            Ending::new(
                Exit::Failed,
                "failed",
                format!("the tool could not start ({error}): run the command again"),
            )
        })
}

impl Output {
    fn run(&self, operation: impl Future<Output = Result<Done, Ending>>) -> ExitCode {
        self.run_with_order(operation, None)
    }

    fn run_with_order(
        &self,
        operation: impl Future<Output = Result<Done, Ending>>,
        order: Option<&[&str]>,
    ) -> ExitCode {
        let outcome = match runtime() {
            Ok(runtime) => {
                let outcome = runtime.block_on(operation);
                // A blocking task can still be writing to a stalled output.
                runtime.shutdown_timeout(RUNTIME_END_WAIT);
                outcome
            }
            Err(ending) => Err(ending),
        };
        print_outcome(self.format(), order, outcome)
    }
}

fn print_outcome(
    format: Format,
    order: Option<&[&str]>,
    outcome: Result<Done, Ending>,
) -> ExitCode {
    let (code, written) = match outcome {
        Ok(done) => {
            let written = if done.json.is_null() && done.text.is_empty() {
                Ok(())
            } else if format == Format::Json {
                let line = match order {
                    Some(order) => json_line_ordered(&done.json, order),
                    None => json_line(&done.json),
                };
                write_to(&mut io::stdout().lock(), &line)
            } else {
                write_to(&mut io::stdout().lock(), &done.text)
            };
            (0, written)
        }
        Err(ending) => {
            // A wrong command line is the usage text on standard error,
            // whatever `--json` asks: nothing was asked of the installation.
            let usage = ending.is_usage();
            let (code, report) = ending.printed();
            let written = if format == Format::Json && !usage {
                write_to(&mut io::stdout().lock(), &json_line(&report.json))
            } else {
                write_to(&mut io::stderr().lock(), &report.text)
            };
            (code, written)
        }
    };
    match written {
        Ok(()) => ExitCode::from(code),
        Err(error) => {
            // Standard error may be gone too: then there is no one to tell.
            write_to(
                &mut io::stderr().lock(),
                &format!("vibe: the output could not be written ({error}); the command's outcome is lost: run it again with its output kept\n"),
            )
            .ok();
            ExitCode::from(Exit::Failed.number())
        }
    }
}

/// `value` as one line of JSON in which nothing [`theirs::is_escaped`] is
/// raw. serde_json escapes C0 on its own but leaves DEL, C1 and the
/// bidirectional marks as they are, which JSON allows; a terminal does not,
/// so they are escaped here too (all are in the BMP: four hex digits).
/// Outside strings the compact form holds no control character, so this
/// changes only strings, and only how they are written.
fn json_line(value: &Open) -> String {
    escaped_line(&value.compact())
}

/// `written` with the characters [`theirs::is_escaped`] names as `\u`
/// escapes, and a newline at its end.
fn escaped_line(written: &str) -> String {
    let mut line = String::new();
    for c in written.chars() {
        if theirs::is_escaped(c) {
            put!(line, "\\u{:04x}", u32::from(c));
        } else {
            line.push(c);
        }
    }
    line.push('\n');
    line
}

/// `value`, an object, as [`json_line`] writes it, its members first in
/// `order` (those it has), then the others as [`json_line`] orders them:
/// for an output whose contract orders its members.
fn json_line_ordered(value: &Open, order: &[&str]) -> String {
    let Ok(object) = value.to::<BTreeMap<String, Open>>() else {
        return json_line(value);
    };
    let mut written = String::from("{");
    let named = order.iter().filter_map(|key| object.get_key_value(*key));
    let others = object
        .iter()
        .filter(|(key, _)| !order.contains(&key.as_str()));
    for (n, (key, member)) in named.chain(others).enumerate() {
        if n > 0 {
            written.push(',');
        }
        put!(
            written,
            "{}:{}",
            Open::from(key.as_str()).compact(),
            member.compact()
        );
    }
    written.push('}');
    escaped_line(&written)
}

/// The warning `application-disabled` of a deploy or a go-back to the
/// disabled Application `name` (blackbox/CONTRACT.md, "What Platform
/// administrators see and stop: What every surface shows").
fn disabled_warning(name: &str) -> wire::Notice {
    wire::Notice::new("application-disabled", disabled_message(name))
}

/// The words of [`disabled_warning`].
fn disabled_message(name: &str) -> String {
    format!(
        "a Platform administrator has disabled the Application {name}: the Version is deployed, and is not served until a Platform administrator enables the Application; until then its address answers that it is disabled. Nothing in the project is wrong: tell the Builder so, who asks their IT"
    )
}

/// Writes a line on standard error, as the command goes; a standard error
/// that takes nothing is not waited for.
fn say_on_stderr(text: &str) {
    let mut line = text.trim_end().to_owned();
    line.push('\n');
    drop(write_to(&mut io::stderr().lock(), &line));
}

/// Writes all of `text` and flushes; the error, if any, is the caller's.
fn write_to(out: &mut impl Write, text: &str) -> io::Result<()> {
    out.write_all(text.as_bytes())?;
    out.flush()
}

// The command line's own checks: each failure is exit code 2, by clap.

fn domain(text: &str) -> Result<String, Rejected> {
    let domain = text.trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() || !domain.split('.').all(is_dns_label) {
        return Err(Rejected::Fixed(
            "not a domain name: use DNS labels joined by dots, such as vibe.example.com",
        ));
    }
    Ok(domain)
}

fn loopback(text: &str) -> Result<SocketAddr, Rejected> {
    let address: SocketAddr = text.parse().map_err(|_| {
        Rejected::Fixed(
            "not an address and port: use a loopback address, such as 127.0.0.1:8080 or [::1]:8080",
        )
    })?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(Rejected::Fixed(
            "the tool speaks plain HTTP, so only to a loopback address and port, such as 127.0.0.1:8080 or [::1]:8080",
        ));
    }
    Ok(address)
}

fn ip_alone(text: &str) -> Result<IpAddr, Rejected> {
    text.parse().map_err(|_| Rejected::Fixed("not an IP address: write an IPv4 or IPv6 address alone, such as 192.0.2.10 or 2001:db8::10 (no port: that is --port)"))
}

fn stand_in_value(text: &str) -> Result<String, Rejected> {
    if text.is_empty()
        || text.len() > MAX_STAND_IN_VALUE_BYTES
        || text.chars().any(char::is_control)
    {
        return Err(Rejected::StandInValue {
            most: MAX_STAND_IN_VALUE_BYTES,
        });
    }
    Ok(text.to_owned())
}

/// The project of a command: `given`, or the current directory; one
/// without `manifest.ts` is `not-a-project`.
fn project_of(given: Option<&Path>, command: &str) -> Result<PathBuf, Ending> {
    let project = match given {
        Some(project) => project.to_path_buf(),
        None => std::env::current_dir().map_err(|error| {
            Ending::new(
                Exit::Failed,
                "project-file",
                format!("the current directory cannot be read ({error}): run {command} in your project, or give it with --project"),
            )
        })?,
    };
    if !project.join("manifest.ts").is_file() {
        return Err(Ending::new(
            Exit::Failed,
            "not-a-project",
            format!(
                "{} is not a project: it has no manifest.ts. Run {command} in your project's folder, or give it with --project; nothing was written",
                Theirs::from(project.display().to_string().as_str())
            ),
        ));
    }
    Ok(project)
}

/// Check a destination one component at a time, parents before children.
fn no_link(project: &Path, path: &str, command: &str) -> Result<(), Ending> {
    match std::fs::symlink_metadata(project.join(path)) {
        Ok(meta) if meta.is_symlink() => Err(link_in_project(path, command)),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(file_problem(path, "cannot be read", &error, command)),
    }
}

fn link_in_project(shown: &str, command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "not-a-project",
        format!(
            "{shown} is a symbolic link: {command} writes inside the project only. Replace it with a folder or file of the project's own, then run {command} again; nothing was written"
        ),
    )
}

/// A file or folder of the project that cannot be read, written or made.
fn file_problem(what: &str, how: &str, error: &io::Error, command: &str) -> Ending {
    file_problem_said(what, &format!("{how} ({error})"), command)
}

/// [`file_problem`] with what is wrong already said: `cannot be made (the
/// system's reason)`.
fn file_problem_said(what: &str, said: &dyn std::fmt::Display, command: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "project-file",
        format!("{what} {said}: make it writable by you, then run {command} again"),
    )
}

/// Writes `content` to `path` whole or not at all: to a file of its own
/// beside it (`.<name>.<tag>`), synced, then renamed over it.
fn write_whole(path: &Path, content: &[u8], tag: &str) -> io::Result<()> {
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = folder.join(format!(".{file_name}.{tag}"));
    crate::disk::write_atomic(
        path,
        content,
        &crate::disk::Atomic {
            temporary: &temporary,
            mode: None,
        },
    )
}

/// `text` as one word of a shell command, quoted when it needs to be.
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.,:@/+=[]".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// The whole `vibe sign-in` command that signs in again as what is kept.
fn sign_in_again(kept: &Kept) -> String {
    let options = kept.at().options();
    if kept.through_browser {
        return format!("vibe sign-in {options}");
    }
    let mut command = format!(
        "vibe sign-in {options} --stand-in-user {}",
        shell_word(&kept.user.to_string())
    );
    if !kept.groups.is_empty() {
        put!(
            command,
            " --stand-in-groups {}",
            shell_word(&listed(&kept.groups, ","))
        );
    }
    command
}

fn not_signed_in() -> Ending {
    Ending::new(
        Exit::NotSignedIn,
        crate::answer::RefusalReason::NotSignedIn.word(),
        "not signed in: run `vibe sign-in --domain <domain>` (it opens the browser, or shows an address to open; --port <n> for HTTPS on another port than 443, --connect <ip:port> for an installation on this machine over plain HTTP), then run this command again".into(),
    )
}

fn sign_in_expired(kept: &Kept) -> Ending {
    Ending::new(
        Exit::NotSignedIn,
        "sign-in-expired",
        format!(
            "the sign-in to {} has ended (it expired or was signed out): run `{}`, then run this command again",
            kept.domain,
            sign_in_again(kept)
        ),
    )
}

fn unreachable(at: Installation<'_>, why: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "unreachable",
        format!(
            "the installation at {at} cannot be reached ({why}): check that it is running and that the address is right, then run the command again"
        ),
    )
}

fn unexpected(at: Installation<'_>, what: &str) -> Ending {
    Ending::new(
        Exit::Failed,
        "unexpected-answer",
        format!(
            "what answered at {at} is not an installation of this platform, or not one this tool understands ({what}): check the address and the tool's version, then run the command again"
        ),
    )
}

/// A query could not be written (its members are text and numbers, so this
/// does not happen): nothing was sent.
fn unwritten<E>(_: E) -> Ending {
    Ending::new(
        Exit::Failed,
        "unexpected-answer",
        "the request could not be written: run the command again".to_owned(),
    )
}

fn failed(at: Installation<'_>, failure: Failure) -> Ending {
    match failure {
        Failure::Unreachable(why) => unreachable(at, &why),
        Failure::Unexpected(what) => unexpected(at, &what),
        Failure::Certificate(message) => Ending::new(Exit::Failed, "certificate", message),
        Failure::CaFile(message) => Ending::new(Exit::Failed, "ca-file", message),
    }
}

/// An answer that is not the success asked for: the API's own refusal (its
/// reason and message), else what kind of answer it was.
fn not_success(at: Installation<'_>, reply: &Reply) -> Ending {
    // A refusal without a message is no refusal the API wrote.
    match refusal(reply).filter(|refusal| !refusal.message.is_empty()) {
        Some(refusal) => {
            // The platform could not do it now: a failure, not a refusal.
            let code = if reply.status.is_server_error() { 1 } else { 3 };
            Ending {
                code,
                reason: refusal.reason,
                message: Said::Theirs(Theirs::from(refusal.message.as_str())),
                detail: None,
            }
        }
        None => unexpected(
            at,
            &format!(
                "it answered {} where the API answers otherwise",
                reply.status
            ),
        ),
    }
}

/// Reads what is kept: not signed in when nothing is.
fn read_kept(place: &Place) -> Result<Kept, Ending> {
    match place
        .read()
        .map_err(|problem| Ending::credential_file(&problem))?
    {
        Found::Nothing => Err(not_signed_in()),
        Found::Kept(kept) => Ok(kept),
    }
}

/// The kept sign-in: exit code `4` when there is none.
fn signed_in() -> Result<Kept, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    read_kept(&place)
}

/// A command-line argument that names a Resource, or the words that refuse
/// it.
fn a_resource_name(text: &str) -> Result<crate::resources::ResourceName, Rejected> {
    crate::resources::ResourceName::new(text).map_err(invalid_identifier)
}

// These three arguments have always used the same command-line diagnostic.
fn invalid_identifier(_: crate::resource_name::NotAResourceName) -> Rejected {
    Rejected::Fixed(
        "not a Resource's name: 1 to 63 lower-case letters, digits and underscores, starting with a letter",
    )
}

/// The folder of the resource `name` in `project`.
fn resource_folder(project: &Path, name: &str) -> PathBuf {
    resources_folder(project).join(name)
}

/// The folder of the resources in `project`.
fn resources_folder(project: &Path) -> PathBuf {
    project.join("resources")
}

/// `GET <path>` with the kept credential; the answer's JSON on `200`.
async fn get_signed_in(kept: &Kept, path: &ApiTarget) -> Result<Open, Ending> {
    call(kept, Method::GET, path, None, &[StatusCode::OK])
        .await?
        .map_err(|reply| not_success(kept.at(), &reply))
}

/// A request with the kept credential, `body` sent as it is: a failed send
/// is the tool's own ending, `401` is the sign-in that ended, a status in
/// `accepted` is its answer's JSON (an answer that is not JSON is an
/// unexpected one), and any other is the [`Reply`] itself, for the
/// caller's own words.
async fn call(
    kept: &Kept,
    method: Method,
    path: &ApiTarget,
    body: Option<Bytes>,
    accepted: &[StatusCode],
) -> Result<Result<Open, Reply>, Ending> {
    let reply = client::send(
        &kept.at(),
        method,
        path,
        Sign::Credential(&kept.credential),
        body,
    )
    .await
    .map_err(|f| failed(kept.at(), f))?;
    accepted_reply(kept, reply, accepted)
}

fn accepted_reply(
    kept: &Kept,
    reply: Reply,
    accepted: &[StatusCode],
) -> Result<Result<Open, Reply>, Ending> {
    if accepted.contains(&reply.status) {
        json_of(kept.at(), reply.json).map(Ok)
    } else if reply.status == StatusCode::UNAUTHORIZED {
        Err(sign_in_expired(kept))
    } else {
        Ok(Err(reply))
    }
}

/// The JSON of an answer, or an unexpected answer when it has none.
fn json_of(at: Installation<'_>, json: Option<Open>) -> Result<Open, Ending> {
    json.ok_or_else(|| unexpected(at, "its answer is not JSON"))
}

/// An answer's JSON that [`shaped`] reads, owned or borrowed (the tests also
/// give one they wrote as a value).
trait Held<'a> {
    fn held(self) -> std::borrow::Cow<'a, Open>;
}

impl<'a> Held<'a> for Open {
    fn held(self) -> std::borrow::Cow<'a, Open> {
        std::borrow::Cow::Owned(self)
    }
}

impl<'a> Held<'a> for &'a Open {
    fn held(self) -> std::borrow::Cow<'a, Open> {
        std::borrow::Cow::Borrowed(self)
    }
}

/// The API's refusal in `reply`, when its body is one: `None` for an answer
/// that is not JSON, or whose JSON is not the error envelope. It is read
/// into owned texts, once, at the end of a command.
fn refusal(reply: &Reply) -> Option<Refusal> {
    reply.json.as_ref().and_then(|body| body.to().ok())
}

/// `value` (owned or borrowed) read as `T`, else an unexpected answer.
fn shaped<'a, T: for<'de> Deserialize<'de>>(
    at: Installation<'_>,
    value: impl Held<'a>,
) -> Result<T, Ending> {
    value
        .held()
        .to()
        .map_err(|_| unexpected(at, "its answer does not have the fields asked for"))
}

/// What either credential endpoint answers.
#[derive(Deserialize)]
struct Made {
    credential: HiddenText,
    user: Theirs,
    #[serde(flatten)]
    person: crate::who::PersonShown,
    groups: Vec<Theirs>,
    platform_administrator: bool,
    expires_at: Theirs,
}

/// What `vibe sign-in --json` prints.
#[derive(Serialize)]
struct SignedIn<'a> {
    domain: &'a str,
    expires_at: &'a Theirs,
    groups: &'a [Theirs],
    platform_administrator: bool,
    user: &'a Theirs,
}

/// What `vibe sign-out --json` prints.
#[derive(Serialize)]
struct SignedOut {
    ended_at_installation: bool,
    signed_out: bool,
}

/// What `vibe whoami --json` prints.
#[derive(Serialize)]
struct WhoAmI<'a> {
    domain: &'a str,
    groups: &'a [Theirs],
    #[serde(skip_serializing_if = "Option::is_none")]
    groups_read: Option<crate::user::GroupsRead>,
    platform_administrator: bool,
    platform_groups: &'a [Theirs],
    directory_groups: &'a [NamedGroup],
    user: &'a Theirs,
}

/// What `GET /v1/me` answers.
#[derive(Deserialize)]
struct Me {
    user: Theirs,
    #[serde(flatten)]
    person: crate::who::PersonShown,
    groups: Vec<Theirs>,
    /// How the person's Groups were read at their last sign-in; none from
    /// an installation that does not say it.
    #[serde(default)]
    groups_read: Option<crate::user::GroupsRead>,
    platform_administrator: bool,
    /// The Groups of the platform the person is a member of now; none from
    /// an installation that does not say it.
    #[serde(default)]
    platform_groups: Vec<Theirs>,
    /// `groups` with their names; none from an installation that does not
    /// say them.
    #[serde(default)]
    directory_groups: Vec<NamedGroup>,
}

/// A Group's name in words with its source, as every listing of entries
/// says it (`sre (directory)`, `sre (platform)`). A Group of an
/// installation that does not say its source is the directory's.
pub(crate) fn group_words(
    name: &str,
    source: Option<crate::who::Source>,
    display_name: Option<&str>,
) -> String {
    match (source, display_name) {
        (Some(crate::who::Source::Platform), _) => format!("{} (platform)", Theirs::from(name)),
        // A directory Group whose name the platform was told: `<name>
        // (<id>)`, then its source.
        (Some(crate::who::Source::Directory) | None, Some(shown)) => format!(
            "{} ({}) (directory)",
            Theirs::from(shown),
            Theirs::from(name)
        ),
        (Some(crate::who::Source::Directory) | None, None) => {
            format!("{} (directory)", Theirs::from(name))
        }
    }
}

/// `texts` in words, joined by `between`.
fn listed(texts: &[Theirs], between: &str) -> String {
    let mut joined = String::new();
    for (n, text) in texts.iter().enumerate() {
        if n > 0 {
            joined.push_str(between);
        }
        put!(joined, "{text}");
    }
    joined
}

/// What a signed-in person is on the platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Member,
    PlatformAdministrator,
}

fn who_in_words(
    domain: &str,
    id: &Theirs,
    person: &crate::who::PersonShown,
    groups: &[Theirs],
    standing: Standing,
) -> String {
    let detail = |value: &str| (!value.trim().is_empty()).then(|| Theirs::from(value));
    let name = person.name.as_deref().and_then(detail);
    let email = person.email.as_deref().and_then(detail);
    let user = sharing::person_words(id, name, email).unwrap_or_else(|| id.to_string());
    let mut text = format!("Signed in to {domain} as {user}");
    if groups.is_empty() {
        text.push_str(", in no Group.\n");
    } else {
        say!(text, ", in the Groups {}.", listed(groups, ", "));
    }
    if standing == Standing::PlatformAdministrator {
        text.push_str("You are a Platform administrator.\n");
    }
    text
}

/// What `GET /v1/installation` answers.
#[derive(Deserialize)]
struct InstallationAnswer {
    sign_in: String,
    sign_in_address: Option<String>,
}

fn sign_in_refused(message: String) -> Ending {
    Ending::new(Exit::Refused, "sign-in-refused", message)
}

async fn sign_in(args: &SignInArgs) -> Result<Done, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    // The folder first, so that a credential is never made that cannot be
    // kept.
    place
        .prepare()
        .map_err(|problem| Ending::credential_file(&problem))?;
    // An earlier credential is ended once the new one is kept; one that
    // cannot be read is simply replaced.
    let earlier = match place.read() {
        Ok(Found::Kept(kept)) => Some(kept),
        Ok(Found::Nothing) | Err(_) => None,
    };
    let at = Installation {
        domain: &args.domain,
        route: args.reach.route(),
    };
    let reply = client::send(
        &at,
        Method::GET,
        &ApiPath::Installation.target(),
        Sign::Anyone,
        None,
    )
    .await
    .map_err(|f| failed(at, f))?;
    if reply.status != StatusCode::OK {
        return Err(not_success(at, &reply));
    }
    let installation: InstallationAnswer = shaped(at, json_of(at, reply.json)?)?;
    // Read as text and then as a word, so that a word this tool does not
    // know is said as such (below), not as an answer of another shape.
    let way = SignInWay::of(&installation.sign_in);
    let (made, through_browser) = match (way, &args.stand_in_user) {
        (Some(SignInWay::Nobody), _) => {
            return Err(sign_in_refused(format!(
                "the installation at {} ({}) has no sign-in yet: OIDC is not connected. A Platform administrator connects it with `vibe admin connect-oidc`; then run this command again",
                at, args.domain
            )));
        }
        (Some(SignInWay::StandIn), None) => {
            return Err(sign_in_refused(format!(
                "the installation at {} ({}) takes the stand-in sign-in only, which needs --stand-in-user <id>: run the command again with it",
                at, args.domain
            )));
        }
        (Some(SignInWay::StandIn), Some(user)) => (stand_in(args, user).await?, false),
        (Some(SignInWay::Oidc), Some(_)) => {
            return Err(sign_in_refused(format!(
                "the installation at {} ({}) signs in through the browser (OIDC), not with --stand-in-user: run the command again without --stand-in-user and --stand-in-groups",
                at, args.domain
            )));
        }
        (Some(SignInWay::Oidc), None) => {
            let address = installation
                .sign_in_address
                .as_deref()
                .ok_or_else(|| unexpected(at, "it gave no sign-in address"))?;
            let answer = browser::sign_in(
                &at,
                address,
                if args.no_browser {
                    browser::Opening::AddressOnly
                } else {
                    browser::Opening::Browser
                },
                args.timeout,
            )
            .await?;
            (shaped::<Made>(at, answer)?, true)
        }
        (None, _) => {
            return Err(unexpected(at, "it names a sign-in this tool does not know"));
        }
    };
    let credential = Secret::from_hidden(made.credential)
        .ok_or_else(|| unexpected(at, "the credential it gave is not one"))?;
    let kept = Kept {
        domain: args.domain.clone(),
        route: args.reach.route(),
        user: made.user,
        groups: made.groups,
        credential,
        expires_at: made.expires_at,
        through_browser,
    };
    if let Err(problem) = place.write(&kept) {
        // Not kept, so not left alive at the installation either.
        end_at(&kept).await;
        return Err(Ending::credential_file(&problem));
    }
    if let Some(earlier) = earlier {
        end_at(&earlier).await;
    }
    let mut text = who_in_words(
        &kept.domain,
        &kept.user,
        &made.person,
        &kept.groups,
        if made.platform_administrator {
            Standing::PlatformAdministrator
        } else {
            Standing::Member
        },
    );
    say!(
        text,
        "The sign-in lasts until {}; then run vibe sign-in again.",
        kept.expires_at
    );
    Ok(Done::of(
        &SignedIn {
            domain: &kept.domain,
            expires_at: &kept.expires_at,
            groups: &kept.groups,
            platform_administrator: made.platform_administrator,
            user: &kept.user,
        },
        text,
    )?)
}

/// The stand-in's sign-in: `POST /v1/tool-credentials` as `user`.
async fn stand_in(args: &SignInArgs, user: &str) -> Result<Made, Ending> {
    let at = Installation {
        domain: &args.domain,
        route: args.reach.route(),
    };
    let reply = client::send(
        &at,
        Method::POST,
        &ApiPath::ToolCredentials.target(),
        Sign::StandIn {
            user,
            groups: args.stand_in_groups.as_deref(),
        },
        Some(bytes::Bytes::from_static(b"{}")),
    )
    .await
    .map_err(|f| failed(at, f))?;
    match reply.status {
        StatusCode::CREATED => {}
        StatusCode::UNAUTHORIZED => {
            return Err(sign_in_refused(format!(
                "the installation at {} ({}) does not accept this sign-in: it takes the stand-in only when started with --stand-in-sign-in; ask whoever runs it, or sign in to another",
                at, args.domain
            )));
        }
        _ => return Err(not_success(at, &reply)),
    }
    shaped(at, json_of(at, reply.json)?)
}

/// Ends `kept`'s credential at its installation; whether it is known to be
/// ended there now (also when it had already ended).
async fn end_at(kept: &Kept) -> bool {
    let reply = client::send(
        &kept.at(),
        Method::DELETE,
        &ApiPath::CurrentToolCredential.target(),
        Sign::Credential(&kept.credential),
        None,
    )
    .await;
    matches!(
        reply,
        Ok(Reply {
            status: StatusCode::NO_CONTENT | StatusCode::UNAUTHORIZED,
            ..
        })
    )
}

async fn sign_out() -> Result<Done, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    let found = place.read();
    let (domain, ended) = match &found {
        Ok(Found::Kept(kept)) => (Some(kept.domain.as_str()), end_at(kept).await),
        // A file that cannot be read is removed all the same.
        Ok(Found::Nothing) | Err(_) => (None, false),
    };
    let removed = place
        .remove()
        .map_err(|problem| Ending::credential_file(&problem))?;
    let text = match (removed, ended) {
        (false, _) => "Not signed in: there was nothing to sign out of.\n".to_owned(),
        (true, true) => format!(
            "Signed out of {}: the credential is ended at the installation and removed from this machine.\n",
            domain.unwrap_or("the installation")
        ),
        (true, false) => format!(
            "Signed out: the credential is removed from this machine, but {} could not be told to end it; it ends by itself when its time is up.\n",
            domain.unwrap_or("the installation")
        ),
    };
    Ok(Done::of(
        &SignedOut {
            ended_at_installation: removed && ended,
            signed_out: removed,
        },
        text,
    )?)
}

async fn whoami() -> Result<Done, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    let kept = read_kept(&place)?;
    let me: Me = shaped(
        kept.at(),
        get_signed_in(&kept, &ApiPath::Me.target()).await?,
    )?;
    // A Group from the directory is said `<name> (<id>)` when its name is
    // known.
    let shown: Vec<Theirs> = me
        .groups
        .iter()
        .map(|group| {
            let name = me
                .directory_groups
                .iter()
                .find(|named| named.group.as_str() == group.for_json())
                .and_then(|named| named.display_name.as_deref());
            match name {
                Some(name) => Theirs::from(format!("{name} ({})", group.for_json()).as_str()),
                None => Theirs::from(group.for_json()),
            }
        })
        .collect();
    let mut text = who_in_words(
        &kept.domain,
        &me.user,
        &me.person,
        &shown,
        if me.platform_administrator {
            Standing::PlatformAdministrator
        } else {
            Standing::Member
        },
    );
    if !me.platform_groups.is_empty() {
        say!(
            text,
            "A member of the Groups of the platform {}.",
            listed(&me.platform_groups, ", ")
        );
    }
    match me.groups_read.map(crate::user::GroupsRead::notice) {
        None | Some(GroupsNotice::None) => {}
        Some(GroupsNotice::NotRead) => say!(
            text,
            "The company's sign-in has Groups for you that {} could not read: what a Group would give you is not yours here. Ask a Platform administrator.",
            kept.domain
        ),
        Some(GroupsNotice::Refused) => say!(
            text,
            "The company's directory would not tell {} your Groups: what a Group from it would give you is not yours here. Ask a Platform administrator.",
            kept.domain
        ),
    }
    Ok(Done::of(
        &WhoAmI {
            domain: &kept.domain,
            groups: &me.groups,
            groups_read: me.groups_read,
            platform_administrator: me.platform_administrator,
            platform_groups: &me.platform_groups,
            directory_groups: &me.directory_groups,
            user: &me.user,
        },
        text,
    )?)
}

async fn resources() -> Result<Done, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    let kept = read_kept(&place)?;
    let list: ResourcesView<'static> = shaped(
        kept.at(),
        get_signed_in(&kept, &ApiPath::Resources.target()).await?,
    )?;
    let mut text = String::new();
    if list.resources.is_empty() {
        say!(
            text,
            "No Resource is registered on {} yet. A Platform administrator registers them: ask one.",
            kept.domain
        );
    }
    for read in &list.resources {
        let r = &read.face;
        let (name, description) = (Theirs::from(&*r.name), Theirs::from(&*r.description));
        let (owner, contact) = (Theirs::from(&*r.owner), Theirs::from(&*r.contact));
        say!(text, "{name} ({})", r.kind.word());
        say!(text, "  {description}");
        say!(text, "  Owner: {owner}");
        match read.your_access {
            None => {
                say!(text, "  Your access: no access: ask {contact}");
            }
            Some(level) => {
                // A Storage Resource's levels are its own: files, not rows
                // (blackbox/CONTRACT.md, "The tool and the Dashboard").
                let meaning = match (r.kind, level) {
                    (ResourceKind::Storage, AccessLevel::Read) => " (files can be listed and read)",
                    (ResourceKind::Storage, AccessLevel::Write) => {
                        " (files can be listed, read, and also put and deleted)"
                    }
                    (ResourceKind::Storage, AccessLevel::Structure) => "",
                    (ResourceKind::Postgres, AccessLevel::Structure) => {
                        " (its structure only: rows cannot be read at this level)"
                    }
                    (ResourceKind::Postgres, AccessLevel::Read) => " (rows can be read)",
                    (ResourceKind::Postgres, AccessLevel::Write) => {
                        " (rows can be read and written)"
                    }
                };
                say!(text, "  Your access: {}{meaning}", level.word());
                say!(text, "  For more, ask: {contact}");
            }
        }
        text.push('\n');
    }
    let shown = ResourcesOutput {
        resources: list
            .resources
            .iter()
            .map(|read| ListedResourceOutput {
                name: &read.face.name,
                kind: read.face.kind,
                description: &read.face.description,
                owner: &read.face.owner,
                contact: &read.face.contact,
                your_access: read.your_access,
            })
            .collect(),
    };
    Ok(Done::of(&shown, text)?)
}

async fn applications() -> Result<Done, Ending> {
    let place = Place::from_environment().map_err(|problem| Ending::credential_file(&problem))?;
    let kept = read_kept(&place)?;
    let list: ListedApplicationsView<'static> = shaped(
        kept.at(),
        get_signed_in(&kept, &ApiPath::Applications.target()).await?,
    )?;
    let mut text = String::new();
    if list.applications.is_empty() {
        say!(
            text,
            "You contribute to no Application on {}, and none is shared with you yet. vibe deploy creates one; to open or maintain another, ask one of its Contributors to share it with you or to add you.",
            kept.domain
        );
    }
    for a in &list.applications {
        say!(text, "{}", Theirs::from(&*a.name));
        if let Some(description) = &a.description {
            say!(text, "  {}", Theirs::from(&**description));
        }
        say!(text, "  Address: {}", kept.at().application_url(&a.address));
        if a.contributor {
            text.push_str("  You are a Contributor.\n");
        } else {
            text.push_str("  Shared with you: you can open it; its Contributors maintain it.\n");
        }
        match a.serving_version {
            Some(number) => {
                say!(text, "  Serving: Version {number}");
            }
            None => text.push_str("  Serving: no Version yet\n"),
        }
        if a.disabled {
            text.push_str("  Disabled by a Platform administrator: its address answers that it is disabled, and none of its code runs, until a Platform administrator enables it.\n");
        }
        text.push('\n');
    }
    Ok(Done::of(&list, text)?)
}

#[cfg(test)]
mod tests {
    use super::Exit;
    use clap::{Args, Command};

    /// What clap prints for a refused argument is the parser's words, as
    /// before the parsers had an error type: the line of HEAD, built from
    /// its literal.
    #[test]
    fn clap_prints_a_refused_domain_as_it_did() {
        let command = super::admin::ConnectOidcArgs::augment_args(Command::new("vibe"));
        let error = command
            .try_get_matches_from(["vibe", "--issuer", "https://x.example", "--domain", "a_b"])
            .err();
        let rendered = error.map(|e| e.render().to_string()).unwrap_or_default();
        let expected = "error: invalid value 'a_b' for '--domain <DOMAIN>': not a domain name: use DNS labels joined by dots, such as vibe.example.com";
        assert_eq!(rendered.lines().next(), Some(expected));
    }

    #[test]
    fn the_command_lines_own_checks_refuse_in_the_words_they_had() {
        assert_eq!(
            super::domain("").err().map(|e| e.to_string()).as_deref(),
            Some("not a domain name: use DNS labels joined by dots, such as vibe.example.com")
        );
        assert_eq!(
            super::loopback("x").err().map(|e| e.to_string()).as_deref(),
            Some(
                "not an address and port: use a loopback address, such as 127.0.0.1:8080 or [::1]:8080"
            )
        );
        assert_eq!(
            super::loopback("192.0.2.1:80")
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some(
                "the tool speaks plain HTTP, so only to a loopback address and port, such as 127.0.0.1:8080 or [::1]:8080"
            )
        );
        assert_eq!(
            super::ip_alone("x:1")
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some(
                "not an IP address: write an IPv4 or IPv6 address alone, such as 192.0.2.10 or 2001:db8::10 (no port: that is --port)"
            )
        );
        assert_eq!(
            super::stand_in_value("")
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("use 1 to 256 bytes without control characters")
        );
        assert_eq!(
            super::a_resource_name("A")
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some(
                "not a Resource's name: 1 to 63 lower-case letters, digits and underscores, starting with a letter"
            )
        );
    }

    /// The numbers of `blackbox/CONTRACT.md` ("The tool: Every command",
    /// "Exit codes"): `1` failed, `2` the command line is wrong, `3`
    /// refused or waiting for the Builder, `4` not signed in.
    #[test]
    fn the_exit_codes_are_the_contracts() {
        assert_eq!(Exit::Failed.number(), 1);
        assert_eq!(Exit::Usage.number(), 2);
        assert_eq!(Exit::Refused.number(), 3);
        assert_eq!(Exit::NotSignedIn.number(), 4);
    }
}

/// What the tool does with the API's error envelope: the reader
/// ([`refusal`], [`not_success`]) and the tool's own ending ([`Ending`]).
#[cfg(test)]
mod refusal_tests {
    use hyper::StatusCode;
    use serde_json::{Value, json};

    use super::client::{Reply, Route};
    use super::{Done, Ending, Exit, Installation, Open, not_success, refusal};

    fn at() -> Installation<'static> {
        Installation {
            domain: "example.test",
            route: Route::Plain(std::net::SocketAddr::from(([127, 0, 0, 1], 1))),
        }
    }

    fn reply(status: StatusCode, json: Option<Value>) -> Reply {
        Reply {
            status,
            json: json.map(Open::from),
        }
    }

    /// The tests of every module of the tool give `shaped` the answers they
    /// wrote as values.
    impl<'a> super::Held<'a> for Value {
        fn held(self) -> std::borrow::Cow<'a, Open> {
            std::borrow::Cow::Owned(Open::from(self))
        }
    }

    impl<'a> super::Held<'a> for &Value {
        fn held(self) -> std::borrow::Cow<'a, Open> {
            std::borrow::Cow::Owned(Open::from(self.clone()))
        }
    }

    /// What a report prints with `--json`, as a value to compare.
    fn shown(done: &Done) -> Value {
        serde_json::to_value(&done.json).expect("a report is written")
    }

    #[test]
    fn a_refusal_with_extras_is_the_reason_and_the_message() {
        let wire = json!({"error": {"reason": "migration-failed", "message": "it failed",
            "migration": "0001_a", "code": "42P01", "database_message": "no such table"}});
        let ending = not_success(at(), &reply(StatusCode::UNPROCESSABLE_ENTITY, Some(wire)));
        assert_eq!(ending.reason, "migration-failed");
        assert_eq!(ending.code, Exit::Refused.number());
        assert_eq!(ending.message.words(), "it failed");
    }

    #[test]
    fn a_refusal_without_extras_is_read_alike() {
        let wire = json!({"error": {"reason": "not-found", "message": "no such thing"}});
        let ending = not_success(at(), &reply(StatusCode::NOT_FOUND, Some(wire)));
        assert_eq!((ending.reason.as_str(), ending.code), ("not-found", 3));
    }

    /// The platform could not do it now: a failure (`1`), not a refusal.
    #[test]
    fn a_server_error_is_a_failure() {
        let wire = json!({"error": {"reason": "unavailable", "message": "later"}});
        let ending = not_success(at(), &reply(StatusCode::SERVICE_UNAVAILABLE, Some(wire)));
        assert_eq!((ending.reason.as_str(), ending.code), ("unavailable", 1));
    }

    /// An answer that is not the envelope is "unexpected", whatever else it
    /// holds, as it was; so is one that says a reason and no message (the
    /// reader has an empty message then).
    #[test]
    fn an_answer_that_is_not_an_envelope_is_unexpected() {
        for json in [
            None,
            Some(json!({"error": "text"})),
            Some(json!({"error": {"reason": "x"}})),
            Some(json!({"error": {"message": "m"}})),
            Some(json!({"error": {"reason": 3, "message": "m"}})),
            Some(json!({"other": 1})),
            Some(json!([1])),
        ] {
            let ending = not_success(at(), &reply(StatusCode::CONFLICT, json));
            assert_eq!(ending.reason, "unexpected-answer");
            assert_eq!(ending.code, Exit::Failed.number());
        }
        // The reason alone is read, for the callers that need no message.
        let only = reply(
            StatusCode::CONFLICT,
            Some(json!({"error": {"reason": "x"}})),
        );
        assert_eq!(refusal(&only).map(|r| r.reason).as_deref(), Some("x"));
        assert!(refusal(&reply(StatusCode::CONFLICT, Some(json!({"error": "t"})))).is_none());
    }

    #[test]
    fn an_ending_prints_its_reason_and_its_message() {
        let (code, done) = Ending::new(Exit::Refused, "usage", "wrong".to_owned()).printed();
        assert_eq!(code, 3);
        assert_eq!(
            shown(&done),
            json!({"error": {"reason": "usage", "message": "wrong"}})
        );
        assert_eq!(done.text, "wrong\n");
        // The installation's text is raw in JSON and escaped in words.
        let (_, done) = Ending::theirs(Exit::Refused, "x", "a\nb").printed();
        assert_eq!(
            shown(&done),
            json!({"error": {"reason": "x", "message": "a\nb"}})
        );
        assert_eq!(done.text, "a\\u{a}b\n");
    }

    #[test]
    fn an_amended_ending_has_the_sentence_and_the_field() {
        let ending = Ending::new(Exit::Failed, "unreachable", "no answer".to_owned()).amended(
            "It stays.",
            "created",
            &true,
        );
        let (_, done) = ending.printed();
        assert_eq!(
            shown(&done),
            json!({"error": {"reason": "unreachable", "message": "no answer. It stays.",
                "created": true}})
        );
        assert_eq!(done.text, "no answer. It stays.\n");
    }

    /// An ending with a report of its own keeps the report's other members
    /// and its error's extras.
    #[test]
    fn an_amended_ending_with_a_detail_keeps_the_detail() {
        let detail = Done::passing(
            json!({"error": {"reason": "check-failed", "message": "bad.", "files": ["a"]},
                "problems": [1]}),
            "bad.\n".to_owned(),
        );
        let ending = Ending::detailed(Exit::Failed, "check-failed", "bad.", detail)
            .amended("Fix.", "created", &true);
        let (_, done) = ending.printed();
        assert_eq!(
            shown(&done),
            json!({"error": {"reason": "check-failed", "message": "bad. Fix.", "files": ["a"],
                "created": true}, "problems": [1]})
        );
    }

    /// A detail that holds no error is printed as it was, untouched.
    #[test]
    fn an_amended_ending_whose_detail_has_no_error_is_left_as_it_is() {
        let detail = Done::passing(json!({"problems": [1]}), "t\n".to_owned());
        let ending =
            Ending::detailed(Exit::Failed, "x", "m", detail).amended("S.", "created", &true);
        let (_, done) = ending.printed();
        assert_eq!(shown(&done), json!({"problems": [1]}));
    }

    #[test]
    fn an_ending_made_from_a_printed_report_has_its_reason() {
        let printed = Done::passing(
            json!({"error": {"reason": "postgres-failed", "message": "m"}}),
            "m\n".to_owned(),
        );
        assert_eq!(Ending::from_printed(1, printed).reason, "postgres-failed");
        let other = Done::passing(json!({"nothing": true}), String::new());
        assert_eq!(Ending::from_printed(1, other).reason, "");
    }

    /// The go-back order: its members first, then the others sorted, on an
    /// object given in another order.
    #[test]
    fn the_ordered_line_puts_the_named_members_first() {
        let given = Open::from(json!({
            "zeta": 1, "warnings": [], "application": "a", "was": 2, "address": "x",
            "serving_version": 3, "migrations_not_undone": [], "disabled": false, "alpha": 0
        }));
        let order = [
            "application",
            "address",
            "serving_version",
            "was",
            "migrations_not_undone",
            "disabled",
            "warnings",
        ];
        assert_eq!(
            super::json_line_ordered(&given, &order),
            "{\"application\":\"a\",\"address\":\"x\",\"serving_version\":3,\"was\":2,\"migrations_not_undone\":[],\"disabled\":false,\"warnings\":[],\"alpha\":0,\"zeta\":1}\n"
        );
        // What is not an object is a plain line.
        assert_eq!(
            super::json_line_ordered(&Open::from(json!([2, 1])), &order),
            "[2,1]\n"
        );
    }

    /// A value that cannot be written leaves the original ending as it was,
    /// with its reason, its exit code and its words.
    #[test]
    fn an_amendment_that_cannot_be_written_keeps_the_original_ending() {
        struct Unwritable;
        impl serde::Serialize for Unwritable {
            fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("no"))
            }
        }
        let ending =
            Ending::new(Exit::Refused, "x", "m".to_owned()).amended("S.", "f", &Unwritable);
        assert_eq!((ending.reason.as_str(), ending.code), ("x", 3));
        assert!(ending.detail.is_none());
        assert_eq!(ending.message.words(), "m");
        let detail = Done::passing(
            json!({"error": {"reason": "y", "message": "bad."}}),
            "bad.\n".to_owned(),
        );
        let ending =
            Ending::detailed(Exit::Failed, "y", "bad.", detail).amended("S.", "f", &Unwritable);
        assert_eq!((ending.reason.as_str(), ending.code), ("y", 1));
        let (_, done) = ending.printed();
        assert_eq!(done.text, "bad.\n");
        assert_eq!(
            shown(&done),
            json!({"error": {"reason": "y", "message": "bad."}})
        );
    }

    /// An error whose `message` was not there is amended without one.
    #[test]
    fn an_amendment_does_not_write_a_message_that_was_not_there() {
        let detail = Done::passing(
            json!({"error": {"reason": "x", "files": ["a"]}}),
            "t\n".to_owned(),
        );
        let (_, done) = Ending::detailed(Exit::Failed, "x", "", detail)
            .amended("S.", "created", &true)
            .printed();
        assert_eq!(
            shown(&done),
            json!({"error": {"reason": "x", "files": ["a"], "created": true}})
        );
    }

    /// What `printed` gives, sent and made an ending again, prints the same
    /// (extras and all): the path of a `vibe dev` that answers a command.
    #[test]
    fn a_printed_ending_with_extras_makes_the_same_ending_again() {
        let first = super::deploy::detailed_refusal(
            "test-rows-failed",
            "bad",
            json!({"file": "a.sql", "statement": "x", "error": "y"}),
        );
        let (code, done) = first.printed();
        let again = Ending::from_printed(code, Done::passing(shown(&done), done.text.clone()));
        assert_eq!(again.reason, "test-rows-failed");
        let (code_again, done_again) = again.printed();
        assert_eq!(code_again, code);
        assert_eq!(shown(&done_again), shown(&done));
        assert_eq!(
            shown(&done),
            json!({"error": {"reason": "test-rows-failed", "message": "bad",
                "file": "a.sql", "statement": "x", "error": "y"}})
        );
    }
}

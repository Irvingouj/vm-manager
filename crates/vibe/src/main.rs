//! The platform program (ADR 0015).
//!
//! `VIBE_DATABASE_URL=postgres://... vibe serve --domain <domain> --listen
//! <ip:port> [--stand-in-sign-in [--administrators-group <Group>]]` serves
//! the Applications kept in the platform database, and the platform's API
//! (blackbox/CONTRACT.md); with the installation's key in `VIBE_SECRET_KEY`,
//! OIDC as the platform database's connection says (crate::oidc).
//! `VIBE_DATABASE_URL=... vibe setup` prints the setup credential (crate::setup).
//! `vibe admin connect-oidc`, `vibe sign-in`, `vibe sign-out`, `vibe whoami`, `vibe resources`, `vibe
//! applications`, `vibe pull`, `vibe new`, `vibe check`, `vibe generate`, `vibe
//! deploy`, `vibe versions`, `vibe go-back` and `vibe logs` are the Builder's tool
//! (vibe::tool). `vibe --version` names the execution core.

use std::io::Write;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tokio::net::TcpListener;

use vibe::api::{Api, Signing};
use vibe::credentials::key::InstallationKey;
use vibe::executor;
use vibe::ingress::Ingress;
use vibe::oidc::{Oidc, OidcParts, connection};
use vibe::origin::{Public, Scheme};
use vibe::platform::{Limits, Platform};
use vibe::platform_db::{self, DatabaseAddress, PlatformDatabase, PoolLimits};
use vibe::registry::is_dns_label;
use vibe::runner;
use vibe::sign_in::{NoSignIn, SignIn, StandInSignIn};
use vibe::tool;
use vibe::tool_credentials::{ToolCredentials, Unchecked};
use vibe::{log, own_tls, server, setup};

#[derive(Parser)]
#[command(
    name = "vibe",
    disable_version_flag = true,
    after_help = tool::EXIT_CODES
)]
struct Cli {
    /// Print the version and the execution core, and exit.
    #[arg(short = 'V', long)]
    version: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

/// The longest start-up may spend on the platform database: connecting,
/// creating it, bringing its structure up to date, reading what serves.
const DATABASE_START_TIMEOUT: Duration = Duration::from_secs(12);
const SERVER_STOP_WAIT: Duration = Duration::from_secs(5);

#[derive(Subcommand)]
enum Command {
    /// Serve Applications, each on <name>.<domain>, and the platform's API
    /// on api.<domain>. The platform database is named by VIBE_DATABASE_URL,
    /// the installation's key is VIBE_SECRET_KEY.
    ///
    /// The installation's key, VIBE_SECRET_KEY (32 random bytes in base64,
    /// as `openssl rand -base64 32` makes them), seals the logins of
    /// database Resources and the passwords of Applications' own databases;
    /// without it the program serves all the same, and no database Resource
    /// and no own database is served.
    ///
    /// To serve HTTPS itself, with no reverse proxy before it, set both
    /// VIBE_TLS_CERT_FILE, the PEM file of the certificate for *.<domain>
    /// and its chain, and VIBE_TLS_KEY_FILE, the PEM file of its private key
    /// (RSA of 2048 to 4096 bits, ECDSA on P-256 or P-384, or Ed25519); they
    /// are read again when they change. Without them it serves plain HTTP.
    Serve(Serve),
    /// Print the setup credential, good for 24 hours for connecting OIDC
    /// once (vibe admin connect-oidc). The platform database is named by
    /// VIBE_DATABASE_URL.
    Setup(SetupArgs),
    /// Commands for Platform administrators: connect OIDC, see and disable
    /// Applications, read the Operation log, and keep the outbound hosts, the
    /// Resources and their Grants.
    Admin(tool::AdminArgs),
    /// Sign the tool in to an installation, and keep its credential in your
    /// own configuration folder.
    SignIn(tool::SignInArgs),
    /// End the tool's credential at the installation and remove it from
    /// this machine.
    SignOut(tool::Output),
    /// Who the tool is signed in as: the User, their Groups, the
    /// installation.
    Whoami(tool::Output),
    /// Every registered Resource: its description, your Access level, and
    /// whom to ask.
    Resources(tool::Output),
    /// The Groups of the platform, by name, with their descriptions: the
    /// Groups Platform administrators keep here, which can be named where
    /// access is given.
    Groups(tool::Output),
    /// The hosts Applications may call, as the Platform administrators
    /// listed them, and who added each.
    Outbound(tool::OutboundArgs),
    /// List an Application's Secret names, destinations and schemes.
    Secrets(tool::SecretsArgs),
    /// Run, schedule and manage your own Jobs.
    Jobs(tool::JobsArgs),
    /// The limits of every request here (its time, CPU, memory, calls,
    /// response and statements), each with its unit and default, and who
    /// set it.
    Limits(tool::LimitsArgs),
    /// The Applications you contribute to and those shared with you: name,
    /// description, address, and which is which.
    Applications(tool::Output),
    /// An Application: its address, serving Version, Contributors and whom
    /// it is shared with.
    Show(tool::ShowArgs),
    /// Share the Application: let people, Groups or everyone signed in open
    /// it (--user, --email, --group, --everyone; each as often as needed).
    Share(tool::ChangeArgs<tool::SharedWith>),
    /// Stop sharing the Application with people, Groups or everyone.
    Unshare(tool::ChangeArgs<tool::SharedWith>),
    /// Change who maintains the Application: vibe contributors add|remove.
    Contributors(tool::ContributorsArgs),
    /// Pull a Resource's structure into the project, as a typed Drizzle
    /// definition (resources/<name>/schema.ts) and its link
    /// (resources/<name>/index.ts).
    Pull(tool::PullArgs),
    /// Make a new project from the template: an Application that answers
    /// one page, ready for npm install and vibe check.
    New(tool::NewArgs),
    /// Manage the project's SDK.
    Sdk(tool::SdkArgs),
    /// Check whether the project will deploy: its Manifest, its Resources,
    /// its migrations, its types and whether it loads, every problem with
    /// its fix.
    Check(tool::CheckArgs),
    /// Generate the next migration from src/db/schema.ts into migrations/,
    /// stopping before one that destroys data.
    Generate(tool::GenerateArgs),
    /// Deploy the project: build it on this machine from its last commit,
    /// check it, and send it as the Application's new Version, which goes
    /// live at its address.
    Deploy(tool::DeployArgs),
    /// The Application's Versions: each one's commit, when and by whom it
    /// was deployed, and which one serves.
    Versions(tool::VersionsArgs),
    /// Serve an earlier Version again, at once: the one before the serving
    /// Version, or --to <number>. Migrations are not undone.
    GoBack(tool::GoBackArgs),
    /// What the Application printed and the errors it did not catch,
    /// request by request; --follow prints new entries as they come.
    Logs(tool::LogsArgs),
    /// Run the project on this machine, beside a private Postgres with an
    /// empty stand-in of each pulled Resource, and send it one request as a
    /// test User of vibe.dev.json (--as builder, --as outsider, ...).
    Request(tool::RequestArgs),
    /// Keep the project running on this machine and serve it to your
    /// browser at http://<name>.localhost:7480/, as the test User you choose
    /// there; rebuilt when the project changes, until interrupted.
    Dev(tool::DevArgs),
    /// The project's local runs: what they recorded (operation-log,
    /// change-history), and reset, which starts the local databases over.
    Local(tool::LocalArgs),
    /// An Application's engine process, started by the program itself with
    /// the hidden flag `--vibe-engine` and never by a person (ADR 0024).
    #[command(long_flag = vibe::engine_processes::ENGINE_FLAG, hide = true)]
    Engine,
}

#[derive(clap::Args)]
struct Serve {
    /// The installation's domain.
    #[arg(long)]
    domain: String,
    /// The address to listen on; port 0 picks a free one.
    #[arg(long)]
    listen: SocketAddr,
    /// Development only: the caller states the User in x-vm-stand-in-* headers.
    #[arg(long)]
    stand_in_sign_in: bool,
    /// With the stand-in only: the Group whose members are Platform
    /// administrators, besides the administrators' list. With OIDC the list
    /// alone decides (vibe admin administrators).
    #[arg(long)]
    administrators_group: Option<String>,
    /// How long a tool credential lives from its sign-in, in seconds.
    #[arg(long, default_value = "2592000",
          value_parser = clap::builder::TypedValueParser::map(
              clap::value_parser!(u64).range(1..=MAX_TOOL_CREDENTIAL_LIFETIME.as_secs()),
              Duration::from_secs))]
    tool_credential_lifetime: Duration,
    /// How a browser reaches the installation: https (the default) or http.
    #[arg(long, value_enum, default_value_t = Scheme::Https)]
    public_scheme: Scheme,
    /// The port a browser reaches the installation at: 443 with https, the
    /// listening port with http, without it.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    public_port: Option<u16>,
    /// How long the Groups read at sign-in are used before the identity
    /// provider is asked again, in seconds.
    #[arg(long, default_value = "600",
          value_parser = clap::builder::TypedValueParser::map(
              clap::value_parser!(u64).range(1..=86_400), Duration::from_secs))]
    session_renewal: Duration,
    /// How long a session lives from its sign-in, in seconds.
    #[arg(long, default_value = "43200",
          value_parser = clap::builder::TypedValueParser::map(
              clap::value_parser!(u64).range(60..=2_592_000), Duration::from_secs))]
    session_lifetime: Duration,
    /// The one directory beneath which every Storage Resource's directory
    /// is: an absolute path. Without it, no Storage Resource can be
    /// registered.
    #[arg(long)]
    storage_root: Option<String>,
    /// An address or range in CIDR form whose outbound calls are opened
    /// all the same (an installation whose outside is partly inside):
    /// at most 16 times. Without it, nothing inside the machine's network
    /// or the machine itself is ever called, whatever the list says.
    #[arg(long, value_name = "RANGE")]
    outbound_private: Vec<String>,
}

/// `vibe setup`.
#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
struct SetupArgs {
    #[command(subcommand)]
    command: Option<SetupCommand>,
    /// Print exactly one JSON object on standard output.
    #[arg(long)]
    json: bool,
}

/// What `vibe setup` does besides printing the setup credential.
#[derive(clap::Subcommand)]
enum SetupCommand {
    /// Add people, addresses and Groups to the administrators' list, on the
    /// installation's host, with no sign-in: the way back in when nobody on
    /// the list can sign in. It never removes. A running program follows
    /// within 5 seconds. The platform database is named by
    /// VIBE_DATABASE_URL.
    Administrator(tool::WhoArgs),
}

/// The longest lifetime `--tool-credential-lifetime` takes: ten years.
const MAX_TOOL_CREDENTIAL_LIFETIME: Duration = Duration::from_secs(10 * 366 * 24 * 60 * 60);

/// Why `vibe serve` or `vibe setup` could not start: said once on standard
/// error after the command's name, and the exit code is 1. Never a
/// password: the database address is judged without being repeated.
#[derive(Debug, thiserror::Error)]
enum StartFailed {
    #[error("{0}")]
    Trust(#[from] vibe::trust::ConfigError),
    #[error("the domain {0:?} is not a domain name: use DNS labels joined by dots")]
    NotADomain(String),
    #[error(
        "--administrators-group belongs to the stand-in (--stand-in-sign-in): with OIDC, the Platform administrators are the administrators' list, named when OIDC is connected (`vibe admin connect-oidc --administrator-email <address>`, `--administrator-user <id>` or `--administrator-group <Group>`) and changed with `vibe admin administrators` or, on the host, `vibe setup administrator`"
    )]
    AdministratorsGroupWithoutStandIn,
    #[error(
        "--stand-in-sign-in is for tests and the local run only: it needs a loopback --listen address, not {0}"
    )]
    StandInNotOnLoopback(SocketAddr),
    #[error("--outbound-private {0}")]
    OutboundPrivate(vibe::outbound::PrivateProblem),
    #[error(
        "--public-scheme http cannot be given with {} and {}: with them the program serves HTTPS itself; leave --public-scheme out (https), or unset the two to serve plain HTTP",
        own_tls::CERT_VARIABLE,
        own_tls::KEY_VARIABLE
    )]
    HttpWithOwnTls,
    #[error("{0}")]
    OwnTls(#[from] own_tls::Problem),
    #[error("{0}")]
    StorageRoot(#[from] vibe::storage::RootProblem),
    #[error("{0}")]
    Key(#[from] vibe::credentials::key::KeyProblem),
    #[error("{0}")]
    Open(#[from] platform_db::OpenError),
    #[error("cannot start the server's runtime: {0}")]
    ServerRuntime(std::io::Error),
    #[error("{0}")]
    Signals(#[from] vibe::signals::ListenError),
    #[error("cannot start the runtime: {0}")]
    Runtime(std::io::Error),
    #[error("the platform database did not answer in time")]
    DatabaseLate,
    #[error("the OIDC connection cannot be read: {0}")]
    ConnectionUnread(platform_db::DbError),
    #[error(
        "--stand-in-sign-in cannot be switched on: this platform database holds an OIDC connection, and the stand-in cannot be on together with OIDC (it is for tests and the local run only)"
    )]
    StandInWithOidc,
    #[error("cannot listen on {address}: {error}")]
    Listen {
        address: SocketAddr,
        error: std::io::Error,
    },
    #[error("cannot read the listening address: {0}")]
    ListeningAddress(std::io::Error),
    #[error("the setup credential cannot be kept: {0}")]
    SetupNotKept(platform_db::DbError),
    #[error("the administrators' list cannot be changed: {0}")]
    AdministratorsNotKept(platform_db::DbError),
    #[error(
        "the platform database did not answer within {} seconds: check {} and that Postgres is running",
        DATABASE_START_TIMEOUT.as_secs(),
        platform_db::VARIABLE
    )]
    SetupLate,
    #[error("the operating system gave no randomness: run vibe setup again")]
    NoRandomness,
    #[error(
        "{} is not set: set it to {}",
        platform_db::VARIABLE,
        platform_db::FORM
    )]
    DatabaseUrlNotSet,
    #[error(
        "{} is not UTF-8: set it to {}",
        platform_db::VARIABLE,
        platform_db::FORM
    )]
    DatabaseUrlNotText,
    #[error(
        "{variable} cannot be read: {problem}. Set it to {form}",
        variable = platform_db::VARIABLE,
        form = platform_db::FORM
    )]
    DatabaseUrl {
        problem: platform_db::AddressProblem,
    },
}

/// The storage root named is not there or is no directory: said once, and
/// the program starts all the same.
#[derive(serde::Serialize)]
struct StorageRootUnusable {
    problem: vibe::storage::directory::Problem,
}

impl log::Record for StorageRootUnusable {
    const EVENT: &'static str = "storage-root-unusable";
    const LEVEL: log::Severity = log::Severity::Warn;
}

/// The platform database is not a Postgres of the major version the
/// platform needs: nothing was written to it.
#[derive(serde::Serialize)]
struct PostgresVersionUnsupported<'a> {
    found: &'a str,
    /// The version needed, as text (as it was always written).
    needed: String,
}

impl log::Record for PostgresVersionUnsupported<'_> {
    const EVENT: &'static str = "postgres-version-unsupported";
    const LEVEL: log::Severity = log::Severity::Warn;
}

/// The OIDC connection kept in the platform database cannot be opened with
/// this installation's key (or with none).
#[derive(serde::Serialize)]
struct OidcConnectionUnusable {
    reason: Unusable,
    message: &'static str,
}

impl log::Record for OidcConnectionUnusable {
    const EVENT: &'static str = "oidc-connection-unusable";
    const LEVEL: log::Severity = log::Severity::Warn;
}

/// Why the OIDC connection kept cannot be used.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Unusable {
    /// The program has no installation's key.
    NoSecretKey,
    /// It was sealed under another key.
    AnotherSecretKey,
}

/// The program serves: where, for which domain, the Applications it serves
/// at start, and how a request is signed in.
#[derive(serde::Serialize)]
struct Listening<'a> {
    address: String,
    domain: &'a str,
    applications: Vec<&'a str>,
    // A wire shape: the record's member is a bool, as it was always
    // written.
    stand_in_sign_in: bool,
    sign_in: SignInKind,
    tls: bool,
    outbound_private: &'a [String],
}

impl log::Record for Listening<'_> {
    const EVENT: &'static str = "listening";
    const LEVEL: log::Severity = log::Severity::Info;
}

/// How a request is signed in, as `listening` says it.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum SignInKind {
    Oidc,
    StandIn,
    None,
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // Help and usage errors alike; clap knows which stream and code.
            error.print().ok();
            return if error.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    match cli.command {
        // An Application's engine process: the program started its own
        // executable with the hidden flag (ADR 0024).
        Some(Command::Engine) => match vibe_engine::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                say_on_stderr(&format!("vibe engine: {error}"));
                ExitCode::FAILURE
            }
        },
        _ if cli.version => match version() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        Some(Command::Serve(serve)) => match run(&serve) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                say_on_stderr(&format!("vibe serve: {message}"));
                ExitCode::FAILURE
            }
        },
        Some(Command::Setup(args)) => match &args.command {
            Some(SetupCommand::Administrator(who)) => run_setup_administrator(who),
            None => run_setup(&args),
        },
        Some(Command::Admin(args)) => {
            // What the command line cannot check alone is a usage error
            // too, told the same way.
            if let Some(problem) = tool::admin_usage_problem(&args) {
                let error = <Cli as clap::CommandFactory>::command()
                    .error(clap::error::ErrorKind::ArgumentConflict, problem);
                error.print().ok();
                return ExitCode::from(2);
            }
            tool::run(tool::Command::Admin(args))
        }
        Some(Command::SignIn(args)) => tool::run(tool::Command::SignIn(args)),
        Some(Command::SignOut(output)) => tool::run(tool::Command::SignOut(output)),
        Some(Command::Whoami(output)) => tool::run(tool::Command::Whoami(output)),
        Some(Command::Resources(output)) => tool::run(tool::Command::Resources(output)),
        Some(Command::Groups(output)) => tool::run(tool::Command::Groups(output)),
        Some(Command::Outbound(args)) => tool::run(tool::Command::Outbound(args)),
        Some(Command::Secrets(args)) => tool::run(tool::Command::Secrets(args)),
        Some(Command::Jobs(args)) => tool::run(tool::Command::Jobs(args)),
        Some(Command::Limits(args)) => tool::run(tool::Command::Limits(args)),
        Some(Command::Applications(output)) => tool::run(tool::Command::Applications(output)),
        Some(Command::Pull(args)) => tool::run(tool::Command::Pull(args)),
        Some(Command::New(args)) => tool::run(tool::Command::New(args)),
        Some(Command::Sdk(args)) => tool::run(tool::Command::Sdk(args)),
        Some(Command::Check(args)) => tool::run(tool::Command::Check(args)),
        Some(Command::Generate(args)) => tool::run(tool::Command::Generate(args)),
        Some(Command::Deploy(args)) => tool::run(tool::Command::Deploy(args)),
        Some(Command::Versions(args)) => tool::run(tool::Command::Versions(args)),
        Some(Command::GoBack(args)) => tool::run(tool::Command::GoBack(args)),
        Some(Command::Logs(args)) => tool::run(tool::Command::Logs(args)),
        Some(Command::Request(args)) => tool::run(tool::Command::Request(args)),
        Some(Command::Dev(args)) => tool::run(tool::Command::Dev(args)),
        Some(Command::Local(args)) => tool::run(tool::Command::Local(args)),
        Some(Command::Show(args)) => tool::run(tool::Command::Show(args)),
        Some(Command::Share(args)) => tool::run(tool::Command::Share(args)),
        Some(Command::Unshare(args)) => tool::run(tool::Command::Unshare(args)),
        Some(Command::Contributors(args)) => tool::run(tool::Command::Contributors(args)),
        None => {
            say_on_stderr(
                "vibe: name a command (see vibe --help): vibe sign-in ..., vibe serve ..., or vibe --version",
            );
            ExitCode::from(2)
        }
    }
}

/// A line on standard error; when standard error is gone, there is no one
/// to tell, and the program goes on to its exit code.
fn say_on_stderr(line: &str) {
    let mut err = std::io::stderr().lock();
    writeln!(err, "{line}").and_then(|()| err.flush()).ok();
}

/// Written through a handle, so that a closed standard output is an error,
/// not a panic.
fn version() -> std::io::Result<()> {
    let snapshot = if vibe_engine::has_startup_snapshot() {
        "present"
    } else {
        "none"
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "vibe {}", env!("CARGO_PKG_VERSION"))?;
    writeln!(
        out,
        "execution core: openworkers-core v0.18.1, openworkers-runtime-v8 v0.18.7 (patched, vendor/VENDORED.md)"
    )?;
    writeln!(out, "V8 startup snapshot: {snapshot}")?;
    out.flush()
}

fn run(serve: &Serve) -> Result<(), StartFailed> {
    // The authorities trusted for the identity provider, read at start:
    // a VIBE_CA_FILE that cannot be used is a start-up failure.
    vibe::trust::client_config()?;
    let domain = serve.domain.trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() || !domain.split('.').all(is_dns_label) {
        // Copied once, into the message of a start that fails.
        return Err(StartFailed::NotADomain(serve.domain.clone()));
    }
    if serve.administrators_group.is_some() && !serve.stand_in_sign_in {
        return Err(StartFailed::AdministratorsGroupWithoutStandIn);
    }
    if serve.stand_in_sign_in && !serve.listen.ip().is_loopback() {
        return Err(StartFailed::StandInNotOnLoopback(serve.listen));
    }
    // The ranges the operator opens for outbound calls, parsed here: a
    // value that is not an address or a range stops the start, before the
    // platform database is opened.
    let outbound_private = vibe::outbound::PrivateRanges::parse(&serve.outbound_private)
        .map_err(StartFailed::OutboundPrivate)?;
    // The program's own TLS (crate::own_tls): both files or neither, checked
    // here, before anything else is started.
    let own_tls = match own_tls::Files::from_environment()? {
        None => None,
        Some(_) if serve.public_scheme == Scheme::Http => {
            return Err(StartFailed::HttpWithOwnTls);
        }
        Some(files) => {
            let loaded = own_tls::load(&files, &domain)?;
            loaded.log();
            Some((files, loaded))
        }
    };
    // The storage root: an absolute path, or a start-up failure. One that is
    // not there or is no directory is said once, and the program starts
    // all the same (blackbox/CONTRACT.md, "Storage: The storage root").
    let storage_root = match serve.storage_root.as_deref() {
        None => None,
        Some(text) => {
            let root = vibe::storage::Root::new(text)?;
            if let Some(problem) = root.problem() {
                log::report(&StorageRootUnusable { problem });
            }
            Some(root)
        }
    };
    let key = InstallationKey::from_environment()?;
    // The keys that seal Resources' connections and own databases'
    // passwords, made from the installation's key for their uses alone.
    let vault = key
        .as_ref()
        .map(|key| vibe::credentials::Vault::new(key).map(Arc::new))
        .transpose()?;
    let address = database_address()?;
    let sign_in: Box<dyn SignIn> = if serve.stand_in_sign_in {
        Box::new(StandInSignIn)
    } else {
        Box::new(NoSignIn)
    };
    let stand_in_group: Option<Arc<str>> = serve.administrators_group.as_deref().map(Arc::from);
    // The open files its bounds need, before anything is opened for them.
    vibe::open_files::raise_and_log();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(StartFailed::ServerRuntime)?;
    runtime.block_on(async move {
        let mut signals = vibe::signals::Signals::listen(&[
            vibe::signals::Stop::Interrupt,
            vibe::signals::Stop::Terminate,
        ])?;
        let limits = Limits {
            pool: PoolLimits::default(),
            executor: executor::Limits::default(),
            runner: runner::Limits::default(),
            start: DATABASE_START_TIMEOUT,
        };
        let Platform {
            database,
            registry,
            resources,
            outbound,
            secrets,
            logs,
            writer,
            log,
            runner,
            usage,
            usage_writer,
            storage,
            administrators,
            administrators_follower,
            limits: installation_limits,
            ..
        } = Platform::open(
            &address,
            limits,
            storage_root,
            outbound_private,
            vibe::outbound::Itself {
                domain: Arc::from(domain.as_str()),
                list: vibe::outbound::ListOf::Installation,
            },
            vault,
        )
        .await.inspect_err(|error| {
            if let Some(found) = &error.unsupported_version {
                log::report(&PostgresVersionUnsupported {
                    found,
                    needed: platform_db::POSTGRES_MAJOR.to_string(),
                });
            }
        })?;
        let stored = tokio::time::timeout(DATABASE_START_TIMEOUT, connection::read(&database))
            .await
            .map_err(|_| StartFailed::DatabaseLate)?
            .map_err(StartFailed::ConnectionUnread)?;
        if serve.stand_in_sign_in && stored.is_some() {
            return Err(StartFailed::StandInWithOidc);
        }
        let renewal = serve.session_renewal;
        let credentials = Arc::new(ToolCredentials::new(
            Arc::clone(&database),
            serve.tool_credential_lifetime,
            renewal,
            if serve.stand_in_sign_in {
                Unchecked::Taken
            } else {
                Unchecked::Refused
            },
        ));
        let domain: Arc<str> = Arc::from(domain);
        // The pair in use, the configuration built on it once, and the task
        // that looks at the files, owned here.
        let mut watching = tokio::task::JoinSet::new();
        let tls = match own_tls {
            None => None,
            Some((files, loaded)) => {
                let in_use = own_tls::InUse::new(&loaded);
                let config = own_tls::server_config(&in_use)?;
                watching.spawn(own_tls::watch(
                    files,
                    Arc::clone(&domain),
                    in_use,
                    loaded.digest(),
                ));
                Some(server::Tls {
                    acceptor: tokio_rustls::TlsAcceptor::from(config),
                    handshake: own_tls::HANDSHAKE_LIMIT,
                })
            }
        };
        let serves_tls = tls.is_some();
        let listener = TcpListener::bind(serve.listen)
            .await
            .map_err(|error| StartFailed::Listen {
                address: serve.listen,
                error,
            })?;
        let address = listener
            .local_addr()
            .map_err(StartFailed::ListeningAddress)?;
        let public = Public::new(
            serve.public_scheme,
            serve.public_port.unwrap_or(match serve.public_scheme {
                Scheme::Https => 443,
                Scheme::Http => address.port(),
            }),
        );
        let oidc = match key.as_ref().filter(|_| !serve.stand_in_sign_in) {
            Some(key) => Some(Arc::new(Oidc::new(
                key,
                OidcParts {
                    database: Arc::clone(&database),
                    credentials: Arc::clone(&credentials),
                    registry: Arc::clone(&registry),
                    administrators: Arc::clone(&administrators),
                    resources: Arc::clone(&resources),
                    domain: Arc::clone(&domain),
                    public,
                    renewal,
                    lifetime: serve.session_lifetime,
                },
            )?)),
            None => None,
        };
        if let Some(stored) = &stored {
            let unusable = match &oidc {
                None => Some(Unusable::NoSecretKey),
                Some(oidc) if !oidc.take_stored(stored)? => Some(Unusable::AnotherSecretKey),
                Some(_) => None,
            };
            if let Some(reason) = unusable {
                log::report(&OidcConnectionUnusable {
                    reason,
                    message: "the OIDC connection in the platform database cannot be used with this installation's key: connect OIDC again (vibe setup, then vibe admin connect-oidc)",
                });
            }
        }
        let connected = oidc.as_ref().is_some_and(|o| o.connected().is_some());
        let sign_in_kind = match (connected, sign_in.is_stand_in()) {
            (true, _) => SignInKind::Oidc,
            (false, true) => SignInKind::StandIn,
            (false, false) => SignInKind::None,
        };
        let serving = registry.serving_names();
        log::report(&Listening {
            address: address.to_string(),
            domain: &domain,
            applications: serving.iter().map(AsRef::as_ref).collect(),
            stand_in_sign_in: sign_in.is_stand_in(),
            sign_in: sign_in_kind,
            tls: serves_tls,
            outbound_private: &serve.outbound_private,
        });
        let ingress = Arc::new(Ingress {
            resources: Arc::clone(&resources),
            api: Api::new(
                Arc::clone(&registry),
                resources,
                outbound,
                secrets,
                installation_limits,
                Arc::clone(&storage),
                log,
                Arc::clone(&logs),
                Arc::clone(&credentials),
                Arc::clone(&domain),
                Signing {
                    stand_in: serve.stand_in_sign_in,
                    stand_in_group,
                    administrators: Arc::clone(&administrators),
                    oidc: oidc.as_ref().map(Arc::clone),
                    database: Arc::clone(&database),
                    public,
                    everyone_write_page: vibe::dashboard::everyone_write_page,
                },
            ),
            domain,
            registry,
            sign_in,
            oidc,
            public,
            credentials,
            runner,
            logs,
            // 5 GiB and 64 KiB: the bound of a request's body, under
            // `vibe serve` and in the local run alike (blackbox/CONTRACT.md,
            // "What an Application is handed").
            max_request_body_bytes: vibe::ingress::MAX_REQUEST_BODY_BYTES,
            decides_opening: true,
            usage: Some(usage),
        });
        // The platform's own surfaces are routed in `hosts` (ADR 0030), as
        // `server::serve` does; the program stops on the first signal.
        let scheduler = vibe::scheduler::start(Arc::clone(&ingress), Arc::clone(&database));
        server::serve_until(
            vec![listener],
            Arc::new(vibe::hosts::Hosts::new(Arc::clone(&ingress))),
            server::Limits::default(),
            tls,
            async move {
                signals.next().await;
            },
        )
        .await;
        drop(scheduler);
        ingress.runner.stop(SERVER_STOP_WAIT).await;
        watching.shutdown().await;
        storage.files.stop(vibe::storage::files::STOP_WAIT).await;
        drop(writer);
        drop(usage_writer);
        drop(administrators_follower);
        Ok(())
    })
}

/// `vibe setup`: the platform database brought up to date, then the setup
/// credential made and printed once. Failures are those of a start-up:
/// exit code 1, a message that never shows a password.
fn run_setup(args: &SetupArgs) -> ExitCode {
    match setup_credential() {
        Ok(made) => {
            let written = if args.json {
                // The one line the credential is printed in, once.
                serde_json::to_string(&SetupLine {
                    expires_at: made.expires_at,
                    setup_credential: made.credential.hidden(),
                })
                .map_err(std::io::Error::other)
                .and_then(|line| write_out(&format!("{line}\n")))
            } else {
                say_on_stderr(&format!(
                    "The setup credential, good until {} for connecting OIDC once:\n\
                     put it in VIBE_SETUP_CREDENTIAL and the client secret in VIBE_OIDC_CLIENT_SECRET, then run\n\
                     vibe admin connect-oidc --domain <domain> --issuer <URL> --client-id <id> --administrator-email <your address>\n\
                     (with --port <n> for HTTPS on another port than 443, or --connect <ip:port> on this machine)\n\
                     A second vibe setup ends this credential.",
                    made.expires_at
                ));
                write_out(&format!("{}\n", made.credential.expose()))
            };
            if written.is_ok() {
                ExitCode::SUCCESS
            } else {
                say_on_stderr(
                    "vibe setup: the setup credential could not be written out: run vibe setup again",
                );
                ExitCode::FAILURE
            }
        }
        Err(message) => {
            say_on_stderr(&format!("vibe setup: {message}"));
            ExitCode::FAILURE
        }
    }
}

/// `vibe setup administrator`: the platform database brought up to date,
/// then the entries added by `host` in one transaction, or nothing. What
/// was added and the list after are printed; `ambiguous-email` and
/// `too-many` end it with exit code 1 (the reason in `error.reason` with
/// `--json`); its other failures are `vibe setup`'s. It writes no log
/// record: it is not the program.
fn run_setup_administrator(who: &tool::WhoArgs) -> ExitCode {
    let applied = match administrators_added(who) {
        Ok(applied) => applied,
        Err(message) => {
            say_on_stderr(&format!("vibe setup administrator: {message}"));
            return ExitCode::FAILURE;
        }
    };
    match vibe::api::made_on_host(applied) {
        Ok(made) => {
            let view = vibe::administrators::AddedView::of(&made);
            let written = if who.json() {
                serde_json::to_string(&view)
                    .map_err(std::io::Error::other)
                    .and_then(|line| write_out(&format!("{line}\n")))
            } else {
                write_out(&added_words(&view))
            };
            if written.is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(refused) => {
            if who.json() {
                serde_json::to_string(&refused)
                    .map_err(std::io::Error::other)
                    .and_then(|line| write_out(&format!("{line}\n")))
                    .ok();
            }
            say_on_stderr(&format!(
                "vibe setup administrator: {}",
                refused.error.message
            ));
            ExitCode::FAILURE
        }
    }
}

/// What `vibe setup administrator` added, in words: each entry, or that
/// each was there already.
fn added_words(view: &vibe::administrators::AddedView<'_>) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    if view.added.is_empty() {
        text.push_str("Nothing added: each was on the administrators' list already.\n");
    } else {
        text.push_str("Added to the administrators:\n");
        for entry in &view.added {
            let who = entry.who();
            if entry.holder.named.group.is_some() {
                let source = entry
                    .holder
                    .named
                    .source
                    .unwrap_or(vibe::who::Source::Directory);
                writeln!(text, "  group {who} ({})", source.word()).ok();
            } else if entry.holder.named.pending == Some(true) {
                writeln!(text, "  {who} (has not signed in yet)").ok();
            } else {
                writeln!(text, "  {who}").ok();
            }
        }
    }
    text
}

/// The platform database opened (and brought up to date) and the entries
/// added, within [`DATABASE_START_TIMEOUT`].
fn administrators_added(who: &tool::WhoArgs) -> Result<vibe::administrators::Applied, StartFailed> {
    vibe::trust::client_config()?;
    let address = database_address()?;
    let asked = who.asked();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(StartFailed::Runtime)?;
    runtime.block_on(async move {
        tokio::time::timeout(DATABASE_START_TIMEOUT, async {
            let database = PlatformDatabase::open(&address, &PoolLimits::default()).await?;
            vibe::administrators::add_on_host(&database, asked)
                .await
                .map_err(StartFailed::AdministratorsNotKept)
        })
        .await
        .map_err(|_| StartFailed::SetupLate)?
    })
}

/// `vibe setup --json`'s line. The members are in the order the line has
/// always had them (by name), and the credential is written by
/// `hidden::store`, the one way a secret is written out.
#[derive(serde::Serialize)]
struct SetupLine<'a> {
    expires_at: vibe::calendar::Timestamp,
    #[serde(serialize_with = "vibe::hidden::store")]
    setup_credential: &'a vibe::hidden::HiddenText,
}

fn write_out(text: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
}

/// The platform database opened (and brought up to date) and the setup
/// credential made, within [`DATABASE_START_TIMEOUT`].
fn setup_credential() -> Result<setup::Made, StartFailed> {
    vibe::trust::client_config()?;
    let address = database_address()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(StartFailed::Runtime)?;
    runtime.block_on(async move {
        let made = tokio::time::timeout(DATABASE_START_TIMEOUT, async {
            let database = PlatformDatabase::open(&address, &PoolLimits::default()).await?;
            setup::make(&database)
                .await
                .map_err(StartFailed::SetupNotKept)
        })
        .await
        .map_err(|_| StartFailed::SetupLate)??;
        made.ok_or(StartFailed::NoRandomness)
    })
}

/// `VIBE_DATABASE_URL`, read (crate::config). The message never repeats its
/// value, which holds a password.
fn database_address() -> Result<DatabaseAddress, StartFailed> {
    let value = match vibe::config::secret(vibe::config::Secret::DatabaseUrl) {
        Ok(Some(value)) => value,
        Ok(None) => return Err(StartFailed::DatabaseUrlNotSet),
        Err(_) => return Err(StartFailed::DatabaseUrlNotText),
    };
    DatabaseAddress::parse(value.as_str()).map_err(|problem| StartFailed::DatabaseUrl { problem })
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command, Duration, MAX_TOOL_CREDENTIAL_LIFETIME};
    use clap::Parser;
    use vibe::tool_credentials::DEFAULT_LIFETIME;

    /// `--tool-credential-lifetime`'s default is written as the text its
    /// help shows: it is the credentials' own default.
    #[test]
    fn the_default_lifetime_on_the_command_line_is_the_credentials_default() {
        <Cli as clap::CommandFactory>::command().debug_assert();
        let cli = Cli::try_parse_from([
            "vibe",
            "serve",
            "--domain",
            "d.test",
            "--listen",
            "127.0.0.1:0",
        ])
        .unwrap();
        let Some(Command::Serve(serve)) = cli.command else {
            panic!("not `vibe serve`");
        };
        assert_eq!(serve.tool_credential_lifetime, DEFAULT_LIFETIME);
        assert!(DEFAULT_LIFETIME <= MAX_TOOL_CREDENTIAL_LIFETIME);
        assert_eq!(
            MAX_TOOL_CREDENTIAL_LIFETIME,
            Duration::from_secs(316_224_000)
        );
        assert_eq!(serve.session_renewal, Duration::from_secs(600));
        assert_eq!(serve.session_lifetime, Duration::from_secs(43_200));
    }
}

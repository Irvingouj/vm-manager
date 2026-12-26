//! The platform program (ADR 0015). It keeps Applications and their
//! Versions in the platform database, takes them in through the platform's
//! API, and serves each Application's serving Version on its own subdomain
//! (ADR 0011) to signed-in Users.
//!
//! The parts, each behind a small interface. Which may depend on which is
//! `docs/architecture/module-map.md`, and a test holds the code to it:
//!
//! - [`ingress`]: from an HTTP request to an Application and a User, and
//!   from the Application's answer back to an HTTP response.
//! - [`sign_in`]: who is this request's User, by the development
//!   stand-in or the local run's choice.
//! - [`oidc`]: OIDC sign-in and per-subdomain sessions: the sign-in
//!   address, the sessions in the platform database, their renewal.
//! - [`origin`]: the addresses a browser reaches, and the rule that
//!   refuses a request from another origin.
//! - [`cookies`]: the platform's cookies, kept from Application code.
//! - [`runner`]: the Request runner. Runs an Application's
//!   `fetch(request, ctx)` in a fresh context, with the request in flight
//!   held by the host.
//! - [`gateway`]: where every operation from Application code enters the
//!   host, and is decided.
//! - [`resources`]: the Resources (shared databases) and their Grants,
//!   held in memory in step with the platform database.
//! - [`credentials`]: the installation's key, sealing under it, and secrets
//!   that do not print; and what it seals besides OIDC: a database
//!   Resource's connection and an own database's role passwords.
//! - [`outbound`]: the one list of hosts Applications may call, held in
//!   memory in step with the platform database, and the ranges the
//!   operator of the machine may open for those calls.
//! - [`limits`]: what one request may use (blackbox/CONTRACT.md, "Limits
//!   per request"): the table of the eight limits, the installation's set
//!   held in memory in step with the platform database, and what a request
//!   and a statement take of it.
//! - [`executor`]: the Database executor: bounded pools of connections to
//!   shared databases and the limits of one statement.
//! - [`statement`]: a statement without its values, for the Operation log.
//! - [`check`]: the statement check, Application SQL's hygiene before it
//!   is sent.
//! - [`oplog`]: the Operation log, in the platform database.
//! - [`structure`]: the Structure puller: a shared database's catalogs,
//!   read as a Drizzle definition and a fingerprint.
//! - [`own_db`]: the Own-database provisioner and migrator: each
//!   Application's own database, its three roles, its migrations, and the
//!   runtime role's pool.
//! - [`migration_text`]: a migration's text split into the single
//!   statements the migrator sends, and the rules on it.
//! - [`platform_db`]: the platform database: connecting (and creating it),
//!   its structure in numbered steps, a bounded pool.
//! - [`registry`]: the Application registry: Applications, Contributors,
//!   Versions, and the serving Version of each, held in memory too.
//! - [`dashboard`]: the Dashboard at `dashboard.<domain>`: the list of a
//!   person's Applications and the sharing of each, pages with no script.
//! - [`api`]: the platform's API at `api.<domain>`: HTTP in, registry
//!   calls, JSON out.
//! - [`answer`]: an answer of the API, and the one shape of an error's
//!   body.
//! - [`tool_credentials`]: the credentials the Builder's tool signs in to
//!   the API with, kept in the platform database as digests.
//! - [`tool`]: the same program run as the Builder's command-line tool.
//! - [`app_logs`]: Logs: what Applications printed and did not catch,
//!   request by request, written to the platform database off the
//!   requests' path, and read through the API.
//! - [`hex`]: bytes as lower-case hex, the one encoder.
//! - [`body`]: reading a bounded request body within a time bound.
//! - [`percent`]: percent-encoding and strict percent-decoding of UTF-8 text.
//! - [`log`]: the program's log, one JSON record per line.
//! - [`hosts`]: the request service `vibe serve` drives: which surface a
//!   request's host names, and that surface's axum router.
//! - [`server`]: the listening socket and the connections.
//! - [`sent`]: the body a response sends: whole, or a body the host feeds
//!   streamed to the client and ended early when it must be.
//! - [`task`]: a spawned task and the value that owns it.
//! - [`own_tls`]: the program serving HTTPS itself: its certificate and
//!   key, checked at start and looked at again when they change.
//! - [`theme`]: the one theme of every page of the platform's own: its
//!   stylesheet, its marks and the shell of a page.
//! - [`platform`]: the parts above put together, for `vibe serve` and for
//!   the local run alike.

#[macro_use]
extern crate vibe_protocol;
#[macro_use]
mod words;

pub mod administrators;
pub mod answer;
pub mod api;
pub(crate) mod api_login;
pub mod api_path;
pub mod app_logs;
pub mod body;
pub mod body_streams;
pub mod bounded;
pub mod calendar;
pub mod check;
mod child;
pub mod client;
pub mod clock;
pub mod config;
pub mod cookies;
pub mod credentials;
pub mod dashboard;
pub mod disk;
pub mod engine_processes;
pub mod executor;
pub mod gateway;
pub mod groups;
pub mod hex;
pub mod hidden;
pub mod host_port;
mod hosted_git;
pub mod hosts;
pub mod http_drive;
pub mod http_read;
pub mod ingress;
pub mod job_id;
pub(crate) mod jobs;
pub mod limits;
pub mod load;
pub mod log;
pub mod migration_text;
pub mod oidc;
pub mod open_files;
pub(crate) mod opening;
pub mod oplog;
pub mod origin;
pub mod outbound;
pub mod own_db;
pub mod own_tls;
pub mod page_input;
pub mod page_routes;
pub mod percent;
pub mod platform;
pub mod platform_db;
pub mod platform_groups;
pub mod query;
pub mod random;
pub mod read_back;
pub mod registry;
mod request_id;
pub(crate) mod resource_access;
pub(crate) mod resource_changes;
pub mod resource_name;
pub mod resources;
pub mod retention;
pub mod route_table;
pub mod runner;
pub mod scheduler;
pub mod scheme;
pub use credentials::application as secrets;
pub mod sent;
pub mod server;
mod serving;
pub mod setup;
pub mod shares;
pub mod sign_in;
pub mod signals;
pub mod statement;
pub mod static_serve;
pub mod static_site;
pub mod storage;
pub mod structure;
pub mod theme;
pub mod throttle;
pub mod tool;
pub mod tool_credentials;
pub mod trust;
pub mod usage;
pub mod user;
pub mod version_number;
pub mod wait;
pub mod who;

// What the program shares with an engine process, and the values the
// protocol names, are `vibe-protocol`'s: their paths in the program stay
// `crate::open` and the like.
pub use vibe_protocol::{application_name, boundary, open, task};

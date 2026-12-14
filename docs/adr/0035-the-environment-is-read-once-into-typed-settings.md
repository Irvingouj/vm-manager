---
status: accepted
---

# The environment is read once into typed settings, and the arguments are clap's

Decided by the product owner's goal of 2026-11-29 (one formal mechanism for each recurring concern, a machine check holds it, a thing that does not work fails at start). How it is applied below is chosen by the agent. Held by `blackbox/tests/structure_config.rs` (AGENTS.md, rule 27).

## What is decided

- **`crate::config` is the one reader of the process's environment, and the variables are a closed set.** `config::Variable` has one variant for each variable the program reads (19), its name written once in one macro; the one reader (`from_process`, one call to `std::env::var_os`) takes a `Variable`, so reading a new variable means adding a variant, a name in `structure_config.rs` and a mention in `blackbox/CONTRACT.md`. The test holds the list of names equal to the enum, and every name to be in the contract (all 19 are today; the table of the undocumented is empty).
- **What is not a secret is `config::Settings`**, built once the first time `config::settings()` is asked: `Option<PathBuf>` (`VIBE_CA_FILE`, `VIBE_LOCAL_POSTGRES_BIN`), `TlsFiles` (the two TLS files, both or neither), `LogSetting` (`VIBE_LOG`), the mirror (a `String` that `config` has checked is an `http://` or `https://` address with a host, `url::Url`), `BROWSER`'s words, the user's folders as absolute paths. A member that can be wrong holds a `Result` with the one `ConfigError` (thiserror, `Clone`), whose variants name the variable and never a value. A `String` member of `Settings` needs a row with its reason in the test (today the mirror and `BROWSER`'s words).
- **A secret is not kept.** The installation's key, the OIDC client secret, the setup credential, a login's password and the platform database's address are not members of `Settings` and are in no `static`: `config::secret(Secret::..)` and `config::installation_key()` read the variable when a caller takes it and hand it over as a `Hidden`, which the caller drops and which is wiped. `vibe serve` never holds the passwords of `vibe admin resource register`, and the key is not copied (`InstallationKey::from_environment` takes the value `config` returned). The environment itself still holds the value, as it does for every process.
- **Checked when a role takes the member.** The tool takes its settings before any network call, in each command: the credential's folder (`Place::from_environment`) before the installation is reached, the client secret and the setup credential first in `connect_oidc`, the passwords before `signed_in()` in `register`/`logins`, the opener before the port is served, the mirror and the Postgres folder in `programs()`, which every local command runs before it starts a Postgres. A variable only the platform reads (`VIBE_SECRET_KEY`) does not stop `vibe sign-in`. **For `vibe serve`**, `config::for_serve()` takes what it takes at start, in the order of its start-up failures: the TLS pair, the key, the platform database's address (set and text; `platform_db::DatabaseAddress` judges its form) and returns the first that is wrong as the typed error. It is unit-tested and **not yet called**. `main.rs` takes the address with `config::secret(Secret::DatabaseUrl)` (2026-11-30); what is left is to call `for_serve` first and drop its hand checks (`--administrators-group` needs `--stand-in-sign-in`: clap `requires`; `--storage-root`: a `PathBuf`; `--outbound-private`: a `value_parser`; the loopback rule; the domain). Until then the order is kept by the modules' public functions that `main.rs` calls (`trust::client_config`, `own_tls::Files::from_environment`, `InstallationKey::from_environment`), which take their member from `config`. The trust file itself is judged by `trust`, which reads it.
- **`VIBE_LOCAL_POSTGRES_MIRROR` is judged when a local command starts**, not when a download happens: "malformed" is not UTF-8, or not an `http://` or `https://` address with a host (`m.example`, `ftp://m.example`, `https://`). It is refused before any work begins, whether or not a download is needed.
- **The arguments are clap's, and were.** Every command is a `clap` derive with `value_parser`s, `ValueEnum` where the closed set has no sentence of its own (`--public-scheme`), `conflicts_with`. This effort moved the kind-dependent flags of `vibe admin resource register` into clap (`required_if_eq("kind", ..)` and `conflicts_with = "directory"`) and the code that follows takes them as one typed `Placement` (`Database { .. } | Directory { .. }`), whose impossible arm is a typed internal error. The help text is unchanged (`--help` of the program and of each of its 47 subcommands, before and after, identical).
- **Tests do not set the environment.** `set_var` and `remove_var` are unsafe-adjacent and racy in a multithreaded test run; the tests of `config` give it a reader (`read_with`, `secret_with`, `installation_key_with`, `for_serve_with`). What test modules still read or set is a second counted table in the test (today: `temp_dir` in `disk.rs` and `own_tls.rs`; `VIBE_WRITE_VOCABULARY` in `gateway/vocabulary.rs` and `gateway/wire_samples.rs`), which only shrinks, and a `set_var` in any test fails the check.
- **The test also bans** `home_dir`, `temp_dir`, `getenv`, `secure_getenv`, `environ`, the crates `dirs`, `home`, `directories`, `dotenv`, `dotenvy`, `envy`, `which`, and `tempfile`'s `tempdir`/`TempDir::new`/`NamedTempFile::new` (no folder named, so `TMPDIR`), in any import form, and any alias of `std::env` (`use std::env as e;`, `use std::env::{self as e};`). The program makes no temporary file with a crate today; `disk` does not own one.
- **`clippy.toml`.** The `disallowed-methods` entries for `std::env::{var, var_os, vars, vars_os, args, args_os, set_var, remove_var, temp_dir}` were a commented block until 2026-11-30 (`crates/vibe/build.rs`, the black-box harness and `main.rs` tripped them). They are in force now: `config.rs`'s one reader and `build.rs` (told its folders by cargo) say `#[expect(clippy::disallowed_methods, reason = ..)]`, two tests' developer switch (`VIBE_WRITE_VOCABULARY`) likewise, and the black-box harness (`blackbox/src/**`, `blackbox/tests/**`, a different program that sets and reads variables of its own) is linted by its own `blackbox/clippy.toml`, the workspace's without these entries and without the std locks of rule 23.

## The audit (counts of reads of the environment in `crates/vibe/src`, outside test modules)

| File | Before | After |
|---|---|---|
| `trust.rs` (`VIBE_CA_FILE`) | 1 | 0 |
| `credentials/key.rs` (`VIBE_SECRET_KEY`) | 1 | 0 |
| `own_tls.rs` (the two TLS files) | 1 | 0 |
| `log.rs` (`VIBE_LOG`) | 1 | 0 |
| `tool/mod.rs` (`user_folder`: `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `HOME`) | 1 | 0 |
| `tool/browser.rs` (`BROWSER`, `DISPLAY`, `WAYLAND_DISPLAY`) | 2 | 0 |
| `tool/admin.rs` (the client secret, the setup credential, the Resource passwords) | 2 | 0 |
| `tool/local/postgres.rs` (`VIBE_LOCAL_POSTGRES_BIN`, `_MIRROR`) | 2 | 0 |
| `config.rs` | 0 | 1 |
| `main.rs` (`VIBE_DATABASE_URL`, `database_address`, line 648) | 1 | 1 |
| `tool/project_tools.rs` (`temp_dir`, line 147) | 1 | 1 |
| Total | 13 | 3 |

Four more reads are in test modules (the second table above). Nothing reads `env::args`: clap does, in `main.rs` (`Cli::try_parse`).

## What changes for an outsider (chosen by the agent; each "before" was read to the end in the code of the commit before this change)

- A `VIBE_LOCAL_POSTGRES_MIRROR` that was not UTF-8 was ignored (`std::env::var(..).ok()` gave the Maven Central address); one that was UTF-8 and no address failed in the download, only when one was needed (`download::Failed::NotAnAddress`, reason `postgres-unavailable`). Now either stops every local command (`vibe dev`, `vibe request`, `vibe local ...`) before any work begins, exit code `1`, reason `postgres-unavailable`, naming the variable and never repeating it. The contract says so.
- A `VIBE_OIDC_CLIENT_SECRET` that was set and not UTF-8 was said to be "not set" (exit code `2`); a `VIBE_SETUP_CREDENTIAL` that was not UTF-8 was taken as not set and the command went on with the tool's own credential. Now `vibe admin connect-oidc` stops with exit code `2`, nothing asked, naming the variable and that it is not text. The contract says so.
- `vibe admin resource register` with the flags of the other kind (or without its own) is now clap's usage error. Before, the tool's own sentence was said. **The stream, the exit code and the standard output did not change:** the tool's usage endings were already the usage text on standard error whatever `--json` asked, and exit code `2` (`tool::run`, "A wrong command line is the usage text on standard error, whatever `--json` asks"). Only the words changed.
- A password's variable that is not UTF-8 was and is exit code `2` naming the variable.

Re-checked against the code before this change, by reading each path to its end: the mirror (`postgres::programs`, `download::fetch`), the client secret and setup credential (`admin::variable`, `connect_oidc`), the register usage endings (`tool::run`, `Ending::printed`), the password (`admin::password`). Not changed: every variable's, flag's and command's name, every default, every exit code, the records `log-level-unreadable` and the start-up failures' words, the help text.

## What stays by hand, with the evidence

- **The checks of `Serve` after clap** (the loopback rule, the domain, `--administrators-group` with `--stand-in-sign-in`) are still `main.rs`'s, and `config::for_serve()` is still not called: `main.rs` keeps its own order of start-up failures. Since 2026-11-30 `main.rs` reads the platform database's address with `config::secret(Secret::DatabaseUrl)` (an empty value now reads as unset, like the others) and `tool/project_tools.rs` its scratch folder's parent from `Settings::temp_dir` (`TMPDIR`, else `/tmp`); `structure_config.rs`'s table of exceptions is empty.
- **`tool::admin_usage_problem`** (`--since` before `--until`): clap has no check of one argument against another's value. It is told as clap's own error (`ErrorKind::ArgumentConflict`) from `main.rs`.
- **`--kind`, `--access`** (`ResourceKind::of`, `level_of`): not `clap::ValueEnum`, because that would put clap's refusal words and a possible-values list into the help text, which the site's command reference is generated from; `ResourceKind` is the domain's type and has its own reader of words (rule 16).
- **The mirror stays a `String`** after `config` has judged it: the download builds its addresses from the text and judges each as it fetches it (`download::Failed::NotAnAddress`, `NotHttp`).
- **A non-UTF-8 variable in a black-box test**: the rig sets the tool's environment from `&str`, so a variable that is not text cannot be set there; those cases are held by `config`'s unit tests (`NotUtf8` for a secret and for the mirror) and by the reading of `admin::secret_variable`.

## Command dispatch, 2026-12-13

Chosen by the agent for [Give tool commands one declaration and one dispatch path](https://github.com/Irvingouj/vm-manager/issues/169).

The root command flattens `tool::ToolCommand` after `serve` and `setup`. This keeps the help order and spelling and lets clap pass the parsed command straight to `tool::run`. The hidden engine entry and the root clap error for conflicting administrator times stay in `main`.

The match for each group selects the operation and the output together. The leaf passes a concrete future to its own `Output`, so the runtime can report startup failure in the requested format before polling the operation. The `go-back` leaf also supplies its success field order. Only the operation is generic. Runtime creation and final printing are shared, with the same two-second shutdown bound before printing. A command that streamed its answer has nothing left to print.

A forwarded local report or a newer installation can supply a reason and an exit code independently. `Ending::is_usage` therefore keeps the literal reason `usage` on standard error even with `--json`, preserving the supplied exit code.

---
status: accepted
---

# The environment is read once into typed settings, and the arguments are clap's

Decided by the product owner's goal of 2026-11-29 (one formal mechanism for each recurring concern, a machine check holds it, a thing that does not work fails at start). How it is applied below is chosen by the agent. Held by `blackbox/tests/structure_config.rs` (AGENTS.md, rule 26).

## What is decided

- **`crate::config` is the one reader of the process's environment.** `config::settings()` builds a `Settings` once, the first time it is asked, from the environment (one call, `std::env::var_os`, in one function; `Settings::read_with` takes the reader, so a test feeds it a table and sets nothing in the process). Each member is a type: `Option<PathBuf>` (`VIBE_CA_FILE`, `VIBE_LOCAL_POSTGRES_BIN`), `HiddenKey<32>` (`VIBE_SECRET_KEY`), `TlsFiles` (the two TLS files, both or neither), `LogSetting` (`VIBE_LOG`), `Hidden<String>` for the OIDC client secret, the setup credential and the three Resource passwords, `Vec<String>` for `BROWSER`, the user's folders as absolute paths. A member that can be wrong is a `Result` with one `ConfigError` (thiserror, `Clone`), whose variants name the variable and never a value.
- **Checked when a role takes the member, not all together.** `vibe serve` takes the trust, the TLS pair and the key at start in the order it did, and stops with the first that is wrong, with the same exit code (1) and the same words as before (`vibe serve: ...`); the tool takes its own, and a variable only the platform reads (`VIBE_SECRET_KEY`) does not stop `vibe sign-in`. This keeps the order of the start-up failures and the sentences of the contract. The modules keep their public functions (`trust::client_config`, `own_tls::Files::from_environment`, `InstallationKey::from_environment`), which now take the member from `config`, so that `main.rs` is unchanged.
- **The arguments are clap's, and were.** Every command is a `clap` derive with `value_parser`s (ranges, the tool's own parsers that give clap their sentence), `ValueEnum` where the closed set has no sentence of its own (`--public-scheme`), `conflicts_with`. This effort moved the kind-dependent flags of `vibe admin resource register` into clap (`required_if_eq("kind", ..)` and `conflicts_with = "directory"`); the hand checks that said the same words are gone. The help text is unchanged (`cargo run -p vibe -- --help` and each subcommand's, before and after, identical).
- **`clippy.toml`.** The `disallowed-methods` entries for `std::env::{var, var_os, vars, vars_os, args, args_os, set_var, remove_var}` are a commented block with the reason: they were tried and fail the build in `crates/vibe/build.rs`, the black-box harness (`blackbox/src/**`, a different program that sets and reads variables of its own) and `main.rs`, none of which this effort may edit. The structure test holds the program's source with a counted table.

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

(Four more reads are in test modules: `disk.rs`, `own_tls.rs` `temp_dir`, and `VIBE_WRITE_VOCABULARY` in `gateway/vocabulary.rs` and `wire_samples.rs`; the test is the reader there.) Nothing reads `env::args`: clap does, in `main.rs` (`Cli::try_parse`).

## What changes for an outsider (chosen by the agent; each is a malformed setting that was ignored and now refuses)

- A `VIBE_LOCAL_POSTGRES_MIRROR` that is not UTF-8 was ignored (the Maven Central address was used); now `vibe dev` / `vibe request` / `vibe local` stop with exit code 1, reason `postgres-unavailable`, naming the variable. Only reached when Postgres has to be downloaded.
- A `VIBE_OIDC_CLIENT_SECRET` or `VIBE_SETUP_CREDENTIAL` that is not UTF-8 was said to be "not set" (and the setup credential then fell back to the tool's own sign-in); now `vibe admin connect-oidc` stops with exit code 2 naming the variable and that it is not text.
- Words of a bad command line: `vibe admin resource register` with the flags of the other kind (or without those of its own) is now clap's usage error (exit code 2, usage text on standard error, nothing on standard output even with `--json`; the contract says the usage text is enough for exit code 2). Before, the tool's own sentence was said, and with `--json` standard output held `{ "error": { "reason": "usage", ... } }`. The words of the not-UTF-8 password error are the tool's, as before.

Behaviour that did not change: every variable's, flag's and command's name, every default, every exit code, the records `log-level-unreadable` and the start-up failures' words, the help text.

## What stays by hand, with the evidence

- **`main.rs`'s `database_address`** (`VIBE_DATABASE_URL`) and the checks of `Serve` after clap (`--administrators-group` needs `--stand-in-sign-in`, the loopback rule, the domain, `--storage-root`, `--outbound-private` ranges parsed with `PrivateRanges::parse`): `main.rs` is being rewritten by another effort ("after #100"); `config` has no member for the database address until `main` can take it. `--administrators-group` with `requires = "stand_in_sign_in"` and `--storage-root` as a `PathBuf` with a `value_parser` are clap's to do then.
- **`tool/project_tools.rs`'s `temp_dir`** (reads `TMPDIR`): same.
- **`tool::admin_usage_problem`** (`--since` before `--until`): clap has no check of one argument against another's value. It is told as clap's own error (`ErrorKind::ArgumentConflict`) from `main.rs`.
- **`--kind`, `--access`** (`ResourceKind::of`, `level_of`): not `clap::ValueEnum`, because that would put clap's refusal words and a possible-values list into the help text, which the site's command reference is generated from; `ResourceKind` is the domain's type and has its own reader of words (rule 16).
- **The mirror's address** stays a `String` in `config`: it is judged where it is used (`download::Failed::NotAnAddress`), because it matters only when Postgres is downloaded; a check at start would stop `vibe dev` for a variable it never reads when Postgres is already on the machine.
- **A secret read from the environment lives in the process's memory** (`Hidden`, wiped on drop; the settings are a `static` and are not dropped). The variable is in the process's environment anyway.

## After #100

`main.rs` takes `VIBE_DATABASE_URL` as a `Hidden<String>` member of `Settings`, calls `config::settings()` once first (so that every start-up failure of the environment is the first), and drops `database_address`; `project_tools.rs` takes a temporary folder from `config`. The rows in `structure_config.rs` go, `clippy.toml`'s block is switched on once `build.rs` and the harness carry `#[expect(clippy::disallowed_methods, reason = "..")]`.

# Entropy reduction: what was done

One entry a round, newest last. What is open is in `task-pool.md`. Every "run" names its log; logs are under `~/vm-work/v/` on the machine the work was done on.

## Where it began (2026-11-29, commit b6f4e96)

- Twenty of the package `vibe`'s forty modules were one cycle (read from the code by `crate::<module>` paths outside comments and tests).
- Five read-only audits (server surface, data and configuration, the tool, the harness, the repository's tooling and documents) gave the task pool; their findings are marked [A] there until the driving session has checked each.
- Baseline: `cargo clippy --workspace --all-targets -- -D warnings` passed on the untouched tree (`~/vm-work/entropy/baseline-clippy.log`).

## Round 1: the modules depend one way

- **One hex encoder** (`crate::hex`): four functions and seven inline copies gone.
- **Back-edges cut**, each by giving a misplaced thing its home: `statement_timeout` to `platform_db` (and the copy spelled out in `own_db/relay.rs` uses it), `BREAKPOINT` to `migration_text`, `OwnedTask` to a module `task`, the installation's key, sealing and secrets from `oidc` to `credentials`, the platform's own names under the domain to `origin` (they were in `ingress`, `oidc`, `dashboard` and, as bare strings, in `registry`), `Answer` to a module `answer`, `ResourceKind` to `resources`; `MAX_RENEWALS` is a number again and `server` checks at compile time that it is a quarter of the connections.
- **Result**: one cycle of three modules is left (`app_logs`, `gateway`, `runner`), named as an exception because the runner is being split by ADR 0024.
- **Held**: `docs/architecture/module-map.md` states the order; `blackbox/tests/structure_modules.rs` fails on a dependence against it. Seen red with a planted `log -> server`, green without. ADR 0025.
- **Run**: fmt, clippy, the package's unit tests (134 passed) and the black-box files `api_applications` (15), `sealed_bound` (6), `oidc_connection` (25): `~/vm-work/v/summary-e1.txt`. `structure_modules` (3) by `scripts/test-capped.sh`.

## Round 2: small things written several times have one home

Begun by a delegated model and stopped before its end; what it left was reviewed by an independent read-only reviewer (old copy against new, one by one) and by the driving session.

- **New homes**: `percent` (a path segment encoded, a strict decoder), `body::read` (a body within a byte bound and a time bound; four call sites keep their own bounds, times and words), `theme::{escape, own_headers, RETRY_AFTER_SECONDS}`, `resources::fits_text` ("1 to N bytes, no control character", written seven times), `platform_db::{quote_literal, column}`, `log::Mention` (say at most once a minute), `storage::cursor::Sealer::from_database`, one `MAX_FORM_BYTES`, `CONNECT_TIMEOUT`, `MAX_PRESENTED`, one SHA-256 of a text.
- **Deleted as dead**: `Resources::is_registered`, `Resources::structure_pool`, `storage::cursor::KEY_LEN`.
- **One difference found and decided**: the two percent-decoders were not the same (`task-pool.md`, P4); the reviewer found that the merge had taken the lax one, which changed the API's refusals. The strict one is kept, with a test.
- **Run**: fmt, clippy, unit tests (138 passed), `structure_modules`; black-box `dashboard_sharing` (15), `dashboard_admin_grant_set` (13), `admin_operation_log` (9), `logs_api` (25), `logs_tool` (12), `outbound_tool` (11), `admin_oidc` (3), `storage_list_passed` (2), `api_structure` (14), `dashboard_application` (11): `~/vm-work/v/summary-e2.txt`; after the decoder's fix `local_dev` (13), `logs_api` (25), `local_dev_commands` (11): `summary-e2b.txt`. (`local_dev` first failed 7 of 13 for want of `npm ci` in the worktree, not for the change.)
- **Not done in this round**: the tool's small helpers (T3, T5, T7).

## Round 2b: the harness and the repository (in a second worktree, merged)

- **Structure tests** (files only, a second each): `structure_blackbox_alone` (nothing `blackbox` reaches in `Cargo.lock` is a package of this repository; the gate's `cargo tree` in bash is gone and `release_gate_browser`'s list of the gate's steps with it), `structure_adrs` (numbered once each without a gap, each with a status), `structure_versions` (Rust's version in three files, Postgres's major in four).
- **The rig**: nineteen `pub` items nothing used are gone (each looked for in all three checkouts in use); six helpers that test files each wrote for themselves are the rig's (31 files, 400 lines out, 159 in).
- **Scripts**: `scripts/package-version.sh` is the one reading of the package's version.
- **Documents**: the README names no one release; the seven early decision records say `accepted`; `prototypes/execution-core/runtime-snapshot.bin` is gone (its removal is in the commit of the six helpers, by a slip of staging).
- **Run**: clippy over every harness target; `admin_grants_by_group` (8), `outbound_bounds` (4), `tool_sign_in` (16), `grant_lost_answer` (6), `api_resources` (14), `release_gate_steps` (1), `release_gate_hosted` (10): `~/vm-work/v/summary-b1.txt`; `release_gate_browser` (6), `release_check` (6), `release_package_tool` (5), `release_try_tool` (6), `release_workflow` (13), `release_files` (5), the three structure tests: run by hand, each `ok`.

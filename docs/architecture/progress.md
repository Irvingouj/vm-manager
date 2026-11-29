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

# Repository quality audit · 24 December 2026

[Audit #186](https://github.com/Irvingouj/vm-manager/issues/186) ·
[main at 1fe101a12fa61b519f78420c166e5861f9d625ec](https://github.com/Irvingouj/vm-manager/tree/1fe101a12fa61b519f78420c166e5861f9d625ec) ·
[Path-by-path coverage table](audit-186-paths.tsv)

Start with **the memory boundary around tests**. The documented safe path
and the commands a maintainer follows for a full run diverge. Next, pin down
the Request runner's fallback clock before changing its retry logic. The two
website fixes are small enough to proceed independently.

## Evidence and limits

**Verified** means a repository observation or computation made in this review.
**Read from source** covers every code observation, workflow, and test description
below unless marked otherwise. **Not verified** applies to runtime consequences,
frequency in production, costs and proposed priority. All `path:line` references
use the immutable tree above; `V/` means `crates/vibe/src/`, `T/` means
`blackbox/tests/`. For example, `git show 1fe101a1:crates/vibe/src/server.rs | nl -ba`.
The six new issues also contain direct links to those lines.

**Verified:** the clean starting checkout, local `main` and `origin/main`
resolved to the same commit. The inventory covers all **1,603** paths,
including dotfiles. The TSV records one path, area and line count per entry
(`bytes.splitlines()`, `-` for NUL-bearing files). Each area has a row below.
The line references identify direct samples. Other files in a row received
inventory and static screening only. This is a repository-wide, sampled source
review; individual files without cited samples should not be assumed manually
reviewed. In particular, the many test cases, historical experiments, ADRs
and local vendor edits have incomplete direct coverage.

Commands and method:

* `gh issue view 186 --json title,body,comments,labels`; `gh issue list --state open -L 200 --json number,title,body` and closed-title searches; checked overlaps against the source, including the current ordering in #101.
* `git status -sb`, `git log -6 --oneline --decorate`, `git ls-files -s`, `git ls-tree -rz --name-only 1fe101a1`. Grouped paths by owner, separating outputs, historical data and dependencies. Used Python `pathlib`, `csv`, `json`, `tomllib` and `Counter` for reconciliation, lock and package checks. Scanned code for wait sites and test attributes to select samples; counts include comments and are unsuitable as test totals.
* `rg -n`, `nl -ba`, `sed -n` on source, assertions and contracts; followed success, refusal, cancellation and lost replies across boundaries. `git log -100 --format= --name-only | sort | uniq -c` supplied a change-frequency proxy. `git diff --name-only b97d7700 1fe101a1 -- vendor/openworkers-runtime-v8` separated runtime changes from its recorded import.
* Static review only. No tests, gate, installation, builds, release, regeneration, browser session, screenshots, contrast measurement, load or failure injection. No direct testing of security properties, attack research or cryptanalysis. Defensive review covered ownership of authority, isolation, secret handling, bounded inputs and attribution. No claims of compliance, performance regression or successful recovery under real faults.

## Priorities and ownership

Impact, likelihood and effort are estimates. **Verified** change counts refer
to appearances in the last 100 commits ending at the baseline, including zero
for paths absent from that sample. Each issue is `ready-for-agent`, independent,
and includes constraints and a verification plan. Coordinate the two edits to
`search.js` to avoid conflicting state transitions.

|Order and classification|Consequence and likelihood|Change exposure; effort|
|---|---|---|
|P1 [#189](https://github.com/Irvingouj/vm-manager/issues/189) observed instructions/launcher mismatch|High host impact if a run outgrows memory. Uncommon full runs; direct invocation is explicit.|`gate.sh` 0; medium, preserve workspace and retry semantics.|
|P2 [#187](https://github.com/Irvingouj/vm-manager/issues/187) maintainability and reliability|A late or absent terminal event could retain capacity longer than expected. Unusual failure on a common path.|`runner/mod.rs` 7; medium, controlled-time coverage first.|
|P2 [#188](https://github.com/Irvingouj/vm-manager/issues/188) observed state defect|An ordinary clear or dismissal leaves stale keyboard targets. Frequent interaction, wrong navigation.|`search.js` 0; small.|
|P2 [#190](https://github.com/Irvingouj/vm-manager/issues/190) observed error handling defect|Transient search index failure makes every later query look empty in that page. Occasional trigger.|Same file; small.|
|P3 [#192](https://github.com/Irvingouj/vm-manager/issues/192) observed diagnostic mismatch|Slow readiness probes can exceed the stated wait. Release-only failure.|`try-tool.sh` 0; small.|
|P3 [#191](https://github.com/Irvingouj/vm-manager/issues/191) maintainability|A harmless comment or formatting edit can redirect a check or fail it. Occasional developer friction.|`structure_facts.rs` 2, `sdk/src/types.ts` 1; small, narrowly scope fact readers.|

The recurring problem is **which observation decides the outcome**. A process
watcher says how much one program and its engines hold; a scope constrains the
whole test file. Completion of an engine submission and taking a request are
different instants. An empty match set and an unavailable index need different
answers. Keep explicit decisions at those boundaries, especially the detailed
error cases and types that prevent a second commit or an unauthorised dispatch.

**Not verified — measurement deferred:** a request seeing `NotLoaded` makes
an owned bundle string on each pass (`V/runner/mod.rs:536–567`,
`crates/protocol/src/boundary.rs:323–327`). Transfer consumes the string as
bytes (`V/engine_processes/requests.rs:393–409`); counting another copy there
would overstate cost. `T/process_costs.rs:1–29` compares cold and warm calls on
one fixture. No evidence here of material contention or a budget miss. Before
changing ownership, compare elapsed time and program peak memory for a fixed
small and large allowed bundle, warm vs cold, one vs concurrent first requests,
under caps. Defer optimization until there is a measured cost; retain process
isolation and the existing wire format.

## Workflow findings

1. **Connection → Application → engine.** When does the connection timer
   restart? `V/server.rs:468–535` guards it while answering or sending,
   resets it on each observed end, and takes a separate cut path. Shutdown
   drains the connection set (`:235–243`). Keep this distinction from the
   request budget. `V/ingress/request.rs:54–66` finishes early refusals.
   `V/runner/mod.rs:512–582` keeps the loan until submission succeeds, loads
   a missing Version, subtracts elapsed time, and maps busy replies to retry.
   `V/engine_processes/requests.rs:336–358,421–438` also computes time left
   and encodes a missing Version as conflict. Yet the watchdog at
   `V/runner/mod.rs:584–620` starts a full interval plus one second after
   submission; stopping has its own wait. A reader cannot infer the intended
   final cutoff from the retry calculation. #187 asks for an explicit clock
   and tests. Extended guest execution has **not been verified**.
2. **SDK transaction → Gateway → Change history.** A callback error survives
   rollback failure; success waits for commit (`sdk/src/runtime.ts:188–209`).
   `crates/engine/src/child.rs:623–662` asks before uploading arguments.
   `V/engine_processes/invoke.rs:389–431` bounds admission, exchange and
   cleanup. `V/gateway/transaction.rs:485–534` rolls back if logging cannot
   start and distinguishes an aborted transaction from a successful own
   database commit. Preserve the original error and Operation log ordering.
   [#61](https://github.com/Irvingouj/vm-manager/issues/61) already owns
   transaction bounds and coverage questions.
3. **Check → deploy → Version.** `V/tool/check.rs:429–460` checks migrations
   and types before loading; deployment consumes the checked result
   (`V/tool/deploy.rs:441–448`). Server loading precedes recording and a
   fresh Contributor check (`V/registry/versions.rs:196–210,284–286,380–386`).
   An uncertain migration commit can reconcile durable evidence and still
   return the original problem (`V/own_db/migrate/transaction.rs:297–352`,
   ADR 0045:79–91). A single generic retry would obscure which database
   committed. [#58](https://github.com/Irvingouj/vm-manager/issues/58)
   already covers interrupted deployments and migration timing.
4. **Scheduled work and Grants.** The API requires a manager for creation
   (`V/api/jobs.rs:44`). Scheduler checks distinguish ended authority from
   temporary inability to verify it (`V/scheduler.rs:76–113`). Dispatch locks
   authority, distinguishes obsolete work from denial and commits before
   execution (`V/jobs/store/delivery.rs:188–235`). The pure transition
   handles retry and invalid phases (`V/jobs/model.rs:371–423`). Keep these
   checks separate from operation-time Grants: `T/grant_revoke_at_once.rs:55–86`
   checks successful operations, revocation, refusal and its log without a
   new session. [#139](https://github.com/Irvingouj/vm-manager/issues/139)
   owns the product question about sign-in lifetime.
5. **Docs build → browser.** `site/build.mjs:288–322` writes the index.
   `site/assets/search.js:13–25,71–90` caches failed loading as empty entries.
   Clearing hides the box while leaving links; Enter queries those links
   regardless of visibility, and outside click only hides the box
   (`:93–121`). #188 owns dismissal and #190 owns loading. Link validation
   (`site/scripts/check-links.mjs:29–57`) cannot exercise these transitions.
6. **Gate and release.** `AGENTS.md:46` requires per-file isolation.
   `blackbox/src/memory_cap.rs:99–137` samples process memory and identity;
   `scripts/test-capped.sh:24–42` additionally enforces a scope. Compare
   `README.md:29–32`, `scripts/gate.sh:154`, `gate-hosted.sh:97` and
   `install-gate.sh:44` under `scripts/` (#189). Preserve the deliberate
   release exemption (`blackbox/CONTRACT.md:2491`). Independently,
   `scripts/try-tool.sh:138–147` can spend two seconds probing and another
   sleeping per iteration, then probes again. The stated 120 seconds counts
   attempts (#192); no wall-clock duration was measured.

## Coverage key and results

Join the **area** column to the TSV for exact paths. Dimensions follow #186:
1 readability, 2 architecture, 3 correctness, 4 reliability, 5 defensive
controls, 6 cost, 7 tests, 8 operation and usability. Ranges are inclusive.
These are review lenses at area level. **None** means no additional actionable
finding in the indicated sample. **Inventory** means no quality verdict.
Shared citations in the workflows above also apply. Counts are verified.

|Area|Paths|Dimensions|Direct evidence, result or exclusion|
|---|---:|---|---|
|root|10|1–8|Cargo.toml:1–14, README.md:19–32, AGENTS.md:46–82; #189.|
|ui-guide|7|1,2,7,8|`.claude/skills/ui-ux/SKILL.md:1–20`, `.claude/skills/ui-ux/scripts/contrast.py:16–21`; none. No visual verdict.|
|build|2|2,3,5–8|`crates/vibe/build.rs:129–199,219–252` tracks SDK, lock and archive inputs; none.|
|authz|5|1–3,5–7|`crates/authz/src/lib.rs:172–195,233–273` refusal order and holder selection; none.|
|protocol|11|1–7|`crates/protocol/src/wire.rs:175–223` reaps or refuses before making the handler; none.|
|engine|9|1–8|`crates/engine/src/prelude.js:86–96`, `child.rs:425–460,623–662` there; none.|
|primitives|11|1–7|`V/wait.rs:31–56` probes before deadline check; caller owns cancellation. None.|
|platform|16|1–8|`V/platform_db/steps.rs:1003–1041,1112–1188` advisory lock, step record and newer schema refusal; none.|
|transport|12|1–8|`V/server.rs:375–421,468–535`; none, see workflow 1.|
|http|27|1–8|`V/api/mod.rs:375,684`, `V/api/jobs.rs:44–96`; typed gate and fallback, none.|
|identity|25|1–8|`V/sign_in.rs:239–251`, `V/oidc/sessions.rs:800–856` renewal and directory lookup share a deadline; none.|
|pages|9|1–5,7,8|`V/theme.rs:102–111`, `V/dashboard/pages.rs:1012`, `V/oidc/pages.rs:471–490`; signed-out response in `V/dashboard/routes_tests.rs:456` overlaps [#174](https://github.com/Irvingouj/vm-manager/issues/174).|
|secrets|16|1–8|`V/credentials/application.rs:281–323` consumes a checked destination with fresh authentication; none.|
|execution|19|1–8|Workflow 1; #187. `V/engine_processes/transfer.rs:146–173` distinguishes malformed delivery.|
|limits|4|1–8|`V/shares.rs:257–279`, `V/runner/mod.rs:344–362` place ownership and per-request values; none.|
|records|5|1–8|`V/log.rs:338,539`, `V/app_logs.rs:76,797–849` bounded batches and timed writes; none.|
|gateway|19|1–8|Workflow 2, `V/gateway/accounting.rs:365–451`; #61 overlap.|
|database|19|1–8|Workflow 3, `V/own_db_schema.sql:34–84`, `V/own_db/relay.rs:629`; #58 overlap.|
|resources|15|1–8|`V/resources/grants.rs:587–603`, `V/resource_changes/recovery.rs:83–125` distinguish unknown from missing and transfer recovery; none.|
|storage|6|1–8|`V/storage/files.rs:178–224,297–349`, `V/storage/directory.rs:1490–1558` worker places and staging rename; none.|
|versions|15|1–8|Workflow 3, `V/registry/contributor.rs:135–182`; none.|
|jobs|9|1–8|Workflow 4, `V/jobs/live_lease.sql:1–7`; none.|
|tool|30|1–8|`V/tool/mod.rs:231–316`, `V/tool/docs.rs:45–88,129–148` feature topics and diagnostics match ADR 0047:11–18; none.|
|build-app|8|1–8|Workflow 3, `V/tool/static_build.rs:57–102` selects committed inputs; none.|
|local|15|1–8|`V/tool/local/dev.rs:390–401,453–495`, `frontend.mjs:40–61` there, process supervision and lock inspection; none.|
|templates|20|1–3,5,7,8|`crates/vibe/template/src/index.ts:10–19` still lacks viewport ([#78](https://github.com/Irvingouj/vm-manager/issues/78)); `template-vite/src/index.ts:7–9` and `browser/main.ts:7–8` there handle response status.|
|sdk|9|1–8|Workflow 2, `sdk/src/history.ts:114–133`, `types.ts:550–586` there; #191.|
|sdk-tools|6|1–3,5–8|`sdk/src/tooling/main.ts:29–30`, `globals.ts:73–74`, `bundle.ts:14–29` there; none.|
|sdk-check|12|1–3,5–8|`sdk/check.js:56–94,476–511`, `sdk/package.json:1–58`; none.|
|contract|3|1–8|`blackbox/CONTRACT.md:2483–2491,5499,5563–5567`; #189, preserve release policy.|
|rig|81|1–8|Workflow 6, `blackbox/src/wait.rs:70–114`; #189.|
|structure|26|1–3,5–8|`T/structure_facts.rs:455–501,585–605` first matching prose and exact `64 * 1024` spelling obscure which member is protected; #191. Preserve cross-language checks.|
|walks|38|1–5,7,8|`T/browser_narrow.rs:53–85` checks long content at 320 CSS pixels; none.|
|service-tests|182|1–8|`T/jobs_contention.rs:20–63` checks accepted count and persisted list; `T/process_first_request.rs:104–112` checks process count; #187 follow-up.|
|identity-tests|73|1–5,7,8|`T/oidc_sign_in.rs:38–79` checks the redirect, original target and that Application code did not run before sign-in; none.|
|data-tests|91|1–8|Workflow 4, `T/sdk_transactions.rs:39–79`; #61 overlap.|
|dev-tests|83|1–8|`T/local_reset.rs:271–304` still orders requests with sleeps. [#101](https://github.com/Irvingouj/vm-manager/issues/101) already requests observable ordering and capped reruns.|
|pack-tests|21|1–8|`T/release_gate_steps.rs:19–55`, `T/release_try_tool.rs:110–135`, `T/release_workflow.rs:82–84`; #189, #192.|
|fixtures|125|1–5,7|`blackbox/fixtures/jobs/index.ts:15–21`, `shared.ts:7–9` there; none. No hostile fixture execution.|
|types|73|1–3,7,8|`blackbox/sdk-types/run.mjs:44–87,127–145` expectation positions and diagnostics; none.|
|release|13|1–8|Workflow 6, `.github/workflows/release.yml:225–271` checks image identity; #189, #192.|
|install|11|1–8|`Dockerfile:48–51,72–81`, `deploy/compose.yaml:54–76,105–158`, `compose.own-postgres.yaml:22–26` there; [#132](https://github.com/Irvingouj/vm-manager/issues/132) already tracks backup/restore across databases.|
|site|23|1–8|Workflow 5, `site/src/layout.html:18–22`; #188, #190.|
|media|13|1–8|`media/README.md:18–44`, `capture/capture.py:75–80,170–187`, `assemble.py:136–145` there; historical release rig, none. No assets generated.|
|docs|24|1–3,5,7,8|`docs/getting-started.md:3–32` still uses `/opt` ([#134](https://github.com/Irvingouj/vm-manager/issues/134)); `docs/releases/next.md:3–29` separates unshipped work.|
|adrs|47|1–8|ADRs 0024:75, 0031:5, 0044:71–97, 0045:79–91, 0047:11–18 versus workflows and SDK build; none.|
|research|15|1–3,5–8|`docs/research/agent-facing-discovery.md:3–10` and `drizzle-in-the-guest.md:3–7` distinguish reported and checked evidence; none. Spike results not revalidated.|
|experiments|34|1–4,6,7|`docs/research/change-history-out-of-reach/design.sql:4–5`, `c_relay.py:75–115` there; historical prototype only, none.|

### Generated, imported and historical material

|Area|Paths|Dimensions|Provenance, check and exclusion|
|---|---:|---|---|
|locks|5|2,3,5,8|**Verified:** 356 root Cargo packages, 81 in the research lock. Three npm v3 locks agree with adjacent manifests on root dependencies, devDependencies and workspaces. Update with Cargo/npm in the owning project. Transitive resolution and downloads unverified.|
|emitted|29|2,3,7,8|`sdk/build.js:20–38,83–85` emits JS/declarations; `sdk/check.js:56–75` compares output. **Verified:** all 35 package `files` paths exist. No byte regeneration.|
|generated|3|2,3,7|Globals, vocabulary and wire samples: `T/structure_facts.rs:271–292,1168–1180`, `sdk/check.js:476–488`; check producers instead of independently editing output. None.|
|capture|1|2,3,8|`site/scripts/capture-commands.sh:16–56` writes `site/content/commands.md` from built help; `scripts/release-check.sh:133–149` checks version. Full help parity unverified.|
|patch-map|1|2–5,7,8|`vendor/VENDORED.md:3–40` records upstream pins, omitted material and reapplication duty. **Verified:** corresponding runtime, serde, glue and WinterTC versions in Cargo.lock.|
|runtime-delta|45|1–7|**Verified:** changed since `b97d7700`. `vendor/openworkers-runtime-v8/src/runtime/bindings/fetch.rs:290–301,914–919`, `scheduler.rs:274–292` there preserve entry before deferred work (patch 2). None in sample.|
|runtime-base|24|2,5,8|Unchanged relative to recorded runtime import, excluding ICU. Inventory only; upstream bytes not fetched.|
|other-delta|6|2–5,7|`vendor/openworkers-glue-v8/src/codegen.rs:89,147`, `openworkers-serde-v8/de.rs:328–333`, `error.rs:68`, `openworkers-wintertc/js/response.js:110`, `compression.js:20–38`, `text-encoding.js:131` under vendor. Sampled documented exception, size and conversion patches; none.|
|other-import|49|2,5,8|Mixed upstream and integration files. Single local import/change commit `732c491a`; no pristine local comparison established. Inventory only; do not infer all are pristine.|
|icu|1|2,5,8|Runtime ICU data, unchanged against import; opaque binary, no independent rebuild.|
|notices|60|2,5,8|**Verified:** all 21 direct notice directories have SOURCE. `scripts/third-party-licenses.sh:104–116` uses locked metadata. No legal or upstream-text validation.|
|shots|7|7,8|`docs/screenshots/dashboard/README.md:3` identifies manual Firefox capture at `7cca890`; historical PNGs excluded from current visual assessment.|
|logs|9|6,7|Historical experiment output; inventory only, no reuse as current measurements.|
|pem|16|5,7|Test inputs only; inventory, no key inspection or validation.|

### Reproduce the reconciliation

Run at the repository root with the report present. The comparison uses the
baseline so the report and ledger themselves do not enter the denominator.

```python
import collections, csv, pathlib, re, subprocess
base = "1fe101a12fa61b519f78420c166e5861f9d625ec"
paths = subprocess.check_output(
    ["git", "ls-tree", "-rz", "--name-only", base]
).decode().rstrip("\0").split("\0")
root = pathlib.Path("docs/research")
with (root / "audit-186-paths.tsv").open() as f:
    rows = list(csv.DictReader(f, delimiter="\t"))
assert [r["path"] for r in rows] == paths
assert len(set(paths)) == len(paths) == 1603
report = (root / "audit-186.md").read_text()
areas = re.findall(r"^\|([a-z-]+)\|(\d+)\|", report, re.M)
assert len(dict(areas)) == len(areas)
assert collections.Counter(r["area"] for r in rows) == {
    name: int(count) for name, count in areas
}
```

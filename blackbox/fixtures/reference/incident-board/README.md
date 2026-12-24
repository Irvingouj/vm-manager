# Reference Application: incident-board

The Application the automated eight-step demonstration deploys
(`blackbox/CONTRACT.md`, "The reference Application: incident-board"). It is
not the starting point of the #55 independent fresh Coding-agent trial: that
trial starts from the blank official `vibe new` template and an employee's
one-sentence request, and receives neither this reference implementation nor
repository context.

This folder is an overlay, not a generated project. It holds only the
reference-owned files: `manifest.ts`, the Application sources under `src/`,
the local test rows under `test-rows/`, `vibe.dev.json`, the generated
migration under `migrations/`, the pulled Resource output under
`resources/devops/`, and this README. Template-owned files (`package.json`,
`AGENTS.md`, `CLAUDE.md`, `.gitignore`, `tsconfig.json`,
`test-rows/README.md`) and the SDK tarball
(`.vibe/packages/vm-sdk-<version>.tgz`) are not committed here. The
migration, pulled files and `vibe.dev.json` are outputs of the real tool
commands. A materialized project keeps the real `vibe new incident-board`
output for the template files and SDK.

## Reproduce

From the repository root, with `npm ci` already run at the repository root
(so packages resolve from the root `node_modules`; no further `npm install`
is needed) and an installation signed in as a Builder whose Group holds
`read` on `devops`:

```sh
vibe new incident-board --directory target/reference-board
for f in manifest.ts vibe.dev.json src/db/schema.ts src/index.ts \
  test-rows/devops.sql test-rows/own-database.sql \
  resources/devops/schema.ts resources/devops/index.ts resources/devops/standin.sql \
  migrations/0000_notes.sql migrations/meta/0000_snapshot.json migrations/meta/_journal.json; do
  install -D "blackbox/fixtures/reference/incident-board/$f" "target/reference-board/$f"
done
vibe pull devops --project target/reference-board --json
vibe generate --project target/reference-board --json
vibe check --project target/reference-board --json
vibe request / --as builder --project target/reference-board --json
vibe request /incidents --as builder --project target/reference-board --json
vibe request / --as outsider --project target/reference-board --json
```

`devops` must be the harness test Resource, over the shared database shape
its fixtures register (with the `incidents` schema, rows and contact);
`resources/devops/schema.ts` and `standin.sql` carry that structure's
fingerprint. An arbitrary database named `devops` pulls another structure
and does not reproduce this fixture. The local stand-in uses the project's
`test-rows/devops.sql` and `test-rows/own-database.sql`; the deployed
Application uses the real shared database and starts with no notes.

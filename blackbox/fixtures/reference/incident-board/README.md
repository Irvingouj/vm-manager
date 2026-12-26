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

## Page demo limits

The HTML board at `GET /` is a bounded demo view, while the JSON routes
keep their full answers. The page constants live at the top of
`src/index.ts`:

- **Notes:** the whole page shows at most 100 notes (`PAGE_NOTE_LIMIT`),
  chosen in incident id order and then note id order. Its notes query is
  ordered that way and asks for at most 101 rows
  (`PAGE_NOTE_QUERY_LIMIT`), so omission is known without reading every
  note. The choice and bound happen before any `own.history` call, the
  omitted notes get no history read, and the page discloses when notes
  are omitted.
- **History:** each shown note gets at most one `own.history` read, asking
  for at most the 11 newest changes (`NOTE_HISTORY_QUERY_LIMIT`). The page
  shows at most the 10 newest changes (`NOTE_HISTORY_LIMIT`), so it can
  tell whether older changes were omitted and disclose that truncation. A
  note with no changes says so.
- **Author:** `[data-vm-note-author]` shows the newest change's `userId`
  only when that change is a row change whose `new` row matches the
  note's current `id` and `body`; otherwise it shows `Unknown`. The
  history details still list the changes the bounded read returned.
- **Forms:** the add-note and edit-note forms share validation and note
  writing with the JSON routes. A form field (`incidentId` or `body`)
  given more than once, or a missing or blank `body`, is refused with a
  `400` HTML page and writes nothing.

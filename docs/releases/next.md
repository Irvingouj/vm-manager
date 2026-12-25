# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Application deletion and restoration (platform database step 29)

A Contributor can run `vibe delete <application>` to read the warning.
Ask the Builder first. Only with explicit approval, repeat the name with
`--confirm <application>`. The MCP tool `vibe_delete` requires the same
confirmation on each call. Deletion immediately stops service, cancels
unfinished Jobs and hides the Application from lists. Save the name and
the deadline returned by the command.

Before that deadline a Platform administrator can run
`vibe admin restore <application>` outside MCP. Restoration preserves
the previous disabled state and does not replay cancelled Jobs.
The development default is 30 days from deletion. After expiry the
platform removes the own database, Versions, static files and staged
pieces, and the local hosted Git repository and the platform push records
for that Application, including records of external Git pushes, before
releasing the name. External Git repositories themselves are untouched.
Backups may still contain copies from before removal. The Operation log keeps its own
retention policy. Isolated records and private files still take space in
the installation and backups.

Read the [upgrade and backup guidance](../../deploy/README.md#application-retention)
before upgrading. The retention period and long-term handling of associated
data are pending decisions in #199 and #198.

## Change history and own database upgrades

At startup the platform upgrades own databases to form 7. Take a
[cold backup](../../deploy/README.md#backing-up-and-restoring) before
upgrading. Ordinary tables now pair each update's old and new values
directly, even when every key changes. Bulk updates need temporary disk
space proportional to the rows changed. Existing history is preserved.

For partitioned tables, split partition creation, attachment and writes
into separate migration statements. Direct writes to a new partition
inside the same `DO` block can go unrecorded. Multi-row partition updates
still lack a reliable guarantee that old and new values are paired correctly.

Identity setup now shares the statement deadline for a single own database
operation. Read-write transactions allocate a transaction ID even when
they change no rows. Use read-only transactions for reads and monitor
[transaction ID age and autovacuum](../adr/0017-the-change-history-is-kept-out-of-a-contributors-reach.md#addendum-the-transaction-key-in-form-5).

## Request limits and Change history

A request can have 10,000 pending timers and 16,384 unanswered host calls.
Exceeding either bound raises `RangeError`. Clearing a timer frees its place
immediately. A stream accepts one read at a time and ends once.
Binding names and commands longer than 1 KiB raise `TypeError`.

The engine limits copies of console lines to 64 KiB and error text to
16 KiB, marking truncated log records. On Linux with glibc it returns
freed memory to the system after requests end. WebAssembly memory and
compiled WebAssembly still count against the Application's 2 GiB engine
process limit and can end other requests of that Application.

Change history reads waiting for shipment leave operation places free for
queries and writes. The Operation log shows one entry from the start of
the wait through the query. Both share the same ten-second deadline.
Up to 128 reads per Application and 512 across the program can be
outstanding, including Operation log writes. Excess reads return
`unavailable` immediately. The program records `operations-busy` and
creates no Operation log entry for them.

## Builder commands through MCP

Coding agents can now start `vibe mcp` over standard input and output.
It uses the Builder's existing tool sign-in. [Connect the agent](../getting-started.md#connect-a-coding-agent-through-mcp)
from a trusted project without putting credentials in its configuration.

`vibe_drift` shows the Contributor's report. Administrator commands stay
outside MCP. A refused command returns its JSON reason and message, including
`migration-timed-out` on deployment. Generation and deployment each stop
for data loss. Ask the Builder before confirming either operation.

## Shared database drift and platform database step 28

Take a [cold backup](../../deploy/README.md#backing-up-and-restoring) before
upgrading. Step 28 creates two empty tables in the platform database.
It leaves existing Versions and shared databases untouched. To roll back
after migration, restore the pre-upgrade backup with the old release.

Run `vibe admin drift` for the installation or `vibe drift <application>`
as a Contributor. Both accept `--json`. Contributors need a current Grant
to see change details. The report never stops a serving Version.

The report starts empty. A successful pull, including one during deployment,
records the visible structure. If a Version's build fingerprint differs but
its structure was never saved, the report shows the mismatch with unknown
changes and severity. Versions without a fingerprint are skipped.

Each distinct fingerprint per Resource adds up to 16 MiB of snapshot data.
History remains until Resource removal. Allow for growth in both the
platform database and its backups; see [sizing and retention](../../deploy/README.md#shared-database-drift-history).

## Signing in with the tool

`vibe sign-in` and `vibe whoami` now show your name and email when available, followed by your User ID. Older installations still show the ID. The JSON output is unchanged.

## Building and opening an Application

`vibe deploy` and other tool commands now print complete Application URLs, including the port for installations that use a custom HTTPS port. Scripts reading `--json` still receive the hostname.

`vibe dev` prints a link to switch test Users. Bookmark it to return to the chooser, which now shows the local Version running after a rebuild.

New projects made with the default `vibe new` template have a mobile layout, light and dark colours, and a reminder to edit `src/index.ts`. Existing projects and the Vite starter are unchanged.

## Signing in

When the identity provider sends you back, the browser leaves the platform’s callback address before showing a tool confirmation or a refusal such as “No such Application”. The provider’s `code` and `state` no longer appear in the address bar on those pages. If you reload a used link, start sign-in again from the Application or run `vibe sign-in` again.

## Deployment recovery and time limits

`vibe deploy --timeout` limits preparation only; creating the Application, publishing Source, static-file queries and uploads, and sending the Version each have their own limits. The initial static-file hash rejects a size change from the folder walk; before a file is actually uploaded, its recorded size and SHA-256 are checked without following links, and a changed file ends `project-file`. Only files about to be uploaded are checked again; an already-held digest or duplicate copy skipped by deduplication is not necessarily reopened. A load refusal keeps project positions null and reports the bundle position when one is known if mapping exceeds 10 seconds. Local `vibe check`, deploy preparation and local runs keep their existing timeout behavior.

## Builders: own database migrations

All pending migrations in a Version share 45 seconds, including time spent waiting for locks. If time runs out before commit, `vibe deploy` reports `migration-timed-out` (HTTP 422). The previous Version keeps serving. Check for lock waits and slow statements before trying again.

If deployment stops after the database commits but before the platform records the Version, send the same Version again. The platform checks the migration record and skips migrations that already committed.

## Administrator guide

The website's update instructions now link directly to the relevant backup, verification and Storage sections.

## Database transactions and Change history

The program now allows 16 open Application transactions across own and
shared databases together. A new transaction at that limit returns
`unavailable`. The limit per request stays at four. Each own database's
runtime pool can now open five connections, so another request can query
while one holds four transactions. Allow for the extra connection per
active pool when sizing Postgres.

If Postgres closed an idle connection, starting a transaction can reconnect
once within the original deadline. Application statements and commits are
never replayed by this retry.

After updating the SDK, pass `history()` the table imported from
`src/db/schema.ts`. TypeScript rejects unrelated tables. A separately
declared copy throws `TypeError` at runtime even if its columns match.
Lookups by `jsonb` primary key now match JSON values, including JSON `null`
as a key property, separately from strings such as `"null"`.

## Administrators: own database recovery

When upgrading an installation that predates own databases, start with `VIBE_SECRET_KEY` configured. The platform creates an empty own database for each Application whose Versions all predate that feature and have no migrations. An interrupted setup resumes at the next start.

If Postgres rejects an own database's runtime password, the platform restores the stored password and retries login once within the original connection deadline. This leaves shared database logins unchanged. Restrict network access to Postgres to the platform and trusted operators: a password the runtime role sets for itself can be used by anyone who knows it and can reach Postgres until it is replaced.

## Larger text on narrow screens

The website navigation, documentation search results and local test User chooser now fit a 320 px screen with the text size doubled.

## Builders: upgrade the SDK and check database values

The SDK now requires exactly `drizzle-orm` **0.45.4**. After upgrading the
platform and tool, set `"drizzle-orm": "0.45.4"` in your project's
`dependencies` if it differs. Run `vibe sdk update`. For Vite projects, run
`npm ci`, `npm test` and `npm run build`. Run `vibe check`, then commit
`package.json`, `package-lock.json` and the new SDK archive in `.vibe/packages/`.

Before deploying, check code that handles these values:

- Database operations now use ISO date output, including raw queries. The
  database's date input order and time zone stay in effect. Remove any
  parsing that assumes a different output style.
- `Date` columns reject BC dates, infinities and timestamps with seconds in
  the time zone offset with `PlatformError` code `unreadable`. Use
  `date({ mode: "string" })` or `timestamp({ withTimezone: true, mode: "string" })`
  to keep the database text. For timestamps without a time zone, omit
  `withTimezone`.
- `timestamp[]` and `bigint[]` preserve SQL `NULL` elements as `null`.
  Check each element before calling date methods or doing arithmetic.
- Relational queries using `with` preserve all digits in `numeric()` strings
  and `bigint({ mode: "bigint" })` values. Keep those types through calculations
  and convert `BigInt` to decimal text before sending JSON.

## Storage memory use

The `vibe` image now sets glibc's memory mapping threshold to 32 KiB to help release memory after large Storage puts. See [manual launch and performance trade-offs](../../deploy/README.md#memory-after-large-storage-puts).

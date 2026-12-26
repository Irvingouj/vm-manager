---
status: accepted
---

# Applications belong to the company: Contributors instead of owners, source kept in Git on the platform

An Application has no owner. It belongs to the company, and the only thing controlled is who may contribute to it, meaning change and deploy it: at first the Builder who created it, then whichever people or Groups are added. Who may open an Application is a separate list.

For contribution to be real, the source has to be somewhere every Contributor's agent can reach. By default it lives in a Git repository hosted by the platform itself: a lightweight Git server ships inside the platform, so nothing else has to be installed and no employee needs an account elsewhere. An Application can instead be configured to deploy from an external Git source, GitHub or any other. We chose Git because agents already use it fluently, so the employee never has to, and because it gives version history for free.

## Considered Options

- **A person or a Group owns each Application**: forces an assumption about who will care for an Application later, which cannot be known when it is created.
- **Source stays on the Builder's machine, only the built bundle is uploaded**: nobody else can contribute, and the source is lost when the Builder moves on.
- **Require an external Git host**: most employees have no account on one.

## Consequences

- The platform keeps Applications as well as running them.
- Who pushed a change is recorded by the platform from the signed-in identity, not taken from what the commit claims.
- Deploying from a Git source raises where the build happens, which is unresolved.

## Hosted source implementation (2026-12-24, chosen by the agent)

Probe `git --no-lazy-fetch` under the same limits as a push. This global
option is absent in [Git 2.44](https://github.com/git/git/blob/v2.44.0/git.c)
and parsed in [Git 2.45](https://github.com/git/git/blob/v2.45.0/git.c).
The image build checks the installed Debian Git package and the actual
option. The CLI checks the installation separately: `Vibe-Source: 2` on
the signed-in Resource list must be present before deployment can create
an Application. Release numbers alone do not establish this capability.

The tool uses its signed-in API connection to send a self-contained Git
pack. Git receives no platform credential. The project is the working-tree
root Git reports for a dedicated Git repository for the Application; the
tool selects its committed HEAD. A project in a strict subdirectory, a
stale `.git` marker inside an enclosing repository or a `core.worktree`
pointing elsewhere is refused (`nested-project`, or `not-a-repository` when
Git cannot resolve a working tree and committed HEAD), and the tool never
selects only a subdirectory nor rewrites history. It asks for the Builder's
consent on each push and deploy because the repository's history can
contain deleted files and sensitive files, even at the root. Gitlinks do
not transfer the contents of other repositories.

Both sides index the tool pack in a fresh repository with strict object
checks and compare the reachable object count with the pack count.
Standard Git clients use Smart HTTP at the API's Application address
under `git/<application_id>`, with stateless upload-pack and receive-pack (protocol v0).
Discovery and each RPC require a separate signed-in Contributor check.
Receive-pack runs in an isolated bare repository with read access to the
Application's objects. Only a single non-deleting main update is accepted.
Git author and committer fields have no bearing on push attribution.

Keep one private bare repository per immutable Application id under
`$XDG_DATA_HOME/vibe/git/<installation namespace>/<id>.git` (default
`$HOME/.local/share/vibe/git/...`). Postgres keeps the random namespace.
All servers for one installation must share the same durable filesystem
with locks, hard links and directory sync. Stop writers and back up the
whole `vibe/git` tree together with Postgres. Include the hidden identity
files in the root, namespace and each bare repository. Restore that same
snapshot as a unit. If a mount disappears or the data home changes, restore
the original store before retrying. Never manufacture replacement markers,
write refs or run maintenance outside the platform.

### Concurrency and recovery

1. Commit the installation namespace separately before touching the
   filesystem. The binding protocol chosen by the agent uses scope zero
   in `hosted_git_store` for the installation and a positive immutable
   Application id for each repository. On first use, sync empty regular
   files named `.vibe-root-<namespace>`, `.vibe-namespace-<namespace>`
   and `.vibe-owner-<namespace>-<id>` in their respective directories.
   Commit the binding before starting Git. Even a rolled-back first push
   will reuse that directory. Open each component without following links
   and verify all three identities before each repository operation.
   Never create a bound directory or marker again. The storage is private
   to the platform; the markers detect misplaced mounts and directories,
   and assume the installer protects them from deliberate rewriting.
   Lock the Application row, recheck standing and take an exclusive
   filesystem lock before reading the latest push in a fresh statement.
   If the SQL connection was lost before acquiring the filesystem lock,
   this read fails. If lost afterwards, the worker still holds the file
   lock through recovery and cleanup, so no later publisher can overtake
   it. With no committed push, repeat bare initialization even if HEAD
   exists. Once a push exists never initialize again.
   Recover the committed tip before serving Git. Compare the expected old
   id with this tip, including on forced updates. A stale writer must retry.
2. For either transport enumerate objects reachable from the proposed
   commit and pack only objects missing in the durable repository. Sync
   this pack, index and directories in `pending`, outside Git's object
   search path. A reset to existing objects needs no pack.
3. Record the tip, optional incremental pack checksum, signed-in User and
   receipt together. Recheck Contributor standing before commit. This SQL
   commit publishes the update and the audit entry together. Uncommitted
   files left by a crash or refusal are invisible. Never promote a pack
   by scanning pending.
4. After commit, and again under the lock before each Git operation, link
   the recorded pack and index into `objects/pack`, sync it and install a
   hidden retention ref for the tip and the public `refs/heads/main`.
   Sync those directories before another publication. Each step can be
   repeated after interruption. Only the latest push can still need
   recovery. Only after both links and the refs are durable, remove the
   entire pending directory, including temporary files and reverse indexes,
   and sync the parent. Never start another pack if recovery or cleanup
   failed. A cancelled caller cannot cancel deletion and release the lock
   to a new writer halfway through it. At most one attempt's files wait
   for the next Git operation, including across restarts.

Earlier tips remain fetchable by full SHA-1 after force pushes; the latest
50 pushes are a display limit. Check every older recorded pack and index
before serving Git, even for a history unrelated to main. Missing or empty
files stop discovery, transfer and publication. Audit reads remain available.
This checks file presence and size, not a full media integrity scan.
Read the push index in descending sequence order, at most 128 rows per
query, continuing below the last sequence within the database operation
deadline. Memory for this check is independent of history length. Each
pass costs two metadata lookups per incremental pack and a linear scan
of the push records. A timeout refuses the operation without serving a
partially checked repository.

Cost measured on the local Linux development machine (2026-12-24):
for 51, 512 and 4,096 synthetic pack/index pairs, median elapsed times
were 0.526, 2.755 and 24.572 ms over 21 passes. This isolates directory
lookups: a Python loop built each path and checked `lstat` size on warm,
one-byte files in a disposable directory. It excludes Postgres, Tokio
scheduling, synchronization and Git. It is not a request latency estimate.

The end-to-end `git_hosting` case for the latest 50 pushes took about
30.45 and 29.20 seconds on two single-threaded capped runs, measured
between consecutive test completion lines. This includes installation
setup, an initial deployment, 50 further commits and tool pushes, listing
history, cloning and checking the first commit, and teardown.

A lost commit reply can leave the client uncertain. Discovery recovers
the authoritative state, so a normal Git retry with the same tip sends
no update. An explicit tool publication may need a fresh receipt for the
same commit. It records a new push and reuses all objects.

The tool measures the Version body before creation with a 32-digit
placeholder for the server receipt and space for a positive signed bigint
when the id is unknown. It serializes the final Version with the id and
receipt returned for that publication. A composite foreign key checks the
receipt, Application, commit and signed-in User. The registry checks the
current destination before load, before migration and under the write lock.
A subsequent deployment failure leaves the push intact.

Limits: 5 MiB per tool pack, 16 MiB per native RPC output, 50,000 objects
and paths, 64 MiB each for expanded objects and the checkout. The installation
admits two concurrent repository workers, including cleanup, and refuses
excess work immediately. Each Git command and the entire repository operation
each have a 15 second timeout, subject to the shorter database deadline.
On Linux `prlimit` also caps address space at
512 MiB, single files at 64 MiB and CPU time at 10 seconds per process.
The Linux installation needs Git and `/usr/bin/prlimit`.

### Recovery ref registration check (2026-12-24, chosen by the agent)

Before a hosted Git operation lets repository recovery initialize,
reconcile or delete `pending` work, and before any write to the Git store,
check under the Application row lock and repository exclusive file lock
that every publishable ref on disk belongs to a committed hosted push
(`hosted_git_pushes` with `external_repository IS NULL`). All hosted
operations (discovery, upload, receive, publication and checkout) take the
same snapshot path, so a mismatch refuses each of them with the existing
`Problem::Busy` and `503 unavailable`, leaving the whole Git data home
unchanged. A publication whose `request_id` already has a committed receipt
still returns that receipt before the repository lock and this check.

With no hosted push, any loose non-lock ref under `refs/` or a non-empty
`packed-refs` refuses. An empty `refs/vibe/tips/`, the empty directories of
a normal bare initialization and an empty `packed-refs` are allowed. With
hosted pushes, `refs/heads/main` when present and each
`refs/vibe/tips/<sha>` must name a commit recorded for that Application. A
tip name is 40 lowercase hex characters and its file content equals that
name; `main` must hold 40 lowercase hex characters. A missing `main`, a
`main` older than the latest committed tip, a missing latest hidden tip
and `pending` work are allowed for interrupted recovery. Any other head or
publishable ref, malformed ref content, symbolic link, special file or
non-empty `packed-refs` refuses. A regular `.lock` file beside a ref is
ignored. `HEAD`, when present, must be a regular file whose content after
an optional trailing newline is exactly `ref: refs/heads/main`: a detached
commit, another symbolic branch, a symbolic link, special file or malformed
content refuses. A missing `HEAD` is allowed only when there is no hosted
push (first initialization); with a hosted push it refuses.

The check is read-only and bounded by the authoritative hosted push rows
already scanned by the same snapshot, without another history scan or a set
of all history rows. That pagination counts `rows` committed hosted push
rows in pages of at most 128. At most `rows + 1` loose registered refs may
exist (one hidden tip per row and `main`). The check lives in the private
`hosted_git/repository/refs.rs` submodule (`repository::refs`). It reads only
the fixed legal directory set in order (`refs/`, `refs/heads/`, `refs/tags/`,
`refs/vibe/`, `refs/vibe/tips/`) through one entry loop advanced by a
directory/entry rules table that names the legal entries, whether an entry
yields a commit, and whether a regular `.lock` file is ignored. At most one
directory iterator is open at a time, with no dynamic stack of siblings and
no stage-machine repetition; visit, lock, registration and bounded no-follow
file/HEAD reading helpers are shared. `RefScan<'a>` borrows the locked
repository path for its whole lifetime, so `Locked` cannot move into the
recovery snapshot until the scan is complete and dropped. The scan visits at
most `4 * (rows + 2) + 64` directory entries (including directories and
legal `.lock` files), derived from `rows`, and refuses at the
`(rows + 2)`th loose non-lock ref; history length never hits a fixed entry
limit. Each ref file (at most 41 bytes: 40 hex digits and one newline) and
`HEAD` (at most 21 bytes: the symbolic target and one newline) is opened
without following links or blocking, with checked arithmetic. Memory stays
constant and I/O is linear in the authoritative push rows rather than
unbounded in forged disk entries. `hosted_git` exposes a private batch
iterator holding that scan state; the registry receives only each bounded
batch of at most 128 validated commits and runs one
`SELECT DISTINCT git_commit ... WHERE application_id = $1 AND external_repository IS NULL AND git_commit = ANY($2)`
query per batch in the existing transaction. That predicate uses the prefix
of the existing unique `(application_id, git_commit, pushed_by, receipt)`
index, filtering `external_repository` on the index entries. Thus R loose
disk refs take at most `ceil(R/128)` registration queries (none when no push
or no ref is on disk), besides the existing history pages of at most 128
push rows each (`ceil(P/128)` pages for P > 0, or one query finding none). In
the backup/restore fixtures P is at most 2, so the history scan is one query:
an empty repository has no refs and no registration query, the one-push
volume has two loose refs (`main` and one hidden tip) and costs one batch,
the two-push volume has three loose refs and also costs one batch, and the
interrupted-recovery volume has two loose refs (locks and the missing latest
tip are ignored) and costs one batch. This checks ref registration only, not
objects, packs or media, and does not claim to detect every
Postgres/Git-volume mismatch; restoring both from the same point remains
required.

## External Git publication (2026-12-24, details chosen by the agent)

The installer can select one existing Application by immutable id and name.
Supply `VIBE_GIT_BINDINGS` as the absolute path of an installer-owned JSON
file mounted read-only for the server. For example:

```json
{"revision":1,"bindings":[{"application":"board","application_id":42,
  "repository":"https://git.example.org/team/board.git",
  "credential_file":"/run/secrets/board-git"}]}
```

Look up the id in the installation database with
`SELECT id FROM applications WHERE name = 'board' AND expires_at IS NULL`.
Use a distinct repository per Application. Give the installation a separate,
repository-scoped Bearer token that can advertise and create refs. Put it
alone on one line in the absolute `credential_file`. Keep both regular files
private (0400 or 0600), outside projects, with no symlink at either leaf.
Use the same files on every server. Stop writers and restart all servers to
change settings or rotate the token. The platform reads at most 1 MiB of
JSON, 256 bindings and 8 KiB per token, with one extra byte to detect overflow.

Use a canonical HTTPS URL (up to 2048 bytes, lowercase host and a path of
nonempty segments containing ASCII letters, digits, `-._~`). No userinfo,
query, fragment, redirects, proxy settings or Git credential helpers. Trust
comes from the installation's HTTPS roots, including `VIBE_CA_FILE`. Only
isolated stand-in tests can use loopback, and those tests are restricted to
loopback. Use a server supporting Smart HTTP v0, SHA-1 and `report-status`.
Protect `refs/heads/vibe/*` against changes and deletion on the external
host. Its administrators control readership, retention and backups.

Each file describes the whole installation. Use a positive signed 64-bit
revision. Startup serializes snapshots with a transaction advisory lock and
takes the Application locks used by publication. In that transaction it
rejects older revisions and conflicting copies of the same revision, then
commits the snapshot and binding generations together. Scope zero of
`hosted_git_store` keeps the revision even after the last removal. Creating
that row leaves the hosted volume unbound until its first use.

The Vault seals the ordered list of SHA-256 comparisons with a dedicated
HKDF purpose, authenticating the namespace and revision. Each comparison
covers the immutable Application id, name, canonical URL, credential path
and Bearer value without its optional final newline. Entries sort by id.
Only ciphertext goes to Postgres. Startup with a file requires the Vault
and must open any prior snapshot, even for an empty replacement. Comparing
the opened values preserves unchanged generations across resealing and
revision increases. Formatting and binding order have no effect.

Remove entries with a higher revision. An absent environment variable
leaves durable state alone. On that instance previously bound Applications
allow history reads but refuse publication and new Versions. Reinstatement,
URL changes, path changes and token rotations each require a fresh random
generation. A stale instance cannot publish with a superseded generation.
The confirmation covers this generation,
the URL, Application id, User and commit. It identifies the approved upload;
Contributor authorization is checked separately. An external publication
requires a fresh offline verification and repack in a temporary repository.
The installation sends only this pack, using a dedicated HTTPS connection
per call. Each call has a three-second deadline and a 1 MiB response limit.
A create-only update of `refs/heads/vibe/<commit>` is followed by a fresh
advertisement even after a lost reply. A retry can reuse a matching ref.
A conflicting ref, refusal or uncertain readback stops deployment.

The push records its repository and generation alongside its receipt. Check
that generation before migrations and under the Version write lock. Historical
Versions still identify their original destination. A successful remote write
can survive a lost reply, a local rollback, a permission change or a later
migration failure. Retention only removes local data. Original hosted history
remains available to Contributors until expiry; native hosted writes stop
once a binding exists. A replacement Application starts with hosted Git.

## Source v2: bind Git to the Application for its lifetime (chosen by the agent)

An Application name can be reused. Two repositories can both be empty or
have the same main commit. Neither the name nor an expected tip identifies
which Application a Builder approved. The immutable Application id survives
restoration and changes on recreation.

Keep that id in the Git remote URL for discovery and both RPCs. Standard
Git retains the URL between calls. A custom header would require extra
client configuration and a redirect from a name could select a replacement.
Retire name-only Git paths. Users obtain the new URL from `vibe pushes`.

The tool checks the installation's source capability and carries the first
id through every later source and Version write. A separate create-only
approval can take an id only from its own successful creation. A conflict
ends the operation. Approval describes the installation, User, Application,
commit and destination, including any external binding generation.
Authorization remains a fresh decision under the Application lock.

The tool supplies a request id for retry. The server issues the receipt
and records it with the publication. Recover that result on a matching
retry without publishing twice. Before accepting a Version, verify the
id and receipt together. Only a legacy submission omitting both can be
unverified (#202). These checks establish the source location; the Builder
still supplies the bundle. Keep the Loader and own database lifecycle
checks independent of the Git protocol.


### Source v2 protocol details (chosen by the agent)

Startup ensures a durable random Git namespace without binding a volume.
The signed-in Resource list carries one `Vibe-Source: 2` and one
`Vibe-Source-Installation`, the SHA-256 digest of the domain string
`vibe-source-installation-v2`, a zero byte and the namespace. This public
identifier distinguishes independent databases even under the same domain.
It survives a restart or change of listening port. The tool requires both
headers before preparing uploads. `vibe source-target` reads the Manifest
or uses `--application` for a plain Git checkout. It never packs, builds,
refreshes Resources or contacts the external host.

Both CLI and MCP require `--allow-source-upload` and `--confirm-source` for
each operation. The confirmation covers the installation identifier and
domain, User, Application name, commit and destination. Existing targets
include the immutable id; external targets also include the repository and
binding generation. Creation has its own `create-` prefix and requires a
201 reply followed by a matching hosted preflight. A conflict stops the
command. The canonical Git remote comes from `git_url` in `vibe pushes
<name> --json`. Old paths and stale ids return 404 on all three endpoints.

Each CLI publication generates a fresh random 128-bit `request_id` in
lowercase hex. The CLI sends once and keeps no retry state across calls.
Only a replay of the same HTTP publication uses the same id. Under the
Application lock and a transaction advisory lock on the request id, compare
the full id, Application, User and a SHA-256 digest covering expected tip,
commit, external confirmation if present and pack digest. A match in the
push history returns the original server-generated 128-bit receipt after
checking current access and binding. A conflict fails. The unique request
id and digest are nullable for native pushes. They expire with the push.
If no transaction committed, reconcile any uncertain external ref before
creating one. Never overwrite a conflicting ref.

The publication handler reports `Vibe-External-Ref-Update` on refusals
(chosen by the agent). It starts at `not-sent` and changes to `may-remain`
when the installation hands the receive-pack POST to its HTTP client.
Discovery and readback never change that observation. It survives a failed
readback, a final Contributor refusal and a transaction rollback. The tool
keeps the original refusal and warns about an uncertain external write
even if a proxy drops this header. HTTP status alone cannot distinguish
the two Contributor checks.

After a lost reply, check `vibe pushes <name>`, hosted `refs/heads/main`
or external `refs/heads/vibe/<commit>`, and `vibe versions <name>` before
asking for approval again. A fresh invocation can record another push for
the same tip and a deploy can create another Version. A matching external
ref needs no second update. Only a hosted Version omitting both
`application_id` and `hosted_receipt` can be unverified. Null, partial or
mismatched claims are refused. This preserves legacy SHA-only submissions.

### Static files and Version admission carry the immutable id (chosen by the agent)

Static transfer uses `POST /v1/applications/<name>/static/<application_id>/missing`
and `PUT /v1/applications/<name>/static/<application_id>/files/<sha256>`
under the same canonical positive id parser as Git; the name-only paths
remain for legacy clients and their free-name claiming. `vibe deploy` and
MCP pass the id confirmed for the existing Application or from its own
`201` creation, never a later name lookup, and stop on any refusal.

Version admission's initial `static_held` lookup joins the active
Application by name and expected id with its matching `static_files` rows
in one read-only statement. No row is a missing identity (`404`, before
bundle load or migrations); an active row with no matching files is an
ordinary empty inventory. The separate final check keeps `FOR KEY SHARE`
under the recording transaction's Application lock; no initial lock or
timestamp refresh is held across bundle loading or migrations.

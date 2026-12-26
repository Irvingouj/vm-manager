---
status: accepted
---

# Applications belong to the company: Contributors instead of owners, source kept in Git on the platform

An Application has no owner. It belongs to the company, and the only thing controlled is who may contribute to it, meaning change and deploy it: at first the Builder who created it, then whichever people or Groups are added. Who may open an Application is a separate list.

For contribution to be real, the source has to be somewhere every Contributor's agent can reach. It lives in a Git repository hosted by the platform itself: a lightweight Git server ships inside the platform, so nothing else has to be installed and no employee needs an account elsewhere. Built-in Git is the only hosting destination the platform manages (product decision on #201). Employees may independently use external Git and deploy from their local checkout, but Vibe Manager does not configure, authenticate to, push to or synchronize with external repositories. We chose Git because agents already use it fluently, so the employee never has to, and because it gives version history for free.

## Considered Options

- **A person or a Group owns each Application**: forces an assumption about who will care for an Application later, which cannot be known when it is created.
- **Source stays on the Builder's machine, only the built bundle is uploaded**: nobody else can contribute, and the source is lost when the Builder moves on.
- **Require an external Git host**: most employees have no account on one.

## Consequences

- The platform keeps Applications as well as running them.
- The platform keeps an Application's source only in its built-in Git
  repositories; independent Git remotes remain outside it.
- New Versions require platform verification that the selected commit and
  its source are available in built-in Git; clients sending only a bundle
  and commit ID must upgrade.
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
(`hosted_git_pushes`). All hosted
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
`SELECT DISTINCT git_commit ... WHERE application_id = $1 AND git_commit = ANY($2)`
query per batch in the existing transaction. That predicate uses the prefix
of the existing unique `(application_id, git_commit, pushed_by, receipt)`
index. Thus R loose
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

## Built-in Git only (product decision #201)

The platform hosts every Application's source itself. There is no external
Git destination managed by Vibe Manager: no installer bindings file, per
Application external target, external credential, publication route,
destination field, ref-update header or outbound Git client. The schema of
the then-unreleased step 30 has no external binding table or external
destination columns. Employees may use their own Git remotes independently;
the tool deploys the local commit to built-in Git and never reads, pushes
to, synchronizes with, backs up or cleans up an employee's remote.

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
commit and built-in Git destination. Authorization remains a fresh decision
under the Application lock.

The tool supplies a request id for retry. The server issues the receipt
and records it with the publication. Recover that result on a matching
retry without publishing twice. Every new Version requires platform
verification of the id, receipt, Application, commit and User together
(product decision #202). These checks establish the source location; the
Builder still supplies the bundle. Keep the Loader and own database
lifecycle checks independent of the Git protocol.


### Source v2 protocol details (chosen by the agent)

Startup ensures a durable random Git namespace without binding a volume.
The signed-in Resource list carries one `Vibe-Source: 2` and one
`Vibe-Source-Installation`, the SHA-256 digest of the domain string
`vibe-source-installation-v2`, a zero byte and the namespace. This public
identifier distinguishes independent databases even under the same domain.
It survives a restart or change of listening port. The tool requires both
headers before preparing uploads. `vibe source-target` reads the Manifest
or uses `--application` for a plain Git checkout. It never packs or builds.

Both CLI and MCP require `--allow-source-upload` and `--confirm-source` for
each operation. The confirmation covers the installation identifier and
domain, User, Application name, commit and built-in destination. Existing
targets include the immutable id. Creation has its own `create-` prefix and
requires a 201 reply followed by a matching hosted preflight. A conflict
stops the command. The canonical Git remote comes from `git_url` in `vibe
pushes <name> --json`. Old paths and stale ids return 404 on all three
endpoints.

Each CLI publication generates a fresh random 128-bit `request_id` in
lowercase hex. The CLI sends once and keeps no retry state across calls.
Only a replay of the same HTTP publication uses the same id. Under the
Application lock and a transaction advisory lock on the request id, compare
the full id, Application, User and a SHA-256 digest covering expected tip,
commit and pack digest. A match in the push history returns the original
server-generated 128-bit receipt after checking current access. A conflict
fails. The unique request id and digest are nullable for native pushes. They
expire with the push.

After a lost reply, check `vibe pushes <name>`, built-in
`refs/heads/main`, and `vibe versions <name>` before asking for approval
again. A fresh invocation can record another push for the same tip and a
deploy can create another Version. Every new Version requires verified
source; omitting `application_id` or `hosted_receipt`, null, partial or
mismatched claims is refused.

### Verified source for every new Version (product decision #202)

Every new Version, including one submitted directly through the API,
requires platform verification that the corresponding Git commit and
source are available in built-in Git. The submission must carry both
`application_id` and `hosted_receipt`; the id, receipt, signed-in User and
commit must agree with a recorded built-in Git push for the Application.
The platform checks this before loading the bundle, before migrations and
under the recording lock. Bundle-and-SHA-only submissions and older
clients that omit either field are refused with no effect; they must
upgrade before deploying.

After the stored receipt matches, the source must also be actually
retrievable from the Application's hosted repository. Verification reuses
the existing bounded hosted checks in the same lock order (Application
row, then repository file lock, then the existing bounded Git worker) and
does not add an unbounded scan, wait or worker pool. A missing or invalid
store, identity, repository, required `HEAD`, ref registration, pack or
index, or inability to read and pack the selected commit refuses the
Version with `503 unavailable` at the checkpoint:
- before loading the bundle, it makes no bundle load, migration, Version,
  own-database or serving change;
- after loading and before migrations, the load check may have run but no
  migration, Version, own-database or serving change is made;
- under the recording lock after migrations committed, no Version is
  recorded and serving does not change, while committed migrations stay
  committed per the existing committed-migration rule. The failure leaves
  no retry state of its own: after restoring the source, retrying the same
  Version body is safe, does not apply those migrations again, and records
  one Version with them. Operator guidance directs checking Versions, the
  Application and the own database's migrations, restoring matching
  Postgres and Git backups from the same point, and retrying.

A receipt mismatch remains `404 no-source` and is checked before reading
the repository. Source publication retries keep their existing semantics:
a publication whose `request_id` already has a committed receipt returns
the prior receipt without reading or modifying the repository.

A Version is not accepted while the final bounded Git validation still
waits for its outcome. After that validation and before recording, current
standing is checked again under the recording lock, including mutable
platform Group membership that can change during the wait. A standing
change completed before this check refuses the Version (`403
not-a-contributor`) without recording it or changing serving; migrations
already committed stay committed. Once this final check accepts the
submission, a later standing change does not cancel completion of the
accepted recording, preserving the existing accepted-change rule.

This verifies source availability at those checks, not how the submitted
bundle was built and not continuous monitoring. It relies on the existing
bounded checks and Git reads to observe missing, unreadable or invalid
files; it does not promise to detect silent bit rot, external disk
corruption that still reads as valid, forged filesystem results, tampering
on paths never read, or corruption after recording. Restoring matching
Postgres and Git backups from the same point remains required.

Cost measured on the local Linux development machine (2026-12-26): a
generated representative repository of 165 files, 3 commits and 178
objects installed a 3,941,137-byte pack, still under the 5 MiB and 50,000
object bounds. On one capped core, a CLI deploy (publish plus the three
bounded source checks) took about 3.01–3.16 s and a direct API Version
submission with the same commit and receipt took 195–209 ms. After CLI
success, direct API success and a source-unavailable refusal, the server's
own TMPDIR contained no `vibe-git-*` work directory. These are local
single-core observations, not a production latency guarantee. Versions
already recorded keep their original source status and remain available:
historical unverified Versions stay readable as `unverified`, and no new
Version may be unverified. Local runs create local Versions without an
installation submission or hosted source and are unaffected.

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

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

The tool uses its signed-in API connection to send a self-contained Git
pack. Git receives no platform credential. The tool selects one committed
HEAD, even for a project below the repository root. It asks for the
Builder's consent on each push and deploy because that history can contain
deleted files and other projects. Gitlinks do not transfer the contents of
other repositories.

Both sides index the tool pack in a fresh repository with strict object
checks and compare the reachable object count with the pack count.
Standard Git clients use Smart HTTP at the API's Application address
under `git`, with stateless upload-pack and receive-pack (protocol v0).
Discovery and each RPC require a separate signed-in Contributor check.
Receive-pack runs in an isolated bare repository with read access to the
Application's objects. Only a single non-deleting main update is accepted.
Git author and committer fields have no bearing on push attribution.

Keep one private bare repository per immutable Application id under
`$XDG_DATA_HOME/vibe/git/<installation namespace>/<id>.git` (default
`$HOME/.local/share/vibe/git/...`). Postgres keeps the random namespace.
All servers for one installation must share the same durable filesystem
with locks, hard links and directory sync. Back it up together with the
database while writers are stopped. Missing storage for a recorded history
fails closed. Do not write refs or run maintenance outside the platform.

### Concurrency and recovery

1. Commit the installation namespace separately before touching the
   filesystem. Even a rolled-back first push will reuse that directory.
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

The tool chooses a random 128-bit receipt identifier before measuring the
Version body. The identifier only acquires meaning when the installation
accepts the checked pack. Before migrations the platform matches it against
the Application id, commit and signed-in User. A composite foreign key
enforces that match again when the Version is recorded. A Version submitted
without a receipt has unverified source. A hosted receipt locates the exact
Git history; the bundle is still built on the Builder's machine and has no
build attestation. A subsequent deployment failure leaves the push intact.

Limits: 5 MiB per tool pack, 16 MiB per native RPC output, 50,000 objects
and paths, 64 MiB each for expanded objects and the checkout. The installation
admits two concurrent repository workers, including cleanup, and refuses
excess work immediately. Each Git command and the entire repository operation
each have a 15 second timeout, subject to the shorter database deadline.
On Linux `prlimit` also caps address space at
512 MiB, single files at 64 MiB and CPU time at 10 seconds per process.
The Linux installation needs Git and `/usr/bin/prlimit`.

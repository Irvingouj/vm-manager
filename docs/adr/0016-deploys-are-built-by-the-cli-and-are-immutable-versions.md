---
status: accepted
---

# A deploy is built on the Contributor's machine and becomes an immutable Version

Deploying is an explicit act by a Contributor, separate from pushing source. The command-line tool, on the Contributor's machine, pulls the current structure of every shared database the Application declares, type-checks the Application against it, evaluates the manifest, bundles the code into the single script the runtime needs, and sends the platform a Version: the bundle, the Declared access, the pending migrations for the Application's own database, and the Git commit it was built from, which it pushes to the Application's repository in the same step. The platform applies the migrations, and only if they succeed does it switch the Application's address to the new Version. Declared access changes with the switch.

Versions are immutable and kept. Going back is one command that switches the address to the previous Version at once. With no staging environment (ADR 0010), this is what makes a bad deploy cheap.

The platform does not build. It runs no Node (ADR 0015), and building means running a project's dependencies' install and build scripts, which we do not want to do on the machine that holds every Resource's credentials.

## Considered Options

- **A push deploys, and the platform builds from Git**: the familiar hosted experience, and the deployed code provably matches the source. Deferred to the roadmap for the reason above.
- **Rolling the database back together with the code**: not offered. Migrations only go forward.

## Consequences

- The platform trusts that a bundle was built from the commit it names. This is within the assumption that Builders are not hostile (ADR 0002); the Declared access does not depend on that trust, because it is enforced at run time whatever the bundle contains.
- Going back to an earlier Version does not undo a migration. A migration that destroys data therefore needs the Contributor's explicit confirmation at deploy, and the tool names what will be lost; a Coding agent must put that question to the Builder.
- A migration that fails leaves the database unchanged and the previous Version serving.
- Deleting an Application stops service at its address immediately. The name stays reserved through retention and cleanup. A Platform administrator can restore the Application before the deadline.
- Deploy needs the Contributor to hold a Grant on every Resource the Application declares, since it pulls their structure (ADR 0003).

## Deletion and restoration (#51)

A Contributor confirms the exact name after asking the Builder. The
default retention period is 30 days, with each deletion's deadline fixed
at deletion and set by Platform administrators for future deletions
(ADR 0049). Restoration keeps the previous serving Version, disabled state,
and access lists subject to current permissions. Unfinished Jobs are
cancelled; restoring the Application does not replay them. The Operation
log follows its own retention policy. Git hosting (#52) owns repository
retention.

The following recovery protocol was chosen by the agent. Platform step 29
keeps the Application id through deletion. After expiry, a committed
retirement marker prevents restoration before the worker drops the own
database for that id and removes Versions in batches. The worker retries
after failure or restart. It quarantines remaining name-based records
under `:<id>:<name>`, outside the Application name grammar, before making
the original name available. These records and private files can continue
to consume space. Neither a shared Resource nor an external repository is
a cleanup target.

### Final Change history shipment

The own database can still hold committed changes in `vm.outbox` when
retention ends. The following protocol was chosen by the agent. On the
first retirement claim, close all three own database logins. Before
admitting traffic, sample the database time and highest Application id
in one statement. In id order, claim Applications already expired at
that instant and revisit unfinished claims, including those whose database
is gone. Each transaction locks one Application and rechecks the deadline
under the same lock used for restoration. A failure to close those logins
stops startup. The worker handles later expirations.

Hold the Application id's advisory lock on a disposable maintenance
connection. Check the database owner. Use the installation login to
connect to the own database, granting it `CONNECT` if necessary, and
assume the database's platform role in that session. Keep the old roles
unable to log in. Each turn ships at most one ordinary relay batch. Lock
the retiring Application by id and name before writing to Change history.
Check every change id and commit before acknowledging the batch in the
outbox. Retrying the same ids after a lost reply is safe.

After an empty read, wait for other sessions and prepared transactions
to leave. Block new connections, then check again for other transactions
and read the outbox in a fresh snapshot. Only an empty, quiet database
can be dropped. If interrupted, the worker can admit the installation
again on its next turn under the same lock. If the database is already
gone, continue with Version cleanup. A failed shipment leaves the database
and reservation in place. The original deadline still excludes restoration.

## Hosted Git expiry (#52)

Step 30 stores the installation's Git namespace and the push records
referenced by Versions. Restoration preserves both. The following order
and bounds were chosen by the agent. Commit removal of the last Version
before reclaiming hosted source. Under the retiring Application's row
lock, use the installation namespace and immutable id to find the bare
repository, including work left before a first push committed. Open each
directory component without following links. Take the same exclusive
directory lock as a Git worker, since that worker can outlive its SQL
session. Check the root, namespace and repository identities from
[ADR 0007](0007-applications-belong-to-the-company.md). A symlink in
place of a directory or marker fails this check. Unlink links inside
the repository without visiting their targets. A missing or substituted
store, an unrecognized repository or unexpected depth keeps the name
and push records reserved for retry. Applications with neither a hosted
binding nor a hosted push can expire without the mount.

Visit at most 256 entries and descend at most 16 levels per turn. Wait
up to two seconds for one filesystem task; a timeout keeps its slot
occupied until the task exits. Keep the ownership marker across batches.
When only that marker remains, sync the directory and commit `drained`
in the Application's storage row. Only a later turn with that evidence
can unlink the marker and remove the empty directory, or accept its
absence after an interruption. Sync the namespace before deleting up
to 256 push records for the id per turn. Verify the store again on each
retry and remove the binding with the last batch. Check again for remaining
records in the name release statement. A lost database reply or a
restart at any step leaves the same id available for retry until release.

## Engine identity after name reuse

Version numbers start again at one when a name is reused. The process
manager and the engine therefore share one identity: the Application
name and its registry id, including for the temporary Load at deployment.
Local execution has no registry id. This choice by the agent also scopes
restart delays, outstanding process loans and cached code to the original
Application. The child checks that identity on both load and execution.
An old child can finish under the existing idle and capacity limits
without serving the replacement. The changed wire format uses protocol 2.

## Logs during retirement

The registry owns one set of counters per Application that has served
requests, shared across Versions and restoration. On a committed retirement
claim it drops that reference. Outstanding requests, the bounded queue
and the writer batch keep their own references until settlement. A late
failure cannot recreate an expired counter or charge the next owner of
the name. This design was chosen by the agent. Queue losses travel with
the next accepted entry. The writer adds its own losses to the first
entry for that id in the next batch, even if it was already queued.
Trimming uses the same id.

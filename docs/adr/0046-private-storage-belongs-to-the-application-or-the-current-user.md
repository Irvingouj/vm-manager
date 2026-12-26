---
status: accepted
---

# Private Storage belongs to the Application

On 2026-12-23 the product owner chose both Application and User scopes.
On 2026-12-25 (#198) the product owner superseded the User scope: there is
no built-in User-owned Storage. An Application owns its private Storage;
files shared across Applications are a Storage Resource registered under
IT policy and reached through Grants. This extends
[Storage](0019-storage-is-flat-keys-behind-one-backend-interface.md).

## Decision

Use an Application-owned private namespace, not automatically registered
Resources. A Resource is discoverable, needs a name and carries Grants.
Creating one for every User would expose membership, need administrative
changes as people come and go, and risk sharing a private file through a
later Grant.

`ctx.app().ownStorage()` selects the files shared within the Application.
Its code is responsible for deciding who can read or change them.
`ctx.user()` has no `ownStorage()`. There is no owner argument for
`ctx.app().ownStorage()`, including for administrators. The SDK types say
this naturally: `ctx.user()` remains a plain object with its declared
methods (`storage(name)` stays a member), is not callable, and no global
augmentation adds `storage` to unrelated functions. The type tests pin the
compiler's natural diagnostic for removed `ownStorage` (`TS2551` if it
suggests `storage`, otherwise `TS2339`), `ctx.user()()` not callable, and
`storage` absent from an unrelated function.

The host derives the Application from the same trusted subject as the
operation, including for Jobs. An Application can process the bytes of the
User it is serving; this is not isolation from the code that User runs.
The raw host interface accepts `own: true` for private files only with
`as: "application"`; `own: true` with `as: "user"` or without `as` is
`malformed` and touches no file.

Keep the namespace outside the key. Apply it before opening a directory and
when binding a list cursor. The same key, including a prefix or an empty
list prefix, cannot address another namespace. Keep the file backend,
stream lifetime, atomic replacement, per-file limit, filesystem quota and
operation accounting common to private and shared Storage.

An Operation log entry for private files has no Resource and is not a
database operation. Its actor is `application`. It still records the
initiating User and Application. A missing log prevents access.

## Lifecycle

Provision the Application namespace on demand. Retain its files through
Version changes, disable and resume, sign-out and changes of membership,
and restoration within the retention period. Only an explicit delete in
that namespace removes a key. At expiry of a deleted Application its
private Storage is permanently deleted with its other associated data;
name reuse gets a fresh namespace. Local reset clears project-local
private files.

Platform step 29 keeps the original name-based namespace for existing
Applications. New Applications use their immutable id in a separate
namespace format. In both formats the Application owns the namespace.
Restoration keeps the original namespace, and expiry deletes it.

Existing User-scoped files written before #198 are not erased by an
upgrade, expiry or name reuse. They remain on disk in their old reserved
directory, unreachable through the SDK, API or raw host interface. An
operator may remove them separately after confirming they are not needed.
Existing Application-scoped files remain usable by their Application
until expiry. This migration was chosen by the agent to avoid moving or
erasing files during an upgrade.

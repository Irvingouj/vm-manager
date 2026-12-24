---
status: accepted
---

# Private Storage belongs to the Application or the current User

On 2026-12-23 the product owner [chose both scopes](https://github.com/Irvingouj/vm-manager/issues/178#issuecomment-8016959062).
The technical choices below are by the agent. This extends [Storage](0019-storage-is-flat-keys-behind-one-backend-interface.md).

## Decision

Use private namespaces, not automatically registered Resources. A Resource
is discoverable, needs a name and carries Grants. Creating one for every
User would expose membership, need administrative changes as people come
and go, and risk sharing a private file through a later Grant.

`ctx.app().ownStorage()` selects files shared within this Application.
Its code is responsible for deciding who can read or change them.
`ctx.user().ownStorage()` is a separate namespace for the current User
in this Application. There is no owner argument, including for administrators.
The host derives the namespace from the same trusted subject as the operation,
including for Jobs. An Application can process its current User's bytes;
this is not isolation from the code that User runs.

Keep the namespace outside the key. Apply it before opening a directory
and when binding a list cursor. The same key, including a prefix or an
empty list prefix, cannot address another namespace. Keep the file backend,
stream lifetime, atomic replacement, per-file limit, filesystem quota and
operation accounting common to private and shared Storage.

An Operation log entry for private files has no Resource and is not a
database operation. Its actor distinguishes the two scopes. It still
records the initiating User and Application. A missing log prevents access.

## Lifecycle

Provision namespaces on demand. Retain files through Version changes,
disable and resume, sign-out and changes of membership. Only an explicit
delete in that namespace removes a key. Local reset clears project-local
files. The installation must preserve the entire storage root with its
metadata and the matching databases. Name reuse must never let a
replacement inherit a former owner's files.

Platform step 29 keeps the original name-based namespaces for existing
Applications. New Applications use their immutable id in a separate
namespace format. In both formats the User scope also includes the
authenticated User id. Restoration keeps the original namespaces.
Expiry leaves the files on disk; even the same User in a replacement
Application gets a fresh namespace. This migration was chosen by the agent
to avoid moving files during an upgrade.

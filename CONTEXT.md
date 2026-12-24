# Vibe Manager (working title)

An open-source, self-hosted platform on which an enterprise's employees and their AI coding agents build, deploy and run internal applications against shared, IT-governed infrastructure.

## Language

### Building blocks

**Application**:
A stateless program, deployed by a Builder, that answers web requests and reaches enterprise infrastructure only through the SDK. It follows the Cloudflare Workers execution model without being Cloudflare-compatible.
_Avoid_: Worker (reserved for future background compute), service, project

**Manifest**:
The TypeScript value in an Application's project that names the Application and lists the Resources it uses. Deploy turns it into the Application's Declared access.
_Avoid_: Config, bindings file, wrangler file

**Version**:
One deploy of an Application, kept unchanged: its bundled code, its Declared access and the Git commit named by the deploy. A hosted source receipt verifies that the platform holds that commit for this Application. It does not attest how the bundle was built. An Application serves exactly one Version at a time, and going back means serving the previous one.
_Avoid_: Release, build, revision, deployment (for the thing; deploy is the act)

**Dashboard**:
The page every employee signs in to, listing the Applications they can contribute to and the Applications shared with them. The same list is available to their agent.
_Avoid_: Portal, console (IT's admin surface), app store

**Integration**:
Separately trusted code that exposes a few narrow business functions and reaches Resources as itself. Applications call it instead of holding privileged access. Anyone may write one; each function takes effect only once the Resource owner releases it.
_Avoid_: Plugin, connector, external API (an outbound HTTP endpoint is a different thing)

**Resource**:
A named piece of enterprise infrastructure that IT registers and governs, and that an Application reaches through the SDK by its logical name alone. Every signed-in employee can see that a Resource exists (its name, a description and whom to ask for access); anything more needs a Grant.
_Avoid_: Binding (the Cloudflare and OpenWorkers term), service, backend

**Storage**:
A kind of Resource: a named place of files, registered on a directory beneath the installation's storage root (an S3 bucket later), reached through the SDK as the User, with Grants at `read` or `write`. A file in it is named by a key.
_Avoid_: File system, bucket, drive, volume (the mount is the installation's, not the Resource)

**Private Storage**:
Files of one Application, either shared under the control of its code (`ctx.app().ownStorage()`) or isolated by the platform for the current User of that Application (`ctx.user().ownStorage()`). Neither namespace is a registered Resource. See [ADR 0046](docs/adr/0046-private-storage-belongs-to-the-application-or-the-current-user.md).

**Secret**:
A named credential for one Application and one HTTPS destination. A Version declares it by name. The platform authenticates a call on the User's behalf without giving the credential to Application code.
_Avoid_: Environment variable, Grant, service account

**Job**:
Work for one Application, bound to the User who requested it. A one-off Job runs in the background. A recurring Job has a schedule. Each occurrence has one run id across attempts; each attempt has a fresh Trusted context and request id for the same User.
_Avoid_: System job, service account, anonymous task

**Key**:
The name of one file in Private Storage or a Storage Resource: segments separated by `/`. There are no directories; a folder is the keys that begin with `<folder>/` and exists only while one of them does.
_Avoid_: Path, file name

**Resource owner**:
The person or Group answerable for a Resource. They, or a Platform administrator, release the Integration functions that reach it. In Milestone 1 the owner is recorded only; Grants are written by Platform administrators.
_Avoid_: Data owner, steward, admin

**Schema owner**:
The one party allowed to change a database's structure: the Application itself for its own database, and someone outside the Application for a shared one.
_Avoid_: DBA, admin, maintainer

**Limit**:
A number that bounds what one request may use (its time, its CPU, its memory, its calls to the host, its response's size, and each statement's time, rows and size), with a unit, a default, and a least and a most. One set for the installation, changed by a Platform administrator while it runs; a request that passes one is ended, or the call that passed it is answered `limit`.
_Avoid_: Quota (a total over time), budget, cap, threshold

**Trusted context**:
The platform-created value that says which User, Application and request an operation belongs to. Application code receives it and cannot construct one.
_Avoid_: Session, token, credentials

### Authorization

**Grant**:
A Platform administrator's statement of who may reach a Resource and at what access level. It is given to a person, to a Group, or to everyone signed in, and covers the whole Resource. It holds in every Application, and it also decides who may build against the Resource. A Grant of write to everyone needs a person's confirmation (ADR 0025). The program gives a Grant to a person (by user id, or by an address that stays pending until that person's first sign-in), to a Group, or to everyone signed in.
_Avoid_: Permission, ACL, role

**Access level**:
How much of a Resource a Grant opens. For a database there are three, each including the one before: structure (pull its table structure, no rows), read, and write.
_Avoid_: Role, permission set, scope

**Group**:
A set of Users that a Grant, a sharing, a Contributors' list or the administrators' list can name. It has a source: a Group from the directory has the members the enterprise directory says, learned from the identity provider and never changed in the platform; a Group of the platform is made by a Platform administrator, who keeps its members (ADR 0025). The program knows both: Groups from the directory as the identity provider reports them at sign-in and renewal or, where the connection says so, as the directory itself answers when asked at sign-in and renewal (Microsoft Entra ID through Graph, Google Workspace through its Directory API), named by the directory's id with its name beside it; and Groups of the platform as Platform administrators make them on the Dashboard or with `vibe admin group`.
_Avoid_: Role, team, access list

**Declared access**:
The list, taken from an Application's Manifest at deploy and fixed for that Version, of the Resources it uses and at what access level. Nothing outside it is reachable.
_Avoid_: Binding, scope, app permission

**Autonomous grant**:
A Grant that lets code reach a Resource as itself, whatever the User it is serving may access. Only an Integration can hold one on a shared Resource; an Application acts as itself in its own database and its Application scope of Private Storage.
_Avoid_: Service account, elevated access, bypass

### Audit

**Operation log**:
The platform's record of every operation on a Resource: who, through which Application, what statement, how many rows, and whether it succeeded. It contains none of the Resource's data.
_Avoid_: Audit trail (ambiguous between the two layers), access log

**Change history**:
The record of each row that was changed in an Application's own database: old value, new value, who and through which Application. The platform keeps it in the platform database, out of reach of the database a Contributor's migrations run in (ADR 0017). Readable, through the Application, by whoever may use the Application.
_Avoid_: Audit log, versioning, revision table

### People

**Platform administrator**:
A person on the administrators' list, by name or through a Group on it. The first is named when the identity provider is connected; someone with a shell on the installation's host can add one (ADR 0025). They register Resources, write Grants, keep the platform's Groups, see every Application and can disable any of them. The platform keeps no passwords of its own: an administrator signs in through the identity provider like anyone. The administrators' list is built: it names people by user id or by an email address kept until its person signs in, Groups from the directory and Groups of the platform.
_Avoid_: Superuser, root, IT (when this specific role is meant)

**Builder**:
An employee who creates and deploys an Application, normally by directing a Coding agent. Any signed-in employee may create one.
_Avoid_: Developer, author, employee (when the building role is meant)

**Contributor**:
A person or Group allowed to change and deploy a given Application. An Application has no owner: it belongs to the company, and what is controlled is who may contribute to it.
_Avoid_: Owner, maintainer, author

**User**:
An employee who signs in to a deployed Application and uses it.
_Avoid_: End user, customer, employee (when the using role is meant)

**Coding agent**:
An AI tool that writes Application code at a Builder's direction.
_Avoid_: AI, bot, agent (unqualified)

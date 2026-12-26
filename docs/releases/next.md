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
The retention period is 30 days by default, and a Platform administrator
can set another period for future deletions with
`vibe admin retention set <days>` (`vibe admin retention reset` puts it
back to the default); platform database step 31 adds the `retention` table
for that setting, and a change never moves a deadline already stored. Each
deletion stores the period in force when it begins. After the retention
period ends, cleanup permanently removes the own database, Application
private Storage, Secrets, Jobs and their history, Application Logs, Change
history, Versions, static files and staged pieces, permissions, and the
local hosted Git repository and its push records before releasing the
name. Platform database step 32 records the private Storage binding. Application
private Storage is bound to the installation by a portable hidden marker
in the storage root recording the installation identity and the recorded
binding identifier, so a restored copy works at new paths or inodes while
a marker from a competing binding is refused; a missing or substituted
bound root keeps the Application claimed and its name reserved until it
returns; an installation that never used private Storage expires without
a storage root. Cleanup leaves employees' own Git remotes untouched.
Backups may still contain copies made before
removal. The Operation log keeps its own retention policy.

Application private Storage belongs to the Application and uses
`ctx.app().ownStorage()` only. There is no built-in User Storage; files
shared across Applications use a Storage Resource with Grants. Old
User-scoped files remain on disk, untouched and unreachable. Upgrading,
expiry and reusing an Application name neither erase nor expose them; an
operator may remove them separately after confirming they are not needed.

Read the [upgrade and backup guidance](../../deploy/README.md#application-retention)
before upgrading.

## Deployment recovery and time limits

`vibe deploy --timeout` limits preparation only; creating the Application, publishing Source, static-file queries and uploads, and sending the Version each have their own limits. The initial static-file hash rejects a size change from the folder walk; before a file is actually uploaded, its recorded size and SHA-256 are checked without following links, and a changed file ends `project-file`. Only files about to be uploaded are checked again; an already-held digest or duplicate copy skipped by deduplication is not necessarily reopened. A load refusal keeps project positions null and reports the bundle position when one is known if mapping exceeds 10 seconds. Local `vibe check`, deploy preparation and local runs keep their existing timeout behavior.

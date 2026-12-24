# An incident page from one employee request

2026-12-24 · [The eight-step demonstration, the reference Application, and the agent trial](https://github.com/Irvingouj/vm-manager/issues/55)

**Verified.** A fresh Coding agent built and deployed `incident-desk` as
Version 1 without follow-up guidance. An independent OIDC browser opened
the deployed page. We checked the editing workflow locally and replayed
the backend on two fresh installations. The original installation was
gone before we independently exercised the write API.

We repeated the [agent-facing discovery trial](agent-facing-discovery.md)
with the real program. The entire employee request was:

> Please build and deploy a page where I can see our open IT incidents, add a note to an incident, edit the note later and see who changed it.

## What the agent had

**Verified from the setup and tool transcript.** The coordinator chose
`incident-desk` as the project name, ran `vibe new`, configured a disposable
Git author and signed the Builder in through a local OIDC provider. The
Builder's `devops` Group held a read Grant on the shared Postgres database.
The Application list was empty. The agent had the official template,
including its instructions, and the installed tool. The reference
Application, repository, acceptance checks and administrator credentials
stayed outside the workstation.

**Verified.** A fresh OpenCode 2.6.7 session used
`opencode-go/deepseek-v4.1-flash`. Its only permitted tool ran shell
commands in `/work`. A separate preflight session checked the tool list.
Each command got a fresh Linux process and network namespace, one CPU,
1,536 MiB of memory and a 180-second limit. Project and home files
persisted between calls. A relay forwarded one loopback port to the
installation. The agent could read the disposable Builder credential.
The model client ran outside the workstation.

**Verified.** The Linux tool came from `050f9256` and the installation
from `73dba973`. Their product and SDK sources matched. We used local
debug builds, Node 26.15.1, npm 11.21.3, an offline cache of template
dependencies and a local Postgres 18.6 distribution.

## What the agent did

**Verified from the 92 terminal calls and the installation.** The agent
read `AGENTS.md`, checked its identity, listed Resources and Applications,
read the bundled documentation and pulled `devops`. It installed
dependencies offline, generated an own database migration and committed
the project. `vibe deploy` created the Application, applied
`0000_cultured_justice` and sent four static files (82,996 bytes). The
administrator's Version listing showed Version 1 serving at commit
`3579f22c71ff4f259cd48e4c64bf48d2f2717f2b`, matching the Git commit the
coordinator read from the disposable project. Only the Contributor could
open it.

**Read from the saved project.** The Manifest declares only `devops` at
`read`. The handler reads open incidents as the User and stores notes
and revisions in `notes` and `note_versions` in the own database. Each
edit checks the previous revision in the update and writes the new
revision in the same transaction. The page uses its own revision records
to show who edited a note. It does not use the SDK's Change history reader.

**Verified from local test output.** The agent created a note as `teammate`
and edited it as `builder`. The response showed both authors and revisions.
Its Electron checks reported six open incidents from local test rows, a
conflict message after a concurrent edit, and no incidents or notes for
`outsider`. We reviewed the text results. We did not inspect screenshots.

## What went wrong

**Verified from the transcript.** The first `vibe check` passed, but loading
test rows failed: `setval` required permission on the notes sequence.
The agent changed the inserts to use generated ids. Files under `/tmp`
disappeared between commands. The first browser attempts failed. A
conflict check timed out waiting for a notification. The agent revised
the test and recorded the message and new revision in a later run. Its
last `vibe check` passed.

**Verified by the coordinator.** The relay required a different port from
the installation. The first setup stopped before contacting the model.
We corrected the workstation's loopback address and started with a fresh
installation. The agent's reported URL used the forwarded port. A separate
OIDC browser signed in as the Builder and opened `/` at the installation's
own address (HTTP 200). It fetched the static page without executing
JavaScript. The administrator saw zero Application operations at that
point. A coordinator `vibe check` after the session reported a closed
connection, and combined local log output exceeded the terminal's 64 KiB
limit. The cause of the connection failure remains unknown. Both tool
identities signed out, the installation refused the revoked Builder
credential, and the export and workstation were removed.

## Independent backend checks

**Verified on separate installations.** We copied the saved Manifest,
handler and schema unchanged into fresh projects, used a static placeholder
without JavaScript, pulled `devops`, generated the migration again, checked
and deployed. We ran this once with `73dba973` and repeated it with
`cc772fea`. Each run used a new Git commit and a separate OIDC browser
session as the Builder. Both runs gave the same results:

| Request | HTTP | Operation log entries | Observation |
|---|---:|---:|---|
| List incidents | 200 | 2 | Only open incidents 1 and 3, no notes |
| Add a note to incident 1 | 201 | 5 | Revision 1 |
| Edit using revision 1 | 200 | 7 | Revision 2 |
| Edit again using revision 1 | 409 | 4 | Latest version returned; edit discarded |
| Add a note to closed incident 2 | 404 | 1 | Shared read only |
| Read again | 200 | 3 | Both revisions retained with the expected bodies and author |

The administrator matched all 22 entries to the six HTTP request ids,
the Builder and Version 1. The Application returned the conflict and
closed-incident responses after allowed database operations. The same
Builder authored both revisions in each replay.

**Not verified.** These replays did not exercise the original deployed
frontend. One trial cannot establish how often another agent would
succeed. Corporate identity providers, public npm distribution, container
packaging, Windows and macOS were outside the trial.

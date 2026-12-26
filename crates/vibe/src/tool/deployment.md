Before deploying, install dependencies, run the browser build if needed
(`vibe docs frontend`) and test allowed and denied Users (`vibe docs testing`).
Check locally and review what will go live:

```sh
vibe check
git status --short
```

The load check runs the top level of `src/index.ts` without a request. Keep
Resource calls and fetches inside handlers. Resolve errors and explain warnings.
If the SDK differs, confirm the tool version before running `vibe sdk update`.
Recheck and commit the SDK archive in `.vibe/packages/` with `package.json`
and `package-lock.json`.

Commit the reviewed changes. Sign in and verify the installation with
`vibe whoami`. For an existing Application you must be a Contributor.
Get the Builder's approval: the first deploy creates the Application,
and each deploy normally changes the serving Version immediately.
The project must be the working-tree root of its own Git repository: a
project inside a larger repository is refused as `nested-project`, with
nothing built or sent. Each deploy publishes the whole Git history reachable
from the selected commit in that repository, including deleted files and
history beyond the project's current commit.
Run `vibe source-target --json` to preview the destination without a build,
Resource refresh or upload. For a plain Git repository, use
`vibe source-target --application <name> --json`. Show the Builder the
installation, User, Application, commit and the built-in Git destination.
Contributors can read hosted source. A `create-` confirmation only authorizes
creation. If someone else creates the Application first, stop and ask again.

Only after approval run `vibe deploy --allow-source-upload --confirm-source <confirmation>`.
Use the preview’s `confirmation` or `error.confirmation` from a refused
command. In MCP use `vibe_source_target` and pass both flags in `args` with
the confirmation as a separate argument. Ask again for every operation.
Keep `--allow-data-loss` approval separate.

`vibe deploy --timeout` limits preparation only: build, checks, Resource
refresh and the other work before sending. Sending has its own limits.
Creating the Application, checking its pushes, publishing Source and asking
which static files are missing each have 5 seconds to connect and 30 seconds
for the answer. Sending a Version has 5 seconds to connect and 120 seconds
for the answer, with migrations included in that answer time.

The initial hash during preparation reads at most the size recorded by the
folder walk plus one byte, so it can detect a longer file without reading
it whole, and accepts only a file whose length is exactly the recorded
size; it does not compare content with an earlier digest there. Before a
static file is actually uploaded, the deploy opens it from the project root
without following links, reads it within 30 seconds, and checks its
recorded size and SHA-256; only those verified bytes are sent, and that
upload then has 5 seconds to connect and 120 seconds to finish. If a file
disappears, becomes a link, or changes size or content after it was
checked, that upload stops with `project-file` and no Version is sent;
restore it as it was checked and run `vibe deploy` again. This check is
made only for a file about to be uploaded: a digest the installation
already holds and duplicate copies skipped by deduplication are not
necessarily reopened, so not every change in the folder is detected.

A load refusal from the installation is still reported when its
source-position mapping cannot finish within 10 seconds: project positions
are null and the bundle position (`bundle_line`/`bundle_column`) is given
when one is known. Local `vibe check`, deploy preparation and local runs keep
their own timeout behavior.

A lost reply, timeout or interruption may leave the push recorded.
Check `vibe pushes <name>` and `vibe versions <name>` before retrying. Each
invocation uses a new request id and can add another push record or Version.
A later deployment failure cannot undo a push. If the installation answers
`503 unavailable` because the hosted Git source cannot be read, check
`vibe versions <name>` and `vibe applications`; if migrations had already
committed under the recording lock, they stay applied while the previous
Version keeps serving. Retry once the installation's Git store is
restored: already applied migrations are not applied again.

`vibe deploy` sends the project as it is in its last commit, so a deploy needs everything committed: it refuses uncommitted changes and names the files; commit them (or add what is not part of the Application to `.gitignore`) and deploy again. It pulls every declared Resource again: when a shared structure changed, it updates `resources/<name>/` and builds against it (commit those files after), and it fails only if the code no longer type-checks against it. It then makes the checks of `vibe check`, and stops on any problem as the check does.

A migration that destroys data is asked about again at deploy when the Application already has a Version, because the rows are there now, even if `vibe generate --allow-data-loss` wrote it; it also counts rows you delete in a migration written by hand. Such a migration removes rows with `DELETE`, never with `TRUNCATE`, which the platform refuses. `vibe deploy --allow-data-loss` has the same rule as for `vibe generate`: tell the Builder exactly what would be lost and ask, unless the Builder has already clearly said that this data may be lost. If a migration fails in the database, nothing is changed and the Version that was serving, if any, goes on serving: read the database's error in the output.

Source approval and data loss approval are separate. A successful source
push stays available even when the subsequent deployment fails. Use
`vibe pushes <name>` to see the last 50 pushes and their signed-in Users.
`vibe clone <name> <directory>` checks out the latest hosted push in a new
directory. Add `--commit <full-sha>` to retrieve an earlier push. Install
dependencies before building a clone. To publish committed HEAD without
deploying, ask for the same approval again and run
`vibe push <name> --allow-source-upload --confirm-source <confirmation>`.

On another machine, run `vibe sign-in --domain <domain>` and `vibe whoami`
before cloning. `vibe clone` and `vibe push` use that sign-in. The clone
has no Git remote. After committing changes in the checkout, run
`vibe source-target --application <name> --json` for a fresh preview.

For integrations, `vibe pushes <name> --json` includes a hosted `git_url`
(`https://api.<domain>/v1/applications/<name>/git/<application_id>`).
Standard Git clients need API bearer authorization for discovery and every
request. `vibe sign-in` does not configure Git authentication. Never put a
credential in a Git URL, argument or configuration file. Only
`refs/heads/main` can be updated. Fetch an earlier pushed tip by its full SHA-1.

The platform verifies the pushed commit and keeps its history. This
does not establish how the submitted bundle was built.

## Debugging, and going back

Run `vibe drift <name>` to compare the serving Version's shared databases
with the latest successful pulls, including pulls during deployment. A
Contributor needs a current Grant for details. Removed or retyped tables
and columns are breaking. If the build's structure was never saved, the
report cannot tell which objects changed. Drift does not stop serving.

To debug, read `vibe logs <name>`: one entry for each request the code handled, with the User, the Version, what the code printed for it (also while the script was loading) and any error it did not catch, with its stack. Every response carries `x-vm-request-id`; `vibe logs <name> --request <id>` shows that request's entry alone. `vibe logs <name> --after <next>`, with the `next` of the last run, reads only what came since. `vibe logs <name> --follow` prints entries as they come and does not end by itself: run it only where it can be stopped, never as a step that must finish.

`vibe go-back <name>` is the quick way out of a bad deploy: the Version before it serves again at once, and nothing is asked. It does not undo migrations: the own database keeps what they made, the older code runs against it, and `migrations/` keeps them, since the next deploy must still carry every deployed migration. `vibe versions <name>` shows which Version serves.

## Telling the Builder who can see the Application

A deployed Application is visible to its Contributors only until it is shared. Its Contributors (at first, whoever deployed it first) open it, deploy it and decide who else sees it. `vibe share <name>` shares it with people (`--user <id>`, or `--email <address>`, also for someone who has not signed in here yet: they open it from their first sign-in with that address, when the identity provider vouches for it), Groups (`--group <Group>` for the directory's, `--platform-group <Group>` for the platform's own) or everyone who can sign in; `vibe unshare <name>` takes that back; `vibe contributors add <name>` makes someone a Contributor; `vibe show <name>` shows both lists.

After a deploy or a share, tell the Builder who can see the Application from the tool's own output (the deploy's or the share's, which names each person, Group or everyone who can see it now), never from your own guess; if the tool did not say, tell the Builder you do not know yet rather than assume their team can see it. Share only with whom the Builder asked for, by the ids, addresses or Groups they gave. Sharing with everyone lets every person who can sign in to the installation open it: ask the Builder before you run `vibe share <name> --everyone`, even when the data is not sensitive, and run it only once they say so.

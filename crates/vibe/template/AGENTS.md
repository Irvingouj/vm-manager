# Instructions for the coding agent{{browser-build}}

This folder is one TypeScript web Application. Explain choices and risks to the Builder in plain words. Before building a new Application, check `vibe applications` for an existing match.

## Offline reference

Run `vibe docs` for versions and topics, or `vibe docs --search <text>` to search examples. Add `--json` for structured output.

{{docs}}
## How to work

If connected through `vibe mcp`, use the corresponding Builder tools. For example, call `vibe_request` with `{"args":["/","--as","builder"]}`. Omit `--json`, use inline request data and read refusals in the text result. The same approval rules apply.

| Stage | Commands |
|---|---|
| Prepare | `vibe capabilities --json`, `vibe resources`, `vibe pull <name>`, `vibe generate` |
| Verify | `vibe request <path> --as <user>`, `vibe dev`, `vibe check` |
| Publish with approval | `vibe deploy`, `vibe versions <name>` |
| Investigate | `vibe logs <name>`, `vibe go-back <name>` only with approval |

## Access and refusals

Check `vibe whoami`. Follow the tool's `vibe sign-in` instructions and let the Builder answer in the browser. On `sign-in-not-finished`, ask them to finish and try again. Never ask for passwords, tokens or keys.

Before planning uploads, run `vibe capabilities --json`. Check `installation.status` even on exit 0. `private_storage` describes private file support on that installation; `storage` counts as available when a shared Storage Resource is registered. For shared uploads, look for `your_access: "write"` on the intended Resource. Local simulation and the bundled SDK cannot establish remote access. Treat unknown limits as unknown. See `vibe docs storage`.

Find data with `vibe resources`. If `vibe pull <name>` is refused, stop and tell the Builder what Grant is needed, why and whom to ask. Never invent tables, mock data, copy restricted rows or silently drop the feature.

When `vibe pull` reports hidden tables, code using them won't type-check. Nothing in the project is wrong: ask the Builder to ask the Resource's contact about login privileges.

Keep `manifest.ts` a plain literal. Each shared operation needs both a declaration and the User's Grant. Choose read unless writes are necessary. A structure Grant exposes tables, not rows.

- `not-declared` or `declared-lower`: review the Manifest. For `no-grant`, explain the refusal to the User and tell the Builder which Grant is missing. Never bypass it.
- `grants-unknown` or `log-unavailable`: nothing to fix in code; ask the User to try again shortly.
- `application-disabled`: nothing to fix in code. Tell the Builder to ask IT; only a Platform administrator can enable it.
- A database Resource with a missing or wrong installation key fails `unavailable`. Nothing to fix here; contact a Platform administrator.

## Server code and data

`src/index.ts` exports `defineApp(manifest, { fetch })`. Server code runs in a Workers-style runtime, not a browser. What does not type-check against SDK globals is not there. Never add DOM types, Node APIs or casts to bypass this.

Use `ctx.user().id` and `ctx.user().groups` for the signed-in User. Query shared tables with Drizzle through `ctx.user().db(name)`. Use `ctx.user().ownDb()` or `ctx.app().ownDb()` for Application data. Enforce access in handlers.

Private files: Application private Storage uses `ctx.app().ownStorage()` only; there is no built-in User Storage. It needs no Grant, and because its Users share it, check access in your handlers. Old User-scoped files remain on disk untouched and unreachable. Files shared across Applications use a Storage Resource: declare `kind: "storage"`, run `vibe pull` and use `ctx.user().storage(name)` with Grants. Local shared files go in `.vibe/local/storage/<name>/`.

Separate key segments with `/`; no leading `/` or `..`. `get` and `head` return `null` for a missing file. Download a stream with `new Response(file.body)` and upload with `put(key, request.body)` (5 GiB maximum). Use `text()`, `json()` or `arrayBuffer()` only for small files. Use `files.serve(request, key)` for Range requests and `get(key, { range })` for partial reads.

Serve pages, scripts, styles and images from `static.directory` in `manifest.ts` (e.g. `public`). After sign-in and sharing checks, files win over code (`/` serves `index.html`); missing paths reach `fetch`. With `notFound: "single-page-application"`, missing navigations get `index.html` but `/api/...` still reaches `fetch`. Dot names except `.well-known` are skipped. Limits: 25 MiB per file, 2,000 files and 100 MiB per Version. Use `crossorigin="use-credentials"` on `<link rel="manifest">`. Check the file count from `vibe deploy`.

Outbound `fetch` needs https and a host listed by a Platform administrator (`vibe outbound`; locally `outbound.hosts` in `vibe.dev.json`). Report a `host-not-listed` PlatformError to the Builder; never work around it. Use bound Secrets, never embedded credentials.

`vibe limits` shows request time, CPU, memory, response size and call and statement limits. Check `detail.limit` on a `limit` error, `x-vm-limit` on a 500 and `limits` in the logs. Await effects before returning.

An Application counts all its requests together: at most 128 file bodies open and 64 outbound calls at once. Read bodies to the end or `cancel()` them. There are 64 concurrent database and Storage operations. Excess calls can wait about 5 seconds then fail `unavailable`. Pending arguments and statement results each have a 64 MiB budget. At most half the platform's requests at once can serve one Application.

## Verify before publishing

After editing `src/db/schema.ts`, run `vibe generate`, review the SQL and commit the generated files together. Never alter deployed migrations. In a manual migration use `DELETE`, never `TRUNCATE`.

**Stop before destructive changes.** Explain exactly what will be lost and ask for confirmation unless the Builder has already clearly said that this data may be lost. Never add `--allow-data-loss` on your own. Deploy checks for data loss again.

Test each Resource route with `vibe request <path> --as builder` and `--as outsider`. `vibe pull` copies the Builder's Grant into `vibe.dev.json`; outsider has none. Check printed messages and operation outcomes for both success and clear denial. Check `vibe local operation-log` and `vibe local change-history`.

Local stand-ins start empty with the real structure. Keep test SQL in `test-rows/<name>.sql` and `test-rows/own-database.sql`. Local databases may be lost after a machine crash. `vibe local reset` recreates them from test rows and clears private files; confirm before resetting.

`vibe dev` serves the Builder's browser at `http://<name>.localhost:7480/` and answers `vibe request` while running. Stop with Ctrl+C.

Run `vibe check`, fix errors, explain warnings and commit everything needed. Confirm the tool version before `vibe sdk update`. **Ask the Builder before `vibe deploy`**: it publishes the commit immediately.

Before each `vibe deploy` or `vibe push`, run `vibe source-target --json` (add `--application <name>` for a plain Git repository). Show the Builder the installation, User, Application, commit and the built-in Git destination. Ask for approval to upload the entire reachable Git history of the project's own repository (the project must be its working-tree root; a project inside a larger repository is refused), including deleted files and history beyond the project's current commit. All Contributors can read hosted source; built-in Git is the only destination and employees' own Git remotes are outside the platform. Only after approval pass both `--allow-source-upload --confirm-source <confirmation>` for this invocation. A `create-` confirmation authorizes creation only. Ask separately for `--allow-data-loss`. A push can survive a failed deployment. After a lost reply, check `vibe pushes <name>`, the hosted Git ref and `vibe versions <name>` before asking again. A new command may record another push.

## Visibility and recovery

A new Application is visible to Contributors only until shared. Confirm recipients before `vibe share <name>`; always ask the Builder before sharing with everyone. `vibe unshare <name>` revokes sharing. `vibe contributors add <name>` grants deployment and sharing rights; get explicit approval.

After a deploy or share, tell the Builder who can see the Application from the tool's own output. Check `vibe show <name>` rather than guessing.

To debug, read `vibe logs <name>`. Pass `x-vm-request-id` to `--request`, or the last `next` to `--after`. `--follow` does not end by itself.

Check `vibe versions <name>` and get approval before `vibe go-back <name>`. It serves older code immediately but does not undo migrations. Keep all deployed migrations in `migrations/`.

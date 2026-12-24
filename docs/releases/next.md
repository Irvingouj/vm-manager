# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Offline Builder reference

Run `vibe docs` for the index, `vibe docs --search migration` to search the full text or `vibe docs storage` for a worked example. Add `--json` for a Coding agent. The reference ships with the tool and warns if the installed SDK differs. Use `--project <directory>` to check another project. Both starters now include a shorter `AGENTS.md` with the topic index. Existing projects can use the command without regenerating any files.

## Private files

Use `const files = ctx.user().ownStorage()` for files private to the current User in this Application. For files shared across its Users, choose `ctx.app().ownStorage()` and check access in Application code. Neither needs a Manifest Resource, pull or Grant. Shared Storage still uses `ctx.user().storage(name)` and its Grants.

Stream an upload with `await files.put("docs/report", request.body)`. For a download, `return files.serve(request, "docs/report")` handles ranges and conditional requests. `await files.delete("docs/report")` removes that key only in the selected scope. Files survive Version changes and restarts. `vibe local reset` clears the project's local copies.

On an installation, provide a writable `--storage-root`. The 5 GiB limit is per file; all scopes share filesystem space and quotas. If the root is unavailable, private file calls fail with `unavailable`. Back up and restore the entire root, including hidden directories and extended attributes, with the databases and installation key. The root-level `.vibe-staging/` contains persistent private files; do not clear it.

## Vite and TypeScript starter

Use `vibe new hello --template vite` with the new tool to start a browser project with a locked npm install, a lazy module and a Web Worker. The default starter needs no frontend build. For Vite, run `npm ci`, `npm test` and `npm run build` before `vibe check`. Existing projects need no change.

## Develop the browser and server together

After `npm ci`, run `vibe dev --vite` in a trusted Vite starter project. Open the printed Application address and choose a test User. Vite updates the page as you edit `browser/`; `/api/hello` still runs locally as that User. Ctrl+C stops both. Plain `vibe dev` still serves built files.

Browser modules and module workers can now import installed npm libraries by name, including with literal `import()` calls. Use public JavaScript entries of direct registry `dependencies`. Commit both npm manifests, run `npm ci` and restart `vibe dev --vite` after dependency changes. Live development serves generated modules on the Application origin without exposing `node_modules`.

## Build static files from a commit

`vibe deploy --build-static` builds the Vite starter on the Builder's machine from committed sources and the lockfile. It reports the source commit and a SHA-256 of the generated file inventory. Ordinary deployments still send the declared directory as it stands.

## The guide at the next release (`docs/getting-started.md`)

Insert before “Updating an existing project”. In the local run instructions, clarify that the tool automatically rebuilds server code only.

### If the page needs browser packages

Use this alternative **instead of** the commands above. The default page needs no frontend build. For Vite, use Node.js 22.12 or later on the Node 22 or 24 LTS line:

```sh
vibe new hello --template vite
cd hello
npm ci
npm test
npm run build
vibe check
```

On a fresh checkout, start at `npm ci`. `npm test` checks `browser/` with browser types and `src/` with the SDK's server types. The page gets the current User's id from `/api/hello` and shows when a lazy module loads and a Web Worker replies.

For live edits, run `vibe dev --vite` after `npm ci`. This runs the installed frontend tools as your local account. Use trusted projects only. Choose a test User at the printed address. Vite applies accepted updates in place and can reload the page for other edits. No `public/` is needed or generated. Stop with Ctrl+C.

After browser changes, repeat `npm test` and `npm run build` before plain `vibe dev` or `vibe check`. Vite replaces `public/` on each build. For ordinary `vibe deploy`, commit the sources, `package-lock.json`, `.vibe/packages/` and the built `public/` together.

### Deploy without committing generated browser files

For the Vite starter, add `/public/` to `.gitignore`. If already tracked, run `git rm -r --cached public` to stop tracking the output while keeping your local copy. Commit that change with the sources, root `package.json`, `package-lock.json` and `.vibe/packages/` SDK archive. Check `git status --short` is empty.

Run `vibe deploy --build-static --json` on every deployment of this layout. The tool copies only the root package and lock files, SDK archives and non-hidden `browser/` sources from the selected commit into a fresh folder. It runs `npm ci --ignore-scripts --no-audit --no-fund` and `npm run build`, then checks and sends the new `public/` alongside the normal server bundle. Your local `public/` is neither read nor replaced. Failed builds stop before migrations. Keep `git_commit` and `static.sha256` from the deploy result. Going back uses the Version's original files without a build.

Only do this with trusted source, dependencies and tools. Use a Builder account or disposable runner without sensitive host access. The build gets a fresh home and cache, no inherited sign-in, npm credentials or Resource bindings, and no project `.npmrc`. It may need registry network access. Like other local commands it can deliberately read files accessible to that account or use its network. The installation never runs npm.

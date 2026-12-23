# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Vite and TypeScript starter

Use `vibe new hello --template vite` with the new tool to start a browser project with a locked npm install, a lazy module and a Web Worker. The default starter needs no frontend build. For Vite, run `npm ci`, `npm test` and `npm run build` before `vibe check`. Commit the generated `public/` files with the source before deploying. Existing projects need no change.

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

After browser changes, repeat `npm test` and `npm run build` before `vibe dev` or `vibe check`. Vite replaces `public/` on each build. Commit the sources, `package-lock.json`, `.vibe/packages/` and the built `public/` together before `vibe deploy`. The tool does not run Vite.

# {{name}}: Vite and TypeScript

Use Node.js 22.12 or later on the Node 22 or 24 LTS line, npm, Git and `vibe`.
From the project root on a fresh checkout, run:

```sh
npm ci
npm test
vibe dev --vite
```

Open the address `vibe dev` prints and choose a test User. The page calls
`GET /api/hello` for your greeting. “Module ready” means the separate script
loaded; “Worker ready” means the Web Worker replied. Stop with Ctrl+C.

Use `--vite` only in a trusted project: the installed frontend tools run
as your local account. Edit `browser/` and watch the page update at the
same address. Vite can reload the page when a module does not accept a hot
update. No build or `public/` is needed. Keep API routes under `/api/`.
The live server uses the starter's browser files, not a custom Vite config,
`.env` files or arbitrary filesystem imports. Use relative imports within
`browser/` and simple file names (letters, digits, `_`, `-` and `.`).

For a browser library, stop the server and run, for example,
`npm install --save-exact nanoid@5.1.5`. Commit `package.json` and
`package-lock.json` together. After a dependency change, run `npm ci`
and restart `vibe dev --vite`. It never installs packages for you.
In a browser module or module worker you can now use
`import { nanoid } from "nanoid"` or `await import("nanoid/non-secure")`.
Use direct `dependencies` from the npm registry and their public JavaScript
entries (subpaths must be in `exports`). Do not link to `node_modules`
or import package files by path. For other Vite features, preview the
production build with plain `vibe dev`.

Vite follows `import("./message")` and
`new Worker(new URL("./worker.ts", import.meta.url), …)` to build separate
files on the Application's own origin. Keep the SDK and data access in
`src/`. The runtime restrictions in the agent instructions apply to that
server code. `npm test` checks it with `tsconfig.json` (no browser globals)
and checks the page separately with `browser/tsconfig.json` (DOM).

After browser changes, repeat `npm test` and `npm run build` before
plain `vibe dev` or `vibe check`. The build replaces `public/` completely.
Keep original assets in `browser/`, never in `public/`.

Run `vibe check`. Commit the sources, `package.json`, `package-lock.json`
and the SDK archive in `.vibe/packages/`. Choose one workflow:

- For `vibe deploy`, also commit all of `public/` (including removed assets).
- For `vibe deploy --build-static`, add `/public/` to `.gitignore`. If you
  previously committed output, run `git rm -r --cached public`. Commit those
  changes. Check `git status --short` is empty. Always use the flag: it
  rebuilds `public/` in a fresh folder from the commit's package and lock
  files, SDK archive and non-hidden `browser/` sources. Nothing generated
  is written back. Save `git_commit` and `static.sha256` from `--json`.

Use the flag only for trusted code on a Builder machine. The tool runs
`npm ci --ignore-scripts --no-audit --no-fund` and `npm run build` with
a fresh home and cache, without inherited credentials or Resource bindings.
It needs registry access. This is not a sandbox: scripts can access files
and networks available to the local account.

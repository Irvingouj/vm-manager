# {{name}}: Vite and TypeScript

Use Node.js 22.12 or later on the Node 22 or 24 LTS line, npm, Git and `vibe`.
From the project root on a fresh checkout, run:

```sh
npm ci
npm test
npm run build
vibe dev
```

Open the address `vibe dev` prints and choose a test User. The page calls
`GET /api/hello` for your greeting. “Module ready” means the separate script
loaded; “Worker ready” means the Web Worker replied. Stop with Ctrl+C.

Edit `browser/` for the page. Vite follows `import("./message")` and
`new Worker(new URL("./worker.ts", import.meta.url), …)` to build separate
files on the Application's own origin. Keep the SDK and data access in
`src/`. The runtime restrictions in the agent instructions apply to that
server code. `npm test` checks it with `tsconfig.json` (no browser globals)
and checks the page separately with `browser/tsconfig.json` (DOM).

After browser changes, repeat `npm test` and `npm run build` before
`vibe dev` or `vibe check`. The build replaces `public/` completely.
Keep original assets in `browser/`, never in `public/`. The tool serves
the built files as they are; it does not run Vite.

Run `vibe check`, then commit the sources, `package.json`, `package-lock.json`,
the SDK archive in `.vibe/packages/` and all of `public/` (including removed
assets). Run `vibe deploy` from the clean checkout.

Use Node.js 22.12 or later on the Node 22 or 24 LTS line, npm, Git and
`vibe`. Run one example in a directory where the project name is free.

## Plain HTML, no build

```sh
vibe new hello
cd hello
npm install
vibe request / --as outsider
vibe dev
```

Edit the HTML response in `src/index.ts`. Escape User data before inserting
it in HTML. Open the address printed by `vibe dev` and choose a test User.
Stop with Ctrl+C. To serve files instead, add `static: { directory: "public" }`
to the Manifest and create `public/index.html`.

## Vite and TypeScript

```sh
vibe new portal --template vite
cd portal
npm ci
npm test
vibe dev --vite
```

Use live development only for trusted projects: installed tools run as your
local account. Edit `browser/`; keep SDK access in `src/` behind `/api/`.
Stop with Ctrl+C, then verify the production build:

```sh
npm test
npm run build
vibe check
vibe dev
```

The build replaces `public/`. Keep sources in `browser/`. Commit the entire
output for regular deployment, or ignore it and use `vibe deploy --build-static`
with trusted committed sources and registry access. See the generated README
for lockfile and build instructions, then `vibe docs deployment`.

## Routing

- Static files: pages, scripts, styles and images are files in the folder `static.directory` names in `manifest.ts` (`static: { directory: "public" }`), not strings in code. They are served at their paths (`/` is `index.html`, `/docs/` is `docs/index.html`) after sign-in and sharing, and no code runs for them; a path with no file reaches `fetch`. `notFound: "single-page-application"` answers a browser's navigation to a path with no file with `index.html`, and still sends `/api/...` calls to `fetch`. Names that begin with `.` are not sent (`.well-known` is); a file is at most 25 MiB, a Version has at most 2,000 files and 100 MiB; `vibe check` reports a link, a pipe or a name that is not text. The code cannot serve a static file itself and cannot make a path win over a file. A page's `<link rel="manifest">` needs `crossorigin="use-credentials"`, because every file is behind sign-in. `vibe deploy` says how many files it sent; `vibe request` and `vibe dev` serve the folder as it is on disk, with no rebuild.

The code does not run in a browser: there is no `window`, `document`, `localStorage`, `WebSocket` or `XMLHttpRequest`, and the project is type-checked against what the platform serves (`"types": ["@vm/sdk/globals"]` in `tsconfig.json`), so what does not type-check is not there; never add `DOM` to `lib` to make it pass. A standard member the types lack (a method of `console`, `performance` or `crypto.subtle`, say) is not served yet: do not cast around it or declare it yourself, and tell the Builder what the code needed it for.

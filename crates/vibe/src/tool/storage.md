## Check the installation first

Run `vibe capabilities` anywhere. For automation, use `vibe capabilities --json`
and check `schema` (currently `1`) and `installation.status` even on exit 0.
The tool reads the same list as `vibe resources` using your existing sign-in.
It never reads file contents or tries a write.

- `sdk` describes the SDK bundled with `tool_version`. Run `vibe docs` in the project to compare its installed SDK. `local` describes simulation with test Users and stand-ins.
- `installation.status` is `available` when discovery succeeded. For `refused`, check `vibe whoami` and sign in if needed. For `unknown`, check connectivity and retry. Either way, `resources: null` means the tool could not obtain a list. An empty array means it obtained a list with no registrations.
- `installation.private_storage` says whether the installation has a storage root. `installation.storage` and `installation.postgres` say whether any shared Resource of that kind is registered. `unavailable` means the corresponding configuration is absent. These checks do not test backend health.
- For shared uploads, find the Resource in `resources` and check `your_access`. A `refused` entry means no Grant; an `available` entry can still be read-only. `vibe resources` shows whom to ask. The Application needs a write declaration and each uploading User needs a write Grant.
- Compare `installation.version` with `tool_version` using `matches_tool`. A difference alone cannot tell you which operations work. `file_bytes` limits one file and `request_body_bytes` limits the entire Application request, including multipart overhead. Older installations may omit metadata: unknown version, comparison and byte limits are `null`, and missing private Storage information is `unknown`. Keep local limits separate.

## Application private files

Start with the starter's `defineApp` and installed dependencies. Replace
its `fetch` handler with this example. The files belong to this
Application and are shared across its Users, so check access in your
handlers:

```ts
async fetch(request, ctx) {
  const files = ctx.app().ownStorage();
  const key = "docs/report";
  if (request.method === "PUT" && request.body) {
    await files.put(key, request.body);
    return new Response(null, { status: 204 });
  }
  if (request.method === "GET" || request.method === "HEAD") {
    return files.serve(request, key);
  }
  return new Response(null, { status: 405 });
}
```

## Choosing a scope

- Application private Storage uses `ctx.app().ownStorage()` only. There is no built-in User Storage and no per-User own storage; check access in your handlers because every User of the Application reaches the same files. It needs no Manifest Resource, pull or Grant and gives no access to another Application. Old User-scoped files remain on disk untouched and unreachable.
- Files shared across Applications use a Storage Resource with Grants: a Resource with `kind: "storage"` in `manifest.ts`, pulled with `vibe pull` like a database. Use `ctx.user().storage("<name>")` with the User's Grants. In local runs, put shared test files in `.vibe/local/storage/<name>/`.

For example, declare `resources: { media: { kind: "storage", access: "read" } }`,
run `vibe pull media` with a Grant, then read with `ctx.user().storage("media")`.
Writes need both a write declaration and a write Grant. Test both outcomes
with `vibe docs testing`.

## Streams and ranges

- On every Storage handle, `get` and `head` answer `null` when there is no file. A file is named by a key — `/` between folders, no `..`, no leading `/` — and a file's body is a stream: `file.body`, or `await file.text()` / `json()` / `arrayBuffer()` for a small one. A download is `new Response(file.body)`; an upload is `put(key, request.body)`. A browser's `<audio>` or `<video>` plays a file only from a server that answers its `Range` request with `206`: return `files.serve(request, key)` (a `GET` or `HEAD`, with `Range`, `If-None-Match`, `If-Modified-Since` and the like, the headers a player needs, `404` and `416`; `init.headers` adds headers such as `cache-control`), never `new Response(file.body)` for that. Part of a file is `get(key, { range: { offset, length } })` (or `{ suffix }`); every file has `etag` and `httpEtag`, and `get(key, { onlyIf: { etagMatches } })` may answer an `UnservedFile` (`"body" in file` is false) when the condition does not hold; a range past the end rejects with a `PlatformError` of `range-not-satisfiable`. A file is at most 5 GiB. Use `await files.delete(key)` to remove just that file. Deploying or going back keeps private files. `vibe local reset` clears the Application private files locally.

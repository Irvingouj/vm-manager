# Getting started

This page takes you from nothing to an Application open in your browser. It uses the files of the release `v0.1.11` only. Read the [release's notes](releases/v0.1.11.md) first: this release is not for untrusted Applications or real company data.

There are two people in this page. They can be the same person.

- The **administrator** installs the platform on a server and connects it to the company's sign-in (OIDC).
- The **Builder** installs the tool `vibe` on their own computer, makes an Application, tries it there, deploys it and shares it.

Every command below uses the domain `vibe.example.com`. Put your own domain in its place.

## What you need

For the installation:

- a Linux server with Docker Engine 25.0 or later and its Compose plugin 2.24.1 or later, on `x86-64` (the image is for `linux/amd64` only). That minimum is read from Docker's notes and was not tried; [`deploy/README.md`](../deploy/README.md) names the versions the install tests ran with;
- a domain whose names all reach the server: a DNS record for `*.vibe.example.com`. Applications are at `<name>.vibe.example.com`;
- a certificate for `*.vibe.example.com` and its private key, in PEM;
- an OIDC identity provider at which you can register a client.

For the Builder's computer:

- Linux on `x86-64` with glibc 2.35 or later (Ubuntu 22.04, Debian 12 and later), or macOS on Apple silicon;
- Node.js 22 or later, with `npm`;
- For deployment, pushes and clones: Git 2.45 or later with `--no-lazy-fetch` support, plus `/usr/bin/prlimit` (util-linux) on Linux.

## 1. Install the platform

On the server, make a folder and download the release's files into it:

```sh
mkdir -p /opt/vibe/certs /opt/vibe/ca
cd /opt/vibe
curl -fLO https://github.com/Irvingouj/vm-manager/releases/download/v0.1.11/compose.yaml
curl -fLO https://github.com/Irvingouj/vm-manager/releases/download/v0.1.11/env.example
curl -fLO https://github.com/Irvingouj/vm-manager/releases/download/v0.1.11/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
```

The last command checks the files you downloaded. Each line must end with `OK`.

Make the file of values, `.env`, from `env.example`. Three values are required: the domain, the installation's key and the password of the bundled Postgres.

```sh
cp env.example .env
chmod 600 .env
sed -i "s|^VIBE_DOMAIN=.*|VIBE_DOMAIN=vibe.example.com|" .env
sed -i "s|^VIBE_SECRET_KEY=.*|VIBE_SECRET_KEY=$(openssl rand -base64 32)|" .env
sed -i "s|^POSTGRES_PASSWORD=.*|POSTGRES_PASSWORD=$(openssl rand -hex 24)|" .env
```

Without the domain or the key, `docker compose` refuses to start and names the value. Without the password, the bundled Postgres does not start and `docker compose logs postgres` names `POSTGRES_PASSWORD`: set it and run `docker compose up -d` again. Keep `.env` as long as you keep the data. As downloaded, the installation answers on `127.0.0.1` only. To let other machines in, add `VIBE_BIND=0.0.0.0`:

```sh
echo "VIBE_BIND=0.0.0.0" >> .env
```

The examples use HTTPS port 443. To use 8443, add `VIBE_HTTPS_PORT=8443` to `.env` and pass `--port 8443` to both `vibe admin connect-oidc` and `vibe sign-in`. Add `:8443` after the hostname in every installation URL below, including both `curl` checks (`https://api.vibe.example.com:8443/v1/installation`), the OIDC redirect (`https://auth.vibe.example.com:8443/callback`), the Application and the Dashboard.

Put the certificate in `certs/`. The proxy runs as the user `65532`, so give the key to that user:

```sh
cp /path/to/fullchain.pem certs/fullchain.pem
cp /path/to/privkey.pem certs/privkey.pem
chmod 644 certs/fullchain.pem
sudo chown 65532 certs/privkey.pem
sudo chmod 600 certs/privkey.pem
```

The bundled proxy ends TLS with this certificate. The program can instead serve TLS itself, with no proxy, from the same two files: see "The program serves TLS itself" in [`deploy/README.md`](../deploy/README.md) (it needs the release's `compose.own-tls.yaml` too).

Start it, and check that it answers:

```sh
docker compose up -d
docker compose ps
curl https://api.vibe.example.com/v1/installation
```

The answer says `"sign_in":"none"`: no sign-in is connected yet.

The install document, [`deploy/README.md`](../deploy/README.md), says more about each step: another port, your own reverse proxy, your own Postgres, your company's own certificate authority, upgrading, and what to do when something fails.

## 2. Register the platform at your identity provider

At your identity provider, register an OpenID Connect client for the platform, with a client secret and the authorization code flow:

- the redirect address is `https://auth.vibe.example.com/callback`;
- the scopes are `openid profile email offline_access`. The provider must allow `offline_access` for this client and for every person who signs in;
- the ID token holds the person's Groups in the claim `groups`;
- the ID token is signed with `RS256` or `ES256`.

Note the issuer, the client id and the client secret. Choose who the first Platform administrators are: people by their email address or user id, or a Group.

Then, on the server, print the setup credential. It is shown once, and it is good for 24 hours:

```sh
docker compose exec vibe vibe setup
```

## 3. Install the tool

On each computer that uses the tool: the administrator's for the next step, and each Builder's.

On Linux (`x86-64`):

```sh
curl -fLO https://github.com/Irvingouj/vm-manager/releases/download/v0.1.11/vibe-0.1.11-x86_64-unknown-linux-gnu.tar.gz
curl -fLO https://github.com/Irvingouj/vm-manager/releases/download/v0.1.11/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
tar -xzf vibe-0.1.11-x86_64-unknown-linux-gnu.tar.gz
mkdir -p ~/.local/bin
cp vibe-0.1.11-x86_64-unknown-linux-gnu/vibe ~/.local/bin/vibe
```

On macOS (Apple silicon):

```sh
curl -fLO https://github.com/Irvingouj/vm-manager/releases/download/v0.1.11/vibe-0.1.11-aarch64-apple-darwin.tar.gz
curl -fLO https://github.com/Irvingouj/vm-manager/releases/download/v0.1.11/SHA256SUMS
shasum -a 256 --check --ignore-missing SHA256SUMS
tar -xzf vibe-0.1.11-aarch64-apple-darwin.tar.gz
mkdir -p ~/.local/bin
cp vibe-0.1.11-aarch64-apple-darwin/vibe ~/.local/bin/vibe
```

The macOS program is not signed by a developer and not notarised by Apple. Downloaded with `curl`, as above, it runs. If you downloaded the archive with a browser, macOS holds the program back. Remove its quarantine mark:

```sh
xattr -d com.apple.quarantine ~/.local/bin/vibe
```

`~/.local/bin` must be on your `PATH`. If it is not, add this line to your shell's start file (`~/.bashrc` or `~/.zshrc`) and open a new terminal:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

Check it:

```sh
vibe --version
```

The first line says `vibe 0.1.11`. Each archive also holds `THIRD-PARTY-LICENSES`: the licences of what the program is built from.

## 4. Connect OIDC

The administrator connects the identity provider with the tool, from any computer that reaches the installation over HTTPS. The two `read` lines ask for the setup credential and the client secret without showing them:

```sh
read -rs VIBE_SETUP_CREDENTIAL && export VIBE_SETUP_CREDENTIAL
read -rs VIBE_OIDC_CLIENT_SECRET && export VIBE_OIDC_CLIENT_SECRET
vibe admin connect-oidc --domain vibe.example.com \
    --issuer https://idp.example.com \
    --client-id vibe \
    --administrator-email you@example.com
```

`--administrator-email` names you as the first Platform administrator (`--administrator-user <id>` and `--administrator-group <Group>` name a person by id or a Group of the identity provider, `--administrator-platform-group <Group>` a Group of the platform; each may be given several times). Those named are the administrators' list: an address nobody has signed in with yet is kept until its person signs in with it (when the identity provider vouches for it). `vibe admin administrators` shows and changes the list later.

Now `curl https://api.vibe.example.com/v1/installation` says `"sign_in":"oidc"`.

### When the ID token does not carry a person's Groups

Microsoft Entra ID leaves the Groups out of the token of a person in more than 200 of them, and Google never puts them in. The platform can then ask the company's directory for them, at each sign-in and renewal. Add one of these to the `connect-oidc` command above:

- **Microsoft Entra ID**: `--directory entra`. The platform asks Microsoft Graph with the person's own access token (`/me/transitiveMemberOf`), so it holds no key of its own; the tool adds the scope `User.Read` to the connection. Without `--directory-ask always`, only the people whose token says their Groups are elsewhere are asked. A Group is named by its object id; its name shows when Graph gives it, which may need a permission your Entra administrator consents to (which one was not checked).
- **Google Workspace**: `--directory google --google-key-file key.json`, with the JSON key of a service account that may read Groups through the Admin SDK's Directory API (scope `https://www.googleapis.com/auth/admin.directory.group.readonly`). With domain-wide delegation, `--google-subject admin@example.com` names the administrator the key acts as. The tool reads the file and sends it once; the platform keeps it sealed and never shows it. A Group is named by its id; memberships through nested Groups are not counted, and Google says a change can take up to 24 hours to show.

The directory is then part of every sign-in. When it does not answer (it cannot be reached, it is late, it answers `5xx` or `429`, or its answer cannot be read), nobody can sign in: the sign-in ends on the platform's page, `502`, saying that the company's directory did not answer, and a session or tool credential due for renewal is answered `503` with `Retry-After` until it answers again. When it refuses (the platform is not allowed to ask), people sign in all the same, with no Groups from the directory, and the installation's page on the Dashboard says what the directory answered.

These steps follow the vendors' documentation; they were not run against a real tenant. Once a member of a Group has signed in (or been renewed), `vibe admin directory-groups --query <name>` (or the Dashboard's Groups page) finds that Group's id by its name, to name it in a Grant; a Group nobody who signed in is in is not listed. The installation's page on the Dashboard counts how each person's Groups were read.

## 5. Sign in

The Builder signs the tool in. It opens the browser at the company's sign-in, and comes back signed in:

```sh
vibe sign-in --domain vibe.example.com
vibe whoami
```

On a computer without a browser, add `--no-browser`: the tool shows an address to open on another device.

### Connect a Coding agent through MCP

For an agent that supports MCP over standard input and output, set its server command to `vibe` and its arguments to `["mcp"]`. Start it as the same user, in a trusted project. It uses the tool's current sign-in. Leave credentials out of the agent configuration. Complete a manual browser sign-in in your terminal first.

The agent can list Builder commands as tools. For example, call `vibe_resources` without arguments or `vibe_request` with `{"args":["/","--as","builder"]}`. Give each argument its own string and omit `--json`. Read the command's JSON in the text result, including the reason and next step when `isError` is true.

As a Contributor, call `vibe_drift` with `{"args":["my-app"]}` to compare the serving Version of `my-app` with the latest pulls. A current Grant is required to see change details. Administrator commands are unavailable through MCP.

Use inline `--data` for requests and take snapshots of logs. A `vibe_dev` call returns the listening event; disconnect to stop that local run. Wait for each call before starting the next. If generation or deployment stops for data loss, show the Builder exactly what would be lost and obtain explicit agreement for that operation before passing `--allow-data-loss`.

## 6. Make a project

Make a project from the template, install its packages, and check it:

```sh
vibe new hello
cd hello
npm install
vibe check
```

`hello` is the Application's name. It becomes its address: `https://hello.vibe.example.com/`. The project's `AGENTS.md` tells you and your coding agent how to work in it.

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

For this layout, add `--build-static --json` to the approved deployment command in [Deploy it](#8-deploy-it) every time. The tool copies only the root package and lock files, SDK archives and non-hidden `browser/` sources from the selected commit into a fresh folder. It runs `npm ci --ignore-scripts --no-audit --no-fund` and `npm run build`, then checks and sends the new `public/` alongside the normal server bundle. Your local `public/` is neither read nor replaced. Failed builds stop before migrations. Keep `git_commit` and `static.sha256` from the deploy result. Going back uses the Version's original files without a build.

Only do this with trusted source, dependencies and tools. Use a Builder account or disposable runner without sensitive host access. The build gets a fresh home and cache, no inherited sign-in, npm credentials or Resource bindings, and no project `.npmrc`. It may need registry network access. Like other local commands it can deliberately read files accessible to that account or use its network. The installation never runs npm.

### Updating an existing project

With a tool that lists `sdk` in `vibe --help`, run `vibe sdk update` in the project, then `vibe check`. The command installs the SDK bundled with **the tool you are running**. If `vibe check` reports a different SDK, check `vibe --version` first: the tool on this computer might be older than the one that last updated the project. Commit the new `.vibe/packages/` tarball, `package.json` and `package-lock.json` together.

## 7. Run it on your computer

```sh
vibe dev
```

Open `http://hello.localhost:7480/` in your browser. You choose there which test User you are; the test Users are in `vibe.dev.json`. To switch test Users, open `http://hello.localhost:7480/_vm/test-user`. If you chose another port, use the switch URL printed by `vibe dev`.

The tool rebuilds server code as you edit it. For live browser updates in a Vite project, use `vibe dev --vite`. Stop it with `Ctrl+C`.

The first run downloads Postgres 18 once, for the Application's own database on your computer. You can also send one request without a browser:

```sh
vibe request --as outsider /
```

## 8. Deploy it

A deploy sends the project's last commit, so the project must be the working-tree root of its own Git repository, with everything committed. A project inside a larger repository is refused; separate it into its own repository at the project root:

```sh
git init
git add --all
git commit -m "The first version"
vibe source-target --json
```

Show the Builder the installation, User, Application, commit and destination.
Ask for approval to upload all Git history reachable from that commit in
the project's own repository, including deleted files and history beyond
the project's current commit. All
Contributors can read hosted Git. For [external Git](adr/0007-applications-belong-to-the-company.md#external-git-publication-2026-12-24-details-chosen-by-the-agent),
the external host controls access. After approval, substitute the preview’s
`confirmation` in `vibe deploy --allow-source-upload --confirm-source <confirmation>`.
A `create-` confirmation applies only to creation. Preview again for the
next upload. A push can remain even if deployment fails. After a lost reply,
check `vibe pushes hello`, the Git ref and `vibe versions hello` before
trying again. Another invocation can record another push.
Ask separately before using `--allow-data-loss`: explain which data the
migration would destroy. Neither approval covers the other.

Open the URL printed by `vibe deploy` in your browser (`https://hello.vibe.example.com/` in this example). You can open the Application because you are its Contributor.

### Work on hosted source from another machine

As a Contributor, sign in on the second machine and clone the latest hosted push into a new directory:

```sh
vibe sign-in --domain vibe.example.com
vibe whoami
vibe clone hello hello-checkout
cd hello-checkout
```

Edit and commit your changes with Git. Run `vibe source-target --application hello --json` and ask the Builder to approve the destination and reachable history again. Use the new `confirmation` in `vibe push hello --allow-source-upload --confirm-source <confirmation>`. Check `vibe pushes hello` for the commit and signed-in User. A push leaves the serving Version unchanged.

`vibe clone` and `vibe push` use your tool sign-in. The checkout has no Git remote, and `git clone` and `git push` do not pick up that sign-in. Keep the tool credential out of Git URLs, arguments and configuration files.

### Serve static files

Pages, scripts, styles and images can be files instead of strings in code. Name their folder in `manifest.ts` (`static: { directory: "public" }`, and `notFound: "single-page-application"` for an application that draws its own pages in the browser), put the files in it, and `vibe deploy` sends the ones the installation does not have yet and says how many it sent. They are served at their paths (`/` is `index.html`) to the people the Application is shared with, and no code runs for them; a path with no file reaches the code as before. `vibe request` and `vibe dev` serve the same folder from your disk as it is at each request, with no rebuild. A file is at most 25 MiB, a Version at most 2,000 files and 100 MiB, and `vibe check` reports a link in the folder.

## 9. Share it

Let others open it. Share it with a person by their email address (someone who has not signed in to the installation yet can open it from their first sign-in with that address, when the identity provider vouches for it), with a Group, or with everyone who can sign in:

```sh
vibe share hello --email colleague@example.com
vibe share hello --group engineering
vibe share hello --everyone
```

`--group` names a Group of the company's directory. When the directory has no Group that fits, a Platform administrator makes a Group of the platform and keeps its members by hand (`vibe admin group create on-call`, `vibe admin group members add on-call --email colleague@example.com`, or the Dashboard's Groups page), and it is named with `--platform-group on-call` wherever a Group is.

## Call a service with a Secret

Suppose `hello` sends audio to a transcription service. Put the **name** of the Secret in `manifest.ts`:

```ts
export default defineManifest({
  name: "hello",
  description: "Transcribe a recording",
  resources: {},
  secrets: ["speech"],
});
```

Inside the handler, use the Secret for a specific endpoint. The platform adds the authentication header. Keep the destination and operation under the Application's control: anyone you share the Application with can trigger the operations you expose.

```ts
const result = await ctx.user().secret("speech").fetch(
  "https://api.example.com/transcribe",
  { method: "POST", body: request.body },
);
```

Deploy the Version. A Platform administrator must both allow the host and set the Secret for `hello`. These are separate permissions. For example, with Infisical configured for the administrator's project:

```sh
vibe admin outbound add api.example.com
infisical secrets get SPEECH_API_KEY --env=dev --plain --silent |
  vibe admin secret set hello speech --host api.example.com --kind bearer
vibe secrets hello
```

Use `bearer` for `Authorization: Bearer …` or `api-key` for `X-Api-Key`. The command reads one value from standard input. The list shows names, destinations and authentication schemes. Contributors can see this list but cannot retrieve the values. The service itself receives the credential, so choose a host you trust on **every path**, and give the key only the permissions the Application needs.

To rotate the credential, repeat `set`. To stop its use, run `vibe admin secret remove hello speech`. Both changes apply to subsequent calls without a deploy. Going back to an earlier Version restores its declared names, not earlier credentials.

If a call fails with `secret-unavailable`, check the Version's declaration, the Secret's registration and the exact host and port. Local runs cannot use an installation's Secrets. `host-not-listed` means the administrator needs to check `vibe outbound`. A redirect returns the first response; the platform does not send the credential to a second destination.

## Run work in the background

Declare `jobs: ["transcribe", "digest"]` beside `resources` in `manifest.ts`. Give `defineApp` a `job` handler beside `fetch`. The handler gets a fresh Trusted context for the **same User** who requested the work.

```ts
export default defineApp(manifest, {
  async fetch(request, ctx) {
    if (request.method !== "POST") return new Response("Send a POST", { status: 405 });
    const id = await ctx.user().enqueue("transcribe", { key: "meeting.m4a" });
    return Response.json({ id }, { status: 202 });
  },
  async job(event, ctx) {
    console.log(event.name, event.id, event.attempt, ctx.user().id);
    // Resolve when the work is complete. Throw to request a retry.
  },
});
```

Pass a Storage key rather than the recording itself. Payloads must fit in 16 KiB of JSON. Do not put credentials in them. A local run cannot queue work on the installation. To try the handler, deploy the project, then run:

```sh
vibe jobs run hello transcribe --payload '{"key":"meeting.m4a"}'
vibe jobs schedule hello digest --every 3600
vibe jobs list hello
```

The schedule waits an hour for its first run and an hour after each successful run. Use the Job id from the list with `vibe jobs pause hello <id>`, `vibe jobs resume hello <id>` or `vibe jobs cancel hello <id>`. Each person sees and manages only their own Jobs. Pausing or cancelling prevents future attempts; it cannot undo an effect already made. Once a one-off starts running it can be cancelled but not paused.

Work started from the tool uses that tool sign-in, independent of the browser. Signing out of the tool or letting its credential expire ends that authority. Work enqueued from the Application uses the initiating browser session. If a Job is blocked, check sign-in, sharing and the current Version's declarations. Only the original User can resume it.

Each attempt uses the Version serving when it starts and the usual request Limits. Write the handler so that repeating the same `event.id` is safe: an interruption after a database write or an external call can cause another attempt. Use that id as an idempotency key. Each occurrence gets at most three attempts, with retry delays of one and five seconds. After the last failure, inspect `vibe jobs list hello --json` and submit new work if appropriate. Missed intervals coalesce instead of running a backlog.

The installation runs up to four Jobs at once. Each User can have up to 100 live Jobs per Application, each Application up to 1,000, and the installation up to 10,000. Paused and blocked Jobs count until cancelled. The list keeps the most recent 100 finished Jobs per User per Application for up to seven days.

## What next

- `vibe --help` lists every command, and `vibe <command> --help` says what each one does.
- The Dashboard is at `https://dashboard.vibe.example.com/`.
- What this release does not have yet is in the [release's notes](releases/v0.1.11.md).

# Installing the platform

This takes you from a Linux machine with Docker to a person signed in. The platform is one container image, `vibe`, started by `compose.yaml` beside a Postgres 18 and a reverse proxy that terminates TLS.

You need:

- a machine with Docker Engine 25.0 or later and its Compose plugin 2.24.1 or later: `docker version --format '{{.Server.Version}}'` prints the Engine's version, `docker compose version` the plugin's. That minimum is read from Docker's notes and was not run; the install tests ran with Engine 28.0.4 and Compose 2.38.2, and with Engine 29.2.1 and Compose 5.0.2 (see [Why these versions of Docker](#why-these-versions-of-docker), at the end);
- a domain for the installation, here `vibe.example.com`, whose names all reach the machine: Applications are at `<name>.vibe.example.com`, the platform's API at `api.vibe.example.com`, sign-in at `auth.vibe.example.com`, the Dashboard at `dashboard.vibe.example.com` (a DNS record for `*.vibe.example.com`);
- a certificate for `*.vibe.example.com` and its private key, in PEM;
- an OIDC identity provider at which you can register a client;
- the tool `vibe` on the computer you connect OIDC from.

Replace `vibe.example.com` with your domain in every command below.

## 1. The files

Make a folder for the installation and put the files of this folder in it: `compose.yaml`, `compose.own-proxy.yaml`, `compose.own-tls.yaml`, `compose.own-postgres.yaml` and `.env.example`, and the two folders `ca/` and `certs/`.

```sh
mkdir -p /opt/vibe/ca /opt/vibe/certs
cd /opt/vibe
```

Every command below is run in this folder.

## 2. The values

`compose.yaml` reads its values from `.env` beside it. `.env.example` lists every value and what it is for. Three are required: the domain, the installation's key and the bundled Postgres's password.

```sh
cp .env.example .env
chmod 600 .env
sed -i "s|^VIBE_DOMAIN=.*|VIBE_DOMAIN=vibe.example.com|" .env
sed -i "s|^VIBE_SECRET_KEY=.*|VIBE_SECRET_KEY=$(openssl rand -base64 32)|" .env
sed -i "s|^POSTGRES_PASSWORD=.*|POSTGRES_PASSWORD=$(openssl rand -hex 24)|" .env
```

- `VIBE_SECRET_KEY` is the installation's key (`openssl rand -base64 32`). It seals the OIDC connection and the sessions in the platform database, and it seals database Resources' logins and the passwords of Applications' own databases. Keep `.env` as long as you keep the data: with another key, OIDC has to be connected again, and losing `VIBE_SECRET_KEY` means supplying every Resource's logins again (no database Resource is served until they are replaced, and an Application's own database gets new passwords at its next use).
- `POSTGRES_PASSWORD` is the password of the role `vibe` in the bundled Postgres (`openssl rand -hex 24`).
- Without `VIBE_DOMAIN` or `VIBE_SECRET_KEY`, `docker compose` refuses to start and names the value.
- Without `POSTGRES_PASSWORD`, or with it empty, the bundled Postgres does not start: `docker compose up -d` ends with an error (`dependency failed to start: container ... is unhealthy`), `vibe` is not started, `docker compose ps` shows `postgres` restarting, and `docker compose logs postgres` names `POSTGRES_PASSWORD`. If the value is removed later, from a Postgres already made, the Postgres starts but is never healthy and `vibe` is not started again: its health check says `POSTGRES_PASSWORD is empty in .env` (`docker inspect --format '{{json .State.Health.Log}}' $(docker compose ps --quiet postgres)`). Either way, set it in `.env` and run `docker compose up -d` again.

As downloaded, the installation is published on `127.0.0.1` only: it is reached from this machine alone. To let other machines in, set:

```sh
echo "VIBE_BIND=0.0.0.0" >> .env
```

It listens on port 443. For another port, set `VIBE_HTTPS_PORT` (for example `echo "VIBE_HTTPS_PORT=8443" >> .env`). Include that port in installation URLs and pass `--port 8443` to `vibe sign-in` for this example. The tool remembers the port for Application links such as `https://hello.vibe.example.com:8443/`. The API and `--json` keep the Application's hostname alone in `address`.

## 3. The certificate

Put your certificate for `*.vibe.example.com`, followed by its intermediate certificates, in `certs/fullchain.pem`, and its private key in `certs/privkey.pem`. The proxy runs as the user `65532`, not as root; make the key readable by that user and nobody else:

```sh
cp /path/to/fullchain.pem certs/fullchain.pem
cp /path/to/privkey.pem certs/privkey.pem
chmod 644 certs/fullchain.pem
sudo chown 65532 certs/privkey.pem
sudo chmod 600 certs/privkey.pem
```

The proxy speaks TLS 1.2 and 1.3 with this certificate and passes every request on to the platform with its `Host` unchanged. It sets no limit of its own on a request's size or time: the platform's own apply (a request body of at most 16 MiB to the API, and of at most 5 GiB and 64 KiB to an Application).

When the proxy cannot read the key, it does not start: `docker compose ps` shows it restarting, and `docker compose logs proxy` says `open /etc/caddy/certs/privkey.pem: permission denied`. Give the key to the user `65532` as above and run `docker compose restart proxy`.

With no proxy at all, the program can serve this certificate itself: see [The program serves TLS itself](#the-program-serves-tls-itself).

## 4. Start it

```sh
docker compose up -d
```

This starts three containers: `postgres` (the bundled Postgres 18, its data in the volume `postgres-data`, published nowhere), `vibe` (the program, published nowhere) and `proxy` (published on `VIBE_BIND:VIBE_HTTPS_PORT`). The first start of Postgres makes the role `vibe` and the platform database `vibe`; `vibe` starts once that first start has finished and Postgres takes connections (`docker compose ps` shows `postgres` as `healthy`).

Only HTTPS is served, on the published port alone. Nothing listens for plain `http://` (port 80 is not published) and nothing redirects it to `https://`; a plain HTTP request sent to the published port is refused with `400`. If you want `http://` addresses to be redirected, do it in a proxy of your own (see "Your own reverse proxy").

Check that it answers:

```sh
docker compose ps
curl https://api.vibe.example.com/v1/installation
```

The answer is `{"domain":"vibe.example.com","sign_in":"none","sign_in_address":null}`: no sign-in is connected yet. The program's log is the `vibe` container's: `docker compose logs vibe`.

### Memory after large Storage puts

The `vibe` runtime image sets `MALLOC_MMAP_THRESHOLD_=32768` by default so glibc can return more memory to the operating system after large Storage puts. This applies to commands run in the image. The program clears the environment when starting engine processes, so they do not inherit the setting.

For a manual launch with glibc only, keep your usual environment and arguments and prefix the command as shown:

```sh
MALLOC_MMAP_THRESHOLD_=32768 vibe serve
```

CPU use may rise and throughput may fall. The [serial trials](../docs/research/allocator-89/README.md) did not repeat the earlier concurrent burst. This setting puts no bound on resident memory. Measure peak and idle memory under your own workload before sizing the installation.

## Resources

A Platform administrator registers the company's shared databases and Storage folders with the tool, signed in as a Platform administrator:

```sh
read -rs VIBE_RESOURCE_READ_PASSWORD && export VIBE_RESOURCE_READ_PASSWORD   # typed, not echoed, not in the shell's history
vibe admin resource register devops --kind postgres --description "The DevOps incident database" \
    --owner "The DevOps team" --contact "Dana Ops, #devops-access on chat" \
    --host db.example.com --port 5432 --database devops --read-role devops_reader
```

Each login's password is given in the environment: `VIBE_RESOURCE_READ_PASSWORD`, `VIBE_RESOURCE_WRITE_PASSWORD` and `VIBE_RESOURCE_STRUCTURE_PASSWORD`, each beside its `--read-role`, `--write-role` or `--structure-role`; a password never goes on the command line. The Resource's logins are checked when they are supplied: the program connects as each one, and a login that does not connect refuses the registration, naming which failed and why. `vibe admin resource logins` replaces them, `vibe admin resource edit` changes the description, owner or contact, `vibe admin resource location` moves a Storage Resource's folder (files are not moved), and `vibe admin resource remove` removes it.

A pull lists the tables the Resource's read login or write login holds a privilege on; a table neither reaches is not in the definition the Builder builds against. `vibe pull` says how many are hidden, and `vibe check` and `vibe deploy` fail to type-check code that uses one.

A Group, a person or everyone is given access with `vibe admin grant <resource> --group <group> --access <level>` (or `--user <id>`, `--email <address>`, `--everyone`), or on the Dashboard's page of the Resource; `write` to everyone is confirmed by a person, who types the Resource's name. `vibe admin revoke` takes a Grant away at once in every Application. `vibe admin grants` lists who can reach what.

## 5. The setup credential

```sh
docker compose exec vibe vibe setup
```

This prints the setup credential (`vmsc_...`) once, on your terminal and in no log. It is good for 24 hours and for one thing: connecting OIDC, once. Running it again ends the earlier one.

## 6. Register the platform at the identity provider

At your identity provider, register a client for the platform (an OpenID Connect client with a client secret, the authorization code flow):

- the redirect address: `https://auth.vibe.example.com/callback`; with `VIBE_HTTPS_PORT` other than 443, the port is in it: `https://auth.vibe.example.com:8443/callback`;
- the scopes: `openid profile email offline_access` (another list can be given to `vibe admin connect-oidc` with `--scopes`);
- a refresh token for the platform: the provider must allow `offline_access` for this client and for every person who signs in, or the sign-in fails. In Keycloak, for example, a person needs its role `offline_access`: people made in its console have it by default, people made by a realm import may not, and for them the sign-in ended on the platform's page with "The company's sign-in refused the code it gave" and the log record `identity-provider-refused` with the error `not_allowed`;
- the person's Groups in the ID token, in the claim `groups` (another claim can be given with `--groups-claim`);
- the ID token signed with `RS256` or `ES256`.

Note the issuer, the client id and the client secret, and choose who the first Platform administrators are: people by their email address (`--administrator-email`) or user id (`--administrator-user`), or a Group of the identity provider (`--administrator-group`), each as often as needed.

## 7. Connect OIDC

With the tool, from any computer that reaches the installation over HTTPS:

```sh
read -rs VIBE_SETUP_CREDENTIAL && export VIBE_SETUP_CREDENTIAL
read -rs VIBE_OIDC_CLIENT_SECRET && export VIBE_OIDC_CLIENT_SECRET
vibe admin connect-oidc --domain vibe.example.com \
    --issuer https://idp.example.com \
    --client-id vibe \
    --administrator-email you@example.com
```

The two `read` lines ask for the setup credential and the client secret without showing them or keeping them in the shell's history. With `VIBE_HTTPS_PORT` other than 443, add `--port <the port>`; while the domain is not in DNS yet, `--resolve <the machine's address>` connects there in its place.

Those named are the administrators' list. An address nobody has signed in with yet is kept until its person signs in with it (when the identity provider vouches for it); the tool's `vibe admin administrators` shows the list and changes it, and when nobody on it can sign in any more, `docker compose exec vibe vibe setup administrator --email <address>` adds one back (with your own Postgres it also runs anywhere `VIBE_DATABASE_URL` reaches the platform database, as `vibe setup` does).

The platform asks the identity provider for its configuration before it takes the connection; when it cannot use it, the command says why and nothing is changed. When it is taken, `curl https://api.vibe.example.com/v1/installation` says `"sign_in":"oidc"`.

## 8. Sign in

In a browser, open `https://dashboard.vibe.example.com/`: it sends you to the identity provider and back, signed in. The tool signs in through the browser:

```sh
vibe sign-in --domain vibe.example.com
vibe whoami
```

An Application can be shared with someone by their email address, and a Grant given to that person by their address, before they have signed in here: the entry is kept pending, and becomes theirs at their first sign-in with that address (when the identity provider vouches for it).

### When a sign-in fails

The platform's page says in one sentence what failed, and the program's log has the record of it (`docker compose logs vibe`):

- `{"event":"identity-provider-refused","status",...,"error",...}`: the identity provider refused the platform's call to its token endpoint; `error` is the provider's own error code (never its description), for example `not_allowed` when it does not allow `offline_access` (step 6);
- `{"event":"identity-provider-unanswered","call",...,"problem",...}`: a call to the provider brought no answer the platform could use; `call` is `configuration`, `keys` or `token`, `problem` says what was wrong (`unreachable`, `timed-out`, `too-large`, `status`, `not-json`, `no-id-token`, `another-issuer`, `lacks-endpoint`, `unreadable-keys`), with the answer's `status` when it had one.

The person's browser and the tool's computer must trust the installation's certificate: one from a public authority, or the company's own authority installed on them (for the tool, `VIBE_CA_FILE`: see [Your company's own certificate authority](#your-companys-own-certificate-authority)).

## Your own reverse proxy

Instead of the proxy of `compose.yaml`:

```sh
docker compose -f compose.yaml -f compose.own-proxy.yaml up -d
```

There is no `proxy` container then, and the program's own port is published, plain HTTP, at `VIBE_HTTP_BIND:VIBE_HTTP_PORT` (`127.0.0.1:8080` without them), for your proxy only. Your proxy terminates TLS for `*.vibe.example.com` and must pass `Host` on unchanged. Set `VIBE_HTTPS_PORT` to the port your proxy is reached at when it is not 443: the addresses the platform writes come from it, never from a header of the request.

## The program serves TLS itself

Instead of the proxy of `compose.yaml`, for an installation that wants no proxy before the program: `vibe` itself ends TLS with the certificate and key of `certs/` (step 3) and is published at `VIBE_BIND:VIBE_HTTPS_PORT` (`127.0.0.1:443` without them).

```sh
docker compose -f compose.yaml -f compose.own-tls.yaml up -d
```

There is no `proxy` container then. `vibe` reads `certs/fullchain.pem` (your certificate for `*.vibe.example.com` first, its intermediate certificates after it, at most ten certificates) and `certs/privkey.pem` (its key, not encrypted: `PRIVATE KEY`, `RSA PRIVATE KEY` or `EC PRIVATE KEY`; an RSA key of 2048 to 4096 bits, an ECDSA key on P-256 or P-384, or an Ed25519 key, the kinds the program takes), mounted read-only at `/etc/vibe/certs`. It runs as the image's user `65532`, not as root, so the key must be readable by that user:

```sh
sudo chown 65532 certs/privkey.pem
sudo chmod 600 certs/privkey.pem
```

It serves HTTPS only on that port (TLS 1.2 and 1.3, HTTP/1.1); a plain HTTP request to it gets no answer and its connection is closed. Everything the platform writes is the same as behind the proxy: the addresses come from `VIBE_HTTPS_PORT`.

The program checks the two files when it starts, and does not start when they cannot be used: a key it cannot read, a key that is not the certificate's, a certificate that does not name `*.vibe.example.com` among its DNS names, an encrypted key (a passphrase is not supported). `docker compose ps` shows `vibe` restarting, and `docker compose logs vibe` names the variable (`VIBE_TLS_CERT_FILE` or `VIBE_TLS_KEY_FILE`), the file and why; it never shows anything of the key. A certificate that has expired is served all the same (a browser says so), and the log says `"valid_now":false`.

Replacing the certificate needs no restart. Copy the new files over the old ones, the key last (`cp new-fullchain.pem certs/fullchain.pem`, then `cp new-privkey.pem certs/privkey.pem`), or put both in place by renaming (`mv`), each from a file in `certs/`. The program looks at the two files every 5 seconds and gives the new certificate to new connections within 10 seconds of the change; connections already open keep the old one. `docker compose logs vibe` then shows `tls-certificate-loaded` with the new certificate's names, dates and fingerprint. A new pair that does not pass (a certificate whose key is not there yet, a certificate for another domain) changes nothing: the certificate in use goes on being served, and the log says why once, in a `tls-certificate-refused` record.

Beside the proxy it lacks HTTP/2: the program speaks HTTP/1.1 only. Nothing listens on port 80 either, as with the proxy.

`compose.own-tls.yaml` cannot be given together with `compose.own-proxy.yaml`: each replaces the proxy of `compose.yaml` with something else, and only one of them can. With `compose.own-postgres.yaml` it can: `docker compose -f compose.yaml -f compose.own-tls.yaml -f compose.own-postgres.yaml up -d`.

## Your own Postgres

Instead of the bundled one: your Postgres 18 (no other major version is taken; the `vibe` container's log says so and nothing is written). Do two things on it first, as its superuser:

1. Make a role for the platform that may create databases and roles and is not a superuser, and the platform database owned by it:

   ```sql
   CREATE ROLE vibe LOGIN CREATEDB CREATEROLE PASSWORD '<a password>';
   CREATE DATABASE vibe OWNER vibe;
   ```

2. Take `CONNECT` on the databases `postgres` and `template1` from `PUBLIC`. Every role may connect to them otherwise, the roles the platform makes for Applications' own databases included, and the platform, which is no superuser, cannot take it away itself:

   ```sql
   REVOKE CONNECT ON DATABASE postgres FROM PUBLIC;
   REVOKE CONNECT ON DATABASE template1 FROM PUBLIC;
   ```

Then set its address in `.env` and start with the second file:

```sh
echo "VIBE_DATABASE_URL=postgres://vibe:<the password>@db.example.com:5432/vibe" >> .env
docker compose -f compose.yaml -f compose.own-postgres.yaml up -d
```

The `postgres` container and `postgres-data` volume are omitted. Keep `git-data`. `POSTGRES_PASSWORD` is not needed. The two other files can be given together: `docker compose -f compose.yaml -f compose.own-proxy.yaml -f compose.own-postgres.yaml up -d`. Every later `docker compose` command takes the same `-f` files.

## Your company's own certificate authority

When your identity provider's certificate is issued by your company's own certificate authority, the platform has to trust it. Put the authority's certificate (PEM, one or more certificates, at most 1 MiB) in `ca/` and name it as the container sees it:

```sh
cp /path/to/company-ca.pem ca/company-ca.pem
chmod 644 ca/company-ca.pem
echo "VIBE_CA_FILE=/etc/vibe/ca/company-ca.pem" >> .env
docker compose up -d
```

It is trusted beside the public authorities built into the program, read when the program starts. The tool takes the same variable: when the installation's own certificate is issued by such an authority, set `VIBE_CA_FILE=/path/to/company-ca.pem` in the tool's environment on each computer that uses it.

## Hosted Git

Compose sets `XDG_DATA_HOME` to `/var/lib/vibe/git-data` on a private
named volume, `git-data`. Docker populates a new volume from the image,
including its empty `vibe/` directory (owner `65532:65532`, mode `0700`).
Keep copy-up enabled. Use a local filesystem supporting hard links and
directory locks. Monitor its free space and keep it separate from Storage
Resources. Git objects and the recovery journal persist here. Only scratch
work goes to `TMPDIR=/tmp`, a private 256 MiB tmpfs.

The image includes Debian 13 Git and `prlimit`. The build checks for Git
2.45 or later and `--no-lazy-fetch` support. Local pack operations need
no shell or network transport helper. Debian notices are under
`/usr/share/doc/<package>/copyright` and `/usr/share/common-licenses/`.

Preserve the signed-in Resource list’s `Vibe-Source: 2` and
`Vibe-Source-Installation` headers through the reverse proxy. Ensure that
all servers use the same platform database and Git volume. The installation
identifier is stable across restarts. Contributors get the current HTTPS
remote from `vibe pushes <name> --json` (`git_url`). Its last segment is
the immutable Application id. Replace old name-only remotes; the server
returns 404 for those URLs and for an id that no longer matches the name.
Use `vibe source-target` before each upload. Get one explicit Builder
approval for the target and the complete history upload, then pass both
`--allow-source-upload` and the preview's `--confirm-source <confirmation>`
value. Data-loss approval is separate.

A Version submission checks the Application's hosted Git source before
loading the bundle, before migrations and again under the recording lock.
If the source cannot be read, it answers `503 unavailable`. Before
migrations this leaves no load or own-database effect; if the failure is
found only under the recording lock after migrations committed, those
migrations stay applied in the Application's own database, no Version is
recorded and the previous Version keeps serving. Check `vibe versions
<name>`, `vibe applications` and the own database's `vm.migrations`.
Restore `git-data` and Postgres together from the same backup point, then
retry the same submission: already applied migrations are not applied
again and one Version is recorded. Do not delete repository, `HEAD`, ref
or `pending` files to work around the refusal; never restore the Git
volume and Postgres from different backup points.

## Storage

A Storage Resource is a shared folder of files that Applications read and write through the SDK, as the User of the request. Each one is a folder on the host, beneath the one folder `vibe` sees at `/var/lib/vibe/storage`, so the files are yours to inspect and back up. The program writes them as its user `65532` (files mode `0640`, folders `0750`), so another user of the host reads them with `sudo`.

`compose.yaml` mounts the host folder `VIBE_STORAGE_DIR` names, `./storage` beside `compose.yaml` without it, read-write at `/var/lib/vibe/storage`, and starts `vibe` with `--storage-root /var/lib/vibe/storage`. Compose makes that folder when it is not there, as root. `vibe` runs as the image's user `65532`, with every capability dropped, and writes only what that user owns. Make the folder and give it to the image's user:

```sh
mkdir -p storage && sudo chown 65532:65532 storage
```

Private Storage needs only the writable root. The platform creates its own
directories there on demand. Application private Storage uses
`ctx.app().ownStorage()` only and lets Application code decide who can use
a file; there is no built-in User Storage. It requires no Resource or Grant.
Files shared across Applications use a Storage Resource with Grants. Old
User-scoped files remain on disk untouched and unreachable. Keep the entire
tree, including hidden directories, when moving or backing up Storage.
The root-level `.vibe-staging/private-v1/` holds persistent private files.
Do not treat it as temporary upload data or exclude it from backups.
Disabling an Application or changing its serving Version retains its files.
The 5 GiB limit is per file; all namespaces share the filesystem's capacity
and quota. Monitor free space and inodes for the whole mount.

The platform lazily binds the configured `--storage-root` by writing the
hidden portable marker `.vibe-staging/private-v1/.vibe-installation` on the
first private Storage operation (or when cleanup first finds pre-marker
private files on a usable root). The marker records both the installation's
durable identity and the durable binding identifier kept in the platform
database's one-row `private_storage_root` binding, not an absolute path,
device or inode. Include it in Storage backups and restores together with
the platform database: a restored copy under new paths, inodes or hosts with
hidden entries preserved carries the same installation identity and binding
identifier and is accepted as the same binding. A root carrying a different
binding identifier or a partial or mismatched marker is refused. After
binding, a missing root, no `--storage-root`, a different root or an empty
directory substituted at the same path is not adopted, and expiry keeps the
Application claimed and its name reserved until the bound root is usable
again. An installation that never used private Storage has no marker or
binding and can expire Applications without a storage root. Before this
marker existed, pre-marker private files can be tied to a root only when
that original root, including hidden entries, is present at the first use
or cleanup after upgrade; otherwise restore that root or remove those old
files separately.

For shared files, make one folder in it for each Storage Resource, as the image's user:

```sh
sudo -u '#65532' mkdir storage/marketing
```

That fails with `Permission denied` when the user `65532` cannot walk the path down to `storage/` (an install folder under a home directory of mode `0750` or `0700`, Ubuntu's default, for example); the other form, `mkdir storage/marketing && sudo chown 65532:65532 storage/marketing`, then makes the same folder, and it is `65532`'s and writable by it either way.

A Platform administrator registers the folder as `/var/lib/vibe/storage/marketing`, the path as the container sees it, with `"kind": "storage"` and `"location": { "backend": "directory", "directory": "/var/lib/vibe/storage/marketing" }` at the platform's API (`POST /v1/resources`), then grants Groups `read` or `write` on it.

Until the folder is made and given to the image's user, a Storage registration is refused: `directory-missing` when the folder is not there, and `directory-not-writable` while `storage/` is the wrong user's (root's with mode `0755`, made by a plain `mkdir`, for example). The installation comes up all the same, and its log says `storage-root-unusable` when `storage/` itself is not there (`docker compose logs vibe`).

The `vibe` process can write Storage, hosted Git and scratch files. A process that escaped the Application sandbox (a risk the platform accepts) could read, change and remove the files of every Storage Resource without a Grant, because the Grants are enforced by that same process, and could fill the file system the folder is on. So name a folder used for nothing but Storage (never a parent such as `/srv` or a home directory: `vibe` gets the whole tree read-write), put it on a file system or under a quota of its own where filling it cannot stop Postgres or the host, and treat what is in it as untrusted when you handle it as root: `tar` keeps a link as a link, and a recursive copy or a `chown -R` over the folder acts on whatever is there.

Shared files are at `storage/marketing/<key>` on the host, under the key the Application gave each one. Use the host's tools to [back up the entire Storage folder with the databases](#backing-up-and-restoring).

With another host folder, set it in `.env` and make it and give it to the image's user the same way:

```sh
echo "VIBE_STORAGE_DIR=/srv/vibe/storage" >> .env
mkdir -p /srv/vibe/storage && sudo chown 65532:65532 /srv/vibe/storage
docker compose up -d
```

## If the first start was interrupted

The first start of the bundled Postgres makes its data folder, then the role `vibe`, the platform database and the rest, and leaves a mark when it has finished. If the container was stopped or killed in between (the machine went down, `docker compose down` during the first `up`), Postgres starts again on what was made so far and skips the rest. It is then never healthy: `docker compose ps` shows `postgres` as `health: starting` for two minutes and as `unhealthy` after that, `vibe` is not started, and `docker compose up -d` ends with `dependency failed to start: container ... is unhealthy`. The health check says why:

```sh
docker compose ps
docker inspect --format '{{json .State.Health.Log}}' $(docker compose ps --quiet postgres)
```

Its output says `the first start of this Postgres did not finish`. Meanwhile you can look inside as the superuser: `docker compose exec postgres psql -U postgres`.

Only on a brand-new installation where `vibe` has never started and both
volumes are disposable, remove them and start again. This deletes `git-data` too.

```sh
docker compose down --volumes
docker compose up -d
```

## The bundled Postgres

The platform connects as the role `vibe`, never as a superuser. The superuser `postgres` cannot connect over the network at all, whatever password is given; you reach it inside the container:

```sh
docker compose exec postgres psql -U postgres
```

`CONNECT` on the databases `postgres` and `template1` is taken from `PUBLIC` at its first start.

### Shared database drift history

Platform database step 28 adds `pulled_structures` and `latest_pulls`.
This applies to both bundled and external Postgres. Upgrading creates
empty tables. No shared database is contacted and no Version is rewritten.
The first successful pull of each shared database starts its history.
`vibe admin drift` skips Versions without a build fingerprint. A different
fingerprint with no saved build snapshot gives unknown changes until a
pull observes that exact build structure.

Budget up to **16 MiB per distinct fingerprint per Resource** for snapshot
payloads. For example, 100 Resources with ten distinct structures each
can require up to 15.625 GiB of payloads. Add room for Postgres tables,
indexes, WAL and backups. Repeated pulls of an unchanged structure reuse
its snapshot. To measure current disk use including indexes and TOAST,
run this in the platform database:

```sql
SELECT pg_size_pretty(pg_total_relation_size('pulled_structures')
                    + pg_total_relation_size('latest_pulls')) AS drift_history;
```

There is no age or count limit. An earlier Version can serve again after
a go-back, so its build structure must remain available for comparison.
Operation log expiry does not prune history. Removing a Resource deletes
its snapshots; existing backups retain their copies. Protect backups as
you would the platform database: snapshots contain historical schema,
table and column names, including names that have since disappeared.

The platform commits the observation and the successful Operation log
entry together. A failed publication leaves the previous observation
in place. If the commit reply is lost, the caller can receive `503`
even though the operation committed. Check the Operation log for the
request and repeat the pull once the database is available.

## Application retention

Platform database step 29 adds deletion deadlines and binds Jobs and
sign-in codes to Application ids. Allow time for startup to update existing
rows and build indexes. Existing Applications keep their private Storage
directories, including legacy name-based namespaces from before step 29.
New Applications use their own id for Application private files. There is
no built-in User Storage; old User-scoped files remain on disk untouched
and unreachable. Reusing a name gives a replacement Application access to
none of the old Application private files.

Ask the Contributor for the exact name and the `expires_at` value from
`vibe delete --json`. Deleted Applications disappear from all lists.
Before the deadline, a Platform administrator can run
`vibe admin restore <application>` from the signed-in tool. Check access
and the serving Version afterwards. A previously disabled Application
remains disabled. Review cancelled Jobs with their owners before scheduling
new work. Startup upgrades own databases for Applications still within
retention. The original restoration deadline stays fixed.
A replacement that reuses a name starts with no old static files, an empty
hosted Git repository at its own application-id URL, and cannot access old
private files.

The retention period is 30 days by default, and a Platform administrator
can set another period for future deletions with
`vibe admin retention set <days>` (`vibe admin retention reset` puts it
back to the default); platform database step 31 adds the `retention` table
for that setting, and a change never moves a deadline already stored. A
deletion reads the period then in force when it begins. **Downtime and
restoring a backup do not reset the deadline.** On startup, cleanup can
resume immediately.
At expiry restoration closes. When cleanup claims the Application it
disables login and clears passwords for its own database roles. An open
database connection can delay removal. The worker retries after failures
and permanently removes the own database, Application private Storage,
Secrets, Jobs and their history, Application Logs, Change history,
Versions, static files and staged pieces, permissions, and the local
hosted Git repository and this Application's push records before releasing
the name. Employees' own Git remotes are outside the platform and untouched. Private
Storage is removed only through a usable configured storage root whose
portable marker matches both the installation identity and the recorded
binding identifier; a missing, different or substituted root keeps the
Application claimed and the name reserved until the bound root returns. If
the name stays reserved, check the platform logs and ask the DBA to
investigate open sessions, database ownership and role permissions. Leave
the reserved names and roles intact.

Before dropping an own database the worker ships outstanding Change
history in batches. The installation login needs to connect to that
database under the server's authentication rules. A failed shipment or
an unresolved prepared transaction keeps the name reserved. After a
restart the platform closes the old roles of unfinished retirements
and Applications that expired during downtime before serving traffic.
Allow one transaction per affected Application. If startup fails at this step, check the
installation role's permissions and the recorded database owner with
the DBA. Do not re-enable the old logins or discard the outbox.

The worker also reports pending key rotations to the program log, up to
64 records per cleanup turn. It checks again after the last writer leaves.
If a record cannot be marked as reported, or a form 10 database is missing
`vm.key_rotations`, the worker keeps the database and the Application name
and retries. A retry can repeat a `history-keys-rotated` record. Ask the
DBA to investigate the failure before attempting recovery. Creating an
empty audit table would hide any unreported rotations.

Keep backups of the installation, including the storage root with its
hidden Storage directories and their extended attributes, and the
`git-data` volume. Backup copies can still contain data removed from the
running installation, including an expired Application's Application
private Storage or local hosted Git repository in a `git-data` archive.
Protect and expire those copies under your backup policy. The Operation
log follows its own policy. Cleanup leaves shared Resources and employees'
own Git remotes untouched.

## Backing up and restoring

Keep one stopped installation as a set:

- The entire Postgres 18 cluster: roles, the platform database (Applications, Versions, static files, Grants, sessions and sealed credentials) and every Application's own database.
- The whole `git-data` volume at the same point as Postgres. Keep hidden root, namespace and repository identity files, all refs including historical tips, objects, packs, indexes, hard links and the `pending` journal. A committed push may still depend on files in `pending`. Preserve numeric ownership and permissions. A clone misses recovery data. Employees' own Git remotes are outside the platform and are not part of this backup.
- The installation directory, including `compose.yaml`, overrides, `.env` (the original `VIBE_SECRET_KEY` opens the sealed values), `certs/`, `ca/` and `storage/`. Back up independently managed database Resources separately.

Review [Application retention](#application-retention) before starting a
restored copy. Keep the original backup untouched during verification.

Before repository recovery initializes, reconciles or deletes `pending`
work, the program checks under the Application and repository locks that
the publishable Git refs on disk are recorded in `hosted_git_pushes` for
that Application. A mismatch refuses hosted Git discovery, transfer,
publication and checkout with `503 unavailable` and leaves the Git volume
unchanged. `HEAD`, when present, must be a regular file reading exactly
`ref: refs/heads/main` (optional trailing newline); a detached commit or
another symbolic branch is refused. A missing `HEAD` is allowed only with
no hosted push. A leftover `update-ref` `.lock` file, pending work, a
missing or older `main` and a missing latest hidden tip are allowed. This
check covers ref registration and `HEAD` only: it does not inspect objects
or packs and does not claim to detect every Postgres/Git-volume mismatch.
It is not a substitute for restoring Postgres and `git-data` from the same
point as required above.

**Previously tried on Linux, before hosted Git:** a cold copy of the bundled Postgres volume and site restored into a fresh Compose project on the same host. A fresh OIDC sign-in opened the deployed Application and returned its saved own database row, Storage file and static file. A different host and external Postgres were not tested.

### Take a cold backup

Run as the installer in `/opt/vibe`, with the original project name and **all** the original `-f` files on every Compose command. Record these and the running image versions for recovery. Block traffic, drain requests and stop all writers to Git, Storage and Postgres. Keep them stopped through every copy. Use a new directory on private encrypted storage outside the installation; keep an encrypted copy off-host. Never print `.env`, trace commands or log expanded Compose configuration.

```sh
set -eu
umask 077
b=/secure/vibe-backup
mkdir -m 700 "$b"
docker compose stop -t 120
docker compose ps -a
```

Confirm all services stopped cleanly. Stop on any error; never use a partial set. For either Postgres choice, archive Git in one pass with GNU tar from the Postgres image. Keep the leading `.` so hidden files and the directory itself are included.

```sh
vm=$(docker compose ps -aq vibe)
test "$(docker inspect -f '{{.State.Status}}' "$vm")" = exited
gitvol=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/var/lib/vibe/git-data"}}{{.Name}}{{end}}{{end}}' "$vm")
docker volume inspect "${gitvol:?}" >/dev/null
docker run --rm --network none --mount "type=volume,src=$gitvol,dst=/data,readonly,volume-nocopy" \
  postgres:18 tar --numeric-owner -C /data -cf - . > "$b/git-data.tar"
test -s "$b/git-data.tar"
```

Choose **one** cluster procedure:

**Bundled.** Use the stopped container's actual volume, including its project prefix. The helper uses the Postgres image only for `tar`.

```sh
pg=$(docker compose ps -aq postgres)
test "$(docker inspect -f '{{.State.Status}}:{{.State.ExitCode}}' "$pg")" = exited:0
vol=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/var/lib/postgresql"}}{{.Name}}{{end}}{{end}}' "$pg")
docker run --rm --mount "type=volume,src=${vol:?},dst=/data,readonly" \
  postgres:18 tar -C /data -cf - . > "$b/cluster.tar"
```

**External (`compose.own-postgres.yaml`).** The stop above is `docker compose -f compose.yaml -f compose.own-postgres.yaml stop -t 120`. On the database host, use this only for a dedicated, standalone PostgreSQL 18 cluster managed by `pg_ctl`, with configuration, WAL and all data inside `PGDATA` (no external tablespaces or links). Otherwise have the DBA take and restore a complete cluster snapshot during the same outage. Use PostgreSQL 18 binaries, the actual data path and a separate private encrypted backup directory on that host:

```sh
set -eu
umask 077
d=/srv/postgres/18/data
mkdir -m 700 /secure/vibe-db-backup
test "$(sudo -u postgres cat "$d/PG_VERSION")" = 18
sudo -u postgres pg_ctl -D "$d" stop -m fast -w
sudo -u postgres tar -C "$d" -cf - . > /secure/vibe-db-backup/cluster.tar
```

Transfer that archive securely to `$b/cluster.tar` on the installation host. For **either** cluster, finish there. Archive the entire Storage directory, including hidden entries (including `.vibe-staging/private-v1/.vibe-installation`, the portable root marker recording the installation identity and binding identifier). Use GNU tar with user extended attributes on both backup and restore: copying only file bytes loses stored content types. If `VIBE_STORAGE_DIR` points outside the site, first run `sudo tar --numeric-owner --xattrs --xattrs-include='user.*' -C /srv/vibe/storage -cf - . > "$b/storage.tar"` with the actual path. Include any out-of-tree configuration and link targets separately.

```sh
sudo tar --numeric-owner --xattrs --xattrs-include='user.*' -cf - . > "$b/site.tar"
test -s "$b/cluster.tar"
(cd "$b" && sha256sum ./*.tar > SHA256SUMS)
```

Keep the original stopped for upgrade or cutover. For a routine backup, restart external Postgres first (`sudo -u postgres pg_ctl -D "$d" start -w`), then run `docker compose up -d` and the checks below.

### Restore in isolation

Use a compatible Linux host (same architecture, Postgres 18 build, extensions and numeric owners), the saved release and an unused project name. Fence off production databases, Storage, outbound Job effects and public traffic **before** starting. Allow the test client and identity provider. Verify the trusted set first. Use new paths: `mkdir` must fail if a target exists. Never unpack over live or partly restored data.

```sh
set -eu
b=/secure/vibe-backup
(cd "$b" && sha256sum -c SHA256SUMS)
mkdir -m 700 /opt/vibe-recovery
cd /opt/vibe-recovery
sudo tar --numeric-owner --xattrs --xattrs-include='user.*' -xpf - < "$b/site.tar"
chmod 600 .env
export COMPOSE_PROJECT_NAME=vibe-recovery
```

Restore any separate Storage archive into a new directory (`sudo mkdir /srv/vibe-recovery-storage` then `sudo tar --numeric-owner --xattrs --xattrs-include='user.*' -C /srv/vibe-recovery-storage -xpf - < "$b/storage.tar"`). Include the hidden `.vibe-staging/private-v1/.vibe-installation` marker together with the platform database backup; the copy restores the same binding at new paths, inodes and hosts because its marker matches both the installation's durable identity and the recorded binding identifier. Set `VIBE_STORAGE_DIR` in the restored `.env` to that copy. Check every bind mount, including absolute paths, and restore outside configuration. Preserve modes and ownership, especially `65532` for writable Storage folders and the private key. Keep the original key, domain and credentials.

**Both configurations.** Restore Git and Postgres together before starting `vibe`. With the supplied volume naming, refuse an existing project or volume. Create containers without starting them. Remove only the empty seed directory; refuse any other contents. Use the same Compose overrides throughout, including `-f compose.yaml -f compose.own-postgres.yaml` for external Postgres.

```sh
containers=$(docker ps -aq --filter "label=com.docker.compose.project=$COMPOSE_PROJECT_NAME")
volumes=$(docker volume ls -q --filter "name=^${COMPOSE_PROJECT_NAME}_(postgres-data|git-data)$")
test -z "$containers$volumes"
docker compose create
vm=$(docker compose ps -aq vibe)
gitvol=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/var/lib/vibe/git-data"}}{{.Name}}{{end}}{{end}}' "$vm")
test "$gitvol" = "${COMPOSE_PROJECT_NAME}_git-data"
docker run --rm -i --network none --mount "type=volume,src=$gitvol,dst=/data,volume-nocopy" \
  postgres:18 sh -ec 'cd /data; rmdir vibe; entries=$(ls -A); test -z "$entries"
    tar --numeric-owner --same-owner -xpf -
    test "$(stat -c %u:%g:%a .)" = 65532:65532:700' < "$b/git-data.tar"
```

**Bundled.** Check the Postgres mount and require an empty volume:

```sh
pg=$(docker compose ps -aq postgres)
vol=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/var/lib/postgresql"}}{{.Name}}{{end}}{{end}}' "$pg")
test "$vol" = "${COMPOSE_PROJECT_NAME}_postgres-data"
docker run --rm -i --mount "type=volume,src=$vol,dst=/data,volume-nocopy" \
  postgres:18 sh -ec 'cd /data; entries=$(ls -A); test -z "$entries"; tar --numeric-owner -xpf -' < "$b/cluster.tar"
```

**External.** Securely transfer the verified `cluster.tar` to `/secure/cluster.tar` on a **different, isolated** database host. With a fresh data directory under a trusted parent, no running cluster and no automatic startup:

```sh
set -eu
d=/srv/postgres/18/data
sudo mkdir -m 700 "$d"
sudo chown postgres:postgres "$d"
sudo -u postgres tar -C "$d" -xpf - < /secure/cluster.tar
```

Check the restored server's paths, network access and archive settings point only to recovery resources. Run `sudo -u postgres pg_ctl -D "$d" start -w`. Change only the database endpoint in the restored `VIBE_DATABASE_URL` to reach that server. Start with `docker compose -f compose.yaml -f compose.own-postgres.yaml up -d`.

### Verify before admitting traffic

On a disposable restored installation, sign in as a Contributor. Include
a recovery drill with a backup taken after Postgres committed a push while
its pack was still in `pending`. Leave the journal intact for the program
to recover. Compare `vibe pushes` with the saved push records. Check the
latest commit and an earlier tip replaced by a forced push, using the
recorded full SHA-1s. Run these commands in a fresh directory after startup:

```sh
vibe pushes portal
vibe clone portal latest
test "$(git -C latest rev-parse HEAD)" = "${latest_sha:?}"
vibe clone portal earlier --commit "${earlier_sha:?}"
test "$(git -C earlier rev-parse HEAD)" = "$earlier_sha"
```

Start the bundled installation with `docker compose up -d`. For either installation, check `docker compose ps`, `docker compose logs --tail 100 vibe` and `curl -fsS https://api.vibe.example.com/v1/installation` through private DNS pointing at the target. Expect the original domain and sign-in method. Sign in from a fresh browser, check Applications and Grants, and compare known own database rows, Storage contents and static files with the originals. On failure stop the target and investigate. Route traffic only after these checks, with the old installation stopped.

## Upgrading

For platform step 29, review [Application retention](#application-retention)
and include retained own databases when planning the upgrade window.

**Upgrading from 0.1.11:** Take the cold backup using the
[0.1.11 backup procedure](https://github.com/Irvingouj/vm-manager/blob/v0.1.11/deploy/README.md#backing-up-and-restoring).
That version has no `git-data` volume. Use the new Compose files to add
the volume for hosted Git (step 30). Step 31 adds the restoration period
setting. Before step 32, make sure the original Storage tree, including
hidden files, is mounted so the first private Storage binding uses the
right directory. After upgrading, include `git-data` in every cold
backup. If a hosted Git installation is missing its volume, stop and
recover the matching backup before starting the platform.

1. Read the release notes for every version crossed, especially Compose changes beyond the image tag. Download all assets into a new directory outside the installation (replace `<version>`):

   ```sh
   release=$(mktemp -d)
   gh release download 'v<version>' --repo Irvingouj/vm-manager --dir "$release"
   (cd "$release" && sha256sum --check SHA256SUMS)
   ```

   Stop on any missing file or mismatch. Compare the new `compose*.yaml` and `env.example` with the installed files and previous template. Identify local edits and new required settings.
2. Take a fresh [cold backup](#backing-up-and-restoring), verify its checksums and leave the platform stopped. Keep the old image and files. Replace changed Compose files from the verified release, reapply local edits and merge settings into `.env`; never replace it with the example. Preserve the key, passwords, mounts, project name and override order. Set `VIBE_IMAGE=ghcr.io/irvingouj/vibe:<version>` in `.env`.
3. Restart external Postgres if used. In the installation directory, include the original `-f` files on each command:

   ```sh
   docker compose config --quiet
   docker compose pull
   docker compose up -d
   docker compose ps
   docker compose logs --since 10m vibe
   curl -fsS https://api.vibe.example.com/v1/installation
   ```

   Check `steps_applied` for migrations, investigate startup errors and [verify sign-in and data](#verify-before-admitting-traffic). **Platform first, then the tool:** only after the platform passes, install the matching verified tool archive on each computer. Check `vibe --version` and `vibe whoami`.

### Own database form 10, partitioned-table writes and key rotation

On its first start, the program upgrades ready own databases to form 10 before serving. Existing rows, keys, key generation and Change history are preserved; installing the schema and running migrations does not report an outside change. During migrations the platform installs temporary internal partition-touch triggers and removes them before the Version commits, so ordinary Application writes carry no extra trigger. The platform still needs only `CREATEDB` and `CREATEROLE`, with no superuser, event trigger, extension or template.

A Platform administrator can rotate an Application's Change history identity keys online with `POST /v1/applications/<name>/history-keys/rotate` (empty body or `{}`). The `200` answer is `{"application":"<name>","generation":<n>}`, and the program log gets `history-keys-rotated` naming the Application, administrator and generation. Existing rows, capture and Change history are untouched; retirement is ordered by PostgreSQL transaction id rather than wall-clock time, so in-flight transactions finish and commit with the retired key while new read-write transactions must use the new key (`VM001` for the old one). Up to 8 retired key pairs are retained and pruned safely when no transaction can need them; if all 8 are still needed a further rotation answers `503 unavailable` and changes nothing, and succeeds after older transactions end. Each committed rotation records its actor and generation durably with the rotation, so its audit log record is written at least once even after a lost API answer or restart. Draining is bounded: at start each reachable ready own database gets one turn of at most 64 unemitted records before serving (an unreachable one on its next successful use), and any remaining records stay unmarked for one bounded turn on later starts or uses until none remain. A committed rotation survives restart and a lost answer is reconciled without one. For recovery, stop writers before restoring a backup of an own database with the platform database from consistent points, restore both, and restart so cached pooled keys are dropped; backups contain identity keys and must be handled as sensitive.

A migration statement that creates or attaches a partition under a table with history and changes its rows in the same statement is refused with `422 migration-refused` (`rule: "partition-capture"`); the whole Version is rolled back and the previous Version keeps serving. This includes populated tables attached by `DO`/dynamic SQL, rows changed and undone in the same statement, partitions at any depth, and partitions detached or dropped after being written in the same statement. A standalone `ALTER TABLE ... ATTACH PARTITION` is allowed only while it changes no rows.

An `UPDATE` of a partitioned table that moves any row to another partition is refused with SQLSTATE `VM007` and changes nothing: an Application write answers `{ "error": { "kind": "database", "code": "VM007", "message": "..." } }` (SDK `PlatformError` code `database`, sqlstate `VM007`), and a migration fails with `422 migration-failed`, `code: "VM007"`, rolling back the Version. If PostgreSQL refuses the move first for another constraint of the target partition (such as a unique or check constraint), that database error stands and still changes nothing and records nothing. The message names the table and says to keep the partition-key columns unchanged in the `UPDATE`, or to move the row with a `DELETE` and an `INSERT` in one transaction (a Version's migrations already run in one transaction; a single data-modifying statement is atomic by itself). Keep every other column and put a value in the target partition for the partition-key column. An update that leaves each changed row in its partition, including one that changes every primary key or works on a table without one, is recorded as one update per changed row.

Split affected migrations into statements (for Drizzle migrations, put `--> statement-breakpoint` between them). For example, replace this one statement:

```sql
DO $$ BEGIN
  CREATE TABLE events_2026 PARTITION OF events
    FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
  INSERT INTO events (id, happened_at) VALUES (1, '2026-05-01');
END $$;
```

with separate statements:

```sql
CREATE TABLE events_2026 PARTITION OF events
  FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
--> statement-breakpoint
INSERT INTO events (id, happened_at) VALUES (1, '2026-05-01');
```

Attach an existing populated table in its own standalone `ALTER TABLE ... ATTACH PARTITION` statement, then change its rows in later statements:

```sql
ALTER TABLE events ATTACH PARTITION events_2026
  FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
--> statement-breakpoint
UPDATE events SET happened_at = '2026-05-02' WHERE id = 1;
```

Do not disable platform triggers or move the write into dynamic SQL to avoid the refusal. Empty partition creation/attachment in `DO` blocks, ordinary changes to existing captured tables, and unrelated migrations remain allowed. If startup or `vibe deploy` reports `partition-capture`, edit the migration into the form above, commit it, and deploy again; nothing from the refused Version was applied. Rollback after form 10 requires restoring the pre-upgrade backup.

**Rollback:** stop the new installation and keep traffic blocked. Before any database or data change, restart with the saved Compose files, `.env` and old image. After migration, or if unsure, do not start an older image against the changed database. Restore the complete pre-upgrade backup in isolation with the old release. This loses later writes; preserve the failed installation for reconciliation. Repeat the verification above before switching traffic back and match the tool to the restored release.

## Stopping

```sh
docker compose down
```

stops and removes the containers and keeps the data; `docker compose up -d` brings it back as it was. Only

```sh
docker compose down --volumes
```

removes `git-data` even with external Postgres, and the bundled Postgres's data, every Application's included, for good. Neither command touches the Storage folder (see [Storage](#storage)): it is the host's, and only `rm` on the host removes it.

## How it is hardened

- `vibe` runs with a read-only root filesystem, every capability dropped, `no-new-privileges`, as `65532:65532`. Its writable mounts are Storage, `git-data` and a private 256 MiB `/tmp` tmpfs (`0700`, `noexec,nosuid,nodev`). `ca/` at `/etc/vibe/ca` and, with `compose.own-tls.yaml`, `certs/` at `/etc/vibe/certs` are read-only. The installation's key and the database's address are in its environment, in no command line.
- `vibe` may open 65,536 files (`ulimits: nofile`, soft and hard), whatever the Docker daemon's default, so that it never runs out of files before its own bound of 1,024 connections at once; started elsewhere, the program raises its own soft limit towards the hard one and logs `open-files-limit-low` when even the hard limit is below 4,096.
- `postgres` runs as its image's user `999` and `proxy` as `65532`, neither as root, each with every capability dropped and `no-new-privileges`.
- Not possible: a read-only root filesystem for `postgres` and `proxy`. Each takes a file of `compose.yaml`'s `configs` (Postgres's first-start script, the proxy's configuration), and Compose cannot place such a file into a read-only container.

## Why these versions of Docker

The install tests ran with two pairs of versions: Docker Engine 28.0.4 with Compose 2.38.2 (GitHub's hosted runner, in the release workflow), and Docker Engine 29.2.1 with Compose 5.0.2 (the machine of the install gate). The minimum this document gives, Engine 25.0 and Compose 2.24.1, was not run: it is read from Docker's notes. The Compose files use three things that older versions do not have, each according to Docker's own notes:

- a config written in the file itself (`configs: ... content:`), for the Postgres first-start script and the proxy's configuration: Compose 2.23.1 ([Compose file reference, configs](https://docs.docker.com/reference/compose-file/configs/): "`content`: The content is created with the inlined value. Introduced in Docker Compose version 2.23.1");
- the health check's `start_interval`, so that a fresh install is seen healthy within seconds: Docker Engine 25.0.0 ([Engine 25.0 release notes](https://docs.docker.com/engine/release-notes/25.0/), "Add an additional interval to be used by healthchecks during the container start period") and Compose 2.24.0, whose [release notes](https://github.com/docker/compose/releases/tag/v2.24.0) list "Add support for start_interval", with the check of the Engine's version it needs fixed in [2.24.1](https://github.com/docker/compose/releases/tag/v2.24.1) ("fix engine version require to use healthcheck.start_interval");
- `!reset`, by which `compose.own-proxy.yaml`, `compose.own-tls.yaml` and `compose.own-postgres.yaml` remove the bundled proxy or Postgres: compose-go [v1.13.5](https://github.com/compose-spec/compose-go/releases/tag/v1.13.5) ("allow override compose.yaml to REMOVE elements"), first in Compose 2.18.0 (its `go.mod` names compose-go v1.13.5), well below the others.

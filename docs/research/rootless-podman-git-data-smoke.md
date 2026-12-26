# Rootless Podman smoke: populated `git-data` volume, read-only root and Git helpers

Date: 2026-12-26 UTC. Worktree: `source-recovery-52` at `e8c312bc`, read only.
The smoke reused the existing disposable Debian/distroless rootfs artifacts in
`/tmp/opencode/issue52-debian-runtime` and created an isolated Podman store under
`/tmp/opencode/issue52-podman-smoke`, removed after the run. No image or toolchain
was downloaded, no Docker/Podman host configuration was edited, no registry was
contacted, no container was privileged, no real credential was used, and no
source/test/product file was changed for this evidence.

## Environment and artifact

- Rootless Podman 6.2.1 (`podman info`: rootless, `overlay` graph driver, `crun`
  1.31, cgroup v2), UID map `0 -> 1000` and `1..65536 -> 100000..165535`.
- Reused `vibe-rootfs` from `/tmp/opencode/issue52-debian-runtime` (earlier
  disposable assembled rootfs; its existing `/usr/local/bin/vibe` reports
  `vibe 0.1.10`, SHA-256 of tree before and after
  `8752b932cbfe1db7459cce9dec7f6926160c2b3baff4b107a173df5d58a84318`).
  This is **not** a fresh Dockerfile build or a current-branch binary.
- Built a local rootfs tar from that artifact for `podman import`, setting the
  archive metadata to match the Dockerfile's intended image layout: all base
  entries root-owned, `/var/lib/vibe/git-data` and
  `/var/lib/vibe/git-data/vibe` and `/home/nonroot` owned `65532:65532` mode
  `0700`, and image `USER 65532:65532`, `ENTRYPOINT ["/usr/local/bin/vibe"]`,
  `CMD ["serve"]`, PATH/SSL_CERT_FILE/`MALLOC_MMAP_THRESHOLD_=32768`.
- Imported into an isolated `--root`/`--runroot`/`--tmpdir` store with
  `--pull=never`; image metadata inspected as `User=65532:65532`, size
  `233,924,014` bytes. Every container ran with `--network=none`,
  `--read-only --read-only-tmpfs=false`, `--cap-drop=ALL`,
  `--security-opt=no-new-privileges`, `--pull=never`, and a bounded 256 MiB
  `/tmp` tmpfs. The image has no shell; all operations invoked `prlimit`,
  `git`, `/usr/local/bin/vibe` or `git-core` helpers directly.

## Observations

1. **Read-only root as image user.** The image entrypoint ran as `65532:65532`:
   `vibe --version` exited 0 and printed `vibe 0.1.10`; `vibe serve --help`
   exited 0; `vibe serve --domain example.invalid --listen 127.0.0.1:0` without
   database configuration exited 1 with the expected `VIBE_DATABASE_URL is not
   set` refusal. `git init --bare --template= --initial-branch=main` under
   `/usr/bin`, `/etc` and `/home/nonroot` each exited 128 with `Read-only file
   system`. Under the explicit writable `/tmp` tmpfs (`mode=1777`), `git init`
   succeeded. Note: this Podman version rejected `uid=65532,gid=65532` in the
   `--tmpfs` option with `unknown mount option "uid=65532"`; Podman used
   `mode=1777` for `/tmp`. The Docker Compose configuration/test's tmpfs
   `uid=65532,gid=65532,mode=0700` remains unverified here.
2. **New named volume copy-up and ownership.** Before any container used the
   fresh named volume, `podman unshare stat` showed the isolated volume host
   directory as `0:0 755` (container namespace) and no `vibe` entry. After the
   first container start with `--volume <named>:/var/lib/vibe/git-data`,
   `podman unshare stat` showed:
   - `/var/lib/vibe/git-data` -> `65532:65532 700`
   - `/var/lib/vibe/git-data/vibe` -> `65532:65532 700`
   The rootfs `git-data` directory and its `vibe` child were copied up into the
   named volume before any Git write; `git --version` under `prlimit` reported
   `git version 2.47.3`.
3. **Git writes and helpers in the populated volume.** As `65532:65532`,
   `git init --bare --template= --initial-branch=main` succeeded at
   `/var/lib/vibe/git-data/vibe/probe.git` and
   `/var/lib/vibe/git-data/volume-probe.git`. Inside `probe.git`,
   `hash-object`, `mktree`, commit creation, `update-ref refs/heads/main`,
   `cat-file -t`/`--batch-all-objects`, `rev-list --objects` and
   `pack-objects --stdout --revs` all succeeded. Direct dashed helpers executed
   under `prlimit` as the image user: `/usr/lib/git-core/git-upload-pack`
   advertise, `git-receive-pack` advertise, `git-rev-list`, `git-pack-objects`,
   `git-update-ref`, `git-index-pack` and `git-unpack-objects` (the remaining
   `git-gc` and `git-maintenance` links exist in the reused artifact but were
   not exercised in this smoke).
4. **Restart and persistence.** A container with the named volume was created
   with command `prlimit --core=0 -- git --no-lazy-fetch --git-dir=.../probe.git
   rev-parse refs/heads/main`; it was started twice (`podman start -a`), both
   times exiting 0 and printing the same created commit
   `6146515c65ab477910fcc2cf87c06d7ff804a34a`. After removing that container, a
   fresh container with the same named volume printed the same ref. Final volume
   stat still showed `65532:65532 700` on the volume root and `vibe` directory,
   and `65532:65532 755` on `probe.git`.
5. **Cleanup and isolation.** The named volume, containers and imported image
   were removed with the isolated store (`podman system reset --force`), the
   temporary directory was deleted, and the reused `vibe-rootfs` tree hash was
   unchanged before/after. The default rootless Podman store remained empty of
   images, containers and volumes. `PODMAN_SMOKE_OK` was recorded in
   `/tmp/opencode/issue52-podman-smoke.log`.

## Limits

- This is a rootless Podman observation of a locally imported existing
  rootfs artifact, not a Dockerfile build, Docker Compose deployment, final
  distroless image pull, or release image verification. The binary is the prior
  disposable `vibe 0.1.10` artifact, not a newly built current-branch release.
- Docker/Compose copy-up behavior, its exact tmpfs options, seccomp/AppArmor and
  Docker volume ownership were not run here. A second physical host, real
  OIDC/HTTPS, Postgres runtime, external network and installation gate were not
  exercised.
- Image-layer tarball metadata was set to the Dockerfile's intended ownership
  for `git-data`; Podman's copy-up preserved that metadata into the new volume.
  The rootfs artifact itself is host-extracted and unchanged; its host-side
  ownership does not prove Docker build `COPY --chown` behavior.

## Integrated debug binary workflow smoke (9ba63053)

Date: 2026-12-26 UTC. This is a separate rootless Podman smoke of the actual
integrated debug binary built from `9ba63053cf671830061e3671f28be13e76049f40`
(`target/debug/vibe` in that verification checkout), not another run of the
older `vibe 0.1.10` artifact. The verification checkout was read only; no file
in it was changed and its binary still hashed
`c8c3cac7de88621eda7c7ddc495234024deda84457235239195cf7fec7ccbe45` afterward.

### Binary, loader and image

- A private copy of that binary (same SHA-256
  `c8c3cac7de88621eda7c7ddc495234024deda84457235239195cf7fec7ccbe45`)
  reported `vibe 0.1.11` (`execution core: openworkers-core v0.18.1,
  openworkers-runtime-v8 v0.18.7 (patched, vendor/VENDORED.md)`).
- Its highest required symbol version was `GLIBC_2.39`. The reused
  `vibe-rootfs` holds Debian GLIBC 2.41-12+deb13u4 and loader
  `usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2`.
- A new local image (ID
  `22f2fb5e7f9c6103c92421854d98b666c01e7490d21fa79e66d8f9f062460302`,
  `User=65532:65532`, entrypoint `/usr/local/bin/vibe`, size 292,742,574 bytes)
  was imported into an isolated rootless Podman store (`--root`, `--runroot`,
  `--tmpdir`, `--storage-driver overlay`, `--events-backend none`). The image
  tar was built from the existing `vibe-rootfs` by replacing only
  `/usr/local/bin/vibe` with the private copy and setting the archive's
  Dockerfile-intended ownership (`git-data`, `git-data/vibe` and `/home/nonroot`
  `65532:65532`; other entries root). No image or package was downloaded.
- The container binary check ran with `--pull=never --network=none --read-only
  --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges` and
  `/usr/bin/prlimit --core=0 -- /usr/local/bin/vibe --version`; it exited 0 and
  printed `vibe 0.1.11` (the same execution-core lines).

### Workflow result

The matching integrated black-box test binary from the same verification
checkout (`git_hosting-dcb690400a1509aa`, private copy SHA-256
`277774c3eba41e49f7dbabdc8df5345076144fa1cef705bc4200d31dd62e8d20`) was run
through a wrapper that executes the private `vibe` copy as the host CLI and
runs every `serve` invocation as user `65532:65532` inside Podman:

- `--network=host` (the rig starts the server on `127.0.0.1:0`; no public port
  was opened), `--read-only`, `--cap-drop=ALL`,
  `--security-opt=no-new-privileges`, `--pull=never`, `--entrypoint
  /usr/local/bin/vibe`, `--tmpfs
  /tmp:rw,noexec,nosuid,nodev,size=256m,mode=1777`, `--log-driver passthrough`.
- Each rig `XDG_DATA_HOME` (a disposable `/dev/shm/vm-blackbox-pg-*` path) was
  mapped to one named Podman volume at `/var/lib/vibe/git-data`; a second
  `serve` for the same rig platform reused a new container with the same
  volume. The wrapper passed only the image environment plus
  `XDG_DATA_HOME=/var/lib/vibe/git-data`, `TMPDIR=/tmp`, and the rig's
  disposable `VIBE_DATABASE_URL`/`VIBE_SECRET_KEY` (values never logged).
- The selected test was run once under an unprivileged user-systemd memory cap
  (`VIBE_TEST_SCOPE_CAP=4G`), `taskset -c 0`, `nice -n 19`, and a 240 s timeout.
  Its disposable `HOME`, XDG directories, `TMPDIR` and rig manifest directory
  were empty temporary locations, `VIBE_BIN` named the local Podman wrapper,
  and `VIBE_TEST_PG_BIN` named an existing local Postgres 18.6.0 `bin`
  directory. The result was:

```text
running 1 test
test another_contributor_clones_pushes_then_deploys_and_versions_survive_restart ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 14 filtered out; finished in 10.05s
```

The wrapper and image builder used for this measurement were local untracked
helpers; they are not part of this repository.

This test exercised the real 0.1.11 debug program with synthetic identities
only (`dana`/`alice` in `builders`, stand-in sign-in) and a disposable local
Postgres 18.6.0:

1. `dana` deployed the initial fixture project as a Version.
2. `alice`, as a separate signed-in local client (`Machine` environment and
   project checkout on the same host, not a second container), cloned the
   hosted repository, committed a documentation change, and pushed it.
3. `alice` made a second change and deployed it as Version 2.
4. Push history and ownership checks passed (`alice`/`alice`/`dana`); the
   existing test asserted no credentials appeared in its CLI/Git runs.
5. The server was restarted; a fresh signed-in client still saw the same push
   history and both Versions, cloned the latest commit, contained both deployed
   commits (and the middle commit) in `rev-list HEAD`, and passed `git fsck
   --full`.
6. The wrapper log recorded 2 `serve` starts on the same named volume and 15
   CLI calls; the selector's assertions also covered API version commits and
   credential leak checks.

The isolated volume left after the test held the expected data, all owned by
the container user:

```text
volume root / vibe / vibe/git: 65532:65532 700
repo: .../vibe/git/eb8a35a1b7d84d6ca87b46a9165d4727/1.git
refs/heads/main: b88ea43f8c0225f37678ab714009edf392d0b314 (Release)
refs/vibe/tips/776c1a85...: 776c1a85ba93f86588fa5e29521e3bc1cc462f93 (Documentation)
refs/vibe/tips/f9b42b8a...: f9b42b8abc36acaf96f60a9220ad95887a2fb769 (A new project)
```

The isolated store and temporary workspace for this smoke were then discarded;
the default rootless Podman store remained empty, no process from this run
remained, and the reused artifact hashes were unchanged:
`vibe-rootfs` `8752b932cbfe1db7459cce9dec7f6926160c2b3baff4b107a173df5d58a84318`,
`distroless-rootfs` `36873387029f20ba23b23da3b723897c9d0ccac3d4c74aeef7e5dbc6fb4b5973`.

### Reproducing the workflow

The repository contains the black-box test
(`blackbox/tests/git_hosting.rs`, case
`another_contributor_clones_pushes_then_deploys_and_versions_survive_restart`)
and the scoped runners (`scripts/test-scope.sh`, `scripts/test-capped.sh`), so
the host-run workflow can be repeated from a checkout of `9ba63053` whose Node
workspace dependencies and a local Postgres 18 `bin` directory are already
present. Point `VIBE_TEST_PG_BIN` at that directory; omit the `env` line below
if the harness finds a cached Postgres 18 on its own.

```sh
VIBE_TEST_SCOPE_CAP=4G \
  scripts/test-scope.sh taskset -c 0 nice -n 19 timeout --kill-after=10s 240s \
  env VIBE_TEST_PG_BIN=/path/to/postgres-18/bin \
  cargo test -p blackbox --test git_hosting \
  another_contributor_clones_pushes_then_deploys_and_versions_survive_restart \
  -- --exact --nocapture --test-threads=1
```

To repeat the measured Podman variant from such a checkout, use a locally
supplied wrapper for `VIBE_BIN` instead of the checkout binary:

```sh
VIBE_TEST_SCOPE_CAP=4G \
  scripts/test-scope.sh taskset -c 0 nice -n 19 timeout --kill-after=10s 240s \
  env VIBE_BIN=/path/to/local-podman-wrapper \
      VIBE_TEST_PG_BIN=/path/to/postgres-18/bin \
  cargo test -p blackbox --test git_hosting \
  another_contributor_clones_pushes_then_deploys_and_versions_survive_restart \
  -- --exact --nocapture --test-threads=1
```

The following are required for that Podman variant but are not in this
repository and cannot be supplied by a checkout alone:

- A local wrapper that accepts the rig's `serve` arguments and environment,
  runs non-serve commands with the checkout-built `vibe`, and runs `serve` as
  `65532:65532` in a rootless Podman image with the measured confinement
  (`--pull=never`, `--read-only`, `--cap-drop=ALL`,
  `--security-opt=no-new-privileges`, bounded non-executable `/tmp` tmpfs,
  `--network=host` for loopback-only serving). It must map the rig's
  disposable `XDG_DATA_HOME` to one named Podman volume at
  `/var/lib/vibe/git-data`, pass only the image environment plus
  `XDG_DATA_HOME`, `TMPDIR`, and the rig's disposable
  `VIBE_DATABASE_URL`/`VIBE_SECRET_KEY`, and manage container lifecycle so each
  `serve` start or restart uses a fresh container on that volume and no
  container outlives the rig process.
- A local base rootfs and imported image containing `/usr/local/bin/vibe`,
  local `git`, `prlimit`, the loader and its libraries. This smoke reused the
  existing external `vibe-rootfs` artifact and a local image import; the
  wrapper, rootfs/image, and local Postgres/Node dependency caches are not
  tracked by the repository.
- Isolated Podman storage (`--root`, `--runroot`, `--tmpdir`) for the wrapper's
  containers and volumes, so no existing Podman store is reused.

### Evidence status and limits

- **Verified:** private copy/version/GLIBC compatibility; isolated rootless
  Podman image and read-only/cap-dropped execution; named-volume copy-up and
  `65532:65532` ownership; the selected real deploy/clone/change/deploy/restart/
  fetch workflow with disposable local Postgres and synthetic identities;
  post-restart persistence; cleanup invariants.
- **Not verified:** Docker/Dockerfile/Compose build or deployment, the final
  release image, registry publication, external OIDC/HTTPS or network access,
  a second physical host, a second Podman container as the client, or the full
  project gate/install gate. The rootfs and `git_hosting` fixtures/test binary
  came from the disposable/verify-201 artifacts, not a fresh image build.
- `--network=host` shares the rootless host network namespace; the smoke used
  only loopback `127.0.0.1` and opened no public port, but did not add an
  independent firewall/network-namespace outbound block. The client was the
  rig's isolated local `Machine`/checkout on that host, not a second container.
- Other concurrent tests visible in `/dev/shm` were not touched; only this
  smoke's isolated store/workspace was removed.

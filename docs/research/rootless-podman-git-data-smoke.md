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

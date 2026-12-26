# Disposable KVM guest Docker Engine + Compose smoke: `git-data` volume and security profile (#52)

Date: 2026-12-26 UTC. This is a narrow, offline, synthetic smoke inside one
disposable KVM guest with its own Docker daemon and Compose plugin. It is **not**
a release image build, not the full installation gate, and not a full installation
claim.

## What ran

- **Guest hypervisor:** QEMU 11.2.0 from the official Arch
  `qemu-system-x86-11.2.0-1` package closure (18 official HTTPS packages verified
  with `pacman-key --verify` against the local pacman keyring before extraction;
  manifest below).
- **Guest kernel:** the host's readable local public kernel image
  `/usr/lib/modules/7.3.10-5-omarchy/vmlinuz` (SHA-256
  `bcf37030e2c32ffa32774295d9c3546104af8136fc24fbc0f4e220216948415a`) booted as a
  separate KVM guest, with the host `overlay` module loaded from the initramfs.
  The guest ran on a disposable 4 GiB ext4 raw disk image under `~/.cache`.
  Guest `uname -srmo`: `Linux 7.3.10-5-omarchy x86_64 GNU/Linux`.
- **Guest capabilities:** one vCPU (`-smp 1`), 2,048 MiB RAM (`-m 2048M`), no
  network device (`-nodefaults -nic none`), only guest loopback, one guest at a
  time. Host run was under `scripts/test-scope.sh` with
  `VIBE_TEST_SCOPE_CAP=4G`, `taskset -c 0`, `nice -n 19`, and a 300 s timeout.
  Scratch was under `~/.cache/issue52-docker-vm.*`; apparent scratch peak was
  5,569,315,749 bytes (about 5.19 GiB), allocated size before cleanup was
  2,196,447,232 bytes (about 2.05 GiB), under the 8 GiB cap. All scratch and
  processes were removed after the run. Preserved local log:
  `/home/irvingou/.cache/issue52-docker-vm-smoke.log`.
- **Docker daemon and Compose:** copied host public runtime binaries into the
  disposable guest: Docker Engine **29.10.1** (`dockerd`, `docker`, `containerd`,
  `containerd-shim-runc-v2`, `runc`, `docker-proxy`, `docker-init`) and Docker
  Compose **5.8.1** (`docker-compose` plugin). The guest ran **its own**
  `containerd` and `dockerd` with `overlay2`, `--bridge=none`, `--iptables=false`,
  `--ip6tables=false`, `--ip-forward=false`, `--ip-masq=false` and a guest-local
  data-root on the ext4 disk. No host Docker socket, host Docker daemon or host
  container storage was accessed. The guest had no external network interface.
- **Runtime image source:** read-only prior artifact
  `/tmp/opencode/issue52-debian-runtime/vibe-rootfs` (a previous disposable
  Debian/distroless-derived rootfs, not a fresh Dockerfile build). Its original
  `usr/local/bin/vibe` binary SHA-256 was
  `1a1a620c80563b6861bdb5d2697a92a64bd602be3758e1c8b5d3ecfb116cd8bc` before the
  run and remained unchanged. Only a disposable copy was modified: its
  `/usr/local/bin/vibe` was replaced with
  `/home/irvingou/.cache/vm-verify-199/target/debug/vibe`, SHA-256
  `0d63c3d4eecdf4a8156fb68fb6013ec35c65fa068f453aa8e4670f3bdfb3e484`,
  reporting `vibe 0.1.11` (supplied as product code matching main `654d8f4c`).
- **Image import metadata:** the disposable copy was written to an uncompressed
  PAX tar (293,253,120 bytes, 1,778 entries, SHA-256
  `9087cd79a0067834b2464acc1985e57302e93db940e9af44212bbb7a5893b2e0` in the
  recorded final run) with Dockerfile-intended ownership: tar entries normally
  root `0:0`, except `var/lib/vibe/git-data`, `var/lib/vibe/git-data/vibe`, and
  `home/nonroot` owned `65532:65532`; existing modes/symlinks preserved. The
  guest imported it locally with `docker import` and explicit image config:
  `USER 65532:65532`, entrypoint `["/usr/local/bin/vibe"]`, command `["serve"]`,
  `PATH`, `SSL_CERT_FILE`, and `MALLOC_MMAP_THRESHOLD_=32768`. The imported image
  in the recorded run was `sha256:a407b4dc513665a8364bb76e556d5378573008dff783432a43d702d57e146974`.
  It is a synthetic runtime image, **not** a Dockerfile build or release image.

## Compose service and exact isolated override

The repo's actual `deploy/compose.yaml` (SHA-256
`fa22d18a8f9bcb7b3380d652dde8640b0d231342b58e5841b7d1834874155566`,
unchanged from `4b26f9a3`) was copied into the guest and used with this override
file (SHA-256
`661ac73021e4a87a2c24f57b49fa10c4fc5edf81446dbf68ba98dc7ba4a2f7cc`):

```yaml
services:
  vibe:
    image: local/vibe-runtime:smoke
    pull_policy: never
    depends_on: !reset {}
    network_mode: none
    restart: "no"
    entrypoint:
      - /usr/bin/prlimit
      - --core=0
      - --
    command:
      - git
      - --no-lazy-fetch
      - --version
  postgres: !reset null
  proxy: !reset null
volumes:
  postgres-data: !reset null
```

Exact differences from the production Compose invocation:

- Removed the bundled `postgres:18` and `proxy` (`caddy:2.11.9-alpine`)
  services, the `postgres-data` volume, and `vibe.depends_on.postgres`.
- Replaced the default published image with the locally imported synthetic
  runtime image, `pull_policy: never`, and `restart: "no"`.
- Set `network_mode: none` and changed entrypoint/command to the `prlimit` Git
  probes instead of `vibe serve`.
- Kept the `vibe` service's actual `read_only`, `cap_drop`, `security_opt`,
  `ulimits`, `tmpfs`, `environment`, and volume definitions from
  `deploy/compose.yaml` unchanged: bind `./ca` read-only at `/etc/vibe/ca`, bind
  `./storage` read-write at `/var/lib/vibe/storage`, named `git-data` volume at
  `/var/lib/vibe/git-data`, and the tmpfs `/tmp:rw,noexec,nosuid,nodev,size=256m,uid=65532,gid=65532,mode=0700`.
- Synthetic `.env`: `VIBE_DOMAIN=npm52.test`, a synthetic
  `VIBE_SECRET_KEY`, and `POSTGRES_PASSWORD=synthetic-docker-smoke`; no real
  credential or database connection. `./ca` and `./storage` were created in the
  guest scratch project directory (mode `0777` in this synthetic setup, not the
  documented `65532:65532` ownership workflow).
- `COMPOSE_PROGRESS=plain` and tiny approval/UI layers were local-only; no
  external registry, network, source upload or publication occurred.

## Observed evidence

Guest serial markers from the final recorded run:

```text
DOCKER_GUEST_START
GUEST_UNAME=Linux 7.3.10-5-omarchy x86_64 GNU/Linux
DOCKER_DAEMON_READY=true
DOCKER_SERVER_VERSION=29.10.1
DOCKER_COMPOSE_VERSION=Docker Compose version 5.8.1
DOCKER_STORAGE_DRIVER=overlay2
IMAGE_USER=65532:65532 IMAGE_ENTRYPOINT=["/usr/local/bin/vibe"] IMAGE_CMD=["serve"]
COMPOSE_CONFIG_OK=true
COMPOSE_SERVICES=vibe,
VOLUMES_BEFORE=
INSPECT_READONLY=true
INSPECT_USER=65532:65532
INSPECT_CAPDROP=["ALL"]
INSPECT_CAPADD=null
INSPECT_PRIVILEGED=false
INSPECT_SECURITYOPT=["no-new-privileges:true"]
INSPECT_ULIMITS=[{"Name":"nofile","Hard":65536,"Soft":65536}]
INSPECT_TMPFS={"/tmp":"rw,noexec,nosuid,nodev,size=256m,uid=65532,gid=65532,mode=0700"}
INSPECT_GITMOUNT=volume|true|vibe_git-data
INSPECT_CAMOUNT=bind|false
INSPECT_STORAGEMOUNT=bind|true
INSPECT_IMAGE=local/vibe-runtime:smoke
FIRST_CONTAINER_OUTPUT=git version 2.47.3
GIT_VOLUME_NAME=vibe_git-data
VOLUME_ROOT_STAT=65532:65532 700
VOLUME_VIBE_STAT=65532:65532 700
VOLUME_PROBE_UNEXPECTED=
GIT_VERSION=git version 2.47.3
ROOT_READONLY_BLOCKED=true
HOME_READONLY_BLOCKED=true
TMP_WRITABLE=true
GIT_BLOB=e31e253615d1a03d7f73cbebbc2940e2546f0407
GIT_TREE=e06b3185b25bb9a4f755c44e47c6788dd23bdd33
GIT_COMMIT=9273619470fa078c382666abaf385321c212a942
GIT_REF=9273619470fa078c382666abaf385321c212a942
GIT_FSCK_OK=true
GIT_PACK_BYTES=250
GIT_UPLOAD_PACK_OK=true
GIT_RECEIVE_PACK_OK=true
VOLUME_AFTER_PROBES_STAT=65532:65532 700
VOLUME_AFTER_VIBE_STAT=65532:65532 700
COMPOSE_DOWN_OK=true
VOLUME_PERSISTED_AFTER_NEW_CONTAINER=true
VOLUME_PERSISTED_COMMIT=9273619470fa078c382666abaf385321c212a942
VOLUME_REMOVED=true
DOCKER_SMOKE_OK
```

What this establishes:

- The guest's own Docker daemon and Compose plugin ran with `overlay2`, no
  network device, and only the synthetic imported runtime image; Compose
  rendered only the `vibe` service after the override.
- Actual container inspect from Compose confirmed: read-only root filesystem,
  numeric image user `65532:65532`, `CapDrop: ["ALL"]`, no added capabilities
  (`CapAdd: null`), non-privileged, `no-new-privileges:true`, nofile soft/hard
  65536, and exact tmpfs options
  `rw,noexec,nosuid,nodev,size=256m,uid=65532,gid=65532,mode=0700`. Mounts were
  the named `vibe_git-data` volume read-write at `/var/lib/vibe/git-data`, the
  `ca` bind read-only at `/etc/vibe/ca`, and the `storage` bind read-write at
  `/var/lib/vibe/storage`.
- Before the first container there were no volumes. After the first Compose
  container started, Docker had copied the image's seeded `git-data` directory
  into the fresh named volume: both the volume root and `vibe` directory were
  `65532:65532` mode `700`; no probe file existed yet. Ownership and modes were
  unchanged after the Git probes.
- Inside the hardened Compose container, writes to `/etc` and `/home/nonroot`
  were refused while `/tmp` was writable. Real Git operations succeeded under
  `prlimit --core=0` as the image user: `git init --bare --template=
  --initial-branch=main`, `hash-object -w`, `mktree`, `commit-tree`,
  `update-ref`, `rev-parse`, `fsck --full`, `pack-objects --stdout --revs`, and
  direct execution of `/usr/lib/git-core/git-upload-pack` and
  `/usr/lib/git-core/git-receive-pack` in stateless-RPC advertise-refs mode.
  Git 2.47.3 was the version in the runtime rootfs.
- `docker compose down` kept the named volume; a **new** container mounted the
  same `vibe_git-data` volume and read back the same commit
  `9273619470fa078c382666abaf385321c212a942`. `docker compose down --volumes`
  then removed the volume. Guest disk, image tar, Docker data-root, tools,
  package downloads and all scratch were removed; no smoke process remained and
  the worktree was unchanged except this research document.

## Verified package manifest

18 official Arch packages were fetched over HTTPS from
`https://geo.mirror.pkgbuild.com` and every package was checked with
`pacman-key --verify` (local `archlinux-keyring 20260909-1`) before extraction;
all returned `Good signature` and non-revoked signer keys. Host Docker binaries,
host kernel/modules and host `stat` were copied from the host as public runtime
tools; the prior rootfs artifact was read-only input.

| Package archive | Repo | Compressed bytes | SHA-256 | Signer issuer fingerprint | Signer |
| --- | --- | ---: | --- | --- | --- |
| `qemu-system-x86-11.2.0-1-x86_64.pkg.tar.zst` | extra | 7,049,308 | `80d613aa74734275a0ca9c0137f913e0245266da9791f32993ef12b46428244c` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `qemu-common-11.2.0-1-x86_64.pkg.tar.zst` | extra | 2,117,468 | `69df037ca1fcbf2c9356c2934403789879c4df333ce8b919b45797676bc944fe` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `qemu-system-x86-firmware-11.2.0-1-x86_64.pkg.tar.zst` | extra | 25,965 | `58ae66e9e7cfa88ad103585dcb6a4161c4ed18b782db7aafcad5ed0c30f1137d` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `capstone-5.0.9-1-x86_64.pkg.tar.zst` | extra | 998,897 | `76fc16318206289010c1be7977c94d3ee0b48408d5fe3e558c05615a703aa1f5` | `E240B57E2C4630BA768E2F26FC1B547C8D8172C8` | `Levente Polyak (anthraxx) <levente@leventepolyak.net>` |
| `dtc-1:1.8.1-1-x86_64.pkg.tar.zst` | extra | 164,326 | `c377d325b42c4250102615e779cdeb67816a176cd0c55c018f7c81920057eb43` | `E75CD4814A77AD943C7AB5A3E0959FEA8B550539` | `George Rawlinson <george@rawlinson.net.nz>` |
| `edk2-ovmf-202611-1-any.pkg.tar.zst` | extra | 5,575,975 | `dd49c4a4e9369b6f32ec28f70dcbb22203e8d507b323dbacec0974c4de57ec58` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `libaio-0.3.113-5-x86_64.pkg.tar.zst` | core | 23,948 | `e746fdedefa9987ad06e918af78976917aba780be8ac51d22dcb9ded324a84ab` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `libcbor-0.14.0-1-x86_64.pkg.tar.zst` | extra | 50,302 | `c6178320776e798dbd9d558cd5891ab2462a10c96c3dbc2dd3624c86ee59cc7e` | `EB3D764FF5D87E0818A3E0E5F05E8C12131AEB5E` | `Carl Smedstad <carsme@archlinux.org>` |
| `libslirp-4.9.9-1-x86_64.pkg.tar.zst` | extra | 74,713 | `7032891524904c0b054e5db445c9b5ec0f6e757ce6685c88efb8cadc646fea32` | `05C7775A9E8B977407FE08E69D4C5AA15426DA0A` | `Frederik Schwan <frederik@tty42.de>` |
| `libtraceevent-1:1.9.1-1-x86_64.pkg.tar.zst` | extra | 179,000 | `9afaf9c4224e92022ad058f62f540e4599f4075e27788aae0e881a7e76c35602` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `libtracefs-1.8.4-1-x86_64.pkg.tar.zst` | extra | 238,303 | `40ba696d72adb08859d1be34318bde2e4d4a219ec4c0c8d5b937b426a3eba540` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `libxdp-1.6.3-2-x86_64.pkg.tar.zst` | extra | 104,033 | `4146de33b9b12531064de40cb671537407c2267e4304159f407be92f2c8758a4` | `F00B96D15228013FFC9C9D0393B11DAA4C197E3D` | `Christian Heusel (gromit packager key) <gromit@archlinux.org>` |
| `ndctl-86-1-x86_64.pkg.tar.zst` | extra | 408,877 | `3ab9136f4460ee91872bfb618168b70a1d3569004525573e26b457aa1420f98d` | `B5971F2C5C10A9A08C60030F786C63F330D7CB92` | `Felix Yan <felixonmars@archlinux.org>` |
| `rdma-core-66.0-1-x86_64.pkg.tar.zst` | extra | 2,939,279 | `b6725b8e8664789b76581f5491773ac1690a10a6a4e5ee91cbe02ea60976f748` | `109415E692007609CA7EBFE4001CF4810BE8D911` | `Jakub Klinkovský <lahwaacz@archlinux.org>` |
| `seabios-1.17.0-2-any.pkg.tar.zst` | extra | 173,675 | `edf543abcff088f94779fa1ec81096867fe5bff06b835da8e45c9c5b0e4d5269` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `vde2-2.3.3-10-x86_64.pkg.tar.zst` | extra | 219,827 | `deb9c99fc2334c9410ccf7ac8af68ffb1846df9eb6c02f523c15403052ef1f37` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `wolfssl-5.9.4-1-x86_64.pkg.tar.zst` | extra | 1,270,947 | `fb71ad533b615c9e58772a05a65490c7ff1288c9109f9a03c2c191bfeadf69e4` | `62CC73F884E52957B2FDD8839B7A287D9A2EC608` | `David Runge <dvzrv@archlinux.org>` |
| `busybox-1.36.1-4-x86_64.pkg.tar.zst` | extra | 872,623 | `14b14151bbc901c6e0c7cbb21fa73db2540df91cdea2a0ff1caf20be2cd8c333` | `F00B96D15228013FFC9C9D0393B11DAA4C197E3D` | `Christian Heusel (gromit packager key) <gromit@archlinux.org>` |

## Repeat outline

1. Create a disposable directory under `~/.cache` (not `/tmp`). Download the 18
   pinned package archives and `.sig` files from
   `https://geo.mirror.pkgbuild.com/<repo>/os/x86_64/`, verify each with
   `pacman-key --verify`, and extract QEMU and static busybox. Boot the local
   readable host kernel with a minimal busybox initramfs containing the host
   `overlay` module and a disposable 4 GiB ext4 guest disk.
2. Copy the read-only `vibe-rootfs` into scratch; replace only its
   `/usr/local/bin/vibe` in the copy with the designated binary
   (`0d63c3d4…b3e484`); create the runtime tar with root ownership except the
   three Dockerfile-intended `65532:65532` paths. Copy the host Docker/Compose
   binaries and their libraries into the guest OS; include the repo
   `deploy/compose.yaml`, the exact override above, synthetic `.env`, the
   runtime tar, and a busybox guest init.
3. In the guest, start `containerd` and `dockerd` with the flags above, wait for
   `docker info`, import the local tar as `local/vibe-runtime:smoke`, run
   `docker compose -f compose.yaml -f smoke.override.yaml config --quiet`, then
   `create`/`start`, inspect the container and fresh volume, run the Git and
   read-only/tmpfs probes through `docker compose run --rm --no-deps -T`, run
   `compose down`, recreate a container on the same volume to verify the commit,
   and finally `compose down --volumes`. Assert the markers above, power off the
   guest, and delete all scratch and processes.

## Limits and non-claims

- **No full release build or installation claim.** This is not a `Dockerfile`
  build, image build, release image, registry pull, or complete `docker compose
  up` installation. The image was synthesized by importing a prior local rootfs
  with a replaced prebuilt binary and explicit `docker import` config; it does
  not verify `rust:1.99.1-trixie` build stages, apt/libclang, `cargo build
  --release --locked`, V8 prebuilt download, `third-party-licenses.sh`,
  conditional `LICENSE`, distroless base image layers/digests, build-time
  `prlimit` RUN check, image labels, or Dockerfile copy provenance. The binary is
  the supplied debug binary, not a release-profile binary.
- **Compose scope:** actual `vibe` service hardening and volume definitions from
  `deploy/compose.yaml` were used, but Postgres and proxy, their images,
  healthchecks, first-start config script, Caddy TLS, storage workflows, OIDC,
  browser, and `vibe serve` were not started. The override list above records
  every runtime difference. `ca/` and `storage/` were synthetic empty bind
  directories with permissive scratch ownership; Storage registration and data
  writes were not exercised.
- **Docker/guest substrate:** Docker Engine/Compose binaries were copied from
  the host (host versions 29.10.1 / 5.8.1) into a Debian-derived guest
  filesystem, not installed from fresh guest distro packages; the guest kernel
  used the host's readable 7.3.10 vmlinuz/modules under KVM (a separate guest
  instance, not a different kernel version); Docker daemon ran as root inside
  the guest with host-style bridge/iptables disabled and containers used
  `network_mode: none`. No network/bridge/iptables/port-publishing behavior,
  rootless Docker, Docker BuildKit, production host filesystem, seccomp/AppArmor
  policy internals, hostile container escape, external network, real
  credentials, source upload or publication was tested. The guest had no network
  device at all.
- The host Docker socket was inaccessible to the user and was not used; no sudo
  or host system changes were made. Scratch cleanup removed synthetic image tar,
  guest disk/data-root, package downloads and test artifacts.

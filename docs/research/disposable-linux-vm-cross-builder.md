# Disposable Linux VM proof and two-Builder trial (#52)

**Verified on Linux x64 glibc on 2026-12-26. This is a real KVM guest with a
separate Linux kernel, not a second physical host and not a container.**
The guest ran on the same physical host under QEMU/KVM. A container
(Docker or rootless Podman) would share the host kernel and could not stand
in for this test. Cross-physical-host behavior, a second network path and an
external Git host remain unverified.

## What ran

- Host: `Linux 7.3.10-5-omarchy x86_64`.
- Guest kernel: `Linux 7.3.11-arch1-2 x86_64` from the official Arch
  `linux-7.3.11.arch1-2` package.
- Hypervisor: `QEMU emulator version 11.2.0` from the official Arch
  `qemu-system-x86-11.2.0-1` package, `/dev/kvm`, `-accel kvm -cpu host`.
- Product binary: a copy of the verified debug `vibe 0.1.11` binary at
  `8873f517` product code, SHA-256
  `e47040909826a3b8f2b4e53c75f7a3930837c743e43d7eac763edda3cd291fa1`.
  The later test-only commit `09863dae` does not change product code.
  The guest received a **stripped copy** of that binary: 130,960,728 bytes,
  SHA-256 `db0c1d5d112ff27bfbda4e5a8fdb6ec0470b04c2e5154660cfa06d97d4134784`,
  reporting `vibe 0.1.11`. The original verified binary was untouched.
- Resources: one CPU (`taskset -c 0`), low priority (`nice -n 19`), systemd
  user scope capped at **4 GiB**, scratch disk capped at **3 GiB** under
  `~/.cache/issue52-vm-run.*` (never tmpfs), one guest at a time, 300 s outer
  timeout. Observed scratch peak was 1,301,732,479 bytes (about 1.21 GiB).
  The minimal phase-1 initramfs was about 927 KiB; the full phase-2
  initramfs was 139,585,938 bytes (about 133.1 MiB). Guest RAM was 512 MiB
  in phase 1 and 1,536 MiB in phase 2. Scratch peak remained below the 3 GiB
  cap.
- All temporary Postgres data, TLS test keys, synthetic credentials,
  projects, initramfs trees, logs and package caches were under the scratch
  directory. That directory was removed after the successful run, and no
  smoke process was left running. The retained local summary log is
  `/home/irvingou/.cache/issue52-vm-smoke.log`.

No sudo, system package install, package publication, external upload or
host network configuration change was made. The host account's normal
credentials, home configuration and SSH material were not copied into the
guest; the guest initramfs contained only explicitly selected public runtime
files, a generated public test CA certificate and synthetic test data.

## Phase 1: separate kernel and single restricted endpoint

The phase-1 guest booted with direct `-kernel`/`-initrd` boot using the
verified Arch kernel, a single selected e1000 module and a static verified
Arch `busybox` init. QEMU used `-nodefaults`, one explicit `-device e1000`
and:

```text
-netdev user,id=n0,restrict=on,guestfwd=tcp:10.0.2.100:80-cmd:<wrapper>
```

where `<wrapper>` only ran `socat - TCP:127.0.0.1:<ephemeral-test-port>`.
The host test HTTP server was bound only to `127.0.0.1`. The guest
configured `eth0 10.0.2.15/24` and gateway `10.0.2.2` with busybox.

Observed serial evidence:

```text
GUEST_UNAME=Linux 7.3.11-arch1-2 x86_64 GNU/Linux
GUEST_NET_DEVICES=eth0,lo,
GUEST_FWD_WGET_RC=0
GUEST_FWD_RESPONSE=GUEST_FWD_OK
GUEST_FWD_OK=true
DIRECT_HOST_BLOCKED=true
PHASE1_DONE
```

The host observed exactly one `REQUEST /` at the loopback test endpoint;
the wrapper was invoked once and exited with status 0. The guest's direct
request to `http://10.0.2.2:<test-port>/` failed, confirming that only the
single explicit guestfwd rule was reachable; there was no hostfwd, TAP,
bridge or external route.

## Phase 2: guest Builder and hosted source trial

The host started a disposable local Postgres 18.6 on `127.0.0.1`, then
`vibe serve --domain npm52.test --listen 127.0.0.1:<port> --stand-in-sign-in`
with a generated synthetic test CA, wildcard test certificate for
`*.npm52.test` and `api.npm52.test`, and a synthetic installation secret.
No OIDC provider or real identity was used. Host Builder `dana` in `builders`
signed in, created `npm52-source` from the template with the synthetic
`blackbox/fixtures/npm_cpu.ts` index, and committed it as
`b359692f0881f77c66ccf793feb58fca4a197a35`.

Host Builder evidence:

- `vibe deploy --project ... --json` without consent exited `3` with
  `source-upload-confirmation-required` and a `create-` confirmation; the
  Application was absent from `vibe applications --json`.
- Approved `vibe deploy --allow-source-upload --confirm-source ...` exited
  `0` and created Version `1` with `created: true` and the commit above.
- `vibe contributors add npm52-source --user grace --json` added guest
  Builder `grace` as a Contributor.

The full guest initramfs contained only selected public runtime files:
Arch busybox, the selected e1000 kernel module, host Git 2.56.1 with
`git-core`, Node 26.15.1 with its shared libraries, `prlimit` from util-linux
2.42.4 with its libraries, the public workspace `node_modules` and SDK/
fixture files, the generated public test CA certificate, and the stripped
copy of the verified `vibe` binary. It contained no disk image and no host
mount. QEMU phase 2 used `-m 1536M -smp 1` and the same `restrict=on` single
guestfwd rule mapped to guest port `443`, with the host wrapper connecting
only to the loopback TLS server port.

Guest Builder `grace` in `builders` signed in over the synthetic CA using
`--domain npm52.test --resolve 10.0.2.100` and `vibe`'s HTTPS client. The
guest ran only the installed runtime copy of `vibe`, Git and Node:

```text
GUEST_VIBE_VERSION=vibe 0.1.11
GUEST_CLONE_HEAD=b359692f0881f77c66ccf793feb58fca4a197a35
GUEST_CLONE_CLEAN=true
GUEST_CLONE_FIXTURE_MATCH=true
GUEST_NEW_COMMIT=cb6b50cb2fe245c4c1d3ec28d5bda8ff0a7c1bd1
GUEST_COMMIT_CLEAN=true
GUEST_UNAPPROVED_EXIT=3
GUEST_CONFIRMATION_OK=true
GUEST_DEPLOY_VERSION=2
GUEST_DEPLOY_COMMIT=cb6b50cb2fe245c4c1d3ec28d5bda8ff0a7c1bd1
GUEST_DEPLOY_OK=true
PHASE2_DONE
```

The blank guest checkout came from `vibe clone npm52-source` against the
platform API; the host project was not injected into the guest. The guest
Builder edited `src/index.ts` after cloning, committed the synthetic update,
received the normal `source-upload-confirmation-required` refusal, approved
with the returned confirmation, and deployed Version `2`.

Final host verification after the guest shut down:

```text
host_push_count=2
host_push_v1=b359692f0881f77c66ccf793feb58fca4a197a35:dana
host_push_v2=cb6b50cb2fe245c4c1d3ec28d5bda8ff0a7c1bd1:grace
host_version_count=2
host_serving_version=2
```

`vibe pushes npm52-source --json` listed exactly two pushes, one for each
commit with the correct contributing Builder attribution; `vibe versions`
listed Version 1 by `dana` and Version 2 by `grace`; `vibe applications`
showed Version 2 serving. The guest could reach the platform only through
the single restricted guestfwd endpoint; no external network, SSH, browser
session, real OIDC provider or external Git remote participated.

## Verified package manifest

All packages and detached `.sig` files were fetched over HTTPS from
`https://geo.mirror.pkgbuild.com` and checked with the local pacman keyring
(`archlinux-keyring 20260909-1`) before extraction. Every check returned
`Good signature` and non-revoked signer keys. Arch repository indexes have
no detached `.db.sig` on the mirror, so the signed package archives, not the
index, were the trust anchor. Signers with personal alias UIDs sometimes
show marginal/unknown on those aliases, while their `@archlinux.org` UID is
`[full]`; `pacman-key --verify` returned success for every package below.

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
| `linux-7.3.11.arch1-2-x86_64.pkg.tar.zst` | core | 158,816,677 | `a26197d0d41e819ac89554e80f9383137c5e7e8441145ac5bd81e28d14beec82` | `05C7775A9E8B977407FE08E69D4C5AA15426DA0A` | `Frederik Schwan <frederik@tty42.de>` |
| `busybox-1.36.1-4-x86_64.pkg.tar.zst` | extra | 872,623 | `14b14151bbc901c6e0c7cbb21fa73db2540df91cdea2a0ff1caf20be2cd8c333` | `F00B96D15228013FFC9C9D0393B11DAA4C197E3D` | `Christian Heusel (gromit packager key) <gromit@archlinux.org>` |

Total compressed download size for the 19 packages was 181,304,143 bytes
(172.90 MiB). Only selected files were extracted into the guest initramfs;
the full Linux package was not included.

## Repeat outline

1. Create a disposable directory under `~/.cache` (not tmpfs), fetch the
   pinned HTTPS package and `.sig` pairs above from
   `https://geo.mirror.pkgbuild.com/<repo>/os/x86_64/`, and verify every
   archive with `pacman-key --verify` against the local keyring. Extract
   QEMU and its dependency libraries, the Linux `vmlinuz` and selected
   e1000 module, and the static busybox binary.
2. Build a minimal phase-1 initramfs with busybox and e1000. Start a
   loopback-only HTTP endpoint and a wrapper that only runs `socat - TCP:
   127.0.0.1:<port>`. Boot QEMU with KVM, `-nodefaults`, explicit e1000,
   `-netdev user,id=n0,restrict=on,guestfwd=tcp:10.0.2.100:80-cmd:<wrapper>`,
   `-kernel`, `-initrd`, `-append "console=ttyS0 rdinit=/init panic=-1"`,
   and `-L <qemu-root>/usr/share/qemu`. Assert the guest kernel differs from
   the host, guestfwd succeeds, direct host access through `10.0.2.2` fails,
   and the host endpoint receives exactly one request.
3. Generate a transient test CA and wildcard certificate for
   `*.npm52.test`/`api.npm52.test`; start disposable Postgres and `vibe
   serve --stand-in-sign-in` on loopback with the certificate and a fresh
   synthetic installation secret. As host Builder `dana` in `builders`,
   create a template project with `blackbox/fixtures/npm_cpu.ts`, commit it,
   verify the unapproved deploy refusal leaves it absent, then approve and
   deploy Version 1. Add `grace` as a Contributor.
4. Build the full guest initramfs with the selected public runtime files
   and the stripped `vibe` copy, no host mounts. Map guestfwd port `443` to
   the host loopback TLS port with the same fixed loopback wrapper. Inside
   the guest, sign in as synthetic `grace` in `builders` over the synthetic
   CA, clone `npm52-source` into a new directory, verify the cloned commit,
   clean checkout and fixture bytes, edit `src/index.ts`, commit, take the
   `source-upload-confirmation-required` refusal, approve the source upload,
   and deploy Version 2.
5. After the guest powers off, verify on the host that `vibe pushes` lists
   exactly two pushes with the right commit and Builder attribution,
   `vibe versions` lists Version 1 by `dana` and Version 2 by `grace`, and
   `vibe applications` reports Version 2 serving. Stop Postgres, the TLS
   server and any wrapper, and remove the entire scratch directory, including
   generated keys, credentials, synthetic secrets, initramfs files and logs.

## Limits

- **Same physical host, not a second host.** The guest has its own Linux
  kernel under KVM but shares the physical machine. This does not verify
  second-machine hardware, a second network path, NAT/firewall traversal,
  corporate DNS or real OIDC.
- **VM, not Docker or Podman.** No container runtime was used; containers
  would share the host kernel and would not satisfy the separate-kernel
  requirement.
- **Loopback test transport only.** HTTPS used a generated test CA and
  wildcard test certificate; sign-in used the development stand-in with
  synthetic identities `dana` and `grace`. No real credentials, private
  keys or host home/SSH files entered the guest. No external network,
  registry, upload or publication was contacted. Only one explicit
  guestfwd endpoint was exposed; there were no inbound forwards, TAP devices
  or external routes.
- **API clone path, not native Git over HTTPS.** The guest's `vibe clone`
  used the signed-in platform API. Standard `git clone`/Smart HTTP over
  HTTPS from inside the guest was not exercised.
- **Synthetic fixture and pinned local runtime.** The test used
  `npm_cpu.ts` and a small synthetic edit, Git 2.56.1, Node 26.15.1, prlimit
  2.42.4, and public workspace packages copied from the repository
  `node_modules`; no registry dependency install, Vite browser run, Docker/
  Compose run, macOS/Windows run, restart/recovery cycle or published
  release archive was tested. The binary was a stripped debug build, not a
  release artifact.
- **Keyring version.** The local `archlinux-keyring 20260909-1` was older
  than the latest official package at the time; all selected signer keys
  were accepted as `Good signature` and none were revoked. Package versions
  are pinned to those available on `geo.mirror.pkgbuild.com` on 2026-12-26.

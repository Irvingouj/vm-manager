# The platform's image (blackbox/CONTRACT.md, "Installing: one image and a
# Compose file: The image"; ADR 0015). Built with `docker build .` and
# nothing else on the machine than Docker.
#
# Two stages: the build stage brings the toolchain of rust-toolchain.toml
# and what the build needs (a C compiler and libclang for pg_query; the V8
# prebuilt is downloaded by the first build), builds `vibe` in the release
# profile with the lock file honoured, and writes the notices of what it is
# built from (scripts/third-party-licenses.sh). The final stage holds the
# program, local Git and prlimit, notices, the program's own LICENSE when
# present, and the C and C++ runtime libraries (distroless
# "cc"): no shell, no package manager, no compiler, no source.
#
# The registry, the git checkouts and the target folder are BuildKit cache
# mounts, so that a second build is quick and none of it is in a layer.

# The version of crates/vibe, as the first line of `vibe --version` says it
# (`vibe <version>`). The build fails when the two differ, so that the
# image's version label cannot drift from the program.
ARG VIBE_VERSION=0.1.10

FROM rust:1.99.1-trixie AS build
ARG VIBE_VERSION

# libclang for pg_query's bindgen. (The notices' script reads `cargo
# metadata` with perl's JSON::PP, which the image has.)
RUN apt-get update \
 && apt-get install --yes --no-install-recommends clang libclang-dev git util-linux \
 && rm -rf /var/lib/apt/lists/*

RUN dpkg --compare-versions "$(git version | cut -d' ' -f3)" ge 2.45 \
 && /usr/bin/prlimit --as=536870912 --fsize=67108864 --cpu=10 --core=0 -- /usr/bin/git --no-lazy-fetch --version

# Debian's local Git plumbing is built into git. Supply its dashed names
# without copying remote transports, shell scripts, templates or hooks.
RUN <<'EOF'
set -eu
mkdir -p /runtime/usr/lib/git-core /runtime/usr/share/doc
for cmd in receive-pack upload-pack pack-objects index-pack unpack-objects rev-list update-ref maintenance gc; do
    git --list-cmds=builtins | grep -Fxq "$cmd"
    ln -s ../../bin/git "/runtime/usr/lib/git-core/git-$cmd"
done
# Use distroless's glibc and loader. Keep each other dependency under
# its SONAME in Debian's architecture-specific library directory.
ldd /usr/bin/git /usr/bin/prlimit > /dependencies
awk '$2 == "=>" && $3 ~ /^\// && $1 != "libc.so.6" {print $3}' /dependencies | sort -u > /libraries
while read -r lib; do
    install -D -m 0644 "$lib" "/runtime/usr/lib/$(basename "$(dirname "$lib")")/$(basename "$lib")"
done < /libraries
for pkg in git util-linux libpcre2-8-0 zlib1g libsmartcols1; do
    install -D -m 0644 "/usr/share/doc/$pkg/copyright" "/runtime/usr/share/doc/$pkg/copyright"
done
cp -Lr /usr/share/common-licenses /runtime/usr/share/
# Docker populates a new named volume from this nonempty private tree.
install -d -m 0700 -o 65532 -g 65532 /runtime/var/lib/vibe/git-data /runtime/var/lib/vibe/git-data/vibe
EOF

# Probe the exact Debian binaries with only the local helper set. The
# final stage checks them again against distroless's loader as nonroot.
RUN --network=none <<'EOF'
set -eu
mkdir /runtime/usr/bin
cp /usr/bin/git /usr/bin/prlimit /runtime/usr/bin/
export GIT_EXEC_PATH=/runtime/usr/lib/git-core GIT_NO_LAZY_FETCH=1
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ALLOW_PROTOCOL=''
probe=$(mktemp -d)
cd "$probe"
(
    PATH=$GIT_EXEC_PATH:/runtime/usr/bin
    prlimit --core=0 -- git --no-lazy-fetch init --bare --template= --initial-branch=main .
    git hash-object -w --stdin </dev/null >objects.list
    git pack-objects --stdout <objects.list >probe.pack
    git index-pack --stdin --strict <probe.pack
    for service in receive-pack upload-pack; do
        "git-$service" --stateless-rpc --advertise-refs . >advertisement
        test -s advertisement
    done
)
cd /
rm -rf "$probe" /runtime/usr/bin
EOF

WORKDIR /build
COPY Cargo.toml Cargo.lock rust-toolchain.toml package-lock.json ./
COPY .cargo/config.toml .cargo/config.toml
COPY crates crates
COPY sdk sdk
COPY vendor vendor
COPY blackbox/Cargo.toml blackbox/Cargo.toml
COPY blackbox/src blackbox/src

# The binary is copied out of the cache mount to /out.
RUN --mount=type=cache,id=vibe-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=vibe-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=vibe-target,target=/build/target \
    set -eu; \
    cargo build --release --locked -p vibe --bin vibe; \
    mkdir -p /out; \
    cp target/release/vibe /out/vibe; \
    first="$(/out/vibe --version | head -n 1)"; \
    if [ "$first" != "vibe ${VIBE_VERSION}" ]; then \
      echo "the Dockerfile's VIBE_VERSION is ${VIBE_VERSION}, but vibe --version says: ${first}" >&2; \
      exit 1; \
    fi

# /out/doc/THIRD-PARTY-LICENSES: the notices of what the program is built
# from, for this target (scripts/third-party-licenses.sh says what they
# hold; the release's archive of the tool for the same target holds the
# same text). /out/doc/LICENSE: the program's own licence, when the
# repository has one. It is read through a read-only mount of the build's
# context, since a COPY of a file that is not there fails the build;
# .dockerignore lets LICENSE in.
COPY deploy/third-party-licenses deploy/third-party-licenses
COPY scripts/third-party-licenses.sh scripts/third-party-licenses.sh
RUN --mount=type=cache,id=vibe-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=vibe-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=vibe-target,target=/build/target \
    --mount=type=bind,source=.,target=/context,readonly \
    set -eu; \
    mkdir -p /out/doc; \
    scripts/third-party-licenses.sh > /out/doc/THIRD-PARTY-LICENSES; \
    if [ -f /context/LICENSE ]; then cp /context/LICENSE /out/doc/LICENSE; fi

# The image: the program, its local tools and notices. distroless's
# "cc" for Debian 13 holds glibc and the C and C++ runtime libraries (the
# build stage's Debian), no shell and no package manager; pinned by digest.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:cb87acc574abe719b6e5c547384defa2f7b1f24af9605d3f618cf852495d8be2
ARG VIBE_VERSION
LABEL org.opencontainers.image.source="https://github.com/Irvingouj/vm-manager" \
      org.opencontainers.image.version="${VIBE_VERSION}" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.title="vibe" \
      org.opencontainers.image.description="The platform program: vibe serve"
ENV MALLOC_MMAP_THRESHOLD_=32768
COPY --from=build /runtime/ /
COPY --from=build /usr/bin/git /usr/bin/git
COPY --from=build /usr/bin/prlimit /usr/bin/prlimit
COPY --from=build /out/vibe /usr/local/bin/vibe
# THIRD-PARTY-LICENSES, and LICENSE when the repository has one.
COPY --from=build /out/doc/ /usr/share/doc/vibe/
# A user that is not root, given as a number (distroless's "nonroot").
USER 65532:65532
# Check the actual runtime loader, limits wrapper and Git option support.
RUN ["/usr/bin/prlimit", "--core=0", "--", "git", "--no-lazy-fetch", "--version"]
ENTRYPOINT ["vibe"]
CMD ["serve"]

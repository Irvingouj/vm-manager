#!/usr/bin/env bash
# Tries a packed tool as a Builder would, on the machine it was built for
# (blackbox/CONTRACT.md, "The first release: The workflow"): the release
# workflow runs it on Linux and on macOS before anything is published.
#
#   scripts/try-tool.sh --archive <folder>/vibe-<v>-<target>.tar.gz [--npm]
#
# 1. unpacks the archive in a folder of its own with the system's tar, and
#    the unpacked vibe must say `vibe <the package's version>` first;
#    with --npm, packs it with scripts/npm-tool/pack.mjs, installs the two
#    local tarballs offline in a private project with a disposable npm
#    home/config/cache, and requires the installed launcher's version to
#    match; every tool command below then uses that installed launcher;
# 2. makes a project from the template (`vibe new`) and installs its
#    packages (`npm install`; needs Node 22 or later and the npm registry);
# 3. sends it one request on this machine (`vibe request --as outsider /`),
#    which downloads the local run's Postgres 18 into the folder of 1;
# 4. starts an installation on loopback for the check to ask, with that
#    Postgres and `vibe serve --stand-in-sign-in` (development only, never
#    an installation of anyone's), signs the tool in to it, and runs
#    `vibe check` on the project, which must pass.
# Everything is made in one temporary folder, which is removed at the end
# with the processes it started; the tool's credential and the downloaded
# Postgres are kept there too (XDG_CONFIG_HOME, XDG_DATA_HOME), so nothing
# of the user's own is read or changed.
set -euo pipefail

# refuse: "try-tool: <words>" on standard error, then exit 1.
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

usage() {
  echo "usage: scripts/try-tool.sh --archive <vibe-<version>-<target>.tar.gz> [--npm]" >&2
  exit 2
}

archive=""
npm_tool=no
while [ "$#" -gt 0 ]; do
  case "$1" in
    --archive)
      [ "$#" -ge 2 ] && [ -n "$2" ] || usage
      archive="$2"
      shift 2
      ;;
    --npm)
      npm_tool=yes
      shift
      ;;
    *) usage ;;
  esac
done
[ -n "$archive" ] || usage
case "$archive" in /*) ;; *) archive="$(pwd)/$archive" ;; esac
[ -f "$archive" ] || refuse "$archive is not there (or is not a file): nothing was tried"

cd "$(dirname "$0")/.."
package="$(scripts/package-version.sh)"

# A short path: Postgres's socket path must stay under about 100 bytes.
work="$(mktemp -d /tmp/vibe-try.XXXXXX)"
serve_pid=""
pg_bin=""
finish() {
  if [ -n "$serve_pid" ]; then
    kill "$serve_pid" 2>/dev/null || true
    wait "$serve_pid" 2>/dev/null || true
  fi
  if [ -n "$pg_bin" ] && [ -f "$work/pg/postmaster.pid" ]; then
    "$pg_bin/pg_ctl" -D "$work/pg" -m immediate -w -t 60 stop >/dev/null 2>&1 || true
  fi
  rm -rf "$work"
}
trap finish EXIT
export XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME"

step() { echo "== try-tool: $*"; }

# The archive must hold exactly one folder, named as the archive is without
# .tar.gz (vibe-<the package's version>-<target>), with an executable vibe
# in it; anything else is refused, saying what was found, before anything
# is started.
step "unpack $(basename "$archive")"
file_name="$(basename "$archive")"
case "$file_name" in
  "vibe-$package-"?*.tar.gz) folder="${file_name%.tar.gz}" ;;
  *) refuse "$file_name is not named vibe-$package-<target>.tar.gz (the package's version is $package): nothing was tried" ;;
esac
if ! tar -tzf "$archive" >"$work/listing" 2>"$work/listing.err"; then
  refuse "$archive is not a gzip'd tar ($(head -n 1 "$work/listing.err")): nothing was tried"
fi
if [ -z "$(awk 'NF' "$work/listing")" ]; then
  refuse "$file_name holds nothing tar can list: it is not a gzip'd tar of the tool, or an empty one; nothing was tried"
fi
if grep -E -q -e '^/' -e '(^|/)\.\.(/|$)' "$work/listing"; then
  refuse "$file_name holds a path outside its folder (absolute, or with ..): nothing was tried"
fi
tops="$(sed -e 's|^\./||' -e 's|/.*$||' "$work/listing" | awk 'NF' | sort -u)"
if [ "$tops" != "$folder" ]; then
  refuse "$file_name must hold exactly one folder, $folder/, and holds at its top: $(printf '%s' "$tops" | tr '\n' ' ' | sed 's/ $//'); nothing was tried"
fi
mkdir "$work/unpacked"
tar -xzf "$archive" -C "$work/unpacked"
vibe="$work/unpacked/$folder/vibe"
if [ -L "$vibe" ] || [ ! -f "$vibe" ] || [ ! -x "$vibe" ]; then
  refuse "$file_name holds no executable file $folder/vibe (it holds: $(sed -e 's|^\./||' "$work/listing" | tr '\n' ' ')): nothing was tried"
fi
said="$("$vibe" --version 2>/dev/null)" || refuse "$folder/vibe --version failed: nothing was tried"
first="${said%%$'\n'*}"
echo "$first"
[ "$first" = "vibe $package" ] || refuse "the unpacked vibe says \"$first\" first, not \"vibe $package\": nothing was tried"

if [ "$npm_tool" = yes ]; then
  # Everything npm writes stays under $work, and env -i passes only what the
  # packer, npm and the launcher need: no inherited npm credentials, user or
  # global config, cache, or arbitrary environment.
  npm_env="$work/npm-env"
  mkdir -p "$npm_env/home" "$npm_env/tmp" "$npm_env/cache"
  : >"$npm_env/user.npmrc"
  : >"$npm_env/global.npmrc"
  pack_out="$work/npm-pack"

  step "pack the unpacked tool for npm"
  if ! env -i \
    PATH="$PATH" \
    HOME="$npm_env/home" \
    TMPDIR="$npm_env/tmp" TMP="$npm_env/tmp" TEMP="$npm_env/tmp" \
    npm_config_userconfig="$npm_env/user.npmrc" \
    npm_config_globalconfig="$npm_env/global.npmrc" \
    npm_config_cache="$npm_env/cache" \
    npm_config_offline=true \
    npm_config_ignore_scripts=true \
    npm_config_update_notifier=false \
    node scripts/npm-tool/pack.mjs "$work/unpacked/$folder" "$pack_out"; then
    refuse "packing the unpacked tool for npm failed: nothing was tried"
  fi

  step "install the private npm tool"
  install_dir="$work/npm-install"
  mkdir -p "$install_dir"
  printf '{"private":true}\n' >"$install_dir/package.json"
  if ! (
    cd "$install_dir"
    env -i \
      PATH="$PATH" \
      HOME="$npm_env/home" \
      TMPDIR="$npm_env/tmp" TMP="$npm_env/tmp" TEMP="$npm_env/tmp" \
      npm_config_userconfig="$npm_env/user.npmrc" \
      npm_config_globalconfig="$npm_env/global.npmrc" \
      npm_config_cache="$npm_env/cache" \
      npm_config_offline=true \
      npm_config_ignore_scripts=true \
      npm_config_update_notifier=false \
      npm install --offline --ignore-scripts --no-audit --no-fund \
        "$pack_out/tool.tgz" "$pack_out/native.tgz"
  ); then
    refuse "installing the private npm tool failed: nothing was tried"
  fi

  vibe="$install_dir/node_modules/.bin/vibe"
  if [ ! -x "$vibe" ]; then
    refuse "the private npm installation left no executable $vibe: nothing was tried"
  fi
  step "check the installed npm launcher's version"
  said="$(
    env -i \
      PATH="$PATH" \
      HOME="$npm_env/home" \
      TMPDIR="$npm_env/tmp" TMP="$npm_env/tmp" TEMP="$npm_env/tmp" \
      "$vibe" --version 2>/dev/null
  )" || refuse "the installed npm vibe --version failed: nothing was tried"
  first="${said%%$'\n'*}"
  echo "$first"
  [ "$first" = "vibe $package" ] || refuse "the installed npm vibe says \"$first\" first, not \"vibe $package\": nothing was tried"
fi

step "vibe new"
cd "$work"
"$vibe" new hello
cd "$work/hello"
step "npm install"
npm install --no-audit --no-fund

step "vibe request --as outsider / (downloads the local run's Postgres)"
"$vibe" request --as outsider / | tee "$work/answer"
grep -q 'Hello, outsider' "$work/answer" || refuse "the project's page did not greet outsider"

# A free port of loopback, as the system gives one.
free_port() {
  node -e 'const s = require("net").createServer(); s.listen(0, "127.0.0.1", () => { console.log(s.address().port); s.close(); });'
}

step "an installation on loopback for vibe check (Postgres 18, vibe serve --stand-in-sign-in)"
pg_bin="$(echo "$XDG_DATA_HOME"/vibe/postgres/*/bin)"
[ -x "$pg_bin/initdb" ] || refuse "vibe request left no Postgres in $XDG_DATA_HOME/vibe/postgres"
"$pg_bin/initdb" -D "$work/pg" -U postgres -A trust -E UTF8 --no-sync >"$work/initdb.log" 2>&1 \
  || { cat "$work/initdb.log" >&2; refuse "initdb failed"; }
pg_port="$(free_port)"
mkdir "$work/sock"
"$pg_bin/pg_ctl" -D "$work/pg" -l "$work/pg.log" -w -t 60 \
  -o "-p $pg_port -k $work/sock -c listen_addresses=127.0.0.1 -c fsync=off" start >/dev/null \
  || { cat "$work/pg.log" >&2; refuse "Postgres did not start"; }

domain="vibe-try.test"
port="$(free_port)"
key="$(openssl rand -base64 32)"
VIBE_DATABASE_URL="postgres://postgres@127.0.0.1:$pg_port/postgres" VIBE_SECRET_KEY="$key" \
  "$vibe" serve --domain "$domain" --listen "127.0.0.1:$port" --stand-in-sign-in \
  --public-scheme http 2>"$work/serve.log" &
serve_pid=$!
key=""

now_ms() { node -p '(process.hrtime.bigint() / 1000000n).toString()'; }

# Cap each probe and delay at the time left, in fractional seconds.
readiness_limit() {
  local now left
  kill -0 "$serve_pid" 2>/dev/null || { cat "$work/serve.log" >&2; refuse "vibe serve ended"; }
  now="$(now_ms)"
  left=$((deadline - now))
  ((left > 0)) || { cat "$work/serve.log" >&2; refuse "vibe serve did not answer within 120 seconds"; }
  ((left <= $1)) || left=$1
  printf -v limit '%d.%03d' "$((left / 1000))" "$((left % 1000))"
}

start="$(now_ms)"
deadline=$((start + 120000))
while true; do
  readiness_limit 2000
  if curl -fsS --max-time "$limit" -H "Host: api.$domain" "http://127.0.0.1:$port/v1/installation" >/dev/null 2>&1; then
    break
  fi
  readiness_limit 1000
  sleep "$limit"
done

step "vibe sign-in (the stand-in), vibe check"
"$vibe" sign-in --domain "$domain" --connect "127.0.0.1:$port" --stand-in-user try-tool-builder
"$vibe" check
step "vibe $package of $(basename "$archive") works"

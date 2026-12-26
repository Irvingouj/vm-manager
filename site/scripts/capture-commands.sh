#!/usr/bin/env bash
# Writes content/commands.md from the help of a built `vibe` (its path is the
# first argument). Run it again after a release changes the tool's commands:
#   site/scripts/capture-commands.sh target/release/vibe
set -euo pipefail
B="$1"
OUT="$(cd "$(dirname "$0")/.." && pwd)/content/commands.md"

sec() { printf '\n## %s\n\n' "$1"; if [ -n "${2:-}" ]; then printf '%s\n\n' "$2"; fi; }
cmd() {
  printf '### `vibe %s`\n\n```text\n' "$*"
  "$B" "$@" --help | sed 's/ *$//'
  printf '```\n\n'
}

{
  printf "# The tool's commands\n\n"
  printf 'Every command of the tool `vibe` %s, as `vibe <command> --help` prints it. `vibe --help` lists them all; that list and the exit codes are at the end of this page.\n' "$("$B" --version | head -n 1 | cut -d' ' -f2)"
  sec "Signing in"
  for c in sign-in sign-out whoami; do cmd "$c"; done
  sec "The agent interface"
  cmd mcp
  sec "Making an Application"
  for c in new docs check generate; do cmd "$c"; done
  cmd sdk; cmd sdk update
  sec "Resources"
  for c in capabilities resources pull outbound secrets limits retention; do cmd "$c"; done
  sec "Running it on your computer"
  cmd dev; cmd request; cmd local
  for c in operation-log change-history reset; do cmd local "$c"; done
  sec "Hosted Git"
  for c in clone source-target push pushes; do cmd "$c"; done
  sec "Deploying" 'Before each `vibe deploy` or `vibe push`, run `vibe source-target --json` (add `--application <name>` for a plain Git repository). Show the Builder the installation, User, Application, commit and the built-in Git destination. Ask for approval to upload the entire reachable Git history of the project repository (the project must be its working-tree root; a project inside a larger repository is refused), including deleted files and history beyond the project commit. All Contributors can read hosted source; built-in Git is the only destination and Git remotes that employees use independently are outside the platform. Only after approval pass both `--allow-source-upload --confirm-source <confirmation>` for this invocation. A `create-` confirmation authorizes creation only. Ask separately for `--allow-data-loss`. A push can survive a failed deployment. After a lost reply, check `vibe pushes <name>`, the hosted Git ref and `vibe versions <name>` before asking again. A new command may record another push.'
  for c in deploy versions drift go-back logs delete; do cmd "$c"; done
  sec "Scheduled and background work"
  cmd jobs
  for c in run schedule list pause resume cancel; do cmd jobs "$c"; done
  sec "Sharing and Contributors"
  for c in applications show share unshare contributors; do cmd "$c"; done
  cmd contributors add; cmd contributors remove
  cmd groups
  sec "For Platform administrators" '`vibe serve` is the program the image runs; `vibe setup` is run inside the installation'"'"'s container: `docker compose exec vibe vibe setup`.'
  cmd serve; cmd setup; cmd setup administrator; cmd admin; cmd admin connect-oidc
  cmd admin administrators; cmd admin administrators add; cmd admin administrators remove
  for c in applications drift disable enable restore operation-log; do cmd admin "$c"; done
  cmd admin outbound; cmd admin outbound add; cmd admin outbound remove
  cmd admin secret; cmd admin secret set; cmd admin secret remove
  cmd admin limits; cmd admin limits set; cmd admin limits reset
  cmd admin retention; cmd admin retention set; cmd admin retention reset
  cmd admin resources; cmd admin resource
  for c in register logins edit location remove; do cmd admin resource "$c"; done
  for c in grant revoke grants; do cmd admin "$c"; done
  cmd admin group
  for c in create show describe members remove; do cmd admin group "$c"; done
  cmd admin group members add; cmd admin group members remove
  cmd admin directory-groups
  sec "Every command and the exit codes"
  printf '```text\n'
  "$B" --help
  printf '```\n'
} > "$OUT"

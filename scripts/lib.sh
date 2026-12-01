# What the release scripts that are run in place share. Not a program: a
# script sources it by its path beside the script, before any `cd`:
#
#   . "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
#
# Sourced by scripts/package-tool.sh and scripts/try-tool.sh, which the
# release workflow and the release tests run from a checkout
# (.github/workflows/release.yml, "Pack it" and "Unpack it and try it";
# blackbox/src/release.rs run_script_with, blackbox/tests/release_try_tool.rs
# try_tool). Not by scripts/third-party-licenses.sh, which the Dockerfile
# copies into the image's build stage alone (Dockerfile, the line
# `COPY scripts/third-party-licenses.sh`; .dockerignore lets in no other
# script), so it keeps its own helpers.

# refuse <words>...: says the words on standard error after the name of the
# script that sourced this file ("package-tool: ..." for
# scripts/package-tool.sh), and ends the script with 1.
refuse() {
  echo "$(basename "$0" .sh): $*" >&2
  exit 1
}

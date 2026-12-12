# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Updating a project's SDK

After upgrading the tool, run `vibe sdk update` in an existing project, then `vibe check`. There is no need to create a second project and copy its SDK. The command installs the tool's own SDK with npm, with lifecycle scripts disabled. It leaves your source and `tsconfig.json` alone. Commit the new tarball in `.vibe/packages/` together with `package.json` and `package-lock.json`.

The SDK's version and file name now identify its contents. Earlier releases all used `0.0.0`. `vibe check` reports a different compatible SDK as a note and refuses an incompatible major version before running its tooling. A difference alone does not tell you which SDK is newer.

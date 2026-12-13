# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Updating a project's SDK

After upgrading the tool, run `vibe sdk update` in an existing project, then `vibe check`. There is no need to create a second project and copy its SDK. The command installs the tool's own SDK with npm, with lifecycle scripts disabled. It leaves your source and `tsconfig.json` alone. Commit the new tarball in `.vibe/packages/` together with `package.json` and `package-lock.json`.

The SDK's version and file name now identify its contents. Earlier releases all used `0.0.0`. `vibe check` reports a different compatible SDK as a note and refuses an incompatible major version before running its tooling. A difference alone does not tell you which SDK is newer.

## Application Secrets

An Application can now call an approved HTTPS service with a Bearer token or API key kept by the platform. After `vibe sdk update`, declare `secrets: ["speech"]` in the Manifest and call `ctx.user().secret("speech").fetch(url, init)`. The destination must match the registered host and port and pass the usual outbound rules. Credentialed calls stop at the first redirect.

A Platform administrator sets, rotates or removes a Secret with `vibe admin secret set` or `remove`. `vibe secrets <application>` shows the metadata to the Application's Contributors and Platform administrators. Values are sealed under the installation key, cannot be read back and are unavailable in local runs. See [Call a service with a Secret](../getting-started.md#call-a-service-with-a-secret).

## Scheduled and background Jobs

Use `vibe jobs schedule` for recurring work, `vibe jobs run` for a one-off, and `ctx.user().enqueue()` to queue work from an Application request. Every Job is bound to the initiating User. The platform checks the authorization and Application access before each attempt, including retries. Jobs use the currently serving Version, so keep the handler compatible with any payloads still queued. See [Run work in the background](../getting-started.md#run-work-in-the-background).

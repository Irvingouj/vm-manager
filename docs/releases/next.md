# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## The guide at the next release (`docs/getting-started.md`)

The guide uses the files of the release it names only, so it says what this release's tool and program do from the release commit on, not before. In that commit these passages go into it, each complete and ready to move. (Steps 2 and 4 already name who the first Platform administrators are with `--administrator-email`: `blackbox/tests/release_page.rs` requires every `vibe` command line of the guide to be one the program has, and the program no longer has `--administrators-group`.)

**Step 4, "Connect OIDC"**: after the sentence "Now `curl https://api.vibe.example.com/v1/installation` says `"sign_in":"oidc"`." comes:

````markdown
### When the ID token does not carry a person's Groups

Microsoft Entra ID leaves the Groups out of the token of a person in more than 200 of them, and Google never puts them in. The platform can then ask the company's directory for them, at each sign-in and renewal. Add one of these to the `connect-oidc` command above:

- **Microsoft Entra ID**: `--directory entra`. The platform asks Microsoft Graph with the person's own access token (`/me/transitiveMemberOf`), so it holds no key of its own; the tool adds the scope `User.Read` to the connection. Without `--directory-ask always`, only the people whose token says their Groups are elsewhere are asked. A Group is named by its object id; its name shows when Graph gives it, which may need a permission your Entra administrator consents to (which one was not checked).
- **Google Workspace**: `--directory google --google-key-file key.json`, with the JSON key of a service account that may read Groups through the Admin SDK's Directory API (scope `https://www.googleapis.com/auth/admin.directory.group.readonly`). With domain-wide delegation, `--google-subject admin@example.com` names the administrator the key acts as. The tool reads the file and sends it once; the platform keeps it sealed and never shows it. A Group is named by its id; memberships through nested Groups are not counted, and Google says a change can take up to 24 hours to show.

The directory is then part of every sign-in. When it does not answer (it cannot be reached, it is late, it answers `5xx` or `429`, or its answer cannot be read), nobody can sign in: the sign-in ends on the platform's page, `502`, saying that the company's directory did not answer, and a session or tool credential due for renewal is answered `503` with `Retry-After` until it answers again. When it refuses (the platform is not allowed to ask), people sign in all the same, with no Groups from the directory, and the installation's page on the Dashboard says what the directory answered.

These steps follow the vendors' documentation; they were not run against a real tenant. Once a member of a Group has signed in (or been renewed), `vibe admin directory-groups --query <name>` (or the Dashboard's Groups page) finds that Group's id by its name, to name it in a Grant; a Group nobody who signed in is in is not listed. The installation's page on the Dashboard counts how each person's Groups were read.
````

**Step 9, "Share it"**: the first sentence, "Let others open it. Share it with a person by their email address (they must have signed in to the installation once), with a Group, or with everyone who can sign in:", becomes:

> Let others open it. Share it with a person by their email address (someone who has not signed in to the installation yet can open it from their first sign-in with that address, when the identity provider vouches for it), with a Group, or with everyone who can sign in:

and after its command block comes:

> `--group` names a Group of the company's directory. When the directory has no Group that fits, a Platform administrator makes a Group of the platform and keeps its members by hand (`vibe admin group create on-call`, `vibe admin group members add on-call --email colleague@example.com`, or the Dashboard's Groups page), and it is named with `--platform-group on-call` wherever a Group is.

## Changes to the SDK

- **A project is type-checked against what the platform serves, not against a browser.** A new project's `tsconfig.json` has `"lib": ["ES2022"]` and `"types": ["@vm/sdk/globals"]` in place of `"lib": ["ES2022", "DOM", "DOM.Iterable"]`. The SDK ships `globals.d.ts`, the declarations of the globals an Application's code has when it runs (`fetch`, `Request`, `Response`, `Headers`, the streams, `URL`, `URLPattern`, `crypto`, the timers, `console` and the rest), taken from TypeScript's own library; what is not served (`WebSocket`, `localStorage`, `document`, `window`, `XMLHttpRequest`, `indexedDB`, ...) is not declared, and neither are the standard's members the platform does not serve on a global it does (`console.table`, `crypto.subtle.deriveKey`, `performance.mark`, ...), so code that names either fails `vibe check` and `vibe deploy` (`Property '...' does not exist on type '...'`) instead of failing in a request.
- **An existing project is not changed** and checks as it did. `vibe check` and `vibe deploy` give it one note, `browser-types`, when its type check loads TypeScript's own browser library (`DOM` or `WebWorker` in `lib`, no `lib` at all, a `tsconfig.json` it `extends`, or `/// <reference lib="dom" />` or `/// <reference lib="webworker" />` in a file). A browser's types brought by a package (`@types/web`) are not seen, and give no note.
  - **A project made by an earlier `vibe new`** holds the SDK of that time, which has no declarations (the note says `"declarations": "not-in-sdk"`). First put this version's SDK in it: (1) run `vibe new` in another folder; (2) copy the `.vibe/packages/vm-sdk-<version>.tgz` it wrote into the project's `.vibe/packages/`; (3) in the project, run `npm install ./.vibe/packages/vm-sdk-<version>.tgz`, by its path: that names it in `package.json` and installs it, where a plain `npm install` keeps the old SDK when the file's name is the same. Then the two lines below.
  - **Then**, edit two lines of `tsconfig.json`: make `"lib"` `["ES2022"]` and add `"types": ["@vm/sdk/globals"]`; run `vibe check` and correct what no longer type-checks, which is what the platform does not serve.
  - These steps were run once on a project made with the earlier template and an SDK without the declarations: the note said `not-in-sdk`, then `in-sdk` after step 3, then nothing after the two lines, and the check passed.

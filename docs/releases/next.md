# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Building and opening an Application

`vibe deploy` and other tool commands now print complete Application URLs, including the port for installations that use a custom HTTPS port. Scripts reading `--json` still receive the hostname.

`vibe dev` prints a link to switch test Users. Bookmark it to return to the chooser, which now shows the local Version running after a rebuild.

New projects made with the default `vibe new` template have a mobile layout, light and dark colours, and a reminder to edit `src/index.ts`. Existing projects and the Vite starter are unchanged.

## Signing in

When the identity provider sends you back, the browser leaves the platform’s callback address before showing a tool confirmation or a refusal such as “No such Application”. The provider’s `code` and `state` no longer appear in the address bar on those pages. If you reload a used link, start sign-in again from the Application or run `vibe sign-in` again.

## Administrator guide

The website's update instructions now link directly to the relevant backup, verification and Storage sections.

## Larger text on narrow screens

The website navigation, documentation search results and local test User chooser now fit a 320 px screen with the text size doubled.

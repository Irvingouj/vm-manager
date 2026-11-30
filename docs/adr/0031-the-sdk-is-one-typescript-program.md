---
status: accepted
---

# The SDK is one TypeScript program, with one error class and the host's words generated into it

Decided by the product owner on 2026-11-29 as part of the goal "one formal mechanism for each concern": the SDK is TypeScript with `strict`; there is one source for its code and its types; it exports one error class with a typed code checked against the host's reasons; wire shapes, limits and constants are defined once or held equal by a test; the template and the fixtures need no casts. Breaking changes to the SDK are allowed and are listed in the release notes. How it is applied below is chosen by the agent, from a design study of the same day.

## Why

Read from the code on 2026-11-29: 1,217 lines of JavaScript that no type checker reads (`tsc` with `checkJs` and `strict` reports 229 errors, 175 of them TS7006, "parameter implicitly has an 'any' type", counted again on 2026-11-29 from the compiler's output; 3 more, TS7031, are the same for a destructured name), beside a hand-written `index.d.ts` of some 500 lines that is a second source and had drifted: the four reasons an outbound request is refused with were not in the type `Refusal`, so the advice the project template gives did not compile without a cast. Two error classes share no base (`Refused`, `OperationFailed`) beside 8 plain `Error` and 22 `TypeError`. The host's words (14 refusal reasons, 16 kinds of failure, 8 limits) were written in Rust, in the declarations, in the contract and in fixtures with nothing holding them equal.

## What is decided

- **One source: `sdk/src/**/*.ts`, compiled by `tsc`, the output committed.** The output sits where the files sit today (`sdk/index.js`, `index.d.ts`, `tooling/main.js`), so the package's layout, the template and what the program packs do not move. A test compiles again and compares every file with what is committed. Nothing runs npm or node when the program is built: `build.rs` packs what the package's `files` names, and no more.
- **The public types are written as types in that program** (`src/types.ts`), not derived from the implementation: they are deliberately narrower than Drizzle's. The implementation is checked against them at one boundary.
- **Kept out, with the reason**: JavaScript with JSDoc and generated declarations (the public types would be unreadable as JSDoc, or stay a second file); shipping `.ts` (a project's own compiler flags would then check the SDK's source, and the tooling runs under plain node from `node_modules`); compiling in `build.rs` (no node at build).
- **One exported error class, `PlatformError`**, made only by the SDK, with `code` (a union of the host's refusal reasons, its kinds of failure and the SDK's own faults), `fix`, the refusal's details where it is a refusal, and `sqlstate` where the database gave one. `Refused` and `OperationFailed` go: Application code tests `error.code`. This is a breaking change of the SDK and is in the release notes. A programmer's mistake (a wrong argument, a body read twice) stays a `TypeError`, as the platform's own classes throw.
- **The host's words have one source, the Rust enums**, each with every word listed once. A test of the crate renders `sdk/src/vocabulary.ts` from them and compares it with the committed file; the SDK's types are mapped over those unions, so a word with no shape, or a shape with no word, does not compile. Until the enums exist, `blackbox/tests/structure_facts.rs` holds the words of the Rust source and of the declarations equal (it does today), and it stays afterwards as a second net.
- **What the SDK decides by hand and the host can decide** moves to the host: whether a statement reads or writes (a lexer of 185 lines beside the host's parser: one operation the host classifies; `query` and `execute` stay accepted, because deployed Versions carry the old SDK in their bundle), and the Manifest's rules (checked once, in Rust, from the literal the tooling extracts). The type numbers come from the generated vocabulary.

## What waits

- The engine's prelude (`crates/vibe/src/engine/prelude.js`) is ADR 0024's. The SDK reads three things of it that cannot change before it can: the marks on a refused or failed `fetch`, the private state of the engine's streams, and how the handler is handed over.
- The order: strict TypeScript file by file from the leaves; the error class; the Rust enums and the generated vocabulary; the Manifest once; the classifying operation; typed wire shapes (ADR 0029 on the host's side); the fixtures' shared helpers.

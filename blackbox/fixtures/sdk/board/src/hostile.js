// What an Application author who writes JavaScript, without the SDK's
// types, may call: each call below is one the types refuse, made here as
// plain JavaScript (no type checker reads this file: the project's
// tsconfig.json has `allowJs` and not `checkJs`). The routes of
// src/index.ts call them, and blackbox/tests/sdk_refusals.rs asserts what
// the SDK and the platform answer. `sdk/check.js` counts this file
// (`boundaries.json`, `hostile`).
import { PlatformError } from "@vm/sdk";

/**
 * A select on `payroll`, which manifest.ts does not declare.
 * @returns {Promise<unknown>}
 */
export function selectUndeclared(ctx, rec, table) {
  return rec.run(ctx.user().db("payroll").select().from(table));
}

/**
 * An insert through `devops`, which manifest.ts declares at read.
 * @returns {Promise<unknown>}
 */
export function insertThroughRead(ctx, rec, table, row) {
  return rec.run(ctx.user().db("devops").insert(table).values(row));
}

/**
 * A select on `devops` as the Application, which acts as itself only on
 * its own database.
 * @returns {Promise<unknown>}
 */
export function selectSharedAsApplication(ctx, rec, table) {
  return rec.run(ctx.app().db("devops").select().from(table));
}

/**
 * A PlatformError made by Application code, with a key of its own.
 * @returns {unknown}
 */
export function constructPlatformError() {
  return new PlatformError(
    Symbol("made up"),
    "no-grant",
    { reason: "no-grant", resource: "devops" },
    { message: "made up", refused: true },
  );
}

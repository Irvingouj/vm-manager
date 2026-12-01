// What an Application author who writes JavaScript, without the SDK's
// types, may call: each call below is one the types refuse, made here as
// plain JavaScript (no type checker reads this file: the project's
// tsconfig.json has `allowJs` and not `checkJs`). The routes `/caught`,
// `/escape` and `/type-error` of src/index.ts call them, and
// blackbox/tests/storage_sdk.rs, storage_stream_put.rs and
// storage_stream_bounds.rs assert what the SDK and the platform answer.
// `sdk/check.js` counts this file (`boundaries.json`, `hostile`).

// Calls that end at the host's refusal.

/**
 * A put through `archive`, which manifest.ts declares at read.
 * @returns {Promise<unknown>}
 */
export function putThroughRead(archive) {
  return archive.put("x.txt", "never");
}

/**
 * A delete through `archive`, which manifest.ts declares at read.
 * @returns {Promise<unknown>}
 */
export function deleteThroughRead(archive) {
  return archive.delete("x.txt");
}

/**
 * `payroll`, which manifest.ts does not declare, asked for as Storage.
 * @returns {Promise<unknown>}
 */
export function headUndeclared(user) {
  return user.storage("payroll").head("x.txt");
}

/**
 * `devops`, a database, asked for as Storage.
 * @returns {Promise<unknown>}
 */
export function headDatabaseAsStorage(user) {
  return user.storage("devops").head("x.txt");
}

/**
 * `marketing`, Storage, asked for as a database.
 * @returns {Promise<unknown>}
 */
export function selectStorageAsDatabase(user, table) {
  return user.db("marketing").select().from(table);
}

/**
 * Storage asked for as the Application, which acts as itself only on its
 * own database.
 * @returns {Promise<unknown>}
 */
export function headAsApplication(app) {
  return app.storage("marketing").head("x.txt");
}

// Calls with arguments of the wrong type, by the name of `/type-error`'s
// case: the SDK refuses each with a TypeError before anything is sent. (A
// stream already locked or read is a body the types take: those cases are
// in src/index.ts.)

/** @returns {Promise<unknown>} */
export function putNumber(files) {
  return files.put("x.txt", 5);
}

/** @returns {Promise<unknown>} */
export function putObject(files) {
  return files.put("x.txt", { bytes: [1, 2] });
}

/** @returns {Promise<unknown>} */
export function putNothing(files) {
  return files.put("x.txt", undefined);
}

/** @returns {Promise<unknown>} */
export function putBoolean(files) {
  return files.put("x.txt", true);
}

/** @returns {Promise<unknown>} */
export function getNumber(files) {
  return files.get(5);
}

/** @returns {Promise<unknown>} */
export function headNothing(files) {
  return files.head(undefined);
}

/** @returns {Promise<unknown>} */
export function deleteObject(files) {
  return files.delete({ key: "x.txt" });
}

/** @returns {Promise<unknown>} */
export function putWithNumberOptions(files) {
  return files.put("x.txt", "body", 5);
}

/** @returns {Promise<unknown>} */
export function putWithNumberContentType(files) {
  return files.put("x.txt", "body", { contentType: 5 });
}

/** @returns {Promise<unknown>} */
export function listWithText(files) {
  return files.list("reports/");
}

/** @returns {Promise<unknown>} */
export function listWithNumberPrefix(files) {
  return files.list({ prefix: 5 });
}

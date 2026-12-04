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

// Reads by range and on a condition with arguments the types refuse
// (CONTRACT.md, "Storage: Reading part of a file, and reading on a
// condition"): each is a `TypeError`, and nothing is sent to the host. The
// route `/range-type-error` of src/index.ts calls them and
// blackbox/tests/storage_range.rs asserts what the SDK does.

/**
 * A `range` argument that is none of the forms the contract gives.
 * @param {string} name
 * @returns {{ known: boolean, value?: unknown }}
 */
export function badRange(name) {
  switch (name) {
    case "offset-negative":
      return { known: true, value: { offset: -1 } };
    case "offset-fraction":
      return { known: true, value: { offset: 1.5 } };
    case "offset-nan":
      return { known: true, value: { offset: Number.NaN } };
    case "offset-infinity":
      return { known: true, value: { offset: Number.POSITIVE_INFINITY } };
    case "offset-unsafe":
      return { known: true, value: { offset: 2 ** 53 } };
    case "offset-string":
      return { known: true, value: { offset: "1" } };
    case "length-negative":
      return { known: true, value: { offset: 0, length: -1 } };
    case "length-fraction":
      return { known: true, value: { length: 0.5 } };
    case "suffix-negative":
      return { known: true, value: { suffix: -1 } };
    case "suffix-fraction":
      return { known: true, value: { suffix: 2.5 } };
    case "suffix-string":
      return { known: true, value: { suffix: "3" } };
    case "empty":
      return { known: true, value: {} };
    case "suffix-and-offset":
      return { known: true, value: { suffix: 1, offset: 1 } };
    case "suffix-and-length":
      return { known: true, value: { suffix: 1, length: 1 } };
    case "unknown-member":
      return { known: true, value: { offset: 1, whence: "end" } };
    case "number":
      return { known: true, value: 5 };
    case "null":
      return { known: true, value: null };
    case "string":
      return { known: true, value: "bytes=0-1" };
    case "array":
      return { known: true, value: [0, 1] };
    default:
      return { known: false };
  }
}

/**
 * An `onlyIf` argument that is neither `Headers` nor the four members.
 * @param {string} name
 * @returns {{ known: boolean, value?: unknown }}
 */
export function badOnlyIf(name) {
  switch (name) {
    case "number":
      return { known: true, value: 5 };
    case "null":
      return { known: true, value: null };
    case "string":
      return { known: true, value: "*" };
    case "etag-number":
      return { known: true, value: { etagMatches: 1 } };
    case "etag-null":
      return { known: true, value: { etagDoesNotMatch: null } };
    case "date-string":
      return { known: true, value: { uploadedBefore: "2026-12-04T10:15:30Z" } };
    case "date-number":
      return { known: true, value: { uploadedAfter: 1764843330000 } };
    case "date-invalid":
      return { known: true, value: { uploadedBefore: new Date(Number.NaN) } };
    case "unknown-member":
      return { known: true, value: { etagMatches: "a", ifMatch: "a" } };
    default:
      return { known: false };
  }
}

/** @returns {Promise<unknown>} */
export function getWithRange(files, key, range) {
  return files.get(key, { range });
}

/** @returns {Promise<unknown>} */
export function getWithOnlyIf(files, key, onlyIf) {
  return files.get(key, { onlyIf });
}

/** `serve` with whatever arguments are given. @returns {Promise<unknown>} */
export function serveWith(files, ...args) {
  return files.serve(...args);
}

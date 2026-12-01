// What an Application author who writes JavaScript, without the SDK's
// types, may call: each call below is one the types refuse, made here as
// plain JavaScript (no type checker reads this file: the project's
// tsconfig.json has `allowJs` and not `checkJs`). The routes `/history`,
// `/history/full` and `/shared/history` of src/index.ts call them, and
// blackbox/tests/sdk_history_*.rs and history_structure.rs assert what the
// SDK and the platform answer. `sdk/check.js` counts this file
// (`boundaries.json`, `hostile`).

/**
 * `history` on the own database's `handle` with the table, the key and the
 * options as the test gave them (JSON, any shape: the SDK's run-time checks
 * are what is asserted). With options, the key is passed too, `undefined`
 * or not; without, the key is passed when it is given or when
 * `keyPassed` says to pass it as `undefined`; else `history(table)` alone.
 * @returns {Promise<unknown>}
 */
export function historyAsAsked(handle, table, key, options, keyPassed) {
  if (options !== undefined) return handle.history(table, key, options);
  if (keyPassed || key !== undefined) return handle.history(table, key);
  return handle.history(table);
}

/**
 * `history` on a shared database's handle, which has none in the types.
 * @returns {Promise<unknown>}
 */
export function historyOnShared(handle, table) {
  return handle.history(table, { id: 1 });
}

// What an Application author who writes JavaScript, without the SDK's
// types, may call: each call below is one the types refuse, made here as
// plain JavaScript (no type checker reads this file: the project's
// tsconfig.json has `allowJs` and not `checkJs`). The routes `/nested` and
// `/shared/forced-write` of src/index.ts call them, and
// blackbox/tests/sdk_transactions.rs asserts what the SDK and the platform
// answer. `sdk/check.js` counts this file (`boundaries.json`, `hostile`).

/**
 * A transaction begun inside a transaction: `tx` has no `transaction` in
 * the types. Inside it, `row` is inserted into `table`.
 * @returns {Promise<unknown>}
 */
export function nestedTransaction(tx, table, row) {
  return tx.transaction(async (inner) => {
    await inner.insert(table).values(row);
    return "inner";
  });
}

/**
 * An insert through a transaction on `devops`, which manifest.ts declares
 * at read: its `tx` has no `insert` in the types. `rec` records the
 * statement as the route's other statements are.
 * @returns {Promise<unknown>}
 */
export function insertThroughRead(tx, rec, table, row) {
  return rec.run(tx.insert(table).values(row));
}

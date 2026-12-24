// Check the actual driver objects so a Drizzle upgrade names the broken seam
// before the bundled Application reports a generic request failure.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { drizzle } from "drizzle-orm/pg-proxy";
import { relations } from "drizzle-orm";
import { bigint, date, numeric, pgTable, timestamp } from "drizzle-orm/pg-core";

function checkPeer() {
  const manifest = (path) => JSON.parse(readFileSync(new URL(path, import.meta.url), "utf8"));
  const sdk = manifest("../../../sdk/package.json");
  const installed = manifest(new URL("../package.json", import.meta.resolve("drizzle-orm/pg-proxy")));
  assert.equal(installed.version, "0.45.4", "drizzle-orm version exercised by the gate");
  assert.equal(sdk.peerDependencies?.["drizzle-orm"], installed.version,
    "@vm/sdk peerDependencies.drizzle-orm must pin exactly the release exercised by the gate");
}

function checkNestedQuery(db, prices) {
  const build = db.dialect.buildRelationalQueryWithoutPK;
  const method = "PgDialect.buildRelationalQueryWithoutPK";
  let calls = 0;
  db.dialect.buildRelationalQueryWithoutPK = function (args) {
    calls++;
    if (calls === 2) {
      assert.equal(args.nestedQueryRelation?.fieldName, "price", `${method} nestedQueryRelation`);
      assert.equal(args.tableConfig?.columns?.amount, prices.amount, `${method} tableConfig.columns`);
      assert.deepEqual(args.queryConfig?.columns, { amount: true }, `${method} queryConfig`);
    }
    return build.call(this, args);
  };
  const { query } = db.query.events.findMany({
    columns: { id: true },
    with: { price: { columns: { amount: true } } },
  })._toSQL();
  assert.equal(calls, 2, `${method} must recurse for a nested relation`);
  const price = query.selection?.[1];
  assert.equal(price?.tsKey, "price", `${method} selection[].tsKey`);
  const amount = price.selection?.[0];
  assert.equal(amount?.tsKey, "amount", `${method} nested selection[].tsKey`);
  assert.equal(amount.field?.columnType, "PgNumeric", `${method} nested selection[].field`);
}

function checkDriver() {
  const events = pgTable("events", {
    id: bigint("id", { mode: "bigint" }),
    times: timestamp("times").array(),
    day: date("day", { mode: "date" }),
    dayText: date("day_text", { mode: "string" }),
    time: timestamp("time"),
    timeText: timestamp("time_text", { mode: "string" }),
  });
  const prices = pgTable("prices", {
    id: bigint("id", { mode: "bigint" }),
    amount: numeric("amount"),
  });
  const eventRelations = relations(events, ({ one }) => ({
    price: one(prices, { fields: [events.id], references: [prices.id] }),
  }));
  for (const [column, kind, type] of [
    [events.id, "PgBigInt64", "bigint"],
    [events.times, "PgArray", "array"],
    [events.day, "PgDate", "date"],
    [events.dayText, "PgDateString", "string"],
    [events.time, "PgTimestamp", "date"],
    [events.timeText, "PgTimestampString", "string"],
    [prices.amount, "PgNumeric", "string"],
  ]) {
    assert.equal(column.columnType, kind, `${kind}.columnType`);
    assert.equal(column.dataType, type, `${kind}.dataType`);
  }
  const db = drizzle(() => assert.fail("preparation called the driver"), { schema: { events, prices, eventRelations } });
  assert.ok(db.session, "PgDatabase.session");
  assert.equal(db._?.session, db.session, "PgDatabase._.session");
  assert.equal(typeof db.session.prepareQuery, "function", "PgRemoteSession.prepareQuery");
  assert.equal(typeof db.dialect?.buildRelationalQueryWithoutPK, "function", "PgDialect.buildRelationalQueryWithoutPK");
  const query = db.select().from(events).prepare("events");
  assert.equal(typeof query.execute, "function", "PreparedQuery.execute");
  assert.equal(typeof query.client, "function", "PreparedQuery.client");
  assert.equal(typeof query.queryString, "string", "PreparedQuery.queryString");
  assert.ok(Array.isArray(query.params), "PreparedQuery.params");
  assert.equal(query.fields?.[0]?.field, events.id, "PreparedQuery.fields[].field");
  assert.deepEqual(query.fields[0].path, ["id"], "PreparedQuery.fields[].path");
  assert.equal(events.times.baseColumn?.columnType, "PgTimestamp", "PgArray.baseColumn.columnType");
  assert.equal(typeof events.times.baseColumn.mapFromDriverValue, "function", "PgTimestamp.mapFromDriverValue");
  const relational = db.query.events.findMany();
  assert.equal(typeof relational._toSQL, "function", "PgRelationalQuery._toSQL");
  assert.ok(Array.isArray(relational._toSQL().query?.selection), "PgRelationalQuery._toSQL().query.selection");
  assert.equal(typeof relational.prepare("related").customResultMapper, "function", "PreparedQuery.customResultMapper");
  checkNestedQuery(db, prices);
}

if (process.argv[2] === "peer") checkPeer();
else if (process.argv[2] === "driver") checkDriver();
else assert.fail("expected peer or driver");

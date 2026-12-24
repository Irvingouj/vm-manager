## Add a table

Start with an Application and installed dependencies (`npm install` in a fresh
plain starter). Add this table in `src/db/schema.ts` if it doesn't exist:

```ts
import { pgTable, text } from "drizzle-orm/pg-core";
export const notes = pgTable("notes", { body: text("body").notNull() });
```

```sh
vibe generate
vibe check
```

Import `notes` from `./db/schema.ts` in `src/index.ts`. In the handler,
`const rows = await ctx.user().ownDb().select().from(notes).limit(10)`
reads up to ten notes. Acting as the User records their identity; it does
not filter rows by owner. Check access in your handler. Use `ctx.app().ownDb()`
for work attributed to the Application itself.

## Shared databases

You need a Grant. Run `vibe resources`, then `vibe pull devops` (replace
`devops` with the Resource name). In the Manifest use
`resources: { devops: { kind: "postgres", access: "read" } }` and query
with `ctx.user().db("devops")`. Keep additions to shared records in the
own database and relate them in code; there are no cross-database joins.

- `resources/<name>/` is written by `vibe pull <name>`. Read it, import its tables from `resources/<name>/schema.ts`, never edit it. You may add `resources/<name>/relations.ts` with Drizzle relations of your own; pull again after adding it. If `vibe pull` says that some relations are `hidden` because none of the Resource's logins can reach them, code written against one of those tables will not type-check, and nothing in the project is wrong: ask the Builder to ask the Resource's `contact` (named in the same output) whether the Resource's logins should be given a privilege on the table.
- Every database handle is a Drizzle database (`drizzle-orm`), typed with that database's tables. Query with Drizzle (`db.select().from(t).where(eq(t.id, 1))`, `db.insert(t).values(...)`), not raw SQL. Each query is one operation the platform checks and records.

## Access and refusals

A Grant gives a directory Group an Access level on a Resource: `structure` (can see its tables, no rows), `read`, or `write`. When anyone uses the Application, each operation on a Resource is allowed only if the Manifest declares the Resource at that level **and** one of the User's Groups holds a Grant for it. The same Application shows different data to different people.

A refused operation throws a `PlatformError` (import it from `@vm/sdk`) with `refused` true: its `code` is the reason, its `detail` says what else the platform said of it, and `fix` is a sentence saying what to do. `PlatformError.is(error, "no-grant")` narrows `detail` to that reason's. If you don't catch it, the User gets a 403. A failure that is not a refusal is a `PlatformError` too, whose `code` is its kind (`database`, with the SQLSTATE as `sqlstate`, `limit`, `unavailable`, ...).

- `not-declared` or `declared-lower`: fix `manifest.ts`.
- `no-grant`: the User lacks access. This is working as intended. Do not work around it: no other Resource used as a substitute, no copying of data into the own database to get past it, no hard-coded or mocked data. Where some Users will lack access, catch the `PlatformError` and show them a clear message, and tell the Builder who needs which Grant.
- `grants-unknown` or `log-unavailable`: nothing in the project is wrong. The platform could not decide the operation (it is finding out the Resource's Grants after a change of them) or record it in the Operation log just then, and the same request works again shortly. There is nothing to fix in the code and nothing to code around: at most, catch the `PlatformError` and tell the User to try again in a moment.
- `application-disabled`: a Platform administrator has stopped the Application, and nothing in the project is wrong because of that. A deploy or a go-back to it is still made but is not served, and every request to it, and every operation its code calls, is refused while it stays so. There is nothing to fix in the code and nothing to code around: tell the Builder, who asks their IT. Only a Platform administrator enables it again.

A database Resource that is not served because the installation has no `VIBE_SECRET_KEY`, or the wrong one, fails every operation on it `unavailable`; nothing in the project is wrong, and a Platform administrator has to start the installation with the key (or supply the Resource's logins again). The same is true of `grants-unknown` while the platform is finding a change out.

**If `vibe pull` is refused because the Builder holds no Grant, stop and tell the Builder.** Say which Resource the request needs, what for, and whom to ask (the refusal names them). Getting access means a person adds the Builder to a Group; you cannot do it. Do not invent the Resource's tables, mock its data, or quietly drop the feature that needs it. If the rest of the request is useful without it, ask the Builder whether to build that part now.

If the Builder holds only `structure` on a Resource, you can build against it, but the Builder and everyone else without a `read` Grant will be refused its rows; `vibe check` warns about this. Tell the Builder who will be able to use that part before building it.

## Migrations: `vibe generate`, and asking before data is lost

After each change to `src/db/schema.ts`, run `vibe generate`. Read the SQL it wrote before going on, and commit the three files it names together. `vibe check` says when `migrations/` is behind the schema.

A migration destroys data when it drops a table, a column or a schema, or changes a column's type to one that is not wider. `vibe generate` stops before writing one (exit code `3`, reason `data-loss`) and says exactly what would be lost. Never confirm it on your own: tell the Builder exactly what would be lost and ask, unless the Builder has already clearly said that this data may be lost; then run `vibe generate --allow-data-loss`, and tell them what was lost. `--allow-data-loss` is only for that: never add it on your own otherwise. Deploying an older Version later does not bring the data back.

`vibe generate` cannot tell a rename from a removal and an addition (it stops with `rename-not-generated`). To rename a column or table: add the new one beside the old and run `vibe generate`; run `vibe generate --empty --name <name>` and put in that empty migration the one statement that copies the values (`UPDATE ... SET <new> = <old>;`), the only migration you ever edit, and only before it is committed; then remove the old one and run `vibe generate`, which stops for the old one's data as above.

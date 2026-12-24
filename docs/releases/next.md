# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Builders: upgrade the SDK and check database values

The SDK now requires exactly `drizzle-orm` **0.45.4**. After upgrading the
platform and tool, set `"drizzle-orm": "0.45.4"` in your project's
`dependencies` if it differs. Run `vibe sdk update`. For Vite projects, run
`npm ci`, `npm test` and `npm run build`. Run `vibe check`, then commit
`package.json`, `package-lock.json` and the new SDK archive in `.vibe/packages/`.

Before deploying, check code that handles these values:

- Database operations now use ISO date output, including raw queries. The
  database's date input order and time zone stay in effect. Remove any
  parsing that assumes a different output style.
- `Date` columns reject BC dates, infinities and timestamps with seconds in
  the time zone offset with `PlatformError` code `unreadable`. Use
  `date({ mode: "string" })` or `timestamp({ withTimezone: true, mode: "string" })`
  to keep the database text. For timestamps without a time zone, omit
  `withTimezone`.
- `timestamp[]` and `bigint[]` preserve SQL `NULL` elements as `null`.
  Check each element before calling date methods or doing arithmetic.
- Relational queries using `with` preserve all digits in `numeric()` strings
  and `bigint({ mode: "bigint" })` values. Keep those types through calculations
  and convert `BigInt` to decimal text before sending JSON.

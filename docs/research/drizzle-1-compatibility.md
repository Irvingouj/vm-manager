# Can the SDK use Drizzle ORM 1.0.0-rc.6?

2026-12-24 UTC · [The eight-step demonstration, the reference Application,
and the agent trial](https://github.com/Irvingouj/vm-manager/issues/55) ·
Follow-up to [Real Drizzle in the guest](drizzle-in-the-guest.md).

**Verified:** changing only the ORM version to `1.0.0-rc.6` breaks the
current SDK and the `board` fixture before an Application can run.
Changing the peer dependency alone would leave missing JavaScript exports.

## Results

**Verified on Linux:** the trial used Node 26.15.1 and npm 11.21.3. The
reviewer compared the SDK, fixture and helper copies with `main` at
`50c88f8f` and repeated `npm ls`, both type checks and the build in the
two installed projects.

| Check | `0.45.4` | `1.0.0-rc.6` |
| --- | --- | --- |
| `npm install --ignore-scripts` (initial trial) | Exit 0 | Exit 0 with a peer dependency warning |
| `npm ls drizzle-orm @vm/sdk` | Valid | Exit 1, invalid peer |
| SDK TypeScript check | Passed | 41 errors |
| `board` TypeScript check | Passed | 18 errors |
| `bundleProject` | 312,936 UTF-8 bytes | `build-failed`, five missing exports |

**Read from source:** [the SDK](../../sdk/package.json) requires exactly
`drizzle-orm` `0.45.4`. **Verified in the build diagnostics:** the fixture
imports `relations`; the SDK imports `PgArray`, `PgProxyTransaction`,
`createTableRelationsHelpers` and `extractTablesRelationalConfig`. The
release candidate lacks these exports at the paths the code uses.

## Reproduce

**Verified setup:** use a separate empty directory outside the checkout for
each version. Set `repo` to the absolute checkout path and `orm` to the
version in the table. The copies preserve the fixture's relative imports.

```sh
mkdir fixtures
cp -R "$repo/sdk" ./sdk
cp -R "$repo/blackbox/fixtures/sdk/board" "$repo/blackbox/fixtures/sdk/_helpers" fixtures/
cat > package.json <<EOF
{"name":"drizzle-trial","private":true,"type":"module","dependencies":{
  "@vm/sdk":"file:./sdk","drizzle-orm":"$orm","esbuild":"0.28.2","typescript":"5.9.3"}}
EOF
npm install --ignore-scripts --no-audit --no-fund
```

Run the checks separately so that a failed peer check leaves the build
diagnostics available.

```sh
npm ls drizzle-orm @vm/sdk
node node_modules/typescript/bin/tsc -p sdk --noEmit
node node_modules/typescript/bin/tsc -p fixtures/board --noEmit
node --input-type=module <<'JS'
import { bundleProject } from "./sdk/tooling/bundle.js";
const result = await bundleProject("./fixtures/board");
if (result.error) {
  console.error(result.error);
  process.exitCode = 1;
} else {
  console.log(Buffer.byteLength(result.bundle, "utf8"));
}
JS
```

**Unverified:** other 1.0 releases, other Node or npm versions, execution
in the guest with the release candidate, SQL, transactions, Change history,
Drizzle Kit schema operations and performance. The trial leaves the SDK pin
unchanged.

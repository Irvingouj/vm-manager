// Disposable loopback registry shared by the private npm fixture tests.
// It exposes metadata for all three fixture targets but serves a native
// archive only for the selected host.
import assert from "node:assert/strict";
import { once } from "node:events";
import { createReadStream } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";

export const targets = new Map([
  ["tool-linux-x64", { os: ["linux"], cpu: ["x64"], libc: ["glibc"] }],
  ["tool-darwin-arm64", { os: ["darwin"], cpu: ["arm64"] }],
  ["tool-win32-x64", { os: ["win32"], cpu: ["x64"] }],
]);

const MAX_REQUESTS = 32;

export function assertRegistryRequests(registry, expectedPaths) {
  assert.ok(!registry.exceeded, "registry received more requests than allowed");
  const observed = registry.requests
    .map(({ method, path, credentials }) => ({ method, path, credentials }))
    .sort((a, b) => a.path.localeCompare(b.path));
  const expected = expectedPaths
    .map(path => ({ method: "GET", path, credentials: false }))
    .sort((a, b) => a.path.localeCompare(b.path));
  assert.deepEqual(observed, expected, "unexpected registry requests");
}

export async function startRegistry({ output, version, host }) {
  assert.ok(targets.has(host), `unsupported target: ${host}`);
  const requests = [];
  let exceeded = false;
  const server = createServer((request, response) => {
    if (requests.length >= MAX_REQUESTS) {
      exceeded = true;
      response.writeHead(429).end();
      return;
    }
    const rawPath = request.url ?? "";
    const hasCredentials = Boolean(request.headers.authorization);
    let path;
    try {
      path = decodeURIComponent(rawPath);
    } catch {
      path = rawPath;
    }
    requests.push({
      method: request.method,
      path,
      credentials: hasCredentials,
    });
    if (hasCredentials || request.method !== "GET" || !rawPath.startsWith("/")) {
      response.writeHead(403).end();
      return;
    }
    if (path.startsWith("/@vibe-local/")) {
      const target = path.slice("/@vibe-local/".length);
      if (!targets.has(target) || target.includes("/")) {
        response.writeHead(404).end("{}");
        return;
      }
      const name = `@vibe-local/${target}`;
      const port = server.address().port;
      const dist = { tarball: `http://127.0.0.1:${port}/${target}.tgz` };
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify({
        name,
        "dist-tags": { latest: version },
        versions: { [version]: { name, version, ...targets.get(target), dist } },
      }));
      return;
    }
    if (path === `/${host}.tgz`) {
      const stream = createReadStream(join(output, "native.tgz"));
      response.on("close", () => stream.destroy());
      stream.on("error", () => response.destroy()).pipe(response);
      return;
    }
    response.writeHead(404).end("{}");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening", { signal: AbortSignal.timeout(5000) });
  return {
    url: `http://127.0.0.1:${server.address().port}/`,
    requests,
    get exceeded() {
      return exceeded;
    },
    close() {
      server.close();
      server.closeAllConnections();
    },
  };
}

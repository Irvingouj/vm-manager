// Evaluated as ESM in the project so the Builder's installation supplies Vite.
import { createServer } from "node:http";
import { lstat, realpath } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [, socket, port] = process.argv;
const root = resolve("browser");
const installed = resolve("node_modules/vite");
const entry = fileURLToPath(import.meta.resolve("vite"));
if (!(await realpath(entry)).startsWith(installed + "/"))
  throw Error("Install Vite in the project");

// Only Vite's two browser modules are virtual. In particular, do not give
// Connect a chance to interpret filesystem URLs, aliases, internal actions,
// encoded delimiters or arbitrary plugin queries as filenames.
async function allowed(target) {
  const [path, query = ""] = target.split(/\?(.*)/s);
  if (path === "/@vite/client" || path === "/@vite/env") return !query;
  // Keep the module cache keyed by a finite set of variants per file.
  // Vite strips its HMR timestamp before looking up a module.
  if (query && !/^(?:t=\d{13}|(?:import|direct|worker_file&type=(?:module|classic))(?:&t=\d{13})?)$/.test(query))
    return false;
  const parts = path === "/" ? ["index.html"] : path.slice(1).split("/");
  if (!path.startsWith("/") || parts.length > 32 || parts.some(part =>
    !/^[a-zA-Z0-9_-][a-zA-Z0-9_.-]*$/.test(part) ||
    /^(?:node_modules|__.*|package(?:-lock)?\.json|tsconfig.*\.json|vite\.config\..*|vibe\.dev\.json|manifest\.ts)$/i.test(part)
  )) return false;
  let file = root;
  if (!(await lstat(file)).isDirectory()) return false;
  for (const part of parts) {
    file = join(file, part);
    const stat = await lstat(file);
    if (stat.isSymbolicLink() || stat.nlink > 1 && stat.isFile()) return false;
  }
  return (await lstat(file)).isFile() && await realpath(file) === file;
}

if (!await allowed("/")) throw Error("Missing browser/index.html");
const { createServer: viteServer } = await import("vite");
const http = createServer(async (request, response) => {
  if (!await allowed(request.url).catch(() => false)) {
    response.writeHead(404).end();
    return;
  }
  // Vite injects a filesystem import of its own env helper into the client
  // and module workers. Give that one import a stable URL instead of opening
  // the filesystem namespace to the browser.
  if (request.url === "/@vite/client" || request.url.includes("?worker_file&")) {
    const result = await vite.transformRequest(request.url).catch(() => null);
    if (!result) return response.writeHead(500).end();
    const code = result.code.replace(/\/@fs\/[^'"\n]*?\/vite\/dist\/client\/env\.mjs/g, "/@vite/env");
    response.writeHead(200, { "Content-Type": "text/javascript" }).end(code);
    return;
  }
  vite.middlewares(request, response, () => response.writeHead(404).end());
});
const vite = await viteServer({
  root,
  configFile: false,
  envFile: false,
  publicDir: false,
  cacheDir: join(process.env.TMPDIR, "cache"),
  appType: "mpa",
  logLevel: "silent",
  optimizeDeps: { noDiscovery: true, include: [] },
  css: { postcss: { plugins: [] } },
  server: {
    middlewareMode: true,
    cors: false,
    hmr: { server: http, clientPort: Number(port) },
    fs: { strict: true, allow: [root] },
    watch: { followSymlinks: false },
    preTransformRequests: false,
  },
});
http.listen(socket);

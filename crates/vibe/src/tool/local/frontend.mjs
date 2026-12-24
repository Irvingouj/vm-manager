// Evaluated as ESM in the project so the Builder's installation supplies Vite.
import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { lstat, readFile, realpath } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const [, socket, port] = process.argv;
const root = resolve("browser");
const installed = resolve("node_modules/vite");
const entry = fileURLToPath(import.meta.resolve("vite"));
if (!(await realpath(entry)).startsWith(installed + "/"))
  throw Error("Install Vite in the project");

// Apart from optimizer outputs, only Vite's two browser modules are virtual.
// Do not let Connect interpret filesystem URLs, aliases, internal actions,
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
const { createServer: viteServer, createIdResolver } = await import("vite");
const cacheDir = join(process.env.TMPDIR, "cache");
const modules = resolve("node_modules");
const packageName = /^(?:@[\w-][\w.-]*\/)?[\w-][\w.-]*$/;

async function regular(file, limit = Infinity) {
  const stat = await lstat(file);
  if (!stat.isFile() || stat.size > limit || stat.nlink !== 1 || await realpath(file) !== file)
    throw Error("Expected a local regular file");
}

async function json(file) {
  await regular(file);
  return JSON.parse(await readFile(file, "utf8"));
}

// npm records the actual install in a second lock. Snapshot both locks for
// this run; a broken install should fail the import, not the whole starter.
const project = await json(resolve("package.json")).catch(() => null);
const lock = await json(resolve("package-lock.json")).catch(() => null);
const actual = await json(join(modules, ".package-lock.json")).catch(() => null);

async function registryPackage(dir) {
  const key = dir.slice(process.cwd().length + 1);
  const name = dir.split("/node_modules/").at(-1);
  const pinned = lock?.packages?.[key];
  const local = actual?.packages?.[key];
  if (!dir.startsWith(modules + "/") || !packageName.test(name) ||
      !pinned?.version || !pinned.integrity || pinned.link || local?.link ||
      !pinned.resolved?.startsWith(`https://registry.npmjs.org/${name}/-/`) ||
      local?.version !== pinned.version || local.resolved !== pinned.resolved ||
      local.integrity !== pinned.integrity)
    throw Error("Expected a locked registry library");
  const pkg = await json(join(dir, "package.json"));
  if (pkg.name !== name || pkg.version !== pinned.version)
    throw Error("Installed package differs from the lock");
  return pkg;
}

// Check transitive inputs too: bundling must not turn an ancestor install,
// link or a relative path back into the project into a browser response.
const inputs = {
  name: "vibe-library-inputs",
  setup(build) {
    build.onLoad({ filter: /.*/, namespace: "file" }, async ({ path }) => {
      const dir = path.match(/^.*\/node_modules\/(?:@[^/]+\/)?[^/]+(?=\/)/)?.[0];
      if (!dir) throw Error("Not a library");
      await registryPackage(dir);
      await regular(path);
    });
  },
};

let resolveLibrary;
const libraries = {
  name: "vibe-browser-libraries",
  enforce: "pre",
  configResolved(config) {
    // Use Vite's browser conditions and exports resolution without registering
    // anything in the optimizer until the resolved entry has passed the gate.
    resolveLibrary = createIdResolver(config, { scan: true });
  },
  async resolveId(id, importer) {
    if (!importer?.startsWith(root + "/") || /^[./\0]/.test(id)) return;
    const parts = id.split("/");
    const name = parts.splice(0, id.startsWith("@") ? 2 : 1).join("/");
    const spec = project?.dependencies?.[name];
    if (!packageName.test(name) || parts.some(p => !/^[\w-][\w.-]*$/.test(p)) ||
        typeof spec !== "string" || !spec || /[:/]/.test(spec) ||
        spec !== lock?.packages?.[""]?.dependencies?.[name])
      throw Error("Expected a direct browser dependency");
    const dir = join(modules, name);
    const pkg = await registryPackage(dir);
    if (/^\d+\.\d+\.\d+(?:[-+].*)?$/.test(spec) && spec !== pkg.version)
      throw Error("Installed package differs from the declaration");
    if (parts.length && !pkg.exports) throw Error("No public subpath");
    const file = await resolveLibrary(this.environment, id, importer);
    if (!file?.startsWith(dir + "/") || !/\.[cm]?js$/.test(file) ||
        file.slice(dir.length + 1).split("/").includes("node_modules"))
      throw Error("Expected a public JavaScript entry");
    await regular(file);
    // Key by resolved file, not Vite's flattened spelling: aliases share a
    // module and distinct scoped/subpath names cannot collide.
    const key = "lib-" + createHash("sha256").update(file).digest("hex");
    const optimizer = this.environment.depsOptimizer;
    return optimizer.getOptimizedDepId(optimizer.registerMissingImport(key, file));
  },
};

// Vite's entries carry a version; esbuild's relative chunk imports instead
// have a content hash. Wait for publication and use only the current manifest.
async function generated(target) {
  const match = /^\/@deps\/(lib-[a-f0-9]{64}|chunk-[A-Z0-9]+)\.js(?:\?v=([a-f0-9]+))?$/.exec(target);
  if (!match) return;
  const [, id, version] = match;
  const optimizer = vite.environments.client.depsOptimizer;
  await optimizer.metadata.discovered[id]?.processing;
  const { optimized, chunks } = optimizer.metadata;
  const output = optimized[id] ?? chunks[id];
  if (!output || output.file !== join(cacheDir, "deps", id + ".js") ||
      (optimized[id] ? version !== output.browserHash : version !== undefined)) return;
  await regular(output.file, 8 * 1024 * 1024); // frontend.rs MAX_FILE
  return readFile(output.file);
}

const http = createServer(async (request, response) => {
  if (request.url.startsWith("/@deps/")) {
    const code = await generated(request.url).catch(() => null);
    if (!code) return response.writeHead(404).end();
    return response.writeHead(200, { "Content-Type": "text/javascript", "Cache-Control": "no-cache" }).end(code);
  }
  if (!await allowed(request.url).catch(() => false)) {
    response.writeHead(404).end();
    return;
  }
  // Rewrite after Vite's import analysis so its CommonJS interop runs first.
  // The client and module workers also import Vite's own env helper.
  if (request.url === "/@vite/client" || request.url.includes("?worker_file&") ||
      /\.[cm]?[jt]sx?(?:\?|$)/.test(request.url)) {
    const url = request.url.replace(/[?&]t=\d{13}$/, "");
    const result = await vite.transformRequest(url).catch(() => null);
    if (!result) return response.writeHead(500).end();
    const code = result.code
      .replace(/\/@fs\/[^'"\n]*?\/vite\/dist\/client\/env\.mjs/g, "/@vite/env")
      .replaceAll(`/@fs${cacheDir}/deps/`, "/@deps/");
    response.writeHead(200, { "Content-Type": "text/javascript", "Cache-Control": "no-cache" }).end(code);
    return;
  }
  vite.middlewares(request, response, () => response.writeHead(404).end());
});
const vite = await viteServer({
  root,
  configFile: false,
  envFile: false,
  publicDir: false,
  cacheDir,
  plugins: [libraries],
  appType: "mpa",
  logLevel: "silent",
  // Discover through the checked module graph only, not a filesystem crawl.
  optimizeDeps: {
    entries: [],
    esbuildOptions: { plugins: [inputs], sourcemap: false, chunkNames: "chunk-[hash]" },
  },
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

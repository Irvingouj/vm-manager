// node npm_tool_windows_folders.mjs windows|posix EXPECTED_VERSION
//
// Installs the real private npm package built by the repository packer into a
// disposable project and launches the installed bin entry. The Windows mode
// only simulates process.platform/process.arch with a preload outside the
// repository; it exercises the launcher's environment choices against a
// recording native stand-in. The POSIX mode installs the normal Linux package
// and checks that Windows-only variables are passed through unchanged.
import assert from "node:assert/strict";
import { execFile, execFileSync, spawnSync } from "node:child_process";
import {
  chmodSync, existsSync, mkdirSync, mkdtempSync,
  readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { promisify } from "node:util";
import { assertRegistryRequests, startRegistry } from "./npm_tool_registry.mjs";

const execFileAsync = promisify(execFile);

const [, , mode, version] = process.argv;
assert.ok(["windows", "posix"].includes(mode) && version,
  "usage: node npm_tool_windows_folders.mjs windows|posix EXPECTED_VERSION");

const repository = resolve(import.meta.dirname, "../..");
const packScript = join(repository, "scripts/npm-tool/pack.mjs");
const probeArgs = [
  "", "--", "two words", "é 東京", "'single' \"double\"", "$HOME", "*",
  "; exit 1", "a=b=c",
];
const dedicated = {
  VIBE_PROBE_UNICODE: "équipe 東京",
  VIBE_PROBE_EMPTY: "",
  VIBE_PROBE_EQUALS: "one=two=three",
  VIBE_PROBE_KEEP: "kept zone=1",
};

function run(file, args, options = {}) {
  const result = spawnSync(file, args, {
    encoding: "utf8", timeout: 90000, killSignal: "SIGKILL",
    stdio: ["ignore", "pipe", "pipe"], ...options,
  });
  assert.ifError(result.error);
  assert.equal(result.signal, null, `${file}: signal ${result.signal}`);
  return result;
}

function executable(path, source) {
  writeFileSync(path, source, { mode: 0o755 });
  chmodSync(path, 0o755);
}

function npmCliPath() {
  const fromExec = [
    join(dirname(process.execPath), "node_modules/npm/bin/npm-cli.js"),
    join(dirname(process.execPath), "../lib/node_modules/npm/bin/npm-cli.js"),
  ];
  const found = fromExec.find(candidate => existsSync(candidate));
  if (found) return found;
  const root = execFileSync("npm", ["root", "-g"], {
    encoding: "utf8", timeout: 30000,
  }).trim();
  const candidate = join(root, "npm/bin/npm-cli.js");
  assert.ok(existsSync(candidate), "cannot locate npm-cli.js for this Node");
  return candidate;
}

const npmCli = npmCliPath();

function nativeStandIn() {
  return `#!/usr/bin/env node
const managed = new Set([
  "xdg_config_home", "xdg_data_home", "home", "tmpdir",
  "localappdata", "userprofile", "temp", "tmp",
]);
if (process.argv.slice(2).length === 1 && process.argv[2] === "--version") {
  console.log(${JSON.stringify(`vibe ${version}`)});
  process.exit(0);
}
const observed = [];
for (const [key, value] of Object.entries(process.env)) {
  const lower = key.toLowerCase();
  if (managed.has(lower) || lower.startsWith("vibe_probe_")) {
    observed.push([key, value]);
  }
}
process.stdout.write(JSON.stringify({ argv: process.argv.slice(2), env: observed }) + "\\n");
process.stderr.write("native stderr\\n");
process.exit(37);
`;
}

function writeNativeInput(directory, program) {
  mkdirSync(directory, { recursive: true });
  executable(join(directory, program), nativeStandIn());
  writeFileSync(join(directory, "LICENSE"), "fixture: LICENSE");
  writeFileSync(join(directory, "THIRD-PARTY-LICENSES"), "fixture: THIRD-PARTY-LICENSES");
}

// Exercise long paths with spaces and Unicode through Node, the installed
// launcher and the preload file without touching the host's npm files.
function longSpacedDirectory(root, label) {
  const directory = join(
    root,
    `${label} avec espaces ${"é".repeat(20)} ${"a".repeat(110)}`,
    `sous dossier ${"b".repeat(90)}`,
  );
  mkdirSync(directory, { recursive: true });
  return directory;
}

function pack(scratch, input, output, preload, node) {
  const args = preload
    ? ["--require", preload, packScript, input, output]
    : [packScript, input, output];
  const env = {
    PATH: `${dirname(node)}${delimiter}${process.env.PATH}`,
    HOME: scratch,
    TMPDIR: scratch,
    // Node's simulated Windows os.tmpdir() reads TEMP/TMP; the packer's
    // Windows branch copies SystemRoot from its process.
    TEMP: scratch,
    TMP: scratch,
    ...(preload ? { SystemRoot: "C:\\Windows" } : {}),
  };
  const result = run(node, args, { cwd: scratch, env });
  assert.equal(result.status, 0, `pack failed\n${result.stdout}\n${result.stderr}`);
}

function windowsPackPreload(scratch, preloadDirectory) {
  const fakeDirectory = longSpacedDirectory(scratch, "packer win node");
  const fakeNode = join(fakeDirectory, "node");
  mkdirSync(join(fakeDirectory, "node_modules"), { recursive: true });
  symlinkSync(process.execPath, fakeNode);
  symlinkSync(dirname(dirname(npmCli)), join(fakeDirectory, "node_modules/npm"));
  const preload = join(preloadDirectory, "pack-win32.cjs");
  writeFileSync(preload, `Object.defineProperties(process, {
  platform: { value: "win32" },
  arch: { value: "x64" },
  execPath: { value: ${JSON.stringify(fakeNode)} },
});
`);
  return preload;
}

function launcherPreload(preloadDirectory) {
  const preload = join(preloadDirectory, "launcher-win32.cjs");
  writeFileSync(preload, `Object.defineProperties(process, {
  platform: { value: "win32" },
  arch: { value: "x64" },
});
`);
  return preload;
}

function npmEnvironment(home) {
  return {
    PATH: process.env.PATH,
    HOME: home,
    TMPDIR: home,
    TEMP: home,
    TMP: home,
    npm_config_userconfig: join(home, "user.npmrc"),
    npm_config_globalconfig: join(home, "global.npmrc"),
    npm_config_cache: join(home, "cache"),
    npm_config_update_notifier: "false",
    npm_config_ignore_scripts: "true",
    npm_config_audit: "false",
    npm_config_fund: "false",
  };
}

function parseObservation(result, label) {
  assert.equal(result.status, 37, `${label}: expected native exit 37\n${result.stdout}\n${result.stderr}`);
  assert.equal(result.stderr, "native stderr\n", `${label}: native stderr changed`);
  let data;
  try {
    data = JSON.parse(result.stdout);
  } catch {
    assert.fail(`${label}: native did not write JSON: ${JSON.stringify(result.stdout)}`);
  }
  assert.deepEqual(data.argv, probeArgs, `${label}: arguments changed`);
  return data.env;
}

function envView(entries, label) {
  const byLower = new Map();
  for (const [key, value] of entries) {
    const lower = key.toLowerCase();
    const list = byLower.get(lower) ?? [];
    list.push([key, value]);
    byLower.set(lower, list);
  }
  for (const [lower, list] of byLower) {
    assert.equal(list.length, 1,
      `${label}: duplicate spellings for ${lower}: ${JSON.stringify(list.map(([key]) => key))}`);
  }
  return {
    entries,
    has(name) {
      return byLower.has(name.toLowerCase());
    },
    value(name) {
      return byLower.get(name.toLowerCase())?.[0]?.[1];
    },
    spelling(name) {
      return byLower.get(name.toLowerCase())?.[0]?.[0];
    },
    absent(name) {
      assert.ok(!byLower.has(name.toLowerCase()),
        `${label}: ${name} should be absent, got ${JSON.stringify(byLower.get(name.toLowerCase()))}`);
    },
    equal(name, expected) {
      assert.equal(this.value(name), expected, `${label}: ${name}`);
    },
    canonical(name) {
      assert.ok(byLower.has(name.toLowerCase()), `${label}: ${name} missing`);
      assert.equal(this.spelling(name), name, `${label}: injected ${name} spelling`);
    },
  };
}

function normalizeSlashes(value) {
  return value.replaceAll("/", "\\");
}

function assertDedicated(view, label) {
  for (const [name, value] of Object.entries(dedicated)) {
    view.equal(name, value);
  }
  view.absent("VIBE_PROBE_ABSENT");
}

function disposableNode(root) {
  const directory = longSpacedDirectory(root, "node exec");
  const node = join(directory, "node");
  symlinkSync(process.execPath, node);
  return node;
}

const unusablePaths = [
  "",
  "relative\\Local",
  ".\\Local",
  "..\\Local",
  "C:foo",
  "C:Local\\AppData",
  "C:",
  "\\Users\\Zoë\\AppData",
  "/Users/Zoë/AppData",
  "\\\\server",
  "\\\\server\\",
  "\\foo",
  "/foo",
  "//server",
  "//server/",
  "\\\\.\\pipe\\Zoë",
  "//./pipe/Zoë",
  "\\\\?\\UNC\\server",
  "\\\\?\\UNC\\server\\",
  "\\\\?\\C:relative",
  "\\\\?\\C:",
];

const scratch = mkdtempSync(join(tmpdir(), "vibe-npm-folders-"));
try {
  if (mode === "windows") await runWindows();
  else runPosix();
} finally {
  rmSync(scratch, { recursive: true, force: true, maxRetries: 3 });
}

function runPosix() {
  const node = disposableNode(scratch);
  const input = join(scratch, "posix input");
  const packed = join(scratch, "posix packed");
  writeNativeInput(input, "vibe");
  pack(scratch, input, packed, undefined, node);

  const project = longSpacedDirectory(scratch, "posix projet");
  writeFileSync(join(project, "package.json"), '{"private":true}');
  const home = join(scratch, "posix home");
  mkdirSync(home);
  const env = npmEnvironment(home);
  const install = run(node, [
    npmCli, "install", "--offline", "--ignore-scripts", "--no-audit", "--no-fund",
    join(packed, "tool.tgz"), join(packed, "native.tgz"),
  ], { cwd: project, env });
  assert.equal(install.status, 0,
    `Linux install failed\n${install.stdout}\n${install.stderr}`);

  const bin = join(project, "node_modules/.bin/vibe");
  assert.ok(existsSync(bin), "Linux install did not create .bin/vibe");
  const childEnv = {
    PATH: dirname(node),
    LOCALAPPDATA: "C:\\Users\\Zoë Ops\\AppData\\Local",
    USERPROFILE: "C:\\Users\\Zoë Ops",
    TEMP: "C:\\Temp Zoë",
    TMP: "C:\\Tmp Zoë",
    ...dedicated,
  };
  const result = run(bin, probeArgs, { cwd: project, env: childEnv });
  const observed = parseObservation(result, "posix control");
  const expected = Object.entries(childEnv)
    .filter(([key]) => {
      const lower = key.toLowerCase();
      return ["xdg_config_home", "xdg_data_home", "home", "tmpdir", "localappdata",
        "userprofile", "temp", "tmp"].includes(lower) || lower.startsWith("vibe_probe_");
    })
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  const actual = observed
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  assert.deepEqual(actual, expected,
    "posix control: installed launcher changed the passed environment");
  const keys = new Set(observed.map(([key]) => key));
  for (const absent of ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "HOME", "TMPDIR"]) {
    assert.ok(!keys.has(absent), `posix control: launcher invented ${absent}`);
  }
}

async function installWindowsTool(node, preloadDirectory) {
  const input = join(scratch, "windows input");
  const packed = join(scratch, "windows packed");
  writeNativeInput(input, "vibe.exe");
  const packPreload = windowsPackPreload(scratch, preloadDirectory);
  pack(scratch, input, packed, packPreload, node);

  // Offline installation of both local archives is rejected by npm on Linux
  // with EBADPLATFORM for the explicitly installed non-host archive. Keep the
  // wrapper-only path: npm resolves and selects the Windows optional package
  // from the disposable loopback registry.
  const registry = await startRegistry({
    output: packed,
    version,
    host: "tool-win32-x64",
  });
  let project;
  try {
    project = longSpacedDirectory(scratch, "windows projet équipe");
    writeFileSync(join(project, "package.json"), '{"private":true}');
    const home = join(scratch, "windows home");
    mkdirSync(home);
    const env = { ...npmEnvironment(home), npm_config_registry: registry.url };
    try {
      await execFileAsync(node, [
        npmCli, "install", "--no-package-lock", "--ignore-scripts", "--no-audit",
        "--no-fund", "--no-update-notifier", "--fetch-retries=0", "--fetch-timeout=5000",
        "--os=win32", "--cpu=x64", join(packed, "tool.tgz"),
      ], {
        cwd: project, env, encoding: "utf8", timeout: 90000, killSignal: "SIGKILL",
        maxBuffer: 1024 * 1024,
      });
    } catch (error) {
      assert.fail(
        `Windows-target registry install failed\n${error.stdout ?? ""}\n${error.stderr ?? ""}`);
    }
    assertRegistryRequests(registry, [
      "/@vibe-local/tool-linux-x64",
      "/@vibe-local/tool-darwin-arm64",
      "/@vibe-local/tool-win32-x64",
      "/tool-win32-x64.tgz",
    ]);
    const scope = join(project, "node_modules/@vibe-local");
    assert.deepEqual(readdirSync(scope).sort(), ["tool", "tool-win32-x64"],
      "installed package set for win32 x64");
    const native = join(scope, "tool-win32-x64");
    const manifest = JSON.parse(readFileSync(join(native, "package.json"), "utf8"));
    assert.equal(manifest.name, "@vibe-local/tool-win32-x64");
    assert.equal(manifest.version, version);
    assert.equal(manifest.private, true);
    assert.deepEqual(manifest.os, ["win32"]);
    assert.deepEqual(manifest.cpu, ["x64"]);
    assert.ok(existsSync(join(native, "vibe.exe")));
    const wrapper = JSON.parse(readFileSync(join(scope, "tool/package.json"), "utf8"));
    assert.equal(wrapper.name, "@vibe-local/tool");
    assert.equal(wrapper.version, version);
    assert.equal(wrapper.private, true);
  } finally {
    registry.close();
  }
  return project;
}

function createWindowsLauncher(node, preloadDirectory, project) {
  const preload = launcherPreload(preloadDirectory);
  const bin = join(project, "node_modules/.bin/vibe");
  assert.ok(existsSync(bin), "Windows-target install did not create .bin/vibe");
  const emptyCwd = join(scratch, "launch cwd Zoë");
  mkdirSync(emptyCwd);

  function launch(env, label) {
    const result = run(node, [
      "--require", preload, bin, ...probeArgs,
    ], {
      cwd: emptyCwd,
      env: { PATH: dirname(node), ...dedicated, ...env },
    });
    const view = envView(parseObservation(result, label), label);
    assertDedicated(view, label);
    return view;
  }
  return { launch, emptyCwd };
}

async function runWindows() {
  const node = disposableNode(scratch);
  const preloadDirectory = longSpacedDirectory(scratch, "preloads");
  const project = await installWindowsTool(node, preloadDirectory);
  const { launch, emptyCwd } = createWindowsLauncher(node, preloadDirectory, project);

  checkUserFolderPrecedence(launch);
  checkPathForms(launch);
  checkTemporaryDirectory(launch);
  checkCaseInsensitiveNames(launch);

  // The launcher must not create folders, including under the working
  // directory or traversed managed roots.
  assert.deepEqual(readdirSync(emptyCwd), [],
    "launcher created entries in its working directory");
}

function checkUserFolderPrecedence(launch) {
  // LOCALAPPDATA supplies separate Config and Data subfolders; USERPROFILE does
  // not become HOME while those roots are usable.
  {
    const label = "LOCALAPPDATA defaults";
    const view = launch({
      LOCALAPPDATA: "C:\\Users\\Zoë Ops\\AppData\\Local",
      APPDATA: "C:\\Users\\Zoë Ops\\AppData\\Roaming",
      USERPROFILE: "C:\\Users\\Zoë Ops",
      TEMP: "C:\\Temp\\Zoë Ops",
    }, label);
    view.canonical("XDG_CONFIG_HOME");
    view.canonical("XDG_DATA_HOME");
    view.equal("XDG_CONFIG_HOME", "C:\\Users\\Zoë Ops\\AppData\\Local\\Config");
    view.equal("XDG_DATA_HOME", "C:\\Users\\Zoë Ops\\AppData\\Local\\Data");
    view.absent("HOME");
    view.equal("USERPROFILE", "C:\\Users\\Zoë Ops");
  }

  // Both XDG roots are kept (including UNC), HOME is not changed, and TEMP is
  // used for TMPDIR when TMPDIR is absent.
  {
    const label = "both XDG roots usable";
    const view = launch({
      XDG_CONFIG_HOME: "D:\\Users\\Zoë Ops\\Configs\\vibe config",
      XDG_DATA_HOME: "\\\\server\\partage\\Zoë Ops\\vibe data",
      LOCALAPPDATA: "C:\\Users\\Zoë Ops\\AppData\\Local",
      USERPROFILE: "C:\\Users\\Zoë Ops",
      TEMP: "C:\\Temp Zoë Ops",
      TMP: "C:\\Tmp Zoë Ops",
    }, label);
    view.equal("XDG_CONFIG_HOME", "D:\\Users\\Zoë Ops\\Configs\\vibe config");
    view.equal("XDG_DATA_HOME", "\\\\server\\partage\\Zoë Ops\\vibe data");
    view.absent("HOME");
    view.equal("LOCALAPPDATA", "C:\\Users\\Zoë Ops\\AppData\\Local");
    view.equal("USERPROFILE", "C:\\Users\\Zoë Ops");
    view.canonical("TMPDIR");
    view.equal("TMPDIR", "C:\\Temp Zoë Ops");
  }

  // An existing non-absolute HOME is left untouched when both XDG roots are
  // already usable.
  {
    const label = "both XDG roots usable keep non-absolute HOME";
    const view = launch({
      HOME: "relative home Zoë",
      XDG_CONFIG_HOME: "D:\\Users\\Zoë Ops\\Configs\\vibe config",
      XDG_DATA_HOME: "\\\\server\\partage\\Zoë Ops\\vibe data",
      LOCALAPPDATA: "C:\\Users\\Zoë Ops\\AppData\\Local",
      USERPROFILE: "C:\\Users\\Zoë Ops",
      TEMP: "C:\\Temp Zoë Ops",
    }, label);
    view.equal("HOME", "relative home Zoë");
    view.equal("XDG_CONFIG_HOME", "D:\\Users\\Zoë Ops\\Configs\\vibe config");
    view.equal("XDG_DATA_HOME", "\\\\server\\partage\\Zoë Ops\\vibe data");
    view.equal("LOCALAPPDATA", "C:\\Users\\Zoë Ops\\AppData\\Local");
    view.equal("USERPROFILE", "C:\\Users\\Zoë Ops");
  }

  // An absolute HOME wins over LOCALAPPDATA defaults.
  {
    const label = "absolute HOME preserved";
    const view = launch({
      HOME: "D:\\Profils\\Zoë Ops\\Maison",
      LOCALAPPDATA: "C:\\Users\\Zoë Ops\\AppData\\Local",
      USERPROFILE: "C:\\Users\\Zoë Ops",
      TEMP: "C:\\Temp\\Zoë",
      TMP: "C:\\Tmp",
    }, label);
    view.equal("HOME", "D:\\Profils\\Zoë Ops\\Maison");
    view.absent("XDG_CONFIG_HOME");
    view.absent("XDG_DATA_HOME");
    view.equal("TMPDIR", "C:\\Temp\\Zoë");
  }

  // One usable XDG root under HOME is kept and the other stays absent rather
  // than being overridden from LOCALAPPDATA.
  {
    const label = "HOME with one XDG root";
    const view = launch({
      HOME: "D:\\Profils\\Zoë\\Maison",
      XDG_CONFIG_HOME: "D:\\Profils\\Zoë\\XDG Config",
      LOCALAPPDATA: "C:\\Users\\Zoë\\AppData\\Local",
      USERPROFILE: "C:\\Users\\Zoë",
      TEMP: "C:\\Temp",
    }, label);
    view.equal("HOME", "D:\\Profils\\Zoë\\Maison");
    view.equal("XDG_CONFIG_HOME", "D:\\Profils\\Zoë\\XDG Config");
    view.absent("XDG_DATA_HOME");
  }

  // Each XDG root is kept independently while the missing one comes from
  // LOCALAPPDATA.
  for (const [label, present, absent, value] of [
    ["XDG_CONFIG_HOME usable", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
      "\\\\server\\share\\Zoë\\config root"],
    ["XDG_DATA_HOME usable", "XDG_DATA_HOME", "XDG_CONFIG_HOME",
      "D:\\Config Zoë\\données"],
  ]) {
    const view = launch({
      [present]: value,
      LOCALAPPDATA: "C:\\Users\\Zoë\\AppData\\Local",
      USERPROFILE: "C:\\Users\\Zoë",
      TEMP: "C:\\Temp",
    }, label);
    view.equal(present, value);
    view.equal(absent, absent === "XDG_DATA_HOME"
      ? "C:\\Users\\Zoë\\AppData\\Local\\Data"
      : "C:\\Users\\Zoë\\AppData\\Local\\Config");
    view.absent("HOME");
  }

  // Roaming APPDATA is never used for the XDG roots; USERPROFILE supplies HOME.
  {
    const label = "roaming APPDATA ignored";
    const view = launch({
      APPDATA: "C:\\Users\\Zoë Ops\\AppData\\Roaming",
      USERPROFILE: "C:\\Users\\Zoë Ops",
      TEMP: "C:\\Temp Zoë",
    }, label);
    view.absent("XDG_CONFIG_HOME");
    view.absent("XDG_DATA_HOME");
    view.equal("HOME", "C:\\Users\\Zoë Ops");
    view.equal("TMPDIR", "C:\\Temp Zoë");
  }

  // Invalid XDG and HOME values are rejected and replaced from LOCALAPPDATA or
  // USERPROFILE.
  for (const bad of unusablePaths) {
    const label = `XDG_CONFIG_HOME unusable ${JSON.stringify(bad)}`;
    const view = launch({
      XDG_CONFIG_HOME: bad,
      HOME: bad,
      LOCALAPPDATA: "C:\\Users\\Zoë\\AppData\\Local",
      USERPROFILE: "C:\\Users\\Zoë",
    }, label);
    view.equal("XDG_CONFIG_HOME", "C:\\Users\\Zoë\\AppData\\Local\\Config");
    view.equal("XDG_DATA_HOME", "C:\\Users\\Zoë\\AppData\\Local\\Data");
  }
  for (const bad of ["relative", "C:foo", "\\root", "/root", ""]) {
    const label = `HOME unusable ${JSON.stringify(bad)}`;
    const view = launch({
      HOME: bad,
      LOCALAPPDATA: "relative\\local",
      USERPROFILE: "D:\\Profil Zoë",
    }, label);
    view.equal("HOME", "D:\\Profil Zoë");
    view.absent("XDG_CONFIG_HOME");
    view.absent("XDG_DATA_HOME");
  }

  // Missing everything leaves managed settings absent; no candidate is made
  // from the working directory.
  {
    const label = "all folder settings missing";
    const view = launch({}, label);
    for (const name of ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "HOME", "TMPDIR",
      "LOCALAPPDATA", "USERPROFILE", "TEMP", "TMP"]) {
      view.absent(name);
    }
  }
  {
    const label = "LOCALAPPDATA and USERPROFILE unusable";
    const view = launch({
      LOCALAPPDATA: "relative\\local",
      USERPROFILE: "\\\\server\\",
    }, label);
    view.absent("XDG_CONFIG_HOME");
    view.absent("XDG_DATA_HOME");
    view.absent("HOME");
    view.absent("TMPDIR");
  }
}

function checkPathForms(launch) {
  // Forward-slash drive paths are fully qualified.
  {
    const label = "LOCALAPPDATA forward slash";
    const view = launch({
      LOCALAPPDATA: "C:/Users/Zoë Ops/AppData/Local",
      USERPROFILE: "C:\\Users\\Zoë Ops",
      TEMP: "C:/Temp Zoë",
    }, label);
    assert.equal(
      normalizeSlashes(view.value("XDG_CONFIG_HOME")),
      "C:\\Users\\Zoë Ops\\AppData\\Local\\Config",
      `${label}: XDG_CONFIG_HOME`);
    assert.equal(
      normalizeSlashes(view.value("XDG_DATA_HOME")),
      "C:\\Users\\Zoë Ops\\AppData\\Local\\Data",
      `${label}: XDG_DATA_HOME`);
    view.absent("HOME");
    assert.equal(normalizeSlashes(view.value("TMPDIR")), "C:\\Temp Zoë",
      `${label}: TMPDIR`);
  }

  // Every fully qualified Windows directory form is accepted, including UNC
  // with forward or mixed separators and extended-length drive/UNC paths.
  for (const [label, base] of [
    ["standard UNC", "\\\\server\\partage\\Zoë Ops\\AppData"],
    ["standard UNC share root", "\\\\server\\partage"],
    ["forward-slash UNC", "//server/partage/Zoë Ops/AppData"],
    ["mixed-separator UNC backslash", "\\\\server/partage\\Zoë Ops/AppData"],
    ["mixed-separator UNC forward", "//server\\partage/Zoë Ops\\AppData"],
    ["drive absolute backslashes", "D:\\Users\\Zoë Ops\\AppData"],
    ["drive absolute forward slashes", "D:/Users/Zoë Ops/AppData"],
    ["extended drive absolute", "\\\\?\\C:\\Users\\Zoë Ops\\AppData"],
    ["extended drive absolute forward slashes", "\\\\?\\C:/Users/Zoë Ops/AppData"],
    ["extended drive mixed separators", "\\\\?\\C:\\Users/Zoë Ops/AppData"],
    ["extended UNC", "\\\\?\\UNC\\server\\partage\\Zoë Ops\\AppData"],
    ["extended UNC forward slashes", "\\\\?\\UNC\\server/partage/Zoë Ops/AppData"],
  ]) {
    const view = launch({
      LOCALAPPDATA: base,
      USERPROFILE: "C:\\Profil de repli Zoë",
      TEMP: "C:\\Temp Zoë",
    }, `LOCALAPPDATA ${label}`);
    view.canonical("XDG_CONFIG_HOME");
    view.canonical("XDG_DATA_HOME");
    assert.equal(normalizeSlashes(view.value("XDG_CONFIG_HOME")),
      `${normalizeSlashes(base)}\\Config`, `${label}: XDG_CONFIG_HOME`);
    assert.equal(normalizeSlashes(view.value("XDG_DATA_HOME")),
      `${normalizeSlashes(base)}\\Data`, `${label}: XDG_DATA_HOME`);
    view.absent("HOME");
  }

  // Every invalid/unusable path shape is rejected as a LOCALAPPDATA candidate
  // and falls back to USERPROFILE as HOME.
  for (const bad of unusablePaths) {
    const label = `LOCALAPPDATA unusable ${JSON.stringify(bad)}`;
    const view = launch({
      LOCALAPPDATA: bad,
      USERPROFILE: "C:\\Profils\\Zoë Ops",
      TEMP: "C:\\Temp Zoë",
    }, label);
    view.absent("XDG_CONFIG_HOME");
    view.absent("XDG_DATA_HOME");
    view.equal("HOME", "C:\\Profils\\Zoë Ops");
    view.equal("TMPDIR", "C:\\Temp Zoë");
  }
}

function checkTemporaryDirectory(launch) {
  // TMPDIR is kept whenever present, including empty; otherwise TEMP then TMP.
  {
    const label = "TMPDIR empty preserved";
    const view = launch({
      TMPDIR: "",
      TEMP: "C:\\Temp Zoë",
      TMP: "C:\\Tmp Zoë",
    }, label);
    view.canonical("TMPDIR");
    view.equal("TMPDIR", "");
    view.equal("TEMP", "C:\\Temp Zoë");
    view.equal("TMP", "C:\\Tmp Zoë");
  }
  {
    const label = "TMPDIR nonempty preserved";
    const view = launch({
      TMPDIR: "D:\\Temporary Zoë Ops",
      TEMP: "C:\\Temp",
    }, label);
    view.equal("TMPDIR", "D:\\Temporary Zoë Ops");
  }
  for (const [label, env, expected] of [
    ["TEMP then TMP", { TEMP: "C:\\Temp Zoë Ops", TMP: "C:\\Tmp" },
      "C:\\Temp Zoë Ops"],
    ["invalid TEMP falls to TMP", {
      TEMP: "relative\\temp", TMP: "\\\\server\\share\\Tmp Zoë",
    }, "\\\\server\\share\\Tmp Zoë"],
    ["empty TEMP falls to TMP", { TEMP: "", TMP: "C:\\Tmp Zoë" },
      "C:\\Tmp Zoë"],
    ["forward-slash TMP", { TMP: "C:/Tmp Zoë" }, "C:/Tmp Zoë"],
    ["mixed-case Tmp", { Tmp: "C:\\Mixed Tmp" }, "C:\\Mixed Tmp"],
    ["mixed-case temp", { temp: "C:\\Lower Temp" }, "C:\\Lower Temp"],
  ]) {
    const view = launch(env, label);
    view.canonical("TMPDIR");
    assert.equal(normalizeSlashes(view.value("TMPDIR")), normalizeSlashes(expected),
      `${label}: TMPDIR`);
  }
  {
    const label = "unusable TEMP and TMP";
    const view = launch({
      TEMP: "relative\\temp",
      TMP: "C:foo",
    }, label);
    view.absent("TMPDIR");
    view.equal("TEMP", "relative\\temp");
    view.equal("TMP", "C:foo");
  }
}

function checkCaseInsensitiveNames(launch) {
  // Windows names are recognized case-insensitively and duplicate spellings
  // are deduplicated before reaching the child.
  {
    const label = "lowercase localappdata";
    const view = launch({
      localappdata: "C:\\Users\\Zoë Ops\\AppData\\Local",
      userprofile: "C:\\Users\\Zoë Ops",
      temp: "C:\\Temp Zoë",
    }, label);
    view.canonical("XDG_CONFIG_HOME");
    view.canonical("XDG_DATA_HOME");
    view.equal("XDG_CONFIG_HOME", "C:\\Users\\Zoë Ops\\AppData\\Local\\Config");
    view.equal("XDG_DATA_HOME", "C:\\Users\\Zoë Ops\\AppData\\Local\\Data");
    view.absent("HOME");
    view.canonical("TMPDIR");
    view.equal("TMPDIR", "C:\\Temp Zoë");
  }
  {
    const label = "mixed-case HOME";
    const view = launch({
      Home: "D:\\Profils\\Zoë\\Maison",
      localappdata: "C:\\Users\\Zoë\\AppData\\Local",
    }, label);
    view.equal("HOME", "D:\\Profils\\Zoë\\Maison");
    view.absent("XDG_CONFIG_HOME");
    view.absent("XDG_DATA_HOME");
  }
  {
    const label = "mixed-case USERPROFILE";
    const view = launch({
      UserProfile: "C:\\Users\\Zoë Ops",
      LOCALAPPDATA: "relative\\local",
    }, label);
    view.equal("HOME", "C:\\Users\\Zoë Ops");
  }
  {
    const label = "mixed-case XDG root";
    const view = launch({
      xDg_Config_Home: "D:\\XDG mixte\\config",
      LOCALAPPDATA: "C:\\Users\\Zoë\\AppData\\Local",
    }, label);
    view.equal("XDG_CONFIG_HOME", "D:\\XDG mixte\\config");
    view.canonical("XDG_DATA_HOME");
    view.equal("XDG_DATA_HOME", "C:\\Users\\Zoë\\AppData\\Local\\Data");
  }
  {
    const label = "duplicate case spellings";
    const view = launch({
      LOCALAPPDATA: "C:\\Shared\\Local Zoë",
      localappdata: "C:\\Shared\\Local Zoë",
      USERPROFILE: "C:\\Users\\Zoë",
      TEMP: "C:\\Temp Zoë",
      temp: "C:\\Temp Zoë",
      XDG_CONFIG_HOME: "D:\\XDG Config Zoë",
      xdg_config_home: "D:\\XDG Config Zoë",
      VIBE_PROBE_DUPE: "same=value",
      vibe_probe_dupe: "same=value",
    }, label);
    view.equal("XDG_CONFIG_HOME", "D:\\XDG Config Zoë");
    view.equal("XDG_DATA_HOME", "C:\\Shared\\Local Zoë\\Data");
    view.equal("TMPDIR", "C:\\Temp Zoë");
    view.equal("VIBE_PROBE_DUPE", "same=value");
  }
}

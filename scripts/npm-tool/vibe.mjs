#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { readFileSync, statSync } from "node:fs";
import { win32 } from "node:path";
import { fileURLToPath } from "node:url";
import { host } from "./target.mjs";

function isSeparator(character) {
  return character === "\\" || character === "/";
}

function isAsciiLetter(character) {
  return (character >= "A" && character <= "Z")
    || (character >= "a" && character <= "z");
}

function isNamespacePrefix(value, marker) {
  return value.length >= 4
    && isSeparator(value[0])
    && isSeparator(value[1])
    && value[2] === marker
    && isSeparator(value[3]);
}

function startsWithDriveAbsolute(value) {
  return value.length >= 3
    && isAsciiLetter(value[0])
    && value[1] === ":"
    && isSeparator(value[2]);
}

function hasUncServerAndShare(parts) {
  return parts.length >= 2 && parts[0] !== "" && parts[1] !== "";
}

function isUncRoot(root) {
  const parts = root.split(/[\\/]/);
  return parts.length >= 4
    && parts[0] === ""
    && parts[1] === ""
    && hasUncServerAndShare(parts.slice(2));
}

function isExtendedUnc(rest) {
  if (rest.length < 4
    || rest.slice(0, 3).toUpperCase() !== "UNC"
    || !isSeparator(rest[3])) {
    return false;
  }
  return hasUncServerAndShare(rest.slice(4).split(/[\\/]/));
}

function isFullyQualifiedWindowsPath(value) {
  if (typeof value !== "string" || value.length === 0) return false;
  if (!win32.isAbsolute(value)) return false;
  // Reject device namespaces such as \\.\pipe\name and //./pipe/name.
  if (isNamespacePrefix(value, ".")) return false;
  if (isNamespacePrefix(value, "?")) {
    const rest = value.slice(4);
    return startsWithDriveAbsolute(rest) || isExtendedUnc(rest);
  }
  const { root } = win32.parse(value);
  return startsWithDriveAbsolute(root) || isUncRoot(root);
}

function windowsChildEnvironment(environment) {
  // Windows compares environment names without regard to case. Keep one entry
  // per name and preserve the first spelling supplied by the caller.
  const entries = new Map();
  for (const [name, value] of Object.entries(environment)) {
    const key = name.toLowerCase();
    if (!entries.has(key)) entries.set(key, { name, value });
  }
  const find = key => entries.get(key);
  const set = (name, value) => entries.set(name.toLowerCase(), { name, value });
  const usable = key => {
    const entry = find(key);
    return entry !== undefined && isFullyQualifiedWindowsPath(entry.value);
  };
  const rejectUnusable = key => {
    if (find(key) !== undefined && !usable(key)) entries.delete(key);
  };

  const homeUsable = usable("home");
  const xdgConfigUsable = usable("xdg_config_home");
  const xdgDataUsable = usable("xdg_data_home");
  const localAppDataUsable = usable("localappdata");
  const userProfileUsable = usable("userprofile");

  // Both usable XDG roots leave HOME exactly as supplied, including a
  // non-absolute value. A usable HOME leaves missing XDG roots alone.
  // Otherwise fill missing XDG roots from LOCALAPPDATA, or use USERPROFILE.
  const bothXdgUsable = xdgConfigUsable && xdgDataUsable;
  if (!bothXdgUsable) {
    rejectUnusable("xdg_config_home");
    rejectUnusable("xdg_data_home");
  }
  if (!bothXdgUsable && !homeUsable) {
    rejectUnusable("home");
    if (localAppDataUsable) {
      const localAppData = find("localappdata").value;
      if (!xdgConfigUsable) {
        set("XDG_CONFIG_HOME", win32.join(localAppData, "Config"));
      }
      if (!xdgDataUsable) {
        set("XDG_DATA_HOME", win32.join(localAppData, "Data"));
      }
    } else if (userProfileUsable) {
      set("HOME", find("userprofile").value);
    }
  }

  if (find("tmpdir") === undefined) {
    for (const key of ["temp", "tmp"]) {
      const entry = find(key);
      if (entry !== undefined && isFullyQualifiedWindowsPath(entry.value)) {
        set("TMPDIR", entry.value);
        break;
      }
    }
  }

  return Object.fromEntries(
    [...entries.values()].map(({ name, value }) => [name, value]),
  );
}

function launch() {
  const { name, program } = host();
  const { version, engines } = JSON.parse(readFileSync(new URL("./package.json", import.meta.url)));
  // ESM resolution follows npm's nested or hoisted layout and ignores NODE_PATH.
  const manifest = new URL(import.meta.resolve(`${name}/package.json`));
  const installed = JSON.parse(readFileSync(manifest));
  if (installed.name !== name || installed.version !== version) {
    throw new Error(`native package mismatch: expected ${name} at version ${version}`);
  }
  const path = fileURLToPath(new URL(program, manifest));
  if (!statSync(path).isFile()) throw new Error(`missing program in ${name}`);
  const args = process.argv.slice(2);
  if (process.platform !== "win32") {
    // Replace the launcher so the caller owns and signals the tool directly.
    if (typeof process.execve !== "function") {
      throw new Error(`Node.js ${engines.node} with process.execve is required on POSIX`);
    }
    // Node 22.15.0 and 23.11.0 pass an empty environment if omitted.
    process.execve(path, [path, ...args], process.env);
  } else {
    const result = spawnSync(path, args, {
      env: windowsChildEnvironment(process.env),
      stdio: "inherit",
    });
    if (result.error) throw result.error;
    process.exitCode = result.status ?? 1;
  }
}

try {
  launch();
} catch (error) {
  console.error(`vibe: ${error.message}`);
  process.exitCode = 1;
}

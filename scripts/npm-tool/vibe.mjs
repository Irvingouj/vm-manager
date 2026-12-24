#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { readFileSync, statSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { host } from "./target.mjs";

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
    const result = spawnSync(path, args, { stdio: "inherit" });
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

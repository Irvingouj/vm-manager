#!/usr/bin/env node
// The SDK's build-side program (blackbox/CONTRACT.md, "The SDK: The tooling"):
//
//   node <sdk>/tooling/main.js manifest <project directory>
//   node <sdk>/tooling/main.js bundle <project directory> [--map <file>]
//   node <sdk>/tooling/main.js positions <source map file> <what is asked, as JSON>
//   node <sdk>/tooling/main.js globals [--declarations]
//
// Exit code 0 with the answer on standard output; 2 with { "error": ... } on
// standard output for a Manifest that cannot be taken or a project that does
// not build; 1 with a message on standard error for anything else.
import { existsSync, readFileSync, statSync } from "node:fs";
import { bundleProject } from "./bundle.js";
import { mapPositions, readAsked } from "./positions.js";
import { globals } from "./globals.js";
import { readManifest } from "./manifest.js";
const USAGE = "usage: node tooling/main.js manifest <project directory>, node tooling/main.js bundle <project directory> [--map <file>], node tooling/main.js positions <source map file> <json>, or node tooling/main.js globals [--declarations]";
function out(text, code) {
    process.exitCode = code;
    process.stdout.write(text);
}
async function main(args) {
    const [command, project, ...rest] = args;
    if (command === "globals")
        return out(globals(args.slice(1)), 0);
    if (command === "positions") {
        const asked = rest.length === 1 && rest[0] !== undefined ? readAsked(rest[0]) : null;
        if (project === undefined || asked === null)
            throw new Error(USAGE);
        return out(`${JSON.stringify(mapPositions(readFileSync(project, "utf8"), asked))}\n`, 0);
    }
    const map = command === "bundle" && rest.length === 2 && rest[0] === "--map" ? rest[1] : undefined;
    if ((command !== "manifest" && command !== "bundle") ||
        project === undefined ||
        (rest.length > 0 && map === undefined)) {
        throw new Error(USAGE);
    }
    if (!existsSync(project) || !statSync(project).isDirectory()) {
        throw new Error(`no project directory ${project}`);
    }
    if (command === "manifest") {
        const read = readManifest(project);
        if ("error" in read)
            return out(`${JSON.stringify({ error: read.error })}\n`, 2);
        return out(`${JSON.stringify(read.manifest)}\n`, 0);
    }
    const built = await bundleProject(project, map === undefined ? {} : { map });
    if ("error" in built)
        return out(`${JSON.stringify({ error: built.error })}\n`, 2);
    return out(built.bundle, 0);
}
main(process.argv.slice(2)).catch((error) => {
    process.exitCode = 1;
    process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
});

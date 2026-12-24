import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { checkLimits } from './sdk_limits.mjs';

// Distinct page sizes expose a check that reads the other limit.
const host = {
  HISTORY_LIMIT: 1000, HISTORY_DEFAULT_LIMIT: 100,
  PAGE: 500, DEFAULT_PAGE: 50, CHUNK: 64 * 1024, CONTENT_TYPE_BYTES: 255,
};
const history = `// const MAX_LIMIT = 9;
const DEFAULT_LIMIT = 100;
const MAX_LIMIT = 1000;`;
const decoy = `export interface Other {
  /** 1 to 17 printable ASCII characters holding a slash. */
  readonly contentType?: string;
  /** How many changes at most: an integer from 1 to 8; 4 when left out. */
  readonly limit?: number;
}`;
const changes = `export interface HistoryOptions {
  /** How many changes at most: an integer from 1 to 1000; 100 when left out. */
  readonly limit?: number;
}`;
const file = `/** A file the host opened. The host feeds it in chunks of at most 64 KiB:
 * the file ends after exactly \`range.length\` bytes. */
export interface StoredFile extends FileInfo {
  readonly body: ReadableStream<Uint8Array>;
}`;
const list = `export interface ListOptions {
  /** The most files and folders a page holds: 1 to 500; 50 without it. */
  readonly limit?: number;
}`;
const put = `export interface PutOptions {
  /** 1 to 255 printable ASCII characters holding a \`/\`; without it, the key's extension gives it. */
  readonly contentType?: string;
}`;
const types = [decoy, changes, file, list, put].join('\n');
checkLimits(types, history, host);
checkLimits(
  [put, list, file, changes, decoy].join('\n')
    .replaceAll('; ', ',\n   * ').replace('64 KiB:', '64   KiB.'),
  'const MAX_LIMIT=1_000;\nconst DEFAULT_LIMIT=100;',
  host,
);

function refuses(fact, source, constants = history, expected = host) {
  assert.throws(() => checkLimits(source, constants, expected),
    error => error instanceof Error && error.message.includes(fact), fact);
}

// A correct copy on another declaration cannot rescue a broken fact.
for (const [fact, declaration, edits] of [
  ['HistoryOptions.limit', changes, [
    ['changes', 'bytes'],
    ['1000', '999'], ['100 when', '99 when'], ['1000;', '1000 bytes;'],
    ['100 when', '100 KiB when'], ['100 when left out', 'optional'],
    ['100 when', '100 when left out; 90 when'],
  ]],
  ['ListOptions.limit', list, [
    ['files and folders', 'changes'],
    ['500', '501'], ['50 without', '51 without'], ['500;', '500 KiB;'],
    ['50 without', '50 bytes without'], ['1 to 500', '1 to 500 or 1 to 400'],
  ]],
  ['PutOptions.contentType', put, [
    ['255', '256'], ['ASCII characters', 'Unicode characters'],
    ['255 printable ASCII characters', '255 KiB'], ['1 to 255', '1 to 255 or 1 to 127'],
  ]],
  ['StoredFile', file, [
    ['64', '65'], ['KiB', 'KB'], ['KiB', 'bytes'], ['64 KiB', '64'],
    ['64 KiB', '64 KiB or at most 32 KiB'],
  ]],
]) {
  const [name, member] = fact.split('.');
  const copy = declaration.replace(name, 'Unrelated');
  refuses(fact, types.replace(declaration, copy));
  if (member) refuses(fact, types.replace(declaration, declaration.replace(` ${member}?`, ' other?')));
  for (const [before, after] of edits) {
    refuses(fact, `${copy}\n${types.replace(declaration, declaration.replace(before, after))}`);
  }
}

for (const [name, value] of [['MAX_LIMIT', 1000], ['DEFAULT_LIMIT', 100]]) {
  refuses(name, types, history.replace(`= ${value};`, '= 7;'));
  refuses(name, types, history.replace(`const ${name} = ${value};`, ''));
  refuses(name, types, `${history}\nconst ${name} = 7;`);
}
refuses('StoredFile', types, history, { ...host, CHUNK: 64 });

// structure_facts passes the values read from the host's Rust declarations.
if (process.argv[2]) {
  checkLimits(readFileSync('sdk/src/types.ts', 'utf8'),
    readFileSync('sdk/src/history.ts', 'utf8'), JSON.parse(process.argv[2]));
}

import assert from 'node:assert/strict';
import ts from 'typescript';

function one(items, fact) {
  assert.equal(items.length, 1, `${fact}: expected one, found ${items.length}`);
  return items[0];
}

function statements(path, source) {
  const file = ts.createSourceFile(path, source, ts.ScriptTarget.Latest);
  assert.equal(file.parseDiagnostics.length, 0, `${path}: invalid TypeScript`);
  return file.statements;
}

export function checkLimits(typesSource, historySource, host) {
  const constants = statements('sdk/src/history.ts', historySource)
    .filter(s => ts.isVariableStatement(s) && (s.declarationList.flags & ts.NodeFlags.Const))
    .flatMap(s => [...s.declarationList.declarations]);
  for (const [name, key] of [['MAX_LIMIT', 'HISTORY_LIMIT'], ['DEFAULT_LIMIT', 'HISTORY_DEFAULT_LIMIT']]) {
    const fact = `sdk/src/history.ts: ${name}`;
    let value = one(constants.filter(c => c.name.text === name), fact).initializer;
    while (value && ts.isParenthesizedExpression(value)) value = value.expression;
    assert.ok(value && ts.isNumericLiteral(value), `${fact}: expected a number`);
    assert.equal(Number(value.text), host[key], `${fact} must match ${key}`);
  }

  const interfaces = statements('sdk/src/types.ts', typesSource).filter(ts.isInterfaceDeclaration);
  function documentation(target, pattern, unit) {
    const fact = `sdk/src/types.ts: ${target}`;
    const [name, property] = target.split('.');
    const type = one(interfaces.filter(i => i.name.text === name), `${fact} interface`);
    const node = property
      ? one(type.members.filter(m => ts.isPropertySignature(m) && m.name.text === property), `${fact} property`)
      : type;
    const doc = one(node.jsDoc ?? [], `${fact} JSDoc`);
    const text = ts.getTextOfJSDocComment(doc.comment)?.replace(/\s+/g, ' ') ?? '';
    if (unit) assert.match(text, unit, `${fact}: expected ${unit} in "${text}"`);
    const match = one([...text.matchAll(pattern)], `${fact} limit in "${text}"`);
    // A second range, default or alternative size can be only a partial
    // match. Reject extra quantities even if the first claim was right.
    assert.equal(text.match(/\d+/g)?.length, match[0].match(/\d+/g).length,
      `${fact}: ambiguous quantities in "${text}"`);
    return match.slice(1).map(Number);
  }

  for (const [target, unit, max, fallback] of [
    ['HistoryOptions.limit', /\bchanges\b/i, 'HISTORY_LIMIT', 'HISTORY_DEFAULT_LIMIT'],
    ['ListOptions.limit', /\bfiles and folders\b/i, 'PAGE', 'DEFAULT_PAGE'],
  ]) {
    const [limit, omitted] = documentation(target,
      /\b1 to (\d+)[\s,;:()–—.]+(?<!\.)(\d+) (?:when left out|without it)\b/g, unit);
    assert.equal(limit, host[max], `${target} maximum must match ${max}`);
    assert.equal(omitted, host[fallback], `${target} default must match ${fallback}`);
  }
  const [characters] = documentation('PutOptions.contentType', /\b1 to (\d+) printable ASCII characters\b/g);
  assert.equal(characters, host.CONTENT_TYPE_BYTES, 'PutOptions.contentType: one byte per printable ASCII character');
  const [kib] = documentation('StoredFile', /\bchunks of at most (\d+) KiB\b/g);
  assert.equal(kib * 1024, host.CHUNK, 'StoredFile: chunk size in KiB must match CHUNK in bytes');
}

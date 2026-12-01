// Checks syntaxes/prom.tmLanguage.json before the grammar tests run:
// it is valid JSON, every `#include` points at a rule that exists, and every
// regular expression compiles. VS Code runs them with Oniguruma, whose
// WebAssembly build does not report syntax errors, so they are compiled here
// as JavaScript Unicode regular expressions: the grammar keeps to the syntax
// both engines share (\p{L}, lookbehind, no possessive quantifiers).
//
//   node scripts/check-grammar.mjs
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));

const path = join(here, '..', 'syntaxes', 'prom.tmLanguage.json');
let grammar;
try {
  grammar = JSON.parse(readFileSync(path, 'utf8'));
} catch (e) {
  console.error(`${path}: not valid JSON: ${e.message}`);
  process.exit(1);
}

const problems = [];
let regexes = 0;
const repo = grammar.repository ?? {};

function visit(node, where) {
  if (Array.isArray(node)) return node.forEach((n, i) => visit(n, `${where}[${i}]`));
  if (!node || typeof node !== 'object') return;
  for (const key of ['match', 'begin', 'end', 'while']) {
    if (typeof node[key] !== 'string') continue;
    regexes++;
    // `end` and `while` may refer to groups of `begin` (\1); give them a
    // stand-in so that they compile on their own.
    const source = key === 'end' || key === 'while' ? node[key].replace(/\\(\d)/g, '(?:x)') : node[key];
    try {
      new RegExp(source, 'u');
    } catch (e) {
      problems.push(`${where}.${key}: ${e.message}\n    ${node[key]}`);
    }
  }
  if (typeof node.include === 'string' && node.include.startsWith('#') && !(node.include.slice(1) in repo)) {
    problems.push(`${where}: include ${node.include} points at nothing`);
  }
  for (const [k, v] of Object.entries(node)) {
    if (typeof v === 'object') visit(v, `${where}.${k}`);
  }
}

if (grammar.scopeName !== 'source.prom') problems.push('scopeName must be source.prom');
visit(grammar, 'grammar');

if (problems.length) {
  console.error(problems.join('\n'));
  process.exit(1);
}
console.log(`grammar ok: ${regexes} regular expressions, ${Object.keys(repo).length} rules`);

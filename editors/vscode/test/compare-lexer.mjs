// Compares this grammar with prom's own lexer, character by character.
//
//   node test/compare-lexer.mjs [--js path/to/prom_playground.js] [files or folders ...]
//
// The playground (playground/ in this repository) colors code with the real
// lexer: `tokens(text)` gives `[class, start, end, ...]`. This script colors
// the same files with the TextMate grammar, maps each scope to the class the
// playground would use, and prints every line where the two disagree on a
// character that is not white space. It exits with 1 if any line differs.
//
// The playground module comes from `playground/build.sh` (it is left in
// target/playground) or from a copy of the website (play/prom_playground.js).
// Without file arguments it reads examples/, tests/fixtures/ and
// editors/vscode/tests/ of this repository.
//
// It is a tool for people changing the grammar, not part of `npm test`: the
// grammar tests in tests/ do not need a WebAssembly build of prom.
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const repo = join(here, '..', '..', '..');
const require = createRequire(import.meta.url);
const vsctm = require('vscode-textmate');
const onig = require('vscode-oniguruma');

// ----- arguments -----

const args = process.argv.slice(2);
let js = null;
const inputs = [];
for (let i = 0; i < args.length; i++) {
  if (args[i] === '--js') js = args[++i];
  else inputs.push(args[i]);
}
js ??= [join(repo, 'target', 'playground', 'prom_playground.js'), join(repo, '..', 'promlang.dev', 'play', 'prom_playground.js')].find(existsSync);
if (!js || !existsSync(js)) {
  console.error('prom_playground.js not found: run playground/build.sh, or pass --js path/to/prom_playground.js');
  process.exit(2);
}
if (!inputs.length) inputs.push(join(repo, 'examples'), join(repo, 'tests', 'fixtures'), join(repo, 'editors', 'vscode', 'tests'));

function promFiles(p) {
  if (statSync(p).isDirectory()) return readdirSync(p).sort().flatMap((n) => promFiles(join(p, n)));
  return p.endsWith('.prom') ? [p] : [];
}
const files = inputs.flatMap(promFiles);

// ----- the lexer, through the playground module -----

const prom = await import(pathToFileURL(js));
prom.initSync({ module: readFileSync(join(dirname(js), 'prom_playground_bg.wasm')) });
// The numbers `tokens()` returns (playground/src/highlight.rs). Keywords and
// contextual words look the same on the page, so they are one class here.
const LEXER = [null, 'kw', 'kw', 'ty', 'st', 'es', 'nu', 'cm', 'pr', 'rs', 'er'];

function lexerClasses(text) {
  const out = new Array(text.length).fill(null);
  const t = prom.tokens(text);
  for (let i = 0; i < t.length; i += 3) out.fill(LEXER[t[i]], t[i + 1], t[i + 2]);
  return out;
}

// ----- the grammar -----

const wasm = readFileSync(require.resolve('vscode-oniguruma/release/onig.wasm')).buffer;
await onig.loadWASM(wasm);
const registry = new vsctm.Registry({
  onigLib: Promise.resolve({ createOnigScanner: (p) => new onig.OnigScanner(p), createOnigString: (s) => new onig.OnigString(s) }),
  loadGrammar: async () => vsctm.parseRawGrammar(readFileSync(join(here, '..', 'syntaxes', 'prom.tmLanguage.json'), 'utf8'), 'prom.tmLanguage.json'),
});
const grammar = await registry.loadGrammar('source.prom');

/** The playground class for the innermost scope that has one. */
function scopeClass(scopes) {
  for (let i = scopes.length - 1; i >= 0; i--) {
    const s = scopes[i];
    if (s.startsWith('string.unquoted.prompt')) return 'pr';
    if (s.startsWith('constant.character.escape')) return 'es';
    if (s.startsWith('invalid.illegal.reserved')) return 'rs';
    if (s.startsWith('invalid.illegal')) return 'er';
    if (s.startsWith('comment')) return 'cm';
    if (s.startsWith('string.quoted')) return 'st';
    if (s.startsWith('constant.numeric')) return 'nu';
    if (s.startsWith('support.type')) return 'ty';
    // Symbols (`+`, `->`) are not colored by the lexer; `and`, `or`, `not`,
    // `is` are keywords.
    if (s === 'keyword.operator.prom') return null;
    if (s.startsWith('keyword') || s.startsWith('constant.language')) return 'kw';
  }
  return null;
}

function grammarClasses(text) {
  const lines = text.split('\n');
  const out = [];
  let state = vsctm.INITIAL;
  for (const line of lines) {
    const r = grammar.tokenizeLine(line, state);
    const cls = new Array(line.length).fill(null);
    for (const t of r.tokens) cls.fill(scopeClass(t.scopes), t.startIndex, Math.min(t.endIndex, line.length));
    out.push(...cls, null); // the newline
    state = r.ruleStack;
  }
  out.pop();
  return out;
}

// ----- compare -----

const show = (c) => c ?? '--';
let differences = 0;
for (const file of files) {
  let text = readFileSync(file, 'utf8');
  // The grammar tests (tests/*.prom) are compared without their `# ^^^`
  // assertion lines, as vscode-tmgrammar-test reads them: those lines are
  // comments at column 0, which would end every block they sit in.
  // `lineNo` keeps the numbers of the lines in the file.
  let lineNo = text.split('\n').map((_, i) => i + 1);
  if (text.startsWith('# SYNTAX TEST')) {
    const keep = text.split('\n').map((l, i) => i > 0 && !/^#\s*(\^|<-)/.test(l));
    lineNo = lineNo.filter((_, i) => keep[i]);
    text = text.split('\n').filter((_, i) => keep[i]).join('\n');
  }
  const a = lexerClasses(text);
  const b = grammarClasses(text);
  let start = 0;
  text.split('\n').forEach((line, n) => {
    const diffs = [];
    for (let i = 0; i < line.length; i++) {
      const x = a[start + i], y = b[start + i];
      if (x !== y && !/\s/.test(line[i]) && line[i] !== '\r') diffs.push(i);
    }
    if (diffs.length) {
      differences++;
      // Group neighbouring characters that differ in the same way.
      const parts = [];
      for (const i of diffs) {
        const last = parts[parts.length - 1];
        const key = `${show(a[start + i])}/${show(b[start + i])}`;
        if (last && last.key === key && i <= last.end + 1) last.end = i;
        else parts.push({ key, from: i, end: i });
      }
      console.log(`${relative(repo, file)}:${lineNo[n]}: ${line}`);
      for (const p of parts) console.log(`    col ${p.from + 1}: \`${line.slice(p.from, p.end + 1)}\` lexer ${p.key.replace('/', ', grammar ')}`);
    }
    start += line.length + 1;
  });
}
console.log(`${files.length} files, ${differences} line(s) where the grammar and the lexer differ`);
process.exit(differences ? 1 : 0);

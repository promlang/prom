// The browser half of playground/test-depth.sh: starts headless Chrome,
// talks to it over the DevTools protocol (no packages needed, Node 22+),
// and runs deep recursion in the two builds the script serves:
//
//   node playground/test-depth.mjs http://127.0.0.1:<port>
//
// /real/  the playground as deployed: 250 levels work, 251 give prom's
//         "too deep" error, and the module keeps working afterwards. The
//         prom checker (spec/typed.md §6.59) goes as deep as `prom check`
//         (1000 levels): `if` blocks nested 196 deep are checked, 197 are
//         too deep for it, as for `prom check` (197 and 198 at PROM-143:
//         the front end written in prom has since taken one level more).
// /probe/ the same with no practical limit: the deepest run that works
//         before Chrome's stack runs out, which must be at least twice 250,
//         and the deepest `if` blocks the prom checker checks, at least
//         twice 196.

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const LIMIT = 250;
// The deepest `if` blocks the prom checker checks within its 1000 levels
// (`prom check` gives the same).
const NESTED = 196;
const base = process.argv[2];
if (!base) throw new Error('usage: node test-depth.mjs http://127.0.0.1:<port>');

// countdown n: n + 1 levels. walk_n n: n + 2 levels (walk_n, then walk for
// i = 1 to n + 1), each level holding a list of records and a record.
const SOURCE = `item has:
    name: text
    score: integer

total has:
    count: integer
    score: integer

flow countdown n as integer, gives integer:
    if n <= 0:
        finish with 0
    set rest to run countdown with n: n - 1
    finish with rest + 1

flow make n as integer, gives list of item:
    set out to []
    for each i from 1 to n:
        add { name: "item " + text_of(i), score: i } to out
    finish with out

flow walk items as list of item and i as integer, gives total:
    if i > count(items):
        finish with total { count: 0, score: 0 }
    set rest to run walk with items: items, i: i + 1
    set here to item(items, i)
    finish with total { count: rest.count + 1, score: rest.score + here.score }

flow walk_n n as integer, gives total:
    set items to run make with n: n
    finish with run walk with items: items, i: 1

test "${LIMIT} levels of countdown (offline)" for countdown:
    n: ${LIMIT - 1}
    expect result: ${LIMIT - 1}

test "${LIMIT} levels of a walk over records (offline)" for walk_n:
    n: ${LIMIT - 2}
    expect result: total { count: ${LIMIT - 2}, score: ${((LIMIT - 2) * (LIMIT - 1)) / 2} }

test "${LIMIT + 1} levels are too deep (offline)" for countdown:
    n: ${LIMIT}
    expect result: ${LIMIT}
`;

function chromePath() {
  const tries = [
    process.env.CHROME,
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/Applications/Chromium.app/Contents/MacOS/Chromium',
    ...['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser'].flatMap((n) =>
      (process.env.PATH || '').split(path.delimiter).map((d) => path.join(d, n))),
  ];
  const found = tries.find((p) => p && fs.existsSync(p));
  if (!found) throw new Error('Chrome not found; set CHROME to its path');
  return found;
}

async function startChrome() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'prom-depth-'));
  const proc = spawn(chromePath(), [
    '--headless=new', '--remote-debugging-port=0', `--user-data-dir=${dir}`,
    '--no-first-run', '--no-default-browser-check', 'about:blank',
  ], { stdio: 'ignore' });
  const file = path.join(dir, 'DevToolsActivePort');
  for (let i = 0; i < 200 && !fs.existsSync(file); i++) await new Promise((r) => setTimeout(r, 100));
  const port = fs.readFileSync(file, 'utf8').split('\n')[0];
  const stop = async () => {
    const gone = new Promise((r) => proc.once('exit', r));
    proc.kill();
    await gone;
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  };
  return { port, stop };
}

function connect(url) {
  const ws = new WebSocket(url);
  let id = 0;
  const waiting = new Map();
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.id && waiting.has(m.id)) {
      const { ok, fail } = waiting.get(m.id);
      waiting.delete(m.id);
      m.error ? fail(new Error(m.error.message)) : ok(m.result);
    }
  };
  const send = (method, params = {}) => new Promise((ok, fail) => {
    waiting.set(++id, { ok, fail });
    ws.send(JSON.stringify({ id, method, params }));
  });
  return new Promise((ok) => { ws.onopen = () => ok({ send, close: () => ws.close() }); });
}

// Runs `fn(arg)` in the page and gives back its JSON result.
async function inPage(cdp, fn, arg) {
  const r = await cdp.send('Runtime.evaluate', {
    expression: `(${fn})(${JSON.stringify(arg)})`,
    awaitPromise: true,
    returnByValue: true,
  });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
  return r.result.value;
}

// `n` blocks of `if`, one inside the other.
function nested(n) {
  let body = '', indent = '    ';
  for (let i = 0; i < n; i++) { body += `${indent}if yes:\n`; indent += '    '; }
  return `flow f, gives integer:\n${body}${indent}finish with 1\n    finish with 0\n`;
}

// In the page: the deployed build, through the calls /play/ makes.
async function real({ source, limit, nestedFits, nestedDeep }) {
  const m = await import('/real/prom_playground.js');
  await m.default();
  const call = (what, f) => {
    try { return JSON.parse(f()); } catch (e) { return { crashed: `${what}: ${e}` }; }
  };
  const run = (flow, n) => call(`run ${flow} ${n}`,
    () => m.run('deep.prom', source, JSON.stringify({ flow, inputs: { n }, answers: [] })));
  return {
    check: call('check', () => m.check('deep.prom', source)),
    test: call('test', () => m.test('deep.prom', source)),
    countdownFits: run('countdown', limit - 1),
    countdownDeep: run('countdown', limit),
    walkFits: run('walk_n', limit - 2),
    walkDeep: run('walk_n', limit - 1),
    veryDeep: run('countdown', 100000),
    afterwards: run('countdown', limit - 1),
    nestedFits: call('check nested', () => m.check('deep.prom', nestedFits)),
    nestedDeep: call('check nested deeper', () => m.check('deep.prom', nestedDeep)),
    checkAfterwards: call('check afterwards', () => m.check('deep.prom', source)),
  };
}

// In the page: the deepest `if` blocks the prom checker checks in the
// probe build, given how to write them (`nested`, as text).
async function probeChecker({ nested }) {
  const make = new Function(`return ${nested}`)();
  let k = 0;
  const works = async (n) => {
    const m = await import(`/probe/prom_playground.js?c=${k++}`);
    await m.default();
    try {
      return JSON.parse(m.check('deep.prom', make(n))).errors === 0;
    } catch {
      return false;
    }
  };
  let lo = 1, hi = 20000;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (await works(mid)) lo = mid; else hi = mid;
  }
  return lo;
}

// In the page: the deepest run of `flow` that works in the probe build.
async function probe({ source, flow }) {
  let k = 0;
  const works = async (n) => {
    // A fresh instance each time: one that ran out of stack is not reused.
    const m = await import(`/probe/prom_playground.js?k=${k++}`);
    await m.default();
    try {
      return JSON.parse(m.run('deep.prom', source,
        JSON.stringify({ flow, inputs: { n }, answers: [] }))).status === 'finished';
    } catch {
      return false;
    }
  };
  let lo = 1, hi = 100000;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (await works(mid)) lo = mid; else hi = mid;
  }
  return lo;
}

const failures = [];
const expect = (ok, what) => {
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}`);
  if (!ok) failures.push(what);
};

const chrome = await startChrome();
try {
  const version = await (await fetch(`http://127.0.0.1:${chrome.port}/json/version`)).json();
  console.log(version.Browser);
  const page = (await (await fetch(`http://127.0.0.1:${chrome.port}/json/list`)).json())
    .find((t) => t.type === 'page');
  const cdp = await connect(page.webSocketDebuggerUrl);
  await cdp.send('Page.enable');
  await cdp.send('Page.navigate', { url: base + '/' });
  await new Promise((r) => setTimeout(r, 500));

  const r = await inPage(cdp, real, {
    source: SOURCE, limit: LIMIT, nestedFits: nested(NESTED), nestedDeep: nested(NESTED + 1),
  });
  for (const [k, v] of Object.entries(r)) if (v.crashed) expect(false, `no crash: ${v.crashed}`);
  const tooDeep = (v) => v.status === 'error' && v.message?.includes(`more than ${LIMIT} levels deep`);
  expect(r.check.errors === 0, 'Check: no errors');
  expect(r.test.pass === 2 && r.test.fail === 1 && r.test.text?.includes(`more than ${LIMIT} levels deep`),
    `Test: ${LIMIT} levels pass, ${LIMIT + 1} fail with the "too deep" error`);
  expect(r.countdownFits.status === 'finished' && r.countdownFits.result === LIMIT - 1, `Run: countdown, ${LIMIT} levels`);
  expect(tooDeep(r.countdownDeep), `Run: countdown, ${LIMIT + 1} levels is too deep`);
  expect(r.walkFits.status === 'finished' && r.walkFits.result?.count === LIMIT - 2, `Run: walk over records, ${LIMIT} levels`);
  expect(tooDeep(r.walkDeep), `Run: walk over records, ${LIMIT + 1} levels is too deep`);
  expect(tooDeep(r.veryDeep), 'Run: countdown, 100001 levels is too deep');
  expect(r.afterwards.status === 'finished', 'the same module still runs afterwards');
  expect(r.nestedFits.errors === 0, `Check: ${NESTED} nested \`if\` blocks`);
  expect(r.nestedDeep.text?.includes('more than 1000 levels deep'),
    `Check: ${NESTED + 1} nested \`if\` blocks are too deep for the prom checker, as for \`prom check\``);
  expect(r.checkAfterwards.errors === 0, 'the same module still checks afterwards');

  for (const [flow, extra] of [['countdown', 1], ['walk_n', 2]]) {
    const levels = (await inPage(cdp, probe, { source: SOURCE, flow })) + extra;
    expect(levels >= 2 * LIMIT, `probe: ${flow} reaches ${levels} levels before the stack runs out (need ${2 * LIMIT})`);
  }
  const deepest = await inPage(cdp, probeChecker, { nested: nested.toString() });
  expect(deepest >= 2 * NESTED,
    `probe: the prom checker checks ${deepest} nested \`if\` blocks before the stack runs out (need ${2 * NESTED})`);
  cdp.close();
} finally {
  await chrome.stop();
}
if (failures.length) {
  console.log(`${failures.length} failed`);
  process.exit(1);
}
console.log('all passed');

// Runs the wasm32-wasip1 build of prom-wasm-vm with Node's WASI, the
// current folder as its own (scripts/wasm-vm.sh):
//
//   node tools/wasm-vm/run.mjs <prom-wasm-vm.wasm> <args>...
import { readFile } from 'node:fs/promises';
import { WASI } from 'node:wasi';
import process from 'node:process';

const [wasmPath, ...args] = process.argv.slice(2);
if (!wasmPath) {
  console.error('usage: node tools/wasm-vm/run.mjs <prom-wasm-vm.wasm> <args>...');
  process.exit(2);
}
const wasi = new WASI({
  version: 'preview1',
  args: ['prom-wasm-vm', ...args],
  env: {},
  preopens: { '.': process.cwd() },
  returnOnExit: true,
});
const module = await WebAssembly.compile(await readFile(wasmPath));
const instance = await WebAssembly.instantiate(module, wasi.getImportObject());
process.exitCode = wasi.start(instance);

// Builds crates/pricing-wasm for the browser into web/src/wasm/ (git-ignored).
//   node scripts/build-wasm.mjs [--dev]
// Needs a Rust toolchain with the wasm32-unknown-unknown target (rustup target add wasm32-unknown-unknown) and the
// wasm-bindgen CLI at the exact version in Cargo.lock (cargo install wasm-bindgen-cli --version <v>).
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';

const root = join(dirname(new URL(import.meta.url).pathname), '..');
const dev = process.argv.includes('--dev');
const env = { ...process.env };

// Homebrew's Rust has no wasm32 standard library; prefer rustup's toolchain when both are installed.
const rustup = spawnSync('rustup', ['which', 'cargo'], { encoding: 'utf8' });
if (rustup.status === 0) env.PATH = `${dirname(rustup.stdout.trim())}:${env.PATH}`;

const lock = readFileSync(join(root, 'Cargo.lock'), 'utf8');
const want = lock.match(/name = "wasm-bindgen"\nversion = "([^"]+)"/)?.[1];
const bindgen = [join(homedir(), '.cargo/bin/wasm-bindgen'), 'wasm-bindgen'].find(b => b === 'wasm-bindgen' || existsSync(b));
const have = spawnSync(bindgen, ['--version'], { encoding: 'utf8', env }).stdout?.trim().split(' ')[1];
if (!have) fail(`wasm-bindgen CLI not found. Install it: cargo install wasm-bindgen-cli --version ${want}`);
if (want && have !== want) fail(`wasm-bindgen CLI is ${have} but Cargo.lock has ${want}. Run: cargo install wasm-bindgen-cli --version ${want}`);

const profile = dev ? 'debug' : 'release';
run('cargo', ['build', '-p', 'bracket-pricing-wasm', '--target', 'wasm32-unknown-unknown', ...(dev ? [] : ['--release'])]);
const out = join(root, 'web/src/wasm');
run(bindgen, ['--target', 'web', '--weak-refs', '--out-dir', out, '--out-name', 'pricing_wasm',
  join(root, `target/wasm32-unknown-unknown/${profile}/pricing_wasm.wasm`)]);
if (!dev && spawnSync('wasm-opt', ['--version'], { env }).status === 0) {
  const wasm = join(out, 'pricing_wasm_bg.wasm');
  run('wasm-opt', ['-Os', '--enable-bulk-memory', '--enable-nontrapping-float-to-int', wasm, '-o', wasm]);
}
console.log(`[wasm] built web/src/wasm (${profile})`);

function run(cmd, args) {
  execFileSync(cmd, args, { cwd: root, stdio: 'inherit', env });
}
function fail(msg) {
  console.error(`[wasm] ${msg}`);
  process.exit(1);
}

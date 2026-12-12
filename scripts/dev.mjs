// Runs the Rust API server and the Vite dev server together. Rebuilds the WebAssembly pricing first if it's missing.
// Settings come from the environment, or from .env if there is one (see .env.example). Without DATABASE_URL the
// server uses a local Postgres database named "bracket" (createdb bracket).
//   pnpm dev
import { spawn, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';

if (existsSync('.env')) process.loadEnvFile('.env');

if (!existsSync('web/src/wasm/pricing_wasm.js')) {
  const r = spawnSync(process.execPath, ['scripts/build-wasm.mjs', '--dev'], { stdio: 'inherit' });
  if (r.status) process.exit(r.status);
}

const procs = [
  spawn('cargo', ['run', '-q', '-p', 'bracket-server'], { stdio: 'inherit' }),
  spawn(process.execPath, ['node_modules/vite/bin/vite.js'], { stdio: 'inherit' }),
];
const stop = () => { for (const p of procs) p.kill('SIGTERM'); process.exit(); };
process.on('SIGINT', stop);
process.on('SIGTERM', stop);
for (const p of procs) p.on('exit', code => { if (code) stop(); });

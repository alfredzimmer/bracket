// Builds the frontend for alfredz.me/bracket/ and copies it into the personal site's repo. The page is served by
// GitHub Pages and talks to the API on the backend host (which must list https://alfredz.me in CORS_ORIGINS).
//   pnpm build:site                       # API at the Render URL below, site repo next to this one
//   API_BASE=https://api.example.com SITE_DIR=../my-site pnpm build:site
import { spawnSync } from 'node:child_process';
import { cpSync, existsSync, rmSync } from 'node:fs';
import { resolve } from 'node:path';

const API_BASE = process.env.API_BASE ?? 'https://bracket-wqgh.onrender.com';
const SITE_DIR = resolve(process.env.SITE_DIR ?? '../alfredzimmer.github.io');
const target = resolve(SITE_DIR, 'public/bracket');
const out = resolve('dist-site');

if (!existsSync(resolve(SITE_DIR, 'astro.config.mjs'))) {
  console.error(`No Astro site at ${SITE_DIR}. Set SITE_DIR to the site repo.`);
  process.exit(1);
}

const run = (cmd, args, env = {}) => {
  const r = spawnSync(cmd, args, { stdio: 'inherit', env: { ...process.env, ...env } });
  if (r.status) process.exit(r.status);
};
run(process.execPath, ['scripts/build-wasm.mjs']);
run(process.execPath, ['node_modules/vite/bin/vite.js', 'build'], {
  BASE_PATH: '/bracket/',
  OUT_DIR: out,
  VITE_API_BASE: API_BASE,
});

rmSync(target, { recursive: true, force: true });
cpSync(out, target, { recursive: true });
console.log(`\nCopied the app to ${target} (API: ${API_BASE}). Commit and push the site to publish it.`);

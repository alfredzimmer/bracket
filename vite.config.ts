import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

const apiPort = Number(process.env.PORT ?? 8787);

export default defineConfig({
  root: 'web',
  // BASE_PATH / OUT_DIR let scripts/build-site.mjs build the copy served from alfredz.me/bracket/.
  base: process.env.BASE_PATH ?? '/',
  plugins: [react()],
  server: { proxy: { '/api': `http://localhost:${apiPort}` } },
  build: { outDir: process.env.OUT_DIR ?? '../dist', emptyOutDir: true, target: 'es2022' },
});

import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

const apiPort = Number(process.env.PORT ?? 8787);

export default defineConfig({
  root: 'web',
  plugins: [react()],
  server: { proxy: { '/api': `http://localhost:${apiPort}` } },
  build: { outDir: '../dist', emptyOutDir: true, target: 'es2022' },
});

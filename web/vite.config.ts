// Dev notes:
// The hub's live socket checks that `Origin` equals `Host` over https, so the
// vite dev server (plain http by default) cannot open /api/v1/live through the
// proxy. For real end-to-end testing run `npm run build` and let the hub serve
// web/dist. To use `npm run dev` with live data, serve it over https
// (`server.https`, e.g. with @vitejs/plugin-basic-ssl).
import { defineConfig } from 'vitest/config';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const hub = 'https://127.0.0.1:8443';

export default defineConfig({
  plugins: [svelte()],
  build: { outDir: 'dist', emptyOutDir: true },
  server: {
    proxy: {
      '/api': { target: hub, secure: false, changeOrigin: false, ws: true },
      '/ingest': { target: hub, secure: false, changeOrigin: false, ws: true },
    },
  },
  resolve: { conditions: ['browser'] },
  test: { environment: 'jsdom', include: ['src/**/*.test.ts'] },
});

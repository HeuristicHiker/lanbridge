import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

export default defineConfig({
  plugins: [svelte()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**'] },
  },
  build: {
    // Fonts stay as files next to the page; nothing is fetched at runtime.
    assetsInlineLimit: 0,
    target: ['chrome105', 'safari13'],
  },
});

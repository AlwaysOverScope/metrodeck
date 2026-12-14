import { defineConfig } from 'vite';
import vue from '@vitejs/plugin-vue';
import { fileURLToPath, URL } from 'node:url';

// Standalone design-lab app: renders Machines-page redesign concepts against the
// real MetroDeck design tokens with mock fleet data. Never talks to the daemon.
export default defineConfig({
  root: fileURLToPath(new URL('.', import.meta.url)),
  plugins: [vue()],
  clearScreen: false,
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('../src', import.meta.url)),
      '~design': fileURLToPath(new URL('.', import.meta.url)),
    },
  },
  server: {
    port: 5180,
    strictPort: true,
    // Bind all interfaces so the lab is reachable from LAN and Tailscale, not just the box itself.
    host: '0.0.0.0',
    watch: {
      usePolling: process.platform === 'linux' && process.cwd().startsWith('/mnt/'),
      interval: 400,
    },
  },
  build: {
    target: 'es2022',
    outDir: 'dist',
  },
});

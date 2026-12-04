import { defineConfig } from 'vite';
import vue from '@vitejs/plugin-vue';
import { execSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath, URL } from 'node:url';

const host = process.env.TAURI_DEV_HOST || '127.0.0.1';

function readAppVersion(): string {
  try {
    const raw = readFileSync(new URL('./package.json', import.meta.url), 'utf-8');
    const parsed = JSON.parse(raw) as { version?: string };
    return parsed.version || '0.1.0';
  } catch {
    return '0.1.0';
  }
}

function readGitSha(): string {
  try {
    return execSync('git rev-parse --short=8 HEAD', { stdio: ['ignore', 'pipe', 'ignore'] })
      .toString()
      .trim();
  } catch {
    return 'unknown';
  }
}

export default defineConfig({
  plugins: [vue()],
  clearScreen: false,
  define: {
    __AE_APP_VERSION__: JSON.stringify(readAppVersion()),
    __AE_GIT_SHA__: JSON.stringify(readGitSha()),
    __AE_BUILD_TIME__: JSON.stringify(new Date().toISOString()),
  },
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  server: {
    port: 1420,
    strictPort: true,
    host,
    hmr: process.env.TAURI_DEV_HOST
      ? {
          protocol: 'ws',
          host: process.env.TAURI_DEV_HOST,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ['**/src-tauri/**'],
      // Ensure reliable HMR on WSL /mnt/* NTFS mounts where inotify events can be missed
      usePolling: process.platform === 'linux' && process.cwd().startsWith('/mnt/'),
      interval: 400,
    },
  },
  envPrefix: ['VITE_', 'TAURI_ENV_*'],
  build: {
    target:
      process.env.TAURI_ENV_PLATFORM === 'windows'
        ? 'chrome105'
        : 'es2022',
    minify: !process.env.TAURI_ENV_DEBUG ? 'esbuild' : false,
    sourcemap: !!process.env.TAURI_ENV_DEBUG,
    outDir: 'dist',
  },
});

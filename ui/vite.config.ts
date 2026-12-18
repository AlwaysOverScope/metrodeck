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

function readAppChangelog(version: string): string {
  try {
    const raw = readFileSync(new URL('../CHANGELOG.md', import.meta.url), 'utf-8').replace(/\r\n/g, '\n');
    const ver = version.trim().replace(/^[vV]/, '');
    if (!ver) return '';
    let collecting = false;
    const collected: string[] = [];
    for (const line of raw.split('\n')) {
      if (line.startsWith('## [')) {
        if (collecting) break;
        const headingVer = line
          .slice(4)
          .split(']', 1)[0]
          .trim()
          .replace(/^[vV]/, '');
        if (headingVer === ver) {
          collecting = true;
        }
        continue;
      }
      if (collecting) collected.push(line);
    }
    const body = collected.join('\n').trim();
    if (!body || body === `- Release v${ver}` || body === `- Release ${ver}`) return '';
    return body.slice(0, 4000);
  } catch {
    return '';
  }
}

const appVersion = readAppVersion();

export default defineConfig({
  plugins: [vue()],
  clearScreen: false,
  define: {
    __AE_APP_VERSION__: JSON.stringify(appVersion),
    __AE_APP_CHANGELOG__: JSON.stringify(readAppChangelog(appVersion)),
    __AE_GIT_SHA__: JSON.stringify(readGitSha()),
    __AE_BUILD_TIME__: JSON.stringify(new Date().toISOString()),
    // Mock preview build: `MDT_MOCK=1 npm run build`. A normal build defines this false, so the
    // dynamic import below is dropped entirely and no fixture ships to production.
    __AE_MOCK__: JSON.stringify(process.env.MDT_MOCK === '1'),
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

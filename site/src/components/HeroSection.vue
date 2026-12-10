<script setup>
import { useReleaseDownload } from "../composables/useReleaseDownload.js";

const { os, label, href, checksumsUrl, assetName, releaseTag, isDirectDownload, releasesPage } = useReleaseDownload();
</script>

<template>
  <section class="hero">
    <div class="container hero-inner">
      <div class="hero-copy hero-copy--focused">
        <h1 class="hero-title display" data-rise>
          Control your AI agents and homelab from one place.
        </h1>

        <p class="hero-sub" data-rise style="--d: 70ms">
          More than just an ADE. Sandboxed coding agents, multi-project workspaces, and mobile control, self-hosted on your own machines.
        </p>

        <div class="hero-cta-row" data-rise style="--d: 130ms">
          <a
            id="hero-download-btn"
            :href="href"
            :download="isDirectDownload ? assetName : undefined"
            :title="assetName ? `Download ${assetName} (Alpha build${releaseTag ? `, ${releaseTag}` : ''})` : 'Download MetroDeck (Alpha build)'"
            class="btn btn-primary btn-lg"
          >
            <svg v-if="os === 'mac'" width="15" height="15" viewBox="0 0 814 1000" fill="currentColor" aria-hidden="true">
              <path d="M788.1 340.9c-5.8 4.5-108.2 62.2-108.2 190.5 0 148.4 130.3 200.9 134.2 202.2-.6 3.2-20.7 71.9-68.7 141.9-42.8 61.6-87.5 123.1-155.5 123.1s-85.5-39.5-164-39.5c-76.5 0-103.7 40.8-165.9 40.8s-105.6-57-155.5-127C46.7 790.7 0 663 0 541.8c0-194.4 126.4-297.5 250.8-297.5 66.1 0 121.2 43.4 162.7 43.4 39.5 0 101.1-46 176.3-46 28.5 0 130.9 2.6 198.3 99.2zm-234-181.5c31.1-36.9 53.1-88.1 53.1-139.3 0-7.1-.6-14.3-1.9-20.1-50.6 1.9-110.8 33.7-147.1 75.8-28.5 32.4-55.1 83.6-55.1 135.5 0 7.8 1.3 15.6 1.9 18.1 3.2.6 8.4 1.3 13.6 1.3 45.4 0 102.5-30.4 135.5-71.3z" />
            </svg>
            <svg v-else-if="os === 'win'" width="14" height="14" viewBox="0 0 88 88" fill="currentColor" aria-hidden="true">
              <path d="M0 12.402l35.687-4.86.016 34.423-35.67.203zm35.67 33.529l.028 34.453L.028 75.48.026 45.7zm4.326-39.025L87.314 0v41.527l-47.318.376zm47.329 39.349l-.011 41.34-47.318-6.678-.066-34.739z" />
            </svg>
            <svg v-else width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
              <polyline points="7 10 12 15 17 10" />
              <line x1="12" y1="15" x2="12" y2="3" />
            </svg>
            <span id="hero-download-label">{{ label }}</span>
            <span class="btn-tag btn-tag--dev mono">ALPHA{{ releaseTag ? ` ${releaseTag}` : '' }}</span>
          </a>

          <a
            :href="releasesPage"
            target="_blank"
            rel="noopener noreferrer"
            class="btn btn-secondary btn-lg"
          >
            All Platforms
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M7 17L17 7M8 7h9v9" />
            </svg>
          </a>
        </div>

        <p v-if="os === 'mac'" class="hero-dev-note" data-rise style="--d: 160ms">
          Alpha build for macOS: on first launch, open System Settings &rarr; Privacy &amp; Security and click
          <strong>Open Anyway</strong>.
        </p>
        <p v-else-if="os === 'linux'" class="hero-dev-note" data-rise style="--d: 160ms">
          Alpha build for Linux: mark the AppImage executable (<code class="mono">chmod +x</code>) to run, or grab the
          <code class="mono">.deb</code> on Releases.
        </p>
        <p v-else-if="os === 'android'" class="hero-dev-note" data-rise style="--d: 160ms">
          Alpha build for Android: sideload the APK by allowing installs from unknown sources.
        </p>
        <p v-else-if="os === 'ios'" class="hero-dev-note" data-rise style="--d: 160ms">
          iPhone app coming soon. Desktop and Android Alpha builds are available on Releases.
        </p>
        <p v-if="checksumsUrl" class="hero-dev-note" data-rise style="--d: 175ms">
          Verify download integrity:
          <a
            :href="checksumsUrl"
            target="_blank"
            rel="noopener noreferrer"
            class="mono"
            style="color: inherit; text-decoration: underline; text-underline-offset: 2px;"
          >SHA256SUMS.txt</a>
        </p>
      </div>

      <div id="mission-control" class="hero-shot-wrap" data-rise style="--d: 200ms">
        <div class="hero-shot-frame">
          <img
            src="/hero-app-1x.png"
            srcset="/hero-app-1x.png 1x, /hero-app.png 2x"
            alt="MetroDeck desktop app managing sandboxed Claude Code, Antigravity, and Codex sessions across projects and homelab machines"
            width="1120"
            height="680"
            class="hero-shot-img"
            decoding="async"
            fetchpriority="high"
          />
        </div>
      </div>
    </div>
  </section>
</template>

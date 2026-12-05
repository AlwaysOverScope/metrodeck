<script setup>
import MetroDeckLogo from "./MetroDeckLogo.vue";
import { useReleaseDownload } from "../composables/useReleaseDownload.js";

defineProps({
  hideCta: {
    type: Boolean,
    default: false,
  },
});

const emit = defineEmits(["navigate"]);

const { label, href, assetName, releaseTag, isDirectDownload } = useReleaseDownload();

function handleLegalNav(event, path) {
  event.preventDefault();
  emit("navigate", path);
}
</script>

<template>
  <section v-if="!hideCta" class="cta-section">
    <div class="container">
      <h2 class="display cta-title">Own your agents. Own your homelab.</h2>
      <div class="cta-actions">
        <a
          id="cta-download-btn"
          :href="href"
          :download="isDirectDownload ? assetName : undefined"
          :title="assetName ? `Download ${assetName} (Alpha build${releaseTag ? `, ${releaseTag}` : ''})` : 'Download MetroDeck (Alpha build)'"
          class="btn btn-primary btn-lg"
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
            <polyline points="7 10 12 15 17 10" />
            <line x1="12" y1="15" x2="12" y2="3" />
          </svg>
          <span id="cta-download-label">{{ label }}</span>
          <span class="btn-tag btn-tag--dev mono">ALPHA{{ releaseTag ? ` ${releaseTag}` : '' }}</span>
        </a>
        <a
          class="btn btn-secondary btn-lg"
          href="https://github.com/AlwaysOverScope/metrodeck"
          target="_blank"
          rel="noopener noreferrer"
        >
          View on GitHub
        </a>
      </div>
    </div>
  </section>

  <footer class="footer">
    <div class="footer-inner">
      <div class="footer-brand">
        <MetroDeckLogo :size="20" />
        <span>MetroDeck &middot; AlwaysOverScope &middot; MIT OR Apache-2.0</span>
      </div>

      <div class="footer-links">
        <a href="/#mission-control">Workspace</a>
        <a href="/#trust-boundary">Safety</a>
        <a href="/#subway-mode">Offline</a>
        <a href="/#providers">Hosting</a>
        <a href="/#quickstart">Quickstart</a>
        <a href="/#faq">FAQ</a>
        <a href="/privacy" @click="handleLegalNav($event, '/privacy')">Privacy Policy</a>
        <a href="/terms" @click="handleLegalNav($event, '/terms')">Terms of Service</a>
        <a href="/llms.txt">llms.txt</a>
        <a href="https://github.com/AlwaysOverScope/metrodeck" target="_blank" rel="noopener noreferrer">GitHub</a>
      </div>
    </div>
  </footer>
</template>

<script setup>
import { ref } from "vue";

const props = defineProps({
  quickstartSnippet: {
    type: String,
    required: true,
  },
  hideCta: {
    type: Boolean,
    default: false,
  },
});

const emit = defineEmits(["navigate"]);

const copied = ref(false);

function handleLegalNav(event, path) {
  event.preventDefault();
  emit("navigate", path);
}

async function copyQuickstart() {
  try {
    await navigator.clipboard.writeText(props.quickstartSnippet);
    copied.value = true;
    setTimeout(() => {
      copied.value = false;
    }, 1800);
  } catch {
    copied.value = false;
  }
}
</script>

<template>
  <section v-if="!hideCta" class="cta-section">
    <div class="container">
      <h2 class="display cta-title">Own your agents. Own your homelab.</h2>
      <p class="cta-sub">
        Free, open source, and self-hosted. Start locally and approve everything on your terms.
      </p>
      <div class="cta-actions">
        <button type="button" id="cta-copy-btn" class="btn btn-primary btn-lg" @click="copyQuickstart">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <rect x="9" y="9" width="13" height="13" rx="2" />
            <path d="M5 15H4a2 2 0 01-2-2V4a2 2 0 012-2h9a2 2 0 012 2v1" />
          </svg>
          <span id="cta-copy-label">{{ copied ? "Copied quickstart ✓" : "Copy quickstart" }}</span>
        </button>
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
        <svg width="17" height="17" viewBox="0 0 28 28" fill="none" aria-hidden="true">
          <path
            d="M14 2.5L24.5 7.5V15.2C24.5 20.6 20.1 24.4 14 26C7.9 24.4 3.5 20.6 3.5 15.2V7.5L14 2.5Z"
            stroke="currentColor"
            stroke-width="2.1"
            stroke-linejoin="round"
          />
          <circle cx="14" cy="14" r="3.2" fill="currentColor" />
        </svg>
        <span>MetroDeck &middot; AlwaysOverScope &middot; MIT OR Apache-2.0</span>
      </div>

      <div class="footer-links">
        <a href="/#mission-control">Dashboard</a>
        <a href="/#trust-boundary">Safety</a>
        <a href="/#subway-mode">Offline</a>
        <a href="/#providers">Hosting</a>
        <a href="/#quickstart">Quickstart</a>
        <a href="/privacy" @click="handleLegalNav($event, '/privacy')">Privacy Policy</a>
        <a href="/terms" @click="handleLegalNav($event, '/terms')">Terms of Service</a>
        <a href="https://github.com/AlwaysOverScope/metrodeck" target="_blank" rel="noopener noreferrer">GitHub</a>
      </div>
    </div>
  </footer>
</template>

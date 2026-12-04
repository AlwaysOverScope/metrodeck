<script setup>
import { ref, onMounted, onUnmounted, watch, nextTick } from "vue";
import MetroDeckLogo from "./MetroDeckLogo.vue";
import { useReleaseDownload } from "../composables/useReleaseDownload.js";

const { os, href, assetName, releaseTag, isDirectDownload } = useReleaseDownload();

const isScrolled = ref(false);
const showNavDownload = ref(false);
const mobileMenuOpen = ref(false);
const navDownloadRef = ref(null);

function closeMobileMenu() {
  mobileMenuOpen.value = false;
}

function onNavKeydown(e) {
  if (e.key === "Escape" && mobileMenuOpen.value) {
    mobileMenuOpen.value = false;
  }
}

let lastHeroRect = null;

function updateScrollState() {
  const y = window.scrollY || 0;
  isScrolled.value = y > 12;

  if (showNavDownload.value) return;

  const heroBtn = document.getElementById("hero-download-btn");
  if (!heroBtn) {
    if (y > 260) showNavDownload.value = true;
    return;
  }
  const rect = heroBtn.getBoundingClientRect();
  if (rect.bottom <= 56) {
    showNavDownload.value = true;
  } else {
    lastHeroRect = rect;
  }
}

watch(showNavDownload, async (visible) => {
  if (!visible) return;
  if (typeof window === "undefined") return;
  if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;

  await nextTick();
  const el = navDownloadRef.value;
  if (!el || !lastHeroRect) return;

  const target = el.getBoundingClientRect();
  if (!target.width || !target.height) return;

  const dx = lastHeroRect.left + lastHeroRect.width / 2 - (target.left + target.width / 2);
  const dy = Math.min(220, Math.max(-40, lastHeroRect.top + lastHeroRect.height / 2 - (target.top + target.height / 2)));

  el.style.transition = "none";
  el.style.transform = `translate3d(${dx}px, ${dy}px, 0) scale(1.08)`;
  el.style.opacity = "0.25";
  // Force layout so the FLIP transition starts from the hero button's position
  void el.offsetWidth;
  el.style.transition = "transform 420ms cubic-bezier(0.22, 1, 0.36, 1), opacity 280ms ease";
  el.style.transform = "translate3d(0, 0, 0) scale(1)";
  el.style.opacity = "1";
});

onMounted(() => {
  window.addEventListener("scroll", updateScrollState, { passive: true });
  window.addEventListener("resize", updateScrollState, { passive: true });
  window.addEventListener("keydown", onNavKeydown);
  updateScrollState();
});

onUnmounted(() => {
  window.removeEventListener("scroll", updateScrollState);
  window.removeEventListener("resize", updateScrollState);
  window.removeEventListener("keydown", onNavKeydown);
});
</script>

<template>
  <nav class="nav" :class="{ 'is-scrolled': isScrolled }" aria-label="Primary">
    <div class="nav-inner">
      <a href="#top" class="nav-brand" aria-label="MetroDeck home">
        <MetroDeckLogo :size="24" />
        <span>MetroDeck</span>
      </a>

      <div class="nav-links">
        <a class="nav-link" href="#workspace-tools">Workflow</a>
        <a class="nav-link" href="#subway-mode">Mobile</a>
        <a class="nav-link" href="#quickstart">Self-Hosted</a>
        <a class="nav-link" href="#trust-boundary">Security</a>
        <a class="nav-link" href="#open-source">Open Source</a>
      </div>

      <div class="nav-actions">
        <a
          v-show="showNavDownload"
          id="nav-download-btn"
          ref="navDownloadRef"
          :href="href"
          :download="isDirectDownload ? assetName : undefined"
          :title="assetName ? `Download ${assetName}${releaseTag ? ` (${releaseTag})` : ''}` : 'Download MetroDeck'"
          class="nav-download-btn"
        >
          <svg v-if="os === 'mac'" width="12" height="12" viewBox="0 0 814 1000" fill="currentColor" aria-hidden="true">
            <path d="M788.1 340.9c-5.8 4.5-108.2 62.2-108.2 190.5 0 148.4 130.3 200.9 134.2 202.2-.6 3.2-20.7 71.9-68.7 141.9-42.8 61.6-87.5 123.1-155.5 123.1s-85.5-39.5-164-39.5c-76.5 0-103.7 40.8-165.9 40.8s-105.6-57-155.5-127C46.7 790.7 0 663 0 541.8c0-194.4 126.4-297.5 250.8-297.5 66.1 0 121.2 43.4 162.7 43.4 39.5 0 101.1-46 176.3-46 28.5 0 130.9 2.6 198.3 99.2zm-234-181.5c31.1-36.9 53.1-88.1 53.1-139.3 0-7.1-.6-14.3-1.9-20.1-50.6 1.9-110.8 33.7-147.1 75.8-28.5 32.4-55.1 83.6-55.1 135.5 0 7.8 1.3 15.6 1.9 18.1 3.2.6 8.4 1.3 13.6 1.3 45.4 0 102.5-30.4 135.5-71.3z" />
          </svg>
          <svg v-else-if="os === 'win'" width="11" height="11" viewBox="0 0 88 88" fill="currentColor" aria-hidden="true">
            <path d="M0 12.402l35.687-4.86.016 34.423-35.67.203zm35.67 33.529l.028 34.453L.028 75.48.026 45.7zm4.326-39.025L87.314 0v41.527l-47.318.376zm47.329 39.349l-.011 41.34-47.318-6.678-.066-34.739z" />
          </svg>
          <svg v-else width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
            <polyline points="7 10 12 15 17 10" />
            <line x1="12" y1="15" x2="12" y2="3" />
          </svg>
          <span>Download</span>
          <span v-if="releaseTag" class="nav-download-tag mono">{{ releaseTag }}</span>
        </a>

        <a
          class="nav-github"
          href="https://github.com/AlwaysOverScope/metrodeck"
          target="_blank"
          rel="noopener noreferrer"
          aria-label="View MetroDeck on GitHub"
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
            <path
              d="M12 2C6.477 2 2 6.484 2 12.017c0 4.425 2.865 8.18 6.839 9.504.5.092.682-.217.682-.483 0-.237-.008-.868-.013-1.703-2.782.605-3.369-1.343-3.369-1.343-.454-1.158-1.11-1.466-1.11-1.466-.908-.62.069-.608.069-.608 1.003.07 1.53 1.032 1.53 1.032.892 1.53 2.341 1.088 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0112 6.844c.85.004 1.705.115 2.504.337 1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.019 10.019 0 0022 12.017C22 6.484 17.522 2 12 2z"
            />
          </svg>
          <span>GitHub</span>
        </a>

        <button
          type="button"
          class="nav-menu-btn"
          :aria-expanded="mobileMenuOpen"
          aria-controls="nav-mobile-drawer"
          aria-label="Toggle navigation menu"
          @click="mobileMenuOpen = !mobileMenuOpen"
        >
          <svg v-if="!mobileMenuOpen" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true">
            <line x1="4" y1="7" x2="20" y2="7" />
            <line x1="4" y1="12" x2="20" y2="12" />
            <line x1="4" y1="17" x2="20" y2="17" />
          </svg>
          <svg v-else width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true">
            <line x1="6" y1="6" x2="18" y2="18" />
            <line x1="18" y1="6" x2="6" y2="18" />
          </svg>
        </button>
      </div>
    </div>

    <div v-if="mobileMenuOpen" id="nav-mobile-drawer" class="nav-mobile-drawer">
      <a class="nav-mobile-link" href="#mission-control" @click="closeMobileMenu">Workspace</a>
      <a class="nav-mobile-link" href="#workspace-tools" @click="closeMobileMenu">Spec Notepad</a>
      <a class="nav-mobile-link" href="#tmux" @click="closeMobileMenu">tmux</a>
      <a class="nav-mobile-link" href="#terminals" @click="closeMobileMenu">Terminals</a>
      <a class="nav-mobile-link" href="#subway-mode" @click="closeMobileMenu">Mobile</a>
      <a class="nav-mobile-link" href="#quickstart" @click="closeMobileMenu">Self-Hosted</a>
      <a class="nav-mobile-link" href="#providers" @click="closeMobileMenu">Platforms &amp; Agents</a>
      <a class="nav-mobile-link" href="#trust-boundary" @click="closeMobileMenu">Security</a>
      <a class="nav-mobile-link" href="#open-source" @click="closeMobileMenu">Open Source</a>
      <a class="nav-mobile-link" href="#faq" @click="closeMobileMenu">FAQ</a>
    </div>
  </nav>
</template>

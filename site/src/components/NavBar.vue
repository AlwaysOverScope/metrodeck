<script setup>
import { ref, onMounted, onUnmounted } from "vue";

const props = defineProps({
  theme: {
    type: String,
    required: true,
  },
});

const emit = defineEmits(["toggle-theme"]);
const isScrolled = ref(false);

const onScroll = () => {
  isScrolled.value = window.scrollY > 12;
};

onMounted(() => {
  window.addEventListener("scroll", onScroll, { passive: true });
  onScroll();
});

onUnmounted(() => {
  window.removeEventListener("scroll", onScroll);
});
</script>

<template>
  <nav class="nav" :class="{ 'is-scrolled': isScrolled }" aria-label="Primary">
    <div class="nav-inner">
      <a href="#top" class="nav-brand" aria-label="MetroDeck home">
        <span class="nav-brand-badge" aria-hidden="true">
          <svg width="16" height="16" viewBox="0 0 28 28" fill="none">
            <path
              d="M14 2.5L24.5 7.5V15.2C24.5 20.6 20.1 24.4 14 26C7.9 24.4 3.5 20.6 3.5 15.2V7.5L14 2.5Z"
              stroke="currentColor"
              stroke-width="2.1"
              stroke-linejoin="round"
            />
            <circle cx="14" cy="14" r="3.4" fill="currentColor" />
          </svg>
        </span>
        <span>MetroDeck</span>
        <span class="nav-brand-tag">v0.1</span>
      </a>

      <div class="nav-links">
        <a class="nav-link" href="#mission-control">Dashboard</a>
        <a class="nav-link" href="#trust-boundary">Safety</a>
        <a class="nav-link" href="#subway-mode">Offline</a>
        <a class="nav-link" href="#providers">Hosting</a>
        <a class="nav-link" href="#quickstart">Quickstart</a>
      </div>

      <div class="nav-actions">
        <button
          type="button"
          id="theme-toggle-btn"
          class="theme-toggle"
          :aria-label="props.theme === 'dark' ? 'Switch to Commuter Daylight theme' : 'Switch to Telemetry Dark theme'"
          @click="emit('toggle-theme')"
        >
          <svg
            v-if="props.theme === 'dark'"
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.9"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <circle cx="12" cy="12" r="4" />
            <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
          </svg>
          <svg
            v-else
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.9"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M21 12.79A9 9 0 1111.21 3 7 7 0 0021 12.79z" />
          </svg>
          <span class="theme-label">{{ props.theme === "dark" ? "Daylight" : "Telemetry Dark" }}</span>
        </button>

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
      </div>
    </div>
  </nav>
</template>

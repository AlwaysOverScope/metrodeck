<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import AeThemePicker from '@/components/AeThemePicker.vue';

defineProps<{
  compact?: boolean;
}>();

const app = useAppStore();
const settings = useSettingsStore();
const themePopoverOpen = ref(false);
const themeTriggerWrap = ref<HTMLElement | null>(null);

function handleDocClick(e: MouseEvent) {
  if (!themePopoverOpen.value) return;
  const target = e.target as Node | null;
  if (themeTriggerWrap.value && target && !themeTriggerWrap.value.contains(target)) {
    themePopoverOpen.value = false;
  }
}

function handleDocKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && themePopoverOpen.value) {
    themePopoverOpen.value = false;
  }
}

onMounted(() => {
  document.addEventListener('mousedown', handleDocClick);
  document.addEventListener('keydown', handleDocKeydown);
});

onUnmounted(() => {
  document.removeEventListener('mousedown', handleDocClick);
  document.removeEventListener('keydown', handleDocKeydown);
});

const stateMeta = computed(() => {
  if (app.autoStartingLocalDaemon && app.syncState !== 'live_sse') {
    return {
      pillClass: 'status-btn--syncing',
      dotColor: 'var(--ae-accent-primary)',
      live: true,
      label: 'Starting',
    };
  }
  if (app.syncAuthExpired && app.syncState !== 'live_sse') {
    return {
      pillClass: 'status-btn--warn',
      dotColor: 'var(--ae-amber-fg)',
      live: false,
      label: 'Sign in',
    };
  }
  switch (app.syncState) {
    case 'live_sse':
      return {
        pillClass: 'status-btn--live',
        dotColor: 'var(--ae-emerald-fg)',
        live: false,
        label: 'Online',
      };
    case 'syncing':
      return {
        pillClass: 'status-btn--syncing',
        dotColor: 'var(--ae-accent-primary)',
        live: true,
        label: 'Syncing',
      };
    case 'ambiguous_retry':
      return {
        pillClass: 'status-btn--warn',
        dotColor: 'var(--ae-violet-fg)',
        live: true,
        label: 'Verifying',
      };
    case 'reconnecting':
      return {
        pillClass: 'status-btn--warn',
        dotColor: 'var(--ae-amber-fg)',
        live: true,
        label: 'Reconnecting',
      };
    default:
      return {
        pillClass: 'status-btn--offline',
        dotColor: 'var(--ae-text-muted)',
        live: false,
        label: 'Offline',
      };
  }
});

function handleStatusClick() {
  if (app.syncAuthExpired && app.syncState !== 'live_sse') {
    app.requestLoginModal();
    return;
  }
  app.outboxDrawerOpen = true;
}

const outboxTotal = computed(() => app.outbox.length);
</script>

<template>
  <div class="sync-bar" role="status" aria-live="polite">
    <button
      type="button"
      class="status-btn"
      :class="stateMeta.pillClass"
      :title="
        app.syncAuthExpired && app.syncState !== 'live_sse'
          ? 'Sign in or switch to Local Mode'
          : app.syncState === 'live_sse' && app.syncTransportMode === 'http_poll'
            ? 'Online (HTTP sync polling) — Connection, Sync & Offline Outbox (Ctrl/Cmd + .)'
            : 'Connection, Sync & Offline Outbox (Ctrl/Cmd + .)'
      "
      @click="handleStatusClick"
    >
      <span
        class="ae-beacon"
        :class="{ 'ae-beacon--live': stateMeta.live }"
        :style="{ background: stateMeta.dotColor }"
        aria-hidden="true"
      />
      <span>{{ stateMeta.label }}</span>
      <span v-if="outboxTotal > 0" class="outbox-badge mono">{{ outboxTotal }}</span>
    </button>

    <div ref="themeTriggerWrap" class="theme-popover-anchor">
      <button
        type="button"
        class="ae-icon-btn"
        :class="{ 'theme-btn--open': themePopoverOpen }"
        title="Appearance & Theme"
        aria-label="Appearance and theme selector"
        :aria-expanded="themePopoverOpen"
        @click="themePopoverOpen = !themePopoverOpen"
      >
        <svg v-if="settings.theme === 'dark'" viewBox="0 0 16 16" width="14" height="14" fill="none">
          <circle cx="8" cy="8" r="2.9" stroke="currentColor" stroke-width="1.4" />
          <path
            d="M8 1.8v1.4M8 12.8v1.4M1.8 8h1.4M12.8 8h1.4M3.6 3.6l1 1M11.4 11.4l1 1M12.4 3.6l-1 1M4.6 11.4l-1 1"
            stroke="currentColor"
            stroke-width="1.3"
            stroke-linecap="round"
          />
        </svg>
        <svg v-else viewBox="0 0 16 16" width="14" height="14" fill="none">
          <path
            d="M13 9.7A5.3 5.3 0 0 1 6.3 3a5.5 5.5 0 1 0 6.7 6.7Z"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linejoin="round"
          />
        </svg>
      </button>

      <div v-if="themePopoverOpen" v-edge-guard class="theme-popover" role="dialog" aria-label="Appearance">
        <AeThemePicker compact />
      </div>
    </div>
  </div>
</template>

<style scoped>
.sync-bar {
  display: flex;
  align-items: center;
  gap: 4px;
}

.status-btn {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  height: 28px;
  padding: 0 10px;
  border-radius: var(--ae-radius-full);
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
  white-space: nowrap;
  transition:
    background-color var(--ae-duration-fast) var(--ae-ease-standard),
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.status-btn:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.status-btn--warn {
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.status-btn--offline {
  background: var(--ae-offline-bg);
  border-color: var(--ae-offline-border);
  color: var(--ae-offline-fg);
}

.outbox-badge {
  font-size: 10px;
  font-weight: 650;
  min-width: 17px;
  height: 17px;
  padding: 0 5px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-amber-fg);
  color: #0b0d11;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.theme-popover-anchor {
  position: relative;
  display: inline-flex;
  align-items: center;
}

.theme-btn--open {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.theme-popover {
  position: absolute;
  top: calc(100% + 8px);
  right: 0;
  width: 268px;
  padding: 12px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  z-index: 420;
}
</style>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useCollabStore } from '@/stores/collab';
import { useSettingsStore } from '@/stores/settings';
import { isTauriRuntime } from '@/services/tauriBridge';
import AeSyncBanner from './AeSyncBanner.vue';
import AeAccountPopover from './AeAccountPopover.vue';
import AeBrandLogo from './AeBrandLogo.vue';
import AeProjectTabsBar from './AeProjectTabsBar.vue';

const router = useRouter();
const app = useAppStore();
const collab = useCollabStore();
const settings = useSettingsStore();
const accountPopoverOpen = ref(false);

export type FocusArea = 'dashboard' | 'work' | 'specflow' | 'config';

const props = defineProps<{
  area: FocusArea;
  dashboardAlert?: boolean;
  workAlert?: boolean;
  configAlert?: boolean;
}>();

const emit = defineEmits<{
  (e: 'switch-area', area: FocusArea): void;
  (e: 'toggle-brand-mode'): void;
  (e: 'toggle-settings'): void;
  (e: 'open-account'): void;
}>();

const primaryAccount = computed(() => {
  const list = app.accountProfile?.linked_accounts ?? [];
  return list.find((a) => a.is_primary) ?? list[0] ?? null;
});

const accountBadgeText = computed(() => {
  if (primaryAccount.value) {
    const raw =
      primaryAccount.value.display_name ||
      primaryAccount.value.email ||
      primaryAccount.value.provider;
    return raw.length > 18 ? `${raw.slice(0, 17)}…` : raw;
  }
  return 'Sign In';
});

const collabDeviceCount = computed(() => collab.collabDeviceSummary.totalCount);
const showCollabCount = computed(
  () => collab.connectionState === 'connected' && collabDeviceCount.value > 0
);
const accountPillTitle = computed(() => {
  if (showCollabCount.value) {
    const n = collabDeviceCount.value;
    return n === 1
      ? 'Account · 1 collab device connected'
      : `Account · ${n} signed-in collab devices connected`;
  }
  return 'Account, login method & storage details';
});

const inTauri = isTauriRuntime();
const isMaximized = ref(false);
let unlistenResize: (() => void) | null = null;

async function syncMaxState() {
  if (!inTauri) return;
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    isMaximized.value = await getCurrentWindow().isMaximized();
  } catch {
    // ignore outside desktop runtime
  }
}

onMounted(async () => {
  if (!inTauri) return;
  await syncMaxState();
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    unlistenResize = await getCurrentWindow().onResized(() => {
      void syncMaxState();
    });
  } catch {
    // ignore
  }
});

onUnmounted(() => {
  if (unlistenResize) unlistenResize();
});

async function handleMinimize() {
  if (!inTauri) return;
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  await getCurrentWindow().minimize();
}

async function handleToggleMaximize() {
  if (!inTauri) return;
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  await getCurrentWindow().toggleMaximize();
  await syncMaxState();
}

async function handleClose() {
  if (!inTauri) return;
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  await getCurrentWindow().close();
}

async function handleDragMouseDown(e: MouseEvent) {
  if (!inTauri || e.button !== 0) return;
  const target = e.target as HTMLElement | null;
  if (target?.closest('button, a, input, select')) return;
  if (e.detail === 2) {
    e.preventDefault();
    await handleToggleMaximize();
    return;
  }
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    await getCurrentWindow().startDragging();
  } catch {
    // ignore outside desktop runtime
  }
}
</script>

<template>
  <header
    class="unifi-titlebar"
    @mousedown="handleDragMouseDown"
  >
    <!-- Left: Interactive Brand Toggle (Click METRODECK to flip Work <-> Dashboard) -->
    <div class="titlebar-left">
      <button
        type="button"
        class="brand-toggle"
        :class="{
          'brand-toggle--dashboard': props.area === 'dashboard',
          'brand-toggle--work': props.area === 'work',
          'brand-toggle--specflow': props.area === 'specflow',
        }"
        title="Click to cycle Work / SpecFlow / Dashboard"
        :aria-label="`MetroDeck — ${props.area} mode. Click to cycle mode`"
        @click="emit('toggle-brand-mode')"
      >
        <span class="unifi-mark" aria-hidden="true">
          <AeBrandLogo :size="18" />
        </span>
        <span class="titlebar-brand">METRODECK</span>
        <span class="brand-mode-sep" aria-hidden="true">/</span>
        <span class="brand-mode-pill">
          <span>{{
            props.area === 'dashboard'
              ? 'Dashboard'
              : props.area === 'specflow'
                ? 'SpecFlow'
                : props.area === 'config'
                  ? 'Settings'
                  : 'Work'
          }}</span>
          <span
            v-if="(props.area === 'work' && props.dashboardAlert) || (props.area === 'dashboard' && props.workAlert)"
            class="focus-dot focus-dot--amber"
            aria-hidden="true"
          />
          <svg viewBox="0 0 14 14" width="11" height="11" fill="none" class="brand-flip-icon" aria-hidden="true">
            <path
              d="M4.5 5.2 7 2.8l2.5 2.4M9.5 8.8 7 11.2 4.5 8.8"
              stroke="currentColor"
              stroke-width="1.35"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
        </span>
      </button>

      <!-- Direct Top-Level Mode Switcher: Work | SpecFlow | Dashboard -->
      <nav class="titlebar-mode-nav" aria-label="Workspace Modes">
        <button
          type="button"
          class="titlebar-mode-btn"
          :class="{ 'titlebar-mode-btn--active': props.area === 'work' }"
          @click="emit('switch-area', 'work')"
        >
          Work
        </button>
        <button
          type="button"
          class="titlebar-mode-btn"
          :class="{ 'titlebar-mode-btn--active': props.area === 'specflow' }"
          @click="emit('switch-area', 'specflow')"
        >
          SpecFlow
        </button>
        <button
          type="button"
          class="titlebar-mode-btn"
          :class="{ 'titlebar-mode-btn--active': props.area === 'dashboard' }"
          @click="emit('switch-area', 'dashboard')"
        >
          Dashboard
        </button>
      </nav>

      <!-- Compact Project Dropdown (when tab bar is hidden in preferences) -->
      <AeProjectTabsBar
        v-if="props.area === 'work' && settings.projectSwitcherMode === 'dropdown'"
        compact
      />

      <!-- Ghost landing preview when hovering "Hide tabs" in the Projects dropdown -->
      <Transition name="ghost-land">
        <div
          v-if="
            props.area === 'work' &&
            settings.projectSwitcherMode !== 'dropdown' &&
            settings.projectSwitcherPreview === 'dropdown'
          "
          class="titlebar-project-ghost"
          aria-hidden="true"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <rect x="2" y="2.5" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
            <rect x="9.2" y="2.5" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
            <rect x="2" y="9" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
            <rect x="9.2" y="9" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
          </svg>
          <span class="titlebar-project-ghost__name">{{ app.activeProject?.name || 'Projects' }}</span>
          <svg viewBox="0 0 12 12" width="10" height="10" fill="none">
            <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
        </div>
      </Transition>
    </div>

    <!-- Center: Clean Uncluttered Drag Region -->
    <div class="titlebar-center" />

    <!-- Right: Update Indicator + Sync Status + Settings (Configuration) Button + Custom Window Controls -->
    <div class="titlebar-right" :class="{ 'titlebar-right--web': !inTauri }">
      <button
        v-if="app.daemonRestartRequired || app.updateAvailable"
        type="button"
        class="update-pill mono"
        :class="app.daemonRestartRequired ? 'update-pill--restart' : 'update-pill--update'"
        :title="
          app.daemonRestartRequired
            ? 'Newer metrodeck-daemon build ready — click to open Updates & restart'
            : 'Update available — click to inspect'
        "
        @click="router.push('/updates')"
      >
        <span class="update-pill-dot" />
        <span>{{ app.daemonRestartRequired ? 'Restart Daemon' : 'Update' }}</span>
      </button>

      <AeSyncBanner compact />

      <button
        type="button"
        class="account-pill"
        :class="{
          'account-pill--signed-in': Boolean(primaryAccount),
          'account-pill--open': accountPopoverOpen,
        }"
        :aria-expanded="accountPopoverOpen"
        :title="accountPillTitle"
        @click="accountPopoverOpen = !accountPopoverOpen"
      >
        <span class="account-pill__dot" aria-hidden="true" />
        <span>{{ accountBadgeText }}</span>
        <span
          v-if="showCollabCount"
          class="account-pill__collab-count mono"
          :class="{ 'account-pill__collab-count--multi': collabDeviceCount > 1 }"
          data-testid="account-collab-count"
        >
          {{ collabDeviceCount }}
        </span>
      </button>

      <AeAccountPopover
        :open="accountPopoverOpen"
        @close="accountPopoverOpen = false"
        @open-login="emit('open-account')"
      />

      <button
        type="button"
        class="settings-btn"
        :class="{ 'settings-btn--active': app.presentationOverlayOpen }"
        data-testid="titlebar-present-btn"
        :title="
          app.presentationOverlayOpen
            ? 'Exit Presentation Mode (Ctrl+Shift+L)'
            : 'Presentation Mode — Laser, Draw, Highlight & Erase (Ctrl+Shift+L)'
        "
        :aria-label="
          app.presentationOverlayOpen ? 'Exit Presentation Mode' : 'Open Presentation Mode'
        "
        :aria-pressed="app.presentationOverlayOpen"
        @click="app.presentationOverlayOpen = !app.presentationOverlayOpen"
      >
        <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
          <circle cx="11.2" cy="4.8" r="1.9" fill="currentColor" />
          <path
            d="M2.2 13.8 9.2 6.8M11.2 1.3v1.2M14.7 4.8h-1.2M13.5 2.5l-.85.85M13.5 7.1l-.85-.85"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linecap="round"
          />
        </svg>
      </button>

      <button
        type="button"
        class="settings-btn"
        :class="{ 'settings-btn--active': props.area === 'config' }"
        :title="props.area === 'config' ? 'Close Settings' : 'Settings & Configuration'"
        :aria-label="props.area === 'config' ? 'Close Settings' : 'Open Settings'"
        :aria-pressed="props.area === 'config'"
        @click="emit('toggle-settings')"
      >
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" aria-hidden="true">
          <path
            d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
          <circle cx="12" cy="12" r="3" stroke="currentColor" stroke-width="1.8" />
        </svg>
        <span v-if="props.configAlert" class="settings-alert-dot" aria-hidden="true" />
      </button>

      <div v-if="inTauri" class="win-controls" role="group" aria-label="Window controls">
        <button
          type="button"
          class="win-btn"
          aria-label="Minimize"
          title="Minimize"
          @click="handleMinimize"
        >
          <svg viewBox="0 0 12 12" width="11" height="11" fill="none">
            <path d="M2 6h8" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
          </svg>
        </button>

        <button
          type="button"
          class="win-btn"
          :aria-label="isMaximized ? 'Restore' : 'Maximize'"
          :title="isMaximized ? 'Restore' : 'Maximize'"
          @click="handleToggleMaximize"
        >
          <svg v-if="!isMaximized" viewBox="0 0 12 12" width="11" height="11" fill="none">
            <rect
              x="2.25"
              y="2.25"
              width="7.5"
              height="7.5"
              rx="1.2"
              stroke="currentColor"
              stroke-width="1.2"
            />
          </svg>
          <svg v-else viewBox="0 0 12 12" width="11" height="11" fill="none">
            <rect
              x="2"
              y="3.5"
              width="6.5"
              height="6.5"
              rx="1"
              stroke="currentColor"
              stroke-width="1.15"
            />
            <path
              d="M4 3.5V2.6c0-.33.27-.6.6-.6H9.4c.33 0 .6.27.6.6v4.8c0 .33-.27.6-.6.6h-.9"
              stroke="currentColor"
              stroke-width="1.15"
            />
          </svg>
        </button>

        <button
          type="button"
          class="win-btn win-btn--close"
          aria-label="Close"
          title="Close"
          @click="handleClose"
        >
          <svg viewBox="0 0 12 12" width="11" height="11" fill="none">
            <path
              d="M2.5 2.5l7 7M9.5 2.5l-7 7"
              stroke="currentColor"
              stroke-width="1.3"
              stroke-linecap="round"
            />
          </svg>
        </button>
      </div>
    </div>
  </header>
</template>

<style scoped>
.unifi-titlebar {
  height: var(--ae-titlebar-height);
  min-height: var(--ae-titlebar-height);
  width: 100%;
  background: var(--ae-bg-chrome);
  border-bottom: 1px solid var(--ae-border-subtle);
  display: grid;
  grid-template-columns: 1fr auto 1fr;
  align-items: center;
  padding-left: 12px;
  user-select: none;
  -webkit-user-select: none;
  position: relative;
  z-index: 55;
  flex-shrink: 0;
}

.titlebar-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.titlebar-mode-nav {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: 7px;
  background: var(--ae-bg-base, rgba(0, 0, 0, 0.2));
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.titlebar-mode-btn {
  height: 22px;
  padding: 0 9px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  transition: color 0.12s ease, background 0.12s ease;
}

.titlebar-mode-btn:hover {
  color: var(--ae-text-primary, #f3f4fa);
}

.titlebar-mode-btn--active {
  background: var(--ae-bg-surface, rgba(255, 255, 255, 0.1));
  color: var(--ae-text-primary, #f3f4fa);
}

.titlebar-project-ghost {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1.5px dashed var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 12px;
  font-weight: 600;
  pointer-events: none;
  box-shadow: 0 0 14px -2px rgba(139, 125, 255, 0.35);
}

.titlebar-project-ghost__dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--ae-accent-primary);
  opacity: 0.85;
}

.titlebar-project-ghost__name {
  max-width: 150px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ghost-land-enter-active,
.ghost-land-leave-active {
  transition: opacity 140ms ease, transform 140ms ease;
}

.ghost-land-enter-from,
.ghost-land-leave-to {
  opacity: 0;
  transform: scale(0.95);
}

.brand-toggle {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 3px 9px 3px 4px;
  border-radius: 8px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-primary);
  cursor: pointer;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard),
    border-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.brand-toggle:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
}

.brand-mode-sep {
  color: var(--ae-border-strong);
  font-size: 12px;
  font-weight: 500;
}

.brand-mode-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 7px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 11px;
  font-weight: 600;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.brand-toggle:hover .brand-mode-pill {
  color: var(--ae-text-primary);
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.brand-flip-icon {
  opacity: 0.65;
  flex-shrink: 0;
}

.brand-toggle:hover .brand-flip-icon {
  opacity: 1;
  color: var(--ae-accent-primary);
}

.unifi-mark {
  width: 24px;
  height: 24px;
  border-radius: 6px;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.titlebar-brand {
  font-size: 11.5px;
  font-weight: 700;
  letter-spacing: 0.08em;
  color: var(--ae-text-primary);
  white-space: nowrap;
}

.titlebar-center {
  display: flex;
  align-items: center;
  justify-content: center;
}

.focus-dot {
  width: 6px;
  height: 6px;
  border-radius: 99px;
}

.focus-dot--amber { background: var(--ae-amber-fg); }
.focus-dot--rose { background: var(--ae-rose-fg); }

.titlebar-right {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  height: 100%;
  gap: 6px;
}

.titlebar-right--web {
  padding-right: 10px;
}

.settings-btn {
  position: relative;
  width: 30px;
  height: 30px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.settings-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-subtle);
}

.settings-btn--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  border-color: var(--ae-accent-border);
}

.settings-alert-dot {
  position: absolute;
  top: 5px;
  right: 5px;
  width: 6px;
  height: 6px;
  border-radius: 99px;
  background: var(--ae-rose-fg);
}

.win-controls {
  display: flex;
  align-items: stretch;
  height: 100%;
  margin-left: 4px;
  border-left: 1px solid var(--ae-border-subtle);
}

.win-btn {
  width: 44px;
  height: 100%;
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background var(--ae-duration-instant) var(--ae-ease-standard),
    color var(--ae-duration-instant) var(--ae-ease-standard);
}

.win-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.win-btn--close:hover {
  background: var(--ae-rose-solid);
  color: #ffffff;
}

.update-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 2px 9px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  border: 1px solid transparent;
  white-space: nowrap;
}

.update-pill--update {
  background: rgba(59, 130, 246, 0.16);
  border-color: rgba(59, 130, 246, 0.36);
  color: #60a5fa;
}

.update-pill--restart {
  background: rgba(245, 158, 11, 0.16);
  border-color: rgba(245, 158, 11, 0.38);
  color: #fbbf24;
}

.update-pill-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
}

.account-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 24px;
  padding: 0 9px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-secondary);
  font-size: 11px;
  font-weight: 560;
  cursor: pointer;
  white-space: nowrap;
  transition: border-color 140ms ease, color 140ms ease, background 140ms ease;
}

.account-pill:hover,
.account-pill--open {
  border-color: var(--ae-accent-border);
  color: var(--ae-text-primary);
}

.account-pill__dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-text-muted);
}

.account-pill--signed-in {
  color: var(--ae-text-primary);
}

.account-pill--signed-in .account-pill__dot {
  background: var(--ae-emerald-fg, #34d399);
}

.account-pill__collab-count {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 16px;
  height: 16px;
  padding: 0 4.5px;
  border-radius: 999px;
  font-size: 10px;
  font-weight: 700;
  line-height: 1;
  color: var(--ae-text-secondary);
  background: var(--ae-bg-sunken, rgba(255, 255, 255, 0.06));
  border: 1px solid var(--ae-border-subtle);
}

.account-pill__collab-count--multi {
  color: var(--ae-emerald-fg, #34d399);
  background: rgba(52, 211, 153, 0.16);
  border-color: rgba(52, 211, 153, 0.38);
}

@media (max-width: 680px) {
  .titlebar-brand {
    display: none;
  }
  .focus-tab {
    padding: 4px 10px;
    font-size: 11.5px;
  }
}
</style>

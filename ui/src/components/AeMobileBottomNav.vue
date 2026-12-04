<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { triggerHaptic } from '@/services/androidBridge';

const app = useAppStore();
const route = useRoute();
const router = useRouter();

const moreOpen = ref(false);

const primaryTabs = computed(() => [
  {
    path: '/',
    key: 'work',
    label: 'Work',
    badge: app.agentsNeedingInput,
    alert: app.agentsNeedingInput > 0,
  },
  {
    path: '/projects',
    key: 'specs',
    label: 'Specs',
    badge: 0,
    alert: false,
  },
  {
    path: '/approvals',
    key: 'approvals',
    label: 'Inbox',
    badge: app.pendingApprovals.length,
    alert: app.pendingApprovals.length > 0,
  },
  {
    path: '/code',
    key: 'code',
    label: 'Code',
    badge: app.pendingCodeReviews.length,
    alert: app.pendingCodeReviews.length > 0,
  },
]);

const expiredIntegrationsCount = computed(
  () =>
    app.integrations.filter(
      (i) => i.status === 'expired' || i.metadata?.auth_expired === 'true'
    ).length
);

const settingsAlertCount = computed(
  () => expiredIntegrationsCount.value + app.criticalUpsNodes.length
);

// Project-scoped tools listed directly in the More sheet
const projectRoutes = [
  { path: '/terminals', label: 'VM Terminals', desc: 'Interactive host & VM shells' },
  { path: '/git', label: 'Git & Resources', desc: 'Repos, branches & sync' },
  { path: '/project-info', label: 'Project Info', desc: 'Bindings, secrets & paths' },
  { path: '/dashboard', label: 'Wall Dashboard', desc: 'Live telemetry & IoT board' },
];

const isMoreActive = computed(
  () => !primaryTabs.value.some((t) => t.path === route.path)
);

function go(path: string) {
  triggerHaptic('tick');
  moreOpen.value = false;
  void router.push(path);
}

function toggleMore() {
  triggerHaptic('tick');
  moreOpen.value = !moreOpen.value;
}

function onKeyDown(ev: KeyboardEvent) {
  if (ev.key === 'Escape' && moreOpen.value) {
    moreOpen.value = false;
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeyDown);
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeyDown);
});
</script>

<template>
  <!-- Bottom Sheet: Project Tools + Dedicated Settings & Configuration Entry -->
  <Teleport to="body">
    <div v-if="moreOpen" class="more-backdrop" @click.self="moreOpen = false">
      <div class="more-sheet" role="dialog" aria-label="Project Navigation & Settings">
        <div class="more-sheet__handle" aria-hidden="true" />

        <div class="more-section-label">Project</div>
        <div class="more-grid">
          <button
            v-for="item in projectRoutes"
            :key="item.path"
            type="button"
            class="more-tile"
            :class="{ 'more-tile--active': route.path === item.path }"
            @click="go(item.path)"
          >
            <span class="more-tile__label">{{ item.label }}</span>
            <span class="more-tile__desc">{{ item.desc }}</span>
          </button>
        </div>

        <button
          type="button"
          class="settings-entry"
          :class="{ 'settings-entry--active': route.path === '/settings' || route.meta.area === 'config' }"
          @click="go('/settings')"
        >
          <span class="settings-entry__icon" aria-hidden="true">
            <svg viewBox="0 0 20 20" width="18" height="18" fill="none">
              <circle cx="10" cy="10" r="2.75" stroke="currentColor" stroke-width="1.6" />
              <path
                d="M10 2.75v1.9M10 15.35v1.9M2.75 10h1.9M15.35 10h1.9M4.88 4.88l1.34 1.34M13.78 13.78l1.34 1.34M15.12 4.88l-1.34 1.34M6.22 13.78l-1.34 1.34"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
              />
            </svg>
          </span>
          <span class="settings-entry__body">
            <span class="settings-entry__title">
              Settings &amp; Configuration
              <span v-if="settingsAlertCount > 0" class="more-tile__badge mono">
                {{ settingsAlertCount }}
              </span>
            </span>
            <span class="settings-entry__desc">
              Theme, Stations, Cloud Sync, Integrations, Agents &amp; Tools
            </span>
          </span>
          <span class="settings-entry__chev" aria-hidden="true">›</span>
        </button>
      </div>
    </div>
  </Teleport>

  <nav class="mobile-bottom-nav" aria-label="Mobile Navigation">
    <button
      v-for="tab in primaryTabs"
      :key="tab.path"
      type="button"
      class="mb-tab"
      :class="{ 'mb-tab--active': route.path === tab.path }"
      @click="go(tab.path)"
    >
      <span class="mb-tab__icon" aria-hidden="true">
        <svg v-if="tab.key === 'work'" viewBox="0 0 20 20" width="20" height="20" fill="none">
          <rect x="3" y="4" width="14" height="12" rx="2" stroke="currentColor" stroke-width="1.6" />
          <path d="M6.5 8.5l2.2 1.8-2.2 1.8M10.5 12h3" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
        <svg v-else-if="tab.key === 'specs'" viewBox="0 0 20 20" width="20" height="20" fill="none">
          <path
            d="M4.5 3h7.5L15.5 6.5V16a1 1 0 0 1-1 1h-10a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1Z"
            stroke="currentColor"
            stroke-width="1.6"
            stroke-linejoin="round"
          />
          <path d="M12 3v3.5h3.5M7 10h6M7 13.2h4" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
        <svg v-else-if="tab.key === 'approvals'" viewBox="0 0 20 20" width="20" height="20" fill="none">
          <path d="M4.5 10.5l3.5 3.5 7.5-8" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
          <rect x="2.5" y="2.5" width="15" height="15" rx="3" stroke="currentColor" stroke-width="1.4" opacity="0.55" />
        </svg>
        <svg v-else viewBox="0 0 20 20" width="20" height="20" fill="none">
          <path d="M7.2 6.2 3.4 10l3.8 3.8M12.8 6.2 16.6 10l-3.8 3.8M11.2 4.5 8.8 15.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      </span>
      <span class="mb-tab__label">{{ tab.label }}</span>
      <span v-if="tab.alert && tab.badge > 0" class="mb-tab__badge mono">
        {{ tab.badge }}
      </span>
    </button>

    <button
      type="button"
      class="mb-tab"
      :class="{ 'mb-tab--active': isMoreActive || moreOpen }"
      @click="toggleMore"
    >
      <span class="mb-tab__icon" aria-hidden="true">
        <svg viewBox="0 0 20 20" width="20" height="20" fill="none">
          <circle cx="5" cy="10" r="1.5" fill="currentColor" />
          <circle cx="10" cy="10" r="1.5" fill="currentColor" />
          <circle cx="15" cy="10" r="1.5" fill="currentColor" />
        </svg>
      </span>
      <span class="mb-tab__label">More</span>
      <span v-if="settingsAlertCount > 0" class="mb-tab__badge mono">
        {{ settingsAlertCount }}
      </span>
    </button>
  </nav>
</template>

<style scoped>
.mobile-bottom-nav {
  position: fixed;
  left: 0;
  right: 0;
  bottom: 0;
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  background: var(--ae-bg-chrome);
  backdrop-filter: blur(16px);
  -webkit-backdrop-filter: blur(16px);
  border-top: 1px solid var(--ae-border-subtle);
  padding-bottom: var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px));
  z-index: 50;
}

.mb-tab {
  position: relative;
  min-height: 58px;
  padding: 6px 4px;
  border: 0;
  background: transparent;
  color: var(--ae-text-secondary);
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 3px;
  cursor: pointer;
  -webkit-tap-highlight-color: transparent;
}

.mb-tab--active {
  color: var(--ae-accent-primary);
}

.mb-tab--active::before {
  content: '';
  position: absolute;
  top: 0;
  left: 22%;
  right: 22%;
  height: 2.5px;
  border-radius: 0 0 4px 4px;
  background: var(--ae-accent-primary);
}

.mb-tab__icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.mb-tab__label {
  font-size: 11px;
  font-weight: 600;
  line-height: 1;
}

.mb-tab__badge {
  position: absolute;
  top: 5px;
  right: calc(50% - 20px);
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  border-radius: 999px;
  background: var(--ae-amber-fg);
  color: #0b0d11;
  font-size: 9.5px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.more-backdrop {
  position: fixed;
  inset: 0;
  background: var(--ae-bg-overlay);
  z-index: 90;
  display: flex;
  align-items: flex-end;
}

.more-sheet {
  width: 100%;
  max-height: 78vh;
  overflow-y: auto;
  background: var(--ae-bg-elevated);
  border-top: 1px solid var(--ae-border-default);
  border-radius: 18px 18px 0 0;
  padding: 10px 16px calc(24px + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.more-sheet__handle {
  width: 38px;
  height: 4px;
  border-radius: 999px;
  background: var(--ae-border-strong);
  margin: 0 auto 2px;
}

.more-section-label {
  font-size: 11px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.08em;
  color: var(--ae-text-muted);
}

.more-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}

.more-tile {
  text-align: left;
  padding: 12px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 3px;
  cursor: pointer;
  min-height: 60px;
}

.more-tile--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.more-tile__label {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.more-tile__badge {
  min-width: 17px;
  height: 17px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--ae-amber-fg);
  color: #0b0d11;
  font-size: 10px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.more-tile__desc {
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.settings-entry {
  width: 100%;
  margin-top: 2px;
  padding: 13px 14px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-default);
  display: flex;
  align-items: center;
  gap: 12px;
  text-align: left;
  cursor: pointer;
}

.settings-entry--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.settings-entry__icon {
  width: 36px;
  height: 36px;
  border-radius: 10px;
  background: var(--ae-bg-sunken);
  color: var(--ae-accent-primary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.settings-entry__body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.settings-entry__title {
  font-size: 13.5px;
  font-weight: 650;
  color: var(--ae-text-primary);
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.settings-entry__desc {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
}

.settings-entry__chev {
  font-size: 18px;
  color: var(--ae-text-muted);
}
</style>

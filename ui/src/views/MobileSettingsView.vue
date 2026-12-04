<script setup lang="ts">
import { computed } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore, type ThemePreference } from '@/stores/settings';
import { triggerHaptic } from '@/services/androidBridge';

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

const expiredIntegrationsCount = computed(
  () =>
    app.integrations.filter(
      (i) => i.status === 'expired' || i.metadata?.auth_expired === 'true'
    ).length
);

const themeOptions: Array<{ id: ThemePreference; label: string }> = [
  { id: 'system', label: 'System' },
  { id: 'dark', label: 'Dark' },
  { id: 'light', label: 'Light' },
];

const configItems = computed(() => [
  {
    path: '/overview',
    label: 'Mission Control',
    desc: 'System telemetry & status overview',
    badge: 0,
  },
  {
    path: '/infra',
    label: 'Stations',
    desc: 'Compute stations, Proxmox VMs, power & UPS',
    badge: app.criticalUpsNodes.length,
  },
  {
    path: '/integrations',
    label: 'Integrations',
    desc: 'AI providers, Git accounts & vault auth',
    badge: expiredIntegrationsCount.value,
  },
  {
    path: '/config/agents',
    label: 'Agents',
    desc: 'Agent runtimes & spawn defaults',
    badge: 0,
  },
  {
    path: '/usage',
    label: 'Limits & Spend',
    desc: 'Token quotas & usage budgets',
    badge: 0,
  },
  {
    path: '/tools',
    label: 'Tools & Policy',
    desc: 'Least-privilege permissions & extensions',
    badge: 0,
  },
  {
    path: '/setup',
    label: 'Setup & Storage',
    desc: 'Provisioning, backups & E2EE vault',
    badge: 0,
  },
]);

const lastSyncedLabel = computed(() => {
  const iso = app.cloudSession?.lastCloudSyncAt || app.lastSyncedAt;
  if (!iso) return 'Not synced yet';
  try {
    return new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  } catch {
    return iso;
  }
});

function pickTheme(pref: ThemePreference) {
  triggerHaptic('tick');
  settings.setThemePreference(pref);
}

function go(path: string) {
  triggerHaptic('tick');
  void router.push(path);
}

function syncDriveNow() {
  triggerHaptic('click');
  void app.syncFromGoogleDrive(false);
}

function toggleOffline() {
  triggerHaptic('click');
  settings.toggleSimulatedOffline();
}

function handleSignOut() {
  triggerHaptic('warning');
  app.signOutCloudSession();
}
</script>

<template>
  <div class="settings-page">
    <header class="settings-header">
      <h1 class="settings-title">Settings</h1>
    </header>

    <!-- Appearance -->
    <section class="settings-group">
      <h2 class="group-header">Appearance</h2>
      <div class="group-list">
        <div class="settings-row settings-row--static">
          <div class="row-body">
            <span class="row-label">Theme</span>
            <span class="row-desc">Follows device default unless overridden</span>
          </div>
          <div class="theme-pills" role="radiogroup" aria-label="Theme">
            <button
              v-for="opt in themeOptions"
              :key="opt.id"
              type="button"
              class="theme-pill"
              :class="{ 'theme-pill--active': settings.themePreference === opt.id }"
              @click="pickTheme(opt.id)"
            >
              {{ opt.label }}
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Account & Sync -->
    <section class="settings-group">
      <h2 class="group-header">Account &amp; Sync</h2>
      <div class="group-list">
        <div class="settings-row settings-row--static">
          <div class="row-body">
            <span class="row-label">
              {{ app.cloudSession?.email || app.accountProfile?.primary_email || 'Connected Workspace' }}
            </span>
            <span class="row-desc">
              {{ app.isCloudSyncMode ? 'Google Drive Auto-Sync' : 'Live Station' }} · {{ lastSyncedLabel }}
            </span>
          </div>
          <button
            v-if="app.cloudSession"
            type="button"
            class="ae-btn ae-btn--sm"
            :disabled="app.cloudSyncing"
            @click="syncDriveNow"
          >
            {{ app.cloudSyncing ? 'Syncing…' : 'Sync' }}
          </button>
        </div>

        <button type="button" class="settings-row" @click="go('/connect')">
          <div class="row-body">
            <span class="row-label">Switch or Pair Station</span>
            <span class="row-desc">Scan QR code or manage saved stations</span>
          </div>
          <span class="row-chev" aria-hidden="true">›</span>
        </button>

        <button type="button" class="settings-row" @click="toggleOffline">
          <div class="row-body">
            <span class="row-label">Offline Mode</span>
            <span class="row-desc">
              {{ settings.simulatedOffline ? 'Simulated offline active' : 'Automatic offline outbox' }}
            </span>
          </div>
          <span class="row-state">{{ settings.simulatedOffline ? 'ON' : 'AUTO' }}</span>
        </button>

        <button type="button" class="settings-row settings-row--danger" @click="handleSignOut">
          <div class="row-body">
            <span class="row-label">Sign Out</span>
            <span class="row-desc">Disconnect this device and return to login</span>
          </div>
          <span class="row-chev" aria-hidden="true">›</span>
        </button>
      </div>
    </section>

    <!-- Configuration -->
    <section class="settings-group">
      <h2 class="group-header">Configuration</h2>
      <div class="group-list">
        <button
          v-for="item in configItems"
          :key="item.path"
          type="button"
          class="settings-row"
          @click="go(item.path)"
        >
          <div class="row-body">
            <span class="row-label">
              {{ item.label }}
              <span v-if="item.badge > 0" class="row-badge mono">{{ item.badge }}</span>
            </span>
            <span class="row-desc">{{ item.desc }}</span>
          </div>
          <span class="row-chev" aria-hidden="true">›</span>
        </button>
      </div>
    </section>

    <!-- Licensing & Cloud Plan -->
    <section class="settings-group">
      <h2 class="group-header">Plan &amp; Licensing</h2>
      <div class="plan-card">
        <div class="plan-tier plan-tier--active">
          <div class="plan-tier__head">
            <span class="plan-tier__title">Personal</span>
            <span class="plan-badge plan-badge--free">Free</span>
          </div>
          <p class="plan-tier__desc">
            Local &amp; self-hosted Stations, BYO Google Drive sync &amp; BYO Secrets Vault.
          </p>
        </div>
        <div class="plan-divider" />
        <div class="plan-tier">
          <div class="plan-tier__head">
            <span class="plan-tier__title">Business</span>
            <span class="plan-badge plan-badge--biz">Licensed</span>
          </div>
          <p class="plan-tier__desc">
            Managed Data Store, Managed Secrets &amp; Multi-Seat RBAC License.
          </p>
        </div>
      </div>
    </section>
  </div>
</template>

<style scoped>
.settings-page {
  display: flex;
  flex-direction: column;
  gap: 20px;
  max-width: 640px;
  margin: 0 auto;
  padding-bottom: 12px;
}

.settings-header {
  padding: 2px 4px 0;
}

.settings-title {
  margin: 0;
  font-size: 22px;
  font-weight: 700;
  letter-spacing: -0.02em;
}

.settings-group {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.group-header {
  margin: 0;
  padding: 0 4px;
  font-size: 11px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.08em;
  color: var(--ae-text-muted);
}

.group-list {
  display: flex;
  flex-direction: column;
  border-top: 1px solid var(--ae-border-subtle);
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  border-radius: var(--ae-radius-md);
  overflow: hidden;
}

.settings-row {
  width: 100%;
  min-height: 56px;
  padding: 12px 14px;
  border: 0;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: transparent;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  text-align: left;
  cursor: pointer;
}

.settings-row:last-child {
  border-bottom: 0;
}

.settings-row:active:not(.settings-row--static) {
  background: var(--ae-bg-hover);
}

.settings-row--static {
  cursor: default;
}

.settings-row--danger .row-label {
  color: var(--ae-rose-fg);
}

.row-body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.row-label {
  font-size: 14px;
  font-weight: 600;
  color: var(--ae-text-primary);
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.row-desc {
  font-size: 12px;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.row-chev {
  font-size: 19px;
  line-height: 1;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.row-state {
  font-size: 11px;
  font-weight: 700;
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.theme-pills {
  display: inline-flex;
  gap: 4px;
  flex-shrink: 0;
}

.theme-pill {
  min-height: 32px;
  padding: 0 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.theme-pill--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.row-badge {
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

.plan-card {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  border-radius: var(--ae-radius-md);
  overflow: hidden;
}

.plan-tier {
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.plan-tier--active {
  background: var(--ae-accent-primary-soft);
}

.plan-divider {
  height: 1px;
  background: var(--ae-border-subtle);
}

.plan-tier__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.plan-tier__title {
  font-size: 13.5px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.plan-tier__desc {
  margin: 0;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
}

.plan-badge {
  font-size: 10.5px;
  font-weight: 650;
  padding: 2px 8px;
  border-radius: 999px;
  letter-spacing: 0.03em;
  text-transform: uppercase;
}

.plan-badge--free {
  background: var(--ae-emerald-bg);
  border: 1px solid var(--ae-emerald-border);
  color: var(--ae-emerald-fg);
}

.plan-badge--biz {
  background: var(--ae-slate-bg);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-secondary);
}
</style>

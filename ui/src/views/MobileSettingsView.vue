<script setup lang="ts">
import { computed } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import {
  FILE_OPEN_EDITOR_OPTIONS,
  NOTIFICATION_CHIME_OPTIONS,
  useSettingsStore,
  type FileOpenEditorId,
  type NotificationChimeId,
} from '@/stores/settings';
import { triggerHaptic } from '@/services/androidBridge';
import { deliverUserNotification } from '@/services/desktopNotifications';
import { playNotificationChime } from '@/utils/notificationChime';
import { isComputeAccessApproval } from '@/utils/computeJobsBoard';
import AeThemePicker from '@/components/AeThemePicker.vue';

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

const expiredIntegrationsCount = computed(
  () =>
    app.integrations.filter(
      (i) => i.status === 'expired' || i.metadata?.auth_expired === 'true'
    ).length
);

const pendingComputeApprovalsCount = computed(
  () =>
    app.approvals.filter(
      (a) => a.status === 'pending' && isComputeAccessApproval(a)
    ).length
);

const configItems = computed(() => [
  {
    path: '/infra',
    label: 'Machines',
    badge: app.criticalUpsNodes.length,
  },
  {
    path: '/infra/jobs',
    label: 'Jobs Queue',
    badge: pendingComputeApprovalsCount.value,
  },
  {
    path: '/integrations',
    label: 'Integrations',
    badge: expiredIntegrationsCount.value,
  },
  {
    path: '/config/agents',
    label: 'Agents',
    badge: 0,
  },
  {
    path: '/usage',
    label: 'Limits & Spend',
    badge: 0,
  },
  {
    path: '/tools',
    label: 'Tools & Policy',
    badge: 0,
  },
  {
    path: '/overview',
    label: 'Overview',
    badge: 0,
  },
  {
    path: '/setup',
    label: 'Setup & Storage',
    badge: 0,
  },
  {
    path: '/updates',
    label: 'Updates',
    badge: app.updateAvailable || app.daemonRestartRequired ? 1 : 0,
  },
  ...(settings.developerMode
    ? [
        {
          path: '/developer',
          label: 'Developer Tools',
          badge: 0,
        },
      ]
    : []),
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

function go(path: string) {
  triggerHaptic('tick');
  void router.push(path);
}

function syncDriveNow() {
  triggerHaptic('click');
  void app.syncFromGoogleDrive(false);
}

function toggleDevMode() {
  triggerHaptic('click');
  settings.toggleDeveloperMode();
}

function onEditorChange(ev: Event) {
  const val = (ev.target as HTMLSelectElement | null)?.value;
  if (!val) return;
  triggerHaptic('tick');
  settings.setFileOpenEditor(val as FileOpenEditorId);
}

function onChimeChange(ev: Event) {
  const val = (ev.target as HTMLSelectElement | null)?.value;
  if (!val) return;
  triggerHaptic('tick');
  const id = val as NotificationChimeId;
  settings.setNotificationChimeSound(id);
  if (id !== 'none') {
    settings.notificationChimeEnabled = true;
    void playNotificationChime(id, settings.notificationChimeVolume, 'done');
  }
}

async function sendMobileTestNotification() {
  triggerHaptic('success');
  await deliverUserNotification({
    title: 'MetroDeck Test Notification',
    body: 'Agents can alert you here when work finishes or attention is needed.',
    level: 'done',
    tag: 'metrodeck-test-notification',
    forceOs: true,
    preferences: {
      notificationsEnabled: settings.notificationsEnabled,
      notifyWhenFocused: settings.notifyWhenFocused,
      notificationChimeEnabled: settings.notificationChimeEnabled,
      notificationChimeSound: settings.notificationChimeSound,
      notificationChimeVolume: settings.notificationChimeVolume,
    },
  });
}

async function handleSignOut() {
  triggerHaptic('warning');
  await app.signOutCloudSession();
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
      <div class="group-list appearance-card">
        <AeThemePicker />
      </div>
    </section>

    <!-- File Links & Text Editor -->
    <section class="settings-group">
      <h2 class="group-header">File Links &amp; Text Editor</h2>
      <div class="group-list">
        <div class="settings-row settings-row--static">
          <div class="row-body">
            <label class="row-label" for="mobile-settings-file-editor">Click File Link Action</label>
            <span class="row-desc">Open clicked file paths in your editor or copy path</span>
          </div>
          <select
            id="mobile-settings-file-editor"
            class="editor-select"
            :value="settings.fileOpenEditor"
            @change="onEditorChange"
          >
            <option v-for="editor in FILE_OPEN_EDITOR_OPTIONS" :key="editor.id" :value="editor.id">
              {{ editor.name }}
            </option>
          </select>
        </div>
      </div>
    </section>

    <!-- Notifications & Chime -->
    <section class="settings-group">
      <h2 class="group-header">Notifications &amp; Chime</h2>
      <div class="group-list">
        <button
          type="button"
          class="settings-row"
          @click="settings.notificationsEnabled = !settings.notificationsEnabled"
        >
          <div class="row-body">
            <span class="row-label">Agent Notifications</span>
            <span class="row-desc">Alert when agents finish or need attention</span>
          </div>
          <span class="row-state">{{ settings.notificationsEnabled ? 'ON' : 'OFF' }}</span>
        </button>

        <button
          type="button"
          class="settings-row"
          @click="settings.notificationChimeEnabled = !settings.notificationChimeEnabled"
        >
          <div class="row-body">
            <span class="row-label">Notification Chime</span>
            <span class="row-desc">Play sound on incoming agent alerts</span>
          </div>
          <span class="row-state">{{ settings.notificationChimeEnabled ? 'ON' : 'OFF' }}</span>
        </button>

        <div class="settings-row settings-row--static">
          <div class="row-body">
            <label class="row-label" for="mobile-settings-chime">Chime Sound</label>
            <span class="row-desc">Choose alert tone</span>
          </div>
          <select
            id="mobile-settings-chime"
            class="editor-select"
            :value="settings.notificationChimeSound"
            @change="onChimeChange"
          >
            <option v-for="chime in NOTIFICATION_CHIME_OPTIONS" :key="chime.id" :value="chime.id">
              {{ chime.name }}
            </option>
          </select>
        </div>

        <button type="button" class="settings-row" @click="sendMobileTestNotification">
          <div class="row-body">
            <span class="row-label">Send Test Notification</span>
            <span class="row-desc">Verify alert banner &amp; chime on this device</span>
          </div>
          <span class="row-chev" aria-hidden="true">›</span>
        </button>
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
              {{ app.isCloudSyncMode ? 'Google Drive Auto-Sync' : 'Live Machine' }} · {{ lastSyncedLabel }}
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
            <span class="row-label">Switch or Pair Machine</span>
          </div>
          <span class="row-chev" aria-hidden="true">›</span>
        </button>

        <button type="button" class="settings-row" @click="toggleDevMode">
          <div class="row-body">
            <span class="row-label">Developer Mode</span>
          </div>
          <span class="row-state">{{ settings.developerMode ? 'ON' : 'OFF' }}</span>
        </button>

        <button type="button" class="settings-row settings-row--danger" @click="handleSignOut">
          <div class="row-body">
            <span class="row-label">Sign Out</span>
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
          </div>
          <span class="row-chev" aria-hidden="true">›</span>
        </button>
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

.appearance-card {
  padding: 12px 14px;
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

.editor-select {
  min-height: 34px;
  max-width: 170px;
  padding: 5px 10px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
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

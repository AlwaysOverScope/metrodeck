<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useCollabStore } from '@/stores/collab';
import { useSettingsStore } from '@/stores/settings';
import AePairPhoneModal from '@/components/AePairPhoneModal.vue';
import { isSessionExpiredSyncError } from '@/utils/sessionExpiry';

const props = defineProps<{
  open: boolean;
}>();

const emit = defineEmits<{
  (e: 'close'): void;
  (e: 'open-login'): void;
}>();

const app = useAppStore();
const collab = useCollabStore();
const settings = useSettingsStore();
const router = useRouter();

const syncing = ref(false);
const signingOut = ref(false);
const pairQrOpen = ref(false);
const confirmSignOut = ref(false);
let confirmTimer: ReturnType<typeof setTimeout> | null = null;

const profile = computed(() => app.accountProfile);
const linkedAccounts = computed(() => profile.value?.linked_accounts ?? []);
const primaryAccount = computed(
  () => linkedAccounts.value.find((a) => a.is_primary) ?? linkedAccounts.value[0] ?? null
);
const canSignOut = computed(() =>
  Boolean(primaryAccount.value || app.cloudSession || settings.authToken?.trim())
);

const displayName = computed(() => {
  if (primaryAccount.value) {
    return (
      primaryAccount.value.display_name ||
      primaryAccount.value.email ||
      providerLabel(primaryAccount.value.provider)
    );
  }
  return profile.value?.display_name || 'Local Workspace';
});

const displayEmail = computed(
  () => primaryAccount.value?.email || profile.value?.primary_email || null
);

const avatarInitial = computed(() => {
  const src = displayName.value.trim();
  return src ? src[0].toUpperCase() : 'A';
});

function providerLabel(p: string): string {
  if (p === 'google') return 'Google';
  if (p === 'github') return 'GitHub';
  if (p === 'gitlab') return 'GitLab';
  if (p === 'oidc') return 'OIDC';
  return 'Local';
}

const loginValue = computed(() => {
  if (linkedAccounts.value.length === 0) return 'Local only';
  return linkedAccounts.value.map((a) => providerLabel(a.provider)).join(' · ');
});

const storageLabel = computed(() => {
  const backend = app.storageStatus?.config.backend ?? 'local';
  switch (backend) {
    case 'google_drive':
      return 'Remote · Google Drive';
    case 'homelab_peer':
      return 'Remote · Homelab Peer';
    case 'private_git':
      return 'Remote · Private Git';
    case 'replicated_dir':
      return 'Remote · NAS / Folder';
    case 'external_db':
      return 'Teams · External DB';
    default:
      return 'Local only';
  }
});

const storageAutoSync = computed(() => Boolean(app.storageStatus?.config.auto_sync_enabled));

const storageTooltip = computed(() => {
  const cfg = app.storageStatus?.config;
  if (!cfg) return 'Local SQLite database (no external sync)';
  if (cfg.backend === 'google_drive') {
    return cfg.last_sync_status || `Hidden appDataFolder (${cfg.google_drive_email || 'Google Drive'})`;
  }
  if (cfg.backend === 'homelab_peer') return cfg.peer_endpoint || 'Self-hosted Homelab Peer daemon';
  if (cfg.backend === 'private_git') return cfg.git_repo_url || 'Private Git repository';
  if (cfg.backend === 'replicated_dir') return cfg.replicated_dir || 'Replicated folder';
  if (cfg.backend === 'external_db') return cfg.external_db_label || 'Teams External DB';
  return app.storageStatus?.portable_dir || 'Local SQLite + portable/';
});

const bitwardenConnected = computed(() =>
  Boolean(app.bitwardenStatus?.connected || app.bitwardenStatus?.unlocked)
);

const secretsLabel = computed(() => {
  if (app.tierCapabilities?.enterprise_plugins?.length) return 'Teams Vault';
  if (bitwardenConnected.value) return 'Bitwarden';
  if (app.storageStatus?.config.include_e2ee_vault && app.e2eeVaultPresent) {
    return 'Synced E2EE';
  }
  return app.e2eeVaultPresent ? 'Local + E2EE' : 'Local Vault';
});

const secretsTooltip = computed(() =>
  bitwardenConnected.value
    ? app.bitwardenStatus?.mode === 'secrets_manager'
      ? 'Bitwarden Secrets Manager connected'
      : 'Bitwarden Vault unlocked'
    : 'Credentials & API keys stay in 0600 local host vault'
);

const daemonHost = computed(() => {
  try {
    return new URL(settings.serverUrl).host;
  } catch {
    return settings.serverUrl;
  }
});

const collabSummary = computed(() => collab.collabDeviceSummary);
const collabStatusLabel = computed(() => {
  if (!settings.collabEnabled || collab.connectionState === 'disabled') return 'Off';
  if (collab.connectionState === 'connected') {
    const n = collabSummary.value.totalCount;
    return `${n} live`;
  }
  if (collab.probingAutoPeer && !collab.lastError) return 'Finding…';
  if (collab.connectionState === 'connecting') return 'Connecting…';
  if (collab.connectionState === 'unavailable') return 'Unavailable';
  return 'Offline';
});

const collabHubSummary = computed(() => {
  const host = collab.activeHubHost;
  if (settings.collabEndpointMode === 'auto' && collab.electedHub) {
    if (collab.electedHub.source === 'auto_peer') {
      const via = collab.electedHub.routeLabel ? ` via ${collab.electedHub.routeLabel}` : '';
      return host
        ? `Auto · ${collab.electedHub.hubLabel}${via} (${host})`
        : `Auto · ${collab.electedHub.hubLabel}${via}`;
    }
    if (collab.electedHub.source === 'elected_self') {
      return host ? `Hosting hub · ${host}` : 'Hosting hub on this device';
    }
  }
  return host ? `Hub · ${host}` : null;
});

function handleReconnectCollab() {
  collab.reconnectNow();
}

async function handleSyncNow() {
  if (syncing.value) return;
  syncing.value = true;
  try {
    await app.syncStorageNow();
    await app.refreshAccountProfile().catch(() => null);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    const expired = isSessionExpiredSyncError(err);
    app.addToast(
      'warning',
      expired ? 'Session expired' : 'Sync failed',
      expired
        ? 'Your session expired — sign in again to resume sync. Your synced data is preserved.'
        : msg
    );
    if (expired) {
      emit('close');
      app.requestLoginModal();
    }
  } finally {
    syncing.value = false;
  }
}

function handleOpenStorageSettings() {
  emit('close');
  void router.push({ path: '/setup', query: { step: '5' } });
}

function handleOpenLogin() {
  emit('close');
  emit('open-login');
}

function handleOpenPairQr() {
  emit('close');
  pairQrOpen.value = true;
}

async function handleSignOut() {
  if (signingOut.value) return;
  if (!confirmSignOut.value) {
    confirmSignOut.value = true;
    if (confirmTimer) clearTimeout(confirmTimer);
    confirmTimer = setTimeout(() => {
      confirmSignOut.value = false;
    }, 3500);
    return;
  }
  confirmSignOut.value = false;
  if (confirmTimer) {
    clearTimeout(confirmTimer);
    confirmTimer = null;
  }
  signingOut.value = true;
  try {
    await app.signOutAccount();
    await app.refreshStorageStatus().catch(() => null);
  } finally {
    signingOut.value = false;
    emit('close');
  }
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && props.open) {
    e.preventDefault();
    emit('close');
  }
}

onMounted(() => window.addEventListener('keydown', onKeydown));
watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      void app.refreshAccountProfile();
      void app.refreshStorageStatus();
      void app.refreshBitwardenStatus().catch(() => null);
      void collab.refreshActiveHubCollabStatus().catch(() => null);
    } else {
      confirmSignOut.value = false;
      if (confirmTimer) {
        clearTimeout(confirmTimer);
        confirmTimer = null;
      }
    }
  }
);
onUnmounted(() => {
  window.removeEventListener('keydown', onKeydown);
  if (confirmTimer) clearTimeout(confirmTimer);
});
</script>

<template>
  <Teleport to="body">
    <div v-if="props.open" class="acct-layer" @click.self="emit('close')">
      <section class="acct-card" role="dialog" aria-label="Account">
        <!-- Identity -->
        <div class="acct-head">
          <div class="acct-avatar" :class="{ 'acct-avatar--live': Boolean(primaryAccount) }">
            <img
              v-if="primaryAccount?.avatar_url"
              :src="primaryAccount.avatar_url"
              :alt="displayName"
              class="acct-avatar__img"
            />
            <span v-else>{{ avatarInitial }}</span>
          </div>
          <div class="acct-id">
            <div class="acct-name">{{ displayName }}</div>
            <div v-if="displayEmail" class="acct-email mono">{{ displayEmail }}</div>
          </div>
        </div>

        <!-- Compact key/value summary -->
        <div class="acct-rows">
          <div class="acct-row">
            <span class="acct-k">Sign-in</span>
            <span class="acct-v">
              <span class="acct-dot" :class="{ 'acct-dot--on': Boolean(primaryAccount) }" />
              {{ loginValue }}
            </span>
          </div>
          <div class="acct-row" :title="storageTooltip">
            <span class="acct-k">Saved in</span>
            <span class="acct-v">
              {{ storageLabel }}
              <span v-if="storageAutoSync" class="acct-tag">Auto</span>
            </span>
          </div>
          <div class="acct-row" :title="secretsTooltip">
            <span class="acct-k">Secrets</span>
            <span class="acct-v">
              <span v-if="bitwardenConnected" class="acct-dot acct-dot--on" />
              {{ secretsLabel }}
            </span>
          </div>
          <div class="acct-row" :title="settings.serverUrl">
            <span class="acct-k">Daemon</span>
            <span class="acct-v mono">{{ daemonHost }}</span>
          </div>
        </div>

        <!-- Live Collaboration signed-in devices roster -->
        <div class="acct-collab" data-testid="account-collab-section">
          <div class="acct-collab__head">
            <span class="acct-collab__title">Live collab devices</span>
            <span
              class="acct-collab__badge mono"
              :class="{
                'acct-collab__badge--live': collab.connectionState === 'connected' && collabSummary.totalCount > 1,
                'acct-collab__badge--single': collab.connectionState === 'connected' && collabSummary.totalCount === 1,
              }"
              data-testid="account-popover-collab-count"
            >
              <span
                class="acct-dot"
                :class="{ 'acct-dot--on': collab.connectionState === 'connected' }"
              />
              {{ collabStatusLabel }}
            </span>
          </div>

          <div
            v-if="collabHubSummary && (collab.connectionState === 'connected' || Boolean(collab.lastError))"
            class="acct-collab__hub mono"
            :title="collab.activeHubUrl || undefined"
          >
            {{ collabHubSummary }}
          </div>

          <div
            v-if="collabSummary.devices.length > 0"
            class="acct-collab__list"
            data-testid="account-collab-devices"
          >
            <div
              v-for="entry in collabSummary.devices"
              :key="entry.actor.client_id"
              class="acct-collab__device"
              data-testid="account-collab-device-row"
              :title="`${entry.deviceLabel} (${entry.platformLabel}) · ${entry.actor.client_id}`"
            >
              <span class="acct-collab__icon" aria-hidden="true">
                <svg v-if="entry.platformKind === 'android'" viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <rect x="4.5" y="1.75" width="7" height="12.5" rx="1.5" stroke="currentColor" stroke-width="1.35" />
                  <path d="M7 11.75h2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                </svg>
                <svg v-else-if="entry.platformKind === 'web'" viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <circle cx="8" cy="8" r="5.75" stroke="currentColor" stroke-width="1.3" />
                  <path d="M2.5 8h11M8 2.25c1.7 1.6 2.5 3.6 2.5 5.75S9.7 12.15 8 13.75C6.3 12.15 5.5 10.15 5.5 8S6.3 3.85 8 2.25Z" stroke="currentColor" stroke-width="1.2" />
                </svg>
                <svg v-else viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <rect x="2" y="2.5" width="12" height="8.5" rx="1.4" stroke="currentColor" stroke-width="1.35" />
                  <path d="M5.5 13.5h5M8 11v2.5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                </svg>
              </span>
              <div class="acct-collab__meta">
                <div class="acct-collab__name-row">
                  <span class="acct-collab__name">{{ entry.deviceLabel }}</span>
                  <span v-if="entry.isSelf" class="acct-tag">This device</span>
                  <span v-else-if="!entry.isSameAccount" class="acct-tag acct-tag--peer">{{ entry.actor.role }}</span>
                </div>
                <div class="acct-collab__sub mono">
                  {{ entry.platformLabel }}<template v-if="entry.accountHint"> · {{ entry.accountHint }}</template>
                </div>
              </div>
              <span class="acct-dot acct-dot--on" aria-hidden="true" />
            </div>
          </div>

          <div
            v-if="collab.connectionState === 'connected' && collabSummary.totalCount === 1"
            class="acct-collab__hint"
          >
            Only this client is connected to this collab hub right now.
          </div>

          <div v-else-if="collab.connectionState !== 'connected'" class="acct-collab__offline">
            <span class="acct-collab__hint">
              {{
                collab.lastError
                  ? collab.lastError
                  : !settings.collabEnabled
                    ? 'Enable live collab in Storage settings to sync across devices.'
                    : collab.connectionState === 'connecting'
                      ? 'Connecting to live collaboration hub…'
                      : 'Not connected to a live collaboration hub.'
              }}
            </span>
            <button
              v-if="settings.collabEnabled && collab.connectionState !== 'connecting'"
              type="button"
              class="acct-collab__retry"
              @click="handleReconnectCollab"
            >
              Reconnect
            </button>
          </div>
        </div>

        <div class="acct-sep" />

        <!-- Clean menu actions -->
        <div class="acct-menu">
          <button
            type="button"
            class="acct-item"
            :disabled="syncing"
            @click="handleSyncNow"
          >
            <span>{{ syncing ? 'Syncing…' : 'Sync now' }}</span>
          </button>
          <button type="button" class="acct-item" @click="handleOpenLogin">
            <span>{{ primaryAccount ? 'Link account' : 'Sign in' }}</span>
          </button>
          <button type="button" class="acct-item" @click="handleOpenPairQr">
            <span>Pair phone (QR)</span>
            <span class="acct-chevron">→</span>
          </button>
          <button type="button" class="acct-item" @click="handleOpenStorageSettings">
            <span>Storage settings</span>
            <span class="acct-chevron">→</span>
          </button>
          <button
            v-if="canSignOut"
            type="button"
            class="acct-item acct-item--danger"
            :disabled="signingOut"
            @click="handleSignOut"
          >
            <span>
              {{ signingOut ? 'Signing out…' : confirmSignOut ? 'Click again to sign out' : 'Sign out' }}
            </span>
          </button>
        </div>
      </section>
    </div>
  </Teleport>
  <AePairPhoneModal :open="pairQrOpen" @close="pairQrOpen = false" />
</template>

<style scoped>
.acct-layer {
  position: fixed;
  top: var(--ae-titlebar-height, 0px);
  right: 0;
  bottom: 0;
  left: 0;
  z-index: 820;
  display: flex;
  justify-content: flex-end;
  align-items: flex-start;
  padding: 6px 12px 0 0;
}

.acct-card {
  width: min(308px, calc(100vw - 24px));
  padding: 12px;
  border-radius: 12px;
  background: var(--ae-bg-glass, var(--ae-bg-surface));
  backdrop-filter: blur(24px) saturate(150%);
  -webkit-backdrop-filter: blur(24px) saturate(150%);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover, 0 18px 42px rgba(0, 0, 0, 0.45));
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.acct-head {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 2px 2px 0;
}

.acct-avatar {
  width: 34px;
  height: 34px;
  border-radius: 999px;
  flex-shrink: 0;
  display: grid;
  place-items: center;
  font-size: 13px;
  font-weight: 700;
  color: var(--ae-text-primary);
  background: var(--ae-bg-surface-2);
  border: 1px solid var(--ae-border-default);
  overflow: hidden;
}

.acct-avatar--live {
  border-color: rgba(52, 211, 153, 0.45);
}

.acct-avatar__img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.acct-id {
  min-width: 0;
  flex: 1;
}

.acct-name {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.acct-email {
  font-size: 11px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.acct-rows {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.03);
  border: 1px solid var(--ae-border-subtle);
}

.acct-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  font-size: 12px;
  line-height: 1.3;
}

.acct-k {
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.acct-v {
  color: var(--ae-text-primary);
  font-weight: 500;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.acct-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-text-muted);
  flex-shrink: 0;
}

.acct-dot--on {
  background: var(--ae-emerald, #34d399);
}

.acct-tag {
  font-size: 10px;
  font-weight: 600;
  padding: 1px 5px;
  border-radius: 999px;
  color: var(--ae-emerald, #34d399);
  background: rgba(52, 211, 153, 0.12);
  flex-shrink: 0;
}

.acct-tag--peer {
  color: var(--ae-text-secondary);
  background: rgba(255, 255, 255, 0.08);
  text-transform: capitalize;
}

.acct-collab {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 10px;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.03);
  border: 1px solid var(--ae-border-subtle);
}

.acct-collab__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.acct-collab__title {
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.02em;
  color: var(--ae-text-muted);
}

.acct-collab__badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 10.5px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 999px;
  color: var(--ae-text-secondary);
  background: rgba(255, 255, 255, 0.05);
  border: 1px solid var(--ae-border-subtle);
}

.acct-collab__badge--live {
  color: var(--ae-emerald, #34d399);
  background: rgba(52, 211, 153, 0.12);
  border-color: rgba(52, 211, 153, 0.32);
}

.acct-collab__badge--single {
  color: var(--ae-text-primary);
}

.acct-collab__hub {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.acct-collab__list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 156px;
  overflow-y: auto;
}

.acct-collab__device {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 5px 6px;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.025);
  border: 1px solid var(--ae-border-subtle);
}

.acct-collab__icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.05);
  color: var(--ae-text-secondary);
  flex-shrink: 0;
}

.acct-collab__meta {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.acct-collab__name-row {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}

.acct-collab__name {
  font-size: 12px;
  font-weight: 560;
  color: var(--ae-text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.acct-collab__sub {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.acct-collab__offline {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.acct-collab__hint {
  font-size: 11px;
  line-height: 1.35;
  color: var(--ae-text-muted);
}

.acct-collab__retry {
  flex-shrink: 0;
  padding: 3px 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default);
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 11px;
  font-weight: 560;
  cursor: pointer;
}

.acct-collab__retry:hover {
  background: rgba(255, 255, 255, 0.06);
}

.acct-sep {
  height: 1px;
  background: var(--ae-border-subtle);
}

.acct-menu {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.acct-item {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 6px 8px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
  text-align: left;
  transition: background 120ms ease, color 120ms ease;
}

.acct-item:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-primary);
}

.acct-item:disabled {
  opacity: 0.5;
  cursor: default;
}

.acct-item--danger:hover {
  background: rgba(248, 113, 113, 0.1);
  color: var(--ae-danger, #f87171);
}

.acct-chevron {
  color: var(--ae-text-muted);
  font-size: 12px;
}

@media (max-width: 768px) {
  .acct-layer {
    top: 0;
    padding: 52px 10px 0;
  }
}
</style>

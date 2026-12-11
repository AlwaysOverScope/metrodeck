<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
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
  width: min(276px, calc(100vw - 24px));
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

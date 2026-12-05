<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import {
  checkDaemonUpdate,
  checkLocalDaemonTcp,
  ensureLocalDaemon,
  getDaemonSupervisorStatus,
  isTauriRuntime,
  restartLocalDaemon,
  setDaemonBackend,
  setDaemonHostMode,
  type DaemonProbeResult,
  type DaemonSupervisorStatus,
} from '@/services/tauriBridge';
import type {
  HostProviderKind,
  HostRuntimeStatus,
  HostSpec,
  StorageBackendKind,
  SyncIdentityProvider,
  SyncTier,
} from '@/types/protocol';
import AeFirstRunSyncModal from '@/components/AeFirstRunSyncModal.vue';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { isLocalhostUrl } from '@/services/endpointRace';

const app = useAppStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();

const initialStep = Number(route.query.step);
const step = ref(initialStep >= 1 && initialStep <= 5 ? initialStep : 1);
watch(
  () => route.query.step,
  (val) => {
    const n = Number(val);
    if (n >= 1 && n <= 5) step.value = n;
  }
);

// Live readiness indicators so the user immediately sees what is done vs needs setup
const daemonReady = computed(
  () => app.syncState === 'live_sse' || Boolean(app.overview) || Boolean(healthResult.value?.ok)
);
const providersReady = computed(() => app.connectedIntegrations.length > 0);
const hostingReady = computed(() => app.managedInfras.length > 0 || app.hosts.length > 0);
const syncReady = computed(
  () =>
    (app.accountProfile?.linked_accounts.length ?? 0) > 0 ||
    app.storageStatus?.config.backend !== 'local'
);

const steps = computed(() => [
  { id: 1, label: 'Daemon', status: daemonReady.value ? 'done' : 'todo' },
  { id: 2, label: 'Providers', status: providersReady.value ? 'done' : 'todo' },
  { id: 3, label: 'Hosting', status: hostingReady.value ? 'done' : 'optional' },
  { id: 4, label: 'Tools', status: hasInvoiceTool.value || hasSttTool.value ? 'done' : 'optional' },
  { id: 5, label: 'Account & Sync', status: syncReady.value ? 'done' : 'todo' },
]);

const remainingTodoCount = computed(
  () => steps.value.filter((s) => s.status === 'todo').length
);

// Step 1: Daemon Connection & Supervisor
const isAndroid = isAndroidNativeApp();
const daemonUrlInput = ref(
  isAndroid && isLocalhostUrl(settings.serverUrl) ? '' : settings.serverUrl
);
const authTokenInput = ref(settings.authToken);
const testingHealth = ref(false);
const healthResult = ref<{ ok: boolean; detail: string; latencyMs: number; seq?: number } | null>(
  null
);
const tcpProbe = ref<DaemonProbeResult | null>(null);
const inTauri = isTauriRuntime() && !isAndroid;
const showDaemonAdvanced = ref(false);

const supervisorStatus = ref<DaemonSupervisorStatus | null>(null);
const supervisorBusy = ref(false);
const supervisorBackend = ref<string>('wsl2');
const supervisorWslDistro = ref<string>('');
const supervisorAutoStart = ref<boolean>(true);
const supervisorAutoUpdate = ref<boolean>(true);
const supervisorHostMode = ref<boolean>(false);

async function refreshSupervisor() {
  if (!inTauri) return;
  const st = await getDaemonSupervisorStatus();
  if (st) {
    supervisorStatus.value = st;
    supervisorBackend.value = st.config.backend;
    supervisorWslDistro.value = st.config.wsl_distro ?? '';
    supervisorAutoStart.value = st.config.auto_start;
    supervisorAutoUpdate.value = st.config.auto_update;
    supervisorHostMode.value = Boolean(st.config.host_mode);
  }
}

async function saveSupervisorSettings() {
  if (!inTauri) return;
  supervisorBusy.value = true;
  try {
    const st = await setDaemonBackend({
      backend: supervisorBackend.value,
      wsl_distro: supervisorWslDistro.value,
      auto_start: supervisorAutoStart.value,
      auto_update: supervisorAutoUpdate.value,
    });
    if (st) supervisorStatus.value = st;
    app.addToast('success', 'Daemon settings saved');
  } catch (err) {
    app.addToast('danger', 'Failed to update daemon', String(err));
  } finally {
    supervisorBusy.value = false;
  }
}

async function toggleHostMode() {
  if (!inTauri) return;
  const enable = supervisorHostMode.value;
  supervisorBusy.value = true;
  try {
    const st = await setDaemonHostMode(enable);
    if (st) {
      supervisorStatus.value = st;
      supervisorHostMode.value = Boolean(st.config.host_mode);
      app.addToast('success', enable ? 'Host mode on' : 'Host mode off', st.last_action ?? undefined);
      if (st.running) await app.refreshAll(true);
    }
  } catch (err) {
    supervisorHostMode.value = !enable;
    app.addToast('danger', 'Could not change Host mode', String(err));
  } finally {
    supervisorBusy.value = false;
  }
}

async function runSupervisorAction(op: 'start' | 'restart' | 'update') {
  if (!inTauri) return;
  supervisorBusy.value = true;
  try {
    const st =
      op === 'start'
        ? await ensureLocalDaemon()
        : op === 'restart'
          ? await restartLocalDaemon()
          : await checkDaemonUpdate(true);
    if (st) {
      supervisorStatus.value = st;
      app.addToast(st.running ? 'success' : 'warning', st.last_action || `Daemon ${op}`, st.detail);
      if (st.running) await app.refreshAll(true);
    }
  } catch (err) {
    app.addToast('danger', `Daemon ${op} failed`, String(err));
  } finally {
    supervisorBusy.value = false;
  }
}

const restartingDaemon = ref(false);

async function handleRestartDaemon() {
  restartingDaemon.value = true;
  try {
    if (inTauri && isLocalhostUrl(settings.serverUrl) && supervisorStatus.value?.supported) {
      const st = await restartLocalDaemon();
      if (st?.running) {
        supervisorStatus.value = st;
        app.addToast('success', 'Restarted local metrodeck-daemon', st.detail);
        await app.refreshAll(true);
        return;
      }
    }
    await app.restartSystemDaemon();
  } catch (err) {
    app.addToast('danger', 'Daemon restart failed', String(err));
  } finally {
    setTimeout(() => {
      restartingDaemon.value = false;
    }, 1800);
  }
}

async function testDaemonConnection() {
  testingHealth.value = true;
  settings.setServerUrl(daemonUrlInput.value);
  settings.authToken = authTokenInput.value;

  const [httpRes, tcpRes] = await Promise.all([
    app.checkDaemonHealth(settings.serverUrl),
    isAndroid ? Promise.resolve(null) : checkLocalDaemonTcp('127.0.0.1', 8420),
  ]);
  tcpProbe.value = tcpRes;

  if (httpRes.ok && httpRes.health) {
    healthResult.value = {
      ok: true,
      detail: `${httpRes.health.service} v${httpRes.health.version}`,
      latencyMs: httpRes.latencyMs,
      seq: httpRes.health.latest_seq,
    };
    await app.refreshAll(true);
  } else {
    healthResult.value = {
      ok: false,
      detail: httpRes.error ?? 'Unreachable',
      latencyMs: httpRes.latencyMs,
    };
  }
  testingHealth.value = false;
}

// Step 3: Hosting (legacy lock-ai host collapsed under Advanced)
const showLegacyHost = ref(false);
const hostForm = reactive<{
  id: string;
  name: string;
  provider: HostProviderKind;
  lockai_endpoint: string;
  default_driver: string;
  multi_tenant_vm: boolean;
  pve_endpoint: string;
  pve_node: string;
  pve_template_vmid: string;
  pve_storage: string;
  docker_image: string;
  ssh_target: string;
}>({
  id: 'local-default',
  name: 'Local Host',
  provider: 'local',
  lockai_endpoint: 'http://127.0.0.1:7700',
  default_driver: 'bwrap',
  multi_tenant_vm: false,
  pve_endpoint: 'https://10.10.20.10:8006/api2/json',
  pve_node: 'pve-node-1',
  pve_template_vmid: '9100',
  pve_storage: 'local-lvm',
  docker_image: 'ghcr.io/alwaysoverscope/lock-ai:latest',
  ssh_target: 'ae@10.10.20.15:22',
});

const savingHost = ref(false);
const hostCheckStatus = ref<HostRuntimeStatus | null>(null);
const hostError = ref<string | null>(null);

function selectProvider(p: HostProviderKind) {
  hostForm.provider = p;
  if (p === 'local') {
    hostForm.id = 'local-default';
    hostForm.name = 'Local Host';
    hostForm.default_driver = 'bwrap';
  } else if (p === 'proxmox') {
    hostForm.id = 'pve-01';
    hostForm.name = 'Proxmox VE';
    hostForm.default_driver = 'firecracker';
  } else if (p === 'docker') {
    hostForm.id = 'docker-01';
    hostForm.name = 'Docker / Podman';
    hostForm.default_driver = 'bwrap';
  } else {
    hostForm.id = 'ssh-01';
    hostForm.name = 'Remote SSH';
    hostForm.default_driver = 'firecracker';
  }
}

async function saveAndVerifyHost() {
  savingHost.value = true;
  hostError.value = null;
  try {
    const config: Record<string, unknown> =
      hostForm.provider === 'proxmox'
        ? {
            api_endpoint: hostForm.pve_endpoint,
            node: hostForm.pve_node,
            template_vmid: Number(hostForm.pve_template_vmid) || 9100,
            storage: hostForm.pve_storage,
          }
        : hostForm.provider === 'docker'
          ? { image: hostForm.docker_image }
          : hostForm.provider === 'ssh'
            ? { target: hostForm.ssh_target }
            : { systemd_unit: 'lockai.service' };

    const spec: HostSpec = {
      id: hostForm.id.trim() || 'local-default',
      name: hostForm.name.trim() || 'Default Host',
      provider: hostForm.provider,
      lockai_endpoint: hostForm.lockai_endpoint.trim(),
      default_driver: hostForm.default_driver,
      multi_tenant_vm: hostForm.multi_tenant_vm,
      config,
    };
    await app.upsertHost(spec);
    try {
      hostCheckStatus.value = await app.probeHostStatus(spec.id);
    } catch {
      // Saved even if lock-ai endpoint isn't live yet
    }
  } catch (err) {
    hostError.value = err instanceof Error ? err.message : String(err);
  } finally {
    savingHost.value = false;
  }
}

// Step 4: Optional Built-in Tools
const busyTool = ref<string | null>(null);
const hasInvoiceTool = computed(() =>
  app.tools.some((t) => t.name === 'invoice.create_draft' && t.enabled)
);
const hasSttTool = computed(() => app.tools.some((t) => t.name === 'stt.transcribe' && t.enabled));

async function enableInvoiceWorkflow() {
  busyTool.value = 'invoice';
  try {
    await app.registerBuiltinInvoiceWorkflow();
  } catch (err) {
    app.addToast('danger', 'Failed to enable invoicing', String(err));
  } finally {
    busyTool.value = null;
  }
}

async function enableSttTool() {
  busyTool.value = 'stt';
  try {
    await app.registerBuiltinSttTool();
  } catch (err) {
    app.addToast('danger', 'Failed to enable Voice STT', String(err));
  } finally {
    busyTool.value = null;
  }
}

// Step 5: Account & 3-Tier Data + Vault Sync
const storageForm = reactive({
  backend: 'local' as StorageBackendKind,
  replicated_dir: '',
  git_repo_url: '',
  git_branch: 'main',
  git_integration_id: '',
  peer_endpoint: '',
  peer_auth_token: '',
  external_db_label: '',
  external_db_uri: '',
  google_drive_email: '',
  google_drive_access_token: '',
  include_e2ee_vault: false,
  org_id: '',
  auto_sync_enabled: true,
});
const storageBusy = ref(false);
const storageFeedback = ref<string | null>(null);

const selectedSyncTier = computed<SyncTier>(() => {
  if (storageForm.backend === 'local') return 'tier1_local';
  if (storageForm.backend === 'external_db') return 'tier3_enterprise';
  return 'tier2_hosted';
});

function selectSyncTier(tier: SyncTier) {
  if (tier === 'tier1_local') {
    storageForm.backend = 'local';
    storageForm.include_e2ee_vault = false;
  } else if (tier === 'tier2_hosted') {
    if (storageForm.backend === 'local' || storageForm.backend === 'external_db') {
      storageForm.backend = 'homelab_peer';
    }
  } else {
    storageForm.backend = 'external_db';
  }
}

watch(
  () => app.storageStatus,
  (st) => {
    if (!st) return;
    storageForm.backend = st.config.backend;
    storageForm.replicated_dir = st.config.replicated_dir ?? '';
    storageForm.git_repo_url = st.config.git_repo_url ?? '';
    storageForm.git_branch = st.config.git_branch || 'main';
    storageForm.git_integration_id = st.config.git_integration_id ?? '';
    storageForm.peer_endpoint = st.config.peer_endpoint ?? '';
    storageForm.external_db_label = st.config.external_db_label ?? '';
    storageForm.google_drive_email = st.config.google_drive_email ?? '';
    storageForm.include_e2ee_vault = Boolean(st.config.include_e2ee_vault);
    storageForm.org_id = st.config.org_id ?? '';
    storageForm.auto_sync_enabled = st.config.auto_sync_enabled;
    void app.refreshTierCapabilities();
  },
  { immediate: true }
);

async function saveAndMigrateStorage() {
  storageBusy.value = true;
  storageFeedback.value = null;
  try {
    const res = await app.migrateStorage({
      backend: storageForm.backend,
      sync_tier: selectedSyncTier.value,
      replicated_dir: storageForm.replicated_dir.trim() || null,
      git_repo_url: storageForm.git_repo_url.trim() || null,
      git_branch: storageForm.git_branch.trim() || 'main',
      git_integration_id: storageForm.git_integration_id || null,
      peer_endpoint: storageForm.peer_endpoint.trim() || null,
      peer_auth_token: storageForm.peer_auth_token.trim() || null,
      external_db_label: storageForm.external_db_label.trim() || null,
      external_db_uri: storageForm.external_db_uri.trim() || null,
      google_drive_email: storageForm.google_drive_email.trim() || null,
      google_drive_access_token: storageForm.google_drive_access_token.trim() || null,
      include_e2ee_vault:
        storageForm.backend === 'local' ? false : storageForm.include_e2ee_vault,
      org_id: storageForm.org_id.trim() || null,
      auto_sync_enabled: storageForm.auto_sync_enabled,
      sync_now: true,
    });
    storageForm.external_db_uri = '';
    storageForm.google_drive_access_token = '';
    storageForm.peer_auth_token = '';
    storageFeedback.value = res.message || 'Storage saved.';
  } catch (err) {
    storageFeedback.value = `Error: ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    storageBusy.value = false;
  }
}

async function triggerStorageSyncNow() {
  storageBusy.value = true;
  storageFeedback.value = null;
  try {
    const res = await app.syncStorageNow();
    storageFeedback.value = res.message || 'Synced.';
  } catch (err) {
    storageFeedback.value = `Error: ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    storageBusy.value = false;
  }
}

async function triggerStorageRestore() {
  storageBusy.value = true;
  storageFeedback.value = null;
  try {
    const res = await app.restoreStorage();
    storageFeedback.value = `Restored ${res.restored_projects} projects, ${res.restored_tasks} tasks, ${res.restored_infras} machines.`;
  } catch (err) {
    storageFeedback.value = `Error: ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    storageBusy.value = false;
  }
}

const showOnboardingModal = ref(false);
const accountBusy = ref(false);
const copiedSyncUri = ref(false);
const confirmUnlinkAccountId = ref<string | null>(null);
let confirmUnlinkTimer: ReturnType<typeof setTimeout> | null = null;

async function handleUnlinkAccount(id: string) {
  if (confirmUnlinkAccountId.value !== id) {
    confirmUnlinkAccountId.value = id;
    if (confirmUnlinkTimer) clearTimeout(confirmUnlinkTimer);
    confirmUnlinkTimer = setTimeout(() => {
      if (confirmUnlinkAccountId.value === id) confirmUnlinkAccountId.value = null;
    }, 3500);
    return;
  }
  confirmUnlinkAccountId.value = null;
  accountBusy.value = true;
  try {
    await app.unlinkAccount(id);
    await app.refreshStorageStatus();
  } finally {
    accountBusy.value = false;
  }
}

async function startOAuthLinkFromSetup(provider: SyncIdentityProvider) {
  if (accountBusy.value) return;
  accountBusy.value = true;
  try {
    // On desktop Tauri, when signing into a remote OIDC daemon (or when the current session is
    // expired/401), use the native loopback PKCE broker flow directly so we never hit a 401
    // chicken-and-egg error calling `/api/v1/account/oauth/start` on the remote daemon!
    if (
      inTauri &&
      (provider === 'google' || provider === 'github' || provider === 'gitlab') &&
      (app.syncAuthExpired || !isLocalhostUrl(settings.serverUrl))
    ) {
      const result = await app.signInWithBroker(provider);
      if (result.ok) {
        authTokenInput.value = settings.authToken;
        return;
      }
      app.addToast('danger', 'OAuth sign-in failed', result.error || 'Could not complete sign-in');
      return;
    }

    const res = await app.startOAuthLink({
      provider,
      open_host_browser: !isAndroid,
    });
    if (res.oauth_ready && res.auth_url) {
      if (isAndroid || !res.browser_opened) {
        openAuthBrowser(res.auth_url);
      }
      app.addToast('info', `Finish ${provider} sign-in in your browser`);
    } else {
      showOnboardingModal.value = true;
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (
      inTauri &&
      (provider === 'google' || provider === 'github' || provider === 'gitlab') &&
      /401|missing Authorization|unauthorized/i.test(msg)
    ) {
      const result = await app.signInWithBroker(provider);
      if (result.ok) {
        authTokenInput.value = settings.authToken;
        return;
      }
      app.addToast('danger', 'OAuth sign-in failed', result.error || msg);
      return;
    }
    app.addToast('danger', 'OAuth sign-in failed', msg);
  } finally {
    accountBusy.value = false;
  }
}

async function copyAndroidSyncUri() {
  const uri = app.accountProfileRes?.android_sync_uri;
  if (!uri) return;
  try {
    await navigator.clipboard.writeText(uri);
    copiedSyncUri.value = true;
    setTimeout(() => {
      copiedSyncUri.value = false;
    }, 1800);
  } catch {
    app.addToast('info', 'Copy link manually', uri);
  }
}

// Advanced Step 5 toggles
const showSyncAdvanced = ref(false);
const syncVerifyResult = ref<string | null>(null);
const verifyingSync = ref(false);
const e2eePassphrase = ref('');
const e2eeWriteToPortable = ref(true);
const e2eeBusy = ref(false);
const e2eeFeedback = ref<string | null>(null);

async function runSyncVerification() {
  verifyingSync.value = true;
  syncVerifyResult.value = null;
  const ok = await app.syncNow();
  syncVerifyResult.value = ok ? `OK · cursor #${app.lastSeenSeq}` : 'Daemon unreachable';
  verifyingSync.value = false;
}

async function runExportE2eeVault() {
  if (!e2eePassphrase.value || e2eePassphrase.value.length < 8) {
    app.addToast('warning', 'Passphrase must be at least 8 characters');
    return;
  }
  e2eeBusy.value = true;
  e2eeFeedback.value = null;
  try {
    const res = await app.exportE2eeVault(e2eePassphrase.value, e2eeWriteToPortable.value);
    e2eeFeedback.value = res.message || `Encrypted ${res.encrypted_entries} secret(s).`;
    e2eePassphrase.value = '';
  } catch (err) {
    e2eeFeedback.value = `Error: ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    e2eeBusy.value = false;
  }
}

async function runImportE2eeVault() {
  if (!e2eePassphrase.value) {
    app.addToast('warning', 'Enter your passphrase');
    return;
  }
  e2eeBusy.value = true;
  e2eeFeedback.value = null;
  try {
    const res = await app.importE2eeVault(e2eePassphrase.value);
    e2eeFeedback.value = res.message || `Restored ${res.restored_entries} secret(s).`;
    e2eePassphrase.value = '';
  } catch (err) {
    e2eeFeedback.value = `Error: ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    e2eeBusy.value = false;
  }
}

// Default Secret Vault & 1-Click Migration (Step 5: Account & Sync)
const vaultForm = reactive({
  default_secret_vault: 'bitwarden',
  default_vault_target: '',
  force_resync: false,
});
const vaultBusy = ref(false);
const vaultMigrating = ref(false);
const vaultFeedback = ref<string | null>(null);
const vaultBwsProjects = ref<Array<{ id: string; name: string; read: boolean; write: boolean }>>([]);

const vaultSummary = computed(() => app.defaultSecretVault?.summary ?? null);

function vaultDisplayName(v: string): string {
  switch (v) {
    case 'bitwarden':
      return 'Bitwarden';
    case 'one_password':
      return '1Password';
    case 'hashicorp_vault':
      return 'HashiCorp Vault';
    case 'infisical':
      return 'Infisical';
    default:
      return 'Local Host';
  }
}

async function loadVaultSetupState() {
  const res = await app.refreshDefaultSecretVault();
  if (res) {
    vaultForm.default_secret_vault = res.default_secret_vault || 'local_host';
    vaultForm.default_vault_target = res.default_vault_target ?? '';
    if (res.bitwarden_connected && res.bitwarden_mode === 'secrets_manager') {
      try {
        const proj = await app.listBitwardenSmProjects();
        vaultBwsProjects.value = proj.projects ?? [];
        if (!vaultForm.default_vault_target && vaultBwsProjects.value.length > 0) {
          const writable =
            vaultBwsProjects.value.find((p) => p.write) ?? vaultBwsProjects.value[0];
          vaultForm.default_vault_target = writable.id;
        }
      } catch {
        vaultBwsProjects.value = [];
      }
    }
  }
}

async function saveDefaultVaultPreference() {
  if (vaultBusy.value) return;
  vaultBusy.value = true;
  vaultFeedback.value = null;
  try {
    const res = await app.setDefaultSecretVault(
      vaultForm.default_secret_vault,
      vaultForm.default_vault_target.trim() || null
    );
    vaultFeedback.value = `Default secret vault set to ${vaultDisplayName(res.default_secret_vault)} (synced across devices).`;
    app.addToast('success', 'Default vault saved', vaultDisplayName(res.default_secret_vault));
  } catch (err) {
    vaultFeedback.value = `Error: ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    vaultBusy.value = false;
  }
}

async function runMigrateAllSecretsToVault() {
  if (vaultMigrating.value) return;
  vaultMigrating.value = true;
  vaultFeedback.value = null;
  try {
    const res = await app.migrateIntegrationsToVault({
      target_vault: vaultForm.default_secret_vault,
      target_project_id: vaultForm.default_vault_target.trim() || null,
      force_resync: vaultForm.force_resync,
      include_project_secrets: true,
    });
    const intCount = res.migrated_integrations.length;
    const secCount = res.migrated_project_secrets.length;
    const alreadyCount = res.already_in_vault.length;
    const errCount = res.errors.length;
    const parts: string[] = [];
    if (intCount > 0) parts.push(`${intCount} integration(s) migrated`);
    if (secCount > 0) parts.push(`${secCount} project secret(s) migrated`);
    if (alreadyCount > 0) parts.push(`${alreadyCount} already in ${vaultDisplayName(res.target_vault)}`);
    if (res.skipped_oauth.length > 0) {
      parts.push(`${res.skipped_oauth.length} OAuth CLI session(s) kept isolated`);
    }
    if (errCount > 0) {
      parts.push(`${errCount} error(s): ${res.errors.map((e) => `${e.name}: ${e.error}`).join('; ')}`);
    }
    vaultFeedback.value =
      parts.length > 0
        ? `${parts.join(' · ')}. Secret pointers synced (zero plaintext on disk).`
        : `All static secrets are already stored in ${vaultDisplayName(res.target_vault)}.`;
    app.addToast(
      errCount > 0 ? 'warning' : 'success',
      `Vault migration ${errCount > 0 ? 'completed with warnings' : 'complete'}`,
      vaultFeedback.value
    );
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    vaultFeedback.value = `Error: ${msg}`;
    app.addToast('danger', 'Migration failed', msg);
  } finally {
    vaultMigrating.value = false;
  }
}

function finishWizard() {
  settings.setupComplete = true;
  router.push('/');
}

function applySyncQueryParam(raw: unknown) {
  const val = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  if (val === 'local') {
    step.value = 5;
    selectSyncTier('tier1_local');
  } else if (val === 'remote') {
    step.value = 5;
    selectSyncTier('tier2_hosted');
  } else if (val === 'teams') {
    step.value = 5;
    selectSyncTier('tier3_enterprise');
  }
}

watch(
  () => route.query.sync,
  (val) => {
    applySyncQueryParam(val);
  }
);

onMounted(() => {
  void refreshSupervisor();
  void app.refreshStorageStatus();
  void app.refreshAccountProfile();
  void loadVaultSetupState();
  if (route.query.sync) {
    applySyncQueryParam(route.query.sync);
  }
});
</script>

<template>
  <div class="wizard-wrap">
    <header class="ae-page-header">
      <div>
        <h1 class="ae-page-title">Setup</h1>
        <p class="ae-page-subtitle">
          <template v-if="remainingTodoCount === 0">All core items are ready.</template>
          <template v-else>
            {{ remainingTodoCount }} item{{ remainingTodoCount === 1 ? '' : 's' }} left to configure.
          </template>
        </p>
      </div>
      <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="finishWizard">
        Done →
      </button>
    </header>

    <!-- Status Step Rail: green check = ready, amber dot = needs setup -->
    <nav class="step-rail" aria-label="Setup sections">
      <button
        v-for="s in steps"
        :key="s.id"
        type="button"
        class="step-chip"
        :class="{
          'step-chip--active': step === s.id,
          'step-chip--done': s.status === 'done',
          'step-chip--todo': s.status === 'todo',
        }"
        @click="step = s.id"
      >
        <span class="step-badge mono">
          <template v-if="s.status === 'done'">✓</template>
          <template v-else-if="s.status === 'todo'">•</template>
          <template v-else>{{ s.id }}</template>
        </span>
        <span>{{ s.label }}</span>
      </button>
    </nav>

    <Transition name="ae-page" mode="out-in">
      <!-- 1. Daemon -->
      <section v-if="step === 1" key="step-1" class="ae-card wizard-card">
        <div class="card-head">
          <div>
            <h2 class="wizard-h2">Daemon</h2>
            <p class="muted wizard-desc mono">{{ settings.serverUrl }}</p>
          </div>
          <span class="ae-pill" :class="daemonReady ? 'ae-pill--emerald' : 'ae-pill--amber'">
            {{ daemonReady ? 'Connected' : 'Disconnected' }}
          </span>
        </div>

        <div class="ae-grid-2">
          <div class="ae-field">
            <label class="ae-label">Daemon URL</label>
            <input
              v-model="daemonUrlInput"
              type="url"
              class="ae-input mono"
              placeholder="http://127.0.0.1:8420"
            />
          </div>
          <div class="ae-field">
            <label class="ae-label">Auth Token (optional)</label>
            <input
              v-model="authTokenInput"
              type="password"
              class="ae-input mono"
              placeholder="Bearer token"
            />
          </div>
        </div>

        <div class="inline-row">
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            :disabled="testingHealth"
            @click="testDaemonConnection"
          >
            {{ testingHealth ? 'Testing…' : 'Test Connection' }}
          </button>
          <button
            v-if="inTauri"
            type="button"
            class="ae-btn ae-btn--sm"
            :class="app.syncAuthExpired ? 'ae-btn--primary' : ''"
            :disabled="accountBusy"
            @click="startOAuthLinkFromSetup('google')"
          >
            {{ accountBusy ? 'Waiting for browser…' : 'Sign in with Google' }}
          </button>
          <button
            v-if="daemonReady || (inTauri && supervisorStatus?.supported)"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="restartingDaemon"
            @click="handleRestartDaemon"
          >
            {{ restartingDaemon ? 'Restarting…' : 'Restart Daemon' }}
          </button>
          <span
            v-if="healthResult"
            class="mono"
            style="font-size: 12px"
            :style="{ color: healthResult.ok ? 'var(--ae-emerald)' : 'var(--ae-danger)' }"
          >
            {{ healthResult.detail }} ({{ healthResult.latencyMs }}ms)
          </span>
          <button
            v-if="inTauri && supervisorStatus?.supported"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            style="margin-left: auto"
            @click="showDaemonAdvanced = !showDaemonAdvanced"
          >
            {{ showDaemonAdvanced ? 'Hide local supervisor' : 'Local supervisor ▾' }}
          </button>
        </div>

        <!-- Collapsed Local Supervisor -->
        <div
          v-if="inTauri && supervisorStatus?.supported && showDaemonAdvanced"
          class="subform-box stack-sm"
        >
          <div class="ae-grid-2">
            <div class="ae-field">
              <label class="ae-label">Runtime</label>
              <select v-model="supervisorBackend" class="ae-select" @change="saveSupervisorSettings">
                <option
                  v-if="supervisorStatus.os === 'windows'"
                  value="wsl2"
                  :disabled="supervisorStatus.available_wsl_distros.length === 0"
                >
                  {{
                    supervisorStatus.available_wsl_distros.length > 0
                      ? 'WSL2'
                      : 'WSL2 (WSL not enabled)'
                  }}
                </option>
                <option value="native">Native OS</option>
              </select>
            </div>
            <div v-if="supervisorBackend === 'wsl2'" class="ae-field">
              <label class="ae-label">WSL Distro</label>
              <select
                v-if="supervisorStatus.available_wsl_distros.length > 0"
                v-model="supervisorWslDistro"
                class="ae-select mono"
                @change="saveSupervisorSettings"
              >
                <option value="">Default</option>
                <option v-for="d in supervisorStatus.available_wsl_distros" :key="d" :value="d">
                  {{ d }}
                </option>
              </select>
              <input
                v-else
                v-model="supervisorWslDistro"
                type="text"
                class="ae-input mono"
                placeholder="Default"
                @blur="saveSupervisorSettings"
              />
            </div>
          </div>

          <div class="inline-row">
            <label class="check-inline">
              <input v-model="supervisorAutoStart" type="checkbox" @change="saveSupervisorSettings" />
              Auto-start
            </label>
            <label class="check-inline">
              <input v-model="supervisorAutoUpdate" type="checkbox" @change="saveSupervisorSettings" />
              Auto-update
            </label>
            <label
              v-if="supervisorStatus.host_mode_supported"
              class="check-inline"
              title="Keep MetroDeck Core running after you quit the app, and start it when you log in, so this computer stays reachable."
            >
              <input
                v-model="supervisorHostMode"
                type="checkbox"
                :disabled="supervisorBusy"
                @change="toggleHostMode"
              />
              Host mode (keep Core running after quit)
            </label>
          </div>

          <div class="inline-row">
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="supervisorBusy"
              @click="runSupervisorAction('start')"
            >
              Start
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="supervisorBusy"
              @click="runSupervisorAction('restart')"
            >
              Restart
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="supervisorBusy"
              @click="runSupervisorAction('update')"
            >
              Check Update
            </button>
          </div>
        </div>

        <div class="wizard-nav">
          <span />
          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="step = 2">
            Next: Providers →
          </button>
        </div>
      </section>

      <!-- 2. AI & Git Providers -->
      <section v-else-if="step === 2" key="step-2" class="ae-card wizard-card">
        <div class="card-head">
          <div>
            <h2 class="wizard-h2">AI &amp; Git Providers</h2>
            <p class="muted wizard-desc">
              {{ app.connectedIntegrations.length }} of {{ app.integrations.length }} connected.
            </p>
          </div>
          <RouterLink to="/integrations" class="ae-btn ae-btn--primary ae-btn--sm">
            Configure Logins →
          </RouterLink>
        </div>

        <div class="compact-list">
          <div v-for="intg in app.integrations" :key="intg.id" class="compact-row">
            <div class="compact-row__main">
              <strong>{{ intg.name }}</strong>
              <span v-if="intg.account_label" class="muted mono" style="font-size: 11.5px">
                {{ intg.account_label }}
              </span>
            </div>
            <span
              class="ae-pill"
              :class="intg.status === 'connected' ? 'ae-pill--emerald' : ''"
            >
              {{ intg.status === 'connected' ? 'Connected' : 'Not set' }}
            </span>
          </div>
          <div v-if="app.integrations.length === 0" class="muted" style="font-size: 12.5px">
            No providers loaded yet.
          </div>
        </div>

        <div class="hint-line">
          Security baseline active: default-deny tool policy · isolated host credentials.
        </div>

        <div class="wizard-nav">
          <button type="button" class="ae-btn ae-btn--sm" @click="step = 1">← Back</button>
          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="step = 3">
            Next: Hosting →
          </button>
        </div>
      </section>

      <!-- 3. Hosting / Infra -->
      <section v-else-if="step === 3" key="step-3" class="ae-card wizard-card">
        <div class="card-head">
          <div>
            <h2 class="wizard-h2">Hosting</h2>
            <p class="muted wizard-desc">
              {{ app.managedInfras.length }} Machine{{ app.managedInfras.length === 1 ? '' : 's' }} configured.
            </p>
          </div>
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @click="router.push('/infra')"
          >
            Open Machines →
          </button>
        </div>

        <div class="compact-list">
          <div v-for="inf in app.managedInfras" :key="inf.id" class="compact-row">
            <div class="compact-row__main">
              <strong>{{ inf.name }}</strong>
              <span class="muted mono" style="font-size: 11.5px">{{ inf.mode }}</span>
            </div>
            <span
              class="ae-pill"
              :class="inf.health === 'healthy' ? 'ae-pill--emerald' : 'ae-pill--amber'"
            >
              {{ inf.health }}
            </span>
          </div>
          <div v-if="app.managedInfras.length === 0" class="muted" style="font-size: 12.5px">
            Local execution is ready automatically. Add remote servers in Machines anytime.
          </div>
        </div>

        <div>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="showLegacyHost = !showLegacyHost"
          >
            {{ showLegacyHost ? 'Hide legacy lock-ai host' : 'Advanced: legacy lock-ai host ▾' }}
          </button>
        </div>

        <div v-if="showLegacyHost" class="subform-box stack-sm">
          <div class="ae-segmented">
            <button
              v-for="p in (['local', 'docker', 'proxmox', 'ssh'] as HostProviderKind[])"
              :key="p"
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': hostForm.provider === p }"
              @click="selectProvider(p)"
            >
              {{ p }}
            </button>
          </div>

          <div class="ae-grid-2">
            <div class="ae-field">
              <label class="ae-label">Host ID</label>
              <input v-model="hostForm.id" type="text" class="ae-input mono" />
            </div>
            <div class="ae-field">
              <label class="ae-label">lock-ai URL</label>
              <input v-model="hostForm.lockai_endpoint" type="url" class="ae-input mono" />
            </div>
          </div>

          <div v-if="hostForm.provider === 'proxmox'" class="ae-grid-2">
            <div class="ae-field">
              <label class="ae-label">Proxmox API</label>
              <input v-model="hostForm.pve_endpoint" type="url" class="ae-input mono" />
            </div>
            <div class="ae-field">
              <label class="ae-label">PVE Node / Template</label>
              <input v-model="hostForm.pve_node" type="text" class="ae-input mono" />
            </div>
          </div>
          <div v-else-if="hostForm.provider === 'docker'" class="ae-field">
            <label class="ae-label">Image</label>
            <input v-model="hostForm.docker_image" type="text" class="ae-input mono" />
          </div>
          <div v-else-if="hostForm.provider === 'ssh'" class="ae-field">
            <label class="ae-label">SSH Target</label>
            <input v-model="hostForm.ssh_target" type="text" class="ae-input mono" />
          </div>

          <div class="inline-row">
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="savingHost"
              @click="saveAndVerifyHost"
            >
              {{ savingHost ? 'Saving…' : 'Save Host' }}
            </button>
            <span v-if="hostError" style="font-size: 12px; color: var(--ae-danger)">{{ hostError }}</span>
            <span v-else-if="hostCheckStatus" class="mono muted" style="font-size: 12px">
              {{ hostCheckStatus.lockai_healthy ? 'Healthy' : 'Saved (offline)' }}
            </span>
          </div>
        </div>

        <div class="wizard-nav">
          <button type="button" class="ae-btn ae-btn--sm" @click="step = 2">← Back</button>
          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="step = 4">
            Next: Tools →
          </button>
        </div>
      </section>

      <!-- 4. Optional Built-in Tools -->
      <section v-else-if="step === 4" key="step-4" class="ae-card wizard-card">
        <div class="card-head">
          <div>
            <h2 class="wizard-h2">Optional Tools</h2>
            <p class="muted wizard-desc">Skip if you don't need these yet.</p>
          </div>
        </div>

        <div class="compact-list">
          <div class="compact-row">
            <div class="compact-row__main">
              <strong>Voice STT</strong>
              <span class="muted" style="font-size: 12px">Transcribe voice prompts</span>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :class="hasSttTool ? 'ae-btn--ghost' : 'ae-btn--primary'"
              :disabled="busyTool === 'stt'"
              @click="enableSttTool"
            >
              {{ busyTool === 'stt' ? 'Enabling…' : hasSttTool ? 'Enabled ✓' : 'Enable' }}
            </button>
          </div>

          <div class="compact-row">
            <div class="compact-row__main">
              <strong>2-Phase Invoicing</strong>
              <span class="muted" style="font-size: 12px">Draft + phone approval</span>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :class="hasInvoiceTool ? 'ae-btn--ghost' : 'ae-btn--primary'"
              :disabled="busyTool === 'invoice'"
              @click="enableInvoiceWorkflow"
            >
              {{ busyTool === 'invoice' ? 'Enabling…' : hasInvoiceTool ? 'Enabled ✓' : 'Enable' }}
            </button>
          </div>
        </div>

        <div class="wizard-nav">
          <button type="button" class="ae-btn ae-btn--sm" @click="step = 3">← Back</button>
          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="step = 5">
            Next: Account &amp; Sync →
          </button>
        </div>
      </section>

      <!-- 5. Account & Sync -->
      <section v-else key="step-5" class="ae-card wizard-card">
        <div class="card-head">
          <div>
            <h2 class="wizard-h2">Account &amp; Sync</h2>
            <p class="muted wizard-desc">
              {{ app.accountProfile?.primary_email || 'Local only' }}
            </p>
          </div>
          <button
            v-if="(app.accountProfile?.linked_accounts.length ?? 0) > 0"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="accountBusy"
            @click="app.signOutAccount().then(() => app.refreshStorageStatus())"
          >
            Sign Out
          </button>
        </div>

        <!-- Linked accounts -->
        <div class="compact-list">
          <div
            v-for="acct in app.accountProfile?.linked_accounts ?? []"
            :key="acct.id"
            class="compact-row"
          >
            <div class="compact-row__main">
              <span class="ae-pill ae-pill--emerald mono">{{ acct.provider }}</span>
              <strong>{{ acct.display_name }}</strong>
              <span v-if="acct.email" class="muted mono" style="font-size: 11.5px">{{ acct.email }}</span>
            </div>
            <div class="inline-row">
              <button
                v-if="!acct.is_primary"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="accountBusy"
                @click="app.setPrimaryAccount(acct.id)"
              >
                Primary
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :class="confirmUnlinkAccountId === acct.id ? 'ae-btn--danger' : 'ae-btn--ghost'"
                :disabled="accountBusy"
                @click="handleUnlinkAccount(acct.id)"
              >
                {{ confirmUnlinkAccountId === acct.id ? 'Confirm?' : 'Unlink' }}
              </button>
            </div>
          </div>

          <div class="inline-row" style="padding-top: 2px">
            <span class="muted" style="font-size: 12px">Add account:</span>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="accountBusy"
              @click="startOAuthLinkFromSetup('google')"
            >
              Google
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="accountBusy"
              @click="startOAuthLinkFromSetup('github')"
            >
              GitHub
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="accountBusy"
              @click="startOAuthLinkFromSetup('gitlab')"
            >
              GitLab
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="accountBusy"
              @click="startOAuthLinkFromSetup('oidc')"
            >
              OIDC
            </button>
          </div>
        </div>

        <!-- Flat Data & Vault Sync Selector (aligned with landing page: Local · Remote · Teams) -->
        <div class="subform-box stack-sm">
          <div class="card-head">
            <strong style="font-size: 13px">Data &amp; Vault Sync</strong>
            <span class="ae-pill" :class="selectedSyncTier === 'tier1_local' ? 'ae-pill--slate' : selectedSyncTier === 'tier2_hosted' ? 'ae-pill--cyan' : 'ae-pill--accent'">
              {{
                selectedSyncTier === 'tier1_local'
                  ? 'Local · Your Computer'
                  : selectedSyncTier === 'tier2_hosted'
                    ? 'Remote · Workstations & Mobile'
                    : 'Teams · Coming Soon'
              }}
            </span>
          </div>

          <div class="ae-segmented">
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': selectedSyncTier === 'tier1_local' }"
              @click="selectSyncTier('tier1_local')"
            >
              Local
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': selectedSyncTier === 'tier2_hosted' }"
              @click="selectSyncTier('tier2_hosted')"
            >
              Remote
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': selectedSyncTier === 'tier3_enterprise' }"
              @click="selectSyncTier('tier3_enterprise')"
            >
              Teams
            </button>
          </div>

          <!-- Local explanation -->
          <div v-if="selectedSyncTier === 'tier1_local'" class="muted" style="font-size: 12px; line-height: 1.45">
            Your Computer (and attached Machines). State and secrets remain strictly on this host with zero external sync.
          </div>

          <!-- Tier 2: Hosted / Synced Backend Picker -->
          <template v-else-if="selectedSyncTier === 'tier2_hosted'">
            <div class="ae-segmented">
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': storageForm.backend === 'homelab_peer' }"
                @click="storageForm.backend = 'homelab_peer'"
              >
                Homelab Peer
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': storageForm.backend === 'replicated_dir' }"
                @click="storageForm.backend = 'replicated_dir'"
              >
                NAS / Folder
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': storageForm.backend === 'google_drive' }"
                @click="storageForm.backend = 'google_drive'"
              >
                Google Drive
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': storageForm.backend === 'private_git' }"
                @click="storageForm.backend = 'private_git'"
              >
                Private Git
              </button>
            </div>

            <div v-if="storageForm.backend === 'homelab_peer'" class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Homelab Peer URL (LAN / Tailscale / NetBird)</label>
                <input
                  v-model="storageForm.peer_endpoint"
                  type="url"
                  class="ae-input mono"
                  placeholder="http://homelab.netbird.cloud:8420"
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Peer Pairing Token (Optional, Vault only)</label>
                <input
                  v-model="storageForm.peer_auth_token"
                  type="password"
                  class="ae-input mono"
                  placeholder="Optional bearer token (OIDC used if blank)"
                  autocomplete="off"
                />
              </div>
            </div>

            <div v-else-if="storageForm.backend === 'google_drive'" class="ae-field">
              <label class="ae-label">Google Account</label>
              <input
                v-model="storageForm.google_drive_email"
                type="email"
                class="ae-input"
                placeholder="Auto-filled from Google Sign-In"
              />
            </div>

            <div v-else-if="storageForm.backend === 'replicated_dir'" class="ae-field">
              <label class="ae-label">Replicated Folder Path (Syncthing / NFS / SMB)</label>
              <input
                v-model="storageForm.replicated_dir"
                type="text"
                class="ae-input mono"
                placeholder="/mnt/nas/metrodeck"
              />
            </div>

            <div v-else-if="storageForm.backend === 'private_git'" class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Repo URL</label>
                <input
                  v-model="storageForm.git_repo_url"
                  type="text"
                  class="ae-input mono"
                  placeholder="git@github.com:you/metrodeck-state.git"
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Branch</label>
                <input v-model="storageForm.git_branch" type="text" class="ae-input mono" placeholder="main" />
              </div>
            </div>

            <label class="check-inline" style="font-size: 12px">
              <input v-model="storageForm.include_e2ee_vault" type="checkbox" />
              <span>
                Sync E2EE Vault envelopes (Argon2id + ChaCha20-Poly1305) for Mobile &amp; multi-device access
              </span>
            </label>
            <div
              v-if="storageForm.include_e2ee_vault && storageForm.backend === 'private_git'"
              class="muted"
              style="font-size: 11.5px; color: var(--ae-amber-fg)"
            >
              Note: Encrypted blobs committed to Git remain in repository history. Use a strong passphrase or prefer Homelab Peer / NAS / BYO Vaults.
            </div>
          </template>

          <!-- Tier 3: Enterprise / Scale Plugin Seam -->
          <template v-else>
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Enterprise Database / Cluster Label</label>
                <input v-model="storageForm.external_db_label" type="text" class="ae-input" placeholder="HA Postgres" />
              </div>
              <div class="ae-field">
                <label class="ae-label">Connection URI (Vault only)</label>
                <input
                  v-model="storageForm.external_db_uri"
                  type="password"
                  class="ae-input mono"
                  placeholder="postgres://..."
                />
              </div>
            </div>
            <div class="ae-field">
              <label class="ae-label">Organization / Tenant Scope (Optional)</label>
              <input
                v-model="storageForm.org_id"
                type="text"
                class="ae-input mono"
                placeholder="org_acme (leave blank for single-tenant)"
              />
            </div>
            <div class="muted" style="font-size: 11.5px">
              <template v-if="app.tierCapabilities?.enterprise_plugins?.length">
                Loaded Enterprise Plugins:
                <span class="mono">{{ app.tierCapabilities.enterprise_plugins.map((p) => `${p.name} v${p.version}`).join(', ') }}</span>
              </template>
              <template v-else>
                Enterprise plugin seam active — attach <code class="mono">metrodeck-enterprise</code> to enable KMS/HSM keys, Org RBAC, SAML/SCIM, S3/Postgres HA sync, and SIEM audit streaming.
              </template>
            </div>
          </template>

          <div class="inline-row" style="justify-content: space-between">
            <label class="check-inline">
              <input v-model="storageForm.auto_sync_enabled" type="checkbox" />
              Auto-sync
            </label>
            <div class="inline-row">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="storageBusy"
                @click="saveAndMigrateStorage"
              >
                {{ storageBusy ? 'Saving…' : 'Save' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="storageBusy"
                @click="triggerStorageSyncNow"
              >
                Sync Now
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="storageBusy"
                @click="triggerStorageRestore"
              >
                Restore
              </button>
            </div>
          </div>

          <div
            v-if="storageFeedback || app.storageStatus?.config.last_sync_status"
            class="muted mono"
            style="font-size: 11.5px; word-break: break-word"
          >
            {{ storageFeedback || app.storageStatus?.config.last_sync_status }}
          </div>
        </div>

        <!-- Default Secret Vault & 1-Click Migration -->
        <div class="subform-box stack-sm">
          <div class="card-head">
            <strong style="font-size: 13px">Default Secret Vault</strong>
            <span
              v-if="vaultForm.default_secret_vault === 'bitwarden' && app.defaultSecretVault?.bitwarden_connected"
              class="ae-pill ae-pill--emerald"
            >
              Bitwarden Connected · Zero-disk
            </span>
            <span v-else class="muted" style="font-size: 11.5px">
              Integrations auto-save &amp; sync pointers here
            </span>
          </div>

          <div class="ae-segmented">
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': vaultForm.default_secret_vault === 'bitwarden' }"
              @click="vaultForm.default_secret_vault = 'bitwarden'"
            >
              Bitwarden ★
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': vaultForm.default_secret_vault === 'one_password' }"
              @click="vaultForm.default_secret_vault = 'one_password'"
            >
              1Password
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': vaultForm.default_secret_vault === 'hashicorp_vault' }"
              @click="vaultForm.default_secret_vault = 'hashicorp_vault'"
            >
              Vault
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': vaultForm.default_secret_vault === 'local_host' }"
              @click="vaultForm.default_secret_vault = 'local_host'"
            >
              Local Host
            </button>
          </div>

          <div
            v-if="vaultForm.default_secret_vault === 'bitwarden' && !app.defaultSecretVault?.bitwarden_connected"
            class="inline-row"
            style="justify-content: space-between; font-size: 12px"
          >
            <span class="muted">
              Connect Bitwarden Secrets Manager once so all devices resolve integration credentials with zero plaintext on disk.
            </span>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              @click="router.push('/integrations')"
            >
              Connect Bitwarden →
            </button>
          </div>

          <div
            v-if="vaultForm.default_secret_vault === 'bitwarden' && vaultBwsProjects.length > 0"
            class="ae-field"
          >
            <label class="ae-label">Default Bitwarden Project</label>
            <select v-model="vaultForm.default_vault_target" class="ae-select">
              <option v-for="p in vaultBwsProjects" :key="p.id" :value="p.id">
                {{ p.name }}{{ p.write ? '' : ' (read-only)' }}
              </option>
            </select>
          </div>

          <div
            v-else-if="vaultForm.default_secret_vault === 'one_password'"
            class="ae-field"
          >
            <label class="ae-label">1Password Vault Name</label>
            <input
              v-model="vaultForm.default_vault_target"
              type="text"
              class="ae-input mono"
              placeholder="Private"
            />
          </div>

          <div v-if="vaultSummary" class="muted" style="font-size: 11.5px; display: flex; flex-wrap: wrap; gap: 8px; align-items: center">
            <span>
              <strong>{{ vaultSummary.in_default_vault }}</strong> in {{ vaultDisplayName(vaultForm.default_secret_vault) }}
            </span>
            <span v-if="vaultSummary.in_local_disk > 0" style="color: var(--ae-amber-fg)">
              · <strong>{{ vaultSummary.in_local_disk }}</strong> integration(s) on local disk
            </span>
            <span v-if="vaultSummary.in_other_vault > 0" style="color: var(--ae-amber-fg)">
              · <strong>{{ vaultSummary.in_other_vault }}</strong> in another vault
            </span>
            <span v-if="vaultSummary.local_project_secrets > 0" style="color: var(--ae-amber-fg)">
              · <strong>{{ vaultSummary.local_project_secrets }}</strong> local project secret(s)
            </span>
            <span v-if="vaultSummary.oauth_cli > 0">
              · {{ vaultSummary.oauth_cli }} CLI OAuth
            </span>
          </div>

          <div class="inline-row" style="justify-content: space-between; flex-wrap: wrap; gap: 8px">
            <label
              v-if="vaultForm.default_secret_vault !== 'local_host'"
              class="check-inline"
              title="Re-push existing external refs into this vault to eliminate split-brain setups"
            >
              <input v-model="vaultForm.force_resync" type="checkbox" />
              Force re-sync existing refs
            </label>
            <span v-else />
            <div class="inline-row">
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="vaultBusy"
                @click="saveDefaultVaultPreference"
              >
                {{ vaultBusy ? 'Saving…' : 'Save Default' }}
              </button>
              <button
                v-if="vaultForm.default_secret_vault !== 'local_host'"
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="
                  vaultMigrating ||
                  (vaultForm.default_secret_vault === 'bitwarden' &&
                    !app.defaultSecretVault?.bitwarden_connected)
                "
                @click="runMigrateAllSecretsToVault"
              >
                {{
                  vaultMigrating
                    ? 'Migrating…'
                    : vaultSummary && vaultSummary.migratable_count > 0
                      ? `Migrate All (${vaultSummary.migratable_count}) to ${vaultDisplayName(vaultForm.default_secret_vault)}`
                      : `Migrate All to ${vaultDisplayName(vaultForm.default_secret_vault)}`
                }}
              </button>
            </div>
          </div>

          <div
            v-if="vaultFeedback"
            class="muted mono"
            style="font-size: 11.5px; word-break: break-word"
          >
            {{ vaultFeedback }}
          </div>
        </div>

        <!-- Collapsed Advanced: E2EE Vault, Android Link, Diagnostics -->
        <div>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="showSyncAdvanced = !showSyncAdvanced"
          >
            {{ showSyncAdvanced ? 'Hide advanced' : 'Advanced: E2EE vault backup & diagnostics ▾' }}
          </button>
        </div>

        <div v-if="showSyncAdvanced" class="subform-box stack-sm">
          <div class="inline-row" style="justify-content: space-between">
            <strong style="font-size: 12.5px">E2EE Vault (Argon2id + ChaCha20-Poly1305)</strong>
            <span v-if="app.e2eeVaultPresent" class="ae-pill ae-pill--emerald">
              {{ app.tierCapabilities?.e2ee_envelope_count ? `${app.tierCapabilities.e2ee_envelope_count} envelopes` : 'Present' }}
            </span>
          </div>
          <div class="ae-field">
            <input
              v-model="e2eePassphrase"
              type="password"
              class="ae-input mono"
              placeholder="Passphrase (min 8 chars)"
            />
          </div>
          <div class="inline-row" style="justify-content: space-between">
            <label class="check-inline">
              <input v-model="e2eeWriteToPortable" type="checkbox" />
              Include in sync folder
            </label>
            <div class="inline-row">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="e2eeBusy"
                @click="runExportE2eeVault"
              >
                Encrypt
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="e2eeBusy"
                @click="runImportE2eeVault"
              >
                Unlock
              </button>
            </div>
          </div>
          <div v-if="e2eeFeedback" class="muted mono" style="font-size: 11.5px">
            {{ e2eeFeedback }}
          </div>

          <div class="sep" />

          <div class="inline-row" style="justify-content: space-between">
            <div class="inline-row">
              <button
                v-if="!isAndroid && app.accountProfileRes?.android_sync_uri"
                type="button"
                class="ae-btn ae-btn--sm"
                @click="copyAndroidSyncUri"
              >
                {{ copiedSyncUri ? 'Copied ✓' : 'Copy Android Link' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="verifyingSync"
                @click="runSyncVerification"
              >
                {{ verifyingSync ? 'Checking…' : 'Verify Sync' }}
              </button>
            </div>
            <span v-if="syncVerifyResult" class="mono muted" style="font-size: 11.5px">
              {{ syncVerifyResult }}
            </span>
          </div>
        </div>

        <AeFirstRunSyncModal
          :open="showOnboardingModal"
          :dismissible="true"
          @close="showOnboardingModal = false"
        />

        <div class="wizard-nav">
          <button type="button" class="ae-btn ae-btn--sm" @click="step = 4">← Back</button>
          <button type="button" class="ae-btn ae-btn--primary" @click="finishWizard">
            Launch Mission Control →
          </button>
        </div>
      </section>
    </Transition>
  </div>
</template>

<style scoped>
.wizard-wrap {
  max-width: 740px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.step-rail {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.step-chip {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 6px 12px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
  transition: border-color 140ms ease, color 140ms ease, background 140ms ease;
}

.step-chip:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}

.step-chip--active {
  background: var(--ae-accent-soft);
  border-color: var(--ae-accent);
  color: var(--ae-text-primary);
}

.step-badge {
  width: 17px;
  height: 17px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  font-size: 11px;
  background: var(--ae-bg-surface-2);
  color: var(--ae-text-muted);
}

.step-chip--done .step-badge {
  background: rgba(52, 211, 153, 0.16);
  color: var(--ae-emerald, #34d399);
}

.step-chip--todo .step-badge {
  background: rgba(251, 191, 36, 0.16);
  color: var(--ae-amber, #fbbf24);
  font-size: 14px;
}

.wizard-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.wizard-h2 {
  margin: 0;
  font-size: 17px;
  font-weight: 600;
}

.wizard-desc {
  margin: 2px 0 0;
  font-size: 12.5px;
}

.stack-sm {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.inline-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.check-inline {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.compact-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.compact-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 9px 12px;
  border-radius: 9px;
  background: rgba(255, 255, 255, 0.025);
  border: 1px solid var(--ae-border-subtle);
  flex-wrap: wrap;
}

.compact-row__main {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 13px;
}

.subform-box {
  padding: 12px;
  border-radius: 10px;
  background: rgba(255, 255, 255, 0.02);
  border: 1px solid var(--ae-border-subtle);
}

.hint-line {
  font-size: 12px;
  color: var(--ae-text-muted);
}

.sep {
  height: 1px;
  background: var(--ae-border-subtle);
}

.wizard-nav {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

@media (max-width: 760px) {
  .step-rail {
    flex-wrap: nowrap;
    overflow-x: auto;
    -webkit-overflow-scrolling: touch;
    scrollbar-width: none;
    padding-bottom: 2px;
  }

  .step-rail::-webkit-scrollbar {
    display: none;
  }

  .step-chip {
    flex-shrink: 0;
    white-space: nowrap;
  }

  .subform-box {
    padding: 10px 0 0;
    border: 0;
    background: transparent;
  }
}
</style>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useCollabStore } from '@/stores/collab';
import { buildCollabWsUrl } from '@/utils/collabReconcile';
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
import AePairPhoneModal from '@/components/AePairPhoneModal.vue';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { loadDeviceSession } from '@/services/driveSync';
import { isEncryptedOrMeshEndpoint, isLocalhostUrl } from '@/services/endpointRace';
import { infraMatchesServerUrl } from '@/utils/endpointFailover';
import {
  normalizeServerUrl,
  resolveAuthTokenForServerSwitch,
  serverOriginOf,
} from '@/utils/serverUrl';
import { shouldAutoManageCoreDaemon } from '@/utils/localCorePolicy';

type ChecklistSectionId = 'daemon' | 'sync' | 'providers' | 'hosting';

const app = useAppStore();
const collab = useCollabStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();

// Live readiness indicators so the user immediately sees what is configured on this machine
const daemonReady = computed(
  () => app.syncState === 'live_sse' || Boolean(app.overview) || Boolean(healthResult.value?.ok)
);
const providersReady = computed(() => app.connectedIntegrations.length > 0);
const hostingReady = computed(() => app.managedInfras.length > 0 || app.hosts.length > 0);
const syncReady = computed(
  () =>
    (app.accountProfile?.linked_accounts.length ?? 0) > 0 ||
    (Boolean(app.storageStatus) && app.storageStatus?.config.backend !== 'local')
);

const coreCompletedCount = computed(
  () => [daemonReady.value, syncReady.value, providersReady.value].filter(Boolean).length
);
const coreTotalCount = 3;
const totalCompletedCount = computed(
  () =>
    [daemonReady.value, syncReady.value, providersReady.value, hostingReady.value].filter(Boolean)
      .length
);
const progressPct = computed(() => Math.round((coreCompletedCount.value / coreTotalCount) * 100));

function resolveSectionFromQuery(): ChecklistSectionId | null {
  const rawSection =
    typeof route.query.section === 'string' ? route.query.section.trim().toLowerCase() : '';
  if (
    rawSection === 'daemon' ||
    rawSection === 'sync' ||
    rawSection === 'providers' ||
    rawSection === 'hosting'
  ) {
    return rawSection;
  }
  const rawStep = Number(route.query.step);
  if (rawStep === 1) return 'daemon';
  if (rawStep === 2) return 'providers';
  if (rawStep === 3) return 'hosting';
  if (rawStep === 5) return 'sync';
  if (typeof route.query.sync === 'string' && route.query.sync.trim()) return 'sync';
  return null;
}

const expandedSections = ref<Set<ChecklistSectionId>>(new Set());

function isExpanded(id: ChecklistSectionId): boolean {
  return expandedSections.value.has(id);
}

function toggleSection(id: ChecklistSectionId) {
  const next = new Set(expandedSections.value);
  if (next.has(id)) {
    next.delete(id);
  } else {
    next.add(id);
  }
  expandedSections.value = next;
}

function openSection(id: ChecklistSectionId) {
  const next = new Set(expandedSections.value);
  next.add(id);
  expandedSections.value = next;
}

function initExpandedSections() {
  const fromQuery = resolveSectionFromQuery();
  if (fromQuery) {
    expandedSections.value = new Set([fromQuery]);
    return;
  }
  // Open the first incomplete core item so first-run setup is immediately actionable,
  // while leaving everything cleanly collapsed as an overview once ready.
  if (!daemonReady.value) {
    expandedSections.value = new Set(['daemon']);
  } else if (!syncReady.value) {
    expandedSections.value = new Set(['sync']);
  } else if (!providersReady.value) {
    expandedSections.value = new Set(['providers']);
  } else {
    expandedSections.value = new Set();
  }
}

watch(
  () => [route.query.step, route.query.section, route.query.sync],
  () => {
    const target = resolveSectionFromQuery();
    if (target) openSection(target);
  }
);

// Concise live summaries shown on each collapsed checklist row
const daemonSummary = computed(() => {
  const url = settings.serverUrl || 'No endpoint configured';
  if (autoManagedCore) {
    const modeLabel =
      isAndroid || app.daemonClientOnly
        ? 'Client-only · Sessions run on remote machines'
        : 'Managed locally';
    if (healthResult.value?.ok) return `${modeLabel} · ${healthResult.value.detail}`;
    return daemonReady.value ? `${modeLabel} · ${url}` : `Starting local core · ${url}`;
  }
  if (healthResult.value?.ok) return `${healthResult.value.detail} · ${url}`;
  return daemonReady.value ? url : `Not connected · ${url}`;
});

const syncBackendLabel = computed(() => {
  const b = app.storageStatus?.config.backend ?? storageForm.backend;
  switch (b) {
    case 'homelab_peer':
      return 'Homelab Peer';
    case 'replicated_dir':
      return 'NAS / Folder';
    case 'google_drive':
      return 'Google Drive';
    case 'private_git':
      return 'Private Git';
    case 'external_db':
      return 'Teams DB';
    default:
      return 'Local only';
  }
});

const syncSummary = computed(() => {
  const email = app.accountProfile?.primary_email;
  const linkedCount = app.accountProfile?.linked_accounts.length ?? 0;
  const vault = app.defaultSecretVault?.bitwarden_connected ? 'Bitwarden' : null;
  const parts: string[] = [];
  if (email) {
    parts.push(email);
  } else if (linkedCount > 0) {
    parts.push(`${linkedCount} account${linkedCount === 1 ? '' : 's'} linked`);
  }
  parts.push(syncBackendLabel.value);
  if (vault) parts.push(vault);
  return parts.join(' · ');
});

const providersSummary = computed(() => {
  const connected = app.connectedIntegrations;
  if (connected.length === 0) {
    return app.integrations.length > 0
      ? `0 of ${app.integrations.length} connected — sign in to Claude, Codex, AGY, or Git`
      : 'Connect AI coding agents and Git accounts';
  }
  const names = connected
    .slice(0, 3)
    .map((i) => i.name)
    .join(', ');
  const extra = connected.length > 3 ? ` +${connected.length - 3}` : '';
  return `${connected.length} connected · ${names}${extra}`;
});

const hostingSummary = computed(() => {
  const n = app.managedInfras.length;
  if (n > 0) {
    const healthy = app.managedInfras.filter((i) => i.health === 'healthy').length;
    return `${n} machine${n === 1 ? '' : 's'} configured (${healthy} healthy)`;
  }
  if (app.hosts.length > 0) {
    return `${app.hosts.length} host${app.hosts.length === 1 ? '' : 's'} configured`;
  }
  return 'Local execution ready · Add remote servers anytime';
});

// Section 1: Core Daemon Connection & Supervisor
const isAndroid = isAndroidNativeApp();
const autoManagedCore = shouldAutoManageCoreDaemon({
  isTauri: isTauriRuntime(),
  isAndroid,
});
const showCustomCoreUrl = ref(!autoManagedCore);
const daemonUrlInput = ref(settings.serverUrl);
const authTokenInput = ref(settings.authToken);
watch(
  () => settings.serverUrl,
  (nextUrl) => {
    daemonUrlInput.value = nextUrl;
  }
);
watch(
  () => settings.authToken,
  (nextToken) => {
    authTokenInput.value = nextToken;
  }
);
const testingHealth = ref(false);
const healthResult = ref<{ ok: boolean; detail: string; latencyMs: number; seq?: number } | null>(
  null
);
const tcpProbe = ref<DaemonProbeResult | null>(null);
const inTauri = isTauriRuntime() && !isAndroid;
const showDaemonAdvanced = ref(false);

const supervisorStatus = ref<DaemonSupervisorStatus | null>(null);
const supervisorBusy = ref(false);
const supervisorBackend = ref<string>('native');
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
      app.addToast(
        'success',
        enable ? 'Host mode on' : 'Host mode off',
        st.last_action ?? undefined
      );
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
      app.addToast(
        st.running ? 'success' : 'warning',
        st.last_action || `Daemon ${op}`,
        st.detail
      );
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
  const previousUrl = settings.serverUrl;
  const previousToken = settings.authToken;
  const nextUrl = normalizeServerUrl(daemonUrlInput.value);

  const targetDev = loadDeviceSession(nextUrl);
  const usableTargetDevToken =
    targetDev && targetDev.accessExpiresAt > Date.now() + 30_000 ? targetDev.accessToken : null;
  const targetTrustedForCloudOidc =
    isEncryptedOrMeshEndpoint(nextUrl) &&
    app.managedInfras.some((inf) => infraMatchesServerUrl(inf, nextUrl));
  const nextToken = resolveAuthTokenForServerSwitch({
    previousUrl,
    nextUrl,
    inputToken: authTokenInput.value,
    currentToken: previousToken,
    targetDeviceAccessToken: usableTargetDevToken,
    fallbackCloudIdToken: app.cloudSession?.idToken ?? null,
    targetTrustedForCloudOidc,
  });

  // Never let a cross-origin serverUrl switch momentarily expose the previous server's token.
  if (serverOriginOf(previousUrl) !== serverOriginOf(nextUrl)) {
    settings.clearAuthToken();
  }
  settings.setServerUrl(nextUrl);
  daemonUrlInput.value = settings.serverUrl;
  if (typeof localStorage !== 'undefined') {
    if (!isLocalhostUrl(settings.serverUrl)) {
      localStorage.setItem('mdt_allow_remote_core_override', '1');
    } else {
      localStorage.removeItem('mdt_allow_remote_core_override');
    }
  }
  settings.authToken = nextToken;
  authTokenInput.value = nextToken;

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

// Section 4: Machines & Hosting (legacy lock-ai host collapsed under Advanced)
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

// Section 2: Account & 3-Tier Data + Vault Sync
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

let setupOAuthPollTimer: ReturnType<typeof setInterval> | null = null;

function stopSetupOAuthPoll() {
  if (setupOAuthPollTimer) {
    clearInterval(setupOAuthPollTimer);
    setupOAuthPollTimer = null;
  }
}

onBeforeUnmount(stopSetupOAuthPoll);

function startSetupOAuthCompletionPoll(provider: SyncIdentityProvider, baselineCount: number) {
  stopSetupOAuthPoll();
  let ticks = 0;
  setupOAuthPollTimer = setInterval(() => {
    if (app.oauthFlow.phase === 'idle' || app.oauthFlow.phase === 'error') {
      stopSetupOAuthPoll();
      return;
    }
    ticks += 1;
    if (ticks > 120) {
      stopSetupOAuthPoll();
      return;
    }
    if (typeof document !== 'undefined' && document.hidden) return;
    void (async () => {
      try {
        await app.refreshAccountProfile();
        const linked = app.accountProfile?.linked_accounts ?? [];
        const hasMatch =
          linked.length > baselineCount || linked.some((a) => a.provider === provider);
        if (hasMatch && app.oauthFlow.phase === 'waiting_browser') {
          stopSetupOAuthPoll();
          app.advanceOAuthFlow(
            'syncing',
            'Syncing your workspace…',
            'Refreshing account and storage configuration.',
            provider
          );
          await app.refreshStorageStatus().catch(() => {});
          app.clearOAuthFlow();
        }
      } catch {
        // ignore transient poll failures
      }
    })();
  }, 1500);
}

async function startOAuthLinkFromSetup(provider: SyncIdentityProvider) {
  if (accountBusy.value) return;
  accountBusy.value = true;
  try {
    // On desktop Tauri, when signing into a remote OIDC daemon (or when the current session is
    // expired/401), use the native loopback PKCE broker flow directly so we never hit a 401
    // chicken-and-egg error calling `/api/v1/account/oauth/start` on the remote daemon.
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

    const baselineCount = app.accountProfile?.linked_accounts?.length ?? 0;
    const res = await app.startOAuthLink({
      provider,
      open_host_browser: !isAndroid,
    });
    if (res.oauth_ready && res.auth_url) {
      app.beginOAuthFlow(provider, res.auth_url);
      if (isAndroid || !res.browser_opened) {
        openAuthBrowser(res.auth_url);
      }
      if (!isAndroid) {
        startSetupOAuthCompletionPoll(provider, baselineCount);
      }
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

// Advanced Sync toggles
const showSyncAdvanced = ref(false);
const showPairQrModal = ref(false);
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

// Default Secret Vault & 1-Click Migration
const vaultForm = reactive({
  default_secret_vault: 'bitwarden',
  default_vault_target: '',
});
const vaultBusy = ref(false);
const vaultMigrating = ref(false);
const vaultFeedback = ref<string | null>(null);
const vaultBwsProjects = ref<Array<{ id: string; name: string; read: boolean; write: boolean }>>([]);
const vaultOpVaults = ref<Array<{ id: string; name: string; items?: number }>>([]);

const vaultSummary = computed(() => app.defaultSecretVault?.summary ?? null);

const selectedVaultConnected = computed(() => {
  const v = vaultForm.default_secret_vault;
  if (v === 'bitwarden') return Boolean(app.defaultSecretVault?.bitwarden_connected);
  if (v === 'one_password') return Boolean(app.defaultSecretVault?.onepassword_connected);
  if (v === 'hashicorp_vault') return Boolean(app.defaultSecretVault?.hashicorp_vault_connected);
  return true;
});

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
    if (res.onepassword_connected) {
      try {
        const opRes = await app.listOnePasswordVaults();
        vaultOpVaults.value = opRes.vaults ?? [];
      } catch {
        vaultOpVaults.value = [];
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
      force_resync: false,
      include_project_secrets: true,
    });
    const intCount = res.migrated_integrations.length;
    const secCount = res.migrated_project_secrets.length;
    const alreadyCount = res.already_in_vault.length;
    const errCount = res.errors.length;
    const parts: string[] = [];
    if (intCount > 0) parts.push(`${intCount} integration(s) migrated`);
    if (secCount > 0) parts.push(`${secCount} project secret(s) migrated`);
    if (alreadyCount > 0) {
      parts.push(`${alreadyCount} already in ${vaultDisplayName(res.target_vault)}`);
    }
    if (res.skipped_oauth.length > 0) {
      parts.push(`${res.skipped_oauth.length} OAuth CLI session(s) kept isolated`);
    }
    if (errCount > 0) {
      parts.push(
        `${errCount} error(s): ${res.errors.map((e) => `${e.name}: ${e.error}`).join('; ')}`
      );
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

function finishSetup() {
  settings.setupComplete = true;
  router.push('/');
}

function applySyncQueryParam(raw: unknown) {
  const val = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  if (val === 'local') {
    openSection('sync');
    selectSyncTier('tier1_local');
  } else if (val === 'remote') {
    openSection('sync');
    selectSyncTier('tier2_hosted');
  } else if (val === 'teams') {
    openSection('sync');
    selectSyncTier('tier3_enterprise');
  }
}

watch(
  () => route.query.sync,
  (val) => {
    applySyncQueryParam(val);
  }
);

// Optional WebSocket Realtime Collaboration state
const collabSaving = ref(false);
const collabFeedback = ref<string | null>(null);
const collabOrgInput = ref('');

const collabStatusPill = computed(() => {
  if (!settings.collabEnabled) return { label: 'Off', cls: '' };
  if (collab.probingAutoPeer) return { label: 'Finding peers…', cls: '' };
  if (collab.connectionState === 'connected') {
    const n = Math.max(1, collab.connectedPeers);
    const via =
      settings.collabEndpointMode === 'auto' && collab.electedHub?.source === 'auto_peer'
        ? ` via ${collab.electedHub.hubLabel}`
        : settings.collabEndpointMode === 'auto' && collab.electedHub?.source === 'elected_self'
          ? ' (hosting hub)'
          : '';
    return {
      label: n > 1 ? `Connected${via} · ${n} devices` : `Connected${via}`,
      cls: 'ae-pill--emerald',
    };
  }
  if (collab.connectionState === 'connecting') return { label: 'Connecting…', cls: '' };
  if (collab.connectionState === 'unavailable') return { label: 'Unavailable on daemon', cls: '' };
  return { label: 'Standby', cls: '' };
});

const collabScopeLabel = computed(() => {
  const s = collab.scope;
  if (!s) return 'Personal';
  if (s.kind === 'org') {
    return s.workspace_id ? `Org: ${s.org_id} / ${s.workspace_id}` : `Org: ${s.org_id}`;
  }
  return 'Personal';
});

const suggestedDaemonRelayUrl = ref<string | null>(null);

async function loadCollabStatus() {
  const st = await collab.refreshDaemonCollabStatus();
  if (st) {
    collabOrgInput.value = st.config.org_id ?? '';
    const candidate = (st.config.relay_url ?? '').trim();
    const valid = candidate
      ? buildCollabWsUrl({ mode: 'relay', serverUrl: '', customRelayUrl: candidate })
      : null;
    if (valid && candidate !== settings.collabRelayUrl.trim()) {
      suggestedDaemonRelayUrl.value = candidate;
    } else {
      suggestedDaemonRelayUrl.value = null;
    }
  }
}

function acceptSuggestedDaemonRelayUrl() {
  const candidate = (suggestedDaemonRelayUrl.value ?? '').trim();
  if (!candidate) return;
  const valid = buildCollabWsUrl({ mode: 'relay', serverUrl: '', customRelayUrl: candidate });
  if (!valid) {
    collabFeedback.value = 'Rejected invalid or insecure relay URL (wss:// required for remote relays).';
    suggestedDaemonRelayUrl.value = null;
    return;
  }
  settings.collabRelayUrl = candidate;
  suggestedDaemonRelayUrl.value = null;
}

async function saveDaemonCollabSettings() {
  collabSaving.value = true;
  collabFeedback.value = null;
  try {
    const relayUrl = settings.collabEndpointMode === 'relay' ? settings.collabRelayUrl.trim() : '';
    if (relayUrl && !buildCollabWsUrl({ mode: 'relay', serverUrl: '', customRelayUrl: relayUrl })) {
      collabFeedback.value =
        'Invalid relay URL: use wss:// (or loopback/Tailscale) with no embedded credentials or metadata hosts.';
      return;
    }
    await collab.saveDaemonCollabConfig({
      enabled: settings.collabEnabled,
      allow_draft_sync: settings.collabDraftSync,
      allow_note_live_sync: settings.collabNoteLiveSync,
      org_id: collabOrgInput.value.trim(),
      relay_url: relayUrl,
    });
    collabFeedback.value = 'Realtime WebSocket settings saved.';
  } catch (err) {
    collabFeedback.value = err instanceof Error ? err.message : String(err);
  } finally {
    collabSaving.value = false;
  }
}

onMounted(() => {
  initExpandedSections();
  void refreshSupervisor();
  void app.refreshStorageStatus();
  void app.refreshAccountProfile();
  void loadVaultSetupState();
  void loadCollabStatus();
  if (route.query.sync) {
    applySyncQueryParam(route.query.sync);
  }
});
</script>

<template>
  <div class="setup-page">
    <header class="setup-header">
      <div class="setup-header__copy">
        <h1 class="ae-page-title">Machine Setup</h1>
        <p class="ae-page-subtitle">
          <template v-if="coreCompletedCount === coreTotalCount">
            All core items are ready on this machine. Adjust anything below anytime.
          </template>
          <template v-else>
            Configure what you need in any order — {{ coreCompletedCount }} of {{ coreTotalCount }} core
            items ready.
          </template>
        </p>
      </div>
      <div class="setup-header__actions">
        <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="finishSetup">
          <span>Done</span>
          <svg class="btn-ico" viewBox="0 0 16 16" fill="none" aria-hidden="true">
            <path
              d="M3.5 8h9M8.5 4l4 4-4 4"
              stroke="currentColor"
              stroke-width="1.6"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
        </button>
      </div>
    </header>

    <!-- Compact Readiness Progress Strip -->
    <div class="readiness-strip">
      <div class="readiness-strip__meta">
        <span class="readiness-strip__label">Readiness</span>
        <span class="readiness-strip__count mono">
          {{ totalCompletedCount }} / 4 configured
        </span>
      </div>
      <div class="readiness-bar" role="progressbar" :aria-valuenow="progressPct" aria-valuemin="0" aria-valuemax="100">
        <div
          class="readiness-bar__fill"
          :class="{ 'readiness-bar__fill--complete': coreCompletedCount === coreTotalCount }"
          :style="{ width: `${progressPct}%` }"
        />
      </div>
    </div>

    <!-- Unordered Expandable Setup Checklist -->
    <div class="checklist-stack">
      <!-- Core Daemon -->
      <section
        class="check-card"
        :class="{
          'check-card--open': isExpanded('daemon'),
          'check-card--done': daemonReady,
        }"
      >
        <button
          type="button"
          class="check-card__head"
          :aria-expanded="isExpanded('daemon')"
          @click="toggleSection('daemon')"
        >
          <span
            class="check-mark"
            :class="daemonReady ? 'check-mark--done' : 'check-mark--todo'"
            aria-hidden="true"
          >
            <svg v-if="daemonReady" viewBox="0 0 16 16" fill="none">
              <path
                d="M3.5 8.5l3 3 6-6.5"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span v-else class="check-mark__dot" />
          </span>

          <span class="check-card__info">
            <span class="check-card__title-row">
              <strong class="check-card__title">
                {{
                  autoManagedCore
                    ? isAndroid || app.daemonClientOnly
                      ? 'Embedded Mobile Core'
                      : 'Built-in Local Core'
                    : 'Core Daemon'
                }}
              </strong>
              <span class="check-card__tag">{{ autoManagedCore ? 'Automatic' : 'Required' }}</span>
            </span>
            <span class="check-card__summary mono">{{ daemonSummary }}</span>
          </span>

          <span class="check-card__right">
            <span class="ae-pill" :class="daemonReady ? 'ae-pill--emerald' : 'ae-pill--amber'">
              {{ daemonReady ? 'Connected' : 'Disconnected' }}
            </span>
            <svg
              class="chevron-ico"
              :class="{ 'chevron-ico--open': isExpanded('daemon') }"
              viewBox="0 0 16 16"
              fill="none"
              aria-hidden="true"
            >
              <path
                d="M4.25 6.25L8 10l3.75-3.75"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
        </button>

        <div v-if="isExpanded('daemon')" class="check-card__body">
          <div v-if="autoManagedCore" class="subform-box stack-sm">
            <div class="inline-row" style="justify-content: space-between; align-items: center">
              <span style="font-size: 13px; color: var(--ae-text-secondary)">
                <template v-if="isAndroid || app.daemonClientOnly">
                  MetroDeck runs an embedded client-only Core on this device. Your sessions execute
                  on your desktop or remote infra machines and stay synced through your account.
                </template>
                <template v-else>
                  MetroDeck runs its Core daemon locally on this machine automatically. Add remote
                  servers or other computers under Hosting &amp; Machines to run agents there.
                </template>
              </span>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="showCustomCoreUrl = !showCustomCoreUrl"
              >
                {{ showCustomCoreUrl ? 'Hide custom URL' : 'Advanced: Custom URL' }}
              </button>
            </div>
          </div>

          <div v-if="showCustomCoreUrl" class="ae-grid-2">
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
              <span>{{ showDaemonAdvanced ? 'Hide local supervisor' : 'Local supervisor' }}</span>
              <svg
                class="chevron-ico chevron-ico--sm"
                :class="{ 'chevron-ico--open': showDaemonAdvanced }"
                viewBox="0 0 16 16"
                fill="none"
                aria-hidden="true"
              >
                <path
                  d="M4.25 6.25L8 10l3.75-3.75"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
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
                <select
                  v-model="supervisorBackend"
                  class="ae-select"
                  @change="saveSupervisorSettings"
                >
                  <option value="native">Native OS</option>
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
                <input
                  v-model="supervisorAutoStart"
                  type="checkbox"
                  @change="saveSupervisorSettings"
                />
                Auto-start
              </label>
              <label class="check-inline">
                <input
                  v-model="supervisorAutoUpdate"
                  type="checkbox"
                  @change="saveSupervisorSettings"
                />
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
        </div>
      </section>

      <!-- Account, Sync & Vault -->
      <section
        class="check-card"
        :class="{
          'check-card--open': isExpanded('sync'),
          'check-card--done': syncReady,
        }"
      >
        <button
          type="button"
          class="check-card__head"
          :aria-expanded="isExpanded('sync')"
          @click="toggleSection('sync')"
        >
          <span
            class="check-mark"
            :class="syncReady ? 'check-mark--done' : 'check-mark--todo'"
            aria-hidden="true"
          >
            <svg v-if="syncReady" viewBox="0 0 16 16" fill="none">
              <path
                d="M3.5 8.5l3 3 6-6.5"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span v-else class="check-mark__dot" />
          </span>

          <span class="check-card__info">
            <span class="check-card__title-row">
              <strong class="check-card__title">Account, Sync &amp; Vault</strong>
            </span>
            <span class="check-card__summary">{{ syncSummary }}</span>
          </span>

          <span class="check-card__right">
            <span class="ae-pill" :class="syncReady ? 'ae-pill--emerald' : 'ae-pill--slate'">
              {{ syncReady ? 'Active' : 'Local only' }}
            </span>
            <svg
              class="chevron-ico"
              :class="{ 'chevron-ico--open': isExpanded('sync') }"
              viewBox="0 0 16 16"
              fill="none"
              aria-hidden="true"
            >
              <path
                d="M4.25 6.25L8 10l3.75-3.75"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
        </button>

        <div v-if="isExpanded('sync')" class="check-card__body sync-body">
          <!-- 1. Linked Accounts -->
          <div class="sync-section">
            <div class="sync-section__head">
              <div>
                <div class="section-eyebrow">Accounts</div>
                <p class="section-lead">
                  Sign in once to link this machine and sync your workspace identity.
                </p>
              </div>
              <button
                v-if="(app.accountProfile?.linked_accounts.length ?? 0) > 0"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="accountBusy"
                @click="app.signOutAccount().finally(() => app.refreshStorageStatus().catch(() => null))"
              >
                Sign Out
              </button>
            </div>

            <div
              v-if="(app.accountProfile?.linked_accounts.length ?? 0) > 0"
              class="compact-list"
            >
              <div
                v-for="acct in app.accountProfile?.linked_accounts ?? []"
                :key="acct.id"
                class="compact-row"
              >
                <div class="compact-row__main">
                  <span class="ae-pill ae-pill--emerald mono">{{ acct.provider }}</span>
                  <strong>{{ acct.display_name }}</strong>
                  <span v-if="acct.email" class="muted mono" style="font-size: 12px">
                    {{ acct.email }}
                  </span>
                </div>
                <div class="inline-row">
                  <button
                    v-if="!acct.is_primary"
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    :disabled="accountBusy"
                    @click="app.setPrimaryAccount(acct.id)"
                  >
                    Make Primary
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
            </div>

            <div class="inline-row">
              <span class="field-caption">
                {{
                  (app.accountProfile?.linked_accounts.length ?? 0) > 0
                    ? 'Link another account:'
                    : 'Sign in with:'
                }}
              </span>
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

          <div class="sep" />

          <!-- 2. Workspace Sync -->
          <div class="sync-section">
            <div class="sync-section__head">
              <div>
                <div class="section-eyebrow">Workspace Sync</div>
                <p class="section-lead">
                  Choose whether projects, machines, and settings stay local or replicate across
                  your devices.
                </p>
              </div>
            </div>

            <div class="tier-grid" role="radiogroup" aria-label="Workspace sync mode">
              <button
                type="button"
                class="tier-option"
                :class="{ 'tier-option--active': selectedSyncTier === 'tier1_local' }"
                :aria-checked="selectedSyncTier === 'tier1_local'"
                role="radio"
                @click="selectSyncTier('tier1_local')"
              >
                <span class="tier-option__head">
                  <strong>This Machine Only</strong>
                  <span class="tier-radio" />
                </span>
                <span class="tier-option__desc">
                  Everything stays strictly on this host with zero external sync.
                </span>
              </button>

              <button
                type="button"
                class="tier-option"
                :class="{ 'tier-option--active': selectedSyncTier === 'tier2_hosted' }"
                :aria-checked="selectedSyncTier === 'tier2_hosted'"
                role="radio"
                @click="selectSyncTier('tier2_hosted')"
              >
                <span class="tier-option__head">
                  <strong>Sync Across Devices</strong>
                  <span class="tier-radio" />
                </span>
                <span class="tier-option__desc">
                  Homelab peer, NAS folder, Google Drive, or private Git.
                </span>
              </button>

              <button
                type="button"
                class="tier-option"
                :class="{ 'tier-option--active': selectedSyncTier === 'tier3_enterprise' }"
                :aria-checked="selectedSyncTier === 'tier3_enterprise'"
                role="radio"
                @click="selectSyncTier('tier3_enterprise')"
              >
                <span class="tier-option__head">
                  <strong>Teams</strong>
                  <span class="tier-radio" />
                </span>
                <span class="tier-option__desc">
                  Shared enterprise database and tenant controls.
                </span>
              </button>
            </div>

            <!-- Remote Sync Destination -->
            <div v-if="selectedSyncTier === 'tier2_hosted'" class="sync-panel">
              <div class="pill-tabs" role="tablist" aria-label="Sync destination">
                <button
                  type="button"
                  role="tab"
                  class="pill-tab"
                  :class="{ 'pill-tab--active': storageForm.backend === 'homelab_peer' }"
                  @click="storageForm.backend = 'homelab_peer'"
                >
                  Homelab Peer
                </button>
                <button
                  type="button"
                  role="tab"
                  class="pill-tab"
                  :class="{ 'pill-tab--active': storageForm.backend === 'replicated_dir' }"
                  @click="storageForm.backend = 'replicated_dir'"
                >
                  NAS / Folder
                </button>
                <button
                  type="button"
                  role="tab"
                  class="pill-tab"
                  :class="{ 'pill-tab--active': storageForm.backend === 'google_drive' }"
                  @click="storageForm.backend = 'google_drive'"
                >
                  Google Drive
                </button>
                <button
                  type="button"
                  role="tab"
                  class="pill-tab"
                  :class="{ 'pill-tab--active': storageForm.backend === 'private_git' }"
                  @click="storageForm.backend = 'private_git'"
                >
                  Private Git
                </button>
              </div>

              <div v-if="storageForm.backend === 'homelab_peer'" class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Peer URL</label>
                  <input
                    v-model="storageForm.peer_endpoint"
                    type="url"
                    class="ae-input mono"
                    placeholder="http://homelab.netbird.cloud:8420"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Pairing Token (optional)</label>
                  <input
                    v-model="storageForm.peer_auth_token"
                    type="password"
                    class="ae-input mono"
                    placeholder="Uses account sign-in if blank"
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
                <label class="ae-label">Shared Folder Path</label>
                <input
                  v-model="storageForm.replicated_dir"
                  type="text"
                  class="ae-input mono"
                  placeholder="/mnt/nas/metrodeck"
                />
              </div>

              <div v-else-if="storageForm.backend === 'private_git'" class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Repository URL</label>
                  <input
                    v-model="storageForm.git_repo_url"
                    type="text"
                    class="ae-input mono"
                    placeholder="git@github.com:you/metrodeck-state.git"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Branch</label>
                  <input
                    v-model="storageForm.git_branch"
                    type="text"
                    class="ae-input mono"
                    placeholder="main"
                  />
                </div>
              </div>

              <label class="check-inline">
                <input v-model="storageForm.include_e2ee_vault" type="checkbox" />
                <span>Include end-to-end encrypted secrets for mobile and other machines</span>
              </label>
              <p
                v-if="storageForm.include_e2ee_vault && storageForm.backend === 'private_git'"
                class="warn-note"
              >
                Encrypted blobs committed to Git remain in repository history. Use a strong
                passphrase or prefer Homelab Peer, NAS, or a dedicated secret vault.
              </p>
            </div>

            <!-- Teams Sync Config -->
            <div v-else-if="selectedSyncTier === 'tier3_enterprise'" class="sync-panel">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Database / Cluster Name</label>
                  <input
                    v-model="storageForm.external_db_label"
                    type="text"
                    class="ae-input"
                    placeholder="HA Postgres"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Connection URI</label>
                  <input
                    v-model="storageForm.external_db_uri"
                    type="password"
                    class="ae-input mono"
                    placeholder="postgres://..."
                  />
                </div>
              </div>
              <div class="ae-field">
                <label class="ae-label">Organization Scope (optional)</label>
                <input
                  v-model="storageForm.org_id"
                  type="text"
                  class="ae-input mono"
                  placeholder="org_acme"
                />
              </div>
              <p class="section-lead">
                <template v-if="app.tierCapabilities?.enterprise_plugins?.length">
                  Loaded plugins:
                  <span class="mono">
                    {{
                      app.tierCapabilities.enterprise_plugins
                        .map((p) => `${p.name} v${p.version}`)
                        .join(', ')
                    }}
                  </span>
                </template>
                <template v-else>
                  Attach <code class="mono">metrodeck-enterprise</code> to enable KMS/HSM keys, Org
                  RBAC, SAML/SCIM, and HA database sync.
                </template>
              </p>
            </div>

            <div class="action-bar">
              <label class="check-inline">
                <input v-model="storageForm.auto_sync_enabled" type="checkbox" />
                <span>Auto-sync changes</span>
              </label>
              <div class="inline-row">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  :disabled="storageBusy"
                  @click="triggerStorageRestore"
                >
                  Restore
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
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="storageBusy"
                  @click="saveAndMigrateStorage"
                >
                  {{ storageBusy ? 'Saving…' : 'Save Sync' }}
                </button>
              </div>
            </div>

            <div
              v-if="storageFeedback || app.storageStatus?.config.last_sync_status"
              class="status-note mono"
            >
              {{ storageFeedback || app.storageStatus?.config.last_sync_status }}
            </div>
          </div>

          <div class="sep" />

          <!-- 2b. Live Collaboration (Optional WebSocket Overlay) -->
          <div class="sync-section">
            <div class="sync-section__head">
              <div>
                <div class="section-eyebrow">Live Collaboration (Optional WebSocket)</div>
                <p class="section-lead">
                  Real-time presence, half-typed prompt drafts across your devices, and live note
                  awareness layered optionally over durable data sync.
                </p>
              </div>
              <div class="inline-row">
                <span class="ae-pill mono">{{ collabScopeLabel }}</span>
                <span class="ae-pill" :class="collabStatusPill.cls">{{ collabStatusPill.label }}</span>
              </div>
            </div>

            <div class="sync-panel">
              <div class="action-bar" style="margin-top: 0">
                <label class="check-inline">
                  <input v-model="settings.collabEnabled" type="checkbox" />
                  <span>Enable WebSocket live collaboration layer</span>
                </label>
                <div v-if="settings.collabEnabled" class="pill-tabs" role="tablist" aria-label="Realtime endpoint mode">
                  <button
                    type="button"
                    role="tab"
                    class="pill-tab"
                    :class="{ 'pill-tab--active': settings.collabEndpointMode === 'auto' }"
                    @click="settings.collabEndpointMode = 'auto'"
                  >
                    Auto (Same Account)
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class="pill-tab"
                    :class="{ 'pill-tab--active': settings.collabEndpointMode === 'daemon' }"
                    @click="settings.collabEndpointMode = 'daemon'"
                  >
                    Active Daemon
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class="pill-tab"
                    :class="{ 'pill-tab--active': settings.collabEndpointMode === 'relay' }"
                    @click="settings.collabEndpointMode = 'relay'"
                  >
                    Custom Relay
                  </button>
                </div>
              </div>

              <template v-if="settings.collabEnabled">
                <div v-if="settings.collabEndpointMode === 'auto'" class="status-note">
                  <template v-if="collab.electedHub?.source === 'auto_peer'">
                    Automatically linked to <strong class="mono">{{ collab.electedHub.hubLabel }}</strong>
                    (<span class="mono">{{ collab.electedHub.targetUrl }}</span>) on your account.
                  </template>
                  <template v-else-if="collab.electedHub?.source === 'elected_self'">
                    Hosting the live hub on this machine — other standalone devices on your account will join automatically over Tailscale/LAN.
                  </template>
                  <template v-else-if="collab.electedHub?.source === 'connected_daemon'">
                    Using your active remote daemon for live collaboration across all connected devices.
                  </template>
                  <template v-else-if="collab.electedHub?.source === 'daemon_relay'">
                    Using your account's configured relay (<span class="mono">{{ collab.electedHub.targetUrl }}</span>).
                  </template>
                  <template v-else>
                    Auto-discovers any reachable machine signed into the same account (Homelab peer or a standalone PC with Tailscale/LAN remote access enabled) with zero manual URL setup.
                  </template>
                </div>

                <div v-if="settings.collabEndpointMode === 'relay'" class="ae-field">
                  <label class="ae-label">Standalone Peer Daemon or Realtime Relay URL</label>
                  <input
                    v-model="settings.collabRelayUrl"
                    type="text"
                    class="ae-input mono"
                    placeholder="wss://homelab.tailnet.ts.net:8420/api/v1/collab/ws"
                  />
                  <p class="section-lead" style="margin-top: 4px">
                    Connect two standalone computers running local daemons through a shared peer
                    daemon (Tailscale/LAN) or dedicated WebSocket relay (wss:// required for remote
                    hosts).
                  </p>
                  <div v-if="suggestedDaemonRelayUrl" class="action-bar" style="margin-top: 6px">
                    <span class="section-lead mono">
                      Daemon advertised relay: <code>{{ suggestedDaemonRelayUrl }}</code>
                    </span>
                    <button
                      type="button"
                      class="ae-btn ae-btn--sm"
                      @click="acceptSuggestedDaemonRelayUrl"
                    >
                      Use suggested relay
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      @click="suggestedDaemonRelayUrl = null"
                    >
                      Dismiss
                    </button>
                  </div>
                </div>

                <div class="ae-grid-2">
                  <label class="check-inline">
                    <input v-model="settings.collabDraftSync" type="checkbox" />
                    <span>Mirror half-typed prompt drafts across your devices</span>
                  </label>
                  <label class="check-inline">
                    <input v-model="settings.collabNoteLiveSync" type="checkbox" />
                    <span>Live note editing presence &amp; instant save handoff</span>
                  </label>
                </div>

                <div class="ae-field">
                  <label class="ae-label">Team / Organization Scope (optional)</label>
                  <input
                    v-model="collabOrgInput"
                    type="text"
                    class="ae-input mono"
                    placeholder="Leave empty for Personal multi-device mode, or enter org_acme"
                  />
                  <p class="section-lead" style="margin-top: 4px">
                    Your own devices mirror prompts directly into the composer; teammates in a
                    shared org see non-destructive live draft previews and role-gated access.
                  </p>
                </div>

                <div class="action-bar">
                  <span class="section-lead mono">
                    Endpoint: <code class="mono">/api/v1/collab/ws</code>
                  </span>
                  <div class="inline-row">
                    <button
                      v-if="settings.collabEndpointMode === 'auto'"
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      :disabled="collab.probingAutoPeer"
                      @click="collab.refreshAutoHubElection(true)"
                    >
                      {{ collab.probingAutoPeer ? 'Scanning…' : 'Scan Peers' }}
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--sm"
                      :disabled="collabSaving"
                      @click="saveDaemonCollabSettings"
                    >
                      {{ collabSaving ? 'Saving…' : 'Save Live Layer' }}
                    </button>
                  </div>
                </div>

                <div v-if="collabFeedback || collab.lastError" class="status-note mono">
                  {{ collabFeedback || collab.lastError }}
                </div>
              </template>
            </div>
          </div>

          <div class="sep" />

          <!-- 3. Secret Vault -->
          <div class="sync-section">
            <div class="sync-section__head">
              <div>
                <div class="section-eyebrow">Secret Vault</div>
                <p class="section-lead">
                  Where API keys and integration tokens are stored so credentials stay off disk.
                </p>
              </div>
              <span
                v-if="vaultForm.default_secret_vault !== 'local_host' && selectedVaultConnected"
                class="ae-pill ae-pill--emerald"
              >
                {{ vaultDisplayName(vaultForm.default_secret_vault) }} Connected
              </span>
            </div>

            <div class="pill-tabs" role="tablist" aria-label="Default secret vault">
              <button
                type="button"
                role="tab"
                class="pill-tab"
                :class="{ 'pill-tab--active': vaultForm.default_secret_vault === 'bitwarden' }"
                @click="vaultForm.default_secret_vault = 'bitwarden'"
              >
                Bitwarden
              </button>
              <button
                type="button"
                role="tab"
                class="pill-tab"
                :class="{ 'pill-tab--active': vaultForm.default_secret_vault === 'one_password' }"
                @click="vaultForm.default_secret_vault = 'one_password'"
              >
                1Password
              </button>
              <button
                type="button"
                role="tab"
                class="pill-tab"
                :class="{
                  'pill-tab--active': vaultForm.default_secret_vault === 'hashicorp_vault',
                }"
                @click="vaultForm.default_secret_vault = 'hashicorp_vault'"
              >
                HashiCorp Vault
              </button>
              <button
                type="button"
                role="tab"
                class="pill-tab"
                :class="{ 'pill-tab--active': vaultForm.default_secret_vault === 'local_host' }"
                @click="vaultForm.default_secret_vault = 'local_host'"
              >
                Local Host
              </button>
            </div>

            <div
              v-if="
                vaultForm.default_secret_vault === 'bitwarden' &&
                !app.defaultSecretVault?.bitwarden_connected
              "
              class="callout-row"
            >
              <span class="section-lead">
                Connect Bitwarden Secrets Manager once so every device resolves keys with zero
                plaintext on disk.
              </span>
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="router.push({ path: '/integrations', query: { action: 'bitwarden' } })"
              >
                Connect Bitwarden
              </button>
            </div>

            <div
              v-else-if="
                vaultForm.default_secret_vault === 'one_password' &&
                !app.defaultSecretVault?.onepassword_connected
              "
              class="callout-row"
            >
              <span class="section-lead">
                Connect 1Password via Connect Server (no CLI needed) or a Service Account token.
              </span>
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="router.push({ path: '/integrations', query: { action: 'onepassword' } })"
              >
                Connect 1Password
              </button>
            </div>

            <div
              v-else-if="
                vaultForm.default_secret_vault === 'hashicorp_vault' &&
                !app.defaultSecretVault?.hashicorp_vault_connected
              "
              class="callout-row"
            >
              <span class="section-lead">
                Connect HashiCorp Vault or OpenBao directly over HTTP (KV v2 / v1, Token or
                AppRole).
              </span>
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="
                  router.push({ path: '/integrations', query: { action: 'hashicorp-vault' } })
                "
              >
                Connect Vault
              </button>
            </div>

            <div
              v-if="vaultForm.default_secret_vault === 'bitwarden' && vaultBwsProjects.length > 0"
              class="ae-field"
            >
              <label class="ae-label">Bitwarden Project</label>
              <select v-model="vaultForm.default_vault_target" class="ae-select">
                <option v-for="p in vaultBwsProjects" :key="p.id" :value="p.id">
                  {{ p.name }}{{ p.write ? '' : ' (read-only)' }}
                </option>
              </select>
            </div>

            <div v-else-if="vaultForm.default_secret_vault === 'one_password'" class="ae-field">
              <label class="ae-label">1Password Vault</label>
              <select
                v-if="vaultOpVaults.length > 0"
                v-model="vaultForm.default_vault_target"
                class="ae-select"
              >
                <option value="">Default vault</option>
                <option v-for="v in vaultOpVaults" :key="v.id" :value="v.name">
                  {{ v.name }}
                </option>
              </select>
              <input
                v-else
                v-model="vaultForm.default_vault_target"
                type="text"
                class="ae-input mono"
                placeholder="Private"
              />
            </div>

            <div v-else-if="vaultForm.default_secret_vault === 'hashicorp_vault'" class="ae-field">
              <label class="ae-label">Default KV Path Prefix (optional)</label>
              <input
                v-model="vaultForm.default_vault_target"
                type="text"
                class="ae-input mono"
                placeholder="secret/metrodeck"
              />
            </div>

            <div v-if="vaultSummary" class="stat-chips">
              <span class="stat-chip">
                <strong>{{ vaultSummary.in_default_vault }}</strong> in
                {{ vaultDisplayName(vaultForm.default_secret_vault) }}
              </span>
              <span v-if="vaultSummary.in_local_disk > 0" class="stat-chip stat-chip--warn">
                <strong>{{ vaultSummary.in_local_disk }}</strong> on local disk
              </span>
              <span v-if="vaultSummary.in_other_vault > 0" class="stat-chip stat-chip--warn">
                <strong>{{ vaultSummary.in_other_vault }}</strong> in another vault
              </span>
              <span v-if="vaultSummary.local_project_secrets > 0" class="stat-chip stat-chip--warn">
                <strong>{{ vaultSummary.local_project_secrets }}</strong> local project secrets
              </span>
              <span v-if="vaultSummary.oauth_cli > 0" class="stat-chip">
                <strong>{{ vaultSummary.oauth_cli }}</strong> CLI OAuth
              </span>
            </div>

            <div class="action-bar action-bar--end">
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
                :disabled="vaultMigrating || !selectedVaultConnected"
                @click="runMigrateAllSecretsToVault"
              >
                {{
                  vaultMigrating
                    ? 'Migrating…'
                    : vaultSummary && vaultSummary.migratable_count > 0
                      ? `Migrate ${vaultSummary.migratable_count} to ${vaultDisplayName(vaultForm.default_secret_vault)}`
                      : `Migrate to ${vaultDisplayName(vaultForm.default_secret_vault)}`
                }}
              </button>
            </div>

            <div v-if="vaultFeedback" class="status-note mono">
              {{ vaultFeedback }}
            </div>
          </div>

          <!-- 4. Collapsed Backup & Diagnostics -->
          <div class="advanced-footer">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showSyncAdvanced = !showSyncAdvanced"
            >
              <span>
                {{ showSyncAdvanced ? 'Hide backup & diagnostics' : 'Backup & diagnostics' }}
              </span>
              <svg
                class="chevron-ico chevron-ico--sm"
                :class="{ 'chevron-ico--open': showSyncAdvanced }"
                viewBox="0 0 16 16"
                fill="none"
                aria-hidden="true"
              >
                <path
                  d="M4.25 6.25L8 10l3.75-3.75"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </button>

            <div v-if="showSyncAdvanced" class="sync-panel">
              <div class="card-head">
                <strong style="font-size: 13px">Encrypted Vault Archive</strong>
                <span v-if="app.e2eeVaultPresent" class="ae-pill ae-pill--emerald">
                  {{
                    app.tierCapabilities?.e2ee_envelope_count
                      ? `${app.tierCapabilities.e2ee_envelope_count} envelopes`
                      : 'Ready'
                  }}
                </span>
              </div>
              <div class="ae-field">
                <input
                  v-model="e2eePassphrase"
                  type="password"
                  class="ae-input mono"
                  placeholder="Passphrase (min 8 characters)"
                />
              </div>
              <div class="action-bar">
                <label class="check-inline">
                  <input v-model="e2eeWriteToPortable" type="checkbox" />
                  <span>Include in sync folder</span>
                </label>
                <div class="inline-row">
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :disabled="e2eeBusy"
                    @click="runImportE2eeVault"
                  >
                    Unlock
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="e2eeBusy"
                    @click="runExportE2eeVault"
                  >
                    Encrypt
                  </button>
                </div>
              </div>
              <div v-if="e2eeFeedback" class="status-note mono">
                {{ e2eeFeedback }}
              </div>

              <div class="sep" />

              <div class="action-bar">
                <div class="inline-row">
                  <button
                    v-if="!isAndroid"
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    @click="showPairQrModal = true"
                  >
                    Pair Phone (QR)
                  </button>
                  <button
                    v-if="!isAndroid && app.accountProfileRes?.android_sync_uri"
                    type="button"
                    class="ae-btn ae-btn--sm"
                    @click="copyAndroidSyncUri"
                  >
                    {{ copiedSyncUri ? 'Copied' : 'Copy Android Link' }}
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
                <span v-if="syncVerifyResult" class="status-note mono">
                  {{ syncVerifyResult }}
                </span>
              </div>
            </div>
          </div>
        </div>
      </section>

      <!-- AI & Git Providers -->
      <section
        class="check-card"
        :class="{
          'check-card--open': isExpanded('providers'),
          'check-card--done': providersReady,
        }"
      >
        <button
          type="button"
          class="check-card__head"
          :aria-expanded="isExpanded('providers')"
          @click="toggleSection('providers')"
        >
          <span
            class="check-mark"
            :class="providersReady ? 'check-mark--done' : 'check-mark--todo'"
            aria-hidden="true"
          >
            <svg v-if="providersReady" viewBox="0 0 16 16" fill="none">
              <path
                d="M3.5 8.5l3 3 6-6.5"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span v-else class="check-mark__dot" />
          </span>

          <span class="check-card__info">
            <span class="check-card__title-row">
              <strong class="check-card__title">AI &amp; Git Providers</strong>
            </span>
            <span class="check-card__summary">{{ providersSummary }}</span>
          </span>

          <span class="check-card__right">
            <span class="ae-pill" :class="providersReady ? 'ae-pill--emerald' : 'ae-pill--amber'">
              {{
                providersReady
                  ? `${app.connectedIntegrations.length} ready`
                  : 'Not set'
              }}
            </span>
            <svg
              class="chevron-ico"
              :class="{ 'chevron-ico--open': isExpanded('providers') }"
              viewBox="0 0 16 16"
              fill="none"
              aria-hidden="true"
            >
              <path
                d="M4.25 6.25L8 10l3.75-3.75"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
        </button>

        <div v-if="isExpanded('providers')" class="check-card__body">
          <div class="subhead-row">
            <span class="muted" style="font-size: 12.5px">
              {{ app.connectedIntegrations.length }} of {{ app.integrations.length }} connected.
            </span>
            <RouterLink to="/integrations" class="ae-btn ae-btn--primary ae-btn--sm">
              <span>Configure Logins</span>
              <svg class="btn-ico" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                <path
                  d="M3.5 8h9M8.5 4l4 4-4 4"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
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
        </div>
      </section>

      <!-- Machines & Hosting -->
      <section
        class="check-card"
        :class="{
          'check-card--open': isExpanded('hosting'),
          'check-card--done': hostingReady,
        }"
      >
        <button
          type="button"
          class="check-card__head"
          :aria-expanded="isExpanded('hosting')"
          @click="toggleSection('hosting')"
        >
          <span
            class="check-mark"
            :class="hostingReady ? 'check-mark--done' : 'check-mark--optional'"
            aria-hidden="true"
          >
            <svg v-if="hostingReady" viewBox="0 0 16 16" fill="none">
              <path
                d="M3.5 8.5l3 3 6-6.5"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>

          <span class="check-card__info">
            <span class="check-card__title-row">
              <strong class="check-card__title">Machines &amp; Hosting</strong>
              <span class="check-card__tag check-card__tag--muted">Optional</span>
            </span>
            <span class="check-card__summary">{{ hostingSummary }}</span>
          </span>

          <span class="check-card__right">
            <span class="ae-pill" :class="hostingReady ? 'ae-pill--emerald' : 'ae-pill--slate'">
              {{ hostingReady ? `${app.managedInfras.length || app.hosts.length} linked` : 'Local' }}
            </span>
            <svg
              class="chevron-ico"
              :class="{ 'chevron-ico--open': isExpanded('hosting') }"
              viewBox="0 0 16 16"
              fill="none"
              aria-hidden="true"
            >
              <path
                d="M4.25 6.25L8 10l3.75-3.75"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
        </button>

        <div v-if="isExpanded('hosting')" class="check-card__body">
          <div class="subhead-row">
            <span class="muted" style="font-size: 12.5px">
              {{ app.managedInfras.length }} Machine{{ app.managedInfras.length === 1 ? '' : 's' }}
              configured.
            </span>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              @click="router.push('/infra')"
            >
              <span>Open Machines</span>
              <svg class="btn-ico" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                <path
                  d="M3.5 8h9M8.5 4l4 4-4 4"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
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
              <span>
                {{ showLegacyHost ? 'Hide legacy lock-ai host' : 'Advanced: legacy lock-ai host' }}
              </span>
              <svg
                class="chevron-ico chevron-ico--sm"
                :class="{ 'chevron-ico--open': showLegacyHost }"
                viewBox="0 0 16 16"
                fill="none"
                aria-hidden="true"
              >
                <path
                  d="M4.25 6.25L8 10l3.75-3.75"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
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
              <span v-if="hostError" style="font-size: 12px; color: var(--ae-danger)">
                {{ hostError }}
              </span>
              <span v-else-if="hostCheckStatus" class="mono muted" style="font-size: 12px">
                {{ hostCheckStatus.lockai_healthy ? 'Healthy' : 'Saved (offline)' }}
              </span>
            </div>
          </div>
        </div>
      </section>
    </div>

    <AeFirstRunSyncModal
      :open="showOnboardingModal"
      :dismissible="true"
      @close="showOnboardingModal = false"
    />
    <AePairPhoneModal :open="showPairQrModal" @close="showPairQrModal = false" />
  </div>
</template>

<style scoped>
.setup-page {
  max-width: 780px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 16px;
  padding-bottom: 32px;
}

.setup-header {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.setup-header__copy {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.setup-header__actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.readiness-strip {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 12px 14px;
  border-radius: 12px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.readiness-strip__meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12px;
}

.readiness-strip__label {
  color: var(--ae-text-secondary);
  font-weight: 500;
}

.readiness-strip__count {
  color: var(--ae-text-muted);
  font-size: 11.5px;
}

.readiness-bar {
  width: 100%;
  height: 5px;
  border-radius: 999px;
  background: var(--ae-bg-sunken);
  overflow: hidden;
}

.readiness-bar__fill {
  height: 100%;
  border-radius: 999px;
  background: var(--ae-accent);
  transition: width 240ms cubic-bezier(0.22, 1, 0.36, 1), background-color 240ms ease;
}

.readiness-bar__fill--complete {
  background: var(--ae-emerald, #34d399);
}

.checklist-stack {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.check-card {
  border-radius: 13px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  overflow: hidden;
  transition: border-color 150ms ease, background-color 150ms ease;
}

.check-card:hover {
  border-color: var(--ae-border-default);
}

.check-card--open {
  border-color: var(--ae-border-strong, var(--ae-border-default));
}

.check-card__head {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 13px;
  padding: 14px 16px;
  background: transparent;
  border: 0;
  color: inherit;
  text-align: left;
  cursor: pointer;
  transition: background-color 140ms ease;
}

.check-card__head:hover {
  background: var(--ae-bg-hover);
}

.check-mark {
  flex-shrink: 0;
  width: 22px;
  height: 22px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  border: 1.5px solid var(--ae-border-default);
  background: transparent;
  color: var(--ae-text-muted);
}

.check-mark svg {
  width: 13px;
  height: 13px;
}

.check-mark--done {
  border-color: rgba(52, 211, 153, 0.5);
  background: rgba(52, 211, 153, 0.14);
  color: var(--ae-emerald, #34d399);
}

.check-mark--todo {
  border-color: rgba(251, 191, 36, 0.55);
  background: rgba(251, 191, 36, 0.08);
}

.check-mark__dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-amber, #fbbf24);
}

.check-mark--optional {
  border-style: dashed;
  border-color: var(--ae-border-default);
}

.check-card__info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.check-card__title-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.check-card__title {
  font-size: 14.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.check-card__tag {
  font-size: 10.5px;
  font-weight: 500;
  letter-spacing: 0.02em;
  padding: 1px 6px;
  border-radius: 999px;
  color: var(--ae-text-secondary);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.check-card__tag--muted {
  color: var(--ae-text-muted);
}

.check-card__summary {
  font-size: 12px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.check-card__right {
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  gap: 10px;
}

.chevron-ico {
  width: 15px;
  height: 15px;
  color: var(--ae-text-muted);
  transition: transform 160ms ease;
}

.chevron-ico--sm {
  width: 13px;
  height: 13px;
}

.chevron-ico--open {
  transform: rotate(180deg);
}

.btn-ico {
  width: 14px;
  height: 14px;
}

.check-card__body {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 14px 16px 16px 51px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.card-head,
.subhead-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.subhead-title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-secondary);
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
  background: var(--ae-bg-surface);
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
  background: var(--ae-bg-surface);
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

.sync-body {
  gap: 18px;
}

.sync-section {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.sync-section__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.section-eyebrow {
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--ae-text-secondary);
}

.section-lead {
  margin: 3px 0 0;
  font-size: 13px;
  line-height: 1.45;
  color: var(--ae-text-muted);
}

.field-caption {
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.tier-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
}

.tier-option {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 12px 13px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition: border-color 140ms ease, background-color 140ms ease;
}

.tier-option:hover {
  border-color: var(--ae-border-default);
}

.tier-option--active {
  border-color: var(--ae-accent);
  background: var(--ae-bg-active);
}

.tier-option__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 13px;
}

.tier-option__desc {
  font-size: 12px;
  line-height: 1.4;
  color: var(--ae-text-muted);
}

.tier-radio {
  flex-shrink: 0;
  width: 14px;
  height: 14px;
  border-radius: 50%;
  border: 1.5px solid var(--ae-border-default);
  position: relative;
}

.tier-option--active .tier-radio {
  border-color: var(--ae-accent);
}

.tier-option--active .tier-radio::after {
  content: '';
  position: absolute;
  inset: 3px;
  border-radius: 50%;
  background: var(--ae-accent);
}

.sync-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 14px;
  border-radius: 10px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.pill-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.pill-tab {
  padding: 6px 12px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
  transition: border-color 140ms ease, color 140ms ease, background-color 140ms ease;
}

.pill-tab:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}

.pill-tab--active {
  border-color: var(--ae-accent);
  background: var(--ae-bg-active);
  color: var(--ae-text-primary);
}

.callout-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 12px 14px;
  border-radius: 10px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.stat-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.stat-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 5px 10px;
  border-radius: 8px;
  font-size: 12px;
  color: var(--ae-text-secondary);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.stat-chip--warn {
  color: var(--ae-amber-fg, var(--ae-amber, #fbbf24));
  border-color: rgba(251, 191, 36, 0.28);
}

.action-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding-top: 2px;
}

.action-bar--end {
  justify-content: flex-end;
}

.status-note {
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
  word-break: break-word;
}

.warn-note {
  margin: 0;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-amber-fg, var(--ae-amber, #fbbf24));
}

.advanced-footer {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-top: 2px;
}

@media (max-width: 760px) {
  .tier-grid {
    grid-template-columns: 1fr;
  }

  .check-card__head {
    padding: 13px 12px;
    gap: 10px;
  }

  .check-card__body {
    padding: 12px;
  }

  .check-card__summary {
    white-space: normal;
  }

  .subform-box {
    padding: 10px 0 0;
    border: 0;
    background: transparent;
  }
}
</style>

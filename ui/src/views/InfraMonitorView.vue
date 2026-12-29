<script setup lang="ts">
import { computed, nextTick, onActivated, onDeactivated, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import {
  formatKind,
  type ComputeCatalogEntry,
  type ComputeHostPolicy,
  type ComputeTelemetry,
  type HealthState,
  type HostProviderKind,
  type HostSpec,
  type InfraAuthMode,
  type InfraConnectivityMode,
  type InfraSnapshot,
  type ManagedInfraMode,
  type ManagedInfraSpec,
  type SecretSource,
  type SessionAllocationMode,
  type SetupNetbirdResponse,
  type SetupTailscaleResponse,
  type TelemetryHistoryPoint,
  type UpsTelemetry,
} from '@/types/protocol';
import AeStatusBadge from '@/components/AeStatusBadge.vue';
import AeUpsGaugeCard from '@/components/AeUpsGaugeCard.vue';
import AeInfraLeasesPanel from '@/components/AeInfraLeasesPanel.vue';
import AeComputePolicyPanel from '@/components/AeComputePolicyPanel.vue';
import AeAllocationModePicker, {
  describeAllocationMode,
} from '@/components/AeAllocationModePicker.vue';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import {
  dedupeLegacyHostsAgainstInfras,
  dedupeManagedInfrasByHost,
  isSelfDesktopMachineInfra,
} from '@/utils/cloudPeerMerge';
import {
  resolveInfraRowUpdateState,
  resolveSelfRowUpdateState,
} from '@/utils/machineUpdateState';
import {
  formatDiskIoRate,
  formatLatencyMs,
  normalizeDiskList,
  summarizeMachineStallHealth,
  type DiskDisplayEntry,
  type MachineStallSummary,
} from '@/utils/diskHealth';
import {
  buildUtilizationPaths,
  dedupeStandaloneInfraNodes,
  extractMetricValues,
  mergeTelemetryHistory,
  telemetryToHistoryPoint,
  type UtilizationMetric,
} from '@/utils/resourceUtilization';
import { safeHttpUrl, sanitizeShellHostName } from '@/utils/urlSafety';
import { isComputeAccessApproval } from '@/utils/computeJobsBoard';
import { copyTextWithToast, openContextMenu, type ContextMenuItem } from '@/composables/useContextMenu';

const app = useAppStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();
const isAndroid = isAndroidNativeApp();

function stationApiBase(): string {
  return (settings.serverUrl || 'http://127.0.0.1:8420').replace(/\/+$/, '');
}

function stationAuthHeaders(): Record<string, string> {
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    Accept: 'application/json',
  };
  if (settings.authToken?.trim()) {
    headers.Authorization = `Bearer ${settings.authToken.trim()}`;
  }
  return headers;
}

// Persistent Setup State / Strict Mode / Unopened PC Station helpers (safe optional access)
function getStationSetupState(inf: ManagedInfraSpec): 'installing' | 'failed' | 'ready' | null {
  const raw = String((inf as any).setup_state ?? inf.metadata?.setup_state ?? '')
    .trim()
    .toLowerCase();
  if (raw === 'installing' || raw === 'failed' || raw === 'ready') return raw;
  return null;
}

function getStationSetupError(inf: ManagedInfraSpec): string | null {
  const err = (inf as any).setup_error ?? inf.metadata?.setup_error ?? null;
  return typeof err === 'string' && err.trim() ? err.trim() : null;
}

function getStationSetupSteps(inf: ManagedInfraSpec): string[] {
  const raw = (inf as any).setup_steps;
  if (Array.isArray(raw)) {
    return raw.map((s) => (typeof s === 'string' ? s : JSON.stringify(s))).filter(Boolean);
  }
  if (typeof inf.metadata?.setup_steps === 'string' && inf.metadata.setup_steps.trim()) {
    return inf.metadata.setup_steps
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
  }
  return [];
}

function getStationStrictMode(inf: ManagedInfraSpec): boolean {
  const raw = (inf as any).strict_mode;
  if (typeof raw === 'boolean') return raw;
  return inf.metadata?.strict_mode === 'true';
}

function isUnopenedPcStation(inf: ManagedInfraSpec): boolean {
  const st = getStationSetupState(inf);
  if (st === 'installing' || st === 'failed') return false;
  if (inf.mode === 'local_hosted' && inf.health !== 'healthy') return true;
  if (inf.health === 'offline') return true;
  return false;
}

// Add Station Modal Mode: Simple Setup (default) vs Detailed Setup
const showHostMachineModal = ref(false);
const addStationMode = ref<'simple' | 'detailed'>('simple');
const simpleOptionsOpen = ref(false);
const simpleForm = reactive({
  name: '',
  method: 'ssh' as 'ssh' | 'manual',
  ssh_target: '',
  ssh_secret_id: '',
  manual_endpoint: '',
  usage_style: 'solo_shared' as 'solo_shared' | 'isolated_vms',
  network: 'tailscale' as 'tailscale' | 'netbird' | 'wireguard' | 'open_port',
  public_url: '',
});

const simpleManualInstallCmd = computed(() => {
  const hostName = sanitizeShellHostName(simpleForm.name);
  const netFlag =
    simpleForm.network === 'netbird'
      ? '--connectivity netbird'
      : simpleForm.network === 'tailscale'
        ? '--connectivity tailscale'
        : simpleForm.network === 'wireguard'
          ? '--connectivity lan'
          : '--connectivity public-port';
  return `curl -fsSL https://raw.githubusercontent.com/AlwaysOverScope/metrodeck/main/scripts/install-standalone.sh | bash -s -- --name '${hostName}' ${netFlag} --auth oidc`;
});

// Host This Station Step 2: Workspace & Local VM Paths
const LOCAL_PATHS_STORAGE_KEY = 'ae.station.local_paths';
function loadStoredLocalPaths(): { workspace: string; vm: string } {
  try {
    const raw = localStorage.getItem(LOCAL_PATHS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as { workspace?: string; vm?: string };
      return { workspace: parsed.workspace || '', vm: parsed.vm || '' };
    }
  } catch {
    // ignore storage errors
  }
  return { workspace: '', vm: '' };
}
const initialLocalPaths = loadStoredLocalPaths();
const localWorkspacePath = ref(initialLocalPaths.workspace);
const localVmStoragePath = ref(initialLocalPaths.vm);
const savingLocalPaths = ref(false);
const localPathsSavedAt = ref<string | null>(null);

watch(
  () => app.localInfra?.config,
  (cfg) => {
    if (!cfg) return;
    const ws = (cfg as any).workspace_base_path ?? (cfg as any).default_workspace_path;
    const vm = (cfg as any).local_vm_storage_path ?? (cfg as any).docker_vm_storage_path;
    if (typeof ws === 'string' && ws && !localWorkspacePath.value) localWorkspacePath.value = ws;
    if (typeof vm === 'string' && vm && !localVmStoragePath.value) localVmStoragePath.value = vm;
  },
  { immediate: true }
);

const pendingComputeApprovalCount = computed(
  () =>
    app.approvals.filter(
      (a) => a.status === 'pending' && isComputeAccessApproval(a)
    ).length
);

const isLocalOnlyDataStore = computed(
  () =>
    app.accountProfile?.storage_mode === 'local_only' ||
    (app.localInfra !== null && !app.localInfra.account_oidc_available)
);

async function saveLocalStationPaths() {
  savingLocalPaths.value = true;
  try {
    try {
      localStorage.setItem(
        LOCAL_PATHS_STORAGE_KEY,
        JSON.stringify({
          workspace: localWorkspacePath.value.trim(),
          vm: localVmStoragePath.value.trim(),
        })
      );
    } catch {
      // ignore storage quota errors
    }
    await app.updateLocalInfra({
      workspace_base_path: localWorkspacePath.value.trim() || null,
      local_vm_storage_path: localVmStoragePath.value.trim() || null,
    } as any);
    localPathsSavedAt.value = new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  } catch (err) {
    app.addToast('danger', 'Failed to save Machine paths', String(err));
  } finally {
    savingLocalPaths.value = false;
  }
}

// Station Details Drawer: In-place Edit, Retry Install, Strict Mode & Audit Log
const editStationOpen = ref(false);
const savingStationPatch = ref(false);
const retryingStationInstall = ref(false);
const retryInstallMessage = ref<string | null>(null);
const togglingStrictMode = ref(false);
const editStationForm = reactive({
  name: '',
  ssh_target: '',
  ssh_secret_id: '',
  connectivity: 'tailscale' as InfraConnectivityMode,
  strict_mode: false,
});

interface StationAuditEntry {
  id?: string;
  timestamp: string;
  action: string;
  actor: string;
  outcome: string;
  detail?: string;
}

const auditLogOpen = ref(false);
const loadingAuditLog = ref(false);
const auditLogError = ref<string | null>(null);
const auditLogEntries = ref<StationAuditEntry[]>([]);

function syncEditStationForm(inf: ManagedInfraSpec) {
  editStationForm.name = inf.name;
  editStationForm.ssh_target = (inf as any).ssh_target ?? inf.metadata?.ssh_target ?? '';
  editStationForm.ssh_secret_id = (inf as any).ssh_secret_id ?? inf.metadata?.ssh_secret_id ?? '';
  editStationForm.connectivity = inf.connectivity ?? 'tailscale';
  editStationForm.strict_mode = getStationStrictMode(inf);
}

async function saveStationPatch() {
  if (!inspectingInfra.value || savingStationPatch.value) return;
  savingStationPatch.value = true;
  try {
    const id = inspectingInfra.value.id;
    const resp = await fetch(`${stationApiBase()}/api/v1/infras/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      headers: stationAuthHeaders(),
      body: JSON.stringify({
        name: editStationForm.name.trim() || inspectingInfra.value.name,
        ssh_target: editStationForm.ssh_target.trim() || null,
        ssh_secret_id: editStationForm.ssh_secret_id || null,
        connectivity: editStationForm.connectivity,
        strict_mode: editStationForm.strict_mode,
      }),
    });
    if (!resp.ok) {
      const txt = await resp.text().catch(() => '');
      throw new Error(txt || `HTTP ${resp.status}`);
    }
    await app.refreshAll(true);
    retryInstallMessage.value = 'Machine settings saved.';
  } catch (err) {
    app.addToast('danger', 'Failed to update Machine settings', String(err));
  } finally {
    savingStationPatch.value = false;
  }
}

async function toggleStationStrictMode() {
  if (!inspectingInfra.value || togglingStrictMode.value) return;
  togglingStrictMode.value = true;
  const nextVal = !getStationStrictMode(inspectingInfra.value);
  try {
    const id = inspectingInfra.value.id;
    const resp = await fetch(`${stationApiBase()}/api/v1/infras/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      headers: stationAuthHeaders(),
      body: JSON.stringify({ strict_mode: nextVal }),
    });
    if (!resp.ok) {
      const txt = await resp.text().catch(() => '');
      throw new Error(txt || `HTTP ${resp.status}`);
    }
    editStationForm.strict_mode = nextVal;
    await app.refreshAll(true);
  } catch (err) {
    app.addToast('danger', 'Failed to toggle Strict Mode', String(err));
  } finally {
    togglingStrictMode.value = false;
  }
}

async function retryStationInstall() {
  if (!inspectingInfra.value || retryingStationInstall.value) return;
  retryingStationInstall.value = true;
  retryInstallMessage.value = null;
  try {
    const id = inspectingInfra.value.id;
    const resp = await fetch(`${stationApiBase()}/api/v1/infras/${encodeURIComponent(id)}/retry-install`, {
      method: 'POST',
      headers: stationAuthHeaders(),
      body: JSON.stringify({
        ssh_target: editStationForm.ssh_target.trim() || undefined,
        ssh_secret_id: editStationForm.ssh_secret_id || undefined,
        connectivity: editStationForm.connectivity,
        strict_mode: editStationForm.strict_mode,
      }),
    });
    const data = (await resp.json().catch(() => ({}))) as {
      ok?: boolean;
      message?: string;
      error?: string;
      install_output?: string;
    };
    if (!resp.ok) {
      throw new Error(data.error || data.message || `HTTP ${resp.status}`);
    }
    retryInstallMessage.value = data.message || data.install_output || 'Retry install started.';
    await app.refreshAll(true);
  } catch (err) {
    retryInstallMessage.value = err instanceof Error ? err.message : String(err);
    app.addToast('danger', 'Retry install failed', String(err));
  } finally {
    retryingStationInstall.value = false;
  }
}

async function loadStationAuditLog(stationId: string) {
  loadingAuditLog.value = true;
  auditLogError.value = null;
  try {
    const resp = await fetch(`${stationApiBase()}/api/v1/infras/${encodeURIComponent(stationId)}/audit`, {
      method: 'GET',
      headers: stationAuthHeaders(),
    });
    if (!resp.ok) {
      const txt = await resp.text().catch(() => '');
      throw new Error(txt || `HTTP ${resp.status}`);
    }
    const raw = (await resp.json().catch(() => [])) as any;
    const list: any[] = Array.isArray(raw)
      ? raw
      : Array.isArray(raw?.entries)
        ? raw.entries
        : Array.isArray(raw?.events)
          ? raw.events
          : Array.isArray(raw?.audit_log)
            ? raw.audit_log
            : [];
    auditLogEntries.value = list.map((item, idx) => ({
      id: item.id || `${idx}`,
      timestamp: item.timestamp || item.created_at || item.at || '',
      action: item.action || item.event || item.operation || 'action',
      actor: item.actor || item.user || item.subject || 'system',
      outcome: item.outcome || item.result || item.status || 'ok',
      detail: item.detail || item.message || item.resource || undefined,
    }));
  } catch (err) {
    auditLogError.value = err instanceof Error ? err.message : String(err);
    auditLogEntries.value = [];
  } finally {
    loadingAuditLog.value = false;
  }
}

function toggleAuditLog(stationId: string) {
  auditLogOpen.value = !auditLogOpen.value;
  if (auditLogOpen.value) {
    void loadStationAuditLog(stationId);
  }
}

function formatAuditTime(ts: string): string {
  if (!ts) return '—';
  try {
    return new Date(ts).toLocaleString([], {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch {
    return ts;
  }
}

function openExternalLink(url?: string | null, ev?: Event) {
  const safe = safeHttpUrl(url);
  if (!safe) {
    ev?.preventDefault();
    return;
  }
  if (isAndroid) {
    ev?.preventDefault();
    openAuthBrowser(safe);
  }
}

const showAddHost = ref(false);
const showAddInfra = ref(false);
const addInfraTab = ref<'ssh' | 'provider' | 'connect'>('ssh');
const addInfraStep = ref(1);

type ConnectivityMethodKey = 'tailscale' | 'netbird' | 'lan' | 'public_port';

const wizardSteps = computed(() => {
  if (addInfraTab.value === 'ssh') {
    return [
      { id: 1, label: 'Type' },
      { id: 2, label: 'Target' },
      { id: 3, label: 'SSH Login' },
      { id: 4, label: 'Settings' },
      { id: 5, label: 'Connectivity' },
    ];
  }
  return [
    { id: 1, label: 'Type' },
    { id: 2, label: 'Details' },
    { id: 3, label: 'Connectivity' },
  ];
});

const wizardLastStep = computed(() => wizardSteps.value.length);

function openAddInfraWizard() {
  addStationMode.value = 'simple';
  addInfraStep.value = 1;
  addInfraOutput.value = null;
  creatingSshCred.value = false;
  showKeyPassphrase.value = false;
  showAddInfra.value = true;
  void app.refreshProjectSecrets().catch(() => {});
  void loadBitwardenHelpersIfReady();
}

function openAddOrchestratorWizard() {
  openAddInfraWizard();
  addStationMode.value = 'detailed';
  addInfraTab.value = 'provider';
  addInfraStep.value = 2;
}

const canSubmitSimple = computed(() => {
  if (!simpleForm.name.trim()) return false;
  if (simpleForm.method === 'ssh') {
    return Boolean(simpleForm.ssh_target.trim());
  }
  return Boolean(simpleForm.manual_endpoint.trim());
});

async function submitSimpleStation() {
  if (!canSubmitSimple.value || addInfraBusy.value) return;
  addInfraBusy.value = true;
  addInfraOutput.value = null;
  try {
    const mode: ManagedInfraMode =
      simpleForm.usage_style === 'isolated_vms' ? 'control_plane' : 'host_node';
    const allocation_mode: SessionAllocationMode =
      simpleForm.usage_style === 'isolated_vms' ? 'vm_per_session' : 'shared_host';
    const isTailscale = simpleForm.network === 'tailscale';
    const isNetbird = simpleForm.network === 'netbird';
    const isWireguard = simpleForm.network === 'wireguard';
    const isOpenPort = simpleForm.network === 'open_port';
    const connectivity: InfraConnectivityMode = isNetbird
      ? 'netbird'
      : isTailscale
        ? 'tailscale'
        : isWireguard
          ? 'lan_only'
          : 'public_port';

    if (simpleForm.method === 'manual') {
      const res = await app.connectInfra({
        name: simpleForm.name.trim(),
        endpoint: simpleForm.manual_endpoint.trim(),
        mode,
        auth_mode: 'oidc',
        use_account_oidc: true,
        connectivity,
        allocation_mode,
      });
      simpleForm.name = '';
      simpleForm.manual_endpoint = '';
      addInfraOutput.value = {
        ok: res.infra.health === 'healthy',
        title: `Connected Machine "${res.infra.name}"`,
        subtitle: `${res.infra.endpoint} · ${modeLabel(res.infra)}`,
        steps: [`Registered Machine at ${res.infra.endpoint}`, `Health: ${res.infra.health}`],
        infraId: res.infra.id,
      };
      return;
    }

    const useSecretKey = Boolean(simpleForm.ssh_secret_id);
    const res = await app.installInfraSsh({
      name: simpleForm.name.trim(),
      ssh_target: simpleForm.ssh_target.trim(),
      ssh_port: 22,
      ssh_auth_mode: useSecretKey ? 'ssh_key' : 'auto',
      ssh_secret_id: useSecretKey ? simpleForm.ssh_secret_id : null,
      infra_port: 8420,
      mode,
      auth_mode: 'oidc',
      use_account_oidc: true,
      connectivity,
      connectivity_methods: isNetbird
        ? ['netbird', 'lan']
        : isTailscale
          ? ['tailscale', 'lan']
          : isWireguard
            ? ['lan']
            : ['public_port', 'lan'],
      preferred_connectivity: isNetbird
        ? 'netbird'
        : isTailscale
          ? 'tailscale'
          : isWireguard
            ? 'lan'
            : 'public_port',
      enable_tailscale: isTailscale,
      tailscale_auto_install: isTailscale,
      tailscale_advertise_subnet: false,
      enable_netbird: isNetbird,
      netbird_auto_install: isNetbird,
      open_firewall_port: isOpenPort,
      public_url: isOpenPort ? simpleForm.public_url.trim() || null : null,
      allocation_mode,
      enable_ups: false,
    });
    simpleForm.name = '';
    simpleForm.ssh_target = '';
    simpleForm.public_url = '';
    void app.refreshProjectSecrets();
    const rawSteps = (res.install_output || '')
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
    const isOnline = res.infra.health === 'healthy';
    addInfraOutput.value = {
      ok: isOnline,
      title: isOnline
        ? `Machine "${res.infra.name}" installed & online`
        : res.infra.health === 'warning'
          ? `Machine "${res.infra.name}" installed — still starting`
          : `Machine "${res.infra.name}" registered — check SSH output`,
      subtitle: `${res.infra.endpoint} · ${modeLabel(res.infra)} · ${authLabel(res.infra.auth_mode)}`,
      steps: rawSteps.length > 0 ? rawSteps : ['Registered Machine record.'],
      manualCommand: isOnline ? null : res.install_command || null,
      token: res.pairing_token,
      tailscaleAuthUrl: res.tailscale_auth_url ?? null,
      tailscaleSubnet: res.tailscale_advertised_subnet ?? null,
      netbirdAuthUrl: res.netbird_auth_url ?? null,
      infraId: res.infra.id,
    };
  } catch (err) {
    app.addToast('danger', 'Add Machine failed', String(err));
  } finally {
    addInfraBusy.value = false;
  }
}

function chooseInfraConnectionType(type: 'ssh' | 'connect' | 'provider') {
  addInfraTab.value = type;
  addInfraOutput.value = null;
  creatingSshCred.value = false;
  addInfraStep.value = 2;
  if (type === 'ssh') {
    void app.refreshProjectSecrets().catch(() => {});
    void loadBitwardenHelpersIfReady();
  }
}

const canAdvanceWizard = computed(() => {
  if (addInfraStep.value === 1) return true;
  if (addInfraTab.value === 'ssh') {
    if (addInfraStep.value === 2) {
      return Boolean(sshInstallForm.name.trim() && sshInstallForm.ssh_target.trim());
    }
    if (addInfraStep.value === 3) {
      if (creatingSshCred.value) return false;
      if (sshInstallForm.ssh_auth_mode === 'ssh_key') {
        return Boolean(sshInstallForm.ssh_secret_id);
      }
      if (sshInstallForm.ssh_auth_mode === 'password') {
        return Boolean(sshInstallForm.ssh_password);
      }
      return true;
    }
    if (addInfraStep.value === 5) {
      return sshInstallForm.connectivity_methods.length > 0;
    }
    return true;
  }
  if (addInfraTab.value === 'connect') {
    if (addInfraStep.value === 2) {
      return Boolean(connectForm.name.trim() && connectForm.endpoint.trim());
    }
    return true;
  }
  if (addInfraTab.value === 'provider') {
    if (addInfraStep.value === 2) {
      return Boolean(providerInstallForm.name.trim());
    }
    return true;
  }
  return true;
});

function nextWizardStep() {
  if (!canAdvanceWizard.value) {
    if (addInfraTab.value === 'ssh' && addInfraStep.value === 2) {
      app.addToast('warning', 'Enter Machine Name and SSH Target to continue');
    } else if (addInfraTab.value === 'ssh' && addInfraStep.value === 3) {
      if (creatingSshCred.value) {
        app.addToast('warning', 'Save your new SSH credential first (or click Cancel)');
      } else if (sshInstallForm.ssh_auth_mode === 'password') {
        app.addToast('warning', 'Enter your SSH password to continue');
      } else {
        app.addToast('warning', 'Select an SSH credential from your vaults or create a new one');
      }
    } else if (addInfraTab.value === 'connect' && addInfraStep.value === 2) {
      app.addToast('warning', 'Enter Machine Name and Endpoint URL to continue');
    } else if (addInfraTab.value === 'provider' && addInfraStep.value === 2) {
      app.addToast('warning', 'Enter Machine Name to continue');
    }
    return;
  }
  if (addInfraStep.value < wizardLastStep.value) {
    addInfraStep.value += 1;
  }
}

function prevWizardStep() {
  if (addInfraStep.value > 1) {
    addInfraStep.value -= 1;
  }
}

function toggleSshConnectivityMethod(method: ConnectivityMethodKey) {
  const cur = sshInstallForm.connectivity_methods;
  if (cur.includes(method)) {
    if (cur.length <= 1) {
      app.addToast('info', 'At least one connectivity method must stay enabled');
      return;
    }
    sshInstallForm.connectivity_methods = cur.filter((m) => m !== method);
    if (sshInstallForm.preferred_connectivity === method) {
      sshInstallForm.preferred_connectivity = sshInstallForm.connectivity_methods[0];
    }
  } else {
    sshInstallForm.connectivity_methods = [...cur, method];
  }
  sshInstallForm.connectivity =
    sshInstallForm.preferred_connectivity === 'netbird'
      ? 'netbird'
      : sshInstallForm.preferred_connectivity === 'tailscale'
        ? 'tailscale'
        : sshInstallForm.preferred_connectivity === 'public_port'
          ? 'public_port'
          : 'lan_only';
}

function setPreferredSshConnectivity(method: ConnectivityMethodKey) {
  if (!sshInstallForm.connectivity_methods.includes(method)) {
    sshInstallForm.connectivity_methods = [...sshInstallForm.connectivity_methods, method];
  }
  sshInstallForm.preferred_connectivity = method;
  sshInstallForm.connectivity =
    method === 'netbird'
      ? 'netbird'
      : method === 'tailscale'
        ? 'tailscale'
        : method === 'public_port'
          ? 'public_port'
          : 'lan_only';
}

function connectivityMethodLabel(m: ConnectivityMethodKey): string {
  if (m === 'netbird') return 'NetBird';
  if (m === 'tailscale') return 'Tailscale';
  if (m === 'public_port') return 'Public Port';
  return 'LAN';
}
const showSimTools = ref(false);
const busySample = ref(false);
const busyHostId = ref<string | null>(null);
const busyLocalInfra = ref(false);
const busyInfraId = ref<string | null>(null);
const inspectingNodeId = ref<string | null>(null);
const inspectingHostId = ref<string | null>(null);
const inspectingInfraId = ref<string | null>(null);
const remoteConfigJson = ref('');
const remoteConfigObj = ref<Record<string, any> | null>(null);
const loadingRemoteConfig = ref(false);
const savingRemoteConfig = ref(false);
const inviteUserInput = ref('');
const inviteUserRole = ref<'member' | 'admin'>('member');
const customOidcIssuerInput = ref('');
const infraUpdateBusy = ref(false);
const infraUpdateStatus = ref<{ ok: boolean; status?: string; message?: string; method?: string } | null>(null);
const isInspectingInfraUpdating = computed(() => {
  const inf = inspectingInfra.value;
  if (!inf) return infraUpdateBusy.value;
  return (
    infraUpdateBusy.value ||
    resolveInfraRowUpdateState({
      updatingEntry: app.updatingInfras[inf.id],
      metadataUpdateState: inf.metadata?.update_state ?? null,
      metadataUpdateStartedAt: inf.metadata?.update_started_at ?? null,
    }).updating
  );
});

interface InfraAccessUser {
  identifier: string;
  kind: 'email' | 'subject';
  role: 'admin' | 'member';
}

const OAUTH_PROVIDER_PRESETS: Array<{ id: string; label: string; issuer: string; isGithub?: boolean }> = [
  { id: 'google', label: 'Google', issuer: 'https://accounts.google.com' },
  { id: 'github', label: 'GitHub OAuth', issuer: '', isGithub: true },
  { id: 'gitlab', label: 'GitLab', issuer: 'https://gitlab.com' },
  { id: 'microsoft', label: 'Microsoft Entra', issuer: 'https://login.microsoftonline.com/common/v2.0' },
];

const infraAccessUsers = computed<InfraAccessUser[]>(() => {
  const oidc = remoteConfigObj.value?.auth?.oidc;
  if (!oidc) return [];
  const adminEmails: string[] = Array.isArray(oidc.admin_emails) ? oidc.admin_emails : [];
  const adminSubs: string[] = Array.isArray(oidc.admin_subjects) ? oidc.admin_subjects : [];
  const allowedEmails: string[] = Array.isArray(oidc.allowed_emails) ? oidc.allowed_emails : [];
  const allowedSubs: string[] = Array.isArray(oidc.allowed_subjects) ? oidc.allowed_subjects : [];
  const hasExplicitAdmins =
    adminEmails.length > 0 || adminSubs.length > 0 || (Array.isArray(oidc.admin_groups) && oidc.admin_groups.length > 0);

  const users: InfraAccessUser[] = [];
  const seen = new Set<string>();
  const push = (id: string, kind: 'email' | 'subject', role: 'admin' | 'member') => {
    const key = `${kind}:${id.toLowerCase()}`;
    if (!id.trim() || seen.has(key)) return;
    seen.add(key);
    users.push({ identifier: id.trim(), kind, role });
  };
  adminEmails.forEach((e) => push(e, 'email', 'admin'));
  adminSubs.forEach((s) => push(s, 'subject', 'admin'));
  allowedEmails.forEach((e) => push(e, 'email', hasExplicitAdmins ? 'member' : 'admin'));
  allowedSubs.forEach((s) => push(s, 'subject', hasExplicitAdmins ? 'member' : 'admin'));
  return users;
});

function isOauthProviderEnabled(presetId: string): boolean {
  const oidc = remoteConfigObj.value?.auth?.oidc;
  if (!oidc) return false;
  if (presetId === 'github') {
    return Boolean(
      oidc.allow_github_oauth ||
        (Array.isArray(oidc.trusted_providers) &&
          oidc.trusted_providers.some((p: any) => p.enabled !== false && p.provider === 'github'))
    );
  }
  const preset = OAUTH_PROVIDER_PRESETS.find((p) => p.id === presetId);
  const primary = String(oidc.issuer_url || '').toLowerCase();
  if (preset && preset.issuer && primary.startsWith(preset.issuer.toLowerCase())) return true;
  return Boolean(
    Array.isArray(oidc.trusted_providers) &&
      oidc.trusted_providers.some((p: any) => p.enabled !== false && p.provider === presetId)
  );
}

async function pushRemoteConfigObj(nextObj: Record<string, any>) {
  if (!inspectingInfra.value) return;
  savingRemoteConfig.value = true;
  try {
    await app.putInfraRemoteConfig(inspectingInfra.value.id, nextObj);
    remoteConfigObj.value = nextObj;
    remoteConfigJson.value = JSON.stringify(nextObj, null, 2);
  } catch (err) {
    app.addToast('danger', 'Failed to update Machine settings', String(err));
  } finally {
    savingRemoteConfig.value = false;
  }
}

function ensureOidcConfig(cfg: Record<string, any>): Record<string, any> {
  if (!cfg.auth) cfg.auth = { mode: 'oidc' };
  if (!cfg.auth.oidc) {
    cfg.auth.oidc = {
      issuer_url: 'https://accounts.google.com',
      client_id: 'metrodeck-client',
      admin_groups: [],
      admin_subjects: [],
      admin_emails: [],
      allowed_subjects: [],
      allowed_emails: [],
      trusted_providers: [],
      allow_github_oauth: false,
    };
  }
  const oidc = cfg.auth.oidc;
  oidc.admin_emails = Array.isArray(oidc.admin_emails) ? [...oidc.admin_emails] : [];
  oidc.admin_subjects = Array.isArray(oidc.admin_subjects) ? [...oidc.admin_subjects] : [];
  oidc.allowed_emails = Array.isArray(oidc.allowed_emails) ? [...oidc.allowed_emails] : [];
  oidc.allowed_subjects = Array.isArray(oidc.allowed_subjects) ? [...oidc.allowed_subjects] : [];
  oidc.trusted_providers = Array.isArray(oidc.trusted_providers) ? [...oidc.trusted_providers] : [];
  // Migrate legacy single-owner allowlist into explicit admins before adding members so owner never loses admin!
  if (
    oidc.admin_emails.length === 0 &&
    oidc.admin_subjects.length === 0 &&
    (oidc.allowed_emails.length > 0 || oidc.allowed_subjects.length > 0)
  ) {
    oidc.admin_emails = [...oidc.allowed_emails];
    oidc.admin_subjects = [...oidc.allowed_subjects];
  }
  return oidc;
}

async function addInfraAccessUser() {
  const val = inviteUserInput.value.trim();
  if (!val || !remoteConfigObj.value) return;
  const next = JSON.parse(JSON.stringify(remoteConfigObj.value));
  const oidc = ensureOidcConfig(next);
  const isEmail = val.includes('@');
  if (inviteUserRole.value === 'admin') {
    const arr = isEmail ? oidc.admin_emails : oidc.admin_subjects;
    if (!arr.some((x: string) => x.toLowerCase() === val.toLowerCase())) arr.push(val);
  } else {
    const arr = isEmail ? oidc.allowed_emails : oidc.allowed_subjects;
    if (!arr.some((x: string) => x.toLowerCase() === val.toLowerCase())) arr.push(val);
    // Ensure not in admin lists
    if (isEmail) oidc.admin_emails = oidc.admin_emails.filter((x: string) => x.toLowerCase() !== val.toLowerCase());
    else oidc.admin_subjects = oidc.admin_subjects.filter((x: string) => x.toLowerCase() !== val.toLowerCase());
  }
  inviteUserInput.value = '';
  await pushRemoteConfigObj(next);
}

async function toggleInfraUserRole(u: InfraAccessUser) {
  if (!remoteConfigObj.value) return;
  const next = JSON.parse(JSON.stringify(remoteConfigObj.value));
  const oidc = ensureOidcConfig(next);
  const match = (x: string) => x.toLowerCase() === u.identifier.toLowerCase();
  if (u.role === 'admin') {
    // Demote to sandboxed member (prevent removing last admin!)
    const totalAdmins = oidc.admin_emails.length + oidc.admin_subjects.length;
    if (totalAdmins <= 1) {
      app.addToast('warning', 'Cannot demote the only Admin on this Machine');
      return;
    }
    if (u.kind === 'email') {
      oidc.admin_emails = oidc.admin_emails.filter((x: string) => !match(x));
      if (!oidc.allowed_emails.some(match)) oidc.allowed_emails.push(u.identifier);
    } else {
      oidc.admin_subjects = oidc.admin_subjects.filter((x: string) => !match(x));
      if (!oidc.allowed_subjects.some(match)) oidc.allowed_subjects.push(u.identifier);
    }
  } else {
    // Promote to Admin
    if (u.kind === 'email') {
      if (!oidc.admin_emails.some(match)) oidc.admin_emails.push(u.identifier);
    } else {
      if (!oidc.admin_subjects.some(match)) oidc.admin_subjects.push(u.identifier);
    }
  }
  await pushRemoteConfigObj(next);
}

async function removeInfraAccessUser(u: InfraAccessUser) {
  if (!remoteConfigObj.value) return;
  const next = JSON.parse(JSON.stringify(remoteConfigObj.value));
  const oidc = ensureOidcConfig(next);
  const match = (x: string) => x.toLowerCase() === u.identifier.toLowerCase();
  if (u.role === 'admin' && oidc.admin_emails.length + oidc.admin_subjects.length <= 1) {
    app.addToast('warning', 'Cannot remove the last Admin — add another Admin first');
    return;
  }
  if (u.kind === 'email') {
    oidc.admin_emails = oidc.admin_emails.filter((x: string) => !match(x));
    oidc.allowed_emails = oidc.allowed_emails.filter((x: string) => !match(x));
  } else {
    oidc.admin_subjects = oidc.admin_subjects.filter((x: string) => !match(x));
    oidc.allowed_subjects = oidc.allowed_subjects.filter((x: string) => !match(x));
  }
  await pushRemoteConfigObj(next);
}

async function toggleOauthProvider(preset: { id: string; label: string; issuer: string; isGithub?: boolean }) {
  if (!remoteConfigObj.value) return;
  const next = JSON.parse(JSON.stringify(remoteConfigObj.value));
  const oidc = ensureOidcConfig(next);
  if (preset.isGithub) {
    oidc.allow_github_oauth = !isOauthProviderEnabled('github');
    oidc.trusted_providers = oidc.trusted_providers.filter((p: any) => p.provider !== 'github');
    if (oidc.allow_github_oauth) {
      oidc.trusted_providers.push({ provider: 'github', issuer_url: '', enabled: true });
    }
  } else {
    const currently = isOauthProviderEnabled(preset.id);
    const isPrimary = String(oidc.issuer_url || '').toLowerCase().startsWith(preset.issuer.toLowerCase());
    if (isPrimary && currently) {
      app.addToast('info', `${preset.label} is the primary OIDC issuer on this Machine`);
      return;
    }
    oidc.trusted_providers = oidc.trusted_providers.filter((p: any) => p.provider !== preset.id);
    if (!currently) {
      oidc.trusted_providers.push({
        provider: preset.id,
        issuer_url: preset.issuer,
        enabled: true,
      });
    }
  }
  await pushRemoteConfigObj(next);
}

async function addCustomOidcIssuer() {
  const url = customOidcIssuerInput.value.trim();
  if (!url || !remoteConfigObj.value) return;
  const next = JSON.parse(JSON.stringify(remoteConfigObj.value));
  const oidc = ensureOidcConfig(next);
  oidc.trusted_providers.push({
    provider: 'custom_oidc',
    issuer_url: url,
    enabled: true,
  });
  customOidcIssuerInput.value = '';
  await pushRemoteConfigObj(next);
}

async function saveInfraUpdatePolicy(patch: { auto_update?: boolean; allow_client_ping_update?: boolean; github_repo?: string }) {
  if (!remoteConfigObj.value) return;
  const next = JSON.parse(JSON.stringify(remoteConfigObj.value));
  next.update_policy = {
    auto_update: false,
    allow_client_ping_update: true,
    channel: 'stable',
    github_repo: 'AlwaysOverScope/metrodeck',
    check_interval_minutes: 60,
    ...(next.update_policy ?? {}),
    ...patch,
  };
  await pushRemoteConfigObj(next);
}

async function runInfraUpdateNow(infraId: string, preferSshPush = false) {
  infraUpdateBusy.value = true;
  infraUpdateStatus.value = null;
  try {
    const res = await app.triggerInfraUpdate(infraId, {
      auto_restart: true,
      prefer_ssh_push: preferSshPush,
    });
    infraUpdateStatus.value = {
      ok: Boolean(res.ok),
      status: res.result?.status,
      message: res.result?.message,
      method: res.method,
    };
  } catch (err) {
    infraUpdateStatus.value = { ok: false, message: String(err) };
    app.addToast('danger', 'Machine update failed', String(err));
  } finally {
    infraUpdateBusy.value = false;
  }
}
const latestLocalToken = ref<string | null>(null);
const copiedText = ref<string | null>(null);
const localOidcIssuer = ref('');
const localOidcClientId = ref('');
const localPublicUrl = ref('');

// 1-Click Tailscale setup state (Local PC & Remote SSH Infras)
const showLocalTsSetup = ref(false);
const localTsBusy = ref(false);
const localTsResult = ref<SetupTailscaleResponse | null>(null);
const localTsForm = reactive({
  install_windows_client: false,
  advertise_lan_subnet: false,
  auth_key: '',
  sudo_password: '',
});

const showInfraTsSetup = ref(false);
const infraTsBusy = ref(false);
const infraTsResult = ref<SetupTailscaleResponse | null>(null);
const infraTsForm = reactive({
  advertise_lan_subnet: true,
  custom_routes: '',
  auth_key: '',
  sudo_password: '',
  enable_ssh: false,
});

// 1-Click NetBird setup state (Local PC & Remote SSH Infras)
const showLocalNbSetup = ref(false);
const localNbBusy = ref(false);
const localNbResult = ref<SetupNetbirdResponse | null>(null);
const localNbForm = reactive({
  install_windows_client: false,
  setup_key: '',
  management_url: '',
  sudo_password: '',
});

const showInfraNbSetup = ref(false);
const infraNbBusy = ref(false);
const infraNbResult = ref<SetupNetbirdResponse | null>(null);
const infraNbForm = reactive({
  setup_key: '',
  management_url: '',
  sudo_password: '',
});

watch(inspectingInfraId, () => {
  showInfraTsSetup.value = false;
  infraTsResult.value = null;
  infraTsForm.sudo_password = '';
  infraTsForm.auth_key = '';
  showInfraNbSetup.value = false;
  infraNbResult.value = null;
  infraNbForm.sudo_password = '';
  infraNbForm.setup_key = '';
});

async function runLocalTailscaleSetup() {
  localTsBusy.value = true;
  try {
    const res = await app.setupLocalTailscale({
      install_windows_client: localTsForm.install_windows_client,
      advertise_lan_subnet: localTsForm.advertise_lan_subnet,
      auth_key: localTsForm.auth_key.trim() || null,
      sudo_password: localTsForm.sudo_password || null,
    });
    localTsResult.value = res;
    localTsForm.sudo_password = '';
    localTsForm.auth_key = '';
  } catch (err) {
    app.addToast('danger', 'Local Tailscale setup failed', String(err));
  } finally {
    localTsBusy.value = false;
  }
}

async function runInfraTailscaleSetup(infraId: string) {
  infraTsBusy.value = true;
  try {
    const res = await app.setupInfraTailscale(infraId, {
      advertise_lan_subnet: infraTsForm.advertise_lan_subnet,
      custom_routes: infraTsForm.custom_routes.trim() || null,
      auth_key: infraTsForm.auth_key.trim() || null,
      sudo_password: infraTsForm.sudo_password || null,
      enable_ssh: infraTsForm.enable_ssh,
    });
    infraTsResult.value = res;
    infraTsForm.sudo_password = '';
    infraTsForm.auth_key = '';
  } catch (err) {
    app.addToast('danger', 'Remote Tailscale setup failed', String(err));
  } finally {
    infraTsBusy.value = false;
  }
}

async function runLocalNetbirdSetup() {
  localNbBusy.value = true;
  try {
    const res = await app.setupLocalNetbird({
      install_windows_client: localNbForm.install_windows_client,
      setup_key: localNbForm.setup_key.trim() || null,
      management_url: localNbForm.management_url.trim() || null,
      sudo_password: localNbForm.sudo_password || null,
    });
    localNbResult.value = res;
    localNbForm.sudo_password = '';
    localNbForm.setup_key = '';
  } catch (err) {
    app.addToast('danger', 'Local NetBird setup failed', String(err));
  } finally {
    localNbBusy.value = false;
  }
}

async function runInfraNetbirdSetup(infraId: string) {
  infraNbBusy.value = true;
  try {
    const res = await app.setupInfraNetbird(infraId, {
      setup_key: infraNbForm.setup_key.trim() || null,
      management_url: infraNbForm.management_url.trim() || null,
      sudo_password: infraNbForm.sudo_password || null,
    });
    infraNbResult.value = res;
    infraNbForm.sudo_password = '';
    infraNbForm.setup_key = '';
  } catch (err) {
    app.addToast('danger', 'Remote NetBird setup failed', String(err));
  } finally {
    infraNbBusy.value = false;
  }
}

// 1-Click Add Infra forms
const addInfraBusy = ref(false);
const addInfraOutput = ref<{
  ok: boolean;
  title: string;
  subtitle?: string;
  steps: string[];
  detail?: string;
  manualCommand?: string | null;
  token?: string | null;
  tailscaleAuthUrl?: string | null;
  tailscaleSubnet?: string | null;
  netbirdAuthUrl?: string | null;
  infraId?: string;
} | null>(null);

const connectForm = reactive({
  name: '',
  endpoint: 'http://192.168.1.50:8420',
  mode: 'host_node' as ManagedInfraMode,
  auth_mode: 'oidc' as InfraAuthMode,
  use_account_oidc: true,
  connectivity: 'tailscale' as InfraConnectivityMode,
  auth_token: '',
  allocation_mode: 'shared_host' as SessionAllocationMode,
  oidc_issuer: '',
  oidc_client_id: '',
});

const sshInstallForm = reactive({
  name: '',
  ssh_target: 'ubuntu@192.168.1.50',
  ssh_port: 22,
  ssh_auth_mode: 'ssh_key' as 'ssh_key' | 'password' | 'auto',
  ssh_secret_id: '',
  ssh_key_path: '',
  ssh_private_key: '',
  ssh_key_name: '',
  ssh_key_passphrase: '',
  ssh_password: '',
  save_ssh_key_to_vault: true,
  ssh_key_vault_source: 'local_vault' as SecretSource,
  ssh_key_vault_target: '',
  ssh_external_ref: '',
  bootstrap_ssh_key: true,
  infra_port: 8420,
  mode: 'host_node' as ManagedInfraMode,
  auth_mode: 'oidc' as InfraAuthMode,
  use_account_oidc: true,
  connectivity: 'tailscale' as InfraConnectivityMode,
  connectivity_methods: ['tailscale', 'lan'] as ConnectivityMethodKey[],
  preferred_connectivity: 'tailscale' as ConnectivityMethodKey,
  tailscale_endpoint: '',
  tailscale_auto_install: false,
  tailscale_advertise_subnet: true,
  tailscale_auth_key: '',
  netbird_endpoint: '',
  netbird_auto_install: false,
  netbird_setup_key: '',
  netbird_management_url: '',
  sudo_password: '',
  lan_endpoint: '',
  public_url: '',
  allocation_mode: 'shared_host' as SessionAllocationMode,
  enable_ups: false,
  oidc_issuer: '',
  oidc_client_id: '',
  oidc_admin_email: '',
  oidc_allowed_members: '',
  oidc_allowed_domains: '',
});

const showSshPassword = ref(false);
const showKeyPassphrase = ref(false);
const creatingSshCred = ref(false);
const createCredMode = ref<'key' | 'vault_ref'>('key');
const createCredRefSource = ref<SecretSource>('bitwarden');
const linkingSshKey = ref(false);
const linkingBwsKey = ref<string | null>(null);
const sshKeyFileInput = ref<HTMLInputElement | null>(null);
const bwsProjects = ref<Array<{ id: string; name: string }>>([]);
const bwsSecrets = ref<Array<{ id: string; key: string; ref_by_key: string; ref_by_id: string }>>([]);
const loadingBwsMeta = ref(false);

const vaultSshKeys = computed(() =>
  app.projectSecrets.filter((s) => s.kind === 'ssh_key')
);

const selectedVaultSshKey = computed(
  () => vaultSshKeys.value.find((k) => k.id === sshInstallForm.ssh_secret_id) ?? null
);

const unlinkedBitwardenSecrets = computed(() =>
  app.bitwardenSmSecrets.filter(
    (s) => !vaultSshKeys.value.some((k) => k.external_ref === s.ref_by_key || k.external_ref === s.ref_by_id)
  )
);

function vaultSourceBadge(src: SecretSource): string {
  switch (src) {
    case 'bitwarden':
      return 'Bitwarden';
    case 'one_password':
      return '1Password';
    case 'hashicorp_vault':
      return 'HashiCorp Vault';
    case 'infisical':
      return 'Infisical';
    case 'host_env':
      return 'Host Env';
    default:
      return 'Local Vault';
  }
}

function externalRefPlaceholder(src: SecretSource): string {
  switch (src) {
    case 'one_password':
      return 'op://Private/Server SSH Key/private_key';
    case 'hashicorp_vault':
      return 'vault://secret/metrodeck/prod#ssh_key';
    case 'infisical':
      return 'infisical://prod/SSH_PRIVATE_KEY';
    case 'host_env':
      return 'env://PROD_SSH_KEY';
    default:
      return 'bws://<secret-key-or-id> or bw://Item#notes';
  }
}

const selectedSshCredentialLabel = computed(() => {
  if (sshInstallForm.ssh_auth_mode === 'password') {
    return 'One-time Password';
  }
  if (sshInstallForm.ssh_auth_mode === 'auto') {
    return 'Host Default (~/.ssh)';
  }
  if (selectedVaultSshKey.value) {
    return `${selectedVaultSshKey.value.name} (${vaultSourceBadge(selectedVaultSshKey.value.source)})`;
  }
  return 'Not selected';
});

const canSaveNewCredential = computed(() => {
  if (linkingSshKey.value) return false;
  if (createCredMode.value === 'vault_ref') {
    return Boolean(sshInstallForm.ssh_external_ref.trim());
  }
  return Boolean(sshInstallForm.ssh_private_key.trim());
});

function selectVaultCredential(secretId: string) {
  sshInstallForm.ssh_auth_mode = 'ssh_key';
  sshInstallForm.ssh_secret_id = secretId;
  sshInstallForm.ssh_private_key = '';
  sshInstallForm.ssh_key_path = '';
  creatingSshCred.value = false;
}

async function selectBitwardenSecretCard(sec: {
  id: string;
  key: string;
  ref_by_key: string;
  ref_by_id: string;
}) {
  if (linkingBwsKey.value) return;
  linkingBwsKey.value = sec.key;
  try {
    const linked = await app.linkBitwardenSecretToVault(sec, {
      kind: 'ssh_key',
      owner_project_id: null,
    });
    selectVaultCredential(linked.id);
  } catch (err) {
    app.addToast('danger', 'Failed to link Bitwarden credential', String(err));
  } finally {
    linkingBwsKey.value = null;
  }
}

function selectAlternativeAuth(mode: 'password' | 'auto') {
  sshInstallForm.ssh_auth_mode = mode;
  sshInstallForm.ssh_secret_id = '';
  creatingSshCred.value = false;
}

function openCreateSshCredential() {
  createCredMode.value = 'key';
  sshInstallForm.ssh_private_key = '';
  sshInstallForm.ssh_external_ref = '';
  if (!sshInstallForm.ssh_key_name.trim() && sshInstallForm.name.trim()) {
    sshInstallForm.ssh_key_name = `${sshInstallForm.name.trim()} SSH Key`;
  }
  creatingSshCred.value = true;
  void loadBitwardenHelpersIfReady();
}

function cancelCreateSshCredential() {
  creatingSshCred.value = false;
  sshInstallForm.ssh_private_key = '';
  sshInstallForm.ssh_external_ref = '';
}

const vaultDestLabel = computed(() => vaultSourceBadge(sshInstallForm.ssh_key_vault_source));

async function loadBitwardenHelpersIfReady() {
  if (loadingBwsMeta.value) return;
  loadingBwsMeta.value = true;
  try {
    await app.refreshBitwardenStatus().catch(() => null);
    if (app.bitwardenStatus?.connected || app.bitwardenStatus?.unlocked) {
      const [projRes, secRes] = await Promise.all([
        app.listBitwardenSmProjects().catch(() => ({ ok: false, projects: [] })),
        app.listBitwardenSmSecrets().catch(() => ({ ok: false, secrets: [] })),
      ]);
      bwsProjects.value = projRes.projects ?? [];
      bwsSecrets.value = secRes.secrets ?? [];
      if (
        sshInstallForm.ssh_key_vault_source === 'bitwarden' &&
        !sshInstallForm.ssh_key_vault_target &&
        bwsProjects.value.length > 0
      ) {
        sshInstallForm.ssh_key_vault_target = bwsProjects.value[0].id;
      }
    }
  } finally {
    loadingBwsMeta.value = false;
  }
}

watch(
  () => [showAddInfra.value, addInfraTab.value, sshInstallForm.ssh_key_vault_source] as const,
  ([open, tab, src]) => {
    if (open && tab === 'ssh' && (src === 'bitwarden' || bwsProjects.value.length === 0)) {
      void loadBitwardenHelpersIfReady();
    }
  }
);

function handleSshKeyFilePicked(ev: Event) {
  const input = ev.target as HTMLInputElement | null;
  const file = input?.files?.[0];
  if (!file) return;
  const reader = new FileReader();
  reader.onload = () => {
    const text = typeof reader.result === 'string' ? reader.result : '';
    const trimmed = text.trim();
    if (
      /^(ssh-(ed25519|rsa|dss)|ecdsa-sha2-)\s+/i.test(trimmed) ||
      file.name.toLowerCase().endsWith('.pub')
    ) {
      app.addToast(
        'warning',
        'That looks like a public key (.pub)',
        'Please select the matching private key file without .pub (e.g. id_ed25519 or id_rsa).'
      );
      return;
    }
    sshInstallForm.ssh_private_key = text;
    if (!sshInstallForm.ssh_key_name.trim()) {
      sshInstallForm.ssh_key_name = file.name.replace(/\.(pem|key)$/i, '');
    }
  };
  reader.readAsText(file);
  if (input) input.value = '';
}

async function saveNewSshCredential() {
  const rawPem = sshInstallForm.ssh_private_key.trim();
  const extRef = sshInstallForm.ssh_external_ref.trim();

  if (createCredMode.value === 'vault_ref') {
    if (!extRef) {
      app.addToast('warning', 'Select or enter a vault reference URI first');
      return;
    }
    linkingSshKey.value = true;
    try {
      const inferredSource: SecretSource = extRef.startsWith('op://')
        ? 'one_password'
        : extRef.startsWith('vault://')
          ? 'hashicorp_vault'
          : extRef.startsWith('infisical://')
            ? 'infisical'
            : extRef.startsWith('env://')
              ? 'host_env'
              : extRef.startsWith('bws://') || extRef.startsWith('bw://')
                ? 'bitwarden'
                : createCredRefSource.value;
      const keyName =
        sshInstallForm.ssh_key_name.trim() ||
        (sshInstallForm.name.trim()
          ? `${sshInstallForm.name.trim()} SSH Key`
          : `SSH Key (${sshInstallForm.ssh_target.trim() || 'vault'})`);
      const res = await app.createProjectSecret({
        name: keyName,
        description: `Vault SSH credential for ${sshInstallForm.ssh_target.trim() || 'SSH install'}`,
        kind: 'ssh_key',
        source: inferredSource,
        external_ref: extRef,
        injection_mode: 'host_broker_only',
        ssh_host_hint: sshInstallForm.ssh_target.trim() || null,
      });
      if (res?.secret?.id) {
        selectVaultCredential(res.secret.id);
        sshInstallForm.ssh_external_ref = '';
        sshInstallForm.ssh_key_name = '';
      }
    } catch (err) {
      app.addToast('danger', 'Failed to save vault credential', String(err));
    } finally {
      linkingSshKey.value = false;
    }
    return;
  }

  if (!rawPem) {
    app.addToast('warning', 'Upload a key file or paste a private key first');
    return;
  }
  linkingSshKey.value = true;
  try {
    const keyName =
      sshInstallForm.ssh_key_name.trim() ||
      (sshInstallForm.name.trim()
        ? `${sshInstallForm.name.trim()} SSH Key`
        : `SSH Key (${sshInstallForm.ssh_target.trim() || 'host'})`);
    const res = await app.pushExternalSecret({
      name: keyName,
      description: `Host-brokered SSH credential for ${sshInstallForm.ssh_target.trim() || 'SSH install'}`,
      kind: 'ssh_key',
      source: sshInstallForm.ssh_key_vault_source,
      value: rawPem,
      external_target: sshInstallForm.ssh_key_vault_target.trim() || null,
      injection_mode: 'host_broker_only',
      ssh_host_hint: sshInstallForm.ssh_target.trim() || null,
    });
    if (res?.secret?.id) {
      selectVaultCredential(res.secret.id);
      sshInstallForm.ssh_private_key = '';
      sshInstallForm.ssh_key_name = '';
      sshInstallForm.ssh_key_path = '';
    }
  } catch (err) {
    app.addToast('danger', `Failed to save SSH credential to ${vaultDestLabel.value}`, String(err));
  } finally {
    linkingSshKey.value = false;
  }
}

const providerInstallForm = reactive({
  name: '',
  provider: 'proxmox',
  mode: 'control_plane' as ManagedInfraMode,
  auth_mode: 'oidc' as InfraAuthMode,
  use_account_oidc: true,
  connectivity: 'tailscale' as InfraConnectivityMode,
  netbird_setup_key: '',
  netbird_management_url: '',
  public_url: '',
  allocation_mode: 'vm_per_session' as SessionAllocationMode,
  endpoint: 'https://proxmox.lan:8006/api2/json',
  region: 'nyc3',
  template_or_image: 'ubuntu-24.04-metrodeck-infra',
  api_token: '',
  oidc_issuer: '',
  oidc_client_id: '',
});

const inspectingInfra = computed(
  () => app.managedInfras.find((i) => i.id === inspectingInfraId.value) ?? null
);

const isLocalMachineHosted = computed(() => Boolean(app.localInfra?.config.enabled));

const localPcInfra = computed(
  () => app.managedInfras.find((i) => i.id === 'local-pc') ?? null
);

/**
 * External/remote machines shown in "Direct Machines" and "VM Orchestrators".
 * On Desktop, "This Machine" (`local-pc` and this machine's own unique `host-<machine_id>`
 * peer record) stays in its dedicated "This Machine" section, while all other same-account
 * Mac/PC/Linux peer machines appear automatically under "Direct Machines".
 */
const remoteManagedInfras = computed(() => {
  if (isAndroid) {
    const hasUniqueHosts = app.managedInfras.some((i) => i.id !== 'local-pc');
    const filtered = hasUniqueHosts
      ? app.managedInfras.filter((i) => i.id !== 'local-pc')
      : app.managedInfras;
    return dedupeManagedInfrasByHost(filtered, app.infraLiveEndpoints);
  }
  return dedupeManagedInfrasByHost(
    app.managedInfras.filter((i) => !isSelfDesktopMachineInfra(i, app.localInfra)),
    app.infraLiveEndpoints
  );
});

const syncingDirectMachines = ref(false);

async function syncDirectMachinesNow() {
  if (syncingDirectMachines.value) return;
  syncingDirectMachines.value = true;
  try {
    if (app.cloudSession) {
      await app.syncFromGoogleDrive(true).catch(() => null);
      await app.pushCloudBundleToDrive(true).catch(() => false);
      await app.syncFromGoogleDrive(true).catch(() => null);
    }
    await app.refreshAll(true);
    for (const inf of directMachineInfras.value) {
      void app.probeManagedInfra(inf.id).catch(() => null);
    }
  } finally {
    syncingDirectMachines.value = false;
  }
}

async function onLocalComputePolicyUpdated() {
  await app.refreshAll(true);
  if (app.cloudSession) {
    void app.pushCloudBundleToDrive(true).catch(() => null);
  }
}

const VM_ORCHESTRATOR_DRIVERS = new Set([
  'proxmox',
  'docker',
  'podman',
  'digitalocean',
  'digital_ocean',
  'cloud_vm',
  'kubernetes',
  'k8s',
  'firecracker',
  'qemu',
  'libvirt',
]);

function isVmOrchestratorInfra(
  inf: Pick<ManagedInfraSpec, 'mode' | 'allocation_mode' | 'drivers'>
): boolean {
  if (inf.mode === 'local_hosted') return false;
  if (inf.allocation_mode && inf.allocation_mode !== 'shared_host') return true;
  return (inf.drivers ?? []).some((d) =>
    VM_ORCHESTRATOR_DRIVERS.has(d.trim().toLowerCase())
  );
}

const directMachineInfras = computed(() =>
  remoteManagedInfras.value.filter((i) => !isVmOrchestratorInfra(i))
);

const vmOrchestratorInfras = computed(() =>
  remoteManagedInfras.value.filter((i) => isVmOrchestratorInfra(i))
);

interface LocalSubHostCard {
  id: string;
  name: string;
  subtitle: string;
  osKind: 'wsl' | 'windows' | 'macos' | 'linux';
  badge: string;
  badgeClass: string;
  tags: string[];
  detail: string;
}

const localMachineSubHosts = computed<LocalSubHostCard[]>(() => {
  const env = app.hostEnvironments;
  const cards: LocalSubHostCard[] = [];
  const os = (env?.daemon_os || '').toLowerCase();

  // 1. WSL2 host(s)
  if (os === 'wsl' || env?.wsl_available) {
    const activeDistro = env?.current_wsl_distro?.trim() || 'Linux';
    const userDistros = (env?.wsl_distros ?? []).filter(
      (d) => !d.toLowerCase().startsWith('docker-desktop')
    );
    const extraDistros = userDistros.filter(
      (d) => d.toLowerCase() !== activeDistro.toLowerCase()
    );
    cards.push({
      id: 'local-host-wsl',
      name: `WSL2 · ${activeDistro}`,
      subtitle: 'Linux subsystem on this machine',
      osKind: 'wsl',
      badge: os === 'wsl' ? 'Active Daemon' : 'Available',
      badgeClass: os === 'wsl' ? 'ae-pill--emerald' : 'ae-pill--cyan',
      tags: ['wsl2', 'local', 'tmux', ...extraDistros.slice(0, 2)],
      detail:
        extraDistros.length > 0
          ? `Distros: ${[activeDistro, ...extraDistros].join(', ')}`
          : 'Default Linux workspace & terminal host',
    });
  }

  // 2. Windows native / interop host
  if (os === 'windows' || env?.windows_interop_available) {
    const clis = env?.windows_clis;
    const detectedClis: string[] = [];
    if (clis?.git) detectedClis.push('git');
    if (clis?.claude) detectedClis.push('claude');
    if (clis?.codex) detectedClis.push('codex');
    if (clis?.agy) detectedClis.push('agy');
    if (clis?.pwsh || clis?.powershell) detectedClis.push('powershell');
    cards.push({
      id: 'local-host-windows',
      name: 'Windows',
      subtitle: os === 'windows' ? 'Native OS host' : 'Bridged Windows host via WSL interop',
      osKind: 'windows',
      badge: os === 'windows' ? 'Active Daemon' : 'Interop Ready',
      badgeClass: os === 'windows' ? 'ae-pill--emerald' : 'ae-pill--cyan',
      tags: detectedClis.length > 0 ? detectedClis : ['windows', 'native'],
      detail:
        detectedClis.length > 0
          ? `Detected CLIs: ${detectedClis.join(', ')}`
          : 'Native Windows filesystem & shell bridge',
    });
  }

  // 3. macOS native host
  if (os === 'macos' || os === 'darwin') {
    cards.push({
      id: 'local-host-macos',
      name: 'macOS',
      subtitle: 'Native Apple Silicon / Intel host',
      osKind: 'macos',
      badge: 'Active Daemon',
      badgeClass: 'ae-pill--emerald',
      tags: ['macos', 'local', 'tmux'],
      detail: 'Native macOS workspace & terminal host',
    });
  }

  // 4. Native Linux (non-WSL) host
  if (os === 'linux') {
    cards.push({
      id: 'local-host-linux',
      name: 'Linux',
      subtitle: 'Native Linux host',
      osKind: 'linux',
      badge: 'Active Daemon',
      badgeClass: 'ae-pill--emerald',
      tags: ['linux', 'local', 'tmux'],
      detail: 'Native Linux workspace & terminal host',
    });
  }

  // Fallback before environments finish loading
  if (cards.length === 0) {
    const ua = typeof navigator !== 'undefined' ? navigator.userAgent.toLowerCase() : '';
    const isMac = ua.includes('mac');
    const isWin = ua.includes('win');
    cards.push({
      id: 'local-host-default',
      name: isMac ? 'macOS' : isWin ? 'Windows' : 'Local Host',
      subtitle: 'Local development environment',
      osKind: isMac ? 'macos' : isWin ? 'windows' : 'linux',
      badge: 'Local',
      badgeClass: '',
      tags: ['local'],
      detail: 'Detecting local OS runtimes…',
    });
  }

  return cards;
});

function modeLabel(
  target:
    | ManagedInfraMode
    | Pick<ManagedInfraSpec, 'mode' | 'allocation_mode' | 'drivers'>
): string {
  if (typeof target !== 'string') {
    if (target.mode === 'local_hosted') {
      return isLocalMachineHosted.value ? 'This Machine (Hosted)' : 'This Machine (Local)';
    }
    return isVmOrchestratorInfra(target) ? 'VM Orchestrator' : 'Direct Machine';
  }
  if (target === 'local_hosted') {
    return isLocalMachineHosted.value ? 'This Machine (Hosted)' : 'This Machine (Local)';
  }
  if (target === 'control_plane') return 'VM Orchestrator';
  return 'Direct Machine';
}

function authLabel(auth: InfraAuthMode): string {
  if (auth === 'oidc') return 'OIDC Multi-Tenant';
  if (auth === 'pairing_token') return 'Pairing Token';
  return 'Open (Auth Disabled)';
}

function getDaemonEndpoints(inf: ManagedInfraSpec): Array<{ url: string; kind: string }> {
  const raw: string[] = [];
  if (inf.metadata?.daemon_endpoints) {
    for (const part of inf.metadata.daemon_endpoints.split(/[,;\n]+/)) {
      const clean = part.trim().replace(/\/+$/, '');
      if (clean) raw.push(clean);
    }
  }
  if (inf.metadata?.daemon_endpoint) {
    const clean = inf.metadata.daemon_endpoint.trim().replace(/\/+$/, '');
    if (clean) raw.push(clean);
  }
  const seen = new Set<string>();
  const out: Array<{ url: string; kind: string }> = [];
  for (const url of raw) {
    if (seen.has(url)) continue;
    seen.add(url);
    const kind = url.includes('.netbird.')
      ? 'netbird'
      : url.includes('.ts.net') || url.includes('://100.')
        ? 'tailscale'
        : url.startsWith('https://')
          ? 'public'
          : 'lan';
    out.push({ url, kind });
  }
  return out;
}

function getDaemonAuthMode(inf: ManagedInfraSpec): InfraAuthMode {
  const raw = (inf.metadata?.daemon_auth_mode || inf.auth_mode || 'disabled').trim().toLowerCase();
  if (raw === 'oidc') return 'oidc';
  if (raw === 'pairing_token' || raw === 'pairing') return 'pairing_token';
  return 'disabled';
}

async function copyString(val: string, tag: string) {
  try {
    await navigator.clipboard.writeText(val);
    copiedText.value = tag;
    setTimeout(() => {
      if (copiedText.value === tag) copiedText.value = null;
    }, 1800);
  } catch {
    app.addToast('info', 'Copy manually', val);
  }
}

async function toggleLocalHostInfra() {
  busyLocalInfra.value = true;
  try {
    const currentlyEnabled = Boolean(app.localInfra?.config.enabled);
    const res = await app.updateLocalInfra({
      enabled: !currentlyEnabled,
    });
    if (res.pairing_token) {
      latestLocalToken.value = res.pairing_token;
    }
  } catch (err) {
    app.addToast('danger', 'Failed to toggle Local Machine hosting', String(err));
  } finally {
    busyLocalInfra.value = false;
  }
}

async function setLocalInfraAuthMode(mode: InfraAuthMode) {
  busyLocalInfra.value = true;
  try {
    const res = await app.updateLocalInfra({
      auth_mode: mode,
      oidc:
        mode === 'oidc' && localOidcIssuer.value.trim()
          ? {
              issuer_url: localOidcIssuer.value.trim(),
              client_id: localOidcClientId.value.trim(),
              admin_groups: [],
            }
          : undefined,
    });
    if (res.pairing_token) {
      latestLocalToken.value = res.pairing_token;
    }
  } catch (err) {
    app.addToast('danger', 'Failed to update Local Machine auth', String(err));
  } finally {
    busyLocalInfra.value = false;
  }
}

async function useMyAccountOidcForLocal() {
  busyLocalInfra.value = true;
  try {
    await app.updateLocalInfra({
      auth_mode: 'oidc',
      use_account_oidc: true,
    });
  } catch (err) {
    app.addToast('danger', 'Failed to bind OIDC account', String(err));
  } finally {
    busyLocalInfra.value = false;
  }
}

async function setLocalConnectivity(conn: InfraConnectivityMode) {
  busyLocalInfra.value = true;
  try {
    await app.updateLocalInfra({
      connectivity: conn,
      public_url: localPublicUrl.value.trim() || undefined,
    });
  } catch (err) {
    app.addToast('danger', 'Failed to update connectivity mode', String(err));
  } finally {
    busyLocalInfra.value = false;
  }
}

async function rotateLocalToken() {
  busyLocalInfra.value = true;
  try {
    const res = await app.updateLocalInfra({
      auth_mode: 'pairing_token',
      rotate_token: true,
    });
    if (res.pairing_token) {
      latestLocalToken.value = res.pairing_token;
    }
  } catch (err) {
    app.addToast('danger', 'Failed to rotate pairing token', String(err));
  } finally {
    busyLocalInfra.value = false;
  }
}

async function openInfraInspector(infra: ManagedInfraSpec) {
  inspectingInfraId.value = infra.id;
  syncEditStationForm(infra);
  editStationOpen.value = getStationSetupState(infra) === 'failed';
  retryInstallMessage.value = null;
  auditLogOpen.value = false;
  auditLogEntries.value = [];
  auditLogError.value = null;
  remoteConfigJson.value = '';
  remoteConfigObj.value = null;
  infraUpdateStatus.value = null;
  loadingRemoteConfig.value = true;
  void app.refreshProjectSecrets().catch(() => {});
  try {
    const res = await app.getInfraRemoteConfig(infra.id);
    if (res && typeof res === 'object') {
      remoteConfigObj.value = res as Record<string, any>;
      remoteConfigJson.value = JSON.stringify(res, null, 2);
    }
  } catch {
    remoteConfigJson.value = '';
    remoteConfigObj.value = null;
  } finally {
    loadingRemoteConfig.value = false;
  }
}

async function saveInfraRemoteConfig() {
  if (!inspectingInfra.value || !remoteConfigJson.value.trim()) return;
  savingRemoteConfig.value = true;
  try {
    const parsed = JSON.parse(remoteConfigJson.value) as Record<string, unknown>;
    await app.putInfraRemoteConfig(inspectingInfra.value.id, parsed);
    remoteConfigObj.value = parsed as Record<string, any>;
  } catch (err) {
    app.addToast('danger', 'Failed to update remote Machine config', String(err));
  } finally {
    savingRemoteConfig.value = false;
  }
}

async function probeInfra(id: string) {
  busyInfraId.value = id;
  try {
    await app.probeManagedInfra(id);
    await refreshComputeCatalog();
  } catch (err) {
    app.addToast('danger', 'Machine probe failed', String(err));
  } finally {
    busyInfraId.value = null;
  }
}

const confirmRemoveInfraId = ref<string | null>(null);
let confirmRemoveInfraTimer: ReturnType<typeof setTimeout> | null = null;

async function removeInfra(id: string) {
  if (confirmRemoveInfraId.value !== id) {
    confirmRemoveInfraId.value = id;
    if (confirmRemoveInfraTimer) clearTimeout(confirmRemoveInfraTimer);
    confirmRemoveInfraTimer = setTimeout(() => {
      if (confirmRemoveInfraId.value === id) confirmRemoveInfraId.value = null;
    }, 3500);
    return;
  }
  confirmRemoveInfraId.value = null;
  busyInfraId.value = id;
  try {
    await app.deleteManagedInfra(id);
    if (inspectingInfraId.value === id) inspectingInfraId.value = null;
  } catch (err) {
    app.addToast('danger', 'Remove Machine failed', String(err));
  } finally {
    busyInfraId.value = null;
  }
}

async function runInfraPower(id: string, action: string) {
  busyInfraId.value = id;
  try {
    await app.infraPowerAction(id, action);
  } catch (err) {
    app.addToast('danger', `Power action "${action}" failed`, String(err));
  } finally {
    busyInfraId.value = null;
  }
}

function openInfraCardContextMenu(ev: MouseEvent, inf: ManagedInfraSpec) {
  const endpoint = app.infraLiveEndpoints[inf.id]?.online
    ? app.infraLiveEndpoints[inf.id].url
    : inf.endpoint;
  const items: ContextMenuItem[] = [
    {
      id: 'configure',
      label: getStationSetupState(inf) === 'failed' ? 'Fix & Retry Setup' : 'Configure Machine',
      icon: 'settings',
      action: () => openInfraInspector(inf),
    },
    {
      id: 'probe',
      label: 'Probe Live Health',
      icon: 'refresh',
      disabled: busyInfraId.value === inf.id,
      action: () => void probeInfra(inf.id),
    },
    {
      id: 'ssh',
      label: 'Open SSH Terminal',
      icon: 'terminal',
      action: () => void router.push({ path: '/terminals', query: { open: '1' } }),
    },
  ];
  if (endpoint) {
    items.push({
      id: 'copy-endpoint',
      label: 'Copy Endpoint URL',
      icon: 'copy',
      separatorBefore: true,
      action: () => void copyTextWithToast(endpoint, 'Endpoint URL', app.addToast),
    });
  }
  items.push(
    {
      id: 'copy-id',
      label: 'Copy Machine ID',
      hint: inf.id.slice(0, 14),
      icon: 'copy',
      action: () => void copyTextWithToast(inf.id, 'Machine ID', app.addToast),
    },
    {
      id: 'remove',
      label: confirmRemoveInfraId.value === inf.id ? 'Confirm Remove Machine' : 'Remove Machine',
      icon: 'trash',
      danger: true,
      separatorBefore: true,
      disabled: busyInfraId.value === inf.id,
      action: () => void removeInfra(inf.id),
    }
  );
  openContextMenu(ev, {
    title: inf.name,
    subtitle: `${modeLabel(inf)} · ${inf.health}`,
    items,
  });
}

async function submitAddInfra() {
  addInfraBusy.value = true;
  addInfraOutput.value = null;
  try {
    if (addInfraTab.value === 'connect') {
      if (!connectForm.name.trim() || !connectForm.endpoint.trim()) return;
      const res = await app.connectInfra({
        name: connectForm.name.trim(),
        endpoint: connectForm.endpoint.trim(),
        mode: connectForm.mode,
        auth_mode: connectForm.use_account_oidc ? 'oidc' : connectForm.auth_mode,
        use_account_oidc: connectForm.use_account_oidc,
        connectivity: connectForm.connectivity,
        auth_token: connectForm.auth_token.trim() || null,
        allocation_mode: connectForm.allocation_mode,
        oidc:
          !connectForm.use_account_oidc && connectForm.auth_mode === 'oidc'
            ? {
                issuer_url: connectForm.oidc_issuer.trim(),
                client_id: connectForm.oidc_client_id.trim(),
                admin_groups: [],
              }
            : null,
      });
      connectForm.name = '';
      connectForm.auth_token = '';
      addInfraOutput.value = {
        ok: res.infra.health === 'healthy',
        title: `Connected "${res.infra.name}"`,
        subtitle: `${res.infra.endpoint} · ${res.infra.endpoints?.length ?? 1} endpoint(s) · ${res.infra.health}`,
        steps: [`Connected to ${res.infra.endpoint}`, `Health: ${res.infra.health}`],
        infraId: res.infra.id,
      };
    } else if (addInfraTab.value === 'ssh') {
      if (!sshInstallForm.name.trim() || !sshInstallForm.ssh_target.trim()) return;
      if (sshInstallForm.ssh_auth_mode === 'password' && !sshInstallForm.ssh_password) {
        app.addToast('warning', 'SSH password required', 'Enter your SSH password or switch to SSH Key.');
        return;
      }
      const res = await app.installInfraSsh({
        name: sshInstallForm.name.trim(),
        ssh_target: sshInstallForm.ssh_target.trim(),
        ssh_port: Number(sshInstallForm.ssh_port) || 22,
        ssh_auth_mode: sshInstallForm.ssh_auth_mode,
        ssh_secret_id:
          sshInstallForm.ssh_auth_mode === 'ssh_key' && sshInstallForm.ssh_secret_id
            ? sshInstallForm.ssh_secret_id
            : null,
        ssh_key_path:
          sshInstallForm.ssh_auth_mode === 'ssh_key' && sshInstallForm.ssh_key_path.trim()
            ? sshInstallForm.ssh_key_path.trim()
            : null,
        ssh_private_key:
          sshInstallForm.ssh_auth_mode === 'ssh_key' && sshInstallForm.ssh_private_key.trim()
            ? sshInstallForm.ssh_private_key.trim()
            : null,
        ssh_key_name: sshInstallForm.ssh_key_name.trim() || null,
        ssh_key_passphrase:
          sshInstallForm.ssh_auth_mode === 'ssh_key' && sshInstallForm.ssh_key_passphrase
            ? sshInstallForm.ssh_key_passphrase
            : null,
        ssh_password:
          sshInstallForm.ssh_auth_mode === 'password' ? sshInstallForm.ssh_password : null,
        save_ssh_key_to_vault: sshInstallForm.save_ssh_key_to_vault,
        ssh_key_vault_source: sshInstallForm.ssh_key_vault_source,
        ssh_key_vault_target: sshInstallForm.ssh_key_vault_target.trim() || null,
        ssh_external_ref:
          sshInstallForm.ssh_auth_mode === 'ssh_key' && sshInstallForm.ssh_external_ref.trim()
            ? sshInstallForm.ssh_external_ref.trim()
            : null,
        bootstrap_ssh_key:
          sshInstallForm.ssh_auth_mode === 'password' && sshInstallForm.bootstrap_ssh_key,
        infra_port: Number(sshInstallForm.infra_port) || 8420,
        mode: sshInstallForm.mode,
        auth_mode: sshInstallForm.use_account_oidc ? 'oidc' : sshInstallForm.auth_mode,
        use_account_oidc: sshInstallForm.use_account_oidc,
        connectivity:
          sshInstallForm.preferred_connectivity === 'netbird'
            ? 'netbird'
            : sshInstallForm.preferred_connectivity === 'tailscale'
              ? 'tailscale'
              : sshInstallForm.preferred_connectivity === 'public_port'
                ? 'public_port'
                : 'lan_only',
        connectivity_methods: [...sshInstallForm.connectivity_methods],
        preferred_connectivity: sshInstallForm.preferred_connectivity,
        tailscale_endpoint: sshInstallForm.tailscale_endpoint.trim() || null,
        netbird_endpoint: sshInstallForm.netbird_endpoint.trim() || null,
        lan_endpoint: sshInstallForm.lan_endpoint.trim() || null,
        enable_tailscale: sshInstallForm.connectivity_methods.includes('tailscale'),
        tailscale_auto_install:
          sshInstallForm.connectivity_methods.includes('tailscale') &&
          sshInstallForm.tailscale_auto_install,
        tailscale_advertise_subnet: sshInstallForm.tailscale_advertise_subnet,
        tailscale_auth_key: sshInstallForm.tailscale_auth_key.trim() || null,
        enable_netbird: sshInstallForm.connectivity_methods.includes('netbird'),
        netbird_auto_install:
          sshInstallForm.connectivity_methods.includes('netbird') &&
          sshInstallForm.netbird_auto_install,
        netbird_setup_key: sshInstallForm.netbird_setup_key.trim() || null,
        netbird_management_url: sshInstallForm.netbird_management_url.trim() || null,
        sudo_password: sshInstallForm.sudo_password || null,
        open_firewall_port: sshInstallForm.connectivity_methods.includes('public_port'),
        public_url: sshInstallForm.public_url.trim() || null,
        allocation_mode: sshInstallForm.allocation_mode,
        enable_ups: sshInstallForm.enable_ups,
        oidc:
          !sshInstallForm.use_account_oidc && sshInstallForm.auth_mode === 'oidc'
            ? ({
                issuer_url: sshInstallForm.oidc_issuer.trim(),
                client_id: sshInstallForm.oidc_client_id.trim(),
                admin_groups: [],
                admin_emails: sshInstallForm.oidc_admin_email
                  .split(/[,\s]+/)
                  .map((s) => s.trim())
                  .filter(Boolean),
                allowed_emails: sshInstallForm.oidc_allowed_members
                  .split(/[,\s]+/)
                  .map((s) => s.trim())
                  .filter(Boolean),
                allowed_domains: sshInstallForm.oidc_allowed_domains
                  .split(/[,\s]+/)
                  .map((s) => s.trim())
                  .filter(Boolean),
              } as any)
            : null,
      });
      sshInstallForm.name = '';
      sshInstallForm.ssh_password = '';
      sshInstallForm.ssh_key_passphrase = '';
      sshInstallForm.ssh_private_key = '';
      sshInstallForm.tailscale_auth_key = '';
      sshInstallForm.netbird_setup_key = '';
      sshInstallForm.sudo_password = '';
      void app.refreshProjectSecrets();
      const rawSteps = (res.install_output || '')
        .split(/\r?\n/)
        .map((s) => s.trim())
        .filter(Boolean);
      const isOnline = res.infra.health === 'healthy';
      addInfraOutput.value = {
        ok: isOnline,
        title: isOnline
          ? `Machine "${res.infra.name}" installed & online`
          : res.infra.health === 'warning'
            ? `Machine "${res.infra.name}" installed — still starting`
            : `Machine "${res.infra.name}" registered — check SSH output`,
        subtitle: `${res.infra.endpoint} · ${modeLabel(res.infra)} · ${authLabel(res.infra.auth_mode)}`,
        steps: rawSteps.length > 0 ? rawSteps : ['Registered Machine record.'],
        manualCommand: isOnline ? null : res.install_command || null,
        token: res.pairing_token,
        tailscaleAuthUrl: res.tailscale_auth_url ?? null,
        tailscaleSubnet: res.tailscale_advertised_subnet ?? null,
        netbirdAuthUrl: res.netbird_auth_url ?? null,
        infraId: res.infra.id,
      };
    } else {
      if (!providerInstallForm.name.trim()) return;
      const res = await app.installInfraProvider({
        name: providerInstallForm.name.trim(),
        provider: providerInstallForm.provider,
        mode: providerInstallForm.mode,
        auth_mode: providerInstallForm.use_account_oidc ? 'oidc' : providerInstallForm.auth_mode,
        use_account_oidc: providerInstallForm.use_account_oidc,
        connectivity: providerInstallForm.connectivity,
        enable_tailscale: providerInstallForm.connectivity === 'tailscale',
        enable_netbird: providerInstallForm.connectivity === 'netbird',
        netbird_setup_key: providerInstallForm.netbird_setup_key.trim() || null,
        netbird_management_url: providerInstallForm.netbird_management_url.trim() || null,
        open_firewall_port: providerInstallForm.connectivity === 'public_port',
        public_url: providerInstallForm.public_url.trim() || null,
        allocation_mode: providerInstallForm.allocation_mode,
        endpoint: providerInstallForm.endpoint.trim() || null,
        region: providerInstallForm.region.trim() || null,
        template_or_image: providerInstallForm.template_or_image.trim() || null,
        api_token: providerInstallForm.api_token.trim() || null,
        oidc:
          !providerInstallForm.use_account_oidc && providerInstallForm.auth_mode === 'oidc'
            ? {
                issuer_url: providerInstallForm.oidc_issuer.trim(),
                client_id: providerInstallForm.oidc_client_id.trim(),
                admin_groups: [],
              }
            : null,
      });
      providerInstallForm.name = '';
      providerInstallForm.api_token = '';
      addInfraOutput.value = {
        ok: true,
        title: `Provisioned Machine "${res.infra.name}" (${providerInstallForm.provider})`,
        subtitle: `${res.infra.endpoint} · ${modeLabel(res.infra)}`,
        steps: res.provider_status ? [res.provider_status] : ['Registered provider Machine.'],
        detail: res.cloud_init || undefined,
        token: res.pairing_token,
        infraId: res.infra.id,
      };
    }
  } catch (err) {
    app.addToast('danger', 'Add Machine failed', String(err));
  } finally {
    addInfraBusy.value = false;
  }
}

const inspectingNode = computed(
  () => app.infraNodes.find((n) => n.node_id === inspectingNodeId.value) ?? null
);
const inspectingHost = computed(
  () => app.hosts.find((h) => h.id === inspectingHostId.value) ?? null
);

// ----------------------------------------------------------------------------
// Fleet Console — one row model for every machine
//
// This page used to stack four sections (This Machine / Direct Machines / VM
// Orchestrators / Monitored Nodes) that each re-implemented the same card, so a
// host could carry nine competing pills and still not answer the only question
// that matters before an offload: does it have room right now? Everything is
// collapsed into one row model with `role` as a facet — one list, the same five
// facts on every machine (identity, state, CPU, free memory, running work), and
// the long tail moved into the detail pane.
// ----------------------------------------------------------------------------

type FleetRole = 'self' | 'host' | 'orchestrator' | 'node' | 'power';
type FleetFacet = 'all' | FleetRole | 'attention';
type StateTone = 'emerald' | 'amber' | 'rose' | 'cyan' | 'muted';

interface FleetCapacity {
  cpuPct: number | null;
  cores: number | null;
  ramUsedMb: number | null;
  ramTotalMb: number | null;
  diskUsedGb: number | null;
  diskTotalGb: number | null;
  disks: DiskDisplayEntry[];
  ioPressurePct: number | null;
  dbLatencyMs: number | null;
  dbSizeMb: number | null;
  eventLoopStallMs: number | null;
}

interface FleetRow {
  key: string;
  role: FleetRole;
  name: string;
  address: string;
  stateLabel: string;
  stateTone: StateTone;
  live: boolean;
  availability: string | null;
  availabilityTone: StateTone;
  stall: MachineStallSummary | null;
  capacity: FleetCapacity | null;
  battery: UpsTelemetry | null;
  history: number[];
  agents: number;
  jobs: number;
  note: string | null;
  attention: boolean;
  dim: boolean;
  isSelf: boolean;
  infra: ManagedInfraSpec | null;
  host: HostSpec | null;
  node: InfraSnapshot | null;
  arch: string | null;
  gpu: string | null;
  toolchains: string[];
  version: string | null;
  lastSeen: string | null;
  auth: InfraAuthMode | null;
  allocation: SessionAllocationMode | null;
  network: string | null;
  strictMode: boolean;
  directSsh: boolean;
}

const ROLE_LABELS: Record<FleetRole, string> = {
  self: 'This machine',
  host: 'Hosts',
  orchestrator: 'VM orchestrators',
  node: 'Monitored nodes',
  power: 'Power protection',
};

const ROLE_ORDER: FleetRole[] = ['self', 'host', 'orchestrator', 'node', 'power'];

const fleetFacet = ref<FleetFacet>('all');
const fleetQuery = ref('');
const selectedRowKey = ref<string | null>(null);

/**
 * Live per-host capacity comes from the compute catalog — the same source the
 * `compute_catalog` MCP tool reads — because `ManagedInfraSpec` carries no
 * telemetry of its own.
 */
const computeCatalog = ref<Record<string, ComputeCatalogEntry>>({});
/** Rolling telemetry samples per row (oldest -> newest), hydrated from daemon history + live polls. */
const telemetryHistoryMap = ref<Record<string, TelemetryHistoryPoint[]>>({});
const TELEMETRY_HISTORY_MAX = 60;
const refreshingCatalog = ref(false);
const utilizationMetric = ref<UtilizationMetric>('cpu');
const focusedUtilKey = ref<string | null>(null);
let catalogTimer: ReturnType<typeof setInterval> | null = null;

function mergeRowHistory(key: string, incoming: readonly TelemetryHistoryPoint[] | undefined) {
  if (!incoming || incoming.length === 0) return;
  telemetryHistoryMap.value[key] = mergeTelemetryHistory(
    telemetryHistoryMap.value[key],
    incoming,
    TELEMETRY_HISTORY_MAX
  );
}

function recordTelemetrySample(
  key: string,
  telemetry: ComputeTelemetry | null | undefined,
  observedAt?: string
) {
  const pt = telemetryToHistoryPoint(telemetry, observedAt);
  if (!pt) return;
  mergeRowHistory(key, [pt]);
}

async function refreshComputeCatalog() {
  if (refreshingCatalog.value) return;
  refreshingCatalog.value = true;
  try {
    const resp = await fetch(`${stationApiBase()}/api/v1/compute/catalog?include_paused=true`, {
      headers: stationAuthHeaders(),
    });
    if (!resp.ok) return;
    const data = (await resp.json()) as { entries?: ComputeCatalogEntry[] };
    const next: Record<string, ComputeCatalogEntry> = {};
    const nowIso = new Date().toISOString();
    for (const entry of data.entries ?? []) {
      next[entry.infra_id] = entry;
      const key = `infra:${entry.infra_id}`;
      if (entry.active_endpoint && !entry.is_local) {
        app.recordDaemonActiveEndpoint(
          entry.infra_id,
          entry.active_endpoint,
          entry.active_transport,
          entry.health !== 'offline'
        );
      }
      if (entry.telemetry_history && entry.telemetry_history.length > 0) {
        mergeRowHistory(key, entry.telemetry_history);
      }
      if (entry.compute_telemetry) {
        recordTelemetrySample(key, entry.compute_telemetry, nowIso);
      }
    }
    computeCatalog.value = next;
  } catch {
    // Non-fatal: rows fall back to "no telemetry" rather than blocking the page.
  } finally {
    refreshingCatalog.value = false;
  }
}

function capacityFromTelemetry(
  telemetry: ComputeTelemetry | null | undefined,
  cores: number | null
): FleetCapacity | null {
  if (!telemetry && cores == null) return null;
  return {
    cpuPct: telemetry?.cpu_usage_pct ?? null,
    cores,
    ramUsedMb: telemetry?.memory_used_mb ?? null,
    ramTotalMb: telemetry?.memory_total_mb ?? null,
    diskUsedGb: telemetry?.disk_used_gb ?? null,
    diskTotalGb: telemetry?.disk_total_gb ?? null,
    disks: normalizeDiskList(telemetry),
    ioPressurePct: telemetry?.io_pressure_avg10_pct ?? null,
    dbLatencyMs: telemetry?.db_latency_ms ?? null,
    dbSizeMb: telemetry?.db_size_mb ?? null,
    eventLoopStallMs: telemetry?.event_loop_stall_ms ?? null,
  };
}

/** Availability is the compute-offload state, kept distinct from reachability. */
function describeAvailability(
  policy: ComputeHostPolicy | null | undefined
): { label: string; tone: StateTone } | null {
  if (!policy) return null;
  if (policy.kill_switch_engaged || policy.compute_mode === 'paused') {
    return { label: 'Agents cut off', tone: 'rose' };
  }
  if (policy.compute_mode === 'draining') return { label: 'Finishing builds', tone: 'amber' };
  if (policy.compute_mode === 'idle_only') {
    return policy.owner_present
      ? { label: 'Waiting — owner active', tone: 'amber' }
      : { label: 'Runs when away', tone: 'amber' };
  }
  if (policy.compute_mode === 'active') return { label: 'Accepting work', tone: 'emerald' };
  return null;
}

function healthTone(health: HealthState): StateTone {
  if (health === 'healthy') return 'emerald';
  if (health === 'warning') return 'amber';
  if (health === 'critical') return 'rose';
  return 'muted';
}

function healthLabel(health: HealthState): string {
  switch (health) {
    case 'healthy':
      return 'Online';
    case 'warning':
      return 'Degraded';
    case 'critical':
      return 'Critical';
    case 'offline':
      return 'Offline';
    default:
      return 'Unknown';
  }
}

function agentCountForInfra(infraId: string): number {
  return app.agents.filter((a) => (a as { infra_id?: string | null }).infra_id === infraId).length;
}

function buildInfraRow(inf: ManagedInfraSpec, role: FleetRole): FleetRow {
  const setupState = getStationSetupState(inf);
  const updateState = resolveInfraRowUpdateState({
    updatingEntry: app.updatingInfras[inf.id],
    metadataUpdateState: inf.metadata?.update_state ?? null,
    metadataUpdateStartedAt: inf.metadata?.update_started_at ?? null,
  });
  const entry = computeCatalog.value[inf.id];
  const live = app.infraLiveEndpoints[inf.id];
  const unopened = isUnopenedPcStation(inf);

  let stateLabel = healthLabel(inf.health);
  let stateTone = healthTone(inf.health);
  let note: string | null = null;

  if (updateState.updating) {
    stateLabel = updateState.label;
    stateTone = 'cyan';
    note = updateState.note ?? 'Applying update…';
  } else if (setupState === 'installing') {
    stateLabel = 'Installing';
    stateTone = 'cyan';
    const steps = getStationSetupSteps(inf);
    note = steps.length ? steps[steps.length - 1] : 'Provisioning this machine…';
  } else if (setupState === 'failed') {
    stateLabel = 'Setup failed';
    stateTone = 'rose';
    note = getStationSetupError(inf) ?? 'Setup did not complete.';
  } else if (unopened) {
    stateLabel = 'Not hosted';
    stateTone = 'muted';
    note = 'Open MetroDeck on this machine and start hosting to make it reachable.';
  }

  const availability = describeAvailability(inf.compute_policy);
  const matchingSnap = app.infraNodes.find(
    (n) => n.node_id === inf.id || (!n.ups && n.name.trim().toLowerCase() === inf.name.trim().toLowerCase())
  );
  const telemetry = entry?.compute_telemetry ?? matchingSnap?.compute ?? null;
  const stall =
    !updateState.updating && inf.health !== 'offline' && !unopened
      ? summarizeMachineStallHealth(telemetry)
      : null;
  if (!note && stall) {
    note = `${stall.label}: ${stall.detail}`;
  }
  const rowHistory = extractMetricValues(telemetryHistoryMap.value[`infra:${inf.id}`], 'cpu');

  const activeEndpointUrl =
    entry?.active_endpoint || (live?.online ? live.url : null) || inf.endpoint;
  const activeRouteLabel =
    entry?.active_transport || (live?.online ? live.kind : null) || inf.connectivity || null;
  const displayAddress = activeEndpointUrl.replace(/^https?:\/\//i, '').replace(/\/+$/, '');

  return {
    key: `infra:${inf.id}`,
    role,
    name: inf.name,
    address:
      activeRouteLabel && activeRouteLabel !== 'local' && activeRouteLabel !== 'localhost'
        ? `${displayAddress} · ${activeRouteLabel}`
        : displayAddress,
    stateLabel,
    stateTone,
    live: inf.health === 'healthy' || setupState === 'installing' || updateState.updating,
    availability: availability?.label ?? null,
    availabilityTone: availability?.tone ?? 'muted',
    stall,
    capacity: capacityFromTelemetry(telemetry, entry?.capabilities?.cpu_cores ?? null),
    battery: null,
    history: rowHistory,
    agents: agentCountForInfra(inf.id),
    jobs: entry?.active_jobs ?? 0,
    note,
    attention:
      !updateState.updating &&
      (setupState === 'failed' ||
        unopened ||
        Boolean(stall) ||
        inf.health === 'warning' ||
        inf.health === 'critical' ||
        inf.health === 'offline'),
    dim: !updateState.updating && (inf.health === 'offline' || unopened),
    isSelf: false,
    infra: inf,
    host: null,
    node: null,
    arch: entry?.capabilities?.arch ?? null,
    gpu: entry?.capabilities?.gpu_name ?? null,
    toolchains: entry?.capabilities?.toolchains ?? inf.drivers ?? [],
    version: inf.version ?? null,
    lastSeen: inf.last_seen_at ?? null,
    auth: inf.auth_mode,
    allocation: inf.allocation_mode,
    network: activeRouteLabel ?? inf.connectivity ?? null,
    strictMode: getStationStrictMode(inf),
    directSsh: Boolean(inf.compute_policy?.allow_direct_ssh),
  };
}

function buildSelfRow(): FleetRow {
  const inf = localPcInfra.value;
  const entry = computeCatalog.value['local-pc'];
  const policy = (app.localInfra?.config?.compute_policy ?? inf?.compute_policy) || null;
  const availability = describeAvailability(policy);
  const hosted = isLocalMachineHosted.value;
  const selfUpdate = resolveSelfRowUpdateState({
    jobState: app.systemUpdateStatus?.job?.state ?? null,
    jobMessage: app.systemUpdateStatus?.job?.message ?? null,
    restartInFlight: app.updateRestartInFlight,
    desktopUpdateInFlight: app.desktopUpdateInFlight,
  });

  const selfStall = !selfUpdate.updating
    ? summarizeMachineStallHealth(entry?.compute_telemetry)
    : null;

  return {
    key: 'infra:local-pc',
    role: 'self',
    name: inf?.name || app.localInfra?.config?.public_url || 'This machine',
    address: app.localInfra?.config?.bind_addr || inf?.endpoint || stationApiBase(),
    // The daemon answering this request *is* this machine, so reachability is not in question.
    stateLabel: selfUpdate.updating ? selfUpdate.label : hosted ? 'Hosting' : 'Local only',
    stateTone: selfUpdate.updating ? 'cyan' : hosted ? 'emerald' : 'muted',
    live: true,
    availability: availability?.label ?? null,
    availabilityTone: availability?.tone ?? 'muted',
    stall: selfStall,
    capacity: capacityFromTelemetry(entry?.compute_telemetry, entry?.capabilities?.cpu_cores ?? null),
    battery: null,
    history: extractMetricValues(telemetryHistoryMap.value['infra:local-pc'], 'cpu'),
    agents: inf ? agentCountForInfra(inf.id) : 0,
    jobs: entry?.active_jobs ?? 0,
    note: selfUpdate.updating
      ? selfUpdate.note
      : selfStall
        ? `${selfStall.label}: ${selfStall.detail}`
        : hosted
          ? null
          : 'Not reachable from your phone or other machines yet — start hosting to share it.',
    attention: Boolean(selfStall),
    dim: false,
    isSelf: true,
    infra: inf,
    host: null,
    node: null,
    arch: entry?.capabilities?.arch ?? null,
    gpu: entry?.capabilities?.gpu_name ?? null,
    toolchains: entry?.capabilities?.toolchains ?? [],
    version: (app.daemonVersion || inf?.version || '').replace(/^v/i, '') || null,
    lastSeen: null,
    auth: app.localInfra?.config?.auth_mode ?? inf?.auth_mode ?? null,
    allocation: inf?.allocation_mode ?? null,
    network: app.localInfra?.config?.connectivity ?? null,
    strictMode: inf ? getStationStrictMode(inf) : false,
    directSsh: Boolean(policy?.allow_direct_ssh),
  };
}

function buildHostRow(h: HostSpec): FleetRow {
  const status = app.hostStatuses[h.id];
  const healthy = status?.lockai_healthy;
  return {
    key: `host:${h.id}`,
    role: 'orchestrator',
    name: h.name,
    address: h.lockai_endpoint.replace(/^https?:\/\//, ''),
    stateLabel: healthy === true ? 'Online' : healthy === false ? 'Offline' : 'Unknown',
    stateTone: healthy === true ? 'emerald' : healthy === false ? 'muted' : 'muted',
    live: healthy === true,
    availability: providerLabel(h.provider),
    availabilityTone: 'muted',
    stall: null,
    capacity: null,
    battery: null,
    history: [],
    agents: agentCountForHost(h.id),
    jobs: 0,
    note: null,
    attention: healthy === false,
    dim: healthy === false,
    isSelf: false,
    infra: null,
    host: h,
    node: null,
    arch: null,
    gpu: null,
    toolchains: [h.default_driver],
    version: null,
    lastSeen: null,
    auth: null,
    allocation: null,
    network: null,
    strictMode: false,
    directSsh: false,
  };
}

function buildNodeRow(n: InfraSnapshot): FleetRow {
  const isPower = Boolean(n.ups);
  const nodeStall = n.health !== 'offline' ? summarizeMachineStallHealth(n.compute) : null;
  return {
    key: `node:${n.node_id}`,
    role: isPower ? 'power' : 'node',
    name: n.name,
    address: formatKind(n.kind).replace(/_/g, ' '),
    stateLabel: healthLabel(n.health),
    stateTone: healthTone(n.health),
    live: n.health === 'healthy',
    availability: isPower
      ? n.ups?.status.toUpperCase().includes('OB')
        ? 'On battery'
        : 'AC power'
      : 'Telemetry only',
    availabilityTone: isPower && n.ups?.status.toUpperCase().includes('OB') ? 'rose' : 'muted',
    stall: nodeStall,
    capacity: n.compute ? capacityFromTelemetry(n.compute, null) : null,
    battery: n.ups ?? null,
    history: extractMetricValues(telemetryHistoryMap.value[`node:${n.node_id}`], 'cpu'),
    agents: 0,
    jobs: n.compute?.active_vms ?? 0,
    note: n.alerts.length > 0 ? n.alerts[0] : nodeStall ? `${nodeStall.label}: ${nodeStall.detail}` : null,
    attention:
      Boolean(nodeStall) ||
      n.health === 'warning' ||
      n.health === 'critical' ||
      n.health === 'offline',
    dim: n.health === 'offline',
    isSelf: false,
    infra: null,
    host: null,
    node: n,
    arch: null,
    gpu: null,
    toolchains: [],
    version: null,
    lastSeen: n.observed_at,
    auth: null,
    allocation: null,
    network: null,
    strictMode: false,
    directSsh: false,
  };
}

const standaloneInfraNodes = computed(() =>
  dedupeStandaloneInfraNodes(app.infraNodes, app.managedInfras, localPcInfra.value?.id)
);

const dedupedLegacyHosts = computed(() =>
  dedupeLegacyHostsAgainstInfras(app.hosts, app.managedInfras)
);

const fleetRows = computed<FleetRow[]>(() => {
  const rows: FleetRow[] = [];
  if (!isAndroid) rows.push(buildSelfRow());
  for (const inf of directMachineInfras.value) rows.push(buildInfraRow(inf, 'host'));
  for (const inf of vmOrchestratorInfras.value) rows.push(buildInfraRow(inf, 'orchestrator'));
  for (const h of dedupedLegacyHosts.value) rows.push(buildHostRow(h));
  for (const n of standaloneInfraNodes.value) rows.push(buildNodeRow(n));
  return rows;
});

const UTIL_SERIES_PALETTE = [
  'var(--ae-emerald-fg)',
  'var(--ae-cyan-fg)',
  'var(--ae-accent-primary)',
  'var(--ae-amber-fg)',
  'var(--ae-rose-fg)',
];

interface UtilizationChartSeries {
  key: string;
  name: string;
  color: string;
  currentPct: number;
  readout: string;
  linePath: string;
  areaPath: string;
  lastPoint: { x: number; y: number; value: number } | null;
  pointCount: number;
  isSelf: boolean;
}

const utilizationSeries = computed<UtilizationChartSeries[]>(() => {
  const metric = utilizationMetric.value;
  // Prioritize remote compute hosts (e.g. homelab) alongside This machine so homelab is front-and-center.
  const orderedRows = [...fleetRows.value]
    .filter((r) => r.role !== 'power')
    .sort((a, b) => {
      if (a.role === 'host' && b.role !== 'host') return -1;
      if (b.role === 'host' && a.role !== 'host') return 1;
      if (a.isSelf && !b.isSelf) return -1;
      if (b.isSelf && !a.isSelf) return 1;
      return a.name.localeCompare(b.name);
    });

  const series: UtilizationChartSeries[] = [];
  for (const row of orderedRows) {
    const rawHistory = telemetryHistoryMap.value[row.key] ?? [];
    let values = extractMetricValues(rawHistory, metric);
    if (values.length === 0) {
      const fallbackVal =
        metric === 'cpu'
          ? row.capacity?.cpuPct ?? null
          : row.capacity?.ramUsedMb != null && row.capacity?.ramTotalMb
            ? Math.round((row.capacity.ramUsedMb / row.capacity.ramTotalMb) * 1000) / 10
            : null;
      if (fallbackVal != null && Number.isFinite(fallbackVal)) {
        values = [Math.max(0, Math.min(100, fallbackVal))];
      }
    }
    if (values.length === 0) continue;

    const geom = buildUtilizationPaths(values, 640, 128, 10, 8);
    if (!geom.linePath) continue;
    const currentPct = values[values.length - 1];
    const readout =
      metric === 'cpu'
        ? `${Math.round(currentPct)}%`
        : row.capacity?.ramUsedMb != null && row.capacity?.ramTotalMb
          ? `${(row.capacity.ramUsedMb / 1024).toFixed(1)}/${(row.capacity.ramTotalMb / 1024).toFixed(0)} GB (${Math.round(currentPct)}%)`
          : `${Math.round(currentPct)}%`;

    series.push({
      key: row.key,
      name: row.name,
      color: UTIL_SERIES_PALETTE[series.length % UTIL_SERIES_PALETTE.length],
      currentPct,
      readout,
      linePath: geom.linePath,
      areaPath: geom.areaPath,
      lastPoint: geom.lastPoint,
      pointCount: geom.pointCount,
      isSelf: row.isSelf,
    });
  }
  return series;
});

const effectiveFocusedUtilKey = computed<string | null>(() => {
  if (!focusedUtilKey.value) return null;
  return utilizationSeries.value.some((s) => s.key === focusedUtilKey.value)
    ? focusedUtilKey.value
    : null;
});

function toggleUtilFocus(key: string) {
  if (focusedUtilKey.value === key) {
    focusedUtilKey.value = null;
  } else {
    focusedUtilKey.value = key;
    const match = fleetRows.value.find((r) => r.key === key);
    if (match) selectedRowKey.value = match.key;
  }
}

const selectedRowTrend = computed(() => {
  const row = selectedRow.value;
  if (!row) return null;
  const values = extractMetricValues(telemetryHistoryMap.value[row.key], utilizationMetric.value);
  if (values.length === 0) return null;
  const geom = buildUtilizationPaths(values, 280, 56, 6, 4);
  if (!geom.linePath) return null;
  const latest = values[values.length - 1];
  return {
    ...geom,
    latest,
    tone: loadTone(latest),
    label: utilizationMetric.value === 'cpu' ? 'CPU trend' : 'Memory trend',
  };
});

const filteredFleetRows = computed(() => {
  const q = fleetQuery.value.trim().toLowerCase();
  return fleetRows.value.filter((row) => {
    if (fleetFacet.value === 'attention' && !row.attention) return false;
    if (fleetFacet.value !== 'all' && fleetFacet.value !== 'attention' && row.role !== fleetFacet.value) {
      return false;
    }
    if (!q) return true;
    return (
      row.name.toLowerCase().includes(q) ||
      row.address.toLowerCase().includes(q) ||
      row.toolchains.some((t) => t.toLowerCase().includes(q)) ||
      (row.infra?.tags ?? []).some((t) => t.toLowerCase().includes(q))
    );
  });
});

const fleetGroups = computed(() =>
  ROLE_ORDER.map((role) => ({
    role,
    label: ROLE_LABELS[role],
    items: filteredFleetRows.value.filter((r) => r.role === role),
  })).filter((g) => g.items.length > 0)
);

interface FleetFacetOption {
  key: FleetFacet;
  label: string;
  count: number;
}

const fleetFacets = computed<FleetFacetOption[]>(() => {
  const byRole = (role: FleetRole) => fleetRows.value.filter((r) => r.role === role).length;
  const options: FleetFacetOption[] = [
    { key: 'all', label: 'All machines', count: fleetRows.value.length },
    ...ROLE_ORDER.map((role) => ({
      key: role,
      label: ROLE_LABELS[role],
      count: byRole(role),
    })),
    {
      key: 'attention',
      label: 'Needs attention',
      count: fleetRows.value.filter((r) => r.attention).length,
    },
  ];
  return options.filter((f) => f.count > 0 || f.key === 'all');
});

/** Fleet headroom — the answer to "can I offload right now?", above the fold. */
const fleetStats = computed(() => {
  const computeRows = fleetRows.value.filter((r) => r.role !== 'node' && r.role !== 'power');
  // This machine is always reachable — the daemon answering us runs on it. Its
  // "Local only" state describes whether it is *shared*, not whether it is up.
  const reachable = computeRows.filter((r) => r.isSelf || r.stateTone === 'emerald');
  let freeCores = 0;
  let freeRamMb = 0;
  for (const row of reachable) {
    const cap = row.capacity;
    if (!cap) continue;
    if (cap.cores != null && cap.cpuPct != null) {
      freeCores += cap.cores * (1 - Math.min(100, cap.cpuPct) / 100);
    }
    if (cap.ramTotalMb != null && cap.ramUsedMb != null) {
      freeRamMb += Math.max(0, cap.ramTotalMb - cap.ramUsedMb);
    }
  }
  return {
    onlineLabel: `${reachable.length}/${computeRows.length}`,
    freeCores: Math.round(freeCores),
    freeRamGb: Math.round(freeRamMb / 1024),
    agents: fleetRows.value.reduce((n, r) => n + r.agents, 0),
    jobs: fleetRows.value.reduce((n, r) => n + r.jobs, 0),
    attention: fleetRows.value.filter((r) => r.attention).length,
  };
});

const selectedRow = computed<FleetRow | null>(() => {
  const rows = filteredFleetRows.value;
  if (rows.length === 0) return null;
  return rows.find((r) => r.key === selectedRowKey.value) ?? rows[0];
});

/** Drop the role line when a machine has no name of its own to distinguish it from. */
const detailRoleLine = computed(() => {
  const row = selectedRow.value;
  if (!row) return '';
  const role = ROLE_LABELS[row.role];
  const parts = row.name === role ? [] : [role];
  if (row.arch) parts.push(row.arch);
  return parts.join(' · ');
});

function rowRamPct(row: FleetRow): number {
  const cap = row.capacity;
  if (!cap?.ramUsedMb || !cap?.ramTotalMb) return 0;
  return Math.min(100, Math.round((cap.ramUsedMb / cap.ramTotalMb) * 100));
}

function rowFreeRamLabel(row: FleetRow): string {
  const cap = row.capacity;
  if (cap?.ramUsedMb == null || cap?.ramTotalMb == null) return '—';
  return `${Math.max(0, Math.round((cap.ramTotalMb - cap.ramUsedMb) / 1024))} GB free`;
}

/** Load tone doubles as the only colour on a meter, so it must track severity. */
function loadTone(pct: number): StateTone {
  if (pct >= 90) return 'rose';
  if (pct >= 70) return 'amber';
  return 'emerald';
}

/** Render a crisp trend line as soon as 2+ samples are available. */
function sparkPath(points: number[], width: number, height: number): string {
  if (points.length < 2) return '';
  const step = width / (points.length - 1);
  return points
    .map(
      (p, i) =>
        `${i === 0 ? 'M' : 'L'}${(i * step).toFixed(1)},${(height - (p / 100) * (height - 2) - 1).toFixed(1)}`
    )
    .join(' ');
}

/** Open the right surface for whichever kind of machine the row represents. */
function openFleetRow(row: FleetRow) {
  selectedRowKey.value = row.key;
}

function inspectFleetRow(row: FleetRow) {
  if (row.isSelf) {
    if (row.infra) void openInfraInspector(row.infra);
    else showHostMachineModal.value = true;
    return;
  }
  if (row.infra) {
    void openInfraInspector(row.infra);
    return;
  }
  if (row.host) {
    inspectingHostId.value = row.host.id;
    return;
  }
  if (row.node) inspectingNodeId.value = row.node.node_id;
}

function onFleetRowContextMenu(ev: MouseEvent, row: FleetRow) {
  if (row.infra) {
    openInfraCardContextMenu(ev, row.infra);
    return;
  }
  openContextMenu(ev, {
    title: row.name,
    items: [
      { id: 'open', label: 'Open details', icon: 'settings', action: () => inspectFleetRow(row) },
      {
        id: 'copy',
        label: 'Copy address',
        icon: 'copy',
        action: () => void copyTextWithToast(row.address, 'Address', app.addToast),
      },
    ],
  });
}

function openFleetOverflowMenu(ev: MouseEvent) {
  const items: ContextMenuItem[] = [];
  if (!isAndroid) {
    items.push({
      id: 'host-this',
      label: isLocalMachineHosted.value ? 'Hosting settings' : 'Host this machine',
      icon: 'settings',
      action: () => {
        showHostMachineModal.value = true;
      },
    });
  }
  items.push({
    id: 'add-orchestrator',
    label: 'Add VM orchestrator',
    icon: 'plus',
    action: () => openAddOrchestratorWizard(),
  });
  if (app.cloudSession) {
    items.push({
      id: 'sync',
      label: syncingDirectMachines.value ? 'Syncing machines…' : 'Sync machines across devices',
      icon: 'refresh',
      disabled: syncingDirectMachines.value,
      action: () => void syncDirectMachinesNow(),
    });
  }
  items.push({
    id: 'legacy-host',
    label: 'Add legacy lock-ai host',
    icon: 'plus',
    separatorBefore: true,
    action: () => {
      showAddHost.value = true;
    },
  });
  items.push({
    id: 'sim',
    label: showSimTools.value ? 'Hide telemetry simulator' : 'Telemetry simulator',
    icon: 'terminal',
    action: () => {
      showSimTools.value = !showSimTools.value;
    },
  });
  openContextMenu(ev, { title: 'Machines', items });
}

function providerLabel(p: HostProviderKind): string {
  switch (p) {
    case 'digital_ocean':
      return 'DigitalOcean';
    case 'cloud_vm':
      return 'Cloud VM';
    case 'proxmox':
      return 'Proxmox VE';
    case 'docker':
      return 'Docker';
    case 'ssh':
      return 'Remote SSH';
    default:
      return 'Local';
  }
}

function agentCountForHost(hostId: string): number {
  return app.agents.filter((a) => a.host_id === hostId).length;
}

const hostForm = reactive({
  id: '',
  name: '',
  provider: 'digital_ocean' as HostProviderKind,
  lockai_endpoint: 'http://10.20.0.50:7700',
  default_driver: 'firecracker',
  multi_tenant_vm: true,
  // Provider-specific fields
  region: 'nyc3',
  size: 's-2vcpu-4gb',
  droplet_id: '',
  token_env: 'DO_API_TOKEN',
  vendor: 'hetzner',
  pve_url: 'https://proxmox.lan:8006/api2/json',
  pve_node: 'pve',
  pve_vmid: 201,
  ssh_target: 'operator@10.20.0.50',
});

async function submitAddHost() {
  if (!hostForm.name.trim()) return;
  // Leave id empty so the backend generates a unique `<slug(name)>-<randomhash>` ID;
  // names are purely descriptive display details.
  const id = hostForm.id.trim();

  let config: Record<string, unknown> = {};
  if (hostForm.provider === 'digital_ocean') {
    config = {
      region: hostForm.region,
      size: hostForm.size,
      droplet_id: hostForm.droplet_id.trim() || undefined,
      token_env: hostForm.token_env.trim() || 'DO_API_TOKEN',
    };
  } else if (hostForm.provider === 'cloud_vm') {
    config = {
      vendor: hostForm.vendor.trim() || 'cloud',
      region: hostForm.region.trim() || 'remote',
      token_env: hostForm.token_env.trim() || undefined,
    };
  } else if (hostForm.provider === 'proxmox') {
    config = {
      api_url: hostForm.pve_url.trim(),
      node: hostForm.pve_node.trim(),
      vmid: Number(hostForm.pve_vmid) || 201,
      token_secret_env: 'PVE_TOKEN_SECRET',
    };
  } else if (hostForm.provider === 'ssh') {
    config = { ssh_target: hostForm.ssh_target.trim() };
  }

  const spec: HostSpec = {
    id,
    name: hostForm.name.trim(),
    provider: hostForm.provider,
    lockai_endpoint: hostForm.lockai_endpoint.trim() || 'http://127.0.0.1:7700',
    default_driver: hostForm.default_driver,
    multi_tenant_vm: hostForm.multi_tenant_vm,
    config,
  };

  await app.upsertHost(spec);
  hostForm.id = '';
  hostForm.name = '';
  showAddHost.value = false;
}

async function runHostOp(hostId: string, op: 'status' | 'up' | 'down') {
  busyHostId.value = hostId;
  try {
    if (op === 'status') await app.probeHostStatus(hostId);
    else if (op === 'up') await app.spinUpHost(hostId);
    else await app.spinDownHost(hostId);
  } catch (err) {
    app.addToast('danger', `Host ${op} failed`, String(err));
  } finally {
    busyHostId.value = null;
  }
}

async function triggerUps(mode: 'ob' | 'ob_lb' | 'ol') {
  busySample.value = true;
  try {
    await app.sendSampleUpsTelemetry(mode);
  } catch (err) {
    app.addToast('danger', 'Failed to ingest telemetry', String(err));
  } finally {
    busySample.value = false;
  }
}

async function seedSampleCloudNode() {
  busySample.value = true;
  try {
    await app.ingestInfraTelemetry({
      node_id: 'do-nyc3-lockai-01',
      name: 'DigitalOcean nyc3 (lock-ai)',
      kind: 'digital_ocean_droplet',
      health: 'healthy',
      compute: {
        cpu_usage_pct: 22.5,
        memory_used_mb: 1620,
        memory_total_mb: 4096,
        disk_used_gb: 24,
        disk_total_gb: 80,
        uptime_sec: 864200,
        active_vms: 3,
      },
      labels: { provider: 'digital_ocean', region: 'nyc3' },
    });
    app.addToast('success', 'Cloud VM telemetry ingested', 'do-nyc3-lockai-01');
  } catch (err) {
    app.addToast('danger', 'Failed to ingest telemetry', String(err));
  } finally {
    busySample.value = false;
  }
}

function ramPct(n: InfraSnapshot): number {
  const used = n.compute?.memory_used_mb;
  const total = n.compute?.memory_total_mb;
  if (!used || !total) return 0;
  return Math.min(100, Math.round((used / total) * 100));
}

function diskPct(n: InfraSnapshot): number {
  const used = n.compute?.disk_used_gb;
  const total = n.compute?.disk_total_gb;
  if (!used || !total) return 0;
  return Math.min(100, Math.round((used / total) * 100));
}

function formatRuntime(sec?: number | null): string {
  if (sec == null) return '—';
  const m = Math.floor(sec / 60);
  if (m >= 60) return `${Math.floor(m / 60)}h ${m % 60}m`;
  return `${m}m`;
}

function formatUptime(sec?: number | null): string {
  if (!sec) return '—';
  const d = Math.floor(sec / 86400);
  const h = Math.floor((sec % 86400) / 3600);
  return d > 0 ? `${d}d ${h}h` : `${h}h`;
}

function handleInfraKeydown(ev: KeyboardEvent) {
  if (ev.key !== 'Escape') return;
  if (showHostMachineModal.value) showHostMachineModal.value = false;
  else if (showAddInfra.value) showAddInfra.value = false;
  else if (showAddHost.value) showAddHost.value = false;
  else if (inspectingInfraId.value) inspectingInfraId.value = null;
  else if (inspectingHostId.value) inspectingHostId.value = null;
  else if (inspectingNodeId.value) inspectingNodeId.value = null;
}

function applyInfraRouteAction() {
  const action = typeof route.query.action === 'string' ? route.query.action : '';
  const inspectId = typeof route.query.inspect === 'string' ? route.query.inspect : '';
  const focus = typeof route.query.focus === 'string' ? route.query.focus : '';

  if (action === 'add-machine') {
    addInfraOutput.value = null;
    openAddInfraWizard();
    void router.replace({ path: route.path, query: {} });
    return;
  }
  if (action === 'host-machine' && !isAndroid) {
    showHostMachineModal.value = true;
    void router.replace({ path: route.path, query: {} });
    return;
  }
  if (inspectId) {
    const target = app.managedInfras.find((i) => i.id === inspectId);
    if (target) {
      void openInfraInspector(target).then(() => {
        if (focus === 'leases') {
          void nextTick(() => {
            document
              .getElementById('ae-infra-leases-anchor')
              ?.scrollIntoView({ behavior: 'smooth', block: 'center' });
          });
        }
      });
      void router.replace({ path: route.path, query: {} });
    }
  }
}

watch(
  () => [route.query.action, route.query.inspect, app.managedInfras.length],
  () => {
    applyInfraRouteAction();
  }
);

watch(
  () => app.infraNodes.map((n) => `${n.node_id}:${n.observed_at}:${n.compute?.cpu_usage_pct ?? ''}`).join('|'),
  () => {
    const managedIds = new Set(app.managedInfras.map((i) => i.id));
    for (const n of app.infraNodes) {
      const targetKey = managedIds.has(n.node_id) ? `infra:${n.node_id}` : `node:${n.node_id}`;
      recordTelemetrySample(targetKey, n.compute, n.observed_at);
    }
  },
  { immediate: true }
);

function startCatalogPolling() {
  if (catalogTimer !== null) return;
  // Poll every 10s while Machines is active & visible so the fleet resource graph stays responsive.
  catalogTimer = setInterval(() => {
    if (typeof document !== 'undefined' && document.hidden) return;
    void refreshComputeCatalog();
  }, 10_000);
}

function stopCatalogPolling() {
  if (catalogTimer !== null) {
    clearInterval(catalogTimer);
    catalogTimer = null;
  }
}

onMounted(() => {
  window.addEventListener('keydown', handleInfraKeydown);
  void app.refreshHostEnvironments().catch(() => {});
  void refreshComputeCatalog();
  startCatalogPolling();
  applyInfraRouteAction();
});

onActivated(() => {
  void refreshComputeCatalog();
  startCatalogPolling();
  applyInfraRouteAction();
});

onDeactivated(() => {
  stopCatalogPolling();
});

onUnmounted(() => {
  window.removeEventListener('keydown', handleInfraKeydown);
  stopCatalogPolling();
});
</script>

<template>
  <div class="infra-view">
    <header class="fleet-head">
      <div class="fleet-head__title">
        <div class="machines-title-row">
          <h1 class="ae-page-title">Machines</h1>
          <nav class="machines-subtabs" aria-label="Machines sections">
            <RouterLink to="/infra" class="machines-subtab machines-subtab--active">
              Fleet
            </RouterLink>
            <RouterLink to="/infra/jobs" class="machines-subtab">
              Jobs Queue
              <span
                v-if="fleetStats.jobs + pendingComputeApprovalCount > 0"
                class="machines-subtab__badge mono tabular"
              >
                {{ fleetStats.jobs + pendingComputeApprovalCount }}
              </span>
            </RouterLink>
          </nav>
        </div>
        <p class="fleet-head__sub">
          {{ fleetStats.onlineLabel }} reachable · {{ fleetStats.freeCores }} cores and
          {{ fleetStats.freeRamGb }} GB free for offload · {{ fleetStats.agents }} agents,
          {{ fleetStats.jobs }} jobs running
        </p>
      </div>

      <div class="fleet-head__actions">
        <label class="fleet-search">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true">
            <circle cx="11" cy="11" r="6.5" />
            <path d="M16 16l4.5 4.5" stroke-linecap="round" />
          </svg>
          <input
            v-model="fleetQuery"
            type="search"
            placeholder="Search name, address, toolchain"
            aria-label="Search machines"
          />
        </label>

        <button
          type="button"
          class="ae-btn ae-btn--primary"
          @click="
            addInfraOutput = null;
            openAddInfraWizard();
          "
        >
          Add machine
        </button>

        <button
          type="button"
          class="ae-icon-btn"
          aria-label="More machine actions"
          @click="openFleetOverflowMenu($event)"
        >
          <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
            <circle cx="5" cy="12" r="1.4" fill="currentColor" />
            <circle cx="12" cy="12" r="1.4" fill="currentColor" />
            <circle cx="19" cy="12" r="1.4" fill="currentColor" />
          </svg>
        </button>
      </div>
    </header>

    <!-- Fleet headroom, above the fold: the page answers "can I offload now?"
         before you read a single row. -->
    <div class="fleet-stats">
      <div class="fleet-stat">
        <span class="fleet-stat__label">Reachable</span>
        <span class="fleet-stat__value mono tabular">{{ fleetStats.onlineLabel }}</span>
        <span class="fleet-stat__hint">compute hosts</span>
      </div>
      <div class="fleet-stat">
        <span class="fleet-stat__label">Free cores</span>
        <span class="fleet-stat__value fleet-stat__value--emerald mono tabular">
          {{ fleetStats.freeCores }}
        </span>
        <span class="fleet-stat__hint">across online hosts</span>
      </div>
      <div class="fleet-stat">
        <span class="fleet-stat__label">Free memory</span>
        <span class="fleet-stat__value mono tabular">
          {{ fleetStats.freeRamGb }}<span class="fleet-stat__unit">GB</span>
        </span>
        <span class="fleet-stat__hint">aggregate headroom</span>
      </div>
      <div class="fleet-stat">
        <span class="fleet-stat__label">Running</span>
        <span class="fleet-stat__value mono tabular">{{ fleetStats.agents }}</span>
        <span class="fleet-stat__hint">agents · {{ fleetStats.jobs }} offload jobs</span>
      </div>
      <button
        type="button"
        class="fleet-stat fleet-stat--button"
        :class="{ 'fleet-stat--active': fleetFacet === 'attention' }"
        @click="fleetFacet = fleetFacet === 'attention' ? 'all' : 'attention'"
      >
        <span class="fleet-stat__label">Needs attention</span>
        <span
          class="fleet-stat__value mono tabular"
          :class="fleetStats.attention > 0 ? 'fleet-stat__value--amber' : ''"
        >
          {{ fleetStats.attention }}
        </span>
        <span class="fleet-stat__hint">degraded, offline or failed</span>
      </button>
    </div>

    <div v-if="showSimTools" class="sim-bar">
      <span class="muted" style="font-size: 12px">Simulate:</span>
      <button type="button" class="ae-btn ae-btn--sm" :disabled="busySample" @click="seedSampleCloudNode">
        + Cloud VM (DO)
      </button>
      <button type="button" class="ae-btn ae-btn--sm ae-btn--warning" :disabled="busySample" @click="triggerUps('ob')">
        UPS On-Battery
      </button>
      <button type="button" class="ae-btn ae-btn--sm ae-btn--danger" :disabled="busySample" @click="triggerUps('ob_lb')">
        UPS Low Battery
      </button>
      <button type="button" class="ae-btn ae-btn--sm ae-btn--success" :disabled="busySample" @click="triggerUps('ol')">
        UPS Online
      </button>
    </div>

    <!-- Live Fleet Resource Utilization Graph -->
    <section class="fleet-util" aria-label="Resource utilization">
      <div class="fleet-util__head">
        <div class="fleet-util__title-group">
          <h2 class="fleet-util__title">Resource utilization</h2>
          <span class="fleet-util__sub">
            <template v-if="utilizationSeries.length > 0">
              Live {{ utilizationMetric === 'cpu' ? 'CPU' : 'memory' }} across
              {{ utilizationSeries.length }} {{ utilizationSeries.length === 1 ? 'machine' : 'machines' }}
            </template>
            <template v-else>
              {{ refreshingCatalog ? 'Collecting live machine telemetry…' : 'No live telemetry yet' }}
            </template>
          </span>
        </div>

        <div class="fleet-util__controls">
          <div class="fleet-util__segmented" role="tablist" aria-label="Utilization metric">
            <button
              type="button"
              role="tab"
              class="fleet-util__seg-btn"
              :class="{ 'fleet-util__seg-btn--active': utilizationMetric === 'cpu' }"
              :aria-selected="utilizationMetric === 'cpu'"
              @click="utilizationMetric = 'cpu'"
            >
              CPU
            </button>
            <button
              type="button"
              role="tab"
              class="fleet-util__seg-btn"
              :class="{ 'fleet-util__seg-btn--active': utilizationMetric === 'memory' }"
              :aria-selected="utilizationMetric === 'memory'"
              @click="utilizationMetric = 'memory'"
            >
              Memory
            </button>
          </div>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="refreshingCatalog"
            @click="refreshComputeCatalog()"
          >
            {{ refreshingCatalog ? 'Updating…' : 'Refresh' }}
          </button>
        </div>
      </div>

      <div v-if="utilizationSeries.length > 0" class="fleet-util__body">
        <div class="fleet-util__canvas">
          <div class="fleet-util__yaxis mono tabular" aria-hidden="true">
            <span>100%</span>
            <span>50%</span>
            <span>0%</span>
          </div>
          <div class="fleet-util__svg-wrap">
            <svg
              class="fleet-util__svg"
              viewBox="0 0 640 128"
              preserveAspectRatio="none"
              role="img"
              :aria-label="`Live ${utilizationMetric} utilization graph`"
            >
              <line x1="0" y1="10" x2="640" y2="10" class="fleet-util__grid" vector-effect="non-scaling-stroke" />
              <line x1="0" y1="65" x2="640" y2="65" class="fleet-util__grid" vector-effect="non-scaling-stroke" />
              <line x1="0" y1="120" x2="640" y2="120" class="fleet-util__grid fleet-util__grid--base" vector-effect="non-scaling-stroke" />

              <g
                v-for="s in utilizationSeries"
                :key="s.key"
                :style="{
                  color: s.color,
                  opacity: effectiveFocusedUtilKey && effectiveFocusedUtilKey !== s.key ? 0.22 : 1,
                }"
                class="fleet-util__series"
              >
                <path
                  v-if="effectiveFocusedUtilKey === s.key || utilizationSeries.length <= 2"
                  :d="s.areaPath"
                  fill="currentColor"
                  :fill-opacity="effectiveFocusedUtilKey === s.key ? 0.14 : 0.08"
                />
                <path
                  :d="s.linePath"
                  fill="none"
                  stroke="currentColor"
                  :stroke-width="effectiveFocusedUtilKey === s.key ? 2.4 : 1.9"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  vector-effect="non-scaling-stroke"
                />
              </g>
            </svg>
          </div>
        </div>

        <div class="fleet-util__legend">
          <button
            v-if="utilizationSeries.length > 1"
            type="button"
            class="fleet-util__chip"
            :class="{ 'fleet-util__chip--active': effectiveFocusedUtilKey === null }"
            @click="focusedUtilKey = null"
          >
            All ({{ utilizationSeries.length }})
          </button>
          <button
            v-for="s in utilizationSeries"
            :key="s.key"
            type="button"
            class="fleet-util__chip"
            :class="{ 'fleet-util__chip--active': effectiveFocusedUtilKey === s.key }"
            @click="toggleUtilFocus(s.key)"
          >
            <span class="fleet-util__swatch" :style="{ backgroundColor: s.color }" aria-hidden="true" />
            <span class="fleet-util__chip-name">{{ s.name }}</span>
            <span class="fleet-util__chip-val mono tabular">{{ s.readout }}</span>
          </button>
        </div>
      </div>

      <div v-else class="fleet-util__empty">
        <span class="muted">
          {{
            refreshingCatalog
              ? 'Fetching live CPU and memory samples from online machines…'
              : 'No online machines have reported CPU or memory telemetry yet.'
          }}
        </span>
      </div>
    </section>

    <div class="fleet-body">
      <nav class="fleet-rail" aria-label="Filter machines">
        <button
          v-for="f in fleetFacets"
          :key="f.key"
          type="button"
          class="fleet-rail__item"
          :class="{ 'fleet-rail__item--active': fleetFacet === f.key }"
          @click="fleetFacet = f.key"
        >
          <span class="fleet-rail__label">{{ f.label }}</span>
          <span class="fleet-rail__count mono tabular">{{ f.count }}</span>
        </button>
      </nav>

      <div class="fleet-list">
        <div v-if="fleetRows.length === 0" class="ae-card empty-infra-hint">
          <div class="muted" style="font-size: 12.5px">
            No machines yet. Click <strong>Add machine</strong> to pair a Linux server, workstation,
            or VPS over SSH — or use <strong>Host this machine</strong> to share this one.
          </div>
        </div>
        <div v-else-if="fleetGroups.length === 0" class="ae-empty">
          No machines match this filter.
        </div>

        <section v-for="g in fleetGroups" :key="g.role" class="fleet-group">
          <h2 class="fleet-group__label">
            {{ g.label }}<span class="mono tabular">{{ g.items.length }}</span>
          </h2>

          <ul class="fleet-rows">
            <li v-for="row in g.items" :key="row.key">
              <button
                type="button"
                class="fleet-row"
                :class="{
                  'fleet-row--selected': selectedRow?.key === row.key,
                  'fleet-row--dim': row.dim,
                }"
                @click="openFleetRow(row)"
                @dblclick="inspectFleetRow(row)"
                @contextmenu="onFleetRowContextMenu($event, row)"
              >
                <span class="fleet-row__identity">
                  <span class="fleet-row__name">{{ row.name }}</span>
                  <span class="fleet-row__address mono">{{ row.address }}</span>
                </span>

                <span class="fleet-row__state">
                  <span class="fleet-chip" :class="`fleet-chip--${row.stateTone}`">
                    <span
                      class="fleet-dot"
                      :class="{ 'fleet-dot--live': row.live }"
                      aria-hidden="true"
                    />
                    {{ row.stateLabel }}
                  </span>
                  <span
                    v-if="row.stall && !row.dim"
                    class="fleet-row__stall"
                    :class="`fleet-row__stall--${row.stall.tone}`"
                    :title="row.stall.detail"
                  >
                    {{ row.stall.label }}
                  </span>
                  <span
                    v-else-if="row.availability"
                    class="fleet-row__availability"
                    :class="`fleet-row__availability--${row.availabilityTone}`"
                  >
                    {{ row.availability }}
                  </span>
                </span>

                <span class="fleet-row__cpu">
                  <template v-if="row.capacity?.cpuPct != null">
                    <svg
                      v-if="sparkPath(row.history, 72, 20)"
                      class="fleet-spark"
                      :class="`fleet-spark--${loadTone(row.capacity.cpuPct)}`"
                      width="72"
                      height="20"
                      viewBox="0 0 72 20"
                      aria-hidden="true"
                    >
                      <path
                        :d="sparkPath(row.history, 72, 20)"
                        fill="none"
                        stroke="currentColor"
                        stroke-width="1.75"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                      />
                    </svg>
                    <span v-else class="ae-meter fleet-row__bar">
                      <span
                        class="ae-meter__fill"
                        :class="`ae-meter__fill--${loadTone(row.capacity.cpuPct)}`"
                        :style="{ width: `${Math.min(100, row.capacity.cpuPct)}%` }"
                      />
                    </span>
                    <span class="fleet-row__readout mono tabular">
                      {{ Math.round(row.capacity.cpuPct) }}%
                    </span>
                  </template>
                  <span v-else class="fleet-row__readout mono">—</span>
                </span>

                <span class="fleet-row__mem">
                  <template v-if="row.capacity?.ramTotalMb != null">
                    <span class="fleet-row__readout mono tabular">{{ rowFreeRamLabel(row) }}</span>
                    <span class="ae-meter fleet-row__bar">
                      <span
                        class="ae-meter__fill"
                        :class="`ae-meter__fill--${loadTone(rowRamPct(row))}`"
                        :style="{ width: `${rowRamPct(row)}%` }"
                      />
                    </span>
                  </template>
                  <span v-else-if="row.battery" class="fleet-row__readout mono tabular">
                    {{ row.battery.battery_charge_pct?.toFixed(0) ?? '—' }}% ·
                    {{ formatRuntime(row.battery.battery_runtime_sec) }}
                  </span>
                  <span v-else class="fleet-row__readout mono">—</span>
                </span>

                <span class="fleet-row__work mono tabular">{{ row.agents || '·' }}</span>

                <svg
                  class="fleet-row__chevron"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.8"
                  aria-hidden="true"
                >
                  <path d="M9.5 5.5l6.5 6.5-6.5 6.5" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>

              <p v-if="row.note && row.attention" class="fleet-row__note">{{ row.note }}</p>
            </li>
          </ul>
        </section>
      </div>

      <aside v-if="selectedRow" class="fleet-detail" aria-label="Machine details">
        <div class="fleet-detail__head">
          <div class="fleet-detail__id">
            <h2 class="fleet-detail__name">{{ selectedRow.name }}</h2>
            <span v-if="detailRoleLine" class="fleet-detail__role">{{ detailRoleLine }}</span>
          </div>
          <span class="fleet-chip" :class="`fleet-chip--${selectedRow.stateTone}`">
            <span class="fleet-dot" :class="{ 'fleet-dot--live': selectedRow.live }" aria-hidden="true" />
            {{ selectedRow.stateLabel }}
          </span>
        </div>

        <p v-if="selectedRow.note" class="fleet-detail__note">{{ selectedRow.note }}</p>

        <div v-if="selectedRow.capacity || selectedRow.battery" class="fleet-detail__meters">
          <div v-if="selectedRowTrend" class="fleet-detail__trend">
            <div class="fleet-meter__head">
              <span class="fleet-meter__label">{{ selectedRowTrend.label }}</span>
              <span class="fleet-meter__readout mono tabular">
                {{ Math.round(selectedRowTrend.latest) }}% · {{ selectedRowTrend.pointCount }}
                {{ selectedRowTrend.pointCount === 1 ? 'sample' : 'samples' }}
              </span>
            </div>
            <svg
              class="fleet-detail__spark"
              :class="`fleet-spark--${selectedRowTrend.tone}`"
              viewBox="0 0 280 56"
              preserveAspectRatio="none"
              aria-hidden="true"
            >
              <line x1="0" y1="28" x2="280" y2="28" class="fleet-util__grid" vector-effect="non-scaling-stroke" />
              <path :d="selectedRowTrend.areaPath" fill="currentColor" fill-opacity="0.12" />
              <path
                :d="selectedRowTrend.linePath"
                fill="none"
                stroke="currentColor"
                stroke-width="1.8"
                stroke-linecap="round"
                stroke-linejoin="round"
                vector-effect="non-scaling-stroke"
              />
            </svg>
          </div>

          <div v-if="selectedRow.capacity?.cpuPct != null" class="fleet-meter">
            <div class="fleet-meter__head">
              <span class="fleet-meter__label">CPU</span>
              <span class="fleet-meter__readout mono tabular">
                {{ Math.round(selectedRow.capacity.cpuPct) }}%<template v-if="selectedRow.capacity.cores">
                  of {{ selectedRow.capacity.cores }} cores</template>
              </span>
            </div>
            <div class="ae-meter">
              <div
                class="ae-meter__fill"
                :class="`ae-meter__fill--${loadTone(selectedRow.capacity.cpuPct)}`"
                :style="{ width: `${Math.min(100, selectedRow.capacity.cpuPct)}%` }"
              />
            </div>
          </div>

          <div v-if="selectedRow.capacity?.ramTotalMb != null" class="fleet-meter">
            <div class="fleet-meter__head">
              <span class="fleet-meter__label">Memory</span>
              <span class="fleet-meter__readout mono tabular">
                {{ ((selectedRow.capacity.ramUsedMb ?? 0) / 1024).toFixed(1) }} /
                {{ (selectedRow.capacity.ramTotalMb / 1024).toFixed(0) }} GB
              </span>
            </div>
            <div class="ae-meter">
              <div
                class="ae-meter__fill"
                :class="`ae-meter__fill--${loadTone(rowRamPct(selectedRow))}`"
                :style="{ width: `${rowRamPct(selectedRow)}%` }"
              />
            </div>
          </div>

          <div
            v-if="
              selectedRow.capacity &&
              (selectedRow.capacity.ioPressurePct != null ||
                selectedRow.capacity.dbLatencyMs != null ||
                selectedRow.capacity.eventLoopStallMs != null ||
                selectedRow.capacity.dbSizeMb != null)
            "
            class="fleet-io-health"
          >
            <div class="fleet-meter__head">
              <span class="fleet-meter__label">I/O &amp; Daemon Health</span>
              <span
                v-if="selectedRow.stall"
                class="fleet-row__stall"
                :class="`fleet-row__stall--${selectedRow.stall.tone}`"
              >
                {{ selectedRow.stall.label }}
              </span>
            </div>
            <div class="fleet-io-health__grid">
              <div v-if="selectedRow.capacity.ioPressurePct != null" class="fleet-io-stat">
                <span class="fleet-io-stat__label">I/O Pressure</span>
                <span
                  class="fleet-io-stat__val mono tabular"
                  :class="
                    selectedRow.capacity.ioPressurePct >= 30
                      ? 'fleet-io-stat__val--rose'
                      : selectedRow.capacity.ioPressurePct >= 15
                        ? 'fleet-io-stat__val--amber'
                        : 'fleet-io-stat__val--emerald'
                  "
                >
                  {{ selectedRow.capacity.ioPressurePct.toFixed(1) }}%
                </span>
              </div>
              <div v-if="selectedRow.capacity.dbLatencyMs != null" class="fleet-io-stat">
                <span class="fleet-io-stat__label">DB Probe</span>
                <span
                  class="fleet-io-stat__val mono tabular"
                  :class="
                    selectedRow.capacity.dbLatencyMs >= 1000
                      ? 'fleet-io-stat__val--rose'
                      : selectedRow.capacity.dbLatencyMs >= 250
                        ? 'fleet-io-stat__val--amber'
                        : 'fleet-io-stat__val--emerald'
                  "
                >
                  {{ formatLatencyMs(selectedRow.capacity.dbLatencyMs) }}
                </span>
              </div>
              <div v-if="selectedRow.capacity.eventLoopStallMs != null" class="fleet-io-stat">
                <span class="fleet-io-stat__label">Loop Lag (5m)</span>
                <span
                  class="fleet-io-stat__val mono tabular"
                  :class="
                    selectedRow.capacity.eventLoopStallMs >= 5000
                      ? 'fleet-io-stat__val--rose'
                      : selectedRow.capacity.eventLoopStallMs >= 1500
                        ? 'fleet-io-stat__val--amber'
                        : 'fleet-io-stat__val--emerald'
                  "
                >
                  {{ formatLatencyMs(selectedRow.capacity.eventLoopStallMs) }}
                </span>
              </div>
              <div v-if="selectedRow.capacity.dbSizeMb != null" class="fleet-io-stat">
                <span class="fleet-io-stat__label">SQLite DB</span>
                <span class="fleet-io-stat__val mono tabular">
                  {{ selectedRow.capacity.dbSizeMb.toFixed(0) }} MB
                </span>
              </div>
            </div>
          </div>

          <div v-if="selectedRow.capacity && selectedRow.capacity.disks.length > 0" class="fleet-disks">
            <div class="fleet-meter__head">
              <span class="fleet-meter__label">Disks &amp; I/O</span>
              <span class="fleet-meter__readout mono tabular">
                {{ selectedRow.capacity.disks.length }}
                {{ selectedRow.capacity.disks.length === 1 ? 'volume' : 'volumes' }}
              </span>
            </div>
            <div
              v-for="disk in selectedRow.capacity.disks"
              :key="`${disk.mountPoint}:${disk.device ?? ''}`"
              class="fleet-disk-item"
              :class="{ 'fleet-disk-item--stalling': disk.stalling }"
            >
              <div class="fleet-disk-item__head">
                <span class="fleet-disk-item__mount mono" :title="disk.mountPoint">
                  {{ disk.mountPoint }}
                </span>
                <span v-if="disk.isDbDisk" class="fleet-disk-item__badge">DB</span>
                <span v-if="disk.device || disk.fsType" class="fleet-disk-item__meta mono">
                  {{ [disk.device, disk.fsType].filter(Boolean).join(' · ') }}
                </span>
                <span class="fleet-disk-item__cap mono tabular">
                  {{ disk.usedGb.toFixed(0) }} / {{ disk.totalGb.toFixed(0) }} GB ({{ disk.usedPct }}%)
                </span>
              </div>
              <div class="ae-meter">
                <div
                  class="ae-meter__fill"
                  :class="`ae-meter__fill--${loadTone(disk.usedPct)}`"
                  :style="{ width: `${disk.usedPct}%` }"
                />
              </div>
              <div
                v-if="disk.ioUtilPct != null || disk.readMbS != null || disk.writeMbS != null"
                class="fleet-disk-item__io"
              >
                <span class="fleet-disk-item__rate mono tabular">
                  {{ formatDiskIoRate(disk.readMbS, disk.writeMbS) }}
                </span>
                <span
                  v-if="disk.ioUtilPct != null"
                  class="fleet-disk-item__util mono tabular"
                  :class="
                    disk.ioUtilPct >= 90
                      ? 'fleet-io-stat__val--rose'
                      : disk.ioUtilPct >= 75
                        ? 'fleet-io-stat__val--amber'
                        : ''
                  "
                >
                  {{ Math.round(disk.ioUtilPct) }}% busy
                </span>
              </div>
              <div v-if="disk.ioUtilPct != null" class="ae-meter fleet-disk-item__io-bar">
                <div
                  class="ae-meter__fill"
                  :class="`ae-meter__fill--${loadTone(disk.ioUtilPct)}`"
                  :style="{ width: `${Math.min(100, disk.ioUtilPct)}%` }"
                />
              </div>
            </div>
          </div>

          <div v-if="selectedRow.battery" class="fleet-meter">
            <div class="fleet-meter__head">
              <span class="fleet-meter__label">Battery</span>
              <span class="fleet-meter__readout mono tabular">
                {{ selectedRow.battery.battery_charge_pct?.toFixed(0) ?? '—' }}% ·
                {{ formatRuntime(selectedRow.battery.battery_runtime_sec) }} left
              </span>
            </div>
            <div class="ae-meter">
              <div
                class="ae-meter__fill ae-meter__fill--rose"
                :style="{ width: `${Math.min(100, selectedRow.battery.battery_charge_pct ?? 0)}%` }"
              />
            </div>
          </div>
        </div>

        <dl class="fleet-detail__facts">
          <div v-if="selectedRow.availability">
            <dt>Availability</dt>
            <dd>{{ selectedRow.availability }}</dd>
          </div>
          <div>
            <dt>Address</dt>
            <dd class="mono">{{ selectedRow.address }}</dd>
          </div>
          <div v-if="selectedRow.network">
            <dt>Network</dt>
            <dd>{{ selectedRow.network }}</dd>
          </div>
          <div v-if="selectedRow.auth">
            <dt>Auth</dt>
            <dd>{{ authLabel(selectedRow.auth) }}</dd>
          </div>
          <div v-if="selectedRow.allocation">
            <dt>Sessions</dt>
            <dd :title="describeAllocationMode(selectedRow.allocation)">
              {{ selectedRow.allocation.replace(/_/g, ' ') }}
            </dd>
          </div>
          <div>
            <dt>Work</dt>
            <dd>{{ selectedRow.agents }} agents · {{ selectedRow.jobs }} jobs</dd>
          </div>
          <div v-if="selectedRow.gpu">
            <dt>GPU</dt>
            <dd>{{ selectedRow.gpu }}</dd>
          </div>
          <div v-if="selectedRow.version">
            <dt>Version</dt>
            <dd class="mono">v{{ selectedRow.version }}</dd>
          </div>
        </dl>

        <div v-if="selectedRow.toolchains.length > 0" class="fleet-detail__chips">
          <span class="fleet-detail__chips-label">Toolchains</span>
          <div>
            <span v-for="t in selectedRow.toolchains" :key="t" class="ae-pill mono">{{ t }}</span>
          </div>
        </div>

        <div v-if="selectedRow.strictMode || selectedRow.directSsh" class="fleet-detail__flags">
          <span v-if="selectedRow.strictMode" class="ae-pill ae-pill--amber">Strict mode</span>
          <span v-if="selectedRow.directSsh" class="ae-pill ae-pill--rose">Direct SSH opt-in</span>
        </div>

        <div class="fleet-detail__actions">
          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="inspectFleetRow(selectedRow)">
            {{ selectedRow.infra && getStationSetupState(selectedRow.infra) === 'failed' ? 'Fix & retry' : 'Settings' }}
          </button>
          <button
            v-if="selectedRow.infra"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="busyInfraId === selectedRow.infra.id"
            @click="probeInfra(selectedRow.infra.id)"
          >
            {{ busyInfraId === selectedRow.infra.id ? '…' : 'Probe' }}
          </button>
          <button
            v-if="selectedRow.isSelf && !isAndroid"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="showHostMachineModal = true"
          >
            {{ isLocalMachineHosted ? 'Hosting settings' : 'Host this machine' }}
          </button>
        </div>

        <!-- Offload policy lives on the machine it governs, not in a page-level panel. -->
        <AeComputePolicyPanel
          v-if="selectedRow.infra || selectedRow.isSelf"
          :key="selectedRow.key"
          :infra-id="selectedRow.isSelf ? 'local-pc' : (selectedRow.infra?.id ?? '')"
          :infra-name="selectedRow.name"
          :is-local="selectedRow.isSelf"
          :initial-policy="
            selectedRow.isSelf
              ? (app.localInfra?.config?.compute_policy ?? null)
              : (selectedRow.infra?.compute_policy ?? null)
          "
          @updated="onLocalComputePolicyUpdated"
        />
      </aside>
    </div>

    <!-- Host This Machine Modal (Desktop only — teleported real modal overlay, simplified) -->
    <Teleport to="body">
      <div
        v-if="showHostMachineModal && !isAndroid"
        class="ae-scrim"
        @click.self="showHostMachineModal = false"
      >
        <div
          class="ae-modal local-host-modal"
          role="dialog"
          aria-modal="true"
          aria-labelledby="host-machine-modal-title"
        >
          <div class="ae-section-header local-host-modal__head">
            <div>
              <div class="local-infra-title-row">
                <h2 id="host-machine-modal-title" style="margin: 0; font-size: 16px">
                  Host This Machine
                </h2>
                <span
                  class="ae-pill"
                  :class="isLocalMachineHosted ? 'ae-pill--emerald' : ''"
                >
                  {{ isLocalMachineHosted ? 'Active' : 'Local Only' }}
                </span>
              </div>
              <p class="muted" style="font-size: 12px; margin: 4px 0 0">
                Make this PC reachable from your phone, browser, or other machines.
              </p>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showHostMachineModal = false"
            >
              Close
            </button>
          </div>

          <div class="local-host-toggle-card">
            <div>
              <div class="local-host-toggle-title">
                {{ isLocalMachineHosted ? 'Remote hosting is enabled' : 'Remote hosting is off' }}
              </div>
              <div class="muted" style="font-size: 11.5px; margin-top: 2px">
                {{
                  isLocalMachineHosted
                    ? `Listening via ${app.localInfra?.config.connectivity || 'tailscale'} (${authLabel(app.localInfra?.config.auth_mode || 'pairing_token')})`
                    : 'Turn on hosting to connect to this machine over Tailscale, NetBird, or LAN.'
                }}
              </div>
            </div>
            <button
              type="button"
              class="ae-btn"
              :class="isLocalMachineHosted ? 'ae-btn--danger' : 'ae-btn--primary'"
              :disabled="busyLocalInfra"
              @click="toggleLocalHostInfra"
            >
              {{
                busyLocalInfra
                  ? 'Updating…'
                  : isLocalMachineHosted
                    ? 'Stop Hosting'
                    : 'Start Hosting'
              }}
            </button>
          </div>

          <!-- Network -->
          <div class="host-modal-section">
            <div class="host-modal-section__head">
              <span class="host-modal-label">Network</span>
              <span
                v-if="
                  (!app.localInfra?.config.connectivity ||
                    app.localInfra.config.connectivity === 'tailscale') &&
                  app.localInfra?.tailscale
                "
                class="ae-pill"
                :class="app.localInfra.tailscale.active ? 'ae-pill--emerald' : 'ae-pill--amber'"
                style="font-size: 10.5px"
              >
                {{
                  app.localInfra.tailscale.active
                    ? app.localInfra.tailscale.dns_name || app.localInfra.tailscale.ip
                    : 'Tailscale inactive'
                }}
              </span>
              <span
                v-else-if="
                  app.localInfra?.config.connectivity === 'netbird' && app.localInfra?.netbird
                "
                class="ae-pill"
                :class="app.localInfra.netbird.active ? 'ae-pill--cyan' : 'ae-pill--amber'"
                style="font-size: 10.5px"
              >
                {{
                  app.localInfra.netbird.active
                    ? app.localInfra.netbird.fqdn || app.localInfra.netbird.ip
                    : 'NetBird inactive'
                }}
              </span>
            </div>

            <div class="ae-segmented host-modal-segmented">
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{
                  'ae-segmented__btn--active':
                    !app.localInfra?.config.connectivity ||
                    app.localInfra.config.connectivity === 'tailscale',
                }"
                :disabled="busyLocalInfra"
                @click="setLocalConnectivity('tailscale')"
              >
                Tailscale
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{
                  'ae-segmented__btn--active': app.localInfra?.config.connectivity === 'netbird',
                }"
                :disabled="busyLocalInfra"
                @click="setLocalConnectivity('netbird')"
              >
                NetBird
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{
                  'ae-segmented__btn--active': app.localInfra?.config.connectivity === 'lan_only',
                }"
                :disabled="busyLocalInfra"
                @click="setLocalConnectivity('lan_only')"
              >
                LAN Only
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{
                  'ae-segmented__btn--active': app.localInfra?.config.connectivity === 'public_port',
                }"
                :disabled="busyLocalInfra"
                @click="setLocalConnectivity('public_port')"
              >
                Open Port
              </button>
            </div>

            <!-- Context-sensitive Tailscale 1-click setup -->
            <template
              v-if="
                (!app.localInfra?.config.connectivity ||
                  app.localInfra.config.connectivity === 'tailscale') &&
                !app.localInfra?.tailscale?.active
              "
            >
              <div class="host-inline-action-row">
                <span class="muted" style="font-size: 11.5px">
                  Private WireGuard mesh with zero open ports.
                </span>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="showLocalTsSetup = !showLocalTsSetup"
                >
                  {{ showLocalTsSetup ? 'Hide Setup' : 'Setup Tailscale' }}
                </button>
              </div>
              <div v-if="showLocalTsSetup" class="host-subpanel">
                <div style="display: flex; gap: 14px; flex-wrap: wrap; font-size: 12px">
                  <label style="display: flex; align-items: center; gap: 6px; cursor: pointer">
                    <input v-model="localTsForm.install_windows_client" type="checkbox" />
                    <span>Install Windows Client (winget)</span>
                  </label>
                  <label
                    v-if="!localTsForm.install_windows_client"
                    style="display: flex; align-items: center; gap: 6px; cursor: pointer"
                  >
                    <input v-model="localTsForm.advertise_lan_subnet" type="checkbox" />
                    <span>Advertise LAN subnet</span>
                  </label>
                </div>
                <div v-if="!localTsForm.install_windows_client" class="ae-grid-2">
                  <input
                    v-model="localTsForm.auth_key"
                    type="password"
                    class="ae-input ae-input--sm mono"
                    placeholder="Optional auth key (tskey-auth-...)"
                    autocomplete="off"
                  />
                  <input
                    v-model="localTsForm.sudo_password"
                    type="password"
                    class="ae-input ae-input--sm mono"
                    :placeholder="
                      localTsResult?.needs_sudo_password
                        ? 'Sudo password required'
                        : 'Optional sudo password'
                    "
                    autocomplete="off"
                  />
                </div>
                <div style="display: flex; gap: 8px; align-items: center; flex-wrap: wrap">
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="localTsBusy"
                    @click="runLocalTailscaleSetup"
                  >
                    {{ localTsBusy ? 'Setting up…' : 'Run Tailscale Setup' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="app.refreshLocalInfra()"
                  >
                    Refresh
                  </button>
                </div>
                <div v-if="localTsResult" class="status-note" style="display: flex; flex-direction: column; gap: 6px">
                  <div v-if="localTsResult.auth_url" style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
                    <a
                      v-if="safeHttpUrl(localTsResult.auth_url)"
                      :href="safeHttpUrl(localTsResult.auth_url) ?? undefined"
                      target="_blank"
                      rel="noopener noreferrer"
                      class="ae-btn ae-btn--primary ae-btn--sm"
                      @click="openExternalLink(localTsResult.auth_url, $event)"
                    >
                      Open Tailscale Login
                    </a>
                    <span class="mono muted" style="font-size: 11px">{{ localTsResult.auth_url }}</span>
                  </div>
                  <div v-if="localTsResult.ip || localTsResult.dns_name" class="mono" style="font-size: 11.5px; color: var(--ae-emerald-fg)">
                    Connected: {{ localTsResult.dns_name || localTsResult.ip }}
                  </div>
                  <pre v-if="localTsResult.output" class="mono" style="margin: 0; white-space: pre-wrap; font-size: 11px; max-height: 100px; overflow: auto">{{ localTsResult.output }}</pre>
                </div>
              </div>
            </template>

            <!-- Context-sensitive NetBird 1-click setup -->
            <template
              v-else-if="
                app.localInfra?.config.connectivity === 'netbird' && !app.localInfra?.netbird?.active
              "
            >
              <div class="host-inline-action-row">
                <span class="muted" style="font-size: 11.5px">
                  WireGuard mesh via NetBird Cloud or self-hosted server.
                </span>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="showLocalNbSetup = !showLocalNbSetup"
                >
                  {{ showLocalNbSetup ? 'Hide Setup' : 'Setup NetBird' }}
                </button>
              </div>
              <div v-if="showLocalNbSetup" class="host-subpanel">
                <label style="display: flex; align-items: center; gap: 6px; cursor: pointer; font-size: 12px">
                  <input v-model="localNbForm.install_windows_client" type="checkbox" />
                  <span>Install Windows Client (winget)</span>
                </label>
                <div v-if="!localNbForm.install_windows_client" class="ae-grid-2">
                  <input
                    v-model="localNbForm.setup_key"
                    type="password"
                    class="ae-input ae-input--sm mono"
                    placeholder="Optional setup key"
                    autocomplete="off"
                  />
                  <input
                    v-model="localNbForm.management_url"
                    type="url"
                    class="ae-input ae-input--sm mono"
                    placeholder="Optional management URL"
                    autocomplete="off"
                  />
                </div>
                <input
                  v-if="!localNbForm.install_windows_client"
                  v-model="localNbForm.sudo_password"
                  type="password"
                  class="ae-input ae-input--sm mono"
                  :placeholder="
                    localNbResult?.needs_sudo_password
                      ? 'Sudo password required'
                      : 'Optional sudo password'
                  "
                  autocomplete="off"
                />
                <div style="display: flex; gap: 8px; align-items: center; flex-wrap: wrap">
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="localNbBusy"
                    @click="runLocalNetbirdSetup"
                  >
                    {{ localNbBusy ? 'Setting up…' : 'Run NetBird Setup' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="app.refreshLocalInfra()"
                  >
                    Refresh
                  </button>
                </div>
                <div v-if="localNbResult" class="status-note" style="display: flex; flex-direction: column; gap: 6px">
                  <div v-if="localNbResult.auth_url" style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
                    <a
                      v-if="safeHttpUrl(localNbResult.auth_url)"
                      :href="safeHttpUrl(localNbResult.auth_url) ?? undefined"
                      target="_blank"
                      rel="noopener noreferrer"
                      class="ae-btn ae-btn--primary ae-btn--sm"
                      @click="openExternalLink(localNbResult.auth_url, $event)"
                    >
                      Open NetBird Login
                    </a>
                    <span class="mono muted" style="font-size: 11px">{{ localNbResult.auth_url }}</span>
                  </div>
                  <div v-if="localNbResult.ip || localNbResult.fqdn" class="mono" style="font-size: 11.5px; color: var(--ae-cyan-fg)">
                    Connected: {{ localNbResult.fqdn || localNbResult.ip }}
                  </div>
                  <pre v-if="localNbResult.output" class="mono" style="margin: 0; white-space: pre-wrap; font-size: 11px; max-height: 100px; overflow: auto">{{ localNbResult.output }}</pre>
                </div>
              </div>
            </template>

            <!-- Context-sensitive Open Port settings -->
            <div
              v-else-if="app.localInfra?.config.connectivity === 'public_port'"
              class="host-subpanel"
            >
              <div style="display: flex; gap: 6px; align-items: center">
                <input
                  v-model="localPublicUrl"
                  type="url"
                  class="ae-input ae-input--sm mono"
                  style="flex: 1"
                  placeholder="https://pc.yourdomain.com"
                />
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="busyLocalInfra"
                  @click="setLocalConnectivity('public_port')"
                >
                  Save URL
                </button>
              </div>
              <details v-if="app.localInfra?.firewall_help" class="host-disclosure">
                <summary>Firewall commands (TCP {{ app.localInfra.firewall_help.port }})</summary>
                <div class="host-fw-rows mono">
                  <div class="host-fw-row">
                    <span>{{ app.localInfra.firewall_help.windows_powershell }}</span>
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      @click="copyString(app.localInfra.firewall_help.windows_powershell, 'fw-win')"
                    >
                      {{ copiedText === 'fw-win' ? 'Copied' : 'Copy' }}
                    </button>
                  </div>
                  <div class="host-fw-row">
                    <span>{{ app.localInfra.firewall_help.linux_ufw }}</span>
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      @click="copyString(app.localInfra.firewall_help.linux_ufw, 'fw-ufw')"
                    >
                      {{ copiedText === 'fw-ufw' ? 'Copied' : 'Copy' }}
                    </button>
                  </div>
                </div>
              </details>
            </div>
          </div>

          <!-- Access -->
          <div class="host-modal-section">
            <div class="host-modal-section__head">
              <span class="host-modal-label">Access</span>
              <button
                v-if="app.localInfra?.account_oidc_available && app.localInfra?.config.auth_mode !== 'oidc'"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="busyLocalInfra"
                @click="useMyAccountOidcForLocal"
              >
                Use My Login
              </button>
              <button
                v-else-if="app.localInfra?.config.auth_mode === 'pairing_token'"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="busyLocalInfra"
                @click="rotateLocalToken"
              >
                Rotate Token
              </button>
            </div>

            <div class="ae-segmented host-modal-segmented">
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{
                  'ae-segmented__btn--active':
                    !app.localInfra || app.localInfra.config.auth_mode === 'pairing_token',
                }"
                :disabled="busyLocalInfra"
                @click="setLocalInfraAuthMode('pairing_token')"
              >
                Pairing Token
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': app.localInfra?.config.auth_mode === 'oidc' }"
                :disabled="busyLocalInfra"
                @click="setLocalInfraAuthMode('oidc')"
              >
                Account (OIDC)
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': app.localInfra?.config.auth_mode === 'disabled' }"
                :disabled="busyLocalInfra"
                @click="setLocalInfraAuthMode('disabled')"
              >
                Open
              </button>
            </div>

            <div
              v-if="isLocalOnlyDataStore && app.localInfra?.config.auth_mode === 'oidc'"
              class="muted"
              style="font-size: 11.5px"
            >
              Sign in with a synced account to use automatic account login, or configure a custom OIDC provider below.
            </div>

            <details v-if="app.localInfra?.config.auth_mode === 'oidc'" class="host-disclosure">
              <summary>Custom OIDC provider settings</summary>
              <div class="ae-grid-2" style="margin-top: 8px">
                <input
                  v-model="localOidcIssuer"
                  type="url"
                  class="ae-input ae-input--sm mono"
                  placeholder="Issuer URL (e.g. https://accounts.google.com)"
                />
                <div style="display: flex; gap: 6px">
                  <input
                    v-model="localOidcClientId"
                    type="text"
                    class="ae-input ae-input--sm mono"
                    placeholder="Client ID"
                  />
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="busyLocalInfra"
                    @click="setLocalInfraAuthMode('oidc')"
                  >
                    Save
                  </button>
                </div>
              </div>
            </details>

            <div v-if="latestLocalToken" class="endpoint-chip endpoint-chip--token">
              <span class="mono" style="font-size: 11.5px; overflow: hidden; text-overflow: ellipsis">
                Token: {{ latestLocalToken }}
              </span>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="copyString(latestLocalToken, 'local-token')"
              >
                {{ copiedText === 'local-token' ? 'Copied' : 'Copy' }}
              </button>
            </div>
            <div
              v-else-if="
                app.localInfra?.config.enabled &&
                app.localInfra.config.pairing_token_hint &&
                app.localInfra.config.auth_mode === 'pairing_token'
              "
              class="muted mono"
              style="font-size: 11.5px"
            >
              Vault token: {{ app.localInfra.config.pairing_token_hint }}
            </div>
          </div>

          <!-- Active Endpoints -->
          <div
            v-if="app.localInfra?.config.enabled && (app.localInfra.endpoints?.length ?? 0) > 0"
            class="host-modal-section"
          >
            <span class="host-modal-label">Reachable Endpoints</span>
            <div class="host-endpoint-list">
              <div
                v-for="ep in (app.localInfra.endpoints ?? []).slice(0, 4)"
                :key="ep.url"
                class="host-endpoint-row"
              >
                <span class="ae-pill mono" style="font-size: 10px">{{ ep.kind }}</span>
                <span class="mono host-endpoint-url">{{ ep.url }}</span>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="copyString(ep.url, ep.url)"
                >
                  {{ copiedText === ep.url ? 'Copied' : 'Copy' }}
                </button>
              </div>
            </div>
          </div>

          <!-- Advanced: Storage Paths -->
          <details class="host-disclosure host-disclosure--section">
            <summary>Advanced: Workspace &amp; VM paths</summary>
            <div class="host-subpanel" style="margin-top: 8px">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Default Workspace Path</label>
                  <input
                    v-model="localWorkspacePath"
                    type="text"
                    class="ae-input ae-input--sm mono"
                    placeholder="~/metrodeck/workspaces"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">VM Storage Path (optional)</label>
                  <input
                    v-model="localVmStoragePath"
                    type="text"
                    class="ae-input ae-input--sm mono"
                    placeholder="~/metrodeck/vms"
                  />
                </div>
              </div>
              <div style="display: flex; align-items: center; gap: 10px">
                <button
                  type="button"
                  class="ae-btn ae-btn--sm"
                  :disabled="savingLocalPaths"
                  @click="saveLocalStationPaths"
                >
                  {{ savingLocalPaths ? 'Saving…' : 'Save Paths' }}
                </button>
                <span v-if="localPathsSavedAt" class="muted" style="font-size: 11px">
                  Saved {{ localPathsSavedAt }}
                </span>
              </div>
            </div>
          </details>
        </div>
      </div>
    </Teleport>

    <!-- Host Management Drawer (Click any Compute Host / Cloud VM) -->
    <Teleport to="body">
      <div v-if="inspectingHost" class="drawer-scrim" @click.self="inspectingHostId = null">
        <aside class="drawer-panel">
          <header class="drawer-head">
            <div>
              <h2 style="margin: 0; font-size: 16px">{{ inspectingHost.name }}</h2>
              <div class="muted" style="font-size: 12px; margin-top: 2px">
                {{ providerLabel(inspectingHost.provider) }} · {{ inspectingHost.default_driver }}
              </div>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="inspectingHostId = null"
            >
              Close
            </button>
          </header>

          <div class="drawer-body">
            <div class="detail-kv">
              <span class="muted">Endpoint</span>
              <span class="mono">{{ inspectingHost.lockai_endpoint }}</span>
            </div>
            <div class="detail-kv">
              <span class="muted">Mode</span>
              <span>{{ inspectingHost.multi_tenant_vm ? 'Shared VM' : 'Dedicated VM' }}</span>
            </div>
            <div class="detail-kv">
              <span class="muted">Hosted Agents</span>
              <strong class="mono">{{ agentCountForHost(inspectingHost.id) }}</strong>
            </div>

            <div style="display: flex; gap: 8px; flex-wrap: wrap">
              <button
                type="button"
                class="ae-btn ae-btn--primary"
                @click="
                  router.push({
                    path: '/terminals',
                    query: { host: inspectingHost.id, open: '1' },
                  })
                "
              >
                Open Terminal
              </button>
              <button
                type="button"
                class="ae-btn"
                :disabled="busyHostId === inspectingHost.id"
                @click="runHostOp(inspectingHost.id, 'status')"
              >
                Check Health
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--success"
                :disabled="busyHostId === inspectingHost.id"
                @click="runHostOp(inspectingHost.id, 'up')"
              >
                Spin Up
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--danger"
                :disabled="busyHostId === inspectingHost.id"
                @click="runHostOp(inspectingHost.id, 'down')"
              >
                Spin Down
              </button>
            </div>

            <div v-if="app.hostStatuses[inspectingHost.id]?.detail" class="status-note mono">
              {{ app.hostStatuses[inspectingHost.id].detail }}
            </div>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Node Telemetry Detail Drawer -->
    <Teleport to="body">
      <div v-if="inspectingNode" class="drawer-scrim" @click.self="inspectingNodeId = null">
        <aside class="drawer-panel">
          <header class="drawer-head">
            <div>
              <h2 style="margin: 0; font-size: 16px">{{ inspectingNode.name }}</h2>
              <div class="mono muted" style="font-size: 11px; margin-top: 2px">
                {{ inspectingNode.node_id }} · {{ formatKind(inspectingNode.kind) }}
              </div>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="inspectingNodeId = null"
            >
              Close
            </button>
          </header>

          <div class="drawer-body">
            <AeUpsGaugeCard v-if="inspectingNode.ups" :snapshot="inspectingNode" compact />
            <template v-if="inspectingNode.compute">
              <div class="detail-grid">
                <div class="detail-stat">
                  <span class="muted">CPU</span>
                  <strong class="mono">{{ inspectingNode.compute.cpu_usage_pct?.toFixed(1) ?? '—' }}%</strong>
                </div>
                <div class="detail-stat">
                  <span class="muted">Memory</span>
                  <strong class="mono">{{ ramPct(inspectingNode) }}%</strong>
                </div>
                <div class="detail-stat">
                  <span class="muted">Disk</span>
                  <strong class="mono">{{ diskPct(inspectingNode) }}%</strong>
                </div>
                <div class="detail-stat">
                  <span class="muted">Temp</span>
                  <strong class="mono">
                    {{ inspectingNode.compute.temperature_c != null ? `${inspectingNode.compute.temperature_c.toFixed(1)}°C` : '—' }}
                  </strong>
                </div>
                <div class="detail-stat">
                  <span class="muted">Active VMs</span>
                  <strong class="mono">{{ inspectingNode.compute.active_vms ?? '—' }}</strong>
                </div>
                <div class="detail-stat">
                  <span class="muted">Uptime</span>
                  <strong class="mono">{{ formatUptime(inspectingNode.compute.uptime_sec) }}</strong>
                </div>
              </div>
            </template>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Managed Station Details Drawer -->
    <Teleport to="body">
      <div
        v-if="inspectingInfra"
        class="drawer-scrim"
        @click.self="inspectingInfraId = null"
      >
        <aside class="drawer-panel">
          <div class="drawer-head">
            <div>
              <div class="overline">{{ modeLabel(inspectingInfra) }}</div>
              <h2 style="margin: 2px 0 0; font-size: 16px">{{ inspectingInfra.name }}</h2>
              <div class="muted mono" style="font-size: 11.5px; margin-top: 2px">
                {{
                  app.infraLiveEndpoints[inspectingInfra.id]?.online
                    ? app.infraLiveEndpoints[inspectingInfra.id].url
                    : inspectingInfra.endpoint
                }}
              </div>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="inspectingInfraId = null"
            >
              Close
            </button>
          </div>
          <div class="drawer-body">
            <div class="detail-kv">
              <span class="muted">Status</span>
              <span
                v-if="getStationSetupState(inspectingInfra) === 'installing'"
                class="ae-pill ae-pill--cyan station-pill--installing"
              >
                <span class="station-pulse-dot" />
                Installing…
              </span>
              <span
                v-else-if="getStationSetupState(inspectingInfra) === 'failed'"
                class="ae-pill ae-pill--rose"
              >
                Setup Failed
              </span>
              <span
                v-else-if="isUnopenedPcStation(inspectingInfra)"
                class="ae-pill station-pill--muted"
              >
                Not hosted / Offline
              </span>
              <AeStatusBadge v-else :value="inspectingInfra.health" variant="health" />
            </div>

            <!-- Unopened PC Station Guidance -->
            <div v-if="isUnopenedPcStation(inspectingInfra)" class="unopened-station-hint">
              This PC is synced in your workspace but isn't actively hosted. Open MetroDeck on that machine and click <strong>Host This Machine</strong> to connect.
            </div>

            <!-- Persistent Setup State Log (Installing / Failed) -->
            <div
              v-if="
                getStationSetupState(inspectingInfra) === 'installing' ||
                getStationSetupState(inspectingInfra) === 'failed'
              "
              class="setup-state-card"
              :class="
                getStationSetupState(inspectingInfra) === 'failed'
                  ? 'setup-state-card--failed'
                  : 'setup-state-card--installing'
              "
            >
              <div class="setup-state-head">
                <strong>
                  {{
                    getStationSetupState(inspectingInfra) === 'failed'
                      ? 'Machine Setup Failed'
                      : 'Machine Install In Progress'
                  }}
                </strong>
                <button
                  v-if="getStationSetupState(inspectingInfra) === 'failed'"
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="retryingStationInstall"
                  @click="retryStationInstall"
                >
                  {{ retryingStationInstall ? 'Retrying…' : 'Retry Install' }}
                </button>
              </div>
              <div v-if="getStationSetupError(inspectingInfra)" class="setup-state-error mono">
                {{ getStationSetupError(inspectingInfra) }}
              </div>
              <ul v-if="getStationSetupSteps(inspectingInfra).length > 0" class="install-steps-list">
                <li
                  v-for="(stepLine, idx) in getStationSetupSteps(inspectingInfra)"
                  :key="idx"
                  class="mono"
                >
                  <span class="install-step-mark">•</span>
                  <span>{{ stepLine }}</span>
                </li>
              </ul>
            </div>

            <!-- Inline Edit Station & Fix/Retry Panel -->
            <div class="settings-subcard" style="display: flex; flex-direction: column; gap: 10px">
              <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
                <strong style="font-size: 12.5px">Machine Settings &amp; Recovery</strong>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="editStationOpen = !editStationOpen"
                >
                  {{ editStationOpen ? 'Hide Editor' : 'Edit / Fix' }}
                </button>
              </div>

              <div v-if="editStationOpen" style="display: flex; flex-direction: column; gap: 8px">
                <div class="ae-field">
                  <label class="ae-label">Machine Name</label>
                  <input v-model="editStationForm.name" type="text" class="ae-input ae-input--sm" />
                </div>
                <div class="ae-field">
                  <label class="ae-label">SSH Target</label>
                  <input
                    v-model="editStationForm.ssh_target"
                    type="text"
                    class="ae-input ae-input--sm mono"
                    placeholder="ubuntu@192.168.1.50"
                  />
                </div>
                <div class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">SSH Key (Secrets Vault)</label>
                    <select v-model="editStationForm.ssh_secret_id" class="ae-select" style="font-size: 12px">
                      <option value="">Host default (~/.ssh)</option>
                      <option v-for="k in vaultSshKeys" :key="k.id" :value="k.id">
                        {{ k.name }} ({{ vaultSourceBadge(k.source) }})
                      </option>
                    </select>
                  </div>
                  <div class="ae-field">
                    <label class="ae-label">Connectivity</label>
                    <select v-model="editStationForm.connectivity" class="ae-select" style="font-size: 12px">
                      <option value="tailscale">Tailscale VPN</option>
                      <option value="netbird">NetBird VPN</option>
                      <option value="lan_only">LAN Only</option>
                      <option value="public_port">Open Port / Reverse Proxy</option>
                    </select>
                  </div>
                </div>
                <label style="display: flex; align-items: center; gap: 8px; font-size: 12px; cursor: pointer">
                  <input v-model="editStationForm.strict_mode" type="checkbox" />
                  <span>Strict Mode (require operator approval for sensitive actions)</span>
                </label>

                <div style="display: flex; gap: 8px; flex-wrap: wrap">
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="savingStationPatch"
                    @click="saveStationPatch"
                  >
                    {{ savingStationPatch ? 'Saving…' : 'Save Settings' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :disabled="retryingStationInstall"
                    @click="retryStationInstall"
                  >
                    {{ retryingStationInstall ? 'Retrying Install…' : 'Retry Install' }}
                  </button>
                </div>

                <div v-if="retryInstallMessage" class="status-note mono" style="font-size: 11px">
                  {{ retryInstallMessage }}
                </div>
              </div>
            </div>

            <!-- Compute Hosting Mode, Resource Quotas & Emergency Kill Switch -->
            <AeComputePolicyPanel
              :infra-id="inspectingInfra.id"
              :infra-name="inspectingInfra.name"
              :is-local="inspectingInfra.id === 'local-pc'"
              :initial-policy="inspectingInfra.compute_policy ?? null"
              @updated="app.refreshAll(true)"
            />

            <!-- Strict Mode Security Toggle -->
            <div class="settings-subcard strict-mode-row">
              <div style="flex: 1; min-width: 0">
                <div style="display: flex; align-items: center; gap: 6px">
                  <strong style="font-size: 12.5px">Strict Mode</strong>
                  <span
                    class="ae-pill"
                    :class="getStationStrictMode(inspectingInfra) ? 'ae-pill--amber' : ''"
                  >
                    {{ getStationStrictMode(inspectingInfra) ? 'Enabled' : 'Standard' }}
                  </span>
                </div>
                <div class="muted" style="font-size: 11px; margin-top: 2px">
                  Requires explicit operator approval for deeper tool, secret, or machine resource access.
                </div>
              </div>
              <button
                type="button"
                class="strict-switch"
                role="switch"
                :aria-checked="getStationStrictMode(inspectingInfra)"
                :class="{ 'strict-switch--on': getStationStrictMode(inspectingInfra) }"
                :disabled="togglingStrictMode"
                @click="toggleStationStrictMode"
              >
                <span class="strict-switch__thumb" />
              </button>
            </div>

            <!-- Per-Infra Rotating Auth & Multi-Vault Secret Broker Leases -->
            <div id="ae-infra-leases-anchor">
              <AeInfraLeasesPanel
                :infra-id="inspectingInfra.id"
                :infra-name="inspectingInfra.name"
              />
            </div>

            <!-- Collapsible Station Audit Log -->
            <div class="settings-subcard" style="display: flex; flex-direction: column; gap: 8px">
              <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
                <button
                  type="button"
                  class="audit-toggle-btn"
                  @click="toggleAuditLog(inspectingInfra.id)"
                >
                  <span class="audit-toggle-arrow">{{ auditLogOpen ? '▾' : '▸' }}</span>
                  <strong>Audit Log</strong>
                  <span v-if="auditLogEntries.length > 0" class="ae-pill mono" style="font-size: 10px">
                    {{ auditLogEntries.length }}
                  </span>
                </button>
                <button
                  v-if="auditLogOpen"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  :disabled="loadingAuditLog"
                  @click="loadStationAuditLog(inspectingInfra.id)"
                >
                  {{ loadingAuditLog ? 'Loading…' : 'Refresh' }}
                </button>
              </div>

              <div v-if="auditLogOpen" class="audit-log-panel">
                <div v-if="loadingAuditLog" class="muted" style="font-size: 11.5px">
                  Loading Machine audit trail…
                </div>
                <div v-else-if="auditLogError" class="muted" style="font-size: 11.5px">
                  Audit log unavailable: {{ auditLogError }}
                </div>
                <div v-else-if="auditLogEntries.length === 0" class="muted" style="font-size: 11.5px">
                  No audit events recorded for this Machine yet.
                </div>
                <div v-else class="audit-entries-list">
                  <div
                    v-for="ev in auditLogEntries.slice(0, 50)"
                    :key="ev.id"
                    class="audit-entry"
                  >
                    <div class="audit-entry__top">
                      <span class="audit-entry__action mono">{{ ev.action }}</span>
                      <span
                        class="ae-pill"
                        :class="
                          ev.outcome === 'denied' || ev.outcome === 'error' || ev.outcome === 'failed'
                            ? 'ae-pill--rose'
                            : ev.outcome === 'allowed' || ev.outcome === 'approved' || ev.outcome === 'ok'
                              ? 'ae-pill--emerald'
                              : ''
                        "
                        style="font-size: 10px"
                      >
                        {{ ev.outcome }}
                      </span>
                    </div>
                    <div class="audit-entry__meta mono muted">
                      <span>{{ ev.actor }}</span>
                      <span>{{ formatAuditTime(ev.timestamp) }}</span>
                    </div>
                    <div v-if="ev.detail" class="audit-entry__detail">
                      {{ ev.detail }}
                    </div>
                  </div>
                </div>
              </div>
            </div>

            <div class="detail-kv">
              <span class="muted">Authentication</span>
              <strong>{{ authLabel(inspectingInfra.auth_mode) }}</strong>
            </div>
            <div class="detail-kv">
              <span class="muted">Allocation Mode</span>
              <strong
                class="mono"
                :title="describeAllocationMode(inspectingInfra.allocation_mode)"
                style="cursor: help; text-decoration: underline dotted rgba(148, 163, 184, 0.5)"
              >
                {{ inspectingInfra.allocation_mode }}
              </strong>
            </div>
            <div class="detail-kv">
              <span class="muted">Credentials in Local Vault</span>
              <strong>{{ inspectingInfra.has_credentials ? 'Stored (Encrypted Local)' : 'None' }}</strong>
            </div>

            <!-- Node Services (Unified view of Station Agent + Core Daemon running on this node) -->
            <div class="settings-subcard" style="display: flex; flex-direction: column; gap: 10px">
              <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
                <strong style="font-size: 12.5px">Machine Services</strong>
                <span class="muted" style="font-size: 11px">
                  {{ getDaemonEndpoints(inspectingInfra).length > 0 ? '2 active services' : '1 active service' }}
                </span>
              </div>

              <!-- 1. Standalone Machine Daemon (metrodeck-daemon) -->
              <div class="node-service-row">
                <div class="node-service-head">
                  <div>
                    <div class="node-service-title">Standalone Daemon <span class="mono muted">(metrodeck-daemon)</span></div>
                    <div class="muted" style="font-size: 11px">Agent sessions, projects, transcripts, host telemetry &amp; Tailscale routing</div>
                  </div>
                  <AeStatusBadge :value="inspectingInfra.health" variant="health" />
                </div>
                <div class="node-service-meta">
                  <span class="ae-pill">{{ authLabel(inspectingInfra.auth_mode) }}</span>
                  <span class="mono muted" style="font-size: 11px; flex: 1; overflow: hidden; text-overflow: ellipsis">
                    {{ inspectingInfra.endpoint }}
                  </span>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="copyString(inspectingInfra.endpoint, 'svc-infra')"
                  >
                    {{ copiedText === 'svc-infra' ? 'Copied' : 'Copy' }}
                  </button>
                </div>
              </div>

              <!-- 2. Core Daemon (ae-daemon) when co-hosted on this node -->
              <div v-if="getDaemonEndpoints(inspectingInfra).length > 0" class="node-service-row">
                <div class="node-service-head">
                  <div>
                    <div class="node-service-title">Core Daemon <span class="mono muted">(metrodeck-daemon)</span></div>
                    <div class="muted" style="font-size: 11px">Live agent sessions (Claude / AGY / Codex), transcripts &amp; tmux</div>
                  </div>
                  <span class="ae-pill ae-pill--emerald">
                    {{ authLabel(getDaemonAuthMode(inspectingInfra)) }}
                  </span>
                </div>
                <div style="display: flex; flex-direction: column; gap: 5px; margin-top: 4px">
                  <div
                    v-for="dep in getDaemonEndpoints(inspectingInfra)"
                    :key="dep.url"
                    class="node-service-meta"
                  >
                    <span
                      class="ae-pill"
                      :class="dep.kind === 'tailscale' ? 'ae-pill--emerald' : dep.kind === 'public' ? 'ae-pill--cyan' : ''"
                    >
                      {{ dep.kind }}
                    </span>
                    <span class="mono" style="font-size: 11px; flex: 1; overflow: hidden; text-overflow: ellipsis">
                      {{ dep.url }}
                    </span>
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      @click="copyString(dep.url, `svc-daemon-${dep.url}`)"
                    >
                      {{ copiedText === `svc-daemon-${dep.url}` ? 'Copied' : 'Copy' }}
                    </button>
                  </div>
                </div>
              </div>
            </div>

            <!-- Discovered Connectivity Endpoints & 1-Click Tailscale / NetBird Setup -->
            <div class="settings-subcard" style="display: flex; flex-direction: column; gap: 8px">
              <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap">
                <strong style="font-size: 12.5px">Mesh VPN &amp; Reachable Endpoints</strong>
                <div v-if="inspectingInfra.ssh_target || inspectingInfra.metadata?.ssh_target" style="display: flex; gap: 6px; flex-wrap: wrap">
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :class="showInfraTsSetup ? 'ae-btn--primary' : ''"
                    @click="showInfraTsSetup = !showInfraTsSetup"
                  >
                    {{
                      showInfraTsSetup
                        ? 'Hide Tailscale'
                        : inspectingInfra.endpoints?.some((e) => e.kind === 'tailscale')
                          ? 'Configure Tailscale'
                          : '1-Click Tailscale'
                    }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :class="showInfraNbSetup ? 'ae-btn--primary' : ''"
                    @click="showInfraNbSetup = !showInfraNbSetup"
                  >
                    {{
                      showInfraNbSetup
                        ? 'Hide NetBird'
                        : inspectingInfra.endpoints?.some((e) => e.kind === 'netbird')
                          ? 'Configure NetBird'
                          : '1-Click NetBird'
                    }}
                  </button>
                </div>
              </div>
              <div
                v-if="inspectingInfra.endpoints && inspectingInfra.endpoints.length > 0"
                style="display: flex; flex-direction: column; gap: 4px"
              >
                <div
                  v-for="ep in inspectingInfra.endpoints.slice(0, 6)"
                  :key="ep.url"
                  style="display: flex; align-items: center; justify-content: space-between; gap: 6px; font-size: 11.5px"
                >
                  <span
                    class="ae-pill"
                    :class="
                      ep.kind === 'tailscale'
                        ? 'ae-pill--emerald'
                        : ep.kind === 'netbird' || ep.kind === 'public'
                          ? 'ae-pill--cyan'
                          : ''
                    "
                  >
                    {{ ep.kind }}
                  </span>
                  <span class="mono" style="flex: 1; overflow: hidden; text-overflow: ellipsis">{{ ep.url }}</span>
                </div>
              </div>

              <!-- 1-Click Remote Tailscale & Subnet Router Installer -->
              <div v-if="showInfraTsSetup" style="display: flex; flex-direction: column; gap: 8px; padding-top: 6px; border-top: 1px solid var(--ae-border-subtle)">
                <p class="muted" style="margin: 0; font-size: 11.5px">
                  Installs Tailscale over SSH ({{ inspectingInfra.metadata?.ssh_target }}), enables IPv4/IPv6 forwarding + UDP GRO tuning, and auto-discovers Tailscale endpoints for Android &amp; remote access.
                </p>
                <label style="display: flex; align-items: center; gap: 6px; font-size: 12px; cursor: pointer">
                  <input v-model="infraTsForm.advertise_lan_subnet" type="checkbox" />
                  <span>Advertise LAN subnet router (reach entire home LAN from Android)</span>
                </label>
                <label style="display: flex; align-items: center; gap: 6px; font-size: 12px; cursor: pointer">
                  <input v-model="infraTsForm.enable_ssh" type="checkbox" />
                  <span>Also enable Tailscale SSH (<code class="mono">--ssh</code>)</span>
                </label>
                <input
                  v-model="infraTsForm.auth_key"
                  type="password"
                  class="ae-input ae-input--sm mono"
                  placeholder="Optional Tailscale Auth Key (tskey-auth-...) — leave blank for login link"
                  autocomplete="off"
                />
                <input
                  v-model="infraTsForm.sudo_password"
                  type="password"
                  class="ae-input ae-input--sm mono"
                  :placeholder="infraTsResult?.needs_sudo_password ? 'Host sudo password required (in-memory only, never saved)' : 'Optional host sudo password (if not passwordless sudo)'"
                  autocomplete="off"
                />
                <div style="display: flex; gap: 8px; align-items: center; flex-wrap: wrap">
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="infraTsBusy"
                    @click="runInfraTailscaleSetup(inspectingInfra.id)"
                  >
                    {{ infraTsBusy ? 'Installing & Configuring…' : 'Run 1-Click Tailscale Setup' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    :disabled="busyInfraId === inspectingInfra.id"
                    @click="probeInfra(inspectingInfra.id)"
                  >
                    Re-Probe Endpoints
                  </button>
                </div>

                <div v-if="infraTsResult" class="status-note" style="display: flex; flex-direction: column; gap: 6px">
                  <div v-if="infraTsResult.auth_url" style="display: flex; flex-direction: column; gap: 4px">
                    <strong style="font-size: 12px; color: #34d399">Authorize this machine in Tailscale:</strong>
                    <div style="display: flex; gap: 6px; flex-wrap: wrap">
                      <a
                        v-if="safeHttpUrl(infraTsResult.auth_url)"
                        :href="safeHttpUrl(infraTsResult.auth_url) ?? undefined"
                        target="_blank"
                        rel="noopener noreferrer"
                        class="ae-btn ae-btn--primary ae-btn--sm"
                        @click="openExternalLink(infraTsResult.auth_url, $event)"
                      >
                        Open Tailscale Login ↗
                      </a>
                      <a
                        v-if="infraTsResult.advertised_subnet && safeHttpUrl(infraTsResult.admin_console_url)"
                        :href="safeHttpUrl(infraTsResult.admin_console_url) ?? undefined"
                        target="_blank"
                        rel="noopener noreferrer"
                        class="ae-btn ae-btn--sm"
                        @click="openExternalLink(infraTsResult.admin_console_url, $event)"
                      >
                        Approve Route ({{ infraTsResult.advertised_subnet }}) ↗
                      </a>
                    </div>
                  </div>
                  <div v-else-if="infraTsResult.active" class="mono" style="font-size: 11.5px; color: #34d399">
                    ✓ Tailscale Online: {{ infraTsResult.dns_name || infraTsResult.ip }}
                    <span v-if="infraTsResult.advertised_subnet"> · Subnet: {{ infraTsResult.advertised_subnet }}</span>
                  </div>
                  <div v-if="infraTsResult.advertised_subnet && !infraTsResult.auth_url" style="font-size: 11.5px">
                    <a
                      v-if="safeHttpUrl(infraTsResult.admin_console_url)"
                      :href="safeHttpUrl(infraTsResult.admin_console_url) ?? undefined"
                      target="_blank"
                      rel="noopener noreferrer"
                      style="color: var(--ae-accent-primary)"
                      @click="openExternalLink(infraTsResult.admin_console_url, $event)"
                    >
                      Approve {{ infraTsResult.advertised_subnet }} in Tailscale Admin Console ↗
                    </a>
                  </div>
                  <pre v-if="infraTsResult.output" class="mono" style="margin: 0; white-space: pre-wrap; font-size: 11px; max-height: 110px; overflow: auto">{{ infraTsResult.output }}</pre>
                </div>
              </div>

              <!-- 1-Click Remote NetBird Installer -->
              <div v-if="showInfraNbSetup" style="display: flex; flex-direction: column; gap: 8px; padding-top: 6px; border-top: 1px solid var(--ae-border-subtle)">
                <p class="muted" style="margin: 0; font-size: 11.5px">
                  Installs NetBird over SSH ({{ inspectingInfra.ssh_target || inspectingInfra.metadata?.ssh_target }}), joins your NetBird Cloud or self-hosted mesh, and auto-discovers peer endpoints for Android &amp; remote access.
                </p>
                <input
                  v-model="infraNbForm.setup_key"
                  type="password"
                  class="ae-input ae-input--sm mono"
                  placeholder="Optional NetBird Setup Key — leave blank for SSO login link"
                  autocomplete="off"
                />
                <input
                  v-model="infraNbForm.management_url"
                  type="url"
                  class="ae-input ae-input--sm mono"
                  placeholder="Optional Self-Hosted Management URL (defaults to NetBird Cloud)"
                  autocomplete="off"
                />
                <input
                  v-model="infraNbForm.sudo_password"
                  type="password"
                  class="ae-input ae-input--sm mono"
                  :placeholder="infraNbResult?.needs_sudo_password ? 'Host sudo password required (in-memory only, never saved)' : 'Optional host sudo password (if not passwordless sudo)'"
                  autocomplete="off"
                />
                <div style="display: flex; gap: 8px; align-items: center; flex-wrap: wrap">
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="infraNbBusy"
                    @click="runInfraNetbirdSetup(inspectingInfra.id)"
                  >
                    {{ infraNbBusy ? 'Installing & Configuring…' : 'Run 1-Click NetBird Setup' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    :disabled="busyInfraId === inspectingInfra.id"
                    @click="probeInfra(inspectingInfra.id)"
                  >
                    Re-Probe Endpoints
                  </button>
                </div>

                <div v-if="infraNbResult" class="status-note" style="display: flex; flex-direction: column; gap: 6px">
                  <div v-if="infraNbResult.auth_url" style="display: flex; flex-direction: column; gap: 4px">
                    <strong style="font-size: 12px; color: var(--ae-cyan-fg)">Authorize this peer in NetBird:</strong>
                    <div style="display: flex; gap: 6px; flex-wrap: wrap">
                      <a
                        v-if="safeHttpUrl(infraNbResult.auth_url)"
                        :href="safeHttpUrl(infraNbResult.auth_url) ?? undefined"
                        target="_blank"
                        rel="noopener noreferrer"
                        class="ae-btn ae-btn--primary ae-btn--sm"
                        @click="openExternalLink(infraNbResult.auth_url, $event)"
                      >
                        Open NetBird Login ↗
                      </a>
                      <a
                        v-if="safeHttpUrl(infraNbResult.admin_console_url)"
                        :href="safeHttpUrl(infraNbResult.admin_console_url) ?? undefined"
                        target="_blank"
                        rel="noopener noreferrer"
                        class="ae-btn ae-btn--sm"
                        @click="openExternalLink(infraNbResult.admin_console_url, $event)"
                      >
                        NetBird Peers Console ↗
                      </a>
                    </div>
                  </div>
                  <div v-else-if="infraNbResult.active" class="mono" style="font-size: 11.5px; color: var(--ae-cyan-fg)">
                    NetBird Online: {{ infraNbResult.fqdn || infraNbResult.ip }}
                    <span v-if="infraNbResult.ip && infraNbResult.fqdn"> ({{ infraNbResult.ip }})</span>
                  </div>
                  <pre v-if="infraNbResult.output" class="mono" style="margin: 0; white-space: pre-wrap; font-size: 11px; max-height: 110px; overflow: auto">{{ infraNbResult.output }}</pre>
                </div>
              </div>
            </div>

            <div style="display: flex; gap: 6px; flex-wrap: wrap">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="busyInfraId === inspectingInfra.id"
                @click="probeInfra(inspectingInfra.id)"
              >
                Probe Live Telemetry
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="busyInfraId === inspectingInfra.id"
                @click="runInfraPower(inspectingInfra.id, 'suspend')"
              >
                Suspend
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--warning ae-btn--sm"
                :disabled="busyInfraId === inspectingInfra.id"
                @click="runInfraPower(inspectingInfra.id, 'reboot')"
              >
                Reboot
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--danger ae-btn--sm"
                :disabled="busyInfraId === inspectingInfra.id"
                @click="removeInfra(inspectingInfra.id)"
              >
                {{ confirmRemoveInfraId === inspectingInfra.id ? 'Confirm Remove?' : 'Remove Machine' }}
              </button>
            </div>

            <!-- Visual Access Control (Admins vs Sandboxed Members) & OAuth Providers -->
            <div v-if="remoteConfigObj && inspectingInfra.auth_mode === 'oidc'" class="settings-subcard" style="display: flex; flex-direction: column; gap: 10px">
              <div>
                <strong style="font-size: 12.5px">Access Control &amp; Sign-In Providers</strong>
                <div class="muted" style="font-size: 11px; margin-top: 2px">
                  <strong>Admins</strong> manage host config, power &amp; updates. <strong>Members</strong> are strictly sandboxed to their own VMs &amp; sessions.
                </div>
              </div>

              <!-- Users & Roles List -->
              <div v-if="infraAccessUsers.length > 0" style="display: flex; flex-direction: column; gap: 6px">
                <div
                  v-for="u in infraAccessUsers"
                  :key="`${u.kind}-${u.identifier}`"
                  style="display: flex; align-items: center; justify-content: space-between; gap: 6px; font-size: 11.5px; padding: 5px 8px; border-radius: 6px; background: rgba(255,255,255,0.03); border: 1px solid var(--ae-border-subtle)"
                >
                  <div style="min-width: 0; flex: 1">
                    <div class="mono" style="overflow: hidden; text-overflow: ellipsis">{{ u.identifier }}</div>
                    <div class="muted" style="font-size: 10px">
                      {{ u.kind === 'email' ? 'Email' : 'OIDC Subject' }}
                    </div>
                  </div>
                  <span
                    class="ae-pill"
                    :class="u.role === 'admin' ? 'ae-pill--emerald' : 'ae-pill--cyan'"
                  >
                    {{ u.role === 'admin' ? 'Admin' : 'Member' }}
                  </span>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    :disabled="savingRemoteConfig"
                    @click="toggleInfraUserRole(u)"
                  >
                    {{ u.role === 'admin' ? 'Demote' : 'Make Admin' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    :disabled="savingRemoteConfig"
                    title="Revoke access"
                    @click="removeInfraAccessUser(u)"
                  >
                    ✕
                  </button>
                </div>
              </div>

              <!-- Invite User Bar -->
              <div style="display: flex; gap: 6px; flex-wrap: wrap">
                <input
                  v-model="inviteUserInput"
                  type="text"
                  class="ae-input ae-input--sm"
                  placeholder="Invite email or github:username…"
                  style="flex: 1; min-width: 150px"
                />
                <select v-model="inviteUserRole" class="ae-select" style="font-size: 11.5px; padding: 4px 8px">
                  <option value="member">Member (Own VMs)</option>
                  <option value="admin">Admin (Full Control)</option>
                </select>
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="savingRemoteConfig || !inviteUserInput.trim()"
                  @click="addInfraAccessUser"
                >
                  + Invite
                </button>
              </div>

              <!-- Trusted Sign-In Providers (Multi-OAuth / OIDC) -->
              <div style="display: flex; flex-direction: column; gap: 6px; padding-top: 6px; border-top: 1px solid var(--ae-border-subtle)">
                <span class="muted" style="font-size: 11px; font-weight: 600">Trusted Sign-In Providers</span>
                <div style="display: flex; gap: 6px; flex-wrap: wrap">
                  <button
                    v-for="preset in OAUTH_PROVIDER_PRESETS"
                    :key="preset.id"
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :class="isOauthProviderEnabled(preset.id) ? 'ae-btn--primary' : 'ae-btn--ghost'"
                    :disabled="savingRemoteConfig"
                    @click="toggleOauthProvider(preset)"
                  >
                    {{ isOauthProviderEnabled(preset.id) ? '✓ ' : '+ ' }}{{ preset.label }}
                  </button>
                </div>
                <div style="display: flex; gap: 6px">
                  <input
                    v-model="customOidcIssuerInput"
                    type="url"
                    class="ae-input ae-input--sm mono"
                    placeholder="Add custom OIDC issuer (Authentik / Keycloak / Okta)…"
                    style="flex: 1"
                  />
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :disabled="savingRemoteConfig || !customOidcIssuerInput.trim()"
                    @click="addCustomOidcIssuer"
                  >
                    Add IdP
                  </button>
                </div>
              </div>
            </div>

            <!-- Station Version & Self-Update Panel -->
            <div class="settings-subcard" style="display: flex; flex-direction: column; gap: 8px">
              <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap">
                <div>
                  <strong style="font-size: 12.5px">Machine Version &amp; Auto-Update</strong>
                  <div class="muted mono" style="font-size: 11px">
                    Running: v{{ inspectingInfra.version || 'unknown' }} · Repo:
                    {{ remoteConfigObj?.update_policy?.github_repo || 'AlwaysOverScope/metrodeck' }}
                  </div>
                </div>
                <div style="display: flex; gap: 6px; flex-wrap: wrap">
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="isInspectingInfraUpdating"
                    @click="runInfraUpdateNow(inspectingInfra.id, false)"
                  >
                    {{ isInspectingInfraUpdating ? 'Updating…' : 'Check & Update Now' }}
                  </button>
                  <button
                    v-if="!isAndroid && inspectingInfra.metadata?.ssh_target"
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    :disabled="isInspectingInfraUpdating"
                    title="Push locally compiled metrodeck-daemon binary over SSH with automatic .prev rollback (preserves tmux sessions & DB)"
                    @click="runInfraUpdateNow(inspectingInfra.id, true)"
                  >
                    Push Local Build (SSH)
                  </button>
                </div>
              </div>

              <div v-if="remoteConfigObj" style="display: flex; flex-direction: column; gap: 5px; font-size: 12px">
                <label style="display: flex; align-items: center; gap: 6px; cursor: pointer">
                  <input
                    type="checkbox"
                    :checked="Boolean(remoteConfigObj.update_policy?.auto_update)"
                    :disabled="savingRemoteConfig"
                    @change="(e) => saveInfraUpdatePolicy({ auto_update: (e.target as HTMLInputElement).checked })"
                  />
                  <span>Auto-update this Machine automatically when new GitHub releases publish</span>
                </label>
                <label style="display: flex; align-items: center; gap: 6px; cursor: pointer">
                  <input
                    type="checkbox"
                    :checked="remoteConfigObj.update_policy?.allow_client_ping_update !== false"
                    :disabled="savingRemoteConfig"
                    @change="(e) => saveInfraUpdatePolicy({ allow_client_ping_update: (e.target as HTMLInputElement).checked })"
                  />
                  <span>Allow Desktop / Mobile to ping this Machine to update on version mismatch</span>
                </label>
              </div>

              <div v-if="infraUpdateStatus" class="status-note mono" style="font-size: 11px">
                <strong>{{ infraUpdateStatus.status || (infraUpdateStatus.ok ? 'OK' : 'Error') }}</strong>
                <span v-if="infraUpdateStatus.method"> ({{ infraUpdateStatus.method }})</span>
                <div v-if="infraUpdateStatus.message" style="margin-top: 2px">{{ infraUpdateStatus.message }}</div>
              </div>
            </div>

            <details class="ae-field" style="margin-top: 6px">
              <summary class="ae-label" style="cursor: pointer">Advanced Raw Config (/infra/v1/config JSON)</summary>
              <div v-if="loadingRemoteConfig" class="muted" style="font-size: 12px; margin-top: 6px">
                Fetching remote Machine configuration…
              </div>
              <template v-else-if="remoteConfigJson">
                <textarea
                  v-model="remoteConfigJson"
                  rows="10"
                  class="ae-input mono"
                  style="font-size: 11.5px; line-height: 1.45; margin-top: 6px"
                />
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  style="align-self: flex-start; margin-top: 6px"
                  :disabled="savingRemoteConfig"
                  @click="saveInfraRemoteConfig"
                >
                  {{ savingRemoteConfig ? 'Saving…' : 'Push Config to Machine' }}
                </button>
              </template>
              <div v-else class="status-note" style="margin-top: 6px">
                Remote config unavailable while Machine is offline or running embedded local mode.
              </div>
            </details>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Add Managed Station Wizard (Simple Setup default + Detailed Setup toggle) -->
    <Teleport to="body">
      <div v-if="showAddInfra" class="ae-scrim" @click.self="showAddInfra = false">
        <form
          class="ae-modal"
          style="max-width: 640px"
          @submit.prevent="
            addStationMode === 'simple'
              ? submitSimpleStation()
              : addInfraTab === 'ssh' && addInfraStep === 3 && creatingSshCred
                ? saveNewSshCredential()
                : addInfraStep < wizardLastStep
                  ? nextWizardStep()
                  : submitAddInfra()
          "
        >
          <div class="ae-section-header" style="margin-bottom: 10px">
            <div>
              <h2 style="margin: 0; font-size: 16px">Add Machine</h2>
              <span class="muted" style="font-size: 11.5px">
                <template v-if="addStationMode === 'simple'">
                  Auto-provisions a rotating secret lease with sensible network defaults
                </template>
                <template v-else>
                  Step {{ addInfraStep }} of {{ wizardLastStep }} —
                  {{ wizardSteps.find((s) => s.id === addInfraStep)?.label }}
                </template>
              </span>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showAddInfra = false"
            >
              Close
            </button>
          </div>

          <!-- Simple Setup vs Detailed Setup Mode Toggle -->
          <div class="station-mode-toggle-bar">
            <div class="ae-segmented" role="tablist" aria-label="Machine setup mode">
              <button
                type="button"
                role="tab"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': addStationMode === 'simple' }"
                :aria-selected="addStationMode === 'simple'"
                @click="addStationMode = 'simple'; addInfraOutput = null"
              >
                Simple Setup
              </button>
              <button
                type="button"
                role="tab"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': addStationMode === 'detailed' }"
                :aria-selected="addStationMode === 'detailed'"
                @click="addStationMode = 'detailed'; addInfraOutput = null"
              >
                Detailed Setup
              </button>
            </div>
          </div>

          <!-- ==================== SIMPLE SETUP (STREAMLINED 1-STEP FLOW) ==================== -->
          <div v-if="addStationMode === 'simple' && !addInfraOutput" class="simple-setup-pane">
            <div class="simple-question-card">
              <div class="simple-q-head">
                <strong>Connection</strong>
                <div class="ae-segmented" style="margin-left: auto">
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': simpleForm.method === 'ssh' }"
                    @click="simpleForm.method = 'ssh'"
                  >
                    SSH 1-Click
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': simpleForm.method === 'manual' }"
                    @click="simpleForm.method = 'manual'"
                  >
                    Manual Command
                  </button>
                </div>
              </div>

              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Machine Name</label>
                  <input
                    v-model="simpleForm.name"
                    type="text"
                    class="ae-input"
                    placeholder="e.g. Homelab GPU Box"
                    required
                  />
                </div>
                <div v-if="simpleForm.method === 'ssh'" class="ae-field">
                  <label class="ae-label">SSH Target</label>
                  <input
                    v-model="simpleForm.ssh_target"
                    type="text"
                    class="ae-input mono"
                    placeholder="ubuntu@192.168.1.50"
                    required
                  />
                </div>
                <div v-else class="ae-field">
                  <label class="ae-label">Machine Endpoint URL</label>
                  <input
                    v-model="simpleForm.manual_endpoint"
                    type="url"
                    class="ae-input mono"
                    placeholder="http://192.168.1.50:8420"
                    required
                  />
                </div>
              </div>

              <div class="ae-field">
                <label class="ae-label">Agent Runtime</label>
                <div class="simple-choice-grid">
                  <button
                    type="button"
                    class="simple-choice-btn"
                    :class="{ 'simple-choice-btn--active': simpleForm.usage_style === 'solo_shared' }"
                    @click="simpleForm.usage_style = 'solo_shared'"
                  >
                    <span class="simple-choice-btn__title">Shared Host</span>
                    <span class="simple-choice-btn__desc">
                      Access to all files on your system
                    </span>
                  </button>
                  <button
                    type="button"
                    class="simple-choice-btn"
                    :class="{ 'simple-choice-btn--active': simpleForm.usage_style === 'isolated_vms' }"
                    @click="simpleForm.usage_style = 'isolated_vms'"
                  >
                    <span class="simple-choice-btn__title">Isolated VMs</span>
                    <span class="simple-choice-btn__desc">
                      Private VM system
                    </span>
                  </button>
                </div>
              </div>

              <div class="ae-field">
                <label class="ae-label">Network</label>
                <div class="ae-segmented" style="width: 100%">
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    style="flex: 1"
                    :class="{ 'ae-segmented__btn--active': simpleForm.network === 'tailscale' }"
                    @click="simpleForm.network = 'tailscale'"
                  >
                    Tailscale
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    style="flex: 1"
                    :class="{ 'ae-segmented__btn--active': simpleForm.network === 'netbird' }"
                    @click="simpleForm.network = 'netbird'"
                  >
                    NetBird
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    style="flex: 1"
                    :class="{ 'ae-segmented__btn--active': simpleForm.network === 'wireguard' }"
                    @click="simpleForm.network = 'wireguard'"
                  >
                    WireGuard
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    style="flex: 1"
                    :class="{ 'ae-segmented__btn--active': simpleForm.network === 'open_port' }"
                    @click="simpleForm.network = 'open_port'"
                  >
                    Open Port
                  </button>
                </div>
              </div>

              <input
                v-if="simpleForm.network === 'open_port'"
                v-model="simpleForm.public_url"
                type="url"
                class="ae-input ae-input--sm mono"
                placeholder="Optional HTTPS Public URL (e.g. https://machine.yourdomain.com)"
              />

              <div v-if="simpleForm.method === 'manual'" class="manual-cmd-box">
                <div class="muted" style="font-size: 11px">
                  Run on your target Linux host, then click Register Machine:
                </div>
                <div class="manual-cmd-row">
                  <code class="mono manual-cmd-code">{{ simpleManualInstallCmd }}</code>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="copyString(simpleManualInstallCmd, 'simple-manual-cmd')"
                  >
                    {{ copiedText === 'simple-manual-cmd' ? 'Copied' : 'Copy' }}
                  </button>
                </div>
              </div>

              <div class="muted" style="font-size: 11px">
                Uses your matching Vault SSH key (or host agent) and auto-provisions a per-machine rotating secret lease.
              </div>
            </div>

            <!-- Collapsible SSH Key Override (SSH mode only) -->
            <div v-if="simpleForm.method === 'ssh'" class="simple-question-card" style="gap: 8px">
              <button
                type="button"
                class="audit-toggle-btn"
                style="justify-content: space-between; width: 100%"
                @click="simpleOptionsOpen = !simpleOptionsOpen"
              >
                <span style="display: inline-flex; align-items: center; gap: 6px">
                  <span class="audit-toggle-arrow">{{ simpleOptionsOpen ? '▾' : '▸' }}</span>
                  <strong style="font-size: 12px">SSH Key Override</strong>
                </span>
                <span class="muted" style="font-size: 11px">
                  {{ simpleForm.ssh_secret_id ? 'Custom Vault Key' : 'Auto-match Vault / ~/.ssh' }}
                </span>
              </button>

              <template v-if="simpleOptionsOpen">
                <div class="ae-field">
                  <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
                    <label class="ae-label" style="margin: 0">SSH Key from Secrets Vault</label>
                    <button
                      type="button"
                      class="cred-link-btn"
                      @click="
                        addStationMode = 'detailed';
                        addInfraTab = 'ssh';
                        addInfraStep = 3;
                        openCreateSshCredential();
                      "
                    >
                      + Add or link SSH key
                    </button>
                  </div>
                  <select v-model="simpleForm.ssh_secret_id" class="ae-select">
                    <option value="">Auto-match Vault key or ~/.ssh agent</option>
                    <option v-for="k in vaultSshKeys" :key="k.id" :value="k.id">
                      {{ k.name }} ({{ vaultSourceBadge(k.source) }})
                    </option>
                  </select>
                </div>
              </template>
            </div>
          </div>

          <!-- ==================== DETAILED SETUP (FULL GRANULAR FLOW) ==================== -->
          <template v-else-if="addStationMode === 'detailed'">
          <!-- Stepper Breadcrumb -->
          <div class="wizard-stepper">
            <button
              v-for="s in wizardSteps"
              :key="s.id"
              type="button"
              class="wizard-step-pill"
              :class="{
                'wizard-step-pill--active': addInfraStep === s.id,
                'wizard-step-pill--done': addInfraStep > s.id,
              }"
              :disabled="s.id > addInfraStep && !canAdvanceWizard"
              @click="() => { if (s.id <= addInfraStep || canAdvanceWizard) addInfraStep = s.id; }"
            >
              <span class="wizard-step-num">{{ addInfraStep > s.id ? '✓' : s.id }}</span>
              <span>{{ s.label }}</span>
            </button>
          </div>

          <!-- STEP 1: Choose Station Connection Type -->
          <div v-if="addInfraStep === 1" class="wizard-pane">
            <p class="muted" style="margin: 0; font-size: 12.5px">
              Choose how you want to connect or deploy this Machine:
            </p>
            <div class="conn-type-grid">
              <button
                type="button"
                class="conn-type-card"
                :class="{ 'conn-type-card--active': addInfraTab === 'ssh' }"
                @click="chooseInfraConnectionType('ssh')"
              >
                <div class="conn-type-head">
                  <strong>SSH 1-Click Install</strong>
                  <span class="ae-pill ae-pill--emerald">Recommended</span>
                </div>
                <p class="conn-type-desc">
                  Connect to any Linux server or VM over SSH using a key from your Secrets Vault to automatically install, configure, and pair
                  <code class="mono">metrodeck-daemon</code> in standalone headless mode with multi-network connectivity (Tailscale + LAN).
                </p>
              </button>

              <button
                type="button"
                class="conn-type-card"
                :class="{ 'conn-type-card--active': addInfraTab === 'connect' }"
                @click="chooseInfraConnectionType('connect')"
              >
                <div class="conn-type-head">
                  <strong>Connect Existing Machine</strong>
                  <span class="ae-pill">Manual URL</span>
                </div>
                <p class="conn-type-desc">
                  Register a standalone machine already running <code class="mono">metrodeck-daemon</code> by entering its endpoint URL (same-account OIDC sessions &amp; projects sync automatically).
                </p>
              </button>

              <button
                type="button"
                class="conn-type-card"
                :class="{ 'conn-type-card--active': addInfraTab === 'provider' }"
                @click="chooseInfraConnectionType('provider')"
              >
                <div class="conn-type-head">
                  <strong>Provider API Deploy (VM Orchestrator)</strong>
                  <span class="ae-pill ae-pill--amber">Proxmox / Docker / Cloud</span>
                </div>
                <p class="conn-type-desc">
                  Connect Proxmox VE, Docker / Podman, DigitalOcean, or cloud-init to negotiate &amp; provision isolated VMs with tenant isolation policies.
                </p>
              </button>
            </div>
          </div>

          <!-- ==================== SSH 1-CLICK FLOW (Steps 2–5) ==================== -->

          <!-- SSH Step 2: Station Name & SSH Target -->
          <div v-else-if="addInfraTab === 'ssh' && addInfraStep === 2" class="wizard-pane">
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Machine Name</label>
                <input
                  v-model="sshInstallForm.name"
                  type="text"
                  class="ae-input"
                  placeholder="e.g. GPU Server 01"
                  required
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">SSH Target</label>
                <input
                  v-model="sshInstallForm.ssh_target"
                  type="text"
                  class="ae-input mono"
                  placeholder="ubuntu@192.168.1.50"
                  required
                />
              </div>
            </div>

            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">SSH Port</label>
                <input v-model.number="sshInstallForm.ssh_port" type="number" class="ae-input mono" />
              </div>
              <div class="ae-field">
                <label class="ae-label">Machine Daemon Port</label>
                <input v-model.number="sshInstallForm.infra_port" type="number" class="ae-input mono" />
              </div>
            </div>

            <p class="muted" style="margin: 2px 0 0; font-size: 11.5px">
              Enter the user and host/IP you SSH into (e.g. <code class="mono">ubuntu@192.168.1.50</code> or a Tailscale hostname).
            </p>
          </div>

          <!-- SSH Step 3: Select or Create SSH Credential -->
          <div v-else-if="addInfraTab === 'ssh' && addInfraStep === 3" class="wizard-pane">
            <!-- Sub-view B: Normal Create SSH Credential Flow -->
            <div v-if="creatingSshCred" class="cred-create-panel">
              <div class="cred-panel-head">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="cancelCreateSshCredential"
                >
                  <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                    <path d="M10 3.5L5.5 8 10 12.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                  Back
                </button>
                <div class="cred-panel-title-wrap">
                  <strong class="cred-panel-title">Create SSH Credential</strong>
                  <span class="muted" style="font-size: 11px">Save to a vault so it can be selected and reused securely.</span>
                </div>
              </div>

              <!-- 1. Name -->
              <div class="ae-field">
                <label class="ae-label">Credential Name</label>
                <input
                  v-model="sshInstallForm.ssh_key_name"
                  type="text"
                  class="ae-input"
                  placeholder="e.g. Homelab Ed25519"
                />
              </div>

              <!-- 2. How to add -->
              <div class="ae-field">
                <label class="ae-label">Credential Source</label>
                <div class="ae-segmented" style="align-self: flex-start">
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': createCredMode === 'key' }"
                    @click="createCredMode = 'key'"
                  >
                    Upload / Paste Private Key
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': createCredMode === 'vault_ref' }"
                    @click="createCredMode = 'vault_ref'; void loadBitwardenHelpersIfReady()"
                  >
                    Link Existing Vault Item
                  </button>
                </div>
              </div>

              <!-- Mode A: Upload / Paste Key + Choose Vault to Save Into -->
              <template v-if="createCredMode === 'key'">
                <div class="ae-field">
                  <div class="cred-label-row">
                    <label class="ae-label" style="margin: 0">Private Key</label>
                    <input
                      ref="sshKeyFileInput"
                      type="file"
                      style="display: none"
                      @change="handleSshKeyFilePicked"
                    />
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      title="Browse key files (including extensionless id_ed25519 / id_rsa)"
                      @click="sshKeyFileInput?.click()"
                    >
                      Upload Key File…
                    </button>
                  </div>
                  <textarea
                    v-model="sshInstallForm.ssh_private_key"
                    rows="3"
                    class="ae-input mono"
                    placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
                    style="font-size: 11px; resize: vertical"
                  />
                </div>

                <div class="ae-field">
                  <label class="ae-label">Save to Vault</label>
                  <select v-model="sshInstallForm.ssh_key_vault_source" class="ae-select">
                    <option value="local_vault">Local Vault (0600, host-only)</option>
                    <option value="bitwarden">
                      Bitwarden / Vaultwarden{{ app.bitwardenStatus?.connected || app.bitwardenStatus?.unlocked ? ' (Connected)' : '' }}
                    </option>
                    <option value="one_password">
                      1Password (op CLI){{ app.externalSecretClis.one_password ? ' (Detected)' : '' }}
                    </option>
                    <option value="hashicorp_vault">
                      HashiCorp Vault (vault CLI){{ app.externalSecretClis.hashicorp_vault ? ' (Detected)' : '' }}
                    </option>
                    <option value="infisical">
                      Infisical (infisical CLI){{ app.externalSecretClis.infisical ? ' (Detected)' : '' }}
                    </option>
                  </select>
                </div>

                <div v-if="sshInstallForm.ssh_key_vault_source === 'bitwarden'" class="ae-field">
                  <label class="ae-label">Bitwarden Project</label>
                  <select
                    v-if="bwsProjects.length > 0"
                    v-model="sshInstallForm.ssh_key_vault_target"
                    class="ae-select"
                  >
                    <option value="">Auto-select first Bitwarden project</option>
                    <option v-for="p in bwsProjects" :key="p.id" :value="p.id">
                      {{ p.name }}
                    </option>
                  </select>
                  <span v-else class="muted" style="font-size: 11px">
                    Uses your configured Bitwarden integration (Settings → Integrations → Bitwarden).
                  </span>
                </div>
                <div v-else-if="sshInstallForm.ssh_key_vault_source === 'one_password'" class="ae-field">
                  <label class="ae-label">1Password Vault</label>
                  <input
                    v-model="sshInstallForm.ssh_key_vault_target"
                    type="text"
                    class="ae-input mono"
                    placeholder="Private (default)"
                  />
                </div>
                <div v-else-if="sshInstallForm.ssh_key_vault_source === 'hashicorp_vault'" class="ae-field">
                  <label class="ae-label">Vault KV Path</label>
                  <input
                    v-model="sshInstallForm.ssh_key_vault_target"
                    type="text"
                    class="ae-input mono"
                    placeholder="secret/metrodeck/<name>#ssh_key"
                  />
                </div>
                <div v-else-if="sshInstallForm.ssh_key_vault_source === 'infisical'" class="ae-field">
                  <label class="ae-label">Infisical Env / Key</label>
                  <input
                    v-model="sshInstallForm.ssh_key_vault_target"
                    type="text"
                    class="ae-input mono"
                    placeholder="prod/<KEY_NAME>"
                  />
                </div>
              </template>

              <!-- Mode B: Link Existing External Vault Item -->
              <template v-else>
                <div class="ae-field">
                  <label class="ae-label">External Vault</label>
                  <select v-model="createCredRefSource" class="ae-select">
                    <option value="bitwarden">
                      Bitwarden / Vaultwarden{{ app.bitwardenStatus?.connected || app.bitwardenStatus?.unlocked ? ' (Connected)' : '' }}
                    </option>
                    <option value="one_password">1Password (op://)</option>
                    <option value="hashicorp_vault">HashiCorp Vault (vault://)</option>
                    <option value="infisical">Infisical (infisical://)</option>
                    <option value="host_env">Host Environment (env://)</option>
                  </select>
                </div>

                <div v-if="createCredRefSource === 'bitwarden' && bwsSecrets.length > 0" class="ae-field">
                  <label class="ae-label">Pick from Bitwarden</label>
                  <select
                    class="ae-select"
                    @change="
                      (e) => {
                        const val = (e.target as HTMLSelectElement).value;
                        if (val) {
                          sshInstallForm.ssh_external_ref = val;
                          const found = bwsSecrets.find((s) => s.ref_by_id === val || s.ref_by_key === val);
                          if (found && !sshInstallForm.ssh_key_name.trim()) sshInstallForm.ssh_key_name = found.key;
                        }
                      }
                    "
                  >
                    <option value="">Choose a Bitwarden secret…</option>
                    <option v-for="s in bwsSecrets" :key="s.id" :value="s.ref_by_id">
                      {{ s.key }} ({{ s.ref_by_key }})
                    </option>
                  </select>
                </div>

                <div class="ae-field">
                  <label class="ae-label">Vault Reference URI</label>
                  <input
                    v-model="sshInstallForm.ssh_external_ref"
                    type="text"
                    class="ae-input mono"
                    :placeholder="externalRefPlaceholder(createCredRefSource)"
                  />
                  <span class="muted" style="font-size: 11px">
                    Saves only the vault reference — the private key stays in your vault.
                  </span>
                </div>
              </template>

              <div class="cred-create-foot">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="cancelCreateSshCredential"
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="!canSaveNewCredential"
                  @click="saveNewSshCredential"
                >
                  {{
                    linkingSshKey
                      ? 'Saving…'
                      : createCredMode === 'key'
                        ? `Save to ${vaultDestLabel}`
                        : 'Save Credential'
                  }}
                </button>
              </div>
            </div>

            <!-- Sub-view A: Select or Create SSH Credential -->
            <div v-else class="cred-select-panel">
              <div class="cred-select-head">
                <div>
                  <div class="cred-panel-title">Select or Create SSH Credential</div>
                  <div class="muted" style="font-size: 11.5px; margin-top: 2px">
                    Pick a credential from your vaults, or create and save a new one.
                  </div>
                </div>
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  @click="openCreateSshCredential"
                >
                  + Create Credential
                </button>
              </div>

              <!-- Vault Credentials List -->
              <div v-if="vaultSshKeys.length > 0 || unlinkedBitwardenSecrets.length > 0" class="cred-list">
                <button
                  v-for="k in vaultSshKeys"
                  :key="k.id"
                  type="button"
                  class="cred-card"
                  :class="{ 'cred-card--selected': sshInstallForm.ssh_auth_mode === 'ssh_key' && sshInstallForm.ssh_secret_id === k.id }"
                  @click="selectVaultCredential(k.id)"
                >
                  <span class="cred-radio" aria-hidden="true">
                    <svg
                      v-if="sshInstallForm.ssh_auth_mode === 'ssh_key' && sshInstallForm.ssh_secret_id === k.id"
                      viewBox="0 0 14 14"
                      width="10"
                      height="10"
                      fill="none"
                    >
                      <path d="M3 7.2 5.7 10 11 4.2" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" />
                    </svg>
                  </span>
                  <span class="cred-card__main">
                    <span class="cred-card__name">{{ k.name }}</span>
                    <span v-if="k.ssh_host_hint" class="cred-card__hint mono">{{ k.ssh_host_hint }}</span>
                  </span>
                  <span class="ae-pill cred-vault-badge">{{ vaultSourceBadge(k.source) }}</span>
                </button>

                <!-- Unlinked Bitwarden Secrets Manager items (1-click link & select) -->
                <template v-if="unlinkedBitwardenSecrets.length > 0">
                  <div class="cred-group-label">From Bitwarden Vault</div>
                  <button
                    v-for="sec in unlinkedBitwardenSecrets"
                    :key="sec.id"
                    type="button"
                    class="cred-card cred-card--remote"
                    :disabled="linkingBwsKey === sec.key"
                    @click="selectBitwardenSecretCard(sec)"
                  >
                    <span class="cred-radio" aria-hidden="true" />
                    <span class="cred-card__main">
                      <span class="cred-card__name">{{ sec.key }}</span>
                      <span class="cred-card__hint mono">{{ linkingBwsKey === sec.key ? 'Linking…' : sec.ref_by_key }}</span>
                    </span>
                    <span class="ae-pill ae-pill--cyan cred-vault-badge">Bitwarden</span>
                  </button>
                </template>
              </div>

              <!-- Clean Empty State when no credentials exist yet -->
              <div v-else class="cred-empty">
                <svg viewBox="0 0 24 24" width="22" height="22" fill="none" class="cred-empty__icon" aria-hidden="true">
                  <circle cx="8.5" cy="12" r="4.25" stroke="currentColor" stroke-width="1.6" />
                  <path d="M12.75 12H21M18 12v3M21 12v2.4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
                </svg>
                <div class="cred-empty__text">No SSH credentials in your vaults yet</div>
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  @click="openCreateSshCredential"
                >
                  + Create SSH Credential
                </button>
              </div>

              <!-- Optional Passphrase (progressive disclosure for encrypted keys) -->
              <div v-if="sshInstallForm.ssh_auth_mode === 'ssh_key' && selectedVaultSshKey" class="cred-passphrase-row">
                <button
                  v-if="!showKeyPassphrase && !sshInstallForm.ssh_key_passphrase"
                  type="button"
                  class="cred-link-btn"
                  @click="showKeyPassphrase = true"
                >
                  Encrypted key? Add passphrase
                </button>
                <input
                  v-else
                  v-model="sshInstallForm.ssh_key_passphrase"
                  type="password"
                  class="ae-input ae-input--sm mono"
                  placeholder="Key passphrase (optional)"
                  autocomplete="off"
                />
              </div>

              <!-- Quiet Secondary Sign-In Alternatives -->
              <div class="cred-alt-section">
                <div class="cred-group-label">Or connect without a saved key</div>
                <div class="cred-alt-grid">
                  <button
                    type="button"
                    class="cred-alt-btn"
                    :class="{ 'cred-alt-btn--active': sshInstallForm.ssh_auth_mode === 'password' }"
                    @click="selectAlternativeAuth('password')"
                  >
                    <span class="cred-alt-btn__title">One-time Password</span>
                    <span class="cred-alt-btn__sub">Transient SSH password</span>
                  </button>
                  <button
                    type="button"
                    class="cred-alt-btn"
                    :class="{ 'cred-alt-btn--active': sshInstallForm.ssh_auth_mode === 'auto' }"
                    @click="selectAlternativeAuth('auto')"
                  >
                    <span class="cred-alt-btn__title">Host Default (~/.ssh)</span>
                    <span class="cred-alt-btn__sub">Use daemon host SSH agent</span>
                  </button>
                </div>

                <div v-if="sshInstallForm.ssh_auth_mode === 'password'" class="cred-pw-panel">
                  <div class="ssh-pw-row">
                    <input
                      v-model="sshInstallForm.ssh_password"
                      :type="showSshPassword ? 'text' : 'password'"
                      class="ae-input mono"
                      placeholder="Enter SSH password for target host"
                      autocomplete="new-password"
                      style="flex: 1"
                      required
                    />
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      @click="showSshPassword = !showSshPassword"
                    >
                      {{ showSshPassword ? 'Hide' : 'Show' }}
                    </button>
                  </div>
                  <label class="cred-bootstrap-check">
                    <input v-model="sshInstallForm.bootstrap_ssh_key" type="checkbox" />
                    <span>Auto-generate &amp; save an Ed25519 SSH credential for future connects</span>
                  </label>
                  <div v-if="sshInstallForm.bootstrap_ssh_key" class="vault-target-row">
                    <span class="muted" style="font-size: 11px; white-space: nowrap">Save to:</span>
                    <select
                      v-model="sshInstallForm.ssh_key_vault_source"
                      class="ae-select"
                      style="flex: 1; font-size: 11.5px; padding: 4px 8px"
                    >
                      <option value="local_vault">Local Vault (0600, host-only)</option>
                      <option value="bitwarden">
                        Bitwarden / Vaultwarden{{ app.bitwardenStatus?.connected || app.bitwardenStatus?.unlocked ? ' (Connected)' : '' }}
                      </option>
                      <option value="one_password">1Password (op CLI)</option>
                      <option value="hashicorp_vault">HashiCorp Vault (vault CLI)</option>
                      <option value="infisical">Infisical (infisical CLI)</option>
                    </select>
                  </div>
                </div>
              </div>
            </div>
          </div>

          <!-- SSH Step 4: Host Type, Allocation & Auth (OIDC Admin / Members / Allowed Domains) -->
          <div v-else-if="addInfraTab === 'ssh' && addInfraStep === 4" class="wizard-pane">
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Host Type</label>
                <select v-model="sshInstallForm.mode" class="ae-select">
                  <option value="host_node">Direct Machine (Runs agents directly on this OS)</option>
                  <option value="control_plane">VM Orchestrator (Provisions isolated VMs via Proxmox / Docker / Cloud)</option>
                </select>
              </div>
              <div class="ae-field">
                <label class="ae-label">Tenant Sharing Policy <span class="muted">(hover for info)</span></label>
                <AeAllocationModePicker
                  :model-value="sshInstallForm.allocation_mode"
                  @update:model-value="(v) => { if (v) sshInstallForm.allocation_mode = v; }"
                />
              </div>
            </div>

            <div class="settings-subcard" style="display: flex; flex-direction: column; gap: 8px">
              <label style="display: flex; align-items: center; gap: 8px; font-size: 12.5px; cursor: pointer">
                <input v-model="sshInstallForm.use_account_oidc" type="checkbox" />
                <span>Use my signed-in Account (OIDC) as Admin on this Machine</span>
              </label>

              <div v-if="!sshInstallForm.use_account_oidc" class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Auth Mode</label>
                  <select v-model="sshInstallForm.auth_mode" class="ae-select">
                    <option value="oidc">OIDC (Third-Party / Custom Issuer)</option>
                    <option value="pairing_token">Pairing Token (Auto-Generated)</option>
                    <option value="disabled">Disabled (Open LAN / Tailscale)</option>
                  </select>
                </div>
                <div v-if="sshInstallForm.auth_mode === 'oidc'" class="ae-field">
                  <label class="ae-label">Custom OIDC Issuer URL</label>
                  <input
                    v-model="sshInstallForm.oidc_issuer"
                    type="url"
                    class="ae-input mono"
                    placeholder="https://auth.example.com"
                  />
                </div>
              </div>

              <template v-if="!sshInstallForm.use_account_oidc && sshInstallForm.auth_mode === 'oidc'">
                <div class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">OIDC Client ID</label>
                    <input
                      v-model="sshInstallForm.oidc_client_id"
                      type="text"
                      class="ae-input mono"
                      placeholder="metrodeck-machine"
                    />
                  </div>
                  <div class="ae-field">
                    <label class="ae-label">Admin Account Email</label>
                    <input
                      v-model="sshInstallForm.oidc_admin_email"
                      type="text"
                      class="ae-input mono"
                      placeholder="admin@company.com"
                    />
                  </div>
                </div>
                <div class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">Allowed Members (comma-separated)</label>
                    <input
                      v-model="sshInstallForm.oidc_allowed_members"
                      type="text"
                      class="ae-input mono"
                      placeholder="dev1@company.com, dev2@company.com"
                    />
                  </div>
                  <div class="ae-field">
                    <label class="ae-label">Allowed Domains (optional)</label>
                    <input
                      v-model="sshInstallForm.oidc_allowed_domains"
                      type="text"
                      class="ae-input mono"
                      placeholder="company.com"
                    />
                  </div>
                </div>
              </template>
            </div>

            <label class="settings-subcard" style="display: flex; align-items: center; gap: 8px; font-size: 12.5px; cursor: pointer">
              <input v-model="sshInstallForm.enable_ups" type="checkbox" />
              <span>Enable NUT / APC UPS power-policy monitoring on this host</span>
            </label>
          </div>

          <!-- SSH Step 5: Connectivity (Multi-Select + Preferred Method) -->
          <div v-else-if="addInfraTab === 'ssh' && addInfraStep === 5" class="wizard-pane">
            <p class="muted" style="margin: 0; font-size: 12px">
              Select all ways MetroDeck should reach this Machine (Tailscale VPN recommended, or Open Port), then choose your preferred primary path.
            </p>

            <div class="conn-methods-list">
              <!-- Tailscale -->
              <div
                class="conn-method-card"
                :class="{ 'conn-method-card--active': sshInstallForm.connectivity_methods.includes('tailscale') }"
              >
                <label class="conn-method-head">
                  <input
                    type="checkbox"
                    :checked="sshInstallForm.connectivity_methods.includes('tailscale')"
                    @change="toggleSshConnectivityMethod('tailscale')"
                  />
                  <div style="flex: 1">
                    <strong>Tailscale Mesh</strong>
                    <div class="muted" style="font-size: 11px">
                      Encrypted WireGuard overlay with zero open firewall ports — reachable from anywhere.
                    </div>
                  </div>
                  <span
                    v-if="sshInstallForm.preferred_connectivity === 'tailscale'"
                    class="ae-pill ae-pill--emerald"
                  >
                    Preferred
                  </span>
                </label>
                <input
                  v-if="sshInstallForm.connectivity_methods.includes('tailscale')"
                  v-model="sshInstallForm.tailscale_endpoint"
                  type="text"
                  class="ae-input ae-input--sm mono"
                  placeholder="Optional Tailscale URL override (auto-detected if left blank, e.g. http://100.x.y.z:8420)"
                />
                <div
                  v-if="sshInstallForm.connectivity_methods.includes('tailscale')"
                  style="display: flex; flex-direction: column; gap: 6px; padding-top: 4px"
                >
                  <label style="display: flex; align-items: center; gap: 6px; font-size: 11.5px; cursor: pointer">
                    <input v-model="sshInstallForm.tailscale_auto_install" type="checkbox" />
                    <span>1-Click install &amp; set up Tailscale on this host over SSH</span>
                  </label>
                  <template v-if="sshInstallForm.tailscale_auto_install">
                    <label style="display: flex; align-items: center; gap: 6px; font-size: 11.5px; cursor: pointer; padding-left: 18px">
                      <input v-model="sshInstallForm.tailscale_advertise_subnet" type="checkbox" />
                      <span>Configure as LAN subnet router (reach entire home LAN from Android)</span>
                    </label>
                    <div class="ae-grid-2" style="padding-left: 18px">
                      <input
                        v-model="sshInstallForm.tailscale_auth_key"
                        type="password"
                        class="ae-input ae-input--sm mono"
                        placeholder="Optional Auth Key (tskey-auth-…)"
                        autocomplete="off"
                      />
                      <input
                        v-model="sshInstallForm.sudo_password"
                        type="password"
                        class="ae-input ae-input--sm mono"
                        placeholder="Optional sudo password (in-memory only)"
                        autocomplete="off"
                      />
                    </div>
                  </template>
                </div>
              </div>

              <!-- NetBird -->
              <div
                class="conn-method-card"
                :class="{ 'conn-method-card--active': sshInstallForm.connectivity_methods.includes('netbird') }"
              >
                <label class="conn-method-head">
                  <input
                    type="checkbox"
                    :checked="sshInstallForm.connectivity_methods.includes('netbird')"
                    @change="toggleSshConnectivityMethod('netbird')"
                  />
                  <div style="flex: 1">
                    <strong>NetBird Mesh</strong>
                    <div class="muted" style="font-size: 11px">
                      Open-source WireGuard peer-to-peer mesh (NetBird Cloud or self-hosted) with zero open ports.
                    </div>
                  </div>
                  <span
                    v-if="sshInstallForm.preferred_connectivity === 'netbird'"
                    class="ae-pill ae-pill--cyan"
                  >
                    Preferred
                  </span>
                </label>
                <input
                  v-if="sshInstallForm.connectivity_methods.includes('netbird')"
                  v-model="sshInstallForm.netbird_endpoint"
                  type="text"
                  class="ae-input ae-input--sm mono"
                  placeholder="Optional NetBird URL override (auto-detected if left blank, e.g. http://node.netbird.cloud:8420)"
                />
                <div
                  v-if="sshInstallForm.connectivity_methods.includes('netbird')"
                  style="display: flex; flex-direction: column; gap: 6px; padding-top: 4px"
                >
                  <label style="display: flex; align-items: center; gap: 6px; font-size: 11.5px; cursor: pointer">
                    <input v-model="sshInstallForm.netbird_auto_install" type="checkbox" />
                    <span>1-Click install &amp; set up NetBird on this host over SSH</span>
                  </label>
                  <template v-if="sshInstallForm.netbird_auto_install">
                    <div class="ae-grid-2" style="padding-left: 18px">
                      <input
                        v-model="sshInstallForm.netbird_setup_key"
                        type="password"
                        class="ae-input ae-input--sm mono"
                        placeholder="Optional Setup Key (leave blank for SSO login link)"
                        autocomplete="off"
                      />
                      <input
                        v-model="sshInstallForm.netbird_management_url"
                        type="url"
                        class="ae-input ae-input--sm mono"
                        placeholder="Optional Self-Hosted Management URL"
                        autocomplete="off"
                      />
                    </div>
                    <div style="padding-left: 18px">
                      <input
                        v-model="sshInstallForm.sudo_password"
                        type="password"
                        class="ae-input ae-input--sm mono"
                        placeholder="Optional sudo password (in-memory only)"
                        autocomplete="off"
                      />
                    </div>
                  </template>
                </div>
              </div>

              <!-- LAN -->
              <div
                class="conn-method-card"
                :class="{ 'conn-method-card--active': sshInstallForm.connectivity_methods.includes('lan') }"
              >
                <label class="conn-method-head">
                  <input
                    type="checkbox"
                    :checked="sshInstallForm.connectivity_methods.includes('lan')"
                    @change="toggleSshConnectivityMethod('lan')"
                  />
                  <div style="flex: 1">
                    <strong>LAN / Local Network</strong>
                    <div class="muted" style="font-size: 11px">
                      Direct local IP connection for ultra-low latency on your home or office network.
                    </div>
                  </div>
                  <span
                    v-if="sshInstallForm.preferred_connectivity === 'lan'"
                    class="ae-pill ae-pill--emerald"
                  >
                    Preferred
                  </span>
                </label>
                <input
                  v-if="sshInstallForm.connectivity_methods.includes('lan')"
                  v-model="sshInstallForm.lan_endpoint"
                  type="text"
                  class="ae-input ae-input--sm mono"
                  placeholder="Optional LAN URL override (defaults to SSH host IP + Machine port)"
                />
              </div>

              <!-- Public Port / Reverse Proxy -->
              <div
                class="conn-method-card"
                :class="{ 'conn-method-card--active': sshInstallForm.connectivity_methods.includes('public_port') }"
              >
                <label class="conn-method-head">
                  <input
                    type="checkbox"
                    :checked="sshInstallForm.connectivity_methods.includes('public_port')"
                    @change="toggleSshConnectivityMethod('public_port')"
                  />
                  <div style="flex: 1">
                    <strong>Public Port / Reverse Proxy</strong>
                    <div class="muted" style="font-size: 11px">
                      Opens firewall port via ufw/firewalld or uses a custom HTTPS reverse-proxy domain.
                    </div>
                  </div>
                  <span
                    v-if="sshInstallForm.preferred_connectivity === 'public_port'"
                    class="ae-pill ae-pill--emerald"
                  >
                    Preferred
                  </span>
                </label>
                <input
                  v-if="sshInstallForm.connectivity_methods.includes('public_port')"
                  v-model="sshInstallForm.public_url"
                  type="url"
                  class="ae-input ae-input--sm mono"
                  placeholder="Optional Public URL (e.g. https://node.yourdomain.com)"
                />
              </div>
            </div>

            <!-- Preferred Primary Method Picker -->
            <div class="preferred-conn-bar">
              <span class="ae-label" style="margin: 0">Preferred Method</span>
              <div class="ae-segmented">
                <button
                  v-for="m in sshInstallForm.connectivity_methods"
                  :key="m"
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': sshInstallForm.preferred_connectivity === m }"
                  @click="setPreferredSshConnectivity(m)"
                >
                  {{ connectivityMethodLabel(m) }}
                </button>
              </div>
            </div>

            <!-- Compact Pre-Run Summary -->
            <div class="wizard-summary mono">
              <div>
                <strong>{{ sshInstallForm.name || 'Unnamed Machine' }}</strong> · {{ sshInstallForm.ssh_target }}:{{ sshInstallForm.ssh_port }}
              </div>
              <div>
                Login: {{ selectedSshCredentialLabel }}
                · Role: {{ sshInstallForm.mode === 'control_plane' || sshInstallForm.allocation_mode !== 'shared_host' ? 'VM Orchestrator' : 'Direct Machine' }}
                · Paths: {{ sshInstallForm.connectivity_methods.map(connectivityMethodLabel).join(' + ') }}
                (preferred: {{ connectivityMethodLabel(sshInstallForm.preferred_connectivity) }})
              </div>
            </div>
          </div>

          <!-- ==================== CONNECT EXISTING FLOW (Steps 2–3) ==================== -->

          <!-- Connect Existing Step 2: Name, URL & Mode -->
          <div v-else-if="addInfraTab === 'connect' && addInfraStep === 2" class="wizard-pane">
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Machine Name</label>
                <input
                  v-model="connectForm.name"
                  type="text"
                  class="ae-input"
                  placeholder="e.g. Homelab Proxmox Machine"
                  required
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Endpoint URL</label>
                <input
                  v-model="connectForm.endpoint"
                  type="url"
                  class="ae-input mono"
                  placeholder="http://192.168.1.50:8420"
                  required
                />
              </div>
            </div>
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Machine Role</label>
                <select v-model="connectForm.mode" class="ae-select">
                  <option value="host_node">Direct Machine (Single OS Host / Server)</option>
                  <option value="control_plane">VM Orchestrator (Hypervisor / Multi-VM Provisioner)</option>
                </select>
              </div>
              <div class="ae-field">
                <label class="ae-label">Allocation Mode <span class="muted">(hover for info)</span></label>
                <AeAllocationModePicker
                  :model-value="connectForm.allocation_mode"
                  @update:model-value="(v) => { if (v) connectForm.allocation_mode = v; }"
                />
              </div>
            </div>
          </div>

          <!-- Connect Existing Step 3: Connectivity & Auth -->
          <div v-else-if="addInfraTab === 'connect' && addInfraStep === 3" class="wizard-pane">
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Authentication</label>
                <select v-model="connectForm.auth_mode" class="ae-select">
                  <option value="disabled">Disabled (Open / Trusted LAN)</option>
                  <option value="pairing_token">Pairing Token</option>
                  <option value="oidc">OIDC (Multi-Tenant Isolation)</option>
                </select>
              </div>
              <div class="ae-field">
                <label class="ae-label">Preferred Connectivity</label>
                <select v-model="connectForm.connectivity" class="ae-select">
                  <option value="tailscale">Tailscale Mesh</option>
                  <option value="netbird">NetBird Mesh</option>
                  <option value="lan_only">LAN / Local Network</option>
                  <option value="public_port">Public Port / Reverse Proxy</option>
                </select>
              </div>
            </div>

            <div v-if="connectForm.auth_mode === 'pairing_token'" class="ae-field">
              <label class="ae-label">Pairing Token (stored strictly in local Vault)</label>
              <input
                v-model="connectForm.auth_token"
                type="password"
                class="ae-input mono"
                placeholder="aei_..."
              />
            </div>

            <div v-else-if="connectForm.auth_mode === 'oidc'" class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">OIDC Issuer URL</label>
                <input
                  v-model="connectForm.oidc_issuer"
                  type="url"
                  class="ae-input mono"
                  placeholder="https://auth.example.com"
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">OIDC Client ID</label>
                <input
                  v-model="connectForm.oidc_client_id"
                  type="text"
                  class="ae-input mono"
                  placeholder="metrodeck"
                />
              </div>
            </div>
          </div>

          <!-- ==================== PROVIDER API DEPLOY FLOW (Steps 2–3) ==================== -->

          <!-- Provider Step 2: Provider Details -->
          <div v-else-if="addInfraTab === 'provider' && addInfraStep === 2" class="wizard-pane">
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Machine Name</label>
                <input
                  v-model="providerInstallForm.name"
                  type="text"
                  class="ae-input"
                  placeholder="e.g. Homelab Proxmox VE"
                  required
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Provider</label>
                <select v-model="providerInstallForm.provider" class="ae-select">
                  <option value="proxmox">Proxmox VE Orchestrator</option>
                  <option value="docker">Docker / Podman Engine</option>
                  <option value="digitalocean">DigitalOcean API</option>
                  <option value="cloud_vm">Cloud VM (cloud-init)</option>
                </select>
              </div>
            </div>
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">API Endpoint / Region</label>
                <input
                  v-model="providerInstallForm.endpoint"
                  type="text"
                  class="ae-input mono"
                  placeholder="https://proxmox.lan:8006/api2/json"
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Template / Image</label>
                <input
                  v-model="providerInstallForm.template_or_image"
                  type="text"
                  class="ae-input mono"
                />
              </div>
            </div>
            <div class="ae-field">
              <label class="ae-label">Provider API Token (Local Vault only — never synced to Git)</label>
              <input
                v-model="providerInstallForm.api_token"
                type="password"
                class="ae-input mono"
                placeholder="Secret API key or token"
              />
            </div>
          </div>

          <!-- Provider Step 3: Connectivity & Policy -->
          <div v-else class="wizard-pane">
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Allocation Policy <span class="muted">(hover for info)</span></label>
                <AeAllocationModePicker
                  :model-value="providerInstallForm.allocation_mode"
                  :order="['vm_per_session', 'vm_per_tenant', 'shared_host']"
                  @update:model-value="(v) => { if (v) providerInstallForm.allocation_mode = v; }"
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Auth Mode</label>
                <select v-model="providerInstallForm.auth_mode" class="ae-select">
                  <option value="pairing_token">Pairing Token</option>
                  <option value="oidc">OIDC Multi-Tenant</option>
                  <option value="disabled">Disabled (Open)</option>
                </select>
              </div>
            </div>
            <label class="settings-subcard" style="display: flex; align-items: center; gap: 8px; font-size: 12.5px; cursor: pointer">
              <input v-model="providerInstallForm.use_account_oidc" type="checkbox" />
              <span>Use my signed-in Setup Account (OIDC) in cloud-init bootstrap</span>
            </label>
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Connectivity</label>
                <select v-model="providerInstallForm.connectivity" class="ae-select">
                  <option value="tailscale">Tailscale Mesh (Zero Open Ports)</option>
                  <option value="netbird">NetBird Mesh (Zero Open Ports)</option>
                  <option value="public_port">Public Port (Open Firewall Port)</option>
                  <option value="lan_only">Private LAN Only</option>
                </select>
              </div>
              <div v-if="providerInstallForm.connectivity === 'public_port'" class="ae-field">
                <label class="ae-label">Public URL (Optional)</label>
                <input
                  v-model="providerInstallForm.public_url"
                  type="url"
                  class="ae-input mono"
                  placeholder="https://cp.yourdomain.com"
                />
              </div>
              <div v-else-if="providerInstallForm.connectivity === 'netbird'" class="ae-field">
                <label class="ae-label">NetBird Setup Key (Optional)</label>
                <input
                  v-model="providerInstallForm.netbird_setup_key"
                  type="password"
                  class="ae-input mono"
                  placeholder="Unattended setup key for cloud-init"
                  autocomplete="off"
                />
              </div>
            </div>
            <div v-if="providerInstallForm.connectivity === 'netbird'" class="ae-field">
              <label class="ae-label">Self-Hosted NetBird Management URL (Optional)</label>
              <input
                v-model="providerInstallForm.netbird_management_url"
                type="url"
                class="ae-input mono"
                placeholder="Leave blank for NetBird Cloud"
              />
            </div>
          </div>
          </template>

          <!-- Completion / Result Screen -->
          <div v-if="addInfraOutput" class="install-done-card" :class="addInfraOutput.ok ? 'install-done-card--ok' : 'install-done-card--warn'">
            <div class="install-done-head">
              <span class="install-done-icon" aria-hidden="true">{{ addInfraOutput.ok ? '✓' : '!' }}</span>
              <div>
                <div class="install-done-title">{{ addInfraOutput.title }}</div>
                <div v-if="addInfraOutput.subtitle" class="muted mono" style="font-size: 11.5px; margin-top: 2px">
                  {{ addInfraOutput.subtitle }}
                </div>
              </div>
            </div>

            <div v-if="addInfraOutput.token" class="mono" style="font-size: 12px; color: var(--ae-accent-primary)">
              Pairing Token: {{ addInfraOutput.token }}
            </div>

            <div
              v-if="addInfraOutput.tailscaleAuthUrl"
              class="settings-subcard"
              style="display: flex; flex-direction: column; gap: 6px"
            >
              <strong style="font-size: 12px; color: #34d399">Tailscale Authorization Link Ready:</strong>
              <div style="display: flex; gap: 8px; flex-wrap: wrap; align-items: center">
                <a
                  v-if="safeHttpUrl(addInfraOutput.tailscaleAuthUrl)"
                  :href="safeHttpUrl(addInfraOutput.tailscaleAuthUrl) ?? undefined"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  @click="openExternalLink(addInfraOutput.tailscaleAuthUrl, $event)"
                >
                  Authorize Tailscale ↗
                </a>
                <a
                  v-if="addInfraOutput.tailscaleSubnet"
                  href="https://login.tailscale.com/admin/machines"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="ae-btn ae-btn--sm"
                  @click="openExternalLink('https://login.tailscale.com/admin/machines', $event)"
                >
                  Approve Subnet ({{ addInfraOutput.tailscaleSubnet }}) ↗
                </a>
              </div>
            </div>

            <div
              v-if="addInfraOutput.netbirdAuthUrl"
              class="settings-subcard"
              style="display: flex; flex-direction: column; gap: 6px"
            >
              <strong style="font-size: 12px; color: var(--ae-cyan-fg)">NetBird Authorization Link Ready:</strong>
              <div style="display: flex; gap: 8px; flex-wrap: wrap; align-items: center">
                <a
                  v-if="safeHttpUrl(addInfraOutput.netbirdAuthUrl)"
                  :href="safeHttpUrl(addInfraOutput.netbirdAuthUrl) ?? undefined"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  @click="openExternalLink(addInfraOutput.netbirdAuthUrl, $event)"
                >
                  Authorize NetBird ↗
                </a>
              </div>
            </div>

            <ul v-if="addInfraOutput.steps.length > 0" class="install-steps-list">
              <li v-for="(line, idx) in addInfraOutput.steps" :key="idx" class="mono">
                <span class="install-step-mark">{{ addInfraOutput.ok ? '✓' : '•' }}</span>
                <span>{{ line }}</span>
              </li>
            </ul>

            <pre
              v-if="addInfraOutput.detail"
              class="mono"
              style="white-space: pre-wrap; margin: 0; font-size: 11.5px; max-height: 160px; overflow: auto"
            >{{ addInfraOutput.detail }}</pre>

            <div v-if="addInfraOutput.manualCommand" style="display: flex; flex-direction: column; gap: 4px">
              <div class="muted" style="font-size: 11.5px">Manual 1-line fallback:</div>
              <pre class="mono" style="white-space: pre-wrap; margin: 0; font-size: 11px; max-height: 100px; overflow: auto">{{ addInfraOutput.manualCommand }}</pre>
            </div>
          </div>

          <!-- Wizard Footer Navigation -->
          <div v-if="addInfraOutput" class="wizard-footer">
            <button
              type="button"
              class="ae-btn ae-btn--ghost"
              @click="addInfraOutput = null; addInfraStep = 1"
            >
              Add Another
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--primary"
              @click="showAddInfra = false; addInfraOutput = null"
            >
              Done
            </button>
          </div>
          <div v-else-if="addStationMode === 'simple'" class="wizard-footer">
            <button type="button" class="ae-btn ae-btn--ghost" @click="showAddInfra = false">
              Cancel
            </button>
            <button
              type="submit"
              class="ae-btn ae-btn--primary"
              :disabled="addInfraBusy || !canSubmitSimple"
            >
              {{
                addInfraBusy
                  ? 'Setting up Machine…'
                  : simpleForm.method === 'ssh'
                    ? 'Install Machine (SSH)'
                    : 'Register Machine'
              }}
            </button>
          </div>
          <div v-else-if="!(addInfraTab === 'ssh' && addInfraStep === 3 && creatingSshCred)" class="wizard-footer">
            <div>
              <button
                v-if="addInfraStep > 1"
                type="button"
                class="ae-btn ae-btn--ghost"
                @click="prevWizardStep"
              >
                ← Back
              </button>
              <button v-else type="button" class="ae-btn ae-btn--ghost" @click="showAddInfra = false">
                Cancel
              </button>
            </div>
            <div style="display: flex; gap: 8px">
              <button
                v-if="addInfraStep > 1 && addInfraStep < wizardLastStep"
                type="button"
                class="ae-btn ae-btn--primary"
                :disabled="!canAdvanceWizard"
                @click="nextWizardStep"
              >
                Next →
              </button>
              <button
                v-else-if="addInfraStep === wizardLastStep"
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="addInfraBusy || !canAdvanceWizard"
              >
                {{
                  addInfraBusy
                    ? 'Working…'
                    : addInfraTab === 'connect'
                      ? 'Connect & Probe'
                      : addInfraTab === 'ssh'
                        ? 'Run SSH 1-Click Install'
                        : 'Deploy via Provider API'
                }}
              </button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- Add Host / Cloud VM Modal -->
    <Teleport to="body">
      <div v-if="showAddHost" class="ae-scrim" @click.self="showAddHost = false">
        <form class="ae-modal" @submit.prevent="submitAddHost">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">Add Compute Host / Cloud VM</h2>
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="showAddHost = false">
              Close
            </button>
          </div>

          <div style="display: flex; flex-direction: column; gap: 12px">
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Name</label>
                <input
                  v-model="hostForm.name"
                  type="text"
                  class="ae-input"
                  placeholder="e.g. DigitalOcean NYC3"
                  required
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Provider</label>
                <select v-model="hostForm.provider" class="ae-select">
                  <option value="digital_ocean">DigitalOcean Droplet</option>
                  <option value="cloud_vm">Cloud VM (Hetzner / AWS / Vultr / Other)</option>
                  <option value="proxmox">Proxmox VE</option>
                  <option value="ssh">Remote SSH / Tailscale</option>
                  <option value="docker">Docker / Podman</option>
                  <option value="local">Local Machine</option>
                </select>
              </div>
            </div>

            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">lock-ai Endpoint</label>
                <input
                  v-model="hostForm.lockai_endpoint"
                  type="text"
                  class="ae-input mono"
                  placeholder="http://100.x.y.z:7700"
                  required
                />
              </div>
              <div class="ae-field">
                <label class="ae-label">Sandbox Driver</label>
                <select v-model="hostForm.default_driver" class="ae-select mono">
                  <option value="firecracker">firecracker</option>
                  <option value="bwrap">bwrap</option>
                  <option value="qemu">qemu</option>
                </select>
              </div>
            </div>

            <!-- DigitalOcean Fields -->
            <template v-if="hostForm.provider === 'digital_ocean'">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Droplet ID</label>
                  <input v-model="hostForm.droplet_id" type="text" class="ae-input mono" placeholder="412985012" />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Region</label>
                  <input v-model="hostForm.region" type="text" class="ae-input mono" placeholder="nyc3" />
                </div>
              </div>
              <div class="ae-field">
                <label class="ae-label">API Token Env Var (never stored in DB)</label>
                <input v-model="hostForm.token_env" type="text" class="ae-input mono" placeholder="DO_API_TOKEN" />
              </div>
            </template>

            <!-- Generic Cloud VM Fields -->
            <template v-else-if="hostForm.provider === 'cloud_vm'">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Cloud Vendor</label>
                  <input v-model="hostForm.vendor" type="text" class="ae-input" placeholder="hetzner / aws / vultr" />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Region</label>
                  <input v-model="hostForm.region" type="text" class="ae-input mono" placeholder="us-east-1" />
                </div>
              </div>
            </template>

            <!-- Proxmox Fields -->
            <template v-else-if="hostForm.provider === 'proxmox'">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Proxmox API URL</label>
                  <input v-model="hostForm.pve_url" type="text" class="ae-input mono" />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Node / VMID</label>
                  <div style="display: flex; gap: 6px">
                    <input v-model="hostForm.pve_node" type="text" class="ae-input mono" placeholder="pve" />
                    <input v-model.number="hostForm.pve_vmid" type="number" class="ae-input mono" style="width: 90px" />
                  </div>
                </div>
              </div>
            </template>

            <!-- SSH Fields -->
            <template v-else-if="hostForm.provider === 'ssh'">
              <div class="ae-field">
                <label class="ae-label">SSH Target</label>
                <input v-model="hostForm.ssh_target" type="text" class="ae-input mono" placeholder="operator@100.x.y.z" />
              </div>
            </template>

            <div style="display: flex; justify-content: flex-end; gap: 8px; margin-top: 4px">
              <button type="button" class="ae-btn" @click="showAddHost = false">Cancel</button>
              <button type="submit" class="ae-btn ae-btn--primary">Save Host</button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
/* ---------------------------------------------------------------------------
 * Fleet Console
 * One faceted list + sticky detail pane. Status is never carried by colour
 * alone — every state chip pairs a dot with its label, because the accent
 * indigo and the cyan in the token set sit only ~14 ΔE apart to normal vision.
 * ------------------------------------------------------------------------ */

.infra-view {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.fleet-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.fleet-head__title {
  min-width: 0;
}

.machines-title-row {
  display: flex;
  align-items: center;
  gap: 14px;
  flex-wrap: wrap;
}

.machines-subtabs {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.machines-subtab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: calc(var(--ae-radius-sm) - 2px);
  font-size: var(--ae-text-xs);
  font-weight: 550;
  color: var(--ae-text-secondary);
  text-decoration: none;
  transition:
    background-color var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.machines-subtab:hover {
  color: var(--ae-text-primary);
}

.machines-subtab--active {
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  box-shadow: var(--ae-shadow-xs, 0 1px 2px rgba(0, 0, 0, 0.14));
}

.machines-subtab__badge {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-weight: 650;
}

.fleet-head__sub {
  margin: 4px 0 0;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.fleet-head__actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.fleet-search {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 34px;
  min-width: 250px;
  padding: 0 10px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  color: var(--ae-text-muted);
}

.fleet-search:focus-within {
  border-color: var(--ae-border-focus);
}

.fleet-search svg {
  width: 15px;
  height: 15px;
  flex: none;
}

.fleet-search input {
  flex: 1;
  min-width: 0;
  border: 0;
  background: none;
  outline: none;
  font: inherit;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-primary);
}

.fleet-stats {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(148px, 1fr));
  gap: 10px;
}

.fleet-stat {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  padding: 11px 13px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-card);
  text-align: left;
  font: inherit;
  color: inherit;
}

.fleet-stat--button {
  cursor: pointer;
  transition:
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.fleet-stat--button:hover {
  background: var(--ae-bg-surface-hover);
  border-color: var(--ae-border-strong);
}

.fleet-stat--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.fleet-stat__label {
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.fleet-stat__value {
  font-size: 1.3125rem;
  font-weight: 600;
  line-height: 1.15;
  letter-spacing: -0.01em;
  color: var(--ae-text-primary);
}

.fleet-stat__value--emerald {
  color: var(--ae-emerald-fg);
}

.fleet-stat__value--amber {
  color: var(--ae-amber-fg);
}

.fleet-stat__unit {
  margin-left: 3px;
  font-size: var(--ae-text-sm);
  font-weight: 500;
  color: var(--ae-text-muted);
}

.fleet-stat__hint {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
  line-height: 1.35;
}

.fleet-util {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 14px 16px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-elevated);
}

.fleet-util__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.fleet-util__title-group {
  display: flex;
  align-items: baseline;
  gap: 10px;
  flex-wrap: wrap;
}

.fleet-util__title {
  margin: 0;
  font-size: var(--ae-text-sm);
  font-weight: 600;
  color: var(--ae-text-primary);
}

.fleet-util__sub {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.fleet-util__controls {
  display: flex;
  align-items: center;
  gap: 8px;
}

.fleet-util__segmented {
  display: inline-flex;
  padding: 2px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
}

.fleet-util__seg-btn {
  padding: 3px 10px;
  border: 0;
  border-radius: calc(var(--ae-radius-sm) - 2px);
  background: transparent;
  color: var(--ae-text-muted);
  font: inherit;
  font-size: var(--ae-text-xs);
  font-weight: 550;
  cursor: pointer;
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.fleet-util__seg-btn:hover {
  color: var(--ae-text-primary);
}

.fleet-util__seg-btn--active {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.14);
}

.fleet-util__body {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.fleet-util__canvas {
  display: grid;
  grid-template-columns: 36px minmax(0, 1fr);
  gap: 8px;
  align-items: stretch;
}

.fleet-util__yaxis {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  padding: 4px 0;
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  text-align: right;
  user-select: none;
}

.fleet-util__svg-wrap {
  position: relative;
  height: 128px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  overflow: hidden;
}

.fleet-util__svg {
  display: block;
  width: 100%;
  height: 100%;
}

.fleet-util__grid {
  stroke: var(--ae-border-subtle);
  stroke-width: 1;
  stroke-dasharray: 3 3;
}

.fleet-util__grid--base {
  stroke-dasharray: none;
}

.fleet-util__series {
  transition: opacity var(--ae-duration-fast) var(--ae-ease-standard);
}

.fleet-util__legend {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.fleet-util__chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 9px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font: inherit;
  font-size: var(--ae-text-xs);
  cursor: pointer;
  transition: border-color var(--ae-duration-fast) var(--ae-ease-standard),
    background-color var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.fleet-util__chip:hover {
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}

.fleet-util__chip--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.fleet-util__swatch {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex: none;
}

.fleet-util__chip-name {
  font-weight: 550;
}

.fleet-util__chip-val {
  color: var(--ae-text-muted);
  font-size: var(--ae-text-2xs);
}

.fleet-util__empty {
  padding: 14px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  font-size: var(--ae-text-xs);
  text-align: center;
}

.fleet-detail__trend {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.fleet-detail__spark {
  display: block;
  width: 100%;
  height: 56px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
}

.fleet-body {
  display: grid;
  grid-template-columns: 186px minmax(0, 1fr) 328px;
  gap: 18px;
  align-items: start;
}

.fleet-rail {
  position: sticky;
  top: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.fleet-rail__item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 10px;
  border: 0;
  border-radius: var(--ae-radius-sm);
  background: none;
  font: inherit;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-secondary);
  text-align: left;
  cursor: pointer;
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.fleet-rail__item:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.fleet-rail__item--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
  font-weight: 600;
}

.fleet-rail__label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fleet-rail__count {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.fleet-rail__item--active .fleet-rail__count {
  color: var(--ae-accent-primary);
}

.fleet-list {
  display: flex;
  flex-direction: column;
  gap: 18px;
  min-width: 0;
}

.fleet-group__label {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 0 0 8px;
  font-size: var(--ae-text-2xs);
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.fleet-group__label span {
  padding: 1px 6px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-sunken);
  letter-spacing: 0;
}

.fleet-rows {
  list-style: none;
  margin: 0;
  padding: 0;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  overflow: hidden;
}

.fleet-rows > li + li {
  border-top: 1px solid var(--ae-border-subtle);
}

.fleet-row {
  display: grid;
  grid-template-columns: minmax(0, 1.5fr) minmax(0, 152px) 118px minmax(0, 116px) 26px 16px;
  align-items: center;
  gap: 14px;
  width: 100%;
  padding: 10px 14px;
  border: 0;
  background: none;
  font: inherit;
  color: inherit;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.fleet-row:hover {
  background: var(--ae-bg-hover);
}

.fleet-row--selected {
  background: var(--ae-accent-primary-soft);
  box-shadow: inset 2px 0 0 var(--ae-accent-primary);
}

.fleet-row--dim .fleet-row__identity {
  opacity: 0.62;
}

.fleet-row__identity {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.fleet-row__name {
  font-size: var(--ae-text-sm);
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fleet-row__address {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fleet-row__state {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 3px;
  min-width: 0;
  max-width: 100%;
}

.fleet-row__availability {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 100%;
}

.fleet-row__availability--emerald { color: var(--ae-emerald-fg); }
.fleet-row__availability--amber { color: var(--ae-amber-fg); }
.fleet-row__availability--rose { color: var(--ae-rose-fg); }

.fleet-row__cpu {
  display: flex;
  align-items: center;
  gap: 8px;
}

.fleet-row__mem {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.fleet-row__readout {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
  white-space: nowrap;
}

.fleet-row__bar {
  display: block;
  height: 4px;
  flex: 1;
  min-width: 36px;
}

.fleet-row__bar .ae-meter__fill {
  display: block;
}

.fleet-row__work {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
  text-align: right;
}

.fleet-row__chevron {
  width: 14px;
  height: 14px;
  color: var(--ae-text-muted);
  opacity: 0;
  transition: opacity var(--ae-duration-fast) var(--ae-ease-standard);
}

.fleet-row:hover .fleet-row__chevron,
.fleet-row--selected .fleet-row__chevron {
  opacity: 1;
}

.fleet-row__note {
  margin: 0;
  padding: 0 14px 10px;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.fleet-spark {
  flex: none;
  overflow: visible;
  color: var(--ae-emerald-fg);
}

.fleet-spark--emerald { color: var(--ae-emerald-fg); }
.fleet-spark--amber { color: var(--ae-amber-fg); }
.fleet-spark--rose { color: var(--ae-rose-fg); }

.fleet-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 2px 9px 2px 7px;
  border: 1px solid var(--ae-slate-border);
  border-radius: var(--ae-radius-full);
  background: var(--ae-slate-bg);
  color: var(--ae-slate-fg);
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  white-space: nowrap;
}

.fleet-chip--emerald {
  color: var(--ae-emerald-fg);
  background: var(--ae-emerald-bg);
  border-color: var(--ae-emerald-border);
}

.fleet-chip--amber {
  color: var(--ae-amber-fg);
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
}

.fleet-chip--rose {
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
}

.fleet-chip--cyan {
  color: var(--ae-cyan-fg);
  background: var(--ae-cyan-bg);
  border-color: var(--ae-cyan-border);
}

.fleet-chip--muted {
  color: var(--ae-text-muted);
  background: var(--ae-bg-sunken);
  border-color: var(--ae-border-subtle);
}

.fleet-dot {
  position: relative;
  flex: none;
  width: 7px;
  height: 7px;
  border-radius: var(--ae-radius-full);
  background: currentColor;
}

.fleet-dot--live::after {
  content: '';
  position: absolute;
  inset: -3px;
  border-radius: var(--ae-radius-full);
  border: 1px solid currentColor;
  opacity: 0.45;
  animation: fleet-dot-ring 2.4s var(--ae-ease-out-expo) infinite;
}

@keyframes fleet-dot-ring {
  0% { transform: scale(0.6); opacity: 0.5; }
  70% { transform: scale(1.25); opacity: 0; }
  100% { opacity: 0; }
}

@media (prefers-reduced-motion: reduce) {
  .fleet-dot--live::after {
    animation: none;
    opacity: 0.3;
  }
}

.fleet-detail {
  position: sticky;
  top: 0;
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 15px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-card);
  max-height: calc(100vh - 32px);
  overflow-y: auto;
}

.fleet-detail__head {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}

.fleet-detail__id {
  flex: 1;
  min-width: 0;
}

.fleet-detail__name {
  margin: 0;
  font-size: var(--ae-text-base);
  font-weight: 650;
  color: var(--ae-text-primary);
  word-break: break-word;
}

.fleet-detail__role {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.fleet-detail__note {
  margin: 0;
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
  line-height: 1.5;
}

.fleet-detail__meters {
  display: flex;
  flex-direction: column;
  gap: 11px;
}

.fleet-meter {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
}

.fleet-meter__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
}

.fleet-meter__label {
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.fleet-meter__readout {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
}

.fleet-row__stall {
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  border-radius: 999px;
  font-size: var(--ae-text-2xs);
  font-weight: 600;
  letter-spacing: 0.02em;
  line-height: 1.4;
  width: fit-content;
}

.fleet-row__stall--amber {
  color: var(--ae-warning);
  background: color-mix(in srgb, var(--ae-warning) 14%, transparent);
  border: 1px solid color-mix(in srgb, var(--ae-warning) 32%, transparent);
}

.fleet-row__stall--rose {
  color: var(--ae-danger);
  background: color-mix(in srgb, var(--ae-danger) 14%, transparent);
  border: 1px solid color-mix(in srgb, var(--ae-danger) 36%, transparent);
}

.fleet-io-health {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.fleet-io-health__grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px;
}

.fleet-io-stat {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px;
  padding: 5px 8px;
  border-radius: var(--ae-radius-sm, 6px);
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
}

.fleet-io-stat__label {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
}

.fleet-io-stat__val {
  font-size: var(--ae-text-xs);
  font-weight: 600;
  color: var(--ae-text-primary);
}

.fleet-io-stat__val--emerald {
  color: var(--ae-success);
}

.fleet-io-stat__val--amber {
  color: var(--ae-warning);
}

.fleet-io-stat__val--rose {
  color: var(--ae-danger);
}

.fleet-disks {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.fleet-disk-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 7px 8px;
  border-radius: var(--ae-radius-sm, 6px);
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
}

.fleet-disk-item--stalling {
  border-color: color-mix(in srgb, var(--ae-danger) 45%, var(--ae-border-subtle));
}

.fleet-disk-item__head {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex-wrap: wrap;
}

.fleet-disk-item__mount {
  font-size: var(--ae-text-xs);
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 120px;
}

.fleet-disk-item__badge {
  font-size: 10px;
  font-weight: 650;
  letter-spacing: 0.04em;
  padding: 0 5px;
  border-radius: 4px;
  color: var(--ae-accent);
  background: color-mix(in srgb, var(--ae-accent) 14%, transparent);
  border: 1px solid color-mix(in srgb, var(--ae-accent) 30%, transparent);
}

.fleet-disk-item__meta {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
}

.fleet-disk-item__cap {
  margin-left: auto;
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-secondary);
}

.fleet-disk-item__io {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  margin-top: 2px;
}

.fleet-disk-item__rate,
.fleet-disk-item__util {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
}

.fleet-disk-item__io-bar {
  height: 3px;
}

.fleet-detail__facts {
  display: flex;
  flex-direction: column;
  margin: 0;
  border-top: 1px solid var(--ae-border-subtle);
}

.fleet-detail__facts > div {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  padding: 6px 0;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.fleet-detail__facts dt {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
  white-space: nowrap;
}

.fleet-detail__facts dd {
  margin: 0;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-primary);
  text-align: right;
  word-break: break-all;
  text-transform: capitalize;
}

.fleet-detail__facts dd.mono {
  text-transform: none;
}

.fleet-detail__chips {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.fleet-detail__chips-label {
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.fleet-detail__chips > div,
.fleet-detail__flags {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.fleet-detail__actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

@media (max-width: 1280px) {
  .fleet-body {
    grid-template-columns: 172px minmax(0, 1fr);
  }

  .fleet-detail {
    grid-column: 1 / -1;
    position: static;
    max-height: none;
  }
}

@media (max-width: 820px) {
  .fleet-body {
    grid-template-columns: minmax(0, 1fr);
  }

  .fleet-head__actions {
    width: 100%;
  }

  .fleet-search {
    min-width: 0;
    flex: 1;
  }

  .fleet-rail {
    position: static;
    flex-direction: row;
    gap: 4px;
    overflow-x: auto;
    padding-bottom: 2px;
  }

  .fleet-rail__item {
    white-space: nowrap;
  }

  .fleet-row {
    grid-template-columns: minmax(0, 1fr) auto;
    grid-template-areas:
      'identity state'
      'cpu mem';
    row-gap: 9px;
  }

  .fleet-row__identity { grid-area: identity; }
  .fleet-row__state { grid-area: state; align-items: flex-end; }
  .fleet-row__cpu { grid-area: cpu; }
  .fleet-row__mem { grid-area: mem; }

  .fleet-row__work,
  .fleet-row__chevron {
    display: none;
  }
}

.infra-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.sim-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 10px 12px;
  border-radius: 6px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.drawer-scrim {
  position: fixed;
  inset: 0;
  background: var(--ae-bg-overlay);
  backdrop-filter: blur(4px);
  z-index: 65;
  display: flex;
  justify-content: flex-end;
}

.drawer-panel {
  width: min(460px, 100vw);
  height: 100%;
  background: var(--ae-bg-elevated);
  border-left: 1px solid var(--ae-border-default);
  display: flex;
  flex-direction: column;
  padding-top: var(--ae-safe-top, env(safe-area-inset-top, 0px));
  padding-bottom: var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px));
}

@media (max-width: 820px) {

  .drawer-head {
    padding: 12px 14px;
  }

  .drawer-body {
    padding: 12px 14px;
  }}

.drawer-head {
  padding: 16px 18px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.drawer-body {
  padding: 18px;
  overflow-y: auto;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.detail-kv {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 8px 10px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  font-size: 12.5px;
}

.node-service-row {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.node-service-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
}

.node-service-title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.node-service-meta {
  display: flex;
  align-items: center;
  gap: 6px;
}

.status-note {
  padding: 10px 12px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
  color: var(--ae-text-secondary);
}

.detail-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
}

@media (max-width: 560px) {
  .detail-grid {
    grid-template-columns: 1fr;
  }}

.detail-stat {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 10px 12px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12px;
}

.detail-stat strong {
  font-size: 16px;
}

.local-infra-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  border-color: var(--ae-accent-border);
}

.local-infra-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.local-infra-title-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.local-infra-controls {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.local-infra-auth-row {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.endpoint-chip {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 4px 8px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
}

.endpoint-chip--token {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.empty-infra-hint {
  padding: 14px 16px;
}

.ssh-auth-box {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.ssh-auth-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.ssh-auth-body {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.ssh-key-select-row,
.ssh-pw-row,
.key-linker-top,
.key-linker-bottom,
.linked-key-ok {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.inline-key-linker {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 9px 10px;
  border-radius: 6px;
  background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.02));
  border: 1px dashed var(--ae-border);
}

.vault-dest-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 4px;
}

.vault-target-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

/* Redesigned Select / Create SSH Credential Step */
.cred-select-panel,
.cred-create-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.cred-select-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.cred-panel-head {
  display: flex;
  align-items: center;
  gap: 10px;
  padding-bottom: 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.cred-panel-title-wrap {
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.cred-panel-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.cred-label-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.cred-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 220px;
  overflow-y: auto;
  padding-right: 2px;
}

.cred-card {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition:
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    background var(--ae-duration-fast) var(--ae-ease-standard);
}

.cred-card:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-hover);
}

.cred-card--selected {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.cred-card--remote {
  border-style: dashed;
}

.cred-radio {
  width: 18px;
  height: 18px;
  border-radius: 9999px;
  border: 1.5px solid var(--ae-border-strong);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  color: var(--ae-text-inverse);
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.cred-card--selected .cred-radio {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
}

.cred-card__main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.cred-card__name {
  font-size: 12.5px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.cred-card__hint {
  font-size: 11px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.cred-vault-badge {
  flex-shrink: 0;
  font-size: 10.5px;
}

.cred-group-label {
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
  margin-top: 4px;
}

.cred-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 24px 16px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px dashed var(--ae-border-default);
  background: var(--ae-bg-sunken);
  text-align: center;
}

.cred-empty__icon {
  color: var(--ae-text-muted);
}

.cred-empty__text {
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.cred-passphrase-row {
  display: flex;
  align-items: center;
}

.cred-link-btn {
  border: 0;
  padding: 0;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  cursor: pointer;
  text-decoration: underline;
  text-underline-offset: 2px;
}

.cred-link-btn:hover {
  color: var(--ae-text-primary);
}

.cred-alt-section {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.cred-alt-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}

@media (max-width: 640px) {
  .cred-alt-grid {
    grid-template-columns: 1fr;
  }

  .ae-segmented {
    flex-wrap: wrap;
    max-width: 100%;
  }}

.cred-alt-btn {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 8px 11px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition:
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    background var(--ae-duration-fast) var(--ae-ease-standard);
}

.cred-alt-btn:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-hover);
}

.cred-alt-btn--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.cred-alt-btn__title {
  font-size: 12px;
  font-weight: 600;
}

.cred-alt-btn__sub {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.cred-pw-panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.cred-bootstrap-check {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  cursor: pointer;
}

.cred-create-foot {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  padding-top: 6px;
}

.wizard-stepper {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 14px;
  padding-bottom: 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  overflow-x: auto;
}

.wizard-step-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  white-space: nowrap;
}

.wizard-step-pill:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.wizard-step-pill--active {
  background: var(--ae-accent-primary-soft, rgba(37, 99, 235, 0.16));
  border-color: var(--ae-accent-primary, #3b82f6);
  color: var(--ae-text-primary);
  font-weight: 600;
}

.wizard-step-pill--done {
  border-color: rgba(16, 185, 129, 0.35);
  color: #34d399;
}

.wizard-step-num {
  width: 16px;
  height: 16px;
  border-radius: 50%;
  background: rgba(255, 255, 255, 0.08);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 10px;
}

.wizard-pane {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-height: 210px;
}

.conn-type-grid {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.conn-type-card {
  width: 100%;
  text-align: left;
  padding: 12px 14px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 4px;
  transition: border-color 120ms ease, background-color 120ms ease;
}

.conn-type-card:hover,
.conn-type-card--active {
  border-color: var(--ae-accent-primary, #3b82f6);
  background: var(--ae-accent-primary-soft, rgba(37, 99, 235, 0.08));
}

.conn-type-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 13.5px;
}

.conn-type-desc {
  margin: 0;
  font-size: 12px;
  color: var(--ae-text-secondary);
  line-height: 1.4;
}

.settings-subcard {
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm, 8px);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.conn-methods-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.conn-method-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.conn-method-card--active {
  border-color: var(--ae-accent-primary, #3b82f6);
}

.conn-method-head {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  cursor: pointer;
  font-size: 12.5px;
}

.preferred-conn-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 9px 12px;
  border-radius: var(--ae-radius-sm, 8px);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.wizard-summary {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 9px 12px;
  border-radius: 6px;
  background: rgba(59, 130, 246, 0.08);
  border: 1px solid rgba(59, 130, 246, 0.25);
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.wizard-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 16px;
  padding-top: 12px;
  border-top: 1px solid var(--ae-border-subtle);
}

.install-done-card {
  margin-top: 14px;
  padding: 14px;
  border-radius: 10px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.install-done-card--ok {
  background: rgba(52, 211, 153, 0.08);
  border: 1px solid rgba(52, 211, 153, 0.35);
}

.install-done-card--warn {
  background: rgba(251, 191, 36, 0.08);
  border: 1px solid rgba(251, 191, 36, 0.35);
}

.install-done-head {
  display: flex;
  align-items: center;
  gap: 10px;
}

.install-done-icon {
  width: 28px;
  height: 28px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  font-size: 14px;
  font-weight: 700;
  flex-shrink: 0;
  background: rgba(52, 211, 153, 0.18);
  color: var(--ae-emerald-fg, #34d399);
}

.install-done-card--warn .install-done-icon {
  background: rgba(251, 191, 36, 0.18);
  color: var(--ae-amber-fg, #fbbf24);
}

.install-done-title {
  font-size: 14px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.install-steps-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 5px;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.install-steps-list li {
  display: flex;
  align-items: flex-start;
  gap: 7px;
  line-height: 1.35;
}

.install-step-mark {
  color: var(--ae-emerald-fg, #34d399);
  font-weight: 700;
  flex-shrink: 0;
}

.install-done-card--warn .install-step-mark {
  color: var(--ae-amber-fg, #fbbf24);
}

/* Unified Stations Page Additions */
.host-step-block {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.host-step-block--paths {
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.host-step-label {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.host-step-num {
  width: 18px;
  height: 18px;
  border-radius: 999px;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
  font-size: 10.5px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.station-callout {
  padding: 8px 11px;
  border-radius: var(--ae-radius-sm, 8px);
  font-size: 11.5px;
  line-height: 1.45;
  border: 1px solid var(--ae-border-subtle);
}

.station-callout--cyan {
  background: var(--ae-cyan-bg);
  border-color: var(--ae-cyan-border);
  color: var(--ae-cyan-fg);
}

.station-callout--amber {
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.station-pill--muted {
  background: var(--ae-offline-bg);
  border: 1px solid var(--ae-offline-border);
  color: var(--ae-offline-fg);
}

.station-pill--installing {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.station-pulse-dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: currentColor;
  animation: ae-pulse 1.2s ease-in-out infinite;
}

.unopened-station-hint {
  padding: 7px 10px;
  border-radius: var(--ae-radius-xs, 6px);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
  line-height: 1.4;
  color: var(--ae-text-secondary);
}

.setup-state-card {
  padding: 11px 12px;
  border-radius: var(--ae-radius-sm, 8px);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.setup-state-card--failed {
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
}

.setup-state-card--installing {
  background: var(--ae-cyan-bg);
  border: 1px solid var(--ae-cyan-border);
}

.setup-state-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 12.5px;
}

.setup-state-error {
  font-size: 11.5px;
  color: var(--ae-rose-fg);
  word-break: break-word;
}

.strict-mode-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.strict-switch {
  width: 40px;
  height: 22px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-strong);
  background: var(--ae-bg-sunken);
  padding: 2px;
  display: inline-flex;
  align-items: center;
  cursor: pointer;
  flex-shrink: 0;
  transition: background 150ms ease, border-color 150ms ease;
}

.strict-switch--on {
  background: var(--ae-amber-fg);
  border-color: var(--ae-amber-fg);
}

.strict-switch__thumb {
  width: 16px;
  height: 16px;
  border-radius: 999px;
  background: var(--ae-text-primary);
  transform: translateX(0);
  transition: transform 150ms ease;
}

.strict-switch--on .strict-switch__thumb {
  transform: translateX(18px);
  background: #0b0d11;
}

.audit-toggle-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 12.5px;
  padding: 0;
  cursor: pointer;
}

.audit-toggle-arrow {
  color: var(--ae-text-muted);
  font-size: 11px;
}

.audit-log-panel {
  padding-top: 6px;
  border-top: 1px solid var(--ae-border-subtle);
}

.audit-entries-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 220px;
  overflow-y: auto;
}

.audit-entry {
  padding: 7px 9px;
  border-radius: var(--ae-radius-xs, 6px);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.audit-entry__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.audit-entry__action {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.audit-entry__meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 10.5px;
}

.audit-entry__detail {
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.station-mode-toggle-bar {
  display: flex;
  align-items: center;
  margin-bottom: 12px;
}

.simple-setup-pane {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.simple-question-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px 13px;
  border-radius: var(--ae-radius-sm, 8px);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.simple-q-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 12.5px;
}

.simple-choice-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}

@media (max-width: 560px) {
  .simple-choice-grid {
    grid-template-columns: 1fr;
  }}

.simple-choice-btn {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition: border-color 140ms ease, background 140ms ease;
}

.simple-choice-btn:hover {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-hover);
}

.simple-choice-btn--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.simple-choice-btn__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.simple-choice-btn__title {
  font-size: 12.5px;
  font-weight: 600;
}

.simple-choice-btn__desc {
  font-size: 11px;
  line-height: 1.4;
  color: var(--ae-text-secondary);
}

.manual-cmd-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.manual-cmd-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 9px;
  border-radius: var(--ae-radius-xs, 6px);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.manual-cmd-code {
  flex: 1;
  font-size: 11px;
  overflow-x: auto;
  white-space: nowrap;
  color: var(--ae-text-primary);
}

.local-host-modal {
  max-width: 560px;
  width: min(560px, 94vw);
  max-height: 86vh;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.local-host-modal__head {
  margin-bottom: 0;
}

.local-host-toggle-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 14px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
}

.local-host-toggle-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.host-modal-section {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.host-modal-section__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.host-modal-label {
  font-size: 11.5px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ae-text-muted);
}

.host-modal-segmented {
  width: 100%;
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: 1fr;
}

.host-inline-action-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.host-subpanel {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
}

.host-disclosure {
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.host-disclosure > summary {
  cursor: pointer;
  user-select: none;
  font-weight: 500;
  color: var(--ae-text-secondary);
}

.host-disclosure--section {
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.host-fw-rows {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 8px;
  font-size: 11px;
}

.host-fw-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.host-fw-row > span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.host-endpoint-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.host-endpoint-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 10px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  font-size: 11.5px;
}

.host-endpoint-url {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}</style>

<script setup lang="ts">
import { computed, onActivated, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp, triggerHaptic } from '@/services/androidBridge';
import { resolveSshTargetForDevice } from '@/services/endpointRace';
import {
  bwsNativeStatus,
  isTauriRuntime,
  sshNativeClose,
  sshNativeList,
  sshNativeOpen,
  type NativeSshSessionInfo,
} from '@/services/tauriBridge';
import type {
  AgentRuntime,
  AgentSessionSpec,
  HostProviderKind,
  ManagedInfraSpec,
  ProjectVmRelation,
  ProjectVmTarget,
  VmTerminalSession,
} from '@/types/protocol';
import AeVmTerminalPane from '@/components/AeVmTerminalPane.vue';

const app = useAppStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();

const viewportWidth = ref<number>(typeof window !== 'undefined' ? window.innerWidth : 1280);
const isMobile = computed(() => isAndroidNativeApp() || viewportWidth.value <= 959);

function handleResize() {
  viewportWidth.value = window.innerWidth;
}

const activeProject = computed(() => app.activeProject ?? app.projects[0] ?? null);
const canUseNativeSsh = computed(() => isTauriRuntime());
const isDirectSshMode = computed(
  () => app.syncState === 'offline' || app.isCloudSyncMode
);

const railOpen = ref(!isMobile.value);
const layoutMode = ref<'single' | 'split' | 'grid'>('single');
const scopeMode = ref<'project' | 'all'>('project');

// Mobile 3-level drill-down: 'hosts' (VMs & active shells) -> 'vm' (VM's existing shells / + New Shell) -> 'terminal' (live shell)
const mobileView = ref<'hosts' | 'vm' | 'terminal'>('hosts');
const selectedMobileVmId = ref<string | null>(null);
const mobilePaneRef = ref<InstanceType<typeof AeVmTerminalPane> | null>(null);

const vms = ref<ProjectVmTarget[]>([]);
const nativeTerminals = ref<VmTerminalSession[]>([]);
const terminals = computed<VmTerminalSession[]>(() =>
  isDirectSshMode.value
    ? nativeTerminals.value
    : [...app.vmTerminals, ...nativeTerminals.value]
);
const activeTerminalId = ref<string | null>(null);
const loadingVms = ref(false);
const daemonUnavailable = ref(false);
const spawningHostId = ref<string | null>(null);
const linkingHostId = ref<string | null>(null);

interface InfraLiveProbe {
  online: boolean;
  latencyMs?: number;
  kind?: string;
  url?: string;
}
const infraProbes = ref<Record<string, InfraLiveProbe>>({});

// New VM Shell Picker Modal
const showNewShellModal = ref(false);
const newShellSearch = ref('');

// Right-Click Context Menus for VM Terminal Sessions and VM Cards
const termCtxMenu = ref<{
  x: number;
  y: number;
  terminal: VmTerminalSession;
} | null>(null);
const vmCtxMenu = ref<{
  x: number;
  y: number;
  vm: ProjectVmTarget;
} | null>(null);

function closeContextMenus() {
  termCtxMenu.value = null;
  vmCtxMenu.value = null;
}

function openTermContextMenu(ev: MouseEvent, terminal: VmTerminalSession) {
  vmCtxMenu.value = null;
  const menuW = 220;
  const menuH = 230;
  const x = Math.min(ev.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(ev.clientY, Math.max(8, window.innerHeight - menuH - 8));
  termCtxMenu.value = { x, y, terminal };
}

function openVmContextMenu(ev: MouseEvent, vm: ProjectVmTarget) {
  termCtxMenu.value = null;
  const menuW = 224;
  const menuH = 240;
  const x = Math.min(ev.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(ev.clientY, Math.max(8, window.innerHeight - menuH - 8));
  vmCtxMenu.value = { x, y, vm };
}

async function copyCtxText(label: string, text: string) {
  closeContextMenus();
  try {
    await navigator.clipboard.writeText(text);
    app.addToast('success', `Copied ${label}`, text);
  } catch {
    app.addToast('warning', 'Copy failed', text);
  }
}

function ctxOpenTerm(term: VmTerminalSession) {
  closeContextMenus();
  if (isMobile.value) {
    openExistingMobileShell(term);
  } else {
    openExistingTerminalInWorkspace(term);
  }
}

function ctxNewShellForTerm(term: VmTerminalSession) {
  closeContextMenus();
  const vm = vms.value.find((v) => v.host_id === term.host_id);
  if (vm) {
    if (isMobile.value) {
      void openTerminalForVm(vm);
    } else {
      openVmTerminalInWorkspace(vm);
    }
  } else {
    openSshModal(null);
  }
}

function ctxCloseTerm(term: VmTerminalSession) {
  closeContextMenus();
  void closeTerminal(term.id);
}

// Folder-tree sidebar state (all folders expanded by default)
const collapsedFolderIds = ref<Set<string>>(new Set());

function isFolderExpanded(id: string): boolean {
  return !collapsedFolderIds.value.has(id);
}

function toggleFolder(id: string) {
  const next = new Set(collapsedFolderIds.value);
  if (next.has(id)) {
    next.delete(id);
  } else {
    next.add(id);
  }
  collapsedFolderIds.value = next;
}

function expandFolder(id: string) {
  if (!collapsedFolderIds.value.has(id)) return;
  const next = new Set(collapsedFolderIds.value);
  next.delete(id);
  collapsedFolderIds.value = next;
}

// SSH / Quick Connect Modal
const showSshModal = ref(false);
const sshModalVm = ref<ProjectVmTarget | null>(null);
const sshForm = reactive({
  ssh_target: '',
  label: '',
  password: '',
  private_key_pem: '',
  key_passphrase: '',
  bws_secret_ref: '',
  save_ssh_target: true,
});
const showAdvancedKey = ref(false);
const sshModalError = ref<string | null>(null);
const sshModalBusy = ref(false);

const projectVms = computed(() =>
  vms.value.filter((v) => v.relation !== 'registered_host')
);
const otherHosts = computed(() =>
  vms.value.filter((v) => v.relation === 'registered_host')
);

const filteredProjectVms = computed(() => {
  const q = newShellSearch.value.trim().toLowerCase();
  if (!q) return projectVms.value;
  return projectVms.value.filter(
    (v) =>
      v.name.toLowerCase().includes(q) ||
      v.connect_hint.toLowerCase().includes(q) ||
      providerLabel(v.provider).toLowerCase().includes(q)
  );
});

const filteredOtherHosts = computed(() => {
  const q = newShellSearch.value.trim().toLowerCase();
  if (!q) return otherHosts.value;
  return otherHosts.value.filter(
    (v) =>
      v.name.toLowerCase().includes(q) ||
      v.connect_hint.toLowerCase().includes(q) ||
      providerLabel(v.provider).toLowerCase().includes(q)
  );
});

interface VmFolderAgent {
  entityId: string;
  label: string;
  runtime: string;
  status: 'working' | 'needs_input' | 'idle' | 'error';
  projectId?: string | null;
}

interface VmFolderGroup {
  id: string;
  name: string;
  hint: string;
  provider: HostProviderKind;
  vm: ProjectVmTarget | null;
  shells: VmTerminalSession[];
  agents: VmFolderAgent[];
  online?: boolean;
}

function formatRuntimeName(rt: AgentRuntime): string {
  if (typeof rt === 'string') return rt;
  if (rt && typeof rt === 'object' && 'custom' in rt) return String(rt.custom || 'agent');
  return 'agent';
}

function normalizeAgentStatus(status: AgentSessionSpec['status']): VmFolderAgent['status'] {
  if (status === 'working' || status === 'provisioning' || status === 'waiting_on_subagents') {
    return 'working';
  }
  if (status === 'needs_input') return 'needs_input';
  if (status === 'error' || status === 'degraded') return 'error';
  return 'idle';
}

const LOCAL_HOST_IDS = new Set(['local-default', 'local-workspace', 'local-pc', 'windows-host']);

const vmFolderGroups = computed<VmFolderGroup[]>(() => {
  const groups: VmFolderGroup[] = [];
  const byHostId = new Map<string, VmFolderGroup>();

  function ensureFolder(
    id: string,
    name: string,
    hint: string,
    provider: HostProviderKind,
    vm: ProjectVmTarget | null
  ): VmFolderGroup {
    const existing = byHostId.get(id);
    if (existing) return existing;
    const probe = infraProbes.value[id];
    const group: VmFolderGroup = {
      id,
      name,
      hint,
      provider,
      vm,
      shells: [],
      agents: [],
      online: probe?.online,
    };
    groups.push(group);
    byHostId.set(id, group);
    return group;
  }

  // 1. Seed folders for all VMs attached/linked to the active project (even when empty)
  for (const vm of projectVms.value) {
    ensureFolder(vm.host_id, vm.name, vm.connect_hint, vm.provider, vm);
  }

  // Also ensure any linked managed infra binding on activeProject appears even before daemon VM list hydrates
  const proj = activeProject.value;
  if (proj) {
    const boundIds = new Set<string>([
      ...(proj.default_infra_id ? [proj.default_infra_id] : []),
      ...(proj.infra_bindings ?? []).map((b) => b.infra_id),
    ]);
    for (const infId of boundIds) {
      if (!infId || infId === 'local-pc' || byHostId.has(infId)) continue;
      const inf = app.managedInfras.find((m) => m.id === infId);
      const matchedVm = vms.value.find((v) => v.host_id === infId) ?? null;
      if (inf || matchedVm) {
        ensureFolder(
          infId,
          matchedVm?.name ?? inf?.name ?? infId,
          matchedVm?.connect_hint ?? inf?.endpoint ?? infId,
          matchedVm?.provider ?? 'ssh',
          matchedVm
        );
      }
    }
  }

  // 2. Place visible SSH terminals into their VM folder (creating folders for ad-hoc / other hosts)
  for (const term of visibleTabs.value) {
    const matchedVm = vms.value.find((v) => v.host_id === term.host_id) ?? null;
    const group = ensureFolder(
      term.host_id,
      matchedVm?.name ?? term.host_name ?? term.label,
      matchedVm?.connect_hint ?? term.target_summary,
      matchedVm?.provider ?? term.provider,
      matchedVm
    );
    group.shells.push(term);
  }

  // 3. Place agentic sessions into their matching VM folder
  const pid = activeProject.value?.id ?? null;
  for (const a of app.agents) {
    if (scopeMode.value === 'project' && pid && a.project_id !== pid) continue;
    const ct = app.clawtreeSessions.find((c) => c.entity_id === a.entity_id);
    const label = a.name?.trim() || ct?.nickname || a.clawtree_session || a.entity_id;
    const rawTarget =
      (a.infra_id && a.infra_id !== 'local-pc' ? a.infra_id : null) ??
      (a.host_id && !LOCAL_HOST_IDS.has(a.host_id) ? a.host_id : null);

    let group: VmFolderGroup | undefined;
    if (rawTarget) {
      group = byHostId.get(rawTarget);
      if (!group) {
        const matchedVm =
          vms.value.find(
            (v) => v.host_id === rawTarget || v.name.toLowerCase() === rawTarget.toLowerCase()
          ) ?? null;
        if (matchedVm && byHostId.has(matchedVm.host_id)) {
          group = byHostId.get(matchedVm.host_id);
        } else {
          const inf = app.managedInfras.find((m) => m.id === rawTarget);
          const host = app.hosts.find((h) => h.id === rawTarget);
          group = ensureFolder(
            matchedVm?.host_id ?? rawTarget,
            matchedVm?.name ?? inf?.name ?? host?.name ?? rawTarget,
            matchedVm?.connect_hint ?? inf?.endpoint ?? host?.lockai_endpoint ?? rawTarget,
            matchedVm?.provider ?? host?.provider ?? 'ssh',
            matchedVm
          );
        }
      }
    } else {
      // Local session -> match local-workspace folder if present, else create a Local folder
      const localVm =
        vms.value.find((v) => v.host_id === 'local-workspace' || v.relation === 'local_workspace') ??
        null;
      const localId = localVm?.host_id ?? 'local-workspace';
      group = ensureFolder(
        localId,
        localVm?.name ?? 'Local',
        localVm?.connect_hint ?? 'Local workspace',
        localVm?.provider ?? 'local',
        localVm
      );
    }

    group?.agents.push({
      entityId: a.entity_id,
      label,
      runtime: formatRuntimeName(a.runtime),
      status: normalizeAgentStatus(a.status),
      projectId: a.project_id,
    });
  }

  return groups;
});

function openAgentSessionInWork(agent: VmFolderAgent) {
  void router.push({
    path: '/',
    query: {
      agent: agent.entityId,
      ...(agent.projectId ? { project: agent.projectId } : {}),
    },
  });
}

function openNewAgentSessionForVm(folder: VmFolderGroup) {
  void router.push({
    path: '/',
    query: {
      newSessionHost: folder.id,
      ...(activeProject.value?.id ? { project: activeProject.value.id } : {}),
    },
  });
}

function openNewAgentSessionForHost(hostId: string) {
  void router.push({
    path: '/',
    query: {
      newSessionHost: hostId,
      ...(activeProject.value?.id ? { project: activeProject.value.id } : {}),
    },
  });
}

function openVmTerminalInWorkspace(vm: ProjectVmTarget) {
  if (!vm.can_connect) {
    openSshModal(vm);
    return;
  }
  app.requestOpenVmTerminal(vm.host_id);
  void router.push({
    path: '/',
    query: {
      ...(activeProject.value?.id ? { project: activeProject.value.id } : {}),
    },
  });
}

function openExistingTerminalInWorkspace(term: VmTerminalSession) {
  void router.push({
    path: '/',
    query: {
      terminal: term.id,
      ...(activeProject.value?.id ? { project: activeProject.value.id } : {}),
    },
  });
}

function agentsForHost(hostId: string): VmFolderAgent[] {
  return vmFolderGroups.value.find((g) => g.id === hostId)?.agents ?? [];
}

async function setDefaultVmForProject(vm: ProjectVmTarget) {
  const proj = activeProject.value;
  if (!proj || linkingHostId.value) return;
  const matchedInfra = app.managedInfras.find((m) => m.id === vm.host_id);
  if (!matchedInfra) return;
  linkingHostId.value = vm.host_id;
  try {
    const existingBindings = proj.infra_bindings ?? [];
    const alreadyBound = existingBindings.some((b) => b.infra_id === matchedInfra.id);
    const nextBindings = alreadyBound
      ? existingBindings
      : [
          ...existingBindings,
          {
            infra_id: matchedInfra.id,
            label: matchedInfra.name,
            workspace_path: null,
            allocation_mode: matchedInfra.allocation_mode ?? null,
            tags: [],
          },
        ];
    await app.updateProjectInfras(proj.id, {
      default_infra_id: matchedInfra.id,
      infra_bindings: nextBindings,
    });
    app.addToast('success', `Default VM updated`, `${vm.name} is now the default for ${proj.name}`);
    await refreshData();
  } catch (err) {
    app.addToast('danger', 'Could not update default VM', err instanceof Error ? err.message : String(err));
  } finally {
    linkingHostId.value = null;
  }
}

function openNewShellModal() {
  newShellSearch.value = '';
  showNewShellModal.value = true;
}

async function pickVmForNewShell(vm: ProjectVmTarget) {
  showNewShellModal.value = false;
  if (!isMobile.value) {
    openVmTerminalInWorkspace(vm);
    return;
  }
  expandFolder(vm.host_id);
  await openTerminalForVm(vm);
}

function pickCustomSshFromModal() {
  showNewShellModal.value = false;
  openSshModal(null);
}

const projectTerminals = computed<VmTerminalSession[]>(() => {
  const pid = activeProject.value?.id;
  if (!pid) return terminals.value;
  return terminals.value.filter((t) => t.project_id === pid);
});

const selectedMobileVm = computed<ProjectVmTarget | null>(
  () => vms.value.find((v) => v.host_id === selectedMobileVmId.value) ?? null
);

function terminalsForHost(hostId: string): VmTerminalSession[] {
  return projectTerminals.value.filter((t) => t.host_id === hostId);
}

const selectedMobileVmTerminals = computed<VmTerminalSession[]>(() => {
  if (!selectedMobileVmId.value) return [];
  return terminalsForHost(selectedMobileVmId.value);
});

const activeMobileTerminal = computed<VmTerminalSession | null>(
  () =>
    visibleTabs.value.find((t) => t.id === activeTerminalId.value) ??
    terminals.value.find((t) => t.id === activeTerminalId.value) ??
    null
);

const activeTerminalVm = computed<ProjectVmTarget | null>(() => {
  const term = activeMobileTerminal.value;
  if (!term) return null;
  return vms.value.find((v) => v.host_id === term.host_id) ?? null;
});

function openMobileVmDetail(vm: ProjectVmTarget) {
  selectedMobileVmId.value = vm.host_id;
  const existing = terminalsForHost(vm.host_id);
  if (existing.length === 0) {
    // 1-tap direct shell launch when a VM has no open shells yet
    triggerHaptic('click');
    void openTerminalForVm(vm);
    return;
  }
  mobileView.value = 'vm';
  triggerHaptic('tick');
}

function openExistingMobileShell(shell: VmTerminalSession) {
  activeTerminalId.value = shell.id;
  const matchedVm = vms.value.find((v) => v.host_id === shell.host_id);
  if (matchedVm) {
    selectedMobileVmId.value = matchedVm.host_id;
  }
  mobileView.value = 'terminal';
  triggerHaptic('tick');
}

function exitMobileTerminal() {
  triggerHaptic('tick');
  if (activeTerminalVm.value) {
    selectedMobileVmId.value = activeTerminalVm.value.host_id;
    mobileView.value = 'vm';
  } else {
    mobileView.value = 'hosts';
  }
}

const visibleTabs = computed(() => {
  if (scopeMode.value === 'all' || !activeProject.value) return terminals.value;
  const pid = activeProject.value.id;
  return terminals.value.filter((t) => !t.project_id || t.project_id === pid);
});

const displayedTerminals = computed<VmTerminalSession[]>(() => {
  const list = visibleTabs.value;
  if (list.length === 0) return [];
  const activeIdx = Math.max(
    0,
    list.findIndex((t) => t.id === activeTerminalId.value)
  );
  if (isMobile.value || layoutMode.value === 'single') {
    return [list[activeIdx]];
  }
  const maxPanes = layoutMode.value === 'split' ? 2 : 4;
  if (list.length <= maxPanes) return list;
  // Ensure the active terminal is always included in the visible split/grid slice.
  const start = Math.min(activeIdx, list.length - maxPanes);
  return list.slice(start, start + maxPanes);
});

function providerLabel(p: HostProviderKind): string {
  switch (p) {
    case 'proxmox':
      return 'Proxmox';
    case 'digital_ocean':
      return 'DigitalOcean';
    case 'cloud_vm':
      return 'Cloud VM';
    case 'docker':
      return 'Docker';
    case 'ssh':
      return 'SSH';
    default:
      return 'Local';
  }
}

function relationLabel(r: ProjectVmRelation): string {
  switch (r) {
    case 'default_host':
      return 'Default VM';
    case 'linked_resource':
      return 'Linked';
    case 'active_agent':
      return 'Agent VM';
    case 'local_workspace':
      return 'Workspace';
    default:
      return 'Fleet';
  }
}

function toVmTerminalSession(s: NativeSshSessionInfo): VmTerminalSession {
  return {
    id: s.id,
    label: s.label,
    project_id: s.project_id ?? null,
    host_id: s.host_id ?? s.id,
    host_name: s.label,
    provider: 'ssh',
    transport: 'ssh',
    target_summary: s.target_summary,
    status: s.status === 'exited' ? 'exited' : 'running',
    cols: 80,
    rows: 24,
    created_at: s.created_at,
  };
}

function inferHostFromUrl(rawUrl?: string | null): string | null {
  if (!rawUrl) return null;
  try {
    return new URL(rawUrl).hostname || null;
  } catch {
    return null;
  }
}

function resolveBwsRefForVm(vm: ProjectVmTarget | null, sshTarget?: string | null): string | null {
  const infra = vm ? app.managedInfras.find((m) => m.id === vm.host_id) : null;
  const secrets = app.projectSecrets ?? [];
  const secretId = infra?.metadata?.ssh_secret_id;
  if (secretId) {
    const byId = secrets.find((s) => s.id === secretId);
    if (byId?.external_ref?.trim().startsWith('bws://')) {
      return byId.external_ref.trim();
    }
  }
  const targetClean = (sshTarget ?? vm?.ssh_target ?? '').trim().toLowerCase();
  if (targetClean) {
    const byHint = secrets.find(
      (s) =>
        s.kind === 'ssh_key' &&
        s.external_ref?.trim().startsWith('bws://') &&
        s.ssh_host_hint?.trim().toLowerCase() === targetClean
    );
    if (byHint?.external_ref) return byHint.external_ref.trim();
  }
  const bwsSshKeys = secrets.filter(
    (s) => s.kind === 'ssh_key' && s.external_ref?.trim().startsWith('bws://')
  );
  if (bwsSshKeys.length === 1 && bwsSshKeys[0].external_ref) {
    return bwsSshKeys[0].external_ref.trim();
  }
  return null;
}

function buildDirectInfraVmTargets(
  infras: ManagedInfraSpec[],
  liveTerminals: VmTerminalSession[]
): ProjectVmTarget[] {
  const proj = activeProject.value;
  const pid = proj?.id ?? null;
  const scopedTerminals = pid
    ? liveTerminals.filter((t) => t.project_id === pid)
    : liveTerminals;

  return infras
    .filter((infra) => {
      // On Android, hide Local PC (Hosted Infra) unless it is actually reachable remotely over Tailscale/LAN
      if (isAndroidNativeApp() && (infra.mode === 'local_hosted' || infra.id === 'local-pc')) {
        const probe = infraProbes.value[infra.id] ?? app.infraLiveEndpoints[infra.id];
        return Boolean(probe?.online);
      }
      return true;
    })
    .map((infra) => {
    const isDefault = proj?.default_infra_id === infra.id;
    const isBound = Boolean(proj?.infra_bindings?.some((b) => b.infra_id === infra.id));
    const isLinkedRes = Boolean(
      proj?.resources?.some(
        (r) =>
          r.kind === 'lock_ai_host' &&
          (r.target === infra.id || r.target.toLowerCase() === infra.name.toLowerCase())
      )
    );
    const relation: ProjectVmRelation = isDefault
      ? 'default_host'
      : isBound || isLinkedRes
        ? 'linked_resource'
        : 'registered_host';

    const probe = infraProbes.value[infra.id] ?? app.infraLiveEndpoints[infra.id];
    const preferTs = isAndroidNativeApp();
    const sshTarget = resolveSshTargetForDevice(
      infra,
      probe?.online ? probe.url : undefined,
      preferTs
    );
    const bwsRef = resolveBwsRefForVm(
      {
        host_id: infra.id,
        name: infra.name,
        provider: 'ssh',
        relation,
        transport: 'ssh',
        connect_hint: sshTarget || infra.endpoint,
        ssh_target: sshTarget,
        sandbox_ids: [],
        agent_count: 0,
        active_terminals: 0,
        can_connect: Boolean(sshTarget),
      },
      sshTarget
    );

    const activeCount = scopedTerminals.filter((t) => t.host_id === infra.id).length;
    const statusSuffix = probe
      ? probe.online
        ? ` · Online (${probe.kind?.toUpperCase() ?? 'LAN'} ${probe.latencyMs ?? 0}ms)`
        : ' · Unreachable'
      : '';
    const connectHint = `${sshTarget || infra.endpoint}${statusSuffix}`;

    return {
      host_id: infra.id,
      name: infra.name,
      provider: 'ssh',
      relation,
      transport: 'ssh',
      connect_hint: connectHint,
      ssh_target: sshTarget,
      lockai_endpoint: (probe?.online ? probe.url : null) || infra.endpoint,
      default_driver: infra.drivers?.[0] ?? null,
      sandbox_ids: [],
      agent_count: 0,
      active_terminals: activeCount,
      can_connect: Boolean(sshTarget && canUseNativeSsh.value),
      config_hint: bwsRef ? `Bitwarden SSH key linked` : null,
    };
  });
}

const projectVmCache = new Map<string, ProjectVmTarget[]>();

async function probeSyncedInfras(forceProbe = false) {
  const infras = app.managedInfras ?? [];
  if (infras.length === 0) return;
  const entries = await Promise.all(
    infras.map(async (infra) => {
      const live = await app.resolveLiveEndpointForInfra(infra, forceProbe);
      return [
        infra.id,
        {
          online: Boolean(live?.online),
          latencyMs: live?.latencyMs,
          kind: live?.kind,
          url: live?.online ? live.url : undefined,
        } as InfraLiveProbe,
      ] as const;
    })
  );
  const next: Record<string, InfraLiveProbe> = {};
  for (const [id, probe] of entries) {
    next[id] = probe;
  }
  infraProbes.value = next;
}

async function refreshData(forceProbe = false) {
  const pid = activeProject.value?.id;

  if (isDirectSshMode.value) {
    daemonUnavailable.value = false;
    // Instant 0ms UI update from cached probes + current in-memory terminals
    vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], terminals.value);

    // Sync any live on-device native SSH sessions without blocking project switching
    if (canUseNativeSsh.value) {
      const nativeSessions = (await sshNativeList()).map(toVmTerminalSession);
      nativeTerminals.value = nativeSessions;
      vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], nativeSessions);
      const pool = visibleTabs.value;
      if (pool.length > 0 && !pool.some((t) => t.id === activeTerminalId.value)) {
        activeTerminalId.value = pool[pool.length - 1].id;
      } else if (pool.length === 0) {
        activeTerminalId.value = null;
      }
    }

    // Only probe over network if forced (manual ↻) or if any infra has no cached probe yet
    const needsProbe =
      forceProbe ||
      (app.managedInfras ?? []).some((m) => !app.infraLiveEndpoints[m.id]);
    if (needsProbe) {
      loadingVms.value = true;
      try {
        await probeSyncedInfras(forceProbe);
        vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], terminals.value);
      } finally {
        loadingVms.value = false;
      }
    }
    return;
  }

  // Daemon mode: show cached project VMs immediately while refreshing quietly in background
  if (pid && projectVmCache.has(pid)) {
    vms.value = projectVmCache.get(pid)!;
  }
  loadingVms.value = true;
  daemonUnavailable.value = false;
  try {
    const nativeSessions = canUseNativeSsh.value
      ? (await sshNativeList()).map(toVmTerminalSession)
      : [];
    nativeTerminals.value = nativeSessions;
    const [vmList] = await Promise.all([
      pid && !pid.startsWith('offline_') ? app.listProjectVms(pid) : Promise.resolve([]),
      app.listVmTerminals(null),
    ]);
    if (pid) projectVmCache.set(pid, vmList);
    if (activeProject.value?.id === pid) {
      vms.value = vmList;
    }
    const pool = visibleTabs.value;
    if (pool.length > 0 && !pool.some((t) => t.id === activeTerminalId.value)) {
      activeTerminalId.value = pool[pool.length - 1].id;
    } else if (pool.length === 0) {
      activeTerminalId.value = null;
    }
  } catch (err) {
    if (canUseNativeSsh.value) {
      const nativeSessions = (await sshNativeList()).map(toVmTerminalSession);
      nativeTerminals.value = nativeSessions;
      vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], nativeSessions);
      void probeSyncedInfras(false).then(() => {
        vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], terminals.value);
      });
    } else {
      daemonUnavailable.value = true;
      app.addToast('danger', 'Failed to load VMs', err instanceof Error ? err.message : String(err));
    }
  } finally {
    loadingVms.value = false;
  }
}

async function openTerminalForVm(vm: ProjectVmTarget, sandboxId?: string) {
  // Direct native SSH path (Android / Serverless mode when daemon is not attached)
  if (isDirectSshMode.value && canUseNativeSsh.value) {
    const sshTarget = vm.ssh_target?.trim();
    if (!sshTarget) {
      openSshModal(vm);
      return;
    }
    const bwsRef = resolveBwsRefForVm(vm, sshTarget);
    if (!bwsRef) {
      openSshModal(vm);
      return;
    }
    // Check if Bitwarden SM is configured on this device before attempting 1-tap connect
    const bwsStat = await bwsNativeStatus();
    if (!bwsStat?.has_bws_token && !bwsStat?.connected) {
      openSshModal(
        vm,
        'Link Bitwarden Secrets Manager in Settings → Integrations for 1-tap SSH key login, or enter your SSH password below.'
      );
      return;
    }

    spawningHostId.value = vm.host_id;
    try {
      const existingCount = terminals.value.filter((t) => t.host_id === vm.host_id).length;
      const label = existingCount > 0 ? `${vm.name} #${existingCount + 1}` : vm.name;
      const opened = await sshNativeOpen({
        ssh_target: sshTarget,
        bws_secret_ref: bwsRef,
        label,
        host_id: vm.host_id,
        project_id: activeProject.value?.id ?? null,
      });
      const session = toVmTerminalSession(opened);
      nativeTerminals.value = [...nativeTerminals.value, session];
      activeTerminalId.value = session.id;
      vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], terminals.value);
      if (isMobile.value) {
        railOpen.value = false;
        selectedMobileVmId.value = vm.host_id;
        mobileView.value = 'terminal';
        triggerHaptic('tick');
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      openSshModal(vm, msg);
    } finally {
      spawningHostId.value = null;
    }
    return;
  }

  if (!vm.can_connect) {
    openSshModal(vm);
    return;
  }
  spawningHostId.value = vm.host_id;
  try {
    const existingCount = terminals.value.filter((t) => t.host_id === vm.host_id).length;
    const baseLabel = sandboxId ? `${vm.name} · ${sandboxId}` : vm.name;
    const label = existingCount > 0 ? `${baseLabel} #${existingCount + 1}` : baseLabel;

    const created = await app.createVmTerminal({
      project_id: activeProject.value?.id ?? null,
      host_id: vm.host_id,
      sandbox_id: sandboxId ?? null,
      label,
      ssh_target: vm.ssh_target ?? null,
    });
    activeTerminalId.value = created.id;
    if (isMobile.value) {
      railOpen.value = false;
      selectedMobileVmId.value = vm.host_id;
      mobileView.value = 'terminal';
      triggerHaptic('tick');
    }
    // Refresh VM active_terminals counts quietly
    if (activeProject.value?.id) {
      vms.value = await app.listProjectVms(activeProject.value.id).catch(() => vms.value);
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (msg.toLowerCase().includes('ssh_target')) {
      openSshModal(vm, msg);
    } else {
      app.addToast('danger', `Could not open terminal on ${vm.name}`, msg);
    }
  } finally {
    spawningHostId.value = null;
  }
}

async function openDefaultOrNextTerminal() {
  const activeTerm = visibleTabs.value.find((t) => t.id === activeTerminalId.value);
  if (activeTerm) {
    const matchingVm = vms.value.find((v) => v.host_id === activeTerm.host_id);
    if (matchingVm) {
      await openTerminalForVm(matchingVm);
      return;
    }
  }
  const firstConnectable = projectVms.value.find((v) => v.can_connect) ?? vms.value[0];
  if (firstConnectable) {
    await openTerminalForVm(firstConnectable);
  } else {
    openSshModal(null);
  }
}

async function closeTerminal(id: string) {
  const closingTerm = terminals.value.find((t) => t.id === id) ?? null;
  try {
    if (id.startsWith('native-ssh-')) {
      await sshNativeClose(id);
      nativeTerminals.value = nativeTerminals.value.filter((t) => t.id !== id);
    } else {
      await app.closeVmTerminal(id);
    }
  } catch {
    if (id.startsWith('native-ssh-')) {
      nativeTerminals.value = nativeTerminals.value.filter((t) => t.id !== id);
    } else {
      app.removeVmTerminalLocal(id);
    }
  }
  if (activeTerminalId.value === id) {
    const sameHostRemaining = closingTerm
      ? terminals.value.filter((t) => t.host_id === closingTerm.host_id)
      : [];
    const remaining = visibleTabs.value;
    if (isMobile.value && mobileView.value === 'terminal') {
      if (sameHostRemaining.length > 0) {
        activeTerminalId.value = sameHostRemaining[sameHostRemaining.length - 1].id;
      } else {
        activeTerminalId.value = remaining.length > 0 ? remaining[remaining.length - 1].id : null;
        if (selectedMobileVm.value) {
          mobileView.value = 'vm';
        } else {
          mobileView.value = 'hosts';
        }
      }
    } else {
      activeTerminalId.value = remaining.length > 0 ? remaining[remaining.length - 1].id : null;
    }
  }
  if (isDirectSshMode.value) {
    vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], terminals.value);
  } else if (activeProject.value?.id) {
    vms.value = await app.listProjectVms(activeProject.value.id).catch(() => vms.value);
  }
}

function handleTerminalStatus(id: string, status: 'running' | 'exited') {
  if (id.startsWith('native-ssh-')) {
    nativeTerminals.value = nativeTerminals.value.map((t) =>
      t.id === id ? { ...t, status } : t
    );
    return;
  }
  const existing = app.vmTerminals.find((t) => t.id === id);
  if (existing && existing.status !== status) {
    app.upsertVmTerminalLocal({ ...existing, status });
  }
}

function openSshModal(vm: ProjectVmTarget | null, errMsg?: string) {
  sshModalVm.value = vm;
  sshForm.ssh_target = vm?.ssh_target ?? '';
  sshForm.label = vm ? vm.name : '';
  sshForm.password = '';
  sshForm.private_key_pem = '';
  sshForm.key_passphrase = '';
  sshForm.bws_secret_ref = resolveBwsRefForVm(vm, vm?.ssh_target) ?? '';
  sshForm.save_ssh_target = Boolean(vm && vm.host_id !== 'local-workspace');
  showAdvancedKey.value = false;
  sshModalError.value = errMsg ?? null;
  showSshModal.value = true;
}

async function submitSshConnect() {
  const target = sshForm.ssh_target.trim();
  if (!target) {
    sshModalError.value = 'Enter an SSH target such as root@10.20.0.50';
    return;
  }
  sshModalBusy.value = true;
  sshModalError.value = null;
  try {
    if (isDirectSshMode.value && canUseNativeSsh.value) {
      const opened = await sshNativeOpen({
        ssh_target: target,
        bws_secret_ref: sshForm.bws_secret_ref.trim() || null,
        private_key_pem: sshForm.private_key_pem.trim() || null,
        key_passphrase: sshForm.key_passphrase || null,
        password: sshForm.password || null,
        label: sshForm.label.trim() || sshModalVm.value?.name || target,
        host_id: sshModalVm.value?.host_id ?? null,
        project_id: activeProject.value?.id ?? null,
      });
      const session = toVmTerminalSession(opened);
      nativeTerminals.value = [...nativeTerminals.value, session];
      activeTerminalId.value = session.id;
      showSshModal.value = false;
      sshForm.password = '';
      sshForm.private_key_pem = '';
      sshForm.key_passphrase = '';
      vms.value = buildDirectInfraVmTargets(app.managedInfras ?? [], terminals.value);
      if (isMobile.value) {
        railOpen.value = false;
        if (sshModalVm.value) {
          selectedMobileVmId.value = sshModalVm.value.host_id;
        }
        mobileView.value = 'terminal';
        triggerHaptic('tick');
      } else {
        openExistingTerminalInWorkspace(session);
      }
      return;
    }

    const created = await app.createVmTerminal({
      project_id: activeProject.value?.id ?? null,
      host_id: sshModalVm.value?.host_id ?? null,
      label: sshForm.label.trim() || sshModalVm.value?.name || target,
      ssh_target: target,
      save_ssh_target: Boolean(sshModalVm.value && sshForm.save_ssh_target),
    });
    activeTerminalId.value = created.id;
    showSshModal.value = false;
    if (isMobile.value) {
      railOpen.value = false;
      if (sshModalVm.value) {
        selectedMobileVmId.value = sshModalVm.value.host_id;
      }
      mobileView.value = 'terminal';
      triggerHaptic('tick');
    } else {
      openExistingTerminalInWorkspace(created);
    }
    if (activeProject.value?.id) {
      vms.value = await app.listProjectVms(activeProject.value.id).catch(() => vms.value);
    }
  } catch (err) {
    sshModalError.value = err instanceof Error ? err.message : String(err);
  } finally {
    sshModalBusy.value = false;
  }
}

async function linkVmToProject(vm: ProjectVmTarget) {
  const proj = activeProject.value;
  if (!proj || linkingHostId.value) return;
  linkingHostId.value = vm.host_id;
  try {
    const matchedInfra = app.managedInfras.find((m) => m.id === vm.host_id);
    if (matchedInfra && !isDirectSshMode.value) {
      const existingBindings = proj.infra_bindings ?? [];
      const alreadyBound = existingBindings.some((b) => b.infra_id === matchedInfra.id);
      const nextBindings = alreadyBound
        ? existingBindings
        : [
            ...existingBindings,
            {
              infra_id: matchedInfra.id,
              label: matchedInfra.name,
              workspace_path: null,
              allocation_mode: matchedInfra.allocation_mode ?? null,
              tags: [],
            },
          ];
      await app.updateProjectInfras(proj.id, {
        default_infra_id: proj.default_infra_id ?? null,
        infra_bindings: nextBindings,
      });
    } else {
      await app.linkProjectResource(proj.id, {
        kind: 'lock_ai_host',
        label: vm.name,
        target: vm.host_id,
      });
      app.addToast('success', `Linked ${vm.name}`, `Attached to ${proj.name}`);
    }
    await refreshData();
  } catch (err) {
    app.addToast('danger', 'Could not link VM', err instanceof Error ? err.message : String(err));
  } finally {
    linkingHostId.value = null;
  }
}

async function unlinkVmFromProject(vm: ProjectVmTarget) {
  const proj = activeProject.value;
  if (!proj || linkingHostId.value) return;
  linkingHostId.value = vm.host_id;
  try {
    const matchedInfra = app.managedInfras.find((m) => m.id === vm.host_id);
    if (matchedInfra) {
      const nextBindings = (proj.infra_bindings ?? []).filter((b) => b.infra_id !== matchedInfra.id);
      const nextDefault =
        proj.default_infra_id === matchedInfra.id ? nextBindings[0]?.infra_id ?? null : proj.default_infra_id ?? null;
      await app.updateProjectInfras(proj.id, {
        default_infra_id: nextDefault,
        infra_bindings: nextBindings,
      });
    }
    // Also remove any matching lock_ai_host project resource
    const matchingResources = (proj.resources ?? []).filter(
      (r) =>
        r.kind === 'lock_ai_host' &&
        (r.target === vm.host_id ||
          r.target.toLowerCase() === vm.name.toLowerCase() ||
          (matchedInfra && r.target.toLowerCase() === matchedInfra.name.toLowerCase()))
    );
    for (const res of matchingResources) {
      await app.unlinkProjectResource(proj.id, res.id);
    }
    if (!matchedInfra) {
      app.addToast('info', `Unlinked ${vm.name}`, `Removed from ${proj.name}`);
    }
    await refreshData();
  } catch (err) {
    app.addToast('danger', 'Could not unlink VM', err instanceof Error ? err.message : String(err));
  } finally {
    linkingHostId.value = null;
  }
}

async function handleQueryAutoOpen() {
  const hostQuery = typeof route.query.host === 'string' ? route.query.host.trim() : '';
  const shouldOpen = route.query.open === '1' || route.query.open === 'true';
  if (!hostQuery || !shouldOpen) return;

  // Clear query flags so reload/tab switches don't re-spawn duplicates
  await router.replace({ path: '/terminals', query: {} });
  const targetVm = vms.value.find((v) => v.host_id === hostQuery);
  if (targetVm) {
    await openTerminalForVm(targetVm);
  } else {
    const host = app.hosts.find((h) => h.id === hostQuery);
    if (host) {
      try {
        const created = await app.createVmTerminal({
          project_id: activeProject.value?.id ?? null,
          host_id: host.id,
          label: host.name,
        });
        activeTerminalId.value = created.id;
      } catch (err) {
        app.addToast('danger', `Could not open terminal on ${host.name}`, String(err));
      }
    }
  }
}

watch(
  () => activeProject.value?.id,
  (newId, oldId) => {
    if (isMobile.value && oldId && newId !== oldId) {
      mobileView.value = 'hosts';
      selectedMobileVmId.value = null;
    }
  }
);

watch(
  () => [activeProject.value?.id, app.managedInfras.length, app.syncState],
  () => {
    void refreshData();
  },
  { immediate: true }
);

function handleTerminalsKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape') {
    if (termCtxMenu.value || vmCtxMenu.value) {
      ev.preventDefault();
      closeContextMenus();
    } else if (showSshModal.value) {
      showSshModal.value = false;
    } else if (showNewShellModal.value) {
      showNewShellModal.value = false;
    }
  }
}

function handleTerminalsAndroidBack(ev: Event) {
  if (showSshModal.value) {
    showSshModal.value = false;
    ev.preventDefault();
    return;
  }
  if (showNewShellModal.value) {
    showNewShellModal.value = false;
    ev.preventDefault();
    return;
  }
  if (!isMobile.value) return;
  if (mobileView.value === 'terminal') {
    exitMobileTerminal();
    ev.preventDefault();
  } else if (mobileView.value === 'vm') {
    mobileView.value = 'hosts';
    selectedMobileVmId.value = null;
    ev.preventDefault();
  }
}

onActivated(() => {
  void refreshData(false);
});

onMounted(async () => {
  window.addEventListener('resize', handleResize);
  window.addEventListener('keydown', handleTerminalsKeydown);
  window.addEventListener('ae-android-back-step', handleTerminalsAndroidBack);
  await refreshData();
  await handleQueryAutoOpen();
});

onUnmounted(() => {
  window.removeEventListener('resize', handleResize);
  window.removeEventListener('keydown', handleTerminalsKeydown);
  window.removeEventListener('ae-android-back-step', handleTerminalsAndroidBack);
});
</script>

<template>
  <div class="terminals-shell" :class="{ 'terminals-shell--mobile': isMobile }">
    <!-- ======================================================================
         MOBILE NATIVE DRILL-DOWN: VMs -> VM's Existing Shells / + New -> Live Shell
         ====================================================================== -->
    <div v-if="isMobile" class="m-term-flow">
      <!-- LEVEL 1: VMs & Active Shells -->
      <div v-if="mobileView === 'hosts' || (mobileView === 'vm' && !selectedMobileVm) || (mobileView === 'terminal' && !activeMobileTerminal)" class="m-term-page">
        <header class="m-term-hdr">
          <div class="m-term-hdr__left">
            <h2 class="m-term-hdr__title">Terminals</h2>
          </div>
          <div class="m-term-hdr__right">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="openSshModal(null)"
            >
              + SSH
            </button>
            <button
              type="button"
              class="m-term-icon-btn"
              aria-label="Refresh VMs & shells"
              :disabled="loadingVms"
              @click="refreshData(true)"
            >
              {{ loadingVms ? '…' : '↻' }}
            </button>
          </div>
        </header>

        <div class="m-term-scroll">
          <div v-if="daemonUnavailable" class="m-term-offline-banner">
            <span>Host daemon offline — reconnect or use + SSH for direct native SSH.</span>
          </div>
          <!-- Active shells scoped strictly to the active project -->
          <section v-if="projectTerminals.length > 0" class="m-term-section">
            <h3 class="m-term-section__title">
              {{ activeProject?.name ? `${activeProject.name} Shells` : 'Active Shells' }} ({{ projectTerminals.length }})
            </h3>
            <div class="m-term-list">
              <div
                v-for="shell in projectTerminals"
                :key="shell.id"
                class="m-term-row m-term-row--split"
                @click="openExistingMobileShell(shell)"
                @contextmenu.prevent="openTermContextMenu($event, shell)"
              >
                <div class="m-term-row__body">
                  <div class="m-term-row__top">
                    <span
                      class="m-term-status-dot"
                      :class="shell.status === 'running' ? 'm-term-status-dot--live' : 'm-term-status-dot--off'"
                    />
                    <span class="m-term-row__name">{{ shell.label }}</span>
                    <span class="ae-pill ae-pill--neutral vm-pill">{{ shell.status === 'running' ? 'Live' : 'Exited' }}</span>
                  </div>
                  <div class="m-term-row__hint mono">{{ shell.target_summary }}</div>
                </div>
                <div class="m-term-row__actions">
                  <button
                    type="button"
                    class="m-term-row__close"
                    aria-label="Close shell"
                    @click.stop="closeTerminal(shell.id)"
                  >
                    ×
                  </button>
                  <span class="m-term-row__chev">›</span>
                </div>
              </div>
            </div>
          </section>

          <!-- VMs attached to current project -->
          <section class="m-term-section">
            <h3 class="m-term-section__title">
              {{ activeProject?.name ? `${activeProject.name} VMs` : 'Project VMs' }}
            </h3>
            <div v-if="projectVms.length > 0" class="m-term-list">
              <button
                v-for="vm in projectVms"
                :key="vm.host_id"
                type="button"
                class="m-term-row"
                @click="openMobileVmDetail(vm)"
              >
                <div class="m-term-row__body">
                  <div class="m-term-row__top">
                    <span
                      v-if="infraProbes[vm.host_id]"
                      class="m-term-status-dot"
                      :class="infraProbes[vm.host_id].online ? 'm-term-status-dot--live' : 'm-term-status-dot--off'"
                    />
                    <span class="m-term-row__name">{{ vm.name }}</span>
                    <span class="ae-pill ae-pill--indigo vm-pill">{{ providerLabel(vm.provider) }}</span>
                  </div>
                  <div class="m-term-row__hint mono">{{ vm.connect_hint }}</div>
                </div>
                <div class="m-term-row__actions">
                  <span
                    v-if="terminalsForHost(vm.host_id).length > 0"
                    class="ae-pill ae-pill--emerald vm-pill mono"
                  >
                    {{ terminalsForHost(vm.host_id).length }}
                    {{ terminalsForHost(vm.host_id).length === 1 ? 'shell' : 'shells' }}
                  </span>
                  <span class="m-term-row__chev">›</span>
                </div>
              </button>
            </div>
            <div v-else class="m-term-list">
              <div class="m-term-row m-term-row--empty muted">
                No VMs linked to {{ activeProject?.name || 'this project' }} yet.
              </div>
            </div>
          </section>

          <!-- Other Registered VMs (not attached to this project — link or open ad-hoc) -->
          <section v-if="otherHosts.length > 0" class="m-term-section">
            <h3 class="m-term-section__title">Other Registered VMs</h3>
            <div class="m-term-list">
              <div
                v-for="vm in otherHosts"
                :key="vm.host_id"
                class="m-term-row m-term-row--split"
                @click="openMobileVmDetail(vm)"
              >
                <div class="m-term-row__body">
                  <div class="m-term-row__top">
                    <span
                      v-if="infraProbes[vm.host_id]"
                      class="m-term-status-dot"
                      :class="infraProbes[vm.host_id].online ? 'm-term-status-dot--live' : 'm-term-status-dot--off'"
                    />
                    <span class="m-term-row__name">{{ vm.name }}</span>
                    <span class="ae-pill ae-pill--neutral vm-pill">{{ providerLabel(vm.provider) }}</span>
                  </div>
                  <div class="m-term-row__hint mono">{{ vm.connect_hint }}</div>
                </div>
                <div class="m-term-row__actions">
                  <button
                    v-if="activeProject"
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    :disabled="linkingHostId === vm.host_id"
                    @click.stop="linkVmToProject(vm)"
                  >
                    {{ linkingHostId === vm.host_id ? '…' : 'Link' }}
                  </button>
                  <span
                    v-if="terminalsForHost(vm.host_id).length > 0"
                    class="ae-pill ae-pill--emerald vm-pill mono"
                  >
                    {{ terminalsForHost(vm.host_id).length }}
                  </span>
                  <span class="m-term-row__chev">›</span>
                </div>
              </div>
            </div>
          </section>

          <section v-if="projectVms.length === 0 && otherHosts.length === 0" class="m-term-empty">
            <div class="m-term-empty__icon mono">&gt;_</div>
            <div class="m-term-empty__title">No VMs registered yet</div>
            <div class="m-term-empty__sub muted">
              Connect via SSH directly or register your homelab / Proxmox hosts in Settings → Machines.
            </div>
          </section>

          <div class="m-term-actions">
            <button
              type="button"
              class="ae-btn ae-btn--primary m-term-action-btn"
              :disabled="daemonUnavailable && !canUseNativeSsh"
              @click="openSshModal(null)"
            >
              + Custom SSH
            </button>
            <RouterLink to="/infra" class="ae-btn ae-btn--ghost m-term-action-btn">
              Manage Hosts in Machines
            </RouterLink>
          </div>
        </div>
      </div>

      <!-- LEVEL 2: Selected VM -> Existing Shells or Create New Shell -->
      <div v-else-if="mobileView === 'vm' && selectedMobileVm" class="m-term-page">
        <header class="m-term-hdr">
          <button
            type="button"
            class="m-term-back"
            @click="mobileView = 'hosts'"
          >
            ‹ VMs
          </button>
          <span class="m-term-hdr__center">{{ selectedMobileVm.name }}</span>
          <button
            type="button"
            class="m-term-icon-btn"
            aria-label="Refresh shells"
            :disabled="loadingVms"
            @click="refreshData(true)"
          >
            {{ loadingVms ? '…' : '↻' }}
          </button>
        </header>

        <div class="m-term-scroll">
          <div class="m-vm-meta-strip">
            <span
              v-if="infraProbes[selectedMobileVm.host_id]"
              class="m-term-status-dot"
              :class="infraProbes[selectedMobileVm.host_id].online ? 'm-term-status-dot--live' : 'm-term-status-dot--off'"
            />
            <span class="mono m-vm-meta-strip__hint">{{ selectedMobileVm.connect_hint }}</span>
          </div>

          <section class="m-term-section">
            <h3 class="m-term-section__title">
              Existing Shells ({{ selectedMobileVmTerminals.length }})
            </h3>

            <div v-if="selectedMobileVmTerminals.length > 0" class="m-term-list">
              <div
                v-for="shell in selectedMobileVmTerminals"
                :key="shell.id"
                class="m-term-row m-term-row--split"
                @click="openExistingMobileShell(shell)"
                @contextmenu.prevent="openTermContextMenu($event, shell)"
              >
                <div class="m-term-row__body">
                  <div class="m-term-row__top">
                    <span
                      class="m-term-status-dot"
                      :class="shell.status === 'running' ? 'm-term-status-dot--live' : 'm-term-status-dot--off'"
                    />
                    <span class="m-term-row__name">{{ shell.label }}</span>
                  </div>
                  <div class="m-term-row__hint mono">
                    {{ shell.status === 'running' ? 'Running' : 'Exited' }} · {{ shell.target_summary }}
                  </div>
                </div>
                <div class="m-term-row__actions">
                  <button
                    type="button"
                    class="m-term-row__close"
                    aria-label="Close shell"
                    @click.stop="closeTerminal(shell.id)"
                  >
                    ×
                  </button>
                  <span class="m-term-row__cta">Open ›</span>
                </div>
              </div>
            </div>

            <div v-else class="m-term-list">
              <div class="m-term-row m-term-row--empty muted">
                No active shells on {{ selectedMobileVm.name }} yet.
              </div>
            </div>
          </section>

          <div class="m-term-actions">
            <button
              type="button"
              class="ae-btn ae-btn--primary m-term-action-btn"
              :disabled="spawningHostId === selectedMobileVm.host_id"
              @click="openTerminalForVm(selectedMobileVm)"
            >
              {{
                spawningHostId === selectedMobileVm.host_id
                  ? 'Connecting…'
                  : '+ New Shell'
              }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost m-term-action-btn"
              @click="openSshModal(selectedMobileVm)"
            >
              SSH Target &amp; Credentials…
            </button>
          </div>
        </div>
      </div>

      <!-- LEVEL 3: Full-Screen Live Terminal (Single Slim Top Bar + Extra-Keys Bar) -->
      <div v-else-if="mobileView === 'terminal' && activeMobileTerminal" class="m-term-live">
        <header class="m-term-livebar">
          <button
            type="button"
            class="m-term-livebar__back"
            @click="exitMobileTerminal"
          >
            ‹ {{ activeTerminalVm ? activeTerminalVm.name : 'VMs' }}
          </button>

          <div class="m-term-livebar__mid">
            <span
              class="m-term-status-dot"
              :class="activeMobileTerminal.status === 'running' ? 'm-term-status-dot--live' : 'm-term-status-dot--off'"
            />
            <span class="m-term-livebar__label">{{ activeMobileTerminal.label }}</span>
          </div>

          <div class="m-term-livebar__tools">
            <button
              type="button"
              class="m-live-btn mono"
              aria-label="Decrease font size"
              @pointerdown.prevent
              @click="mobilePaneRef?.adjustFontSize(-1)"
            >
              A-
            </button>
            <button
              type="button"
              class="m-live-btn mono"
              aria-label="Increase font size"
              @pointerdown.prevent
              @click="mobilePaneRef?.adjustFontSize(1)"
            >
              A+
            </button>
            <button
              type="button"
              class="m-live-btn"
              aria-label="Reconnect"
              @pointerdown.prevent
              @click="mobilePaneRef?.reconnect()"
            >
              ↻
            </button>
            <button
              v-if="activeTerminalVm"
              type="button"
              class="m-live-btn"
              aria-label="New shell on this VM"
              :disabled="spawningHostId === activeTerminalVm.host_id"
              @click="openTerminalForVm(activeTerminalVm)"
            >
              +
            </button>
            <button
              type="button"
              class="m-live-btn m-live-btn--close"
              aria-label="Close shell"
              @click="closeTerminal(activeMobileTerminal.id)"
            >
              ×
            </button>
          </div>
        </header>

        <!-- Slim switcher only when this VM has 2+ active shells -->
        <div
          v-if="activeTerminalVm && terminalsForHost(activeTerminalVm.host_id).length > 1"
          class="m-term-subtabs"
          role="tablist"
        >
          <button
            v-for="tab in terminalsForHost(activeTerminalVm.host_id)"
            :key="tab.id"
            type="button"
            role="tab"
            :aria-selected="activeTerminalId === tab.id"
            class="m-term-subtab"
            :class="{ 'm-term-subtab--active': activeTerminalId === tab.id }"
            @click="activeTerminalId = tab.id"
          >
            <span
              class="term-tab__dot"
              :class="tab.status === 'running' ? 'term-tab__dot--live' : 'term-tab__dot--dead'"
            />
            <span>{{ tab.label }}</span>
          </button>
        </div>

        <div class="m-term-live__canvas">
          <AeVmTerminalPane
            ref="mobilePaneRef"
            :key="activeMobileTerminal.id"
            :terminal="activeMobileTerminal"
            :active="true"
            :show-header="false"
            @focus="activeTerminalId = $event"
            @close="closeTerminal"
            @status="handleTerminalStatus"
          />
        </div>
      </div>
    </div>

    <!-- ======================================================================
         DESKTOP PROJECT VM MANAGER (Terminals & Sessions live unified in Workspace)
         ====================================================================== -->
    <div v-else class="vm-mgr-page">
      <header class="vm-mgr-head">
        <div class="vm-mgr-head__left">
          <div class="vm-mgr-head__title-row">
            <h1 class="vm-mgr-title">Project VMs</h1>
            <span v-if="activeProject" class="ae-pill ae-pill--indigo">
              {{ activeProject.name }}
            </span>
          </div>
          <p class="vm-mgr-sub muted">
            Attach VMs, configure SSH access, and set default hosts for this project. Live SSH terminals and agentic sessions appear together inside Workspace.
          </p>
        </div>

        <div class="vm-mgr-head__actions">
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @click="openNewShellModal"
          >
            + Attach / Connect VM
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="openSshModal(null)"
          >
            Custom SSH
          </button>
          <button
            type="button"
            class="ae-icon-btn vm-rail__icon-btn"
            title="Refresh VMs"
            aria-label="Refresh VMs"
            :disabled="loadingVms"
            @click="refreshData(true)"
          >
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              :class="{ 'vm-spin': loadingVms }"
              aria-hidden="true"
            >
              <path d="M13.5 8A5.5 5.5 0 1 1 11.9 4.1M13.5 3.5V6.5H10.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
            </svg>
          </button>
          <RouterLink to="/infra" class="ae-btn ae-btn--ghost ae-btn--sm">
            All Machines →
          </RouterLink>
        </div>
      </header>

      <div class="vm-mgr-scroll">
        <div v-if="daemonUnavailable" class="vm-mgr-banner">
          Host daemon is offline. Direct SSH connections are still available via Custom SSH.
        </div>

        <!-- Section 1: Attached Project VMs -->
        <section class="vm-mgr-section">
          <div class="vm-mgr-section__head">
            <h2 class="vm-mgr-section__title">Attached to Project</h2>
            <span class="vm-mgr-section__count mono muted">{{ projectVms.length }}</span>
          </div>

          <div v-if="projectVms.length > 0" class="vm-mgr-grid">
            <article
              v-for="vm in projectVms"
              :key="vm.host_id"
              class="vm-mgr-card"
              @contextmenu.prevent="openVmContextMenu($event, vm)"
            >
              <div class="vm-mgr-card__top">
                <div class="vm-mgr-card__identity">
                  <span
                    v-if="infraProbes[vm.host_id]"
                    class="vm-shell-row__dot"
                    :class="infraProbes[vm.host_id].online ? 'vm-shell-row__dot--live' : 'vm-shell-row__dot--dead'"
                  />
                  <h3 class="vm-mgr-card__name">{{ vm.name }}</h3>
                </div>
                <div class="vm-mgr-card__pills">
                  <span class="ae-pill ae-pill--indigo vm-pill">{{ providerLabel(vm.provider) }}</span>
                  <span
                    class="ae-pill vm-pill"
                    :class="vm.relation === 'default_host' ? 'ae-pill--emerald' : 'ae-pill--neutral'"
                  >
                    {{ relationLabel(vm.relation) }}
                  </span>
                </div>
              </div>

              <div class="vm-mgr-card__hint mono" :title="vm.connect_hint">
                {{ vm.connect_hint }}
              </div>

              <div v-if="vm.config_hint" class="vm-mgr-card__note">
                {{ vm.config_hint }}
              </div>

              <!-- Live Agentic Sessions & SSH Terminals on this VM (1-click jump into Workspace) -->
              <div
                v-if="agentsForHost(vm.host_id).length > 0 || terminalsForHost(vm.host_id).length > 0"
                class="vm-mgr-activity"
              >
                <button
                  v-for="ag in agentsForHost(vm.host_id)"
                  :key="ag.entityId"
                  type="button"
                  class="vm-mgr-chip"
                  :title="`Open agentic session ${ag.label} in Workspace`"
                  @click="openAgentSessionInWork(ag)"
                >
                  <span class="vm-shell-row__dot" :class="`vm-agent-dot--${ag.status}`" />
                  <span>{{ ag.label }}</span>
                  <span class="muted mono">{{ ag.runtime }}</span>
                </button>
                <button
                  v-for="term in terminalsForHost(vm.host_id)"
                  :key="term.id"
                  type="button"
                  class="vm-mgr-chip"
                  :title="`Open SSH terminal ${term.label} in Workspace — right-click for actions`"
                  @click="openExistingTerminalInWorkspace(term)"
                  @contextmenu.prevent.stop="openTermContextMenu($event, term)"
                >
                  <span
                    class="vm-shell-row__dot"
                    :class="term.status === 'running' ? 'vm-shell-row__dot--live' : 'vm-shell-row__dot--dead'"
                  />
                  <span class="mono">&gt;_</span>
                  <span>{{ term.label }}</span>
                </button>
              </div>

              <div class="vm-mgr-card__actions">
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  :disabled="spawningHostId === vm.host_id"
                  @click="openVmTerminalInWorkspace(vm)"
                >
                  {{ vm.can_connect ? 'Open Terminal' : 'Set SSH' }}
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--xs"
                  @click="openNewAgentSessionForHost(vm.host_id)"
                >
                  + Session
                </button>
                <button
                  v-if="
                    activeProject &&
                    vm.relation !== 'default_host' &&
                    vm.provider !== 'local' &&
                    app.managedInfras.some((m) => m.id === vm.host_id)
                  "
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  :disabled="linkingHostId === vm.host_id"
                  @click="setDefaultVmForProject(vm)"
                >
                  Set Default
                </button>
                <button
                  v-if="vm.provider !== 'local' && vm.provider !== 'docker'"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  @click="openSshModal(vm)"
                >
                  SSH
                </button>
                <button
                  v-if="activeProject && (vm.relation === 'linked_resource' || vm.relation === 'default_host')"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs vm-mgr-unlink-btn"
                  :disabled="linkingHostId === vm.host_id"
                  @click="unlinkVmFromProject(vm)"
                >
                  {{ linkingHostId === vm.host_id ? '…' : 'Unlink' }}
                </button>
              </div>
            </article>
          </div>

          <div v-else-if="!loadingVms" class="vm-mgr-empty">
            <div class="vm-mgr-empty__title">No VMs attached to {{ activeProject?.name || 'this project' }} yet</div>
            <p class="vm-mgr-empty__sub muted">
              Attach a registered machine below or register a homelab / Proxmox host in Machines.
            </p>
            <div class="vm-mgr-empty__btns">
              <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="openNewShellModal">
                + Attach VM
              </button>
              <RouterLink to="/infra" class="ae-btn ae-btn--sm">
                Manage Machines →
              </RouterLink>
            </div>
          </div>
        </section>

        <!-- Section 2: Available Registered Fleet Machines -->
        <section v-if="otherHosts.length > 0" class="vm-mgr-section">
          <div class="vm-mgr-section__head">
            <h2 class="vm-mgr-section__title">Available Fleet Machines</h2>
            <span class="vm-mgr-section__count mono muted">{{ otherHosts.length }}</span>
          </div>

          <div class="vm-mgr-fleet-list">
            <div
              v-for="vm in otherHosts"
              :key="vm.host_id"
              class="vm-mgr-fleet-row"
              @contextmenu.prevent="openVmContextMenu($event, vm)"
            >
              <div class="vm-mgr-fleet-row__info">
                <div class="vm-mgr-card__identity">
                  <span
                    v-if="infraProbes[vm.host_id]"
                    class="vm-shell-row__dot"
                    :class="infraProbes[vm.host_id].online ? 'vm-shell-row__dot--live' : 'vm-shell-row__dot--dead'"
                  />
                  <span class="vm-mgr-fleet-row__name">{{ vm.name }}</span>
                  <span class="ae-pill ae-pill--neutral vm-pill">{{ providerLabel(vm.provider) }}</span>
                </div>
                <span class="vm-mgr-card__hint mono">{{ vm.connect_hint }}</span>
              </div>
              <div class="vm-mgr-fleet-row__actions">
                <button
                  v-if="activeProject"
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  :disabled="linkingHostId === vm.host_id"
                  @click="linkVmToProject(vm)"
                >
                  {{ linkingHostId === vm.host_id ? 'Linking…' : '+ Attach' }}
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  @click="openVmTerminalInWorkspace(vm)"
                >
                  Open Terminal
                </button>
              </div>
            </div>
          </div>
        </section>
      </div>
    </div>

    <!-- New VM Shell Picker Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div v-if="showNewShellModal" class="ae-scrim" @click.self="showNewShellModal = false">
          <div class="ae-modal new-shell-modal" role="dialog" aria-modal="true" aria-label="New VM Shell">
            <div class="new-shell-modal__head">
              <div class="new-shell-modal__title-wrap">
                <h3 class="ae-section-title">New VM Shell</h3>
                <p class="new-shell-modal__sub muted">
                  Select a VM or machine to open a new SSH terminal.
                </p>
              </div>
              <button
                type="button"
                class="ae-icon-btn new-shell-modal__close"
                aria-label="Close"
                @click="showNewShellModal = false"
              >
                <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
                  <path d="M3.5 3.5L10.5 10.5M10.5 3.5L3.5 10.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>
                </svg>
              </button>
            </div>

            <div v-if="vms.length >= 5" class="new-shell-modal__search">
              <input
                v-model="newShellSearch"
                type="text"
                class="ae-input"
                placeholder="Filter VMs & machines…"
                autofocus
              />
            </div>

            <div class="new-shell-modal__list">
              <!-- Project VMs -->
              <div v-if="filteredProjectVms.length > 0" class="new-shell-group">
                <div class="new-shell-group__label">
                  <span>{{ activeProject?.name ? `${activeProject.name} VMs` : 'Project VMs' }}</span>
                  <span class="mono">{{ filteredProjectVms.length }}</span>
                </div>
                <div
                  v-for="vm in filteredProjectVms"
                  :key="vm.host_id"
                  class="new-shell-item"
                  role="button"
                  tabindex="0"
                  @click="pickVmForNewShell(vm)"
                  @keydown.enter.prevent="pickVmForNewShell(vm)"
                >
                  <div class="new-shell-item__icon">
                    <span
                      v-if="infraProbes[vm.host_id]"
                      class="vm-shell-row__dot"
                      :class="infraProbes[vm.host_id].online ? 'vm-shell-row__dot--live' : 'vm-shell-row__dot--dead'"
                    />
                    <svg v-else width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                      <rect x="2" y="3" width="12" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35"/>
                      <rect x="2" y="9" width="12" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35"/>
                      <circle cx="4.5" cy="5.25" r="0.75" fill="currentColor"/>
                      <circle cx="4.5" cy="11.25" r="0.75" fill="currentColor"/>
                    </svg>
                  </div>
                  <div class="new-shell-item__body">
                    <div class="new-shell-item__top">
                      <span class="new-shell-item__name">{{ vm.name }}</span>
                      <span class="ae-pill ae-pill--indigo vm-pill">{{ providerLabel(vm.provider) }}</span>
                      <span
                        v-if="terminalsForHost(vm.host_id).length > 0"
                        class="ae-pill ae-pill--emerald vm-pill mono"
                      >
                        {{ terminalsForHost(vm.host_id).length }} open
                      </span>
                    </div>
                    <div class="new-shell-item__hint mono">{{ vm.connect_hint }}</div>
                  </div>
                  <div class="new-shell-item__right" @click.stop>
                    <button
                      v-if="vm.provider !== 'local' && vm.provider !== 'docker'"
                      type="button"
                      class="ae-icon-btn new-shell-item__gear"
                      title="Configure SSH target"
                      aria-label="Configure SSH target"
                      @click="showNewShellModal = false; openSshModal(vm)"
                    >
                      <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                        <circle cx="8" cy="8" r="2.2" stroke="currentColor" stroke-width="1.4"/>
                        <path d="M8 2.2V3.6M8 12.4V13.8M2.2 8H3.6M12.4 8H13.8M3.9 3.9L4.9 4.9M11.1 11.1L12.1 12.1M12.1 3.9L11.1 4.9M4.9 11.1L3.9 12.1" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/>
                      </svg>
                    </button>
                    <svg class="new-shell-item__chev" width="13" height="13" viewBox="0 0 12 12" fill="none" aria-hidden="true">
                      <path d="M4.25 2.75L7.75 6L4.25 9.25" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
                    </svg>
                  </div>
                </div>
              </div>

              <!-- Other Registered Machines -->
              <div v-if="filteredOtherHosts.length > 0" class="new-shell-group">
                <div class="new-shell-group__label">
                  <span>Other Machines</span>
                  <span class="mono">{{ filteredOtherHosts.length }}</span>
                </div>
                <div
                  v-for="vm in filteredOtherHosts"
                  :key="vm.host_id"
                  class="new-shell-item"
                  role="button"
                  tabindex="0"
                  @click="pickVmForNewShell(vm)"
                  @keydown.enter.prevent="pickVmForNewShell(vm)"
                >
                  <div class="new-shell-item__icon">
                    <span
                      v-if="infraProbes[vm.host_id]"
                      class="vm-shell-row__dot"
                      :class="infraProbes[vm.host_id].online ? 'vm-shell-row__dot--live' : 'vm-shell-row__dot--dead'"
                    />
                    <svg v-else width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                      <rect x="2" y="3" width="12" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35"/>
                      <rect x="2" y="9" width="12" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35"/>
                      <circle cx="4.5" cy="5.25" r="0.75" fill="currentColor"/>
                      <circle cx="4.5" cy="11.25" r="0.75" fill="currentColor"/>
                    </svg>
                  </div>
                  <div class="new-shell-item__body">
                    <div class="new-shell-item__top">
                      <span class="new-shell-item__name">{{ vm.name }}</span>
                      <span class="ae-pill ae-pill--neutral vm-pill">{{ providerLabel(vm.provider) }}</span>
                    </div>
                    <div class="new-shell-item__hint mono">{{ vm.connect_hint }}</div>
                  </div>
                  <div class="new-shell-item__right" @click.stop>
                    <button
                      v-if="activeProject"
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--xs"
                      :disabled="linkingHostId === vm.host_id"
                      title="Attach this machine to the active project"
                      @click="linkVmToProject(vm)"
                    >
                      {{ linkingHostId === vm.host_id ? '…' : 'Link' }}
                    </button>
                    <svg class="new-shell-item__chev" width="13" height="13" viewBox="0 0 12 12" fill="none" aria-hidden="true">
                      <path d="M4.25 2.75L7.75 6L4.25 9.25" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
                    </svg>
                  </div>
                </div>
              </div>

              <div
                v-if="filteredProjectVms.length === 0 && filteredOtherHosts.length === 0"
                class="new-shell-empty muted"
              >
                {{ newShellSearch.trim() ? 'No VMs match your search.' : 'No registered VMs found yet.' }}
              </div>
            </div>

            <div class="new-shell-modal__foot">
              <RouterLink
                to="/infra"
                class="ae-btn ae-btn--primary ae-btn--sm new-shell-newvm-btn"
                @click="showNewShellModal = false"
              >
                + New VM
              </RouterLink>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- Custom / Configure SSH Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div v-if="showSshModal" class="ae-scrim" @click.self="showSshModal = false">
          <form class="ae-modal ssh-modal" @submit.prevent="submitSshConnect">
            <div class="ae-modal-head">
              <h3 class="ae-section-title">
                {{ sshModalVm ? `Connect to ${sshModalVm.name}` : 'Open SSH Terminal' }}
              </h3>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showSshModal = false"
              >
                ×
              </button>
            </div>

            <div class="ae-field">
              <label class="ae-label">SSH Target (user@host)</label>
              <input
                v-model="sshForm.ssh_target"
                type="text"
                class="ae-input mono"
                placeholder="operator@10.20.0.50"
                required
                autofocus
              />
            </div>

            <div class="ae-field">
              <label class="ae-label">Tab Label (optional)</label>
              <input
                v-model="sshForm.label"
                type="text"
                class="ae-input"
                placeholder="e.g. prod-vm-01 logs"
              />
            </div>

            <template v-if="isDirectSshMode && canUseNativeSsh">
              <div v-if="sshForm.bws_secret_ref" class="ssh-bws-hint">
                <span>Linked Bitwarden key: <code class="mono">{{ sshForm.bws_secret_ref }}</code></span>
                <RouterLink
                  to="/integrations"
                  class="ssh-bws-link"
                  @click="showSshModal = false"
                >
                  Bitwarden settings →
                </RouterLink>
              </div>

              <div class="ae-field">
                <label class="ae-label">
                  SSH Password {{ sshForm.bws_secret_ref ? '(optional fallback)' : '' }}
                </label>
                <input
                  v-model="sshForm.password"
                  type="password"
                  class="ae-input"
                  autocomplete="current-password"
                  placeholder="Leave blank if using Bitwarden SSH key"
                />
              </div>

              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--xs ssh-key-toggle"
                @click="showAdvancedKey = !showAdvancedKey"
              >
                {{ showAdvancedKey ? '▾ Hide Private Key / Passphrase' : '▸ Use Private Key / Bitwarden Ref' }}
              </button>

              <template v-if="showAdvancedKey">
                <div class="ae-field">
                  <label class="ae-label">Bitwarden Secret Ref (optional)</label>
                  <input
                    v-model="sshForm.bws_secret_ref"
                    type="text"
                    class="ae-input mono"
                    placeholder="bws://homelab-key"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Private Key PEM (optional)</label>
                  <textarea
                    v-model="sshForm.private_key_pem"
                    class="ae-input mono ssh-key-area"
                    rows="3"
                    placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Key Passphrase (if encrypted)</label>
                  <input
                    v-model="sshForm.key_passphrase"
                    type="password"
                    class="ae-input"
                    placeholder="Optional"
                  />
                </div>
              </template>
            </template>

            <label
              v-else-if="sshModalVm && sshModalVm.host_id !== 'local-workspace'"
              class="ssh-save-row"
            >
              <input v-model="sshForm.save_ssh_target" type="checkbox" />
              <span>Save this SSH target on {{ sshModalVm.name }} for 1-click connect</span>
            </label>

            <div v-if="sshModalError" class="err-box">{{ sshModalError }}</div>

            <div class="modal-foot">
              <button type="button" class="ae-btn ae-btn--ghost" @click="showSshModal = false">
                Cancel
              </button>
              <button type="submit" class="ae-btn ae-btn--primary" :disabled="sshModalBusy">
                {{ sshModalBusy ? 'Connecting…' : 'Open Terminal' }}
              </button>
            </div>
          </form>
        </div>
      </Transition>

      <!-- Right-Click Context Menu for VM Terminal Sessions -->
      <div
        v-if="termCtxMenu"
        class="vm-ctx-backdrop"
        @click="closeContextMenus"
        @contextmenu.prevent="closeContextMenus"
      >
        <div
          class="vm-ctx-menu"
          role="menu"
          aria-label="VM shell session actions"
          :style="{ left: `${termCtxMenu.x}px`, top: `${termCtxMenu.y}px` }"
          @click.stop
        >
          <div class="vm-ctx-menu__header">
            <span class="vm-ctx-menu__title">{{ termCtxMenu.terminal.label }}</span>
            <span class="vm-ctx-menu__sub mono">{{ termCtxMenu.terminal.target_summary }}</span>
          </div>

          <button type="button" class="vm-ctx-item" role="menuitem" @click="ctxOpenTerm(termCtxMenu.terminal)">
            <span>Open Terminal</span>
          </button>
          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="ctxNewShellForTerm(termCtxMenu.terminal)"
          >
            <span>New Shell on {{ termCtxMenu.terminal.host_name || 'VM' }}</span>
          </button>

          <div class="vm-ctx-sep" />

          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="copyCtxText('SSH Target', termCtxMenu.terminal.target_summary)"
          >
            <span>Copy Target</span>
          </button>
          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="copyCtxText('Terminal ID', termCtxMenu.terminal.id)"
          >
            <span>Copy Terminal ID</span>
          </button>

          <div class="vm-ctx-sep" />

          <button
            type="button"
            class="vm-ctx-item vm-ctx-item--danger"
            role="menuitem"
            @click="ctxCloseTerm(termCtxMenu.terminal)"
          >
            <span>Close Terminal</span>
          </button>
        </div>
      </div>

      <!-- Right-Click Context Menu for Project / Fleet VMs -->
      <div
        v-if="vmCtxMenu"
        class="vm-ctx-backdrop"
        @click="closeContextMenus"
        @contextmenu.prevent="closeContextMenus"
      >
        <div
          class="vm-ctx-menu"
          role="menu"
          aria-label="VM actions"
          :style="{ left: `${vmCtxMenu.x}px`, top: `${vmCtxMenu.y}px` }"
          @click.stop
        >
          <div class="vm-ctx-menu__header">
            <span class="vm-ctx-menu__title">{{ vmCtxMenu.vm.name }}</span>
            <span class="vm-ctx-menu__sub mono">{{ vmCtxMenu.vm.connect_hint }}</span>
          </div>

          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="
              openVmTerminalInWorkspace(vmCtxMenu.vm);
              closeContextMenus();
            "
          >
            <span>{{ vmCtxMenu.vm.can_connect ? 'Open Terminal' : 'Configure SSH…' }}</span>
          </button>
          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="
              openNewAgentSessionForHost(vmCtxMenu.vm.host_id);
              closeContextMenus();
            "
          >
            <span>New Agent Session</span>
          </button>
          <button
            v-if="vmCtxMenu.vm.provider !== 'local' && vmCtxMenu.vm.provider !== 'docker'"
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="
              openSshModal(vmCtxMenu.vm);
              closeContextMenus();
            "
          >
            <span>SSH Target &amp; Credentials…</span>
          </button>
          <button
            v-if="
              activeProject &&
              vmCtxMenu.vm.relation === 'registered_host'
            "
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            :disabled="linkingHostId === vmCtxMenu.vm.host_id"
            @click="
              linkVmToProject(vmCtxMenu.vm);
              closeContextMenus();
            "
          >
            <span>Attach to {{ activeProject.name }}</span>
          </button>
          <button
            v-if="
              activeProject &&
              vmCtxMenu.vm.relation !== 'default_host' &&
              vmCtxMenu.vm.relation !== 'registered_host' &&
              vmCtxMenu.vm.provider !== 'local' &&
              app.managedInfras.some((m) => m.id === vmCtxMenu!.vm.host_id)
            "
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            :disabled="linkingHostId === vmCtxMenu.vm.host_id"
            @click="
              setDefaultVmForProject(vmCtxMenu.vm);
              closeContextMenus();
            "
          >
            <span>Set as Project Default</span>
          </button>

          <div class="vm-ctx-sep" />

          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="copyCtxText('Connection Target', vmCtxMenu.vm.ssh_target || vmCtxMenu.vm.connect_hint)"
          >
            <span>Copy Connection Target</span>
          </button>
          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="copyCtxText('Host ID', vmCtxMenu.vm.host_id)"
          >
            <span>Copy Host ID</span>
          </button>

          <template v-if="activeProject && (vmCtxMenu.vm.relation === 'linked_resource' || vmCtxMenu.vm.relation === 'default_host')">
            <div class="vm-ctx-sep" />
            <button
              type="button"
              class="vm-ctx-item vm-ctx-item--danger"
              role="menuitem"
              :disabled="linkingHostId === vmCtxMenu.vm.host_id"
              @click="
                unlinkVmFromProject(vmCtxMenu.vm);
                closeContextMenus();
              "
            >
              <span>Unlink from Project</span>
            </button>
          </template>
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.terminals-shell {
  display: flex;
  width: 100%;
  height: 100%;
  min-height: 0;
  overflow: hidden;
  background: var(--ae-bg-canvas);
}

/* ============================================================================
 * Desktop Project VM Manager View
 * ============================================================================ */
.vm-mgr-page {
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--ae-bg-canvas);
}

.vm-mgr-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  padding: 18px 24px 16px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  flex-shrink: 0;
  flex-wrap: wrap;
}

.vm-mgr-head__left {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.vm-mgr-head__title-row {
  display: flex;
  align-items: center;
  gap: 10px;
}

.vm-mgr-title {
  margin: 0;
  font-size: 18px;
  font-weight: 700;
  letter-spacing: -0.015em;
  color: var(--ae-text-primary);
}

.vm-mgr-sub {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.45;
  max-width: 640px;
}

.vm-mgr-head__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.vm-mgr-scroll {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 20px 24px 32px;
  display: flex;
  flex-direction: column;
  gap: 24px;
  max-width: 1280px;
  width: 100%;
  margin: 0 auto;
}

.vm-mgr-banner {
  padding: 10px 14px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 12.5px;
}

.vm-mgr-section {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.vm-mgr-section__head {
  display: flex;
  align-items: center;
  gap: 8px;
}

.vm-mgr-section__title {
  margin: 0;
  font-size: 11.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.vm-mgr-section__count {
  font-size: 11px;
}

.vm-mgr-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(330px, 1fr));
  gap: 12px;
}

.vm-mgr-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 14px 16px;
  border-radius: var(--ae-radius-md, 10px);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  box-shadow: var(--ae-shadow-card);
  transition: border-color 140ms ease;
}

.vm-mgr-card:hover {
  border-color: var(--ae-border-default);
}

.vm-mgr-card__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.vm-mgr-card__identity {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.vm-mgr-card__name {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-mgr-card__pills {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-shrink: 0;
}

.vm-mgr-card__hint {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-mgr-card__note {
  font-size: 11.5px;
  color: var(--ae-emerald-fg);
}

.vm-mgr-activity {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding-top: 2px;
}

.vm-mgr-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  cursor: pointer;
  transition: border-color 120ms ease, color 120ms ease, background 120ms ease;
}

.vm-mgr-chip:hover {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.vm-mgr-card__actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  padding-top: 8px;
  margin-top: auto;
  border-top: 1px solid var(--ae-border-subtle);
}

.vm-mgr-unlink-btn {
  margin-left: auto;
  color: var(--ae-text-muted);
}

.vm-mgr-unlink-btn:hover {
  color: var(--ae-rose-fg);
}

.vm-mgr-empty {
  padding: 28px 20px;
  border-radius: var(--ae-radius-md, 10px);
  border: 1px dashed var(--ae-border-default);
  background: var(--ae-bg-surface);
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 8px;
}

.vm-mgr-empty__title {
  font-size: 14px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.vm-mgr-empty__sub {
  margin: 0;
  font-size: 12.5px;
  max-width: 440px;
}

.vm-mgr-empty__btns {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 6px;
}

.vm-mgr-fleet-list {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md, 10px);
  background: var(--ae-bg-surface);
  overflow: hidden;
}

.vm-mgr-fleet-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 11px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.vm-mgr-fleet-row:last-child {
  border-bottom: none;
}

.vm-mgr-fleet-row:hover {
  background: var(--ae-bg-hover);
}

.vm-mgr-fleet-row__info {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.vm-mgr-fleet-row__name {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.vm-mgr-fleet-row__actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.vm-rail {
  width: 256px;
  min-width: 224px;
  max-width: 290px;
  display: flex;
  flex-direction: column;
  border-right: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-rail, var(--ae-bg-surface));
  min-height: 0;
}

.vm-rail__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 10px 10px 10px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
  flex-shrink: 0;
}

.vm-rail__title-wrap {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.vm-rail__title {
  font-size: 12.5px;
  font-weight: 700;
  letter-spacing: 0.01em;
  color: var(--ae-text-primary);
  white-space: nowrap;
}

.vm-rail__head-actions {
  display: flex;
  align-items: center;
  gap: 3px;
}

.vm-rail__add-btn {
  width: 26px;
  height: 26px;
  border-radius: var(--ae-radius-xs, 5px);
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background 140ms ease, color 140ms ease, border-color 140ms ease;
}

.vm-rail__add-btn:hover {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: var(--ae-text-inverse, #fff);
}

.vm-rail__icon-btn {
  width: 26px;
  height: 26px;
  padding: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

@keyframes vmSpin {
  to {
    transform: rotate(360deg);
  }
}

.vm-spin {
  animation: vmSpin 0.8s linear infinite;
}

.vm-rail__scroll {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 8px 6px;
  display: flex;
  flex-direction: column;
}

.vm-tree {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.vm-folder {
  display: flex;
  flex-direction: column;
}

.vm-folder__row {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 6px;
  border-radius: var(--ae-radius-xs, 5px);
  cursor: pointer;
  user-select: none;
  color: var(--ae-text-secondary);
  transition: background 120ms ease, color 120ms ease;
}

.vm-folder__row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.vm-folder__chev {
  flex-shrink: 0;
  color: var(--ae-text-muted);
  transition: transform 140ms ease;
}

.vm-folder__chev--open {
  transform: rotate(90deg);
}

.vm-folder__icon {
  flex-shrink: 0;
  color: var(--ae-text-muted);
}

.vm-folder__icon--active {
  color: var(--ae-accent-primary);
}

.vm-folder__name {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-folder__count {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  padding: 0 4px;
  flex-shrink: 0;
}

.vm-folder__actions {
  display: none;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}

.vm-folder__row:hover .vm-folder__count {
  display: none;
}

.vm-folder__row:hover .vm-folder__actions {
  display: flex;
}

.vm-folder__act-btn {
  width: 22px;
  height: 22px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background 120ms ease, color 120ms ease;
}

.vm-folder__act-btn:hover {
  background: var(--ae-bg-surface-hover, rgba(255, 255, 255, 0.08));
  color: var(--ae-text-primary);
}

.vm-folder__children {
  display: flex;
  flex-direction: column;
  gap: 1px;
  margin-left: 11px;
  padding-left: 9px;
  border-left: 1px solid var(--ae-border-subtle);
  margin-bottom: 4px;
}

.vm-shell-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 7px;
  height: 28px;
  padding: 0 6px 0 8px;
  border-radius: var(--ae-radius-xs, 5px);
  cursor: pointer;
  user-select: none;
  color: var(--ae-text-secondary);
  transition: background 120ms ease, color 120ms ease;
}

.vm-shell-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.vm-shell-row--active {
  background: var(--ae-bg-active);
  color: var(--ae-text-primary);
}

.vm-shell-row--active::before {
  content: '';
  position: absolute;
  left: -10px;
  top: 5px;
  bottom: 5px;
  width: 2px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
}

.vm-shell-row__dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  flex-shrink: 0;
}

.vm-shell-row__dot--live {
  background: var(--ae-emerald-fg);
}

.vm-shell-row__dot--dead {
  background: var(--ae-rose-fg);
}

.vm-shell-row__icon {
  flex-shrink: 0;
  color: var(--ae-text-muted);
}

.vm-shell-row--active .vm-shell-row__icon {
  color: var(--ae-accent-primary);
}

.vm-shell-row__label {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12px;
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-shell-row__close {
  opacity: 0;
  width: 20px;
  height: 20px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  transition: opacity 120ms ease, background 120ms ease, color 120ms ease;
}

.vm-shell-row:hover .vm-shell-row__close,
.vm-shell-row--active .vm-shell-row__close {
  opacity: 1;
}

.vm-shell-row__close:hover {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.vm-agent-row {
  width: 100%;
  border: none;
  background: transparent;
  display: flex;
  align-items: center;
  gap: 7px;
  height: 28px;
  padding: 0 6px 0 8px;
  border-radius: var(--ae-radius-xs, 5px);
  cursor: pointer;
  text-align: left;
  color: var(--ae-text-secondary);
  transition: background 120ms ease, color 120ms ease;
}

.vm-agent-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.vm-agent-row__icon {
  flex-shrink: 0;
  color: var(--ae-accent-voice, var(--ae-accent-primary));
  opacity: 0.85;
}

.vm-agent-row__meta {
  font-size: 10px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.vm-agent-dot--working {
  background: var(--ae-accent-primary);
}

.vm-agent-dot--needs_input {
  background: var(--ae-amber-fg);
}

.vm-agent-dot--error {
  background: var(--ae-rose-fg);
}

.vm-agent-dot--idle {
  background: var(--ae-text-muted);
  opacity: 0.65;
}

.vm-tree-empty {
  margin: 12px 6px;
  padding: 16px 12px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 10px;
  text-align: center;
}

.vm-tree-empty__text {
  font-size: 12px;
}

.vm-pill {
  font-size: 10px;
  padding: 1px 5px;
}

.vm-rail__foot {
  display: flex;
  align-items: center;
  padding: 8px 10px;
  border-top: 1px solid var(--ae-border-subtle);
  flex-shrink: 0;
}

.vm-rail__foot-link {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 5px 8px;
  border-radius: var(--ae-radius-xs, 5px);
  font-size: 11.5px;
  font-weight: 500;
  color: var(--ae-text-muted);
  text-decoration: none;
  transition: background 120ms ease, color 120ms ease;
}

.vm-rail__foot-link:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

/* New VM Shell Picker Modal */
.new-shell-modal {
  max-width: 460px;
  width: min(460px, 94vw);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.new-shell-modal__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.new-shell-modal__title-wrap {
  min-width: 0;
  flex: 1 1 auto;
}

.new-shell-modal__close {
  flex-shrink: 0;
  width: 28px;
  height: 28px;
  padding: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.new-shell-modal__sub {
  margin: 3px 0 0;
  font-size: 12px;
}

.new-shell-modal__search {
  display: flex;
}

.new-shell-modal__list {
  display: flex;
  flex-direction: column;
  gap: 12px;
  max-height: 360px;
  overflow-y: auto;
  padding-right: 2px;
}

.new-shell-group {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.new-shell-group__label {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 10.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
  padding: 0 2px;
}

.new-shell-item {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 10px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  cursor: pointer;
  transition: border-color 140ms ease, background 140ms ease;
}

.new-shell-item:hover,
.new-shell-item:focus-visible {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-elevated);
  outline: none;
}

.new-shell-item__icon {
  width: 28px;
  height: 28px;
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.new-shell-item:hover .new-shell-item__icon {
  color: var(--ae-accent-primary);
  border-color: var(--ae-accent-border);
}

.new-shell-item__body {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.new-shell-item__top {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.new-shell-item__name {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.new-shell-item__hint {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.new-shell-item__right {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.new-shell-item__gear {
  opacity: 0;
  transition: opacity 120ms ease;
}

.new-shell-item:hover .new-shell-item__gear {
  opacity: 1;
}

.new-shell-item__chev {
  color: var(--ae-text-muted);
}

.new-shell-empty {
  padding: 18px 12px;
  text-align: center;
  font-size: 12.5px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-subtle);
}

.new-shell-modal__foot {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.new-shell-newvm-btn {
  text-decoration: none;
}

.term-stage {
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: #080a0e;
}

.term-tabbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  flex-shrink: 0;
}

.term-tabbar__left {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1 1 auto;
}

.term-tabbar__right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.term-tabs {
  display: flex;
  align-items: center;
  gap: 4px;
  overflow-x: auto;
  min-width: 0;
}

.term-tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 8px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid transparent;
  cursor: pointer;
  font-size: 12px;
  color: var(--ae-text-secondary);
  white-space: nowrap;
  user-select: none;
}

.term-tab:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-subtle);
}

.term-tab--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-text-primary);
}

.term-tab__dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  flex-shrink: 0;
}

.term-tab__dot--live {
  background: var(--ae-emerald-fg, #1cc88a);
}

.term-tab__dot--dead {
  background: var(--ae-rose-fg, #f9685d);
}

.term-tab__label {
  max-width: 170px;
  overflow: hidden;
  text-overflow: ellipsis;
}

.term-tab__close {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
  font-size: 13px;
  line-height: 1;
  padding: 0 2px;
}

.term-tab__close:hover {
  color: var(--ae-rose-fg, #f9685d);
}

.term-grid {
  flex: 1 1 auto;
  min-height: 0;
  padding: 8px;
  display: grid;
  gap: 8px;
  overflow: hidden;
}

.term-grid--single {
  grid-template-columns: 1fr;
  grid-template-rows: 1fr;
}

.term-grid--split {
  grid-template-columns: repeat(2, minmax(0, 1fr));
  grid-template-rows: 1fr;
}

.term-grid--grid {
  grid-template-columns: repeat(2, minmax(0, 1fr));
  grid-template-rows: repeat(2, minmax(0, 1fr));
}

@media (max-width: 820px) {
  .term-grid--split,
  .term-grid--grid {
    grid-template-columns: 1fr;
    grid-template-rows: auto;
    overflow-y: auto;
  }
}

.term-launchpad {
  flex: 1 1 auto;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 28px;
  overflow-y: auto;
}

.term-launchpad__inner {
  max-width: 680px;
  width: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 14px;
}

.term-launchpad__icon {
  width: 48px;
  height: 48px;
  border-radius: 12px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 18px;
  font-weight: 800;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.term-launchpad__title {
  margin: 0;
  font-size: 18px;
  font-weight: 700;
}

.term-launchpad__desc {
  margin: 0;
  font-size: 13px;
  max-width: 520px;
  line-height: 1.5;
}

.launchpad-grid {
  width: 100%;
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
  gap: 10px;
  margin-top: 6px;
}

.launchpad-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  text-align: left;
  padding: 12px 14px;
  border-radius: var(--ae-radius-md, 8px);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  cursor: pointer;
  color: var(--ae-text-primary);
  transition: border-color 0.15s ease, transform 0.15s ease;
}

.launchpad-card:hover {
  border-color: var(--ae-accent-primary);
  transform: translateY(-1px);
}

.launchpad-card__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.launchpad-card__name {
  font-size: 13px;
  font-weight: 600;
}

.launchpad-card__hint {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.launchpad-card__cta {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ae-accent-primary);
  margin-top: 2px;
}

.launchpad-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-top: 4px;
}

.ssh-modal {
  max-width: 440px;
  width: min(440px, 94vw);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.ssh-modal .ae-modal-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.ssh-save-row {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
  cursor: pointer;
}

.modal-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.err-box {
  padding: 8px 10px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

/* ============================================================================
 * Mobile VM Terminals 3-Level Drill-Down (VMs -> Existing Shells / +New -> Live)
 * ============================================================================ */
.m-term-flow {
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100%;
  min-height: 0;
  background: var(--ae-bg-canvas);
}

.m-term-page {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-height: 0;
}

.m-term-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-height: 46px;
  padding: 6px 12px;
  background: var(--ae-bg-surface);
  border-bottom: 1px solid var(--ae-border-subtle);
  flex-shrink: 0;
}

.m-term-hdr__left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.m-term-hdr__title {
  margin: 0;
  font-size: 16px;
  font-weight: 700;
  color: var(--ae-text-primary);
}

.m-term-hdr__center {
  flex: 1;
  text-align: center;
  font-size: 15px;
  font-weight: 700;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.m-term-back {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-height: 36px;
  padding: 0 8px 0 2px;
  background: transparent;
  border: 0;
  color: var(--ae-accent-primary);
  font-size: 14px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
}

.m-term-icon-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 36px;
  height: 36px;
  border-radius: 8px;
  background: transparent;
  border: 0;
  color: var(--ae-text-secondary);
  font-size: 17px;
  cursor: pointer;
  flex-shrink: 0;
}

.m-term-icon-btn:active {
  background: var(--ae-bg-sunken);
}

.m-term-scroll {
  flex: 1 1 auto;
  min-height: 0;
  overflow-y: auto;
  -webkit-overflow-scrolling: touch;
  padding-bottom: 24px;
}

.m-vm-meta-strip {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 16px;
  background: var(--ae-bg-surface);
  border-bottom: 1px solid var(--ae-border-subtle);
  font-size: 12px;
  color: var(--ae-text-muted);
}

.m-vm-meta-strip__hint {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.m-term-row--split {
  cursor: pointer;
}

.m-term-row--empty {
  cursor: default;
  font-size: 13px;
}

.m-term-row__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.m-term-row__close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  border-radius: 8px;
  border: 0;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 18px;
  cursor: pointer;
}

.m-term-row__close:active {
  background: rgba(248, 113, 113, 0.16);
  color: #f87171;
}

.m-term-row__chev {
  font-size: 18px;
  line-height: 1;
  color: var(--ae-text-muted);
}

.m-term-live {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-height: 0;
  background: #0a0c10;
}

.m-term-livebar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  min-height: 42px;
  padding: 4px 8px;
  background: #10131a;
  border-bottom: 1px solid rgba(255, 255, 255, 0.08);
  flex-shrink: 0;
}

.m-term-livebar__back {
  display: inline-flex;
  align-items: center;
  min-height: 32px;
  padding: 0 6px 0 2px;
  background: transparent;
  border: 0;
  color: #60a5fa;
  font-size: 13.5px;
  font-weight: 600;
  white-space: nowrap;
  max-width: 112px;
  overflow: hidden;
  text-overflow: ellipsis;
  cursor: pointer;
  flex-shrink: 0;
}

.m-term-livebar__mid {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1;
}

.m-term-livebar__label {
  font-size: 12.5px;
  font-weight: 600;
  color: #e2e8f0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.m-term-livebar__tools {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.m-live-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 34px;
  height: 34px;
  padding: 0 7px;
  border-radius: 7px;
  border: 1px solid rgba(255, 255, 255, 0.1);
  background: rgba(255, 255, 255, 0.06);
  color: #cbd5e1;
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
}

.m-live-btn:active {
  background: rgba(255, 255, 255, 0.16);
}

.m-live-btn--close {
  margin-left: 6px;
  font-size: 17px;
  color: #f87171;
}

.m-term-hdr__right {
  display: flex;
  align-items: center;
  gap: 6px;
}

.m-term-offline-banner {
  padding: 10px 12px;
  border-radius: 10px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 12.5px;
}

.m-term-subtabs {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px;
  background: #0d1016;
  border-bottom: 1px solid rgba(255, 255, 255, 0.06);
  overflow-x: auto;
  scrollbar-width: none;
  flex-shrink: 0;
}

.m-term-subtabs::-webkit-scrollbar {
  display: none;
}

.m-term-subtab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.08);
  background: #151923;
  color: #94a3b8;
  font-size: 12px;
  white-space: nowrap;
  cursor: pointer;
}

.m-term-subtab--active {
  background: rgba(0, 111, 255, 0.22);
  border-color: rgba(0, 111, 255, 0.55);
  color: #f8fafc;
}

.m-term-live__canvas {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
}

.terminals-shell--mobile {
  position: relative;
}

.vm-rail-backdrop {
  position: fixed;
  inset: 0;
  z-index: 55;
  background: rgba(0, 0, 0, 0.56);
}

.vm-rail--drawer {
  position: fixed;
  top: 0;
  bottom: 0;
  left: 0;
  z-index: 60;
  width: min(86vw, 340px);
  min-width: 0;
  max-width: none;
  box-shadow: 0 12px 36px rgba(0, 0, 0, 0.45);
  padding-bottom: calc(60px + var(--ae-safe-bottom, 0px));
}

.vm-rail--drawer .vm-rail__scroll {
  padding: 12px;
  -webkit-overflow-scrolling: touch;
}

.terminals-shell--mobile .term-tabbar {
  padding: 6px 8px;
  gap: 6px;
}

.terminals-shell--mobile .term-tabs {
  scrollbar-width: none;
  -webkit-overflow-scrolling: touch;
}

.terminals-shell--mobile .term-tabs::-webkit-scrollbar {
  display: none;
}

.terminals-shell--mobile .term-tab {
  min-height: 32px;
  padding: 4px 10px;
  font-size: 12.5px;
}

.terminals-shell--mobile .term-tab__label {
  max-width: 128px;
}

.terminals-shell--mobile .term-tab__close {
  padding: 2px 4px;
  font-size: 16px;
}

.terminals-shell--mobile .term-vms-btn,
.terminals-shell--mobile .term-new-btn {
  min-height: 32px;
  padding: 0 10px;
  flex-shrink: 0;
}

.terminals-shell--mobile .term-grid {
  padding: 0;
  gap: 0;
}

.term-launchpad--mobile {
  align-items: flex-start;
  justify-content: flex-start;
  padding: 0;
  background: var(--ae-bg-canvas);
  -webkit-overflow-scrolling: touch;
}

.m-term-launch {
  width: 100%;
  display: flex;
  flex-direction: column;
  padding-bottom: 24px;
}

.m-term-notice {
  padding: 14px 16px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.m-term-notice__title {
  font-size: 14px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.m-term-notice__sub {
  font-size: 12.5px;
  color: var(--ae-text-muted);
  line-height: 1.4;
}

.m-term-notice__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 4px;
}

.m-term-section {
  display: flex;
  flex-direction: column;
  margin-top: 14px;
}

.m-term-section__title {
  margin: 0;
  padding: 0 16px 8px;
  font-size: 11px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.m-term-list {
  display: flex;
  flex-direction: column;
  border-top: 1px solid var(--ae-border-subtle);
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
}

.m-term-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  padding: 13px 16px;
  background: transparent;
  border: 0;
  border-bottom: 1px solid var(--ae-border-subtle);
  text-align: left;
  color: var(--ae-text-primary);
  cursor: pointer;
}

.m-term-row:last-child {
  border-bottom: 0;
}

.m-term-row:active {
  background: var(--ae-bg-sunken);
}

.m-term-row__body {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.m-term-row__top {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.m-term-status-dot {
  width: 8px;
  height: 8px;
  border-radius: 999px;
  flex-shrink: 0;
}

.m-term-status-dot--live {
  background: var(--ae-emerald-fg, #1cc88a);
  box-shadow: 0 0 6px rgba(28, 200, 138, 0.55);
}

.m-term-status-dot--off {
  background: var(--ae-text-muted);
  opacity: 0.55;
}

.ssh-bws-hint {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 8px 10px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.ssh-bws-link {
  color: var(--ae-accent-primary);
  font-weight: 600;
  text-decoration: none;
}

.ssh-key-toggle {
  align-self: flex-start;
  padding-left: 0;
}

.ssh-key-area {
  min-height: 76px;
  resize: vertical;
  font-size: 12px;
}

.m-term-row__name {
  font-size: 14px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.m-term-row__hint {
  font-size: 12px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.m-term-row__cta {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.m-term-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 8px;
  padding: 36px 24px 18px;
}

.m-term-empty__icon {
  width: 44px;
  height: 44px;
  border-radius: 12px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 16px;
  font-weight: 800;
  background: rgba(0, 111, 255, 0.12);
  border: 1px solid rgba(0, 111, 255, 0.3);
  color: var(--ae-accent-primary);
}

.m-term-empty__title {
  font-size: 16px;
  font-weight: 700;
  color: var(--ae-text-primary);
}

.m-term-empty__sub {
  font-size: 13px;
  line-height: 1.45;
  max-width: 300px;
}

.m-term-actions {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 18px 16px 8px;
}

.m-term-action-btn {
  width: 100%;
  justify-content: center;
  min-height: 44px;
}

@media (max-width: 959px) {
  .ssh-modal {
    width: min(100%, calc(100vw - 24px));
    padding: 16px;
  }

  .ssh-modal .ae-input {
    font-size: 16px;
    min-height: 44px;
  }

  .ssh-modal .modal-foot {
    display: grid;
    grid-template-columns: 1fr 1fr;
  }
}

.vm-ctx-backdrop {
  position: fixed;
  inset: 0;
  z-index: 95;
}

.vm-ctx-menu {
  position: fixed;
  width: 224px;
  padding: 6px;
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.vm-ctx-menu__header {
  padding: 5px 8px 7px;
  border-bottom: 1px solid var(--ae-border-subtle);
  margin-bottom: 3px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.vm-ctx-menu__title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-ctx-menu__sub {
  font-size: 10px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-ctx-item {
  width: 100%;
  padding: 7px 9px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
  display: flex;
  align-items: center;
  justify-content: space-between;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard);
}

.vm-ctx-item:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.vm-ctx-item:disabled {
  opacity: 0.45;
  cursor: default;
}

.vm-ctx-item--danger {
  color: var(--ae-rose-fg);
}

.vm-ctx-item--danger:hover:not(:disabled) {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.vm-ctx-sep {
  height: 1px;
  background: var(--ae-border-subtle);
  margin: 4px 2px;
}
</style>

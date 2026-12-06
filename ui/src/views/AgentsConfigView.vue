<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import {
  formatKind,
  type AgentRuntime,
  type AgentSessionSpec,
  type HostProviderKind,
  type HostSpec,
} from '@/types/protocol';
import AeStatusBadge from '@/components/AeStatusBadge.vue';

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

const inspectingAgentId = ref<string | null>(null);
const showSpawnModal = ref(false);
const shuttingDownId = ref<string | null>(null);

interface FolderBucket {
  folder: string;
  projectLabel: string;
  agents: AgentSessionSpec[];
}

interface HostGroup {
  hostId: string;
  hostName: string;
  provider: string;
  driver: string;
  endpoint: string;
  multiTenant: boolean;
  healthy?: boolean;
  registered: boolean;
  totalAgents: number;
  folders: FolderBucket[];
}

function providerLabel(p?: HostProviderKind): string {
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

function resolveAgentFolder(ag: AgentSessionSpec): { folder: string; projectLabel: string } {
  const proj = ag.project_id ? app.projects.find((p) => p.id === ag.project_id) : undefined;
  const ct = app.clawtreeSessions.find((c) => c.entity_id === ag.entity_id);
  const ent = app.entities.find((e) => e.id === ag.entity_id);
  const attrSeed =
    ent?.attributes && typeof ent.attributes === 'object' && !Array.isArray(ent.attributes)
      ? (ent.attributes as Record<string, unknown>).workspace_seed
      : null;

  const folder =
    (typeof proj?.workspace_seed === 'string' && proj.workspace_seed.trim()) ||
    (typeof attrSeed === 'string' && attrSeed.trim()) ||
    (typeof ct?.folder === 'string' && ct.folder.trim() && ct.folder !== '/workspace'
      ? ct.folder.trim()
      : '') ||
    'No folder assigned';

  const projectLabel = proj?.name ?? 'Unscoped';
  return { folder, projectLabel };
}

// Organize strictly as: VM / Host -> Folder / Workspace -> Agents
const hostGroups = computed<HostGroup[]>(() => {
  const hostMap = new Map<
    string,
    Omit<HostGroup, 'folders' | 'totalAgents'> & {
      folderMap: Map<string, FolderBucket>;
      totalAgents: number;
    }
  >();

  // Seed every registered VM/host first so empty VMs remain visible
  for (const h of app.hosts) {
    const st = app.hostStatuses[h.id];
    hostMap.set(h.id, {
      hostId: h.id,
      hostName: h.name,
      provider: providerLabel(h.provider),
      driver: h.default_driver,
      endpoint: h.lockai_endpoint,
      multiTenant: h.multi_tenant_vm,
      healthy: st?.lockai_healthy,
      registered: true,
      totalAgents: 0,
      folderMap: new Map(),
    });
  }

  for (const ag of app.agents) {
    const hid = ag.host_id || 'local-default';
    if (!hostMap.has(hid)) {
      hostMap.set(hid, {
        hostId: hid,
        hostName: hid === 'local-default' ? 'Local Machine (Default)' : hid,
        provider: 'Local',
        driver: 'bwrap',
        endpoint: 'local',
        multiTenant: true,
        healthy: undefined,
        registered: false,
        totalAgents: 0,
        folderMap: new Map(),
      });
    }

    const hostEntry = hostMap.get(hid)!;
    const { folder, projectLabel } = resolveAgentFolder(ag);
    const bucketKey = `${folder}::${projectLabel}`;
    if (!hostEntry.folderMap.has(bucketKey)) {
      hostEntry.folderMap.set(bucketKey, {
        folder,
        projectLabel,
        agents: [],
      });
    }
    hostEntry.folderMap.get(bucketKey)!.agents.push(ag);
    hostEntry.totalAgents += 1;
  }

  return Array.from(hostMap.values())
    .map((h) => ({
      hostId: h.hostId,
      hostName: h.hostName,
      provider: h.provider,
      driver: h.driver,
      endpoint: h.endpoint,
      multiTenant: h.multiTenant,
      healthy: h.healthy,
      registered: h.registered,
      totalAgents: h.totalAgents,
      folders: Array.from(h.folderMap.values()).sort((a, b) => {
        if (a.folder === 'No folder assigned') return 1;
        if (b.folder === 'No folder assigned') return -1;
        return a.folder.localeCompare(b.folder);
      }),
    }))
    .sort((a, b) => b.totalAgents - a.totalAgents);
});

const inspectingAgent = computed(
  () => app.agents.find((a) => a.entity_id === inspectingAgentId.value) ?? null
);

function agentDisplayName(ag: AgentSessionSpec): string {
  return ag.name?.trim() || ag.clawtree_session || ag.entity_id;
}

function projectName(pid?: string | null): string {
  if (!pid) return 'Unscoped';
  return app.projects.find((p) => p.id === pid)?.name ?? pid.slice(0, 12);
}

function hostSpecFor(hostId: string): HostSpec | undefined {
  return app.hosts.find((h) => h.id === hostId);
}

function openInWork(agent: AgentSessionSpec) {
  if (agent.project_id) {
    app.setActiveProject(agent.project_id);
  }
  inspectingAgentId.value = null;
  void router.push({
    path: '/',
    query: {
      ...(agent.project_id ? { project: agent.project_id } : {}),
      agent: agent.entity_id,
    },
  });
}

const confirmShutdownId = ref<string | null>(null);
let confirmShutdownTimer: ReturnType<typeof setTimeout> | null = null;

async function handleShutdown(agent: AgentSessionSpec) {
  if (confirmShutdownId.value !== agent.entity_id) {
    confirmShutdownId.value = agent.entity_id;
    if (confirmShutdownTimer) clearTimeout(confirmShutdownTimer);
    confirmShutdownTimer = setTimeout(() => {
      if (confirmShutdownId.value === agent.entity_id) confirmShutdownId.value = null;
    }, 3500);
    return;
  }
  confirmShutdownId.value = null;
  shuttingDownId.value = agent.entity_id;
  try {
    await app.shutdownAgent(agent.entity_id);
    if (inspectingAgentId.value === agent.entity_id) {
      inspectingAgentId.value = null;
    }
  } catch (err) {
    app.addToast('danger', 'Shutdown failed', String(err));
  } finally {
    shuttingDownId.value = null;
  }
}

function handleAgentsKeydown(ev: KeyboardEvent) {
  if (ev.key !== 'Escape') return;
  if (showSpawnModal.value) showSpawnModal.value = false;
  else if (inspectingAgentId.value) inspectingAgentId.value = null;
}

onMounted(() => {
  window.addEventListener('keydown', handleAgentsKeydown);
});

onUnmounted(() => {
  window.removeEventListener('keydown', handleAgentsKeydown);
  if (confirmShutdownTimer) clearTimeout(confirmShutdownTimer);
});

const spawnForm = reactive({
  name: '',
  runtime: 'agy' as 'agy' | 'claude' | 'codex' | 'custom',
  customRuntime: '',
  host_id: '',
  project_id: '',
  role: 'worker',
});

function openSpawnForHost(hostId?: string) {
  spawnForm.host_id = hostId ?? app.hosts[0]?.id ?? '';
  spawnForm.project_id = app.activeProject?.id ?? '';
  showSpawnModal.value = true;
}

async function submitSpawn() {
  if (!spawnForm.name.trim()) return;
  const runtime: AgentRuntime =
    spawnForm.runtime === 'custom'
      ? { custom: spawnForm.customRuntime.trim() || 'agent' }
      : spawnForm.runtime;

  await app.spawnAgent({
    name: spawnForm.name.trim(),
    runtime,
    role: spawnForm.role.trim() || 'worker',
    host_id: spawnForm.host_id || null,
    project_id: spawnForm.project_id || null,
    transport: settings.useAcpMode ? 'acp' : 'tmux',
  });

  spawnForm.name = '';
  showSpawnModal.value = false;
}
</script>

<template>
  <div class="agents-cfg-page">
    <div class="page-head">
      <div>
        <h1 class="ae-page-title">Agents</h1>
        <p class="ae-page-subtitle">
          Organized by VM / host and workspace folder. Shut down unused sessions or inspect placement.
        </p>
      </div>
      <div class="page-actions">
        <RouterLink to="/infra" class="ae-btn ae-btn--ghost ae-btn--sm">Manage Hosts</RouterLink>
        <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="openSpawnForHost()">
          + Deploy Agent
        </button>
      </div>
    </div>

    <!-- Global ACP Transport Toggle -->
    <section class="ae-card acp-toggle-card">
      <div class="acp-toggle-card__copy">
        <div class="acp-toggle-card__title">
          <span>ACP Mode</span>
          <span class="ae-pill ae-pill--accent mono">AGY · Claude · Codex</span>
          <span class="ae-pill ae-pill--slate mono">{{ settings.useAcpMode ? 'ON' : 'OFF' }}</span>
        </div>
        <p class="acp-toggle-card__desc">
          Run new sessions over structured stdio protocols (<span class="mono">agy acp</span>, Claude <span class="mono">stream-json</span>, Codex <span class="mono">app-server</span>, or custom ACP CLIs) for native streaming chat and permission popups without tmux.
        </p>
      </div>
      <button
        type="button"
        role="switch"
        class="acp-bool-switch"
        :class="{ 'acp-bool-switch--on': settings.useAcpMode }"
        :aria-checked="settings.useAcpMode"
        aria-label="Enable ACP Mode globally for new sessions"
        @click="settings.toggleUseAcpMode()"
      >
        <span class="acp-bool-switch__thumb" />
      </button>
    </section>

    <!-- Compact Placement Summary -->
    <section class="ae-grid-3 agents-summary-grid">
      <div class="summary-tile">
        <span class="summary-tile__label">Total Agents</span>
        <span class="summary-tile__value mono">{{ app.agents.length }}</span>
      </div>
      <div class="summary-tile">
        <span class="summary-tile__label">Working</span>
        <span class="summary-tile__value mono" style="color: var(--ae-accent-primary)">
          {{ app.agents.filter((a) => a.status === 'working').length }}
        </span>
      </div>
      <div class="summary-tile">
        <span class="summary-tile__label">Active Hosts / VMs</span>
        <span class="summary-tile__value mono">{{ hostGroups.length }}</span>
      </div>
    </section>

    <!-- VM / Host -> Folder -> Agent Hierarchy -->
    <div v-if="hostGroups.length === 0" class="ae-empty">
      No agents deployed yet. Start a session in Work or deploy one onto a local or cloud VM host.
    </div>

    <section v-else class="host-groups">
      <div v-for="group in hostGroups" :key="group.hostId" class="ae-card host-group-card">
        <!-- Level 1: VM / Host Header -->
        <div class="host-group__head">
          <div class="host-group__title-row">
            <span
              class="host-dot"
              :class="
                group.healthy === true
                  ? 'host-dot--ok'
                  : group.healthy === false
                    ? 'host-dot--warn'
                    : 'host-dot--neutral'
              "
            />
            <span class="host-group__name">{{ group.hostName }}</span>
            <span class="ae-pill">{{ group.provider }}</span>
            <span class="ae-pill mono">{{ group.driver }}</span>
          </div>
          <div class="host-group__actions">
            <span class="mono muted hide-sm" style="font-size: 11px">{{ group.endpoint }}</span>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="openSpawnForHost(group.hostId)"
            >
              + Deploy here
            </button>
          </div>
        </div>

        <div v-if="group.totalAgents === 0" class="host-empty muted">
          No agents currently hosted on this machine.
        </div>

        <!-- Level 2: Folder / Workspace Groups -->
        <div v-else class="folder-groups">
          <div
            v-for="bucket in group.folders"
            :key="`${group.hostId}-${bucket.folder}-${bucket.projectLabel}`"
            class="folder-group"
          >
            <div class="folder-head">
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="folder-icon">
                <path
                  d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.8l1.2 1.5h5A1.5 1.5 0 0 1 14 6v5.5a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5v-7Z"
                  stroke="currentColor"
                  stroke-width="1.3"
                  stroke-linejoin="round"
                />
              </svg>
              <span class="folder-path mono">{{ bucket.folder }}</span>
              <span class="ae-pill">{{ bucket.projectLabel }}</span>
              <span class="muted mono" style="font-size: 10.5px; margin-left: auto">
                {{ bucket.agents.length }} {{ bucket.agents.length === 1 ? 'agent' : 'agents' }}
              </span>
            </div>

            <!-- Level 3: Agents inside this Folder -->
            <div class="agent-rows">
              <div
                v-for="ag in bucket.agents"
                :key="ag.entity_id"
                class="agent-row"
                role="button"
                tabindex="0"
                @click="inspectingAgentId = ag.entity_id"
                @keydown.enter="inspectingAgentId = ag.entity_id"
              >
                <div class="agent-row__left">
                  <strong class="agent-row__name">{{ agentDisplayName(ag) }}</strong>
                  <span class="ae-pill ae-pill--indigo mono">{{ formatKind(ag.runtime) }}</span>
                  <span class="mono muted hide-sm" style="font-size: 11px">{{ ag.entity_id }}</span>
                </div>
                <div class="agent-row__right">
                  <AeStatusBadge :value="ag.status" variant="entity" />
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click.stop="openInWork(ag)"
                  >
                    Open
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--danger ae-btn--sm"
                    :disabled="shuttingDownId === ag.entity_id"
                    @click.stop="handleShutdown(ag)"
                  >
                    {{
                      shuttingDownId === ag.entity_id
                        ? 'Stopping…'
                        : confirmShutdownId === ag.entity_id
                          ? 'Confirm?'
                          : 'Stop'
                    }}
                  </button>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>

    <!-- Agent Placement Detail Drawer (Click-for-Details) -->
    <Teleport to="body">
      <div v-if="inspectingAgent" class="drawer-scrim" @click.self="inspectingAgentId = null">
        <aside class="drawer-panel">
          <header class="drawer-head">
            <div>
              <h2 style="margin: 0; font-size: 16px">
                {{ agentDisplayName(inspectingAgent) }}
              </h2>
              <div class="mono muted" style="font-size: 11px; margin-top: 2px">
                {{ inspectingAgent.entity_id }} · {{ formatKind(inspectingAgent.runtime) }} · {{ inspectingAgent.role }}
              </div>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="inspectingAgentId = null"
            >
              Close
            </button>
          </header>

          <div class="drawer-body">
            <div class="detail-kv">
              <span class="muted">VM / Host</span>
              <strong class="mono">{{ inspectingAgent.host_id }}</strong>
            </div>
            <div class="detail-kv">
              <span class="muted">Folder</span>
              <span class="mono" style="text-align: right; word-break: break-all">
                {{ resolveAgentFolder(inspectingAgent).folder }}
              </span>
            </div>
            <div v-if="hostSpecFor(inspectingAgent.host_id)" class="detail-kv">
              <span class="muted">Provider</span>
              <strong>{{ providerLabel(hostSpecFor(inspectingAgent.host_id)?.provider) }}</strong>
            </div>
            <div v-if="hostSpecFor(inspectingAgent.host_id)" class="detail-kv">
              <span class="muted">lock-ai Endpoint</span>
              <span class="mono">{{ hostSpecFor(inspectingAgent.host_id)?.lockai_endpoint }}</span>
            </div>
            <div class="detail-kv">
              <span class="muted">Sandbox</span>
              <span class="mono">{{ inspectingAgent.sandbox_id }}</span>
            </div>
            <div class="detail-kv">
              <span class="muted">Project</span>
              <span>{{ projectName(inspectingAgent.project_id) }}</span>
            </div>
            <div class="detail-kv">
              <span class="muted">Status</span>
              <AeStatusBadge :value="inspectingAgent.status" variant="entity" />
            </div>

            <div style="margin-top: 8px; display: flex; gap: 8px; flex-wrap: wrap">
              <button
                type="button"
                class="ae-btn ae-btn--primary"
                @click="openInWork(inspectingAgent)"
              >
                Open in Work →
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--danger"
                :disabled="shuttingDownId === inspectingAgent.entity_id"
                @click="handleShutdown(inspectingAgent)"
              >
                {{ shuttingDownId === inspectingAgent.entity_id ? 'Shutting down…' : 'Shut Down Agent' }}
              </button>
            </div>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Deploy Agent Modal -->
    <Teleport to="body">
      <div v-if="showSpawnModal" class="ae-scrim" @click.self="showSpawnModal = false">
        <form class="ae-modal" @submit.prevent="submitSpawn">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">Deploy Agent</h2>
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="showSpawnModal = false">
              Close
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <div class="ae-field">
              <label class="ae-label">Name</label>
              <input
                v-model="spawnForm.name"
                type="text"
                class="ae-input"
                placeholder="e.g. cloud-worker"
                required
              />
            </div>
            <div class="ae-grid-2">
              <div class="ae-field">
                <label class="ae-label">Agent Runtime</label>
                <select v-model="spawnForm.runtime" class="ae-select mono">
                  <option value="agy">agy</option>
                  <option value="claude">claude</option>
                  <option value="codex">codex</option>
                  <option value="custom">custom</option>
                </select>
              </div>
              <div class="ae-field">
                <label class="ae-label">Target Host / VM</label>
                <select v-model="spawnForm.host_id" class="ae-select">
                  <option value="">Local Machine (Default)</option>
                  <option v-for="h in app.hosts" :key="h.id" :value="h.id">
                    {{ h.name }} ({{ providerLabel(h.provider) }})
                  </option>
                </select>
              </div>
            </div>
            <div v-if="spawnForm.runtime === 'custom'" class="ae-field">
              <label class="ae-label">Command</label>
              <input v-model="spawnForm.customRuntime" type="text" class="ae-input mono" />
            </div>
            <div class="ae-field">
              <label class="ae-label">Project (optional)</label>
              <select v-model="spawnForm.project_id" class="ae-select">
                <option value="">Unscoped</option>
                <option v-for="p in app.projects" :key="p.id" :value="p.id">{{ p.name }}</option>
              </select>
            </div>
            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showSpawnModal = false">Cancel</button>
              <button type="submit" class="ae-btn ae-btn--primary">Deploy</button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.agents-cfg-page {
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.page-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.page-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.acp-toggle-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 14px 16px;
}

.acp-toggle-card__copy {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.acp-toggle-card__title {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: 13.5px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.acp-toggle-card__desc {
  margin: 0;
  font-size: 12px;
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.acp-bool-switch {
  position: relative;
  width: 42px;
  height: 24px;
  padding: 2px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  transition: background-color 150ms ease, border-color 150ms ease;
  flex-shrink: 0;
}

.acp-bool-switch--on {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
}

.acp-bool-switch__thumb {
  width: 18px;
  height: 18px;
  border-radius: 999px;
  background: var(--ae-text-primary);
  transform: translateX(0);
  transition: transform 150ms ease, background-color 150ms ease;
}

.acp-bool-switch--on .acp-bool-switch__thumb {
  transform: translateX(18px);
  background: var(--ae-text-inverse);
}

.summary-tile {
  padding: 14px 16px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.summary-tile__label {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.summary-tile__value {
  font-size: 22px;
  font-weight: 700;
}

.host-groups {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.host-group-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.host-group__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding-bottom: 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.host-group__title-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.host-group__name {
  font-size: 14.5px;
  font-weight: 600;
}

.host-group__actions {
  display: flex;
  align-items: center;
  gap: 10px;
}

.host-dot {
  width: 8px;
  height: 8px;
  border-radius: 99px;
}

.host-dot--ok { background: var(--ae-emerald-fg); }
.host-dot--warn { background: var(--ae-amber-fg); }
.host-dot--neutral { background: var(--ae-accent-primary); }

.host-empty {
  font-size: 12.5px;
  padding: 6px 2px;
}

.folder-groups {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.folder-group {
  border: 1px solid var(--ae-border-subtle);
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.folder-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.folder-icon {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.folder-path {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
  word-break: break-all;
}

.agent-rows {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.agent-row {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 10px;
  padding: 9px 12px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  cursor: pointer;
  text-align: left;
  transition: border-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.agent-row:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-hover);
}

.agent-row__left,
.agent-row__right {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex-wrap: wrap;
}

.agent-row__name {
  font-size: 13px;
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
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
  width: min(440px, 100vw);
  height: 100%;
  padding-top: env(safe-area-inset-top, 0px);
  padding-bottom: env(safe-area-inset-bottom, 0px);
  background: var(--ae-bg-elevated);
  border-left: 1px solid var(--ae-border-default);
  display: flex;
  flex-direction: column;
}

.drawer-head {
  padding: 16px 18px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.drawer-body {
  flex: 1;
  overflow-y: auto;
  padding: 18px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.detail-kv {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 0;
  border-bottom: 1px solid var(--ae-border-subtle);
  font-size: 13px;
}

@media (max-width: 760px) {
  .hide-sm {
    display: none;
  }

  .agents-summary-grid {
    grid-template-columns: repeat(3, minmax(0, 1fr)) !important;
    gap: 8px;
  }

  .agents-summary-grid .summary-tile {
    padding: 10px 8px;
  }

  .host-group-card {
    padding: 12px;
  }

  .folder-group {
    padding: 8px;
  }

  .agent-row {
    flex-wrap: wrap;
    gap: 8px;
  }
}
</style>

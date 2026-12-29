<script setup lang="ts">
import { computed, nextTick, onActivated, onDeactivated, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { compareSessionStatus } from '@/utils/sessionOrder';
import { shouldTriggerHoverRenameKey } from '@/utils/hoverRenameShortcut';
import {
  filterUsedApiSpendSegments,
  filterUsedLimitWindows,
  formatUsageWindowTag,
} from '@/utils/usageLimits';
import {
  formatKind,
  type AgentRuntime,
  type AgentTranscriptMessage,
  type ApprovalItem,
  type ClawtreeStatus,
  type DecideApprovalRequest,
  type GitStatusResponse,
  type InfraSnapshot,
  type IntegrationUsageSummary,
  type ManagedInfraSpec,
  type Project,
  type ProviderIntegration,
  type ServerEvent,
  type TaskItem,
  type UsageLimitWindow,
} from '@/types/protocol';
import AeProviderLogo from '@/components/AeProviderLogo.vue';
import AeApprovalCard from '@/components/AeApprovalCard.vue';
import AeDrawer from '@/components/AeDrawer.vue';
import {
  buildProjectContextMenu,
  copyTextWithToast,
  openContextMenu,
  type ContextMenuItem,
} from '@/composables/useContextMenu';

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

// ============================================================================
// Customizable & Pinnable Widget Layout (persisted in localStorage)
// ============================================================================

type WidgetId = 'agents' | 'stations' | 'queue' | 'git' | 'quotas' | 'activity';

interface WidgetConfig {
  id: WidgetId;
  title: string;
  description: string;
  visible: boolean;
  span: 'half' | 'full';
}

const LAYOUT_STORAGE_KEY = 'metrodeck.dashboard.layout.v1';

const DEFAULT_WIDGETS: WidgetConfig[] = [
  {
    id: 'stations',
    title: 'Homelab & Machines',
    description: 'Live CPU, RAM, Disk, GPU, temperature, UPS power & quick host controls',
    visible: true,
    span: 'half',
  },
  {
    id: 'agents',
    title: 'Active Agents',
    description: 'Working & needs-input agent sessions with live turn output and inline reply',
    visible: true,
    span: 'half',
  },
  {
    id: 'queue',
    title: 'Action Queue',
    description: 'Pending code reviews, tool approvals, and open tasks across projects',
    visible: true,
    span: 'half',
  },
  {
    id: 'git',
    title: 'Git Pulse & Activity',
    description: 'Branch state, uncommitted changes, ahead/behind counts, and 1-click sync',
    visible: true,
    span: 'half',
  },
  {
    id: 'quotas',
    title: 'AI Quotas & Spend',
    description: '5h/7d subscription usage windows, reset countdowns, and API spend bar',
    visible: true,
    span: 'half',
  },
  {
    id: 'activity',
    title: 'Live Activity',
    description: 'Real-time agent, git, approval, and machine events',
    visible: true,
    span: 'half',
  },
];

function loadWidgetLayout(): WidgetConfig[] {
  try {
    const raw = localStorage.getItem(LAYOUT_STORAGE_KEY);
    if (!raw) return DEFAULT_WIDGETS.map((w) => ({ ...w }));
    const parsed = JSON.parse(raw) as Array<Partial<WidgetConfig>>;
    if (!Array.isArray(parsed)) return DEFAULT_WIDGETS.map((w) => ({ ...w }));
    const byId = new Map(DEFAULT_WIDGETS.map((w) => [w.id, w]));
    const seen = new Set<WidgetId>();
    const out: WidgetConfig[] = [];
    for (const item of parsed) {
      if (!item.id || !byId.has(item.id) || seen.has(item.id)) continue;
      const base = byId.get(item.id)!;
      seen.add(item.id);
      out.push({
        ...base,
        visible: typeof item.visible === 'boolean' ? item.visible : base.visible,
        span: item.span === 'full' ? 'full' : 'half',
      });
    }
    for (const base of DEFAULT_WIDGETS) {
      if (!seen.has(base.id)) out.push({ ...base });
    }
    return out;
  } catch {
    return DEFAULT_WIDGETS.map((w) => ({ ...w }));
  }
}

const widgets = ref<WidgetConfig[]>(loadWidgetLayout());
const showCustomize = ref(false);

watch(
  widgets,
  (val) => {
    try {
      localStorage.setItem(
        LAYOUT_STORAGE_KEY,
        JSON.stringify(val.map((w) => ({ id: w.id, visible: w.visible, span: w.span })))
      );
    } catch {
      // ignore storage quota errors
    }
  },
  { deep: true }
);

const visibleWidgets = computed(() => widgets.value.filter((w) => w.visible));

function toggleWidgetVisible(id: WidgetId) {
  const target = widgets.value.find((w) => w.id === id);
  if (!target) return;
  if (target.visible && visibleWidgets.value.length <= 1) {
    app.addToast('info', 'Keep at least one widget pinned on the Dashboard');
    return;
  }
  target.visible = !target.visible;
}

function toggleWidgetSpan(id: WidgetId) {
  const target = widgets.value.find((w) => w.id === id);
  if (!target) return;
  target.span = target.span === 'full' ? 'half' : 'full';
}

function moveWidget(index: number, delta: -1 | 1) {
  const nextIdx = index + delta;
  if (nextIdx < 0 || nextIdx >= widgets.value.length) return;
  const copy = [...widgets.value];
  const [moved] = copy.splice(index, 1);
  copy.splice(nextIdx, 0, moved);
  widgets.value = copy;
}

function resetWidgetLayout() {
  widgets.value = DEFAULT_WIDGETS.map((w) => ({ ...w }));
}

// ============================================================================
// Core Lookups & Live Clock
// ============================================================================

const nowTick = ref(Date.now());
const searchQuery = ref('');
const searchInputEl = ref<HTMLInputElement | null>(null);
const refreshingAll = ref(false);

const projectMap = computed(() => {
  const m = new Map<string, Project>();
  for (const p of app.projects) m.set(p.id, p);
  return m;
});

const integrationMap = computed(() => {
  const m = new Map<string, ProviderIntegration>();
  for (const i of app.integrations) m.set(i.id, i);
  return m;
});

const subscriptionByIntegrationId = computed(() => {
  const m = new Map<string, IntegrationUsageSummary>();
  for (const s of app.usageSummary?.subscriptions ?? []) {
    m.set(s.integration_id, s);
  }
  return m;
});

function formatRelative(iso?: string | null): string {
  if (!iso) return '--';
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return '--';
  const diffSec = Math.max(0, Math.floor((nowTick.value - ts) / 1000));
  if (diffSec < 45) return 'just now';
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}

function formatCountdown(iso?: string | null): string {
  if (!iso) return '';
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return '';
  const diffSec = Math.floor((ts - nowTick.value) / 1000);
  if (diffSec <= 0) return 'resetting';
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ${mins % 60}m`;
  const days = Math.floor(hrs / 24);
  return `${days}d ${hrs % 24}h`;
}

function formatUptime(sec?: number | null): string {
  if (sec == null || sec <= 0) return '--';
  const d = Math.floor(sec / 86400);
  const h = Math.floor((sec % 86400) / 3600);
  const m = Math.floor((sec % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}

function formatGbFromMb(mb?: number | null): string {
  if (mb == null) return '--';
  return (mb / 1024).toFixed(1);
}

// ============================================================================
// Widget 1: Homelab & Station Telemetry
// ============================================================================

interface StationGpuInfo {
  name: string;
  utilPct: number | null;
  memUsedMb: number | null;
  memTotalMb: number | null;
  tempC: number | null;
}

interface UnifiedStationCard {
  id: string;
  name: string;
  health: string;
  mode: string;
  version: string | null;
  endpoint: string;
  hasTailscale: boolean;
  hasNetbird: boolean;
  hasLan: boolean;
  isManaged: boolean;
  canPowerControl: boolean;
  cpuPct: number | null;
  memUsedMb: number | null;
  memTotalMb: number | null;
  memPct: number | null;
  diskUsedGb: number | null;
  diskTotalGb: number | null;
  diskPct: number | null;
  tempC: number | null;
  uptimeSec: number | null;
  activeVms: number | null;
  gpus: StationGpuInfo[];
  ups: InfraSnapshot['ups'] | null;
  alerts: string[];
  observedAt: string | null;
}

function parseGpusFromExtra(extra: unknown): StationGpuInfo[] {
  if (!extra || typeof extra !== 'object' || Array.isArray(extra)) return [];
  const raw = (extra as Record<string, unknown>).gpus;
  if (!Array.isArray(raw)) return [];
  return raw
    .filter((g): g is Record<string, unknown> => Boolean(g && typeof g === 'object'))
    .map((g) => ({
      name: String(g.name ?? 'GPU'),
      utilPct: typeof g.utilization_pct === 'number' ? g.utilization_pct : null,
      memUsedMb: typeof g.memory_used_mb === 'number' ? g.memory_used_mb : null,
      memTotalMb: typeof g.memory_total_mb === 'number' ? g.memory_total_mb : null,
      tempC: typeof g.temperature_c === 'number' ? g.temperature_c : null,
    }));
}

const unifiedStations = computed<UnifiedStationCard[]>(() => {
  const snapById = new Map<string, InfraSnapshot>();
  for (const snap of app.infraNodes) {
    snapById.set(snap.node_id, snap);
  }
  const seen = new Set<string>();
  const out: UnifiedStationCard[] = [];

  for (const inf of app.managedInfras) {
    seen.add(inf.id);
    const snap = snapById.get(inf.id);
    const c = snap?.compute;
    const memPct =
      c?.memory_used_mb != null && c?.memory_total_mb
        ? Math.min(100, Math.round((c.memory_used_mb / c.memory_total_mb) * 100))
        : null;
    const diskPct =
      c?.disk_used_gb != null && c?.disk_total_gb
        ? Math.min(100, Math.round((c.disk_used_gb / c.disk_total_gb) * 100))
        : null;

    out.push({
      id: inf.id,
      name: inf.name,
      health: snap?.health ?? inf.health,
      mode:
        inf.mode === 'control_plane'
          ? 'Control Plane'
          : inf.mode === 'local_hosted'
            ? 'Local Host'
            : 'Host Node',
      version: inf.version ?? null,
      endpoint: inf.endpoint,
      hasTailscale: Boolean(inf.endpoints?.some((e) => e.kind === 'tailscale')),
      hasNetbird: Boolean(inf.endpoints?.some((e) => e.kind === 'netbird')),
      hasLan: Boolean(inf.endpoints?.some((e) => e.kind === 'lan')),
      isManaged: true,
      canPowerControl: inf.mode !== 'local_hosted' && inf.id !== 'local-pc',
      cpuPct: c?.cpu_usage_pct ?? null,
      memUsedMb: c?.memory_used_mb ?? null,
      memTotalMb: c?.memory_total_mb ?? null,
      memPct,
      diskUsedGb: c?.disk_used_gb ?? null,
      diskTotalGb: c?.disk_total_gb ?? null,
      diskPct,
      tempC: c?.temperature_c ?? null,
      uptimeSec: c?.uptime_sec ?? null,
      activeVms: c?.active_vms ?? null,
      gpus: parseGpusFromExtra(snap?.extra),
      ups: snap?.ups ?? null,
      alerts: snap?.alerts ?? [],
      observedAt: snap?.observed_at ?? inf.last_seen_at ?? null,
    });
  }

  for (const snap of app.infraNodes) {
    if (seen.has(snap.node_id)) continue;
    const c = snap.compute;
    const memPct =
      c?.memory_used_mb != null && c?.memory_total_mb
        ? Math.min(100, Math.round((c.memory_used_mb / c.memory_total_mb) * 100))
        : null;
    const diskPct =
      c?.disk_used_gb != null && c?.disk_total_gb
        ? Math.min(100, Math.round((c.disk_used_gb / c.disk_total_gb) * 100))
        : null;
    out.push({
      id: snap.node_id,
      name: snap.name,
      health: snap.health,
      mode: formatKind(snap.kind).replace(/_/g, ' '),
      version: null,
      endpoint: '',
      hasTailscale: false,
      hasNetbird: false,
      hasLan: true,
      isManaged: false,
      canPowerControl: false,
      cpuPct: c?.cpu_usage_pct ?? null,
      memUsedMb: c?.memory_used_mb ?? null,
      memTotalMb: c?.memory_total_mb ?? null,
      memPct,
      diskUsedGb: c?.disk_used_gb ?? null,
      diskTotalGb: c?.disk_total_gb ?? null,
      diskPct,
      tempC: c?.temperature_c ?? null,
      uptimeSec: c?.uptime_sec ?? null,
      activeVms: c?.active_vms ?? null,
      gpus: parseGpusFromExtra(snap.extra),
      ups: snap.ups ?? null,
      alerts: snap.alerts ?? [],
      observedAt: snap.observed_at,
    });
  }

  const q = searchQuery.value.trim().toLowerCase();
  const filtered = q
    ? out.filter((s) => `${s.name} ${s.mode} ${s.endpoint}`.toLowerCase().includes(q))
    : out;

  return filtered.sort((a, b) => {
    const score = (h: string) =>
      h === 'critical' ? 0 : h === 'warning' ? 1 : h === 'healthy' ? 2 : 3;
    return score(a.health) - score(b.health);
  });
});

const healthyStationCount = computed(
  () => unifiedStations.value.filter((s) => s.health === 'healthy').length
);

const busyStationId = ref<string | null>(null);
const confirmRebootId = ref<string | null>(null);

async function probeStation(id: string) {
  busyStationId.value = id;
  try {
    await app.probeManagedInfra(id);
  } catch (err) {
    app.addToast('danger', 'Machine probe failed', String(err));
  } finally {
    busyStationId.value = null;
  }
}

async function rebootStation(id: string) {
  if (confirmRebootId.value !== id) {
    confirmRebootId.value = id;
    setTimeout(() => {
      if (confirmRebootId.value === id) confirmRebootId.value = null;
    }, 5000);
    return;
  }
  confirmRebootId.value = null;
  busyStationId.value = id;
  try {
    await app.infraPowerAction(id, 'reboot', { reason: 'Dashboard quick reboot' });
  } catch (err) {
    app.addToast('danger', 'Reboot failed', String(err));
  } finally {
    busyStationId.value = null;
  }
}

function meterTone(pct?: number | null): 'rose' | 'amber' | 'emerald' {
  if (pct == null) return 'emerald';
  if (pct >= 88) return 'rose';
  if (pct >= 72) return 'amber';
  return 'emerald';
}

// ============================================================================
// Widget 2: Active Agents & Live Output (Hides Idle Noise by Default)
// ============================================================================

interface FleetAgent {
  key: string;
  entityId?: string;
  clawtreeName?: string;
  label: string;
  runtime: string;
  status: ClawtreeStatus;
  rawStatus: string;
  projectId: string | null;
  projectName: string;
  integrationId?: string | null;
  updatedAt?: string;
}

interface TranscriptSnippetState {
  loading: boolean;
  messages: AgentTranscriptMessage[];
  lastRole: 'assistant' | 'tool' | 'user' | 'empty';
  lastToolName?: string;
  lastText: string;
  lastModel?: string | null;
  lastAt?: string | null;
  turnCount: number;
  fetchedAt: number;
}

function mapEntityStatusToClawtree(s: string): ClawtreeStatus {
  if (s === 'working' || s === 'provisioning') return 'working';
  if (s === 'needs_input' || s === 'error') return 'needs_input';
  return 'idle';
}

const showIdleAgents = ref(false);
const agentProjectFilter = ref<string>('all');
const snippets = reactive<Record<string, TranscriptSnippetState>>({});
const expandedPeeks = ref<Set<string>>(new Set());
const promptOpenKey = ref<string | null>(null);
const promptDrafts = reactive<Record<string, string>>({});
const sendingPromptKey = ref<string | null>(null);
const busyAgentKeys = ref<Set<string>>(new Set());
const openMenuKey = ref<string | null>(null);
const confirmShutdownKey = ref<string | null>(null);

const allFleetAgents = computed<FleetAgent[]>(() => {
  const out: FleetAgent[] = [];
  const seenEntityIds = new Set<string>();
  const seenClawtreeKeys = new Set<string>();

  for (const a of app.agents) {
    const ct = app.clawtreeSessions.find((c) => c.entity_id === a.entity_id);
    const displayLabel = a.name?.trim() || ct?.nickname || a.clawtree_session || a.entity_id;
    const pid = a.project_id ?? ct?.project_id ?? null;
    const proj = pid ? projectMap.value.get(pid) : undefined;
    seenEntityIds.add(a.entity_id);
    if (ct) seenClawtreeKeys.add(ct.name);
    if (a.clawtree_session) seenClawtreeKeys.add(a.clawtree_session);

    out.push({
      key: `agent:${a.entity_id}`,
      entityId: a.entity_id,
      clawtreeName: ct?.name ?? a.clawtree_session ?? undefined,
      label: displayLabel,
      runtime: formatKind(a.runtime),
      status: ct?.status ?? mapEntityStatusToClawtree(a.status),
      rawStatus: a.status,
      projectId: pid,
      projectName: proj?.name ?? 'Unassigned',
      integrationId: a.integration_id ?? null,
      updatedAt: a.updated_at,
    });
  }

  for (const c of app.clawtreeSessions) {
    if (c.entity_id && seenEntityIds.has(c.entity_id)) continue;
    if (seenClawtreeKeys.has(c.name)) continue;
    const pid = c.project_id ?? null;
    const proj = pid ? projectMap.value.get(pid) : undefined;
    out.push({
      key: `ct:${c.name}`,
      entityId: c.entity_id ?? undefined,
      clawtreeName: c.name,
      label: c.nickname || c.name,
      runtime: c.agent,
      status: c.status,
      rawStatus: c.status,
      projectId: pid,
      projectName: proj?.name ?? 'Unassigned',
    });
  }

  // Grouped by machine, then by name — an order that does not move. Sorting by status made the
  // list reshuffle every time a session started or finished work, and sorting by `updatedAt`
  // after it does the same thing more slowly: both move the row you were reaching for.
  const stableCompare = (a: FleetAgent, b: FleetAgent) =>
    a.projectName.localeCompare(b.projectName) || a.label.localeCompare(b.label) ||
    a.key.localeCompare(b.key);

  if (!settings.sortSessionsByStatus) {
    return out.sort(stableCompare);
  }

  return out.sort((a, b) => {
    const byStatus = compareSessionStatus(a.status, b.status);
    if (byStatus !== 0) return byStatus;
    const ta = a.updatedAt ? Date.parse(a.updatedAt) : 0;
    const tb = b.updatedAt ? Date.parse(b.updatedAt) : 0;
    if (ta !== tb) return tb - ta;
    return stableCompare(a, b);
  });
});

const fleetCounts = computed(() => {
  let needsInput = 0;
  let working = 0;
  let idle = 0;
  for (const a of allFleetAgents.value) {
    if (a.status === 'needs_input') needsInput++;
    else if (a.status === 'working' || a.status === 'waiting_on_subagents') working++;
    else idle++;
  }
  return { total: allFleetAgents.value.length, needsInput, working, idle };
});

const activeAgentsList = computed(() =>
  allFleetAgents.value.filter((a) => a.status !== 'idle')
);

const displayedAgents = computed<FleetAgent[]>(() => {
  const q = searchQuery.value.trim().toLowerCase();
  const base =
    showIdleAgents.value || activeAgentsList.value.length === 0
      ? allFleetAgents.value
      : activeAgentsList.value;

  return base.filter((a) => {
    if (agentProjectFilter.value !== 'all' && a.projectId !== agentProjectFilter.value) {
      return false;
    }
    if (q) {
      const snip = a.entityId ? snippets[a.entityId]?.lastText ?? '' : '';
      const hay = `${a.label} ${a.projectName} ${a.runtime} ${snip}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
});

function cleanSnippetText(raw: string): string {
  if (!raw) return '';
  let text = raw.trim();
  if (text.startsWith('[Spec Context')) {
    const idx = text.indexOf('\n\n');
    if (idx !== -1) text = text.slice(idx + 2).trim();
  }
  return text
    .replace(/```[\s\S]*?```/g, '[code]')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/^#+\s+/gm, '')
    .replace(/^>\s*/gm, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function summarizeTranscript(
  messages: AgentTranscriptMessage[]
): Omit<TranscriptSnippetState, 'loading' | 'fetchedAt'> {
  if (!messages.length) {
    return {
      messages: [],
      lastRole: 'empty',
      lastText: '',
      lastModel: null,
      lastAt: null,
      turnCount: 0,
    };
  }
  let lastModel: string | null = null;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i].model) {
      lastModel = messages[i].model ?? null;
      break;
    }
  }
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    const cleaned = cleanSnippetText(m.text || '');
    if (cleaned) {
      return {
        messages: messages.slice(-5),
        lastRole: m.role === 'user' ? 'user' : 'assistant',
        lastText: cleaned,
        lastModel,
        lastAt: m.created_at ?? null,
        turnCount: messages.length,
      };
    }
    if (m.tool_calls && m.tool_calls.length > 0) {
      const tc = m.tool_calls[m.tool_calls.length - 1];
      return {
        messages: messages.slice(-5),
        lastRole: 'tool',
        lastToolName: tc.name,
        lastText: tc.summary || tc.name,
        lastModel,
        lastAt: m.created_at ?? null,
        turnCount: messages.length,
      };
    }
  }
  return {
    messages: messages.slice(-5),
    lastRole: 'empty',
    lastText: '',
    lastModel,
    lastAt: messages[messages.length - 1]?.created_at ?? null,
    turnCount: messages.length,
  };
}

const lastFetchedSnippetVersion: Record<string, number> = {};

async function fetchAgentSnippet(entityId: string, force = false) {
  const existing = snippets[entityId];
  const currentVersion = app.transcriptVersions[entityId] ?? 0;
  if (!force && existing) {
    const age = Date.now() - existing.fetchedAt;
    if (age < 10_000) return;
    const liveSse = app.syncState === 'live_sse' && app.syncTransportMode === 'sse';
    const agent = app.agents.find((a) => a.entity_id === entityId);
    const isBusy =
      agent?.status === 'working' ||
      agent?.status === 'provisioning' ||
      agent?.status === 'waiting_on_subagents';
    if (liveSse && !isBusy && lastFetchedSnippetVersion[entityId] === currentVersion && age < 120_000) {
      return;
    }
  }
  snippets[entityId] = {
    ...(existing ?? {
      messages: [],
      lastRole: 'empty',
      lastText: '',
      turnCount: 0,
      fetchedAt: 0,
    }),
    loading: !existing,
  };
  const startQueueSeq = app.getQueueMutationSeq(entityId);
  try {
    const res = await app.getAgentTranscript(entityId, { limit: 12 });
    if (Array.isArray(res.queued_prompts) && app.getQueueMutationSeq(entityId) === startQueueSeq) {
      app.setAgentQueue(entityId, res.queued_prompts);
    }
    const summary = summarizeTranscript(res.messages ?? []);
    lastFetchedSnippetVersion[entityId] = app.transcriptVersions[entityId] ?? currentVersion;
    snippets[entityId] = { ...summary, loading: false, fetchedAt: Date.now() };
  } catch {
    snippets[entityId] = {
      ...(snippets[entityId] ?? {
        messages: [],
        lastRole: 'empty',
        lastText: '',
        turnCount: 0,
      }),
      loading: false,
      fetchedAt: Date.now(),
    };
  }
}

async function refreshVisibleSnippets(force = false) {
  const ids = displayedAgents.value
    .map((a) => a.entityId)
    .filter((id): id is string => Boolean(id))
    .slice(0, 12);
  await Promise.allSettled(ids.map((id) => fetchAgentSnippet(id, force)));
}

function togglePeek(agent: FleetAgent) {
  const next = new Set(expandedPeeks.value);
  if (next.has(agent.key)) {
    next.delete(agent.key);
  } else {
    next.add(agent.key);
    if (agent.entityId) void fetchAgentSnippet(agent.entityId, true);
  }
  expandedPeeks.value = next;
}

function toggleQuickPrompt(agent: FleetAgent) {
  if (promptOpenKey.value === agent.key) {
    promptOpenKey.value = null;
    return;
  }
  promptOpenKey.value = agent.key;
  void nextTick(() => {
    const el = document.querySelector<HTMLTextAreaElement>(
      `textarea[data-quick-prompt="${agent.key}"]`
    );
    el?.focus();
  });
}

async function sendQuickPrompt(agent: FleetAgent) {
  const text = (promptDrafts[agent.key] ?? '').trim();
  if (!text || sendingPromptKey.value) return;
  sendingPromptKey.value = agent.key;
  try {
    if (agent.entityId) {
      await app.promptAgent(agent.entityId, { prompt: text });
    } else if (agent.clawtreeName) {
      await app.clawtreeSend({ to: agent.clawtreeName, message: text });
    }
    promptDrafts[agent.key] = '';
    promptOpenKey.value = null;
    if (agent.entityId) {
      setTimeout(() => void fetchAgentSnippet(agent.entityId!, true), 1200);
    }
  } catch (err) {
    app.addToast('danger', 'Prompt failed', err instanceof Error ? err.message : String(err));
  } finally {
    sendingPromptKey.value = null;
  }
}

function onQuickPromptKeydown(e: KeyboardEvent, agent: FleetAgent) {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    void sendQuickPrompt(agent);
  } else if (e.key === 'Escape') {
    promptOpenKey.value = null;
  }
}

function jumpToAgent(agent: FleetAgent, mode: 'chat' | 'tmux') {
  if (agent.projectId) app.setActiveProject(agent.projectId);
  void router.push({
    path: '/',
    query: {
      ...(agent.projectId ? { project: agent.projectId } : {}),
      agent: agent.entityId ?? agent.key,
      mode,
    },
  });
}

async function handleInterrupt(agent: FleetAgent) {
  if (!agent.entityId || busyAgentKeys.value.has(agent.key)) return;
  busyAgentKeys.value.add(agent.key);
  try {
    await app.interruptAgent(agent.entityId);
    setTimeout(() => void fetchAgentSnippet(agent.entityId!, true), 600);
  } catch (err) {
    app.addToast('danger', 'Interrupt failed', String(err));
  } finally {
    busyAgentKeys.value.delete(agent.key);
  }
}

async function handleFork(agent: FleetAgent) {
  openMenuKey.value = null;
  if (!agent.entityId || busyAgentKeys.value.has(agent.key)) return;
  busyAgentKeys.value.add(agent.key);
  try {
    const forked = await app.forkAgent(agent.entityId);
    void fetchAgentSnippet(forked.entity_id, true);
  } catch (err) {
    app.addToast('danger', 'Fork failed', String(err));
  } finally {
    busyAgentKeys.value.delete(agent.key);
  }
}

async function handleShutdown(agent: FleetAgent) {
  if (!agent.entityId) return;
  if (confirmShutdownKey.value !== agent.key) {
    confirmShutdownKey.value = agent.key;
    return;
  }
  openMenuKey.value = null;
  confirmShutdownKey.value = null;
  busyAgentKeys.value.add(agent.key);
  try {
    await app.shutdownAgent(agent.entityId);
  } catch (err) {
    app.addToast('danger', 'Shutdown failed', String(err));
  } finally {
    busyAgentKeys.value.delete(agent.key);
  }
}

function shortModelName(model?: string | null): string {
  if (!model) return '';
  return model.replace(/^models\//, '').replace(/^anthropic\//, '');
}

// ============================================================================
// Widget 3: Action Queue (Code Reviews, Approvals & Open Tasks)
// ============================================================================

const queueTab = ref<'all' | 'reviews' | 'tasks'>('all');
const inspectingApproval = ref<ApprovalItem | null>(null);
const busyApprovalId = ref<string | null>(null);
const busyTaskId = ref<string | null>(null);

const openTasks = computed<TaskItem[]>(() => {
  const prioOrder: Record<string, number> = { urgent: 0, high: 1, medium: 2, low: 3 };
  const statusOrder: Record<string, number> = { in_progress: 0, review: 1, todo: 2, blocked: 3 };
  const q = searchQuery.value.trim().toLowerCase();
  return app.tasks
    .filter((t) => t.status !== 'done' && t.status !== 'cancelled')
    .filter((t) => {
      if (!q) return true;
      const projName = projectMap.value.get(t.project_id)?.name ?? '';
      return `${t.title} ${t.description} ${projName}`.toLowerCase().includes(q);
    })
    .sort((a, b) => {
      const sa = statusOrder[a.status] ?? 4;
      const sb = statusOrder[b.status] ?? 4;
      if (sa !== sb) return sa - sb;
      const pa = prioOrder[a.priority] ?? 4;
      const pb = prioOrder[b.priority] ?? 4;
      return pa - pb;
    });
});

const filteredApprovals = computed<ApprovalItem[]>(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return app.pendingApprovals.filter((a) => {
    if (!q) return true;
    return `${a.title} ${a.summary} ${a.target ?? ''}`.toLowerCase().includes(q);
  });
});

const totalQueueCount = computed(() => app.pendingApprovals.length + openTasks.value.length);

function queuedCommandForApproval(approvalId: string): string | undefined {
  return app.outbox.find(
    (e) =>
      e.command.action.type === 'decide_approval' &&
      e.command.action.approval_id === approvalId
  )?.command.command_id;
}

async function quickDecideApproval(item: ApprovalItem, approve: boolean) {
  busyApprovalId.value = item.id;
  try {
    await app.decideApproval(item.id, { approve });
  } catch (err) {
    app.addToast('danger', 'Decision failed', String(err));
  } finally {
    busyApprovalId.value = null;
  }
}

async function handleDrawerDecide(payload: {
  approvalId: string;
  decision: DecideApprovalRequest;
}) {
  await app.decideApproval(payload.approvalId, payload.decision);
  inspectingApproval.value = null;
}

async function completeTask(task: TaskItem) {
  busyTaskId.value = task.id;
  try {
    await app.updateTask(task.id, { status: 'done' });
  } catch (err) {
    app.addToast('danger', 'Failed to update task', String(err));
  } finally {
    busyTaskId.value = null;
  }
}

// ============================================================================
// Widget 4: Git Repo Pulse & Activity
// ============================================================================

const gitStatusByProject = reactive<Record<string, GitStatusResponse | null>>({});
const loadingGit = ref(false);
const busyGitKey = ref<string | null>(null);
const expandedDirtyRepoKey = ref<string | null>(null);

interface GitRepoPulseItem {
  key: string;
  projectId: string;
  projectName: string;
  repoLabel: string;
  resourceId?: string | null;
  branch: string;
  ahead: number;
  behind: number;
  dirty: boolean;
  changedFiles: string[];
  lastCommit: string | null;
  error: string | null;
}

const gitRepoPulses = computed<GitRepoPulseItem[]>(() => {
  const out: GitRepoPulseItem[] = [];
  for (const p of app.projects) {
    const st = gitStatusByProject[p.id];
    if (!st || !st.configured) continue;
    if (st.repos && st.repos.length > 0) {
      for (const r of st.repos) {
        out.push({
          key: `${p.id}:${r.resource_id ?? r.local_path ?? r.label}`,
          projectId: p.id,
          projectName: p.name,
          repoLabel: r.label || p.name,
          resourceId: r.resource_id ?? null,
          branch: r.branch || 'HEAD',
          ahead: r.ahead ?? 0,
          behind: r.behind ?? 0,
          dirty: Boolean(r.dirty),
          changedFiles: r.changed_files ?? [],
          lastCommit: r.last_commit ?? null,
          error: r.error ?? null,
        });
      }
    } else {
      out.push({
        key: `${p.id}:primary`,
        projectId: p.id,
        projectName: p.name,
        repoLabel: p.name,
        resourceId: null,
        branch: st.branch || 'HEAD',
        ahead: st.ahead ?? 0,
        behind: st.behind ?? 0,
        dirty: Boolean(st.dirty),
        changedFiles: st.changed_files ?? [],
        lastCommit: st.last_commit ?? null,
        error: st.error ?? null,
      });
    }
  }
  const q = searchQuery.value.trim().toLowerCase();
  const filtered = q
    ? out.filter((r) =>
        `${r.projectName} ${r.repoLabel} ${r.branch} ${r.lastCommit ?? ''}`.toLowerCase().includes(q)
      )
    : out;

  return filtered.sort((a, b) => {
    const scoreA = (a.dirty ? 0 : 2) + (a.behind > 0 || a.ahead > 0 ? 0 : 1);
    const scoreB = (b.dirty ? 0 : 2) + (b.behind > 0 || b.ahead > 0 ? 0 : 1);
    return scoreA - scoreB;
  });
});

let lastGitFetchByProject: Record<string, number> = {};
let inFlightGitStatuses: Promise<void> | null = null;
const GIT_STATUS_TTL_MS = 30_000;

async function fetchAllGitStatuses(force = false) {
  if (inFlightGitStatuses) return inFlightGitStatuses;
  const isForce = force === true;
  const now = Date.now();
  const projectsToFetch = app.projects.filter(
    (p) => isForce || !lastGitFetchByProject[p.id] || now - lastGitFetchByProject[p.id] >= GIT_STATUS_TTL_MS
  );
  if (projectsToFetch.length === 0) return;
  loadingGit.value = true;
  let run!: Promise<void>;
  run = (async () => {
    try {
      const queue = [...projectsToFetch];
      const workers = Array.from({ length: Math.min(2, queue.length) }, async () => {
        while (queue.length > 0) {
          const p = queue.shift();
          if (!p) break;
          try {
            gitStatusByProject[p.id] = await app.projectGitStatus(p.id);
          } catch {
            gitStatusByProject[p.id] = null;
          } finally {
            lastGitFetchByProject[p.id] = Date.now();
          }
        }
      });
      await Promise.allSettled(workers);
    } finally {
      loadingGit.value = false;
      if (inFlightGitStatuses === run) inFlightGitStatuses = null;
    }
  })();
  inFlightGitStatuses = run;
  return run;
}

async function runRepoGitAction(repo: GitRepoPulseItem, op: 'fetch' | 'pull' | 'push') {
  busyGitKey.value = `${repo.key}:${op}`;
  try {
    const req = repo.resourceId ? { resource_id: repo.resourceId } : {};
    if (op === 'fetch') await app.projectGitFetch(repo.projectId, req);
    else if (op === 'pull') await app.projectGitPull(repo.projectId, req);
    else await app.projectGitPush(repo.projectId, req);
    gitStatusByProject[repo.projectId] = await app.projectGitStatus(repo.projectId);
  } catch (err) {
    app.addToast('danger', `Git ${op} failed`, String(err));
  } finally {
    busyGitKey.value = null;
  }
}

function openProjectIn(projectId: string, path: '/' | '/projects' | '/git' | '/code') {
  app.setActiveProject(projectId);
  void router.push(path);
}

// ============================================================================
// Widget 5: AI Quotas & Spend
// ============================================================================

const subscriptions = computed(() => app.usageSummary?.subscriptions ?? []);
const apiCostBar = computed(() => app.usageSummary?.api_cost_bar ?? null);

function activeWindowsForSub(sub: IntegrationUsageSummary): UsageLimitWindow[] {
  if (sub.windows && sub.windows.length > 0) return sub.windows;
  const out: UsageLimitWindow[] = [];
  if (sub.session_window) out.push(sub.session_window);
  if (sub.weekly_window) out.push(sub.weekly_window);
  return out;
}

function visibleWindowsForSub(sub: IntegrationUsageSummary): UsageLimitWindow[] {
  return filterUsedLimitWindows(activeWindowsForSub(sub));
}

const usedApiSpendSegments = computed(() =>
  filterUsedApiSpendSegments(apiCostBar.value?.segments ?? [])
);

function maxUsedPctForSub(sub: IntegrationUsageSummary): number {
  const wins = activeWindowsForSub(sub);
  return wins.length ? Math.max(...wins.map((w) => w.used_pct)) : 0;
}

const highQuotaSubs = computed(() =>
  subscriptions.value.filter((s) => maxUsedPctForSub(s) >= 85)
);

function quotaBarColor(pct: number): string {
  if (pct >= 92) return 'var(--ae-rose-fg)';
  if (pct >= 75) return 'var(--ae-amber-fg)';
  return 'var(--ae-emerald-fg)';
}

function shortAccountLabel(label?: string | null, fallback?: string): string {
  const raw = (label || fallback || '').trim();
  if (!raw) return 'Account';
  return raw.replace(/\s*\([^)]*\)\s*$/, '').trim() || raw;
}

function windowLabel(w: UsageLimitWindow): string {
  return formatUsageWindowTag(w);
}

// ============================================================================
// Widget 6: Live Activity Feed
// ============================================================================

const activityFilter = ref<'all' | 'agents' | 'git' | 'infra'>('all');

function classifyEvent(
  ev: ServerEvent
): {
  title: string;
  category: 'agents' | 'git' | 'infra' | 'other';
  tone: 'blue' | 'emerald' | 'amber' | 'rose' | 'muted';
} {
  const payload =
    ev.payload && typeof ev.payload === 'object' && !Array.isArray(ev.payload)
      ? (ev.payload as Record<string, unknown>)
      : {};
  const agent = ev.entity_id
    ? allFleetAgents.value.find((a) => a.entityId === ev.entity_id)
    : undefined;
  const who = agent?.label ?? (ev.entity_id ? ev.entity_id.slice(0, 14) : '');

  if (ev.event_type.startsWith('git.') || ev.event_type.includes('code_review')) {
    return {
      title: `${ev.event_type.replace(/\./g, ' ')}${payload.branch ? ` (${String(payload.branch)})` : ''}`,
      category: 'git',
      tone: 'emerald',
    };
  }
  if (ev.event_type.startsWith('infra.') || ev.event_type.startsWith('local_infra.')) {
    return {
      title: `${String(payload.name ?? who ?? 'Machine')}: ${ev.event_type.replace('infra.', '')}`,
      category: 'infra',
      tone: String(payload.health ?? '') === 'offline' ? 'rose' : 'emerald',
    };
  }
  switch (ev.event_type) {
    case 'agent.status_changed': {
      const st = String(payload.status ?? '');
      if (st === 'working') return { title: `${who || 'Agent'} started working`, category: 'agents', tone: 'blue' };
      if (st === 'needs_input') return { title: `${who || 'Agent'} needs input`, category: 'agents', tone: 'amber' };
      if (st === 'idle') return { title: `${who || 'Agent'} finished turn`, category: 'agents', tone: 'emerald' };
      if (st === 'error') return { title: `${who || 'Agent'} errored`, category: 'agents', tone: 'rose' };
      return { title: `${who || 'Agent'} -> ${st || 'updated'}`, category: 'agents', tone: 'muted' };
    }
    case 'agent.spawned':
      return { title: `Spawned ${String(payload.name ?? who ?? 'agent')}`, category: 'agents', tone: 'blue' };
    case 'agent.prompted':
      return { title: `Prompted ${who || 'agent'}`, category: 'agents', tone: 'blue' };
    case 'agent.shutdown':
      return { title: `Shut down ${who || 'agent'}`, category: 'agents', tone: 'muted' };
    case 'approval.created':
      return { title: `Review requested: ${String(payload.title ?? '')}`, category: 'other', tone: 'amber' };
    case 'approval.decided':
      return { title: `Approval ${payload.approved ? 'approved' : 'denied'}`, category: 'other', tone: 'emerald' };
    case 'task.created':
      return { title: `Task created: ${String(payload.title ?? '')}`, category: 'other', tone: 'blue' };
    case 'task.updated':
      return { title: `Task updated: ${String(payload.title ?? ev.entity_id ?? '')}`, category: 'other', tone: 'emerald' };
    default:
      return { title: `${ev.event_type}${who ? ` · ${who}` : ''}`, category: 'other', tone: 'muted' };
  }
}

const filteredActivity = computed(() =>
  app.eventLog
    .slice(0, 30)
    .map((ev) => ({
      seq: ev.seq,
      createdAt: ev.created_at,
      ...classifyEvent(ev),
    }))
    .filter((item) => activityFilter.value === 'all' || item.category === activityFilter.value)
    .slice(0, 14)
);

// ============================================================================
// Spawn Agent Modal
// ============================================================================

const showSpawnModal = ref(false);
const spawning = ref(false);
const spawnForm = reactive({
  project_id: '',
  name: '',
  runtime: 'claude' as 'claude' | 'agy' | 'codex' | 'custom',
  customRuntime: '',
  role: 'worker',
  integration_id: '',
  workspace_seed: '',
  initial_prompt: '',
});

function compatibleIntegrationsForRuntime(runtime: string): ProviderIntegration[] {
  const r = runtime.toLowerCase();
  return app.integrations.filter((i) => {
    if (i.status === 'disconnected') return false;
    if (r.includes('claude')) return i.provider === 'anthropic';
    if (r.includes('codex')) return i.provider === 'openai';
    if (r.includes('agy') || r.includes('gemini')) return i.provider === 'gemini';
    return true;
  });
}

const spawnCompatibleIntegrations = computed(() =>
  compatibleIntegrationsForRuntime(spawnForm.runtime)
);

watch(
  () => spawnForm.project_id,
  (pid) => {
    const p = pid ? projectMap.value.get(pid) : undefined;
    if (p?.workspace_seed) spawnForm.workspace_seed = p.workspace_seed;
  }
);

function openSpawnModal(projectId?: string | null) {
  const targetPid = projectId ?? app.activeProject?.id ?? app.projects[0]?.id ?? '';
  spawnForm.project_id = targetPid;
  const proj = targetPid ? projectMap.value.get(targetPid) : undefined;
  spawnForm.workspace_seed = proj?.workspace_seed ?? '';
  spawnForm.name = '';
  spawnForm.initial_prompt = '';
  const compat = spawnCompatibleIntegrations.value;
  const def = compat.find((i) => i.is_default) ?? compat[0];
  spawnForm.integration_id = def?.id ?? '';
  showSpawnModal.value = true;
}

async function submitSpawn() {
  if (!spawnForm.name.trim() || spawning.value) return;
  spawning.value = true;
  try {
    const runtime: AgentRuntime =
      spawnForm.runtime === 'custom'
        ? { custom: spawnForm.customRuntime.trim() || 'agent' }
        : spawnForm.runtime;
    await app.spawnAgent({
      name: spawnForm.name.trim(),
      runtime,
      role: spawnForm.role.trim() || 'worker',
      project_id: spawnForm.project_id || null,
      integration_id: spawnForm.integration_id || null,
      workspace_seed: spawnForm.workspace_seed.trim() || null,
      initial_prompt: spawnForm.initial_prompt.trim() || null,
    });
    showSpawnModal.value = false;
  } catch (err) {
    app.addToast('danger', 'Spawn failed', String(err));
  } finally {
    spawning.value = false;
  }
}

// ============================================================================
// Lifecycle, Refresh & Keyboard Shortcuts
// ============================================================================

async function handleFullRefresh() {
  if (refreshingAll.value) return;
  refreshingAll.value = true;
  try {
    await Promise.allSettled([
      app.refreshAll(true),
      app.refreshUsage(),
      fetchAllGitStatuses(),
      ...app.managedInfras
        .filter((i) => i.mode !== 'local_hosted' && i.id !== 'local-pc')
        .map((i) => app.probeManagedInfra(i.id)),
    ]);
    await refreshVisibleSnippets(true);
  } finally {
    refreshingAll.value = false;
  }
}

let isDashboardActive = true;

function onGlobalKeydown(e: KeyboardEvent) {
  if (!isDashboardActive) return;
  const hovered = hoveredAgent.value;
  if (
    shouldTriggerHoverRenameKey(e, {
      hasHoveredTarget: Boolean(hovered?.entityId),
      overlayOpen: Boolean(inspectingApproval.value) || showSpawnModal.value || app.commandPaletteOpen,
      alreadyRenaming: Boolean(renamingAgentId.value),
    }) &&
    hovered?.entityId
  ) {
    e.preventDefault();
    e.stopPropagation();
    startInlineAgentRename(hovered);
    return;
  }
  const tag = (e.target as HTMLElement | null)?.tagName;
  if (e.key === '/' && tag !== 'INPUT' && tag !== 'TEXTAREA' && tag !== 'SELECT') {
    e.preventDefault();
    searchInputEl.value?.focus();
  } else if (e.key === 'Escape') {
    if (renamingAgentId.value) {
      cancelInlineAgentRename();
      return;
    }
    openMenuKey.value = null;
    showCustomize.value = false;
  }
}

function onDashboardWindowBlur() {
  hoveredAgent.value = null;
}

const hoveredAgent = ref<FleetAgent | null>(null);
function clearHoveredAgent(key: string) {
  if (hoveredAgent.value?.key === key) {
    hoveredAgent.value = null;
  }
}
const renamingAgentId = ref<string | null>(null);
const renameAgentDraft = ref('');
const renameAgentInputEl = ref<HTMLInputElement | HTMLInputElement[] | null>(null);
let renameAgentFinalized = false;

function startInlineAgentRename(agent: FleetAgent) {
  if (!agent.entityId) return;
  renamingAgentId.value = agent.entityId;
  renameAgentDraft.value = agent.label;
  renameAgentFinalized = false;
  void nextTick(() => {
    const raw = renameAgentInputEl.value;
    const el = Array.isArray(raw) ? raw[0] ?? null : raw;
    if (el) {
      el.focus();
      el.select();
    }
  });
}

function cancelInlineAgentRename() {
  renameAgentFinalized = true;
  renamingAgentId.value = null;
  renameAgentDraft.value = '';
}

async function commitInlineAgentRename(agent: FleetAgent) {
  if (renameAgentFinalized || !agent.entityId || renamingAgentId.value !== agent.entityId) return;
  renameAgentFinalized = true;
  const nextName = renameAgentDraft.value.trim();
  renamingAgentId.value = null;
  renameAgentDraft.value = '';
  if (!nextName || nextName === agent.label) return;
  try {
    await app.renameAgent(agent.entityId, nextName);
    app.addToast('success', 'Session renamed', nextName);
  } catch (err) {
    app.addToast('danger', 'Rename failed', err instanceof Error ? err.message : String(err));
  }
}

function onDocClick() {
  openMenuKey.value = null;
}

let clockTimer: number | null = null;
let snippetTimer: number | null = null;

function startDashboardTimers() {
  if (!clockTimer) {
    clockTimer = window.setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) return;
      nowTick.value = Date.now();
    }, 15_000);
  }
  if (!snippetTimer) {
    snippetTimer = window.setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) return;
      void refreshVisibleSnippets(false);
    }, 15_000);
  }
}

function stopDashboardTimers() {
  if (clockTimer) {
    window.clearInterval(clockTimer);
    clockTimer = null;
  }
  if (snippetTimer) {
    window.clearInterval(snippetTimer);
    snippetTimer = null;
  }
}

let hasCompletedInitialActivation = false;

onMounted(() => {
  void refreshVisibleSnippets(false);
  void fetchAllGitStatuses(false);
  void app.refreshUsage().catch(() => null);
  startDashboardTimers();
  window.addEventListener('keydown', onGlobalKeydown);
  window.addEventListener('blur', onDashboardWindowBlur);
  window.addEventListener('click', onDocClick);
});

onActivated(() => {
  isDashboardActive = true;
  if (!hasCompletedInitialActivation) {
    hasCompletedInitialActivation = true;
    return;
  }
  startDashboardTimers();
  void refreshVisibleSnippets(false);
  void fetchAllGitStatuses(false);
});

onDeactivated(() => {
  isDashboardActive = false;
  hoveredAgent.value = null;
  stopDashboardTimers();
});

onUnmounted(() => {
  isDashboardActive = false;
  hoveredAgent.value = null;
  stopDashboardTimers();
  window.removeEventListener('keydown', onGlobalKeydown);
  window.removeEventListener('blur', onDashboardWindowBlur);
  window.removeEventListener('click', onDocClick);
});

watch(
  () => app.projects.map((p) => p.id).join(','),
  () => {
    if (!isDashboardActive) return;
    void fetchAllGitStatuses();
  }
);

watch(
  () => displayedAgents.value.map((a) => a.entityId).join(','),
  () => {
    if (!isDashboardActive) return;
    void refreshVisibleSnippets(false);
  }
);

const criticalBannerItems = computed(() => {
  const items: Array<{ key: string; tone: 'rose' | 'amber'; label: string; detail: string; actionLabel: string; onAction: () => void }> = [];
  for (const ups of app.criticalUpsNodes) {
    items.push({
      key: `ups:${ups.node_id}`,
      tone: 'rose',
      label: ups.name,
      detail: `UPS ${ups.ups?.status ?? 'ALERT'} · ${ups.ups?.battery_charge_pct?.toFixed(0) ?? '--'}% battery`,
      actionLabel: 'Machines',
      onAction: () => void router.push('/infra'),
    });
  }
  for (const agent of allFleetAgents.value.filter((a) => a.status === 'needs_input')) {
    items.push({
      key: `input:${agent.key}`,
      tone: 'amber',
      label: agent.label,
      detail: `${agent.projectName} · Waiting for your reply`,
      actionLabel: 'Open Chat',
      onAction: () => jumpToAgent(agent, 'chat'),
    });
  }
  for (const sub of highQuotaSubs.value) {
    const pct = Math.round(maxUsedPctForSub(sub));
    items.push({
      key: `quota:${sub.integration_id}`,
      tone: pct >= 95 ? 'rose' : 'amber',
      label: shortAccountLabel(sub.account_label, sub.name),
      detail: `${pct}% quota used`,
      actionLabel: 'Limits',
      onAction: () => void router.push('/usage'),
    });
  }
  if (app.updateAvailable) {
    items.push({
      key: 'update:daemon',
      tone: 'amber',
      label: 'Update Available',
      detail: 'A newer MetroDeck version is ready',
      actionLabel: 'Updates',
      onAction: () => void router.push('/updates'),
    });
  }
  return items;
});

function openStationContextMenu(ev: MouseEvent, st: UnifiedStationCard) {
  const items: ContextMenuItem[] = [];
  if (st.isManaged) {
    items.push({
      id: 'probe',
      label: 'Probe Live Telemetry',
      icon: 'refresh',
      disabled: busyStationId.value === st.id,
      action: () => void probeStation(st.id),
    });
  }
  items.push(
    {
      id: 'ssh',
      label: 'Open SSH Terminal',
      icon: 'terminal',
      action: () => void router.push({ path: '/terminals', query: { open: '1' } }),
    },
    {
      id: 'machines',
      label: 'Manage in Machines',
      icon: 'settings',
      action: () => void router.push('/infra'),
    }
  );
  if (st.endpoint) {
    items.push({
      id: 'copy-endpoint',
      label: 'Copy Endpoint URL',
      icon: 'copy',
      separatorBefore: true,
      action: () => void copyTextWithToast(st.endpoint, 'Endpoint URL', app.addToast),
    });
  }
  if (st.canPowerControl) {
    items.push({
      id: 'reboot',
      label: confirmRebootId.value === st.id ? 'Confirm Machine Reboot' : 'Reboot Machine…',
      icon: 'power',
      danger: true,
      separatorBefore: true,
      disabled: busyStationId.value === st.id,
      action: () => void rebootStation(st.id),
    });
  }
  openContextMenu(ev, {
    title: st.name,
    subtitle: `${st.mode} · ${st.health}`,
    items,
  });
}

function openDashboardAgentContextMenu(ev: MouseEvent, agent: FleetAgent) {
  const items: ContextMenuItem[] = [
    {
      id: 'open-chat',
      label: 'Open Chat',
      icon: 'chat',
      action: () => jumpToAgent(agent, 'chat'),
    },
  ];
  if (agent.entityId) {
    items.push(
      {
        id: 'open-tmux',
        label: 'Open Terminal',
        icon: 'terminal',
        action: () => jumpToAgent(agent, 'tmux'),
      },
      {
        id: 'quick-reply',
        label: promptOpenKey.value === agent.key ? 'Hide Quick Reply' : 'Quick Reply',
        icon: 'edit',
        action: () => toggleQuickPrompt(agent),
      },
      {
        id: 'peek',
        label: expandedPeeks.value.has(agent.key) ? 'Hide Recent Turns' : 'Peek Recent Turns',
        icon: 'open',
        action: () => togglePeek(agent),
      },
      {
        id: 'rename',
        label: 'Rename Session',
        hint: 'F2',
        icon: 'edit',
        action: () => startInlineAgentRename(agent),
      },
      {
        id: 'fork',
        label: 'Fork Session',
        icon: 'split',
        separatorBefore: true,
        action: () => void handleFork(agent),
      }
    );
    if (agent.status === 'working' || agent.rawStatus === 'provisioning') {
      items.push({
        id: 'interrupt',
        label: 'Interrupt / Stop Turn',
        icon: 'stop',
        danger: true,
        action: () => void handleInterrupt(agent),
      });
    }
    items.push(
      {
        id: 'copy-id',
        label: 'Copy Agent ID',
        hint: agent.entityId.slice(0, 12),
        icon: 'copy',
        separatorBefore: true,
        action: () => void copyTextWithToast(agent.entityId!, 'Agent ID', app.addToast),
      },
      {
        id: 'shutdown',
        label: confirmShutdownKey.value === agent.key ? 'Confirm Shutdown Session' : 'Shutdown Session',
        icon: 'trash',
        danger: true,
        action: () => void handleShutdown(agent),
      }
    );
  }
  openContextMenu(ev, {
    title: agent.label,
    subtitle: `${agent.projectName} · ${agent.runtime}`,
    items,
  });
}

function openDashboardApprovalContextMenu(ev: MouseEvent, item: ApprovalItem) {
  openContextMenu(ev, {
    title: item.title,
    subtitle: formatKind(item.kind),
    items: [
      {
        id: 'inspect',
        label: 'Inspect Details',
        icon: 'open',
        action: () => {
          inspectingApproval.value = item;
        },
      },
      {
        id: 'approve',
        label: 'Approve',
        icon: 'check',
        separatorBefore: true,
        disabled: busyApprovalId.value === item.id,
        action: () => void quickDecideApproval(item, true),
      },
      {
        id: 'deny',
        label: 'Deny',
        icon: 'deny',
        danger: true,
        disabled: busyApprovalId.value === item.id,
        action: () => void quickDecideApproval(item, false),
      },
      {
        id: 'copy',
        label: 'Copy Summary',
        icon: 'copy',
        separatorBefore: true,
        action: () =>
          void copyTextWithToast(`${item.title}\n${item.summary || ''}`.trim(), 'Summary', app.addToast),
      },
    ],
  });
}

function openDashboardGitRowContextMenu(
  ev: MouseEvent,
  repo: { projectId: string; projectName: string; repoLabel: string; branch: string }
) {
  const proj = projectMap.value.get(repo.projectId);
  if (proj) {
    openContextMenu(ev, buildProjectContextMenu(proj, { app, router }));
    return;
  }
  openContextMenu(ev, {
    title: repo.repoLabel,
    subtitle: `${repo.projectName} · ${repo.branch}`,
    items: [
      {
        id: 'open-code',
        label: 'Open in Code & Diffs',
        icon: 'code',
        action: () => openProjectIn(repo.projectId, '/code'),
      },
    ],
  });
}
</script>

<template>
  <div class="ops-scroll">
    <div class="ops-canvas">
      <!-- ==================================================================
           1. COMPACT OPS COMMAND BAR (Zero Giant Vanity Boxes)
           ================================================================== -->
      <header class="ops-bar">
        <div class="ops-bar__left">
          <div class="ops-conn-pill" :class="`ops-conn-pill--${app.syncState}`">
            <span class="ops-dot" :class="app.syncState === 'live_sse' ? 'ops-dot--emerald' : app.syncState === 'reconnecting' || app.syncState === 'syncing' ? 'ops-dot--amber ops-dot--pulse' : 'ops-dot--rose'" />
            <span>{{ app.syncState === 'live_sse' ? 'Live' : app.syncState.replace(/_/g, ' ') }}</span>
          </div>

          <div class="ops-kpi-strip mono">
            <button type="button" class="kpi-chip" @click="router.push('/infra')">
              <span class="ops-dot" :class="healthyStationCount > 0 ? 'ops-dot--emerald' : 'ops-dot--muted'" />
              <span>{{ healthyStationCount }}/{{ unifiedStations.length }} machines</span>
            </button>
            <span class="kpi-chip" :class="{ 'kpi-chip--blue': fleetCounts.working > 0 }">
              <span class="ops-dot" :class="fleetCounts.working > 0 ? 'ops-dot--blue ops-dot--pulse' : 'ops-dot--muted'" />
              <span>{{ fleetCounts.working }} working</span>
            </span>
            <span v-if="fleetCounts.needsInput > 0" class="kpi-chip kpi-chip--amber">
              <span class="ops-dot ops-dot--amber ops-dot--pulse" />
              <span>{{ fleetCounts.needsInput }} input</span>
            </span>
            <button
              type="button"
              class="kpi-chip"
              :class="{ 'kpi-chip--amber': app.pendingApprovals.length > 0 }"
              @click="router.push('/approvals')"
            >
              <span>{{ app.pendingApprovals.length }} reviews</span>
              <span class="kpi-sep">·</span>
              <span>{{ openTasks.length }} tasks</span>
            </button>
            <span v-if="gitRepoPulses.some((r) => r.dirty)" class="kpi-chip kpi-chip--amber">
              <span>{{ gitRepoPulses.filter((r) => r.dirty).length }} dirty git</span>
            </span>
          </div>
        </div>

        <div class="ops-bar__right">
          <div class="ops-search">
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
              <circle cx="7" cy="7" r="4.5" stroke="currentColor" stroke-width="1.4" />
              <path d="M10.5 10.5L14 14" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
            </svg>
            <input
              ref="searchInputEl"
              v-model="searchQuery"
              type="text"
              class="ops-search__input"
              placeholder="Filter board… (/)"
            />
            <button v-if="searchQuery" type="button" class="ops-search__clear" @click="searchQuery = ''">
              ×
            </button>
          </div>

          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :class="{ 'ae-btn--primary': showCustomize }"
            @click="showCustomize = !showCustomize"
          >
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
              <path d="M2.5 4h11M2.5 8h11M2.5 12h11" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
              <circle cx="5.5" cy="4" r="1.5" fill="var(--ae-bg-canvas)" stroke="currentColor" stroke-width="1.4" />
              <circle cx="10.5" cy="8" r="1.5" fill="var(--ae-bg-canvas)" stroke="currentColor" stroke-width="1.4" />
              <circle cx="6.5" cy="12" r="1.5" fill="var(--ae-bg-canvas)" stroke="currentColor" stroke-width="1.4" />
            </svg>
            <span>Customize</span>
          </button>

          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="refreshingAll"
            title="Probe machines, git repos, quotas & agents"
            @click="handleFullRefresh"
          >
            <svg
              viewBox="0 0 16 16"
              width="13"
              height="13"
              fill="none"
              :class="{ spin: refreshingAll }"
              aria-hidden="true"
            >
              <path d="M13.5 8a5.5 5.5 0 1 1-1.3-3.55" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
              <path d="M13.5 2.5v2.8h-2.8" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <span>Refresh</span>
          </button>

          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="openSpawnModal()">
            + Spawn
          </button>
        </div>
      </header>

      <!-- ==================================================================
           2. CUSTOMIZE WIDGETS DRAWER BAR (Pin / Hide / Reorder / Width)
           ================================================================== -->
      <section v-if="showCustomize" class="customize-panel" aria-label="Customize dashboard widgets">
        <div class="customize-panel__head">
          <div>
            <strong>Dashboard Widgets</strong>
            <span class="muted" style="font-size: 11.5px; margin-left: 8px">
              Toggle pinned panels, reorder priority, or switch half/full width
            </span>
          </div>
          <div style="display: flex; gap: 6px">
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="resetWidgetLayout">
              Reset Default
            </button>
            <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="showCustomize = false">
              Done
            </button>
          </div>
        </div>
        <div class="customize-list">
          <div v-for="(w, idx) in widgets" :key="w.id" class="customize-row">
            <label class="customize-row__toggle">
              <input type="checkbox" :checked="w.visible" @change="toggleWidgetVisible(w.id)" />
              <span class="customize-row__title">{{ w.title }}</span>
              <span class="muted customize-row__desc">{{ w.description }}</span>
            </label>
            <div class="customize-row__controls">
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm mono"
                :disabled="!w.visible"
                @click="toggleWidgetSpan(w.id)"
              >
                {{ w.span === 'full' ? 'Full' : 'Half' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="idx === 0"
                aria-label="Move up"
                @click="moveWidget(idx, -1)"
              >
                ↑
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="idx === widgets.length - 1"
                aria-label="Move down"
                @click="moveWidget(idx, 1)"
              >
                ↓
              </button>
            </div>
          </div>
        </div>
      </section>

      <!-- ==================================================================
           3. COMPACT CRITICAL ALERTS STRIP (Hidden Completely When Clear)
           ================================================================== -->
      <section v-if="criticalBannerItems.length > 0" class="alert-strip" aria-label="Critical alerts">
        <div
          v-for="item in criticalBannerItems.slice(0, 4)"
          :key="item.key"
          class="alert-pill"
          :class="`alert-pill--${item.tone}`"
        >
          <span class="ops-dot ops-dot--pulse" :class="`ops-dot--${item.tone}`" />
          <strong>{{ item.label }}</strong>
          <span class="alert-pill__detail">{{ item.detail }}</span>
          <button type="button" class="ae-btn ae-btn--sm" @click="item.onAction()">
            {{ item.actionLabel }}
          </button>
        </div>
      </section>

      <!-- ==================================================================
           4. CUSTOMIZABLE 12-COLUMN HIGH-DENSITY OPS GRID
           ================================================================== -->
      <main class="ops-grid">
        <section
          v-for="w in visibleWidgets"
          :key="w.id"
          class="ops-widget"
          :class="w.span === 'full' ? 'ops-widget--full' : 'ops-widget--half'"
        >
          <!-- ==================== WIDGET: HOMELAB & STATIONS ==================== -->
          <template v-if="w.id === 'stations'">
            <div class="widget-head">
              <div class="widget-head__title">
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <rect x="2" y="2.5" width="12" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                  <rect x="2" y="9" width="12" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="4.5" cy="4.75" r="0.8" fill="currentColor" />
                  <circle cx="4.5" cy="11.25" r="0.8" fill="currentColor" />
                </svg>
                <h2>Homelab &amp; Machines</h2>
                <span class="widget-badge mono">{{ healthyStationCount }}/{{ unifiedStations.length }}</span>
              </div>
              <div class="widget-head__actions">
                <RouterLink to="/infra" class="widget-link">Machines →</RouterLink>
              </div>
            </div>

            <div v-if="unifiedStations.length === 0" class="widget-empty">
              <span>No machines connected yet.</span>
              <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="router.push('/infra')">
                + Add Machine
              </button>
            </div>

            <div v-else class="station-cards">
              <div
                v-for="st in unifiedStations"
                :key="st.id"
                class="station-card"
                @contextmenu="openStationContextMenu($event, st)"
              >
                <div class="station-card__top">
                  <div class="station-card__id">
                    <span
                      class="ops-dot"
                      :class="
                        st.health === 'healthy'
                          ? 'ops-dot--emerald'
                          : st.health === 'warning'
                            ? 'ops-dot--amber'
                            : st.health === 'critical'
                              ? 'ops-dot--rose ops-dot--pulse'
                              : 'ops-dot--muted'
                      "
                    />
                    <strong>{{ st.name }}</strong>
                    <span class="mini-tag">{{ st.mode }}</span>
                    <span v-if="st.hasTailscale" class="mini-tag mini-tag--emerald">Tailscale</span>
                    <span v-if="st.hasNetbird" class="mini-tag mini-tag--cyan">NetBird</span>
                    <span v-if="st.version" class="mini-tag mono">v{{ st.version }}</span>
                  </div>

                  <div class="station-card__btns">
                    <button
                      v-if="st.isManaged"
                      type="button"
                      class="icon-action"
                      :disabled="busyStationId === st.id"
                      title="Probe live telemetry"
                      @click="probeStation(st.id)"
                    >
                      Probe
                    </button>
                    <button
                      type="button"
                      class="icon-action"
                      title="Open terminal"
                      @click="router.push({ path: '/terminals', query: { open: '1' } })"
                    >
                      SSH
                    </button>
                    <button
                      v-if="st.canPowerControl"
                      type="button"
                      class="icon-action"
                      :class="{ 'icon-action--danger': confirmRebootId === st.id }"
                      :disabled="busyStationId === st.id"
                      @click="rebootStation(st.id)"
                    >
                      {{ confirmRebootId === st.id ? 'Confirm?' : 'Reboot' }}
                    </button>
                  </div>
                </div>

                <!-- Live Resource Meters -->
                <div v-if="st.cpuPct != null || st.memPct != null || st.diskPct != null" class="meter-grid">
                  <div class="meter-cell">
                    <div class="meter-cell__head">
                      <span>CPU</span>
                      <strong class="mono">{{ st.cpuPct != null ? `${Math.round(st.cpuPct)}%` : '--' }}</strong>
                    </div>
                    <div class="bar-track">
                      <div
                        class="bar-fill"
                        :class="`bar-fill--${meterTone(st.cpuPct)}`"
                        :style="{ width: `${Math.min(100, st.cpuPct ?? 0)}%` }"
                      />
                    </div>
                  </div>

                  <div class="meter-cell">
                    <div class="meter-cell__head">
                      <span>RAM</span>
                      <strong class="mono">
                        {{ st.memPct != null ? `${st.memPct}%` : '--' }}
                        <span v-if="st.memTotalMb" class="muted">
                          ({{ formatGbFromMb(st.memUsedMb) }}/{{ formatGbFromMb(st.memTotalMb) }}G)
                        </span>
                      </strong>
                    </div>
                    <div class="bar-track">
                      <div
                        class="bar-fill"
                        :class="`bar-fill--${meterTone(st.memPct)}`"
                        :style="{ width: `${Math.min(100, st.memPct ?? 0)}%` }"
                      />
                    </div>
                  </div>

                  <div class="meter-cell">
                    <div class="meter-cell__head">
                      <span>Disk</span>
                      <strong class="mono">
                        {{ st.diskPct != null ? `${st.diskPct}%` : '--' }}
                        <span v-if="st.diskTotalGb" class="muted">
                          ({{ Math.round(st.diskUsedGb ?? 0) }}/{{ Math.round(st.diskTotalGb) }}G)
                        </span>
                      </strong>
                    </div>
                    <div class="bar-track">
                      <div
                        class="bar-fill"
                        :class="`bar-fill--${meterTone(st.diskPct)}`"
                        :style="{ width: `${Math.min(100, st.diskPct ?? 0)}%` }"
                      />
                    </div>
                  </div>
                </div>

                <!-- Secondary Live Metrics: Temp, Uptime, VMs, GPU, UPS -->
                <div class="station-meta mono">
                  <span v-if="st.tempC != null">Temp {{ st.tempC.toFixed(0) }}°C</span>
                  <span v-if="st.uptimeSec != null">Up {{ formatUptime(st.uptimeSec) }}</span>
                  <span v-if="st.activeVms != null">VMs {{ st.activeVms }}</span>
                  <span v-for="(gpu, gi) in st.gpus.slice(0, 1)" :key="gi">
                    GPU {{ gpu.utilPct != null ? `${Math.round(gpu.utilPct)}%` : '' }}
                    {{ gpu.tempC != null ? `${Math.round(gpu.tempC)}°C` : '' }}
                  </span>
                  <span
                    v-if="st.ups"
                    :class="st.ups.status.toUpperCase().includes('OB') ? 'text-rose' : 'text-emerald'"
                  >
                    UPS {{ st.ups.status }} {{ st.ups.battery_charge_pct?.toFixed(0) ?? '--' }}%
                    <template v-if="st.ups.output_watts != null"> · {{ st.ups.output_watts }}W</template>
                  </span>
                  <span v-if="st.cpuPct == null && st.memPct == null && !st.ups" class="muted">
                    {{ st.health === 'offline' ? 'Machine offline' : 'No compute telemetry yet — click Probe' }}
                  </span>
                  <span v-if="st.observedAt" class="muted" style="margin-left: auto">
                    {{ formatRelative(st.observedAt) }}
                  </span>
                </div>
              </div>
            </div>
          </template>

          <!-- ==================== WIDGET: ACTIVE AGENTS ==================== -->
          <template v-else-if="w.id === 'agents'">
            <div class="widget-head">
              <div class="widget-head__title">
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <path d="M8 2v2M4 5.5h8a1.5 1.5 0 0 1 1.5 1.5v4.5A1.5 1.5 0 0 1 12 13H4a1.5 1.5 0 0 1-1.5-1.5V7A1.5 1.5 0 0 1 4 5.5Z" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="6" cy="9" r="0.9" fill="currentColor" />
                  <circle cx="10" cy="9" r="0.9" fill="currentColor" />
                </svg>
                <h2>Active Agents</h2>
                <span class="widget-badge mono">{{ activeAgentsList.length }} active</span>
              </div>
              <div class="widget-head__actions">
                <select
                  v-if="app.projects.length > 1"
                  v-model="agentProjectFilter"
                  class="mini-select"
                  aria-label="Filter agents by project"
                >
                  <option value="all">All projects</option>
                  <option v-for="p in app.projects" :key="p.id" :value="p.id">{{ p.name }}</option>
                </select>
                <button
                  v-if="fleetCounts.idle > 0"
                  type="button"
                  class="icon-action"
                  :class="{ 'icon-action--active': showIdleAgents }"
                  @click="showIdleAgents = !showIdleAgents"
                >
                  {{ showIdleAgents ? 'Hide idle' : `+ ${fleetCounts.idle} idle` }}
                </button>
              </div>
            </div>

            <div v-if="displayedAgents.length === 0" class="widget-empty">
              <span>No running agents. Spawn one to start working.</span>
              <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="openSpawnModal()">
                + Spawn Agent
              </button>
            </div>

            <div v-else class="agent-list">
              <div
                v-for="agent in displayedAgents"
                :key="agent.key"
                class="agent-row"
                :class="{
                  'agent-row--amber': agent.status === 'needs_input',
                  'agent-row--blue': agent.status === 'working',
                  'agent-row--working-pale': agent.status === 'waiting_on_subagents',
                }"
                @mouseenter="hoveredAgent = agent"
                @mouseleave="clearHoveredAgent(agent.key)"
                @contextmenu="openDashboardAgentContextMenu($event, agent)"
              >
                <div class="agent-row__top">
                  <div class="agent-row__who">
                    <AeProviderLogo :provider="agent.runtime" size="sm" />
                    <input
                      v-if="agent.entityId && renamingAgentId === agent.entityId"
                      ref="renameAgentInputEl"
                      v-model="renameAgentDraft"
                      type="text"
                      class="agent-row__rename-input"
                      aria-label="Rename session"
                      @click.stop
                      @keydown.enter.prevent="commitInlineAgentRename(agent)"
                      @keydown.esc.prevent="cancelInlineAgentRename"
                      @blur="commitInlineAgentRename(agent)"
                    />
                    <button
                      v-else
                      type="button"
                      class="agent-row__name"
                      :title="agent.entityId ? `${agent.label} — click to open, F2 to rename` : agent.label"
                      @click="jumpToAgent(agent, 'chat')"
                    >
                      {{ agent.label }}
                    </button>
                    <span class="mini-tag">{{ agent.projectName }}</span>
                    <span v-if="agent.entityId && snippets[agent.entityId]?.lastModel" class="mini-tag mono">
                      {{ shortModelName(snippets[agent.entityId]?.lastModel) }}
                    </span>
                  </div>

                  <div class="agent-row__actions">
                    <span
                      v-if="app.queuedCountForAgent(agent.entityId) > 0"
                      class="state-pill state-pill--amber mono"
                      :title="`${app.queuedCountForAgent(agent.entityId)} queued message(s)`"
                    >
                      {{ app.queuedCountForAgent(agent.entityId) }} QUEUED
                    </span>
                    <span
                      class="state-pill mono"
                      :class="
                        agent.status === 'needs_input'
                          ? 'state-pill--amber'
                          : agent.status === 'working'
                            ? 'state-pill--blue'
                            : agent.status === 'waiting_on_subagents'
                              ? 'state-pill--working-pale'
                              : ''
                      "
                    >
                      {{
                        agent.status === 'needs_input'
                          ? 'INPUT'
                          : agent.status === 'working'
                            ? 'WORKING'
                            : agent.status === 'waiting_on_subagents'
                              ? 'WAITING'
                              : 'IDLE'
                      }}
                    </span>

                    <button
                      v-if="agent.entityId && (agent.status === 'working' || agent.rawStatus === 'provisioning')"
                      type="button"
                      class="icon-action icon-action--danger"
                      :disabled="busyAgentKeys.has(agent.key)"
                      @click="handleInterrupt(agent)"
                    >
                      Stop
                    </button>
                    <button
                      type="button"
                      class="icon-action"
                      :class="{ 'icon-action--active': promptOpenKey === agent.key }"
                      @click="toggleQuickPrompt(agent)"
                    >
                      Reply
                    </button>
                    <button type="button" class="icon-action" @click="jumpToAgent(agent, 'chat')">
                      Chat
                    </button>
                    <button
                      v-if="agent.entityId"
                      type="button"
                      class="icon-action"
                      @click="jumpToAgent(agent, 'tmux')"
                    >
                      Term
                    </button>

                    <div v-if="agent.entityId" class="menu-wrap">
                      <button
                        type="button"
                        class="icon-action"
                        aria-label="More options"
                        @click.stop="openMenuKey = openMenuKey === agent.key ? null : agent.key"
                      >
                        …
                      </button>
                      <div v-if="openMenuKey === agent.key" v-edge-guard class="pop-menu">
                        <button type="button" class="pop-menu__item" @click="togglePeek(agent); openMenuKey = null">
                          {{ expandedPeeks.has(agent.key) ? 'Hide recent turns' : 'Peek recent turns' }}
                        </button>
                        <button type="button" class="pop-menu__item" @click="handleFork(agent)">
                          Fork session
                        </button>
                        <button
                          type="button"
                          class="pop-menu__item pop-menu__item--danger"
                          @click="handleShutdown(agent)"
                        >
                          {{ confirmShutdownKey === agent.key ? 'Confirm Shutdown' : 'Shutdown' }}
                        </button>
                      </div>
                    </div>
                  </div>
                </div>

                <!-- Live Last-Turn Snippet -->
                <button type="button" class="agent-snippet" @click="togglePeek(agent)">
                  <span class="agent-snippet__role mono">
                    {{
                      agent.entityId && snippets[agent.entityId]?.lastRole === 'tool'
                        ? snippets[agent.entityId].lastToolName || 'TOOL'
                        : agent.entityId && snippets[agent.entityId]?.lastRole === 'user'
                          ? 'YOU'
                          : 'OUT'
                    }}
                  </span>
                  <span class="agent-snippet__text">
                    {{
                      agent.entityId && snippets[agent.entityId]?.lastText
                        ? snippets[agent.entityId].lastText
                        : 'Ready for instructions'
                    }}
                  </span>
                  <span class="agent-snippet__time mono">
                    {{ formatRelative((agent.entityId && snippets[agent.entityId]?.lastAt) || agent.updatedAt) }}
                  </span>
                </button>

                <!-- Expandable Recent Turns Peek -->
                <div v-if="expandedPeeks.has(agent.key) && agent.entityId" class="peek-box">
                  <div v-for="msg in snippets[agent.entityId]?.messages ?? []" :key="msg.id" class="peek-line">
                    <span class="peek-line__role mono">{{ msg.role === 'user' ? 'YOU' : 'AI' }}</span>
                    <span class="peek-line__text">{{ cleanSnippetText(msg.text).slice(0, 220) || '[tool call]' }}</span>
                  </div>
                </div>

                <!-- Inline Quick Reply -->
                <div v-if="promptOpenKey === agent.key" class="quick-reply">
                  <textarea
                    :data-quick-prompt="agent.key"
                    v-model="promptDrafts[agent.key]"
                    rows="2"
                    class="ae-input"
                    style="font-size: 12px"
                    :placeholder="`Message ${agent.label}… (Enter to send)`"
                    @keydown="onQuickPromptKeydown($event, agent)"
                  />
                  <div style="display: flex; justify-content: flex-end; gap: 6px">
                    <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="promptOpenKey = null">
                      Cancel
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--primary ae-btn--sm"
                      :disabled="!(promptDrafts[agent.key] ?? '').trim() || sendingPromptKey === agent.key"
                      @click="sendQuickPrompt(agent)"
                    >
                      {{ sendingPromptKey === agent.key ? 'Sending…' : 'Send' }}
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </template>

          <!-- ==================== WIDGET: ACTION QUEUE ==================== -->
          <template v-else-if="w.id === 'queue'">
            <div class="widget-head">
              <div class="widget-head__title">
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <path d="M3 4.5h10M3 8h10M3 11.5h6" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                  <path d="M11 11.5l1.2 1.2L14.5 10" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <h2>Action Queue</h2>
                <span class="widget-badge mono">{{ totalQueueCount }}</span>
              </div>
              <div class="widget-head__actions">
                <div class="mini-tabs">
                  <button
                    type="button"
                    class="mini-tab"
                    :class="{ 'mini-tab--active': queueTab === 'all' }"
                    @click="queueTab = 'all'"
                  >
                    All
                  </button>
                  <button
                    type="button"
                    class="mini-tab"
                    :class="{ 'mini-tab--active': queueTab === 'reviews' }"
                    @click="queueTab = 'reviews'"
                  >
                    Reviews ({{ filteredApprovals.length }})
                  </button>
                  <button
                    type="button"
                    class="mini-tab"
                    :class="{ 'mini-tab--active': queueTab === 'tasks' }"
                    @click="queueTab = 'tasks'"
                  >
                    Tasks ({{ openTasks.length }})
                  </button>
                </div>
              </div>
            </div>

            <div
              v-if="
                (queueTab === 'all' && filteredApprovals.length === 0 && openTasks.length === 0) ||
                (queueTab === 'reviews' && filteredApprovals.length === 0) ||
                (queueTab === 'tasks' && openTasks.length === 0)
              "
              class="widget-empty"
            >
              <span>Queue is clear — no pending reviews, approvals, or open tasks.</span>
              <RouterLink to="/approvals" class="widget-link">Inbox →</RouterLink>
            </div>

            <div v-else class="queue-list">
              <!-- Pending Approvals & Code Reviews -->
              <template v-if="queueTab === 'all' || queueTab === 'reviews'">
                <div
                  v-for="item in filteredApprovals.slice(0, 6)"
                  :key="item.id"
                  class="queue-row queue-row--amber"
                  @contextmenu="openDashboardApprovalContextMenu($event, item)"
                >
                  <div class="queue-row__main" @click="inspectingApproval = item">
                    <div class="queue-row__head">
                      <span class="mini-tag mini-tag--amber">{{ formatKind(item.kind) }}</span>
                      <strong>{{ item.title }}</strong>
                    </div>
                    <div class="queue-row__sub">{{ item.summary }}</div>
                  </div>
                  <div class="queue-row__actions">
                    <button
                      type="button"
                      class="icon-action icon-action--emerald"
                      :disabled="busyApprovalId === item.id"
                      @click="quickDecideApproval(item, true)"
                    >
                      Approve
                    </button>
                    <button
                      type="button"
                      class="icon-action icon-action--danger"
                      :disabled="busyApprovalId === item.id"
                      @click="quickDecideApproval(item, false)"
                    >
                      Deny
                    </button>
                    <button type="button" class="icon-action" @click="inspectingApproval = item">
                      Inspect
                    </button>
                  </div>
                </div>
              </template>

              <!-- Open Tasks -->
              <template v-if="queueTab === 'all' || queueTab === 'tasks'">
                <div v-for="task in openTasks.slice(0, 8)" :key="task.id" class="queue-row">
                  <button
                    type="button"
                    class="task-check"
                    :disabled="busyTaskId === task.id"
                    title="Mark task done"
                    @click="completeTask(task)"
                  >
                    <span class="task-check__box" />
                  </button>
                  <div class="queue-row__main" @click="openProjectIn(task.project_id, '/projects')">
                    <div class="queue-row__head">
                      <span
                        class="ops-dot"
                        :class="
                          task.priority === 'urgent'
                            ? 'ops-dot--rose'
                            : task.priority === 'high'
                              ? 'ops-dot--amber'
                              : 'ops-dot--blue'
                        "
                      />
                      <strong>{{ task.title }}</strong>
                    </div>
                    <div class="queue-row__sub mono">
                      {{ projectMap.get(task.project_id)?.name ?? 'Project' }} · {{ task.status.replace('_', ' ') }} · {{ task.priority }}
                    </div>
                  </div>
                  <button type="button" class="icon-action" @click="openProjectIn(task.project_id, '/projects')">
                    Open
                  </button>
                </div>
              </template>
            </div>
          </template>

          <!-- ==================== WIDGET: GIT REPO PULSE ==================== -->
          <template v-else-if="w.id === 'git'">
            <div class="widget-head">
              <div class="widget-head__title">
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <circle cx="4.5" cy="3.5" r="1.5" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="4.5" cy="12.5" r="1.5" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="11.5" cy="6.5" r="1.5" stroke="currentColor" stroke-width="1.35" />
                  <path d="M4.5 5v6M11.5 8c0 2-1.5 3-7 3" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                </svg>
                <h2>Git Pulse &amp; Activity</h2>
                <span class="widget-badge mono">{{ gitRepoPulses.length }} repos</span>
              </div>
              <div class="widget-head__actions">
                <button
                  type="button"
                  class="icon-action"
                  :disabled="loadingGit"
                  @click="fetchAllGitStatuses(true)"
                >
                  {{ loadingGit ? 'Scanning…' : 'Rescan' }}
                </button>
                <RouterLink to="/git" class="widget-link">Git →</RouterLink>
              </div>
            </div>

            <div v-if="gitRepoPulses.length === 0" class="widget-empty">
              <span>No Git repositories linked to projects yet.</span>
              <RouterLink to="/git" class="widget-link">Link Repo →</RouterLink>
            </div>

            <div v-else class="git-list">
              <div
                v-for="repo in gitRepoPulses"
                :key="repo.key"
                class="git-row"
                @contextmenu="openDashboardGitRowContextMenu($event, repo)"
              >
                <div class="git-row__top">
                  <div class="git-row__id">
                    <strong>{{ repo.repoLabel }}</strong>
                    <span v-if="repo.repoLabel !== repo.projectName" class="mini-tag">{{ repo.projectName }}</span>
                    <span class="mini-tag mono" :class="repo.dirty ? 'mini-tag--amber' : 'mini-tag--emerald'">
                      {{ repo.branch }}
                    </span>
                    <button
                      v-if="repo.dirty"
                      type="button"
                      class="mini-tag mini-tag--amber mono"
                      style="cursor: pointer"
                      @click="expandedDirtyRepoKey = expandedDirtyRepoKey === repo.key ? null : repo.key"
                    >
                      {{ repo.changedFiles.length }} modified
                    </button>
                    <span v-if="repo.ahead > 0" class="mini-tag mini-tag--blue mono">↑{{ repo.ahead }}</span>
                    <span v-if="repo.behind > 0" class="mini-tag mini-tag--amber mono">↓{{ repo.behind }}</span>
                  </div>

                  <div class="git-row__actions">
                    <button
                      type="button"
                      class="icon-action"
                      :disabled="busyGitKey === `${repo.key}:fetch`"
                      @click="runRepoGitAction(repo, 'fetch')"
                    >
                      Fetch
                    </button>
                    <button
                      type="button"
                      class="icon-action"
                      :class="{ 'icon-action--active': repo.behind > 0 }"
                      :disabled="busyGitKey === `${repo.key}:pull`"
                      @click="runRepoGitAction(repo, 'pull')"
                    >
                      Pull
                    </button>
                    <button
                      v-if="repo.ahead > 0"
                      type="button"
                      class="icon-action icon-action--emerald"
                      :disabled="busyGitKey === `${repo.key}:push`"
                      @click="runRepoGitAction(repo, 'push')"
                    >
                      Push
                    </button>
                    <button type="button" class="icon-action" @click="openProjectIn(repo.projectId, '/code')">
                      Code
                    </button>
                  </div>
                </div>

                <div v-if="repo.lastCommit" class="git-row__commit mono">
                  {{ repo.lastCommit }}
                </div>

                <div
                  v-if="expandedDirtyRepoKey === repo.key && repo.changedFiles.length > 0"
                  class="dirty-files mono"
                >
                  <div v-for="f in repo.changedFiles.slice(0, 10)" :key="f">{{ f }}</div>
                  <div v-if="repo.changedFiles.length > 10" class="muted">
                    +{{ repo.changedFiles.length - 10 }} more files
                  </div>
                </div>
              </div>
            </div>
          </template>

          <!-- ==================== WIDGET: AI QUOTAS & SPEND ==================== -->
          <template v-else-if="w.id === 'quotas'">
            <div class="widget-head">
              <div class="widget-head__title">
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <path d="M2.5 12.5h11M4.5 10V7M8 10V3.5M11.5 10V5.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
                </svg>
                <h2>AI Quotas &amp; Spend</h2>
              </div>
              <div class="widget-head__actions">
                <RouterLink to="/usage" class="widget-link">Limits →</RouterLink>
              </div>
            </div>

            <div v-if="subscriptions.length === 0 && (!apiCostBar || apiCostBar.total_spend_usd === 0)" class="widget-empty">
              <span>No active subscription quotas or API spend tracked yet.</span>
              <RouterLink to="/integrations" class="widget-link">Connect Provider →</RouterLink>
            </div>

            <div v-else class="quota-stack">
              <div v-for="sub in subscriptions" :key="sub.integration_id" class="quota-card">
                <div class="quota-card__head">
                  <div class="quota-card__who">
                    <AeProviderLogo :provider="formatKind(sub.provider)" size="sm" />
                    <strong>{{ shortAccountLabel(sub.account_label, sub.name) }}</strong>
                    <span v-if="sub.plan_label" class="mini-tag">{{ sub.plan_label }}</span>
                  </div>
                  <span
                    v-if="activeWindowsForSub(sub).length > 0 && visibleWindowsForSub(sub).length === 0"
                    class="mono muted"
                    style="font-size: 11px; font-weight: 600"
                  >
                    0%
                  </span>
                  <RouterLink
                    v-else-if="activeWindowsForSub(sub).length === 0"
                    to="/integrations"
                    class="widget-link"
                    style="font-size: 11px"
                  >
                    Re-auth →
                  </RouterLink>
                </div>

                <div v-if="visibleWindowsForSub(sub).length > 0" class="quota-windows">
                  <div
                    v-for="(win, idx) in visibleWindowsForSub(sub)"
                    :key="`${idx}:${win.label}`"
                    class="quota-win-inline mono"
                    :title="
                      win.resets_at
                        ? `${windowLabel(win)}: ${Math.round(win.used_pct)}% used · resets ${formatCountdown(win.resets_at)}`
                        : `${windowLabel(win)}: ${Math.round(win.used_pct)}% used`
                    "
                  >
                    <span class="quota-win-inline__label">{{ windowLabel(win) }}</span>
                    <div class="bar-track quota-win-inline__track">
                      <div
                        class="bar-fill"
                        :style="{
                          width: `${Math.min(100, Math.max(0, win.used_pct))}%`,
                          background: quotaBarColor(win.used_pct),
                        }"
                      />
                    </div>
                    <span
                      class="quota-win-inline__pct"
                      :style="{ color: quotaBarColor(win.used_pct) }"
                    >
                      {{ Math.round(win.used_pct) }}%
                    </span>
                  </div>
                </div>
                <div
                  v-else-if="activeWindowsForSub(sub).length === 0"
                  class="mono muted"
                  style="font-size: 11px; padding-top: 2px"
                >
                  Live quota unavailable — re-authenticate in Integrations
                </div>
              </div>

              <!-- API Cost Breakdown Bar -->
              <div v-if="apiCostBar && apiCostBar.total_spend_usd > 0 && usedApiSpendSegments.length > 0" class="spend-card">
                <div class="quota-win__meta mono">
                  <span>API Spend ({{ apiCostBar.period_label }})</span>
                  <strong>
                    ${{ apiCostBar.total_spend_usd.toFixed(2) }}
                    <span v-if="apiCostBar.budget_usd > 0" class="muted">
                      / ${{ apiCostBar.budget_usd.toFixed(0) }} ({{ Math.round(apiCostBar.budget_used_pct) }}%)
                    </span>
                  </strong>
                </div>
                <div class="spend-bar">
                  <div
                    v-for="seg in usedApiSpendSegments"
                    :key="seg.provider_key"
                    class="spend-bar__seg"
                    :style="{
                      width: `${Math.max(2, seg.share_of_budget_pct || seg.share_of_spend_pct)}%`,
                      background: seg.color || 'var(--ae-accent-primary)',
                    }"
                    :title="`${seg.label}: $${seg.spend_usd.toFixed(2)}`"
                  />
                </div>
                <div class="spend-legend mono">
                  <span v-for="seg in usedApiSpendSegments" :key="seg.provider_key" class="spend-legend__item">
                    <span class="spend-swatch" :style="{ background: seg.color || 'var(--ae-accent-primary)' }" />
                    <span>{{ seg.label }} ${{ seg.spend_usd.toFixed(2) }}</span>
                  </span>
                </div>
              </div>
            </div>
          </template>

          <!-- ==================== WIDGET: LIVE ACTIVITY ==================== -->
          <template v-else-if="w.id === 'activity'">
            <div class="widget-head">
              <div class="widget-head__title">
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <path d="M2 8h2.5l2-4.5 3 9 2-4.5H14" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <h2>Live Activity</h2>
                <span class="widget-badge mono">#{{ app.lastSeenSeq }}</span>
              </div>
              <div class="widget-head__actions">
                <div class="mini-tabs">
                  <button
                    v-for="tab in (['all', 'agents', 'git', 'infra'] as const)"
                    :key="tab"
                    type="button"
                    class="mini-tab"
                    :class="{ 'mini-tab--active': activityFilter === tab }"
                    @click="activityFilter = tab"
                  >
                    {{ tab === 'infra' ? 'machines' : tab }}
                  </button>
                </div>
              </div>
            </div>

            <div v-if="filteredActivity.length === 0" class="widget-empty">
              <span>No recent events matching this filter yet.</span>
            </div>

            <div v-else class="activity-list">
              <div v-for="ev in filteredActivity" :key="ev.seq" class="activity-row">
                <span class="ops-dot" :class="`ops-dot--${ev.tone}`" />
                <span class="activity-row__title">{{ ev.title }}</span>
                <span class="activity-row__time mono">{{ formatRelative(ev.createdAt) }}</span>
              </div>
            </div>
          </template>
        </section>
      </main>
    </div>

    <!-- Spawn Agent Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div v-if="showSpawnModal" class="ae-scrim" @click.self="showSpawnModal = false">
          <form class="ae-modal" style="max-width: 500px" @submit.prevent="submitSpawn">
            <div class="ae-section-header" style="margin-bottom: 12px">
              <h2 style="margin: 0; font-size: 16px">Spawn Agent</h2>
              <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="showSpawnModal = false">
                Close
              </button>
            </div>
            <div style="display: flex; flex-direction: column; gap: 10px">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Project</label>
                  <select v-model="spawnForm.project_id" class="ae-select">
                    <option value="">Unassigned</option>
                    <option v-for="p in app.projects" :key="p.id" :value="p.id">{{ p.name }}</option>
                  </select>
                </div>
                <div class="ae-field">
                  <label class="ae-label">Agent Name</label>
                  <input v-model="spawnForm.name" type="text" class="ae-input" placeholder="e.g. backend-fix" required />
                </div>
              </div>
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Runtime</label>
                  <select v-model="spawnForm.runtime" class="ae-select mono">
                    <option value="claude">claude</option>
                    <option value="agy">agy</option>
                    <option value="codex">codex</option>
                    <option value="custom">custom</option>
                  </select>
                </div>
                <div class="ae-field">
                  <label class="ae-label">Account</label>
                  <select v-model="spawnForm.integration_id" class="ae-select">
                    <option value="">Provider default</option>
                    <option v-for="intg in spawnCompatibleIntegrations" :key="intg.id" :value="intg.id">
                      {{ shortAccountLabel(intg.account_label, intg.name) }}
                    </option>
                  </select>
                </div>
              </div>
              <div v-if="spawnForm.runtime === 'custom'" class="ae-field">
                <label class="ae-label">Custom Runtime Command</label>
                <input v-model="spawnForm.customRuntime" type="text" class="ae-input mono" placeholder="e.g. aider" />
              </div>
              <div class="ae-field">
                <label class="ae-label">Initial Prompt (optional)</label>
                <textarea v-model="spawnForm.initial_prompt" rows="3" class="ae-input" placeholder="First task…" />
              </div>
              <div style="display: flex; justify-content: flex-end; gap: 8px; margin-top: 4px">
                <button type="button" class="ae-btn ae-btn--ghost" @click="showSpawnModal = false">Cancel</button>
                <button type="submit" class="ae-btn ae-btn--primary" :disabled="!spawnForm.name.trim() || spawning">
                  {{ spawning ? 'Spawning…' : 'Spawn Agent' }}
                </button>
              </div>
            </div>
          </form>
        </div>
      </Transition>
    </Teleport>

    <!-- Approval & Code Review Drawer -->
    <AeDrawer
      :open="Boolean(inspectingApproval)"
      title="Review Approval"
      :subtitle="inspectingApproval?.title"
      width="500px"
      @close="inspectingApproval = null"
    >
      <AeApprovalCard
        v-if="inspectingApproval"
        :item="inspectingApproval"
        :queued-command-id="queuedCommandForApproval(inspectingApproval.id)"
        default-expanded
        @decide="handleDrawerDecide"
      />
    </AeDrawer>
  </div>
</template>

<style scoped>
.ops-scroll {
  height: 100%;
  overflow-y: auto;
  background: var(--ae-bg-canvas);
}

.ops-canvas {
  max-width: 1680px;
  margin: 0 auto;
  padding: 12px 16px 32px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

/* ============================================================================
 * 1. COMPACT OPS COMMAND BAR
 * ============================================================================ */
.ops-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 8px 12px;
  border-radius: var(--ae-radius-md, 10px);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.ops-bar__left,
.ops-bar__right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.ops-conn-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 26px;
  padding: 0 9px;
  border-radius: 999px;
  font-size: 11.5px;
  font-weight: 600;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  text-transform: capitalize;
}

.ops-kpi-strip {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.kpi-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 8px;
  border-radius: 6px;
  font-size: 11.5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  cursor: default;
}

button.kpi-chip {
  cursor: pointer;
}

button.kpi-chip:hover {
  border-color: var(--ae-border);
  color: var(--ae-text-primary);
}

.kpi-chip--blue {
  border-color: rgba(59, 130, 246, 0.35);
  color: var(--ae-text-primary);
}

.kpi-chip--amber {
  border-color: rgba(245, 158, 11, 0.4);
  color: var(--ae-amber-fg, #f59e0b);
}

.kpi-sep {
  opacity: 0.45;
}

.ops-search {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 9px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}

.ops-search__input {
  border: none;
  outline: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 12px;
  width: 145px;
}

.ops-search__clear {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
  padding: 0 2px;
}

/* ============================================================================
 * 2. CUSTOMIZE PANEL & CRITICAL ALERT STRIP
 * ============================================================================ */
.customize-panel {
  padding: 12px 14px;
  border-radius: var(--ae-radius-md, 10px);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-accent-primary, #3b82f6);
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.customize-panel__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 13px;
}

.customize-list {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(340px, 1fr));
  gap: 6px;
}

.customize-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 9px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.customize-row__toggle {
  display: flex;
  align-items: center;
  gap: 7px;
  cursor: pointer;
  min-width: 0;
  flex: 1;
}

.customize-row__title {
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
}

.customize-row__desc {
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.customize-row__controls {
  display: flex;
  gap: 4px;
}

.alert-strip {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}

.alert-pill {
  flex: 1;
  min-width: 260px;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border-radius: 8px;
  font-size: 12px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.alert-pill--amber {
  border-color: rgba(245, 158, 11, 0.45);
  background: rgba(245, 158, 11, 0.08);
}

.alert-pill--rose {
  border-color: rgba(244, 63, 94, 0.5);
  background: rgba(244, 63, 94, 0.09);
}

.alert-pill__detail {
  color: var(--ae-text-secondary);
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* ============================================================================
 * 3. 12-COLUMN HIGH-DENSITY OPS GRID & WIDGET CHROME
 * ============================================================================ */
.ops-grid {
  display: grid;
  grid-template-columns: repeat(12, minmax(0, 1fr));
  gap: 12px;
  align-items: start;
}

.ops-widget {
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md, 10px);
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

.ops-widget--half {
  grid-column: span 6;
}

.ops-widget--full {
  grid-column: span 12;
}

@media (max-width: 1020px) {
  .ops-widget--half {
    grid-column: span 12;
  }
}

.widget-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  padding-bottom: 8px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.widget-head__title {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  color: var(--ae-text-primary);
}

.widget-head__title h2 {
  margin: 0;
  font-size: 13.5px;
  font-weight: 650;
  letter-spacing: -0.01em;
}

.widget-badge {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.widget-head__actions {
  display: flex;
  align-items: center;
  gap: 6px;
}

.widget-link {
  font-size: 11.5px;
  font-weight: 500;
  color: var(--ae-accent-primary);
  text-decoration: none;
}

.widget-link:hover {
  text-decoration: underline;
}

.widget-empty {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 12px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 12px;
}

/* ============================================================================
 * SHARED MICRO CONTROLS & DOTS
 * ============================================================================ */
.ops-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  display: inline-block;
  flex-shrink: 0;
}

.ops-dot--emerald { background: var(--ae-emerald-fg, #10b981); }
.ops-dot--blue { background: var(--ae-accent-primary, #3b82f6); }
.ops-dot--amber { background: var(--ae-amber-fg, #f59e0b); }
.ops-dot--rose { background: var(--ae-rose-fg, #f43f5e); }
.ops-dot--muted { background: var(--ae-text-muted, #64748b); }

.ops-dot--pulse {
  animation: opsPulse 1.8s ease-in-out infinite;
}

@keyframes opsPulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.4; }
}

.spin {
  animation: opsSpin 0.9s linear infinite;
}

@keyframes opsSpin {
  from { transform: rotate(0deg); }
  to { transform: rotate(360deg); }
}

.mini-tag {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  white-space: nowrap;
}

.mini-tag--emerald {
  border-color: rgba(16, 185, 129, 0.35);
  color: var(--ae-emerald-fg, #10b981);
}

.mini-tag--amber {
  border-color: rgba(245, 158, 11, 0.4);
  color: var(--ae-amber-fg, #f59e0b);
}

.mini-tag--blue {
  border-color: rgba(59, 130, 246, 0.4);
  color: var(--ae-accent-primary, #3b82f6);
}

.icon-action {
  height: 24px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
  white-space: nowrap;
}

.icon-action:hover:not(:disabled) {
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  border-color: var(--ae-border);
}

.icon-action:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.icon-action--active {
  border-color: var(--ae-accent-primary, #3b82f6);
  color: var(--ae-accent-primary, #3b82f6);
}

.icon-action--emerald {
  border-color: rgba(16, 185, 129, 0.4);
  color: var(--ae-emerald-fg, #10b981);
}

.icon-action--danger {
  border-color: rgba(244, 63, 94, 0.45);
  color: var(--ae-rose-fg, #f43f5e);
}

.mini-select {
  height: 24px;
  padding: 0 6px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 11px;
}

.mini-tabs {
  display: inline-flex;
  padding: 2px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.mini-tab {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11px;
  padding: 2px 7px;
  border-radius: 4px;
  cursor: pointer;
  text-transform: capitalize;
}

.mini-tab--active {
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-weight: 600;
}

/* ============================================================================
 * WIDGET 1: STATIONS & TELEMETRY
 * ============================================================================ */
.station-cards {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.station-card {
  padding: 10px 11px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.station-card__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.station-card__id {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-size: 12.5px;
}

.station-card__btns {
  display: flex;
  gap: 4px;
}

.meter-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
}

@media (max-width: 640px) {
  .meter-grid {
    grid-template-columns: 1fr;
    gap: 6px;
  }
}

.meter-cell {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.meter-cell__head {
  display: flex;
  justify-content: space-between;
  align-items: baseline;
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.meter-cell__head strong {
  color: var(--ae-text-primary);
  font-weight: 600;
}

.bar-track {
  height: 5px;
  border-radius: 999px;
  background: rgba(148, 163, 184, 0.16);
  overflow: hidden;
}

.bar-fill {
  height: 100%;
  border-radius: 999px;
  transition: width 240ms ease;
}

.bar-fill--emerald { background: var(--ae-emerald-fg, #10b981); }
.bar-fill--amber { background: var(--ae-amber-fg, #f59e0b); }
.bar-fill--rose { background: var(--ae-rose-fg, #f43f5e); }

.station-meta {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.text-rose { color: var(--ae-rose-fg, #f43f5e); }
.text-emerald { color: var(--ae-emerald-fg, #10b981); }

/* ============================================================================
 * WIDGET 2: ACTIVE AGENTS
 * ============================================================================ */
.agent-list {
  display: flex;
  flex-direction: column;
  gap: 7px;
  max-height: 390px;
  overflow-y: auto;
}

.agent-row {
  padding: 9px 10px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.agent-row--amber {
  border-color: rgba(245, 158, 11, 0.45);
}

.agent-row--blue {
  border-color: rgba(59, 130, 246, 0.35);
}

.agent-row--working-pale {
  border-color: var(--ae-working-pale-border);
}

.agent-row--violet {
  border-color: var(--ae-violet-border, rgba(167, 139, 250, 0.38));
}

.agent-row__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.agent-row__who {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex-wrap: wrap;
}

.agent-row__name {
  border: none;
  background: transparent;
  padding: 0;
  font-size: 12.5px;
  font-weight: 650;
  color: var(--ae-text-primary);
  cursor: pointer;
}

.agent-row__name:hover {
  color: var(--ae-accent-primary);
}

.agent-row__rename-input {
  height: 22px;
  min-width: 110px;
  max-width: 220px;
  padding: 0 6px;
  border-radius: 5px;
  border: 1px solid var(--ae-accent-primary);
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
  font-family: inherit;
  font-size: 13px;
  font-weight: 600;
  outline: none;
}

.agent-row__actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}

.state-pill {
  font-size: 9.5px;
  font-weight: 700;
  padding: 2px 5px;
  border-radius: 4px;
  background: rgba(148, 163, 184, 0.14);
  color: var(--ae-text-muted);
}

.state-pill--amber {
  background: rgba(245, 158, 11, 0.16);
  color: var(--ae-amber-fg, #f59e0b);
}

.state-pill--blue {
  background: rgba(59, 130, 246, 0.16);
  color: var(--ae-accent-primary, #3b82f6);
}

.state-pill--working-pale {
  background: var(--ae-working-pale-bg);
  color: var(--ae-working-pale);
}

.state-pill--violet {
  background: var(--ae-violet-bg, rgba(167, 139, 250, 0.16));
  color: var(--ae-violet-fg, #ae9bff);
}

.agent-snippet {
  width: 100%;
  border: none;
  background: rgba(255, 255, 255, 0.02);
  border-radius: 5px;
  padding: 5px 7px;
  display: flex;
  align-items: center;
  gap: 7px;
  text-align: left;
  cursor: pointer;
  color: var(--ae-text-secondary);
  font-size: 11.5px;
}

.agent-snippet:hover {
  background: rgba(255, 255, 255, 0.04);
}

.agent-snippet__role {
  font-size: 10px;
  font-weight: 600;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.agent-snippet__text {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.agent-snippet__time {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.peek-box {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 6px 8px;
  border-radius: 5px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11px;
}

.peek-line {
  display: flex;
  gap: 6px;
}

.peek-line__role {
  color: var(--ae-text-muted);
  font-weight: 600;
  min-width: 26px;
}

.peek-line__text {
  color: var(--ae-text-secondary);
}

.quick-reply {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.menu-wrap {
  position: relative;
}

.pop-menu {
  position: absolute;
  right: 0;
  top: calc(100% + 4px);
  z-index: 40;
  min-width: 150px;
  padding: 4px;
  border-radius: 7px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border);
  box-shadow: 0 10px 24px rgba(0, 0, 0, 0.35);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.pop-menu__item {
  border: none;
  background: transparent;
  text-align: left;
  padding: 6px 8px;
  border-radius: 5px;
  font-size: 12px;
  color: var(--ae-text-primary);
  cursor: pointer;
}

.pop-menu__item:hover {
  background: var(--ae-bg-sunken);
}

.pop-menu__item--danger {
  color: var(--ae-rose-fg, #f43f5e);
}

/* ============================================================================
 * WIDGET 3: ACTION QUEUE (REVIEWS, APPROVALS & TASKS)
 * ============================================================================ */
.queue-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 360px;
  overflow-y: auto;
}

.queue-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.queue-row--amber {
  border-color: rgba(245, 158, 11, 0.4);
}

.queue-row__main {
  flex: 1;
  min-width: 0;
  cursor: pointer;
}

.queue-row__head {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
}

.queue-row__head strong {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.queue-row__sub {
  font-size: 11px;
  color: var(--ae-text-secondary);
  margin-top: 2px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.queue-row__actions {
  display: flex;
  gap: 4px;
  flex-shrink: 0;
}

.task-check {
  border: none;
  background: transparent;
  padding: 2px;
  cursor: pointer;
}

.task-check__box {
  display: block;
  width: 15px;
  height: 15px;
  border-radius: 4px;
  border: 1.5px solid var(--ae-border);
}

.task-check:hover .task-check__box {
  border-color: var(--ae-emerald-fg, #10b981);
  background: rgba(16, 185, 129, 0.12);
}

/* ============================================================================
 * WIDGET 4: GIT REPO PULSE
 * ============================================================================ */
.git-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 360px;
  overflow-y: auto;
}

.git-row {
  padding: 8px 10px;
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.git-row__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.git-row__id {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-size: 12.5px;
}

.git-row__actions {
  display: flex;
  gap: 4px;
}

.git-row__commit {
  font-size: 11px;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dirty-files {
  padding: 6px 8px;
  border-radius: 5px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  font-size: 10.5px;
  color: var(--ae-amber-fg, #f59e0b);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

/* ============================================================================
 * WIDGET 5: AI QUOTAS & SPEND
 * ============================================================================ */
.quota-stack {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.quota-card,
.spend-card {
  padding: 9px 10px;
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.quota-card__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.quota-card__who {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
}

.quota-windows {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.quota-win-inline {
  display: grid;
  grid-template-columns: minmax(38px, auto) 1fr 32px;
  align-items: center;
  gap: 8px;
  font-size: 11px;
  line-height: 1.1;
}

.quota-win-inline__label {
  color: var(--ae-text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 96px;
}

.quota-win-inline__track {
  min-width: 0;
}

.quota-win-inline__pct {
  text-align: right;
  font-weight: 650;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.quota-win {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.quota-win__meta {
  display: flex;
  justify-content: space-between;
  font-size: 10.5px;
  color: var(--ae-text-secondary);
}

.spend-bar {
  height: 7px;
  border-radius: 999px;
  background: rgba(148, 163, 184, 0.16);
  display: flex;
  overflow: hidden;
  gap: 1px;
}

.spend-bar__seg {
  height: 100%;
}

.spend-legend {
  display: flex;
  gap: 10px;
  flex-wrap: wrap;
  font-size: 10.5px;
  color: var(--ae-text-secondary);
}

.spend-legend__item {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.spend-swatch {
  width: 7px;
  height: 7px;
  border-radius: 2px;
}

/* ============================================================================
 * WIDGET 6: LIVE ACTIVITY
 * ============================================================================ */
.activity-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 280px;
  overflow-y: auto;
}

.activity-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 5px 8px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  font-size: 11.5px;
}

.activity-row__title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-primary);
}

.activity-row__time {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}
</style>

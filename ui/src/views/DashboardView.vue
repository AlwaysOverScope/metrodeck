<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import {
  formatKind,
  type AgentRuntime,
  type AgentTranscriptMessage,
  type ApprovalItem,
  type ClawtreeStatus,
  type DecideApprovalRequest,
  type GitStatusResponse,
  type IntegrationUsageSummary,
  type Project,
  type ProviderIntegration,
  type ServerEvent,
} from '@/types/protocol';
import AeProviderLogo from '@/components/AeProviderLogo.vue';
import AeApprovalCard from '@/components/AeApprovalCard.vue';
import AeDrawer from '@/components/AeDrawer.vue';
import AeUpsGaugeCard from '@/components/AeUpsGaugeCard.vue';

const app = useAppStore();
const router = useRouter();

// ============================================================================
// Unified Cross-Project Agent Fleet Model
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
  hostId?: string;
  sandboxId?: string;
  integrationId?: string | null;
  role?: string;
  folder?: string;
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

const completedKeys = ref<Set<string>>(new Set());
const prevStatusByKey = new Map<string, ClawtreeStatus>();

function isJustFinished(agent: FleetAgent): boolean {
  return agent.status === 'idle' && completedKeys.value.has(agent.key);
}

function clearCompleted(key: string) {
  if (!completedKeys.value.has(key)) return;
  const next = new Set(completedKeys.value);
  next.delete(key);
  completedKeys.value = next;
}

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
      hostId: a.host_id,
      sandboxId: a.sandbox_id,
      integrationId: a.integration_id ?? null,
      role: a.role,
      folder: ct?.folder,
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
      folder: c.folder,
    });
  }

  const priority: Record<ClawtreeStatus, number> = {
    needs_input: 0,
    working: 1,
    waiting_on_subagents: 2,
    idle: 3,
  };

  return out.sort((a, b) => {
    const pa = priority[a.status] ?? 4;
    const pb = priority[b.status] ?? 4;
    if (pa !== pb) return pa - pb;
    const fa = isJustFinished(a) ? 0 : 1;
    const fb = isJustFinished(b) ? 0 : 1;
    if (fa !== fb) return fa - fb;
    const ta = a.updatedAt ? Date.parse(a.updatedAt) : 0;
    const tb = b.updatedAt ? Date.parse(b.updatedAt) : 0;
    return tb - ta;
  });
});

watch(
  allFleetAgents,
  (list) => {
    let nextCompleted: Set<string> | null = null;
    const newlyFinishedEntityIds: string[] = [];
    for (const a of list) {
      const prev = prevStatusByKey.get(a.key);
      if (prev === 'working' && a.status === 'idle') {
        if (!nextCompleted) nextCompleted = new Set(completedKeys.value);
        nextCompleted.add(a.key);
        if (a.entityId) newlyFinishedEntityIds.push(a.entityId);
      } else if (a.status === 'working' && completedKeys.value.has(a.key)) {
        if (!nextCompleted) nextCompleted = new Set(completedKeys.value);
        nextCompleted.delete(a.key);
      }
      prevStatusByKey.set(a.key, a.status);
    }
    if (nextCompleted) {
      completedKeys.value = nextCompleted;
    }
    for (const id of newlyFinishedEntityIds) {
      void fetchAgentSnippet(id, true);
    }
  },
  { immediate: true }
);

// ============================================================================
// Filters & Search
// ============================================================================

type StatusFilter = 'all' | 'needs_input' | 'working' | 'idle';
const statusFilter = ref<StatusFilter>('all');
const projectFilter = ref<string>('all');
const searchQuery = ref('');
const searchInputEl = ref<HTMLInputElement | null>(null);

const fleetCounts = computed(() => {
  let needsInput = 0;
  let working = 0;
  let idle = 0;
  for (const a of allFleetAgents.value) {
    if (a.status === 'needs_input') needsInput++;
    else if (a.status === 'working' || a.status === 'waiting_on_subagents') working++;
    else idle++;
  }
  return {
    total: allFleetAgents.value.length,
    needsInput,
    working,
    idle,
  };
});

const filteredAgents = computed<FleetAgent[]>(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return allFleetAgents.value.filter((a) => {
    if (statusFilter.value === 'needs_input' && a.status !== 'needs_input') return false;
    if (
      statusFilter.value === 'working' &&
      a.status !== 'working' &&
      a.status !== 'waiting_on_subagents'
    ) {
      return false;
    }
    if (statusFilter.value === 'idle' && a.status !== 'idle') return false;

    if (projectFilter.value !== 'all' && a.projectId !== projectFilter.value) {
      return false;
    }

    if (q) {
      const snip = a.entityId ? snippets[a.entityId]?.lastText ?? '' : '';
      const acc = accountLabelForAgent(a);
      const hay = `${a.label} ${a.entityId ?? ''} ${a.projectName} ${a.runtime} ${acc} ${snip}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
});

// ============================================================================
// Live Transcript Snippets & Git Status
// ============================================================================

const snippets = reactive<Record<string, TranscriptSnippetState>>({});
const gitStatusByProject = reactive<Record<string, GitStatusResponse | null>>({});
const refreshingFleet = ref(false);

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
        messages: messages.slice(-6),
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
        messages: messages.slice(-6),
        lastRole: 'tool',
        lastToolName: tc.name,
        lastText: tc.summary || tc.name,
        lastModel,
        lastAt: m.created_at ?? null,
        turnCount: messages.length,
      };
    }
  }

  const last = messages[messages.length - 1];
  return {
    messages: messages.slice(-6),
    lastRole: 'empty',
    lastText: '',
    lastModel,
    lastAt: last.created_at ?? null,
    turnCount: messages.length,
  };
}

async function fetchAgentSnippet(entityId: string, force = false) {
  const existing = snippets[entityId];
  if (!force && existing && Date.now() - existing.fetchedAt < 4000) return;

  if (!existing) {
    snippets[entityId] = {
      loading: true,
      messages: [],
      lastRole: 'empty',
      lastText: '',
      turnCount: 0,
      fetchedAt: 0,
    };
  }

  try {
    const resp = await app.getAgentTranscript(entityId);
    const summary = summarizeTranscript(resp.messages ?? []);
    snippets[entityId] = {
      ...summary,
      loading: false,
      fetchedAt: Date.now(),
    };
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

async function refreshAllSnippets(onlyActive = false) {
  const targets = allFleetAgents.value.filter((a) => {
    if (!a.entityId) return false;
    if (onlyActive) return a.status === 'working' || a.status === 'needs_input';
    return true;
  });
  await Promise.all(targets.map((a) => fetchAgentSnippet(a.entityId!, true)));
}

async function refreshAllGitStatuses() {
  const list = app.projects.filter((p) => Boolean(p.workspace_seed || p.metadata?.git_local_path));
  await Promise.all(
    list.map(async (p) => {
      try {
        gitStatusByProject[p.id] = await app.projectGitStatus(p.id);
      } catch {
        gitStatusByProject[p.id] = null;
      }
    })
  );
}

async function handleFullRefresh() {
  if (refreshingFleet.value) return;
  refreshingFleet.value = true;
  try {
    await app.refreshAll(true);
    await Promise.all([
      refreshAllSnippets(false),
      refreshAllGitStatuses(),
      app.refreshUsage().catch(() => null),
    ]);
  } finally {
    refreshingFleet.value = false;
  }
}

// Live Wall-Panel Clock
const nowTick = ref(Date.now());
const wallClockTime = computed(() =>
  new Date(nowTick.value).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
);
const wallClockDate = computed(() =>
  new Date(nowTick.value).toLocaleDateString([], {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
  })
);

let activePollTimer: ReturnType<typeof setInterval> | null = null;
let fullPollTimer: ReturnType<typeof setInterval> | null = null;
let clockTimer: ReturnType<typeof setInterval> | null = null;

function onGlobalKeyDown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    if (openMenuKey.value) openMenuKey.value = null;
    if (showSpawnModal.value) showSpawnModal.value = false;
    return;
  }
  const tag = (e.target as HTMLElement | null)?.tagName?.toLowerCase();
  if (tag === 'input' || tag === 'textarea' || tag === 'select') return;
  if (e.key === '/') {
    e.preventDefault();
    searchInputEl.value?.focus();
  }
}

function onGlobalClick(e: MouseEvent) {
  if (!openMenuKey.value) return;
  const el = e.target as HTMLElement | null;
  if (el?.closest('.tile-menu-wrap')) return;
  openMenuKey.value = null;
  confirmShutdownKey.value = null;
}

onMounted(() => {
  void refreshAllSnippets(false);
  void refreshAllGitStatuses();
  void app.refreshUsage().catch(() => null);

  activePollTimer = setInterval(() => void refreshAllSnippets(true), 4500);
  fullPollTimer = setInterval(() => void refreshAllSnippets(false), 22000);
  clockTimer = setInterval(() => {
    nowTick.value = Date.now();
  }, 15000);

  window.addEventListener('keydown', onGlobalKeyDown);
  window.addEventListener('pointerdown', onGlobalClick);
});

onUnmounted(() => {
  if (activePollTimer) clearInterval(activePollTimer);
  if (fullPollTimer) clearInterval(fullPollTimer);
  if (clockTimer) clearInterval(clockTimer);
  window.removeEventListener('keydown', onGlobalKeyDown);
  window.removeEventListener('pointerdown', onGlobalClick);
});

watch(
  () => app.agents.map((a) => a.entity_id).join(','),
  () => void refreshAllSnippets(false)
);

watch(
  () => app.projects.map((p) => p.id).join(','),
  () => void refreshAllGitStatuses()
);

// ============================================================================
// Quota Gauges, Account Helpers & UPS Telemetry
// ============================================================================

const RING_RADIUS = 26;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

function ringOffset(pct: number): number {
  const clamped = Math.max(0, Math.min(100, pct));
  return RING_CIRCUMFERENCE * (1 - clamped / 100);
}

function shortAccountLabel(raw?: string | null, fallback?: string): string {
  const trimmed = raw?.trim();
  if (trimmed) {
    const emailMatch = trimmed.match(/^([^\s(]+@[^\s(]+)\s*\(.*\)$/);
    if (emailMatch) return emailMatch[1];
    return trimmed;
  }
  return fallback || 'Default';
}

function shortHandle(raw?: string | null, fallback?: string): string {
  const full = shortAccountLabel(raw, fallback);
  const at = full.indexOf('@');
  if (at > 0) return full.slice(0, at);
  return full;
}

function resolveAgentIntegration(agent: FleetAgent): ProviderIntegration | null {
  if (agent.integrationId) {
    const direct = integrationMap.value.get(agent.integrationId);
    if (direct) return direct;
  }
  const rt = agent.runtime.toLowerCase();
  return (
    app.integrations.find(
      (i) =>
        i.status === 'connected' &&
        i.is_default &&
        ((rt === 'claude' && formatKind(i.provider) === 'anthropic') ||
          (rt === 'agy' && formatKind(i.provider) === 'gemini') ||
          (rt === 'codex' && formatKind(i.provider) === 'openai') ||
          i.supported_runtimes.some((r) => formatKind(r) === rt))
    ) ?? null
  );
}

function accountLabelForAgent(agent: FleetAgent): string {
  const intg = resolveAgentIntegration(agent);
  if (!intg) return '';
  return shortAccountLabel(intg.account_label, intg.name);
}

function maxUsedPctForSub(sub: IntegrationUsageSummary): number {
  const vals: number[] = [];
  if (sub.session_window) vals.push(sub.session_window.used_pct);
  if (sub.weekly_window) vals.push(sub.weekly_window.used_pct);
  return vals.length ? Math.max(...vals) : 0;
}

function agentAccountQuotaPct(agent: FleetAgent): number | null {
  const intg = resolveAgentIntegration(agent);
  if (!intg) return null;
  const sub = subscriptionByIntegrationId.value.get(intg.id);
  if (!sub) return null;
  return maxUsedPctForSub(sub);
}

function compatibleIntegrationsForRuntime(rt: string): ProviderIntegration[] {
  const normalized = rt.toLowerCase();
  return app.connectedIntegrations.filter((i) => {
    const p = formatKind(i.provider);
    if (normalized === 'claude') return p === 'anthropic' || i.supported_runtimes.includes('claude');
    if (normalized === 'agy') return p === 'gemini' || i.supported_runtimes.includes('agy');
    if (normalized === 'codex') return p === 'openai' || i.supported_runtimes.includes('codex');
    return true;
  });
}

const subscriptions = computed(() => app.usageSummary?.subscriptions ?? []);
const highQuotaSubs = computed(() =>
  subscriptions.value.filter((s) => maxUsedPctForSub(s) >= 85)
);

function quotaStrokeColor(pct: number): string {
  if (pct >= 95) return 'var(--ae-rose-fg)';
  if (pct >= 75) return 'var(--ae-amber-fg)';
  return 'var(--ae-emerald-fg)';
}

const upsNodes = computed(() => app.infraNodes.filter((n) => Boolean(n.ups)));
const primaryUps = computed(() => upsNodes.value[0] ?? null);

// ============================================================================
// Inline Agent Actions
// ============================================================================

const expandedPeekKeys = ref<Set<string>>(new Set());
const promptOpenKey = ref<string | null>(null);
const promptDrafts = reactive<Record<string, string>>({});
const sendingPromptKey = ref<string | null>(null);
const busyAgentKeys = ref<Set<string>>(new Set());
const openMenuKey = ref<string | null>(null);
const confirmShutdownKey = ref<string | null>(null);

function isPeeking(key: string): boolean {
  return expandedPeekKeys.value.has(key);
}

function togglePeek(agent: FleetAgent) {
  clearCompleted(agent.key);
  const next = new Set(expandedPeekKeys.value);
  if (next.has(agent.key)) {
    next.delete(agent.key);
  } else {
    next.add(agent.key);
    if (agent.entityId) void fetchAgentSnippet(agent.entityId, true);
  }
  expandedPeekKeys.value = next;
}

function toggleQuickPrompt(agent: FleetAgent) {
  clearCompleted(agent.key);
  if (promptOpenKey.value === agent.key) {
    promptOpenKey.value = null;
    return;
  }
  promptOpenKey.value = agent.key;
  void nextTick(() => {
    const el = document.querySelector<HTMLTextAreaElement>(
      `[data-quick-prompt="${CSS.escape(agent.key)}"]`
    );
    el?.focus();
  });
}

async function sendQuickPrompt(agent: FleetAgent) {
  const text = (promptDrafts[agent.key] ?? '').trim();
  if (!text || sendingPromptKey.value === agent.key) return;
  sendingPromptKey.value = agent.key;
  try {
    if (agent.entityId) {
      await app.promptAgent(agent.entityId, { prompt: text });
    } else if (agent.clawtreeName) {
      await app.clawtreeSend({ to: agent.clawtreeName, message: text });
    }
    promptDrafts[agent.key] = '';
    promptOpenKey.value = null;
    app.addToast('success', `Sent to ${agent.label}`, text.slice(0, 80));
    if (agent.entityId) {
      setTimeout(() => void fetchAgentSnippet(agent.entityId!, true), 900);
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
  clearCompleted(agent.key);
  if (agent.projectId) {
    app.setActiveProject(agent.projectId);
  }
  void router.push({
    path: '/',
    query: {
      ...(agent.projectId ? { project: agent.projectId } : {}),
      agent: agent.entityId ?? agent.key,
      mode,
    },
  });
}

function openProjectIn(projectId: string, path: '/' | '/projects' | '/git') {
  app.setActiveProject(projectId);
  void router.push(path);
}

async function handleInterrupt(agent: FleetAgent) {
  if (!agent.entityId || busyAgentKeys.value.has(agent.key)) return;
  busyAgentKeys.value.add(agent.key);
  try {
    await app.interruptAgent(agent.entityId);
    setTimeout(() => void fetchAgentSnippet(agent.entityId!, true), 600);
  } catch (err) {
    app.addToast('danger', 'Interrupt failed', err instanceof Error ? err.message : String(err));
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
    app.addToast('danger', 'Fork failed', err instanceof Error ? err.message : String(err));
  } finally {
    busyAgentKeys.value.delete(agent.key);
  }
}

async function handleSwitchAccount(agent: FleetAgent, integrationId: string) {
  openMenuKey.value = null;
  if (!agent.entityId) return;
  try {
    await app.setAgentIntegration(agent.entityId, integrationId);
  } catch (err) {
    app.addToast('danger', 'Account switch failed', err instanceof Error ? err.message : String(err));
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
    app.addToast('danger', 'Shutdown failed', err instanceof Error ? err.message : String(err));
  } finally {
    busyAgentKeys.value.delete(agent.key);
  }
}

async function copyId(id: string) {
  openMenuKey.value = null;
  try {
    await navigator.clipboard.writeText(id);
    app.addToast('success', 'Copied Agent ID', id);
  } catch {
    app.addToast('info', 'Agent ID', id);
  }
}

function toggleRowMenu(key: string) {
  confirmShutdownKey.value = null;
  openMenuKey.value = openMenuKey.value === key ? null : key;
}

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

watch(
  () => spawnForm.runtime,
  () => {
    const compat = spawnCompatibleIntegrations.value;
    if (!compat.some((i) => i.id === spawnForm.integration_id)) {
      const def = compat.find((i) => i.is_default) ?? compat[0];
      spawnForm.integration_id = def?.id ?? '';
    }
  }
);

function openSpawnModal(projectId?: string | null) {
  const targetPid =
    projectId ??
    (projectFilter.value !== 'all'
      ? projectFilter.value
      : app.activeProject?.id ?? app.projects[0]?.id ?? '');
  spawnForm.project_id = targetPid;
  const proj = targetPid ? projectMap.value.get(targetPid) : undefined;
  spawnForm.workspace_seed = proj?.workspace_seed ?? '';
  spawnForm.name = '';
  spawnForm.role = 'worker';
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
    app.addToast('success', `Spawning ${spawnForm.name.trim()}`, `${spawnForm.runtime} agent queued`);
  } catch (err) {
    app.addToast('danger', 'Spawn failed', err instanceof Error ? err.message : String(err));
  } finally {
    spawning.value = false;
  }
}

// ============================================================================
// Attention, Stations & Activity Feed
// ============================================================================

const inspectingApproval = ref<ApprovalItem | null>(null);

const agentsNeedingInputList = computed(() =>
  allFleetAgents.value.filter((a) => a.status === 'needs_input')
);

const attentionCount = computed(
  () =>
    app.pendingApprovals.length +
    agentsNeedingInputList.value.length +
    app.criticalUpsNodes.length +
    highQuotaSubs.value.length
);

const stationList = computed(() => app.managedInfras);
const healthyStationCount = computed(
  () => stationList.value.filter((s) => s.health === 'healthy').length
);

function queuedCommandForApproval(approvalId: string): string | undefined {
  return app.outbox.find(
    (e) =>
      e.command.action.type === 'decide_approval' &&
      e.command.action.approval_id === approvalId
  )?.command.command_id;
}

async function handleDecideApproval(payload: {
  approvalId: string;
  decision: DecideApprovalRequest;
}) {
  await app.decideApproval(payload.approvalId, payload.decision);
  inspectingApproval.value = null;
}

function describeEvent(
  ev: ServerEvent
): { title: string; tone: 'blue' | 'emerald' | 'amber' | 'rose' | 'muted' } {
  const payload =
    ev.payload && typeof ev.payload === 'object' && !Array.isArray(ev.payload)
      ? (ev.payload as Record<string, unknown>)
      : {};
  const agent = ev.entity_id
    ? allFleetAgents.value.find((a) => a.entityId === ev.entity_id)
    : undefined;
  const who = agent?.label ?? (ev.entity_id ? ev.entity_id.slice(0, 14) : '');

  switch (ev.event_type) {
    case 'agent.status_changed': {
      const st = String(payload.status ?? '');
      if (st === 'working') return { title: `${who || 'Agent'} started working`, tone: 'blue' };
      if (st === 'needs_input') return { title: `${who || 'Agent'} needs your input`, tone: 'amber' };
      if (st === 'idle') return { title: `${who || 'Agent'} finished turn`, tone: 'emerald' };
      if (st === 'error') return { title: `${who || 'Agent'} hit an error`, tone: 'rose' };
      return { title: `${who || 'Agent'} → ${st || 'updated'}`, tone: 'muted' };
    }
    case 'agent.spawned':
      return { title: `Spawned ${String(payload.name ?? who ?? 'agent')}`, tone: 'blue' };
    case 'agent.prompted':
      return { title: `Prompted ${who || 'agent'}`, tone: 'blue' };
    case 'agent.shutdown':
      return { title: `Shut down ${who || 'agent'}`, tone: 'muted' };
    case 'project.created':
      return { title: `Created project ${String(payload.name ?? '')}`, tone: 'emerald' };
    case 'task.created':
      return { title: `New task: ${String(payload.title ?? '')}`, tone: 'blue' };
    case 'task.updated':
      return { title: `Updated task ${String(payload.title ?? ev.entity_id ?? '')}`, tone: 'emerald' };
    case 'approval.created':
      return { title: `Review requested: ${String(payload.title ?? '')}`, tone: 'amber' };
    case 'approval.decided':
      return { title: `Approval ${payload.approved ? 'approved' : 'denied'}`, tone: 'emerald' };
    default:
      return { title: `${ev.event_type}${who ? ` · ${who}` : ''}`, tone: 'muted' };
  }
}

const recentFeed = computed(() =>
  app.eventLog.slice(0, 10).map((ev) => ({
    seq: ev.seq,
    createdAt: ev.created_at,
    ...describeEvent(ev),
  }))
);

function formatRelative(iso?: string | null): string {
  if (!iso) return '—';
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return '—';
  const diffSec = Math.max(0, Math.floor((nowTick.value - ts) / 1000));
  if (diffSec < 45) return 'just now';
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}

function shortModelName(model?: string | null): string {
  if (!model) return '';
  return model.replace(/^models\//, '').replace(/^anthropic\//, '');
}

function projectStatusDot(projectId: string): 'amber' | 'blue' | 'idle' {
  const list = allFleetAgents.value.filter((a) => a.projectId === projectId);
  if (list.some((a) => a.status === 'needs_input')) return 'amber';
  if (list.some((a) => a.status === 'working')) return 'blue';
  return 'idle';
}

function statusLabelFor(agent: FleetAgent): string {
  if (agent.status === 'needs_input') return 'Needs Input';
  if (agent.status === 'working' || agent.status === 'waiting_on_subagents') return 'Working';
  if (isJustFinished(agent)) return 'Finished';
  return 'Idle';
}
</script>

<template>
  <div class="iot-scroll">
    <div class="iot-canvas">
      <!-- ==================================================================
           1. BIG WALL-PANEL HEADER (CLOCK, LIVE STATUS, SEARCH & SPAWN)
           ================================================================== -->
      <header class="iot-header">
        <div class="iot-header__left">
          <div class="iot-clock">
            <span class="iot-clock__time mono">{{ wallClockTime }}</span>
            <span class="iot-clock__date">{{ wallClockDate }}</span>
          </div>
          <div class="iot-live-pill">
            <span
              class="iot-dot"
              :class="
                app.syncState === 'live_sse'
                  ? 'iot-dot--emerald iot-dot--pulse'
                  : app.syncState === 'offline'
                    ? 'iot-dot--rose'
                    : 'iot-dot--amber iot-dot--pulse'
              "
            />
            <span>
              {{
                app.syncState === 'live_sse'
                  ? 'System Online'
                  : app.syncState === 'offline'
                    ? 'Offline Mode'
                    : 'Syncing…'
              }}
            </span>
            <span class="mono muted">#{{ app.lastSeenSeq }}</span>
          </div>
        </div>

        <div class="iot-header__right">
          <div class="iot-search">
            <svg viewBox="0 0 18 18" width="16" height="16" fill="none" aria-hidden="true">
              <circle cx="8" cy="8" r="5.2" stroke="currentColor" stroke-width="1.6" />
              <path d="M12 12l3.5 3.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
            </svg>
            <input
              ref="searchInputEl"
              v-model="searchQuery"
              type="text"
              class="iot-search__input"
              placeholder="Search agents, projects, turns…"
              aria-label="Search fleet"
            />
            <button
              v-if="searchQuery"
              type="button"
              class="iot-search__clear"
              aria-label="Clear search"
              @click="searchQuery = ''"
            >
              ×
            </button>
          </div>

          <button
            type="button"
            class="iot-btn iot-btn--ghost"
            :disabled="refreshingFleet"
            title="Refresh live telemetry"
            @click="handleFullRefresh"
          >
            <span :class="{ spin: refreshingFleet }">↻</span>
            <span>Refresh</span>
          </button>

          <button
            type="button"
            class="iot-btn iot-btn--primary"
            @click="openSpawnModal()"
          >
            + Spawn Agent
          </button>
        </div>
      </header>

      <!-- ==================================================================
           2. IOT HERO TELEMETRY TILES (BIG, BOLD, GLANCEABLE METERS)
           ================================================================== -->
      <section class="hero-grid" aria-label="System overview gauges">
        <!-- TILE 1: AGENT FLEET -->
        <button
          type="button"
          class="iot-tile hero-tile"
          :class="{
            'hero-tile--amber': fleetCounts.needsInput > 0,
            'hero-tile--blue': fleetCounts.needsInput === 0 && fleetCounts.working > 0,
          }"
          @click="statusFilter = 'all'; projectFilter = 'all'"
        >
          <div class="hero-tile__head">
            <span class="hero-tile__label">Agent Fleet</span>
            <span
              class="iot-dot iot-dot--lg"
              :class="
                fleetCounts.needsInput > 0
                  ? 'iot-dot--amber iot-dot--pulse'
                  : fleetCounts.working > 0
                    ? 'iot-dot--blue iot-dot--pulse'
                    : 'iot-dot--emerald'
              "
            />
          </div>
          <div class="hero-tile__big mono">{{ fleetCounts.total }}</div>
          <div class="hero-tile__chips">
            <span class="hero-chip" :class="{ 'hero-chip--blue': fleetCounts.working > 0 }">
              <span class="iot-dot iot-dot--blue" /> {{ fleetCounts.working }} Working
            </span>
            <span class="hero-chip" :class="{ 'hero-chip--amber': fleetCounts.needsInput > 0 }">
              <span class="iot-dot iot-dot--amber" /> {{ fleetCounts.needsInput }} Input
            </span>
            <span class="hero-chip">
              <span class="iot-dot iot-dot--muted" /> {{ fleetCounts.idle }} Idle
            </span>
          </div>
        </button>

        <!-- TILE 2: ATTENTION & INBOX -->
        <button
          type="button"
          class="iot-tile hero-tile"
          :class="{
            'hero-tile--amber': attentionCount > 0 && app.criticalUpsNodes.length === 0,
            'hero-tile--rose': app.criticalUpsNodes.length > 0,
            'hero-tile--emerald': attentionCount === 0,
          }"
          @click="
            app.pendingApprovals.length > 0
              ? (inspectingApproval = app.pendingApprovals[0])
              : fleetCounts.needsInput > 0
                ? (statusFilter = 'needs_input')
                : router.push('/approvals')
          "
        >
          <div class="hero-tile__head">
            <span class="hero-tile__label">Attention &amp; Inbox</span>
            <span
              class="iot-dot iot-dot--lg"
              :class="
                app.criticalUpsNodes.length > 0
                  ? 'iot-dot--rose iot-dot--pulse'
                  : attentionCount > 0
                    ? 'iot-dot--amber iot-dot--pulse'
                    : 'iot-dot--emerald'
              "
            />
          </div>
          <div class="hero-tile__big mono">
            <template v-if="attentionCount === 0">Clear</template>
            <template v-else>{{ attentionCount }}</template>
          </div>
          <div class="hero-tile__sub">
            <template v-if="attentionCount === 0">
              No pending approvals or alerts
            </template>
            <template v-else>
              <span v-if="app.pendingApprovals.length">{{ app.pendingApprovals.length }} approval{{ app.pendingApprovals.length === 1 ? '' : 's' }}</span>
              <span v-if="agentsNeedingInputList.length"> · {{ agentsNeedingInputList.length }} waiting reply</span>
              <span v-if="highQuotaSubs.length"> · {{ highQuotaSubs.length }} limit warning</span>
            </template>
          </div>
        </button>

        <!-- TILE 3: LIVE QUOTA CIRCULAR RING GAUGES -->
        <RouterLink to="/usage" class="iot-tile hero-tile hero-tile--gauges">
          <div class="hero-tile__head">
            <span class="hero-tile__label">Account Quotas</span>
            <span class="hero-tile__link">Limits →</span>
          </div>

          <div v-if="subscriptions.length === 0" class="hero-tile__sub" style="margin-top: 12px">
            No subscription accounts connected yet.
          </div>

          <div v-else class="gauge-strip">
            <div
              v-for="sub in subscriptions.slice(0, 3)"
              :key="sub.integration_id"
              class="ring-gauge"
              :title="`${shortAccountLabel(sub.account_label, sub.name)} (${sub.plan_label || 'Sub'})`"
            >
              <div class="ring-gauge__svg-wrap">
                <svg viewBox="0 0 64 64" class="ring-gauge__svg" aria-hidden="true">
                  <circle
                    cx="32"
                    cy="32"
                    :r="RING_RADIUS"
                    class="ring-gauge__track"
                  />
                  <circle
                    cx="32"
                    cy="32"
                    :r="RING_RADIUS"
                    class="ring-gauge__fill"
                    :style="{
                      stroke: quotaStrokeColor(maxUsedPctForSub(sub)),
                      strokeDasharray: RING_CIRCUMFERENCE,
                      strokeDashoffset: ringOffset(maxUsedPctForSub(sub)),
                    }"
                  />
                </svg>
                <span class="ring-gauge__val mono">
                  {{ Math.round(maxUsedPctForSub(sub)) }}%
                </span>
              </div>
              <div class="ring-gauge__name">{{ shortHandle(sub.account_label, sub.name) }}</div>
              <div class="ring-gauge__sub mono">
                <template v-if="sub.session_window">{{ Math.round(sub.session_window.used_pct) }}% 5h</template>
                <template v-if="sub.weekly_window"> · {{ Math.round(sub.weekly_window.used_pct) }}% 7d</template>
              </div>
            </div>
          </div>
        </RouterLink>

        <!-- TILE 4: HOMELAB POWER / STATIONS & SPEC NOTEPAD PULSE -->
        <button
          type="button"
          class="iot-tile hero-tile"
          :class="{ 'hero-tile--rose': app.criticalUpsNodes.length > 0 }"
          @click="primaryUps ? router.push('/infra') : router.push('/projects')"
        >
          <template v-if="primaryUps && primaryUps.ups">
            <div class="hero-tile__head">
              <span class="hero-tile__label">{{ primaryUps.name }}</span>
              <span class="mono hero-tile__link">{{ primaryUps.ups.status }}</span>
            </div>
            <div class="hero-tile__big mono">
              {{ primaryUps.ups.battery_charge_pct?.toFixed(0) ?? '—' }}%
            </div>
            <div class="hero-tile__sub">
              Load {{ primaryUps.ups.load_pct?.toFixed(0) ?? '—' }}%
              <template v-if="primaryUps.ups.output_watts != null">
                · {{ primaryUps.ups.output_watts }}W
              </template>
            </div>
          </template>
          <template v-else>
            <div class="hero-tile__head">
              <span class="hero-tile__label">Workspace &amp; Stations</span>
              <span class="hero-tile__link">Spec Notepad →</span>
            </div>
            <div class="hero-tile__split">
              <div>
                <div class="hero-tile__big mono">{{ app.projects.length }}</div>
                <div class="hero-tile__sub">Projects</div>
              </div>
              <div class="hero-tile__divider" />
              <div>
                <div class="hero-tile__big mono">{{ stationList.length || 1 }}</div>
                <div class="hero-tile__sub">
                  {{ stationList.length > 0 ? `${healthyStationCount} Online` : 'Local Station' }}
                </div>
              </div>
            </div>
          </template>
        </button>
      </section>

      <!-- ==================================================================
           3. HIGH-VISIBILITY ATTENTION BANNER (ONLY WHEN ACTION IS NEEDED)
           ================================================================== -->
      <section v-if="attentionCount > 0" class="attention-deck" aria-label="Items needing attention">
        <div
          v-for="ups in app.criticalUpsNodes"
          :key="ups.node_id"
          class="attn-banner attn-banner--rose"
        >
          <span class="iot-dot iot-dot--lg iot-dot--rose iot-dot--pulse" />
          <div class="attn-banner__text">
            <strong>{{ ups.name }}</strong>
            <span class="mono">{{ ups.ups?.status }} · {{ ups.ups?.battery_charge_pct?.toFixed(0) ?? '—' }}% battery</span>
          </div>
          <button type="button" class="iot-btn iot-btn--sm" @click="router.push('/infra')">
            Inspect Station →
          </button>
        </div>

        <div
          v-for="agent in agentsNeedingInputList"
          :key="agent.key"
          class="attn-banner attn-banner--amber"
        >
          <span class="iot-dot iot-dot--lg iot-dot--amber iot-dot--pulse" />
          <div class="attn-banner__text">
            <strong>{{ agent.label }}</strong>
            <span>{{ agent.projectName }} · Waiting for your reply</span>
          </div>
          <div class="attn-banner__actions">
            <button type="button" class="iot-btn iot-btn--sm" @click="toggleQuickPrompt(agent)">
              Quick Reply
            </button>
            <button type="button" class="iot-btn iot-btn--sm iot-btn--primary" @click="jumpToAgent(agent, 'chat')">
              Open Chat →
            </button>
          </div>
        </div>

        <div
          v-for="item in app.pendingApprovals.slice(0, 3)"
          :key="item.id"
          class="attn-banner attn-banner--amber"
        >
          <span class="iot-dot iot-dot--lg iot-dot--amber iot-dot--pulse" />
          <div class="attn-banner__text">
            <strong>{{ item.title }}</strong>
            <span>{{ item.summary }}</span>
          </div>
          <button type="button" class="iot-btn iot-btn--sm iot-btn--primary" @click="inspectingApproval = item">
            Review →
          </button>
        </div>

        <div
          v-for="sub in highQuotaSubs"
          :key="sub.integration_id"
          class="attn-banner"
          :class="maxUsedPctForSub(sub) >= 98 ? 'attn-banner--rose' : 'attn-banner--amber'"
        >
          <span
            class="iot-dot iot-dot--lg"
            :class="maxUsedPctForSub(sub) >= 98 ? 'iot-dot--rose' : 'iot-dot--amber'"
          />
          <div class="attn-banner__text">
            <strong>{{ shortAccountLabel(sub.account_label, sub.name) }}</strong>
            <span class="mono">{{ Math.round(maxUsedPctForSub(sub)) }}% limit reached ({{ sub.plan_label || 'Subscription' }})</span>
          </div>
          <RouterLink to="/usage" class="iot-btn iot-btn--sm">
            Manage Limits →
          </RouterLink>
        </div>
      </section>

      <!-- ==================================================================
           4. BIG FILTER PILLS (STATUS + PROJECTS)
           ================================================================== -->
      <section class="filter-bar" aria-label="Fleet filters">
        <div class="filter-group">
          <button
            type="button"
            class="big-pill"
            :class="{ 'big-pill--active': statusFilter === 'all' }"
            @click="statusFilter = 'all'"
          >
            All Agents <span class="big-pill__count mono">{{ fleetCounts.total }}</span>
          </button>
          <button
            type="button"
            class="big-pill"
            :class="{
              'big-pill--active': statusFilter === 'needs_input',
              'big-pill--amber': fleetCounts.needsInput > 0,
            }"
            @click="statusFilter = statusFilter === 'needs_input' ? 'all' : 'needs_input'"
          >
            <span v-if="fleetCounts.needsInput > 0" class="iot-dot iot-dot--amber iot-dot--pulse" />
            Needs Input <span class="big-pill__count mono">{{ fleetCounts.needsInput }}</span>
          </button>
          <button
            type="button"
            class="big-pill"
            :class="{
              'big-pill--active': statusFilter === 'working',
              'big-pill--blue': fleetCounts.working > 0,
            }"
            @click="statusFilter = statusFilter === 'working' ? 'all' : 'working'"
          >
            <span v-if="fleetCounts.working > 0" class="iot-dot iot-dot--blue iot-dot--pulse" />
            Working <span class="big-pill__count mono">{{ fleetCounts.working }}</span>
          </button>
          <button
            type="button"
            class="big-pill"
            :class="{ 'big-pill--active': statusFilter === 'idle' }"
            @click="statusFilter = statusFilter === 'idle' ? 'all' : 'idle'"
          >
            Idle <span class="big-pill__count mono">{{ fleetCounts.idle }}</span>
          </button>
        </div>

        <div v-if="app.projects.length > 0" class="filter-group">
          <button
            type="button"
            class="big-pill"
            :class="{ 'big-pill--active': projectFilter === 'all' }"
            @click="projectFilter = 'all'"
          >
            All Projects
          </button>
          <button
            v-for="p in app.projects"
            :key="p.id"
            type="button"
            class="big-pill"
            :class="{ 'big-pill--active': projectFilter === p.id }"
            @click="projectFilter = projectFilter === p.id ? 'all' : p.id"
          >
            <span class="iot-dot" :class="`iot-dot--${projectStatusDot(p.id)}`" />
            <span>{{ p.name }}</span>
            <span
              v-if="gitStatusByProject[p.id]?.configured && gitStatusByProject[p.id]?.branch"
              class="big-pill__git mono"
              :class="{ 'big-pill__git--dirty': gitStatusByProject[p.id]?.dirty }"
            >
              {{ gitStatusByProject[p.id]?.branch }}<template v-if="gitStatusByProject[p.id]?.dirty"> *{{ gitStatusByProject[p.id]?.changed_files.length }}</template>
            </span>
          </button>
        </div>
      </section>

      <!-- ==================================================================
           5. BIG IOT AGENT ENTITY TILES GRID
           ================================================================== -->
      <section aria-label="Agent fleet tiles">
        <div v-if="filteredAgents.length === 0" class="iot-tile empty-tile">
          <div class="empty-tile__title">
            {{
              allFleetAgents.length === 0
                ? 'No agent sessions running yet'
                : 'No agents match your current filter'
            }}
          </div>
          <p class="empty-tile__sub">
            {{
              allFleetAgents.length === 0
                ? 'Spawn a Claude, AGY, or Codex agent into any project to monitor and control it from this panel.'
                : 'Reset the filter pills or search query to see every session.'
            }}
          </p>
          <div class="empty-tile__actions">
            <button
              v-if="allFleetAgents.length > 0"
              type="button"
              class="iot-btn iot-btn--ghost"
              @click="statusFilter = 'all'; projectFilter = 'all'; searchQuery = ''"
            >
              Show All Agents
            </button>
            <button type="button" class="iot-btn iot-btn--primary" @click="openSpawnModal()">
              + Spawn Agent
            </button>
          </div>
        </div>

        <div v-else class="agent-grid">
          <article
            v-for="agent in filteredAgents"
            :key="agent.key"
            class="iot-tile agent-tile"
            :class="{
              'agent-tile--needs-input': agent.status === 'needs_input',
              'agent-tile--working': agent.status === 'working' || agent.status === 'waiting_on_subagents',
              'agent-tile--finished': isJustFinished(agent),
            }"
          >
            <!-- TOP: Provider Logo + Name + Big State Pill -->
            <div class="agent-tile__top">
              <div class="agent-tile__identity">
                <AeProviderLogo :provider="agent.runtime" size="md" />
                <div class="agent-tile__titles">
                  <button
                    type="button"
                    class="agent-tile__name"
                    :title="`Open ${agent.label} in Workspace`"
                    @click="jumpToAgent(agent, 'chat')"
                  >
                    {{ agent.label }}
                  </button>
                  <div class="agent-tile__sub">
                    <span class="tag tag--project">{{ agent.projectName }}</span>
                    <span class="tag mono">{{ agent.runtime }}</span>
                    <span
                      v-if="agent.entityId && snippets[agent.entityId]?.lastModel"
                      class="tag mono"
                    >
                      {{ shortModelName(snippets[agent.entityId]?.lastModel) }}
                    </span>
                  </div>
                </div>
              </div>

              <div class="agent-tile__state-col">
                <span
                  class="status-pill"
                  :class="{
                    'status-pill--amber': agent.status === 'needs_input',
                    'status-pill--blue': agent.status === 'working' || agent.status === 'waiting_on_subagents',
                    'status-pill--emerald': isJustFinished(agent),
                    'status-pill--idle': agent.status === 'idle' && !isJustFinished(agent),
                  }"
                >
                  <span
                    class="iot-dot"
                    :class="{
                      'iot-dot--amber iot-dot--pulse': agent.status === 'needs_input',
                      'iot-dot--blue iot-dot--pulse': agent.status === 'working' || agent.status === 'waiting_on_subagents',
                      'iot-dot--emerald': isJustFinished(agent),
                      'iot-dot--muted': agent.status === 'idle' && !isJustFinished(agent),
                    }"
                  />
                  <span>{{ statusLabelFor(agent) }}</span>
                </span>
                <span class="agent-tile__time mono">
                  {{ formatRelative((agent.entityId && snippets[agent.entityId]?.lastAt) || agent.updatedAt) }}
                </span>
              </div>
            </div>

            <!-- ACCOUNT & QUOTA LINE -->
            <div v-if="accountLabelForAgent(agent)" class="agent-tile__account">
              <span
                class="account-tag"
                :class="{
                  'account-tag--warn': (agentAccountQuotaPct(agent) ?? 0) >= 85 && (agentAccountQuotaPct(agent) ?? 0) < 98,
                  'account-tag--danger': (agentAccountQuotaPct(agent) ?? 0) >= 98,
                }"
              >
                {{ accountLabelForAgent(agent) }}
                <template v-if="agentAccountQuotaPct(agent) !== null && agentAccountQuotaPct(agent)! >= 85">
                  · {{ Math.round(agentAccountQuotaPct(agent)!) }}% quota
                </template>
              </span>
            </div>

            <!-- READABLE LAST-TURN ACTIVITY BUBBLE -->
            <button
              type="button"
              class="turn-bubble"
              :title="isPeeking(agent.key) ? 'Hide recent turns' : 'Click to expand recent turns'"
              @click="togglePeek(agent)"
            >
              <div class="turn-bubble__head">
                <span
                  v-if="agent.entityId && snippets[agent.entityId]?.loading"
                  class="turn-role"
                >
                  Syncing…
                </span>
                <span
                  v-else-if="agent.entityId && snippets[agent.entityId]?.lastRole === 'assistant'"
                  class="turn-role turn-role--agent"
                >
                  Agent Response
                </span>
                <span
                  v-else-if="agent.entityId && snippets[agent.entityId]?.lastRole === 'tool'"
                  class="turn-role turn-role--tool mono"
                >
                  Tool · {{ snippets[agent.entityId].lastToolName || 'Call' }}
                </span>
                <span
                  v-else-if="agent.entityId && snippets[agent.entityId]?.lastRole === 'user'"
                  class="turn-role turn-role--user"
                >
                  Your Prompt
                </span>
                <span v-else class="turn-role">Ready</span>

                <span
                  v-if="agent.entityId && (snippets[agent.entityId]?.turnCount ?? 0) > 0"
                  class="turn-bubble__count mono"
                >
                  {{ snippets[agent.entityId].turnCount }} turns {{ isPeeking(agent.key) ? '▴' : '▾' }}
                </span>
              </div>

              <div class="turn-bubble__body">
                <template v-if="agent.entityId && snippets[agent.entityId]?.loading">
                  Loading latest transcript turn…
                </template>
                <template v-else-if="agent.entityId && snippets[agent.entityId]?.lastText">
                  {{ snippets[agent.entityId].lastText }}
                </template>
                <template v-else>
                  Fresh session — tap Prompt below to give this agent a task.
                </template>
              </div>
            </button>

            <!-- EXPANDED RECENT TURNS PEEK -->
            <div v-if="isPeeking(agent.key) && agent.entityId" class="peek-drawer">
              <div class="peek-drawer__head">
                <span>Recent Turns</span>
                <button
                  type="button"
                  class="text-link"
                  @click="jumpToAgent(agent, 'chat')"
                >
                  Full Conversation →
                </button>
              </div>
              <div v-if="!(snippets[agent.entityId]?.messages.length)" class="muted" style="font-size: 13px">
                No turns yet.
              </div>
              <div v-else class="peek-drawer__list">
                <div
                  v-for="msg in snippets[agent.entityId].messages"
                  :key="msg.id"
                  class="peek-item"
                  :class="`peek-item--${msg.role}`"
                >
                  <div class="peek-item__meta">
                    <span class="mono">{{ msg.role === 'user' ? 'YOU' : msg.role.toUpperCase() }}</span>
                    <span v-if="msg.created_at" class="mono muted">{{ formatRelative(msg.created_at) }}</span>
                  </div>
                  <div v-if="msg.tool_calls && msg.tool_calls.length > 0" class="peek-item__tools">
                    <span
                      v-for="(tc, idx) in msg.tool_calls.slice(0, 2)"
                      :key="idx"
                      class="tool-chip mono"
                    >
                      {{ tc.name }}: {{ tc.summary.slice(0, 60) }}
                    </span>
                  </div>
                  <div v-if="cleanSnippetText(msg.text)" class="peek-item__text">
                    {{ cleanSnippetText(msg.text).slice(0, 260) }}<template v-if="cleanSnippetText(msg.text).length > 260">…</template>
                  </div>
                </div>
              </div>
            </div>

            <!-- INLINE QUICK-PROMPT BOX -->
            <div v-if="promptOpenKey === agent.key" class="inline-prompt">
              <textarea
                :data-quick-prompt="agent.key"
                v-model="promptDrafts[agent.key]"
                rows="3"
                class="inline-prompt__input"
                :placeholder="`Send a message to ${agent.label}… (Enter to send)`"
                @keydown="onQuickPromptKeydown($event, agent)"
              />
              <div class="inline-prompt__actions">
                <button type="button" class="iot-btn iot-btn--sm iot-btn--ghost" @click="promptOpenKey = null">
                  Cancel
                </button>
                <button
                  type="button"
                  class="iot-btn iot-btn--sm iot-btn--primary"
                  :disabled="!(promptDrafts[agent.key] ?? '').trim() || sendingPromptKey === agent.key"
                  @click="sendQuickPrompt(agent)"
                >
                  {{ sendingPromptKey === agent.key ? 'Sending…' : 'Send Prompt ↵' }}
                </button>
              </div>
            </div>

            <!-- BIG TOUCH-FRIENDLY CONTROL BAR -->
            <div class="agent-tile__controls">
              <button
                v-if="agent.entityId && (agent.status === 'working' || agent.rawStatus === 'provisioning')"
                type="button"
                class="tile-btn tile-btn--stop"
                :disabled="busyAgentKeys.has(agent.key)"
                @click="handleInterrupt(agent)"
              >
                ■ Stop
              </button>

              <button
                type="button"
                class="tile-btn"
                :class="{ 'tile-btn--active': promptOpenKey === agent.key }"
                @click="toggleQuickPrompt(agent)"
              >
                ↵ Prompt
              </button>

              <button
                type="button"
                class="tile-btn"
                @click="jumpToAgent(agent, 'chat')"
              >
                Chat
              </button>

              <button
                v-if="agent.entityId"
                type="button"
                class="tile-btn"
                @click="jumpToAgent(agent, 'tmux')"
              >
                Terminal
              </button>

              <div v-if="agent.entityId" class="tile-menu-wrap">
                <button
                  type="button"
                  class="tile-btn tile-btn--icon"
                  aria-label="More agent actions"
                  @click.stop="toggleRowMenu(agent.key)"
                >
                  ⋯
                </button>

                <div v-if="openMenuKey === agent.key" class="tile-menu" role="menu">
                  <button type="button" class="tile-menu__item" @click="togglePeek(agent); openMenuKey = null">
                    {{ isPeeking(agent.key) ? 'Hide recent turns' : 'Peek recent turns' }}
                  </button>
                  <button type="button" class="tile-menu__item" @click="handleFork(agent)">
                    Fork session
                  </button>
                  <button type="button" class="tile-menu__item" @click="copyId(agent.entityId!)">
                    Copy Agent ID
                  </button>

                  <template v-if="compatibleIntegrationsForRuntime(agent.runtime).length > 1">
                    <div class="tile-menu__sep" />
                    <div class="tile-menu__label">Switch Account</div>
                    <button
                      v-for="intg in compatibleIntegrationsForRuntime(agent.runtime)"
                      :key="intg.id"
                      type="button"
                      class="tile-menu__item"
                      :class="{ 'tile-menu__item--current': resolveAgentIntegration(agent)?.id === intg.id }"
                      @click="handleSwitchAccount(agent, intg.id)"
                    >
                      <span>{{ shortAccountLabel(intg.account_label, intg.name) }}</span>
                      <span v-if="resolveAgentIntegration(agent)?.id === intg.id" class="mono">✓</span>
                    </button>
                  </template>

                  <div class="tile-menu__sep" />
                  <button
                    type="button"
                    class="tile-menu__item tile-menu__item--danger"
                    @click="handleShutdown(agent)"
                  >
                    {{ confirmShutdownKey === agent.key ? 'Confirm Shutdown' : 'Shutdown Agent' }}
                  </button>
                </div>
              </div>
            </div>
          </article>
        </div>
      </section>

      <!-- ==================================================================
           6. BOTTOM IOT OPERATIONS DECK (PROJECTS + STATIONS & NOTEPAD + ACTIVITY)
           ================================================================== -->
      <section class="deck-grid" aria-label="Projects, stations and live activity">
        <!-- PROJECTS PULSE TILE -->
        <div class="iot-tile deck-tile">
          <div class="deck-tile__head">
            <h2 class="deck-tile__title">Projects</h2>
            <span class="deck-tile__meta mono">{{ app.projects.length }} active</span>
          </div>

          <div v-if="app.projects.length === 0" class="deck-empty">
            No projects configured yet. Switch to Work to create one.
          </div>

          <div v-else class="deck-list">
            <div v-for="p in app.projects" :key="p.id" class="proj-row">
              <div class="proj-row__info">
                <div class="proj-row__title-line">
                  <span class="iot-dot" :class="`iot-dot--${projectStatusDot(p.id)}`" />
                  <span class="proj-row__name">{{ p.name }}</span>
                </div>
                <div class="proj-row__meta">
                  <span>
                    {{ allFleetAgents.filter((a) => a.projectId === p.id).length }} agent{{
                      allFleetAgents.filter((a) => a.projectId === p.id).length === 1 ? '' : 's'
                    }}
                  </span>
                  <span
                    v-if="gitStatusByProject[p.id]?.configured && gitStatusByProject[p.id]?.branch"
                    class="mono"
                    :style="{ color: gitStatusByProject[p.id]?.dirty ? 'var(--ae-amber-fg)' : 'var(--ae-emerald-fg)' }"
                  >
                    · {{ gitStatusByProject[p.id]?.branch }}<template v-if="gitStatusByProject[p.id]?.dirty"> ({{ gitStatusByProject[p.id]?.changed_files.length }} mod)</template>
                  </span>
                </div>
              </div>

              <div class="proj-row__actions">
                <button type="button" class="iot-btn iot-btn--xs" @click="openProjectIn(p.id, '/projects')">
                  Notes
                </button>
                <button type="button" class="iot-btn iot-btn--xs" @click="openSpawnModal(p.id)">
                  + Spawn
                </button>
                <button type="button" class="iot-btn iot-btn--xs" @click="openProjectIn(p.id, '/')">
                  Open →
                </button>
              </div>
            </div>
          </div>
        </div>

        <!-- STATIONS & SPEC NOTEPAD SUMMARY TILE -->
        <div class="iot-tile deck-tile">
          <div class="deck-tile__head">
            <h2 class="deck-tile__title">Stations &amp; Spec Notepad</h2>
            <RouterLink to="/infra" class="deck-tile__link">Manage Stations →</RouterLink>
          </div>

          <div class="station-summary-list">
            <div v-if="stationList.length === 0" class="station-row">
              <div class="station-row__info">
                <div class="proj-row__title-line">
                  <span class="iot-dot iot-dot--emerald" />
                  <span class="proj-row__name">Local Station</span>
                </div>
                <div class="proj-row__meta mono">
                  Active daemon · {{ fleetCounts.working }} working · {{ fleetCounts.total }} session{{ fleetCounts.total === 1 ? '' : 's' }}
                </div>
              </div>
              <button type="button" class="iot-btn iot-btn--xs" @click="router.push('/infra')">
                Stations →
              </button>
            </div>

            <div v-for="st in stationList.slice(0, 4)" :key="st.id" class="station-row">
              <div class="station-row__info">
                <div class="proj-row__title-line">
                  <span
                    class="iot-dot"
                    :class="
                      st.health === 'healthy'
                        ? 'iot-dot--emerald'
                        : st.health === 'warning'
                          ? 'iot-dot--amber'
                          : st.health === 'critical'
                            ? 'iot-dot--rose'
                            : 'iot-dot--muted'
                    "
                  />
                  <span class="proj-row__name">{{ st.name }}</span>
                </div>
                <div class="proj-row__meta mono">
                  {{ st.mode }} · {{ st.health }}
                </div>
              </div>
              <button type="button" class="iot-btn iot-btn--xs" @click="router.push('/infra')">
                Inspect →
              </button>
            </div>

            <div class="notepad-callout">
              <div class="station-row__info">
                <div class="proj-row__name">Spec Notepad</div>
                <div class="proj-row__meta">
                  Draft specs, highlight requirements, and dispatch directly to active sessions.
                </div>
              </div>
              <button
                type="button"
                class="iot-btn iot-btn--xs iot-btn--primary"
                @click="router.push('/projects')"
              >
                Open Notepad →
              </button>
            </div>
          </div>
        </div>

        <!-- LIVE ACTIVITY & UPS TELEMETRY TILE -->
        <div class="iot-tile deck-tile">
          <div class="deck-tile__head">
            <h2 class="deck-tile__title">{{ upsNodes.length > 0 ? 'Power & Activity' : 'Live Activity' }}</h2>
            <span class="deck-tile__meta mono">seq #{{ app.lastSeenSeq }}</span>
          </div>

          <div v-if="upsNodes.length > 0" class="ups-stack">
            <AeUpsGaugeCard
              v-for="node in upsNodes.slice(0, 2)"
              :key="node.node_id"
              :snapshot="node"
              compact
            />
          </div>

          <div v-if="recentFeed.length === 0" class="deck-empty">
            Waiting for live system events…
          </div>

          <div v-else class="feed-list">
            <div v-for="ev in recentFeed" :key="ev.seq" class="iot-feed-row">
              <span class="iot-dot" :class="`iot-dot--${ev.tone}`" />
              <span class="iot-feed-row__title">{{ ev.title }}</span>
              <span class="iot-feed-row__time mono">{{ formatRelative(ev.createdAt) }}</span>
            </div>
          </div>
        </div>
      </section>
    </div>

    <!-- ====================================================================
         MODALS & DRAWERS
         ==================================================================== -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div v-if="showSpawnModal" class="ae-scrim" @click.self="showSpawnModal = false">
          <form class="ae-modal spawn-modal" @submit.prevent="submitSpawn">
            <div class="ae-section-header" style="margin-bottom: 14px">
              <h2 style="margin: 0; font-size: 18px; font-weight: 650">Spawn Agent</h2>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showSpawnModal = false"
              >
                ×
              </button>
            </div>

            <div class="spawn-fields">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Project</label>
                  <select v-model="spawnForm.project_id" class="ae-select">
                    <option value="">Unassigned</option>
                    <option v-for="p in app.projects" :key="p.id" :value="p.id">
                      {{ p.name }}
                    </option>
                  </select>
                </div>

                <div class="ae-field">
                  <label class="ae-label">Agent Name</label>
                  <input
                    v-model="spawnForm.name"
                    type="text"
                    class="ae-input"
                    placeholder="e.g. home-assistant"
                    required
                    autofocus
                  />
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
                    <option
                      v-for="intg in spawnCompatibleIntegrations"
                      :key="intg.id"
                      :value="intg.id"
                    >
                      {{ shortAccountLabel(intg.account_label, intg.name) }}
                      <template v-if="subscriptionByIntegrationId.get(intg.id)">
                        ({{ Math.round(maxUsedPctForSub(subscriptionByIntegrationId.get(intg.id)!)) }}% max)
                      </template>
                    </option>
                  </select>
                </div>
              </div>

              <div v-if="spawnForm.runtime === 'custom'" class="ae-field">
                <label class="ae-label">Custom Runtime Command</label>
                <input v-model="spawnForm.customRuntime" type="text" class="ae-input mono" placeholder="e.g. aider" />
              </div>

              <div class="ae-field">
                <label class="ae-label">Workspace Path (optional)</label>
                <input
                  v-model="spawnForm.workspace_seed"
                  type="text"
                  class="ae-input mono"
                  placeholder="/path/to/repo"
                />
              </div>

              <div class="ae-field">
                <label class="ae-label">Initial Prompt (optional)</label>
                <textarea
                  v-model="spawnForm.initial_prompt"
                  rows="3"
                  class="ae-textarea"
                  placeholder="Give the agent its first task immediately…"
                />
              </div>

              <div class="spawn-footer">
                <button type="button" class="iot-btn iot-btn--sm iot-btn--ghost" @click="showSpawnModal = false">
                  Cancel
                </button>
                <button
                  type="submit"
                  class="iot-btn iot-btn--sm iot-btn--primary"
                  :disabled="!spawnForm.name.trim() || spawning"
                >
                  {{ spawning ? 'Spawning…' : 'Spawn Agent' }}
                </button>
              </div>
            </div>
          </form>
        </div>
      </Transition>
    </Teleport>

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
        @decide="handleDecideApproval"
      />
    </AeDrawer>
  </div>
</template>

<style scoped>
.iot-scroll {
  height: 100%;
  overflow-y: auto;
  background: var(--ae-bg-canvas);
  background-image: var(--ae-bg-canvas-glow);
}

.iot-canvas {
  max-width: 1640px;
  margin: 0 auto;
  padding: 22px 26px 44px;
  display: flex;
  flex-direction: column;
  gap: 20px;
}

/* ============================================================================
 * 1. WALL-PANEL HEADER
 * ============================================================================ */
.iot-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.iot-header__left,
.iot-header__right {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}

.iot-clock {
  display: flex;
  align-items: baseline;
  gap: 12px;
}

.iot-clock__time {
  font-size: 28px;
  font-weight: 700;
  letter-spacing: -0.03em;
  line-height: 1;
  color: var(--ae-text-primary);
}

.iot-clock__date {
  font-size: 15px;
  font-weight: 500;
  color: var(--ae-text-secondary);
}

.iot-live-pill {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  height: 34px;
  padding: 0 13px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.iot-search {
  display: inline-flex;
  align-items: center;
  gap: 9px;
  height: 40px;
  padding: 0 14px;
  border-radius: 12px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-muted);
  min-width: 240px;
}

.iot-search:focus-within {
  border-color: var(--ae-border-focus);
  color: var(--ae-text-primary);
}

.iot-search__input {
  border: none;
  background: transparent;
  outline: none;
  font-size: 14px;
  color: var(--ae-text-primary);
  width: 195px;
}

.iot-search__input::placeholder {
  color: var(--ae-text-muted);
}

.iot-search__clear {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
  font-size: 18px;
  line-height: 1;
  padding: 0 2px;
}

/* Tactile IoT Buttons */
.iot-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  height: 40px;
  padding: 0 16px;
  border-radius: 12px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 14px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
  transition: all var(--ae-duration-fast) ease;
}

.iot-btn:hover:not(:disabled) {
  background: var(--ae-bg-surface-hover);
  border-color: var(--ae-border-strong);
  transform: translateY(-1px);
}

.iot-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.iot-btn--primary {
  background: var(--ae-accent-primary);
  border-color: transparent;
  color: #ffffff;
  box-shadow: var(--ae-accent-glow);
}

.iot-btn--primary:hover:not(:disabled) {
  background: var(--ae-accent-primary-hover);
}

.iot-btn--ghost {
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
}

.iot-btn--sm {
  height: 36px;
  padding: 0 14px;
  font-size: 13.5px;
  border-radius: 10px;
}

.iot-btn--xs {
  height: 32px;
  padding: 0 12px;
  font-size: 13px;
  border-radius: 9px;
}

.spin {
  display: inline-block;
  animation: ae-spin 0.8s linear infinite;
}

/* ============================================================================
 * 2. SHARED IOT TILE SURFACE & HERO TELEMETRY GRID
 * ============================================================================ */
.iot-tile {
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  border-radius: 18px;
  box-shadow: var(--ae-shadow-card);
  padding: 20px 22px;
  transition:
    border-color var(--ae-duration-fast) ease,
    box-shadow var(--ae-duration-normal) ease,
    transform var(--ae-duration-normal) ease;
}

.hero-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 16px;
}

@media (max-width: 1220px) {
  .hero-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@media (max-width: 640px) {
  .hero-grid {
    grid-template-columns: 1fr;
  }
}

.hero-tile {
  text-align: left;
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 10px;
  min-height: 158px;
  cursor: pointer;
  color: inherit;
  text-decoration: none;
}

.hero-tile:hover {
  border-color: var(--ae-border-strong);
  box-shadow: var(--ae-shadow-card-hover);
  transform: translateY(-2px);
}

.hero-tile--blue {
  border-color: var(--ae-accent-border);
  background: linear-gradient(155deg, rgba(46, 139, 255, 0.11), var(--ae-bg-surface) 60%);
}

.hero-tile--amber {
  border-color: var(--ae-amber-border);
  background: linear-gradient(155deg, rgba(247, 183, 51, 0.12), var(--ae-bg-surface) 60%);
}

.hero-tile--rose {
  border-color: var(--ae-rose-border);
  background: linear-gradient(155deg, rgba(255, 107, 107, 0.13), var(--ae-bg-surface) 60%);
}

.hero-tile--emerald {
  border-color: var(--ae-emerald-border);
  background: linear-gradient(155deg, rgba(38, 212, 150, 0.08), var(--ae-bg-surface) 60%);
}

.hero-tile__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.hero-tile__label {
  font-size: 13.5px;
  font-weight: 650;
  color: var(--ae-text-secondary);
  letter-spacing: -0.01em;
}

.hero-tile__link {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-accent-primary);
}

.hero-tile__big {
  font-size: 40px;
  font-weight: 700;
  line-height: 1.05;
  letter-spacing: -0.03em;
  color: var(--ae-text-primary);
}

.hero-tile__sub {
  font-size: 13.5px;
  color: var(--ae-text-secondary);
}

.hero-tile__chips {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.hero-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 999px;
  background: var(--ae-bg-sunken);
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-secondary);
}

.hero-chip--blue {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.hero-chip--amber {
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.hero-tile__split {
  display: flex;
  align-items: center;
  gap: 22px;
  margin-top: 2px;
}

.hero-tile__divider {
  width: 1px;
  height: 46px;
  background: var(--ae-border-subtle);
}

/* Circular SVG Ring Gauges */
.gauge-strip {
  display: flex;
  align-items: flex-start;
  justify-content: space-around;
  gap: 10px;
  margin-top: 2px;
}

.ring-gauge {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 4px;
  min-width: 0;
  flex: 1;
}

.ring-gauge__svg-wrap {
  position: relative;
  width: 64px;
  height: 64px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.ring-gauge__svg {
  width: 64px;
  height: 64px;
  transform: rotate(-90deg);
}

.ring-gauge__track {
  fill: none;
  stroke: var(--ae-bg-sunken);
  stroke-width: 6;
}

.ring-gauge__fill {
  fill: none;
  stroke-width: 6;
  stroke-linecap: round;
  transition: stroke-dashoffset 0.5s ease;
}

.ring-gauge__val {
  position: absolute;
  font-size: 13.5px;
  font-weight: 700;
  color: var(--ae-text-primary);
}

.ring-gauge__name {
  font-size: 13px;
  font-weight: 650;
  color: var(--ae-text-primary);
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ring-gauge__sub {
  font-size: 11px;
  color: var(--ae-text-muted);
  white-space: nowrap;
}

/* ============================================================================
 * 3. HIGH-VISIBILITY ATTENTION BANNERS
 * ============================================================================ */
.attention-deck {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.attn-banner {
  display: flex;
  align-items: center;
  gap: 14px;
  padding: 14px 18px;
  border-radius: 15px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  flex-wrap: wrap;
}

.attn-banner--amber {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
}

.attn-banner--rose {
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
}

.attn-banner__text {
  flex: 1;
  min-width: 200px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 14px;
}

.attn-banner__text strong {
  font-size: 15px;
  color: var(--ae-text-primary);
}

.attn-banner__text span {
  color: var(--ae-text-secondary);
}

.attn-banner__actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

/* ============================================================================
 * 4. BIG TOUCH-FRIENDLY FILTER PILLS
 * ============================================================================ */
.filter-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.filter-group {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.big-pill {
  height: 38px;
  padding: 0 15px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 13.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  transition: all var(--ae-duration-fast) ease;
}

.big-pill:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.big-pill--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.big-pill--amber {
  color: var(--ae-amber-fg);
}

.big-pill--blue {
  color: var(--ae-accent-primary);
}

.big-pill__count {
  font-size: 12px;
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
}

.big-pill__git {
  font-size: 12px;
  color: var(--ae-emerald-fg);
}

.big-pill__git--dirty {
  color: var(--ae-amber-fg);
}

/* ============================================================================
 * 5. BIG IOT AGENT ENTITY TILES GRID
 * ============================================================================ */
.empty-tile {
  padding: 40px 24px;
  text-align: center;
}

.empty-tile__title {
  font-size: 18px;
  font-weight: 650;
}

.empty-tile__sub {
  margin: 8px auto 18px;
  max-width: 480px;
  font-size: 14.5px;
  color: var(--ae-text-secondary);
}

.empty-tile__actions {
  display: flex;
  justify-content: center;
  gap: 10px;
}

.agent-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(390px, 100%), 1fr));
  gap: 18px;
}

@media (max-width: 520px) {
  .agent-grid {
    grid-template-columns: 1fr;
  }
}

.agent-tile {
  display: flex;
  flex-direction: column;
  gap: 14px;
  position: relative;
}

.agent-tile--needs-input {
  border-color: var(--ae-amber-border);
  box-shadow: var(--ae-shadow-card), 0 0 0 1px var(--ae-amber-border);
  background: linear-gradient(165deg, rgba(247, 183, 51, 0.08), var(--ae-bg-surface) 45%);
}

.agent-tile--working {
  border-color: var(--ae-accent-border);
  box-shadow: var(--ae-shadow-card), 0 0 24px -10px rgba(46, 139, 255, 0.45);
  background: linear-gradient(165deg, rgba(46, 139, 255, 0.09), var(--ae-bg-surface) 45%);
}

.agent-tile--finished {
  border-color: var(--ae-emerald-border);
  background: linear-gradient(165deg, rgba(38, 212, 150, 0.08), var(--ae-bg-surface) 45%);
}

.agent-tile__top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.agent-tile__identity {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
  flex: 1;
}

.agent-tile__titles {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.agent-tile__name {
  border: none;
  background: transparent;
  padding: 0;
  text-align: left;
  font-size: 17px;
  font-weight: 700;
  letter-spacing: -0.02em;
  color: var(--ae-text-primary);
  cursor: pointer;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.agent-tile__name:hover {
  color: var(--ae-accent-primary);
}

.agent-tile__sub {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.tag {
  font-size: 12px;
  font-weight: 550;
  padding: 2px 8px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.tag--project {
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
}

.agent-tile__state-col {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 5px;
  flex-shrink: 0;
}

.status-pill {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 5px 11px;
  border-radius: 999px;
  font-size: 12.5px;
  font-weight: 700;
  letter-spacing: 0.01em;
}

.status-pill--amber {
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  border: 1px solid var(--ae-amber-border);
}

.status-pill--blue {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  border: 1px solid var(--ae-accent-border);
}

.status-pill--emerald {
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
  border: 1px solid var(--ae-emerald-border);
}

.status-pill--idle {
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  border: 1px solid var(--ae-border-subtle);
}

.agent-tile__time {
  font-size: 12px;
  color: var(--ae-text-muted);
}

.agent-tile__account {
  display: flex;
  align-items: center;
}

.account-tag {
  font-size: 12.5px;
  color: var(--ae-text-secondary);
  padding: 3px 10px;
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.account-tag--warn {
  color: var(--ae-amber-fg);
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
}

.account-tag--danger {
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
}

/* Readable Last-Turn Bubble */
.turn-bubble {
  width: 100%;
  text-align: left;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  border-radius: 13px;
  padding: 13px 15px;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 6px;
  transition: border-color var(--ae-duration-fast) ease, background-color var(--ae-duration-fast) ease;
}

.turn-bubble:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-elevated);
}

.turn-bubble__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.turn-role {
  font-size: 11.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--ae-text-muted);
}

.turn-role--agent {
  color: var(--ae-accent-primary);
}

.turn-role--tool {
  color: var(--ae-violet-fg);
}

.turn-role--user {
  color: var(--ae-emerald-fg);
}

.turn-bubble__count {
  font-size: 12px;
  color: var(--ae-text-muted);
}

.turn-bubble__body {
  font-size: 14px;
  line-height: 1.5;
  color: var(--ae-text-primary);
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

/* Peek Recent Turns */
.peek-drawer {
  padding: 12px 14px;
  border-radius: 12px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-default);
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.peek-drawer__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12.5px;
  font-weight: 650;
  color: var(--ae-text-secondary);
}

.text-link {
  border: none;
  background: transparent;
  color: var(--ae-accent-primary);
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
}

.peek-drawer__list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 250px;
  overflow-y: auto;
}

.peek-item {
  padding: 9px 11px;
  border-radius: 9px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.peek-item--user {
  border-left: 3px solid var(--ae-emerald-fg);
}

.peek-item--assistant {
  border-left: 3px solid var(--ae-accent-primary);
}

.peek-item__meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  font-weight: 700;
  color: var(--ae-text-secondary);
}

.peek-item__tools {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.tool-chip {
  font-size: 11.5px;
  padding: 2px 7px;
  border-radius: 5px;
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
}

.peek-item__text {
  font-size: 13.5px;
  line-height: 1.45;
  color: var(--ae-text-primary);
}

/* Inline Quick-Prompt Box */
.inline-prompt {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.inline-prompt__input {
  width: 100%;
  padding: 11px 13px;
  border-radius: 12px;
  border: 1px solid var(--ae-border-focus);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 14px;
  line-height: 1.45;
  resize: vertical;
  outline: none;
}

.inline-prompt__actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}

/* Big Touch-Friendly Footer Controls */
.agent-tile__controls {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: auto;
  padding-top: 2px;
}

.tile-btn {
  flex: 1;
  height: 38px;
  padding: 0 12px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 13.5px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
  transition: all var(--ae-duration-fast) ease;
}

.tile-btn:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-strong);
}

.tile-btn--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.tile-btn--stop {
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
  color: var(--ae-rose-fg);
}

.tile-btn--stop:hover:not(:disabled) {
  background: var(--ae-rose-solid);
  color: #fff;
}

.tile-btn--icon {
  flex: 0 0 38px;
  width: 38px;
  padding: 0;
  font-size: 16px;
}

/* Overflow Menu */
.tile-menu-wrap {
  position: relative;
}

.tile-menu {
  position: absolute;
  right: 0;
  bottom: 44px;
  z-index: 40;
  min-width: 220px;
  padding: 6px;
  border-radius: 12px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.tile-menu__label {
  padding: 5px 10px 2px;
  font-size: 11px;
  font-weight: 650;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.tile-menu__sep {
  height: 1px;
  margin: 4px 6px;
  background: var(--ae-border-subtle);
}

.tile-menu__item {
  width: 100%;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 13.5px;
  padding: 8px 10px;
  border-radius: 8px;
  text-align: left;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  cursor: pointer;
}

.tile-menu__item:hover {
  background: var(--ae-bg-hover);
}

.tile-menu__item--current {
  color: var(--ae-accent-primary);
  font-weight: 650;
}

.tile-menu__item--danger {
  color: var(--ae-rose-fg);
}

.tile-menu__item--danger:hover {
  background: var(--ae-rose-bg);
}

/* ============================================================================
 * 6. BOTTOM IOT OPERATIONS DECK
 * ============================================================================ */
.deck-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(360px, 100%), 1fr));
  gap: 18px;
}

.deck-tile {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.deck-tile__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.deck-tile__title {
  margin: 0;
  font-size: 16.5px;
  font-weight: 700;
  letter-spacing: -0.02em;
}

.deck-tile__meta {
  font-size: 13px;
  color: var(--ae-text-muted);
}

.deck-empty {
  padding: 16px;
  border-radius: 12px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 14px;
}

.deck-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.proj-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 14px;
  border-radius: 13px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  flex-wrap: wrap;
}

.proj-row__info {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.proj-row__title-line {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.proj-row__name {
  font-size: 15px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.proj-row__meta {
  font-size: 13px;
  color: var(--ae-text-secondary);
}

.proj-row__actions {
  display: flex;
  align-items: center;
  gap: 6px;
}

/* Stations & Spec Notepad Deck */
.deck-tile__link {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-accent-primary);
  text-decoration: none;
}

.deck-tile__link:hover {
  text-decoration: underline;
}

.station-summary-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.station-row,
.notepad-callout {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  border-radius: 12px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.notepad-callout {
  border-color: var(--ae-accent-border);
  background: linear-gradient(135deg, var(--ae-accent-primary-soft), var(--ae-bg-sunken) 70%);
}

.station-row__info {
  min-width: 0;
  flex: 1;
}

/* Activity & UPS */
.ups-stack {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.feed-list {
  display: flex;
  flex-direction: column;
}

.iot-feed-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 4px;
  border-bottom: 1px solid var(--ae-border-subtle);
  font-size: 13.5px;
}

.iot-feed-row:last-child {
  border-bottom: none;
}

.iot-feed-row__title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-primary);
}

.iot-feed-row__time {
  font-size: 12px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

/* Status Dots */
.iot-dot {
  width: 8px;
  height: 8px;
  border-radius: 999px;
  flex-shrink: 0;
}

.iot-dot--lg {
  width: 11px;
  height: 11px;
}

.iot-dot--amber { background: var(--ae-amber-fg); }
.iot-dot--blue { background: var(--ae-accent-primary); }
.iot-dot--emerald { background: var(--ae-emerald-fg); }
.iot-dot--rose { background: var(--ae-rose-fg); }
.iot-dot--idle,
.iot-dot--muted { background: var(--ae-text-muted); opacity: 0.65; }

.iot-dot--pulse {
  animation: ae-pulse 1.5s ease-in-out infinite;
}

/* Spawn Modal */
.spawn-modal {
  max-width: 540px;
}

.spawn-fields {
  display: flex;
  flex-direction: column;
  gap: 13px;
}

.spawn-footer {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  margin-top: 6px;
}

@media (max-width: 760px) {
  .iot-canvas {
    padding: 10px 12px 16px;
    gap: 10px;
  }

  .iot-header {
    gap: 8px;
  }

  .iot-clock,
  .iot-live-pill {
    display: none;
  }

  .iot-header__left,
  .iot-header__right {
    width: 100%;
    gap: 6px;
  }

  .iot-search {
    flex: 1 1 auto;
    min-width: 0;
  }

  .iot-search__input {
    flex: 1;
    width: auto;
    min-width: 0;
    font-size: 16px;
  }

  .hero-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr)) !important;
    gap: 8px;
  }

  .hero-tile {
    min-height: auto !important;
    padding: 11px 12px !important;
    border-radius: 12px !important;
  }

  .hero-tile__value {
    font-size: 22px !important;
  }

  .filter-group {
    flex-wrap: nowrap !important;
    overflow-x: auto;
    -webkit-overflow-scrolling: touch;
    scrollbar-width: none;
  }

  .filter-group::-webkit-scrollbar {
    display: none;
  }

  .filter-group > * {
    flex-shrink: 0;
  }

  .attn-banner__text {
    min-width: 0;
  }

  .iot-tile {
    padding: 12px;
    border-radius: 13px;
  }

  .agent-tile__controls {
    flex-wrap: wrap;
  }

  .inline-prompt__input {
    font-size: 16px;
  }
}
</style>

import { defineStore } from 'pinia';
import { shouldApplyTranscriptQueueSnapshot } from '@/utils/syncReconcile';
import { computed, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { pickActiveNotePath } from '@/utils/noteSelection';
import { ApiHttpError } from '@/services/api';
import { durableStorage, type NotesOutboxEntry } from '@/services/storage';
import {
  mergeCanvasBoardJson,
  mergePresentationDeckJson,
  mergeSpecFlowStateConflict,
  threeWayMergeText,
} from '@/utils/notesReconcile';
import {
  createDefaultDeck,
  isDeckPath,
  serializePresentationDeck,
  type PresentationMode,
} from '@/utils/presentationDeck';
import {
  ancestorFolderPaths,
  isInvalidFolderDropTarget,
  remapMovedEntryPath,
  remapMovedRecordKeys,
} from '@/utils/folderTree';
import { remapSavedCanvasViewport } from '@/utils/canvasViewport';
import { remapNoteTreeOrderOnMove } from '@/utils/noteTreeOrder';
import type {
  AgentRuntime,
  AgentSessionSpec,
  AgentTranscriptResponse,
  NoteTreeEntry,
  NoteVersionItem,
} from '@/types/protocol';
import type {
  QuickAskItem,
  SpecChecklistGroup,
  SpecDiffEntry,
  SpecFlowCommentCard,
  SpecFlowDomainMemory,
  SpecFlowRoutingPolicy,
  SpecFlowSpecMeta,
  SpecFlowState,
  SpecFlowStatus,
  SpecFlowTask,
  SpecFlowTaskActionRequest,
  SpecFlowTaskWithDelta,
  SpecRouteReceipt,
} from '@/types/specflow';
import {
  applyServerUndoToStack,
  createHistoryStack,
  recordHistoryBoundary,
  recordHistoryEdit,
  redoHistory,
  undoHistory,
  type HistoryStackState,
} from '@/utils/historyStack';
import { toggleMarkdownCheckbox } from '@/utils/markdown';
import {
  STATUS_META,
  computeSpecDiff,
  contextPathForSpec,
  defaultSpecFlowState,
  defaultSpecMeta,
  doesCommentMatchBlock,
  extractChecklistGroups,
  findTwinSpecForContext,
  isCommentAttachedToDoc,
  isContextPath,
  isSpecFlowCoordinatorRole,
  resolveLiveDocumentOwner,
} from '@/utils/specflow';
import {
  createSerializedWriteRunner,
  shouldApplyServerStateRefresh,
  shouldApplySilentNoteRead,
} from '@/utils/specflowSyncGuard';

export {
  STATUS_META,
  computeSpecDiff,
  contextPathForSpec,
  defaultSpecFlowState,
  defaultSpecMeta,
  doesCommentMatchBlock,
  extractChecklistGroups,
  findTwinSpecForContext,
  isCommentAttachedToDoc,
  isContextPath,
};

const LOCAL_CACHE_PREFIX = 'metrodeck.specflow.v1.';

export const useSpecFlowStore = defineStore('specflow', () => {
  const app = useAppStore();
  const settings = useSettingsStore();

  const state = ref<SpecFlowState>(defaultSpecFlowState());
  const notesTree = ref<NoteTreeEntry[]>([]);
  const activeSpecPath = ref<string | null>(null);
  const activeContent = ref<string>('');
  const activeContentLoadedPath = ref<string | null>(null);
  const contentDirty = ref(false);
  const activeContextContent = ref<string>('');
  const activeContextExists = ref(false);
  const activeContextLoadedFor = ref<string | null>(null);
  const contextDirty = ref(false);
  const loadingTree = ref(false);
  const loadingFile = ref(false);
  const loadingContext = ref(false);
  const savingFile = ref(false);
  const savingContext = ref(false);
  const exploringPath = ref<string | null>(null);
  const tasksList = ref<SpecFlowTaskWithDelta[]>([]);
  const loadingTasks = ref(false);
  const lastRouteBySpec = ref<Record<string, SpecRouteReceipt>>({});
  const transcriptsByAgent = ref<Record<string, AgentTranscriptResponse>>({});
  const quickAskHistory = ref<QuickAskItem[]>([]);
  const collapsedFolders = ref<Record<string, boolean>>({});
  const lastError = ref<string | null>(null);

  // Per-file Undo/Redo stacks and persisted version history caches (works for .md, .context, and .board.json)
  const historyStacks = ref<Record<string, HistoryStackState>>({});
  const versionHistoryByPath = ref<Record<string, NoteVersionItem[]>>({});
  const versionCountByPath = ref<Record<string, number>>({});
  const baseContentByPath = ref<Record<string, string>>({});
  const pendingOutboxCount = ref(0);
  const loadingHistory = ref(false);
  const restoringHistory = ref(false);

  let diskPollTimer: ReturnType<typeof setInterval> | null = null;
  const docMutationSeqByPath: Record<string, number> = {};
  const ctxMutationSeqByPath: Record<string, number> = {};
  let drainingOutbox = false;
  let eventsBound = false;

  function getDocMutationSeq(path: string): number {
    return docMutationSeqByPath[path] ?? 0;
  }

  function bumpDocMutationSeq(path: string): number {
    const next = (docMutationSeqByPath[path] ?? 0) + 1;
    docMutationSeqByPath[path] = next;
    return next;
  }

  function getCtxMutationSeq(path: string): number {
    return ctxMutationSeqByPath[path] ?? 0;
  }

  function bumpCtxMutationSeq(path: string): number {
    const next = (ctxMutationSeqByPath[path] ?? 0) + 1;
    ctxMutationSeqByPath[path] = next;
    return next;
  }

  const TREE_CACHE_PATH = '__notes_tree__.json';
  const STATE_CACHE_PATH = '__specflow_state__.json';

  function isOfflineNow(): boolean {
    if (app.isClientCloudNotesActive) {
      // Client-owned notes & SpecFlow vault lives locally on this device and syncs directly with
      // the active cloud provider — do NOT block vault reads/updates just because no daemon is live!
      return settings.simulatedOffline;
    }
    return (
      settings.simulatedOffline ||
      (typeof navigator !== 'undefined' && navigator.onLine === false) ||
      app.syncState === 'offline' ||
      app.syncState === 'reconnecting'
    );
  }

  function isDaemonOfflineNow(): boolean {
    return (
      settings.simulatedOffline ||
      (typeof navigator !== 'undefined' && navigator.onLine === false) ||
      app.syncState === 'offline' ||
      app.syncState === 'reconnecting'
    );
  }

  function isLikelyNetworkFailure(err: unknown): boolean {
    if (err instanceof ApiHttpError) return false;
    if (isOfflineNow()) return true;
    if (!(err instanceof Error)) return false;
    const msg = err.message.toLowerCase();
    return (
      err.name === 'TypeError' ||
      err.name === 'AbortError' ||
      msg.includes('failed to fetch') ||
      msg.includes('network') ||
      msg.includes('timed out') ||
      msg.includes('load failed')
    );
  }

  function mergeConflictingContent(
    path: string,
    base: string,
    ours: string,
    theirs: string
  ): { content: string; hadConflicts: boolean } {
    if (isBoardPath(path)) {
      const merged = mergeCanvasBoardJson(base, ours, theirs);
      return { content: merged.merged, hadConflicts: false };
    }
    if (isDeckPath(path)) {
      const merged = mergePresentationDeckJson(base, ours, theirs);
      return { content: merged.merged, hadConflicts: false };
    }
    const merged = threeWayMergeText(base, ours, theirs);
    return { content: merged.merged, hadConflicts: merged.hasConflict };
  }

  async function refreshPendingOutboxCount() {
    try {
      const list = await durableStorage.listNotesOutbox();
      pendingOutboxCount.value = list.length;
    } catch {
      // ignore
    }
  }

  const projectId = computed(() => app.activeProject?.id ?? null);

  const projectAgents = computed<AgentSessionSpec[]>(() => {
    const pid = projectId.value;
    if (!pid) return app.agents;
    const scoped = app.agents.filter((a) => !a.project_id || a.project_id === pid);
    return scoped.length > 0 ? scoped : app.agents;
  });

  function isBoardPath(path: string | null | undefined): boolean {
    return Boolean(path && path.toLowerCase().endsWith('.board.json'));
  }

  function noteKindForPath(path: string | null | undefined): 'note' | 'board' | 'deck' {
    if (isBoardPath(path)) return 'board';
    if (isDeckPath(path)) return 'deck';
    return 'note';
  }

  function displayNameForPath(path: string): string {
    const base = path.split('/').pop() || path;
    return base
      .replace(/\.board\.json$/i, '')
      .replace(/\.deck\.json$/i, '')
      .replace(/\.context$/i, '')
      .replace(/\.md$/i, '');
  }

  const activeContextPath = computed<string | null>(() =>
    activeSpecPath.value ? contextPathForSpec(activeSpecPath.value) : null
  );

  const contextPathsLowerSet = computed(() => {
    const s = new Set<string>();
    for (const entry of notesTree.value) {
      if (entry.kind === 'file' && isContextPath(entry.rel_path)) {
        s.add(entry.rel_path.toLowerCase());
      }
    }
    return s;
  });

  function hasContextForSpec(specPath: string | null | undefined): boolean {
    if (!specPath) return false;
    if (specPath === activeSpecPath.value && activeContextExists.value) {
      return activeContextContent.value.trim().length > 0;
    }
    return contextPathsLowerSet.value.has(contextPathForSpec(specPath).toLowerCase());
  }

  function ensureSpecMeta(specPath: string): SpecFlowSpecMeta {
    if (!state.value.specs[specPath]) {
      state.value.specs[specPath] = defaultSpecMeta();
    }
    return state.value.specs[specPath];
  }

  function getSpecMeta(specPath: string): SpecFlowSpecMeta {
    return state.value.specs[specPath] ?? defaultSpecMeta();
  }

  function getAgentMeta(agentId: string) {
    return (
      state.value.agent_meta[agentId] ?? {
        domain: 'General',
        specialty: '',
        auto_route: true,
      }
    );
  }

  function getMachineLabelForAgent(ag: AgentSessionSpec): { label: string; short: string; cls: string } {
    const infra = ag.infra_id
      ? app.managedInfras.find((i) => i.id === ag.infra_id)
      : null;
    const label = infra?.name || ag.infra_id || ag.host_id || 'local';
    const short = label.trim().charAt(0).toUpperCase() || 'L';
    const low = label.toLowerCase();
    const cls = low.includes('gpu')
      ? 'gpu'
      : low.includes('local') || low.includes('wsl') || !ag.infra_id
        ? 'local'
        : 'homelab';
    return { label, short, cls };
  }

  function agentDisplayName(ag: AgentSessionSpec): string {
    return ag.name || ag.clawtree_session || ag.entity_id.slice(0, 8);
  }

  function hasPendingApprovalForAgent(agentId: string): boolean {
    const t = transcriptsByAgent.value[agentId];
    if (t?.interactive_prompt) return true;
    return app.pendingApprovals.some(
      (a) => a.requester_entity_id === agentId
    );
  }

  function getAgentStatus(ag: AgentSessionSpec): SpecFlowStatus {
    if (hasPendingApprovalForAgent(ag.entity_id)) return 'needs_input';
    const raw = (ag.status || '').toLowerCase();
    if (raw === 'waiting_approval' || raw === 'needs_input') return 'needs_input';
    if (raw === 'working' || raw === 'running' || raw === 'starting') return 'chewing';
    // Check if linked to an active spec with open comments needing user
    for (const [path, meta] of Object.entries(state.value.specs)) {
      if (meta.archived) continue;
      if (meta.comments.some((c) => !c.resolved && c.needs_user && c.agent_id === ag.entity_id)) {
        return 'needs_input';
      }
      if (
        meta.linked_agent_ids.includes(ag.entity_id) &&
        meta.status === 'ready_review' &&
        activeSpecPathsSet.value.has(path)
      ) {
        return 'ready_review';
      }
    }
    return 'completed';
  }

  const activeSpecPathsSet = computed(() => {
    const s = new Set<string>();
    for (const entry of notesTree.value) {
      if (entry.kind === 'file' && !isContextPath(entry.rel_path)) {
        const meta = state.value.specs[entry.rel_path];
        if (!meta?.archived) s.add(entry.rel_path);
      }
    }
    return s;
  });

  function getSpecOwnerId(specPath: string | null | undefined): string | null {
    if (!specPath) return null;
    const raw = state.value.specs[specPath]?.owner_agent_id;
    return typeof raw === 'string' && raw.trim() ? raw.trim() : null;
  }

  function getOwnerAgentForSpec(specPath: string | null | undefined): AgentSessionSpec | null {
    const ownerId = getSpecOwnerId(specPath);
    if (!ownerId) return null;
    return (
      resolveLiveDocumentOwner(ownerId, projectAgents.value) ??
      resolveLiveDocumentOwner(ownerId, app.agents)
    );
  }

  const assignableOwnerAgents = computed<AgentSessionSpec[]>(() =>
    projectAgents.value.filter((a) => {
      if (isSpecFlowCoordinatorRole(a.role)) return false;
      const st = (a.status || '').toLowerCase();
      return st !== 'stopped' && st !== 'terminated' && st !== 'error';
    })
  );

  function getLinkedAgentsForSpec(specPath: string): AgentSessionSpec[] {
    const meta = state.value.specs[specPath];
    if (!meta) return [];
    const owner = getOwnerAgentForSpec(specPath);
    const idSet = new Set(meta.linked_agent_ids);
    if (owner) idSet.add(owner.entity_id);
    if (idSet.size === 0) return [];
    const list = projectAgents.value.filter((a) => idSet.has(a.entity_id));
    if (owner) {
      return [owner, ...list.filter((a) => a.entity_id !== owner.entity_id)];
    }
    return list;
  }

  function getSpecStatus(specPath: string): SpecFlowStatus {
    const meta = state.value.specs[specPath];
    const linked = getLinkedAgentsForSpec(specPath);
    if (linked.some((a) => hasPendingApprovalForAgent(a.entity_id))) return 'needs_input';
    if (meta?.comments.some((c) => !c.resolved && c.needs_user)) return 'needs_input';
    if (
      exploringPath.value === specPath ||
      linked.some((a) => ['working', 'running', 'starting'].includes((a.status || '').toLowerCase()))
    ) {
      return 'chewing';
    }
    if (meta?.status === 'completed') return 'completed';
    if (meta?.status === 'ready_review') return 'ready_review';
    return 'draft';
  }

  function getFolderStatus(folderRelPath: string): SpecFlowStatus {
    let best: SpecFlowStatus = 'completed';
    const prefix = folderRelPath ? `${folderRelPath}/` : '';
    for (const entry of notesTree.value) {
      if (entry.kind !== 'file' || isContextPath(entry.rel_path)) continue;
      if (prefix && !entry.rel_path.startsWith(prefix)) continue;
      const meta = state.value.specs[entry.rel_path];
      if (meta?.archived) continue;
      const st = getSpecStatus(entry.rel_path);
      if (STATUS_META[st].priority > STATUS_META[best].priority) {
        best = st;
      }
    }
    return best;
  }

  const workingTeamEntries = computed(() => {
    const result: Array<{
      agent: AgentSessionSpec;
      status: SpecFlowStatus;
      specPaths: string[];
    }> = [];
    for (const ag of projectAgents.value) {
      const st = getAgentStatus(ag);
      const specPaths: string[] = [];
      for (const [path, meta] of Object.entries(state.value.specs)) {
        if (meta.archived || !activeSpecPathsSet.value.has(path)) continue;
        if (
          meta.linked_agent_ids.includes(ag.entity_id) ||
          meta.comments.some((c) => !c.resolved && c.agent_id === ag.entity_id)
        ) {
          specPaths.push(path);
        }
      }
      if (st === 'needs_input' || st === 'chewing' || (st === 'ready_review' && specPaths.length > 0)) {
        result.push({ agent: ag, status: st, specPaths });
      }
    }
    return result;
  });

  const archivedContracts = computed(() => {
    return Object.entries(state.value.specs)
      .filter(([, meta]) => meta.archived)
      .map(([path, meta]) => ({ path, title: displayNameForPath(path), meta }));
  });

  const activeDiffEntries = computed<SpecDiffEntry[]>(() => {
    if (!activeSpecPath.value || isBoardPath(activeSpecPath.value) || isDeckPath(activeSpecPath.value)) return [];
    const meta = getSpecMeta(activeSpecPath.value);
    return computeSpecDiff(meta.last_explored_content || '', activeContent.value);
  });

  const activeChecklistGroups = computed<SpecChecklistGroup[]>(() => {
    if (!activeSpecPath.value || isBoardPath(activeSpecPath.value) || isDeckPath(activeSpecPath.value)) return [];
    return extractChecklistGroups(activeContent.value);
  });

  function localCacheKey(pid: string | null) {
    return `${LOCAL_CACHE_PREFIX}${pid || 'global'}`;
  }

  function persistStateLocally(pid: string | null, nextState: SpecFlowState) {
    const serialized = JSON.stringify(nextState);
    try {
      localStorage.setItem(localCacheKey(pid), serialized);
    } catch {
      // ignore storage quota
    }
    void durableStorage.saveCachedNoteEntry({
      projectId: pid || 'global',
      relPath: STATE_CACHE_PATH,
      kind: 'specflow',
      content: serialized,
      versionCount: nextState.revision ?? 0,
    });
  }

  async function pushSpecFlowStateWithReconcile(
    pid: string | null,
    snapshot: SpecFlowState
  ): Promise<SpecFlowState> {
    try {
      const res = await app.putSpecFlowState(snapshot, pid, snapshot.revision);
      const next = { ...snapshot, revision: res.revision };
      persistStateLocally(pid, next);
      return next;
    } catch (err) {
      if (err instanceof ApiHttpError && err.status === 409) {
        const serverState = (err.payload?.state as SpecFlowState | undefined) ?? null;
        if (serverState) {
          const merged = mergeSpecFlowStateConflict(snapshot, serverState);
          const retryRes = await app.putSpecFlowState(merged, pid, merged.revision);
          const reconciled = { ...merged, revision: retryRes.revision };
          persistStateLocally(pid, reconciled);
          return reconciled;
        }
      }
      throw err;
    }
  }

  let savingState = false;
  let stateDirty = false;
  let sseStateRefreshPending = false;
  let stateMutationSeq = 0;

  async function runStateSaveOnce(pid: string | null): Promise<void> {
    savingState = true;
    stateDirty = false;
    const seqAtStart = stateMutationSeq;
    const snapshot = JSON.parse(JSON.stringify(state.value)) as SpecFlowState;
    try {
      const saved = await pushSpecFlowStateWithReconcile(pid, snapshot);
      if (projectId.value === pid) {
        if (!stateDirty && stateMutationSeq === seqAtStart && saved.revision >= state.value.revision) {
          state.value = saved;
        } else {
          // Local edits or a newer server revision arrived while this PUT was in flight:
          // preserve the latest state and advance revision monotonically so the next PUT never sends a stale base_revision.
          state.value.revision = Math.max(state.value.revision, saved.revision);
          persistStateLocally(pid, state.value);
        }
      }
    } catch (err) {
      if (isLikelyNetworkFailure(err)) {
        await durableStorage.upsertNotesOutboxEntry({
          kind: 'specflow_state',
          projectId: pid,
          relPath: STATE_CACHE_PATH,
          content: JSON.stringify(snapshot),
          baseRevision: snapshot.revision,
          queuedAt: new Date().toISOString(),
          attempts: 0,
        });
        void refreshPendingOutboxCount();
      }
    } finally {
      savingState = false;
    }
  }

  const stateSaveRunner = createSerializedWriteRunner({
    debounceMs: 350,
    isDirty: () => stateDirty,
    writeOnce: async () => {
      await runStateSaveOnce(projectId.value);
    },
    onIdle: () => {
      if (sseStateRefreshPending) {
        sseStateRefreshPending = false;
        void refreshStateFromServerIfIdle(projectId.value, false);
      }
    },
  });

  async function refreshStateFromServerIfIdle(pid: string | null, force = false): Promise<void> {
    if (isOfflineNow()) return;
    if (savingState || stateDirty || stateSaveRunner.hasPendingTimer() || stateSaveRunner.isInFlight()) {
      sseStateRefreshPending = true;
      return;
    }
    const seqAtStart = stateMutationSeq;
    try {
      const sfRes = await app.getSpecFlowState(pid);
      if (
        sfRes?.state &&
        shouldApplyServerStateRefresh({
          projectMatches: projectId.value === pid,
          savingState: savingState || stateSaveRunner.isInFlight(),
          stateDirty,
          timerPending: stateSaveRunner.hasPendingTimer(),
          startSeq: seqAtStart,
          currentSeq: stateMutationSeq,
          currentRevision: state.value.revision,
          serverRevision: sfRes.revision,
          force,
        })
      ) {
        state.value = normalizeSpecFlowState(sfRes.state);
        persistStateLocally(pid, state.value);
      }
    } catch {
      // ignore
    }
  }

  function scheduleSaveState() {
    const pid = projectId.value;
    stateMutationSeq += 1;
    stateDirty = true;
    persistStateLocally(pid, state.value);
    stateSaveRunner.schedule();
  }

  async function flushScheduledStateSave() {
    await stateSaveRunner.flushAll();
  }

  function normalizeSpecFlowState(raw: unknown): SpecFlowState {
    const base = defaultSpecFlowState();
    if (!raw || typeof raw !== 'object') return base;
    const obj = raw as Partial<SpecFlowState>;
    const rawSpecs = obj.specs && typeof obj.specs === 'object' ? obj.specs : {};
    const specs: Record<string, SpecFlowSpecMeta> = {};
    for (const [path, meta] of Object.entries(rawSpecs)) {
      if (!meta || typeof meta !== 'object') continue;
      const m = meta as Partial<SpecFlowSpecMeta>;
      specs[path] = {
        ...defaultSpecMeta(),
        ...m,
        linked_agent_ids: Array.isArray(m.linked_agent_ids) ? m.linked_agent_ids : [],
        owner_agent_id: typeof m.owner_agent_id === 'string' && m.owner_agent_id.trim() ? m.owner_agent_id.trim() : null,
        deterministic_tests: Array.isArray(m.deterministic_tests) ? m.deterministic_tests : [],
        comments: Array.isArray(m.comments) ? m.comments : [],
        auto_updates: Array.isArray(m.auto_updates) ? m.auto_updates : [],
      };
    }
    return {
      ...base,
      ...obj,
      routing_prefs: {
        ...base.routing_prefs,
        ...(obj.routing_prefs && typeof obj.routing_prefs === 'object' ? obj.routing_prefs : {}),
      },
      agent_meta: obj.agent_meta && typeof obj.agent_meta === 'object' ? obj.agent_meta : {},
      domain_memory: Array.isArray(obj.domain_memory)
        ? obj.domain_memory.map((d) => ({
            ...d,
            items: Array.isArray(d?.items) ? d.items : [],
          }))
        : base.domain_memory,
      specs,
      coordinator_agent_id: obj.coordinator_agent_id ?? null,
      tasks: Array.isArray(obj.tasks) ? obj.tasks : [],
    };
  }

  const activeProjectTask = computed<SpecFlowTaskWithDelta | null>(() => {
    const src = tasksList.value.length > 0 ? tasksList.value : (state.value.tasks ?? []);
    return (
      src.find(
        (t) => t.status === 'running' || t.status === 'waiting_for_user' || t.status === 'stalled'
      ) ?? null
    );
  });

  const queuedProjectTasks = computed<SpecFlowTaskWithDelta[]>(() => {
    const src = tasksList.value.length > 0 ? tasksList.value : (state.value.tasks ?? []);
    return src.filter((t) => t.status === 'queued');
  });

  const projectTasks = computed<SpecFlowTaskWithDelta[]>(() =>
    tasksList.value.length > 0 ? tasksList.value : (state.value.tasks ?? [])
  );

  function getTasksForSpec(specPath: string | null | undefined): SpecFlowTaskWithDelta[] {
    if (!specPath) return [];
    return projectTasks.value.filter((t) => t.spec_path === specPath);
  }

  function getActiveTaskForSpec(specPath: string | null | undefined): SpecFlowTaskWithDelta | null {
    if (!specPath) return null;
    return (
      projectTasks.value.find(
        (t) =>
          t.spec_path === specPath &&
          (t.status === 'running' || t.status === 'waiting_for_user' || t.status === 'stalled')
      ) ?? null
    );
  }

  function getQueuePositionForSpec(specPath: string | null | undefined): number {
    if (!specPath) return 0;
    const idx = queuedProjectTasks.value.findIndex((t) => t.spec_path === specPath);
    return idx >= 0 ? idx + 1 : 0;
  }

  async function refreshTasks(silent = true) {
    if (isDaemonOfflineNow()) return;
    if (!silent) loadingTasks.value = true;
    try {
      const res = await app.listSpecFlowTasks(projectId.value);
      if (res?.ok && Array.isArray(res.tasks)) {
        tasksList.value = res.tasks;
      }
    } catch {
      // keep existing task snapshot if daemon temporarily unreachable
    } finally {
      if (!silent) loadingTasks.value = false;
    }
  }

  async function drainNotesOutbox() {
    if (drainingOutbox || isOfflineNow()) return;
    drainingOutbox = true;
    try {
      const entries = await durableStorage.listNotesOutbox();
      pendingOutboxCount.value = entries.length;
      if (entries.length === 0) return;

      let replayed = 0;
      let hadConflicts = false;
      for (const entry of entries) {
        if (isOfflineNow()) break;
        try {
          if (entry.kind === 'specflow_state') {
            const parsed = normalizeSpecFlowState(JSON.parse(entry.content));
            const saved = await pushSpecFlowStateWithReconcile(entry.projectId, parsed);
            if (entry.projectId === projectId.value) {
              state.value = normalizeSpecFlowState(saved);
            }
            await durableStorage.removeNotesOutboxEntry(entry.id);
            replayed += 1;
            continue;
          }

          if (entry.kind === 'context') {
            const specPath = entry.relPath.replace(/\.context$/i, '.md');
            try {
              const res = await app.putSpecFlowContext({
                spec_path: specPath,
                content: entry.content,
                mode: 'replace',
                author_kind: 'user',
                author_label: settings.operatorName || 'You',
                base_version: entry.baseVersion ?? undefined,
              });
              const ver = typeof res?.version_count === 'number' ? res.version_count : (entry.baseVersion ?? 0) + 1;
              versionCountByPath.value[entry.relPath] = ver;
              baseContentByPath.value[entry.relPath] = entry.content;
              void durableStorage.saveCachedNoteEntry({
                projectId: entry.projectId || 'global',
                relPath: entry.relPath,
                kind: 'context',
                content: entry.content,
                versionCount: ver,
              });
            } catch (err) {
              if (err instanceof ApiHttpError && err.status === 409) {
                const latestContent = String(err.payload?.current_content ?? '');
                const latestVersion = Number(err.payload?.current_version ?? 0);
                const merged = mergeConflictingContent(
                  entry.relPath,
                  entry.baseContent ?? '',
                  entry.content,
                  latestContent
                );
                if (merged.hadConflicts) hadConflicts = true;
                const retry = await app.putSpecFlowContext({
                  spec_path: specPath,
                  content: merged.content,
                  mode: 'replace',
                  author_kind: 'user',
                  author_label: settings.operatorName || 'You',
                  base_version: latestVersion,
                });
                const ver = typeof retry?.version_count === 'number' ? retry.version_count : latestVersion + 1;
                versionCountByPath.value[entry.relPath] = ver;
                baseContentByPath.value[entry.relPath] = merged.content;
                void durableStorage.saveCachedNoteEntry({
                  projectId: entry.projectId || 'global',
                  relPath: entry.relPath,
                  kind: 'context',
                  content: merged.content,
                  versionCount: ver,
                });
                if (entry.projectId === projectId.value && activeContextPath.value === entry.relPath && !contextDirty.value) {
                  activeContextContent.value = merged.content;
                  syncStackFromDisk(entry.relPath, merged.content);
                }
              } else {
                throw err;
              }
            }
            await durableStorage.removeNotesOutboxEntry(entry.id);
            replayed += 1;
            continue;
          }

          // note / board (.md / .board.json / .txt)
          try {
            const res = await app.notesWriteFile(
              entry.relPath,
              entry.content,
              entry.projectId,
              entry.baseVersion ?? undefined
            );
            const ver = typeof res?.version_count === 'number' ? res.version_count : (entry.baseVersion ?? 0) + 1;
            versionCountByPath.value[entry.relPath] = ver;
            baseContentByPath.value[entry.relPath] = entry.content;
            void durableStorage.saveCachedNoteEntry({
              projectId: entry.projectId || 'global',
              relPath: entry.relPath,
              kind: noteKindForPath(entry.relPath),
              content: entry.content,
              versionCount: ver,
            });
          } catch (err) {
            if (err instanceof ApiHttpError && err.status === 409) {
              const latestContent = String(err.payload?.current_content ?? '');
              const latestVersion = Number(err.payload?.current_version ?? 0);
              const merged = mergeConflictingContent(
                entry.relPath,
                entry.baseContent ?? '',
                entry.content,
                latestContent
              );
              if (merged.hadConflicts) hadConflicts = true;
              const retry = await app.notesWriteFile(
                entry.relPath,
                merged.content,
                entry.projectId,
                latestVersion
              );
              const ver = typeof retry?.version_count === 'number' ? retry.version_count : latestVersion + 1;
              versionCountByPath.value[entry.relPath] = ver;
              baseContentByPath.value[entry.relPath] = merged.content;
              void durableStorage.saveCachedNoteEntry({
                projectId: entry.projectId || 'global',
                relPath: entry.relPath,
                kind: noteKindForPath(entry.relPath),
                content: merged.content,
                versionCount: ver,
              });
              if (entry.projectId === projectId.value && activeSpecPath.value === entry.relPath && !contentDirty.value) {
                activeContent.value = merged.content;
                syncStackFromDisk(entry.relPath, merged.content);
              }
            } else {
              throw err;
            }
          }
          await durableStorage.removeNotesOutboxEntry(entry.id);
          replayed += 1;
        } catch (err) {
          if (isLikelyNetworkFailure(err)) break;
          // Non-network permanent error: drop to avoid blocking queue forever
          await durableStorage.removeNotesOutboxEntry(entry.id);
        }
      }

      await refreshPendingOutboxCount();
      if (replayed > 0) {
        app.addToast(
          hadConflicts ? 'warning' : 'success',
          hadConflicts ? 'Synced offline edits with conflict markers' : `Synced ${replayed} offline edit${replayed === 1 ? '' : 's'}`
        );
      }
    } finally {
      drainingOutbox = false;
    }
  }

  let projectLoadSeq = 0;

  async function loadProject(pid?: string | null) {
    const targetPid = pid !== undefined ? pid : projectId.value;
    const seq = ++projectLoadSeq;
    loadingTree.value = true;
    lastError.value = null;
    try {
      if (!isOfflineNow()) {
        if (targetPid === projectId.value) {
          await flushScheduledStateSave().catch(() => {});
        }
        await drainNotesOutbox().catch(() => {});
      }
      if (seq !== projectLoadSeq || targetPid !== projectId.value) return;

      const [treeRes, sfRes] = await Promise.allSettled([
        app.notesList(targetPid),
        app.getSpecFlowState(targetPid),
      ]);
      if (seq !== projectLoadSeq || targetPid !== projectId.value) return;

      let treeLoadedFromServer = false;
      if (treeRes.status === 'fulfilled') {
        notesTree.value = treeRes.value.entries ?? [];
        treeLoadedFromServer = true;
        void durableStorage.saveCachedNoteEntry({
          projectId: targetPid || 'global',
          relPath: TREE_CACHE_PATH,
          kind: 'tree',
          content: JSON.stringify(notesTree.value),
          versionCount: 0,
        });
      } else {
        const cachedTree = await durableStorage.loadCachedNoteEntry(targetPid, TREE_CACHE_PATH);
        if (cachedTree?.content) {
          try {
            const parsed = JSON.parse(cachedTree.content);
            if (Array.isArray(parsed)) {
              notesTree.value = parsed as NoteTreeEntry[];
            }
          } catch {
            // ignore corrupted cached tree
          }
        }
      }

      if (sfRes.status === 'fulfilled' && sfRes.value?.state) {
        state.value = normalizeSpecFlowState(sfRes.value.state);
        persistStateLocally(targetPid, state.value);
        void refreshTasks(true);
      } else {
        const cachedStateEntry = await durableStorage.loadCachedNoteEntry(targetPid, STATE_CACHE_PATH);
        if (cachedStateEntry?.content) {
          try {
            state.value = normalizeSpecFlowState(JSON.parse(cachedStateEntry.content));
          } catch {
            state.value = defaultSpecFlowState();
          }
        } else {
          try {
            const cached = localStorage.getItem(localCacheKey(targetPid));
            state.value = cached
              ? normalizeSpecFlowState(JSON.parse(cached))
              : defaultSpecFlowState();
          } catch {
            state.value = defaultSpecFlowState();
          }
        }
      }

      // Pick the note to show (never a twin .context file, never archived).
      //
      // Switching project leaves `activeSpecPath` pointing at the previous project's note, which
      // is absent from this tree — so without the remembered path the fallback fires and you land
      // on Scratchpad, losing whatever this project had open.
      const availableFiles = notesTree.value.filter(
        (e) =>
          e.kind === 'file' &&
          !isContextPath(e.rel_path) &&
          !state.value.specs[e.rel_path]?.archived
      );
      const availablePaths = availableFiles.map((f) => f.rel_path);
      const picked = pickActiveNotePath({
        currentPath: activeSpecPath.value,
        rememberedPath: settings.getRememberedProjectNote(targetPid),
        availablePaths,
        treeLoadedFromServer,
      });

      if (seq !== projectLoadSeq || targetPid !== projectId.value) return;

      if (picked !== activeSpecPath.value) {
        if (picked) {
          await openSpec(picked);
        } else if (treeLoadedFromServer) {
          activeSpecPath.value = null;
          activeContent.value = '';
          activeContentLoadedPath.value = null;
          activeContextContent.value = '';
          activeContextExists.value = false;
          activeContextLoadedFor.value = null;
        }
      } else if (activeSpecPath.value) {
        await openSpec(activeSpecPath.value, true);
      }
      void refreshPendingOutboxCount();
    } catch (e) {
      lastError.value = e instanceof Error ? e.message : String(e);
    } finally {
      loadingTree.value = false;
    }
  }

  function syncStackFromDisk(path: string, content: string) {
    const existing = historyStacks.value[path];
    if (!existing) {
      historyStacks.value[path] = createHistoryStack(content);
    } else if (existing.present !== content) {
      historyStacks.value[path] = recordHistoryBoundary(existing, content);
    }
  }

  function targetPathFor(target: 'doc' | 'context'): string | null {
    return target === 'context' ? activeContextPath.value : activeSpecPath.value;
  }

  function canUndoPath(path: string | null | undefined): boolean {
    if (!path) return false;
    const stack = historyStacks.value[path];
    if (stack && stack.past.length > 0) return true;
    return (versionCountByPath.value[path] ?? 0) >= 2;
  }

  function canRedoPath(path: string | null | undefined): boolean {
    if (!path) return false;
    const stack = historyStacks.value[path];
    return Boolean(stack && stack.future.length > 0);
  }

  function getHistoryItems(path: string | null | undefined): NoteVersionItem[] {
    if (!path) return [];
    return versionHistoryByPath.value[path] ?? [];
  }

  function getVersionCount(path: string | null | undefined): number {
    if (!path) return 0;
    return versionCountByPath.value[path] ?? versionHistoryByPath.value[path]?.length ?? 0;
  }

  async function fetchHistoryForPath(path: string): Promise<NoteVersionItem[]> {
    if (!path) return [];
    // Flush pending local edits for this file first so the latest snapshot appears in history
    if (activeSpecPath.value === path && contentDirty.value) {
      await flushActiveContent();
    } else if (activeContextPath.value === path && contextDirty.value) {
      await flushActiveContext();
    }
    loadingHistory.value = true;
    try {
      const res = await app.notesHistory(path, projectId.value);
      const versions = res.versions ?? [];
      versionHistoryByPath.value[path] = versions;
      versionCountByPath.value[path] = versions.length;
      return versions;
    } catch {
      // Uncreated twin .context or offline daemon
      versionHistoryByPath.value[path] = [];
      return [];
    } finally {
      loadingHistory.value = false;
    }
  }

  async function loadContextForSpec(specPath: string, silent = false) {
    const ctxPath = contextPathForSpec(specPath);
    if (silent && activeSpecPath.value === specPath && (contextDirty.value || savingContext.value || contextSaveRunner.isInFlight())) {
      return;
    }
    if (!silent) loadingContext.value = true;
    const pid = projectId.value;
    const startSeq = getCtxMutationSeq(ctxPath);
    try {
      const res = await app.getSpecFlowContext(specPath, pid);
      const seqUnchanged = getCtxMutationSeq(ctxPath) === startSeq;
      const canApply = silent
        ? shouldApplySilentNoteRead({
            pathMatches: activeSpecPath.value === specPath,
            dirty: contextDirty.value,
            saving: savingContext.value || contextSaveRunner.isInFlight(),
            startSeq,
            currentSeq: getCtxMutationSeq(ctxPath),
            knownVersion: versionCountByPath.value[ctxPath] ?? 0,
            serverVersion: res.version_count,
          })
        : activeSpecPath.value === specPath && (seqUnchanged || activeContextLoadedFor.value !== specPath);
      if (canApply) {
        const nextContent = res.content ?? '';
        activeContextContent.value = nextContent;
        activeContextExists.value = Boolean(res.exists);
        activeContextLoadedFor.value = specPath;
        contextDirty.value = false;
        const ver = typeof res.version_count === 'number' ? res.version_count : 0;
        if (typeof res.version_count === 'number') {
          versionCountByPath.value[ctxPath] = res.version_count;
        }
        baseContentByPath.value[ctxPath] = nextContent;
        void durableStorage.saveCachedNoteEntry({
          projectId: pid || 'global',
          relPath: ctxPath,
          kind: 'context',
          content: nextContent,
          versionCount: ver,
        });
        syncStackFromDisk(ctxPath, nextContent);
      }
    } catch {
      // Fallback for older daemons without /api/v1/specflow/context
      const existsInTree = contextPathsLowerSet.value.has(ctxPath.toLowerCase());
      if (existsInTree && !isOfflineNow()) {
        try {
          const file = await app.notesReadFile(ctxPath, pid);
          const seqUnchanged = getCtxMutationSeq(ctxPath) === startSeq;
          const canApply = silent
            ? shouldApplySilentNoteRead({
                pathMatches: activeSpecPath.value === specPath,
                dirty: contextDirty.value,
                saving: savingContext.value || contextSaveRunner.isInFlight(),
                startSeq,
                currentSeq: getCtxMutationSeq(ctxPath),
                knownVersion: versionCountByPath.value[ctxPath] ?? 0,
                serverVersion: file.version_count,
              })
            : activeSpecPath.value === specPath && (seqUnchanged || activeContextLoadedFor.value !== specPath);
          if (canApply) {
            const nextContent = file.content ?? '';
            activeContextContent.value = nextContent;
            activeContextExists.value = true;
            activeContextLoadedFor.value = specPath;
            contextDirty.value = false;
            if (typeof file.version_count === 'number') {
              versionCountByPath.value[ctxPath] = file.version_count;
            }
            baseContentByPath.value[ctxPath] = nextContent;
            void durableStorage.saveCachedNoteEntry({
              projectId: pid || 'global',
              relPath: ctxPath,
              kind: 'context',
              content: nextContent,
              versionCount: file.version_count ?? 0,
            });
            syncStackFromDisk(ctxPath, nextContent);
          }
          return;
        } catch {
          // fall through to offline cache
        }
      }
      const cached = await durableStorage.loadCachedNoteEntry(pid, ctxPath);
      const seqUnchanged = getCtxMutationSeq(ctxPath) === startSeq;
      if (activeSpecPath.value === specPath && (!silent || (!contextDirty.value && !savingContext.value && !contextSaveRunner.isInFlight() && seqUnchanged))) {
        if (cached) {
          activeContextContent.value = cached.content;
          activeContextExists.value = cached.content.length > 0;
          activeContextLoadedFor.value = specPath;
          contextDirty.value = false;
          if (typeof cached.versionCount === 'number') {
            versionCountByPath.value[ctxPath] = cached.versionCount;
          }
          baseContentByPath.value[ctxPath] = cached.content;
          syncStackFromDisk(ctxPath, cached.content);
        } else if (!isOfflineNow()) {
          activeContextContent.value = '';
          activeContextExists.value = false;
          activeContextLoadedFor.value = specPath;
          contextDirty.value = false;
          baseContentByPath.value[ctxPath] = '';
          syncStackFromDisk(ctxPath, '');
        }
      }
    } finally {
      loadingContext.value = false;
    }
  }

  async function openSpec(relPath: string, silent = false) {
    // If someone passed a twin .context path, redirect cleanly to its owning spec if present
    if (isContextPath(relPath)) {
      const twin = findTwinSpecForContext(
        relPath,
        notesTree.value.filter((e) => e.kind === 'file').map((e) => e.rel_path)
      );
      if (twin) relPath = twin;
    }
    if (activeSpecPath.value && activeSpecPath.value !== relPath) {
      if (contentDirty.value || savingFile.value || contentSaveRunner.isInFlight()) await flushActiveContent();
      if (contextDirty.value || savingContext.value || contextSaveRunner.isInFlight()) await flushActiveContext();
    }
    if (silent && activeSpecPath.value === relPath && (contentDirty.value || savingFile.value || contentSaveRunner.isInFlight())) {
      return;
    }
    activeSpecPath.value = relPath;
    const pid = projectId.value;
    // Recorded here rather than in a watcher: this is the one place a note becomes the open one,
    // including the fallback pick, so there is no window where the selection is unremembered.
    settings.rememberProjectNote(pid, relPath);
    if (!silent) {
      loadingFile.value = true;
      if (activeContextLoadedFor.value !== relPath) {
        activeContextContent.value = '';
        activeContextExists.value = false;
      }
    }
    const startSeq = getDocMutationSeq(relPath);
    try {
      const [fileRes] = await Promise.all([
        app.notesReadFile(relPath, pid),
        loadContextForSpec(relPath, silent),
      ]);
      if (projectId.value !== pid) return;
      // Optimistic concurrency guard: never let an in-flight read roll versionCountByPath backwards
      // or overwrite edits/writes that started while this GET was in flight.
      const seqUnchanged = getDocMutationSeq(relPath) === startSeq;
      const canApply = silent
        ? shouldApplySilentNoteRead({
            pathMatches: activeSpecPath.value === relPath,
            dirty: contentDirty.value,
            saving: savingFile.value || contentSaveRunner.isInFlight(),
            startSeq,
            currentSeq: getDocMutationSeq(relPath),
            knownVersion: versionCountByPath.value[relPath] ?? 0,
            serverVersion: fileRes.version_count,
          })
        : activeSpecPath.value === relPath && (seqUnchanged || activeContentLoadedPath.value !== relPath);
      if (canApply) {
        const nextContent = fileRes.content ?? '';
        activeContent.value = nextContent;
        activeContentLoadedPath.value = relPath;
        contentDirty.value = false;
        if (typeof fileRes.version_count === 'number') {
          versionCountByPath.value[relPath] = fileRes.version_count;
        }
        baseContentByPath.value[relPath] = nextContent;
        void durableStorage.saveCachedNoteEntry({
          projectId: pid || 'global',
          relPath,
          kind: noteKindForPath(relPath),
          content: nextContent,
          versionCount: fileRes.version_count ?? 0,
        });
        syncStackFromDisk(relPath, nextContent);
      }
      // Refresh transcripts for linked agents
      const linked = getLinkedAgentsForSpec(relPath);
      for (const ag of linked) {
        void refreshAgentTranscript(ag.entity_id);
      }
    } catch (e) {
      const cached = await durableStorage.loadCachedNoteEntry(pid, relPath);
      const seqUnchanged = getDocMutationSeq(relPath) === startSeq;
      if (
        cached &&
        activeSpecPath.value === relPath &&
        (!silent || (!contentDirty.value && !savingFile.value && !contentSaveRunner.isInFlight() && seqUnchanged)) &&
        (silent || seqUnchanged || activeContentLoadedPath.value !== relPath)
      ) {
        activeContent.value = cached.content;
        activeContentLoadedPath.value = relPath;
        contentDirty.value = false;
        if (typeof cached.versionCount === 'number') {
          versionCountByPath.value[relPath] = cached.versionCount;
        }
        baseContentByPath.value[relPath] = cached.content;
        syncStackFromDisk(relPath, cached.content);
        const linked = getLinkedAgentsForSpec(relPath);
        for (const ag of linked) {
          void refreshAgentTranscript(ag.entity_id);
        }
      } else {
        lastError.value = e instanceof Error ? e.message : String(e);
      }
    } finally {
      loadingFile.value = false;
    }
  }

  const contentSaveRunner = createSerializedWriteRunner({
    debounceMs: 550,
    isDirty: () => Boolean(activeSpecPath.value && contentDirty.value),
    writeOnce: async (fromDebounce) => {
      const path = activeSpecPath.value;
      if (!path || !contentDirty.value) return;
      await runActiveContentSaveOnce(path, fromDebounce);
    },
  });

  function scheduleActiveContentSave() {
    contentSaveRunner.schedule();
  }

  function updateActiveContent(next: string, opts?: { discrete?: boolean }) {
    const path = activeSpecPath.value;
    if (path) {
      bumpDocMutationSeq(path);
      const base = historyStacks.value[path] ?? createHistoryStack(activeContent.value);
      const coalesceMs = isBoardPath(path) || isDeckPath(path) || opts?.discrete ? 0 : 800;
      historyStacks.value[path] = recordHistoryEdit(base, next, { coalesceMs });
    }
    activeContent.value = next;
    contentDirty.value = true;
    if (!path) return;
    scheduleActiveContentSave();
  }

  async function runActiveContentSaveOnce(path: string, rescheduleIfStillDirty: boolean): Promise<void> {
    const pid = projectId.value;
    const sent = activeContent.value;
    const baseVersion = versionCountByPath.value[path];
    const baseContent = baseContentByPath.value[path] ?? '';
    const noteKind = noteKindForPath(path);
    bumpDocMutationSeq(path);
    void durableStorage.saveCachedNoteEntry({
      projectId: pid || 'global',
      relPath: path,
      kind: noteKind,
      content: sent,
      versionCount: baseVersion ?? 0,
    });
    savingFile.value = true;
    try {
      const res = await app.notesWriteFile(path, sent, pid, baseVersion);
      if (typeof res?.version_count === 'number') {
        versionCountByPath.value[path] = Math.max(versionCountByPath.value[path] ?? 0, res.version_count);
      }
      bumpDocMutationSeq(path);
      baseContentByPath.value[path] = sent;
      void durableStorage.saveCachedNoteEntry({
        projectId: pid || 'global',
        relPath: path,
        kind: noteKind,
        content: sent,
        versionCount: versionCountByPath.value[path] ?? 0,
      });
      if (activeSpecPath.value === path && activeContent.value === sent) {
        contentDirty.value = false;
      } else if (rescheduleIfStillDirty && activeSpecPath.value === path && contentDirty.value) {
        scheduleActiveContentSave();
      }
      if (getActiveTaskForSpec(path)) {
        void refreshTasks(true);
      }
    } catch (e) {
      if (e instanceof ApiHttpError && e.status === 409) {
        const latestContent = String(e.payload?.current_content ?? '');
        const latestVersion = Number(e.payload?.current_version ?? 0);
        const merged = mergeConflictingContent(path, baseContent, sent, latestContent);
        baseContentByPath.value[path] = latestContent;
        versionCountByPath.value[path] = latestVersion;
        try {
          const retry = await app.notesWriteFile(path, merged.content, pid, latestVersion);
          const nextVer = typeof retry?.version_count === 'number' ? retry.version_count : latestVersion + 1;
          versionCountByPath.value[path] = Math.max(versionCountByPath.value[path] ?? 0, nextVer);
          bumpDocMutationSeq(path);
          baseContentByPath.value[path] = merged.content;
          void durableStorage.saveCachedNoteEntry({
            projectId: pid || 'global',
            relPath: path,
            kind: noteKind,
            content: merged.content,
            versionCount: versionCountByPath.value[path] ?? nextVer,
          });
          if (activeSpecPath.value === path && activeContent.value === sent) {
            activeContent.value = merged.content;
            contentDirty.value = false;
            syncStackFromDisk(path, merged.content);
          }
          app.addToast(
            merged.hadConflicts ? 'warning' : 'info',
            merged.hadConflicts ? 'Merged edit with conflict markers' : 'Merged concurrent edit',
            path
          );
          return;
        } catch (retryErr) {
          lastError.value = retryErr instanceof Error ? retryErr.message : String(retryErr);
          return;
        }
      }
      if (isLikelyNetworkFailure(e)) {
        await durableStorage.upsertNotesOutboxEntry({
          kind: noteKind,
          projectId: pid,
          relPath: path,
          content: sent,
          baseContent,
          baseVersion,
          queuedAt: new Date().toISOString(),
          attempts: 0,
        });
        void refreshPendingOutboxCount();
        if (activeSpecPath.value === path && activeContent.value === sent) {
          contentDirty.value = false;
        }
      } else {
        lastError.value = e instanceof Error ? e.message : String(e);
      }
    } finally {
      savingFile.value = false;
    }
  }

  async function flushActiveContent() {
    await contentSaveRunner.flushAll();
  }

  const contextSaveRunner = createSerializedWriteRunner({
    debounceMs: 550,
    isDirty: () => Boolean(activeSpecPath.value && contextDirty.value),
    writeOnce: async (fromDebounce) => {
      const path = activeSpecPath.value;
      if (!path || !contextDirty.value) return;
      await runActiveContextSaveOnce(path, fromDebounce);
    },
  });

  function scheduleActiveContextSave() {
    contextSaveRunner.schedule();
  }

  function updateActiveContext(next: string, opts?: { discrete?: boolean }) {
    const path = activeSpecPath.value;
    const ctxPath = path ? contextPathForSpec(path) : null;
    if (ctxPath) {
      bumpCtxMutationSeq(ctxPath);
      const base = historyStacks.value[ctxPath] ?? createHistoryStack(activeContextContent.value);
      const coalesceMs = opts?.discrete ? 0 : 800;
      historyStacks.value[ctxPath] = recordHistoryEdit(base, next, { coalesceMs });
    }
    activeContextContent.value = next;
    activeContextExists.value = true;
    contextDirty.value = true;
    if (!path) return;
    scheduleActiveContextSave();
  }

  async function runActiveContextSaveOnce(path: string, rescheduleIfStillDirty: boolean): Promise<void> {
    const pid = projectId.value;
    const ctxPath = contextPathForSpec(path);
    const sent = activeContextContent.value;
    const baseVersion = versionCountByPath.value[ctxPath];
    const baseContent = baseContentByPath.value[ctxPath] ?? '';
    bumpCtxMutationSeq(ctxPath);
    void durableStorage.saveCachedNoteEntry({
      projectId: pid || 'global',
      relPath: ctxPath,
      kind: 'context',
      content: sent,
      versionCount: baseVersion ?? 0,
    });
    savingContext.value = true;
    try {
      let nextVersion: number | undefined;
      try {
        const res = await app.putSpecFlowContext({
          spec_path: path,
          content: sent,
          mode: 'replace',
          author_kind: 'user',
          author_label: settings.operatorName || 'You',
          base_version: baseVersion,
        });
        if (typeof res?.version_count === 'number') nextVersion = res.version_count;
      } catch (err) {
        if (err instanceof ApiHttpError && err.status === 409) {
          throw err;
        }
        if (isLikelyNetworkFailure(err)) {
          throw err;
        }
        const res = await app.notesWriteFile(ctxPath, sent, pid, baseVersion);
        if (typeof res?.version_count === 'number') nextVersion = res.version_count;
      }
      if (typeof nextVersion === 'number') {
        versionCountByPath.value[ctxPath] = Math.max(versionCountByPath.value[ctxPath] ?? 0, nextVersion);
      }
      bumpCtxMutationSeq(ctxPath);
      baseContentByPath.value[ctxPath] = sent;
      void durableStorage.saveCachedNoteEntry({
        projectId: pid || 'global',
        relPath: ctxPath,
        kind: 'context',
        content: sent,
        versionCount: versionCountByPath.value[ctxPath] ?? 0,
      });
      activeContextExists.value = true;
      if (activeSpecPath.value === path && activeContextContent.value === sent) {
        contextDirty.value = false;
      } else if (rescheduleIfStillDirty && activeSpecPath.value === path && contextDirty.value) {
        scheduleActiveContextSave();
      }
      if (!contextPathsLowerSet.value.has(ctxPath.toLowerCase())) {
        const tree = await app.notesList(pid);
        notesTree.value = tree.entries ?? [];
      }
    } catch (e) {
      if (e instanceof ApiHttpError && e.status === 409) {
        const latestContent = String(e.payload?.current_content ?? '');
        const latestVersion = Number(e.payload?.current_version ?? 0);
        const merged = mergeConflictingContent(ctxPath, baseContent, sent, latestContent);
        baseContentByPath.value[ctxPath] = latestContent;
        versionCountByPath.value[ctxPath] = latestVersion;
        try {
          const retry = await app.putSpecFlowContext({
            spec_path: path,
            content: merged.content,
            mode: 'replace',
            author_kind: 'user',
            author_label: settings.operatorName || 'You',
            base_version: latestVersion,
          });
          const nextVer = typeof retry?.version_count === 'number' ? retry.version_count : latestVersion + 1;
          versionCountByPath.value[ctxPath] = Math.max(versionCountByPath.value[ctxPath] ?? 0, nextVer);
          bumpCtxMutationSeq(ctxPath);
          baseContentByPath.value[ctxPath] = merged.content;
          void durableStorage.saveCachedNoteEntry({
            projectId: pid || 'global',
            relPath: ctxPath,
            kind: 'context',
            content: merged.content,
            versionCount: versionCountByPath.value[ctxPath] ?? nextVer,
          });
          if (activeSpecPath.value === path && activeContextContent.value === sent) {
            activeContextContent.value = merged.content;
            activeContextExists.value = true;
            contextDirty.value = false;
            syncStackFromDisk(ctxPath, merged.content);
          }
          app.addToast(
            merged.hadConflicts ? 'warning' : 'info',
            merged.hadConflicts ? 'Merged context with conflict markers' : 'Merged concurrent context edit',
            ctxPath
          );
          return;
        } catch (retryErr) {
          lastError.value = retryErr instanceof Error ? retryErr.message : String(retryErr);
          return;
        }
      }
      if (isLikelyNetworkFailure(e)) {
        await durableStorage.upsertNotesOutboxEntry({
          kind: 'context',
          projectId: pid,
          relPath: ctxPath,
          content: sent,
          baseContent,
          baseVersion,
          queuedAt: new Date().toISOString(),
          attempts: 0,
        });
        void refreshPendingOutboxCount();
        if (activeSpecPath.value === path && activeContextContent.value === sent) {
          contextDirty.value = false;
        }
      } else {
        lastError.value = e instanceof Error ? e.message : String(e);
      }
    } finally {
      savingContext.value = false;
    }
  }

  async function flushActiveContext() {
    await contextSaveRunner.flushAll();
  }

  async function undoTarget(target: 'doc' | 'context'): Promise<boolean> {
    const path = targetPathFor(target);
    if (!path) return false;
    const current = target === 'context' ? activeContextContent.value : activeContent.value;
    const stack = historyStacks.value[path] ?? createHistoryStack(current);
    const localResult = undoHistory(stack);
    if (localResult) {
      historyStacks.value[path] = localResult.stack;
      if (target === 'context') {
        activeContextContent.value = localResult.value;
        activeContextExists.value = true;
        contextDirty.value = true;
        scheduleActiveContextSave();
      } else {
        activeContent.value = localResult.value;
        contentDirty.value = true;
        scheduleActiveContentSave();
      }
      return true;
    }

    // Fallback to server-side .history undo (e.g. after a page reload) while populating local Redo!
    if ((versionCountByPath.value[path] ?? 0) < 2 || restoringHistory.value) return false;
    restoringHistory.value = true;
    try {
      if (target === 'context' && contextDirty.value) await flushActiveContext();
      if (target === 'doc' && contentDirty.value) await flushActiveContent();
      const restored = await app.notesUndo(path, projectId.value);
      historyStacks.value[path] = applyServerUndoToStack(stack, restored.content);
      if (target === 'context') {
        activeContextContent.value = restored.content;
        activeContextExists.value = true;
        contextDirty.value = false;
      } else {
        activeContent.value = restored.content;
        contentDirty.value = false;
      }
      if (typeof restored.version_count === 'number') {
        versionCountByPath.value[path] = restored.version_count;
      }
      app.addToast('info', 'Undid last persisted change', restored.latest_author_label || undefined);
      if (versionHistoryByPath.value[path]) {
        void fetchHistoryForPath(path);
      }
      return true;
    } catch (e) {
      app.addToast('warning', 'Nothing to undo', e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      restoringHistory.value = false;
    }
  }

  async function redoTarget(target: 'doc' | 'context'): Promise<boolean> {
    const path = targetPathFor(target);
    if (!path) return false;
    const stack = historyStacks.value[path];
    if (!stack) return false;
    const localResult = redoHistory(stack);
    if (!localResult) return false;
    historyStacks.value[path] = localResult.stack;
    if (target === 'context') {
      activeContextContent.value = localResult.value;
      activeContextExists.value = true;
      contextDirty.value = true;
      scheduleActiveContextSave();
    } else {
      activeContent.value = localResult.value;
      contentDirty.value = true;
      scheduleActiveContentSave();
    }
    return true;
  }

  async function restoreHistoryVersion(
    target: 'doc' | 'context',
    version: NoteVersionItem
  ): Promise<boolean> {
    const path = targetPathFor(target);
    if (!path || restoringHistory.value) return false;
    restoringHistory.value = true;
    try {
      if (target === 'context' && contextDirty.value) await flushActiveContext();
      if (target === 'doc' && contentDirty.value) await flushActiveContent();
      const current = target === 'context' ? activeContextContent.value : activeContent.value;
      const stack = historyStacks.value[path] ?? createHistoryStack(current);
      const restored = await app.notesRestore(path, version.version_id, projectId.value);
      historyStacks.value[path] = recordHistoryBoundary(stack, restored.content);
      if (target === 'context') {
        activeContextContent.value = restored.content;
        activeContextExists.value = true;
        contextDirty.value = false;
      } else {
        activeContent.value = restored.content;
        contentDirty.value = false;
      }
      if (typeof restored.version_count === 'number') {
        versionCountByPath.value[path] = restored.version_count;
      }
      app.addToast('success', 'Version restored', `Restored snapshot (${version.author_label})`);
      await fetchHistoryForPath(path);
      return true;
    } catch (e) {
      app.addToast('danger', 'Restore failed', e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      restoringHistory.value = false;
    }
  }

  async function clearActiveContext() {
    const path = activeSpecPath.value;
    if (!path) return;
    contextSaveRunner.cancelTimer();
    const ctxPath = contextPathForSpec(path);
    savingContext.value = true;
    try {
      if (activeContextExists.value || contextPathsLowerSet.value.has(ctxPath.toLowerCase())) {
        try {
          await app.notesDeleteEntry(ctxPath, projectId.value);
        } catch {
          await app.notesWriteFile(ctxPath, '', projectId.value);
        }
      }
      activeContextContent.value = '';
      activeContextExists.value = false;
      contextDirty.value = false;
      const tree = await app.notesList(projectId.value);
      notesTree.value = tree.entries ?? [];
      app.addToast('info', 'Context cleared', `Cleared ${ctxPath}`);
    } catch (e) {
      lastError.value = e instanceof Error ? e.message : String(e);
    } finally {
      savingContext.value = false;
    }
  }

  async function createSpecFile(
    rawName: string,
    opts?: {
      folder?: string | null;
      isBoard?: boolean;
      isDeck?: boolean;
      deckMode?: PresentationMode;
      initialContent?: string;
    }
  ): Promise<string | null> {
    const cleaned = rawName
      .trim()
      .replace(/\.board\.json$/i, '')
      .replace(/\.deck\.json$/i, '')
      .replace(/\.md$/i, '')
      .replace(/[\\:*?"<>|]/g, '-')
      .trim();
    const base =
      cleaned ||
      (opts?.isBoard
        ? `Canvas-${Date.now()}`
        : opts?.isDeck
          ? `Presentation-${Date.now()}`
          : `Spec-${Date.now()}`);
    const ext = opts?.isBoard ? '.board.json' : opts?.isDeck ? '.deck.json' : '.md';
    const folderPrefix = opts?.folder ? `${opts.folder.replace(/^\/+|\/+$/g, '')}/` : '';
    const relPath = `${folderPrefix}${base}${ext}`;
    const content =
      opts?.initialContent ??
      (opts?.isBoard
        ? JSON.stringify({ version: 1, viewport: { x: 24, y: 24, zoom: 1 }, nodes: [], connectors: [], strokes: [] }, null, 2)
        : opts?.isDeck
          ? serializePresentationDeck(
              createDefaultDeck({ title: base, mode: opts?.deckMode ?? 'slides' })
            )
          : `# ${base}\n\n`);

    const created = await app.notesWriteFile(relPath, content, projectId.value);
    if (typeof created?.version_count === 'number') {
      versionCountByPath.value[relPath] = created.version_count;
    }
    bumpDocMutationSeq(relPath);
    baseContentByPath.value[relPath] = content;
    ensureSpecMeta(relPath);
    if (opts?.folder) collapsedFolders.value[opts.folder] = false;
    scheduleSaveState();
    const tree = await app.notesList(projectId.value);
    notesTree.value = tree.entries ?? [];
    await openSpec(relPath);
    return relPath;
  }

  async function createFolder(name: string, parentFolder?: string | null) {
    const clean = name
      .trim()
      .replace(/\\/g, '/')
      .replace(/[:*?"<>|]/g, '-')
      .replace(/^\/+|\/+$/g, '');
    if (!clean) return;
    const parent = (parentFolder || '').trim().replace(/^\/+|\/+$/g, '');
    const rel = parent ? `${parent}/${clean}` : clean;
    await app.notesCreateFolder(rel, projectId.value);
    for (const anc of ancestorFolderPaths(rel)) {
      collapsedFolders.value[anc] = false;
    }
    collapsedFolders.value[rel] = false;
    const tree = await app.notesList(projectId.value);
    notesTree.value = tree.entries ?? [];
  }

  async function moveSpecToFolder(fromPath: string, toFolder: string): Promise<string | null> {
    const existing = notesTree.value.find((e) => e.rel_path === fromPath);
    const isFolder = existing?.kind === 'folder';
    if (isInvalidFolderDropTarget(fromPath, isFolder ? 'folder' : 'file', toFolder)) {
      return null;
    }
    const res = await app.notesMoveEntry(fromPath, toFolder, projectId.value);
    const nextPath =
      res?.rel_path ||
      (toFolder ? `${toFolder}/${fromPath.split('/').pop()}` : fromPath.split('/').pop() || fromPath);
    if (nextPath !== fromPath) {
      const remappedSpecs = remapMovedRecordKeys(state.value.specs, fromPath, nextPath, isFolder);
      if (remappedSpecs.changed) {
        state.value.specs = remappedSpecs.next;
        scheduleSaveState();
      }
      const remappedCollapsed = remapMovedRecordKeys(
        collapsedFolders.value,
        fromPath,
        nextPath,
        isFolder
      );
      if (remappedCollapsed.changed) {
        collapsedFolders.value = remappedCollapsed.next;
      }
      if (activeSpecPath.value) {
        const nextActive = remapMovedEntryPath(activeSpecPath.value, fromPath, nextPath, isFolder);
        if (nextActive !== activeSpecPath.value) {
          activeSpecPath.value = nextActive;
          activeContentLoadedPath.value = nextActive;
        }
      }
      remapSavedCanvasViewport(projectId.value, fromPath, nextPath, isFolder);
      remapNoteTreeOrderOnMove(projectId.value, fromPath, nextPath, isFolder);
      settings.remapRememberedProjectNote(projectId.value, fromPath, nextPath, isFolder);
    }
    for (const anc of ancestorFolderPaths(nextPath)) {
      collapsedFolders.value[anc] = false;
    }
    if (toFolder) {
      collapsedFolders.value[toFolder] = false;
    }
    const tree = await app.notesList(projectId.value);
    notesTree.value = tree.entries ?? [];
    app.addToast(
      'success',
      isFolder ? 'Moved folder' : 'Moved spec',
      `${isFolder ? fromPath.split('/').pop() || fromPath : displayNameForPath(fromPath)} → ${toFolder || 'Root'}`
    );
    return nextPath;
  }

  async function deleteSpecEntry(relPath: string) {
    const existing = notesTree.value.find((e) => e.rel_path === relPath);
    const isFolder = existing?.kind === 'folder';
    await app.notesDeleteEntry(relPath, projectId.value);
    if (isFolder) {
      const prefix = `${relPath}/`;
      for (const k of Object.keys(state.value.specs)) {
        if (k === relPath || k.startsWith(prefix)) {
          delete state.value.specs[k];
        }
      }
      for (const k of Object.keys(versionCountByPath.value)) {
        if (k === relPath || k.startsWith(prefix)) {
          delete versionCountByPath.value[k];
          delete baseContentByPath.value[k];
          delete docMutationSeqByPath[k];
          delete ctxMutationSeqByPath[k];
        }
      }
    } else {
      delete state.value.specs[relPath];
      delete versionCountByPath.value[relPath];
      delete baseContentByPath.value[relPath];
      delete docMutationSeqByPath[relPath];
      const ctxPath = contextPathForSpec(relPath);
      delete versionCountByPath.value[ctxPath];
      delete baseContentByPath.value[ctxPath];
      delete ctxMutationSeqByPath[ctxPath];
    }
    scheduleSaveState();
    const tree = await app.notesList(projectId.value);
    notesTree.value = tree.entries ?? [];
    const activeWasDeleted =
      activeSpecPath.value === relPath ||
      (isFolder && Boolean(activeSpecPath.value?.startsWith(`${relPath}/`)));
    if (activeWasDeleted) {
      const next = notesTree.value.find(
        (e) =>
          e.kind === 'file' &&
          !isContextPath(e.rel_path) &&
          !state.value.specs[e.rel_path]?.archived
      );
      if (next) await openSpec(next.rel_path);
      else {
        activeSpecPath.value = null;
        activeContent.value = '';
        activeContextContent.value = '';
        activeContextExists.value = false;
      }
    }
  }

  async function duplicateSpecEntry(fromPath: string): Promise<string | null> {
    const existing = notesTree.value.find((e) => e.rel_path === fromPath);
    if (!existing || existing.kind === 'folder') return null;
    const isBoard = isBoardPath(fromPath);
    const isDeck = isDeckPath(fromPath);
    const ext = isBoard ? '.board.json' : isDeck ? '.deck.json' : '.md';
    const slashIdx = fromPath.lastIndexOf('/');
    const folder = slashIdx >= 0 ? fromPath.slice(0, slashIdx) : '';
    const fileName = slashIdx >= 0 ? fromPath.slice(slashIdx + 1) : fromPath;
    const stem = fileName.endsWith(ext) ? fileName.slice(0, -ext.length) : fileName;

    const taken = new Set(notesTree.value.map((e) => e.rel_path.toLowerCase()));
    let candidate = folder ? `${folder}/${stem} Copy${ext}` : `${stem} Copy${ext}`;
    let counter = 2;
    while (taken.has(candidate.toLowerCase())) {
      candidate = folder ? `${folder}/${stem} Copy ${counter}${ext}` : `${stem} Copy ${counter}${ext}`;
      counter += 1;
    }

    const content =
      activeSpecPath.value === fromPath
        ? activeContent.value
        : (await app.notesReadFile(fromPath, projectId.value)).content;
    await app.notesWriteFile(candidate, content, projectId.value);
    const tree = await app.notesList(projectId.value);
    notesTree.value = tree.entries ?? [];
    for (const anc of ancestorFolderPaths(candidate)) {
      collapsedFolders.value[anc] = false;
    }
    ensureSpecMeta(candidate);
    scheduleSaveState();
    await openSpec(candidate);
    app.addToast(
      'success',
      isBoard ? 'Duplicated canvas board' : isDeck ? 'Duplicated presentation' : 'Duplicated spec',
      displayNameForPath(candidate)
    );
    return candidate;
  }

  function expandAllFolders() {
    for (const entry of notesTree.value) {
      if (entry.kind === 'folder') {
        collapsedFolders.value[entry.rel_path] = false;
      }
    }
  }

  function collapseAllFolders() {
    for (const entry of notesTree.value) {
      if (entry.kind === 'folder') {
        collapsedFolders.value[entry.rel_path] = true;
      }
    }
  }

  async function refreshNotesTree() {
    const pid = projectId.value;
    const tree = await app.notesList(pid);
    if (projectId.value !== pid) return;
    notesTree.value = tree.entries ?? [];
  }

  function toggleCheckboxLine(lineIndex: number) {
    if (!activeSpecPath.value || isBoardPath(activeSpecPath.value) || isDeckPath(activeSpecPath.value)) return;
    const next = toggleMarkdownCheckbox(activeContent.value, lineIndex);
    updateActiveContent(next, { discrete: true });
  }

  function setSpecOwner(specPath: string, agentId: string | null) {
    const meta = ensureSpecMeta(specPath);
    const clean = typeof agentId === 'string' && agentId.trim() ? agentId.trim() : null;
    if ((meta.owner_agent_id ?? null) === clean) return;
    meta.owner_agent_id = clean;
    if (clean && !meta.linked_agent_ids.includes(clean)) {
      meta.linked_agent_ids.unshift(clean);
    }
    scheduleSaveState();
    if (clean) {
      const ag =
        projectAgents.value.find((a) => a.entity_id === clean) ??
        app.agents.find((a) => a.entity_id === clean) ??
        null;
      const label = ag ? agentDisplayName(ag) : clean.slice(0, 8);
      app.addToast('success', 'Document owner assigned', `${displayNameForPath(specPath)} → ${label}`);
    } else {
      app.addToast('info', 'Document owner cleared', `${displayNameForPath(specPath)} will use Auto Coordinator`);
    }
  }

  function setSpecStatus(specPath: string, status: SpecFlowStatus) {
    const meta = ensureSpecMeta(specPath);
    meta.status = status;
    scheduleSaveState();
  }

  function cycleSpecStatus(specPath: string) {
    const cur = getSpecStatus(specPath);
    const order: SpecFlowStatus[] = ['draft', 'ready_review', 'completed'];
    const next = order[(order.indexOf(cur) + 1) % order.length];
    setSpecStatus(specPath, next);
    app.addToast('info', 'Spec status', STATUS_META[next].label);
  }

  function archiveAsContract(specPath: string, opts?: { ownedGlobs?: string; verifyCmd?: string }) {
    const meta = ensureSpecMeta(specPath);
    meta.archived = true;
    meta.status = 'completed';
    meta.shipped_at = new Date().toLocaleDateString();
    if (opts?.ownedGlobs) meta.owned_globs = opts.ownedGlobs;
    if (opts?.verifyCmd) meta.verify_cmd = opts.verifyCmd;
    else if (!meta.verify_cmd && meta.deterministic_tests.length) {
      meta.verify_cmd = meta.deterministic_tests.map((t) => t.cmd).slice(0, 2).join(' && ');
    }
    meta.last_verify = meta.last_verify || 'Shipped';
    scheduleSaveState();

    if (activeSpecPath.value === specPath) {
      const next = notesTree.value.find(
        (e) =>
          e.kind === 'file' &&
          !isContextPath(e.rel_path) &&
          e.rel_path !== specPath &&
          !state.value.specs[e.rel_path]?.archived
      );
      if (next) void openSpec(next.rel_path);
      else {
        activeSpecPath.value = null;
        activeContent.value = '';
        activeContextContent.value = '';
        activeContextExists.value = false;
      }
    }
    app.addToast('success', 'Shipped Contract', `"${displayNameForPath(specPath)}" archived for future verification.`);
  }

  async function reopenContract(specPath: string) {
    const meta = ensureSpecMeta(specPath);
    meta.archived = false;
    meta.status = 'draft';
    scheduleSaveState();
    await openSpec(specPath);
    app.addToast('info', 'Contract reopened', `"${displayNameForPath(specPath)}" moved back to active specs.`);
  }

  function buildMemoryContextBlock(): string {
    const parts: string[] = [];
    for (const m of state.value.domain_memory) {
      if (!m.items.length) continue;
      parts.push(`[${m.domain} (${m.files})]\n${m.items.slice(0, 8).map((i) => `- ${i}`).join('\n')}`);
    }
    const contracts = archivedContracts.value.slice(0, 5);
    if (contracts.length) {
      parts.push(
        `[Shipped Contracts to preserve]\n${contracts
          .map((c) => `- ${c.title}${c.meta.verify_cmd ? ` (verify: ${c.meta.verify_cmd})` : ''}`)
          .join('\n')}`
      );
    }
    return parts.join('\n\n');
  }

  /**
   * Telemetry-backed Smart Auto-Router:
   * - Respects explicit `@agent-name` prefix override
   * - Excludes offline machines, disabled agents, and agents blocked on another spec's approval
   * - Avoids interrupting busy agents working on a different spec
   * - Handles cold start (0 existing agents) by spawning a real agent via `app.spawnAgentDirect`
   */
  async function selectOrSpawnAgent(
    intentText: string,
    specPath: string | null,
    intent: 'explore' | 'build' | 'comment' = 'build'
  ): Promise<{ agent: AgentSessionSpec; reason: string; spawned: boolean }> {
    const prefs = state.value.routing_prefs;
    const trimmed = intentText.trim();

    // 1. Explicit `@agent` override
    const atMatch = trimmed.match(/^@([a-zA-Z0-9._-]+)\b/);
    if (atMatch) {
      const needle = atMatch[1].toLowerCase();
      const direct = projectAgents.value.find((a) => agentDisplayName(a).toLowerCase() === needle);
      if (direct) {
        return { agent: direct, reason: `Explicit @${agentDisplayName(direct)} override`, spawned: false };
      }
    }

    // 2. Assigned Document Owner (takes precedence over global default routing policy)
    if (specPath) {
      const owner = getOwnerAgentForSpec(specPath);
      if (owner) {
        return {
          agent: owner,
          reason: `Assigned document owner → ${agentDisplayName(owner)}`,
          spawned: false,
        };
      }
    }

    // 3. Pinned policy
    if (prefs.policy === 'pinned' && prefs.pinned_agent_id) {
      const pinned = projectAgents.value.find((a) => a.entity_id === prefs.pinned_agent_id);
      if (pinned) {
        return { agent: pinned, reason: `Pinned in Routing preferences → ${agentDisplayName(pinned)}`, spawned: false };
      }
    }

    // 3. Filter eligible healthy warm agents
    const offlineInfras = new Set(
      app.managedInfras
        .filter((i) => (i.health || '').toLowerCase() === 'offline')
        .map((i) => i.id)
    );
    const eligible = projectAgents.value.filter((a) => {
      if ((a.role || '').trim().toLowerCase() === 'specflow-coordinator') return false;
      if (a.infra_id && offlineInfras.has(a.infra_id)) return false;
      const meta = getAgentMeta(a.entity_id);
      if (!meta.auto_route) return false;
      const st = (a.status || '').toLowerCase();
      if (st === 'stopped' || st === 'terminated' || st === 'error') return false;
      // Never inject unrelated prompt into an agent blocked on pending approval for another spec
      const linkedToThis = specPath
        ? state.value.specs[specPath]?.linked_agent_ids.includes(a.entity_id)
        : false;
      if (hasPendingApprovalForAgent(a.entity_id) && !linkedToThis) return false;
      return true;
    });

    if (prefs.policy !== 'spawn_fresh' && eligible.length > 0) {
      const low = trimmed.toLowerCase();
      let best: AgentSessionSpec | null = null;
      let bestScore = -1;
      let bestHits: string[] = [];

      for (const ag of eligible) {
        const meta = getAgentMeta(ag.entity_id);
        const linkedToThis = specPath
          ? Boolean(state.value.specs[specPath]?.linked_agent_ids.includes(ag.entity_id))
          : false;
        const isIdle = !['working', 'running', 'starting'].includes((ag.status || '').toLowerCase());

        // Avoid interrupting an agent busy on a *different* spec unless reuse_only
        if (!isIdle && !linkedToThis && prefs.policy !== 'reuse_only') continue;

        const tokens = `${meta.specialty},${meta.domain},${agentDisplayName(ag)},${ag.role || ''}`
          .toLowerCase()
          .split(/[\s,/._-]+/)
          .filter((t) => t.length >= 3);
        const unique = [...new Set(tokens)];
        const hits = unique.filter((tok) => low.includes(tok));

        let score = hits.length * 10 + (linkedToThis ? 18 : 0) + (isIdle ? 4 : 0);
        if (score > bestScore) {
          bestScore = score;
          best = ag;
          bestHits = hits.slice(0, 3);
        }
      }

      if (best) {
        const meta = getAgentMeta(best.entity_id);
        const bestName = agentDisplayName(best);
        const reason = bestHits.length
          ? `Matched warm team context (${bestHits.join(', ')}) on ${bestName}`
          : specPath && state.value.specs[specPath]?.linked_agent_ids.includes(best.entity_id)
            ? `Continuing warm session ${bestName} linked to this spec`
            : `Best idle team agent (${meta.domain || best.runtime})`;
        return { agent: best, reason, spawned: false };
      }
    }

    // 4. Cold start OR spawn_fresh OR all warm agents busy on other specs → spawn real agent!
    const slug = (specPath ? displayNameForPath(specPath) : 'spec-worker')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '')
      .slice(0, 18);
    const runtime: AgentRuntime = /claude/i.test(prefs.build_model)
      ? 'claude'
      : /codex|gpt/i.test(prefs.build_model)
        ? 'codex'
        : 'agy';
    const infraId = app.activeProject?.default_infra_id || null;
    const spawnedAgent = await app.spawnAgentDirect({
      name: `${slug || 'spec'}-${intent}`,
      runtime,
      role: intent === 'explore' ? 'Spec Explorer' : 'Spec Worker',
      project_id: projectId.value,
      infra_id: infraId,
      transport: settings.useAcpMode ? 'acp' : 'tmux',
    });
    state.value.agent_meta[spawnedAgent.entity_id] = {
      domain: 'General',
      specialty: slug.replace(/-/g, ', '),
      auto_route: true,
    };
    scheduleSaveState();
    return {
      agent: spawnedAgent,
      reason:
        eligible.length === 0
          ? `Cold start — spawned "${agentDisplayName(spawnedAgent)}" (${runtime} · ${settings.useAcpMode ? 'ACP' : 'Terminal'})`
          : `Spawned fresh worker "${agentDisplayName(spawnedAgent)}"`,
      spawned: true,
    };
  }

  async function dispatchPromptForSpec(
    specPath: string,
    promptBody: string,
    opts?: { intent?: 'explore' | 'build' | 'comment'; overrideAgentId?: string | null; label?: string }
  ): Promise<SpecRouteReceipt | null> {
    await flushActiveContent();
    await flushActiveContext();
    const meta = ensureSpecMeta(specPath);
    const ctxPath = contextPathForSpec(specPath);
    let chosen: { agent: AgentSessionSpec; reason: string; spawned: boolean };

    if (opts?.overrideAgentId) {
      const ag = projectAgents.value.find((a) => a.entity_id === opts.overrideAgentId);
      if (!ag) return null;
      chosen = { agent: ag, reason: `Rerouted manually to ${agentDisplayName(ag)}`, spawned: false };
    } else {
      chosen = await selectOrSpawnAgent(
        `${displayNameForPath(specPath)}\n${promptBody}`,
        specPath,
        opts?.intent ?? 'build'
      );
    }

    const ag = chosen.agent;
    if (!meta.linked_agent_ids.includes(ag.entity_id)) {
      meta.linked_agent_ids.unshift(ag.entity_id);
    }
    meta.status = 'chewing';
    const memContext = buildMemoryContextBlock();
    const twoLayerRule = [
      `Two-Layer SpecFlow Contract:`,
      `- Layer 1 — Spec ("${specPath}"): Keep this document clean, concise, and easy for the user to tweak and keep iterating on. You may refine/fix actual spec requirements and toggle checkboxes (\`notes_check\` / \`notes_write\`), but DO NOT dump progress logs, exploration notes, codebase traces, or test output inside "${specPath}".`,
      `- Layer 2 — Twin Context ("${ctxPath}"): Dump all exploration findings, codebase analysis, progress updates, test logs, and scratch reasoning here using \`specflow_context_write\` (supports \`mode: "append"\` or \`"replace"\`). Read prior exploration context first via \`specflow_context_read\`.`,
    ].join('\n');
    const fullPrompt = [
      `[SpecFlow · ${specPath} (twin context: ${ctxPath})]`,
      twoLayerRule,
      memContext ? `Project Memory & Contracts:\n${memContext}` : '',
      promptBody,
      'Available SpecFlow MCP tools: `notes_read`, `notes_write`, `notes_check`, `specflow_context_read`, `specflow_context_write`, `specflow_comment_open`, `specflow_comment_reply`, `specflow_comment_close`, `specflow_memory_save`.',
    ]
      .filter(Boolean)
      .join('\n\n');

    await app.promptAgent(ag.entity_id, {
      prompt: fullPrompt,
      source: 'specflow',
      metadata: { spec_path: specPath, intent: opts?.intent ?? 'build' },
    });

    const machine = getMachineLabelForAgent(ag);
    const agName = agentDisplayName(ag);
    const receipt: SpecRouteReceipt = {
      agentId: ag.entity_id,
      agentName: agName,
      runtime: typeof ag.runtime === 'string' ? ag.runtime : ag.runtime.custom,
      model: ag.model || state.value.routing_prefs.build_model,
      machineLabel: machine.label,
      reason: chosen.reason,
      spawned: chosen.spawned,
      promptPreview: opts?.label || promptBody.slice(0, 90),
      at: new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }),
    };
    lastRouteBySpec.value[specPath] = receipt;
    scheduleSaveState();
    app.addToast('success', `Routed → ${agName}`, `${machine.label} · ${chosen.reason}`);
    void refreshAgentTranscript(ag.entity_id);
    return receipt;
  }

  /**
   * Daemon-owned SpecFlow Exploration Task launch:
   * Flushes unsaved local edits, atomically claims the spec's history diff on the daemon,
   * places the task in the project-wide FIFO queue (or starts it immediately via the dedicated
   * under-the-hood SpecFlow Coordinator), and syncs the updated task queue + state.
   */
  async function runExplore(
    specPath: string,
    opts?: { userInstruction?: string | null; maxHeartbeats?: number }
  ): Promise<SpecFlowTask | null> {
    if (exploringPath.value === specPath) return null;
    if (isDaemonOfflineNow()) {
      app.addToast('warning', 'Daemon offline', 'Connect to a live daemon to launch a SpecFlow exploration task.');
      return null;
    }
    exploringPath.value = specPath;
    try {
      await flushActiveContent();
      await flushActiveContext();
      await flushScheduledStateSave();
      const res = await app.launchSpecFlowTask({
        project_id: projectId.value,
        spec_path: specPath,
        user_instruction: opts?.userInstruction ?? null,
        max_heartbeats: opts?.maxHeartbeats,
      });
      await Promise.all([
        refreshTasks(true),
        refreshStateFromServerIfIdle(projectId.value, true),
      ]);
      const task = res.task;
      if (task.status === 'queued') {
        const pos = getQueuePositionForSpec(specPath) || queuedProjectTasks.value.length;
        app.addToast(
          'info',
          `Queued Exploration (#${pos})`,
          `${displayNameForPath(specPath)} will start automatically when the active project task finishes.`
        );
      } else if (res.dispatch_warning) {
        app.addToast(
          'info',
          `Exploration Claimed (${task.diff_items.length} item${task.diff_items.length === 1 ? '' : 's'})`,
          `History v${task.from_version} → v${task.claimed_version} claimed. Coordinator dispatch deferred: ${res.dispatch_warning}`
        );
      } else {
        const owner = getOwnerAgentForSpec(specPath);
        const handlerLabel = owner
          ? `Assigned owner ${agentDisplayName(owner)} handling`
          : 'SpecFlow Coordinator coordinating';
        app.addToast(
          'success',
          'SpecFlow Exploration Started',
          `Claimed v${task.from_version} → v${task.claimed_version} · ${handlerLabel} ${displayNameForPath(specPath)}`
        );
      }
      return task;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      app.addToast('danger', 'Failed to launch exploration', msg);
      return null;
    } finally {
      setTimeout(() => {
        if (exploringPath.value === specPath) exploringPath.value = null;
      }, 600);
    }
  }

  async function performTaskAction(
    taskId: string,
    action: SpecFlowTaskActionRequest['action'],
    opts?: { summary?: string | null; outcome?: SpecFlowTaskActionRequest['outcome'] }
  ): Promise<SpecFlowTask | null> {
    if (isDaemonOfflineNow()) return null;
    try {
      if (action === 'claim_delta') {
        await flushActiveContent();
      }
      await flushScheduledStateSave();
      const res = await app.specFlowTaskAction(taskId, {
        project_id: projectId.value,
        action,
        summary: opts?.summary ?? null,
        outcome: opts?.outcome ?? null,
      });
      await Promise.all([
        refreshTasks(true),
        refreshStateFromServerIfIdle(projectId.value, true),
      ]);
      return res.task;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      app.addToast('danger', `Task action '${action}' failed`, msg);
      return null;
    }
  }

  async function openCommentCard(
    specPath: string,
    opts: { text: string; quoteExact?: string | null; lineHint?: number | null }
  ): Promise<SpecFlowCommentCard | null> {
    await flushScheduledStateSave();
    const chosen = await selectOrSpawnAgent(
      `${displayNameForPath(specPath)}\n${opts.quoteExact || ''}\n${opts.text}`,
      specPath,
      'comment'
    );
    const ag = chosen.agent;
    const machine = getMachineLabelForAgent(ag);
    await flushScheduledStateSave();
    const res = await app.mutateSpecFlowComment({
      spec_path: specPath,
      action: 'open',
      agent_id: ag.entity_id,
      agent_name: agentDisplayName(ag),
      model: ag.model || null,
      machine: machine.label,
      role: 'user',
      text: opts.text,
      quote_exact: opts.quoteExact || null,
      line_hint: opts.lineHint ?? null,
      needs_user: false,
    });
    const meta = ensureSpecMeta(specPath);
    meta.comments.unshift(res.comment);
    if (typeof res.revision === 'number') {
      state.value.revision = Math.max(state.value.revision, res.revision);
    }
    if (!meta.linked_agent_ids.includes(ag.entity_id)) {
      meta.linked_agent_ids.unshift(ag.entity_id);
      scheduleSaveState();
    } else {
      persistStateLocally(projectId.value, state.value);
    }
    // Deliver directly to the owning agent so it decides how to respond / act / close
    const ctxPath = contextPathForSpec(specPath);
    await app.promptAgent(ag.entity_id, {
      prompt: `[SpecFlow Comment Card ${res.comment.id} on "${specPath}" (twin context: "${ctxPath}")]\nAnchored to: "${res.comment.anchor_label}"\nUser says: ${opts.text}\n\nThis comment card is open and owned by you. Reply using \`specflow_comment_reply\`, refine "${specPath}" via \`notes_write\` only for clean spec fixes/requirements, dump any detailed exploration or progress notes into "${ctxPath}" via \`specflow_context_write\`, and call \`specflow_comment_close\` once you feel it is complete.`,
      source: 'specflow_comment',
      metadata: { spec_path: specPath, comment_id: res.comment.id },
    });
    return res.comment;
  }

  async function replyToCommentCard(specPath: string, commentId: string, text: string) {
    const clean = text.trim();
    if (!clean) return;
    await flushScheduledStateSave();
    const res = await app.mutateSpecFlowComment({
      spec_path: specPath,
      action: 'reply',
      comment_id: commentId,
      role: 'user',
      agent_name: settings.operatorName || 'You',
      text: clean,
      needs_user: false,
    });
    const meta = ensureSpecMeta(specPath);
    const idx = meta.comments.findIndex((c) => c.id === commentId);
    if (idx >= 0) meta.comments[idx] = res.comment;
    if (typeof res.revision === 'number') {
      state.value.revision = Math.max(state.value.revision, res.revision);
    }
    persistStateLocally(projectId.value, state.value);

    // Route reply directly to owning agent (or pick one if detached)
    const owningAgent = res.comment.agent_id
      ? projectAgents.value.find((a) => a.entity_id === res.comment.agent_id)
      : null;
    if (owningAgent) {
      const ctxPath = contextPathForSpec(specPath);
      await app.promptAgent(owningAgent.entity_id, {
        prompt: `[SpecFlow Comment Reply · Card ${commentId} on "${specPath}" (twin context: "${ctxPath}")]\nAnchored to: "${res.comment.anchor_label}"\nUser replied: ${clean}\n\nDecide next steps: reply with \`specflow_comment_reply\`, update "${specPath}" via \`notes_write\` only for clean spec edits, put detailed exploration/progress logs into "${ctxPath}" via \`specflow_context_write\`, and call \`specflow_comment_close\` when complete.`,
        source: 'specflow_comment',
        metadata: { spec_path: specPath, comment_id: commentId },
      });
    }
  }

  async function closeCommentCardManually(specPath: string, commentId: string) {
    await flushScheduledStateSave();
    const res = await app.mutateSpecFlowComment({
      spec_path: specPath,
      action: 'close',
      comment_id: commentId,
      role: 'user',
      agent_name: settings.operatorName || 'You',
    });
    const meta = ensureSpecMeta(specPath);
    const idx = meta.comments.findIndex((c) => c.id === commentId);
    if (idx >= 0) meta.comments[idx] = res.comment;
    if (typeof res.revision === 'number') {
      state.value.revision = Math.max(state.value.revision, res.revision);
    }
    persistStateLocally(projectId.value, state.value);
    app.addToast('info', 'Comment closed', 'Marked resolved.');
  }

  async function saveMemoryItem(domain: string, item: string, files?: string) {
    await flushScheduledStateSave();
    const res = await app.saveSpecFlowMemory({
      domain,
      item,
      files: files || null,
      spec_path: activeSpecPath.value,
    });
    const idx = state.value.domain_memory.findIndex(
      (m) => m.domain.toLowerCase() === res.memory.domain.toLowerCase()
    );
    if (idx >= 0) state.value.domain_memory[idx] = res.memory;
    else state.value.domain_memory.push(res.memory);
    if (typeof res.revision === 'number') {
      state.value.revision = Math.max(state.value.revision, res.revision);
    }
    persistStateLocally(projectId.value, state.value);
    app.addToast('success', 'Memory saved', `Added to ${res.memory.domain}.`);
  }

  function removeMemoryItem(memId: string, itemIdx: number) {
    const mem = state.value.domain_memory.find((m) => m.id === memId);
    if (!mem) return;
    mem.items.splice(itemIdx, 1);
    scheduleSaveState();
  }

  async function undoAutoUpdate(specPath: string, updateId: string) {
    const meta = ensureSpecMeta(specPath);
    const idx = meta.auto_updates.findIndex((u) => u.id === updateId);
    if (idx < 0) return;
    const [u] = meta.auto_updates.splice(idx, 1);
    if (u.kind === 'memory' && u.domain) {
      const mem = state.value.domain_memory.find((m) => m.domain === u.domain);
      if (mem) {
        const mi = mem.items.indexOf(u.detail);
        if (mi >= 0) mem.items.splice(mi, 1);
      }
      app.addToast('info', 'Reverted memory', `Removed from ${u.domain}.`);
    } else if (u.kind === 'context' && u.prev_content !== undefined && u.prev_content !== null) {
      const ctxPath = contextPathForSpec(specPath);
      try {
        await app.putSpecFlowContext({
          spec_path: specPath,
          content: u.prev_content,
          mode: 'replace',
          author_kind: 'user',
          author_label: 'Restored',
        });
      } catch {
        await app.notesWriteFile(ctxPath, u.prev_content, projectId.value);
      }
      if (activeSpecPath.value === specPath) {
        activeContextContent.value = u.prev_content;
        activeContextExists.value = u.prev_content.length > 0;
        contextDirty.value = false;
      }
      app.addToast('info', 'Restored context', `Reverted ${ctxPath} to previous snapshot.`);
    } else if (u.prev_content !== undefined && u.prev_content !== null && activeSpecPath.value === specPath) {
      updateActiveContent(u.prev_content);
      await flushActiveContent();
      app.addToast('info', 'Restored snapshot', 'Reverted note to pre-Explore snapshot.');
    }
    scheduleSaveState();
  }

  const inFlightTranscriptRefreshes = new Set<string>();
  const lastSeenTranscriptVersion = new Map<string, number>();
  let backgroundSyncActive = false;
  let diskPollSseSkipCounter = 0;

  async function refreshAgentTranscript(agentId: string) {
    if (inFlightTranscriptRefreshes.has(agentId)) return;
    const startQueueSeq = app.getQueueMutationSeq(agentId);
    if (isDaemonOfflineNow()) {
      const pre = app.prefetchedTranscripts[agentId] ?? (await durableStorage.loadTranscriptSnapshot(agentId));
      if (pre && !transcriptsByAgent.value[agentId]) {
        transcriptsByAgent.value[agentId] = {
          ok: true,
          source: (pre.source ?? 'events') as AgentTranscriptResponse['source'],
          messages: pre.messages as AgentTranscriptResponse['messages'],
          total_count: pre.totalCount,
          start_index: pre.startIndex,
          has_more: pre.hasMore,
        };
      }
      return;
    }
    inFlightTranscriptRefreshes.add(agentId);
    try {
      const res = await app.getAgentTranscript(agentId, { limit: 60 });
      transcriptsByAgent.value[agentId] = res;
      // `getAgentTranscript` is a thin API passthrough and does not apply the queue snapshot —
      // WorkView does that itself. Without this the SpecFlow queue tray depends entirely on an
      // SSE `agent.queue_updated` arriving, so a queued prompt would not appear until one did.
      // Guarded exactly as Work guards it, so an in-flight GET cannot clobber a newer SSE
      // update or a local edit that landed while it was running.
      if (
        Array.isArray(res.queued_prompts) &&
        shouldApplyTranscriptQueueSnapshot(startQueueSeq, app.getQueueMutationSeq(agentId))
      ) {
        app.setAgentQueue(agentId, res.queued_prompts, { serverSeq: res.queue_seq });
      }
    } catch {
      if (!transcriptsByAgent.value[agentId]) {
        const pre = app.prefetchedTranscripts[agentId] ?? (await durableStorage.loadTranscriptSnapshot(agentId));
        if (pre) {
          transcriptsByAgent.value[agentId] = {
            ok: true,
            source: (pre.source ?? 'events') as AgentTranscriptResponse['source'],
            messages: pre.messages as AgentTranscriptResponse['messages'],
            total_count: pre.totalCount,
            start_index: pre.startIndex,
            has_more: pre.hasMore,
          };
        }
      }
    } finally {
      inFlightTranscriptRefreshes.delete(agentId);
    }
  }

  async function runQuickAsk(question: string) {
    const q = question.trim();
    if (!q) return;
    const domains = state.value.domain_memory.filter((m) => m.items.length > 0).map((m) => m.domain);
    const entry: QuickAskItem = {
      id: `qa-${Date.now()}`,
      q,
      domains: domains.length ? domains : ['Project Context'],
      a: 'Routing to warm team agent…',
      at: new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }),
    };
    quickAskHistory.value.unshift(entry);
    try {
      const chosen = await selectOrSpawnAgent(q, null, 'explore');
      const chosenName = agentDisplayName(chosen.agent);
      entry.agentId = chosen.agent.entity_id;
      entry.agentName = chosenName;
      const mem = buildMemoryContextBlock();
      await app.promptAgent(chosen.agent.entity_id, {
        prompt: `[Quick Ask — temporary question, do not edit files unless asked]\n${mem ? `Memory:\n${mem}\n\n` : ''}Question: ${q}`,
        source: 'specflow_quick_ask',
      });
      entry.a = `Sent to ${chosenName} (${getMachineLabelForAgent(chosen.agent).label}). Check its response in Agents mode or promote this to a Spec Note anytime.`;
    } catch (e) {
      entry.a = `Could not reach an agent (${e instanceof Error ? e.message : String(e)}). Save as Note to track offline.`;
    }
  }

  async function handleSseNotesUpdated(ev: Event) {
    if (isOfflineNow()) return;
    const detail = (ev as CustomEvent<{
      kind?: string;
      project_id?: string | null;
      projectId?: string | null;
      rel_path?: string;
      from_path?: string;
      to_path?: string;
    }>).detail;
    if (!detail) return;
    const evProjectId = detail.project_id ?? detail.projectId ?? null;
    if (evProjectId && projectId.value && evProjectId !== projectId.value) return;

    if (detail.kind === 'tree_changed') {
      try {
        const tree = await app.notesList(projectId.value);
        notesTree.value = tree.entries ?? [];
        void durableStorage.saveCachedNoteEntry({
          projectId: projectId.value || 'global',
          relPath: TREE_CACHE_PATH,
          kind: 'tree',
          content: JSON.stringify(notesTree.value),
          versionCount: 0,
        });
        if (detail.from_path && detail.to_path && activeSpecPath.value === detail.from_path) {
          activeSpecPath.value = detail.to_path;
          activeContentLoadedPath.value = detail.to_path;
          remapSavedCanvasViewport(projectId.value, detail.from_path, detail.to_path, false);
          remapNoteTreeOrderOnMove(projectId.value, detail.from_path, detail.to_path, false);
          settings.remapRememberedProjectNote(projectId.value, detail.from_path, detail.to_path, false);
        }
        const stillExists = Boolean(
          activeSpecPath.value &&
            notesTree.value.some((e) => e.kind === 'file' && e.rel_path === activeSpecPath.value)
        );
        if (stillExists && activeSpecPath.value && !contentDirty.value && !savingFile.value && !contentSaveRunner.isInFlight()) {
          await openSpec(activeSpecPath.value, true);
        } else if (!stillExists) {
          const firstFile = notesTree.value.find(
            (e) => e.kind === 'file' && !e.rel_path.toLowerCase().endsWith('.context')
          );
          if (firstFile) {
            await openSpec(firstFile.rel_path, true);
          }
        }
      } catch {
        // ignore
      }
      return;
    }

    const updatedPath = detail.rel_path;
    if (!updatedPath) return;
    if (activeSpecPath.value && updatedPath === activeSpecPath.value && !contentDirty.value && !savingFile.value && !contentSaveRunner.isInFlight()) {
      await openSpec(updatedPath, true);
    } else if (activeContextPath.value && updatedPath === activeContextPath.value && !contextDirty.value && !savingContext.value && !contextSaveRunner.isInFlight()) {
      if (activeSpecPath.value) await loadContextForSpec(activeSpecPath.value, true);
    }
  }

  async function handleSseSpecFlowUpdated(ev: Event) {
    if (isOfflineNow()) return;
    const detail = (ev as CustomEvent<{
      project_id?: string | null;
      projectId?: string | null;
      revision?: number;
      force?: boolean;
    }>).detail;
    if (!detail) return;
    const evProjectId = detail.project_id ?? detail.projectId ?? null;
    if (evProjectId && projectId.value && evProjectId !== projectId.value) return;
    if (!detail.force && typeof detail.revision === 'number' && detail.revision <= state.value.revision) return;
    await refreshStateFromServerIfIdle(projectId.value, Boolean(detail.force));
    void refreshTasks(true);
  }

  function handleSyncOnlineEvent() {
    void drainNotesOutbox();
  }

  function handleSignOutClearCaches() {
    stopBackgroundSync();
    contentSaveRunner.cancelTimer();
    contextSaveRunner.cancelTimer();
    stateSaveRunner.cancelTimer();
    stateDirty = false;
    sseStateRefreshPending = false;
    state.value = defaultSpecFlowState();
    notesTree.value = [];
    activeSpecPath.value = null;
    activeContent.value = '';
    activeContentLoadedPath.value = null;
    contentDirty.value = false;
    activeContextContent.value = '';
    activeContextExists.value = false;
    activeContextLoadedFor.value = null;
    contextDirty.value = false;
    historyStacks.value = {};
    versionHistoryByPath.value = {};
    versionCountByPath.value = {};
    baseContentByPath.value = {};
    transcriptsByAgent.value = {};
    lastSeenTranscriptVersion.clear();
    quickAskHistory.value = [];
    lastRouteBySpec.value = {};
    pendingOutboxCount.value = 0;
  }

  function bindGlobalEvents() {
    if (eventsBound || typeof window === 'undefined') return;
    eventsBound = true;
    window.addEventListener('ae-notes-updated', handleSseNotesUpdated);
    window.addEventListener('ae-specflow-updated', handleSseSpecFlowUpdated);
    window.addEventListener('ae-sync-online', handleSyncOnlineEvent);
    window.addEventListener('ae-sign-out-clear-caches', handleSignOutClearCaches);
  }

  function startBackgroundSync() {
    bindGlobalEvents();
    backgroundSyncActive = true;
    diskPollSseSkipCounter = 0;
    // Catch up any linked agent whose transcript bumped while SpecFlowView was inactive
    const spec = activeSpecPath.value;
    if (spec && !isDaemonOfflineNow()) {
      const versions = app.transcriptVersions;
      for (const ag of getLinkedAgentsForSpec(spec)) {
        const v = versions[ag.entity_id] ?? 0;
        if (v > 0 && lastSeenTranscriptVersion.get(ag.entity_id) !== v) {
          lastSeenTranscriptVersion.set(ag.entity_id, v);
          void refreshAgentTranscript(ag.entity_id);
        }
      }
    }
    if (diskPollTimer) return;
    diskPollTimer = setInterval(async () => {
      if (typeof document !== 'undefined' && document.hidden) return;
      if (isOfflineNow()) return;
      if (!activeSpecPath.value) return;
      // Live SSE already pushes `ae-notes-updated` and `ae-specflow-updated`; widen the fallback
      // disk safety-net poll from 5s to ~45s while SSE is healthy.
      if (app.syncState === 'live_sse' && app.syncTransportMode === 'sse') {
        diskPollSseSkipCounter = (diskPollSseSkipCounter + 1) % 9;
        if (diskPollSseSkipCounter !== 0) return;
      } else {
        diskPollSseSkipCounter = 0;
      }
      try {
        await refreshStateFromServerIfIdle(projectId.value, false);
        if (!contentDirty.value && !savingFile.value && !contentSaveRunner.isInFlight() && activeSpecPath.value) {
          const curPath = activeSpecPath.value;
          const startSeq = getDocMutationSeq(curPath);
          const file = await app.notesReadFile(curPath, projectId.value);
          if (
            shouldApplySilentNoteRead({
              pathMatches: activeSpecPath.value === curPath,
              dirty: contentDirty.value,
              saving: savingFile.value || contentSaveRunner.isInFlight(),
              startSeq,
              currentSeq: getDocMutationSeq(curPath),
              knownVersion: versionCountByPath.value[curPath] ?? 0,
              serverVersion: file.version_count,
            })
          ) {
            if (typeof file.version_count === 'number') {
              versionCountByPath.value[curPath] = file.version_count;
            }
            if (file.content !== activeContent.value) {
              activeContent.value = file.content;
              baseContentByPath.value[curPath] = file.content;
              void durableStorage.saveCachedNoteEntry({
                projectId: projectId.value || 'global',
                relPath: curPath,
                kind: noteKindForPath(curPath),
                content: file.content,
                versionCount: file.version_count ?? 0,
              });
              syncStackFromDisk(curPath, file.content);
              // An agent write is not a user edit. Without this its text comes back as
              // "[ADDED/EDITED]" in the next Explore diff, so the sweep re-reads the agent's own
              // output and reports on itself instead of on anything the user changed.
              if (file.latest_author_kind === 'session') {
                ensureSpecMeta(curPath).last_explored_content = file.content;
              }
            }
          }
        }
        if (!contextDirty.value && !savingContext.value && !contextSaveRunner.isInFlight() && activeSpecPath.value) {
          const prevExists = activeContextExists.value;
          await loadContextForSpec(activeSpecPath.value, true);
          if (activeContextExists.value !== prevExists) {
            const tree = await app.notesList(projectId.value);
            notesTree.value = tree.entries ?? [];
          }
        }
      } catch {
        // silent background poll
      }
    }, 5000);
  }

  function stopBackgroundSync() {
    backgroundSyncActive = false;
    if (diskPollTimer) {
      clearInterval(diskPollTimer);
      diskPollTimer = null;
    }
  }

  bindGlobalEvents();

  // Watch SSE transcript version bumps to refresh ONLY linked agents whose version actually
  // changed, and only while SpecFlowView is active & visible.
  watch(
    () => app.transcriptVersions,
    (versions) => {
      if (!backgroundSyncActive) return;
      if (typeof document !== 'undefined' && document.hidden) return;
      const spec = activeSpecPath.value;
      if (!spec) return;
      const linked = getLinkedAgentsForSpec(spec);
      for (const ag of linked) {
        const nextVer = versions[ag.entity_id] ?? 0;
        if (nextVer > 0 && lastSeenTranscriptVersion.get(ag.entity_id) !== nextVer) {
          lastSeenTranscriptVersion.set(ag.entity_id, nextVer);
          void refreshAgentTranscript(ag.entity_id);
        }
      }
    },
    { deep: true }
  );

  // Reload SpecFlow when active project switches
  watch(
    () => app.activeProject?.id ?? null,
    (nextPid, prevPid) => {
      if (nextPid !== prevPid) {
        activeSpecPath.value = null;
        activeContentLoadedPath.value = null;
        activeContent.value = '';
        notesTree.value = [];
        historyStacks.value = {};
        versionHistoryByPath.value = {};
        versionCountByPath.value = {};
        void loadProject(nextPid);
      }
    }
  );

  return {
    state,
    notesTree,
    activeSpecPath,
    activeContextPath,
    activeContent,
    activeContentLoadedPath,
    contentDirty,
    activeContextContent,
    activeContextExists,
    activeContextLoadedFor,
    contextDirty,
    loadingTree,
    loadingFile,
    loadingContext,
    savingFile,
    savingContext,
    exploringPath,
    tasksList,
    loadingTasks,
    projectTasks,
    activeProjectTask,
    queuedProjectTasks,
    getTasksForSpec,
    getActiveTaskForSpec,
    getQueuePositionForSpec,
    refreshTasks,
    performTaskAction,
    lastRouteBySpec,
    transcriptsByAgent,
    quickAskHistory,
    collapsedFolders,
    lastError,
    pendingOutboxCount,
    loadingHistory,
    restoringHistory,
    projectId,
    projectAgents,
    workingTeamEntries,
    archivedContracts,
    activeDiffEntries,
    activeChecklistGroups,
    isBoardPath,
    isDeckPath,
    isContextPath,
    contextPathForSpec,
    hasContextForSpec,
    displayNameForPath,
    agentDisplayName,
    ensureSpecMeta,
    getSpecMeta,
    getAgentMeta,
    getMachineLabelForAgent,
    hasPendingApprovalForAgent,
    getAgentStatus,
    getLinkedAgentsForSpec,
    getSpecOwnerId,
    getOwnerAgentForSpec,
    assignableOwnerAgents,
    setSpecOwner,
    getSpecStatus,
    getFolderStatus,
    scheduleSaveState,
    flushScheduledStateSave,
    loadProject,
    openSpec,
    loadContextForSpec,
    updateActiveContent,
    flushActiveContent,
    updateActiveContext,
    flushActiveContext,
    clearActiveContext,
    canUndoPath,
    canRedoPath,
    getHistoryItems,
    getVersionCount,
    fetchHistoryForPath,
    undoTarget,
    redoTarget,
    restoreHistoryVersion,
    createSpecFile,
    createFolder,
    moveSpecToFolder,
    deleteSpecEntry,
    duplicateSpecEntry,
    expandAllFolders,
    collapseAllFolders,
    refreshNotesTree,
    toggleCheckboxLine,
    setSpecStatus,
    cycleSpecStatus,
    archiveAsContract,
    reopenContract,
    selectOrSpawnAgent,
    dispatchPromptForSpec,
    runExplore,
    openCommentCard,
    replyToCommentCard,
    closeCommentCardManually,
    saveMemoryItem,
    removeMemoryItem,
    undoAutoUpdate,
    refreshAgentTranscript,
    runQuickAsk,
    startBackgroundSync,
    stopBackgroundSync,
    drainNotesOutbox,
  };
});

<script setup lang="ts">
import { computed, nextTick, onActivated, onDeactivated, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useCollabStore } from '@/stores/collab';
import { useSettingsStore } from '@/stores/settings';
import {
  formatCollaboratorLabel,
  makeNoteRoomId,
  reconcileIncomingNote,
} from '@/utils/collabReconcile';
import { mergeCanvasBoardJson as mergeCollabCanvasBoardJson } from '@/utils/canvasCollabMerge';
import { ApiHttpError } from '@/services/api';
import { durableStorage } from '@/services/storage';
import {
  mergeCanvasBoardJson,
  mergePresentationDeckJson,
  threeWayMergeText,
} from '@/utils/notesReconcile';
import {
  createDefaultDeck,
  isDeckPath,
  parsePresentationDeck,
  serializePresentationDeck,
  type PresentationMode,
} from '@/utils/presentationDeck';
import {
  exportPresentationToHtml,
  exportPresentationToPdf,
  exportPresentationToPptx,
  type DeckExportResult,
} from '@/utils/presentationExport';
import { isAndroidNativeApp } from '@/services/androidBridge';
import { isLocalhostUrl, isSafeBearerEndpoint } from '@/services/endpointRace';
import { formatKind, type AgentRuntime, type NoteTreeEntry, type NoteVersionItem } from '@/types/protocol';
import {
  findNearestHeading,
  renderMarkdown,
  slugifySelection,
  splitMarkdownBlocks,
  type MarkdownBlock,
} from '@/utils/markdown';
import {
  composeBlockMarkdown,
  DEFAULT_INLINE_CANVAS_HEIGHT,
  EMPTY_INLINE_CANVAS_JSON,
} from '@/utils/obsidianEditor';
import { DEFAULT_MERMAID_TEMPLATE } from '@/utils/mermaidRenderer';
import AeCanvasBoard from '@/components/AeCanvasBoard.vue';
import AePresentationDeck from '@/components/AePresentationDeck.vue';
import AeNoteDeleteModal from '@/components/AeNoteDeleteModal.vue';
import AeObsidianEditor from '@/components/AeObsidianEditor.vue';
import AeProviderLogo from '@/components/AeProviderLogo.vue';
import AeStatusBadge from '@/components/AeStatusBadge.vue';
import { copyTextWithToast, openContextMenu, type ContextMenuItem } from '@/composables/useContextMenu';
import {
  ancestorFolderPaths,
  buildNestedFolderTree,
  computeTreeDropTarget,
  flattenVisibleFolderTree,
  isInvalidFolderDropTarget,
  normalizeVaultRelPath,
  parentFolderOf,
  type FolderOrderMap,
  type FolderTreeNode,
  type TreeDropTarget,
} from '@/utils/folderTree';
import {
  applyTreeDropOrder,
  clearNoteTreeOrder,
  loadNoteTreeOrder,
  NOTE_TREE_ORDER_CHANGED_EVENT,
  remapNoteTreeOrderOnMove,
} from '@/utils/noteTreeOrder';
import { METRODECK_ENTRY_MIME } from '@/utils/canvasDrop';
import { exportBoardJsonToPdf, exportBoardJsonToPng } from '@/utils/canvasPdfExport';
import { buildCanvasViewportKey, remapSavedCanvasViewport } from '@/utils/canvasViewport';
import { exportMarkdownToPdf } from '@/utils/markdownPdfExport';
import { pickActiveNotePath } from '@/utils/noteSelection';

const app = useAppStore();
const settings = useSettingsStore();
const collab = useCollabStore();
const router = useRouter();

interface DispatchedSpec {
  id: string;
  notePath: string;
  excerpt: string;
  extraNote?: string;
  sectionHeading: string | null;
  targetType: 'existing' | 'spawn';
  agentName: string;
  agentEntityId?: string;
  sessionDeleted?: boolean;
  runtime: string;
  createdAt: string;
  // Connected Scratchpad Bubble & Live Chewing Feedback
  startBlockIdx?: number;
  endBlockIdx?: number;
  anchorLines?: string[];
  anchorOrphaned?: boolean;
  status?: 'chewing' | 'needs_input' | 'replied' | 'error' | 'deleted';
  liveActivity?: string;
  pendingPromptText?: string;
  responseText?: string;
  actionSummary?: string;
  completedAt?: string;
  resolved?: boolean;
  expanded?: boolean;
  baselineAssistantCount?: number;
  baselineAssistantId?: string | null;
  baselineAssistantLen?: number;
}

interface TreeRow {
  entry: NoteTreeEntry;
  depth: number;
  parentFolder: string;
}

const DISPATCHES_KEY = 'ae_sdd_notepad_dispatches_v2';
const LOCAL_VAULT_FALLBACK_KEY = 'ae_sdd_notepad_offline_vault_v1';

const SDD_TEMPLATE = `# Feature Spec

## Goal
Describe what we are building and why it matters.

## Requirements
- [ ] Core behavior & happy path
- [ ] Edge cases and error handling
- [ ] Tests covering the new behavior

## Notes
> Highlight any text and press ⌘↵ to send it straight to an agent.
`;

// ---- Disk-Backed Notes Vault State ----
const vaultRootDir = ref<string>('');
const entries = ref<NoteTreeEntry[]>([]);
const activeNotePath = ref<string>('Scratchpad.md');
const activeContentLoadedKey = ref<string>('');
const activeAbsPath = ref<string>('');
const activeContent = ref<string>('');
const activeUpdatedAt = ref<string | null>(null);
const selectedFolder = ref<string>('');
const collapsedFolders = ref<Set<string>>(new Set());

const showTreeSidebar = ref(typeof window === 'undefined' ? true : window.innerWidth > 959);
const rightRailTab = ref<'none' | 'runs' | 'history'>('none');
const rawSourceMode = ref(false); // Default false = Obsidian Live Preview!
const saveState = ref<'saved' | 'saving' | 'offline'>('saved');
const copiedVaultPath = ref(false);

// Version History & Session Diff State
const versionCount = ref(0);
const activeNoteBaseContent = ref('');
let pendingSavePayload: { path: string; pid: string | null; content: string } | null = null;
const PROJECTS_TREE_CACHE_PATH = '__notes_tree__.json';

function isProjectsOfflineNow(): boolean {
  if (app.isClientCloudNotesActive) {
    // Client-owned notes vault lives locally and syncs directly with the active cloud provider
    // — do NOT treat a disconnected/reconnecting daemon as offline for notes!
    return settings.simulatedOffline;
  }
  return (
    settings.simulatedOffline ||
    (typeof navigator !== 'undefined' && navigator.onLine === false) ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting'
  );
}

function isProjectsNetworkError(err: unknown): boolean {
  if (err instanceof ApiHttpError) return false;
  if (isProjectsOfflineNow()) return true;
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

function noteKindForPath(path: string): 'note' | 'board' | 'deck' {
  if (isBoardPath(path)) return 'board';
  if (isDeckPath(path)) return 'deck';
  return 'note';
}

function mergeProjectsConflict(
  path: string,
  base: string,
  ours: string,
  theirs: string
): { content: string; hadConflicts: boolean } {
  if (isBoardPath(path)) {
    const m = mergeCanvasBoardJson(base, ours, theirs);
    return { content: m.merged, hadConflicts: false };
  }
  if (isDeckPath(path)) {
    const m = mergePresentationDeckJson(base, ours, theirs);
    return { content: m.merged, hadConflicts: false };
  }
  const m = threeWayMergeText(base, ours, theirs);
  return { content: m.merged, hadConflicts: m.hasConflict };
}
const latestAuthorKind = ref<string | null>(null);
const latestAuthorLabel = ref<string | null>(null);
const historyItems = ref<NoteVersionItem[]>([]);
const loadingHistory = ref(false);
const expandedVersionId = ref<string | null>(null);
const undoing = ref(false);

async function fetchNoteHistory() {
  if (!activeNotePath.value) return;
  loadingHistory.value = true;
  try {
    const res = await app.notesHistory(activeNotePath.value, activeProjectId.value);
    historyItems.value = res.versions;
    versionCount.value = res.versions.length;
    if (res.versions[0]) {
      latestAuthorKind.value = res.versions[0].author_kind;
      latestAuthorLabel.value = res.versions[0].author_label;
      if (!expandedVersionId.value && res.versions[0].diff_lines.length > 0) {
        expandedVersionId.value = res.versions[0].version_id;
      }
    }
  } catch {
    // offline
  } finally {
    loadingHistory.value = false;
  }
}

function toggleRightRail(tab: 'runs' | 'history') {
  if (rightRailTab.value === tab) {
    rightRailTab.value = 'none';
  } else {
    rightRailTab.value = tab;
    if (tab === 'history') {
      void fetchNoteHistory();
    }
  }
}

async function handleUndoNote() {
  if (undoing.value || !activeNotePath.value) return;
  await flushPendingSave();
  undoing.value = true;
  try {
    const prevLabel = latestAuthorLabel.value;
    const restored = await app.notesUndo(activeNotePath.value, activeProjectId.value);
    activeContent.value = restored.content;
    activeNoteBaseContent.value = restored.content;
    versionCount.value = restored.version_count ?? versionCount.value;
    void durableStorage.saveCachedNoteEntry({
      projectId: activeProjectId.value || 'global',
      relPath: activeNotePath.value,
      kind: noteKindForPath(activeNotePath.value),
      content: restored.content,
      versionCount: versionCount.value,
    });
    latestAuthorKind.value = restored.latest_author_kind ?? null;
    latestAuthorLabel.value = restored.latest_author_label ?? null;
    activeBlockIdx.value = null;
    app.addToast('info', 'Undid last change', prevLabel ? `Reverted edit by ${prevLabel}` : undefined);
    if (rightRailTab.value === 'history') void fetchNoteHistory();
  } catch (err) {
    app.addToast('warning', 'Nothing to undo', String(err));
  } finally {
    undoing.value = false;
  }
}

async function handleRestoreVersion(v: NoteVersionItem) {
  await flushPendingSave();
  undoing.value = true;
  try {
    const restored = await app.notesRestore(
      activeNotePath.value,
      v.version_id,
      activeProjectId.value
    );
    activeContent.value = restored.content;
    activeNoteBaseContent.value = restored.content;
    versionCount.value = restored.version_count ?? versionCount.value;
    void durableStorage.saveCachedNoteEntry({
      projectId: activeProjectId.value || 'global',
      relPath: activeNotePath.value,
      kind: noteKindForPath(activeNotePath.value),
      content: restored.content,
      versionCount: versionCount.value,
    });
    latestAuthorKind.value = restored.latest_author_kind ?? null;
    latestAuthorLabel.value = restored.latest_author_label ?? null;
    activeBlockIdx.value = null;
    app.addToast('success', 'Version restored', `Restored snapshot from ${v.author_label}`);
    void fetchNoteHistory();
  } catch (err) {
    app.addToast('danger', 'Restore failed', String(err));
  } finally {
    undoing.value = false;
  }
}

// Inline create folder / file / board / presentation state
const creatingKind = ref<'file' | 'board' | 'deck' | 'folder' | null>(null);
const creatingDeckMode = ref<PresentationMode>('slides');
const creatingName = ref('');
const createInputRef = ref<HTMLInputElement | null>(null);

const EMPTY_BOARD_JSON = JSON.stringify(
  {
    version: 1,
    viewport: { x: 0, y: 0, zoom: 1 },
    nodes: [],
    connectors: [],
    strokes: [],
  },
  null,
  2
);

function isBoardPath(path: string): boolean {
  return path.toLowerCase().endsWith('.board.json');
}

function isContextPath(path: string): boolean {
  return path.toLowerCase().endsWith('.context');
}

const isActiveBoard = computed(() => isBoardPath(activeNotePath.value));
const isActiveDeck = computed(() => isDeckPath(activeNotePath.value));
const activeBoardViewportKey = computed(() =>
  buildCanvasViewportKey(activeProjectId.value, activeNotePath.value)
);
const activeBoardModelValue = computed(() =>
  activeContentLoadedKey.value === activeBoardViewportKey.value ? activeContent.value : ''
);
const activeDeckModelValue = computed(() =>
  activeContentLoadedKey.value === activeBoardViewportKey.value ? activeContent.value : ''
);

// Shared Obsidian Live-Preview Editor ref (unified with SpecFlow)
const obsidianEditorRef = ref<InstanceType<typeof AeObsidianEditor> | null>(null);
const projectsCanvasBoardRef = ref<InstanceType<typeof AeCanvasBoard> | null>(null);
const projectsDeckRef = ref<InstanceType<typeof AePresentationDeck> | null>(null);
const activeBlockIdx = computed<number | null>({
  get: () => obsidianEditorRef.value?.getActiveBlockIdx() ?? null,
  set: (val) => {
    if (val === null) obsidianEditorRef.value?.blurBlock();
    else obsidianEditorRef.value?.focusBlock(val, 'end');
  },
});
const sourceEditorRef = ref<HTMLTextAreaElement | null>(null);
const pageRef = ref<HTMLElement | null>(null);
const stageRef = ref<HTMLElement | null>(null);
const docElRef = ref<HTMLElement | null>(null);
const marginColRef = ref<HTMLElement | null>(null);
const canvasWrapRef = ref<HTMLElement | null>(null);

function projectsBlockClass(_block: MarkdownBlock, idx: number): Record<string, boolean> {
  return {
    'live-block': true,
    'live-block--anchored': blockBubbleStatus(idx) !== null,
    'live-block--chewing': blockBubbleStatus(idx) === 'chewing',
    'live-block--replied': blockBubbleStatus(idx) === 'replied',
    'live-block--bubble-hover': isBlockHoveredByBubble(idx),
  };
}

function handleObsidianModelUpdate(nextVal: string) {
  activeContent.value = nextVal;
  scheduleSave(nextVal);
}

function handleObsidianSelectionShortcut(payload: {
  kind: 'quick-send' | 'quick-note' | 'dispatch';
  text: string;
  blockIdx: number;
  start: number;
  end: number;
}) {
  selectedText.value = payload.text;
  selectionOffset.value = charOffsetForBlock(payload.blockIdx) + payload.start;
  selectedBlockStart.value = payload.blockIdx;
  selectedBlockEnd.value = payload.blockIdx;
  if (payload.kind === 'quick-send') {
    void quickSendToDefaultSession(payload.text, '', selectionOffset.value);
  } else if (payload.kind === 'quick-note') {
    openQuickNote(payload.text);
  } else if (payload.kind === 'dispatch') {
    openDispatchModal();
  }
}

// Connected Line-to-Bubble Layout & Live Chewing State
const bubbleReplyDrafts = reactive<Record<string, string>>({});
const bubbleSendingReply = reactive<Record<string, boolean>>({});
const hoveredBubbleId = ref<string | null>(null);
const nowTickMs = ref(Date.now());

interface BubbleConnectorGeom {
  id: string;
  status: 'chewing' | 'needs_input' | 'replied' | 'error' | 'deleted';
  top: number;
  d: string;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

const bubbleTopById = ref<Record<string, number>>({});
const bubbleConnectors = ref<BubbleConnectorGeom[]>([]);
const stageSvgSize = reactive({ width: 0, height: 0 });
let stageResizeObserver: ResizeObserver | null = null;
let bubblePollTimer: ReturnType<typeof setInterval> | null = null;
let elapsedTickTimer: ReturnType<typeof setInterval> | null = null;

let lastLocalEditMs = 0;
let saveTimer: ReturnType<typeof setTimeout> | null = null;
let syncPollTimer: ReturnType<typeof setInterval> | null = null;

function loadDispatches(): DispatchedSpec[] {
  try {
    const raw = localStorage.getItem(DISPATCHES_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as DispatchedSpec[];
      if (Array.isArray(parsed)) return parsed;
    }
  } catch {
    // ignore
  }
  return [];
}

const dispatches = ref<DispatchedSpec[]>(loadDispatches());
watch(
  dispatches,
  (val) => {
    try {
      localStorage.setItem(DISPATCHES_KEY, JSON.stringify(val.slice(0, 60)));
    } catch {
      // ignore
    }
  },
  { deep: true }
);

const activeProjectId = computed(() => app.activeProject?.id ?? null);

// Offline fallback helpers
function readOfflineVault(): Record<string, string> {
  try {
    const raw = localStorage.getItem(LOCAL_VAULT_FALLBACK_KEY);
    if (raw) return JSON.parse(raw) as Record<string, string>;
  } catch {
    // ignore
  }
  return { 'Scratchpad.md': '' };
}

function writeOfflineVault(map: Record<string, string>) {
  try {
    localStorage.setItem(LOCAL_VAULT_FALLBACK_KEY, JSON.stringify(map));
  } catch {
    // ignore
  }
}

async function drainProjectsNoteOutbox() {
  if (isProjectsOfflineNow()) return;
  try {
    const list = await durableStorage.listNotesOutbox();
    for (const entry of list) {
      if (entry.kind !== 'note' && entry.kind !== 'board') continue;
      if (isProjectsOfflineNow()) break;
      try {
        try {
          const saved = await app.notesWriteFile(
            entry.relPath,
            entry.content,
            entry.projectId,
            entry.baseVersion ?? undefined
          );
          const ver = saved.version_count ?? (entry.baseVersion ?? 0) + 1;
          void durableStorage.saveCachedNoteEntry({
            projectId: entry.projectId || 'global',
            relPath: entry.relPath,
            kind: entry.kind,
            content: entry.content,
            versionCount: ver,
          });
          if (entry.projectId === activeProjectId.value && entry.relPath === activeNotePath.value) {
            versionCount.value = ver;
            activeNoteBaseContent.value = entry.content;
            saveState.value = 'saved';
          }
        } catch (err) {
          if (err instanceof ApiHttpError && err.status === 409) {
            const latestContent = String(err.payload?.current_content ?? '');
            const latestVersion = Number(err.payload?.current_version ?? 0);
            const merged = mergeProjectsConflict(
              entry.relPath,
              entry.baseContent ?? '',
              entry.content,
              latestContent
            );
            const retry = await app.notesWriteFile(
              entry.relPath,
              merged.content,
              entry.projectId,
              latestVersion
            );
            const ver = retry.version_count ?? latestVersion + 1;
            void durableStorage.saveCachedNoteEntry({
              projectId: entry.projectId || 'global',
              relPath: entry.relPath,
              kind: entry.kind,
              content: merged.content,
              versionCount: ver,
            });
            if (entry.projectId === activeProjectId.value && entry.relPath === activeNotePath.value) {
              activeContent.value = merged.content;
              activeNoteBaseContent.value = merged.content;
              versionCount.value = ver;
              saveState.value = 'saved';
            }
            app.addToast(
              merged.hadConflicts ? 'warning' : 'info',
              merged.hadConflicts ? 'Merged offline edit with conflict markers' : 'Merged concurrent offline edit',
              entry.relPath
            );
          } else {
            throw err;
          }
        }
        await durableStorage.removeNotesOutboxEntry(entry.id);
      } catch (err) {
        if (isProjectsNetworkError(err)) break;
        await durableStorage.removeNotesOutboxEntry(entry.id);
      }
    }
  } catch {
    // ignore
  }
}

let vaultRefreshSeq = 0;
let lastLoadedVaultProjectId: string | null | undefined = undefined;

function selectVaultTargetPath(
  files: readonly NoteTreeEntry[],
  pid: string | null,
  preferredPath?: string,
  treeLoadedFromServer = true
): string {
  const selectable = files.filter((f) => !isContextPath(f.rel_path));
  const pool = selectable.length > 0 ? selectable : files;
  const availablePaths = pool.map((f) => f.rel_path);
  if (preferredPath && files.some((f) => f.rel_path === preferredPath)) {
    return preferredPath;
  }
  const currentForProject =
    lastLoadedVaultProjectId === pid ? activeNotePath.value : '';
  const picked = pickActiveNotePath({
    currentPath: currentForProject,
    rememberedPath: settings.getRememberedProjectNote(pid),
    availablePaths,
    treeLoadedFromServer,
  });
  return picked ?? files[0]?.rel_path ?? 'Scratchpad.md';
}

async function refreshVault(preferredPath?: string) {
  const pid = activeProjectId.value;
  const seq = ++vaultRefreshSeq;
  try {
    if (!isProjectsOfflineNow()) {
      await drainProjectsNoteOutbox();
    }
    if (seq !== vaultRefreshSeq || activeProjectId.value !== pid) return;
    const tree = await app.notesList(pid);
    if (seq !== vaultRefreshSeq || activeProjectId.value !== pid) return;
    vaultRootDir.value = tree.root_dir;
    entries.value = tree.entries;
    void durableStorage.saveCachedNoteEntry({
      projectId: pid || 'global',
      relPath: PROJECTS_TREE_CACHE_PATH,
      kind: 'tree',
      content: JSON.stringify(tree.entries),
      versionCount: 0,
    });

    const files = tree.entries.filter((e) => e.kind === 'file');
    const target = selectVaultTargetPath(files, pid, preferredPath, true);
    lastLoadedVaultProjectId = pid;

    await openNote(target, true);
    if (seq !== vaultRefreshSeq || activeProjectId.value !== pid) return;
    saveState.value = 'saved';
  } catch {
    if (seq !== vaultRefreshSeq || activeProjectId.value !== pid) return;
    // Offline fallback: prefer server+project-scoped IndexedDB cache before legacy localStorage
    const cachedTree = await durableStorage.loadCachedNoteEntry(pid, PROJECTS_TREE_CACHE_PATH);
    if (seq !== vaultRefreshSeq || activeProjectId.value !== pid) return;
    if (cachedTree?.content) {
      try {
        const parsed = JSON.parse(cachedTree.content) as NoteTreeEntry[];
        if (Array.isArray(parsed) && parsed.length > 0) {
          entries.value = parsed;
          const files = parsed.filter((e) => e.kind === 'file');
          const target = selectVaultTargetPath(files, pid, preferredPath, true);
          lastLoadedVaultProjectId = pid;
          await openNote(target, true);
          saveState.value = 'offline';
          return;
        }
      } catch {
        // fall through
      }
    }
    const offlineMap = readOfflineVault();
    vaultRootDir.value = '';
    entries.value = Object.keys(offlineMap).map((k) => ({
      name: k.split('/').pop() || k,
      rel_path: k,
      abs_path: k,
      kind: 'file',
      updated_at: null,
    }));
    const offlinePaths = Object.keys(offlineMap);
    const target =
      pickActiveNotePath({
        currentPath: lastLoadedVaultProjectId === pid ? activeNotePath.value : '',
        rememberedPath: settings.getRememberedProjectNote(pid),
        availablePaths: offlinePaths,
        treeLoadedFromServer: true,
      }) ?? 'Scratchpad.md';
    lastLoadedVaultProjectId = pid;
    activeNotePath.value = target;
    activeAbsPath.value = '';
    activeContent.value = offlineMap[target] ?? '';
    activeContentLoadedKey.value = buildCanvasViewportKey(pid, target);
    activeNoteBaseContent.value = activeContent.value;
    saveState.value = 'offline';
  }
}

async function openNote(relPath: string, silent = false) {
  if (activeNotePath.value && activeNotePath.value !== relPath && pendingSavePayload) {
    await flushPendingSave();
  }
  if (typeof window !== 'undefined' && window.innerWidth <= 959) {
    showTreeSidebar.value = false;
  }
  activeNotePath.value = relPath;
  const parts = relPath.split('/');
  selectedFolder.value = parts.length > 1 ? parts.slice(0, -1).join('/') : '';
  activeBlockIdx.value = null;
  selectedText.value = '';
  clearFloating();
  const pid = activeProjectId.value;
  settings.rememberProjectNote(pid, relPath);

  try {
    const file = await app.notesReadFile(relPath, pid);
    if (activeNotePath.value !== relPath || activeProjectId.value !== pid) return;
    activeContent.value = file.content;
    activeContentLoadedKey.value = buildCanvasViewportKey(pid, relPath);
    activeNoteBaseContent.value = file.content;
    activeAbsPath.value = file.abs_path;
    vaultRootDir.value = file.root_dir;
    activeUpdatedAt.value = file.updated_at ?? null;
    versionCount.value = file.version_count ?? 0;
    latestAuthorKind.value = file.latest_author_kind ?? null;
    latestAuthorLabel.value = file.latest_author_label ?? null;
    expandedVersionId.value = null;
    saveState.value = 'saved';
    void durableStorage.saveCachedNoteEntry({
      projectId: pid || 'global',
      relPath,
      kind: noteKindForPath(relPath),
      content: file.content,
      versionCount: file.version_count ?? 0,
    });
    if (rightRailTab.value === 'history') {
      void fetchNoteHistory();
    }
  } catch (err) {
    const cached = await durableStorage.loadCachedNoteEntry(pid, relPath);
    if (cached && activeNotePath.value === relPath) {
      activeContent.value = cached.content;
      activeContentLoadedKey.value = buildCanvasViewportKey(pid, relPath);
      activeNoteBaseContent.value = cached.content;
      versionCount.value = cached.versionCount ?? 0;
      saveState.value = 'offline';
      return;
    }
    const offlineMap = readOfflineVault();
    if (offlineMap[relPath] !== undefined) {
      activeContent.value = offlineMap[relPath];
      activeContentLoadedKey.value = buildCanvasViewportKey(pid, relPath);
      activeNoteBaseContent.value = activeContent.value;
      saveState.value = 'offline';
    } else if (!silent) {
      app.addToast('danger', 'Could not open note', String(err));
    }
  }
}

async function flushPendingSave() {
  if (saveTimer) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  const payload = pendingSavePayload;
  if (!payload) return;
  pendingSavePayload = null;
  const { path, pid, content } = payload;
  const baseVersion = activeNotePath.value === path ? versionCount.value : undefined;
  const baseContent = activeNotePath.value === path ? activeNoteBaseContent.value : '';
  const noteKind = noteKindForPath(path);
  void durableStorage.saveCachedNoteEntry({
    projectId: pid || 'global',
    relPath: path,
    kind: noteKind,
    content,
    versionCount: baseVersion ?? 0,
  });

  try {
    const saved = await app.notesWriteFile(path, content, pid, baseVersion);
    const nextVer = saved.version_count ?? versionCount.value;
    void durableStorage.saveCachedNoteEntry({
      projectId: pid || 'global',
      relPath: path,
      kind: noteKind,
      content,
      versionCount: nextVer,
    });
    if (activeNotePath.value === path && activeProjectId.value === pid) {
      activeAbsPath.value = saved.abs_path;
      vaultRootDir.value = saved.root_dir;
      activeUpdatedAt.value = saved.updated_at ?? null;
      versionCount.value = nextVer;
      activeNoteBaseContent.value = content;
      latestAuthorKind.value = saved.latest_author_kind ?? latestAuthorKind.value;
      latestAuthorLabel.value = saved.latest_author_label ?? latestAuthorLabel.value;
      if (!pendingSavePayload) {
        saveState.value = 'saved';
      }
      if (rightRailTab.value === 'history') {
        void fetchNoteHistory();
      }
    }
    if (settings.collabEnabled && settings.collabNoteLiveSync) {
      collab.publishNotePersisted({
        roomId: makeNoteRoomId(pid, path),
        projectId: pid || 'global',
        relPath: path,
        persistedVersion: nextVer,
      });
    }
  } catch (err) {
    if (err instanceof ApiHttpError && err.status === 409) {
      const latestContent = String(err.payload?.current_content ?? '');
      const latestVersion = Number(err.payload?.current_version ?? 0);
      const merged = mergeProjectsConflict(path, baseContent, content, latestContent);
      try {
        const retry = await app.notesWriteFile(path, merged.content, pid, latestVersion);
        const nextVer = retry.version_count ?? latestVersion + 1;
        void durableStorage.saveCachedNoteEntry({
          projectId: pid || 'global',
          relPath: path,
          kind: noteKind,
          content: merged.content,
          versionCount: nextVer,
        });
        if (activeNotePath.value === path && activeProjectId.value === pid) {
          if (activeContent.value === content) {
            activeContent.value = merged.content;
          }
          activeNoteBaseContent.value = merged.content;
          versionCount.value = nextVer;
          saveState.value = 'saved';
        }
        app.addToast(
          merged.hadConflicts ? 'warning' : 'info',
          merged.hadConflicts ? 'Merged edit with conflict markers' : 'Merged concurrent edit',
          path
        );
        return;
      } catch {
        // fall through to offline queue
      }
    }
    if (isProjectsNetworkError(err)) {
      await durableStorage.upsertNotesOutboxEntry({
        kind: noteKind,
        projectId: pid,
        relPath: path,
        content,
        baseContent,
        baseVersion,
        queuedAt: new Date().toISOString(),
        attempts: 0,
      });
    }
    const offlineMap = readOfflineVault();
    offlineMap[path] = content;
    writeOfflineVault(offlineMap);
    if (activeNotePath.value === path && activeProjectId.value === pid) {
      saveState.value = 'offline';
    }
  }
}

function scheduleSave(content: string) {
  lastLocalEditMs = Date.now();
  saveState.value = 'saving';
  const path = activeNotePath.value;
  const pid = activeProjectId.value;
  pendingSavePayload = { path, pid, content };

  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    void flushPendingSave();
  }, 260);
  scheduleCollabNotePublish(pid, path, content);
}

// --- Optional WebSocket Realtime Note Overlay (Presence, Live Buffer, Durable Save Handoff) ---
const activeCollabNoteRoom = ref<string | null>(null);
const isProjectsViewActive = ref(true);
let collabNoteRev = 0;
let collabNotePublishTimer: ReturnType<typeof setTimeout> | null = null;
let lastSyncedBoardJson: string | null = null;
let leaveCollabNoteRoom: (() => void) | null = null;
let unsubCollabNoteLive: (() => void) | null = null;
let unsubCollabNotePersisted: (() => void) | null = null;

const collabNotePeers = computed(() =>
  activeCollabNoteRoom.value ? collab.getOtherPeersInRoom(activeCollabNoteRoom.value) : []
);

const collabNotePresenceLabel = computed(() => {
  const peers = collabNotePeers.value;
  if (peers.length === 0) return '';
  const editingPeer = peers.find((p) => p.activity === 'editing');
  if (editingPeer) {
    return `${formatCollaboratorLabel(editingPeer.actor, collab.selfActor?.user_id)} editing`;
  }
  if (peers.length === 1) {
    return `${formatCollaboratorLabel(peers[0].actor, collab.selfActor?.user_id)} viewing`;
  }
  return `${peers.length} devices viewing`;
});

function detachCollabNoteRoom() {
  if (collabNotePublishTimer) {
    clearTimeout(collabNotePublishTimer);
    collabNotePublishTimer = null;
  }
  unsubCollabNoteLive?.();
  unsubCollabNoteLive = null;
  unsubCollabNotePersisted?.();
  unsubCollabNotePersisted = null;
  leaveCollabNoteRoom?.();
  leaveCollabNoteRoom = null;
  activeCollabNoteRoom.value = null;
}

function handleBoardCollabPresence(payload: {
  activity: string;
  cursorX?: number | null;
  cursorY?: number | null;
  selectedIds?: string[];
  activeTool?: string;
}) {
  const roomId = activeCollabNoteRoom.value;
  if (!roomId || !settings.collabEnabled) return;
  collab.publishPresence(roomId, payload.activity, null, null, {
    cursorX: payload.cursorX ?? null,
    cursorY: payload.cursorY ?? null,
    selectedIds: payload.selectedIds ?? [],
    activeTool: payload.activeTool ?? null,
  });
}

function attachCollabNoteRoom(pid: string | null | undefined, path: string | null | undefined) {
  detachCollabNoteRoom();
  if (!path || !isProjectsViewActive.value) return;
  const roomId = makeNoteRoomId(pid, path);
  activeCollabNoteRoom.value = roomId;
  lastSyncedBoardJson = isBoardPath(path) ? activeContent.value : null;
  leaveCollabNoteRoom = collab.joinRoom(roomId);
  unsubCollabNoteLive = collab.onNoteLiveUpdate(roomId, (incoming) => {
    if (activeNotePath.value !== path || (activeProjectId.value || 'global') !== (pid || 'global')) {
      return;
    }
    if (incoming.updated_by.client_id === settings.clientId) return;
    collabNoteRev = Math.max(collabNoteRev, incoming.revision);
    const relayUnverified = settings.collabEndpointMode === 'relay' && !collab.selfActor;
    if (relayUnverified) return;

    // FigJam-style 3-way per-object canvas merge: allows simultaneous editing across two PCs
    // or teammates without clobbering active drags, text edits, or independent viewports!
    if (isBoardPath(path) && typeof incoming.content === 'string') {
      const merged = mergeCollabCanvasBoardJson({
        baseJson: lastSyncedBoardJson,
        localJson: activeContent.value,
        remoteJson: incoming.content,
        preferLocalOnConflict: Boolean(pendingSavePayload) || saveState.value === 'saving',
        pretty: true,
      });
      lastSyncedBoardJson = incoming.content;
      if (merged && merged.changed) {
        activeContent.value = merged.mergedJson;
      }
      return;
    }

    const res = reconcileIncomingNote({
      localContent: activeContent.value,
      localDirty: Boolean(pendingSavePayload) || saveState.value === 'saving',
      lastLocalEditMs,
      nowMs: Date.now(),
      incoming,
      selfClientId: settings.clientId,
    });
    if (res.action === 'apply_live') {
      collabNoteRev = Math.max(collabNoteRev, res.revision);
      activeContent.value = res.content;
    }
  });
  unsubCollabNotePersisted = collab.onNotePersisted(roomId, (payload) => {
    if (
      payload.savedBy.client_id === settings.clientId ||
      activeNotePath.value !== path ||
      (activeProjectId.value || 'global') !== (pid || 'global')
    ) {
      return;
    }
    if (!pendingSavePayload && saveState.value !== 'saving') {
      if (app.isClientCloudNotesActive) {
        void app
          .checkCloudProviderForUpdates(true)
          .catch(() => false)
          .finally(() => {
            void pollExternalDiskEdits();
          });
      } else {
        void pollExternalDiskEdits();
      }
    }
  });
}

function scheduleCollabNotePublish(pid: string | null | undefined, path: string, content: string) {
  if (!settings.collabEnabled || !settings.collabNoteLiveSync) return;
  const roomId = activeCollabNoteRoom.value;
  if (!roomId || !path) return;
  if (collabNotePublishTimer) clearTimeout(collabNotePublishTimer);
  const debounceMs = isBoardPath(path) ? 75 : 150;
  collabNotePublishTimer = setTimeout(() => {
    collabNotePublishTimer = null;
    collabNoteRev += 1;
    if (isBoardPath(path)) {
      lastSyncedBoardJson = content;
    }
    collab.publishNoteLiveUpdate({
      roomId,
      projectId: pid || 'global',
      relPath: path,
      baseVersion: versionCount.value || null,
      content,
      revision: collabNoteRev,
      dirty: true,
    });
  }, debounceMs);
}

watch(
  [activeProjectId, activeNotePath, isProjectsViewActive],
  ([pid, path, active]) => {
    if (active && path) {
      attachCollabNoteRoom(pid, path);
    } else {
      detachCollabNoteRoom();
    }
  },
  { immediate: true }
);

// Poll disk gently so agent edits (e.g. `- [ ]` -> `- [x]`) tick live in the UI!
async function pollExternalDiskEdits() {
  if (typeof document !== 'undefined' && document.hidden) return;
  if (isProjectsOfflineNow()) return;
  if (Date.now() - lastLocalEditMs < 1800) return;
  if (!activeNotePath.value || saveState.value === 'saving' || saveState.value === 'offline' || pendingSavePayload) return;
  const path = activeNotePath.value;
  const pid = activeProjectId.value;
  try {
    const file = await app.notesReadFile(path, pid);
    if (
      activeNotePath.value === path &&
      activeProjectId.value === pid &&
      file.content !== activeContent.value &&
      Date.now() - lastLocalEditMs >= 1800 &&
      !pendingSavePayload
    ) {
      activeContent.value = file.content;
      activeNoteBaseContent.value = file.content;
      activeUpdatedAt.value = file.updated_at ?? null;
      versionCount.value = file.version_count ?? versionCount.value;
      latestAuthorKind.value = file.latest_author_kind ?? null;
      latestAuthorLabel.value = file.latest_author_label ?? null;
      void durableStorage.saveCachedNoteEntry({
        projectId: pid || 'global',
        relPath: path,
        kind: noteKindForPath(path),
        content: file.content,
        versionCount: file.version_count ?? 0,
      });
      if (file.latest_author_kind === 'session' && file.latest_author_label) {
        app.addToast(
          'info',
          `${file.latest_author_label} edited ${activeNoteTitle.value}`,
          'Open History to inspect the diff or Undo.'
        );
      }
      if (rightRailTab.value === 'history') {
        void fetchNoteHistory();
      }
    }
  } catch {
    // ignore transient offline errors
  }
}

const treeOrderMap = ref<FolderOrderMap>(loadNoteTreeOrder(activeProjectId.value));

function syncTreeOrderFromStorage() {
  treeOrderMap.value = loadNoteTreeOrder(activeProjectId.value);
}

watch(
  activeProjectId,
  (nextPid, prevPid) => {
    if (prevPid !== undefined && nextPid !== prevPid) {
      activeNotePath.value = '';
      activeContentLoadedKey.value = '';
      activeContent.value = '';
      entries.value = [];
    }
    syncTreeOrderFromStorage();
    void refreshVault();
  },
  { immediate: true }
);

// ---- Folder Tree Computation (Multi-Layered Hierarchical Sort + Custom Drag Order) ----
const nestedTreeRoots = computed<FolderTreeNode<NoteTreeEntry>[]>(() =>
  buildNestedFolderTree(entries.value, treeOrderMap.value)
);

const visibleTreeRows = computed<TreeRow[]>(() =>
  flattenVisibleFolderTree(nestedTreeRoots.value, (relPath) =>
    collapsedFolders.value.has(relPath)
  ).map((node) => ({
    entry: node.entry,
    depth: node.depth,
    parentFolder: node.parentFolder,
  }))
);

function toggleFolder(relPath: string) {
  const next = new Set(collapsedFolders.value);
  if (next.has(relPath)) next.delete(relPath);
  else next.add(relPath);
  collapsedFolders.value = next;
  selectedFolder.value = relPath;
}

function startCreate(kind: 'file' | 'board' | 'deck' | 'folder') {
  creatingKind.value = kind;
  if (kind === 'deck') creatingDeckMode.value = 'slides';
  creatingName.value = '';
  void nextTick(() => createInputRef.value?.focus());
}

async function submitCreate() {
  const raw = creatingName.value.trim();
  const kind = creatingKind.value;
  creatingKind.value = null;
  creatingName.value = '';
  if (!raw || !kind) return;

  const cleanRaw = raw.replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
  const prefix = selectedFolder.value ? `${selectedFolder.value}/` : '';
  const targetPath = `${prefix}${cleanRaw}`;

  const expandAncestorsOf = (relPath: string) => {
    const next = new Set(collapsedFolders.value);
    for (const anc of ancestorFolderPaths(relPath)) {
      next.delete(anc);
    }
    next.delete(relPath);
    collapsedFolders.value = next;
  };

  try {
    if (kind === 'folder') {
      const folder = await app.notesCreateFolder(targetPath, activeProjectId.value);
      selectedFolder.value = folder.rel_path;
      expandAncestorsOf(folder.rel_path);
      await refreshVault(activeNotePath.value);
    } else if (kind === 'board') {
      const base = targetPath.replace(/\.board\.json$/i, '').replace(/\.md$/i, '');
      const boardPath = `${base}.board.json`;
      await app.notesWriteFile(boardPath, EMPTY_BOARD_JSON, activeProjectId.value);
      expandAncestorsOf(boardPath);
      await refreshVault(boardPath);
    } else if (kind === 'deck') {
      const base = targetPath
        .replace(/\.deck\.json$/i, '')
        .replace(/\.board\.json$/i, '')
        .replace(/\.md$/i, '');
      const deckPath = `${base}.deck.json`;
      const deckTitle = base.split('/').pop() || 'Presentation';
      const initialDeckJson = serializePresentationDeck(
        createDefaultDeck({ title: deckTitle, mode: creatingDeckMode.value })
      );
      await app.notesWriteFile(deckPath, initialDeckJson, activeProjectId.value);
      expandAncestorsOf(deckPath);
      await refreshVault(deckPath);
    } else {
      const mdPath = targetPath.toLowerCase().endsWith('.md') ? targetPath : `${targetPath}.md`;
      await app.notesWriteFile(mdPath, '', activeProjectId.value);
      expandAncestorsOf(mdPath);
      await refreshVault(mdPath);
      void nextTick(() => focusBlock(0));
    }
  } catch (err) {
    app.addToast('danger', `Failed to create ${kind}`, String(err));
  }
}

const pendingDeleteEntry = ref<NoteTreeEntry | null>(null);
const deletingEntry = ref(false);
const deleteEntryError = ref('');

function requestDeleteEntry(entry: NoteTreeEntry) {
  deleteEntryError.value = '';
  pendingDeleteEntry.value = entry;
}

function cancelDeleteEntry() {
  if (deletingEntry.value) return;
  pendingDeleteEntry.value = null;
  deleteEntryError.value = '';
}

async function confirmDeleteEntry() {
  const entry = pendingDeleteEntry.value;
  if (!entry || deletingEntry.value) return;
  deletingEntry.value = true;
  deleteEntryError.value = '';
  try {
    await app.notesDeleteEntry(entry.rel_path, activeProjectId.value);
    pendingDeleteEntry.value = null;
    await refreshVault();
  } catch (err) {
    deleteEntryError.value = err instanceof Error ? err.message : String(err);
    app.addToast('danger', 'Delete failed', String(err));
  } finally {
    deletingEntry.value = false;
  }
}

function openNoteTreeContextMenu(ev: MouseEvent, entry: NoteTreeEntry) {
  const isFolder = entry.kind === 'folder';
  const items: ContextMenuItem[] = [];
  if (isFolder) {
    const collapsed = collapsedFolders.value.has(entry.rel_path);
    items.push(
      {
        id: 'toggle-folder',
        label: collapsed ? 'Expand Folder' : 'Collapse Folder',
        icon: 'folder',
        action: () => toggleFolder(entry.rel_path),
      },
      {
        id: 'new-note-here',
        label: 'New Note Here',
        icon: 'plus',
        separatorBefore: true,
        action: () => {
          selectedFolder.value = entry.rel_path;
          const next = new Set(collapsedFolders.value);
          next.delete(entry.rel_path);
          collapsedFolders.value = next;
          startCreate('file');
        },
      },
      {
        id: 'new-board-here',
        label: 'New Canvas Board Here',
        icon: 'plus',
        action: () => {
          selectedFolder.value = entry.rel_path;
          const next = new Set(collapsedFolders.value);
          next.delete(entry.rel_path);
          collapsedFolders.value = next;
          startCreate('board');
        },
      },
      {
        id: 'new-deck-here',
        label: 'New Presentation Here',
        icon: 'plus',
        action: () => {
          selectedFolder.value = entry.rel_path;
          const next = new Set(collapsedFolders.value);
          next.delete(entry.rel_path);
          collapsedFolders.value = next;
          startCreate('deck');
        },
      },
      {
        id: 'new-subfolder-here',
        label: 'New Subfolder Here',
        icon: 'folder',
        action: () => {
          selectedFolder.value = entry.rel_path;
          const next = new Set(collapsedFolders.value);
          next.delete(entry.rel_path);
          collapsedFolders.value = next;
          startCreate('folder');
        },
      }
    );
  } else {
    const isBoard = isBoardPath(entry.name);
    const isDeck = isDeckPath(entry.name);
    items.push({
      id: 'open-note',
      label: isBoard ? 'Open Canvas Board' : isDeck ? 'Open Presentation' : 'Open Note',
      icon: 'open',
      action: () => void openNote(entry.rel_path),
    });
    if (isDeck) {
      items.push({
        id: 'export-pptx',
        label: 'Export as PowerPoint (.pptx)',
        icon: 'external',
        action: () => void handleExportNoteTreeEntryDeck(entry, 'pptx'),
      });
    }
    items.push({
      id: 'export-pdf',
      label: 'Export as PDF',
      icon: 'external',
      action: () => void handleExportNoteTreeEntryPdf(entry),
    });
    if (isDeck) {
      items.push({
        id: 'export-html',
        label: 'Export Standalone HTML',
        icon: 'external',
        action: () => void handleExportNoteTreeEntryDeck(entry, 'html'),
      });
    }
    if (isBoard) {
      items.push({
        id: 'export-png',
        label: 'Export as PNG',
        icon: 'external',
        action: () => void handleExportNoteTreeEntryPng(entry),
      });
    }
  }

  items.push({
    id: 'copy-rel',
    label: 'Copy Relative Path',
    icon: 'copy',
    separatorBefore: true,
    action: () => void copyTextWithToast(entry.rel_path, 'Note Path', app.addToast),
  });
  if (entry.abs_path && entry.abs_path !== entry.rel_path) {
    items.push({
      id: 'copy-abs',
      label: 'Copy Full Path',
      icon: 'folder',
      action: () => void copyTextWithToast(entry.abs_path, 'Full Path', app.addToast),
    });
  }
  if (entries.value.length > 1) {
    items.push({
      id: 'delete-entry',
      label: isFolder
        ? 'Delete Folder'
        : isBoardPath(entry.name)
          ? 'Delete Board'
          : isDeckPath(entry.name)
            ? 'Delete Presentation'
            : 'Delete Note',
      icon: 'trash',
      danger: true,
      separatorBefore: true,
      action: () => requestDeleteEntry(entry),
    });
  }

  if (Object.keys(treeOrderMap.value).length > 0) {
    items.push({
      id: 'reset-tree-order',
      label: 'Reset to A–Z Order',
      icon: 'refresh',
      separatorBefore: true,
      action: () => {
        clearNoteTreeOrder(activeProjectId.value);
        treeOrderMap.value = {};
      },
    });
  }

  openContextMenu(ev, {
    title: entry.name.replace(/\.(md|board\.json|deck\.json)$/i, ''),
    subtitle: entry.rel_path,
    items,
  });
}

function openVaultBackgroundContextMenu(ev: MouseEvent) {
  const items: ContextMenuItem[] = [
    {
      id: 'vault-bg-new-note',
      label: 'New Note',
      icon: 'plus',
      action: () => {
        selectedFolder.value = '';
        startCreate('file');
      },
    },
    {
      id: 'vault-bg-new-board',
      label: 'New Canvas Board',
      icon: 'plus',
      action: () => {
        selectedFolder.value = '';
        startCreate('board');
      },
    },
    {
      id: 'vault-bg-new-deck',
      label: 'New Presentation',
      icon: 'plus',
      action: () => {
        selectedFolder.value = '';
        startCreate('deck');
      },
    },
    {
      id: 'vault-bg-new-folder',
      label: 'New Folder',
      icon: 'folder',
      action: () => {
        selectedFolder.value = '';
        startCreate('folder');
      },
    },
  ];
  if (Object.keys(treeOrderMap.value).length > 0) {
    items.push({
      id: 'vault-bg-reset-order',
      label: 'Reset to A–Z Order',
      icon: 'refresh',
      separatorBefore: true,
      action: () => {
        clearNoteTreeOrder(activeProjectId.value);
        treeOrderMap.value = {};
      },
    });
  }
  openContextMenu(ev, {
    title: 'Notes Vault',
    items,
  });
}

// ---- Vault Drag & Drop (Reorder & Move Files & Folders) ----
const draggingPath = ref<string | null>(null);
const draggingKind = ref<'file' | 'folder' | null>(null);
const dropTarget = ref<TreeDropTarget | null>(null);
let hoverExpandTimer: ReturnType<typeof setTimeout> | null = null;
let hoverExpandFolder: string | null = null;

function isInvalidDropTarget(fromPath: string, fromKind: 'file' | 'folder', targetFolder: string): boolean {
  return isInvalidFolderDropTarget(fromPath, fromKind, targetFolder);
}

function clearHoverExpand() {
  if (hoverExpandTimer) {
    clearTimeout(hoverExpandTimer);
    hoverExpandTimer = null;
  }
  hoverExpandFolder = null;
}

function scheduleHoverExpand(folderPath: string) {
  if (!collapsedFolders.value.has(folderPath)) {
    clearHoverExpand();
    return;
  }
  if (hoverExpandFolder === folderPath && hoverExpandTimer) return;
  clearHoverExpand();
  hoverExpandFolder = folderPath;
  hoverExpandTimer = setTimeout(() => {
    hoverExpandTimer = null;
    if (dropTarget.value?.position === 'inside' && dropTarget.value.targetPath === folderPath) {
      const next = new Set(collapsedFolders.value);
      next.delete(folderPath);
      collapsedFolders.value = next;
    }
    hoverExpandFolder = null;
  }, 550);
}

function getVaultSiblingNamesForFolder(folderPath: string): string[] {
  const norm = normalizeVaultRelPath(folderPath);
  if (!norm) return nestedTreeRoots.value.map((n) => n.entry.name);
  const findFolder = (nodes: FolderTreeNode<NoteTreeEntry>[]): FolderTreeNode<NoteTreeEntry> | null => {
    for (const n of nodes) {
      if (n.isFolder && normalizeVaultRelPath(n.entry.rel_path) === norm) return n;
      if (n.children.length > 0) {
        const hit = findFolder(n.children);
        if (hit) return hit;
      }
    }
    return null;
  };
  const found = findFolder(nestedTreeRoots.value);
  return found ? found.children.map((c) => c.entry.name) : [];
}

function resolveVaultRowDropTarget(row: TreeRow, e: DragEvent): TreeDropTarget | null {
  const src = draggingPath.value || e.dataTransfer?.getData('text/plain') || '';
  const kind = draggingKind.value ?? 'file';
  if (!src) return null;
  const el = e.currentTarget as HTMLElement | null;
  let yRatio = 0.5;
  if (el && e.clientY > 0) {
    const rect = el.getBoundingClientRect();
    if (rect.height > 0) {
      yRatio = (e.clientY - rect.top) / rect.height;
    }
  } else if (
    dropTarget.value &&
    dropTarget.value.targetPath === normalizeVaultRelPath(row.entry.rel_path)
  ) {
    return dropTarget.value;
  }
  return computeTreeDropTarget({
    sourcePath: src,
    sourceKind: kind,
    targetPath: row.entry.rel_path,
    targetKind: row.entry.kind === 'folder' ? 'folder' : 'file',
    targetParentFolder: row.parentFolder,
    yRatio,
  });
}

function handleTreeDragStart(entry: NoteTreeEntry, e: DragEvent) {
  draggingPath.value = entry.rel_path;
  draggingKind.value = entry.kind === 'folder' ? 'folder' : 'file';
  if (e.dataTransfer) {
    e.dataTransfer.effectAllowed = 'copyMove';
    e.dataTransfer.setData('text/plain', entry.rel_path);
    e.dataTransfer.setData(
      METRODECK_ENTRY_MIME,
      JSON.stringify({
        rel_path: entry.rel_path,
        name: entry.name,
        kind: entry.kind,
        isBoard: entry.rel_path.toLowerCase().endsWith('.board.json'),
        isDeck: entry.rel_path.toLowerCase().endsWith('.deck.json'),
      })
    );
  }
}

function handleTreeDragEnd() {
  draggingPath.value = null;
  draggingKind.value = null;
  dropTarget.value = null;
  clearHoverExpand();
}

function handleTreeDragLeave(e: DragEvent) {
  const container = e.currentTarget as HTMLElement | null;
  const related = e.relatedTarget as Node | null;
  if (container && related && container.contains(related)) return;
  dropTarget.value = null;
  clearHoverExpand();
}

function autoScrollVaultTree(container: HTMLElement | null, clientY: number) {
  if (!container || clientY <= 0) return;
  const rect = container.getBoundingClientRect();
  const edge = 36;
  if (clientY < rect.top + edge) {
    container.scrollTop -= Math.max(4, Math.round((rect.top + edge - clientY) * 0.45));
  } else if (clientY > rect.bottom - edge) {
    container.scrollTop += Math.max(4, Math.round((clientY - (rect.bottom - edge)) * 0.45));
  }
}

function handleTreeRowDragOver(row: TreeRow, e: DragEvent) {
  if (!draggingPath.value || !draggingKind.value) return;
  autoScrollVaultTree(
    (e.currentTarget as HTMLElement | null)?.closest('.vault-tree') as HTMLElement | null,
    e.clientY
  );
  const target = resolveVaultRowDropTarget(row, e);
  if (!target) {
    dropTarget.value = null;
    clearHoverExpand();
    return;
  }
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
  dropTarget.value = target;
  if (target.position === 'inside') {
    scheduleHoverExpand(target.targetPath);
  } else {
    clearHoverExpand();
  }
}

function handleTreeRootDragOver(e: DragEvent) {
  if (!draggingPath.value || !draggingKind.value) return;
  autoScrollVaultTree(
    (e.currentTarget as HTMLElement | null)?.closest('.vault-tree') as HTMLElement | null,
    e.clientY
  );
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
  dropTarget.value = { position: 'root-end', targetPath: '', destFolder: '' };
  clearHoverExpand();
}

async function commitVaultMove(
  fromPath: string,
  fromKind: 'file' | 'folder',
  targetFolder: string,
  placement?: { position: TreeDropTarget['position']; anchorName?: string | null; prevSiblings?: string[] }
) {
  handleTreeDragEnd();
  if (isInvalidDropTarget(fromPath, fromKind, targetFolder)) return;

  try {
    const moved = await app.notesMoveEntry(fromPath, targetFolder, activeProjectId.value);
    // Expand destination folder so user immediately sees moved item
    if (targetFolder) {
      const next = new Set(collapsedFolders.value);
      next.delete(targetFolder);
      for (const anc of ancestorFolderPaths(moved.rel_path)) {
        next.delete(anc);
      }
      collapsedFolders.value = next;
    }

    // Keep active note open at its new path if it (or its parent folder) moved
    remapSavedCanvasViewport(activeProjectId.value, fromPath, moved.rel_path, fromKind === 'folder');
    remapNoteTreeOrderOnMove(activeProjectId.value, fromPath, moved.rel_path, fromKind === 'folder');
    settings.remapRememberedProjectNote(activeProjectId.value, fromPath, moved.rel_path, fromKind === 'folder');
    if (placement) {
      const srcParent = parentFolderOf(fromPath);
      const srcName = normalizeVaultRelPath(fromPath).split('/').pop() || fromPath;
      const destSiblings = placement.prevSiblings ?? getVaultSiblingNamesForFolder(targetFolder);
      treeOrderMap.value = applyTreeDropOrder(activeProjectId.value, {
        currentSiblingNames: destSiblings,
        destFolder: targetFolder,
        movedName: moved.name,
        position: placement.position,
        anchorName: placement.anchorName ?? null,
        prevParentFolder: srcParent,
        prevName: srcName,
      });
    }

    let nextPreferred = activeNotePath.value;
    if (activeNotePath.value === fromPath) {
      nextPreferred = moved.rel_path;
    } else if (fromKind === 'folder' && activeNotePath.value.startsWith(`${fromPath}/`)) {
      nextPreferred = `${moved.rel_path}${activeNotePath.value.slice(fromPath.length)}`;
    }

    await refreshVault(nextPreferred);
    app.addToast(
      'success',
      `Moved ${moved.name}`,
      targetFolder ? `Into ${targetFolder}/` : 'Moved to vault root'
    );
  } catch (err) {
    app.addToast('danger', 'Move failed', String(err));
  }
}

function commitVaultDrop(fromPath: string, fromKind: 'file' | 'folder', target: TreeDropTarget) {
  const normSrc = normalizeVaultRelPath(fromPath);
  const srcParent = parentFolderOf(normSrc);
  const srcName = normSrc.split('/').pop() || normSrc;
  const destFolder = normalizeVaultRelPath(target.destFolder);
  const anchorName =
    target.position === 'before' || target.position === 'after'
      ? normalizeVaultRelPath(target.targetPath).split('/').pop() || null
      : null;
  const destSiblings = getVaultSiblingNamesForFolder(destFolder);

  if (srcParent === destFolder) {
    handleTreeDragEnd();
    treeOrderMap.value = applyTreeDropOrder(activeProjectId.value, {
      currentSiblingNames: destSiblings,
      destFolder,
      movedName: srcName,
      position: target.position,
      anchorName,
    });
    return;
  }

  void commitVaultMove(normSrc, fromKind, destFolder, {
    position: target.position,
    anchorName,
    prevSiblings: destSiblings,
  });
}

function handleTreeRowDrop(row: TreeRow, e: DragEvent) {
  e.preventDefault();
  e.stopPropagation();
  const fromPath = draggingPath.value || e.dataTransfer?.getData('text/plain') || '';
  const fromKind = draggingKind.value ?? 'file';
  const target = resolveVaultRowDropTarget(row, e);
  if (!fromPath || !target) {
    handleTreeDragEnd();
    return;
  }
  commitVaultDrop(fromPath, fromKind, target);
}

function handleTreeRootDrop(e: DragEvent) {
  e.preventDefault();
  const fromPath = draggingPath.value || e.dataTransfer?.getData('text/plain') || '';
  const fromKind = draggingKind.value ?? 'file';
  if (!fromPath) {
    handleTreeDragEnd();
    return;
  }
  commitVaultDrop(fromPath, fromKind, { position: 'root-end', targetPath: '', destFolder: '' });
}

// ---- Obsidian-Style Single-Page Live Preview Blocks ----
const blocks = computed<MarkdownBlock[]>(() => splitMarkdownBlocks(activeContent.value));

const activeNoteTitle = computed(() => {
  const base = activeNotePath.value.split('/').pop() || 'Scratchpad';
  return base.replace(/\.board\.json$/i, '').replace(/\.deck\.json$/i, '').replace(/\.md$/i, '');
});

const boardStats = computed(() => {
  if (!isActiveBoard.value) return { nodes: 0, connectors: 0, strokes: 0 };
  try {
    const parsed = JSON.parse(activeContent.value) as {
      nodes?: unknown[];
      connectors?: unknown[];
      strokes?: unknown[];
    };
    return {
      nodes: Array.isArray(parsed?.nodes) ? parsed.nodes.length : 0,
      connectors: Array.isArray(parsed?.connectors) ? parsed.connectors.length : 0,
      strokes: Array.isArray(parsed?.strokes) ? parsed.strokes.length : 0,
    };
  } catch {
    return { nodes: 0, connectors: 0, strokes: 0 };
  }
});

const wordCount = computed(() =>
  activeContent.value.trim().split(/\s+/).filter(Boolean).length
);

const checklistStats = computed(() => {
  const lines = activeContent.value.split('\n');
  let total = 0;
  let done = 0;
  for (const l of lines) {
    if (/^\s*[-*]\s+\[[ xX]\]/.test(l)) {
      total++;
      if (/^\s*[-*]\s+\[[xX]\]/.test(l)) done++;
    }
  }
  return { total, done };
});

// Track pointer down so simple clicks always open the line for editing,
// while intentional drag-selections (including dragging past a line's right/bottom edge)
// or double/triple-click selections are never cleared or hijacked into canvas-tail clicks.
let pointerDownInfo: { x: number; y: number; target: HTMLElement | null } | null = null;

function handlePageMouseDown(e: MouseEvent) {
  const target = e.target as HTMLElement | null;
  if (target?.closest('.ae-ed-canvas-card, .ae-ed-canvas-modal, .ae-mmd-card, .ae-mmd-modal, .cm-obs-table-card')) {
    pointerDownInfo = null;
    return;
  }
  pointerDownInfo = {
    x: e.clientX,
    y: e.clientY,
    target,
  };
}

function didPointerDrag(e: MouseEvent): boolean {
  if (!pointerDownInfo) return false;
  return Math.hypot(e.clientX - pointerDownInfo.x, e.clientY - pointerDownInfo.y) > 4;
}

function hasActiveTextareaSelection(): boolean {
  const active = document.activeElement;
  if (!(active instanceof HTMLTextAreaElement)) return false;
  const start = active.selectionStart ?? 0;
  const end = active.selectionEnd ?? 0;
  return end > start && active.value.slice(start, end).trim().length > 0;
}

function hasDomSelection(): boolean {
  const sel = window.getSelection();
  return Boolean(sel && !sel.isCollapsed && sel.toString().trim().length > 0);
}

function isIntentionalSelectionGesture(e: MouseEvent): boolean {
  if (didPointerDrag(e)) return true;
  if (e.detail >= 2 && (hasDomSelection() || hasActiveTextareaSelection())) return true;
  return false;
}

function focusBlock(blockIdx: number, cursorPos?: number | 'end') {
  obsidianEditorRef.value?.focusBlock(blockIdx, cursorPos ?? 'end');
}

function handleCanvasEmptyClick(e?: MouseEvent) {
  // Never disturb an active drag/selection gesture
  if (e && isIntentionalSelectionGesture(e)) return;
  if (pointerDownInfo?.target?.closest('.live-block, .ae-ed-block, .ae-ed-doc, .cm-editor, textarea')) return;
  if (hasActiveTextareaSelection() || hasDomSelection()) return;

  window.getSelection()?.removeAllRanges();
  selectedText.value = '';
  isAllDocSelected.value = false;
  clearFloating();
  // Clicking the empty side margins should simply unfocus the editor without
  // appending trailing newlines, moving the cursor to the end, or dropping scroll.
  obsidianEditorRef.value?.blurBlock();
}

function insertMarkdownHelper(kind: 'h2' | 'bold' | 'italic' | 'code' | 'task' | 'canvas' | 'mermaid') {
  if (rawSourceMode.value && sourceEditorRef.value) {
    const el = sourceEditorRef.value;
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    const val = activeContent.value;
    if (kind === 'canvas' || kind === 'mermaid') {
      const fence =
        kind === 'canvas'
          ? composeBlockMarkdown(
              { kind: 'canvas', indent: '', height: DEFAULT_INLINE_CANVAS_HEIGHT, inner: EMPTY_INLINE_CANVAS_JSON },
              EMPTY_INLINE_CANVAS_JSON
            )
          : `\`\`\`mermaid\n${DEFAULT_MERMAID_TEMPLATE}\n\`\`\``;
      const prefix = end > 0 && !val.slice(0, end).endsWith('\n') ? '\n\n' : end > 0 ? '\n' : '';
      const suffix = val.slice(end).startsWith('\n') ? '\n' : '\n\n';
      activeContent.value = `${val.slice(0, end)}${prefix}${fence}${suffix}${val.slice(end)}`;
      scheduleSave(activeContent.value);
      return;
    }
    if (kind === 'h2' || kind === 'task') {
      const prefix = kind === 'h2' ? '## ' : '- [ ] ';
      const lineStart = val.lastIndexOf('\n', start - 1) + 1;
      activeContent.value = val.slice(0, lineStart) + prefix + val.slice(lineStart);
      scheduleSave(activeContent.value);
      return;
    }
    const wrap = kind === 'bold' ? '**' : kind === 'italic' ? '*' : '`';
    const inner = val.slice(start, end) || kind;
    activeContent.value = val.slice(0, start) + wrap + inner + wrap + val.slice(end);
    scheduleSave(activeContent.value);
    return;
  }
  obsidianEditorRef.value?.insertMarkdownHelper(kind);
}

function charOffsetForBlock(blockIdx: number): number {
  let offset = 0;
  for (let i = 0; i < blockIdx && i < blocks.value.length; i++) {
    offset += blocks.value[i].text.length + 1;
  }
  return offset;
}

function insertTemplate() {
  activeContent.value = SDD_TEMPLATE;
  scheduleSave(activeContent.value);
  activeBlockIdx.value = null;
}

// ---- Selection Tracking (Active Block OR Multi-Block Obsidian Page Selection!) ----
const selectedText = ref('');
const selectionOffset = ref(0);
const selectedBlockStart = ref<number | null>(null);
const selectedBlockEnd = ref<number | null>(null);
const isAllDocSelected = ref(false);
const floatingPos = reactive<{ visible: boolean; x: number; y: number }>({
  visible: false,
  x: 0,
  y: 0,
});

function selectEntireDocument() {
  if (isActiveBoard.value || rawSourceMode.value) return;
  obsidianEditorRef.value?.selectAllDocument();
  const full = activeContent.value.trim();
  selectedText.value = full;
  selectionOffset.value = 0;
  selectedBlockStart.value = 0;
  selectedBlockEnd.value = Math.max(0, blocks.value.length - 1);
  if (full) {
    const liveEl = docElRef.value?.querySelector<HTMLElement>('.live-blocks');
    if (liveEl) {
      const rect = liveEl.getBoundingClientRect();
      positionFloatingNearPoint(rect.left + rect.width / 2, Math.max(rect.top, 90));
    }
  }
}

function clearFloating() {
  floatingPos.visible = false;
  quickNoteOpen.value = false;
  quickNoteText.value = '';
}

function positionFloatingNearPoint(clientX: number, clientY: number) {
  const host = canvasWrapRef.value;
  if (!host) return;
  const rect = host.getBoundingClientRect();
  const barWidth = quickNoteOpen.value ? 420 : 390;
  const rawX = clientX - rect.left - barWidth / 2;
  const clampedX = Math.max(12, Math.min(rect.width - barWidth - 12, rawX));
  const rawY = clientY - rect.top - 52;
  const clampedY = rawY < 10 ? clientY - rect.top + 18 : rawY;
  floatingPos.x = clampedX;
  floatingPos.y = clampedY;
  floatingPos.visible = true;
}

function findBlockIdxForNode(node: Node | null): number | null {
  let cur: Node | null = node;
  while (cur) {
    if (cur instanceof HTMLElement && cur.dataset.blockRowIdx !== undefined) {
      const parsed = Number(cur.dataset.blockRowIdx);
      if (Number.isFinite(parsed)) return parsed;
    }
    cur = cur.parentNode;
  }
  return null;
}

function extractExactBlockRangeFromDomRange(range: Range): { start: number; end: number } | null {
  const docEl = docElRef.value;
  if (!docEl) return null;

  const rowEls = Array.from(docEl.querySelectorAll<HTMLElement>('[data-block-row-idx]'));
  const hitIndices: number[] = [];

  for (const rowEl of rowEls) {
    const idx = Number(rowEl.dataset.blockRowIdx);
    if (!Number.isFinite(idx)) continue;
    try {
      if (!range.intersectsNode(rowEl)) continue;
      // Exclude trailing block when selection ends right at offset 0 of that block
      if (
        range.endOffset === 0 &&
        (range.endContainer === rowEl || rowEl.contains(range.endContainer))
      ) {
        // Check if range starts strictly before this rowEl
        const startIdx = findBlockIdxForNode(range.startContainer);
        if (startIdx !== null && startIdx < idx) {
          continue;
        }
      }
      hitIndices.push(idx);
    } catch {
      // ignore detached node checks
    }
  }

  if (hitIndices.length > 0) {
    return {
      start: Math.min(...hitIndices),
      end: Math.max(...hitIndices),
    };
  }

  const a = findBlockIdxForNode(range.startContainer);
  const b = findBlockIdxForNode(range.endContainer);
  if (a !== null && b !== null) {
    return { start: Math.min(a, b), end: Math.max(a, b) };
  }
  if (a !== null) return { start: a, end: a };
  if (b !== null) return { start: b, end: b };
  return null;
}

function handleTextareaSelect(el: HTMLTextAreaElement | null, baseOffset: number, e?: MouseEvent | KeyboardEvent) {
  if (!el) return;
  const start = el.selectionStart ?? 0;
  const end = el.selectionEnd ?? 0;
  const slice = el.value.slice(start, end).trim();
  if (!slice) {
    selectedText.value = '';
    selectedBlockStart.value = null;
    selectedBlockEnd.value = null;
    floatingPos.visible = false;
    return;
  }
  selectedText.value = slice;
  selectionOffset.value = baseOffset + start;

  if (el.classList.contains('block-input')) {
    const idxAttr = Number(el.dataset.blockIdx);
    if (Number.isFinite(idxAttr)) {
      selectedBlockStart.value = idxAttr;
      selectedBlockEnd.value = idxAttr;
    }
  } else {
    // Raw source mode: map selectionStart..selectionEnd directly to block indices
    let acc = 0;
    let sIdx: number | null = null;
    let eIdx: number | null = null;
    for (let i = 0; i < blocks.value.length; i++) {
      const len = blocks.value[i].text.length + 1;
      if (sIdx === null && start < acc + len) sIdx = i;
      if (sIdx !== null && end <= acc + len) {
        eIdx = i;
        break;
      }
      acc += len;
    }
    selectedBlockStart.value = sIdx;
    selectedBlockEnd.value = eIdx ?? sIdx;
  }

  const rect = el.getBoundingClientRect();
  const anchorX =
    e && 'clientX' in e && e.clientX > 0 ? e.clientX : rect.left + Math.min(rect.width / 2, 220);
  const anchorY = e && 'clientY' in e && e.clientY > 0 ? e.clientY : rect.top;
  positionFloatingNearPoint(anchorX, anchorY);
}

function syncSelectionFromDom(e?: MouseEvent) {
  if (isActiveBoard.value || showDispatchModal.value || quickNoteOpen.value) return;

  // 1. Check DOM multi-block / rendered-page selection first (works even if a textarea still holds focus!)
  const container = pageRef.value;
  const sel = window.getSelection();
  if (sel && !sel.isCollapsed && container) {
    const anchorEl =
      sel.anchorNode instanceof Element ? sel.anchorNode : sel.anchorNode?.parentElement;
    const focusEl =
      sel.focusNode instanceof Element ? sel.focusNode : sel.focusNode?.parentElement;
    if (
      anchorEl?.closest('.ae-ed-canvas-card, .ae-ed-canvas-modal, .ae-mmd-card, .ae-mmd-modal') ||
      focusEl?.closest('.ae-ed-canvas-card, .ae-ed-canvas-modal, .ae-mmd-card, .ae-mmd-modal')
    ) {
      return;
    }
    const inContainer =
      (sel.anchorNode && container.contains(sel.anchorNode)) ||
      (sel.focusNode && container.contains(sel.focusNode));
    if (inContainer) {
      const text = sel.toString().trim();
      if (text) {
        selectedText.value = text;

        // Read the EXACT DOM block indices directly from the selection range (never guess via indexOf!)
        let domRange: Range | null = null;
        try {
          domRange = sel.getRangeAt(0);
        } catch {
          domRange = null;
        }
        const exactBlocks = domRange ? extractExactBlockRangeFromDomRange(domRange) : null;
        if (exactBlocks) {
          selectedBlockStart.value = exactBlocks.start;
          selectedBlockEnd.value = exactBlocks.end;
          selectionOffset.value = charOffsetForBlock(exactBlocks.start);
        } else {
          selectedBlockStart.value = null;
          selectedBlockEnd.value = null;
          const idx = activeContent.value.indexOf(text.slice(0, 40));
          selectionOffset.value = idx >= 0 ? idx : 0;
        }

        let placed = false;
        if (domRange) {
          try {
            const rect = domRange.getBoundingClientRect();
            if (rect.width > 0 || rect.height > 0) {
              positionFloatingNearPoint(rect.left + rect.width / 2, rect.top);
              placed = true;
            } else {
              const rects = domRange.getClientRects();
              if (rects.length > 0) {
                const r = rects[0];
                positionFloatingNearPoint(r.left + r.width / 2, r.top);
                placed = true;
              }
            }
          } catch {
            // fall through to pointer/container placement
          }
        }
        if (!placed) {
          if (e && (e.clientX > 0 || e.clientY > 0)) {
            positionFloatingNearPoint(e.clientX, e.clientY);
          } else if (canvasWrapRef.value) {
            const cr = canvasWrapRef.value.getBoundingClientRect();
            positionFloatingNearPoint(cr.left + cr.width / 2, cr.top + 80);
          }
        }
        return;
      }
    }
  }

  // 2. Check active block or raw-source textarea selection
  const activeEl = document.activeElement;
  if (
    activeEl instanceof HTMLTextAreaElement &&
    (activeEl.classList.contains('block-input') || activeEl.classList.contains('raw-source-textarea')) &&
    (activeEl.selectionEnd ?? 0) > (activeEl.selectionStart ?? 0)
  ) {
    const idxAttr = Number(activeEl.dataset.blockIdx);
    const baseOffset =
      activeEl.classList.contains('block-input') && Number.isFinite(idxAttr)
        ? charOffsetForBlock(idxAttr)
        : 0;
    handleTextareaSelect(activeEl, baseOffset, e);
    return;
  }

  selectedText.value = '';
  selectedBlockStart.value = null;
  selectedBlockEnd.value = null;
  floatingPos.visible = false;
}

function handlePageMouseUp(e: MouseEvent) {
  const target = e.target as HTMLElement | null;
  if (target?.closest('.selection-bar, .ae-ed-canvas-card, .ae-ed-canvas-modal, .ae-mmd-card, .ae-mmd-modal, .cm-obs-table-card')) {
    return;
  }
  syncSelectionFromDom(e);
}

let selectionChangeRaf: number | null = null;
function handleDocumentSelectionChange() {
  if (isActiveBoard.value || showDispatchModal.value || quickNoteOpen.value) return;
  if (selectionChangeRaf !== null) cancelAnimationFrame(selectionChangeRaf);
  selectionChangeRaf = requestAnimationFrame(() => {
    selectionChangeRaf = null;
    syncSelectionFromDom();
  });
}

function handleWindowMouseUp(e: MouseEvent) {
  if (isActiveBoard.value || showDispatchModal.value || quickNoteOpen.value) return;
  const target = e.target as HTMLElement | null;
  if (target?.closest('.selection-bar, .ae-ed-canvas-card, .ae-ed-canvas-modal, .ae-mmd-card, .ae-mmd-modal, .cm-obs-table-card')) return;
  if (pointerDownInfo) {
    // Handles drag-selections that started in the page and released outside `.obsidian-page-scroll`
    syncSelectionFromDom(e);
  }
}

// ---- Closed-Loop SDD Agent Dispatch & Quick-Send (Space / Ctrl+Space) ----
const showDispatchModal = ref(false);
const dispatching = ref(false);
const quickNoteOpen = ref(false);
const quickNoteText = ref('');
const quickNoteInputRef = ref<HTMLInputElement | null>(null);
const quickSending = ref(false);
const showDefaultPicker = ref(false);
const spawningOrchestrator = ref(false);

const projectAgents = computed(() => {
  const pid = app.activeProject?.id;
  const pool = pid ? app.agents.filter((a) => a.project_id === pid) : app.agents;
  const list = pool.length > 0 ? [...pool] : [...app.agents];
  return list.sort((a, b) => {
    const aOrch = app.isOrchestratorRole(a.role);
    const bOrch = app.isOrchestratorRole(b.role);
    if (aOrch !== bOrch) return aOrch ? -1 : 1;
    return (a.name || a.entity_id).localeCompare(b.name || b.entity_id);
  });
});

const projectOrchestrator = computed(() =>
  app.getProjectOrchestrator(activeProjectId.value)
);

const defaultTargetSession = computed(() =>
  app.getDefaultSessionForProject(activeProjectId.value)
);

const defaultTargetLabel = computed(() => {
  const s = defaultTargetSession.value;
  if (!s) return 'Orchestrator';
  return s.name?.trim() || s.clawtree_session || s.entity_id;
});

function selectDefaultSession(entityId: string) {
  app.setDefaultSessionForProject(activeProjectId.value, entityId);
  showDefaultPicker.value = false;
  const target = app.agents.find((a) => a.entity_id === entityId);
  if (target) {
    app.addToast(
      'info',
      `Default quick-send: ${target.name || target.entity_id}`,
      'Ctrl+Space sends instantly · Space adds an extra note'
    );
  }
}

async function handleSpawnProjectOrchestrator() {
  const pid = activeProjectId.value;
  if (!pid || spawningOrchestrator.value) return;
  spawningOrchestrator.value = true;
  showDefaultPicker.value = false;
  try {
    await app.spawnProjectOrchestrator(pid);
  } catch (err) {
    app.addToast('danger', 'Failed to spawn Project Orchestrator', String(err));
  } finally {
    spawningOrchestrator.value = false;
  }
}

function openQuickNote(excerptOverride?: string) {
  if (excerptOverride !== undefined && excerptOverride.trim()) {
    selectedText.value = excerptOverride.trim();
  }
  if (!selectedText.value.trim()) return;
  quickNoteOpen.value = true;
  quickNoteText.value = '';
  if (!floatingPos.visible && canvasWrapRef.value) {
    const rect = canvasWrapRef.value.getBoundingClientRect();
    floatingPos.x = Math.max(12, Math.round(rect.width / 2 - 210));
    floatingPos.y = 18;
    floatingPos.visible = true;
  }
  void nextTick(() => quickNoteInputRef.value?.focus());
}

// ---- Connected Scratchpad Bubbles (Anchor Lines -> Live Chewing -> Guaranteed Reply) ----
function stripMdPrefixes(raw: string): string {
  return raw
    .replace(/^\s*(?:#{1,6}\s+|>\s?|[-*+]\s+\[[ xX]\]\s*|[-*+]\s+|\d+\.\s+)/, '')
    .replace(/[*_`~]/g, '')
    .trim();
}

function resolveBlockRangeForSelection(
  excerpt: string,
  offsetHint?: number
): { startBlockIdx: number; endBlockIdx: number; anchorLines: string[] } {
  const list = blocks.value;
  if (list.length === 0) return { startBlockIdx: 0, endBlockIdx: 0, anchorLines: [] };

  const captureAnchorLines = (s: number, e: number): string[] => {
    const out: string[] = [];
    for (let i = s; i <= e && i < list.length; i++) {
      const stripped = stripMdPrefixes(list[i].text);
      if (stripped) out.push(stripped);
    }
    if (out.length === 0) {
      const exLines = excerpt
        .split('\n')
        .map((l) => stripMdPrefixes(l))
        .filter(Boolean);
      return exLines.slice(0, 6);
    }
    return out.slice(0, 12);
  };

  // 0. Exact DOM block indices captured directly from the user's selection!
  if (selectedBlockStart.value !== null && selectedBlockEnd.value !== null) {
    const s = Math.max(0, Math.min(list.length - 1, selectedBlockStart.value));
    const e = Math.max(s, Math.min(list.length - 1, selectedBlockEnd.value));
    return { startBlockIdx: s, endBlockIdx: e, anchorLines: captureAnchorLines(s, e) };
  }

  // 1. Try matching by character offset hint
  if (typeof offsetHint === 'number' && offsetHint >= 0) {
    let acc = 0;
    let startIdx = -1;
    let endIdx = -1;
    const endOffset = offsetHint + Math.max(1, excerpt.length);
    for (let i = 0; i < list.length; i++) {
      const len = list[i].text.length + 1;
      if (startIdx === -1 && offsetHint < acc + len) {
        startIdx = i;
      }
      if (startIdx !== -1 && endOffset <= acc + len) {
        endIdx = i;
        break;
      }
      acc += len;
    }
    if (startIdx !== -1) {
      const clampedEnd = endIdx !== -1 ? endIdx : startIdx;
      const firstNonEmpty = excerpt
        .split('\n')
        .map((l) => stripMdPrefixes(l))
        .find(Boolean);
      if (
        !firstNonEmpty ||
        stripMdPrefixes(list[startIdx].text)
          .toLowerCase()
          .includes(firstNonEmpty.slice(0, 24).toLowerCase())
      ) {
        return {
          startBlockIdx: startIdx,
          endBlockIdx: clampedEnd,
          anchorLines: captureAnchorLines(startIdx, clampedEnd),
        };
      }
    }
  }

  // 2. Fallback: match first & last non-empty lines against blocks
  const exLines = excerpt
    .split('\n')
    .map((l) => stripMdPrefixes(l).toLowerCase())
    .filter(Boolean);
  if (exLines.length > 0) {
    const firstNeedle = exLines[0].slice(0, 32);
    const lastNeedle = exLines[exLines.length - 1].slice(0, 32);
    let startIdx = list.findIndex((b) =>
      stripMdPrefixes(b.text).toLowerCase().includes(firstNeedle)
    );
    if (startIdx === -1) {
      startIdx = list.findIndex((b) => b.text.toLowerCase().includes(firstNeedle));
    }
    if (startIdx !== -1) {
      let endIdx = startIdx;
      for (let j = startIdx; j < Math.min(list.length, startIdx + exLines.length + 4); j++) {
        if (stripMdPrefixes(list[j].text).toLowerCase().includes(lastNeedle)) {
          endIdx = j;
        }
      }
      return {
        startBlockIdx: startIdx,
        endBlockIdx: endIdx,
        anchorLines: captureAnchorLines(startIdx, endIdx),
      };
    }
  }

  const fallback = Math.max(0, Math.min(list.length - 1, activeBlockIdx.value ?? 0));
  return {
    startBlockIdx: fallback,
    endBlockIdx: fallback,
    anchorLines: captureAnchorLines(fallback, fallback),
  };
}

function lineMatchesAnchor(blockText: string, anchorNeedle: string): boolean {
  const b = stripMdPrefixes(blockText).toLowerCase();
  const a = stripMdPrefixes(anchorNeedle).toLowerCase();
  if (!b || !a) return false;
  if (b === a) return true;
  if (a.length >= 4 && b.includes(a)) return true;
  if (b.length >= 4 && a.includes(b)) return true;
  return false;
}

/**
 * Dynamically re-anchors every unresolved bubble on the current note whenever lines are
 * inserted, deleted, split, merged, or edited by the user or an agent!
 */
function reanchorNoteBubbles(nextBlocks: MarkdownBlock[], prevBlocks?: MarkdownBlock[]) {
  if (isActiveBoard.value) return;
  const noteBubbles = dispatches.value.filter(
    (d) => d.notePath === activeNotePath.value && !d.resolved
  );
  if (noteBubbles.length === 0) return;

  const lineDelta = prevBlocks ? nextBlocks.length - prevBlocks.length : 0;

  for (const b of noteBubbles) {
    const anchors =
      b.anchorLines && b.anchorLines.length > 0
        ? b.anchorLines
        : b.excerpt
            .split('\n')
            .map((l) => stripMdPrefixes(l))
            .filter(Boolean);
    if (anchors.length === 0) continue;

    const firstAnchor = anchors[0];
    const lastAnchor = anchors[anchors.length - 1];
    const prevStart = b.startBlockIdx ?? 0;
    const prevSpan = Math.max(0, (b.endBlockIdx ?? prevStart) - prevStart);

    // 1. Check if current index (or shifted index by lineDelta) still matches directly
    const stillAtPrev =
      !b.anchorOrphaned &&
      prevStart >= 0 &&
      prevStart < nextBlocks.length &&
      lineMatchesAnchor(nextBlocks[prevStart].text, firstAnchor);

    if (stillAtPrev) {
      let newEnd = Math.min(nextBlocks.length - 1, prevStart + prevSpan);
      if (anchors.length > 1 && !lineMatchesAnchor(nextBlocks[newEnd].text, lastAnchor)) {
        for (let j = prevStart; j < Math.min(nextBlocks.length, prevStart + anchors.length + 5); j++) {
          if (lineMatchesAnchor(nextBlocks[j].text, lastAnchor)) {
            newEnd = j;
            break;
          }
        }
      }
      b.endBlockIdx = newEnd;
      b.anchorOrphaned = false;
      continue;
    }

    // 2. Search for the closest block matching `firstAnchor` (handles insertions/deletions above!)
    const expectedIdx = Math.max(0, prevStart + lineDelta);
    let bestStart = -1;
    let bestScore = Infinity;

    for (let i = 0; i < nextBlocks.length; i++) {
      const stripped = stripMdPrefixes(nextBlocks[i].text).toLowerCase();
      const targetLow = firstAnchor.toLowerCase();
      const exact = stripped === targetLow;
      const fuzzy = !exact && lineMatchesAnchor(nextBlocks[i].text, firstAnchor);
      if (!exact && !fuzzy) continue;

      // Prefer exact matches and minimum distance from expected shifted index
      const dist = Math.abs(i - expectedIdx);
      const score = dist + (exact ? 0 : 1000);
      if (score < bestScore) {
        bestScore = score;
        bestStart = i;
      }
    }

    if (bestStart !== -1) {
      let bestEnd = Math.min(nextBlocks.length - 1, bestStart + prevSpan);
      if (anchors.length > 1) {
        for (let j = bestStart; j < Math.min(nextBlocks.length, bestStart + anchors.length + 6); j++) {
          if (lineMatchesAnchor(nextBlocks[j].text, lastAnchor)) {
            bestEnd = j;
            break;
          }
        }
      } else {
        bestEnd = bestStart;
      }
      b.startBlockIdx = bestStart;
      b.endBlockIdx = bestEnd;
      b.anchorOrphaned = false;
      continue;
    }

    // 3. In-place edit on the exact anchored line (user tweaked wording without deleting the line)
    if (
      lineDelta === 0 &&
      !b.anchorOrphaned &&
      activeBlockIdx.value !== null &&
      activeBlockIdx.value >= prevStart &&
      activeBlockIdx.value <= prevStart + prevSpan &&
      prevStart < nextBlocks.length &&
      nextBlocks[prevStart].text.trim().length > 0
    ) {
      const updated = stripMdPrefixes(nextBlocks[prevStart].text);
      if (updated) {
        b.anchorLines = [updated, ...anchors.slice(1)];
      }
      continue;
    }

    // 4. Anchored text was deleted from the document — mark orphaned so we never highlight wrong lines
    b.anchorOrphaned = true;
  }
}

async function snapshotTranscriptBaseline(agentEntityId?: string | null): Promise<{
  count: number;
  lastId: string | null;
  lastLen: number;
}> {
  if (!agentEntityId) return { count: 0, lastId: null, lastLen: 0 };
  try {
    const tr = await app.getAgentTranscript(agentEntityId, { limit: 25 });
    const assistants = (tr.messages ?? []).filter((m) => m.role === 'assistant');
    const last = assistants[assistants.length - 1];
    return {
      count: assistants.length,
      lastId: last?.id ?? null,
      lastLen: (last?.text ?? '').trim().length,
    };
  } catch {
    return { count: 0, lastId: null, lastLen: 0 };
  }
}

function inferActionSummary(
  toolNames: string[],
  replyText: string,
  agentRole?: string
): string {
  const joined = toolNames.join(' ').toLowerCase();
  if (joined.includes('notes_check') || joined.includes('notes.check')) return 'Updated checklist';
  if (joined.includes('notes_write') || joined.includes('notes.write')) return 'Edited note';
  if (joined.includes('send_message') || joined.includes('orchestrator.send')) {
    return 'Routed to session';
  }
  if (joined.includes('spawn_worker') || joined.includes('orchestrator.spawn')) {
    return 'Spawned worker';
  }
  if (joined.includes('edit') || joined.includes('write')) return 'Edited files';
  if (joined.includes('bash') || joined.includes('run_command')) return 'Ran command';
  const low = replyText.toLowerCase();
  if (app.isOrchestratorRole(agentRole) && (low.includes('sent') || low.includes('routed') || low.includes('fed'))) {
    return 'Orchestrated';
  }
  if (low.includes('- [x]') || low.includes('checked off') || low.includes('marked done')) {
    return 'Checked off';
  }
  return 'Replied';
}

const activeNoteBubbles = computed(() => {
  return dispatches.value
    .filter((d) => d.notePath === activeNotePath.value && !d.resolved)
    .slice(0, 12)
    .sort((a, b) => (a.startBlockIdx ?? 0) - (b.startBlockIdx ?? 0));
});

function blockBubbleStatus(idx: number): 'chewing' | 'needs_input' | 'replied' | 'error' | null {
  let found: 'chewing' | 'needs_input' | 'replied' | 'error' | null = null;
  for (const b of activeNoteBubbles.value) {
    if (b.anchorOrphaned) continue;
    const s = b.startBlockIdx ?? -1;
    const e = b.endBlockIdx ?? s;
    if (idx >= s && idx <= e) {
      if (isDispatchSessionDeleted(b)) {
        if (!found) found = 'replied';
        continue;
      }
      if (b.status === 'needs_input') return 'needs_input';
      if (b.status === 'chewing') return 'chewing';
      found = b.status === 'deleted' ? 'replied' : (b.status ?? 'replied');
    }
  }
  return found;
}

function isBlockHoveredByBubble(idx: number): boolean {
  if (!hoveredBubbleId.value) return false;
  const b = activeNoteBubbles.value.find((x) => x.id === hoveredBubbleId.value);
  if (!b || b.anchorOrphaned) return false;
  const s = b.startBlockIdx ?? -1;
  const e = b.endBlockIdx ?? s;
  return idx >= s && idx <= e;
}

function formatElapsed(iso: string): string {
  const sec = Math.max(0, Math.floor((nowTickMs.value - new Date(iso).getTime()) / 1000));
  if (sec < 60) return `${sec}s`;
  const m = Math.floor(sec / 60);
  return `${m}m ${sec % 60}s`;
}

function resolveBubble(d: DispatchedSpec) {
  d.resolved = true;
  void nextTick(recomputeBubbleLayout);
}

function openBubbleSession(d: DispatchedSpec) {
  if (isDispatchSessionDeleted(d)) {
    app.addToast('info', 'Session was deleted', 'Use Re-send to dispatch this note item to another session.');
    return;
  }
  const live = liveAgentForDispatch(d);
  const targetId = live?.entity_id || d.agentEntityId;
  void router.push(
    targetId
      ? { name: 'work', query: { session: targetId } }
      : { name: 'work' }
  );
}

function reDispatchBubble(d: DispatchedSpec) {
  dispatchForm.excerpt = d.excerpt;
  dispatchForm.sectionHeading = d.sectionHeading;
  dispatchForm.extraInstruction = d.extraNote ?? '';
  dispatchForm.includeContext = true;
  if (projectAgents.value.length > 0) {
    dispatchForm.targetMode = 'existing';
    dispatchForm.existingAgentId =
      defaultTargetSession.value?.entity_id ?? projectAgents.value[0].entity_id;
  } else {
    dispatchForm.targetMode = 'spawn';
    dispatchForm.agentName = slugifySelection(d.excerpt) || 'spec-task';
  }
  showDispatchModal.value = true;
}

function openHistorySession(sessionId?: string | null) {
  if (!sessionId) return;
  if (isSessionIdDeleted(sessionId)) {
    app.addToast('info', 'Session was deleted', `Session ${sessionId} is no longer active.`);
    return;
  }
  void router.push({ name: 'work', query: { session: sessionId } });
}

function insertBubbleReplyIntoNote(d: DispatchedSpec) {
  const reply = (d.responseText ?? '').trim();
  if (!reply || isActiveBoard.value) return;
  const singleLine = reply
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean)
    .slice(0, 3)
    .join(' ');
  const quoteLine = `> **${d.agentName}**: ${singleLine}`;
  const parts = blocks.value.map((b) => b.text);
  const insertAt = Math.min(parts.length, (d.endBlockIdx ?? parts.length - 1) + 1);
  parts.splice(insertAt, 0, quoteLine);
  activeContent.value = parts.join('\n');
  scheduleSave(activeContent.value);
  app.addToast('success', 'Inserted comment into note');
}

async function sendBubbleFollowUp(d: DispatchedSpec) {
  const text = (bubbleReplyDrafts[d.id] ?? '').trim();
  if (!text || bubbleSendingReply[d.id]) return;
  if (isDispatchSessionDeleted(d)) {
    app.addToast('warning', 'Session deleted', 'This session was deleted. Click Re-send to pick another session.');
    return;
  }
  const live = liveAgentForDispatch(d);
  const targetId = live?.entity_id;
  if (!targetId) {
    d.sessionDeleted = true;
    app.addToast('warning', 'Session deleted', 'This session is no longer active.');
    return;
  }

  bubbleSendingReply[d.id] = true;
  try {
    const baseline = await snapshotTranscriptBaseline(targetId);
    d.baselineAssistantCount = baseline.count;
    d.baselineAssistantId = baseline.lastId;
    d.baselineAssistantLen = baseline.lastLen;
    d.status = 'chewing';
    d.liveActivity = 'Chewing on follow-up…';
    d.createdAt = new Date().toISOString();
    d.extraNote = text;
    bubbleReplyDrafts[d.id] = '';

    dispatchForm.excerpt = d.excerpt;
    dispatchForm.sectionHeading = d.sectionHeading;
    dispatchForm.extraInstruction = `Follow-up from scratchpad bubble: ${text}`;
    dispatchForm.includeContext = true;

    const isOrch = app.isOrchestratorRole(live?.role);
    const prompt = buildSddPrompt(d.agentName, true, isOrch);
    await app.promptAgent(targetId, {
      prompt,
      source: 'spec-bubble-reply',
    });
    void nextTick(recomputeBubbleLayout);
  } catch (err) {
    d.status = 'error';
    d.responseText = `Follow-up failed: ${String(err)}`;
  } finally {
    bubbleSendingReply[d.id] = false;
  }
}

function extractPendingPermissionPrompt(paneText: string): string | null {
  const lines = paneText
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean);
  if (lines.length === 0) return null;
  const tail = lines.slice(-14);
  const joined = tail.join('\n').toLowerCase();
  const isPrompt =
    joined.includes('do you want to') ||
    joined.includes('allow once') ||
    joined.includes('allow for this session') ||
    joined.includes('allow always') ||
    joined.includes('[y/n]') ||
    joined.includes('(y/n)') ||
    (joined.includes('1. yes') && joined.includes('2.'));
  if (!isPrompt) return null;
  const promptLine =
    tail.find((l) => {
      const low = l.toLowerCase();
      return (
        low.includes('do you want to') ||
        low.includes('allow ') ||
        low.includes('permission') ||
        low.includes('?')
      );
    }) ?? tail[Math.max(0, tail.length - 3)];
  return promptLine.slice(0, 140);
}

async function respondBubblePermission(d: DispatchedSpec, choice: 'allow' | 'always' | 'deny') {
  if (isDispatchSessionDeleted(d)) return;
  const live = liveAgentForDispatch(d);
  const targetId = live?.entity_id;
  if (!targetId) return;
  const keys = choice === 'allow' ? '1' : choice === 'always' ? '2' : '3';
  try {
    await app.sendAgentTmux(targetId, keys, true);
    d.pendingPromptText = undefined;
    d.status = 'chewing';
    d.liveActivity =
      choice === 'deny' ? 'Denied — waiting for response…' : 'Approved — continuing…';
    void nextTick(recomputeBubbleLayout);
  } catch (err) {
    app.addToast('danger', 'Failed to send approval', String(err));
  }
}

async function pollActiveBubbles() {
  const chewingList = dispatches.value.filter(
    (d) => d.status === 'chewing' || d.status === 'needs_input'
  );
  if (chewingList.length === 0) return;

  for (const d of chewingList) {
    if (isDispatchSessionDeleted(d)) {
      d.sessionDeleted = true;
      d.status = 'deleted';
      d.liveActivity = undefined;
      d.pendingPromptText = undefined;
      void nextTick(recomputeBubbleLayout);
      continue;
    }
    const live = liveAgentForDispatch(d);
    if (live && !d.agentEntityId) {
      d.agentEntityId = live.entity_id;
    }
    const targetId = live?.entity_id;
    if (!targetId) continue;

    try {
      // Check live tmux pane for any interactive permission prompt so the operator can approve in 1 click!
      try {
        const cap = await app.captureAgentTmux(targetId);
        const paneText = cap.content ?? cap.output ?? cap.text ?? '';
        const pending = extractPendingPermissionPrompt(paneText);
        if (pending) {
          d.status = 'needs_input';
          d.pendingPromptText = pending;
          d.liveActivity = 'Waiting for permission approval';
          void nextTick(recomputeBubbleLayout);
          continue;
        } else if (d.status === 'needs_input') {
          d.status = 'chewing';
          d.pendingPromptText = undefined;
        }
      } catch {
        // ignore if tmux pane isn't available
      }

      const tr = await app.getAgentTranscript(targetId, { limit: 25 });
      const assistants = (tr.messages ?? []).filter((m) => m.role === 'assistant');
      const baseCount = d.baselineAssistantCount ?? 0;
      const baseId = d.baselineAssistantId ?? null;
      const baseLen = d.baselineAssistantLen ?? 0;

      // Gather newly arrived assistant messages since dispatch
      let newMsgs =
        assistants.length > baseCount
          ? assistants.slice(baseCount)
          : [];
      if (newMsgs.length === 0 && assistants.length > 0) {
        const last = assistants[assistants.length - 1];
        if (last.id !== baseId || (last.text ?? '').trim().length > baseLen + 8) {
          newMsgs = [last];
        }
      }

      const toolNames: string[] = [];
      for (const m of newMsgs) {
        for (const tc of m.tool_calls ?? []) {
          toolNames.push(tc.name);
        }
      }

      const latestNew = newMsgs[newMsgs.length - 1];
      const latestText = newMsgs
        .map((m) => (m.text ?? '').trim())
        .filter(Boolean)
        .join('\n\n')
        .trim();

      const agentStillWorking = live?.status === 'working';
      const ageSec = (Date.now() - new Date(d.createdAt).getTime()) / 1000;

      if (latestNew && latestText && (!agentStillWorking || ageSec >= 6)) {
        d.responseText = latestText;
        d.actionSummary = inferActionSummary(toolNames, latestText, live?.role);
        d.liveActivity = undefined;
        d.status = 'replied';
        d.completedAt = new Date().toISOString();
        void pollExternalDiskEdits();
        void nextTick(recomputeBubbleLayout);
        continue;
      }

      // Live chewing status while still working
      if (toolNames.length > 0) {
        const lastTool = toolNames[toolNames.length - 1];
        d.liveActivity = `Running ${lastTool}…`;
      } else if (latestNew?.thinking) {
        const snippet = latestNew.thinking.trim().split('\n')[0].slice(0, 44);
        d.liveActivity = snippet ? `${snippet}…` : 'Thinking…';
      } else if (app.isOrchestratorRole(live?.role)) {
        d.liveActivity = 'Orchestrating & routing…';
      } else {
        d.liveActivity = 'Chewing on selection…';
      }

      // If agent finished its turn (idle / needs_input) without verbose text but ran tools or edited disk
      if (!agentStillWorking && ageSec >= 5) {
        if (latestText) {
          d.responseText = latestText;
          d.actionSummary = inferActionSummary(toolNames, latestText, live?.role);
          d.status = 'replied';
          d.completedAt = new Date().toISOString();
          void pollExternalDiskEdits();
          void nextTick(recomputeBubbleLayout);
        } else if (toolNames.length > 0) {
          d.responseText = `Completed via ${toolNames.join(', ')}.`;
          d.actionSummary = inferActionSummary(toolNames, '', live?.role);
          d.status = 'replied';
          d.completedAt = new Date().toISOString();
          void pollExternalDiskEdits();
          void nextTick(recomputeBubbleLayout);
        }
      }
    } catch {
      // ignore transient poll failures
    }
  }
}

function recomputeBubbleLayout() {
  const stage = stageRef.value;
  const docEl = docElRef.value;
  const marginEl = marginColRef.value;
  if (!stage || !docEl || !marginEl || activeNoteBubbles.value.length === 0) {
    bubbleConnectors.value = [];
    return;
  }

  const stageRect = stage.getBoundingClientRect();
  const docRect = docEl.getBoundingClientRect();
  const marginRect = marginEl.getBoundingClientRect();

  // If margin column wrapped below document (narrow viewport), skip horizontal connectors
  const sideBySide = marginRect.left >= docRect.right - 8;
  stageSvgSize.width = Math.max(stage.scrollWidth, Math.ceil(stageRect.width));
  stageSvgSize.height = Math.max(stage.scrollHeight, Math.ceil(stageRect.height));

  if (!sideBySide) {
    bubbleTopById.value = {};
    bubbleConnectors.value = [];
    return;
  }

  const nextTops: Record<string, number> = {};
  const nextConns: BubbleConnectorGeom[] = [];
  let cursorBottom = 16;

  for (const b of activeNoteBubbles.value) {
    const startIdx = b.startBlockIdx ?? 0;
    const endIdx = b.endBlockIdx ?? startIdx;
    const startEl = docEl.querySelector<HTMLElement>(`[data-block-row-idx="${startIdx}"]`);
    const endEl = docEl.querySelector<HTMLElement>(`[data-block-row-idx="${endIdx}"]`) ?? startEl;

    let anchorY = cursorBottom + 24;
    if (startEl && endEl) {
      const sRect = startEl.getBoundingClientRect();
      const eRect = endEl.getBoundingClientRect();
      const topRel = sRect.top - stageRect.top;
      const botRel = eRect.bottom - stageRect.top;
      anchorY = (topRel + botRel) / 2;
    }

    const bubbleEl = marginEl.querySelector<HTMLElement>(`[data-bubble-id="${b.id}"]`);
    const bubbleH = bubbleEl ? bubbleEl.offsetHeight : 104;

    if (b.anchorOrphaned) {
      const top = Math.max(12, cursorBottom + 12);
      nextTops[b.id] = Math.round(top);
      cursorBottom = top + bubbleH;
      continue;
    }

    const top = Math.max(12, Math.max(anchorY - 28, cursorBottom + 12));
    nextTops[b.id] = Math.round(top);
    cursorBottom = top + bubbleH;

    const x1 = docRect.right - stageRect.left + 2;
    const y1 = anchorY;
    const x2 = marginRect.left - stageRect.left - 2;
    const y2 = top + 24;
    const dx = Math.max(24, (x2 - x1) * 0.55);
    const d = `M ${x1.toFixed(1)} ${y1.toFixed(1)} C ${(x1 + dx).toFixed(1)} ${y1.toFixed(1)}, ${(x2 - dx).toFixed(1)} ${y2.toFixed(1)}, ${x2.toFixed(1)} ${y2.toFixed(1)}`;

    nextConns.push({
      id: b.id,
      status: b.status ?? 'replied',
      top,
      d,
      x1,
      y1,
      x2,
      y2,
    });
  }

  bubbleTopById.value = nextTops;
  bubbleConnectors.value = nextConns;
  stageSvgSize.height = Math.max(stageSvgSize.height, Math.ceil(cursorBottom + 48));
}

watch(
  blocks,
  (nextBlocks, prevBlocks) => {
    reanchorNoteBubbles(nextBlocks, prevBlocks);
    void nextTick(() => {
      recomputeBubbleLayout();
      requestAnimationFrame(recomputeBubbleLayout);
    });
  }
);

watch(
  [activeNoteBubbles, showTreeSidebar, rightRailTab, rawSourceMode],
  () => {
    void nextTick(() => {
      recomputeBubbleLayout();
      requestAnimationFrame(recomputeBubbleLayout);
    });
  },
  { deep: true }
);

async function quickSendToDefaultSession(
  excerptOverride?: string,
  extraNoteOverride?: string,
  offsetOverride?: number
) {
  const text = (excerptOverride ?? selectedText.value).trim();
  if (!text || quickSending.value) return;
  const extra = (extraNoteOverride ?? quickNoteText.value).trim();

  let target = defaultTargetSession.value;
  quickSending.value = true;
  try {
    // If no session exists yet in this project, automatically spin up the Project Orchestrator!
    if (!target && activeProjectId.value) {
      const { agent } = await app.spawnProjectOrchestrator(activeProjectId.value);
      target = agent;
    }
    if (!target) {
      quickSending.value = false;
      dispatchForm.extraInstruction = extra;
      openDispatchModal();
      return;
    }

    const effectiveOffset = offsetOverride ?? selectionOffset.value;
    const range = isActiveBoard.value
      ? { startBlockIdx: 0, endBlockIdx: 0, anchorLines: [] as string[] }
      : resolveBlockRangeForSelection(text, effectiveOffset);
    const heading = isActiveBoard.value
      ? activeNoteTitle.value
      : findNearestHeading(activeContent.value, effectiveOffset);
    const sessionName = target.name?.trim() || target.clawtree_session || target.entity_id;
    const sessionRuntime = formatKind(target.runtime);

    // Snapshot transcript baseline right before sending so we capture ONLY the new reply!
    const baseline = await snapshotTranscriptBaseline(target.entity_id);

    // Flush note save & freeze pre-session checkpoint for attribution + Undo
    try {
      const saved = await app.notesWriteFile(
        activeNotePath.value,
        activeContent.value,
        activeProjectId.value
      );
      activeAbsPath.value = saved.abs_path;
      vaultRootDir.value = saved.root_dir;
      const ck = await app.notesCheckpoint({
        project_id: activeProjectId.value,
        path: activeNotePath.value,
        session_name: sessionName,
        session_id: target.entity_id,
        runtime: sessionRuntime,
      });
      versionCount.value = ck.version_count ?? versionCount.value;
    } catch {
      // continue offline if needed
    }

    dispatchForm.excerpt = text;
    dispatchForm.sectionHeading = heading;
    dispatchForm.extraInstruction = extra;
    dispatchForm.includeContext = true;

    const prompt = buildSddPrompt(sessionName, true, app.isOrchestratorRole(target.role));
    await app.promptAgent(target.entity_id, {
      prompt,
      source: 'spec-quick-send',
    });

    dispatches.value.unshift({
      id: `disp_${Date.now().toString(36)}`,
      notePath: activeNotePath.value,
      excerpt: text,
      extraNote: extra || undefined,
      sectionHeading: heading,
      targetType: 'existing',
      agentName: sessionName,
      agentEntityId: target.entity_id,
      runtime: sessionRuntime,
      createdAt: new Date().toISOString(),
      startBlockIdx: range.startBlockIdx,
      endBlockIdx: range.endBlockIdx,
      anchorLines: range.anchorLines,
      anchorOrphaned: false,
      status: 'chewing',
      liveActivity: app.isOrchestratorRole(target.role)
        ? 'Orchestrating & routing…'
        : 'Chewing on selection…',
      baselineAssistantCount: baseline.count,
      baselineAssistantId: baseline.lastId,
      baselineAssistantLen: baseline.lastLen,
      resolved: false,
    });

    app.addToast(
      'success',
      `Sent to ${sessionName}`,
      extra ? `With note: "${extra.slice(0, 64)}"` : `Chewing on selection…`
    );

    window.getSelection()?.removeAllRanges();
    selectedText.value = '';
    selectedBlockStart.value = null;
    selectedBlockEnd.value = null;
    clearFloating();
    void nextTick(recomputeBubbleLayout);
  } catch (err) {
    app.addToast('danger', 'Quick send failed', String(err));
  } finally {
    quickSending.value = false;
  }
}

const RUNTIME_CHOICES: Array<{
  id: 'claude' | 'agy' | 'codex';
  label: string;
  provider: string;
}> = [
  { id: 'claude', label: 'Claude Code', provider: 'anthropic' },
  { id: 'agy', label: 'Gemini Antigravity', provider: 'gemini' },
  { id: 'codex', label: 'OpenAI Codex', provider: 'openai' },
];

const dispatchForm = reactive({
  excerpt: '',
  sectionHeading: null as string | null,
  includeContext: true,
  targetMode: 'spawn' as 'existing' | 'spawn',
  existingAgentId: '',
  runtime: 'claude' as 'claude' | 'agy' | 'codex',
  agentName: '',
  extraInstruction: '',
});

const noteDispatches = computed(() =>
  dispatches.value.filter((d) => d.notePath === activeNotePath.value)
);

function openDispatchModal(preferredRuntime?: 'claude' | 'agy' | 'codex') {
  const text = selectedText.value.trim();
  if (!text) return;

  dispatchForm.excerpt = text;
  dispatchForm.sectionHeading = findNearestHeading(activeContent.value, selectionOffset.value);
  dispatchForm.agentName = slugifySelection(text);
  dispatchForm.extraInstruction = '';

  if (preferredRuntime) {
    dispatchForm.targetMode = 'spawn';
    dispatchForm.runtime = preferredRuntime;
  } else if (defaultTargetSession.value) {
    dispatchForm.targetMode = 'existing';
    dispatchForm.existingAgentId = defaultTargetSession.value.entity_id;
  } else if (projectAgents.value.length > 0) {
    dispatchForm.targetMode = 'existing';
    dispatchForm.existingAgentId = projectAgents.value[0].entity_id;
  } else {
    dispatchForm.targetMode = 'spawn';
    dispatchForm.runtime = 'claude';
  }

  clearFloating();
  showDispatchModal.value = true;
}

function handleBoardChange(nextJson: string) {
  activeContent.value = nextJson;
  scheduleSave(nextJson);
}

function handleBoardDispatchSelection(payload: {
  excerpt: string;
  preferredRuntime?: 'claude' | 'agy' | 'codex';
  mode?: 'modal' | 'quick-send' | 'quick-note';
}) {
  const text = payload.excerpt.trim();
  if (!text) return;

  selectedText.value = text;
  selectionOffset.value = 0;

  if (payload.mode === 'quick-send') {
    void quickSendToDefaultSession(text, '', 0);
    return;
  }
  if (payload.mode === 'quick-note') {
    openQuickNote(text);
    return;
  }

  dispatchForm.excerpt = text;
  dispatchForm.sectionHeading = activeNoteTitle.value;
  dispatchForm.agentName = slugifySelection(text);
  dispatchForm.extraInstruction = '';

  if (payload.preferredRuntime) {
    dispatchForm.targetMode = 'spawn';
    dispatchForm.runtime = payload.preferredRuntime;
  } else if (defaultTargetSession.value) {
    dispatchForm.targetMode = 'existing';
    dispatchForm.existingAgentId = defaultTargetSession.value.entity_id;
  } else if (projectAgents.value.length > 0) {
    dispatchForm.targetMode = 'existing';
    dispatchForm.existingAgentId = projectAgents.value[0].entity_id;
  } else {
    dispatchForm.targetMode = 'spawn';
    dispatchForm.runtime = 'claude';
  }

  clearFloating();
  showDispatchModal.value = true;
}

const selectedExistingAgent = computed(
  () => app.agents.find((a) => a.entity_id === dispatchForm.existingAgentId) ?? null
);

function buildSddPrompt(
  targetSessionName: string,
  isUpdatingExisting: boolean,
  isOrchestrator = false
): string {
  const lines: string[] = [];
  if (dispatchForm.includeContext) {
    lines.push(
      isOrchestrator
        ? '[Orchestrator Dispatch — MetroDeck Notes Vault]'
        : '[Spec Context — MetroDeck Notes Vault]'
    );
    lines.push(
      isUpdatingExisting
        ? `- Session action: Updating existing session "${targetSessionName}"`
        : `- Session action: Starting new session "${targetSessionName}"`
    );
    if (activeAbsPath.value) {
      lines.push(`- Note file on disk (directly readable & editable): ${activeAbsPath.value}`);
    }
    if (vaultRootDir.value) {
      lines.push(`- Notes vault folder (all project specs/subfolders): ${vaultRootDir.value}`);
    }
    lines.push(`- Note path: ${activeNotePath.value}`);
    if (dispatchForm.sectionHeading) {
      lines.push(`- Section: ${dispatchForm.sectionHeading}`);
    }
    const base =
      isAndroidNativeApp() && isLocalhostUrl(settings.serverUrl)
        ? ''
        : settings.serverUrl.replace(/\/+$/, '');
    const pid = activeProjectId.value ? ` (project_id="${activeProjectId.value}")` : '';
    lines.push(
      base
        ? `- MCP / Daemon Tools (pre-authorized, auto-versioned): notes_list, notes_read, notes_write, notes_check — or HTTP GET/PUT ${base}/api/v1/notes/file${pid}`
        : `- MCP / Daemon Tools (pre-authorized, auto-versioned): notes_list, notes_read, notes_write, notes_check${pid}`
    );

    if (isOrchestrator) {
      lines.push(
        'ORCHESTRATOR ROLE: Do NOT implement, research, or edit the note directly yourself unless explicitly told to. Instead: (1) call `list_sessions` (and `peek_session` if helpful) to inspect the active worker sessions in this project, (2) choose the right worker session(s) — or call `spawn_worker` if no suitable worker exists — and (3) call `send_message` to type a focused, self-contained prompt directly into the worker session(s), passing along the note disk path above so the worker can update/check off the note.'
      );
      lines.push(
        'IMPORTANT: After delegating via `send_message` / `spawn_worker`, reply concisely stating which worker session(s) you routed this to and what you asked them to do — your reply appears live in the scratchpad feedback bubble.'
      );
    } else {
      lines.push(
        'Read this file or sibling notes in the vault folder if you need broader context. Prefer calling `notes_check` / `notes_write` MCP tools (or editing the note file directly) to flip `- [ ]` to `- [x]` or update the note — all edits are versioned with session attribution.'
      );
      lines.push(
        'IMPORTANT: Always reply concisely with clear feedback explaining the action you took (e.g. checked off an item, edited code/notes, or your direct comment/answer on the selected lines) — your reply is displayed live in a connected feedback bubble on the operator’s scratchpad.'
      );
    }
  }
  if (dispatchForm.extraInstruction.trim()) {
    lines.push('', dispatchForm.extraInstruction.trim());
  }
  lines.push(
    '',
    isOrchestrator
      ? 'Route the following scratchpad item(s) to the proper worker session(s):'
      : 'Work on the following specification excerpt:',
    '',
    dispatchForm.excerpt.trim()
  );
  return lines.join('\n');
}

function providerForRuntime(rt: string): string {
  const r = rt.toLowerCase();
  if (r.includes('claude') || r.includes('anthropic')) return 'anthropic';
  if (r.includes('agy') || r.includes('gemini')) return 'gemini';
  if (r.includes('codex') || r.includes('openai')) return 'openai';
  return r;
}

async function submitDispatch() {
  if (!dispatchForm.excerpt.trim()) return;
  dispatching.value = true;

  const isUpdatingExisting =
    dispatchForm.targetMode === 'existing' && Boolean(dispatchForm.existingAgentId);
  const existingTarget = isUpdatingExisting
    ? app.agents.find((a) => a.entity_id === dispatchForm.existingAgentId)
    : null;
  const sessionName = isUpdatingExisting
    ? existingTarget?.clawtree_session || existingTarget?.entity_id || dispatchForm.existingAgentId
    : dispatchForm.agentName.trim() || slugifySelection(dispatchForm.excerpt);
  const sessionRuntime = isUpdatingExisting
    ? existingTarget
      ? formatKind(existingTarget.runtime)
      : 'agent'
    : dispatchForm.runtime;

  // Flush any pending save & freeze a pre-session checkpoint for attribution + undo!
  try {
    const saved = await app.notesWriteFile(
      activeNotePath.value,
      activeContent.value,
      activeProjectId.value
    );
    activeAbsPath.value = saved.abs_path;
    vaultRootDir.value = saved.root_dir;
    const ck = await app.notesCheckpoint({
      project_id: activeProjectId.value,
      path: activeNotePath.value,
      session_name: sessionName,
      session_id: isUpdatingExisting ? dispatchForm.existingAgentId : null,
      runtime: sessionRuntime,
    });
    versionCount.value = ck.version_count ?? versionCount.value;
  } catch {
    // proceed offline if needed
  }

  const prompt = buildSddPrompt(
    sessionName,
    isUpdatingExisting,
    Boolean(isUpdatingExisting && app.isOrchestratorRole(existingTarget?.role))
  );
  const range = isActiveBoard.value
    ? { startBlockIdx: 0, endBlockIdx: 0, anchorLines: [] as string[] }
    : resolveBlockRangeForSelection(dispatchForm.excerpt.trim(), selectionOffset.value);
  const baseline = isUpdatingExisting
    ? await snapshotTranscriptBaseline(dispatchForm.existingAgentId)
    : { count: 0, lastId: null, lastLen: 0 };

  try {
    if (isUpdatingExisting && dispatchForm.existingAgentId) {
      await app.promptAgent(dispatchForm.existingAgentId, {
        prompt,
        source: 'spec-notepad',
      });
      dispatches.value.unshift({
        id: `disp_${Date.now().toString(36)}`,
        notePath: activeNotePath.value,
        excerpt: dispatchForm.excerpt.trim(),
        extraNote: dispatchForm.extraInstruction.trim() || undefined,
        sectionHeading: dispatchForm.sectionHeading,
        targetType: 'existing',
        agentName: sessionName,
        agentEntityId: dispatchForm.existingAgentId,
        runtime: sessionRuntime,
        createdAt: new Date().toISOString(),
        startBlockIdx: range.startBlockIdx,
        endBlockIdx: range.endBlockIdx,
        anchorLines: range.anchorLines,
        anchorOrphaned: false,
        status: 'chewing',
        liveActivity: app.isOrchestratorRole(existingTarget?.role)
          ? 'Orchestrating & routing…'
          : 'Chewing on selection…',
        baselineAssistantCount: baseline.count,
        baselineAssistantId: baseline.lastId,
        baselineAssistantLen: baseline.lastLen,
        resolved: false,
      });
      app.addToast(
        'success',
        `Updated session "${sessionName}"`,
        `Pre-edit checkpoint saved · chewing on selection…`
      );
    } else {
      const runtime: AgentRuntime = dispatchForm.runtime;
      const prevAgentIds = new Set(app.agents.map((a) => a.entity_id));
      await app.spawnAgent({
        name: sessionName,
        runtime,
        role: 'worker',
        host_id: app.activeProject?.default_host_id ?? null,
        project_id: app.activeProject?.id ?? null,
        workspace_seed: app.activeProject?.workspace_seed ?? null,
        initial_prompt: prompt,
      });
      const newDispId = `disp_${Date.now().toString(36)}`;
      dispatches.value.unshift({
        id: newDispId,
        notePath: activeNotePath.value,
        excerpt: dispatchForm.excerpt.trim(),
        extraNote: dispatchForm.extraInstruction.trim() || undefined,
        sectionHeading: dispatchForm.sectionHeading,
        targetType: 'spawn',
        agentName: sessionName,
        runtime: dispatchForm.runtime,
        createdAt: new Date().toISOString(),
        startBlockIdx: range.startBlockIdx,
        endBlockIdx: range.endBlockIdx,
        anchorLines: range.anchorLines,
        anchorOrphaned: false,
        status: 'chewing',
        liveActivity: 'Starting session & chewing…',
        baselineAssistantCount: 0,
        baselineAssistantId: null,
        baselineAssistantLen: 0,
        resolved: false,
      });
      // Immediately capture the newly created session's exact `entity_id` once synced so
      // deletion tracking and jump links always stay pinned to this specific session instance.
      const bindSpawnedId = async () => {
        await app.refreshAll(true).catch(() => {});
        const entry = dispatches.value.find((x) => x.id === newDispId);
        if (!entry || entry.agentEntityId) return;
        const created = app.agents.find(
          (a) =>
            !prevAgentIds.has(a.entity_id) &&
            (a.name === sessionName ||
              a.clawtree_session === sessionName ||
              formatKind(a.runtime) === dispatchForm.runtime)
        );
        if (created) {
          entry.agentEntityId = created.entity_id;
          entry.sessionDeleted = false;
        }
      };
      setTimeout(() => {
        void bindSpawnedId();
      }, 350);
      setTimeout(() => {
        void bindSpawnedId();
      }, 1500);
      app.addToast(
        'success',
        `Started new session "${sessionName}"`,
        `Working on ${activeNotePath.value} (${dispatchForm.runtime})`
      );
    }

    showDispatchModal.value = false;
    selectedText.value = '';
    selectedBlockStart.value = null;
    selectedBlockEnd.value = null;
    void nextTick(recomputeBubbleLayout);
  } catch (err) {
    app.addToast('danger', 'Failed to dispatch to session', String(err));
  } finally {
    dispatching.value = false;
  }
}

function liveAgentForDispatch(d: DispatchedSpec) {
  if (d.agentEntityId) {
    // Strictly match by exact session ID so deleting a session never gets hijacked by a
    // newer session that happens to reuse the same display name.
    return app.agents.find((a) => a.entity_id === d.agentEntityId) ?? null;
  }
  return (
    app.agents.find(
      (a) =>
        a.clawtree_session === d.agentName ||
        (a.name === d.agentName &&
          (!activeProjectId.value || a.project_id === activeProjectId.value))
    ) ?? null
  );
}

function isDispatchSessionDeleted(d: DispatchedSpec): boolean {
  if (d.sessionDeleted || d.status === 'deleted') return true;
  if (!app.initialSyncDone) return false;
  if (liveAgentForDispatch(d)) return false;
  if (d.agentEntityId) return true;
  // Give freshly spawned dispatches a brief grace window to receive their entity_id.
  const ageMs = Date.now() - new Date(d.createdAt).getTime();
  return d.targetType === 'existing' || ageMs > 12_000;
}

function isSessionIdDeleted(sessionId?: string | null): boolean {
  if (!sessionId || !app.initialSyncDone) return false;
  return !app.agents.some((a) => a.entity_id === sessionId);
}

// Reactively reconcile Scratchpad bubbles & runs whenever sessions are added or deleted
watch(
  () => [app.initialSyncDone, app.agents.map((a) => a.entity_id).join(',')] as const,
  ([syncDone]) => {
    if (!syncDone) return;
    let layoutChanged = false;
    for (const d of dispatches.value) {
      const live = liveAgentForDispatch(d);
      if (live) {
        if (!d.agentEntityId) {
          d.agentEntityId = live.entity_id;
        }
        if (d.sessionDeleted) {
          d.sessionDeleted = false;
          if (d.status === 'deleted') {
            d.status = d.responseText ? 'replied' : 'replied';
          }
          layoutChanged = true;
        }
      } else if (isDispatchSessionDeleted(d)) {
        if (!d.sessionDeleted) {
          d.sessionDeleted = true;
          layoutChanged = true;
        }
        if (d.status === 'chewing' || d.status === 'needs_input') {
          d.status = 'deleted';
          d.liveActivity = undefined;
          d.pendingPromptText = undefined;
          layoutChanged = true;
        }
      }
    }
    if (layoutChanged) {
      void nextTick(recomputeBubbleLayout);
    }
  },
  { immediate: true }
);

async function copyActiveFilePath() {
  const path = activeAbsPath.value || vaultRootDir.value;
  if (!path) return;
  try {
    await navigator.clipboard.writeText(path);
    copiedVaultPath.value = true;
    setTimeout(() => {
      copiedVaultPath.value = false;
    }, 1500);
  } catch {
    app.addToast('info', 'Note path', path);
  }
}

function handleGlobalKeydown(e: KeyboardEvent) {
  if (!stageRef.value?.isConnected) return;
  const isMod = e.metaKey || e.ctrlKey;
  const activeEl = document.activeElement as HTMLElement | null;
  if (
    activeEl?.closest('.ae-ed-canvas-card, .ae-ed-canvas-modal') ||
    document.querySelector('.ae-ed-canvas-modal, .board-stage--active')
  ) {
    return;
  }
  const isFormInput =
    activeEl?.tagName === 'INPUT' ||
    Boolean(activeEl?.closest('.ae-modal, .vault-create-form, .quick-note-form'));

  // Ctrl/Cmd + A outside inputs/textareas/CodeMirror in Live mode -> Select entire document (not page chrome!)
  if (
    !isActiveBoard.value &&
    !rawSourceMode.value &&
    !isFormInput &&
    activeEl?.tagName !== 'TEXTAREA' &&
    !activeEl?.isContentEditable &&
    isMod &&
    !e.shiftKey &&
    !e.altKey &&
    e.key.toLowerCase() === 'a' &&
    !showDispatchModal.value
  ) {
    e.preventDefault();
    selectEntireDocument();
    return;
  }

  // Backspace / Delete after double Ctrl+A (full-document selection) -> Clear document & focus line 0
  if (
    !isActiveBoard.value &&
    !rawSourceMode.value &&
    !isFormInput &&
    isAllDocSelected.value &&
    !showDispatchModal.value &&
    !quickNoteOpen.value &&
    (e.key === 'Backspace' || e.key === 'Delete')
  ) {
    e.preventDefault();
    isAllDocSelected.value = false;
    window.getSelection()?.removeAllRanges();
    selectedText.value = '';
    selectedBlockStart.value = null;
    selectedBlockEnd.value = null;
    clearFloating();
    activeContent.value = '';
    scheduleSave('');
    focusBlock(0, 0);
    return;
  }

  // Ctrl + Space with selection -> Instantly send to Default Session / Project Orchestrator
  if (
    !isActiveBoard.value &&
    !isFormInput &&
    e.ctrlKey &&
    !e.metaKey &&
    e.code === 'Space' &&
    selectedText.value &&
    !showDispatchModal.value
  ) {
    e.preventDefault();
    void quickSendToDefaultSession();
    return;
  }

  // Bare Space while text is selected (in rendered blocks OR highlighted inside notepad textarea)
  // -> Open inline extra-note input instead of replacing the selected passage with a space!
  if (
    !isActiveBoard.value &&
    !isFormInput &&
    !e.ctrlKey &&
    !e.metaKey &&
    !e.altKey &&
    e.code === 'Space' &&
    selectedText.value &&
    (hasDomSelection() || hasActiveTextareaSelection()) &&
    !showDispatchModal.value &&
    !quickNoteOpen.value
  ) {
    e.preventDefault();
    openQuickNote();
    return;
  }

  if (!isActiveBoard.value && isMod && e.key === 'Enter' && selectedText.value && !showDispatchModal.value) {
    e.preventDefault();
    openDispatchModal();
    return;
  }
  if (e.key === 'Escape') {
    if (showSyncExportMenu.value) showSyncExportMenu.value = false;
    else if (showDefaultPicker.value) showDefaultPicker.value = false;
    else if (quickNoteOpen.value) {
      quickNoteOpen.value = false;
      quickNoteText.value = '';
    } else if (showDispatchModal.value) showDispatchModal.value = false;
    else if (creatingKind.value) creatingKind.value = null;
    else if (floatingPos.visible) {
      isAllDocSelected.value = false;
      clearFloating();
    } else if (typeof window !== 'undefined' && window.innerWidth <= 959 && rightRailTab.value !== 'none') {
      rightRailTab.value = 'none';
    } else if (typeof window !== 'undefined' && window.innerWidth <= 959 && showTreeSidebar.value) {
      showTreeSidebar.value = false;
    } else {
      isAllDocSelected.value = false;
      activeBlockIdx.value = null;
    }
  }
}

// ---- Google Drive Notes Sync & Google Keep Export ----
const showSyncExportMenu = ref(false);
const syncingGoogleDrive = ref(false);
const exportingGoogleKeep = ref(false);
const syncExportNotice = ref<{ tone: 'emerald' | 'cyan'; text: string } | null>(null);
let syncExportNoticeTimer: ReturnType<typeof setTimeout> | null = null;

function flashSyncExportNotice(tone: 'emerald' | 'cyan', text: string) {
  syncExportNotice.value = { tone, text };
  if (syncExportNoticeTimer) clearTimeout(syncExportNoticeTimer);
  syncExportNoticeTimer = setTimeout(() => {
    syncExportNotice.value = null;
  }, 4200);
}

function notesApiBase(): string {
  return settings.serverUrl.replace(/\/+$/, '');
}

function notesApiHeaders(): Record<string, string> {
  const h: Record<string, string> = {
    'Content-Type': 'application/json',
    Accept: 'application/json',
  };
  const tok = settings.authToken?.trim();
  if (tok && isSafeBearerEndpoint(notesApiBase())) {
    h.Authorization = `Bearer ${tok}`;
  }
  return h;
}

async function handleSyncGoogleDriveNotes() {
  if (syncingGoogleDrive.value) return;
  syncingGoogleDrive.value = true;
  showSyncExportMenu.value = false;
  try {
    const resp = await fetch(`${notesApiBase()}/api/v1/notes/sync/google-drive`, {
      method: 'POST',
      headers: notesApiHeaders(),
      body: JSON.stringify({
        project_id: activeProjectId.value,
      }),
    });
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const body = (await resp.json()) as { error?: string; message?: string };
        if (body?.error || body?.message) msg = body.error || body.message || msg;
      } catch {
        // ignore parse failure
      }
      throw new Error(msg);
    }
    let detail = 'Notes synced to Google Drive';
    try {
      const data = (await resp.json()) as {
        synced_files?: number;
        file_count?: number;
        folder_name?: string;
        message?: string;
      };
      const count = data.synced_files ?? data.file_count;
      if (data.message) detail = data.message;
      else if (typeof count === 'number') {
        detail = `Synced ${count} note${count === 1 ? '' : 's'} to Google Drive`;
      } else if (data.folder_name) {
        detail = `Synced to Drive (${data.folder_name})`;
      }
    } catch {
      // non-JSON ok response
    }
    app.addToast('success', 'Google Drive Notes Synced', detail);
    flashSyncExportNotice('emerald', detail);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    app.addToast('danger', 'Google Drive notes sync failed', msg);
  } finally {
    syncingGoogleDrive.value = false;
  }
}

function formatKeepExportPayload(raw: unknown): { title: string; markdown: string; filename: string } {
  const projLabel = app.activeProject?.name || 'Spec-Notepad';
  const fallbackSlug = projLabel.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'notes';
  const defaultFilename = `${fallbackSlug}-google-keep.md`;

  if (typeof raw === 'string') {
    return {
      title: `${projLabel} — Google Keep Notes`,
      markdown: raw,
      filename: defaultFilename,
    };
  }
  if (raw && typeof raw === 'object') {
    const rec = raw as Record<string, unknown>;
    const title =
      (typeof rec.title === 'string' && rec.title.trim()) ||
      `${projLabel} — Google Keep Notes`;
    const filename =
      (typeof rec.filename === 'string' && rec.filename.trim()) || defaultFilename;
    if (typeof rec.markdown === 'string' && rec.markdown.trim()) {
      return { title, markdown: rec.markdown, filename };
    }
    if (typeof rec.bundle === 'string' && rec.bundle.trim()) {
      return { title, markdown: rec.bundle, filename };
    }
    if (typeof rec.text === 'string' && rec.text.trim()) {
      return { title, markdown: rec.text, filename };
    }
    if (typeof rec.content === 'string' && rec.content.trim()) {
      return { title, markdown: rec.content, filename };
    }
    const list = Array.isArray(rec.notes) ? rec.notes : Array.isArray(rec.items) ? rec.items : null;
    if (list && list.length > 0) {
      const sections = list.map((entry) => {
        if (typeof entry === 'string') return entry;
        if (entry && typeof entry === 'object') {
          const item = entry as Record<string, unknown>;
          const heading = typeof item.title === 'string' ? `# ${item.title}\n` : '';
          const checklist = Array.isArray(item.checklist)
            ? item.checklist
                .map((c) => {
                  if (typeof c === 'string') return `- [ ] ${c}`;
                  if (c && typeof c === 'object') {
                    const cr = c as Record<string, unknown>;
                    const mark = cr.checked || cr.done ? 'x' : ' ';
                    return `- [${mark}] ${String(cr.text ?? cr.label ?? '')}`;
                  }
                  return '';
                })
                .filter(Boolean)
                .join('\n')
            : '';
          const body = typeof item.body === 'string'
            ? item.body
            : typeof item.content === 'string'
              ? item.content
              : '';
          return [heading + body, checklist].filter(Boolean).join('\n');
        }
        return '';
      });
      return { title, markdown: sections.filter(Boolean).join('\n\n---\n\n'), filename };
    }
  }
  return {
    title: `${projLabel} — Google Keep Notes`,
    markdown: activeContent.value,
    filename: defaultFilename,
  };
}

const exportingNotePdf = ref(false);
const exportingNotePng = ref(false);

const projectsCanvasSelectionCount = ref(0);

async function handleExportSelectedBoardPdf() {
  if (exportingNotePdf.value || !activeNotePath.value || !isActiveBoard.value || !projectsCanvasBoardRef.value) return;
  exportingNotePdf.value = true;
  showSyncExportMenu.value = false;
  try {
    await projectsCanvasBoardRef.value.exportSelectedToPdf();
  } catch (err) {
    app.addToast(
      'danger',
      'PDF export failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    exportingNotePdf.value = false;
  }
}

async function handleExportSelectedBoardPng() {
  if (exportingNotePng.value || !activeNotePath.value || !isActiveBoard.value || !projectsCanvasBoardRef.value) return;
  exportingNotePng.value = true;
  showSyncExportMenu.value = false;
  try {
    await projectsCanvasBoardRef.value.exportSelectedToPng();
  } catch (err) {
    app.addToast(
      'danger',
      'PNG export failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    exportingNotePng.value = false;
  }
}

async function handleExportActiveNotePdf() {
  if (exportingNotePdf.value || !activeNotePath.value) return;
  exportingNotePdf.value = true;
  showSyncExportMenu.value = false;
  try {
    const title =
      activeNotePath.value
        .split('/')
        .pop()
        ?.replace(/\.(md|board\.json|deck\.json)$/i, '') || 'Note';
    if (isActiveDeck.value) {
      if (projectsDeckRef.value) {
        await projectsDeckRef.value.exportToPdf();
        return;
      }
      const deck = parsePresentationDeck(activeContent.value, title);
      const res = await exportPresentationToPdf(deck);
      app.notifyExportLanded('PDF', res, 'Presentation');
    } else if (isActiveBoard.value) {
      if (projectsCanvasBoardRef.value) {
        await projectsCanvasBoardRef.value.exportToPdf();
        return;
      }
      const res = await exportBoardJsonToPdf(
        activeContent.value,
        title,
        settings.resolvedExportThemeMode,
        settings.exportThemePreset
      );
      app.notifyExportLanded('PDF', res, 'Diagram');
    } else {
      const res = await exportMarkdownToPdf(activeContent.value, {
        title,
        theme: settings.resolvedExportThemeMode,
        preset: settings.exportThemePreset,
        editorContainerEl: canvasWrapRef.value,
      });
      app.notifyExportLanded('PDF', res, 'Note');
    }
  } catch (err) {
    app.addToast(
      'danger',
      'PDF export failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    exportingNotePdf.value = false;
  }
}

function handleProjectsDeckExported(payload: {
  format: 'PPTX' | 'PDF' | 'HTML';
  result: DeckExportResult;
}) {
  app.notifyExportLanded(payload.format, payload.result, 'Presentation');
}

async function handleExportActiveDeckFormat(format: 'pptx' | 'html') {
  if (!activeNotePath.value || !isActiveDeck.value) return;
  showSyncExportMenu.value = false;
  try {
    if (projectsDeckRef.value) {
      if (format === 'pptx') await projectsDeckRef.value.exportToPptx();
      else await projectsDeckRef.value.exportToHtml();
      return;
    }
    const deck = parsePresentationDeck(activeContent.value, activeNoteTitle.value);
    if (format === 'pptx') {
      app.notifyExportLanded('PPTX', await exportPresentationToPptx(deck), 'Presentation');
    } else {
      app.notifyExportLanded('HTML', await exportPresentationToHtml(deck), 'Presentation');
    }
  } catch (err) {
    app.addToast(
      'danger',
      `${format.toUpperCase()} export failed`,
      err instanceof Error ? err.message : String(err)
    );
  }
}

async function handleExportNoteTreeEntryDeck(entry: NoteTreeEntry, format: 'pptx' | 'html') {
  if (!isDeckPath(entry.rel_path)) return;
  try {
    const isActive = activeNotePath.value === entry.rel_path;
    const raw = isActive
      ? activeContent.value
      : (await app.notesReadFile(entry.rel_path, activeProjectId.value)).content;
    const title = entry.name.replace(/\.deck\.json$/i, '') || 'Presentation';
    const deck = parsePresentationDeck(raw, title);
    if (format === 'pptx') {
      app.notifyExportLanded('PPTX', await exportPresentationToPptx(deck), 'Presentation');
    } else {
      app.notifyExportLanded('HTML', await exportPresentationToHtml(deck), 'Presentation');
    }
  } catch (err) {
    app.addToast(
      'danger',
      `${format.toUpperCase()} export failed`,
      err instanceof Error ? err.message : String(err)
    );
  }
}

async function handleExportActiveBoardPng() {
  if (exportingNotePng.value || !activeNotePath.value || !isActiveBoard.value) return;
  exportingNotePng.value = true;
  showSyncExportMenu.value = false;
  try {
    if (projectsCanvasBoardRef.value) {
      await projectsCanvasBoardRef.value.exportToPng();
      return;
    }
    const title =
      activeNotePath.value
        .split('/')
        .pop()
        ?.replace(/\.board\.json$/i, '') || 'Diagram';
    const res = await exportBoardJsonToPng(
      activeContent.value,
      title,
      settings.resolvedExportThemeMode,
      settings.exportThemePreset
    );
    app.notifyExportLanded('PNG', res, 'Diagram');
  } catch (err) {
    app.addToast(
      'danger',
      'PNG export failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    exportingNotePng.value = false;
  }
}

async function handleExportNoteTreeEntryPdf(entry: NoteTreeEntry) {
  try {
    const isActive = activeNotePath.value === entry.rel_path;
    const raw = isActive
      ? activeContent.value
      : (await app.notesReadFile(entry.rel_path, activeProjectId.value)).content;
    const title = entry.name.replace(/\.(md|board\.json|deck\.json)$/i, '') || 'Note';
    if (isDeckPath(entry.rel_path)) {
      const deck = parsePresentationDeck(raw, title);
      const res = await exportPresentationToPdf(deck);
      app.notifyExportLanded('PDF', res, 'Presentation');
    } else if (isBoardPath(entry.rel_path)) {
      const res = await exportBoardJsonToPdf(
        raw,
        title,
        settings.resolvedExportThemeMode,
        settings.exportThemePreset
      );
      app.notifyExportLanded('PDF', res, 'Diagram');
    } else {
      const res = await exportMarkdownToPdf(raw, {
        title,
        theme: settings.resolvedExportThemeMode,
        preset: settings.exportThemePreset,
        editorContainerEl: isActive ? canvasWrapRef.value : null,
      });
      app.notifyExportLanded('PDF', res, 'Note');
    }
  } catch (err) {
    app.addToast(
      'danger',
      'PDF export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

async function handleExportNoteTreeEntryPng(entry: NoteTreeEntry) {
  if (!isBoardPath(entry.rel_path)) return;
  try {
    const isActive = activeNotePath.value === entry.rel_path;
    const raw = isActive
      ? activeContent.value
      : (await app.notesReadFile(entry.rel_path, activeProjectId.value)).content;
    const title = entry.name.replace(/\.board\.json$/i, '') || 'Diagram';
    const res = await exportBoardJsonToPng(
      raw,
      title,
      settings.resolvedExportThemeMode,
      settings.exportThemePreset
    );
    app.notifyExportLanded('PNG', res, 'Diagram');
  } catch (err) {
    app.addToast(
      'danger',
      'PNG export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

function downloadMarkdownFile(filename: string, content: string) {
  const blob = new Blob([content], { type: 'text/markdown;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function handleExportGoogleKeep(mode: 'auto' | 'download' = 'auto') {
  if (exportingGoogleKeep.value) return;
  exportingGoogleKeep.value = true;
  showSyncExportMenu.value = false;
  try {
    const qs = activeProjectId.value
      ? `?project_id=${encodeURIComponent(activeProjectId.value)}`
      : '';
    const resp = await fetch(`${notesApiBase()}/api/v1/notes/export/keep${qs}`, {
      headers: notesApiHeaders(),
    });
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const body = (await resp.json()) as { error?: string; message?: string };
        if (body?.error || body?.message) msg = body.error || body.message || msg;
      } catch {
        // ignore parse failure
      }
      throw new Error(msg);
    }
    const contentType = resp.headers.get('content-type') || '';
    const raw = contentType.includes('application/json') ? await resp.json() : await resp.text();
    const { title, markdown, filename } = formatKeepExportPayload(raw);

    if (mode === 'download') {
      downloadMarkdownFile(filename, markdown);
      app.addToast('success', 'Downloaded Keep Bundle', filename);
      flashSyncExportNotice('cyan', `Downloaded ${filename}`);
      return;
    }

    if (
      isAndroidNativeApp() &&
      typeof navigator !== 'undefined' &&
      typeof navigator.share === 'function'
    ) {
      try {
        await navigator.share({ title, text: markdown });
        app.addToast('success', 'Shared to Google Keep', title);
        flashSyncExportNotice('cyan', 'Shared to Google Keep');
        return;
      } catch (shareErr) {
        if (shareErr instanceof Error && shareErr.name === 'AbortError') {
          return;
        }
        // Fall through to clipboard copy if Android share sheet fails
      }
    }

    try {
      await navigator.clipboard.writeText(markdown);
      app.addToast('success', 'Copied for Google Keep', 'Paste directly into Google Keep');
      flashSyncExportNotice('cyan', 'Copied Keep bundle to clipboard');
    } catch {
      downloadMarkdownFile(filename, markdown);
      app.addToast('success', 'Downloaded Keep Bundle', filename);
      flashSyncExportNotice('cyan', `Downloaded ${filename}`);
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    app.addToast('danger', 'Google Keep export failed', msg);
  } finally {
    exportingGoogleKeep.value = false;
  }
}

function startNotesTimers() {
  if (!syncPollTimer) {
    syncPollTimer = setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) return;
      void pollExternalDiskEdits();
    }, 5000);
  }
  if (!bubblePollTimer) {
    bubblePollTimer = setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) return;
      if (!dispatches.value.some((d) => d.status === 'chewing' || d.status === 'needs_input')) {
        return;
      }
      void pollActiveBubbles();
    }, 2000);
  }
  if (!elapsedTickTimer) {
    elapsedTickTimer = setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) return;
      if (dispatches.value.some((d) => d.status === 'chewing')) {
        nowTickMs.value = Date.now();
      }
    }, 1000);
  }
}

function stopNotesTimers() {
  if (syncPollTimer) {
    clearInterval(syncPollTimer);
    syncPollTimer = null;
  }
  if (bubblePollTimer) {
    clearInterval(bubblePollTimer);
    bubblePollTimer = null;
  }
  if (elapsedTickTimer) {
    clearInterval(elapsedTickTimer);
    elapsedTickTimer = null;
  }
}

function onProjectsSseNotesUpdated(ev: Event) {
  if (isProjectsOfflineNow()) return;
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
  if (evProjectId && activeProjectId.value && evProjectId !== activeProjectId.value) return;
  if (detail.kind === 'tree_changed') {
    if (detail.from_path && detail.to_path && activeNotePath.value === detail.from_path) {
      activeNotePath.value = detail.to_path;
    }
    void refreshVault(activeNotePath.value);
    return;
  }
  if (detail.rel_path && detail.rel_path === activeNotePath.value && !pendingSavePayload) {
    void pollExternalDiskEdits();
  }
}

function onProjectsSyncOnline() {
  void drainProjectsNoteOutbox().then(() => refreshVault(activeNotePath.value));
}

function onProjectsSignOutClearCaches() {
  pendingSavePayload = null;
  if (saveTimer) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  entries.value = [];
  activeNotePath.value = 'Scratchpad.md';
  activeContentLoadedKey.value = '';
  activeContent.value = '';
  activeNoteBaseContent.value = '';
  historyItems.value = [];
  versionCount.value = 0;
}

onMounted(() => {
  window.addEventListener('keydown', handleGlobalKeydown);
  window.addEventListener('mouseup', handleWindowMouseUp);
  window.addEventListener('resize', recomputeBubbleLayout);
  window.addEventListener('ae-notes-updated', onProjectsSseNotesUpdated);
  window.addEventListener('ae-sync-online', onProjectsSyncOnline);
  window.addEventListener('ae-sign-out-clear-caches', onProjectsSignOutClearCaches);
  window.addEventListener(NOTE_TREE_ORDER_CHANGED_EVENT, syncTreeOrderFromStorage);
  document.addEventListener('selectionchange', handleDocumentSelectionChange);
  startNotesTimers();
  if (typeof ResizeObserver !== 'undefined') {
    stageResizeObserver = new ResizeObserver(() => recomputeBubbleLayout());
    if (stageRef.value) stageResizeObserver.observe(stageRef.value);
  }
  void nextTick(recomputeBubbleLayout);
});

onActivated(() => {
  isProjectsViewActive.value = true;
  startNotesTimers();
  const remembered = settings.getRememberedProjectNote(activeProjectId.value);
  const preferred =
    lastLoadedVaultProjectId === activeProjectId.value
      ? remembered || activeNotePath.value || undefined
      : undefined;
  void refreshVault(preferred);
  void pollExternalDiskEdits();
});

onDeactivated(() => {
  isProjectsViewActive.value = false;
  detachCollabNoteRoom();
  void flushPendingSave();
  stopNotesTimers();
});

onUnmounted(() => {
  clearHoverExpand();
  isProjectsViewActive.value = false;
  detachCollabNoteRoom();
  void flushPendingSave();
  window.removeEventListener('keydown', handleGlobalKeydown);
  window.removeEventListener('mouseup', handleWindowMouseUp);
  window.removeEventListener('resize', recomputeBubbleLayout);
  window.removeEventListener('ae-notes-updated', onProjectsSseNotesUpdated);
  window.removeEventListener('ae-sync-online', onProjectsSyncOnline);
  window.removeEventListener('ae-sign-out-clear-caches', onProjectsSignOutClearCaches);
  window.removeEventListener(NOTE_TREE_ORDER_CHANGED_EVENT, syncTreeOrderFromStorage);
  document.removeEventListener('selectionchange', handleDocumentSelectionChange);
  if (stageResizeObserver) stageResizeObserver.disconnect();
  if (selectionChangeRaf !== null) cancelAnimationFrame(selectionChangeRaf);
  if (saveTimer) clearTimeout(saveTimer);
  stopNotesTimers();
  if (syncExportNoticeTimer) clearTimeout(syncExportNoticeTimer);
});

const selectedWordCount = computed(() =>
  selectedText.value ? selectedText.value.split(/\s+/).filter(Boolean).length : 0
);
</script>

<template>
  <div class="obsidian-shell">
    <div
      v-if="showTreeSidebar"
      class="vault-mobile-scrim"
      aria-hidden="true"
      @click="showTreeSidebar = false"
    />
    <!-- Left Obsidian Folder & Notes Vault Sidebar -->
    <aside v-if="showTreeSidebar" class="vault-rail" aria-label="Notes folder tree">
      <div class="vault-rail__head">
        <div class="vault-title-group">
          <span class="overline">Vault</span>
          <span v-if="app.activeProject" class="vault-proj-name">{{ app.activeProject.name }}</span>
          <span v-else class="vault-proj-name">Global</span>
        </div>
        <div class="vault-head-btns">
          <button
            type="button"
            class="ae-icon-btn vault-mini-btn"
            title="New note"
            aria-label="New note"
            @click="startCreate('file')"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
              <path d="M3.5 2.5h5.8L12.5 5.7v7.8a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-10a1 1 0 0 1 1-1Z" stroke="currentColor" stroke-width="1.3" />
              <path d="M8 7v4M6 9h4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
            </svg>
          </button>
          <button
            type="button"
            class="ae-icon-btn vault-mini-btn"
            title="New canvas board"
            aria-label="New canvas board"
            @click="startCreate('board')"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
              <rect x="2" y="2.5" width="12" height="11" rx="2" stroke="currentColor" stroke-width="1.3" />
              <rect x="4" y="4.8" width="3.5" height="3.2" rx="0.7" stroke="currentColor" stroke-width="1.15" />
              <path d="M10.5 7.5v3.4M8.8 9.2h3.4" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
            </svg>
          </button>
          <button
            type="button"
            class="ae-icon-btn vault-mini-btn"
            data-testid="vault-new-deck-btn"
            title="New presentation (.deck.json)"
            aria-label="New presentation"
            @click="startCreate('deck')"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <rect x="2" y="2.5" width="12" height="8.2" rx="1.4" stroke="currentColor" stroke-width="1.3" />
              <path d="M8 10.7v2.8M5.4 13.5h5.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
              <path d="M6.7 5.2 9.9 6.7 6.7 8.2V5.2Z" stroke="currentColor" stroke-width="1.15" stroke-linejoin="round" />
            </svg>
          </button>
          <button
            type="button"
            class="ae-icon-btn vault-mini-btn"
            title="New folder"
            aria-label="New folder"
            @click="startCreate('folder')"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
              <path d="M2 4.2c0-.7.5-1.2 1.2-1.2h3l1.2 1.3h5.4c.7 0 1.2.5 1.2 1.2v6.3c0 .7-.5 1.2-1.2 1.2H3.2c-.7 0-1.2-.5-1.2-1.2V4.2Z" stroke="currentColor" stroke-width="1.3" />
              <path d="M8 7v3.6M6.2 8.8h3.6" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
            </svg>
          </button>
        </div>
      </div>

      <!-- Inline New Folder / New Note / New Board Input -->
      <form v-if="creatingKind" class="vault-create-form" @submit.prevent="submitCreate">
        <div class="vault-create-hint mono">
          <span>{{ selectedFolder ? `${selectedFolder}/` : '/' }}</span>
          <button
            v-if="selectedFolder"
            type="button"
            class="vault-create-root-btn"
            title="Create at vault root instead"
            @mousedown.prevent
            @click="selectedFolder = ''"
          >
            Root
          </button>
        </div>
        <div v-if="creatingKind === 'deck'" class="vault-deck-mode-row">
          <button
            type="button"
            class="vault-deck-mode-btn"
            :class="{ 'is-active': creatingDeckMode === 'slides' }"
            data-testid="vault-deck-mode-slides"
            @mousedown.prevent
            @click="creatingDeckMode = 'slides'"
          >
            PowerPoint Slides
          </button>
          <button
            type="button"
            class="vault-deck-mode-btn"
            :class="{ 'is-active': creatingDeckMode === 'html' }"
            data-testid="vault-deck-mode-html"
            @mousedown.prevent
            @click="creatingDeckMode = 'html'"
          >
            HTML-Driven
          </button>
        </div>
        <input
          ref="createInputRef"
          v-model="creatingName"
          type="text"
          class="ae-input vault-create-input"
          :placeholder="
            creatingKind === 'folder'
              ? 'folder-name'
              : creatingKind === 'board'
                ? 'architecture.board.json'
                : creatingKind === 'deck'
                  ? 'presentation.deck.json'
                  : 'note-name.md'
          "
          @keydown.esc="creatingKind = null"
          @blur="!creatingName.trim() && (creatingKind = null)"
        />
      </form>

      <!-- Recursive Folder & File Tree (Drag & Drop Reorder + Folder Move) -->
      <div
        class="vault-tree"
        :class="{ 'vault-tree--drop-root': draggingPath !== null && dropTarget?.position === 'root-end' }"
        @contextmenu.self="openVaultBackgroundContextMenu($event)"
        @dragover="handleTreeRootDragOver($event)"
        @dragleave="handleTreeDragLeave($event)"
        @drop="handleTreeRootDrop($event)"
      >
        <div
          v-for="row in visibleTreeRows"
          :key="row.entry.rel_path"
          class="tree-row"
          :data-rel-path="row.entry.rel_path"
          :class="{
            'tree-row--active':
              row.entry.kind === 'file' && row.entry.rel_path === activeNotePath,
            'tree-row--folder-selected':
              row.entry.kind === 'folder' && row.entry.rel_path === selectedFolder,
            'tree-row--dragging': draggingPath === row.entry.rel_path,
            'tree-row--drop-target':
              row.entry.kind === 'folder' &&
              draggingPath !== null &&
              dropTarget?.position === 'inside' &&
              dropTarget.targetPath === row.entry.rel_path,
            'tree-row--drop-before':
              draggingPath !== null &&
              dropTarget?.position === 'before' &&
              dropTarget.targetPath === row.entry.rel_path,
            'tree-row--drop-after':
              draggingPath !== null &&
              dropTarget?.position === 'after' &&
              dropTarget.targetPath === row.entry.rel_path,
          }"
          :style="{ paddingLeft: `${8 + row.depth * 14}px` }"
          draggable="true"
          @dragstart="handleTreeDragStart(row.entry, $event)"
          @dragend="handleTreeDragEnd"
          @dragover.stop="handleTreeRowDragOver(row, $event)"
          @drop.stop="handleTreeRowDrop(row, $event)"
          @click="
            row.entry.kind === 'folder'
              ? toggleFolder(row.entry.rel_path)
              : openNote(row.entry.rel_path)
          "
          @contextmenu.stop="openNoteTreeContextMenu($event, row.entry)"
        >
          <svg class="tree-drag-grip" width="8" height="12" viewBox="0 0 8 12" fill="none" aria-hidden="true">
            <circle cx="2" cy="2.5" r="0.95" fill="currentColor" />
            <circle cx="6" cy="2.5" r="0.95" fill="currentColor" />
            <circle cx="2" cy="6" r="0.95" fill="currentColor" />
            <circle cx="6" cy="6" r="0.95" fill="currentColor" />
            <circle cx="2" cy="9.5" r="0.95" fill="currentColor" />
            <circle cx="6" cy="9.5" r="0.95" fill="currentColor" />
          </svg>
          <!-- Folder Row -->
          <template v-if="row.entry.kind === 'folder'">
            <svg
              viewBox="0 0 12 12"
              width="10"
              height="10"
              fill="none"
              class="tree-chev"
              :class="{ 'tree-chev--open': !collapsedFolders.has(row.entry.rel_path) }"
            >
              <path d="M4 2.5L7.5 6 4 9.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="tree-folder-icon">
              <path
                d="M2 4.2c0-.7.5-1.2 1.2-1.2h3l1.2 1.3h5.4c.7 0 1.2.5 1.2 1.2v6.3c0 .7-.5 1.2-1.2 1.2H3.2c-.7 0-1.2-.5-1.2-1.2V4.2Z"
                stroke="currentColor"
                stroke-width="1.3"
              />
            </svg>
            <span class="tree-label tree-label--folder">{{ row.entry.name }}</span>
          </template>

          <!-- Canvas Board (.board.json) Row -->
          <template v-else-if="isBoardPath(row.entry.name)">
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="tree-board-icon">
              <rect x="2" y="2.5" width="12" height="11" rx="2" stroke="currentColor" stroke-width="1.3" />
              <rect x="4" y="4.7" width="3.5" height="3.2" rx="0.6" stroke="currentColor" stroke-width="1.15" />
              <circle cx="10.8" cy="10" r="1.6" stroke="currentColor" stroke-width="1.15" />
              <path d="M7.6 6.3h1.8c.7 0 1.2.5 1.2 1.2v.9" stroke="currentColor" stroke-width="1.1" stroke-linecap="round" />
            </svg>
            <span class="tree-label">{{ row.entry.name.replace(/\.board\.json$/i, '') }}</span>
            <span class="tree-board-badge mono">board</span>
          </template>

          <!-- Presentation Deck (.deck.json) Row -->
          <template v-else-if="isDeckPath(row.entry.name)">
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="tree-deck-icon">
              <rect x="2" y="2.5" width="12" height="8.2" rx="1.4" stroke="currentColor" stroke-width="1.3" />
              <path d="M8 10.7v2.8M5.4 13.5h5.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
              <path d="M6.7 5.2 9.9 6.7 6.7 8.2V5.2Z" stroke="currentColor" stroke-width="1.15" stroke-linejoin="round" />
            </svg>
            <span class="tree-label">{{ row.entry.name.replace(/\.deck\.json$/i, '') }}</span>
            <span class="tree-board-badge tree-deck-badge mono">deck</span>
          </template>

          <!-- Twin Agent Context (.context) Row -->
          <template v-else-if="isContextPath(row.entry.name)">
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="tree-file-icon">
              <path
                d="M3.5 2.5h5.8L12.5 5.7v7.8a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-10a1 1 0 0 1 1-1Z"
                stroke="currentColor"
                stroke-width="1.3"
              />
              <path d="M5.2 8.2h5.6M5.2 10.8h3.8" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
            </svg>
            <span class="tree-label">{{ row.entry.name.replace(/\.context$/i, '') }}</span>
            <span class="tree-board-badge mono">ctx</span>
          </template>

          <!-- Markdown Note File Row -->
          <template v-else>
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="tree-file-icon">
              <path
                d="M3.5 2.5h5.8L12.5 5.7v7.8a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-10a1 1 0 0 1 1-1Z"
                stroke="currentColor"
                stroke-width="1.3"
              />
            </svg>
            <span class="tree-label">{{ row.entry.name.replace(/\.md$/i, '') }}</span>
          </template>

          <button
            type="button"
            class="tree-more-btn"
            title="More actions"
            aria-label="More actions"
            @click.stop="openNoteTreeContextMenu($event, row.entry)"
          >
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
              <circle cx="4" cy="8" r="1.2" fill="currentColor" />
              <circle cx="8" cy="8" r="1.2" fill="currentColor" />
              <circle cx="12" cy="8" r="1.2" fill="currentColor" />
            </svg>
          </button>
        </div>

        <div
          v-if="draggingPath !== null"
          class="vault-root-drop-bar"
          :class="{ 'is-active': dropTarget?.position === 'root-end' }"
          @dragover.stop="handleTreeRootDragOver($event)"
          @drop.stop="handleTreeRootDrop($event)"
        >
          Drop here to move to root
        </div>
      </div>

      <!-- Vault Disk Path Footer -->
      <div v-if="vaultRootDir" class="vault-foot">
        <button
          type="button"
          class="vault-path-btn mono"
          :title="`Notes stored on disk at: ${activeAbsPath || vaultRootDir}`"
          @click="copyActiveFilePath"
        >
          <span class="ae-beacon" style="background: var(--ae-emerald-fg); width: 6px; height: 6px" />
          <span class="vault-path-text">
            {{ copiedVaultPath ? 'Copied path!' : '.metrodeck/notes' }}
          </span>
        </button>
      </div>
    </aside>

    <!-- Main Single-Page Obsidian Live Editor Column -->
    <div class="obsidian-main">
      <!-- Slim Top Bar -->
      <header class="sdd-topbar">
        <div class="topbar-left">
          <button
            type="button"
            class="ae-icon-btn"
            :title="showTreeSidebar ? 'Hide folder tree' : 'Show folder tree'"
            aria-label="Toggle folder tree"
            @click="showTreeSidebar = !showTreeSidebar"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
              <rect x="2" y="2.5" width="12" height="11" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35" />
            </svg>
          </button>
          <span class="active-path-crumb mono">{{ activeNotePath }}</span>
          <span v-if="isActiveBoard" class="tree-board-badge mono">board</span>
        </div>

        <div class="sdd-controls">
          <!-- Default Quick-Send Target / Project Orchestrator Selector -->
          <div class="default-target-wrap">
            <button
              type="button"
              class="default-target-pill"
              :class="{
                'default-target-pill--orch':
                  defaultTargetSession && app.isOrchestratorRole(defaultTargetSession.role),
              }"
              :title="
                defaultTargetSession
                  ? `Default target: ${defaultTargetLabel} (Ctrl+Space sends instantly · Space adds extra note)`
                  : 'Pick default session or spawn Project Orchestrator'
              "
              @click="showDefaultPicker = !showDefaultPicker"
            >
              <svg
                v-if="!defaultTargetSession || app.isOrchestratorRole(defaultTargetSession.role)"
                viewBox="0 0 16 16"
                width="12"
                height="12"
                fill="none"
                aria-hidden="true"
              >
                <circle cx="8" cy="3.5" r="1.8" stroke="currentColor" stroke-width="1.35" />
                <circle cx="3.5" cy="12" r="1.8" stroke="currentColor" stroke-width="1.35" />
                <circle cx="12.5" cy="12" r="1.8" stroke="currentColor" stroke-width="1.35" />
                <path d="M7.2 5.1 4.4 10.4M8.8 5.1l2.8 5.3" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
              </svg>
              <AeProviderLogo
                v-else
                :provider="providerForRuntime(formatKind(defaultTargetSession.runtime))"
                size="sm"
                :framed="false"
              />
              <span class="default-target-name">
                {{
                  spawningOrchestrator
                    ? 'Spawning…'
                    : defaultTargetSession
                      ? defaultTargetLabel
                      : 'Orchestrator'
                }}
              </span>
              <svg viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
                <path d="M3 4.5 6 7.5l3-3" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>

            <div
              v-if="showDefaultPicker"
              v-edge-guard
              class="default-picker-menu"
              @click.stop
            >
              <div class="default-picker-head">
                <span class="overline">Default Quick-Send</span>
                <span class="mono muted" style="font-size: 10px">⌃Space / Space</span>
              </div>

              <button
                v-if="activeProjectId && !projectOrchestrator"
                type="button"
                class="default-picker-orch-btn"
                :disabled="spawningOrchestrator"
                @click="handleSpawnProjectOrchestrator"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <circle cx="8" cy="3.5" r="1.8" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="3.5" cy="12" r="1.8" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="12.5" cy="12" r="1.8" stroke="currentColor" stroke-width="1.35" />
                  <path d="M7.2 5.1 4.4 10.4M8.8 5.1l2.8 5.3" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
                </svg>
                <span>Spawn Project Orchestrator</span>
              </button>

              <div v-if="projectAgents.length === 0" class="default-picker-empty">
                No sessions in this project yet.
              </div>
              <button
                v-for="ag in projectAgents"
                :key="ag.entity_id"
                type="button"
                class="default-picker-item"
                :class="{
                  'default-picker-item--active': defaultTargetSession?.entity_id === ag.entity_id,
                }"
                @click="selectDefaultSession(ag.entity_id)"
              >
                <AeProviderLogo :provider="providerForRuntime(formatKind(ag.runtime))" size="sm" :framed="false" />
                <span class="default-picker-item__name">{{ ag.name || ag.clawtree_session || ag.entity_id }}</span>
                <span v-if="app.isOrchestratorRole(ag.role)" class="orch-mini-badge mono">orch</span>
                <span v-else class="mono muted" style="font-size: 10px">{{ formatKind(ag.runtime) }}</span>
              </button>
            </div>
          </div>

          <div v-if="!isActiveBoard" class="fmt-group" aria-label="Markdown formatting">
            <button type="button" class="fmt-btn" title="Heading" @click="insertMarkdownHelper('h2')">
              H
            </button>
            <button type="button" class="fmt-btn" title="Bold (⌘B)" @click="insertMarkdownHelper('bold')">
              <strong>B</strong>
            </button>
            <button type="button" class="fmt-btn" title="Italic (⌘I)" @click="insertMarkdownHelper('italic')">
              <em>I</em>
            </button>
            <button type="button" class="fmt-btn mono" title="Inline Code (⌘E)" @click="insertMarkdownHelper('code')">
              &lt;/&gt;
            </button>
            <button type="button" class="fmt-btn" title="Checklist (⌘⇧X)" @click="insertMarkdownHelper('task')">
              <svg viewBox="0 0 14 14" width="13" height="13" fill="none">
                <rect x="2" y="2" width="10" height="10" rx="2" stroke="currentColor" stroke-width="1.3" />
                <path d="M4.5 7.2l1.8 1.8 3.2-3.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>
            <button type="button" class="fmt-btn" title="Insert Inline Canvas (/canvas)" @click="insertMarkdownHelper('canvas')">
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                <rect x="2" y="2.5" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                <rect x="9" y="9" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                <path d="M7 4.75h2.2a1.8 1.8 0 0 1 1.8 1.8V9" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
              </svg>
            </button>
            <button type="button" class="fmt-btn" title="Insert Mermaid Diagram (/mermaid)" @click="insertMarkdownHelper('mermaid')">
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                <rect x="1.8" y="2.2" width="4.4" height="3.6" rx="1" stroke="currentColor" stroke-width="1.35" />
                <rect x="9.8" y="2.2" width="4.4" height="3.6" rx="1" stroke="currentColor" stroke-width="1.35" />
                <rect x="5.8" y="10.2" width="4.4" height="3.6" rx="1" stroke="currentColor" stroke-width="1.35" />
                <path d="M4 5.8v1.6a1 1 0 0 0 1 1h6a1 1 0 0 0 1-1V5.8M8 8.4v1.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>
          </div>

          <span
            v-if="settings.collabEnabled && collabNotePresenceLabel"
            class="note-collab-pill"
            title="Live collaborators on this note"
          >
            <span class="note-collab-dot" aria-hidden="true" />
            {{ collabNotePresenceLabel }}
          </span>

          <div v-if="!isActiveBoard" class="ae-segmented">
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': !rawSourceMode }"
              @click="rawSourceMode = false"
            >
              Live
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': rawSourceMode }"
              @click="rawSourceMode = true"
            >
              Source
            </button>
          </div>

          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="undoing || versionCount < 2"
            title="Undo last note edit (including session edits)"
            @click="handleUndoNote"
          >
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
              <path
                d="M4.5 6.5H10a3.5 3.5 0 1 1 0 7H7.5M4.5 6.5L7 4M4.5 6.5L7 9"
                stroke="currentColor"
                stroke-width="1.4"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            Undo
          </button>

          <button
            type="button"
            class="ae-btn ae-btn--sm"
            :class="rightRailTab === 'history' ? 'ae-btn--primary' : 'ae-btn--ghost'"
            title="View version history & what sessions edited"
            @click="toggleRightRail('history')"
          >
            History
            <span v-if="versionCount > 0" class="run-count mono">{{ versionCount }}</span>
            <span
              v-if="latestAuthorKind === 'session'"
              class="ae-beacon ae-beacon--live"
              style="background: var(--ae-emerald-fg); width: 6px; height: 6px"
              title="Edited by session"
            />
          </button>

          <button
            type="button"
            class="ae-btn ae-btn--sm"
            :class="rightRailTab === 'runs' ? 'ae-btn--primary' : 'ae-btn--ghost'"
            @click="toggleRightRail('runs')"
          >
            Runs
            <span v-if="noteDispatches.length > 0" class="run-count mono">
              {{ noteDispatches.length }}
            </span>
          </button>

          <!-- Sync / Export Dropdown (Google Drive Notes & Google Keep) -->
          <div class="default-target-wrap sync-export-wrap">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm sync-export-trigger"
              :disabled="syncingGoogleDrive || exportingGoogleKeep"
              title="Sync to Google Drive Notes or export for Google Keep"
              @click.stop="showSyncExportMenu = !showSyncExportMenu; showDefaultPicker = false"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                <path
                  d="M8 2.5v7.5M5 5.5 8 2.5l3 3M3 10.5v2a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1v-2"
                  stroke="currentColor"
                  stroke-width="1.35"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
              <span>
                {{
                  syncingGoogleDrive
                    ? 'Syncing…'
                    : exportingGoogleKeep
                      ? 'Exporting…'
                      : 'Sync / Export'
                }}
              </span>
              <svg viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
                <path d="M3 4.5 6 7.5l3-3" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>

            <div
              v-if="showSyncExportMenu"
              v-edge-guard
              class="default-picker-menu sync-export-menu"
              @click.stop
            >
              <div class="default-picker-head">
                <span class="overline">Notes Sync &amp; Export</span>
              </div>
              <template v-if="isActiveBoard && projectsCanvasSelectionCount > 0">
                <button
                  type="button"
                  class="default-picker-item sync-export-item"
                  data-testid="notes-export-selected-pdf-item"
                  :disabled="exportingNotePdf"
                  @click="void handleExportSelectedBoardPdf()"
                >
                  <div class="sync-export-item__text">
                    <span class="sync-export-item__title">
                      Export Selected as PDF ({{ projectsCanvasSelectionCount }})
                    </span>
                    <span class="sync-export-item__sub">
                      Tightly bound and export only your highlighted section or nodes
                    </span>
                  </div>
                </button>
                <button
                  type="button"
                  class="default-picker-item sync-export-item"
                  data-testid="notes-export-selected-png-item"
                  :disabled="exportingNotePng"
                  @click="void handleExportSelectedBoardPng()"
                >
                  <div class="sync-export-item__text">
                    <span class="sync-export-item__title">
                      Export Selected as PNG ({{ projectsCanvasSelectionCount }})
                    </span>
                    <span class="sync-export-item__sub">
                      Save only your highlighted selection as a 2x PNG image
                    </span>
                  </div>
                </button>
              </template>
              <button
                v-if="isActiveDeck"
                type="button"
                class="default-picker-item sync-export-item"
                data-testid="notes-export-pptx-item"
                :disabled="!activeNotePath"
                @click="void handleExportActiveDeckFormat('pptx')"
              >
                <div class="sync-export-item__text">
                  <span class="sync-export-item__title">Export PowerPoint (.pptx)</span>
                  <span class="sync-export-item__sub">
                    Save this presentation as an editable PowerPoint file
                  </span>
                </div>
              </button>
              <button
                type="button"
                class="default-picker-item sync-export-item"
                data-testid="notes-export-pdf-item"
                :disabled="exportingNotePdf || !activeNotePath"
                @click="void handleExportActiveNotePdf()"
              >
                <div class="sync-export-item__text">
                  <span class="sync-export-item__title">
                    {{
                      exportingNotePdf
                        ? 'Exporting PDF…'
                        : isActiveBoard
                          ? 'Export Diagram as PDF'
                          : isActiveDeck
                            ? 'Export Presentation as PDF'
                            : 'Export Note as PDF'
                    }}
                  </span>
                  <span class="sync-export-item__sub">
                    {{
                      isActiveBoard
                        ? 'Save the active diagram board as a vector PDF'
                        : isActiveDeck
                          ? 'Save all widescreen 16:9 slides as a multi-page PDF'
                          : 'Save the active note with tables, code, and diagrams as a PDF'
                    }}
                  </span>
                </div>
              </button>
              <button
                v-if="isActiveDeck"
                type="button"
                class="default-picker-item sync-export-item"
                data-testid="notes-export-html-item"
                :disabled="!activeNotePath"
                @click="void handleExportActiveDeckFormat('html')"
              >
                <div class="sync-export-item__text">
                  <span class="sync-export-item__title">Export Standalone HTML</span>
                  <span class="sync-export-item__sub">
                    Save a self-contained offline HTML presentation deck
                  </span>
                </div>
              </button>
              <button
                v-if="isActiveBoard"
                type="button"
                class="default-picker-item sync-export-item"
                data-testid="notes-export-png-item"
                :disabled="exportingNotePng || !activeNotePath"
                @click="void handleExportActiveBoardPng()"
              >
                <div class="sync-export-item__text">
                  <span class="sync-export-item__title">
                    {{ exportingNotePng ? 'Exporting PNG…' : 'Export Diagram as PNG (2x)' }}
                  </span>
                  <span class="sync-export-item__sub">
                    Save the active diagram board as a high-resolution PNG image
                  </span>
                </div>
              </button>
              <button
                type="button"
                class="default-picker-item sync-export-item"
                :disabled="syncingGoogleDrive"
                @click="handleSyncGoogleDriveNotes"
              >
                <div class="sync-export-item__text">
                  <span class="sync-export-item__title">Sync to Google Drive Notes</span>
                  <span class="sync-export-item__sub">
                    Push project specs &amp; markdown vault to Google Drive
                  </span>
                </div>
              </button>
              <button
                type="button"
                class="default-picker-item sync-export-item"
                :disabled="exportingGoogleKeep"
                @click="handleExportGoogleKeep('auto')"
              >
                <div class="sync-export-item__text">
                  <span class="sync-export-item__title">Export for Google Keep</span>
                  <span class="sync-export-item__sub">
                    {{
                      isAndroidNativeApp()
                        ? 'Open Android share sheet / copy Keep checklist bundle'
                        : 'Copy Keep-ready checklist &amp; markdown bundle'
                    }}
                  </span>
                </div>
              </button>
              <button
                type="button"
                class="default-picker-item sync-export-item"
                :disabled="exportingGoogleKeep"
                @click="handleExportGoogleKeep('download')"
              >
                <div class="sync-export-item__text">
                  <span class="sync-export-item__title">Download Keep Bundle (.md)</span>
                  <span class="sync-export-item__sub">
                    Save checklist &amp; markdown export file locally
                  </span>
                </div>
              </button>
            </div>
          </div>

          <span
            v-if="syncExportNotice"
            class="ae-pill sync-export-pill"
            :class="syncExportNotice.tone === 'emerald' ? 'ae-pill--emerald' : 'ae-pill--cyan'"
          >
            {{ syncExportNotice.text }}
          </span>
        </div>
      </header>

      <!-- Single-Page Live Obsidian Canvas + Optional Runs Rail -->
      <div class="sdd-body" @click="showDefaultPicker = false; showSyncExportMenu = false">
        <div ref="canvasWrapRef" class="sdd-canvas-wrap">
          <!-- Floating Selection-to-Agent Glassmorphic Action Pill (Ctrl+Space instant send, Space extra note) -->
          <Transition name="ae-modal">
            <div
              v-if="(floatingPos.visible && selectedText && !isActiveBoard && !isActiveDeck) || (quickNoteOpen && selectedText)"
              class="selection-bar"
              :class="{ 'selection-bar--note': quickNoteOpen }"
              :style="{ left: `${floatingPos.x}px`, top: `${floatingPos.y}px` }"
              @mousedown.stop
              @mouseup.stop
            >
              <!-- Expanded Inline Extra-Note Mode (triggered via Space) -->
              <form
                v-if="quickNoteOpen"
                class="quick-note-form"
                @submit.prevent="quickSendToDefaultSession()"
              >
                <span class="quick-note-target mono" :title="`Sending to ${defaultTargetLabel}`">
                  → {{ defaultTargetLabel }}
                </span>
                <input
                  ref="quickNoteInputRef"
                  v-model="quickNoteText"
                  type="text"
                  class="quick-note-input"
                  :placeholder="`Add note for ${defaultTargetLabel}…`"
                  @keydown.esc.stop="
                    quickNoteOpen = false;
                    quickNoteText = '';
                  "
                />
                <button
                  type="submit"
                  class="sel-primary-btn"
                  :disabled="quickSending"
                >
                  <span>{{ quickSending ? 'Sending…' : 'Send' }}</span>
                  <span class="sel-kbd mono">↵</span>
                </button>
                <button
                  type="button"
                  class="sel-close-btn"
                  title="Cancel (Esc)"
                  @click="
                    quickNoteOpen = false;
                    quickNoteText = '';
                  "
                >
                  ×
                </button>
              </form>

              <!-- Compact Floating Selection Bar -->
              <template v-else>
                <button
                  type="button"
                  class="sel-primary-btn"
                  :disabled="quickSending"
                  :title="`Send immediately to ${defaultTargetLabel} (Ctrl+Space)`"
                  @mousedown.prevent
                  @click.stop="quickSendToDefaultSession()"
                >
                  <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                    <path
                      d="M2.2 8.2 13.5 2.5 9.8 13.8 7.7 9.2 2.2 8.2Z"
                      stroke="currentColor"
                      stroke-width="1.4"
                      stroke-linejoin="round"
                    />
                  </svg>
                  <span class="sel-target-label">
                    {{ quickSending ? 'Sending…' : defaultTargetLabel }}
                  </span>
                  <span class="sel-kbd mono">⌃Space</span>
                </button>

                <button
                  type="button"
                  class="sel-secondary-btn"
                  title="Add an extra note before sending to default session (Space)"
                  @mousedown.prevent
                  @click.stop="openQuickNote()"
                >
                  <span>+ Note</span>
                  <span class="sel-kbd sel-kbd--subtle mono">Space</span>
                </button>

                <span class="sel-divider" />

                <button
                  type="button"
                  class="sel-secondary-btn"
                  title="Choose session or start new (⌘↵)"
                  @mousedown.prevent
                  @click.stop="openDispatchModal()"
                >
                  <span>Route…</span>
                  <span class="sel-kbd sel-kbd--subtle mono">⌘↵</span>
                </button>

                <div class="sel-quick-providers">
                  <button
                    v-for="rt in RUNTIME_CHOICES"
                    :key="rt.id"
                    type="button"
                    class="sel-provider-btn"
                    :title="`Send to ${rt.label}`"
                    @mousedown.prevent
                    @click.stop="openDispatchModal(rt.id)"
                  >
                    <AeProviderLogo :provider="rt.provider" :name="rt.label" size="sm" :framed="false" />
                  </button>
                </div>
              </template>
            </div>
          </Transition>

          <!-- FigJam-Style Infinite Canvas Board (.board.json) -->
          <template v-if="isActiveBoard">
            <AeCanvasBoard
              ref="projectsCanvasBoardRef"
              :key="activeBoardViewportKey || activeNotePath"
              :viewport-key="activeBoardViewportKey"
              :model-value="activeBoardModelValue"
              @selection-change="projectsCanvasSelectionCount = $event"
              :board-title="
                activeNotePath
                  .split('/')
                  .pop()
                  ?.replace(/\.board\.json$/i, '') || 'Diagram Note'
              "
              :remote-peers="collabNotePeers"
              :self-user-id="collab.selfActor?.user_id ?? null"
              @update:model-value="handleBoardChange"
              @collab-presence="handleBoardCollabPresence"
              @dispatch-selection="handleBoardDispatchSelection"
              @exported-pdf="(p) => app.notifyExportLanded('PDF', p)"
              @exported-png="(p) => app.notifyExportLanded('PNG', p)"
            />
            <!-- Live Chewing & Response Bubbles for Canvas Dispatches -->
            <div v-if="activeNoteBubbles.length > 0" class="board-bubbles-stack">
              <article
                v-for="b in activeNoteBubbles"
                :key="b.id"
                class="thread-bubble"
                :class="[
                  `thread-bubble--${isDispatchSessionDeleted(b) ? 'deleted' : (b.status || 'replied')}`,
                ]"
              >
                <div class="tb-head">
                  <div class="tb-agent">
                    <AeProviderLogo :provider="providerForRuntime(b.runtime)" size="sm" />
                    <span
                      class="tb-name"
                      :class="{ 'tb-name--deleted': isDispatchSessionDeleted(b) }"
                      :title="b.agentEntityId ? `${b.agentName} (${b.agentEntityId})` : b.agentName"
                    >
                      {{ b.agentName }}
                    </span>
                  </div>
                  <div class="tb-status-wrap">
                    <span
                      v-if="isDispatchSessionDeleted(b)"
                      class="tb-deleted-badge mono"
                      :title="b.agentEntityId ? `Session ${b.agentEntityId} was deleted` : 'Session was deleted'"
                    >
                      deleted
                    </span>
                    <span v-else-if="b.status === 'chewing'" class="tb-chewing-badge mono">
                      <span class="chew-bars" aria-hidden="true">
                        <span /><span /><span />
                      </span>
                      {{ formatElapsed(b.createdAt) }}
                    </span>
                    <span v-else-if="b.status === 'error'" class="tb-err-badge mono">error</span>
                    <span v-else class="tb-done-badge mono">{{ b.actionSummary || 'Replied' }}</span>
                    <button
                      type="button"
                      class="tb-resolve-btn"
                      title="Resolve bubble"
                      @click="resolveBubble(b)"
                    >
                      <svg viewBox="0 0 14 14" width="12" height="12" fill="none">
                        <path d="M3 7.2l2.6 2.6L11 4.2" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
                      </svg>
                    </button>
                  </div>
                </div>
                <div class="tb-excerpt">"{{ b.excerpt.slice(0, 90) }}{{ b.excerpt.length > 90 ? '…' : '' }}"</div>
                <div v-if="b.extraNote" class="tb-note">Note: {{ b.extraNote }}</div>
                <div v-if="!isDispatchSessionDeleted(b) && b.status === 'chewing'" class="tb-chew-line">
                  {{ b.liveActivity || 'Chewing on selection…' }}
                </div>
                <div
                  v-else-if="b.responseText"
                  class="tb-reply md-prose"
                  :class="{ 'tb-reply--clamped': !b.expanded && b.responseText.length > 260 }"
                  v-html="renderMarkdown(b.responseText)"
                />
                <div v-else-if="isDispatchSessionDeleted(b)" class="tb-deleted-note">
                  Session was deleted before replying.
                </div>
                <div class="tb-foot">
                  <form class="tb-reply-form" @submit.prevent="sendBubbleFollowUp(b)">
                    <input
                      v-model="bubbleReplyDrafts[b.id]"
                      type="text"
                      class="tb-reply-input"
                      :placeholder="isDispatchSessionDeleted(b) ? 'Session deleted' : 'Follow up…'"
                      :disabled="bubbleSendingReply[b.id] || isDispatchSessionDeleted(b)"
                    />
                  </form>
                  <button
                    v-if="isDispatchSessionDeleted(b)"
                    type="button"
                    class="tb-mini-btn"
                    title="Original session was deleted — send to another session"
                    @click="reDispatchBubble(b)"
                  >
                    Re-send
                  </button>
                  <button
                    v-else
                    type="button"
                    class="tb-mini-btn"
                    title="Open session in Workspace"
                    @click="openBubbleSession(b)"
                  >
                    Open
                  </button>
                </div>
              </article>
            </div>
          </template>

          <!-- Presentation Deck (.deck.json) -->
          <template v-else-if="isActiveDeck">
            <AePresentationDeck
              ref="projectsDeckRef"
              :key="activeBoardViewportKey || activeNotePath"
              :model-value="activeDeckModelValue"
              :deck-title="activeNoteTitle"
              @update:model-value="handleBoardChange"
              @exported="handleProjectsDeckExported"
              @dispatch-selection="handleBoardDispatchSelection"
            />
          </template>

          <template v-else>

          <!-- Mode A (Default): Obsidian Live-Preview Single Page with Connected Margin Bubbles -->
          <div
            v-if="!rawSourceMode"
            ref="pageRef"
            class="obsidian-page-scroll"
            @mousedown="handlePageMouseDown($event)"
            @mouseup="handlePageMouseUp($event)"
            @click.self="handleCanvasEmptyClick($event)"
          >
            <div
              ref="stageRef"
              class="obsidian-stage"
              :class="{ 'obsidian-stage--with-bubbles': activeNoteBubbles.length > 0 }"
              @click.self="handleCanvasEmptyClick($event)"
            >
              <!-- Curved SVG Connectors from Selected Lines -> Live Bubbles -->
              <svg
                v-if="bubbleConnectors.length > 0"
                class="bubble-connectors-svg"
                :width="stageSvgSize.width"
                :height="stageSvgSize.height"
                aria-hidden="true"
              >
                <g
                  v-for="conn in bubbleConnectors"
                  :key="conn.id"
                  :class="[
                    `bc--${conn.status}`,
                    { 'bc--hovered': hoveredBubbleId === conn.id },
                  ]"
                >
                  <path :d="conn.d" fill="none" class="bc-path" />
                  <circle :cx="conn.x1" :cy="conn.y1" r="3.5" class="bc-dot bc-dot--start" />
                  <circle :cx="conn.x2" :cy="conn.y2" r="3" class="bc-dot bc-dot--end" />
                </g>
              </svg>

              <div ref="docElRef" class="obsidian-doc" @click.self="handleCanvasEmptyClick($event)">
                <div class="doc-header-row">
                  <h1 class="doc-title">{{ activeNoteTitle }}</h1>
                  <button
                    v-if="!activeContent.trim()"
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="insertTemplate"
                  >
                    + Template
                  </button>
                </div>

                <AeObsidianEditor
                  ref="obsidianEditorRef"
                  :model-value="activeContent"
                  :doc-key="activeNotePath"
                  :collab-room-id="activeCollabNoteRoom"
                  :block-class="projectsBlockClass"
                  :intercept-space-on-selection="true"
                  @update:model-value="handleObsidianModelUpdate"
                  @textarea-select="(p) => handleTextareaSelect(p.el, p.blockIdx >= 0 ? charOffsetForBlock(p.blockIdx) : 0, p.event)"
                  @selection-shortcut="handleObsidianSelectionShortcut"
                  @dispatch-selection="handleBoardDispatchSelection"
                />
              </div>

              <!-- Connected Margin Bubbles Column -->
              <aside
                v-if="activeNoteBubbles.length > 0"
                ref="marginColRef"
                class="bubble-margin-col"
                aria-label="Live agent feedback bubbles"
              >
                <article
                  v-for="b in activeNoteBubbles"
                  :key="b.id"
                  :data-bubble-id="b.id"
                  class="thread-bubble"
                  :class="[
                    `thread-bubble--${isDispatchSessionDeleted(b) ? 'deleted' : (b.status || 'replied')}`,
                    { 'thread-bubble--positioned': bubbleTopById[b.id] !== undefined },
                  ]"
                  :style="
                    bubbleTopById[b.id] !== undefined
                      ? { top: `${bubbleTopById[b.id]}px` }
                      : undefined
                  "
                  @mouseenter="hoveredBubbleId = b.id"
                  @mouseleave="hoveredBubbleId = null"
                >
                  <div class="tb-head">
                    <div class="tb-agent">
                      <AeProviderLogo :provider="providerForRuntime(b.runtime)" size="sm" />
                      <span
                        class="tb-name"
                        :class="{ 'tb-name--deleted': isDispatchSessionDeleted(b) }"
                        :title="b.agentEntityId ? `${b.agentName} (${b.agentEntityId})` : b.agentName"
                      >
                        {{ b.agentName }}
                      </span>
                    </div>
                    <div class="tb-status-wrap">
                      <span
                        v-if="isDispatchSessionDeleted(b)"
                        class="tb-deleted-badge mono"
                        :title="b.agentEntityId ? `Session ${b.agentEntityId} was deleted` : 'Session was deleted'"
                      >
                        deleted
                      </span>
                      <span v-else-if="b.status === 'chewing'" class="tb-chewing-badge mono">
                        <span class="chew-bars" aria-hidden="true">
                          <span /><span /><span />
                        </span>
                        {{ formatElapsed(b.createdAt) }}
                      </span>
                      <span v-else-if="b.status === 'error'" class="tb-err-badge mono">error</span>
                      <span v-else class="tb-done-badge mono">{{ b.actionSummary || 'Replied' }}</span>
                      <button
                        type="button"
                        class="tb-resolve-btn"
                        title="Resolve bubble"
                        @click="resolveBubble(b)"
                      >
                        <svg viewBox="0 0 14 14" width="12" height="12" fill="none">
                          <path d="M3 7.2l2.6 2.6L11 4.2" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
                        </svg>
                      </button>
                    </div>
                  </div>

                  <div class="tb-excerpt">
                    <span v-if="b.anchorOrphaned" class="tb-orphan-tag mono">removed</span>
                    "{{ b.excerpt.slice(0, 88) }}{{ b.excerpt.length > 88 ? '…' : '' }}"
                  </div>
                  <div v-if="b.extraNote" class="tb-note">Note: {{ b.extraNote }}</div>

                  <div v-if="!isDispatchSessionDeleted(b) && b.status === 'needs_input'" class="tb-perm-box">
                    <div class="tb-perm-title">Permission needed</div>
                    <div class="tb-perm-text">{{ b.pendingPromptText || 'Session is waiting for approval in terminal.' }}</div>
                    <div class="tb-perm-actions">
                      <button
                        type="button"
                        class="ae-btn ae-btn--primary ae-btn--sm"
                        @click="respondBubblePermission(b, 'allow')"
                      >
                        Allow
                      </button>
                      <button
                        type="button"
                        class="ae-btn ae-btn--sm"
                        @click="respondBubblePermission(b, 'always')"
                      >
                        Always
                      </button>
                      <button
                        type="button"
                        class="ae-btn ae-btn--ghost ae-btn--sm"
                        @click="respondBubblePermission(b, 'deny')"
                      >
                        Deny
                      </button>
                    </div>
                  </div>

                  <div v-else-if="!isDispatchSessionDeleted(b) && b.status === 'chewing'" class="tb-chew-line">
                    <span class="chew-dot" />
                    <span>{{ b.liveActivity || 'Chewing on selection…' }}</span>
                  </div>

                  <template v-else-if="b.responseText">
                    <div
                      class="tb-reply md-prose"
                      :class="{ 'tb-reply--clamped': !b.expanded && b.responseText.length > 260 }"
                      v-html="renderMarkdown(b.responseText)"
                    />
                    <button
                      v-if="b.responseText.length > 260"
                      type="button"
                      class="tb-more-btn"
                      @click="
                        b.expanded = !b.expanded;
                        nextTick(recomputeBubbleLayout);
                      "
                    >
                      {{ b.expanded ? 'Show less' : 'Show full response' }}
                    </button>
                  </template>

                  <div v-else-if="isDispatchSessionDeleted(b)" class="tb-deleted-note">
                    Session was deleted before replying.
                  </div>

                  <div class="tb-foot">
                    <form class="tb-reply-form" @submit.prevent="sendBubbleFollowUp(b)">
                      <input
                        v-model="bubbleReplyDrafts[b.id]"
                        type="text"
                        class="tb-reply-input"
                        :placeholder="isDispatchSessionDeleted(b) ? 'Session deleted' : 'Follow up…'"
                        :disabled="bubbleSendingReply[b.id] || isDispatchSessionDeleted(b)"
                      />
                    </form>
                    <button
                      v-if="b.responseText"
                      type="button"
                      class="tb-mini-btn"
                      title="Insert response as blockquote under these lines"
                      @click="insertBubbleReplyIntoNote(b)"
                    >
                      Insert
                    </button>
                    <button
                      v-if="isDispatchSessionDeleted(b)"
                      type="button"
                      class="tb-mini-btn"
                      title="Original session was deleted — send to another session"
                      @click="reDispatchBubble(b)"
                    >
                      Re-send
                    </button>
                    <button
                      v-else
                      type="button"
                      class="tb-mini-btn"
                      title="Open session in Workspace"
                      @click="openBubbleSession(b)"
                    >
                      Open
                    </button>
                  </div>
                </article>
              </aside>
            </div>
          </div>

          <!-- Mode B (Optional): Raw Full-File Markdown Source -->
          <div v-else class="obsidian-page-scroll">
            <div class="obsidian-doc">
              <div class="doc-header-row">
                <h1 class="doc-title">{{ activeNoteTitle }}</h1>
              </div>
              <textarea
                ref="sourceEditorRef"
                :value="activeContent"
                class="raw-source-textarea"
                @input="
                  activeContent = ($event.target as HTMLTextAreaElement).value;
                  scheduleSave(activeContent);
                "
                @select="handleTextareaSelect($event.target as HTMLTextAreaElement, 0)"
                @mouseup.stop="handleTextareaSelect($event.target as HTMLTextAreaElement, 0, $event)"
                @keyup="handleTextareaSelect($event.target as HTMLTextAreaElement, 0, $event)"
              />
            </div>
          </div>
          </template>
        </div>

        <div
          v-if="rightRailTab !== 'none'"
          class="runs-mobile-scrim"
          aria-hidden="true"
          @click="rightRailTab = 'none'"
        />
        <!-- Collapsible Right Rail: Version History (with Session Diffs & Restore) OR Dispatched Runs -->
        <Transition name="ae-drawer">
          <aside v-if="rightRailTab !== 'none'" class="runs-rail" aria-label="Note history and runs">
            <!-- Tab A: Version History & Session Edits -->
            <template v-if="rightRailTab === 'history'">
              <div class="runs-rail__head">
                <div>
                  <div class="overline">Version History</div>
                  <div class="muted" style="font-size: 11.5px; margin-top: 2px">
                    See what sessions edited · restore or undo anytime
                  </div>
                </div>
                <div style="display: flex; align-items: center; gap: 4px">
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    :disabled="loadingHistory"
                    @click="fetchNoteHistory"
                  >
                    {{ loadingHistory ? '…' : 'Refresh' }}
                  </button>
                  <button
                    type="button"
                    class="ae-icon-btn"
                    aria-label="Close history"
                    @click="rightRailTab = 'none'"
                  >
                    <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                      <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                    </svg>
                  </button>
                </div>
              </div>

              <div class="runs-rail__body">
                <div v-if="historyItems.length === 0" class="quiet-runs-empty">
                  Versions appear automatically as you write or as sessions edit this note.
                </div>

                <div v-else class="runs-list">
                  <article
                    v-for="(v, vIdx) in historyItems"
                    :key="v.version_id"
                    class="run-card version-card"
                    :class="{ 'version-card--session': v.author_kind === 'session' }"
                  >
                    <div
                      class="version-head"
                      @click="
                        expandedVersionId =
                          expandedVersionId === v.version_id ? null : v.version_id
                      "
                    >
                      <div class="run-agent">
                        <AeProviderLogo
                          v-if="v.author_kind === 'session'"
                          :provider="providerForRuntime(v.runtime || v.author_label)"
                          size="sm"
                        />
                        <span
                          v-else
                          class="author-dot"
                          :class="`author-dot--${v.author_kind}`"
                        />
                        <div style="min-width: 0">
                          <div class="run-agent__name">
                            <span :class="{ 'tb-name--deleted': v.author_kind === 'session' && isSessionIdDeleted(v.session_id) }">
                              {{ v.author_label }}
                            </span>
                            <span
                              v-if="v.author_kind === 'session' && isSessionIdDeleted(v.session_id)"
                              class="tb-deleted-badge mono"
                              style="margin-left: 5px; font-size: 9.5px"
                              :title="`Session ${v.session_id} was deleted`"
                            >
                              deleted
                            </span>
                            <span v-if="vIdx === 0" class="ae-pill ae-pill--emerald" style="margin-left: 5px; font-size: 9.5px">
                              Current
                            </span>
                          </div>
                          <div class="run-agent__sec">{{ v.summary }}</div>
                        </div>
                      </div>

                      <div class="version-stats mono">
                        <span v-if="v.added_lines > 0" class="diff-stat-add">+{{ v.added_lines }}</span>
                        <span v-if="v.removed_lines > 0" class="diff-stat-del">-{{ v.removed_lines }}</span>
                      </div>
                    </div>

                    <!-- Expandable Line-by-Line Diff -->
                    <div
                      v-if="expandedVersionId === v.version_id && v.diff_lines.length > 0"
                      class="diff-box mono"
                    >
                      <div
                        v-for="(line, lIdx) in v.diff_lines.slice(0, 80)"
                        :key="lIdx"
                        class="diff-line"
                        :class="`diff-line--${line.kind}`"
                      >
                        <span class="diff-sign">
                          {{ line.kind === 'add' ? '+' : line.kind === 'del' ? '-' : ' ' }}
                        </span>
                        <span class="diff-text">{{ line.text || ' ' }}</span>
                      </div>
                    </div>

                    <div class="run-card__foot">
                      <span class="muted mono" style="font-size: 10.5px">
                        {{ new Date(v.created_at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' }) }}
                      </span>
                      <div style="display: flex; gap: 4px">
                        <button
                          v-if="v.author_kind === 'session' && v.session_id && !isSessionIdDeleted(v.session_id)"
                          type="button"
                          class="ae-btn ae-btn--ghost ae-btn--sm"
                          @click="openHistorySession(v.session_id)"
                        >
                          Session
                        </button>
                        <button
                          v-if="v.diff_lines.length > 0"
                          type="button"
                          class="ae-btn ae-btn--ghost ae-btn--sm"
                          @click="
                            expandedVersionId =
                              expandedVersionId === v.version_id ? null : v.version_id
                          "
                        >
                          {{ expandedVersionId === v.version_id ? 'Hide diff' : 'Diff' }}
                        </button>
                        <button
                          v-if="vIdx > 0"
                          type="button"
                          class="ae-btn ae-btn--sm"
                          :disabled="undoing"
                          @click="handleRestoreVersion(v)"
                        >
                          Restore
                        </button>
                      </div>
                    </div>
                  </article>
                </div>
              </div>
            </template>

            <!-- Tab B: Dispatched Runs -->
            <template v-else>
              <div class="runs-rail__head">
                <div>
                  <div class="overline">Dispatched From Note</div>
                  <div class="muted" style="font-size: 11.5px; margin-top: 2px">
                    {{ noteDispatches.length }} sent · sessions can edit this file directly
                  </div>
                </div>
                <button
                  type="button"
                  class="ae-icon-btn"
                  aria-label="Close runs"
                  @click="rightRailTab = 'none'"
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                    <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                  </svg>
                </button>
              </div>

              <div class="runs-rail__body">
                <div v-if="noteDispatches.length === 0" class="quiet-runs-empty">
                  Highlight any line or section and click <strong>Work on selection</strong> (or press
                  <span class="kbd">⌘↵</span>) to update an existing session or start a new one.
                </div>

                <TransitionGroup v-else name="ae-list" tag="div" class="runs-list">
                  <article
                    v-for="d in noteDispatches"
                    :key="d.id"
                    class="run-card"
                    :class="{ 'run-card--deleted': isDispatchSessionDeleted(d) }"
                  >
                    <div class="run-card__top">
                      <div class="run-agent">
                        <AeProviderLogo :provider="providerForRuntime(d.runtime)" size="sm" />
                        <div style="min-width: 0">
                          <div
                            class="run-agent__name"
                            :class="{ 'tb-name--deleted': isDispatchSessionDeleted(d) }"
                            :title="d.agentEntityId ? `${d.agentName} (${d.agentEntityId})` : d.agentName"
                          >
                            {{ d.agentName }}
                          </div>
                          <div class="run-agent__sec">
                            {{
                              isDispatchSessionDeleted(d)
                                ? 'Session deleted'
                                : d.targetType === 'existing'
                                  ? 'Updated session'
                                  : 'New session'
                            }}{{ d.sectionHeading ? ` · ${d.sectionHeading}` : '' }}
                          </div>
                        </div>
                      </div>
                      <span
                        v-if="isDispatchSessionDeleted(d)"
                        class="tb-deleted-badge mono"
                        :title="d.agentEntityId ? `Session ${d.agentEntityId} was deleted` : 'Session was deleted'"
                      >
                        deleted
                      </span>
                      <AeStatusBadge
                        v-else
                        :value="liveAgentForDispatch(d)?.status ?? 'working'"
                        variant="entity"
                      />
                    </div>
                    <p class="run-excerpt">{{ d.excerpt }}</p>
                    <div class="run-card__foot">
                      <span class="muted mono" style="font-size: 10.5px">
                        {{ new Date(d.createdAt).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) }}
                      </span>
                      <button
                        v-if="isDispatchSessionDeleted(d)"
                        type="button"
                        class="ae-btn ae-btn--ghost ae-btn--sm"
                        title="Original session was deleted — send to another session"
                        @click="reDispatchBubble(d)"
                      >
                        Re-send →
                      </button>
                      <button
                        v-else
                        type="button"
                        class="ae-btn ae-btn--ghost ae-btn--sm"
                        @click="openBubbleSession(d)"
                      >
                        Open Session →
                      </button>
                    </div>
                  </article>
                </TransitionGroup>
              </div>
            </template>
          </aside>
        </Transition>
      </div>

      <!-- Calm Bottom Statusbar -->
      <footer class="sdd-statusbar">
        <div class="status-left">
          <template v-if="isActiveBoard">
            <span class="mono muted">
              {{ boardStats.nodes }} item{{ boardStats.nodes === 1 ? '' : 's' }}
            </span>
            <span v-if="boardStats.connectors > 0" class="mono muted">
              · {{ boardStats.connectors }} link{{ boardStats.connectors === 1 ? '' : 's' }}
            </span>
            <span v-if="boardStats.strokes > 0" class="mono muted">
              · {{ boardStats.strokes }} stroke{{ boardStats.strokes === 1 ? '' : 's' }}
            </span>
          </template>
          <template v-else>
            <span class="mono muted">{{ wordCount }} words</span>
            <span v-if="checklistStats.total > 0" class="mono muted">
              · {{ checklistStats.done }}/{{ checklistStats.total }} checked
            </span>
          </template>
          <span class="muted">
            ·
            {{
              saveState === 'saving'
                ? 'Saving…'
                : saveState === 'offline'
                  ? 'Saved locally'
                  : 'Synced to disk'
            }}
          </span>
        </div>

        <div class="status-right">
          <button
            v-if="!isActiveBoard && selectedText"
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @mousedown.prevent.stop="openDispatchModal()"
          >
            Send {{ selectedWordCount }} word{{ selectedWordCount === 1 ? '' : 's' }} to Session
            <span class="mono" style="opacity: 0.85">⌘↵</span>
          </button>
        </div>
      </footer>
    </div>

    <!-- Closed-Loop Agent Dispatch Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div v-if="showDispatchModal" class="ae-scrim" @click.self="showDispatchModal = false">
          <form class="ae-modal dispatch-modal" @submit.prevent="submitDispatch">
            <div class="ae-section-header">
              <div>
                <h2 style="margin: 0; font-size: 16px; font-weight: 650">
                  {{
                    dispatchForm.targetMode === 'existing'
                      ? 'Update Session with Selection'
                      : 'Start New Session on Selection'
                  }}
                </h2>
                <div class="muted mono" style="font-size: 11px; margin-top: 3px">
                  {{ activeAbsPath || activeNotePath }}
                </div>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showDispatchModal = false"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
              </button>
            </div>

            <div class="dispatch-body">
              <div class="ae-field">
                <label class="ae-label">Selected Spec Excerpt</label>
                <textarea
                  v-model="dispatchForm.excerpt"
                  class="ae-textarea mono excerpt-textarea"
                  required
                />
              </div>

              <div class="ae-segmented" style="align-self: flex-start">
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': dispatchForm.targetMode === 'existing' }"
                  :disabled="projectAgents.length === 0"
                  @click="dispatchForm.targetMode = 'existing'"
                >
                  Update Existing Session ({{ projectAgents.length }})
                </button>
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': dispatchForm.targetMode === 'spawn' }"
                  @click="dispatchForm.targetMode = 'spawn'"
                >
                  Start New Session
                </button>
              </div>

              <template v-if="dispatchForm.targetMode === 'spawn'">
                <div class="runtime-cards">
                  <button
                    v-for="rt in RUNTIME_CHOICES"
                    :key="rt.id"
                    type="button"
                    class="runtime-card"
                    :class="{ 'runtime-card--active': dispatchForm.runtime === rt.id }"
                    @click="dispatchForm.runtime = rt.id"
                  >
                    <AeProviderLogo :provider="rt.provider" :name="rt.label" size="sm" />
                    <div class="runtime-card__text">
                      <span class="runtime-card__label">{{ rt.label }}</span>
                      <span class="mono muted" style="font-size: 10.5px">{{ rt.id }}</span>
                    </div>
                  </button>
                </div>

                <div class="ae-field">
                  <label class="ae-label">Agent Session Name</label>
                  <input
                    v-model="dispatchForm.agentName"
                    type="text"
                    class="ae-input mono"
                    placeholder="spec-task"
                    required
                  />
                </div>
              </template>

              <div v-else class="agent-pick-list">
                <button
                  v-for="ag in projectAgents"
                  :key="ag.entity_id"
                  type="button"
                  class="agent-pick-row"
                  :class="{ 'agent-pick-row--active': dispatchForm.existingAgentId === ag.entity_id }"
                  @click="dispatchForm.existingAgentId = ag.entity_id"
                >
                  <AeProviderLogo :provider="providerForRuntime(formatKind(ag.runtime))" size="sm" />
                  <div style="min-width: 0; flex: 1; text-align: left">
                    <div style="font-weight: 600; font-size: 13px">
                      {{ ag.clawtree_session || ag.entity_id }}
                    </div>
                    <div class="mono muted" style="font-size: 11px">
                      {{ formatKind(ag.runtime) }} · {{ ag.role }}
                    </div>
                  </div>
                  <AeStatusBadge :value="ag.status" variant="entity" />
                </button>
              </div>

              <div class="ae-field">
                <label class="ae-label">Extra Guidance (Optional)</label>
                <input
                  v-model="dispatchForm.extraInstruction"
                  type="text"
                  class="ae-input"
                  placeholder="e.g. Check the box when done, write unit tests…"
                />
              </div>

              <label class="ctx-check">
                <input v-model="dispatchForm.includeContext" type="checkbox" />
                <span>Share disk file path, notes vault folder &amp; `notes.*` API with agent</span>
              </label>

              <div style="display: flex; justify-content: flex-end; gap: 8px; margin-top: 4px">
                <button type="button" class="ae-btn" @click="showDispatchModal = false">Cancel</button>
                <button type="submit" class="ae-btn ae-btn--primary" :disabled="dispatching">
                  {{
                    dispatching
                      ? 'Updating session…'
                      : dispatchForm.targetMode === 'existing'
                        ? `Update "${selectedExistingAgent?.clawtree_session || 'Session'}"`
                        : 'Start New Session'
                  }}
                </button>
              </div>
            </div>
          </form>
        </div>
      </Transition>
    </Teleport>

    <AeNoteDeleteModal
      :target="pendingDeleteEntry"
      :entries="entries"
      :deleting="deletingEntry"
      :error-msg="deleteEntryError"
      @cancel="cancelDeleteEntry"
      @confirm="confirmDeleteEntry"
    />
  </div>
</template>

<style scoped>
.obsidian-shell {
  height: 100%;
  display: flex;
  background: var(--ae-bg-canvas);
  overflow: hidden;
}

/* Left Obsidian Folder & Notes Vault Sidebar */
.vault-rail {
  width: 242px;
  flex-shrink: 0;
  background: var(--ae-bg-rail);
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.vault-mobile-scrim,
.runs-mobile-scrim {
  display: none;
}

@media (max-width: 959px) {
  .vault-mobile-scrim,
  .runs-mobile-scrim {
    display: block;
    position: fixed;
    inset: 0;
    z-index: 47;
    background: var(--ae-bg-overlay);
  }

  .vault-rail {
    position: fixed;
    top: calc(50px + var(--ae-safe-top, env(safe-area-inset-top, 0px)));
    left: 0;
    bottom: calc(var(--ae-bottom-nav-height) + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
    width: min(296px, 84vw);
    z-index: 48;
    box-shadow: var(--ae-shadow-popover);
  }

  .runs-rail {
    position: fixed;
    top: calc(50px + var(--ae-safe-top, env(safe-area-inset-top, 0px)));
    right: 0;
    bottom: calc(var(--ae-bottom-nav-height) + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
    width: min(320px, 88vw);
    z-index: 48;
    box-shadow: var(--ae-shadow-popover);
  }

  .sdd-topbar {
    padding: 6px 10px;
    gap: 6px;
  }

  .fmt-group {
    display: none;
  }

  .sdd-statusbar {
    padding: 6px 10px;
    gap: 6px;
  }

  .obsidian-page-scroll {
    padding: 12px 14px 48px;
  }

  .doc-title {
    font-size: 20px;
  }

  .selection-bar {
    position: fixed;
    left: 10px !important;
    right: 10px;
    top: auto !important;
    bottom: calc(var(--ae-bottom-nav-height) + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)) + 10px);
    transform: none !important;
    max-width: none;
    flex-wrap: wrap;
    justify-content: center;
    z-index: 65;
  }

  .selection-bar kbd,
  .selection-bar .sel-kbd,
  .selection-bar .kbd-hint {
    display: none;
  }

  .quick-note-input {
    width: min(220px, 60vw);
    font-size: 16px;
  }

  .board-bubbles-stack {
    left: 10px;
    right: 10px;
    width: auto;
  }

  .vault-mini-btn {
    width: 34px;
    height: 34px;
  }

  .tb-resolve-btn {
    width: 30px;
    height: 30px;
  }

  .tb-mini-btn {
    height: 30px;
    padding: 0 9px;
  }

  .default-picker-menu,
  .sync-export-menu {
    max-width: calc(100vw - 24px);
    min-width: 200px;
  }
}

.vault-rail__head {
  padding: 12px 12px 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.vault-title-group {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.vault-proj-name {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vault-head-btns {
  display: flex;
  gap: 2px;
}

.vault-mini-btn {
  width: 26px;
  height: 26px;
}

.vault-create-form {
  padding: 8px 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.vault-create-hint {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

.vault-deck-mode-row {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 4px;
}

.vault-deck-mode-btn {
  height: 24px;
  padding: 0 6px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-base);
  color: var(--ae-text-secondary);
  font-size: 10.5px;
  font-weight: 550;
  cursor: pointer;
}

.vault-deck-mode-btn.is-active {
  border-color: var(--ae-accent-primary);
  color: var(--ae-text-primary);
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, var(--ae-bg-base));
}

.tree-deck-icon {
  color: var(--ae-emerald-fg, #34d399);
  flex-shrink: 0;
}

.tree-deck-badge {
  color: var(--ae-emerald-fg, #34d399);
  background: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 14%, transparent);
}

.vault-create-root-btn {
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  border-radius: 4px;
  padding: 1px 5px;
  font-size: 10px;
  cursor: pointer;
}

.vault-create-root-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.vault-create-input {
  min-height: 28px;
  padding: 4px 8px;
  font-size: 12px;
}

.vault-tree {
  flex: 1;
  overflow-y: auto;
  padding: 8px 6px;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.tree-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 6px 8px;
  border-radius: 6px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  user-select: none;
  transition: background-color var(--ae-duration-instant) var(--ae-ease-standard);
}

.tree-drag-grip {
  flex-shrink: 0;
  opacity: 0;
  color: var(--ae-text-muted);
  cursor: grab;
  transition: opacity 0.12s ease;
}

.tree-row:hover .tree-drag-grip,
.tree-row--dragging .tree-drag-grip {
  opacity: 0.65;
}

.tree-row--dragging .tree-drag-grip {
  cursor: grabbing;
}

.tree-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.tree-row--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.tree-row--folder-selected {
  color: var(--ae-text-primary);
}

.tree-row--dragging {
  opacity: 0.42;
}

.tree-row--drop-target {
  background: var(--ae-accent-primary-soft) !important;
  color: var(--ae-accent-primary) !important;
  box-shadow: inset 0 0 0 1.5px var(--ae-accent-primary);
}

.tree-row--drop-before::before,
.tree-row--drop-after::after {
  content: '';
  position: absolute;
  left: 8px;
  right: 8px;
  height: 2px;
  border-radius: 2px;
  background: var(--ae-accent-primary);
  pointer-events: none;
  z-index: 3;
}

.tree-row--drop-before::before {
  top: -1px;
}

.tree-row--drop-after::after {
  bottom: -1px;
}

.vault-tree--drop-root {
  box-shadow: inset 0 0 0 1.5px var(--ae-accent-border);
  background: color-mix(in srgb, var(--ae-accent-primary-soft) 35%, transparent);
}

.vault-root-drop-bar {
  margin-top: 6px;
  padding: 6px 10px;
  border-radius: 6px;
  border: 1px dashed var(--ae-border-default);
  color: var(--ae-text-muted);
  font-size: 11px;
  text-align: center;
  transition: border-color 0.12s ease, background-color 0.12s ease, color 0.12s ease;
}

.vault-root-drop-bar.is-active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.tree-chev {
  color: var(--ae-text-muted);
  flex-shrink: 0;
  transition: transform 160ms var(--ae-ease-out-expo);
}

.tree-chev--open {
  transform: rotate(90deg);
}

.tree-folder-icon {
  color: var(--ae-accent-primary);
  opacity: 0.85;
  flex-shrink: 0;
}

.tree-file-icon {
  opacity: 0.65;
  flex-shrink: 0;
}

.tree-board-icon {
  color: var(--ae-violet-fg);
  opacity: 0.9;
  flex-shrink: 0;
}

.tree-board-badge {
  font-size: 9.5px;
  font-weight: 600;
  line-height: 1;
  padding: 2px 5px;
  border-radius: 999px;
  color: var(--ae-violet-fg);
  background: var(--ae-violet-bg);
  border: 1px solid var(--ae-violet-border);
  text-transform: lowercase;
  flex-shrink: 0;
}

.tree-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tree-label--folder {
  font-weight: 550;
}

.tree-more-btn {
  opacity: 0;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border-radius: 5px;
  cursor: pointer;
  flex-shrink: 0;
  transition: opacity var(--ae-duration-instant) ease, background var(--ae-duration-instant) ease,
    color var(--ae-duration-instant) ease;
}

.tree-row:hover .tree-more-btn,
.tree-row:focus-within .tree-more-btn {
  opacity: 1;
}

@media (hover: none), (pointer: coarse) {
  .tree-more-btn {
    opacity: 0.72;
    width: 26px;
    height: 26px;
  }
}

@media (max-width: 760px) {
  .vault-create-input,
  .excerpt-textarea,
  .tb-reply-input {
    font-size: 16px !important;
  }
}

.tree-more-btn:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.vault-foot {
  padding: 8px 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.vault-path-btn {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  cursor: pointer;
  transition: all var(--ae-duration-fast) ease;
}

.vault-path-btn:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.vault-path-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* Main Obsidian Editor Column */
.obsidian-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.sdd-topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 7px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-rail);
  flex-shrink: 0;
  flex-wrap: wrap;
}

.topbar-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.active-path-crumb {
  font-size: 12px;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sdd-controls {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.fmt-group {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.fmt-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  min-width: 27px;
  height: 25px;
  padding: 0 6px;
  border-radius: 5px;
  font-size: 11.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.fmt-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.run-count {
  font-size: 10.5px;
  padding: 0 5px;
  border-radius: var(--ae-radius-full);
  background: rgba(255, 255, 255, 0.14);
}

.sdd-body {
  flex: 1;
  min-height: 0;
  display: flex;
  overflow: hidden;
}

.sdd-canvas-wrap {
  position: relative;
  flex: 1;
  min-width: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.obsidian-page-scroll {
  flex: 1;
  overflow-y: auto;
  padding: 32px clamp(24px, 6vw, 72px) 72px;
}

.obsidian-doc {
  max-width: 780px;
  width: 100%;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
}

.doc-header-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 18px;
}

.doc-title {
  margin: 0;
  font-size: 28px;
  font-weight: 700;
  letter-spacing: -0.03em;
  color: var(--ae-text-primary);
}

/* Live-Preview Obsidian Blocks */
.live-blocks {
  display: flex;
  flex-direction: column;
}

.live-block {
  position: relative;
}

.live-block--editing {
  /* Pure seamless notepad feel — no highlight box or blue stripe */
}

.block-input {
  width: 100%;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: var(--ae-font-sans);
  font-size: 14.5px;
  line-height: 1.65;
  padding: 3px 0;
  resize: none;
  outline: none;
  overflow: hidden;
  display: block;
}

.block-input--h1 {
  font-size: 24px;
  font-weight: 700;
  letter-spacing: -0.03em;
  line-height: 1.3;
  padding: 6px 0;
}

.block-input--h2 {
  font-size: 19px;
  font-weight: 650;
  letter-spacing: -0.02em;
  line-height: 1.35;
  padding: 6px 0;
}

.block-input--h3 {
  font-size: 16px;
  font-weight: 650;
  line-height: 1.4;
  padding: 4px 0;
}

.block-input--code {
  font-family: var(--ae-font-mono);
  font-size: 12.5px;
  line-height: 1.55;
  background: var(--ae-term-bg);
  color: var(--ae-term-fg);
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  margin: 6px 0;
}

.block-input--task,
.block-input--quote {
  font-family: var(--ae-font-mono);
  font-size: 13.5px;
}

.block-rendered {
  cursor: text;
  min-height: 24px;
  padding: 2px 0;
}

.block-empty-line {
  min-height: 22px;
  line-height: 22px;
}

.block-placeholder {
  color: var(--ae-text-muted);
  font-size: 14px;
  opacity: 0.72;
}

.obsidian-tail {
  min-height: 220px;
  cursor: text;
}

.raw-source-textarea {
  width: 100%;
  min-height: 62vh;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: var(--ae-font-mono);
  font-size: 13.5px;
  line-height: 1.75;
  resize: none;
  outline: none;
}

/* Rendered Obsidian Markdown Typography */
.md-prose {
  font-size: 14.5px;
  line-height: 1.68;
  color: var(--ae-text-primary);
}

.md-prose :deep(.md-h1) {
  font-size: 24px;
  font-weight: 700;
  letter-spacing: -0.03em;
  margin: 8px 0 6px;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.md-prose :deep(.md-h2) {
  font-size: 19px;
  font-weight: 650;
  letter-spacing: -0.02em;
  margin: 12px 0 4px;
}

.md-prose :deep(.md-h3) {
  font-size: 16px;
  font-weight: 650;
  margin: 10px 0 4px;
}

.md-prose :deep(.md-h4) {
  font-size: 14px;
  font-weight: 650;
  margin: 8px 0 2px;
  color: var(--ae-text-secondary);
}

.md-prose :deep(.md-p) {
  margin: 0;
}

.md-prose :deep(.md-ul),
.md-prose :deep(.md-ol) {
  margin: 0;
  padding-left: 22px;
}

.md-prose :deep(.md-task-list) {
  list-style: none;
  margin: 0;
  padding: 0;
}

.md-prose :deep(.md-task-item) {
  display: flex;
  align-items: flex-start;
  gap: 9px;
}

.md-prose :deep(.md-task-text) {
  flex: 1;
  min-height: 22px;
}

.md-prose :deep(.md-task-checkbox) {
  margin-top: 4px;
  width: 15px;
  height: 15px;
  accent-color: var(--ae-accent-primary);
  cursor: pointer;
  flex-shrink: 0;
}

.md-prose :deep(.md-task-item--done .md-task-text) {
  text-decoration: line-through;
  color: var(--ae-text-muted);
}

.md-prose :deep(.md-inline-code) {
  font-family: var(--ae-font-mono);
  font-size: 0.855em;
  font-weight: 400;
  line-height: 1.3;
  padding: 0.08em 0.34em;
  border-radius: 4px;
  background: var(--ae-md-code-bg);
  border: none;
  color: var(--ae-md-code-fg);
}

.md-prose :deep(.md-code-wrap) {
  margin: 6px 0;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-md-block-bg);
  overflow: hidden;
}

.md-prose :deep(.md-code-lang) {
  font-size: 10.5px;
  color: var(--ae-text-secondary);
  background: var(--ae-md-block-header);
  padding: 4px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  text-transform: uppercase;
  letter-spacing: 0.06em;
}

.md-prose :deep(.md-code-block) {
  margin: 0;
  padding: 11px 14px;
  overflow-x: auto;
  font-size: 12.5px;
  line-height: 1.55;
  color: var(--ae-md-block-fg);
}

.md-prose :deep(.md-quote) {
  margin: 4px 0;
  padding: 8px 14px;
  border-left: 3px solid var(--ae-md-quote-border);
  background: var(--ae-md-quote-bg);
  border-radius: 0 7px 7px 0;
  color: var(--ae-md-quote-fg);
}

.md-prose :deep(.md-hr) {
  border: none;
  border-top: 1px solid var(--ae-border-subtle);
  margin: 12px 0;
}

.md-prose :deep(.md-link) {
  color: var(--ae-accent-primary);
  text-decoration: underline;
  text-underline-offset: 2px;
}

/* Floating Selection-to-Agent Glassmorphic Pill */
.selection-bar {
  position: absolute;
  z-index: 40;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 7px 5px 5px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(22px) saturate(180%);
  -webkit-backdrop-filter: blur(22px) saturate(180%);
  border: 1px solid var(--ae-accent-border);
  box-shadow: var(--ae-shadow-popover), 0 0 24px -6px rgba(46, 139, 255, 0.38);
}

.sel-primary-btn {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  height: 30px;
  padding: 0 12px;
  border: none;
  border-radius: var(--ae-radius-full);
  background: var(--ae-accent-primary);
  color: #ffffff;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
}

.sel-primary-btn:hover {
  background: var(--ae-accent-primary-hover);
}

.sel-kbd {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.18);
}

.sel-divider {
  width: 1px;
  height: 18px;
  background: var(--ae-border-default);
}

.sel-quick-providers {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.sel-provider-btn {
  width: 28px;
  height: 28px;
  border: none;
  border-radius: 99px;
  background: transparent;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: transform var(--ae-duration-instant) var(--ae-ease-spring);
}

.sel-provider-btn:hover {
  background: var(--ae-bg-hover);
  transform: scale(1.1);
}

/* Right Dispatched Runs Rail */
.runs-rail {
  width: 330px;
  flex-shrink: 0;
  border-left: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-rail);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.runs-rail__head {
  padding: 14px 16px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
}

.runs-rail__body {
  flex: 1;
  overflow-y: auto;
  padding: 14px;
}

.quiet-runs-empty {
  padding: 15px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  line-height: 1.55;
}

.runs-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.run-card {
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-sm);
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.run-card__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.run-agent {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
}

.run-agent__name {
  font-size: 12.5px;
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.run-agent__sec {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.run-excerpt {
  margin: 0;
  font-size: 12px;
  color: var(--ae-text-secondary);
  line-height: 1.45;
  padding: 7px 9px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border-left: 2px solid var(--ae-accent-primary);
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.run-card__foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

/* Statusbar */
.sdd-statusbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 7px 14px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-rail);
  font-size: 11.5px;
  flex-shrink: 0;
  flex-wrap: wrap;
}

.status-left,
.status-right {
  display: flex;
  align-items: center;
  gap: 8px;
}

.status-hint {
  font-size: 11.5px;
}

/* Dispatch Modal */
.dispatch-modal {
  max-width: 560px;
}

.dispatch-body {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.excerpt-textarea {
  min-height: 88px;
  font-size: 12px;
}

.runtime-cards {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}

@media (max-width: 540px) {
  .runtime-cards {
    grid-template-columns: 1fr;
  }
}

.runtime-card {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 10px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  cursor: pointer;
  text-align: left;
  transition: all var(--ae-duration-fast) ease;
}

.runtime-card:hover {
  border-color: var(--ae-border-strong);
}

.runtime-card--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.runtime-card__text {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.runtime-card__label {
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.agent-pick-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 180px;
  overflow-y: auto;
}

.agent-pick-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  cursor: pointer;
}

.agent-pick-row--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.ctx-check {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--ae-text-secondary);
  cursor: pointer;
}

/* Version History & Session Diff Inspector */
.version-card--session {
  border-color: var(--ae-emerald-border);
}

.version-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
  cursor: pointer;
}

.author-dot {
  width: 9px;
  height: 9px;
  border-radius: 99px;
  flex-shrink: 0;
  margin-top: 4px;
  background: var(--ae-text-muted);
}

.author-dot--user { background: var(--ae-accent-primary); }
.author-dot--restore { background: var(--ae-violet-fg); }
.author-dot--checkpoint { background: var(--ae-amber-fg); }
.author-dot--external { background: var(--ae-emerald-fg); }

.version-stats {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  font-weight: 600;
  flex-shrink: 0;
}

.diff-stat-add {
  color: var(--ae-emerald-fg);
}

.diff-stat-del {
  color: var(--ae-rose-fg);
}

.diff-box {
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-term-bg);
  padding: 6px 0;
  max-height: 220px;
  overflow: auto;
  font-size: 11px;
  line-height: 1.5;
}

.diff-line {
  display: flex;
  gap: 6px;
  padding: 1px 8px;
  white-space: pre-wrap;
  word-break: break-word;
}

.diff-line--add {
  background: rgba(38, 212, 150, 0.14);
  color: var(--ae-emerald-fg);
}

.diff-line--del {
  background: rgba(255, 107, 107, 0.14);
  color: var(--ae-rose-fg);
}

.diff-line--same {
  color: var(--ae-text-muted);
}

.diff-sign {
  width: 10px;
  flex-shrink: 0;
  user-select: none;
  font-weight: 700;
}

.diff-text {
  flex: 1;
  min-width: 0;
}

/* Default Quick-Send Target / Orchestrator Picker */
.default-target-wrap {
  position: relative;
}

.default-target-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  max-width: 190px;
  padding: 0 9px;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  transition: all var(--ae-duration-instant) var(--ae-ease-standard);
}

.default-target-pill:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-hover);
}

.default-target-pill--orch {
  border-color: var(--ae-violet-border);
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
}

.default-target-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.default-picker-menu {
  position: absolute;
  top: calc(100% + 6px);
  right: 0;
  z-index: 60;
  min-width: 240px;
  max-width: 290px;
  padding: 6px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(22px) saturate(180%);
  -webkit-backdrop-filter: blur(22px) saturate(180%);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.default-picker-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 4px 8px 6px;
  border-bottom: 1px solid var(--ae-border-subtle);
  margin-bottom: 2px;
}

.default-picker-orch-btn {
  display: flex;
  align-items: center;
  gap: 7px;
  width: 100%;
  padding: 7px 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-violet-border);
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  text-align: left;
  margin-bottom: 3px;
}

.default-picker-orch-btn:hover:not(:disabled) {
  filter: brightness(1.08);
}

.default-picker-empty {
  padding: 8px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.sync-export-menu {
  min-width: 264px;
  max-width: 310px;
}

.sync-export-item {
  align-items: flex-start;
  padding: 8px 9px;
}

.sync-export-item__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  text-align: left;
}

.sync-export-item__title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.sync-export-item__sub {
  font-size: 11px;
  color: var(--ae-text-muted);
  line-height: 1.35;
}

.sync-export-pill {
  font-size: 11px;
  max-width: 240px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.default-picker-item {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 6px 8px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 12px;
  cursor: pointer;
  text-align: left;
}

.default-picker-item:hover {
  background: var(--ae-bg-hover);
}

.default-picker-item--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.default-picker-item__name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.orch-mini-badge {
  font-size: 9.5px;
  font-weight: 700;
  text-transform: uppercase;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
  border: 1px solid var(--ae-violet-border);
}

/* Upgraded Selection Bar with Space Quick-Note & Ctrl+Space Instant Send */
.selection-bar--note {
  padding: 5px 6px 5px 10px;
  border-radius: 12px;
}

.sel-target-label {
  max-width: 130px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sel-secondary-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 9px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
  transition: all var(--ae-duration-instant) var(--ae-ease-standard);
}

.sel-secondary-btn:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-strong);
}

.sel-kbd--subtle {
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
}

.quick-note-form {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.quick-note-target {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-accent-primary);
  max-width: 120px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.quick-note-input {
  width: 220px;
  height: 28px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 12px;
  outline: none;
}

.quick-note-input:focus {
  border-color: var(--ae-accent-primary);
}

.sel-close-btn {
  width: 24px;
  height: 24px;
  border: none;
  border-radius: 99px;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 15px;
  line-height: 1;
  cursor: pointer;
}

.sel-close-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

/* ---- Connected Line-to-Bubble Live Chewing & Response Feedback ---- */
.obsidian-stage {
  position: relative;
  width: 100%;
  max-width: 780px;
  margin: 0 auto;
  display: flex;
  align-items: flex-start;
  gap: 56px;
  transition: max-width 220ms var(--ae-ease-out-expo);
}

.obsidian-stage--with-bubbles {
  max-width: 1120px;
}

.obsidian-stage--with-bubbles .obsidian-doc {
  margin: 0;
  flex: 1;
  min-width: 0;
  max-width: 720px;
}

.bubble-connectors-svg {
  position: absolute;
  inset: 0;
  pointer-events: none;
  overflow: visible;
  z-index: 2;
}

.bc-path {
  stroke-width: 1.75;
  stroke-linecap: round;
  transition: stroke 200ms ease, stroke-width 160ms ease, opacity 160ms ease;
}

.bc--chewing .bc-path {
  stroke: var(--ae-accent-primary);
  stroke-dasharray: 5 5;
  animation: ae-connector-flow 1.1s linear infinite;
}

.bc--chewing .bc-dot {
  fill: var(--ae-accent-primary);
  animation: ae-pulse 1.2s ease-in-out infinite;
}

.bc--needs_input .bc-path {
  stroke: var(--ae-amber-fg);
  stroke-dasharray: 4 4;
}

.bc--needs_input .bc-dot {
  fill: var(--ae-amber-fg);
  animation: ae-pulse 1s ease-in-out infinite;
}

.bc--replied .bc-path {
  stroke: var(--ae-emerald-fg);
  opacity: 0.7;
}

.bc--replied .bc-dot {
  fill: var(--ae-emerald-fg);
}

.bc--error .bc-path {
  stroke: var(--ae-rose-fg);
}

.bc--error .bc-dot {
  fill: var(--ae-rose-fg);
}

.bc--hovered .bc-path {
  stroke-width: 2.5;
  opacity: 1;
}

@keyframes ae-connector-flow {
  from { stroke-dashoffset: 20; }
  to { stroke-dashoffset: 0; }
}

:deep(.live-block--anchored) {
  border-radius: 6px;
  padding-left: 10px;
  padding-right: 8px;
  margin-left: -10px;
  margin-right: -8px;
  transition: background-color 180ms ease, box-shadow 180ms ease;
}

:deep(.live-block--chewing) {
  background: color-mix(in srgb, var(--ae-accent-primary-soft) 65%, transparent);
  box-shadow: inset 2.5px 0 0 var(--ae-accent-primary);
}

:deep(.live-block--replied) {
  background: color-mix(in srgb, var(--ae-emerald-bg) 42%, transparent);
  box-shadow: inset 2.5px 0 0 var(--ae-emerald-fg);
}

:deep(.live-block--bubble-hover) {
  background: color-mix(in srgb, var(--ae-accent-primary-soft) 95%, transparent);
}

.bubble-margin-col {
  position: relative;
  width: 300px;
  flex-shrink: 0;
  min-height: 240px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  z-index: 3;
}

.board-bubbles-stack {
  position: absolute;
  top: 14px;
  right: 14px;
  width: 310px;
  max-height: calc(100% - 96px);
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
  z-index: 32;
}

.thread-bubble {
  width: 100%;
  border-radius: 12px;
  padding: 10px 12px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-card);
  display: flex;
  flex-direction: column;
  gap: 7px;
  contain: layout style paint;
  transition: border-color 180ms ease, box-shadow 180ms ease, top 200ms var(--ae-ease-out-expo);
}

.thread-bubble--positioned {
  position: absolute;
  left: 0;
  right: 0;
}

.thread-bubble--chewing {
  border-color: var(--ae-accent-border);
  box-shadow: var(--ae-shadow-card), 0 0 22px -8px rgba(46, 139, 255, 0.35);
}

.thread-bubble--replied {
  border-color: var(--ae-emerald-border);
}

.thread-bubble--error {
  border-color: var(--ae-rose-border);
}

.thread-bubble--needs_input {
  border-color: var(--ae-amber-border);
  box-shadow: var(--ae-shadow-card), 0 0 20px -8px rgba(247, 183, 51, 0.35);
}

.thread-bubble--deleted {
  border-color: var(--ae-border-subtle);
  border-style: dashed;
  opacity: 0.78;
}

.run-card--deleted {
  border-style: dashed;
  opacity: 0.78;
}

.tb-name--deleted {
  text-decoration: line-through;
  color: var(--ae-text-muted);
}

.tb-deleted-badge {
  font-size: 10px;
  font-weight: 600;
  padding: 2px 7px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-hover);
  color: var(--ae-text-muted);
  border: 1px solid var(--ae-border-default);
}

.tb-deleted-note {
  font-size: 11px;
  font-style: italic;
  color: var(--ae-text-muted);
}

.tb-perm-box {
  border-radius: 8px;
  padding: 8px 9px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.tb-perm-title {
  font-size: 11px;
  font-weight: 700;
  color: var(--ae-amber-fg);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.tb-perm-text {
  font-size: 11.5px;
  color: var(--ae-text-primary);
  line-height: 1.4;
}

.tb-perm-actions {
  display: flex;
  align-items: center;
  gap: 5px;
}

.tb-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.tb-agent {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.tb-name {
  font-size: 12px;
  font-weight: 650;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tb-status-wrap {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  flex-shrink: 0;
}

.tb-chewing-badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 10px;
  font-weight: 600;
  padding: 2px 7px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.chew-bars {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  height: 10px;
}

.chew-bars span {
  width: 2px;
  height: 10px;
  border-radius: 2px;
  background: currentColor;
  animation: ae-wave 0.9s ease-in-out infinite;
}

.chew-bars span:nth-child(2) { animation-delay: 0.16s; }
.chew-bars span:nth-child(3) { animation-delay: 0.32s; }

.tb-done-badge {
  font-size: 10px;
  font-weight: 600;
  padding: 2px 7px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
  border: 1px solid var(--ae-emerald-border);
}

.tb-err-badge {
  font-size: 10px;
  font-weight: 600;
  padding: 2px 7px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.tb-resolve-btn {
  width: 22px;
  height: 22px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.tb-resolve-btn:hover {
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
  border-color: var(--ae-emerald-border);
}

.tb-excerpt {
  font-size: 11px;
  color: var(--ae-text-muted);
  line-height: 1.4;
  padding-left: 7px;
  border-left: 2px solid var(--ae-border-default);
  overflow: hidden;
  text-overflow: ellipsis;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
}

.tb-orphan-tag {
  display: inline-block;
  margin-right: 5px;
  padding: 0 5px;
  border-radius: 4px;
  font-size: 9.5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}

.tb-note {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  font-style: italic;
}

.tb-chew-line {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  color: var(--ae-accent-primary);
  font-weight: 500;
  padding: 4px 0;
}

.chew-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
  flex-shrink: 0;
  animation: ae-pulse 1s ease-in-out infinite;
}

.tb-reply {
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-primary);
  word-break: break-word;
}

.tb-reply--clamped {
  max-height: 132px;
  overflow: hidden;
  mask-image: linear-gradient(to bottom, #000 72%, transparent 100%);
  -webkit-mask-image: linear-gradient(to bottom, #000 72%, transparent 100%);
}

.tb-more-btn {
  align-self: flex-start;
  border: none;
  background: transparent;
  padding: 0;
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-accent-primary);
  cursor: pointer;
}

.tb-foot {
  display: flex;
  align-items: center;
  gap: 5px;
  padding-top: 4px;
  border-top: 1px solid var(--ae-border-subtle);
}

.tb-reply-form {
  flex: 1;
  min-width: 0;
}

.tb-reply-input {
  width: 100%;
  height: 24px;
  padding: 0 7px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  outline: none;
}

.tb-reply-input:focus {
  border-color: var(--ae-accent-primary);
}

.tb-mini-btn {
  height: 24px;
  padding: 0 7px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
}

.tb-mini-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

@media (max-width: 1080px) {
  .obsidian-stage--with-bubbles {
    flex-direction: column;
    gap: 20px;
  }

  .bubble-margin-col {
    width: 100%;
    min-height: auto;
  }

  .thread-bubble--positioned {
    position: static;
  }
}

.note-collab-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 8px;
  border-radius: 999px;
  font-size: 11px;
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  white-space: nowrap;
}

.note-collab-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-emerald-fg, #34d399);
}
</style>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import AeProviderLogo from '@/components/AeProviderLogo.vue';
import AeCanvasMermaidBody from '@/components/AeCanvasMermaidBody.vue';
import AeCanvasTableBody from '@/components/AeCanvasTableBody.vue';
import AeCanvasApiFlowBody from '@/components/AeCanvasApiFlowBody.vue';
import { useSettingsStore } from '@/stores/settings';
import { canvasGridStyle } from '@/utils/canvasGrid';
import {
  loadSavedCanvasViewport,
  resolveBoardLoadViewport,
  saveCanvasViewport,
} from '@/utils/canvasViewport';
import {
  buildCanvasClipboardSelection,
  bumpCanvasClipboardPasteCount,
  CANVAS_CLIPBOARD_CHANGED_EVENT,
  CANVAS_CLIPBOARD_STORAGE_KEY,
  materializeClipboardPaste,
  readCanvasClipboard,
  writeCanvasClipboard,
  type CanvasClipboardPayload,
} from '@/utils/canvasClipboard';
import {
  DEFAULT_MERMAID_TEMPLATE,
  detectMermaidDiagramKind,
} from '@/utils/mermaidRenderer';
import {
  DEFAULT_MARKDOWN_TABLE_TEMPLATE,
  parseEditableTable,
} from '@/utils/markdownTables';
import {
  DEFAULT_API_FLOW_JSON,
  parseApiFlowDiagram,
} from '@/utils/apiFlowDiagram';
import {
  createHistoryStack,
  recordHistoryEdit,
  redoHistory,
  undoHistory,
  type HistoryStackState,
} from '@/utils/historyStack';
import {
  computeDragSnap,
  computeResizeSnap,
  type SnapAlignmentGuide,
  type SnapSpacingGuide,
} from '@/utils/canvasSnap';
import {
  collectSectionDescendants,
  countSectionChildren,
  detachChildrenOfDeletedSections,
  findEnclosingSection,
  findNodesFullyContainedByRect,
  reparentAfterDrag,
  reparentForSectionBounds,
  sortSectionsForRender,
} from '@/utils/canvasSections';
import {
  classifyDroppedPayload,
  getDefaultNodeDimensions,
  METRODECK_ENTRY_MIME,
  type DroppedNodeSpec,
} from '@/utils/canvasDrop';
import {
  computeConnectorGeometry,
  CONCRETE_ANCHOR_SIDES,
  findNearestHotspot,
  getNodeHotspot,
  normalizeAnchorSide,
  type AnchorSide,
  type ConcreteAnchorSide,
  type HotspotHit,
} from '@/utils/canvasConnectors';
import {
  buildComplexShapePaths,
  CANVAS_SHAPES,
  getShapeMeta,
  normalizeShapeVariant,
  SHAPE_ICON_PATHS,
  type CanvasShapeVariant,
} from '@/utils/canvasShapes';
import type { CollabPresenceEntry } from '@/types/protocol';
import { formatCollaboratorLabel } from '@/utils/collabReconcile';
import {
  getCollabColorForPeer,
  mergeCanvasBoardStates,
  type CanvasBoardLike,
} from '@/utils/canvasCollabMerge';
import {
  exportBoardToPdf,
  exportBoardToPng,
  filterBoardToSelection,
  resolveSelectionExportTitle,
  type BoardPdfExportResult,
  type BoardPngExportResult,
} from '@/utils/canvasPdfExport';

export type BoardColor = 'amber' | 'sky' | 'emerald' | 'rose' | 'violet' | 'slate';
export type ShapeVariant = CanvasShapeVariant;
export type ConnectorDirection = 'forward' | 'backward' | 'both' | 'none';
export type ToolMode =
  | 'select'
  | 'hand'
  | 'sticky'
  | 'shape'
  | 'text'
  | 'connector'
  | 'pen'
  | 'section'
  | 'mermaid'
  | 'table'
  | 'api_flow';

export interface BoardNode {
  id: string;
  type: 'sticky' | 'shape' | 'text' | 'section' | 'mermaid' | 'table' | 'api_flow';
  x: number;
  y: number;
  w: number;
  h: number;
  text: string;
  color: BoardColor;
  shape?: ShapeVariant;
  parentId?: string | null;
}

export interface BoardConnector {
  id: string;
  fromId: string;
  toId: string;
  label?: string;
  color?: BoardColor;
  direction?: ConnectorDirection;
  fromAnchor?: AnchorSide;
  toAnchor?: AnchorSide;
  fromPoint?: { x: number; y: number } | null;
  toPoint?: { x: number; y: number } | null;
}

export interface BoardStroke {
  id: string;
  color: BoardColor;
  width: number;
  points: Array<[number, number]>;
}

export interface BoardState {
  version: number;
  viewport: { x: number; y: number; zoom: number };
  nodes: BoardNode[];
  connectors: BoardConnector[];
  strokes: BoardStroke[];
}

export type DispatchSelectionMode = 'modal' | 'quick-send' | 'quick-note';

const props = withDefaults(
  defineProps<{
    modelValue: string;
    controlledHistory?: boolean;
    canUndo?: boolean;
    canRedo?: boolean;
    embedded?: boolean;
    boardTitle?: string;
    viewportKey?: string;
    remotePeers?: CollabPresenceEntry[];
    selfUserId?: string | null;
  }>(),
  {
    controlledHistory: false,
    canUndo: false,
    canRedo: false,
    embedded: false,
    boardTitle: 'Diagram Note',
    viewportKey: '',
    remotePeers: () => [],
    selfUserId: null,
  }
);

const emit = defineEmits<{
  (e: 'update:modelValue', value: string): void;
  (e: 'undo'): void;
  (e: 'redo'): void;
  (e: 'exported-pdf', payload: BoardPdfExportResult): void;
  (e: 'exported-png', payload: BoardPngExportResult): void;
  (e: 'selection-change', count: number): void;
  (
    e: 'collab-presence',
    payload: {
      activity: string;
      cursorX?: number | null;
      cursorY?: number | null;
      selectedIds?: string[];
      activeTool?: string;
    }
  ): void;
  (
    e: 'dispatch-selection',
    payload: {
      excerpt: string;
      preferredRuntime?: 'claude' | 'agy' | 'codex';
      mode?: DispatchSelectionMode;
    }
  ): void;
}>();

const COLOR_SWATCHES: Array<{
  id: BoardColor;
  label: string;
  dot: string;
  stickyBg: string;
  stickyBorder: string;
  stickyText: string;
  shapeBg: string;
  shapeBorder: string;
  sectionBg: string;
  sectionBorder: string;
  stroke: string;
}> = [
  {
    id: 'amber',
    label: 'Amber',
    dot: '#F59E0B',
    stickyBg: '#FEF08A',
    stickyBorder: '#EAB308',
    stickyText: '#422006',
    shapeBg: 'rgba(245, 158, 11, 0.16)',
    shapeBorder: '#F59E0B',
    sectionBg: 'rgba(245, 158, 11, 0.07)',
    sectionBorder: 'rgba(245, 158, 11, 0.45)',
    stroke: '#F59E0B',
  },
  {
    id: 'sky',
    label: 'Sky',
    dot: '#38BDF8',
    stickyBg: '#BAE6FD',
    stickyBorder: '#0EA5E9',
    stickyText: '#082F49',
    shapeBg: 'rgba(56, 189, 248, 0.16)',
    shapeBorder: '#38BDF8',
    sectionBg: 'rgba(56, 189, 248, 0.07)',
    sectionBorder: 'rgba(56, 189, 248, 0.45)',
    stroke: '#38BDF8',
  },
  {
    id: 'emerald',
    label: 'Emerald',
    dot: '#34D399',
    stickyBg: '#A7F3D0',
    stickyBorder: '#10B981',
    stickyText: '#022C22',
    shapeBg: 'rgba(52, 211, 153, 0.16)',
    shapeBorder: '#34D399',
    sectionBg: 'rgba(52, 211, 153, 0.07)',
    sectionBorder: 'rgba(52, 211, 153, 0.45)',
    stroke: '#34D399',
  },
  {
    id: 'rose',
    label: 'Rose',
    dot: '#FB7185',
    stickyBg: '#FECDD3',
    stickyBorder: '#F43F5E',
    stickyText: '#4C0519',
    shapeBg: 'rgba(251, 113, 133, 0.16)',
    shapeBorder: '#FB7185',
    sectionBg: 'rgba(251, 113, 133, 0.07)',
    sectionBorder: 'rgba(251, 113, 133, 0.45)',
    stroke: '#FB7185',
  },
  {
    id: 'violet',
    label: 'Violet',
    dot: '#A78BFA',
    stickyBg: '#DDD6FE',
    stickyBorder: '#8B5CF6',
    stickyText: '#2E1065',
    shapeBg: 'rgba(167, 139, 250, 0.16)',
    shapeBorder: '#A78BFA',
    sectionBg: 'rgba(167, 139, 250, 0.07)',
    sectionBorder: 'rgba(167, 139, 250, 0.45)',
    stroke: '#A78BFA',
  },
  {
    id: 'slate',
    label: 'Slate',
    dot: '#94A3B8',
    stickyBg: '#E2E8F0',
    stickyBorder: '#64748B',
    stickyText: '#0F172A',
    shapeBg: 'rgba(148, 163, 184, 0.15)',
    shapeBorder: '#94A3B8',
    sectionBg: 'rgba(148, 163, 184, 0.07)',
    sectionBorder: 'rgba(148, 163, 184, 0.42)',
    stroke: '#94A3B8',
  },
];

const COLOR_MAP = Object.fromEntries(COLOR_SWATCHES.map((c) => [c.id, c])) as Record<
  BoardColor,
  (typeof COLOR_SWATCHES)[number]
>;

const RUNTIME_CHOICES: Array<{
  id: 'claude' | 'agy' | 'codex';
  label: string;
  provider: string;
}> = [
  { id: 'claude', label: 'Claude Code', provider: 'anthropic' },
  { id: 'agy', label: 'Gemini Antigravity', provider: 'gemini' },
  { id: 'codex', label: 'OpenAI Codex', provider: 'openai' },
];

const SHAPE_VARIANTS = CANVAS_SHAPES;

const CONNECTOR_DIRECTIONS: Array<{ id: ConnectorDirection; label: string }> = [
  { id: 'forward', label: 'Forward arrow' },
  { id: 'backward', label: 'Reverse arrow' },
  { id: 'both', label: 'Bidirectional arrow' },
  { id: 'none', label: 'Plain line (no arrows)' },
];

function normalizeConnectorDirection(raw?: string | null): ConnectorDirection {
  if (raw === 'forward' || raw === 'backward' || raw === 'both' || raw === 'none') {
    return raw;
  }
  return 'forward';
}

const PEN_WIDTHS = [
  { size: 2.5, label: 'Fine' },
  { size: 4.5, label: 'Medium' },
  { size: 8, label: 'Bold' },
];

function createEmptyBoard(): BoardState {
  return {
    version: 1,
    viewport: { x: 0, y: 0, zoom: 1 },
    nodes: [],
    connectors: [],
    strokes: [],
  };
}

function makeId(prefix: string): string {
  return `${prefix}_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
}

function validColor(c: unknown, fallback: BoardColor = 'amber'): BoardColor {
  if (typeof c === 'string' && Object.prototype.hasOwnProperty.call(COLOR_MAP, c)) {
    return c as BoardColor;
  }
  return fallback;
}

function parseBoardJson(raw: string): BoardState {
  if (!raw || !raw.trim()) return createEmptyBoard();
  try {
    const parsed = JSON.parse(raw) as Partial<BoardState>;
    if (!parsed || typeof parsed !== 'object') return createEmptyBoard();
    const vp = parsed.viewport;
    const viewport = {
      x: typeof vp?.x === 'number' && Number.isFinite(vp.x) ? vp.x : 0,
      y: typeof vp?.y === 'number' && Number.isFinite(vp.y) ? vp.y : 0,
      zoom:
        typeof vp?.zoom === 'number' && Number.isFinite(vp.zoom)
          ? Math.max(0.2, Math.min(3, vp.zoom))
          : 1,
    };
    const nodes: BoardNode[] = Array.isArray(parsed.nodes)
      ? parsed.nodes
          .filter((n): n is BoardNode => Boolean(n && typeof n === 'object' && typeof n.id === 'string'))
          .map((n) => ({
            id: n.id,
            type:
              n.type === 'sticky' ||
              n.type === 'shape' ||
              n.type === 'text' ||
              n.type === 'section' ||
              n.type === 'mermaid' ||
              n.type === 'table' ||
              n.type === 'api_flow'
                ? n.type
                : 'sticky',
            x: typeof n.x === 'number' ? n.x : 0,
            y: typeof n.y === 'number' ? n.y : 0,
            w: typeof n.w === 'number' && n.w >= 40 ? n.w : 180,
            h: typeof n.h === 'number' && n.h >= 28 ? n.h : 120,
            text: typeof n.text === 'string' ? n.text : '',
            color: validColor(n.color, n.type === 'sticky' ? 'amber' : 'sky'),
            shape: n.type === 'shape' ? normalizeShapeVariant(n.shape) : undefined,
            parentId: typeof n.parentId === 'string' && n.parentId ? n.parentId : undefined,
          }))
      : [];
    const connectors: BoardConnector[] = Array.isArray(parsed.connectors)
      ? parsed.connectors
          .filter(
            (c): c is BoardConnector =>
              Boolean(
                c &&
                  typeof c === 'object' &&
                  typeof c.id === 'string' &&
                  (typeof c.fromId === 'string' || Boolean(c.fromPoint)) &&
                  (typeof c.toId === 'string' || Boolean(c.toPoint))
              )
          )
          .map((c) => {
            const fp =
              c.fromPoint &&
              typeof c.fromPoint.x === 'number' &&
              typeof c.fromPoint.y === 'number'
                ? { x: c.fromPoint.x, y: c.fromPoint.y }
                : undefined;
            const tp =
              c.toPoint &&
              typeof c.toPoint.x === 'number' &&
              typeof c.toPoint.y === 'number'
                ? { x: c.toPoint.x, y: c.toPoint.y }
                : undefined;
            return {
              id: c.id,
              fromId: typeof c.fromId === 'string' ? c.fromId : '',
              toId: typeof c.toId === 'string' ? c.toId : '',
              label: typeof c.label === 'string' ? c.label : undefined,
              color: c.color ? validColor(c.color, 'slate') : undefined,
              direction: c.direction ? normalizeConnectorDirection(c.direction) : undefined,
              fromAnchor: c.fromAnchor ? normalizeAnchorSide(c.fromAnchor) : undefined,
              toAnchor: c.toAnchor ? normalizeAnchorSide(c.toAnchor) : undefined,
              fromPoint: fp,
              toPoint: tp,
            };
          })
      : [];
    const strokes: BoardStroke[] = Array.isArray(parsed.strokes)
      ? parsed.strokes
          .filter(
            (s): s is BoardStroke =>
              Boolean(s && typeof s === 'object' && typeof s.id === 'string' && Array.isArray(s.points))
          )
          .map((s) => ({
            id: s.id,
            color: validColor(s.color, 'sky'),
            width: typeof s.width === 'number' && s.width > 0 ? s.width : 4,
            points: s.points.filter(
              (pt): pt is [number, number] =>
                Array.isArray(pt) && pt.length >= 2 && typeof pt[0] === 'number' && typeof pt[1] === 'number'
            ),
          }))
      : [];
    return {
      version: typeof parsed.version === 'number' ? parsed.version : 1,
      viewport,
      nodes,
      connectors,
      strokes,
    };
  } catch {
    return createEmptyBoard();
  }
}

// ---- Core Reactive Board State ----
const settings = useSettingsStore();
const initialParsedBoard = parseBoardJson(props.modelValue);
const initialSavedViewport = loadSavedCanvasViewport(props.viewportKey);
let hasLoadedInitialContent = Boolean(props.modelValue && props.modelValue.trim());
let userInteractedViewport = false;
let viewportDirty = false;
let viewportSaveTimer: ReturnType<typeof setTimeout> | null = null;

const initialViewportDecision = resolveBoardLoadViewport({
  savedLocal: initialSavedViewport,
  jsonViewport: initialParsedBoard.viewport,
  hasContent: initialParsedBoard.nodes.length > 0 || initialParsedBoard.strokes.length > 0,
  wasEmpty: true,
  hasLoadedInitialContent: false,
  userInteractedViewport: false,
});
if (initialViewportDecision.action === 'apply') {
  initialParsedBoard.viewport = { ...initialViewportDecision.viewport };
}
const board = reactive<BoardState>(initialParsedBoard);
let pendingInitialAutoFit = initialViewportDecision.action === 'fit-to-view';
let lastEmittedJson = props.modelValue;
const localHistory = ref<HistoryStackState>(createHistoryStack(props.modelValue));

function flushSavedViewport() {
  if (viewportSaveTimer) {
    clearTimeout(viewportSaveTimer);
    viewportSaveTimer = null;
  }
  if (!viewportDirty || !props.viewportKey) return;
  saveCanvasViewport(props.viewportKey, board.viewport);
  viewportDirty = false;
}

function markViewportChanged(opts?: { immediate?: boolean; userInitiated?: boolean }) {
  if (opts?.userInitiated !== false) {
    userInteractedViewport = true;
    pendingInitialAutoFit = false;
  }
  if (!props.viewportKey) return;
  viewportDirty = true;
  if (opts?.immediate) {
    flushSavedViewport();
    return;
  }
  if (viewportSaveTimer) clearTimeout(viewportSaveTimer);
  viewportSaveTimer = setTimeout(() => {
    viewportSaveTimer = null;
    flushSavedViewport();
  }, 120);
}

function scheduleInitialAutoFit(attempt = 0) {
  void nextTick(() => {
    if (!pendingInitialAutoFit || userInteractedViewport) return;
    if (fitToView({ userInitiated: false })) {
      pendingInitialAutoFit = false;
    } else if (attempt < 4 && typeof requestAnimationFrame !== 'undefined') {
      requestAnimationFrame(() => scheduleInitialAutoFit(attempt + 1));
    }
  });
}

const effectiveCanUndo = computed(() =>
  props.controlledHistory ? props.canUndo : localHistory.value.past.length > 0
);
const effectiveCanRedo = computed(() =>
  props.controlledHistory ? props.canRedo : localHistory.value.future.length > 0
);

function snapshotBoardState(): BoardState {
  return {
    version: board.version,
    viewport: {
      x: board.viewport.x,
      y: board.viewport.y,
      zoom: board.viewport.zoom,
    },
    nodes: board.nodes.map((n) => ({ ...n })),
    connectors: board.connectors.map((c) => ({ ...c })),
    strokes: board.strokes.map((s) => ({
      ...s,
      points: s.points.map(([px, py]) => [px, py] as [number, number]),
    })),
  };
}

let lastSyncedBaseBoard: BoardState | null = parseBoardJson(props.modelValue);

function applySerializedBoard(nextVal: string, preserveViewport = false, preserveSelection = false) {
  const parsed = parseBoardJson(nextVal);
  board.version = parsed.version;
  if (!preserveViewport) {
    board.viewport.x = parsed.viewport.x;
    board.viewport.y = parsed.viewport.y;
    board.viewport.zoom = parsed.viewport.zoom;
  }
  board.nodes = parsed.nodes;
  board.connectors = parsed.connectors;
  board.strokes = parsed.strokes;
  lastSyncedBaseBoard = parsed;
  if (preserveSelection) {
    const validNodes = new Set(parsed.nodes.map((n) => n.id));
    const validConns = new Set(parsed.connectors.map((c) => c.id));
    const validStrokes = new Set(parsed.strokes.map((s) => s.id));
    selectedNodeIds.value = new Set([...selectedNodeIds.value].filter((id) => validNodes.has(id)));
    selectedConnectorIds.value = new Set([...selectedConnectorIds.value].filter((id) => validConns.has(id)));
    selectedStrokeIds.value = new Set([...selectedStrokeIds.value].filter((id) => validStrokes.has(id)));
  } else {
    clearSelection();
    editingNodeId.value = null;
    editingConnectorId.value = null;
    pendingConnectorFromId.value = null;
    closeContextMenu();
  }
}

function emitBoardState(opts?: { coalesce?: boolean }) {
  const payload: BoardState = {
    version: 1,
    viewport: {
      x: Math.round(board.viewport.x * 10) / 10,
      y: Math.round(board.viewport.y * 10) / 10,
      zoom: Math.round(board.viewport.zoom * 1000) / 1000,
    },
    nodes: board.nodes.map((n) => ({ ...n })),
    connectors: board.connectors.map((c) => ({ ...c })),
    strokes: board.strokes.map((s) => ({
      ...s,
      points: s.points.map(([px, py]) => [Math.round(px * 10) / 10, Math.round(py * 10) / 10] as [number, number]),
    })),
  };
  const serialized = props.embedded ? JSON.stringify(payload) : JSON.stringify(payload, null, 2);
  if (serialized === lastEmittedJson) return;
  if (!props.controlledHistory) {
    localHistory.value = recordHistoryEdit(localHistory.value, serialized, {
      coalesceMs: opts?.coalesce ? 1200 : 0,
    });
  }
  lastEmittedJson = serialized;
  lastSyncedBaseBoard = payload;
  emit('update:modelValue', serialized);
}

function triggerUndo() {
  finishInlineNodeEdit();
  closeContextMenu();
  if (props.controlledHistory) {
    emit('undo');
    return;
  }
  const res = undoHistory(localHistory.value);
  if (!res) return;
  localHistory.value = res.stack;
  lastEmittedJson = res.value;
  applySerializedBoard(res.value, true);
  emit('update:modelValue', res.value);
}

function triggerRedo() {
  finishInlineNodeEdit();
  closeContextMenu();
  if (props.controlledHistory) {
    emit('redo');
    return;
  }
  const res = redoHistory(localHistory.value);
  if (!res) return;
  localHistory.value = res.stack;
  lastEmittedJson = res.value;
  applySerializedBoard(res.value, true);
  emit('update:modelValue', res.value);
}

let pendingExternalBoardJson: string | null = null;
let textEmitTimer: ReturnType<typeof setTimeout> | null = null;
let liveDragEmitTimer: ReturnType<typeof setTimeout> | null = null;
let lastLiveDragEmitAt = 0;

function scheduleLiveDragEmit() {
  const now = Date.now();
  const elapsed = now - lastLiveDragEmitAt;
  if (elapsed >= 90) {
    lastLiveDragEmitAt = now;
    if (liveDragEmitTimer) {
      clearTimeout(liveDragEmitTimer);
      liveDragEmitTimer = null;
    }
    emitBoardState({ coalesce: true });
    return;
  }
  if (!liveDragEmitTimer) {
    liveDragEmitTimer = setTimeout(() => {
      liveDragEmitTimer = null;
      lastLiveDragEmitAt = Date.now();
      emitBoardState({ coalesce: true });
    }, Math.max(16, 90 - elapsed));
  }
}

function getLocallyProtectedNodeIds(): Set<string> {
  const set = new Set<string>();
  if (editingNodeId.value) set.add(editingNodeId.value);
  if (interaction.mode === 'drag-nodes') {
    for (const id of Object.keys(interaction.dragOrigins)) set.add(id);
  }
  if (interaction.mode === 'resize' && interaction.resizeNodeId) {
    set.add(interaction.resizeNodeId);
  }
  if (interaction.mode === 'create-drag' && interaction.draftNodeId) {
    set.add(interaction.draftNodeId);
  }
  return set;
}

function applyConcurrentRemoteBoard(nextVal: string): boolean {
  const parsedRemote = parseBoardJson(nextVal);
  const protectedIds = getLocallyProtectedNodeIds();
  const { merged, changed } = mergeCanvasBoardStates({
    base: lastSyncedBaseBoard as CanvasBoardLike | null,
    local: snapshotBoardState() as CanvasBoardLike,
    remote: parsedRemote as CanvasBoardLike,
    protectedNodeIds: protectedIds,
    preferLocalOnConflict: true,
  });
  lastSyncedBaseBoard = parsedRemote;
  if (!changed) return false;
  board.nodes = merged.nodes as BoardNode[];
  board.connectors = merged.connectors as BoardConnector[];
  board.strokes = merged.strokes as BoardStroke[];
  return true;
}

function flushPendingExternalBoard() {
  if (
    pendingExternalBoardJson === null ||
    editingNodeId.value !== null ||
    editingConnectorId.value !== null ||
    interaction.mode !== 'none' ||
    activePointers.size > 0
  ) {
    return;
  }
  const deferred = pendingExternalBoardJson;
  pendingExternalBoardJson = null;
  if (deferred !== lastEmittedJson) {
    lastEmittedJson = deferred;
    if (!props.controlledHistory) {
      localHistory.value = createHistoryStack(deferred);
    }
    applySerializedBoard(deferred, true, true);
  }
}

function scheduleTextEmit() {
  if (textEmitTimer) clearTimeout(textEmitTimer);
  textEmitTimer = setTimeout(() => {
    textEmitTimer = null;
    emitBoardState({ coalesce: true });
  }, 350);
}

function finishInlineNodeEdit() {
  const hadTimer = textEmitTimer !== null;
  if (textEmitTimer) {
    clearTimeout(textEmitTimer);
    textEmitTimer = null;
  }
  const wasEditing = editingNodeId.value !== null || editingConnectorId.value !== null;
  if (!wasEditing && !hadTimer) return;
  editingNodeId.value = null;
  editingConnectorId.value = null;
  pendingExternalBoardJson = null;
  emitBoardState();
  // Return keyboard focus to the canvas stage so Backspace/Delete and shortcuts work immediately
  // after finishing an inline edit (unless focus deliberately moved to an external typing control).
  if (!props.embedded || stageActive.value) {
    const active = typeof document !== 'undefined' ? document.activeElement : null;
    const focusedExternalTyping =
      active instanceof HTMLElement &&
      isTypingElement(active) &&
      (!stageRef.value || !stageRef.value.contains(active));
    if (!focusedExternalTyping) {
      stageRef.value?.focus({ preventScroll: true });
    }
  }
}

watch(
  () => props.viewportKey,
  (nextKey, prevKey) => {
    if (nextKey === prevKey) return;
    if (prevKey && viewportDirty) {
      if (viewportSaveTimer) {
        clearTimeout(viewportSaveTimer);
        viewportSaveTimer = null;
      }
      saveCanvasViewport(prevKey, board.viewport);
      viewportDirty = false;
    }
    if (nextKey && !userInteractedViewport) {
      const saved = loadSavedCanvasViewport(nextKey);
      if (saved) {
        board.viewport.x = saved.x;
        board.viewport.y = saved.y;
        board.viewport.zoom = saved.zoom;
        pendingInitialAutoFit = false;
      }
    }
  }
);

watch(
  () => props.modelValue,
  (nextVal) => {
    if (nextVal === lastEmittedJson) return;
    // During active local editing or drag/resize, merge non-conflicting remote objects live
    // without disturbing the node/viewport the local operator is actively manipulating!
    if (
      editingNodeId.value !== null ||
      editingConnectorId.value !== null ||
      interaction.mode !== 'none' ||
      activePointers.size > 0
    ) {
      applyConcurrentRemoteBoard(nextVal);
      pendingExternalBoardJson = nextVal;
      return;
    }
    const wasEmpty = board.nodes.length === 0 && board.strokes.length === 0;
    const parsed = parseBoardJson(nextVal);
    const decision = resolveBoardLoadViewport({
      savedLocal: loadSavedCanvasViewport(props.viewportKey),
      jsonViewport: parsed.viewport,
      hasContent: parsed.nodes.length > 0 || parsed.strokes.length > 0,
      wasEmpty,
      hasLoadedInitialContent,
      userInteractedViewport,
    });
    lastEmittedJson = nextVal;
    if (!props.controlledHistory) {
      localHistory.value = createHistoryStack(nextVal);
    }
    applySerializedBoard(
      nextVal,
      decision.action === 'keep-current',
      hasLoadedInitialContent && !wasEmpty
    );
    if (nextVal && nextVal.trim()) {
      hasLoadedInitialContent = true;
    }
    if (decision.action === 'apply') {
      board.viewport.x = decision.viewport.x;
      board.viewport.y = decision.viewport.y;
      board.viewport.zoom = decision.viewport.zoom;
      pendingInitialAutoFit = false;
    } else if (decision.action === 'fit-to-view') {
      pendingInitialAutoFit = true;
      scheduleInitialAutoFit();
    }
  }
);

// ---- Tool & Selection State ----
const stageRef = ref<HTMLElement | null>(null);
const contextMenuRef = ref<HTMLElement | null>(null);
const activeTool = ref<ToolMode>('select');
const activeColor = ref<BoardColor>('amber');
const activeShapeVariant = ref<ShapeVariant>('rect');
const activeConnectorDirection = ref<ConnectorDirection>('forward');
const activePenWidth = ref<number>(4.5);

const selectedNodeIds = ref<Set<string>>(new Set());
const selectedConnectorIds = ref<Set<string>>(new Set());
const selectedStrokeIds = ref<Set<string>>(new Set());

const editingNodeId = ref<string | null>(null);
const editingConnectorId = ref<string | null>(null);

watch([editingNodeId, editingConnectorId], ([nodeId, connId]) => {
  if (nodeId === null && connId === null) {
    flushPendingExternalBoard();
  }
  emitCanvasCollabPresence(true);
});

// ---- Live Multiplayer Presence (Cursors, Selection Halos & Collaborator Strip) ----
let pointerOnStage = false;
let lastPresenceEmitAt = 0;
let presenceEmitTimer: ReturnType<typeof setTimeout> | null = null;

function computeCanvasActivity(): string {
  if (editingNodeId.value || editingConnectorId.value) return 'typing';
  if (interaction.mode === 'drag-nodes' || interaction.mode === 'resize') return 'dragging';
  if (interaction.mode === 'draw') return 'drawing';
  return 'viewing';
}

function emitCanvasCollabPresenceNow(includeCursor = pointerOnStage) {
  lastPresenceEmitAt = Date.now();
  const sel = [...selectedNodeIds.value, ...selectedConnectorIds.value].slice(0, 32);
  emit('collab-presence', {
    activity: computeCanvasActivity(),
    cursorX: includeCursor ? Math.round(cursorWorld.x * 10) / 10 : null,
    cursorY: includeCursor ? Math.round(cursorWorld.y * 10) / 10 : null,
    selectedIds: sel,
    activeTool: activeTool.value,
  });
}

function emitCanvasCollabPresence(immediate = false) {
  if (immediate) {
    if (presenceEmitTimer) {
      clearTimeout(presenceEmitTimer);
      presenceEmitTimer = null;
    }
    emitCanvasCollabPresenceNow();
    return;
  }
  const now = Date.now();
  const elapsed = now - lastPresenceEmitAt;
  if (elapsed >= 50) {
    if (presenceEmitTimer) {
      clearTimeout(presenceEmitTimer);
      presenceEmitTimer = null;
    }
    emitCanvasCollabPresenceNow();
    return;
  }
  if (!presenceEmitTimer) {
    presenceEmitTimer = setTimeout(() => {
      presenceEmitTimer = null;
      emitCanvasCollabPresenceNow();
    }, Math.max(16, 50 - elapsed));
  }
}

function onStagePointerLeave() {
  pointerOnStage = false;
  if (presenceEmitTimer) {
    clearTimeout(presenceEmitTimer);
    presenceEmitTimer = null;
  }
  emitCanvasCollabPresenceNow(false);
}

watch(
  [selectedNodeIds, selectedConnectorIds, activeTool],
  () => {
    emitCanvasCollabPresence(true);
  },
  { deep: false }
);

const remotePeerViews = computed(() =>
  (props.remotePeers ?? []).map((peer) => {
    const color = getCollabColorForPeer(peer.actor.client_id || peer.actor.user_id);
    const label = formatCollaboratorLabel(peer.actor, props.selfUserId);
    const hasCursor =
      typeof peer.cursor_x === 'number' &&
      Number.isFinite(peer.cursor_x) &&
      typeof peer.cursor_y === 'number' &&
      Number.isFinite(peer.cursor_y);
    return {
      clientId: peer.actor.client_id,
      label,
      color,
      activity: peer.activity || 'viewing',
      hasCursor,
      cursorX: hasCursor ? (peer.cursor_x as number) : 0,
      cursorY: hasCursor ? (peer.cursor_y as number) : 0,
      selectedIds: Array.isArray(peer.selected_ids) ? peer.selected_ids : [],
    };
  })
);

const remoteCanvasCursors = computed(() =>
  remotePeerViews.value.filter((p) => p.hasCursor)
);

const remoteSelectionHalos = computed(() => {
  const halos: Array<{
    key: string;
    nodeId: string;
    x: number;
    y: number;
    w: number;
    h: number;
    label: string;
    activity: string;
    color: ReturnType<typeof getCollabColorForPeer>;
  }> = [];
  for (const peer of remotePeerViews.value) {
    for (const id of peer.selectedIds) {
      const n = board.nodes.find((item) => item.id === id);
      if (!n) continue;
      halos.push({
        key: `${peer.clientId}:${n.id}`,
        nodeId: n.id,
        x: n.x,
        y: n.y,
        w: n.w,
        h: n.h,
        label: peer.label,
        activity: peer.activity,
        color: peer.color,
      });
    }
  }
  return halos;
});
const pendingConnectorFromId = ref<string | null>(null);
const pendingConnectorFromAnchor = ref<ConcreteAnchorSide | null>(null);
const hoveredHotspot = ref<HotspotHit | null>(null);
const connectorDrag = reactive<{
  active: boolean;
  kind: 'new' | 'reattach';
  connId: string | null;
  end: 'from' | 'to';
  pointerId: number | null;
  startClientX: number;
  startClientY: number;
  fromPoint: { x: number; y: number } | null;
  moved: boolean;
}>({
  active: false,
  kind: 'new',
  connId: null,
  end: 'to',
  pointerId: null,
  startClientX: 0,
  startClientY: 0,
  fromPoint: null,
  moved: false,
});
const cursorWorld = reactive({ x: 0, y: 0 });
const spacePressed = ref(false);
const stageActive = ref(false);

function onStageActivate(e?: PointerEvent) {
  stageActive.value = true;
  if (e && !isTypingElement(e.target) && !isInteractiveControl(e.target)) {
    stageRef.value?.focus({ preventScroll: true });
  }
}

// ---- Context Menu & Internal Clipboard State ----
type ContextMenuTarget = 'canvas' | 'node' | 'connector';

const contextMenu = reactive<{
  open: boolean;
  target: ContextMenuTarget;
  x: number;
  y: number;
  worldX: number;
  worldY: number;
  nodeId: string | null;
  connectorId: string | null;
}>({
  open: false,
  target: 'canvas',
  x: 0,
  y: 0,
  worldX: 0,
  worldY: 0,
  nodeId: null,
  connectorId: null,
});

const sharedClipboard = ref<CanvasClipboardPayload<BoardNode, BoardConnector, BoardStroke> | null>(
  readCanvasClipboard<BoardNode, BoardConnector, BoardStroke>()
);

function syncSharedClipboard() {
  sharedClipboard.value = readCanvasClipboard<BoardNode, BoardConnector, BoardStroke>();
}

function onClipboardStorageEvent(ev: StorageEvent) {
  if (ev.key === null || ev.key === CANVAS_CLIPBOARD_STORAGE_KEY) {
    syncSharedClipboard();
  }
}

const hasClipboard = computed(() => {
  const clip = sharedClipboard.value;
  return Boolean(
    clip && (clip.nodes.length > 0 || clip.connectors.length > 0 || clip.strokes.length > 0)
  );
});

const activeContextNodeColor = computed<BoardColor | null>(() => {
  if (selectedNodeIds.value.size === 0) return null;
  let shared: BoardColor | null = null;
  for (const id of selectedNodeIds.value) {
    const n = nodeById(id);
    if (!n) continue;
    if (shared === null) shared = n.color;
    else if (shared !== n.color) return null;
  }
  return shared;
});

function closeContextMenu() {
  contextMenu.open = false;
  contextMenu.nodeId = null;
  contextMenu.connectorId = null;
}

function clampContextMenuPosition(rawX: number, rawY: number, menuW: number, menuH: number) {
  const rect = stageRef.value?.getBoundingClientRect();
  if (!rect) return { x: rawX, y: rawY };
  const pad = 10;
  let x = rawX;
  let y = rawY;
  if (x + menuW + pad > rect.width) {
    x = Math.max(pad, rawX - menuW);
  }
  if (y + menuH + pad > rect.height) {
    y = Math.max(pad, rawY - menuH);
  }
  x = Math.max(pad, Math.min(x, Math.max(pad, rect.width - menuW - pad)));
  y = Math.max(pad, Math.min(y, Math.max(pad, rect.height - menuH - pad)));
  return { x: Math.round(x), y: Math.round(y) };
}

function openContextMenuAt(
  e: MouseEvent,
  target: ContextMenuTarget,
  opts?: { nodeId?: string; connectorId?: string }
) {
  const rect = stageRef.value?.getBoundingClientRect();
  if (!rect) return;
  const rawX = e.clientX - rect.left;
  const rawY = e.clientY - rect.top;
  const world = clientToWorld(e.clientX, e.clientY);
  const estW = 240;
  const estH = target === 'node' ? 370 : target === 'connector' ? 180 : 320;
  const initial = clampContextMenuPosition(rawX, rawY, estW, estH);

  contextMenu.target = target;
  contextMenu.x = initial.x;
  contextMenu.y = initial.y;
  contextMenu.worldX = world.x;
  contextMenu.worldY = world.y;
  contextMenu.nodeId = opts?.nodeId ?? null;
  contextMenu.connectorId = opts?.connectorId ?? null;
  contextMenu.open = true;

  void nextTick(() => {
    const el = contextMenuRef.value;
    if (!el || !contextMenu.open) return;
    const clamped = clampContextMenuPosition(rawX, rawY, el.offsetWidth, el.offsetHeight);
    contextMenu.x = clamped.x;
    contextMenu.y = clamped.y;
  });
}

const sectionNodes = computed(() =>
  sortSectionsForRender(
    board.nodes,
    board.nodes.filter((n) => n.type === 'section')
  )
);
const regularNodes = computed(() => board.nodes.filter((n) => n.type !== 'section'));
const orderedConnectorNodes = computed(() => [...sectionNodes.value, ...regularNodes.value]);

const smartSnapEnabled = ref(true);
const activeSnapGuides = ref<SnapAlignmentGuide[]>([]);
const activeSpacingGuides = ref<SnapSpacingGuide[]>([]);
const capturePreviewNodeIds = ref<Set<string>>(new Set());
const dropTargetSectionId = ref<string | null>(null);

// ---- Drag-and-Drop From Tool Dock & External Drops (Sidebar Notes, Text, Mermaid, Files) ----
const dockDrag = reactive<{
  active: boolean;
  dragging: boolean;
  pointerId: number | null;
  type: BoardNode['type'];
  shape?: ShapeVariant;
  startClientX: number;
  startClientY: number;
  worldX: number;
  worldY: number;
  w: number;
  h: number;
  overStage: boolean;
}>({
  active: false,
  dragging: false,
  pointerId: null,
  type: 'sticky',
  shape: undefined,
  startClientX: 0,
  startClientY: 0,
  worldX: 0,
  worldY: 0,
  w: 204,
  h: 168,
  overStage: false,
});

let suppressNextDockClick = false;

const externalDrop = reactive<{
  active: boolean;
  depth: number;
  worldX: number;
  worldY: number;
  label: string;
}>({
  active: false,
  depth: 0,
  worldX: 0,
  worldY: 0,
  label: 'Drop onto canvas',
});

function cancelConnectorDrag() {
  if (!connectorDrag.active) return;
  connectorDrag.active = false;
  connectorDrag.connId = null;
  connectorDrag.pointerId = null;
  connectorDrag.fromPoint = null;
  connectorDrag.moved = false;
  hoveredHotspot.value = null;
  window.removeEventListener('pointermove', onConnectorDragMove, true);
  window.removeEventListener('pointerup', onConnectorDragUp, true);
  window.removeEventListener('pointercancel', onConnectorDragUp, true);
}

function getNewConnectorSourcePoint(): { x: number; y: number } | null {
  if (pendingConnectorFromId.value) {
    const src = nodeById(pendingConnectorFromId.value);
    if (!src) return null;
    if (pendingConnectorFromAnchor.value) {
      const hp = getNodeHotspot(src, pendingConnectorFromAnchor.value);
      return { x: hp.x, y: hp.y };
    }
    return { x: src.x + src.w / 2, y: src.y + src.h / 2 };
  }
  return connectorDrag.fromPoint;
}

function startNewConnectorDrag(
  e: PointerEvent,
  opts: {
    fromId?: string | null;
    fromAnchor?: ConcreteAnchorSide | null;
    fromPoint?: { x: number; y: number } | null;
    cursorX: number;
    cursorY: number;
  }
) {
  pendingConnectorFromId.value = opts.fromId ?? null;
  pendingConnectorFromAnchor.value = opts.fromAnchor ?? null;
  cursorWorld.x = opts.cursorX;
  cursorWorld.y = opts.cursorY;
  hoveredHotspot.value = null;

  connectorDrag.active = true;
  connectorDrag.kind = 'new';
  connectorDrag.connId = null;
  connectorDrag.end = 'to';
  connectorDrag.pointerId = e.pointerId;
  connectorDrag.startClientX = e.clientX;
  connectorDrag.startClientY = e.clientY;
  connectorDrag.fromPoint = opts.fromPoint ? { ...opts.fromPoint } : null;
  connectorDrag.moved = false;

  window.addEventListener('pointermove', onConnectorDragMove, true);
  window.addEventListener('pointerup', onConnectorDragUp, true);
  window.addEventListener('pointercancel', onConnectorDragUp, true);
}

function showHotspotsForNode(nodeId: string): boolean {
  if (editingNodeId.value === nodeId) return false;
  if (activeTool.value === 'connector') return true;
  if (connectorDrag.active) return true;
  return false;
}

function isHotspotSnapped(nodeId: string, side: ConcreteAnchorSide): boolean {
  return Boolean(hoveredHotspot.value && hoveredHotspot.value.nodeId === nodeId && hoveredHotspot.value.side === side);
}

function onHotspotPointerDown(node: BoardNode, side: ConcreteAnchorSide, e: PointerEvent) {
  if (e.button !== 0) return;
  e.stopPropagation();
  e.preventDefault();
  stageActive.value = true;
  closeContextMenu();
  finishInlineNodeEdit();

  // If user already started a connector via click-to-connect, clicking a second hotspot completes it cleanly!
  if (
    activeTool.value === 'connector' &&
    pendingConnectorFromId.value &&
    pendingConnectorFromId.value !== node.id &&
    !connectorDrag.active
  ) {
    const conn: BoardConnector = {
      id: makeId('conn'),
      fromId: pendingConnectorFromId.value,
      toId: node.id,
      fromAnchor: pendingConnectorFromAnchor.value ?? 'auto',
      toAnchor: side,
      label: '',
      color: activeColor.value === 'amber' ? 'slate' : activeColor.value,
      direction: activeConnectorDirection.value,
    };
    board.connectors.push(conn);
    pendingConnectorFromId.value = null;
    pendingConnectorFromAnchor.value = null;
    hoveredHotspot.value = null;
    selectedNodeIds.value = new Set();
    selectedStrokeIds.value = new Set();
    selectedConnectorIds.value = new Set([conn.id]);
    emitBoardState();
    activeTool.value = 'select';
    return;
  }

  const hp = getNodeHotspot(node, side);
  startNewConnectorDrag(e, {
    fromId: node.id,
    fromAnchor: side,
    fromPoint: null,
    cursorX: hp.x,
    cursorY: hp.y,
  });
}

function onConnectorEndpointPointerDown(
  conn: BoardConnector,
  end: 'from' | 'to',
  e: PointerEvent
) {
  if (e.button !== 0) return;
  e.stopPropagation();
  e.preventDefault();
  stageActive.value = true;
  closeContextMenu();
  finishInlineNodeEdit();

  if (!selectedConnectorIds.value.has(conn.id)) {
    selectedNodeIds.value = new Set();
    selectedStrokeIds.value = new Set();
    selectedConnectorIds.value = new Set([conn.id]);
  }

  const world = clientToWorld(e.clientX, e.clientY);
  cursorWorld.x = world.x;
  cursorWorld.y = world.y;

  connectorDrag.active = true;
  connectorDrag.kind = 'reattach';
  connectorDrag.connId = conn.id;
  connectorDrag.end = end;
  connectorDrag.pointerId = e.pointerId;
  connectorDrag.startClientX = e.clientX;
  connectorDrag.startClientY = e.clientY;
  connectorDrag.moved = false;

  window.addEventListener('pointermove', onConnectorDragMove, true);
  window.addEventListener('pointerup', onConnectorDragUp, true);
  window.addEventListener('pointercancel', onConnectorDragUp, true);
}

function onConnectorDragMove(e: PointerEvent) {
  if (!connectorDrag.active || (connectorDrag.pointerId !== null && e.pointerId !== connectorDrag.pointerId)) {
    return;
  }
  if (!connectorDrag.moved) {
    if (Math.hypot(e.clientX - connectorDrag.startClientX, e.clientY - connectorDrag.startClientY) <= 4) {
      return;
    }
    connectorDrag.moved = true;
  }

  const world = clientToWorld(e.clientX, e.clientY);
  cursorWorld.x = world.x;
  cursorWorld.y = world.y;

  if (connectorDrag.kind === 'new') {
    const hit = findNearestHotspot(orderedConnectorNodes.value, world.x, world.y, board.viewport.zoom, {
      excludeNodeId: pendingConnectorFromId.value,
      sourcePoint: getNewConnectorSourcePoint(),
    });
    hoveredHotspot.value = hit;
    if (hit) {
      cursorWorld.x = hit.x;
      cursorWorld.y = hit.y;
    }
    return;
  }

  // Reattaching or freely moving an existing connector endpoint
  const conn = board.connectors.find((c) => c.id === connectorDrag.connId);
  if (!conn) return;
  const otherNodeId = connectorDrag.end === 'from' ? conn.toId : conn.fromId;
  const otherNode = otherNodeId ? nodeById(otherNodeId) : undefined;
  const otherPt = otherNode
    ? { x: otherNode.x + otherNode.w / 2, y: otherNode.y + otherNode.h / 2 }
    : connectorDrag.end === 'from'
      ? conn.toPoint ?? null
      : conn.fromPoint ?? null;
  const hit = findNearestHotspot(orderedConnectorNodes.value, world.x, world.y, board.viewport.zoom, {
    excludeNodeId: otherNodeId || null,
    sourcePoint: otherPt,
  });
  hoveredHotspot.value = hit;

  if (connectorDrag.end === 'from') {
    if (hit) {
      conn.fromId = hit.nodeId;
      conn.fromAnchor = hit.exactPort ? hit.side : 'auto';
      conn.fromPoint = null;
    } else {
      conn.fromId = '';
      conn.fromAnchor = 'auto';
      conn.fromPoint = { x: Math.round(world.x), y: Math.round(world.y) };
    }
  } else {
    if (hit) {
      conn.toId = hit.nodeId;
      conn.toAnchor = hit.exactPort ? hit.side : 'auto';
      conn.toPoint = null;
    } else {
      conn.toId = '';
      conn.toAnchor = 'auto';
      conn.toPoint = { x: Math.round(world.x), y: Math.round(world.y) };
    }
  }
}

function onConnectorDragUp(e: PointerEvent) {
  if (!connectorDrag.active || (connectorDrag.pointerId !== null && e.pointerId !== connectorDrag.pointerId)) {
    return;
  }
  const kind = connectorDrag.kind;
  const moved = connectorDrag.moved;
  const world = clientToWorld(e.clientX, e.clientY);
  const fromId = pendingConnectorFromId.value;
  const fromAnchor = pendingConnectorFromAnchor.value;
  const fromPoint = connectorDrag.fromPoint ? { ...connectorDrag.fromPoint } : null;
  const sourcePt = getNewConnectorSourcePoint();
  const snapHit =
    hoveredHotspot.value ??
    (kind === 'new' && moved
      ? findNearestHotspot(orderedConnectorNodes.value, world.x, world.y, board.viewport.zoom, {
          excludeNodeId: fromId,
          sourcePoint: sourcePt,
        })
      : null);

  cancelConnectorDrag();

  if (kind === 'new') {
    if (!moved) {
      // Short click on a node or hotspot -> stay in click-to-connect mode from that source!
      if (fromId) {
        activeTool.value = 'connector';
      }
      return;
    }
    if (fromId) {
      // If pointer stayed inside the starting node itself without reaching another node, keep click-to-connect
      const fromNode = nodeById(fromId);
      if (
        !snapHit &&
        fromNode &&
        world.x >= fromNode.x &&
        world.x <= fromNode.x + fromNode.w &&
        world.y >= fromNode.y &&
        world.y <= fromNode.y + fromNode.h
      ) {
        activeTool.value = 'connector';
        return;
      }
      const conn: BoardConnector = snapHit
        ? {
            id: makeId('conn'),
            fromId,
            toId: snapHit.nodeId,
            fromAnchor: fromAnchor ?? 'auto',
            toAnchor: snapHit.exactPort ? snapHit.side : 'auto',
            label: '',
            color: activeColor.value === 'amber' ? 'slate' : activeColor.value,
            direction: activeConnectorDirection.value,
          }
        : {
            id: makeId('conn'),
            fromId,
            toId: '',
            fromAnchor: fromAnchor ?? 'auto',
            toAnchor: 'auto',
            toPoint: { x: Math.round(world.x), y: Math.round(world.y) },
            label: '',
            color: activeColor.value === 'amber' ? 'slate' : activeColor.value,
            direction: activeConnectorDirection.value,
          };
      board.connectors.push(conn);
      pendingConnectorFromId.value = null;
      pendingConnectorFromAnchor.value = null;
      selectedNodeIds.value = new Set();
      selectedStrokeIds.value = new Set();
      selectedConnectorIds.value = new Set([conn.id]);
      activeTool.value = 'select';
      emitBoardState();
      stageRef.value?.focus({ preventScroll: true });
      return;
    }
    if (fromPoint) {
      const dragDist = Math.hypot(world.x - fromPoint.x, world.y - fromPoint.y);
      if (!snapHit && dragDist < 12) {
        return;
      }
      const conn: BoardConnector = snapHit
        ? {
            id: makeId('conn'),
            fromId: '',
            toId: snapHit.nodeId,
            fromAnchor: 'auto',
            toAnchor: snapHit.exactPort ? snapHit.side : 'auto',
            fromPoint,
            label: '',
            color: activeColor.value === 'amber' ? 'slate' : activeColor.value,
            direction: activeConnectorDirection.value,
          }
        : {
            id: makeId('conn'),
            fromId: '',
            toId: '',
            fromAnchor: 'auto',
            toAnchor: 'auto',
            fromPoint,
            toPoint: { x: Math.round(world.x), y: Math.round(world.y) },
            label: '',
            color: activeColor.value === 'amber' ? 'slate' : activeColor.value,
            direction: activeConnectorDirection.value,
          };
      board.connectors.push(conn);
      selectedNodeIds.value = new Set();
      selectedStrokeIds.value = new Set();
      selectedConnectorIds.value = new Set([conn.id]);
      activeTool.value = 'select';
      emitBoardState();
      stageRef.value?.focus({ preventScroll: true });
    }
    return;
  }

  // Reattach finished
  if (moved) {
    emitBoardState();
  }
}

function clearTransientGuides() {
  activeSnapGuides.value = [];
  activeSpacingGuides.value = [];
  capturePreviewNodeIds.value = new Set();
  dropTargetSectionId.value = null;
}

function isPointOverCanvasDropZone(clientX: number, clientY: number): boolean {
  const stage = stageRef.value;
  if (!stage) return false;
  const sr = stage.getBoundingClientRect();
  if (clientX < sr.left || clientX > sr.right || clientY < sr.top || clientY > sr.bottom) {
    return false;
  }
  const el = typeof document !== 'undefined' ? document.elementFromPoint(clientX, clientY) : null;
  if (el?.closest('.board-dock, .board-subbar, .board-zoom-pill, .board-context-menu')) {
    return false;
  }
  return true;
}

function cancelDockDrag() {
  if (!dockDrag.active) return;
  dockDrag.active = false;
  dockDrag.dragging = false;
  dockDrag.pointerId = null;
  dockDrag.overStage = false;
  window.removeEventListener('pointermove', onDockDragMove, true);
  window.removeEventListener('pointerup', onDockDragUp, true);
  window.removeEventListener('pointercancel', onDockDragUp, true);
  clearTransientGuides();
}

function onDockToolClick(type: BoardNode['type'], shapeOverride?: ShapeVariant) {
  if (suppressNextDockClick) {
    suppressNextDockClick = false;
    return;
  }
  if (shapeOverride) {
    activeShapeVariant.value = shapeOverride;
  }
  activeTool.value = type;
}

function onDockToolPointerDown(
  type: BoardNode['type'],
  e: PointerEvent,
  shapeOverride?: ShapeVariant
) {
  if (e.button !== 0) return;
  finishInlineNodeEdit();
  closeContextMenu();
  const shape = type === 'shape' ? (shapeOverride ?? activeShapeVariant.value) : undefined;
  const dims = getDefaultNodeDimensions(type, shape);
  const world = clientToWorld(e.clientX, e.clientY);
  dockDrag.active = true;
  dockDrag.dragging = false;
  dockDrag.pointerId = e.pointerId;
  dockDrag.type = type;
  dockDrag.shape = shape;
  dockDrag.startClientX = e.clientX;
  dockDrag.startClientY = e.clientY;
  dockDrag.w = dims.w;
  dockDrag.h = dims.h;
  dockDrag.worldX = Math.round(world.x - dims.w / 2);
  dockDrag.worldY = Math.round(world.y - dims.h / 2);
  dockDrag.overStage = false;
  window.addEventListener('pointermove', onDockDragMove, true);
  window.addEventListener('pointerup', onDockDragUp, true);
  window.addEventListener('pointercancel', onDockDragUp, true);
}

function onDockDragMove(e: PointerEvent) {
  if (!dockDrag.active || (dockDrag.pointerId !== null && e.pointerId !== dockDrag.pointerId)) {
    return;
  }
  if (!dockDrag.dragging) {
    const dist = Math.hypot(e.clientX - dockDrag.startClientX, e.clientY - dockDrag.startClientY);
    if (dist <= 6) return;
    dockDrag.dragging = true;
    suppressNextDockClick = true;
    stageActive.value = true;
  }

  const over = isPointOverCanvasDropZone(e.clientX, e.clientY);
  dockDrag.overStage = over;
  if (!over) {
    clearTransientGuides();
    return;
  }

  const world = clientToWorld(e.clientX, e.clientY);
  let nextX = world.x - dockDrag.w / 2;
  let nextY = world.y - dockDrag.h / 2;

  if (smartSnapEnabled.value && !e.altKey && board.nodes.length > 0) {
    const others = board.nodes.map((n) => ({ id: n.id, x: n.x, y: n.y, w: n.w, h: n.h }));
    const snap = computeDragSnap(
      { x: nextX, y: nextY, w: dockDrag.w, h: dockDrag.h },
      others,
      board.viewport.zoom
    );
    nextX += snap.dx;
    nextY += snap.dy;
    activeSnapGuides.value = snap.guides;
    activeSpacingGuides.value = snap.spacingGuides;
  } else {
    activeSnapGuides.value = [];
    activeSpacingGuides.value = [];
  }

  dockDrag.worldX = Math.round(nextX);
  dockDrag.worldY = Math.round(nextY);

  if (dockDrag.type === 'section') {
    dropTargetSectionId.value = null;
    capturePreviewNodeIds.value = new Set(
      findNodesFullyContainedByRect(
        board.nodes,
        { x: dockDrag.worldX, y: dockDrag.worldY, w: dockDrag.w, h: dockDrag.h },
        '__dock_ghost__'
      )
    );
  } else {
    capturePreviewNodeIds.value = new Set();
    const ghostRect: BoardNode = {
      id: '__dock_ghost__',
      type: dockDrag.type,
      x: dockDrag.worldX,
      y: dockDrag.worldY,
      w: dockDrag.w,
      h: dockDrag.h,
      text: '',
      color: activeColor.value,
    };
    const targetSec = findEnclosingSection(board.nodes, ghostRect);
    dropTargetSectionId.value = targetSec?.id ?? null;
  }
}

function onDockDragUp(e: PointerEvent) {
  if (!dockDrag.active || (dockDrag.pointerId !== null && e.pointerId !== dockDrag.pointerId)) {
    return;
  }
  const wasDragging = dockDrag.dragging;
  const shouldDrop = wasDragging && dockDrag.overStage;
  const dropType = dockDrag.type;
  const dropShape = dockDrag.shape;
  const dropCenterX = dockDrag.worldX + dockDrag.w / 2;
  const dropCenterY = dockDrag.worldY + dockDrag.h / 2;

  cancelDockDrag();

  if (wasDragging) {
    setTimeout(() => {
      suppressNextDockClick = false;
    }, 0);
  }

  if (shouldDrop) {
    if (dropShape) {
      activeShapeVariant.value = dropShape;
    }
    createNodeAt(
      dropType,
      dropCenterX,
      dropCenterY,
      dropType !== 'mermaid' && dropType !== 'api_flow',
      dropShape
    );
    activeTool.value = 'select';
    if (dropType === 'mermaid' || dropType === 'api_flow') {
      stageRef.value?.focus({ preventScroll: true });
    }
  }
}

function hasCanvasDroppablePayload(dt: DataTransfer | null): boolean {
  if (!dt) return false;
  const types = Array.from(dt.types ?? []);
  return (
    types.includes(METRODECK_ENTRY_MIME) ||
    types.includes('Files') ||
    types.includes('text/plain') ||
    types.includes('text/markdown')
  );
}

function labelForDragDataTransfer(dt: DataTransfer | null): string {
  if (!dt) return 'Drop onto canvas';
  const types = Array.from(dt.types ?? []);
  if (types.includes(METRODECK_ENTRY_MIME)) return 'Drop note or board onto canvas';
  if (types.includes('Files')) return 'Drop file onto canvas';
  return 'Drop text or Mermaid onto canvas';
}

function onStageDragEnter(e: DragEvent) {
  if (!hasCanvasDroppablePayload(e.dataTransfer)) return;
  e.preventDefault();
  externalDrop.depth += 1;
  externalDrop.active = true;
  externalDrop.label = labelForDragDataTransfer(e.dataTransfer);
  const world = clientToWorld(e.clientX, e.clientY);
  externalDrop.worldX = Math.round(world.x);
  externalDrop.worldY = Math.round(world.y);
}

function onStageDragOver(e: DragEvent) {
  if (!hasCanvasDroppablePayload(e.dataTransfer)) return;
  e.preventDefault();
  if (e.dataTransfer) {
    e.dataTransfer.dropEffect = 'copy';
  }
  externalDrop.active = true;
  externalDrop.label = labelForDragDataTransfer(e.dataTransfer);
  const world = clientToWorld(e.clientX, e.clientY);
  externalDrop.worldX = Math.round(world.x);
  externalDrop.worldY = Math.round(world.y);
  const probe: BoardNode = {
    id: '__ext_drop__',
    type: 'sticky',
    x: world.x - 10,
    y: world.y - 10,
    w: 20,
    h: 20,
    text: '',
    color: activeColor.value,
  };
  dropTargetSectionId.value = findEnclosingSection(board.nodes, probe)?.id ?? null;
}

function onStageDragLeave() {
  externalDrop.depth = Math.max(0, externalDrop.depth - 1);
  if (externalDrop.depth === 0) {
    externalDrop.active = false;
    dropTargetSectionId.value = null;
  }
}

function createNodeFromDroppedSpec(
  spec: DroppedNodeSpec,
  worldX: number,
  worldY: number
): BoardNode {
  const dims = getDefaultNodeDimensions(spec.type, spec.shape);
  const w = spec.w ?? dims.w;
  const h = spec.h ?? dims.h;
  const node: BoardNode = {
    id: makeId(spec.type),
    type: spec.type,
    x: Math.round(worldX - w / 2),
    y: Math.round(worldY - h / 2),
    w,
    h,
    text: spec.text,
    color: spec.color ?? (spec.type === 'text' ? 'slate' : activeColor.value),
    shape: spec.type === 'shape' ? (spec.shape ?? 'rect') : undefined,
  };
  if (spec.type !== 'section') {
    const enclosing = findEnclosingSection(board.nodes, node);
    if (enclosing) {
      node.parentId = enclosing.id;
    }
  }
  board.nodes.push(node);
  if (spec.type === 'section') {
    reparentForSectionBounds(board.nodes, node.id);
  }
  return node;
}

async function onStageDrop(e: DragEvent) {
  const dt = e.dataTransfer;
  externalDrop.active = false;
  externalDrop.depth = 0;
  dropTargetSectionId.value = null;
  if (!hasCanvasDroppablePayload(dt)) return;

  e.preventDefault();
  e.stopPropagation();
  stageActive.value = true;
  finishInlineNodeEdit();
  closeContextMenu();

  const world = clientToWorld(e.clientX, e.clientY);
  const specs: DroppedNodeSpec[] = [];

  const entryJson = dt?.getData(METRODECK_ENTRY_MIME) || '';
  if (entryJson) {
    const spec = classifyDroppedPayload({ entryJson });
    if (spec) specs.push(spec);
  } else if (dt?.files && dt.files.length > 0) {
    const readableExtRe = /\.(?:md|markdown|txt|mmd|mermaid|json|ya?ml|toml|csv|ts|tsx|js|jsx|rs|py|go|sh|css|html)$/i;
    for (const file of Array.from(dt.files).slice(0, 8)) {
      if (file.size > 512 * 1024) continue;
      if (!file.type.startsWith('text/') && !readableExtRe.test(file.name)) continue;
      try {
        const fileText = await file.text();
        const spec = classifyDroppedPayload({ fileName: file.name, fileText });
        if (spec) specs.push(spec);
      } catch {
        // ignore unreadable file
      }
    }
  } else {
    const plain = dt?.getData('text/markdown') || dt?.getData('text/plain') || '';
    const spec = classifyDroppedPayload({ text: plain });
    if (spec) specs.push(spec);
  }

  if (specs.length === 0) return;

  const createdIds = new Set<string>();
  specs.forEach((spec, idx) => {
    const node = createNodeFromDroppedSpec(spec, world.x + idx * 28, world.y + idx * 28);
    createdIds.add(node.id);
  });

  selectedNodeIds.value = createdIds;
  selectedConnectorIds.value = new Set();
  selectedStrokeIds.value = new Set();
  activeTool.value = 'select';
  emitBoardState();
  stageRef.value?.focus({ preventScroll: true });
}

function sectionChildCount(sectionId: string): number {
  return countSectionChildren(board.nodes, sectionId);
}

const totalSelectedCount = computed(
  () => selectedNodeIds.value.size + selectedConnectorIds.value.size + selectedStrokeIds.value.size
);

const isBoardEmpty = computed(() => board.nodes.length === 0 && board.strokes.length === 0);

const showColorSubbar = computed(
  () =>
    activeTool.value === 'sticky' ||
    activeTool.value === 'shape' ||
    activeTool.value === 'text' ||
    activeTool.value === 'connector' ||
    activeTool.value === 'pen' ||
    activeTool.value === 'section' ||
    activeTool.value === 'mermaid' ||
    activeTool.value === 'table' ||
    activeTool.value === 'api_flow'
);

const selectedConnectorDirection = computed<ConnectorDirection | null>(() => {
  if (selectedConnectorIds.value.size === 0) return null;
  let shared: ConnectorDirection | null = null;
  for (const c of board.connectors) {
    if (!selectedConnectorIds.value.has(c.id)) continue;
    const dir = normalizeConnectorDirection(c.direction);
    if (shared === null) shared = dir;
    else if (shared !== dir) return null;
  }
  return shared;
});

function connectorMarkerStart(direction: ConnectorDirection | undefined, selected: boolean): string | undefined {
  const dir = normalizeConnectorDirection(direction);
  if (dir !== 'backward' && dir !== 'both') return undefined;
  return selected ? `url(#arrow-active-${uid})` : `url(#arrow-${uid})`;
}

function connectorMarkerEnd(direction: ConnectorDirection | undefined, selected: boolean): string | undefined {
  const dir = normalizeConnectorDirection(direction);
  if (dir !== 'forward' && dir !== 'both') return undefined;
  return selected ? `url(#arrow-active-${uid})` : `url(#arrow-${uid})`;
}

const hasSelectedShape = computed(() => {
  for (const id of selectedNodeIds.value) {
    if (nodeById(id)?.type === 'shape') return true;
  }
  return false;
});

const selectedShapeVariant = computed<ShapeVariant | null>(() => {
  let shared: ShapeVariant | null = null;
  for (const id of selectedNodeIds.value) {
    const n = nodeById(id);
    if (!n || n.type !== 'shape') continue;
    const v = normalizeShapeVariant(n.shape);
    if (shared === null) shared = v;
    else if (shared !== v) return null;
  }
  return shared;
});

function applyShapeVariant(variant: ShapeVariant) {
  activeShapeVariant.value = variant;
  if (selectedNodeIds.value.size === 0) return;
  let changed = false;
  for (const id of selectedNodeIds.value) {
    const n = nodeById(id);
    if (n && n.type === 'shape' && normalizeShapeVariant(n.shape) !== variant) {
      n.shape = variant;
      changed = true;
    }
  }
  if (changed) emitBoardState();
}

function setSelectedConnectorDirection(dir: ConnectorDirection) {
  activeConnectorDirection.value = dir;
  if (selectedConnectorIds.value.size === 0) return;
  let changed = false;
  for (const c of board.connectors) {
    if (selectedConnectorIds.value.has(c.id) && normalizeConnectorDirection(c.direction) !== dir) {
      c.direction = dir;
      changed = true;
    }
  }
  if (changed) emitBoardState();
}

const zoomPercent = computed(() => Math.round(board.viewport.zoom * 100));

const gridStyle = computed(() =>
  canvasGridStyle(settings.canvasGridVisible, board.viewport)
);

const worldTransformStyle = computed(() => ({
  transform: `translate(${board.viewport.x}px, ${board.viewport.y}px) scale(${board.viewport.zoom})`,
}));

// ---- Coordinate Helpers ----
function clientToWorld(clientX: number, clientY: number): { x: number; y: number } {
  const rect = stageRef.value?.getBoundingClientRect();
  if (!rect) return { x: 0, y: 0 };
  return {
    x: (clientX - rect.left - board.viewport.x) / board.viewport.zoom,
    y: (clientY - rect.top - board.viewport.y) / board.viewport.zoom,
  };
}

function clearSelection() {
  selectedNodeIds.value = new Set();
  selectedConnectorIds.value = new Set();
  selectedStrokeIds.value = new Set();
}

function selectSingleNode(id: string) {
  selectedNodeIds.value = new Set([id]);
  selectedConnectorIds.value = new Set();
  selectedStrokeIds.value = new Set();
}

function toggleNodeSelection(id: string) {
  const next = new Set(selectedNodeIds.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  selectedNodeIds.value = next;
}

function nodeById(id: string): BoardNode | undefined {
  return board.nodes.find((n) => n.id === id);
}

// ---- Pointer Interaction State ----
type ResizeHandle = 'nw' | 'ne' | 'sw' | 'se' | 'n' | 'e' | 's' | 'w';

const interaction = reactive<{
  mode: 'none' | 'pan' | 'drag-nodes' | 'marquee' | 'resize' | 'draw' | 'create-drag';
  pointerId: number | null;
  startClientX: number;
  startClientY: number;
  startVpX: number;
  startVpY: number;
  startWorldX: number;
  startWorldY: number;
  dragMoved: boolean;
  detachSectionMove: boolean;
  dragOrigins: Record<string, { x: number; y: number }>;
  clickedStickyId: string | null;
  pendingSingleSelectId: string | null;
  resizeNodeId: string | null;
  resizeHandle: ResizeHandle | null;
  resizeOrig: { x: number; y: number; w: number; h: number };
  marquee: { x: number; y: number; w: number; h: number } | null;
  marqueeBase: { nodes: Set<string>; strokes: Set<string>; connectors: Set<string> } | null;
  activeStroke: BoardStroke | null;
  draftNodeId: string | null;
}>({
  mode: 'none',
  pointerId: null,
  startClientX: 0,
  startClientY: 0,
  startVpX: 0,
  startVpY: 0,
  startWorldX: 0,
  startWorldY: 0,
  dragMoved: false,
  detachSectionMove: false,
  dragOrigins: {},
  clickedStickyId: null,
  pendingSingleSelectId: null,
  resizeNodeId: null,
  resizeHandle: null,
  resizeOrig: { x: 0, y: 0, w: 0, h: 0 },
  marquee: null,
  marqueeBase: null,
  activeStroke: null,
  draftNodeId: null,
});

function isNodeInsideSection(node: BoardNode, section: BoardNode): boolean {
  if (node.id === section.id || node.type === 'section') return false;
  const cx = node.x + node.w / 2;
  const cy = node.y + node.h / 2;
  return cx >= section.x && cx <= section.x + section.w && cy >= section.y && cy <= section.y + section.h;
}

function startPan(e: PointerEvent) {
  closeContextMenu();
  interaction.mode = 'pan';
  interaction.pointerId = e.pointerId;
  interaction.startClientX = e.clientX;
  interaction.startClientY = e.clientY;
  interaction.startVpX = board.viewport.x;
  interaction.startVpY = board.viewport.y;
  stageRef.value?.setPointerCapture?.(e.pointerId);
}

function focusNodeEditor(nodeId: string, selectAll = true) {
  if (editingNodeId.value === nodeId) return;
  editingNodeId.value = nodeId;
  editingConnectorId.value = null;
  void nextTick(() => {
    const el = stageRef.value?.querySelector(`[data-edit-node="${nodeId}"]`) as
      | HTMLTextAreaElement
      | HTMLInputElement
      | null;
    if (el) {
      el.focus({ preventScroll: true });
      if (selectAll) {
        el.select();
      } else {
        const len = el.value.length;
        el.setSelectionRange?.(len, len);
      }
    }
  });
}

function onTextNodeInput(node: BoardNode, e: Event) {
  const el = e.target as HTMLTextAreaElement | null;
  if (el && el.scrollHeight + 10 > node.h) {
    node.h = Math.min(600, Math.round(el.scrollHeight + 10));
  }
  scheduleTextEmit();
}

function focusConnectorEditor(connId: string) {
  if (editingConnectorId.value === connId) return;
  editingConnectorId.value = connId;
  editingNodeId.value = null;
  void nextTick(() => {
    const el = stageRef.value?.querySelector(`[data-edit-conn="${connId}"]`) as HTMLInputElement | null;
    if (el) {
      el.focus({ preventScroll: true });
      el.select();
    }
  });
}

function onNodeDoubleClick(node: BoardNode, e: MouseEvent) {
  e.stopPropagation();
  if (activeTool.value !== 'select') return;
  selectSingleNode(node.id);
  focusNodeEditor(
    node.id,
    node.type !== 'mermaid' && node.type !== 'table' && node.type !== 'api_flow'
  );
}

function editSelectedItem() {
  if (selectedNodeIds.value.size === 1) {
    const id = Array.from(selectedNodeIds.value)[0];
    const n = nodeById(id);
    if (n) {
      focusNodeEditor(
        id,
        n.type !== 'mermaid' && n.type !== 'table' && n.type !== 'api_flow'
      );
    }
    return;
  }
  if (selectedConnectorIds.value.size === 1) {
    const cid = Array.from(selectedConnectorIds.value)[0];
    focusConnectorEditor(cid);
  }
}

function createNodeAt(
  type: BoardNode['type'],
  worldX: number,
  worldY: number,
  autoEdit = true,
  shapeOverride?: ShapeVariant,
  skipEmit = false
): BoardNode {
  const shapeVariant = shapeOverride ?? activeShapeVariant.value;
  const shapeMeta = getShapeMeta(shapeVariant);
  const defaults: Record<BoardNode['type'], { w: number; h: number; text: string; color: BoardColor }> = {
    sticky: { w: 204, h: 168, text: '', color: activeColor.value },
    shape: {
      w: shapeMeta.defaultW,
      h: shapeMeta.defaultH,
      text: shapeMeta.defaultLabel,
      color: activeColor.value,
    },
    text: { w: 240, h: 48, text: 'Heading', color: 'slate' },
    section: { w: 420, h: 280, text: 'Section', color: activeColor.value },
    mermaid: { w: 380, h: 240, text: DEFAULT_MERMAID_TEMPLATE, color: activeColor.value },
    table: { w: 460, h: 220, text: DEFAULT_MARKDOWN_TABLE_TEMPLATE, color: activeColor.value },
    api_flow: { w: 760, h: 460, text: DEFAULT_API_FLOW_JSON, color: 'sky' },
  };
  const cfg = defaults[type];
  const node: BoardNode = {
    id: makeId(type),
    type,
    x: Math.round(worldX - cfg.w / 2),
    y: Math.round(worldY - cfg.h / 2),
    w: cfg.w,
    h: cfg.h,
    text: cfg.text,
    color: cfg.color,
    shape: type === 'shape' ? shapeVariant : undefined,
  };
  if (type !== 'section') {
    const enclosing = findEnclosingSection(board.nodes, node);
    if (enclosing) {
      node.parentId = enclosing.id;
    }
  }
  board.nodes.push(node);
  if (type === 'section' && !skipEmit) {
    reparentForSectionBounds(board.nodes, node.id);
  }
  selectSingleNode(node.id);
  if (!skipEmit) {
    emitBoardState();
  }
  if (autoEdit) {
    focusNodeEditor(node.id);
  }
  return node;
}

// ---- Multi-touch Pinch-Zoom, Two-Finger Pan & Touch Long-Press ----
const activePointers = new Map<number, { x: number; y: number }>();
let pinchState: { prevDist: number; prevMidX: number; prevMidY: number } | null = null;
let touchLongPressTimer: ReturnType<typeof setTimeout> | null = null;
let touchLongPressOrigin: { x: number; y: number } | null = null;

function clearTouchLongPress() {
  if (touchLongPressTimer) {
    clearTimeout(touchLongPressTimer);
    touchLongPressTimer = null;
  }
  touchLongPressOrigin = null;
}

function beginTouchLongPress(
  e: PointerEvent,
  target: ContextMenuTarget,
  opts?: { nodeId?: string; connectorId?: string }
) {
  clearTouchLongPress();
  if (e.pointerType !== 'touch') return;
  const cx = e.clientX;
  const cy = e.clientY;
  touchLongPressOrigin = { x: cx, y: cy };
  touchLongPressTimer = setTimeout(() => {
    touchLongPressTimer = null;
    if (interaction.dragMoved || activePointers.size !== 1) return;
    interaction.mode = 'none';
    interaction.marquee = null;
    interaction.clickedStickyId = null;
    openContextMenuAt({ clientX: cx, clientY: cy } as MouseEvent, target, opts);
  }, 500);
}

function beginPinchFromActivePointers() {
  clearTouchLongPress();
  const pts = Array.from(activePointers.values());
  if (pts.length < 2) return;
  const [p1, p2] = pts;
  const dist = Math.max(1, Math.hypot(p2.x - p1.x, p2.y - p1.y));
  const midX = (p1.x + p2.x) / 2;
  const midY = (p1.y + p2.y) / 2;
  pinchState = { prevDist: dist, prevMidX: midX, prevMidY: midY };
  // Cancel any single-finger drag/marquee/draw in progress so pinch takes over cleanly
  if (interaction.mode === 'draw' && interaction.activeStroke && interaction.activeStroke.points.length <= 2) {
    board.strokes = board.strokes.filter((s) => s.id !== interaction.activeStroke?.id);
  }
  interaction.mode = 'none';
  interaction.marquee = null;
  interaction.activeStroke = null;
  interaction.clickedStickyId = null;
}

function onStagePointerDown(e: PointerEvent) {
  activePointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  if (activePointers.size >= 2) {
    e.preventDefault();
    beginPinchFromActivePointers();
    return;
  }

  if (e.button === 1 || spacePressed.value || activeTool.value === 'hand') {
    e.preventDefault();
    startPan(e);
    return;
  }
  if (e.button !== 0) return;

  if (contextMenu.open) {
    closeContextMenu();
  }

  // Clicking blank canvas commits and closes any active inline edit
  finishInlineNodeEdit();

  const world = clientToWorld(e.clientX, e.clientY);
  cursorWorld.x = world.x;
  cursorWorld.y = world.y;
  pointerOnStage = true;
  emitCanvasCollabPresence(false);

  if (activeTool.value === 'connector') {
    if (pendingConnectorFromId.value) {
      pendingConnectorFromId.value = null;
      pendingConnectorFromAnchor.value = null;
      hoveredHotspot.value = null;
      return;
    }
    e.preventDefault();
    const startHit = findNearestHotspot(orderedConnectorNodes.value, world.x, world.y, board.viewport.zoom);
    if (startHit) {
      startNewConnectorDrag(e, {
        fromId: startHit.nodeId,
        fromAnchor: startHit.exactPort ? startHit.side : null,
        fromPoint: null,
        cursorX: startHit.x,
        cursorY: startHit.y,
      });
    } else {
      startNewConnectorDrag(e, {
        fromId: null,
        fromAnchor: null,
        fromPoint: { x: Math.round(world.x), y: Math.round(world.y) },
        cursorX: world.x,
        cursorY: world.y,
      });
    }
    return;
  }

  if (activeTool.value === 'sticky') {
    e.preventDefault();
    createNodeAt('sticky', world.x, world.y, true);
    activeTool.value = 'select';
    return;
  }

  if (activeTool.value === 'text') {
    e.preventDefault();
    createNodeAt('text', world.x, world.y, true);
    activeTool.value = 'select';
    return;
  }

  if (activeTool.value === 'mermaid') {
    e.preventDefault();
    createNodeAt('mermaid', world.x, world.y, false);
    activeTool.value = 'select';
    return;
  }

  if (activeTool.value === 'table') {
    e.preventDefault();
    createNodeAt('table', world.x, world.y, true);
    activeTool.value = 'select';
    return;
  }

  if (activeTool.value === 'api_flow') {
    e.preventDefault();
    createNodeAt('api_flow', world.x, world.y, false);
    activeTool.value = 'select';
    return;
  }

  if (activeTool.value === 'shape' || activeTool.value === 'section') {
    e.preventDefault();
    const node = createNodeAt(activeTool.value, world.x, world.y, false, undefined, true);
    node.x = Math.round(world.x);
    node.y = Math.round(world.y);
    interaction.mode = 'create-drag';
    interaction.pointerId = e.pointerId;
    interaction.startWorldX = world.x;
    interaction.startWorldY = world.y;
    interaction.draftNodeId = node.id;
    interaction.dragMoved = false;
    stageRef.value?.setPointerCapture?.(e.pointerId);
    return;
  }

  if (activeTool.value === 'pen') {
    const stroke: BoardStroke = {
      id: makeId('stroke'),
      color: activeColor.value,
      width: activePenWidth.value,
      points: [[world.x, world.y]],
    };
    board.strokes.push(stroke);
    interaction.mode = 'draw';
    interaction.pointerId = e.pointerId;
    interaction.activeStroke = stroke;
    stageRef.value?.setPointerCapture?.(e.pointerId);
    return;
  }

  // Select tool on empty canvas: check world-space connector/stroke proximity first (100% browser-proof),
  // otherwise begin marquee selection.
  if (activeTool.value === 'select') {
    const hitConn = hitTestConnectorAtWorld(world.x, world.y);
    if (hitConn) {
      onConnectorPointerDown(hitConn, e);
      return;
    }
    const hitStroke = hitTestStrokeAtWorld(world.x, world.y);
    if (hitStroke) {
      onStrokePointerDown(hitStroke, e);
      return;
    }
    beginTouchLongPress(e, 'canvas');
  }

  if (e.shiftKey) {
    interaction.marqueeBase = {
      nodes: new Set(selectedNodeIds.value),
      strokes: new Set(selectedStrokeIds.value),
      connectors: new Set(selectedConnectorIds.value),
    };
  } else {
    interaction.marqueeBase = null;
    clearSelection();
  }
  interaction.mode = 'marquee';
  interaction.pointerId = e.pointerId;
  interaction.startWorldX = world.x;
  interaction.startWorldY = world.y;
  interaction.marquee = { x: world.x, y: world.y, w: 0, h: 0 };
  stageRef.value?.setPointerCapture?.(e.pointerId);
}

function onStageDoubleClick(e: MouseEvent) {
  if (activeTool.value !== 'select') return;
  const target = e.target as HTMLElement | null;
  if (
    target?.closest(
      '.board-node, .board-dock, .board-subbar, .board-selection-bar, .board-zoom-pill, .board-context-menu'
    )
  ) {
    return;
  }
  // Never spawn accidental sticky notes on blank-canvas double-click;
  // only edit a nearby connector label if the user double-clicked right over an arrow.
  const world = clientToWorld(e.clientX, e.clientY);
  const hitConn = hitTestConnectorAtWorld(world.x, world.y);
  if (hitConn) {
    selectedNodeIds.value = new Set();
    selectedStrokeIds.value = new Set();
    selectedConnectorIds.value = new Set([hitConn.id]);
    focusConnectorEditor(hitConn.id);
  }
}

function onNodePointerDown(node: BoardNode, e: PointerEvent) {
  activePointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  if (activePointers.size >= 2) {
    e.stopPropagation();
    e.preventDefault();
    beginPinchFromActivePointers();
    return;
  }

  if (e.button === 1 || spacePressed.value || activeTool.value === 'hand') {
    // Allow pan even when starting over a node
    e.stopPropagation();
    e.preventDefault();
    startPan(e);
    return;
  }
  if (e.button !== 0) return;

  if (contextMenu.open) {
    closeContextMenu();
  }

  // Allow pen drawing over sections/nodes
  if (activeTool.value === 'pen') return;

  // Clicking empty interior space of a Section in select mode lets users marquee-select
  // nodes inside the section cleanly; drag/select the section via its header pill or border.
  if (node.type === 'section' && activeTool.value === 'select') {
    const targetEl = e.target as HTMLElement | null;
    const onPill = Boolean(targetEl?.closest('.section-pill'));
    if (!onPill) {
      const worldPt = clientToWorld(e.clientX, e.clientY);
      const edgePad = 14 / Math.max(0.25, board.viewport.zoom);
      const nearBorder =
        worldPt.x - node.x <= edgePad ||
        node.x + node.w - worldPt.x <= edgePad ||
        worldPt.y - node.y <= edgePad ||
        node.y + node.h - worldPt.y <= edgePad;
      if (!nearBorder) {
        // Fall through to stage pointerdown so marquee selection works inside sections
        return;
      }
    }
  }

  // Placement tools always place on canvas even when starting over a node or section
  if (
    activeTool.value === 'sticky' ||
    activeTool.value === 'text' ||
    activeTool.value === 'mermaid' ||
    activeTool.value === 'table' ||
    activeTool.value === 'api_flow' ||
    activeTool.value === 'shape' ||
    activeTool.value === 'section'
  ) {
    return;
  }

  e.stopPropagation();

  // If currently editing this node, let browser handle text cursor/selection inside textarea/input
  if (editingNodeId.value === node.id) return;

  finishInlineNodeEdit();

  if (activeTool.value === 'connector') {
    const world = clientToWorld(e.clientX, e.clientY);
    if (!pendingConnectorFromId.value) {
      e.preventDefault();
      const hp = findNearestHotspot([node], world.x, world.y, board.viewport.zoom);
      startNewConnectorDrag(e, {
        fromId: node.id,
        fromAnchor: hp?.exactPort ? hp.side : null,
        fromPoint: null,
        cursorX: hp?.exactPort ? hp.x : world.x,
        cursorY: hp?.exactPort ? hp.y : world.y,
      });
    } else if (pendingConnectorFromId.value !== node.id) {
      const targetHp = findNearestHotspot([node], world.x, world.y, board.viewport.zoom, {
        sourcePoint: getNewConnectorSourcePoint(),
      });
      const conn: BoardConnector = {
        id: makeId('conn'),
        fromId: pendingConnectorFromId.value,
        toId: node.id,
        fromAnchor: pendingConnectorFromAnchor.value ?? 'auto',
        toAnchor: targetHp?.exactPort ? targetHp.side : 'auto',
        label: '',
        color: activeColor.value === 'amber' ? 'slate' : activeColor.value,
        direction: activeConnectorDirection.value,
      };
      board.connectors.push(conn);
      pendingConnectorFromId.value = null;
      pendingConnectorFromAnchor.value = null;
      hoveredHotspot.value = null;
      selectedNodeIds.value = new Set();
      selectedStrokeIds.value = new Set();
      selectedConnectorIds.value = new Set([conn.id]);
      emitBoardState();
      activeTool.value = 'select';
    } else {
      pendingConnectorFromId.value = null;
      pendingConnectorFromAnchor.value = null;
    }
    return;
  }

  const wasAlreadySoleSelected =
    selectedNodeIds.value.size === 1 && selectedNodeIds.value.has(node.id);
  const wasInMultiSelection =
    !e.shiftKey && selectedNodeIds.value.size > 1 && selectedNodeIds.value.has(node.id);

  if (e.shiftKey) {
    toggleNodeSelection(node.id);
    if (!selectedNodeIds.value.has(node.id)) {
      return;
    }
  } else if (!selectedNodeIds.value.has(node.id)) {
    selectSingleNode(node.id);
  }

  // Begin drag move for all selected nodes.
  // Holding Ctrl/Cmd while dragging a section moves ONLY the section itself, keeping its children
  // in their global coordinates; otherwise section drags move all recursively nested children too.
  const origins: Record<string, { x: number; y: number }> = {};
  const detachSectionMove = Boolean(
    (e.ctrlKey || e.metaKey) &&
      Array.from(selectedNodeIds.value).some((id) => nodeById(id)?.type === 'section')
  );
  const movingIds = detachSectionMove
    ? new Set(selectedNodeIds.value)
    : collectSectionDescendants(board.nodes, selectedNodeIds.value);
  for (const id of movingIds) {
    const n = nodeById(id);
    if (n) {
      origins[n.id] = { x: n.x, y: n.y };
    }
  }

  const world = clientToWorld(e.clientX, e.clientY);
  interaction.mode = 'drag-nodes';
  interaction.pointerId = e.pointerId;
  interaction.startClientX = e.clientX;
  interaction.startClientY = e.clientY;
  interaction.startWorldX = world.x;
  interaction.startWorldY = world.y;
  interaction.dragOrigins = origins;
  interaction.dragMoved = false;
  interaction.detachSectionMove = detachSectionMove;
  interaction.pendingSingleSelectId = wasInMultiSelection ? node.id : null;
  // Touch-only tap-to-edit on already-selected text/sticky/shape; desktop mouse uses double-click or Enter!
  interaction.clickedStickyId =
    e.pointerType === 'touch' &&
    activeTool.value === 'select' &&
    !e.shiftKey &&
    wasAlreadySoleSelected &&
    node.type !== 'mermaid' &&
    node.type !== 'table' &&
    node.type !== 'api_flow' &&
    node.type !== 'section'
      ? node.id
      : null;
  beginTouchLongPress(e, 'node', { nodeId: node.id });
  // NOTE: Do NOT call stageRef.setPointerCapture here! Capturing on stageRef before drag
  // retargets `dblclick` away from `.board-node` onto `.board-stage`. Capture starts in
  // onStagePointerMove once the 4px drag threshold is crossed.
}

function onResizePointerDown(node: BoardNode, handle: ResizeHandle, e: PointerEvent) {
  e.stopPropagation();
  e.preventDefault();
  closeContextMenu();
  finishInlineNodeEdit();
  const world = clientToWorld(e.clientX, e.clientY);
  interaction.mode = 'resize';
  interaction.pointerId = e.pointerId;
  interaction.startWorldX = world.x;
  interaction.startWorldY = world.y;
  interaction.resizeNodeId = node.id;
  interaction.resizeHandle = handle;
  interaction.resizeOrig = { x: node.x, y: node.y, w: node.w, h: node.h };
  interaction.dragMoved = false;
  stageRef.value?.setPointerCapture?.(e.pointerId);
}

function onConnectorPointerDown(conn: BoardConnector, e: PointerEvent) {
  if (e.button === 1 || spacePressed.value || activeTool.value === 'hand') {
    return; // let stage pan
  }
  if (e.button !== 0) return;
  if (activeTool.value !== 'select' && activeTool.value !== 'connector') return;
  e.stopPropagation();
  closeContextMenu();
  finishInlineNodeEdit();
  if (e.shiftKey) {
    const next = new Set(selectedConnectorIds.value);
    if (next.has(conn.id)) next.delete(conn.id);
    else next.add(conn.id);
    selectedConnectorIds.value = next;
  } else {
    selectedNodeIds.value = new Set();
    selectedStrokeIds.value = new Set();
    selectedConnectorIds.value = new Set([conn.id]);
  }
}

function onConnectorClick(conn: BoardConnector, e: MouseEvent) {
  e.stopPropagation();
  closeContextMenu();
  if (editingConnectorId.value === conn.id) return;
  finishInlineNodeEdit();
  if (e.shiftKey) {
    const next = new Set(selectedConnectorIds.value);
    if (next.has(conn.id)) next.delete(conn.id);
    else next.add(conn.id);
    selectedConnectorIds.value = next;
  } else {
    selectedNodeIds.value = new Set();
    selectedStrokeIds.value = new Set();
    selectedConnectorIds.value = new Set([conn.id]);
  }
}

function onStrokePointerDown(stroke: BoardStroke, e: PointerEvent) {
  if (e.button === 1 || spacePressed.value || activeTool.value === 'hand') {
    return; // let stage pan
  }
  if (e.button !== 0 || activeTool.value !== 'select') return;
  e.stopPropagation();
  closeContextMenu();
  finishInlineNodeEdit();
  if (e.shiftKey) {
    const next = new Set(selectedStrokeIds.value);
    if (next.has(stroke.id)) next.delete(stroke.id);
    else next.add(stroke.id);
    selectedStrokeIds.value = next;
  } else {
    selectedNodeIds.value = new Set();
    selectedConnectorIds.value = new Set();
    selectedStrokeIds.value = new Set([stroke.id]);
  }
}

function onStagePointerMove(e: PointerEvent) {
  if (activePointers.has(e.pointerId)) {
    activePointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
  }
  if (
    touchLongPressOrigin &&
    Math.hypot(e.clientX - touchLongPressOrigin.x, e.clientY - touchLongPressOrigin.y) > 10
  ) {
    clearTouchLongPress();
  }
  if (activePointers.size === 2 && pinchState) {
    const [p1, p2] = Array.from(activePointers.values());
    const dist = Math.max(1, Math.hypot(p2.x - p1.x, p2.y - p1.y));
    const midX = (p1.x + p2.x) / 2;
    const midY = (p1.y + p2.y) / 2;
    const rect = stageRef.value?.getBoundingClientRect();
    if (rect) {
      const localMidX = midX - rect.left;
      const localMidY = midY - rect.top;
      const scaleFactor = dist / pinchState.prevDist;
      const nextZoom = Math.max(0.2, Math.min(3, board.viewport.zoom * scaleFactor));
      const ratio = nextZoom / board.viewport.zoom;
      board.viewport.x =
        localMidX - (localMidX - board.viewport.x) * ratio + (midX - pinchState.prevMidX);
      board.viewport.y =
        localMidY - (localMidY - board.viewport.y) * ratio + (midY - pinchState.prevMidY);
      board.viewport.zoom = nextZoom;
      markViewportChanged();
    }
    pinchState = { prevDist: dist, prevMidX: midX, prevMidY: midY };
    return;
  }

  const world = clientToWorld(e.clientX, e.clientY);
  cursorWorld.x = world.x;
  cursorWorld.y = world.y;
  pointerOnStage = true;
  emitCanvasCollabPresence(false);

  if (activeTool.value === 'connector' && pendingConnectorFromId.value && !connectorDrag.active) {
    hoveredHotspot.value = findNearestHotspot(orderedConnectorNodes.value, world.x, world.y, board.viewport.zoom, {
      excludeNodeId: pendingConnectorFromId.value,
      sourcePoint: getNewConnectorSourcePoint(),
    });
  }

  if (interaction.mode === 'pan') {
    board.viewport.x = interaction.startVpX + (e.clientX - interaction.startClientX);
    board.viewport.y = interaction.startVpY + (e.clientY - interaction.startClientY);
    markViewportChanged();
    return;
  }

  if (interaction.mode === 'drag-nodes') {
    if (!interaction.dragMoved) {
      const moveDist = Math.hypot(e.clientX - interaction.startClientX, e.clientY - interaction.startClientY);
      if (moveDist <= 4) return;
      interaction.dragMoved = true;
      try {
        stageRef.value?.setPointerCapture?.(e.pointerId);
      } catch {
        // ignore if pointer already ended
      }
    }
    let dx = world.x - interaction.startWorldX;
    let dy = world.y - interaction.startWorldY;

    // Context-based FigJam smart snapping against non-moving neighboring items (hold Alt to bypass)
    const movingIdSet = new Set(Object.keys(interaction.dragOrigins));
    if (smartSnapEnabled.value && !e.altKey) {
      let minX = Infinity;
      let minY = Infinity;
      let maxX = -Infinity;
      let maxY = -Infinity;
      // Snap using the explicitly selected root items' bounding box (feels crisp when dragging sections or multi-select)
      const snapRoots =
        selectedNodeIds.value.size > 0
          ? [...selectedNodeIds.value].filter((id) => interaction.dragOrigins[id])
          : Object.keys(interaction.dragOrigins);
      for (const id of snapRoots) {
        const orig = interaction.dragOrigins[id];
        const n = nodeById(id);
        if (!orig || !n) continue;
        minX = Math.min(minX, orig.x + dx);
        minY = Math.min(minY, orig.y + dy);
        maxX = Math.max(maxX, orig.x + dx + n.w);
        maxY = Math.max(maxY, orig.y + dy + n.h);
      }
      if (Number.isFinite(minX)) {
        const others = board.nodes
          .filter((n) => !movingIdSet.has(n.id))
          .map((n) => ({ id: n.id, x: n.x, y: n.y, w: n.w, h: n.h }));
        const snap = computeDragSnap(
          { x: minX, y: minY, w: maxX - minX, h: maxY - minY },
          others,
          board.viewport.zoom
        );
        dx += snap.dx;
        dy += snap.dy;
        activeSnapGuides.value = snap.guides;
        activeSpacingGuides.value = snap.spacingGuides;
      } else {
        activeSnapGuides.value = [];
        activeSpacingGuides.value = [];
      }
    } else {
      activeSnapGuides.value = [];
      activeSpacingGuides.value = [];
    }

    for (const [id, orig] of Object.entries(interaction.dragOrigins)) {
      const n = nodeById(id);
      if (n) {
        n.x = Math.round(orig.x + dx);
        n.y = Math.round(orig.y + dy);
      }
    }

    // Highlight potential parent section drop target when dragging a node/section over another section
    let nextDropSec: string | null = null;
    for (const id of selectedNodeIds.value) {
      const n = nodeById(id);
      if (!n) continue;
      const target = findEnclosingSection(board.nodes, n, movingIdSet);
      if (target) {
        nextDropSec = target.id;
        break;
      }
    }
    dropTargetSectionId.value = nextDropSec;
    scheduleLiveDragEmit();
    return;
  }

  if (interaction.mode === 'resize' && interaction.resizeNodeId && interaction.resizeHandle) {
    const n = nodeById(interaction.resizeNodeId);
    if (!n) return;
    const dx = world.x - interaction.startWorldX;
    const dy = world.y - interaction.startWorldY;
    const orig = interaction.resizeOrig;
    const minW =
      n.type === 'api_flow'
        ? 380
        : n.type === 'table'
          ? 260
          : n.type === 'mermaid'
            ? 220
            : n.type === 'section'
              ? 180
              : n.type === 'text'
                ? 80
                : 90;
    const minH =
      n.type === 'api_flow'
        ? 220
        : n.type === 'table'
          ? 140
          : n.type === 'mermaid'
            ? 140
            : n.type === 'section'
              ? 120
              : n.type === 'text'
                ? 32
                : 56;
    let nextX = orig.x;
    let nextY = orig.y;
    let nextW = orig.w;
    let nextH = orig.h;

    if (interaction.resizeHandle.includes('e')) {
      nextW = Math.max(minW, orig.w + dx);
    }
    if (interaction.resizeHandle.includes('s')) {
      nextH = Math.max(minH, orig.h + dy);
    }
    if (interaction.resizeHandle.includes('w')) {
      const proposedW = Math.max(minW, orig.w - dx);
      nextX = orig.x + (orig.w - proposedW);
      nextW = proposedW;
    }
    if (interaction.resizeHandle.includes('n')) {
      const proposedH = Math.max(minH, orig.h - dy);
      nextY = orig.y + (orig.h - proposedH);
      nextH = proposedH;
    }

    if (smartSnapEnabled.value && !e.altKey) {
      const others = board.nodes
        .filter((o) => o.id !== n.id)
        .map((o) => ({ id: o.id, x: o.x, y: o.y, w: o.w, h: o.h }));
      const snapped = computeResizeSnap(
        { x: nextX, y: nextY, w: nextW, h: nextH },
        interaction.resizeHandle,
        others,
        minW,
        minH,
        board.viewport.zoom
      );
      nextX = snapped.x;
      nextY = snapped.y;
      nextW = snapped.w;
      nextH = snapped.h;
      activeSnapGuides.value = snapped.guides;
    } else {
      activeSnapGuides.value = [];
    }

    const rx = Math.round(nextX);
    const ry = Math.round(nextY);
    const rw = Math.round(nextW);
    const rh = Math.round(nextH);
    if (rx !== n.x || ry !== n.y || rw !== n.w || rh !== n.h) {
      n.x = rx;
      n.y = ry;
      n.w = rw;
      n.h = rh;
      interaction.dragMoved = true;
    }
    if (n.type === 'section') {
      capturePreviewNodeIds.value = new Set(findNodesFullyContainedByRect(board.nodes, n, n.id));
    }
    if (interaction.dragMoved) {
      scheduleLiveDragEmit();
    }
    return;
  }

  if (interaction.mode === 'create-drag' && interaction.draftNodeId) {
    const n = nodeById(interaction.draftNodeId);
    if (!n) return;
    const dx = world.x - interaction.startWorldX;
    const dy = world.y - interaction.startWorldY;
    if (Math.abs(dx) > 10 || Math.abs(dy) > 10) {
      interaction.dragMoved = true;
      n.x = Math.round(Math.min(interaction.startWorldX, world.x));
      n.y = Math.round(Math.min(interaction.startWorldY, world.y));
      n.w = Math.max(n.type === 'section' ? 160 : 80, Math.round(Math.abs(dx)));
      n.h = Math.max(n.type === 'section' ? 100 : 56, Math.round(Math.abs(dy)));
      if (n.type === 'section') {
        capturePreviewNodeIds.value = new Set(findNodesFullyContainedByRect(board.nodes, n, n.id));
      }
    }
    return;
  }

  if (interaction.mode === 'marquee') {
    const x = Math.min(interaction.startWorldX, world.x);
    const y = Math.min(interaction.startWorldY, world.y);
    const w = Math.abs(world.x - interaction.startWorldX);
    const h = Math.abs(world.y - interaction.startWorldY);
    interaction.marquee = { x, y, w, h };

    const hitNodes = new Set<string>(interaction.marqueeBase?.nodes ?? []);
    for (const n of board.nodes) {
      if (n.type === 'section') {
        // Only marquee-select a section when the marquee fully contains it so dragging inside a section selects child nodes cleanly
        const contained = n.x >= x && n.x + n.w <= x + w && n.y >= y && n.y + n.h <= y + h;
        if (contained) hitNodes.add(n.id);
      } else {
        const intersects = n.x < x + w && n.x + n.w > x && n.y < y + h && n.y + n.h > y;
        if (intersects) hitNodes.add(n.id);
      }
    }
    selectedNodeIds.value = hitNodes;

    const hitStrokes = new Set<string>(interaction.marqueeBase?.strokes ?? []);
    for (const s of board.strokes) {
      if (s.points.some(([px, py]) => px >= x && px <= x + w && py >= y && py <= y + h)) {
        hitStrokes.add(s.id);
      }
    }
    selectedStrokeIds.value = hitStrokes;

    const hitConnectors = new Set<string>(interaction.marqueeBase?.connectors ?? []);
    for (const item of renderedConnectors.value) {
      if (
        (item.midX >= x && item.midX <= x + w && item.midY >= y && item.midY <= y + h) ||
        (hitNodes.has(item.conn.fromId) && hitNodes.has(item.conn.toId))
      ) {
        hitConnectors.add(item.conn.id);
      }
    }
    selectedConnectorIds.value = hitConnectors;
    return;
  }

  if (interaction.mode === 'draw' && interaction.activeStroke) {
    const pts = interaction.activeStroke.points;
    const prev = pts[pts.length - 1];
    if (!prev || Math.hypot(world.x - prev[0], world.y - prev[1]) >= 2.5 / board.viewport.zoom) {
      pts.push([world.x, world.y]);
    }
  }
}

function onStagePointerUp(e: PointerEvent) {
  activePointers.delete(e.pointerId);
  if (activePointers.size < 2 && pinchState) {
    pinchState = null;
    flushSavedViewport();
  }
  clearTouchLongPress();
  if (interaction.mode === 'none') return;
  try {
    stageRef.value?.releasePointerCapture?.(e.pointerId);
  } catch {
    // ignore
  }

  if (interaction.mode === 'pan') {
    flushSavedViewport();
  } else if (interaction.mode === 'drag-nodes') {
    if (interaction.dragMoved) {
      if (interaction.detachSectionMove) {
        const nonSections: string[] = [];
        for (const id of selectedNodeIds.value) {
          const moved = nodeById(id);
          if (moved?.type === 'section') {
            reparentForSectionBounds(board.nodes, moved.id);
          } else if (moved) {
            nonSections.push(moved.id);
          }
        }
        if (nonSections.length > 0) {
          reparentAfterDrag(board.nodes, nonSections);
        }
      } else {
        reparentAfterDrag(board.nodes, selectedNodeIds.value);
      }
      emitBoardState();
    } else if (interaction.pendingSingleSelectId) {
      selectSingleNode(interaction.pendingSingleSelectId);
    } else if (interaction.clickedStickyId) {
      const stickyId = interaction.clickedStickyId;
      selectSingleNode(stickyId);
      focusNodeEditor(stickyId, false);
    }
    interaction.detachSectionMove = false;
  } else if (interaction.mode === 'resize') {
    if (interaction.dragMoved) {
      if (interaction.resizeNodeId) {
        const resized = nodeById(interaction.resizeNodeId);
        if (resized?.type === 'section') {
          reparentForSectionBounds(board.nodes, resized.id);
        } else if (resized) {
          reparentAfterDrag(board.nodes, [resized.id]);
        }
      }
      emitBoardState();
    }
  } else if (interaction.mode === 'create-drag') {
    const draftId = interaction.draftNodeId;
    if (draftId) {
      const n = nodeById(draftId);
      if (n && !interaction.dragMoved) {
        // Click without dragging: center the default-sized shape/section on the click point
        n.x = Math.round(interaction.startWorldX - n.w / 2);
        n.y = Math.round(interaction.startWorldY - n.h / 2);
      }
      if (n?.type === 'section') {
        reparentForSectionBounds(board.nodes, n.id);
      } else if (n) {
        const enclosing = findEnclosingSection(board.nodes, n);
        if (enclosing) n.parentId = enclosing.id;
      }
      emitBoardState();
      activeTool.value = 'select';
      focusNodeEditor(draftId);
    }
  } else if (interaction.mode === 'draw' && interaction.activeStroke) {
    if (interaction.activeStroke.points.length < 2) {
      // Single click dot
      const [px, py] = interaction.activeStroke.points[0];
      interaction.activeStroke.points.push([px + 0.5, py + 0.5]);
    }
    emitBoardState();
  }

  clearTransientGuides();
  interaction.mode = 'none';
  interaction.pointerId = null;
  interaction.marquee = null;
  interaction.marqueeBase = null;
  interaction.activeStroke = null;
  interaction.resizeNodeId = null;
  interaction.resizeHandle = null;
  interaction.draftNodeId = null;
  interaction.dragOrigins = {};
  interaction.clickedStickyId = null;
  interaction.pendingSingleSelectId = null;
  flushPendingExternalBoard();
}

// ---- Wheel Pan & Pinch/Ctrl+Wheel Zoom ----
function onWheel(e: WheelEvent) {
  const isZoom = e.ctrlKey || e.metaKey;
  // Let scrollable children (long sticky notes, Mermaid source textareas, context menus) scroll normally
  if (!isZoom) {
    const target = e.target as HTMLElement | null;
    const scrollable = target?.closest(
      '.sticky-textarea, .mermaid-node-textarea, .canvas-table-editor-scroll, .canvas-table-raw, .apiflow-builder, .apiflow-json-ta, .sticky-text, .board-context-menu'
    ) as HTMLElement | null;
    if (scrollable && scrollable.scrollHeight > scrollable.clientHeight + 2) {
      const canScrollDown =
        e.deltaY > 0 && scrollable.scrollTop + scrollable.clientHeight < scrollable.scrollHeight - 1;
      const canScrollUp = e.deltaY < 0 && scrollable.scrollTop > 1;
      if (canScrollDown || canScrollUp) {
        return;
      }
    }
  }

  // In embedded notepad mode, let plain wheel scroll the parent document;
  // Ctrl/Cmd + wheel (and trackpad pinch) still zooms the canvas.
  if (props.embedded && !isZoom) {
    return;
  }
  e.preventDefault();
  if (contextMenu.open) closeContextMenu();

  // Normalize line/page wheel modes (Firefox / Linux mice)
  const scale = e.deltaMode === 1 ? 24 : e.deltaMode === 2 ? (stageRef.value?.clientHeight || 600) : 1;
  const dx = e.deltaX * scale;
  const dy = e.deltaY * scale;

  if (isZoom) {
    const rect = stageRef.value?.getBoundingClientRect();
    if (!rect) return;
    const mouseX = e.clientX - rect.left;
    const mouseY = e.clientY - rect.top;
    const clampedDy = Math.max(-140, Math.min(140, dy));
    const factor = Math.exp(-clampedDy * 0.0045);
    const nextZoom = Math.max(0.2, Math.min(3, board.viewport.zoom * factor));
    const ratio = nextZoom / board.viewport.zoom;
    board.viewport.x = mouseX - (mouseX - board.viewport.x) * ratio;
    board.viewport.y = mouseY - (mouseY - board.viewport.y) * ratio;
    board.viewport.zoom = nextZoom;
  } else if (e.shiftKey && dx === 0) {
    board.viewport.x -= dy;
  } else {
    board.viewport.x -= dx;
    board.viewport.y -= dy;
  }
  markViewportChanged();
}

// ---- Safari / WKWebView trackpad pinch ----
// WebKit on macOS reports a trackpad pinch as non-standard `gesture*` events carrying a cumulative
// `scale`, not as Ctrl+wheel like Chromium, so the macOS desktop app needs these to zoom at all.
interface WebKitGestureEvent extends UIEvent {
  scale: number;
  clientX: number;
  clientY: number;
}
let gestureLastScale: number | null = null;

function onGestureStart(e: Event) {
  e.preventDefault();
  gestureLastScale = (e as WebKitGestureEvent).scale || 1;
  if (contextMenu.open) closeContextMenu();
}

function onGestureChange(e: Event) {
  e.preventDefault();
  const ge = e as WebKitGestureEvent;
  const rect = stageRef.value?.getBoundingClientRect();
  if (!rect || gestureLastScale === null || !ge.scale) return;
  const factor = ge.scale / gestureLastScale;
  gestureLastScale = ge.scale;
  const nextZoom = Math.max(0.2, Math.min(3, board.viewport.zoom * factor));
  if (nextZoom === board.viewport.zoom) return;
  const anchorX = ge.clientX - rect.left;
  const anchorY = ge.clientY - rect.top;
  const ratio = nextZoom / board.viewport.zoom;
  board.viewport.x = anchorX - (anchorX - board.viewport.x) * ratio;
  board.viewport.y = anchorY - (anchorY - board.viewport.y) * ratio;
  board.viewport.zoom = nextZoom;
  markViewportChanged();
}

function onGestureEnd(e: Event) {
  e.preventDefault();
  gestureLastScale = null;
}

function zoomBy(factor: number) {
  closeContextMenu();
  const rect = stageRef.value?.getBoundingClientRect();
  const cx = rect ? rect.width / 2 : 400;
  const cy = rect ? rect.height / 2 : 300;
  const nextZoom = Math.max(0.2, Math.min(3, board.viewport.zoom * factor));
  const ratio = nextZoom / board.viewport.zoom;
  board.viewport.x = cx - (cx - board.viewport.x) * ratio;
  board.viewport.y = cy - (cy - board.viewport.y) * ratio;
  board.viewport.zoom = nextZoom;
  markViewportChanged({ immediate: true });
}

function resetZoom() {
  closeContextMenu();
  const rect = stageRef.value?.getBoundingClientRect();
  if (!rect) {
    board.viewport.zoom = 1;
    markViewportChanged({ immediate: true });
    return;
  }
  const cx = rect.width / 2;
  const cy = rect.height / 2;
  const ratio = 1 / board.viewport.zoom;
  board.viewport.x = cx - (cx - board.viewport.x) * ratio;
  board.viewport.y = cy - (cy - board.viewport.y) * ratio;
  board.viewport.zoom = 1;
  markViewportChanged({ immediate: true });
}

function fitToView(opts?: { userInitiated?: boolean } | Event): boolean {
  closeContextMenu();
  const userInitiated =
    opts && typeof opts === 'object' && 'userInitiated' in opts
      ? opts.userInitiated !== false
      : true;
  const rect = stageRef.value?.getBoundingClientRect();
  if (!rect || rect.width < 40 || rect.height < 40) return false;
  if (board.nodes.length === 0 && board.strokes.length === 0) {
    board.viewport.x = 0;
    board.viewport.y = 0;
    board.viewport.zoom = 1;
    markViewportChanged({ immediate: true, userInitiated });
    return true;
  }

  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;

  for (const n of board.nodes) {
    minX = Math.min(minX, n.x);
    minY = Math.min(minY, n.y);
    maxX = Math.max(maxX, n.x + n.w);
    maxY = Math.max(maxY, n.y + n.h);
  }
  for (const s of board.strokes) {
    for (const [px, py] of s.points) {
      minX = Math.min(minX, px);
      minY = Math.min(minY, py);
      maxX = Math.max(maxX, px);
      maxY = Math.max(maxY, py);
    }
  }

  const pad = 80;
  const bw = Math.max(120, maxX - minX);
  const bh = Math.max(120, maxY - minY);
  const scaleX = (rect.width - pad * 2) / bw;
  const scaleY = (rect.height - pad * 2 - 56) / bh;
  const zoom = Math.max(0.25, Math.min(1.5, Math.min(scaleX, scaleY)));
  const contentCx = (minX + maxX) / 2;
  const contentCy = (minY + maxY) / 2;

  board.viewport.zoom = zoom;
  board.viewport.x = rect.width / 2 - contentCx * zoom;
  board.viewport.y = (rect.height - 40) / 2 - contentCy * zoom;
  markViewportChanged({ immediate: true, userInitiated });
  return true;
}

// ---- Actions: Color, Duplicate, Delete ----
function applyColor(color: BoardColor) {
  activeColor.value = color;
  let changed = false;
  if (selectedNodeIds.value.size > 0) {
    for (const id of selectedNodeIds.value) {
      const n = nodeById(id);
      if (n && n.color !== color) {
        n.color = color;
        changed = true;
      }
    }
  }
  if (selectedStrokeIds.value.size > 0) {
    for (const s of board.strokes) {
      if (selectedStrokeIds.value.has(s.id) && s.color !== color) {
        s.color = color;
        changed = true;
      }
    }
  }
  if (selectedConnectorIds.value.size > 0) {
    for (const c of board.connectors) {
      if (selectedConnectorIds.value.has(c.id) && c.color !== color) {
        c.color = color;
        changed = true;
      }
    }
  }
  if (changed) emitBoardState();
}

function duplicateSelected() {
  if (selectedNodeIds.value.size === 0) return;
  const sourceIds = collectSectionDescendants(board.nodes, selectedNodeIds.value);
  const idMap = new Map<string, string>();
  const newSelected = new Set<string>();
  const copies: Array<{ orig: BoardNode; copy: BoardNode }> = [];

  for (const id of sourceIds) {
    const orig = nodeById(id);
    if (!orig) continue;
    const copy: BoardNode = {
      ...orig,
      id: makeId(orig.type),
      x: orig.x + 28,
      y: orig.y + 28,
      parentId: undefined,
    };
    board.nodes.push(copy);
    idMap.set(orig.id, copy.id);
    copies.push({ orig, copy });
    if (selectedNodeIds.value.has(orig.id)) {
      newSelected.add(copy.id);
    }
  }

  for (const { orig, copy } of copies) {
    if (orig.parentId && idMap.has(orig.parentId)) {
      copy.parentId = idMap.get(orig.parentId);
    }
  }

  // Clone connectors whose endpoints were both duplicated
  const newConns: BoardConnector[] = [];
  for (const c of board.connectors) {
    const nf = idMap.get(c.fromId);
    const nt = idMap.get(c.toId);
    if (nf && nt) {
      newConns.push({
        ...c,
        id: makeId('conn'),
        fromId: nf,
        toId: nt,
      });
    }
  }
  board.connectors.push(...newConns);
  selectedNodeIds.value = newSelected;
  selectedConnectorIds.value = new Set(newConns.map((c) => c.id));
  selectedStrokeIds.value = new Set();
  emitBoardState();
}

function deleteSelected() {
  if (totalSelectedCount.value === 0) return;
  const delNodes = selectedNodeIds.value;
  const delConns = selectedConnectorIds.value;
  const delStrokes = selectedStrokeIds.value;

  if (delNodes.size > 0) {
    detachChildrenOfDeletedSections(board.nodes, delNodes);
    board.nodes = board.nodes.filter((n) => !delNodes.has(n.id));
    board.connectors = board.connectors.filter(
      (c) => !delNodes.has(c.fromId) && !delNodes.has(c.toId) && !delConns.has(c.id)
    );
  } else if (delConns.size > 0) {
    board.connectors = board.connectors.filter((c) => !delConns.has(c.id));
  }

  if (delStrokes.size > 0) {
    board.strokes = board.strokes.filter((s) => !delStrokes.has(s.id));
  }

  clearSelection();
  editingNodeId.value = null;
  editingConnectorId.value = null;
  emitBoardState();
}

function selectAll() {
  selectedNodeIds.value = new Set(board.nodes.map((n) => n.id));
  selectedConnectorIds.value = new Set(board.connectors.map((c) => c.id));
  selectedStrokeIds.value = new Set(board.strokes.map((s) => s.id));
}

function copySelected(): boolean {
  if (totalSelectedCount.value === 0) return false;
  const payload = buildCanvasClipboardSelection(
    board,
    {
      nodeIds: selectedNodeIds.value,
      connectorIds: selectedConnectorIds.value,
      strokeIds: selectedStrokeIds.value,
    },
    props.viewportKey || ''
  );
  if (!payload) return false;
  writeCanvasClipboard(payload);
  sharedClipboard.value = payload;
  return true;
}

function cutSelected() {
  if (copySelected()) {
    deleteSelected();
  }
}

function pasteClipboard(targetWorld?: { x: number; y: number }) {
  const payload = readCanvasClipboard<BoardNode, BoardConnector, BoardStroke>();
  if (!payload) return;
  const pasteIndex = bumpCanvasClipboardPasteCount();
  syncSharedClipboard();

  let viewportCenterWorld: { x: number; y: number } | null = null;
  const rect = stageRef.value?.getBoundingClientRect();
  if (rect && rect.width > 0 && rect.height > 0) {
    viewportCenterWorld = clientToWorld(rect.left + rect.width / 2, rect.top + rect.height / 2);
  }

  const materialized = materializeClipboardPaste(payload, {
    targetWorld: targetWorld ?? null,
    viewportCenterWorld,
    targetBoardKey: props.viewportKey || '',
    pasteIndex,
    makeId,
  });

  if (
    materialized.nodes.length === 0 &&
    materialized.connectors.length === 0 &&
    materialized.strokes.length === 0
  ) {
    return;
  }

  board.nodes.push(...materialized.nodes);
  board.connectors.push(...materialized.connectors);
  board.strokes.push(...materialized.strokes);
  selectedNodeIds.value = new Set(materialized.nodes.map((n) => n.id));
  selectedConnectorIds.value = new Set(materialized.connectors.map((c) => c.id));
  selectedStrokeIds.value = new Set(materialized.strokes.map((s) => s.id));
  emitBoardState();
}

function bringSelectedToFront() {
  if (selectedNodeIds.value.size === 0) return;
  const sel = selectedNodeIds.value;
  const rest: BoardNode[] = [];
  const picked: BoardNode[] = [];
  for (const n of board.nodes) {
    if (sel.has(n.id)) picked.push(n);
    else rest.push(n);
  }
  const next = [...rest, ...picked];
  const changed = next.some((n, idx) => n.id !== board.nodes[idx]?.id);
  if (!changed) return;
  board.nodes = next;
  emitBoardState();
}

function sendSelectedToBack() {
  if (selectedNodeIds.value.size === 0) return;
  const sel = selectedNodeIds.value;
  const rest: BoardNode[] = [];
  const picked: BoardNode[] = [];
  for (const n of board.nodes) {
    if (sel.has(n.id)) picked.push(n);
    else rest.push(n);
  }
  const next = [...picked, ...rest];
  const changed = next.some((n, idx) => n.id !== board.nodes[idx]?.id);
  if (!changed) return;
  board.nodes = next;
  emitBoardState();
}

function reverseSelectedConnectors() {
  if (selectedConnectorIds.value.size === 0) return;
  let changed = false;
  for (const c of board.connectors) {
    if (selectedConnectorIds.value.has(c.id)) {
      const prevFromId = c.fromId;
      const prevFromAnchor = c.fromAnchor;
      const prevFromPoint = c.fromPoint;
      c.fromId = c.toId;
      c.toId = prevFromId;
      c.fromAnchor = c.toAnchor;
      c.toAnchor = prevFromAnchor;
      c.fromPoint = c.toPoint;
      c.toPoint = prevFromPoint;
      changed = true;
    }
  }
  if (changed) emitBoardState();
}

function startConnectorFromNode(nodeId: string, worldX: number, worldY: number) {
  activeTool.value = 'connector';
  pendingConnectorFromId.value = nodeId;
  cursorWorld.x = worldX;
  cursorWorld.y = worldY;
}

// ---- Context Menu Event Handlers ----
function onStageContextMenu(e: MouseEvent) {
  if (isTypingElement(e.target)) {
    closeContextMenu();
    return;
  }
  const targetEl = e.target as HTMLElement | null;
  if (targetEl?.closest('.board-context-menu')) {
    e.preventDefault();
    return;
  }
  if (targetEl?.closest('.board-dock, .board-subbar, .board-selection-bar, .board-zoom-pill')) {
    e.preventDefault();
    closeContextMenu();
    return;
  }
  e.preventDefault();
  finishInlineNodeEdit();
  openContextMenuAt(e, 'canvas');
}

function onNodeContextMenu(node: BoardNode, e: MouseEvent) {
  if (isTypingElement(e.target)) {
    e.stopPropagation();
    closeContextMenu();
    return;
  }
  e.preventDefault();
  e.stopPropagation();

  if (
    (editingNodeId.value && editingNodeId.value !== node.id) ||
    editingConnectorId.value
  ) {
    finishInlineNodeEdit();
  }

  if (!selectedNodeIds.value.has(node.id)) {
    selectSingleNode(node.id);
  }
  openContextMenuAt(e, 'node', { nodeId: node.id });
}

function onConnectorContextMenu(conn: BoardConnector, e: MouseEvent) {
  if (isTypingElement(e.target)) {
    e.stopPropagation();
    closeContextMenu();
    return;
  }
  e.preventDefault();
  e.stopPropagation();

  if (
    editingNodeId.value ||
    (editingConnectorId.value && editingConnectorId.value !== conn.id)
  ) {
    finishInlineNodeEdit();
  }

  if (!selectedConnectorIds.value.has(conn.id)) {
    selectedNodeIds.value = new Set();
    selectedStrokeIds.value = new Set();
    selectedConnectorIds.value = new Set([conn.id]);
  }
  openContextMenuAt(e, 'connector', { connectorId: conn.id });
}

function runCtxAction(fn: () => void) {
  closeContextMenu();
  fn();
}

function onCtxEditNode() {
  const id = contextMenu.nodeId;
  closeContextMenu();
  if (id) focusNodeEditor(id, false);
}

function onCtxEditConnector() {
  const id = contextMenu.connectorId;
  closeContextMenu();
  if (id) focusConnectorEditor(id);
}

function onCtxStartConnector() {
  const id = contextMenu.nodeId;
  const wx = contextMenu.worldX;
  const wy = contextMenu.worldY;
  closeContextMenu();
  if (id) startConnectorFromNode(id, wx, wy);
}

function onCtxAddNode(type: BoardNode['type'], shapeOverride?: ShapeVariant) {
  const wx = contextMenu.worldX;
  const wy = contextMenu.worldY;
  closeContextMenu();
  if (shapeOverride) {
    activeShapeVariant.value = shapeOverride;
  }
  createNodeAt(type, wx, wy, type !== 'mermaid' && type !== 'api_flow', shapeOverride);
  activeTool.value = 'select';
}

function onCtxPasteHere() {
  const wx = contextMenu.worldX;
  const wy = contextMenu.worldY;
  closeContextMenu();
  pasteClipboard({ x: wx, y: wy });
}

// ---- SVG Geometry: Smooth Cubic-Bezier Connectors & Smooth Freehand Strokes ----
interface AnchorPoint {
  x: number;
  y: number;
  side: 'top' | 'right' | 'bottom' | 'left';
}

function bestAnchorPair(a: BoardNode, b: BoardNode): { from: AnchorPoint; to: AnchorPoint } {
  const acx = a.x + a.w / 2;
  const acy = a.y + a.h / 2;
  const bcx = b.x + b.w / 2;
  const bcy = b.y + b.h / 2;
  const dx = bcx - acx;
  const dy = bcy - acy;

  if (Math.abs(dx) >= Math.abs(dy)) {
    return dx >= 0
      ? {
          from: { x: a.x + a.w, y: acy, side: 'right' },
          to: { x: b.x, y: bcy, side: 'left' },
        }
      : {
          from: { x: a.x, y: acy, side: 'left' },
          to: { x: b.x + b.w, y: bcy, side: 'right' },
        };
  }
  return dy >= 0
    ? {
        from: { x: acx, y: a.y + a.h, side: 'bottom' },
        to: { x: bcx, y: b.y, side: 'top' },
      }
    : {
        from: { x: acx, y: a.y, side: 'top' },
        to: { x: bcx, y: b.y + b.h, side: 'bottom' },
      };
}

function bezierForAnchors(from: AnchorPoint, to: AnchorPoint): {
  d: string;
  midX: number;
  midY: number;
  p0: { x: number; y: number };
  c1: { x: number; y: number };
  c2: { x: number; y: number };
  p3: { x: number; y: number };
} {
  const dist = Math.hypot(to.x - from.x, to.y - from.y);
  const offset = Math.max(44, Math.min(180, dist * 0.42));

  const cp = (p: AnchorPoint) => {
    switch (p.side) {
      case 'right':
        return { x: p.x + offset, y: p.y };
      case 'left':
        return { x: p.x - offset, y: p.y };
      case 'bottom':
        return { x: p.x, y: p.y + offset };
      case 'top':
        return { x: p.x, y: p.y - offset };
    }
  };
  const c1 = cp(from);
  const c2 = cp(to);
  // Cubic bezier midpoint at t = 0.5
  const midX = 0.125 * from.x + 0.375 * c1.x + 0.375 * c2.x + 0.125 * to.x;
  const midY = 0.125 * from.y + 0.375 * c1.y + 0.375 * c2.y + 0.125 * to.y;
  return {
    d: `M ${from.x} ${from.y} C ${c1.x} ${c1.y}, ${c2.x} ${c2.y}, ${to.x} ${to.y}`,
    midX,
    midY,
    p0: { x: from.x, y: from.y },
    c1,
    c2,
    p3: { x: to.x, y: to.y },
  };
}

const renderedConnectors = computed(() => {
  const list: Array<{
    conn: BoardConnector;
    d: string;
    midX: number;
    midY: number;
    p0: { x: number; y: number };
    c1: { x: number; y: number };
    c2: { x: number; y: number };
    p3: { x: number; y: number };
    fromSide: ConcreteAnchorSide | null;
    toSide: ConcreteAnchorSide | null;
    stroke: string;
  }> = [];
  for (const conn of board.connectors) {
    const geo = computeConnectorGeometry(conn, nodeById);
    if (!geo) continue;
    const stroke = conn.color ? COLOR_MAP[conn.color].stroke : '#7E8BA3';
    list.push({
      conn,
      d: geo.d,
      midX: geo.midX,
      midY: geo.midY,
      p0: geo.p0,
      c1: geo.c1,
      c2: geo.c2,
      p3: geo.p3,
      fromSide: geo.fromSide,
      toSide: geo.toSide,
      stroke,
    });
  }
  return list;
});

function distToSegment(px: number, py: number, ax: number, ay: number, bx: number, by: number): number {
  const dx = bx - ax;
  const dy = by - ay;
  const lenSq = dx * dx + dy * dy;
  if (lenSq <= 1e-6) return Math.hypot(px - ax, py - ay);
  const t = Math.max(0, Math.min(1, ((px - ax) * dx + (py - ay) * dy) / lenSq));
  return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
}

function hitTestConnectorAtWorld(wx: number, wy: number): BoardConnector | null {
  const threshold = Math.max(10, 14 / Math.max(0.25, board.viewport.zoom));
  let best: BoardConnector | null = null;
  let bestDist = threshold;

  for (const item of renderedConnectors.value) {
    const { p0, c1, c2, p3 } = item;
    let prevX = p0.x;
    let prevY = p0.y;
    const steps = 20;
    for (let i = 1; i <= steps; i++) {
      const t = i / steps;
      const mt = 1 - t;
      const x = mt * mt * mt * p0.x + 3 * mt * mt * t * c1.x + 3 * mt * t * t * c2.x + t * t * t * p3.x;
      const y = mt * mt * mt * p0.y + 3 * mt * mt * t * c1.y + 3 * mt * t * t * c2.y + t * t * t * p3.y;
      const d = distToSegment(wx, wy, prevX, prevY, x, y);
      if (d < bestDist) {
        bestDist = d;
        best = item.conn;
      }
      prevX = x;
      prevY = y;
    }
  }
  return best;
}

function hitTestStrokeAtWorld(wx: number, wy: number): BoardStroke | null {
  const baseThresh = Math.max(10, 14 / Math.max(0.25, board.viewport.zoom));
  let best: BoardStroke | null = null;
  let bestDist = Infinity;

  for (const s of board.strokes) {
    const thresh = baseThresh + s.width / 2;
    const pts = s.points;
    if (pts.length === 1) {
      const d = Math.hypot(wx - pts[0][0], wy - pts[0][1]);
      if (d <= thresh && d < bestDist) {
        bestDist = d;
        best = s;
      }
      continue;
    }
    for (let i = 1; i < pts.length; i++) {
      const d = distToSegment(wx, wy, pts[i - 1][0], pts[i - 1][1], pts[i][0], pts[i][1]);
      if (d <= thresh && d < bestDist) {
        bestDist = d;
        best = s;
      }
    }
  }
  return best;
}

/**
 * Dynamic bounding box for the SVG layer so Chromium/WebKit NEVER clips SVG hit-testing
 * to a 1x1px box when connectors or freehand strokes lie anywhere on the infinite canvas!
 */
const svgBounds = computed(() => {
  let minX = -1200;
  let minY = -1200;
  let maxX = 2400;
  let maxY = 1800;

  for (const n of board.nodes) {
    minX = Math.min(minX, n.x - 400);
    minY = Math.min(minY, n.y - 400);
    maxX = Math.max(maxX, n.x + n.w + 400);
    maxY = Math.max(maxY, n.y + n.h + 400);
  }
  for (const s of board.strokes) {
    for (const [px, py] of s.points) {
      minX = Math.min(minX, px - 200);
      minY = Math.min(minY, py - 200);
      maxX = Math.max(maxX, px + 200);
      maxY = Math.max(maxY, py + 200);
    }
  }
  for (const c of board.connectors) {
    if (c.fromPoint) {
      minX = Math.min(minX, c.fromPoint.x - 200);
      minY = Math.min(minY, c.fromPoint.y - 200);
      maxX = Math.max(maxX, c.fromPoint.x + 200);
      maxY = Math.max(maxY, c.fromPoint.y + 200);
    }
    if (c.toPoint) {
      minX = Math.min(minX, c.toPoint.x - 200);
      minY = Math.min(minY, c.toPoint.y - 200);
      maxX = Math.max(maxX, c.toPoint.x + 200);
      maxY = Math.max(maxY, c.toPoint.y + 200);
    }
  }
  const pad = 600;
  const x = Math.floor(minX - pad);
  const y = Math.floor(minY - pad);
  const w = Math.ceil(maxX - minX + pad * 2);
  const h = Math.ceil(maxY - minY + pad * 2);
  return { x, y, w, h };
});

const pendingConnectorPreview = computed(() => {
  const hasFromNode = Boolean(pendingConnectorFromId.value);
  const hasFreeStart = Boolean(
    connectorDrag.active && connectorDrag.kind === 'new' && connectorDrag.moved && connectorDrag.fromPoint
  );
  const showPreview =
    (activeTool.value === 'connector' && hasFromNode) ||
    (connectorDrag.active && connectorDrag.kind === 'new' && connectorDrag.moved && (hasFromNode || hasFreeStart));
  if (!showPreview) return null;
  const hit = hoveredHotspot.value;
  const geo = computeConnectorGeometry(
    {
      fromId: pendingConnectorFromId.value ?? '',
      fromAnchor: pendingConnectorFromAnchor.value ?? 'auto',
      fromPoint: !pendingConnectorFromId.value ? connectorDrag.fromPoint : null,
      toId: hit ? hit.nodeId : '',
      toAnchor: hit ? hit.side : 'auto',
      toPoint: hit ? null : { x: cursorWorld.x, y: cursorWorld.y },
    },
    nodeById
  );
  return geo?.d ?? null;
});

function strokePathD(points: Array<[number, number]>): string {
  if (points.length === 0) return '';
  if (points.length === 1) return `M ${points[0][0]} ${points[0][1]} L ${points[0][0] + 0.5} ${points[0][1] + 0.5}`;
  let d = `M ${points[0][0]} ${points[0][1]}`;
  for (let i = 1; i < points.length - 1; i++) {
    const mx = (points[i][0] + points[i + 1][0]) / 2;
    const my = (points[i][1] + points[i + 1][1]) / 2;
    d += ` Q ${points[i][0]} ${points[i][1]}, ${mx} ${my}`;
  }
  const last = points[points.length - 1];
  d += ` L ${last[0]} ${last[1]}`;
  return d;
}

function tableMetaLabel(raw: string): string {
  const parsed = parseEditableTable(raw || DEFAULT_MARKDOWN_TABLE_TEMPLATE);
  return `${parsed.headers.length}×${parsed.rows.length + 1}`;
}

function apiFlowMetaLabel(raw: string): string {
  const d = parseApiFlowDiagram(raw || DEFAULT_API_FLOW_JSON);
  const title = d.title?.trim() || 'API Flow';
  return `${title} · ${d.services.length} svc · ${d.steps.length} steps`;
}

function onTableNodeCodeUpdate(node: BoardNode, nextCode: string) {
  node.text = nextCode;
  scheduleTextEmit();
}

// ---- Selection-to-Session SDD Spec Formatter ----
function labelForNode(n: BoardNode): string {
  if (n.type === 'mermaid') {
    const kind = detectMermaidDiagramKind(n.text);
    return `Mermaid (${kind})`;
  }
  if (n.type === 'table') {
    return `Table (${tableMetaLabel(n.text)})`;
  }
  if (n.type === 'api_flow') {
    return `API Flow (${apiFlowMetaLabel(n.text)})`;
  }
  const clean = n.text.replace(/\s+/g, ' ').trim();
  if (clean) return clean;
  if (n.type === 'sticky') return `Sticky (${n.color})`;
  if (n.type === 'shape') return `Shape (${n.shape ?? 'rect'})`;
  if (n.type === 'section') return 'Untitled Section';
  return 'Text';
}

function formatNodeLine(n: BoardNode): string {
  const body = n.text.trim() || '(empty)';
  const indented = body.replace(/\n/g, '\n  ');
  if (n.type === 'sticky') return `- [Sticky · ${n.color}] ${indented}`;
  if (n.type === 'shape') return `- [Shape · ${n.shape ?? 'rect'}] ${indented}`;
  if (n.type === 'mermaid') {
    return `- [Mermaid · ${detectMermaidDiagramKind(n.text)}]\n  \`\`\`mermaid\n  ${indented}\n  \`\`\``;
  }
  if (n.type === 'table') {
    return `- [Table · ${tableMetaLabel(n.text)}]\n  ${indented}`;
  }
  if (n.type === 'api_flow') {
    const d = parseApiFlowDiagram(n.text);
    const lines = d.steps.map(
      (s, i) => `  ${i + 1}. ${s.from} -> ${s.to}: ${s.method ? `[${s.method}] ` : ''}${s.label}`
    );
    return `- [API Flow · ${d.title || 'API Flow'}]\n${lines.join('\n')}`;
  }
  if (n.type === 'text') return `- ${indented}`;
  return `- [Section] ${indented}`;
}

function buildSelectionSpecExcerpt(): string {
  // When a section is selected, automatically include all recursively nested children & sub-sections
  const includedNodeIds = collectSectionDescendants(board.nodes, selectedNodeIds.value);

  // Also include endpoints of explicitly selected connectors
  for (const cid of selectedConnectorIds.value) {
    const c = board.connectors.find((x) => x.id === cid);
    if (c) {
      includedNodeIds.add(c.fromId);
      includedNodeIds.add(c.toId);
    }
  }

  const includedNodes = board.nodes.filter((n) => includedNodeIds.has(n.id));
  const selectedSections = includedNodes
    .filter((n) => n.type === 'section')
    .sort((a, b) => a.y - b.y || a.x - b.x);
  const contentNodes = includedNodes
    .filter((n) => n.type !== 'section')
    .sort((a, b) => a.y - b.y || a.x - b.x);

  const lines: string[] = [];
  const placedNodeIds = new Set<string>();

  for (const sec of selectedSections) {
    lines.push(`## ${sec.text.trim() || 'Section'}`);
    const children = contentNodes.filter((n) => isNodeInsideSection(n, sec));
    if (children.length === 0) {
      lines.push('- (empty section)');
    } else {
      for (const child of children) {
        lines.push(formatNodeLine(child));
        placedNodeIds.add(child.id);
      }
    }
    lines.push('');
  }

  const remaining = contentNodes.filter((n) => !placedNodeIds.has(n.id));
  if (remaining.length > 0) {
    if (selectedSections.length > 0) {
      lines.push('## Canvas Items');
    }
    for (const n of remaining) {
      lines.push(formatNodeLine(n));
    }
    lines.push('');
  }

  // Connectors between any included nodes (or explicitly selected)
  const relevantConns = board.connectors.filter(
    (c) =>
      selectedConnectorIds.value.has(c.id) ||
      (includedNodeIds.has(c.fromId) && includedNodeIds.has(c.toId))
  );

  if (relevantConns.length > 0) {
    lines.push('### Flows / Connections');
    for (const c of relevantConns) {
      const from = nodeById(c.fromId);
      const to = nodeById(c.toId);
      if (!from || !to) continue;
      const lbl = c.label?.trim();
      const dir = normalizeConnectorDirection(c.direction);
      let arrow: string;
      if (dir === 'both') {
        arrow = lbl ? `<--(${lbl})-->` : '<-->';
      } else if (dir === 'backward') {
        arrow = lbl ? `<--(${lbl})--` : '<--';
      } else if (dir === 'none') {
        arrow = lbl ? `--(${lbl})--` : '---';
      } else {
        arrow = lbl ? `--(${lbl})-->` : '-->';
      }
      lines.push(`- "${labelForNode(from)}" ${arrow} "${labelForNode(to)}"`);
    }
    lines.push('');
  }

  if (lines.length === 0 && selectedStrokeIds.value.size > 0) {
    lines.push(
      `[Canvas Sketch] ${selectedStrokeIds.value.size} freehand marker stroke${selectedStrokeIds.value.size === 1 ? '' : 's'} selected.`
    );
  }

  return lines.join('\n').trim();
}

function handleDispatchSelection(
  preferredRuntime?: 'claude' | 'agy' | 'codex',
  mode: DispatchSelectionMode = 'modal'
) {
  const excerpt = buildSelectionSpecExcerpt();
  if (!excerpt) return;
  emit('dispatch-selection', { excerpt, preferredRuntime, mode });
}

// ---- Keyboard Shortcuts ----
function isTypingElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return (
    tag === 'INPUT' ||
    tag === 'TEXTAREA' ||
    tag === 'SELECT' ||
    target.isContentEditable ||
    target.getAttribute('role') === 'textbox'
  );
}

function isInteractiveControl(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  return Boolean(
    target.closest('button, a, select, [role="button"], [role="menuitem"], [role="switch"]')
  );
}

function hasExternalDialogOpen(): boolean {
  if (typeof document === 'undefined') return false;
  const dialogs = document.querySelectorAll('[role="dialog"], .ae-modal');
  for (const el of dialogs) {
    if (stageRef.value && el.contains(stageRef.value)) continue;
    return true;
  }
  return false;
}

function onKeyDown(e: KeyboardEvent) {
  if (e.defaultPrevented) return;
  if (!stageRef.value?.isConnected) return;
  if (props.embedded && !stageActive.value) return;
  if (hasExternalDialogOpen()) return;
  const typing = isTypingElement(e.target);

  if (e.key === 'Escape') {
    if (dockDrag.active) {
      cancelDockDrag();
      return;
    }
    if (connectorDrag.active) {
      cancelConnectorDrag();
      pendingConnectorFromId.value = null;
      pendingConnectorFromAnchor.value = null;
      return;
    }
    if (contextMenu.open) {
      closeContextMenu();
      return;
    }
    if (editingNodeId.value || editingConnectorId.value) {
      finishInlineNodeEdit();
      stageRef.value?.focus({ preventScroll: true });
      return;
    }
    if (pendingConnectorFromId.value) {
      pendingConnectorFromId.value = null;
      pendingConnectorFromAnchor.value = null;
      hoveredHotspot.value = null;
      return;
    }
    if (activeTool.value !== 'select') {
      activeTool.value = 'select';
      return;
    }
    clearSelection();
    return;
  }

  if (typing) return;

  const isMod = e.metaKey || e.ctrlKey;

  if (isMod && !e.altKey && e.key.toLowerCase() === 'z') {
    e.preventDefault();
    e.stopPropagation();
    if (e.shiftKey) triggerRedo();
    else triggerUndo();
    return;
  }

  if (isMod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'y') {
    e.preventDefault();
    e.stopPropagation();
    triggerRedo();
    return;
  }

  if (isMod && e.key === 'Enter' && totalSelectedCount.value > 0) {
    e.preventDefault();
    e.stopPropagation();
    closeContextMenu();
    handleDispatchSelection(undefined, 'modal');
    return;
  }

  if (isMod && e.key.toLowerCase() === 'd' && selectedNodeIds.value.size > 0) {
    e.preventDefault();
    closeContextMenu();
    duplicateSelected();
    return;
  }

  if (isMod && e.key.toLowerCase() === 'c' && totalSelectedCount.value > 0) {
    const domSel = typeof window !== 'undefined' ? window.getSelection()?.toString()?.trim() : '';
    if (!domSel) {
      e.preventDefault();
      copySelected();
      return;
    }
  }

  if (isMod && e.key.toLowerCase() === 'x' && totalSelectedCount.value > 0) {
    const domSel = typeof window !== 'undefined' ? window.getSelection()?.toString()?.trim() : '';
    if (!domSel) {
      e.preventDefault();
      closeContextMenu();
      cutSelected();
      return;
    }
  }

  if (isMod && e.key.toLowerCase() === 'v') {
    syncSharedClipboard();
    if (hasClipboard.value) {
      e.preventDefault();
      closeContextMenu();
      pasteClipboard();
      return;
    }
  }

  if (isMod && e.key.toLowerCase() === 'a') {
    e.preventDefault();
    closeContextMenu();
    selectAll();
    return;
  }

  if ((e.key === 'Backspace' || e.key === 'Delete') && totalSelectedCount.value > 0) {
    e.preventDefault();
    e.stopPropagation();
    closeContextMenu();
    deleteSelected();
    return;
  }

  // Enter or F2 edits a single selected node or connector cleanly
  if (
    !isMod &&
    !e.altKey &&
    !e.shiftKey &&
    (e.key === 'Enter' || e.key === 'F2') &&
    !isInteractiveControl(e.target) &&
    (selectedNodeIds.value.size === 1 || selectedConnectorIds.value.size === 1)
  ) {
    e.preventDefault();
    closeContextMenu();
    editSelectedItem();
    return;
  }

  if (e.code === 'Space') {
    if (isInteractiveControl(e.target)) return;
    if (e.ctrlKey && !e.metaKey && !e.altKey) {
      if (totalSelectedCount.value > 0) {
        e.preventDefault();
        e.stopPropagation();
        closeContextMenu();
        handleDispatchSelection(undefined, 'quick-send');
      }
      return;
    }
    if (!e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) {
      e.preventDefault();
      if (!spacePressed.value) {
        spacePressed.value = true;
      }
      return;
    }
  }

  if (isMod || e.altKey) return;

  const k = e.key.toLowerCase();
  if (k === 'v') activeTool.value = 'select';
  else if (k === 'h') activeTool.value = 'hand';
  else if (k === 's') activeTool.value = 'sticky';
  else if (k === 'r') activeTool.value = 'shape';
  else if (k === 't') activeTool.value = 'text';
  else if (k === 'c') {
    activeTool.value = 'connector';
    pendingConnectorFromId.value = null;
  } else if (k === 'p') activeTool.value = 'pen';
  else if (k === 'f') activeTool.value = 'section';
  else if (k === 'm') activeTool.value = 'mermaid';
  else if (k === 'b') activeTool.value = 'table';
  else if (k === 'a') activeTool.value = 'api_flow';
  else if (k === '0') fitToView();
  else if (k === 'g') settings.toggleCanvasGrid();
  else if (k === ']' && selectedNodeIds.value.size > 0) bringSelectedToFront();
  else if (k === '[' && selectedNodeIds.value.size > 0) sendSelectedToBack();
}

function onKeyUp(e: KeyboardEvent) {
  if (e.code === 'Space') {
    spacePressed.value = false;
  }
}

function onWindowPointerDown(e: PointerEvent) {
  const target = e.target as Node | null;
  if (props.embedded && stageActive.value && (!target || !stageRef.value?.contains(target))) {
    stageActive.value = false;
    spacePressed.value = false;
  }
  if (!contextMenu.open) return;
  if (target && contextMenuRef.value?.contains(target)) return;
  closeContextMenu();
}

function onWindowPointerUp(e: PointerEvent) {
  if (activePointers.has(e.pointerId)) {
    activePointers.delete(e.pointerId);
    if (activePointers.size < 2) pinchState = null;
  }
}

function onWindowFocusIn(e: FocusEvent) {
  const target = e.target as Node | null;
  if (props.embedded && stageActive.value && (!target || !stageRef.value?.contains(target))) {
    stageActive.value = false;
    spacePressed.value = false;
  }
}

function onWindowBlur() {
  cancelDockDrag();
  cancelConnectorDrag();
  externalDrop.active = false;
  externalDrop.depth = 0;
  stageActive.value = false;
  spacePressed.value = false;
  interaction.detachSectionMove = false;
  activePointers.clear();
  pinchState = null;
  clearTouchLongPress();
  interaction.mode = 'none';
  interaction.pointerId = null;
  interaction.marquee = null;
  interaction.marqueeBase = null;
  interaction.activeStroke = null;
  interaction.draftNodeId = null;
  interaction.pendingSingleSelectId = null;
  interaction.clickedStickyId = null;
  closeContextMenu();
}

function onWindowResize() {
  if (contextMenu.open) closeContextMenu();
}

onMounted(() => {
  window.addEventListener('keydown', onKeyDown);
  window.addEventListener('keyup', onKeyUp);
  window.addEventListener('pointerdown', onWindowPointerDown, true);
  window.addEventListener('pointerup', onWindowPointerUp, true);
  window.addEventListener('pointercancel', onWindowPointerUp, true);
  window.addEventListener('focusin', onWindowFocusIn, true);
  window.addEventListener('blur', onWindowBlur);
  window.addEventListener('resize', onWindowResize);
  window.addEventListener('beforeunload', flushSavedViewport);
  window.addEventListener('pagehide', flushSavedViewport);
  window.addEventListener(CANVAS_CLIPBOARD_CHANGED_EVENT, syncSharedClipboard);
  window.addEventListener('storage', onClipboardStorageEvent);
  stageRef.value?.addEventListener('gesturestart', onGestureStart, { passive: false });
  stageRef.value?.addEventListener('gesturechange', onGestureChange, { passive: false });
  stageRef.value?.addEventListener('gestureend', onGestureEnd, { passive: false });
  if (pendingInitialAutoFit) {
    scheduleInitialAutoFit();
  }
});

onUnmounted(() => {
  stageRef.value?.removeEventListener('gesturestart', onGestureStart);
  stageRef.value?.removeEventListener('gesturechange', onGestureChange);
  stageRef.value?.removeEventListener('gestureend', onGestureEnd);
  flushSavedViewport();
  cancelDockDrag();
  cancelConnectorDrag();
  clearTouchLongPress();
  if (liveDragEmitTimer) {
    clearTimeout(liveDragEmitTimer);
    liveDragEmitTimer = null;
  }
  if (presenceEmitTimer) {
    clearTimeout(presenceEmitTimer);
    presenceEmitTimer = null;
  }
  if (textEmitTimer) {
    clearTimeout(textEmitTimer);
    textEmitTimer = null;
    emitBoardState();
  }
  window.removeEventListener('keydown', onKeyDown);
  window.removeEventListener('keyup', onKeyUp);
  window.removeEventListener('pointerdown', onWindowPointerDown, true);
  window.removeEventListener('pointerup', onWindowPointerUp, true);
  window.removeEventListener('pointercancel', onWindowPointerUp, true);
  window.removeEventListener('focusin', onWindowFocusIn, true);
  window.removeEventListener('blur', onWindowBlur);
  window.removeEventListener('resize', onWindowResize);
  window.removeEventListener('beforeunload', flushSavedViewport);
  window.removeEventListener('pagehide', flushSavedViewport);
  window.removeEventListener(CANVAS_CLIPBOARD_CHANGED_EVENT, syncSharedClipboard);
  window.removeEventListener('storage', onClipboardStorageEvent);
});

const stageCursorClass = computed(() => {
  if (interaction.mode === 'pan') return 'cursor-grabbing';
  if (spacePressed.value || activeTool.value === 'hand') return 'cursor-grab';
  if (activeTool.value === 'pen' || activeTool.value === 'connector' || activeTool.value === 'shape' || activeTool.value === 'section') {
    return 'cursor-crosshair';
  }
  if (activeTool.value === 'text') return 'cursor-text';
  if (
    activeTool.value === 'sticky' ||
    activeTool.value === 'mermaid' ||
    activeTool.value === 'table' ||
    activeTool.value === 'api_flow'
  ) {
    return 'cursor-copy';
  }
  return 'cursor-default';
});

const exportingPdf = ref(false);
const exportingPng = ref(false);

async function handleExportPdf(): Promise<BoardPdfExportResult | null> {
  if (exportingPdf.value) return null;
  exportingPdf.value = true;
  try {
    const result = await exportBoardToPdf(board, {
      title: props.boardTitle,
      theme: settings.resolvedExportThemeMode,
      preset: settings.exportThemePreset,
      boardStageEl: stageRef.value,
    });
    if (result.saved && !result.cancelled) {
      emit('exported-pdf', result);
    }
    return result;
  } finally {
    exportingPdf.value = false;
  }
}

async function handleExportPng(): Promise<BoardPngExportResult | null> {
  if (exportingPng.value) return null;
  exportingPng.value = true;
  try {
    const result = await exportBoardToPng(board, {
      title: props.boardTitle,
      theme: settings.resolvedExportThemeMode,
      preset: settings.exportThemePreset,
      pixelRatio: 2,
      boardStageEl: stageRef.value,
    });
    if (result.saved && !result.cancelled) {
      emit('exported-png', result);
    }
    return result;
  } finally {
    exportingPng.value = false;
  }
}

async function handleExportSelectedPdf(): Promise<BoardPdfExportResult | null> {
  if (exportingPdf.value || totalSelectedCount.value === 0) return null;
  exportingPdf.value = true;
  try {
    const selection = {
      nodeIds: selectedNodeIds.value,
      connectorIds: selectedConnectorIds.value,
      strokeIds: selectedStrokeIds.value,
    };
    const selectedBoard = filterBoardToSelection(board, selection);
    const title = resolveSelectionExportTitle(props.boardTitle, board, selection);
    const result = await exportBoardToPdf(selectedBoard, {
      title,
      theme: settings.resolvedExportThemeMode,
      preset: settings.exportThemePreset,
      boardStageEl: stageRef.value,
    });
    if (result.saved && !result.cancelled) {
      emit('exported-pdf', result);
    }
    return result;
  } finally {
    exportingPdf.value = false;
  }
}

async function handleExportSelectedPng(): Promise<BoardPngExportResult | null> {
  if (exportingPng.value || totalSelectedCount.value === 0) return null;
  exportingPng.value = true;
  try {
    const selection = {
      nodeIds: selectedNodeIds.value,
      connectorIds: selectedConnectorIds.value,
      strokeIds: selectedStrokeIds.value,
    };
    const selectedBoard = filterBoardToSelection(board, selection);
    const title = resolveSelectionExportTitle(props.boardTitle, board, selection);
    const result = await exportBoardToPng(selectedBoard, {
      title,
      theme: settings.resolvedExportThemeMode,
      preset: settings.exportThemePreset,
      pixelRatio: 2,
      boardStageEl: stageRef.value,
    });
    if (result.saved && !result.cancelled) {
      emit('exported-png', result);
    }
    return result;
  } finally {
    exportingPng.value = false;
  }
}

watch(
  totalSelectedCount,
  (count) => {
    emit('selection-change', count);
  },
  { immediate: true }
);

defineExpose({
  exportToPdf: handleExportPdf,
  exportToPng: handleExportPng,
  exportSelectedToPdf: handleExportSelectedPdf,
  exportSelectedToPng: handleExportSelectedPng,
  selectionCount: totalSelectedCount,
});

const uid = Math.random().toString(36).slice(2, 7);
</script>

<template>
  <div
    ref="stageRef"
    tabindex="-1"
    class="board-stage"
    :class="[
      stageCursorClass,
      {
        'board-stage--embedded': embedded,
        'board-stage--active': embedded && stageActive,
      },
    ]"
    :style="gridStyle"
    @pointerdown.capture="onStageActivate($event)"
    @pointerdown="onStagePointerDown"
    @pointermove="onStagePointerMove"
    @pointerleave="onStagePointerLeave"
    @pointerup="onStagePointerUp"
    @pointercancel="onStagePointerUp"
    @dblclick="onStageDoubleClick"
    @contextmenu="onStageContextMenu"
    @wheel="onWheel"
    @dragenter="onStageDragEnter"
    @dragover="onStageDragOver"
    @dragleave="onStageDragLeave"
    @drop="onStageDrop"
  >
    <!-- Infinite World Layer -->
    <div class="board-world" :style="worldTransformStyle">
      <!-- Layer 1: Section Frames (sorted outermost-first so nested sections hit-test cleanly) -->
      <div
        v-for="sec in sectionNodes"
        :key="sec.id"
        class="board-node board-section"
        :data-node-id="sec.id"
        :data-parent-id="sec.parentId || ''"
        :class="{
          'board-node--selected': selectedNodeIds.has(sec.id),
          'board-node--connect-src': pendingConnectorFromId === sec.id,
          'board-node--capture-preview': capturePreviewNodeIds.has(sec.id),
          'board-section--drop-target': dropTargetSectionId === sec.id,
        }"
        :style="{
          left: `${sec.x}px`,
          top: `${sec.y}px`,
          width: `${sec.w}px`,
          height: `${sec.h}px`,
          background: COLOR_MAP[sec.color].sectionBg,
          borderColor:
            selectedNodeIds.has(sec.id) || dropTargetSectionId === sec.id
              ? 'var(--ae-accent-primary)'
              : COLOR_MAP[sec.color].sectionBorder,
        }"
        @pointerdown="onNodePointerDown(sec, $event)"
        @contextmenu="onNodeContextMenu(sec, $event)"
      >
        <div
          class="section-pill"
          :style="{
            background: COLOR_MAP[sec.color].dot,
          }"
          @dblclick.stop="onNodeDoubleClick(sec, $event)"
        >
          <input
            v-if="editingNodeId === sec.id"
            :data-edit-node="sec.id"
            v-model="sec.text"
            type="text"
            class="section-pill-input"
            @pointerdown.stop
            @input="scheduleTextEmit"
            @blur="finishInlineNodeEdit"
            @keydown.enter.prevent="finishInlineNodeEdit"
          />
          <template v-else>
            <span>{{ sec.text || 'Section' }}</span>
            <span
              v-if="selectedNodeIds.has(sec.id) && sectionChildCount(sec.id) > 0"
              class="section-pill-count mono"
            >
              {{ sectionChildCount(sec.id) }}
            </span>
          </template>
        </div>

        <!-- Connector Anchor Hotspots on Section Frame -->
        <template v-if="showHotspotsForNode(sec.id)">
          <span
            v-for="side in CONCRETE_ANCHOR_SIDES"
            :key="`hs-${sec.id}-${side}`"
            class="node-hotspot"
            :class="[
              `node-hotspot--${side}`,
              { 'node-hotspot--snap': isHotspotSnapped(sec.id, side) },
            ]"
            :data-hotspot-node="sec.id"
            :data-hotspot-side="side"
            :title="`Connect from ${side} edge`"
            @pointerdown="onHotspotPointerDown(sec, side, $event)"
            @dblclick.stop
          />
        </template>

        <!-- Edge & Corner Resize Handles when single selected -->
        <template
          v-if="
            selectedNodeIds.size === 1 &&
            selectedNodeIds.has(sec.id) &&
            activeTool === 'select' &&
            editingNodeId !== sec.id
          "
        >
          <span
            v-for="edge in (['n', 'e', 's', 'w'] as const)"
            :key="`edge-${edge}`"
            class="resize-edge"
            :class="`resize-edge--${edge}`"
            :data-resize-edge="edge"
            @pointerdown="onResizePointerDown(sec, edge, $event)"
            @dblclick.stop
          />
          <span
            v-for="h in (['nw', 'ne', 'sw', 'se'] as const)"
            :key="h"
            class="resize-handle"
            :class="`resize-handle--${h}`"
            @pointerdown="onResizePointerDown(sec, h, $event)"
            @dblclick.stop
          />
        </template>
      </div>

      <!-- Layer 2: SVG Connectors & Freehand Marker Strokes (real world-space bounds so SVG hit-testing never clips!) -->
      <svg
        class="board-svg-layer"
        :style="{
          left: `${svgBounds.x}px`,
          top: `${svgBounds.y}px`,
          width: `${svgBounds.w}px`,
          height: `${svgBounds.h}px`,
        }"
        :viewBox="`${svgBounds.x} ${svgBounds.y} ${svgBounds.w} ${svgBounds.h}`"
        aria-hidden="true"
      >
        <defs>
          <marker
            :id="`arrow-${uid}`"
            viewBox="0 0 10 10"
            refX="8.5"
            refY="5"
            markerWidth="7"
            markerHeight="7"
            orient="auto-start-reverse"
          >
            <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="currentColor" />
          </marker>
          <marker
            :id="`arrow-active-${uid}`"
            viewBox="0 0 10 10"
            refX="8.5"
            refY="5"
            markerWidth="7"
            markerHeight="7"
            orient="auto-start-reverse"
          >
            <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="var(--ae-accent-primary)" />
          </marker>
        </defs>

        <!-- Freehand Marker Strokes -->
        <g v-for="s in board.strokes" :key="s.id" class="stroke-group">
          <!-- Wide invisible hit target -->
          <path
            :d="strokePathD(s.points)"
            fill="none"
            stroke="transparent"
            :stroke-width="Math.max(20, s.width + 14)"
            stroke-linecap="round"
            stroke-linejoin="round"
            class="svg-hit"
            @pointerdown="onStrokePointerDown(s, $event)"
            @click.stop
            @dblclick.stop
          />
          <path
            v-if="selectedStrokeIds.has(s.id)"
            :d="strokePathD(s.points)"
            fill="none"
            stroke="var(--ae-accent-primary)"
            :stroke-width="s.width + 5"
            stroke-linecap="round"
            stroke-linejoin="round"
            opacity="0.35"
          />
          <path
            :d="strokePathD(s.points)"
            fill="none"
            :stroke="COLOR_MAP[s.color].stroke"
            :stroke-width="s.width"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </g>

        <!-- Smooth Cubic-Bezier Connectors -->
        <g
          v-for="item in renderedConnectors"
          :key="item.conn.id"
          class="connector-group"
          :data-connector-id="item.conn.id"
          :data-from-node="item.conn.fromId || ''"
          :data-to-node="item.conn.toId || ''"
          :data-direction="normalizeConnectorDirection(item.conn.direction)"
          :data-from-anchor="item.fromSide || 'free'"
          :data-to-anchor="item.toSide || 'free'"
          :style="{ color: selectedConnectorIds.has(item.conn.id) ? 'var(--ae-accent-primary)' : item.stroke }"
        >
          <path
            :d="item.d"
            fill="none"
            stroke="transparent"
            stroke-width="20"
            class="svg-hit"
            @pointerdown="onConnectorPointerDown(item.conn, $event)"
            @click.stop
            @dblclick.stop="focusConnectorEditor(item.conn.id)"
            @contextmenu="onConnectorContextMenu(item.conn, $event)"
          />
          <path
            :d="item.d"
            fill="none"
            class="connector-path"
            :stroke="selectedConnectorIds.has(item.conn.id) ? 'var(--ae-accent-primary)' : item.stroke"
            :stroke-width="selectedConnectorIds.has(item.conn.id) ? 2.8 : 2"
            stroke-linecap="round"
            :marker-start="connectorMarkerStart(item.conn.direction, selectedConnectorIds.has(item.conn.id))"
            :marker-end="connectorMarkerEnd(item.conn.direction, selectedConnectorIds.has(item.conn.id))"
          />
        </g>

        <!-- Live Connector Creation Preview -->
        <path
          v-if="pendingConnectorPreview"
          :d="pendingConnectorPreview"
          fill="none"
          stroke="var(--ae-accent-primary)"
          stroke-width="2"
          stroke-dasharray="6 5"
          stroke-linecap="round"
          :marker-start="connectorMarkerStart(activeConnectorDirection, true)"
          :marker-end="connectorMarkerEnd(activeConnectorDirection, true)"
        />
      </svg>

      <!-- Connector Labels (HTML overlay at Bezier midpoints for crisp editing) -->
      <div
        v-for="item in renderedConnectors"
        :key="`lbl-${item.conn.id}`"
        v-show="item.conn.label || editingConnectorId === item.conn.id || selectedConnectorIds.has(item.conn.id)"
        class="connector-label-pill"
        :class="{
          'connector-label-pill--selected': selectedConnectorIds.has(item.conn.id),
          'connector-label-pill--empty': !item.conn.label && editingConnectorId !== item.conn.id,
        }"
        :style="{ left: `${item.midX}px`, top: `${item.midY}px` }"
        @pointerdown.stop
        @click.stop="onConnectorClick(item.conn, $event)"
        @dblclick.stop="focusConnectorEditor(item.conn.id)"
        @contextmenu="onConnectorContextMenu(item.conn, $event)"
      >
        <input
          v-if="editingConnectorId === item.conn.id"
          :data-edit-conn="item.conn.id"
          v-model="item.conn.label"
          type="text"
          class="connector-label-input"
          placeholder="Label…"
          @click.stop
          @input="scheduleTextEmit"
          @blur="finishInlineNodeEdit"
          @keydown.enter.prevent="finishInlineNodeEdit"
        />
        <span v-else>{{ item.conn.label || '+ label' }}</span>
      </div>

      <!-- Layer 3: Stickies, Shapes & Text Nodes -->
      <div
        v-for="node in regularNodes"
        :key="node.id"
        class="board-node"
        :data-node-id="node.id"
        :data-parent-id="node.parentId || ''"
        :class="[
          `board-node--${node.type}`,
          node.shape ? `board-shape--${node.shape}` : '',
          {
            'board-node--selected': selectedNodeIds.has(node.id),
            'board-node--connect-src': pendingConnectorFromId === node.id,
            'board-node--connect-target':
              activeTool === 'connector' && pendingConnectorFromId && pendingConnectorFromId !== node.id,
            'board-node--capture-preview': capturePreviewNodeIds.has(node.id),
          },
        ]"
        :style="{
          left: `${node.x}px`,
          top: `${node.y}px`,
          width: `${node.w}px`,
          height: `${node.h}px`,
        }"
        @pointerdown="onNodePointerDown(node, $event)"
        @dblclick.stop="onNodeDoubleClick(node, $event)"
        @contextmenu="onNodeContextMenu(node, $event)"
      >
        <!-- Sticky Note -->
        <div
          v-if="node.type === 'sticky'"
          class="sticky-card"
          :style="{
            background: COLOR_MAP[node.color].stickyBg,
            borderColor: COLOR_MAP[node.color].stickyBorder,
            color: COLOR_MAP[node.color].stickyText,
          }"
        >
          <div class="sticky-card__bar" :style="{ background: COLOR_MAP[node.color].stickyBorder }" />
          <textarea
            v-if="editingNodeId === node.id"
            :data-edit-node="node.id"
            v-model="node.text"
            class="node-textarea sticky-textarea"
            placeholder="Write a note…"
            @pointerdown.stop
            @input="scheduleTextEmit"
            @keydown.meta.enter.prevent="finishInlineNodeEdit"
            @keydown.ctrl.enter.prevent="finishInlineNodeEdit"
            @blur="finishInlineNodeEdit"
          />
          <div v-else class="sticky-text" :class="{ 'node-placeholder': !node.text.trim() }">
            {{ node.text || 'Double-click to type…' }}
          </div>
        </div>

        <!-- Shape Node (rect, pill, diamond, circle, database, document, hexagon, parallelogram, cloud, callout) -->
        <div
          v-else-if="node.type === 'shape'"
          class="shape-shell"
          :data-shape="normalizeShapeVariant(node.shape)"
        >
          <svg class="shape-svg" :viewBox="`0 0 ${node.w} ${node.h}`" preserveAspectRatio="none" aria-hidden="true">
            <template v-if="buildComplexShapePaths(normalizeShapeVariant(node.shape), node.w, node.h)">
              <path
                :d="buildComplexShapePaths(normalizeShapeVariant(node.shape), node.w, node.h)!.body"
                :fill="COLOR_MAP[node.color].shapeBg"
                :stroke="COLOR_MAP[node.color].shapeBorder"
                stroke-width="2"
                stroke-linejoin="round"
              />
              <path
                v-if="buildComplexShapePaths(normalizeShapeVariant(node.shape), node.w, node.h)!.detail"
                :d="buildComplexShapePaths(normalizeShapeVariant(node.shape), node.w, node.h)!.detail"
                fill="none"
                :stroke="COLOR_MAP[node.color].shapeBorder"
                stroke-width="1.8"
                stroke-linecap="round"
              />
            </template>
            <polygon
              v-else-if="node.shape === 'diamond'"
              :points="`${node.w / 2},2 ${node.w - 2},${node.h / 2} ${node.w / 2},${node.h - 2} 2,${node.h / 2}`"
              :fill="COLOR_MAP[node.color].shapeBg"
              :stroke="COLOR_MAP[node.color].shapeBorder"
              stroke-width="2"
              stroke-linejoin="round"
            />
            <ellipse
              v-else-if="node.shape === 'circle'"
              :cx="node.w / 2"
              :cy="node.h / 2"
              :rx="Math.max(2, node.w / 2 - 2)"
              :ry="Math.max(2, node.h / 2 - 2)"
              :fill="COLOR_MAP[node.color].shapeBg"
              :stroke="COLOR_MAP[node.color].shapeBorder"
              stroke-width="2"
            />
            <rect
              v-else
              x="2"
              y="2"
              :width="Math.max(4, node.w - 4)"
              :height="Math.max(4, node.h - 4)"
              :rx="node.shape === 'pill' ? Math.min(node.w, node.h) / 2 : 12"
              :fill="COLOR_MAP[node.color].shapeBg"
              :stroke="COLOR_MAP[node.color].shapeBorder"
              stroke-width="2"
            />
          </svg>
          <div class="shape-content" :class="`shape-content--${normalizeShapeVariant(node.shape)}`">
            <textarea
              v-if="editingNodeId === node.id"
              :data-edit-node="node.id"
              v-model="node.text"
              class="node-textarea shape-textarea"
              placeholder="Label…"
              @pointerdown.stop
              @input="scheduleTextEmit"
              @keydown.meta.enter.prevent="finishInlineNodeEdit"
              @keydown.ctrl.enter.prevent="finishInlineNodeEdit"
              @blur="finishInlineNodeEdit"
            />
            <div v-else class="shape-label">{{ node.text || 'Label' }}</div>
          </div>
        </div>

        <!-- Clean Canvas Text Node -->
        <div
          v-else-if="node.type === 'text'"
          class="text-node-shell"
          :style="{
            color: node.color === 'slate' ? 'var(--ae-text-primary)' : COLOR_MAP[node.color].dot,
          }"
        >
          <textarea
            v-if="editingNodeId === node.id"
            :data-edit-node="node.id"
            v-model="node.text"
            class="node-textarea text-node-textarea"
            placeholder="Heading or note…"
            @pointerdown.stop
            @input="onTextNodeInput(node, $event)"
            @keydown.meta.enter.prevent="finishInlineNodeEdit"
            @keydown.ctrl.enter.prevent="finishInlineNodeEdit"
            @blur="finishInlineNodeEdit"
          />
          <div v-else class="text-node-display" :class="{ 'node-placeholder': !node.text.trim() }">
            {{ node.text || 'Text' }}
          </div>
        </div>

        <!-- Mermaid Diagram Card Node -->
        <div
          v-else-if="node.type === 'mermaid'"
          class="mermaid-node-card"
          :style="{ '--mmd-accent': COLOR_MAP[node.color].dot }"
        >
          <div class="mermaid-node-header">
            <span class="mermaid-node-title">
              <span class="mermaid-node-dot" :style="{ background: COLOR_MAP[node.color].dot }" />
              <span class="mono">Mermaid · {{ detectMermaidDiagramKind(node.text) }}</span>
            </span>
            <button
              type="button"
              class="mermaid-node-toggle"
              :title="editingNodeId === node.id ? 'Render diagram' : 'Edit Mermaid source'"
              @pointerdown.stop
              @mousedown.prevent.stop
              @dblclick.stop
              @click.stop="
                if (editingNodeId === node.id) {
                  finishInlineNodeEdit();
                } else {
                  focusNodeEditor(node.id, false);
                }
              "
            >
              {{ editingNodeId === node.id ? 'Done' : 'Code' }}
            </button>
          </div>
          <div class="mermaid-node-body">
            <textarea
              v-if="editingNodeId === node.id"
              :data-edit-node="node.id"
              v-model="node.text"
              class="node-textarea mermaid-node-textarea mono"
              placeholder="flowchart LR&#10;  A[Start] --> B[End]"
              spellcheck="false"
              @pointerdown.stop
              @input="scheduleTextEmit"
              @keydown.meta.enter.prevent="finishInlineNodeEdit"
              @keydown.ctrl.enter.prevent="finishInlineNodeEdit"
              @blur="finishInlineNodeEdit"
            />
            <AeCanvasMermaidBody v-else :code="node.text" />
          </div>
        </div>

        <!-- Markdown Table Card Node -->
        <div
          v-else-if="node.type === 'table'"
          class="table-node-card"
          data-testid="canvas-table-node"
          :style="{ '--mmd-accent': COLOR_MAP[node.color].dot }"
        >
          <div class="mermaid-node-header">
            <span class="mermaid-node-title">
              <span class="mermaid-node-dot" :style="{ background: COLOR_MAP[node.color].dot }" />
              <span class="mono">Table · {{ tableMetaLabel(node.text) }}</span>
            </span>
            <button
              type="button"
              class="mermaid-node-toggle"
              data-testid="canvas-table-edit-toggle"
              :title="editingNodeId === node.id ? 'Finish editing table' : 'Edit Markdown table'"
              @pointerdown.stop
              @mousedown.prevent.stop
              @dblclick.stop
              @click.stop="
                if (editingNodeId === node.id) {
                  finishInlineNodeEdit();
                } else {
                  selectSingleNode(node.id);
                  focusNodeEditor(node.id, false);
                }
              "
            >
              {{ editingNodeId === node.id ? 'Done' : 'Edit' }}
            </button>
          </div>
          <div class="table-node-body">
            <AeCanvasTableBody
              :code="node.text"
              :editing="editingNodeId === node.id"
              @update:code="(val) => onTableNodeCodeUpdate(node, val)"
              @exit-edit="finishInlineNodeEdit"
            />
          </div>
        </div>

        <!-- API Flow Sequence Card Node -->
        <div
          v-else-if="node.type === 'api_flow'"
          class="apiflow-node-card"
          data-testid="canvas-apiflow-node"
          :style="{ '--mmd-accent': COLOR_MAP[node.color].dot }"
        >
          <div class="mermaid-node-header">
            <span class="mermaid-node-title">
              <span class="mermaid-node-dot" :style="{ background: COLOR_MAP[node.color].dot }" />
              <span class="mono">{{ apiFlowMetaLabel(node.text) }}</span>
            </span>
            <button
              type="button"
              class="mermaid-node-toggle"
              data-testid="canvas-apiflow-edit-toggle"
              :title="editingNodeId === node.id ? 'Finish editing API flow' : 'Edit API flow diagram'"
              @pointerdown.stop
              @mousedown.prevent.stop
              @dblclick.stop
              @click.stop="
                if (editingNodeId === node.id) {
                  finishInlineNodeEdit();
                } else {
                  selectSingleNode(node.id);
                  focusNodeEditor(node.id, false);
                }
              "
            >
              {{ editingNodeId === node.id ? 'Done' : 'Edit' }}
            </button>
          </div>
          <div class="table-node-body">
            <AeCanvasApiFlowBody
              :code="node.text"
              :editing="editingNodeId === node.id"
              @update:code="(val) => onTableNodeCodeUpdate(node, val)"
              @exit-edit="finishInlineNodeEdit"
            />
          </div>
        </div>

        <!-- Connector Anchor Hotspots on Regular Node -->
        <template v-if="showHotspotsForNode(node.id)">
          <span
            v-for="side in CONCRETE_ANCHOR_SIDES"
            :key="`hs-${node.id}-${side}`"
            class="node-hotspot"
            :class="[
              `node-hotspot--${side}`,
              { 'node-hotspot--snap': isHotspotSnapped(node.id, side) },
            ]"
            :data-hotspot-node="node.id"
            :data-hotspot-side="side"
            :title="`Connect from ${side} edge`"
            @pointerdown="onHotspotPointerDown(node, side, $event)"
            @dblclick.stop
          />
        </template>

        <!-- Selection Edge & Corner Resize Handles -->
        <template
          v-if="
            selectedNodeIds.size === 1 &&
            selectedNodeIds.has(node.id) &&
            activeTool === 'select' &&
            editingNodeId !== node.id
          "
        >
          <span
            v-for="edge in (['n', 'e', 's', 'w'] as const)"
            :key="`edge-${edge}`"
            class="resize-edge"
            :class="`resize-edge--${edge}`"
            :data-resize-edge="edge"
            @pointerdown="onResizePointerDown(node, edge, $event)"
            @dblclick.stop
          />
          <span
            v-for="h in (['nw', 'ne', 'sw', 'se'] as const)"
            :key="h"
            class="resize-handle"
            :class="`resize-handle--${h}`"
            @pointerdown="onResizePointerDown(node, h, $event)"
            @dblclick.stop
          />
        </template>
      </div>

      <!-- Draggable Start & End Endpoint Handles for Selected Connectors -->
      <template v-for="item in renderedConnectors" :key="`ep-${item.conn.id}`">
        <template v-if="selectedConnectorIds.has(item.conn.id) && activeTool !== 'connector'">
          <span
            class="connector-endpoint-handle connector-endpoint-handle--start"
            :data-endpoint-conn="item.conn.id"
            data-endpoint-end="from"
            title="Drag to move arrow start"
            :style="{ left: `${item.p0.x}px`, top: `${item.p0.y}px` }"
            @pointerdown="onConnectorEndpointPointerDown(item.conn, 'from', $event)"
            @dblclick.stop
          />
          <span
            class="connector-endpoint-handle connector-endpoint-handle--end"
            :data-endpoint-conn="item.conn.id"
            data-endpoint-end="to"
            title="Drag to move arrow end"
            :style="{ left: `${item.p3.x}px`, top: `${item.p3.y}px` }"
            @pointerdown="onConnectorEndpointPointerDown(item.conn, 'to', $event)"
            @dblclick.stop
          />
        </template>
      </template>

      <!-- Layer 4: FigJam-Style Context Smart Alignment & Equal-Spacing Guides -->
      <svg
        v-if="activeSnapGuides.length > 0 || activeSpacingGuides.length > 0"
        class="board-snap-layer"
        :style="{
          left: `${svgBounds.x}px`,
          top: `${svgBounds.y}px`,
          width: `${svgBounds.w}px`,
          height: `${svgBounds.h}px`,
        }"
        :viewBox="`${svgBounds.x} ${svgBounds.y} ${svgBounds.w} ${svgBounds.h}`"
        aria-hidden="true"
      >
        <g v-for="(g, idx) in activeSnapGuides" :key="`sg-${idx}`" class="snap-guide">
          <line
            v-if="g.axis === 'x'"
            :x1="g.pos"
            :y1="g.start"
            :x2="g.pos"
            :y2="g.end"
            class="snap-guide-line"
            :stroke-width="1.25 / board.viewport.zoom"
            :stroke-dasharray="g.kind === 'center' ? `${4 / board.viewport.zoom} ${3 / board.viewport.zoom}` : undefined"
          />
          <line
            v-else
            :x1="g.start"
            :y1="g.pos"
            :x2="g.end"
            :y2="g.pos"
            class="snap-guide-line"
            :stroke-width="1.25 / board.viewport.zoom"
            :stroke-dasharray="g.kind === 'center' ? `${4 / board.viewport.zoom} ${3 / board.viewport.zoom}` : undefined"
          />
        </g>

        <g v-for="(sp, idx) in activeSpacingGuides" :key="`sp-${idx}`" class="snap-spacing-guide">
          <template v-for="(seg, sIdx) in sp.segments" :key="`seg-${idx}-${sIdx}`">
            <template v-if="sp.axis === 'x'">
              <line
                :x1="seg.start"
                :y1="sp.crossPos"
                :x2="seg.end"
                :y2="sp.crossPos"
                class="snap-spacing-line"
                :stroke-width="1.25 / board.viewport.zoom"
              />
              <line
                :x1="seg.start"
                :y1="sp.crossPos - 5 / board.viewport.zoom"
                :x2="seg.start"
                :y2="sp.crossPos + 5 / board.viewport.zoom"
                class="snap-spacing-line"
                :stroke-width="1.25 / board.viewport.zoom"
              />
              <line
                :x1="seg.end"
                :y1="sp.crossPos - 5 / board.viewport.zoom"
                :x2="seg.end"
                :y2="sp.crossPos + 5 / board.viewport.zoom"
                class="snap-spacing-line"
                :stroke-width="1.25 / board.viewport.zoom"
              />
              <g
                :transform="`translate(${(seg.start + seg.end) / 2}, ${sp.crossPos - 12 / board.viewport.zoom}) scale(${1 / board.viewport.zoom})`"
              >
                <rect x="-15" y="-8" width="30" height="16" rx="4" class="snap-spacing-pill-bg" />
                <text x="0" y="3.5" text-anchor="middle" class="snap-spacing-pill-text">
                  {{ sp.distance }}
                </text>
              </g>
            </template>
            <template v-else>
              <line
                :x1="sp.crossPos"
                :y1="seg.start"
                :x2="sp.crossPos"
                :y2="seg.end"
                class="snap-spacing-line"
                :stroke-width="1.25 / board.viewport.zoom"
              />
              <line
                :x1="sp.crossPos - 5 / board.viewport.zoom"
                :y1="seg.start"
                :x2="sp.crossPos + 5 / board.viewport.zoom"
                :y2="seg.start"
                class="snap-spacing-line"
                :stroke-width="1.25 / board.viewport.zoom"
              />
              <line
                :x1="sp.crossPos - 5 / board.viewport.zoom"
                :y1="seg.end"
                :x2="sp.crossPos + 5 / board.viewport.zoom"
                :y2="seg.end"
                class="snap-spacing-line"
                :stroke-width="1.25 / board.viewport.zoom"
              />
              <g
                :transform="`translate(${sp.crossPos + 20 / board.viewport.zoom}, ${(seg.start + seg.end) / 2}) scale(${1 / board.viewport.zoom})`"
              >
                <rect x="-15" y="-8" width="30" height="16" rx="4" class="snap-spacing-pill-bg" />
                <text x="0" y="3.5" text-anchor="middle" class="snap-spacing-pill-text">
                  {{ sp.distance }}
                </text>
              </g>
            </template>
          </template>
        </g>
      </svg>

      <!-- Live Ghost Preview while Dragging an Element from the Dock onto the Board -->
      <div
        v-if="dockDrag.dragging && dockDrag.overStage"
        class="dock-drag-ghost"
        :class="`dock-drag-ghost--${dockDrag.type}`"
        :style="{
          left: `${dockDrag.worldX}px`,
          top: `${dockDrag.worldY}px`,
          width: `${dockDrag.w}px`,
          height: `${dockDrag.h}px`,
          borderColor: COLOR_MAP[activeColor].dot,
          background:
            dockDrag.type === 'sticky'
              ? COLOR_MAP[activeColor].stickyBg
              : dockDrag.type === 'section'
                ? COLOR_MAP[activeColor].sectionBg
                : dockDrag.type === 'shape'
                  ? COLOR_MAP[activeColor].shapeBg
                  : 'var(--ae-bg-elevated)',
          color:
            dockDrag.type === 'sticky'
              ? COLOR_MAP[activeColor].stickyText
              : 'var(--ae-text-primary)',
          borderRadius:
            dockDrag.type === 'shape' && dockDrag.shape === 'circle'
              ? '999px'
              : dockDrag.type === 'shape' && dockDrag.shape === 'pill'
                ? '999px'
                : '12px',
        }"
        aria-hidden="true"
      >
        <span class="dock-drag-ghost__label mono">
          {{
            dockDrag.type === 'sticky'
              ? 'Sticky Note'
              : dockDrag.type === 'shape'
                ? (dockDrag.shape || 'Shape')
                : dockDrag.type === 'text'
                  ? 'Text'
                  : dockDrag.type === 'section'
                    ? 'Section'
                    : dockDrag.type === 'table'
                      ? 'Markdown Table'
                      : dockDrag.type === 'api_flow'
                        ? 'API Flow Diagram'
                        : 'Mermaid Diagram'
          }}
        </span>
      </div>

      <!-- World-Space Drop Reticle for External Drops (Sidebar Notes, Text, Files) -->
      <div
        v-if="externalDrop.active"
        class="board-drop-reticle"
        :style="{
          left: `${externalDrop.worldX}px`,
          top: `${externalDrop.worldY}px`,
        }"
        aria-hidden="true"
      />

      <!-- Marquee Selection Box -->
      <div
        v-if="interaction.marquee && (interaction.marquee.w > 3 || interaction.marquee.h > 3)"
        class="marquee-box"
        :style="{
          left: `${interaction.marquee.x}px`,
          top: `${interaction.marquee.y}px`,
          width: `${interaction.marquee.w}px`,
          height: `${interaction.marquee.h}px`,
        }"
      />

      <!-- Layer 5a: Remote Collaborator Selection & Drag Halos -->
      <div
        v-for="halo in remoteSelectionHalos"
        :key="halo.key"
        class="remote-selection-halo"
        :class="{ 'remote-selection-halo--dragging': halo.activity === 'dragging' }"
        :style="{
          left: `${halo.x - 3}px`,
          top: `${halo.y - 3}px`,
          width: `${halo.w + 6}px`,
          height: `${halo.h + 6}px`,
          borderColor: halo.color.stroke,
          boxShadow: `0 0 0 2px ${halo.color.halo}`,
        }"
        aria-hidden="true"
      >
        <span
          class="remote-selection-tag"
          :style="{
            background: halo.color.pillBg,
            color: halo.color.pillText,
            transform: `scale(${1 / board.viewport.zoom})`,
          }"
        >
          {{ halo.label }}
        </span>
      </div>

      <!-- Layer 5b: Live Multiplayer Cursors (World-Space, Constant Screen Scale) -->
      <div
        v-for="peer in remoteCanvasCursors"
        :key="peer.clientId"
        class="remote-cursor"
        :style="{
          transform: `translate3d(${peer.cursorX}px, ${peer.cursorY}px, 0) scale(${1 / board.viewport.zoom})`,
        }"
        aria-hidden="true"
      >
        <svg
          class="remote-cursor__arrow"
          viewBox="0 0 18 18"
          width="17"
          height="17"
          fill="none"
        >
          <path
            d="M2.2 1.8L15.4 7.2L9.4 9.5L7.1 15.5L2.2 1.8Z"
            :fill="peer.color.stroke"
            stroke="#090B10"
            stroke-width="1.35"
            stroke-linejoin="round"
          />
        </svg>
        <span
          class="remote-cursor__pill"
          :style="{
            background: peer.color.pillBg,
            color: peer.color.pillText,
          }"
        >
          {{ peer.label }}
        </span>
      </div>
    </div>

    <!-- Active Multiplayer Collaborators HUD Strip -->
    <div
      v-if="remotePeerViews.length > 0"
      class="board-collab-hud"
      :class="{ 'board-collab-hud--embedded': embedded }"
      @pointerdown.stop
    >
      <span
        v-for="peer in remotePeerViews"
        :key="peer.clientId"
        class="board-collab-chip"
        :title="`${peer.label} (${peer.activity})`"
      >
        <span class="board-collab-chip__dot" :style="{ background: peer.color.stroke }" />
        <span class="board-collab-chip__name">{{ peer.label }}</span>
      </span>
    </div>

    <!-- External Drag-and-Drop Overlay Pill -->
    <Transition name="ae-modal">
      <div v-if="externalDrop.active" class="board-drop-banner" aria-live="polite">
        <span class="ae-beacon" style="background: var(--ae-accent-primary); width: 7px; height: 7px" />
        <span>{{ externalDrop.label }}</span>
      </div>
    </Transition>

    <!-- Subtle Empty Canvas Guide -->
    <div v-if="isBoardEmpty" class="board-empty-hint">
      <div v-if="!embedded" class="board-empty-hint__title">
        Spatial Canvas
      </div>
      <div class="board-empty-hint__sub">
        <template v-if="embedded">
          Drag tools from below, click to add, or drop notes &amp; text here · Double-click any item to edit
        </template>
        <template v-else>
          Drag tools from the dock, drop sidebar notes/Mermaid/files, or right-click to add ·
          <span class="mono">S</span> Sticky · <span class="mono">T</span> Text ·
          <span class="mono">R</span> Shape · <span class="mono">C</span> Connect ·
          <span class="mono">M</span> Mermaid · <span class="mono">G</span> Grid
        </template>
      </div>
    </div>

    <!-- Connector Mode Helper Banner -->
    <Transition name="ae-modal">
      <div v-if="activeTool === 'connector'" class="connector-hint-pill">
        <span class="ae-beacon" style="background: var(--ae-accent-primary); width: 7px; height: 7px" />
        <span>
          {{
            pendingConnectorFromId
              ? 'Click a target node to complete the arrow (Esc to cancel)'
              : 'Click a source node to start drawing a connector'
          }}
        </span>
      </div>
    </Transition>

    <!-- Floating Selection-to-Session SDD Action Bar -->
    <Transition name="ae-modal">
      <div
        v-if="totalSelectedCount > 0 && activeTool !== 'connector'"
        class="board-selection-bar"
        @pointerdown.stop
        @dblclick.stop
      >
        <span class="sel-count mono">{{ totalSelectedCount }} selected</span>

        <button
          v-if="selectedNodeIds.size === 1 || selectedConnectorIds.size === 1"
          type="button"
          class="sel-secondary-btn sel-edit-btn"
          title="Edit text (Enter)"
          @click="editSelectedItem"
        >
          <span>Edit</span>
        </button>

        <!-- In-Place Shape Converter when shape node(s) selected -->
        <div
          v-if="hasSelectedShape"
          class="sel-dir-group sel-shape-group"
          role="group"
          aria-label="Change shape"
        >
          <button
            v-for="sv in SHAPE_VARIANTS"
            :key="`sel-sv-${sv.id}`"
            type="button"
            class="dock-mini-action sel-dir-btn"
            :class="{ 'sel-dir-btn--active': selectedShapeVariant === sv.id }"
            :title="`Shape: ${sv.label}`"
            :aria-label="`Shape: ${sv.label}`"
            :aria-pressed="selectedShapeVariant === sv.id"
            @click="applyShapeVariant(sv.id)"
          >
            <svg viewBox="0 0 18 18" width="14" height="14" fill="none" aria-hidden="true">
              <path
                v-for="(d, pi) in SHAPE_ICON_PATHS[sv.id]"
                :key="pi"
                :d="d"
                stroke="currentColor"
                stroke-width="1.45"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>
        </div>

        <!-- Connector Arrow Direction Picker when connector(s) selected -->
        <div
          v-if="selectedConnectorIds.size > 0"
          class="sel-dir-group"
          role="group"
          aria-label="Connector arrow style"
        >
          <button
            v-for="cd in CONNECTOR_DIRECTIONS"
            :key="cd.id"
            type="button"
            class="dock-mini-action sel-dir-btn"
            :class="{ 'sel-dir-btn--active': selectedConnectorDirection === cd.id }"
            :title="cd.label"
            :aria-label="cd.label"
            :aria-pressed="selectedConnectorDirection === cd.id"
            @click="setSelectedConnectorDirection(cd.id)"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <path
                v-if="cd.id === 'forward'"
                d="M2.5 8h10.5m0 0-3-3m3 3-3 3"
                stroke="currentColor"
                stroke-width="1.45"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
              <path
                v-else-if="cd.id === 'backward'"
                d="M13.5 8H3m0 0 3-3M3 8l3 3"
                stroke="currentColor"
                stroke-width="1.45"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
              <path
                v-else-if="cd.id === 'both'"
                d="M2.5 8h11M5.5 5 2.5 8l3 3M10.5 5l3 3-3 3"
                stroke="currentColor"
                stroke-width="1.45"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
              <path
                v-else
                d="M2.5 8h11"
                stroke="currentColor"
                stroke-width="1.55"
                stroke-linecap="round"
              />
            </svg>
          </button>
        </div>

        <!-- Inline Quick Recolor Swatches -->
        <div
          v-if="selectedNodeIds.size > 0 || selectedStrokeIds.size > 0 || selectedConnectorIds.size > 0"
          class="sel-swatches"
        >
          <button
            v-for="sw in COLOR_SWATCHES"
            :key="sw.id"
            type="button"
            class="swatch-dot"
            :class="{ 'swatch-dot--active': activeContextNodeColor === sw.id }"
            :title="`Color: ${sw.label}`"
            :style="{ background: sw.dot }"
            @click="applyColor(sw.id)"
          />
        </div>

        <span class="sel-divider" />

        <button
          v-if="selectedNodeIds.size > 0"
          type="button"
          class="dock-mini-action"
          title="Duplicate (Ctrl/⌘D)"
          @click="duplicateSelected"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
            <rect x="5" y="5" width="8.5" height="8.5" rx="1.5" stroke="currentColor" stroke-width="1.35" />
            <path d="M11 5V3.5A1.5 1.5 0 0 0 9.5 2h-6A1.5 1.5 0 0 0 2 3.5v6A1.5 1.5 0 0 0 3.5 11H5" stroke="currentColor" stroke-width="1.35" />
          </svg>
        </button>

        <button
          type="button"
          class="dock-mini-action dock-mini-action--danger"
          title="Delete (Backspace)"
          @click="deleteSelected"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
            <path d="M3 4.5h10M6 4.5V3h4v1.5M5 4.5l.6 8.2a1 1 0 0 0 1 .9h2.8a1 1 0 0 0 1-.9L11 4.5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
        </button>

        <span class="sel-divider" />

        <button
          type="button"
          class="sel-secondary-btn"
          data-testid="selection-export-pdf-btn"
          :disabled="exportingPdf"
          title="Export highlighted selection as PDF"
          @click="void handleExportSelectedPdf()"
        >
          <svg viewBox="0 0 16 16" width="12.5" height="12.5" fill="none" aria-hidden="true">
            <path
              d="M4 2.2h5.2L12.5 5.5v8.3a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3.2a1 1 0 0 1 1-1Z"
              stroke="currentColor"
              stroke-width="1.35"
              stroke-linejoin="round"
            />
            <path
              d="M9 2.4V5.7h3.3M8 7.5v4.3m0 0-1.7-1.7M8 11.8l1.7-1.7"
              stroke="currentColor"
              stroke-width="1.3"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
          <span>PDF</span>
        </button>

        <button
          type="button"
          class="sel-secondary-btn"
          data-testid="selection-export-png-btn"
          :disabled="exportingPng"
          title="Export highlighted selection as PNG (2x)"
          @click="void handleExportSelectedPng()"
        >
          <svg viewBox="0 0 16 16" width="12.5" height="12.5" fill="none" aria-hidden="true">
            <rect x="2.2" y="2.6" width="11.6" height="10.8" rx="1.6" stroke="currentColor" stroke-width="1.35" />
            <circle cx="5.7" cy="6" r="1.15" stroke="currentColor" stroke-width="1.2" />
            <path d="M3.2 11.8 6.4 8.7l2.2 2.1 2-2.2 2.2 3.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
          <span>PNG</span>
        </button>

        <span class="sel-divider" />

        <!-- Quick-Note & Quick-Send Buttons -->
        <button
          type="button"
          class="sel-secondary-btn"
          title="Add an extra note & send to default session"
          @click="handleDispatchSelection(undefined, 'quick-note')"
        >
          <svg viewBox="0 0 16 16" width="12.5" height="12.5" fill="none" aria-hidden="true">
            <path
              d="M3 11.2 10.6 3.6a1.4 1.4 0 0 1 2 2L5 13.2 2.5 13.7l.5-2.5Z"
              stroke="currentColor"
              stroke-width="1.35"
              stroke-linejoin="round"
            />
          </svg>
          <span>Note</span>
        </button>

        <button
          type="button"
          class="sel-secondary-btn"
          title="Immediately send selection to default session (⌃Space)"
          @click="handleDispatchSelection(undefined, 'quick-send')"
        >
          <svg viewBox="0 0 16 16" width="12.5" height="12.5" fill="none" aria-hidden="true">
            <path
              d="M2.5 8h10.5m0 0L9.2 4.2M13 8l-3.8 3.8"
              stroke="currentColor"
              stroke-width="1.45"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
          <span>Send</span>
          <span class="sel-kbd sel-kbd--subtle mono">⌃Space</span>
        </button>

        <!-- Primary SDD Dispatch Button -->
        <button
          type="button"
          class="sel-primary-btn"
          title="Open session dispatch modal (⌘↵)"
          @click="handleDispatchSelection(undefined, 'modal')"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <path
              d="M8 1.5l1.5 4.2 4.2 1.5-4.2 1.5L8 13l-1.5-4.3-4.2-1.5 4.2-1.5L8 1.5Z"
              fill="currentColor"
            />
          </svg>
          <span>Work on selection</span>
          <span class="sel-kbd mono">⌘↵</span>
        </button>

        <span class="sel-divider" />

        <!-- Quick Provider Buttons -->
        <div class="sel-quick-providers">
          <button
            v-for="rt in RUNTIME_CHOICES"
            :key="rt.id"
            type="button"
            class="sel-provider-btn"
            :title="`Send selection to ${rt.label}`"
            @click="handleDispatchSelection(rt.id, 'modal')"
          >
            <AeProviderLogo :provider="rt.provider" :name="rt.label" size="sm" :framed="false" />
          </button>
        </div>
      </div>
    </Transition>

    <!-- Top-Right Undo/Redo, Zoom & Fit-to-View Controls -->
    <div class="board-zoom-pill" @pointerdown.stop @dblclick.stop>
      <button
        type="button"
        class="zoom-btn"
        title="Undo (Ctrl+Z)"
        aria-label="Undo"
        :disabled="!effectiveCanUndo"
        @click="triggerUndo"
      >
        <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
          <path
            d="M5.5 4.2 2.4 7.3l3.1 3.1M2.7 7.3h6.4a3.6 3.6 0 1 1 0 7.2H7.5"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </button>
      <button
        type="button"
        class="zoom-btn"
        title="Redo (Ctrl+Shift+Z)"
        aria-label="Redo"
        :disabled="!effectiveCanRedo"
        @click="triggerRedo"
      >
        <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
          <path
            d="M10.5 4.2 13.6 7.3l-3.1 3.1M13.3 7.3H6.9a3.6 3.6 0 1 0 0 7.2h1.6"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </button>
      <span class="zoom-sep" />
      <button type="button" class="zoom-btn" title="Zoom out" aria-label="Zoom out" @click="zoomBy(1 / 1.2)">
        −
      </button>
      <button type="button" class="zoom-readout mono" title="Reset zoom to 100%" @click="resetZoom">
        {{ zoomPercent }}%
      </button>
      <button type="button" class="zoom-btn" title="Zoom in" aria-label="Zoom in" @click="zoomBy(1.2)">
        +
      </button>
      <span class="zoom-sep" />
      <button type="button" class="zoom-fit-btn" title="Fit board to view (0)" @click="fitToView">
        Fit
      </button>
      <span class="zoom-sep" />
      <button
        type="button"
        class="zoom-grid-btn"
        role="switch"
        :aria-checked="settings.canvasGridVisible"
        :class="{ 'zoom-grid-btn--active': settings.canvasGridVisible }"
        :title="settings.canvasGridVisible ? 'Hide grid (G)' : 'Show grid (G)'"
        :aria-label="settings.canvasGridVisible ? 'Hide grid' : 'Show grid'"
        @click="settings.toggleCanvasGrid()"
      >
        <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
          <circle cx="4.5" cy="4.5" r="1.15" fill="currentColor" />
          <circle cx="11.5" cy="4.5" r="1.15" fill="currentColor" />
          <circle cx="4.5" cy="11.5" r="1.15" fill="currentColor" />
          <circle cx="11.5" cy="11.5" r="1.15" fill="currentColor" />
        </svg>
        <span>Grid</span>
      </button>
    </div>

    <!-- Bottom Contextual Sub-Bar (Swatches, Shape Variants, Marker Width) -->
    <Transition name="ae-modal">
      <div v-if="showColorSubbar" class="board-subbar" @pointerdown.stop @dblclick.stop>
        <!-- Shape Picker when Shape tool active (click or drag onto board) -->
        <template v-if="activeTool === 'shape'">
          <div class="subbar-group subbar-group--shapes">
            <button
              v-for="sv in SHAPE_VARIANTS"
              :key="sv.id"
              type="button"
              class="subbar-shape-btn"
              :class="{ 'subbar-shape-btn--active': activeShapeVariant === sv.id }"
              :title="`${sv.label} — click or drag onto board`"
              :aria-label="sv.label"
              @pointerdown="onDockToolPointerDown('shape', $event, sv.id)"
              @click="onDockToolClick('shape', sv.id)"
            >
              <svg viewBox="0 0 18 18" width="15" height="15" fill="none" aria-hidden="true">
                <path
                  v-for="(d, pi) in SHAPE_ICON_PATHS[sv.id]"
                  :key="pi"
                  :d="d"
                  stroke="currentColor"
                  stroke-width="1.45"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </button>
          </div>
          <span class="sel-divider" />
        </template>

        <!-- Connector Arrow Style Picker when Connector tool active -->
        <template v-if="activeTool === 'connector'">
          <div class="subbar-group" role="group" aria-label="Default arrow style">
            <button
              v-for="cd in CONNECTOR_DIRECTIONS"
              :key="cd.id"
              type="button"
              class="subbar-shape-btn"
              :class="{ 'subbar-shape-btn--active': activeConnectorDirection === cd.id }"
              :title="cd.label"
              :aria-label="cd.label"
              @click="setSelectedConnectorDirection(cd.id)"
            >
              <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
                <path
                  v-if="cd.id === 'forward'"
                  d="M2.5 8h10.5m0 0-3-3m3 3-3 3"
                  stroke="currentColor"
                  stroke-width="1.45"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
                <path
                  v-else-if="cd.id === 'backward'"
                  d="M13.5 8H3m0 0 3-3M3 8l3 3"
                  stroke="currentColor"
                  stroke-width="1.45"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
                <path
                  v-else-if="cd.id === 'both'"
                  d="M2.5 8h11M5.5 5 2.5 8l3 3M10.5 5l3 3-3 3"
                  stroke="currentColor"
                  stroke-width="1.45"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
                <path
                  v-else
                  d="M2.5 8h11"
                  stroke="currentColor"
                  stroke-width="1.55"
                  stroke-linecap="round"
                />
              </svg>
            </button>
          </div>
          <span class="sel-divider" />
        </template>

        <!-- Pen Width Picker when Marker tool active -->
        <template v-if="activeTool === 'pen'">
          <div class="subbar-group">
            <button
              v-for="pw in PEN_WIDTHS"
              :key="pw.size"
              type="button"
              class="subbar-shape-btn"
              :class="{ 'subbar-shape-btn--active': activePenWidth === pw.size }"
              :title="`${pw.label} stroke`"
              @click="activePenWidth = pw.size"
            >
              <span
                class="pen-width-dot"
                :style="{
                  width: `${Math.min(11, pw.size + 2.5)}px`,
                  height: `${Math.min(11, pw.size + 2.5)}px`,
                  background: COLOR_MAP[activeColor].dot,
                }"
              />
            </button>
          </div>
          <span class="sel-divider" />
        </template>

        <!-- 6 FigJam Color Swatches -->
        <div class="subbar-group">
          <button
            v-for="sw in COLOR_SWATCHES"
            :key="sw.id"
            type="button"
            class="swatch-dot swatch-dot--lg"
            :class="{ 'swatch-dot--active': activeColor === sw.id }"
            :title="sw.label"
            :style="{ background: sw.dot }"
            @click="applyColor(sw.id)"
          />
        </div>
      </div>
    </Transition>

    <!-- Floating Bottom FigJam-Style Glassmorphic Tool Dock -->
    <div class="board-dock" role="toolbar" aria-label="Canvas tools" @pointerdown.stop @dblclick.stop>
      <button
        type="button"
        class="dock-tool"
        :class="{ 'dock-tool--active': activeTool === 'select' }"
        title="Select / Move (V)"
        @click="activeTool = 'select'"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <path d="M4 2.8l10.2 6.3-4.6 1.2-2.2 4.4L4 2.8Z" stroke="currentColor" stroke-width="1.45" stroke-linejoin="round" />
        </svg>
        <span class="dock-kbd mono">V</span>
      </button>

      <button
        type="button"
        class="dock-tool"
        :class="{ 'dock-tool--active': activeTool === 'hand' }"
        title="Hand / Pan (H or Space+drag)"
        @click="activeTool = 'hand'"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <path
            d="M6.8 9.2V4.4a1 1 0 1 1 2 0v3.6m0-4.4a1 1 0 1 1 2 0v4.4m0-3.4a1 1 0 1 1 2 0v4.2m0-2.5a1 1 0 1 1 2 0v4.6a4.2 4.2 0 0 1-4.2 4.2h-.9a4.2 4.2 0 0 1-3.5-1.9L4 10.6a1 1 0 0 1 1.6-1.2l1.2 1.1"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
        <span class="dock-kbd mono">H</span>
      </button>

      <span class="dock-sep" />

      <button
        type="button"
        class="dock-tool dock-tool--draggable"
        :class="{ 'dock-tool--active': activeTool === 'sticky' }"
        title="Sticky Note (S)"
        @pointerdown="onDockToolPointerDown('sticky', $event)"
        @click="onDockToolClick('sticky')"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <path
            d="M3.5 3.5h11v7.8L11.3 14.5H3.5v-11Z"
            :fill="activeTool === 'sticky' ? COLOR_MAP[activeColor].dot : 'none'"
            :fill-opacity="activeTool === 'sticky' ? 0.25 : 0"
            stroke="currentColor"
            stroke-width="1.45"
            stroke-linejoin="round"
          />
          <path d="M11 14.5v-3.5h3.5" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
        </svg>
        <span class="dock-kbd mono">S</span>
      </button>

      <button
        type="button"
        class="dock-tool dock-tool--draggable"
        :class="{ 'dock-tool--active': activeTool === 'shape' }"
        title="Shape (R)"
        @pointerdown="onDockToolPointerDown('shape', $event)"
        @click="onDockToolClick('shape')"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <rect x="3" y="4" width="12" height="10" rx="2.5" stroke="currentColor" stroke-width="1.45" />
        </svg>
        <span class="dock-kbd mono">R</span>
      </button>

      <button
        type="button"
        class="dock-tool dock-tool--draggable"
        :class="{ 'dock-tool--active': activeTool === 'text' }"
        title="Text (T)"
        @pointerdown="onDockToolPointerDown('text', $event)"
        @click="onDockToolClick('text')"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <path d="M4 4.5h10M9 4.5v9.5M6.8 14h4.4" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" />
        </svg>
        <span class="dock-kbd mono">T</span>
      </button>

      <button
        type="button"
        class="dock-tool"
        :class="{ 'dock-tool--active': activeTool === 'connector' }"
        title="Connector Arrow (C)"
        @click="
          activeTool = 'connector';
          pendingConnectorFromId = null;
        "
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <path
            d="M3.5 13.5c3.5 0 4.5-9 8.5-9h2.2m0 0L11.8 2.4m2.4 2.1-2.4 2.2"
            stroke="currentColor"
            stroke-width="1.45"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
          <circle cx="3.5" cy="13.5" r="1.5" fill="currentColor" />
        </svg>
        <span class="dock-kbd mono">C</span>
      </button>

      <button
        type="button"
        class="dock-tool"
        :class="{ 'dock-tool--active': activeTool === 'pen' }"
        title="Freehand Marker (P)"
        @click="activeTool = 'pen'"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <path
            d="M12.6 3.2l2.2 2.2-7.8 7.8-3 .8.8-3 7.8-7.8Z"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linejoin="round"
          />
        </svg>
        <span class="dock-kbd mono">P</span>
      </button>

      <button
        type="button"
        class="dock-tool dock-tool--draggable"
        :class="{ 'dock-tool--active': activeTool === 'section' }"
        title="Section Frame (F)"
        @pointerdown="onDockToolPointerDown('section', $event)"
        @click="onDockToolClick('section')"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <rect x="2.8" y="4.5" width="12.4" height="10.2" rx="2" stroke="currentColor" stroke-width="1.4" stroke-dasharray="2.5 2" />
          <rect x="2.8" y="2.8" width="5.5" height="2.6" rx="1" fill="currentColor" />
        </svg>
        <span class="dock-kbd mono">F</span>
      </button>

      <button
        type="button"
        class="dock-tool dock-tool--draggable"
        :class="{ 'dock-tool--active': activeTool === 'mermaid' }"
        title="Mermaid Diagram (M)"
        @pointerdown="onDockToolPointerDown('mermaid', $event)"
        @click="onDockToolClick('mermaid')"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <rect x="2.5" y="3" width="4.8" height="4.2" rx="1.2" stroke="currentColor" stroke-width="1.35" />
          <rect x="10.7" y="3" width="4.8" height="4.2" rx="1.2" stroke="currentColor" stroke-width="1.35" />
          <rect x="6.6" y="11" width="4.8" height="4.2" rx="1.2" stroke="currentColor" stroke-width="1.35" />
          <path d="M4.9 7.2v1.9h8.2V7.2M9 9.1V11" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
        <span class="dock-kbd mono">M</span>
      </button>

      <button
        type="button"
        class="dock-tool dock-tool--draggable"
        data-testid="dock-tool-table"
        :class="{ 'dock-tool--active': activeTool === 'table' }"
        title="Markdown Table (B)"
        @pointerdown="onDockToolPointerDown('table', $event)"
        @click="onDockToolClick('table')"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <rect x="2.4" y="3.2" width="13.2" height="11.6" rx="1.8" stroke="currentColor" stroke-width="1.35" />
          <path d="M2.4 7.1h13.2M2.4 10.9h13.2M7.2 7.1v7.7M11.6 7.1v7.7" stroke="currentColor" stroke-width="1.3" />
        </svg>
        <span class="dock-kbd mono">B</span>
      </button>

      <button
        type="button"
        class="dock-tool dock-tool--draggable"
        data-testid="dock-tool-api-flow"
        :class="{ 'dock-tool--active': activeTool === 'api_flow' }"
        title="API Flow Diagram (A)"
        @pointerdown="onDockToolPointerDown('api_flow', $event)"
        @click="onDockToolClick('api_flow')"
      >
        <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
          <rect x="2.2" y="2.4" width="4" height="3.2" rx="1" stroke="currentColor" stroke-width="1.3" />
          <rect x="11.8" y="2.4" width="4" height="3.2" rx="1" stroke="currentColor" stroke-width="1.3" />
          <path d="M4.2 5.6v9.8M13.8 5.6v9.8" stroke="currentColor" stroke-width="1.25" stroke-dasharray="2 2" />
          <path d="M4.8 9h7.8M10.8 7.3L12.8 9l-2 1.7" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
          <path d="M13.2 13.2H5.4M7.2 11.5L5.2 13.2l2 1.7" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
        <span class="dock-kbd mono">A</span>
      </button>
    </div>

    <!-- FigJam-Style Context-Sensitive Right-Click Menu -->
    <Transition name="ctx-menu">
      <div
        v-if="contextMenu.open"
        ref="contextMenuRef"
        class="board-context-menu"
        role="menu"
        :aria-label="
          contextMenu.target === 'node'
            ? 'Node actions'
            : contextMenu.target === 'connector'
              ? 'Connector actions'
              : 'Canvas actions'
        "
        :style="{ left: `${contextMenu.x}px`, top: `${contextMenu.y}px` }"
        @pointerdown.stop
        @dblclick.stop
        @contextmenu.prevent.stop
      >
        <!-- NODE CONTEXT MENU -->
        <template v-if="contextMenu.target === 'node'">
          <div v-if="selectedNodeIds.size > 1" class="ctx-header mono">
            {{ selectedNodeIds.size }} items selected
          </div>

          <button
            v-if="selectedNodeIds.size === 1 && contextMenu.nodeId"
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="onCtxEditNode"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M3 11.2 10.6 3.6a1.4 1.4 0 0 1 2 2L5 13.2 2.5 13.7l.5-2.5Z"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Edit text</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item ctx-item--accent"
            @click="runCtxAction(() => handleDispatchSelection(undefined, 'modal'))"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M8 1.5l1.5 4.2 4.2 1.5-4.2 1.5L8 13l-1.5-4.3-4.2-1.5 4.2-1.5L8 1.5Z"
                fill="currentColor"
              />
            </svg>
            <span class="ctx-label">Send to agent…</span>
            <span class="ctx-kbd mono">⌘↵</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <div class="ctx-color-row" role="group" aria-label="Quick color">
            <span class="ctx-color-label">Color</span>
            <div class="ctx-swatches">
              <button
                v-for="sw in COLOR_SWATCHES"
                :key="sw.id"
                type="button"
                class="swatch-dot"
                :class="{ 'swatch-dot--active': activeContextNodeColor === sw.id }"
                :title="sw.label"
                :aria-label="`Color: ${sw.label}`"
                :style="{ background: sw.dot }"
                @click="runCtxAction(() => applyColor(sw.id))"
              />
            </div>
          </div>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(duplicateSelected)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="5" y="5" width="8.5" height="8.5" rx="1.5" stroke="currentColor" stroke-width="1.35" />
              <path
                d="M11 5V3.5A1.5 1.5 0 0 0 9.5 2h-6A1.5 1.5 0 0 0 2 3.5v6A1.5 1.5 0 0 0 3.5 11H5"
                stroke="currentColor"
                stroke-width="1.35"
              />
            </svg>
            <span class="ctx-label">Duplicate</span>
            <span class="ctx-kbd mono">⌘D</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(copySelected)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="5.5" y="4.5" width="7.5" height="9" rx="1.5" stroke="currentColor" stroke-width="1.35" />
              <path
                d="M10.5 4.5V3.5A1.5 1.5 0 0 0 9 2H4.5A1.5 1.5 0 0 0 3 3.5V10a1.5 1.5 0 0 0 1.5 1.5h1"
                stroke="currentColor"
                stroke-width="1.35"
              />
            </svg>
            <span class="ctx-label">Copy</span>
            <span class="ctx-kbd mono">⌘C</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(cutSelected)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <circle cx="4.5" cy="11.5" r="2" stroke="currentColor" stroke-width="1.3" />
              <circle cx="11.5" cy="11.5" r="2" stroke="currentColor" stroke-width="1.3" />
              <path d="M5.9 10L11 3M10.1 10L5 3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
            </svg>
            <span class="ctx-label">Cut</span>
            <span class="ctx-kbd mono">⌘X</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            :disabled="!hasClipboard"
            @click="runCtxAction(() => pasteClipboard())"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M6 2.5h4a1 1 0 0 1 1 1v1H5v-1a1 1 0 0 1 1-1Z"
                stroke="currentColor"
                stroke-width="1.3"
              />
              <path
                d="M5 3.5H4A1.5 1.5 0 0 0 2.5 5v7.5A1.5 1.5 0 0 0 4 14h8a1.5 1.5 0 0 0 1.5-1.5V5A1.5 1.5 0 0 0 12 3.5h-1"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
              />
            </svg>
            <span class="ctx-label">Paste</span>
            <span class="ctx-kbd mono">⌘V</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(bringSelectedToFront)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="2.5" y="2.5" width="7" height="7" rx="1.4" stroke="currentColor" stroke-width="1.35" />
              <path
                d="M9.5 6.5h2.5A1.5 1.5 0 0 1 13.5 8v4a1.5 1.5 0 0 1-1.5 1.5H8A1.5 1.5 0 0 1 6.5 12V9.5"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-dasharray="2 1.5"
              />
            </svg>
            <span class="ctx-label">Bring to front</span>
            <span class="ctx-kbd mono">]</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(sendSelectedToBack)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="6.5" y="6.5" width="7" height="7" rx="1.4" stroke="currentColor" stroke-width="1.35" />
              <path
                d="M6.5 9.5H4A1.5 1.5 0 0 1 2.5 8V4A1.5 1.5 0 0 1 4 2.5h4A1.5 1.5 0 0 1 9.5 4v2.5"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-dasharray="2 1.5"
              />
            </svg>
            <span class="ctx-label">Send to back</span>
            <span class="ctx-kbd mono">[</span>
          </button>

          <template v-if="contextMenu.nodeId">
            <div class="ctx-sep" role="separator" />

            <button
              type="button"
              role="menuitem"
              class="ctx-item"
              @click="onCtxStartConnector"
            >
              <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                <path
                  d="M3 12c3.2 0 4-8 7.6-8h2m0 0-2.1-1.9M12.6 4l-2.1 2"
                  stroke="currentColor"
                  stroke-width="1.35"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
                <circle cx="3" cy="12" r="1.4" fill="currentColor" />
              </svg>
              <span class="ctx-label">Start connector from here</span>
            </button>
          </template>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            data-testid="board-ctx-export-selected-pdf"
            :disabled="exportingPdf"
            @click="runCtxAction(() => void handleExportSelectedPdf())"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M4 2.2h5.2L12.5 5.5v8.3a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3.2a1 1 0 0 1 1-1Z"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linejoin="round"
              />
              <path
                d="M9 2.4V5.7h3.3M8 7.5v4.3m0 0-1.7-1.7M8 11.8l1.7-1.7"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Export selected as PDF</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            data-testid="board-ctx-export-selected-png"
            :disabled="exportingPng"
            @click="runCtxAction(() => void handleExportSelectedPng())"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="2.2" y="2.6" width="11.6" height="10.8" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <circle cx="5.7" cy="6" r="1.15" stroke="currentColor" stroke-width="1.2" />
              <path d="M3.2 11.8 6.4 8.7l2.2 2.1 2-2.2 2.2 3.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <span class="ctx-label">Export selected as PNG</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item ctx-item--danger"
            @click="runCtxAction(deleteSelected)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M3 4.5h10M6 4.5V3h4v1.5M5 4.5l.6 8.2a1 1 0 0 0 1 .9h2.8a1 1 0 0 0 1-.9L11 4.5"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Delete</span>
            <span class="ctx-kbd mono">⌫</span>
          </button>
        </template>

        <!-- CONNECTOR CONTEXT MENU -->
        <template v-else-if="contextMenu.target === 'connector'">
          <button
            v-if="contextMenu.connectorId"
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="onCtxEditConnector"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M3 11.2 10.6 3.6a1.4 1.4 0 0 1 2 2L5 13.2 2.5 13.7l.5-2.5Z"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Edit label</span>
          </button>

          <div class="ctx-color-row" role="group" aria-label="Arrow style">
            <span class="ctx-color-label">Arrows</span>
            <div class="ctx-shape-pills">
              <button
                v-for="cd in CONNECTOR_DIRECTIONS"
                :key="cd.id"
                type="button"
                class="ctx-shape-pill"
                :class="{ 'ctx-shape-pill--active': selectedConnectorDirection === cd.id }"
                :title="cd.label"
                :aria-label="cd.label"
                @click="runCtxAction(() => setSelectedConnectorDirection(cd.id))"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <path
                    v-if="cd.id === 'forward'"
                    d="M2.5 8h10.5m0 0-3-3m3 3-3 3"
                    stroke="currentColor"
                    stroke-width="1.45"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                  <path
                    v-else-if="cd.id === 'backward'"
                    d="M13.5 8H3m0 0 3-3M3 8l3 3"
                    stroke="currentColor"
                    stroke-width="1.45"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                  <path
                    v-else-if="cd.id === 'both'"
                    d="M2.5 8h11M5.5 5 2.5 8l3 3M10.5 5l3 3-3 3"
                    stroke="currentColor"
                    stroke-width="1.45"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                  <path
                    v-else
                    d="M2.5 8h11"
                    stroke="currentColor"
                    stroke-width="1.55"
                    stroke-linecap="round"
                  />
                </svg>
              </button>
            </div>
          </div>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(reverseSelectedConnectors)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M3 5.5h10m0 0L10.5 3M13 5.5 10.5 8M13 10.5H3m0 0L5.5 8M3 10.5 5.5 13"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Reverse direction</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item ctx-item--accent"
            @click="runCtxAction(() => handleDispatchSelection(undefined, 'modal'))"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M8 1.5l1.5 4.2 4.2 1.5-4.2 1.5L8 13l-1.5-4.3-4.2-1.5 4.2-1.5L8 1.5Z"
                fill="currentColor"
              />
            </svg>
            <span class="ctx-label">Send flow to agent…</span>
            <span class="ctx-kbd mono">⌘↵</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item ctx-item--danger"
            @click="runCtxAction(deleteSelected)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M3 4.5h10M6 4.5V3h4v1.5M5 4.5l.6 8.2a1 1 0 0 0 1 .9h2.8a1 1 0 0 0 1-.9L11 4.5"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Delete connector</span>
            <span class="ctx-kbd mono">⌫</span>
          </button>
        </template>

        <!-- BLANK CANVAS CONTEXT MENU -->
        <template v-else>
          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="onCtxAddNode('sticky')"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M3 3h10v7l-3 3H3V3Z"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linejoin="round"
              />
              <path d="M9.8 13v-3.2H13" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" />
            </svg>
            <span class="ctx-label">Add sticky note here</span>
            <span class="ctx-kbd mono">S</span>
          </button>

          <div class="ctx-item-split">
            <button
              type="button"
              role="menuitem"
              class="ctx-item ctx-item--split-main"
              @click="onCtxAddNode('shape', 'rect')"
            >
              <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                <rect x="2.5" y="3.5" width="11" height="9" rx="2.2" stroke="currentColor" stroke-width="1.35" />
              </svg>
              <span class="ctx-label">Add shape here</span>
            </button>
            <div class="ctx-shape-pills ctx-shape-pills--grid" role="group" aria-label="Shape variants">
              <button
                v-for="sv in SHAPE_VARIANTS"
                :key="sv.id"
                type="button"
                class="ctx-shape-pill"
                :title="`Add ${sv.label.toLowerCase()} here`"
                :aria-label="`Add ${sv.label.toLowerCase()} here`"
                @click.stop="onCtxAddNode('shape', sv.id)"
              >
                <svg viewBox="0 0 18 18" width="13" height="13" fill="none" aria-hidden="true">
                  <path
                    v-for="(d, pi) in SHAPE_ICON_PATHS[sv.id]"
                    :key="pi"
                    :d="d"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
              </button>
            </div>
          </div>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="onCtxAddNode('text')"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path d="M3.5 4h9M8 4v8.5M6 12.5h4" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" />
            </svg>
            <span class="ctx-label">Add text here</span>
            <span class="ctx-kbd mono">T</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="onCtxAddNode('section')"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect
                x="2.5"
                y="4"
                width="11"
                height="9"
                rx="1.8"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-dasharray="2.4 1.8"
              />
              <rect x="2.5" y="2.4" width="5" height="2.4" rx="0.9" fill="currentColor" />
            </svg>
            <span class="ctx-label">Add section here</span>
            <span class="ctx-kbd mono">F</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="onCtxAddNode('mermaid')"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="2" y="2.5" width="4.5" height="3.8" rx="1" stroke="currentColor" stroke-width="1.3" />
              <rect x="9.5" y="2.5" width="4.5" height="3.8" rx="1" stroke="currentColor" stroke-width="1.3" />
              <rect x="5.75" y="9.8" width="4.5" height="3.8" rx="1" stroke="currentColor" stroke-width="1.3" />
              <path d="M4.25 6.3v1.75h7.5V6.3M8 8.05V9.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <span class="ctx-label">Add Mermaid diagram here</span>
            <span class="ctx-kbd mono">M</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            data-testid="board-ctx-add-table"
            @click="onCtxAddNode('table')"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="2" y="2.8" width="12" height="10.4" rx="1.6" stroke="currentColor" stroke-width="1.3" />
              <path d="M2 6.3h12M2 9.7h12M6.4 6.3v6.9M10.4 6.3v6.9" stroke="currentColor" stroke-width="1.25" />
            </svg>
            <span class="ctx-label">Add table here</span>
            <span class="ctx-kbd mono">B</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            data-testid="board-ctx-add-api-flow"
            @click="onCtxAddNode('api_flow')"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect x="1.8" y="2" width="3.8" height="3" rx="0.9" stroke="currentColor" stroke-width="1.25" />
              <rect x="10.4" y="2" width="3.8" height="3" rx="0.9" stroke="currentColor" stroke-width="1.25" />
              <path d="M3.7 5v9M12.3 5v9" stroke="currentColor" stroke-width="1.2" stroke-dasharray="1.8 1.8" />
              <path d="M4.2 8.2h7M9.6 6.7l1.8 1.5-1.8 1.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
              <path d="M11.8 12H4.8M6.4 10.5L4.6 12l1.8 1.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <span class="ctx-label">Add API flow here</span>
            <span class="ctx-kbd mono">A</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(() => { smartSnapEnabled = !smartSnapEnabled; })"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path d="M8 2v12M2 8h12" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-dasharray="2 2" />
              <circle cx="8" cy="8" r="2" fill="currentColor" />
            </svg>
            <span class="ctx-label">Smart snapping</span>
            <span class="ctx-kbd mono">{{ smartSnapEnabled ? 'On' : 'Off' }}</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            :disabled="!hasClipboard"
            @click="onCtxPasteHere"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M6 2.5h4a1 1 0 0 1 1 1v1H5v-1a1 1 0 0 1 1-1Z"
                stroke="currentColor"
                stroke-width="1.3"
              />
              <path
                d="M5 3.5H4A1.5 1.5 0 0 0 2.5 5v7.5A1.5 1.5 0 0 0 4 14h8a1.5 1.5 0 0 0 1.5-1.5V5A1.5 1.5 0 0 0 12 3.5h-1"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
              />
            </svg>
            <span class="ctx-label">Paste here</span>
            <span class="ctx-kbd mono">⌘V</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(selectAll)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M4.5 2.5h-1a1 1 0 0 0-1 1v1m9-2h1a1 1 0 0 1 1 1v1m0 7v1a1 1 0 0 1-1 1h-1m-7 0h-1a1 1 0 0 1-1-1v-1M7 2.5h2M7 13.5h2M2.5 7v2M13.5 7v2"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
              />
            </svg>
            <span class="ctx-label">Select all</span>
            <span class="ctx-kbd mono">⌘A</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(fitToView)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M2.5 5.5v-2a1 1 0 0 1 1-1h2m5 0h2a1 1 0 0 1 1 1v2m0 5v2a1 1 0 0 1-1 1h-2m-5 0h-2a1 1 0 0 1-1-1v-2"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Fit to view</span>
            <span class="ctx-kbd mono">0</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            @click="runCtxAction(resetZoom)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <circle cx="7.2" cy="7.2" r="4.4" stroke="currentColor" stroke-width="1.35" />
              <path d="m10.6 10.6 2.8 2.8" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" />
            </svg>
            <span class="ctx-label">Reset zoom (100%)</span>
          </button>

          <button
            type="button"
            role="menuitemcheckbox"
            class="ctx-item"
            :aria-checked="settings.canvasGridVisible"
            @click="runCtxAction(settings.toggleCanvasGrid)"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <template v-if="settings.canvasGridVisible">
                <circle cx="4" cy="4" r="1.1" fill="currentColor" />
                <circle cx="8" cy="4" r="1.1" fill="currentColor" />
                <circle cx="12" cy="4" r="1.1" fill="currentColor" />
                <circle cx="4" cy="8" r="1.1" fill="currentColor" />
                <circle cx="8" cy="8" r="1.1" fill="currentColor" />
                <circle cx="12" cy="8" r="1.1" fill="currentColor" />
                <circle cx="4" cy="12" r="1.1" fill="currentColor" />
                <circle cx="8" cy="12" r="1.1" fill="currentColor" />
                <circle cx="12" cy="12" r="1.1" fill="currentColor" />
              </template>
              <template v-else>
                <circle cx="4" cy="4" r="1.1" fill="currentColor" opacity="0.35" />
                <circle cx="12" cy="4" r="1.1" fill="currentColor" opacity="0.35" />
                <circle cx="4" cy="12" r="1.1" fill="currentColor" opacity="0.35" />
                <circle cx="12" cy="12" r="1.1" fill="currentColor" opacity="0.35" />
                <path d="m3 13 10-10" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
              </template>
            </svg>
            <span class="ctx-label">
              {{ settings.canvasGridVisible ? 'Hide grid dots' : 'Show grid dots' }}
            </span>
            <span class="ctx-kbd mono">G</span>
          </button>

          <div class="ctx-sep" role="separator" />

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            data-testid="board-ctx-export-pdf"
            :disabled="exportingPdf"
            @click="runCtxAction(() => void handleExportPdf())"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M4 2.2h5.2L12.5 5.5v8.3a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3.2a1 1 0 0 1 1-1Z"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linejoin="round"
              />
              <path
                d="M9 2.4V5.7h3.3M8 7.5v4.3m0 0-1.7-1.7M8 11.8l1.7-1.7"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Export as PDF</span>
          </button>

          <button
            type="button"
            role="menuitem"
            class="ctx-item"
            data-testid="board-ctx-export-png"
            :disabled="exportingPng"
            @click="runCtxAction(() => void handleExportPng())"
          >
            <svg class="ctx-icon" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <rect
                x="2.2"
                y="2.6"
                width="11.6"
                height="10.8"
                rx="1.6"
                stroke="currentColor"
                stroke-width="1.35"
              />
              <circle cx="5.7" cy="6" r="1.15" stroke="currentColor" stroke-width="1.2" />
              <path
                d="M3.2 11.8 6.4 8.7l2.2 2.1 2-2.2 2.2 3.2"
                stroke="currentColor"
                stroke-width="1.25"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="ctx-label">Export as PNG</span>
          </button>
        </template>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
.board-stage {
  position: relative;
  flex: 1;
  width: 100%;
  height: 100%;
  overflow: clip;
  user-select: none;
  touch-action: none;
  outline: none;
  background-color: var(--ae-bg-canvas);
  background-image: radial-gradient(
    circle,
    var(--ae-canvas-grid-dot, rgba(148, 163, 184, 0.14)) 0.9px,
    transparent 1.35px
  );
}

.board-stage--embedded {
  min-height: 220px;
}

.board-stage--embedded:not(.board-stage--active) {
  touch-action: pan-y;
}

.board-stage--embedded .board-zoom-pill {
  top: 8px;
  right: 8px;
}

.board-stage--embedded .board-selection-bar {
  top: 8px;
  left: 8px;
  max-width: calc(100% - 236px);
}

.board-stage--embedded .board-dock {
  bottom: 10px;
}

.board-stage--embedded .board-subbar {
  bottom: 68px;
}

.board-stage--embedded .board-empty-hint {
  max-width: 90%;
}

.board-stage--embedded .board-empty-hint__title {
  font-size: 13px;
}

.board-stage--embedded .board-empty-hint__sub {
  font-size: 11px;
}

.cursor-default { cursor: default; }
.cursor-grab { cursor: grab; }
.cursor-grabbing { cursor: grabbing; }
.cursor-crosshair { cursor: crosshair; }
.cursor-text { cursor: text; }
.cursor-copy { cursor: copy; }

.board-world {
  position: absolute;
  left: 0;
  top: 0;
  width: 0;
  height: 0;
  transform-origin: 0 0;
}

.board-svg-layer {
  position: absolute;
  overflow: visible;
  pointer-events: none;
  z-index: 4;
}

.svg-hit {
  pointer-events: stroke;
  cursor: pointer;
}

/* Section Frame */
.board-section {
  position: absolute;
  border-radius: 16px;
  border: 1.5px dashed;
  z-index: 1;
  transition: box-shadow 120ms ease, border-color 120ms ease;
}

.board-section--drop-target {
  border-style: solid;
  box-shadow: 0 0 0 2px var(--ae-accent-primary-soft), inset 0 0 0 1px var(--ae-accent-primary);
}

.board-node--capture-preview {
  box-shadow: 0 0 0 2px var(--ae-accent-primary), 0 0 0 5px var(--ae-accent-primary-soft);
}

.section-pill {
  position: absolute;
  top: -13px;
  left: 14px;
  z-index: 16;
  padding: 2px 10px;
  border-radius: 999px;
  color: #0b0f17;
  font-size: 11.5px;
  font-weight: 700;
  letter-spacing: 0.01em;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  min-height: 24px;
  box-shadow: 0 2px 8px rgba(0, 0, 0, 0.22);
}

.section-pill-count {
  font-size: 10px;
  font-weight: 700;
  padding: 0 5px;
  border-radius: 999px;
  background: rgba(11, 15, 23, 0.16);
  color: #0b0f17;
}

/* FigJam-Style Smart Alignment & Spacing Guides */
.board-snap-layer {
  position: absolute;
  overflow: visible;
  pointer-events: none;
  z-index: 18;
}

.snap-guide-line {
  stroke: #f43f5e;
  opacity: 0.92;
}

.snap-spacing-line {
  stroke: #f43f5e;
  opacity: 0.95;
}

.snap-spacing-pill-bg {
  fill: #f43f5e;
}

.snap-spacing-pill-text {
  fill: #ffffff;
  font-size: 10px;
  font-weight: 700;
  font-family: var(--ae-font-mono, ui-monospace, monospace);
}

.section-pill-input {
  border: none;
  background: transparent;
  color: inherit;
  font: inherit;
  outline: none;
  min-width: 72px;
  width: 140px;
}

/* Regular Nodes */
.board-node {
  position: absolute;
  z-index: 8;
}

.board-node--selected {
  outline: 2px solid var(--ae-accent-primary);
  outline-offset: 2px;
  border-radius: 12px;
}

.board-section.board-node--selected {
  border-radius: 16px;
}

.board-node--connect-src {
  outline: 2px dashed var(--ae-accent-primary);
  outline-offset: 4px;
  border-radius: 12px;
}

.board-node--connect-target:hover {
  outline: 2px solid var(--ae-emerald-fg);
  outline-offset: 4px;
  border-radius: 12px;
  cursor: pointer;
}

/* Sticky Note */
.sticky-card {
  width: 100%;
  height: 100%;
  border-radius: 12px;
  border: 1px solid;
  box-shadow:
    0 12px 26px -10px rgba(0, 0, 0, 0.42),
    0 2px 5px rgba(0, 0, 0, 0.16);
  display: flex;
  flex-direction: column;
  overflow: hidden;
  transition: box-shadow 140ms ease;
}

.sticky-card__bar {
  height: 5px;
  width: 100%;
  opacity: 0.65;
  flex-shrink: 0;
}

.sticky-text,
.sticky-textarea {
  flex: 1;
  width: 100%;
  height: 100%;
  padding: 12px 14px;
  font-family: var(--ae-font-sans);
  font-size: 14px;
  font-weight: 500;
  line-height: 1.48;
  white-space: pre-wrap;
  word-break: break-word;
  overflow: auto;
}

/* Shapes */
.shape-shell {
  position: relative;
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
}

.shape-svg {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  pointer-events: none;
  filter: drop-shadow(0 8px 18px rgba(0, 0, 0, 0.22));
}

.shape-content {
  position: relative;
  z-index: 2;
  width: 78%;
  max-height: 80%;
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
}

.shape-content--database {
  padding-top: 18px;
}

.shape-content--callout {
  padding-bottom: 14px;
}

.shape-content--document {
  padding-bottom: 10px;
}

.shape-content--cloud {
  width: 68%;
  padding-top: 8px;
}

.shape-content--parallelogram {
  width: 66%;
}

.shape-label,
.shape-textarea {
  width: 100%;
  color: var(--ae-text-primary);
  font-family: var(--ae-font-sans);
  font-size: 13.5px;
  font-weight: 600;
  line-height: 1.35;
  text-align: center;
  white-space: pre-wrap;
  word-break: break-word;
}

/* Clean Canvas Text */
.text-node-shell {
  width: 100%;
  height: 100%;
  padding: 4px 8px;
  border-radius: 8px;
  border: 1px solid transparent;
  transition: border-color 120ms ease, background-color 120ms ease;
}

.board-node--text:hover .text-node-shell {
  border-color: var(--ae-border-subtle);
  background: var(--ae-bg-hover);
}

.text-node-display,
.text-node-textarea {
  width: 100%;
  height: 100%;
  color: inherit;
  font-family: var(--ae-font-sans);
  font-size: 17px;
  font-weight: 600;
  letter-spacing: -0.02em;
  line-height: 1.38;
  white-space: pre-wrap;
  word-break: break-word;
}

.node-textarea {
  border: none;
  background: transparent;
  color: inherit;
  resize: none;
  outline: none;
  user-select: text;
}

.node-placeholder {
  opacity: 0.45;
}

/* Mermaid Diagram Card Node */
.mermaid-node-card,
.table-node-card,
.apiflow-node-card {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  border-radius: 12px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.24);
  overflow: hidden;
  transition: border-color 140ms ease, box-shadow 140ms ease;
}

.board-node--selected .mermaid-node-card,
.board-node--selected .table-node-card,
.board-node--selected .apiflow-node-card {
  border-color: var(--ae-accent-primary);
}

.table-node-body {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.mermaid-node-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 5px 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  flex-shrink: 0;
}

.mermaid-node-title {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  font-size: 10.5px;
  font-weight: 600;
  color: var(--ae-text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.mermaid-node-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex-shrink: 0;
}

.mermaid-node-toggle {
  height: 20px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
  transition: background 120ms ease, color 120ms ease, border-color 120ms ease;
}

.mermaid-node-toggle:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}

.mermaid-node-body {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: flex;
}

.mermaid-node-textarea {
  width: 100%;
  height: 100%;
  padding: 10px 12px;
  font-size: 12px;
  line-height: 1.5;
  color: var(--ae-text-primary);
  background: var(--ae-bg-sunken, var(--ae-bg-surface));
  overflow: auto;
}

/* Connector Midpoint Label Pill */
.connector-label-pill {
  position: absolute;
  z-index: 9;
  transform: translate(-50%, -50%);
  padding: 2px 9px;
  border-radius: 999px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  font-weight: 550;
  white-space: nowrap;
  cursor: pointer;
  box-shadow: 0 3px 10px rgba(0, 0, 0, 0.25);
}

.connector-label-pill--selected {
  border-color: var(--ae-accent-primary);
}

.connector-label-pill--empty {
  color: var(--ae-text-muted);
  border-style: dashed;
}

.connector-label-input {
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font: inherit;
  outline: none;
  width: 96px;
  text-align: center;
}

/* Full-Length Edge Resize Strips (single-axis scale) */
.resize-edge {
  position: absolute;
  z-index: 13;
  background: transparent;
}

.resize-edge::after {
  content: '';
  position: absolute;
  border-radius: 999px;
  background: var(--ae-accent-primary);
  opacity: 0;
  transition: opacity 110ms ease;
}

.resize-edge:hover::after {
  opacity: 0.72;
}

.resize-edge--n {
  top: -5px;
  left: 8px;
  right: 8px;
  height: 10px;
  cursor: ns-resize;
}

.resize-edge--n::after {
  left: 0;
  right: 0;
  top: 4px;
  height: 2px;
}

.resize-edge--s {
  bottom: -5px;
  left: 8px;
  right: 8px;
  height: 10px;
  cursor: ns-resize;
}

.resize-edge--s::after {
  left: 0;
  right: 0;
  bottom: 4px;
  height: 2px;
}

.resize-edge--w {
  left: -5px;
  top: 8px;
  bottom: 8px;
  width: 10px;
  cursor: ew-resize;
}

.resize-edge--w::after {
  top: 0;
  bottom: 0;
  left: 4px;
  width: 2px;
}

.resize-edge--e {
  right: -5px;
  top: 8px;
  bottom: 8px;
  width: 10px;
  cursor: ew-resize;
}

.resize-edge--e::after {
  top: 0;
  bottom: 0;
  right: 4px;
  width: 2px;
}

/* Corner Resize Handles */
.resize-handle {
  position: absolute;
  width: 10px;
  height: 10px;
  border-radius: 3px;
  background: var(--ae-bg-surface);
  border: 2px solid var(--ae-accent-primary);
  z-index: 15;
  box-shadow: 0 1px 4px rgba(0, 0, 0, 0.35);
}

.resize-handle--nw { top: -6px; left: -6px; cursor: nwse-resize; }
.resize-handle--ne { top: -6px; right: -6px; cursor: nesw-resize; }
.resize-handle--sw { bottom: -6px; left: -6px; cursor: nesw-resize; }
.resize-handle--se { bottom: -6px; right: -6px; cursor: nwse-resize; }

/* FigJam-Style Connector Anchor Hotspots on Node Edges */
.node-hotspot {
  position: absolute;
  width: 12px;
  height: 12px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 2px solid var(--ae-accent-primary);
  box-shadow: 0 2px 6px rgba(0, 0, 0, 0.28);
  z-index: 15;
  cursor: crosshair;
  transition: transform 110ms ease, background 110ms ease, box-shadow 110ms ease;
}

.node-hotspot--top { top: -6px; left: 50%; transform: translateX(-50%); }
.node-hotspot--bottom { bottom: -6px; left: 50%; transform: translateX(-50%); }
.node-hotspot--left { left: -6px; top: 50%; transform: translateY(-50%); }
.node-hotspot--right { right: -6px; top: 50%; transform: translateY(-50%); }

.node-hotspot:hover,
.node-hotspot--snap {
  background: var(--ae-accent-primary);
  box-shadow: 0 0 0 4px var(--ae-accent-primary-soft), 0 2px 8px rgba(0, 0, 0, 0.32);
}

.node-hotspot--top:hover,
.node-hotspot--top.node-hotspot--snap { transform: translateX(-50%) scale(1.28); }
.node-hotspot--bottom:hover,
.node-hotspot--bottom.node-hotspot--snap { transform: translateX(-50%) scale(1.28); }
.node-hotspot--left:hover,
.node-hotspot--left.node-hotspot--snap { transform: translateY(-50%) scale(1.28); }
.node-hotspot--right:hover,
.node-hotspot--right.node-hotspot--snap { transform: translateY(-50%) scale(1.28); }

/* Draggable Connector Start / End Handles */
.connector-endpoint-handle {
  position: absolute;
  width: 14px;
  height: 14px;
  margin-left: -7px;
  margin-top: -7px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 2.5px solid var(--ae-accent-primary);
  box-shadow: 0 2px 8px rgba(0, 0, 0, 0.35);
  z-index: 16;
  cursor: grab;
  transition: transform 100ms ease, background 100ms ease;
}

.connector-endpoint-handle:hover {
  transform: scale(1.25);
  background: var(--ae-accent-primary);
}

.connector-endpoint-handle:active {
  cursor: grabbing;
  transform: scale(1.3);
}

/* Marquee Box */
.marquee-box {
  position: absolute;
  z-index: 20;
  border: 1.5px solid var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  border-radius: 4px;
  pointer-events: none;
}

/* Live Dock Drag-and-Drop Ghost Preview */
.dock-drag-ghost {
  position: absolute;
  z-index: 25;
  pointer-events: none;
  border: 1.5px dashed;
  opacity: 0.82;
  display: flex;
  align-items: center;
  justify-content: center;
  box-shadow: 0 14px 30px -10px rgba(0, 0, 0, 0.45);
  transition: border-color 90ms ease;
}

.dock-drag-ghost__label {
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.03em;
  text-transform: uppercase;
  opacity: 0.85;
}

/* External Drag-and-Drop Reticle & Banner */
.board-drop-reticle {
  position: absolute;
  z-index: 24;
  width: 24px;
  height: 24px;
  margin-left: -12px;
  margin-top: -12px;
  border-radius: 999px;
  border: 2px solid var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  box-shadow: 0 0 0 6px color-mix(in srgb, var(--ae-accent-primary) 14%, transparent);
  pointer-events: none;
}

.board-drop-banner {
  position: absolute;
  top: 14px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 36;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 6px 14px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(18px) saturate(170%);
  -webkit-backdrop-filter: blur(18px) saturate(170%);
  border: 1px solid var(--ae-accent-border);
  box-shadow: var(--ae-shadow-popover);
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
  pointer-events: none;
}

.dock-tool--draggable {
  cursor: grab;
  touch-action: none;
}

.dock-tool--draggable:active {
  cursor: grabbing;
}

/* Empty State */
.board-empty-hint {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  pointer-events: none;
  text-align: center;
  padding: 24px 24px 68px;
}

.board-empty-hint__title {
  font-size: 16px;
  font-weight: 650;
  letter-spacing: -0.02em;
  color: var(--ae-text-secondary);
}

.board-empty-hint__sub {
  font-size: 12.5px;
  color: var(--ae-text-muted);
  max-width: 520px;
  line-height: 1.55;
}

.connector-hint-pill {
  position: absolute;
  top: 14px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 32;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 6px 14px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(18px) saturate(170%);
  -webkit-backdrop-filter: blur(18px) saturate(170%);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 500;
  box-shadow: var(--ae-shadow-popover);
  pointer-events: none;
}

/* Floating Selection-to-Session Action Bar */
.board-selection-bar {
  position: absolute;
  top: 14px;
  left: 14px;
  z-index: 35;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px 5px 12px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(22px) saturate(180%);
  -webkit-backdrop-filter: blur(22px) saturate(180%);
  border: 1px solid var(--ae-accent-border);
  box-shadow: var(--ae-shadow-popover);
  max-width: calc(100% - 260px);
  overflow-x: auto;
  scrollbar-width: none;
}

.board-selection-bar::-webkit-scrollbar {
  display: none;
}

.sel-count {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-secondary);
  white-space: nowrap;
}

.sel-swatches {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-left: 2px;
}

.sel-dir-group {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: 999px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.sel-dir-btn--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.swatch-dot {
  width: 15px;
  height: 15px;
  border-radius: 999px;
  border: 1.5px solid rgba(255, 255, 255, 0.35);
  cursor: pointer;
  padding: 0;
  transition: transform 110ms var(--ae-ease-spring), box-shadow 110ms ease;
}

.swatch-dot:hover {
  transform: scale(1.18);
}

.swatch-dot--lg {
  width: 18px;
  height: 18px;
}

.swatch-dot--active {
  box-shadow: 0 0 0 2px var(--ae-bg-surface), 0 0 0 4px var(--ae-accent-primary);
  transform: scale(1.08);
}

.dock-mini-action {
  width: 28px;
  height: 28px;
  border: none;
  border-radius: 999px;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.dock-mini-action:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.dock-mini-action--danger:hover {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.sel-secondary-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 30px;
  padding: 0 10px;
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 550;
  cursor: pointer;
  white-space: nowrap;
  transition:
    background-color var(--ae-duration-fast) ease,
    border-color var(--ae-duration-fast) ease;
}

.sel-secondary-btn:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-strong);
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
  color: var(--ae-text-inverse);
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

.sel-kbd--subtle {
  background: var(--ae-bg-hover);
  color: var(--ae-text-muted);
}

.sel-divider {
  width: 1px;
  height: 18px;
  background: var(--ae-border-default);
  flex-shrink: 0;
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

/* Top-Right Zoom Pill */
.board-zoom-pill {
  position: absolute;
  top: 14px;
  right: 14px;
  z-index: 30;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px 5px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(18px) saturate(170%);
  -webkit-backdrop-filter: blur(18px) saturate(170%);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-card);
}

.zoom-btn,
.zoom-readout,
.zoom-fit-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  height: 26px;
  border-radius: 999px;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  font-weight: 600;
}

.zoom-btn {
  width: 26px;
  font-size: 14px;
}

.zoom-readout {
  min-width: 44px;
  padding: 0 5px;
  font-size: 11px;
}

.zoom-fit-btn {
  padding: 0 9px;
  font-size: 11px;
}

.zoom-grid-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  height: 26px;
  padding: 0 9px;
  border-radius: 999px;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  font-size: 11px;
  font-weight: 600;
  transition: background-color 120ms ease, color 120ms ease;
}

.zoom-grid-btn--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.zoom-grid-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.zoom-grid-btn--active:hover {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.zoom-btn:hover:not(:disabled),
.zoom-readout:hover,
.zoom-fit-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.zoom-btn:disabled {
  opacity: 0.35;
  cursor: default;
}

.zoom-sep {
  width: 1px;
  height: 14px;
  background: var(--ae-border-default);
  margin: 0 2px;
}

/* Bottom Sub-bar (Swatches / Shape / Stroke Width) */
.board-subbar {
  position: absolute;
  bottom: 72px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 31;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  max-width: calc(100% - 16px);
  overflow-x: auto;
  padding: 6px 12px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(22px) saturate(180%);
  -webkit-backdrop-filter: blur(22px) saturate(180%);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
}

.subbar-group {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.subbar-shape-btn {
  width: 28px;
  height: 28px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.subbar-shape-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.subbar-shape-btn--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.pen-width-dot {
  border-radius: 999px;
  display: inline-block;
}

/* Bottom FigJam-Style Glassmorphic Tool Dock */
.board-dock {
  position: absolute;
  bottom: 16px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 32;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: calc(100% - 16px);
  overflow-x: auto;
  padding: 6px 8px;
  border-radius: 18px;
  background: var(--ae-bg-glass);
  backdrop-filter: blur(24px) saturate(185%);
  -webkit-backdrop-filter: blur(24px) saturate(185%);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
}

.dock-tool {
  position: relative;
  width: 40px;
  height: 38px;
  border: none;
  border-radius: 12px;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition:
    background-color var(--ae-duration-fast) ease,
    color var(--ae-duration-fast) ease,
    transform var(--ae-duration-instant) var(--ae-ease-spring);
}

.dock-tool:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  transform: translateY(-1px);
}

.dock-tool--active {
  background: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
  box-shadow: var(--ae-accent-glow);
}

.dock-tool--active:hover {
  background: var(--ae-accent-primary-hover);
  color: var(--ae-text-inverse);
}

.dock-kbd {
  position: absolute;
  right: 4px;
  bottom: 2px;
  font-size: 8.5px;
  font-weight: 700;
  opacity: 0.65;
  pointer-events: none;
}

.dock-sep {
  width: 1px;
  height: 22px;
  background: var(--ae-border-default);
  margin: 0 3px;
}

/* FigJam-Style Glassmorphic Context Menu */
.board-context-menu {
  position: absolute;
  z-index: 60;
  min-width: 228px;
  max-width: 274px;
  max-height: calc(100% - 20px);
  overflow-y: auto;
  padding: 5px;
  border-radius: 14px;
  background: var(--ae-bg-glass);
  backdrop-filter: blur(20px) saturate(185%);
  -webkit-backdrop-filter: blur(20px) saturate(185%);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 1px;
  color: var(--ae-text-primary);
  transform-origin: top left;
}

.ctx-header {
  padding: 4px 9px 5px;
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.02em;
  color: var(--ae-text-muted);
}

.ctx-item {
  width: 100%;
  height: 31px;
  padding: 0 9px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: var(--ae-font-sans);
  font-size: 12.5px;
  font-weight: 500;
  display: flex;
  align-items: center;
  gap: 9px;
  cursor: pointer;
  text-align: left;
  transition:
    background-color var(--ae-duration-fast) ease,
    color var(--ae-duration-fast) ease;
}

.ctx-item:hover:not(:disabled) {
  background: var(--ae-bg-hover);
}

.ctx-item:focus-visible {
  outline: 1.5px solid var(--ae-accent-primary);
  outline-offset: -1.5px;
}

.ctx-item:disabled {
  opacity: 0.38;
  cursor: not-allowed;
}

.ctx-item--accent {
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.ctx-item--accent:hover:not(:disabled) {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.ctx-item--accent .ctx-kbd {
  color: var(--ae-accent-primary);
  opacity: 0.82;
}

.ctx-item--danger {
  color: var(--ae-rose-fg);
}

.ctx-item--danger:hover:not(:disabled) {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.ctx-item--danger .ctx-kbd {
  color: var(--ae-rose-fg);
  opacity: 0.78;
}

.ctx-icon {
  width: 14px;
  height: 14px;
  flex-shrink: 0;
  opacity: 0.88;
}

.ctx-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ctx-kbd {
  font-size: 10.5px;
  font-weight: 500;
  color: var(--ae-text-muted);
  margin-left: 10px;
  flex-shrink: 0;
}

.ctx-sep {
  height: 1px;
  background: var(--ae-border-subtle);
  margin: 4px 6px;
}

.ctx-color-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 5px 9px;
}

.ctx-color-label {
  font-size: 11.5px;
  font-weight: 550;
  color: var(--ae-text-secondary);
}

.ctx-swatches {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.ctx-item-split {
  display: flex;
  align-items: center;
  gap: 4px;
  border-radius: 8px;
}

.ctx-item--split-main {
  flex: 1;
  min-width: 0;
  padding-right: 4px;
}

.ctx-shape-pills {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding-right: 4px;
}

.ctx-shape-pills--grid {
  display: grid;
  grid-template-columns: repeat(5, 22px);
  gap: 2px;
  padding: 2px 6px 4px;
}

.ctx-item-split:has(.ctx-shape-pills--grid) {
  flex-direction: column;
  align-items: stretch;
  gap: 2px;
}

.ctx-shape-pill {
  width: 22px;
  height: 22px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition:
    background-color var(--ae-duration-fast) ease,
    color var(--ae-duration-fast) ease;
}

.ctx-shape-pill:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ctx-menu-enter-active,
.ctx-menu-leave-active {
  transition:
    opacity 110ms ease,
    transform 120ms var(--ae-ease-spring);
}

.ctx-menu-leave-active {
  pointer-events: none;
}

.ctx-menu-enter-from,
.ctx-menu-leave-to {
  opacity: 0;
  transform: scale(0.96);
}

/* ---- Live Multiplayer Cursors, Selection Halos & Collaborator HUD ---- */
.remote-selection-halo {
  position: absolute;
  border: 1.75px solid var(--ae-accent-primary);
  border-radius: 12px;
  pointer-events: none;
  z-index: 44;
  transition:
    left 75ms linear,
    top 75ms linear,
    width 75ms linear,
    height 75ms linear;
}

.remote-selection-halo--dragging {
  border-style: dashed;
}

.remote-selection-tag {
  position: absolute;
  right: 0;
  top: -22px;
  transform-origin: bottom right;
  padding: 2px 7px;
  border-radius: 6px;
  font-size: 10.5px;
  font-weight: 600;
  line-height: 1.3;
  letter-spacing: 0.01em;
  white-space: nowrap;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.28);
}

.remote-cursor {
  position: absolute;
  left: 0;
  top: 0;
  transform-origin: 0 0;
  pointer-events: none;
  z-index: 60;
  display: inline-flex;
  align-items: flex-start;
  will-change: transform;
  transition: transform 75ms linear;
}

.remote-cursor__arrow {
  display: block;
  flex-shrink: 0;
  filter: drop-shadow(0 2px 4px rgba(0, 0, 0, 0.32));
}

.remote-cursor__pill {
  margin-left: 2px;
  margin-top: 12px;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 600;
  line-height: 1.35;
  letter-spacing: 0.01em;
  white-space: nowrap;
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.28);
}

.board-collab-hud {
  position: absolute;
  top: 12px;
  right: 12px;
  z-index: 32;
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  max-width: 320px;
  pointer-events: none;
}

.board-collab-hud--embedded {
  top: 8px;
  right: 8px;
}

.board-collab-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 9px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--ae-bg-elevated) 86%, transparent);
  border: 1px solid var(--ae-border-subtle);
  backdrop-filter: blur(12px);
  color: var(--ae-text-primary);
  font-size: 11px;
  font-weight: 500;
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.16);
}

.board-collab-chip__dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex-shrink: 0;
}

.board-collab-chip__name {
  max-width: 140px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>

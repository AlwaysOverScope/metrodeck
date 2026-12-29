<script setup lang="ts">
import { computed, nextTick, onActivated, onDeactivated, onMounted, onUnmounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { STATUS_META, useSpecFlowStore } from '@/stores/specflow';
import SfSidebar from '@/components/specflow/SfSidebar.vue';
import SfSpecEditor from '@/components/specflow/SfSpecEditor.vue';
import SfActivityFeed from '@/components/specflow/SfActivityFeed.vue';
import SfHistoryDrawer from '@/components/specflow/SfHistoryDrawer.vue';
import SfStatusIcon from '@/components/specflow/SfStatusIcon.vue';
import AeCanvasBoard from '@/components/AeCanvasBoard.vue';
import AePresentationDeck from '@/components/AePresentationDeck.vue';
import {
  exportBoardJsonToPdf,
  exportBoardJsonToPng,
  type BoardPdfExportResult,
  type BoardPngExportResult,
} from '@/utils/canvasPdfExport';
import { buildCanvasViewportKey } from '@/utils/canvasViewport';
import { exportMarkdownToPdf } from '@/utils/markdownPdfExport';
import {
  parsePresentationDeck,
  type PresentationMode,
} from '@/utils/presentationDeck';
import {
  exportPresentationToHtml,
  exportPresentationToPdf,
  exportPresentationToPptx,
  type DeckExportResult,
} from '@/utils/presentationExport';
import AeNoteDeleteModal from '@/components/AeNoteDeleteModal.vue';
import AeApprovalCard from '@/components/AeApprovalCard.vue';
import AeMarkdown from '@/components/AeMarkdown.vue';
import AeTmuxTerminal from '@/components/AeTmuxTerminal.vue';
import type { AgentRuntime, DecideApprovalRequest, NoteTreeEntry } from '@/types/protocol';
import { formatFolderSelectLabel, isInvalidFolderDropTarget, parentFolderOf } from '@/utils/folderTree';
import type { SpecFlowRoutingPolicy, SpecFlowStatus } from '@/types/specflow';
import { isAndroidNativeApp } from '@/services/androidBridge';
import { isLocalhostUrl } from '@/services/endpointRace';
import { useChatDraft } from '@/composables/useChatDraft';
import AeChatFeed from '@/components/AeChatFeed.vue';
import {
  correlateTranscript,
  parseUserMessageParts,
  trailingInterruptDivider,
} from '@/utils/chatMessage';
import type { SpecialChatMessage } from '@/utils/specialChatMessages';
import {
  copyTextWithToast,
  openContextMenu,
  type ContextMenuItem,
} from '@/composables/useContextMenu';
import { buildChatTurnMenu } from '@/utils/chatTurnMenu';
import { queueTrayHint } from '@/utils/queueHint';
import { sendProgress } from '@/utils/sendProgress';
import { resizeTextareaToContent } from '@/utils/composerResize';
import {
  canStartRecall,
  clampRecallCursor,
  DRAFT_CURSOR,
  moveRecallCursor,
  queueIndexForCursor,
  recallPositionLabel,
} from '@/utils/queueRecall';
import { resolveComposerCtrlCue, resolveSendNowTarget } from '@/utils/sendNowTarget';
import type { QueuedPromptItem } from '@/stores/app';
import { buildQueuedPromptNormSet, findQueueItemForText } from '@/utils/chatQueueDedup';

const router = useRouter();
const app = useAppStore();
const settings = useSettingsStore();
const sf = useSpecFlowStore();

const sidebarMode = ref<'specs' | 'agents'>('specs');
const mobileSidebarOpen = ref(false);
const activeSubView = ref<'doc' | 'context' | 'activity'>('doc');
const rawSourceMode = ref(false);
const activeCommentId = ref<string | null>(null);
const fullscreenCommentId = ref<string | null>(null);
const fullscreenReplyText = ref('');
const fullscreenMenuOpen = ref(false);
const overflowOpen = ref(false);
const ownerMenuOpen = ref(false);
const ownerMenuWrapEl = ref<HTMLElement | null>(null);
const exportMenuOpen = ref(false);
const exportMenuWrapEl = ref<HTMLElement | null>(null);
const isSpecFlowActive = ref(true);

const activeSpecOwnerId = computed(() => sf.getSpecOwnerId(sf.activeSpecPath));
const activeSpecOwnerAgent = computed(() => sf.getOwnerAgentForSpec(sf.activeSpecPath));

// Agents mode state
const selectedAgentId = ref<string | null>(null);
const agentCockpitTab = ref<'transcript' | 'terminal'>('transcript');
const agentSending = ref(false);

const agentComposerEl = ref<HTMLTextAreaElement | null>(null);

const selectedAgent = computed(() => {
  if (selectedAgentId.value) {
    const found = sf.projectAgents.find((a) => a.entity_id === selectedAgentId.value);
    if (found) return found;
  }
  return sf.projectAgents[0] ?? null;
});

/** Base the feed resolves image attachments against; empty on Android against a local daemon. */
const attachmentBaseUrl = computed(() =>
  isAndroidNativeApp() && isLocalhostUrl(settings.serverUrl)
    ? ''
    : settings.serverUrl.replace(/\/+$/, '')
);

// Drafts follow the agent, the way they do in Work: switch away mid-sentence and it is still
// there when you come back, and still there after a reload.
const recallCursor = ref(DRAFT_CURSOR);
const recallStashedDraft = ref('');
const isRecalling = computed(() => recallCursor.value > DRAFT_CURSOR);

const selectedAgentKey = computed(() => selectedAgent.value?.entity_id ?? null);
const { text: agentComposer, flush: flushAgentDraft, clear: clearAgentDraft } = useChatDraft(
  selectedAgentKey,
  // Paused during recall because the composer then holds a queued prompt, not a draft.
  {
    storagePrefix: 'ae_specflow_agent_draft',
    paused: () => isRecalling.value,
    collabProjectId: () => app.activeProject?.id ?? 'global',
  }
);

/** Live status for the selected agent, from the store rather than the possibly stale selection. */
const selectedAgentStatus = computed(() =>
  selectedAgent.value
    ? (app.agents.find((a) => a.entity_id === selectedAgent.value!.entity_id)?.status ?? null)
    : null
);

/** Work queues a follow-up rather than interrupting; match that so the button never lies. */
const selectedAgentBusy = computed(
  () => selectedAgentStatus.value === 'working' || selectedAgentStatus.value === 'provisioning'
);
/**
 * What the composer's send button should say. Disabling it was not enough on its own: a greyed
 * button with no motion reads as the app having stalled, which is the same complaint Work had.
 */
const agentSendProgress = computed(() =>
  sendProgress({ sending: agentSending.value, willQueue: selectedAgentBusy.value })
);

const AGENT_COMPOSER_MAX_HEIGHT_PX = 160;

function autoResizeAgentComposer() {
  const el = agentComposerEl.value;
  if (!el) return;
  resizeTextareaToContent(el, AGENT_COMPOSER_MAX_HEIGHT_PX);
}

watch(agentComposer, () => {
  void nextTick(autoResizeAgentComposer);
});

function onAgentComposerKeydown(e: KeyboardEvent) {
  const el = agentComposerEl.value;
  const plainKey = !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;

  // Up at the top of the composer walks back through the queued prompts to edit one in place,
  // the same as Work. Enter then saves that edit instead of sending a new message.
  if (e.key === 'ArrowUp' && plainKey && el) {
    if (
      isRecalling.value ||
      canStartRecall({
        value: el.value,
        selectionStart: el.selectionStart ?? 0,
        selectionEnd: el.selectionEnd ?? 0,
        queueLength: selectedAgentQueue.value.length,
      })
    ) {
      e.preventDefault();
      stepQueueRecall('older');
      return;
    }
  }

  if (e.key === 'ArrowDown' && plainKey && isRecalling.value && el) {
    // Only from the last line, so Down still moves the caret through a recalled multi-line prompt.
    if (!el.value.slice(el.selectionEnd ?? 0).includes('\n')) {
      e.preventDefault();
      stepQueueRecall('newer');
      return;
    }
  }

  if (e.key === 'Escape' && isRecalling.value) {
    e.preventDefault();
    e.stopPropagation();
    exitQueueRecall(true);
    return;
  }

  // Ctrl/Cmd+Enter sends past a running turn (composer text or first queued prompt); plain Enter sends; Shift+Enter is a newline.
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault();
    if (isRecalling.value) return void saveQueueRecallEdit();
    const target = resolveSendNowTarget({
      composerHasContent: Boolean(agentComposer.value.trim()),
      isRecalling: isRecalling.value,
      queued: selectedAgentQueue.value.map((q) => ({
        id: q.id,
        createdAt: q.created_at,
      })),
    });
    if (target.kind === 'composer') {
      void sendDirectAgentMessage(true);
      return;
    }
    if (target.kind === 'queued') {
      const item = selectedAgentQueue.value.find((q) => q.id === target.id);
      if (item) void sendQueuedNow(item);
    }
    return;
  }
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    if (isRecalling.value) return void saveQueueRecallEdit();
    void sendDirectAgentMessage(false);
  }
}

// Slide-over drawer & editor refs
const activeDrawer = ref<'inbox' | 'contracts' | 'memory' | 'routing' | 'history' | null>(null);
const specEditorRef = ref<InstanceType<typeof SfSpecEditor> | null>(null);
const canvasBoardRef = ref<InstanceType<typeof AeCanvasBoard> | null>(null);
const contextEditorRef = ref<InstanceType<typeof SfSpecEditor> | null>(null);
const newMemDomain = ref('Core & Backend');
const newMemItem = ref('');

const exportingMdPdf = ref(false);

async function handleExportActiveMarkdownPdf() {
  overflowOpen.value = false;
  if (!activeSpecPath.value || exportingMdPdf.value) return;
  exportingMdPdf.value = true;
  try {
    const isContext = activeSubView.value === 'context';
    const content = isContext ? sf.activeContextContent : sf.activeContent;
    const title = isContext
      ? `${activeBreadcrumb.value.title}.context`
      : activeBreadcrumb.value.title;
    const editorEl = isContext
      ? ((contextEditorRef.value?.$el as HTMLElement | undefined) ?? null)
      : ((specEditorRef.value?.$el as HTMLElement | undefined) ?? null);
    const res = await exportMarkdownToPdf(content, {
      title,
      theme: settings.resolvedExportThemeMode,
      preset: settings.exportThemePreset,
      editorContainerEl: editorEl,
    });
    app.notifyExportLanded('PDF', res, 'Note');
  } catch (err) {
    app.addToast(
      'danger',
      'PDF export failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    exportingMdPdf.value = false;
  }
}

const canvasSelectionCount = ref(0);
const presentationDeckRef = ref<InstanceType<typeof AePresentationDeck> | null>(null);
const activeBoardViewportKey = computed(() =>
  buildCanvasViewportKey(sf.projectId, sf.activeSpecPath)
);
const activeBoardModelValue = computed(() =>
  sf.activeContentLoadedPath === sf.activeSpecPath ? sf.activeContent : ''
);
const activeDeckModelValue = computed(() =>
  sf.activeContentLoadedPath === sf.activeSpecPath ? sf.activeContent : ''
);

async function handleExportActiveBoardSelectedPdf() {
  overflowOpen.value = false;
  exportMenuOpen.value = false;
  if (!activeSpecPath.value || !activeIsBoard.value || !canvasBoardRef.value) return;
  try {
    await canvasBoardRef.value.exportSelectedToPdf();
  } catch (err) {
    app.addToast(
      'danger',
      'PDF export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

async function handleExportActiveBoardSelectedPng() {
  overflowOpen.value = false;
  exportMenuOpen.value = false;
  if (!activeSpecPath.value || !activeIsBoard.value || !canvasBoardRef.value) return;
  try {
    await canvasBoardRef.value.exportSelectedToPng();
  } catch (err) {
    app.addToast(
      'danger',
      'PNG export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

async function handleExportActiveBoardPdf() {
  overflowOpen.value = false;
  exportMenuOpen.value = false;
  if (!activeSpecPath.value || !activeIsBoard.value) return;
  try {
    if (canvasBoardRef.value) {
      await canvasBoardRef.value.exportToPdf();
      return;
    }
    const res = await exportBoardJsonToPdf(
      sf.activeContent,
      activeBreadcrumb.value.title,
      settings.resolvedExportThemeMode,
      settings.exportThemePreset
    );
    app.notifyExportLanded('PDF', res);
  } catch (err) {
    app.addToast(
      'danger',
      'PDF export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

async function handleExportEntryPdf(entry: NoteTreeEntry) {
  try {
    if (sf.isDeckPath(entry.rel_path)) {
      if (sf.activeSpecPath === entry.rel_path && presentationDeckRef.value) {
        await presentationDeckRef.value.exportToPdf();
        return;
      }
      const raw =
        sf.activeSpecPath === entry.rel_path
          ? sf.activeContent
          : (await app.notesReadFile(entry.rel_path, sf.projectId)).content;
      const deck = parsePresentationDeck(raw, sf.displayNameForPath(entry.rel_path));
      const res = await exportPresentationToPdf(deck);
      app.notifyExportLanded('PDF', res, 'Presentation');
      return;
    }
    if (sf.isBoardPath(entry.rel_path)) {
      if (sf.activeSpecPath === entry.rel_path && canvasBoardRef.value) {
        await canvasBoardRef.value.exportToPdf();
        return;
      }
      const raw =
        sf.activeSpecPath === entry.rel_path
          ? sf.activeContent
          : (await app.notesReadFile(entry.rel_path, sf.projectId)).content;
      const res = await exportBoardJsonToPdf(
        raw,
        sf.displayNameForPath(entry.rel_path),
        settings.resolvedExportThemeMode,
        settings.exportThemePreset
      );
      app.notifyExportLanded('PDF', res);
      return;
    }
    const isActive = sf.activeSpecPath === entry.rel_path;
    const raw = isActive
      ? sf.activeContent
      : (await app.notesReadFile(entry.rel_path, sf.projectId)).content;
    const editorEl =
      isActive && activeSubView.value === 'doc'
        ? ((specEditorRef.value?.$el as HTMLElement | undefined) ?? null)
        : null;
    const res = await exportMarkdownToPdf(raw, {
      title: sf.displayNameForPath(entry.rel_path),
      theme: settings.resolvedExportThemeMode,
      preset: settings.exportThemePreset,
      editorContainerEl: editorEl,
    });
    app.notifyExportLanded('PDF', res, 'Note');
  } catch (err) {
    app.addToast(
      'danger',
      'PDF export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

function handleBoardExportedPdf(payload: BoardPdfExportResult) {
  app.notifyExportLanded('PDF', payload);
}

async function handleExportActiveBoardPng() {
  overflowOpen.value = false;
  exportMenuOpen.value = false;
  if (!activeSpecPath.value || !activeIsBoard.value) return;
  try {
    if (canvasBoardRef.value) {
      await canvasBoardRef.value.exportToPng();
      return;
    }
    const res = await exportBoardJsonToPng(
      sf.activeContent,
      activeBreadcrumb.value.title,
      settings.resolvedExportThemeMode,
      settings.exportThemePreset
    );
    app.notifyExportLanded('PNG', res);
  } catch (err) {
    app.addToast(
      'danger',
      'PNG export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

async function handleExportBoardEntryPng(entry: NoteTreeEntry) {
  if (!sf.isBoardPath(entry.rel_path)) return;
  try {
    if (sf.activeSpecPath === entry.rel_path && canvasBoardRef.value) {
      await canvasBoardRef.value.exportToPng();
      return;
    }
    const raw =
      sf.activeSpecPath === entry.rel_path
        ? sf.activeContent
        : (await app.notesReadFile(entry.rel_path, sf.projectId)).content;
    const res = await exportBoardJsonToPng(
      raw,
      sf.displayNameForPath(entry.rel_path),
      settings.resolvedExportThemeMode,
      settings.exportThemePreset
    );
    app.notifyExportLanded('PNG', res);
  } catch (err) {
    app.addToast(
      'danger',
      'PNG export failed',
      err instanceof Error ? err.message : String(err)
    );
  }
}

function handleBoardExportedPng(payload: BoardPngExportResult) {
  app.notifyExportLanded('PNG', payload);
}

function handleDeckExported(payload: {
  format: 'PPTX' | 'PDF' | 'HTML';
  result: DeckExportResult;
}) {
  app.notifyExportLanded(payload.format, payload.result, 'Presentation');
}

async function handleExportActiveDeck(format: 'pptx' | 'pdf' | 'html') {
  overflowOpen.value = false;
  exportMenuOpen.value = false;
  if (!activeSpecPath.value || !activeIsDeck.value) return;
  try {
    if (presentationDeckRef.value) {
      if (format === 'pptx') await presentationDeckRef.value.exportToPptx();
      else if (format === 'pdf') await presentationDeckRef.value.exportToPdf();
      else await presentationDeckRef.value.exportToHtml();
      return;
    }
    const deck = parsePresentationDeck(sf.activeContent, activeBreadcrumb.value.title);
    if (format === 'pptx') {
      app.notifyExportLanded('PPTX', await exportPresentationToPptx(deck), 'Presentation');
    } else if (format === 'pdf') {
      app.notifyExportLanded('PDF', await exportPresentationToPdf(deck), 'Presentation');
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

async function handleExportDeckEntry(entry: NoteTreeEntry, format: 'pptx' | 'html') {
  if (!sf.isDeckPath(entry.rel_path)) return;
  try {
    if (sf.activeSpecPath === entry.rel_path && presentationDeckRef.value) {
      if (format === 'pptx') await presentationDeckRef.value.exportToPptx();
      else await presentationDeckRef.value.exportToHtml();
      return;
    }
    const raw =
      sf.activeSpecPath === entry.rel_path
        ? sf.activeContent
        : (await app.notesReadFile(entry.rel_path, sf.projectId)).content;
    const deck = parsePresentationDeck(raw, sf.displayNameForPath(entry.rel_path));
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

function handleInsertInlineCanvas() {
  overflowOpen.value = false;
  if (activeSubView.value === 'context') {
    contextEditorRef.value?.insertInlineCanvas();
    return;
  }
  if (activeIsBoard.value) return;
  if (activeSubView.value !== 'doc') {
    activeSubView.value = 'doc';
    void nextTick(() => {
      specEditorRef.value?.insertInlineCanvas();
    });
    return;
  }
  specEditorRef.value?.insertInlineCanvas();
}

function handleInsertMermaidDiagram() {
  overflowOpen.value = false;
  if (activeSubView.value === 'context') {
    contextEditorRef.value?.insertMermaidDiagram();
    return;
  }
  if (activeIsBoard.value) return;
  if (activeSubView.value !== 'doc') {
    activeSubView.value = 'doc';
    void nextTick(() => {
      specEditorRef.value?.insertMermaidDiagram();
    });
    return;
  }
  specEditorRef.value?.insertMermaidDiagram();
}

// Modals (no window.prompt)
const quickAskOpen = ref(false);
const quickAskQuery = ref('');

const createModal = ref<{
  kind: 'note' | 'board' | 'deck' | 'folder' | 'comment';
  folder: string | null;
  value: string;
  deckMode?: PresentationMode;
} | null>(null);

const moveModalOpen = ref(false);
const moveTargetFolder = ref('');

const shipModal = ref<{
  ownedGlobs: string;
  verifyCmd: string;
} | null>(null);

const newAgentModal = ref<{
  name: string;
  runtime: AgentRuntime;
  role: string;
  infraId: string;
  transport: 'acp' | 'tmux';
  domain: string;
  specialty: string;
} | null>(null);

const activeSpecPath = computed(() => sf.activeSpecPath);
const activeContextPath = computed(() => sf.activeContextPath);
const activeHasContext = computed(() => sf.hasContextForSpec(activeSpecPath.value));
const activeIsBoard = computed(() => sf.isBoardPath(activeSpecPath.value));
const activeIsDeck = computed(() => sf.isDeckPath(activeSpecPath.value));
const historyTarget = computed<'doc' | 'context'>(() =>
  activeSubView.value === 'context' ? 'context' : 'doc'
);
const historyFilePath = computed<string | null>(() =>
  historyTarget.value === 'context' ? activeContextPath.value : activeSpecPath.value
);
const canUndoActive = computed(() => sf.canUndoPath(historyFilePath.value));
const canRedoActive = computed(() => sf.canRedoPath(historyFilePath.value));
const activeVersionCount = computed(() => sf.getVersionCount(historyFilePath.value));
const activeMeta = computed(() =>
  activeSpecPath.value ? sf.getSpecMeta(activeSpecPath.value) : null
);
const activeStatus = computed<SpecFlowStatus>(() =>
  activeSpecPath.value ? sf.getSpecStatus(activeSpecPath.value) : 'draft'
);
const activeBreadcrumb = computed(() => {
  const p = activeSpecPath.value;
  if (!p) return { folder: '', title: 'No Spec Selected' };
  const idx = p.lastIndexOf('/');
  const folder = idx >= 0 ? p.slice(0, idx) : '';
  return { folder, title: sf.displayNameForPath(p) };
});

const linkedAgents = computed(() =>
  activeSpecPath.value ? sf.getLinkedAgentsForSpec(activeSpecPath.value) : []
);

const linkedInteractivePrompts = computed(() =>
  linkedAgents.value
    .map((ag) => ({
      agent: ag,
      prompt: sf.transcriptsByAgent[ag.entity_id]?.interactive_prompt ?? null,
    }))
    .filter((item): item is { agent: typeof linkedAgents.value[number]; prompt: NonNullable<typeof item.prompt> } =>
      Boolean(item.prompt)
    )
);

const linkedPendingApprovals = computed(() => {
  if (!activeSpecPath.value) return [];
  const ids = new Set(linkedAgents.value.map((a) => a.entity_id));
  return app.pendingApprovals.filter(
    (ap) =>
      (ap.requester_entity_id && ids.has(ap.requester_entity_id)) ||
      (ap.target && ap.target.includes(activeSpecPath.value!))
  );
});

const fullscreenComment = computed(() => {
  if (!fullscreenCommentId.value || !activeMeta.value) return null;
  return activeMeta.value.comments.find((c) => c.id === fullscreenCommentId.value) ?? null;
});

const selectedAgentTranscript = computed(() =>
  selectedAgent.value ? sf.transcriptsByAgent[selectedAgent.value.entity_id] ?? null : null
);

/**
 * Prompts waiting behind the current turn.
 *
 * Only the server queue, which is the one SpecFlow can actually produce — Work additionally
 * folds in its offline outbox and optimistic local prompts, and that machinery (offline banner,
 * outbox drawer) does not exist in this pane. Adding it here would mean inventing UX for a state
 * this view cannot reach.
 */
const selectedAgentQueue = computed<QueuedPromptItem[]>(() => {
  const id = selectedAgent.value?.entity_id;
  return id ? app.agentQueues[id] ?? [] : [];
});

/**
 * The same turns Work builds, from the same correlator.
 *
 * SpecFlow was rendering each transcript message on its own, which dropped tool calls and
 * reasoning entirely and split one multi-step reply into several blocks.
 *
 * `queuedNorms` is the docked tray's contents, so a prompt still waiting to run shows once — in
 * the tray — instead of also appearing as a bubble in the stream.
 */
const selectedAgentFeedItems = computed(() => {
  const msgs = selectedAgentTranscript.value?.messages ?? [];
  if (msgs.length === 0) return [];
  const { items, trailingInterrupt } = correlateTranscript(msgs, {
    queuedNorms: buildQueuedPromptNormSet(selectedAgentQueue.value),
  });
  return trailingInterrupt ? [...items, trailingInterruptDivider(trailingInterrupt)] : items;
});

/**
 * Follow the newest message.
 *
 * SpecFlow had no scroll handling at all — no scrollTop, no scrollIntoView anywhere in the file
 * — so the transcript simply never moved as an agent replied. Driven off the observed size
 * rather than a timer, because `content-visibility: auto` on a turn reports a placeholder height
 * until the browser renders it, so a one-shot scroll lands short and the real bottom keeps moving
 * (the same trap fixed for Work in #42).
 */
const agentChatFeedRef = ref<InstanceType<typeof AeChatFeed> | null>(null);
const agentStreamEl = ref<HTMLElement | null>(null);
const agentStreamPinned = ref(true);
let agentStreamObserver: ResizeObserver | null = null;

function pinAgentStream() {
  const el = agentStreamEl.value;
  if (!el || !agentStreamPinned.value) return;
  const max = Math.max(0, el.scrollHeight - el.clientHeight);
  if (max - el.scrollTop > 1) el.scrollTop = max;
}

function onAgentStreamScroll() {
  const el = agentStreamEl.value;
  if (!el) return;
  // Scrolling up to read must stop the follow; returning to the bottom resumes it.
  agentStreamPinned.value = el.scrollHeight - el.clientHeight - el.scrollTop <= 24;
}

watch(agentStreamEl, (el) => {
  agentStreamObserver?.disconnect();
  agentStreamObserver = null;
  if (!el || typeof ResizeObserver === 'undefined') return;
  agentStreamObserver = new ResizeObserver(() => pinAgentStream());
  agentStreamObserver.observe(el);
});

// A new agent starts at its newest message rather than inheriting the last one's offset.
watch(selectedAgentKey, () => {
  agentStreamPinned.value = true;
  // An in-progress queue edit belongs to the agent it was opened on, not to whoever is next.
  cancelEditQueued();
  void nextTick(pinAgentStream);
});

watch(selectedAgentFeedItems, () => {
  void nextTick(pinAgentStream);
});

onUnmounted(() => {
  agentStreamObserver?.disconnect();
  agentStreamObserver = null;
});

const editingQueueId = ref<string | null>(null);
const editingQueueText = ref('');
const savingQueueEdit = ref(false);
const sendingQueueIds = ref<Set<string>>(new Set());

function findQueuedItemByText(text: string): QueuedPromptItem | null {
  return findQueueItemForText(text, selectedAgentQueue.value);
}

function startEditQueued(item: QueuedPromptItem) {
  if (sendingQueueIds.value.has(item.id)) return;
  editingQueueId.value = item.id;
  editingQueueText.value = item.prompt;
}

function cancelEditQueued() {
  editingQueueId.value = null;
  editingQueueText.value = '';
}

async function saveEditQueued(item: QueuedPromptItem) {
  const id = selectedAgent.value?.entity_id;
  const next = editingQueueText.value.trim();
  if (!next || savingQueueEdit.value) return;
  if (!id || next === item.prompt) {
    cancelEditQueued();
    return;
  }
  savingQueueEdit.value = true;
  try {
    await app.updateAgentQueuedPrompt(id, item.id, next);
    cancelEditQueued();
  } catch (err) {
    // Leave the editor open with the text intact — retyping a long follow-up because a request
    // blipped is exactly the kind of loss this pane used to cause.
    app.addToast(
      'danger',
      'Could not edit queued message',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    savingQueueEdit.value = false;
  }
}

async function revokeQueued(item: QueuedPromptItem) {
  const id = selectedAgent.value?.entity_id;
  if (!id || sendingQueueIds.value.has(item.id)) return;
  if (editingQueueId.value === item.id) cancelEditQueued();
  try {
    await app.deleteQueuedPrompt(id, item.id);
  } catch (err) {
    app.addToast(
      'danger',
      'Could not revoke queued message',
      err instanceof Error ? err.message : String(err)
    );
  }
}

/** Interrupt the current turn and run this queued prompt immediately. */
async function sendQueuedNow(item: QueuedPromptItem) {
  const id = selectedAgent.value?.entity_id;
  if (!id || sendingQueueIds.value.has(item.id)) return;
  if (editingQueueId.value === item.id) cancelEditQueued();
  sendingQueueIds.value = new Set(sendingQueueIds.value).add(item.id);
  try {
    await app.sendQueuedPromptNow(id, item.id);
  } catch (err) {
    app.addToast(
      'danger',
      'Could not send queued message',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    const next = new Set(sendingQueueIds.value);
    next.delete(item.id);
    sendingQueueIds.value = next;
  }
}

/**
 * Walking back through queued prompts from the composer with Up, as in Work.
 *
 * Saving keeps the prompt's place in the running order: pulling it out and re-queueing it would
 * send it to the back of the queue.
 */
const recalledQueueItem = computed(() => {
  const index = queueIndexForCursor(recallCursor.value, selectedAgentQueue.value.length);
  return index === null ? null : (selectedAgentQueue.value[index] ?? null);
});
const recallLabel = computed(() =>
  recallPositionLabel(recallCursor.value, selectedAgentQueue.value.length)
);

function exitQueueRecall(restoreDraft: boolean) {
  if (!isRecalling.value) return;
  recallCursor.value = DRAFT_CURSOR;
  if (restoreDraft) agentComposer.value = recallStashedDraft.value;
  recallStashedDraft.value = '';
  void nextTick(() => {
    autoResizeAgentComposer();
    agentComposerEl.value?.focus();
  });
}

function stepQueueRecall(direction: 'older' | 'newer') {
  const queue = selectedAgentQueue.value;
  if (!isRecalling.value) recallStashedDraft.value = agentComposer.value;
  const next = moveRecallCursor(recallCursor.value, direction, queue.length);
  if (next === recallCursor.value) return;
  recallCursor.value = next;
  if (next === DRAFT_CURSOR) {
    exitQueueRecall(true);
    return;
  }
  const index = queueIndexForCursor(next, queue.length);
  agentComposer.value = index === null ? '' : (queue[index]?.prompt ?? '');
  void nextTick(() => {
    autoResizeAgentComposer();
    // Caret at the top so another Up keeps walking back rather than moving within the text.
    agentComposerEl.value?.setSelectionRange(0, 0);
  });
}

async function saveQueueRecallEdit() {
  const item = recalledQueueItem.value;
  const next = agentComposer.value.trim();
  if (!item) {
    exitQueueRecall(false);
    return;
  }
  if (!next) {
    // Clearing the composer is a request to drop the prompt, not to queue an empty one.
    await revokeQueued(item);
    exitQueueRecall(true);
    return;
  }
  if (next !== item.prompt) {
    editingQueueText.value = next;
    await saveEditQueued(item);
  }
  exitQueueRecall(true);
}

// A prompt can drain or be revoked mid-edit; never silently retarget the edit at another message.
watch(
  () => selectedAgentQueue.value.length,
  (length) => {
    if (!isRecalling.value) return;
    const clamped = clampRecallCursor(recallCursor.value, length);
    if (clamped === recallCursor.value) return;
    if (clamped === DRAFT_CURSOR) exitQueueRecall(true);
    else recallCursor.value = clamped;
  }
);

/** Right-click a turn: copy it, quote it into the composer, or jump to the session in Work. */
function openAgentTurnContextMenu(
  ev: MouseEvent,
  item: {
    id: string;
    role: string;
    text: string;
    queued?: boolean;
    images?: string[];
    calls?: unknown[];
    thoughts?: unknown[];
    specialMessage?: SpecialChatMessage;
  }
) {
  const sel = typeof window !== 'undefined' ? window.getSelection()?.toString().trim() : '';
  if (sel) return;
  const agentId = selectedAgent.value?.entity_id;
  const menu = buildChatTurnMenu<QueuedPromptItem>(item, {
    agentLabel: selectedAgentRuntimeLabel.value,
    userText: (t) => parseUserMessageParts(t.text, t.images, attachmentBaseUrl.value).text,
    copy: (text, label) => void copyTextWithToast(text, label, app.addToast),
    composer: {
      get: () => agentComposer.value,
      set: (next) => {
        agentComposer.value = next;
        void nextTick(autoResizeAgentComposer);
      },
    },
    isActivityExpanded: (id) => Boolean(agentChatFeedRef.value?.isActivityExpanded(id)),
    toggleActivity: (id) => agentChatFeedRef.value?.toggleActivityGroup(id),
    findQueued: findQueuedItemByText,
    editQueued: startEditQueued,
    revokeQueued: revokeQueued,
    extraItems: agentId
      ? [
          {
            id: 'open-in-work',
            label: 'Open Session in Work',
            icon: 'external',
            action: () => openAgentInWork(agentId),
          },
        ]
      : [],
  });
  if (!menu) return;
  openContextMenu(ev, menu);
}

const selectedAgentRuntimeLabel = computed(() =>
  selectedAgent.value ? sf.agentDisplayName(selectedAgent.value) : 'agent'
);

const selectedAgentApprovals = computed(() => {
  if (!selectedAgent.value) return [];
  return app.pendingApprovals.filter(
    (a) => a.requester_entity_id === selectedAgent.value!.entity_id
  );
});

const selectedAgentMeta = computed(() => {
  if (!selectedAgent.value) return null;
  const id = selectedAgent.value.entity_id;
  if (!sf.state.agent_meta[id]) {
    sf.state.agent_meta[id] = { domain: 'General', specialty: '', auto_route: true };
  }
  return sf.state.agent_meta[id];
});

const folderOptions = computed(() => {
  const dirs = sf.notesTree
    .filter((e) => e.kind === 'folder')
    .map((e) => e.rel_path)
    .sort();
  return ['', ...dirs];
});

const allTeamInteractivePrompts = computed(() =>
  sf.projectAgents
    .map((ag) => ({
      agent: ag,
      prompt: sf.transcriptsByAgent[ag.entity_id]?.interactive_prompt ?? null,
    }))
    .filter((x): x is { agent: typeof sf.projectAgents[number]; prompt: NonNullable<typeof x.prompt> } =>
      Boolean(x.prompt)
    )
);

watch(selectedAgent, (ag) => {
  if (!isSpecFlowActive.value) return;
  if (ag) {
    selectedAgentId.value = ag.entity_id;
    void sf.refreshAgentTranscript(ag.entity_id);
  }
});

watch(activeSpecPath, () => {
  fullscreenCommentId.value = null;
  activeCommentId.value = null;
  overflowOpen.value = false;
  ownerMenuOpen.value = false;
  exportMenuOpen.value = false;
});

function handleOwnerOutsidePointer(ev: MouseEvent) {
  const target = ev.target as Node | null;
  if (ownerMenuOpen.value && ownerMenuWrapEl.value && target && !ownerMenuWrapEl.value.contains(target)) {
    ownerMenuOpen.value = false;
  }
  if (exportMenuOpen.value && exportMenuWrapEl.value && target && !exportMenuWrapEl.value.contains(target)) {
    exportMenuOpen.value = false;
  }
}

function selectActiveDocOwner(agentId: string | null) {
  if (!activeSpecPath.value) return;
  sf.setSpecOwner(activeSpecPath.value, agentId);
  ownerMenuOpen.value = false;
}

function isNonEditorInput(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.classList.contains('sf-block-input') || target.classList.contains('sf-raw-source')) {
    return false;
  }
  const tag = target.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable;
}

const sfCtrlHeld = ref(false);

const sfComposerCtrlCue = computed(() =>
  resolveComposerCtrlCue({
    ctrlHeld: sfCtrlHeld.value && sidebarMode.value === 'agents',
    isSessionBusy: selectedAgentBusy.value,
    composerHasContent: Boolean(agentComposer.value.trim()),
    isRecalling: isRecalling.value,
    queued: selectedAgentQueue.value.map((q) => ({
      id: q.id,
      createdAt: q.created_at,
    })),
  })
);

function handleAgentComposerSubmit() {
  if (isRecalling.value) {
    void saveQueueRecallEdit();
    return;
  }
  const cue = sfComposerCtrlCue.value;
  if (cue.forceShowSubmitForQueued && cue.target.kind === 'queued') {
    const targetId = cue.target.id;
    const item = selectedAgentQueue.value.find((q) => q.id === targetId);
    if (item) {
      void sendQueuedNow(item);
      return;
    }
  }
  if (cue.armed && cue.target.kind === 'composer') {
    void sendDirectAgentMessage(true);
    return;
  }
  void sendDirectAgentMessage(false);
}

function handleKeydown(ev: KeyboardEvent) {
  if (!isSpecFlowActive.value) return;
  if (ev.ctrlKey || ev.metaKey || ev.key === 'Control' || ev.key === 'Meta') {
    sfCtrlHeld.value = true;
  }
  const isMod = ev.metaKey || ev.ctrlKey;
  if (isMod && ev.key.toLowerCase() === 'k') {
    ev.preventDefault();
    quickAskOpen.value = !quickAskOpen.value;
    return;
  }
  const canvasOwnsHistory =
    activeIsBoard.value ||
    Boolean(document.querySelector('.ae-ed-canvas-modal, .board-stage--active'));
  if (
    isMod &&
    !ev.altKey &&
    !canvasOwnsHistory &&
    sidebarMode.value === 'specs' &&
    activeSpecPath.value &&
    activeSubView.value !== 'activity' &&
    !fullscreenCommentId.value &&
    !quickAskOpen.value &&
    !createModal.value &&
    !moveModalOpen.value &&
    !shipModal.value &&
    !newAgentModal.value &&
    !isNonEditorInput(ev.target)
  ) {
    const key = ev.key.toLowerCase();
    if (key === 'z') {
      ev.preventDefault();
      if (ev.shiftKey) void handleRedoActive();
      else void handleUndoActive();
      return;
    }
    if (key === 'y' && !ev.shiftKey) {
      ev.preventDefault();
      void handleRedoActive();
      return;
    }
  }
  if (ev.key === 'Escape') {
    if (quickAskOpen.value) quickAskOpen.value = false;
    else if (createModal.value) createModal.value = null;
    else if (moveModalOpen.value) moveModalOpen.value = false;
    else if (shipModal.value) shipModal.value = null;
    else if (newAgentModal.value) newAgentModal.value = null;
    else if (ownerMenuOpen.value) ownerMenuOpen.value = false;
    else if (exportMenuOpen.value) exportMenuOpen.value = false;
    else if (overflowOpen.value) overflowOpen.value = false;
    else if (fullscreenCommentId.value) fullscreenCommentId.value = null;
    else if (activeDrawer.value) activeDrawer.value = null;
  }
}

async function handleUndoActive() {
  const ok = await sf.undoTarget(historyTarget.value);
  if (ok && activeDrawer.value === 'history' && historyFilePath.value) {
    setTimeout(() => {
      if (historyFilePath.value) void sf.fetchHistoryForPath(historyFilePath.value);
    }, 650);
  }
}

async function handleRedoActive() {
  const ok = await sf.redoTarget(historyTarget.value);
  if (ok && activeDrawer.value === 'history' && historyFilePath.value) {
    setTimeout(() => {
      if (historyFilePath.value) void sf.fetchHistoryForPath(historyFilePath.value);
    }, 650);
  }
}

function handleKeyup(ev: KeyboardEvent) {
  sfCtrlHeld.value = Boolean(ev.ctrlKey || ev.metaKey);
}

function handleSpecFlowWindowBlur() {
  sfCtrlHeld.value = false;
}

onMounted(async () => {
  isSpecFlowActive.value = true;
  window.addEventListener('keydown', handleKeydown);
  document.addEventListener('mousedown', handleOwnerOutsidePointer);
  window.addEventListener('keyup', handleKeyup);
  window.addEventListener('blur', handleSpecFlowWindowBlur);
  await sf.loadProject();
  sf.startBackgroundSync();
  if (!selectedAgentId.value && sf.projectAgents[0]) {
    selectedAgentId.value = sf.projectAgents[0].entity_id;
  }
});

watch(
  () => sf.projectId,
  (nextPid, prevPid) => {
    if (nextPid !== prevPid) {
      activeSubView.value = 'doc';
    }
  }
);

onActivated(() => {
  isSpecFlowActive.value = true;
  sf.startBackgroundSync();
  const remembered = settings.getRememberedProjectNote(sf.projectId);
  if (sf.notesTree.length === 0 || !sf.activeSpecPath) {
    void sf.loadProject();
  } else if (
    remembered &&
    remembered !== sf.activeSpecPath &&
    sf.notesTree.some((e) => e.kind === 'file' && e.rel_path === remembered)
  ) {
    void sf.openSpec(remembered);
  } else {
    void sf.refreshNotesTree();
  }
  if (selectedAgent.value) {
    void sf.refreshAgentTranscript(selectedAgent.value.entity_id);
  }
});

onDeactivated(() => {
  isSpecFlowActive.value = false;
  ownerMenuOpen.value = false;
  overflowOpen.value = false;
  sfCtrlHeld.value = false;
  sf.stopBackgroundSync();
  void sf.flushActiveContent();
  void sf.flushActiveContext();
});

onUnmounted(() => {
  isSpecFlowActive.value = false;
  sfCtrlHeld.value = false;
  window.removeEventListener('keydown', handleKeydown);
  window.removeEventListener('keyup', handleKeyup);
  window.removeEventListener('blur', handleSpecFlowWindowBlur);
  document.removeEventListener('mousedown', handleOwnerOutsidePointer);
  sf.stopBackgroundSync();
  void sf.flushActiveContent();
  void sf.flushActiveContext();
});

function handleSelectSpec(relPath: string) {
  sidebarMode.value = 'specs';
  fullscreenCommentId.value = null;
  mobileSidebarOpen.value = false;
  void sf.openSpec(relPath);
}

function handleSelectSpecContext(relPath: string) {
  sidebarMode.value = 'specs';
  activeSubView.value = 'context';
  fullscreenCommentId.value = null;
  mobileSidebarOpen.value = false;
  void sf.openSpec(relPath);
}

function handleSelectSpecActivity(relPath: string) {
  sidebarMode.value = 'specs';
  activeSubView.value = 'activity';
  fullscreenCommentId.value = null;
  mobileSidebarOpen.value = false;
  void sf.openSpec(relPath);
}

function handleSelectAgent(agentId: string) {
  selectedAgentId.value = agentId;
  sidebarMode.value = 'agents';
  mobileSidebarOpen.value = false;
  void sf.refreshAgentTranscript(agentId);
}

function toggleDrawer(drawer: 'inbox' | 'contracts' | 'memory' | 'routing' | 'history') {
  activeDrawer.value = activeDrawer.value === drawer ? null : drawer;
}

const activeSpecTask = computed(() => sf.getActiveTaskForSpec(activeSpecPath.value));
const activeSpecQueuePos = computed(() => sf.getQueuePositionForSpec(activeSpecPath.value));

const exploreButtonLabel = computed(() => {
  if (sf.exploringPath === activeSpecPath.value) return 'Exploring…';
  const t = activeSpecTask.value;
  if (t) {
    if (t.status === 'waiting_for_user') return 'Waiting on you';
    if (t.status === 'stalled') return 'Stalled';
    return 'Exploring…';
  }
  if (activeSpecQueuePos.value > 0) return `Queued #${activeSpecQueuePos.value}`;
  return 'Explore';
});

async function handleExplore() {
  if (!activeSpecPath.value) return;
  if (activeSpecTask.value || activeSpecQueuePos.value > 0) {
    activeSubView.value = 'activity';
    return;
  }
  await sf.runExplore(activeSpecPath.value);
}

async function handleCreateSubmit() {
  const m = createModal.value;
  if (!m) return;
  const val = m.value.trim();
  if (!val) return;
  createModal.value = null;

  if (m.kind === 'note') {
    await sf.createSpecFile(val, { folder: m.folder, isBoard: false });
    sidebarMode.value = 'specs';
    activeSubView.value = 'doc';
  } else if (m.kind === 'board') {
    await sf.createSpecFile(val, { folder: m.folder, isBoard: true });
    sidebarMode.value = 'specs';
    activeSubView.value = 'doc';
  } else if (m.kind === 'deck') {
    await sf.createSpecFile(val, {
      folder: m.folder,
      isDeck: true,
      deckMode: m.deckMode ?? 'slides',
    });
    sidebarMode.value = 'specs';
    activeSubView.value = 'doc';
  } else if (m.kind === 'folder') {
    await sf.createFolder(val, m.folder);
  } else if (m.kind === 'comment' && activeSpecPath.value) {
    const created = await sf.openCommentCard(activeSpecPath.value, { text: val });
    if (created) activeCommentId.value = created.id;
  }
}

async function handleCreateComment(payload: {
  text: string;
  quoteExact?: string | null;
  lineHint?: number | null;
}) {
  if (!activeSpecPath.value) return;
  const created = await sf.openCommentCard(activeSpecPath.value, payload);
  if (created) activeCommentId.value = created.id;
}

async function handleReplyComment(payload: { commentId: string; text: string }) {
  if (!activeSpecPath.value) return;
  await sf.replyToCommentCard(activeSpecPath.value, payload.commentId, payload.text);
}

async function handleFullscreenReply() {
  if (!activeSpecPath.value || !fullscreenCommentId.value) return;
  const txt = fullscreenReplyText.value.trim();
  if (!txt) return;
  fullscreenReplyText.value = '';
  await sf.replyToCommentCard(activeSpecPath.value, fullscreenCommentId.value, txt);
}

async function handleCloseCommentManual(commentId: string) {
  if (!activeSpecPath.value) return;
  fullscreenMenuOpen.value = false;
  await sf.closeCommentCardManually(activeSpecPath.value, commentId);
  if (fullscreenCommentId.value === commentId) {
    fullscreenCommentId.value = null;
  }
}

async function handleBottomNotePrompt(text: string) {
  if (!activeSpecPath.value) return;
  await sf.dispatchPromptForSpec(activeSpecPath.value, text, { intent: 'build' });
}

async function handleCanvasDispatch(payload: {
  excerpt: string;
  preferredRuntime?: 'claude' | 'agy' | 'codex';
}) {
  if (!activeSpecPath.value) return;
  await sf.dispatchPromptForSpec(
    activeSpecPath.value,
    `Spatial Canvas selection from "${activeSpecPath.value}":\n${payload.excerpt}`,
    { intent: 'build', label: 'Canvas selection' }
  );
}

function handleOpenWikilink(targetName: string) {
  const needle = targetName.trim().toLowerCase();
  const match = sf.notesTree.find(
    (e) =>
      e.kind === 'file' &&
      (sf.displayNameForPath(e.rel_path).toLowerCase() === needle ||
        e.name.toLowerCase() === needle)
  );
  if (match) {
    handleSelectSpec(match.rel_path);
  } else {
    void sf.createSpecFile(targetName.trim(), { isBoard: false });
  }
}

const moveEntryTarget = ref<NoteTreeEntry | null>(null);

const moveFolderOptions = computed(() => {
  const entry = moveEntryTarget.value;
  if (!entry || entry.kind !== 'folder') return folderOptions.value;
  return folderOptions.value.filter(
    (f) => f === '' || (f !== entry.rel_path && !f.startsWith(`${entry.rel_path}/`))
  );
});

function openMoveEntryModal(entry: NoteTreeEntry) {
  moveEntryTarget.value = entry;
  moveTargetFolder.value = parentFolderOf(entry.rel_path);
  moveModalOpen.value = true;
}

async function handleMoveConfirm() {
  const sourcePath = moveEntryTarget.value?.rel_path || activeSpecPath.value;
  const sourceKind = moveEntryTarget.value?.kind === 'folder' ? 'folder' : 'file';
  moveModalOpen.value = false;
  moveEntryTarget.value = null;
  if (!sourcePath) return;
  if (isInvalidFolderDropTarget(sourcePath, sourceKind, moveTargetFolder.value)) return;
  await sf.moveSpecToFolder(sourcePath, moveTargetFolder.value);
}

function openShipModal() {
  overflowOpen.value = false;
  if (!activeSpecPath.value || !activeMeta.value) return;
  shipModal.value = {
    ownedGlobs: activeMeta.value.owned_globs || '',
    verifyCmd:
      activeMeta.value.verify_cmd ||
      activeMeta.value.deterministic_tests.map((t) => t.cmd).slice(0, 2).join(' && '),
  };
}

function confirmShipContract() {
  if (!activeSpecPath.value || !shipModal.value) return;
  sf.archiveAsContract(activeSpecPath.value, {
    ownedGlobs: shipModal.value.ownedGlobs.trim() || undefined,
    verifyCmd: shipModal.value.verifyCmd.trim() || undefined,
  });
  shipModal.value = null;
}

const pendingDeleteSpec = ref<{ rel_path: string; name: string; kind: 'file' | 'folder' } | null>(
  null
);
const deletingSpec = ref(false);
const deleteSpecError = ref('');

function handleDeleteActiveSpec() {
  overflowOpen.value = false;
  if (!activeSpecPath.value) return;
  const match = sf.notesTree.find((e) => e.rel_path === activeSpecPath.value);
  const name = match?.name || activeSpecPath.value.split('/').pop() || activeSpecPath.value;
  deleteSpecError.value = '';
  pendingDeleteSpec.value = {
    rel_path: activeSpecPath.value,
    name,
    kind: match?.kind === 'folder' ? 'folder' : 'file',
  };
}

function handleRequestDeleteEntry(entry: NoteTreeEntry) {
  deleteSpecError.value = '';
  pendingDeleteSpec.value = {
    rel_path: entry.rel_path,
    name: entry.name,
    kind: entry.kind === 'folder' ? 'folder' : 'file',
  };
}

function cancelDeleteActiveSpec() {
  if (deletingSpec.value) return;
  pendingDeleteSpec.value = null;
  deleteSpecError.value = '';
}

async function confirmDeleteActiveSpec() {
  const target = pendingDeleteSpec.value;
  if (!target || deletingSpec.value) return;
  deletingSpec.value = true;
  deleteSpecError.value = '';
  try {
    await sf.deleteSpecEntry(target.rel_path);
    pendingDeleteSpec.value = null;
  } catch (err) {
    deleteSpecError.value = err instanceof Error ? err.message : String(err);
  } finally {
    deletingSpec.value = false;
  }
}

function openNewAgentModal() {
  newAgentModal.value = {
    name: '',
    runtime: 'agy',
    role: 'Spec Engineer',
    infraId: app.activeProject?.default_infra_id || '',
    transport: settings.useAcpMode ? 'acp' : 'tmux',
    domain: 'Core & Backend',
    specialty: '',
  };
}

async function confirmNewAgent() {
  const m = newAgentModal.value;
  if (!m || !m.name.trim()) return;
  const spawned = await app.spawnAgentDirect({
    name: m.name.trim(),
    runtime: m.runtime,
    role: m.role.trim() || 'Spec Engineer',
    project_id: sf.projectId,
    infra_id: m.infraId || null,
    transport: m.transport,
  });
  sf.state.agent_meta[spawned.entity_id] = {
    domain: m.domain.trim() || 'General',
    specialty: m.specialty.trim(),
    auto_route: true,
  };
  sf.scheduleSaveState();
  newAgentModal.value = null;
  handleSelectAgent(spawned.entity_id);
}

async function sendDirectAgentMessage(immediate = false) {
  const ag = selectedAgent.value;
  const txt = agentComposer.value.trim();
  if (!ag || !txt || agentSending.value) return;
  agentSending.value = true;
  try {
    await app.promptAgent(ag.entity_id, {
      prompt: txt,
      source: 'specflow_agent_cockpit',
      // Work's Ctrl+Enter cuts ahead of a running turn; without this the two composers would
      // take the same keystroke and do different things.
      metadata: immediate ? { immediate: 'true' } : undefined,
    });
    clearAgentDraft();
    void nextTick(autoResizeAgentComposer);
    void sf.refreshAgentTranscript(ag.entity_id);
  } finally {
    agentSending.value = false;
  }
}

function openAgentInWork(agentId: string) {
  void router.push({ path: '/', query: { session: agentId } });
}

async function handleApprovalDecide(payload: {
  approvalId: string;
  decision: DecideApprovalRequest;
}) {
  await app.decideApproval(payload.approvalId, payload.decision);
}

async function handleInteractiveChoice(
  agentId: string,
  decision: 'allow_once' | 'allow_always' | 'deny',
  optionIndex?: number
) {
  await app.respondAgentApproval(agentId, {
    decision,
    always_allow: decision === 'allow_always',
    option_index: optionIndex ?? null,
  });
  await sf.refreshAgentTranscript(agentId);
}

async function submitQuickAsk() {
  const q = quickAskQuery.value.trim();
  if (!q) return;
  quickAskQuery.value = '';
  await sf.runQuickAsk(q);
}

async function promoteQuickAskToNote(q: string, a: string) {
  quickAskOpen.value = false;
  const title = q.slice(0, 44).replace(/[^a-zA-Z0-9 _-]+/g, '').trim() || 'Quick-Ask-Note';
  await sf.createSpecFile(title, {
    isBoard: false,
    initialContent: `# ${title}\n\n> Quick Ask: ${q}\n\n${a}\n\n- [ ] Follow up with team\n`,
  });
  sidebarMode.value = 'specs';
  activeSubView.value = 'doc';
}

async function addMemoryEntry() {
  const item = newMemItem.value.trim();
  if (!item) return;
  newMemItem.value = '';
  await sf.saveMemoryItem(newMemDomain.value, item);
}

async function verifyArchivedContract(path: string, verifyCmd?: string | null) {
  await sf.dispatchPromptForSpec(
    path,
    `Verify shipped contract "${path}" has no regressions.${verifyCmd ? `\nRun verification command: \`${verifyCmd}\`` : ''}`,
    { intent: 'explore', label: `Verify contract: ${sf.displayNameForPath(path)}` }
  );
}

function updateRoutingPolicy(policy: SpecFlowRoutingPolicy) {
  sf.state.routing_prefs.policy = policy;
  sf.scheduleSaveState();
}

async function handleDuplicateEntry(entry: NoteTreeEntry) {
  await sf.duplicateSpecEntry(entry.rel_path);
}

async function handleExploreEntry(relPath: string) {
  await handleSelectSpec(relPath);
  await sf.runExplore(relPath);
}

async function handleHistoryEntry(relPath: string) {
  await handleSelectSpec(relPath);
  activeDrawer.value = 'history';
  void sf.fetchHistoryForPath(relPath);
}

function openTopbarContextMenu(ev: MouseEvent) {
  if (!activeSpecPath.value) {
    openEmptyStageContextMenu(ev);
    return;
  }
  const path = activeSpecPath.value;
  const isBoard = activeIsBoard.value;
  const isDeck = activeIsDeck.value;
  const items: ContextMenuItem[] = [
    {
      id: 'sf-hdr-explore',
      label: 'Explore Spec with Agents',
      icon: 'play',
      action: () => {
        void sf.runExplore(path);
      },
    },
    {
      id: 'sf-hdr-history',
      label: 'Version History',
      icon: 'info',
      action: () => toggleDrawer('history'),
    },
    {
      id: 'sf-hdr-context',
      label:
        activeSubView.value === 'context'
          ? isBoard
            ? 'Back to Canvas'
            : isDeck
              ? 'Back to Presentation'
              : 'Back to Note'
          : 'Open Twin .context',
      icon: 'split',
      action: () => {
        activeSubView.value = activeSubView.value === 'context' ? 'doc' : 'context';
      },
    },
    {
      id: 'sf-hdr-duplicate',
      label: isBoard ? 'Duplicate Board' : isDeck ? 'Duplicate Presentation' : 'Duplicate Spec',
      icon: 'copy',
      separatorBefore: true,
      action: async () => {
        await sf.duplicateSpecEntry(path);
      },
    },
    {
      id: 'sf-hdr-move',
      label: 'Move to Folder…',
      icon: 'folder',
      action: () => {
        moveEntryTarget.value = null;
        moveTargetFolder.value = activeBreadcrumb.value.folder;
        moveModalOpen.value = true;
      },
    },
    {
      id: 'sf-hdr-copy-path',
      label: 'Copy Path',
      icon: 'copy',
      action: () => copyTextWithToast(path, 'path', app.addToast),
    },
  ];
  if ((!isBoard && !isDeck) || activeSubView.value === 'context') {
    items.push({
      id: 'sf-hdr-raw',
      label: rawSourceMode.value ? 'Switch to Live Editor' : 'View Raw Markdown',
      icon: 'code',
      action: () => {
        rawSourceMode.value = !rawSourceMode.value;
      },
    });
  }
  items.push(
    {
      id: 'sf-hdr-ship',
      label: 'Ship & Archive as Contract',
      icon: 'check',
      separatorBefore: true,
      action: () => openShipModal(),
    },
    {
      id: 'sf-hdr-delete',
      label: isBoard ? 'Delete Board' : isDeck ? 'Delete Presentation' : 'Delete Spec',
      icon: 'trash',
      danger: true,
      separatorBefore: true,
      action: () => handleDeleteActiveSpec(),
    }
  );
  openContextMenu(ev, {
    title: activeBreadcrumb.value.title,
    subtitle: path,
    items,
  });
}

function openEmptyStageContextMenu(ev: MouseEvent) {
  openContextMenu(ev, {
    title: 'SpecFlow',
    items: [
      {
        id: 'sf-empty-new-note',
        label: 'New Spec Note',
        icon: 'plus',
        action: () => {
          createModal.value = { kind: 'note', folder: '', value: '' };
        },
      },
      {
        id: 'sf-empty-new-board',
        label: 'New Spatial Canvas Board',
        icon: 'plus',
        action: () => {
          createModal.value = { kind: 'board', folder: '', value: '' };
        },
      },
      {
        id: 'sf-empty-new-deck',
        label: 'New Presentation',
        icon: 'plus',
        action: () => {
          createModal.value = { kind: 'deck', folder: '', value: '', deckMode: 'slides' };
        },
      },
      {
        id: 'sf-empty-new-folder',
        label: 'New Folder',
        icon: 'folder',
        action: () => {
          createModal.value = { kind: 'folder', folder: '', value: '' };
        },
      },
    ],
  });
}
</script>

<template>
  <div class="sf-shell">
    <!-- Mobile sidebar backdrop -->
    <div
      v-if="mobileSidebarOpen"
      class="sf-backdrop"
      @click="mobileSidebarOpen = false"
    />

    <!-- Left Rail -->
    <div class="sf-sidebar-slot" :class="{ 'is-mobile-open': mobileSidebarOpen }">
      <SfSidebar
        v-model:mode="sidebarMode"
        :selected-agent-id="selectedAgent?.entity_id ?? null"
        :active-drawer="activeDrawer"
        @select-spec="handleSelectSpec"
        @select-spec-context="handleSelectSpecContext"
        @select-spec-activity="handleSelectSpecActivity"
        @select-agent="handleSelectAgent"
        @open-quick-ask="quickAskOpen = true"
        @open-new-note="(folder) => (createModal = { kind: 'note', folder: folder ?? '', value: '' })"
        @open-new-board="(folder) => (createModal = { kind: 'board', folder: folder ?? '', value: '' })"
        @open-new-deck="(folder) => (createModal = { kind: 'deck', folder: folder ?? '', value: '', deckMode: 'slides' })"
        @open-new-folder="(folder) => (createModal = { kind: 'folder', folder: folder ?? '', value: '' })"
        @move-entry="openMoveEntryModal"
        @delete-entry="handleRequestDeleteEntry"
        @duplicate-entry="handleDuplicateEntry"
        @explore-entry="handleExploreEntry"
        @history-entry="handleHistoryEntry"
        @export-pdf-entry="handleExportEntryPdf"
        @export-png-entry="handleExportBoardEntryPng"
        @export-pptx-entry="(entry) => void handleExportDeckEntry(entry, 'pptx')"
        @export-html-entry="(entry) => void handleExportDeckEntry(entry, 'html')"
        @open-new-agent="openNewAgentModal"
        @toggle-drawer="toggleDrawer"
      />
    </div>

    <!-- Main Stage -->
    <section class="sf-stage">
      <!-- ================================================================
           MODE A: SPECS WORKSPACE
           ================================================================ -->
      <template v-if="sidebarMode === 'specs'">
        <!-- FULL-SCREEN COMMENT CHAT VIEW -->
        <div v-if="fullscreenComment" class="sf-fs-chat">
          <header class="sf-topbar">
            <div class="sf-topbar__left">
              <button
                type="button"
                class="sf-btn-quiet"
                @click="fullscreenCommentId = null"
              >
                <svg width="14" height="14" viewBox="0 0 16 16" fill="none">
                  <path
                    d="M10 3.5L5.5 8L10 12.5"
                    stroke="currentColor"
                    stroke-width="1.6"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
                Back to Note
              </button>
              <span class="sf-sep">/</span>
              <span class="sf-fs-who">{{ fullscreenComment.agent_name }}</span>
              <span class="sf-fs-anchor">on "{{ fullscreenComment.anchor_label }}"</span>
            </div>

            <div class="sf-topbar__right">
              <span class="sf-state-chip">
                {{
                  fullscreenComment.resolved
                    ? 'Resolved by agent'
                    : fullscreenComment.needs_user
                      ? 'Waiting for you'
                      : 'Agent deciding…'
                }}
              </span>
              <div class="sf-menu-wrap">
                <button
                  type="button"
                  class="sf-icon-square"
                  aria-label="Comment options"
                  @click="fullscreenMenuOpen = !fullscreenMenuOpen"
                >
                  ···
                </button>
                <div v-if="fullscreenMenuOpen" class="sf-pop-menu">
                  <button
                    v-if="fullscreenComment.agent_id"
                    type="button"
                    class="sf-pop-item"
                    @click="
                      fullscreenMenuOpen = false;
                      handleSelectAgent(fullscreenComment.agent_id!);
                    "
                  >
                    Open {{ fullscreenComment.agent_name }} in Agents
                  </button>
                  <button
                    v-if="!fullscreenComment.resolved"
                    type="button"
                    class="sf-pop-item sf-pop-item--muted"
                    @click="handleCloseCommentManual(fullscreenComment.id)"
                  >
                    Close card manually
                  </button>
                </div>
              </div>
            </div>
          </header>

          <div class="sf-fs-scroll">
            <div class="sf-fs-inner">
              <blockquote
                v-if="fullscreenComment.anchor.quote_exact"
                class="sf-fs-quote"
              >
                {{ fullscreenComment.anchor.quote_exact }}
              </blockquote>

              <div
                v-for="(msg, i) in fullscreenComment.messages"
                :key="i"
                class="sf-fs-msg"
                :class="`sf-fs-msg--${msg.role}`"
              >
                <div class="sf-fs-msg__who">
                  {{ msg.role === 'user' ? msg.author || 'You' : fullscreenComment.agent_name }}
                </div>
                <div class="sf-fs-msg__body">
                  <AeMarkdown :text="msg.text" />
                </div>
              </div>
            </div>
          </div>

          <form
            v-if="!fullscreenComment.resolved"
            class="sf-fs-composer"
            @submit.prevent="handleFullscreenReply"
          >
            <div class="sf-fs-composer__inner">
              <input
                v-model="fullscreenReplyText"
                type="text"
                class="sf-input"
                :placeholder="`Reply to ${fullscreenComment.agent_name}… (agent owns & closes this card when done)`"
              />
              <button
                type="submit"
                class="sf-btn-primary"
                :disabled="!fullscreenReplyText.trim()"
              >
                Reply
              </button>
            </div>
          </form>
        </div>

        <!-- STANDARD SPEC / CANVAS / ACTIVITY STAGE -->
        <template v-else>
          <!-- Opinionated Minimal Top Bar -->
          <header class="sf-topbar" @contextmenu="openTopbarContextMenu">
            <div class="sf-topbar__left">
              <button
                type="button"
                class="sf-mobile-nav-btn"
                aria-label="Toggle SpecFlow sidebar"
                @click="mobileSidebarOpen = !mobileSidebarOpen"
              >
                <svg width="16" height="16" viewBox="0 0 16 16" fill="none">
                  <path
                    d="M2.5 4.2H13.5M2.5 8H13.5M2.5 11.8H13.5"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                  />
                </svg>
              </button>

              <button
                v-if="activeSpecPath"
                type="button"
                class="sf-status-btn"
                :title="`Status: ${STATUS_META[activeStatus].label} (click to cycle)`"
                @click="sf.cycleSpecStatus(activeSpecPath)"
              >
                <SfStatusIcon :status="activeStatus" :size="15" />
              </button>

              <div class="sf-crumb">
                <span v-if="activeBreadcrumb.folder" class="sf-crumb__folder">
                  {{ activeBreadcrumb.folder }} /
                </span>
                <span class="sf-crumb__title">{{ activeBreadcrumb.title }}</span>
              </div>

              <span v-if="sf.savingFile || sf.savingContext" class="sf-saving-tag">Saving…</span>
            </div>

            <!-- Center: Clean 3-Way Toggle (Note/Canvas | Context | Activity) -->
            <div v-if="activeSpecPath" class="sf-topbar__center">
              <div class="sf-view-toggle" role="tablist">
                <button
                  type="button"
                  role="tab"
                  class="sf-view-toggle__btn"
                  :class="{ 'is-active': activeSubView === 'doc' }"
                  :aria-selected="activeSubView === 'doc'"
                  @click="activeSubView = 'doc'"
                >
                  {{ activeIsBoard ? 'Canvas' : 'Note' }}
                </button>
                <button
                  type="button"
                  role="tab"
                  class="sf-view-toggle__btn"
                  :class="{ 'is-active': activeSubView === 'context' }"
                  :aria-selected="activeSubView === 'context'"
                  :title="activeContextPath ? `Twin agent brain-dump file (${activeContextPath})` : 'Twin .context file'"
                  @click="activeSubView = 'context'"
                >
                  Context
                  <span
                    v-if="activeHasContext"
                    class="sf-view-dot sf-view-dot--ctx"
                    title="Has agent context notes"
                  />
                </button>
                <button
                  type="button"
                  role="tab"
                  class="sf-view-toggle__btn"
                  :class="{ 'is-active': activeSubView === 'activity' }"
                  :aria-selected="activeSubView === 'activity'"
                  @click="activeSubView = 'activity'"
                >
                  Activity
                  <span
                    v-if="
                      linkedInteractivePrompts.length + linkedPendingApprovals.length > 0 ||
                      sf.activeProjectTask?.status === 'stalled' ||
                      sf.activeProjectTask?.status === 'waiting_for_user'
                    "
                    class="sf-view-dot sf-view-dot--alert"
                  />
                  <span
                    v-else-if="sf.activeProjectTask || sf.queuedProjectTasks.length > 0"
                    class="sf-view-dot sf-view-dot--ctx"
                    title="Active project exploration queue"
                  />
                </button>
              </div>
            </div>

            <!-- Right: Undo/Redo, History, Explore + Overflow Menu -->
            <div v-if="activeSpecPath" class="sf-topbar__right">
              <div
                v-if="activeSubView !== 'activity'"
                class="sf-history-group"
                role="group"
                aria-label="Undo, Redo, and Version History"
              >
                <button
                  type="button"
                  class="sf-icon-square"
                  title="Undo (Ctrl+Z)"
                  aria-label="Undo"
                  :disabled="!canUndoActive || sf.restoringHistory"
                  @click="handleUndoActive"
                >
                  <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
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
                  class="sf-icon-square"
                  title="Redo (Ctrl+Shift+Z)"
                  aria-label="Redo"
                  :disabled="!canRedoActive || sf.restoringHistory"
                  @click="handleRedoActive"
                >
                  <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
                    <path
                      d="M10.5 4.2 13.6 7.3l-3.1 3.1M13.3 7.3H6.9a3.6 3.6 0 1 0 0 7.2h1.6"
                      stroke="currentColor"
                      stroke-width="1.4"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                </button>
                <button
                  type="button"
                  class="sf-hist-toggle-btn"
                  :class="{ 'is-active': activeDrawer === 'history' }"
                  title="Version History & Restore"
                  aria-label="Version History"
                  @click="toggleDrawer('history')"
                >
                  <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
                    <circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.35" />
                    <path
                      d="M8 4.8V8.2L10.4 9.6"
                      stroke="currentColor"
                      stroke-width="1.35"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                  <span class="sf-hist-toggle-lbl">History</span>
                  <span v-if="activeVersionCount > 0" class="sf-hist-badge mono">
                    {{ activeVersionCount }}
                  </span>
                </button>
              </div>

              <div ref="ownerMenuWrapEl" class="sf-menu-wrap sf-owner-wrap">
                <button
                  type="button"
                  class="sf-owner-btn"
                  :class="{
                    'is-assigned': Boolean(activeSpecOwnerAgent),
                    'is-missing': Boolean(activeSpecOwnerId && !activeSpecOwnerAgent),
                  }"
                  data-testid="sf-doc-owner-btn"
                  :title="
                    activeSpecOwnerAgent
                      ? `Document owner: ${sf.agentDisplayName(activeSpecOwnerAgent)} (exploration & spec actions route directly here)`
                      : activeSpecOwnerId
                        ? 'Assigned owner is stopped or unavailable — click to reassign or clear'
                        : 'Assign an agent to own this document and its explorations'
                  "
                  :aria-expanded="ownerMenuOpen"
                  @click="
                    ownerMenuOpen = !ownerMenuOpen;
                    if (ownerMenuOpen) {
                      overflowOpen = false;
                      exportMenuOpen = false;
                    }
                  "
                >
                  <svg width="12" height="12" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                    <circle cx="8" cy="5.2" r="2.6" stroke="currentColor" stroke-width="1.35" />
                    <path
                      d="M3.2 13.4c.5-2.4 2.4-3.8 4.8-3.8s4.3 1.4 4.8 3.8"
                      stroke="currentColor"
                      stroke-width="1.35"
                      stroke-linecap="round"
                    />
                  </svg>
                  <SfStatusIcon
                    v-if="activeSpecOwnerAgent"
                    :status="sf.getAgentStatus(activeSpecOwnerAgent)"
                    :size="10"
                  />
                  <span class="sf-owner-btn__lbl">
                    {{
                      activeSpecOwnerAgent
                        ? sf.agentDisplayName(activeSpecOwnerAgent)
                        : activeSpecOwnerId
                          ? 'Owner offline'
                          : 'Owner'
                    }}
                  </span>
                  <svg width="10" height="10" viewBox="0 0 12 12" fill="none" aria-hidden="true">
                    <path
                      d="M3 4.5 6 7.5 9 4.5"
                      stroke="currentColor"
                      stroke-width="1.3"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                </button>
                <div
                  v-if="ownerMenuOpen"
                  class="sf-pop-menu sf-owner-menu"
                  data-testid="sf-doc-owner-menu"
                >
                  <div class="sf-pop-label">Document Owner</div>
                  <button
                    type="button"
                    class="sf-pop-item"
                    :class="{ 'is-selected': !activeSpecOwnerId }"
                    data-testid="sf-owner-opt-auto"
                    @click="selectActiveDocOwner(null)"
                  >
                    <span class="sf-owner-opt__check">{{ !activeSpecOwnerId ? '✓' : '' }}</span>
                    <span class="sf-owner-opt__name">Auto (Coordinator)</span>
                  </button>
                  <div v-if="sf.assignableOwnerAgents.length > 0" class="sf-pop-divider" />
                  <button
                    v-for="ag in sf.assignableOwnerAgents"
                    :key="ag.entity_id"
                    type="button"
                    class="sf-pop-item"
                    :class="{ 'is-selected': activeSpecOwnerId === ag.entity_id }"
                    :data-testid="`sf-owner-opt-${ag.entity_id}`"
                    @click="selectActiveDocOwner(ag.entity_id)"
                  >
                    <span class="sf-owner-opt__check">
                      {{ activeSpecOwnerId === ag.entity_id ? '✓' : '' }}
                    </span>
                    <SfStatusIcon :status="sf.getAgentStatus(ag)" :size="11" />
                    <span class="sf-owner-opt__name">{{ sf.agentDisplayName(ag) }}</span>
                    <span class="sf-owner-opt__meta">{{ ag.runtime }}</span>
                  </button>
                  <div
                    v-if="sf.assignableOwnerAgents.length === 0"
                    class="sf-owner-menu__empty"
                  >
                    No live project agents yet.
                  </div>
                  <div class="sf-pop-divider" />
                  <button
                    type="button"
                    class="sf-pop-item sf-pop-item--muted"
                    @click="
                      ownerMenuOpen = false;
                      openNewAgentModal();
                    "
                  >
                    + New Agent…
                  </button>
                </div>
              </div>

              <button
                type="button"
                class="sf-explore-btn"
                :disabled="sf.exploringPath === activeSpecPath"
                :title="
                  activeSpecTask
                    ? `Exploration ${activeSpecTask.status} (v${activeSpecTask.from_version} → v${activeSpecTask.claimed_version}) — click to view Coordinator thread`
                    : activeSpecQueuePos > 0
                      ? `Queued #${activeSpecQueuePos} in project exploration queue — click to view queue`
                      : activeSpecOwnerAgent
                        ? `Claim spec history diff & dispatch directly to assigned owner (${sf.agentDisplayName(activeSpecOwnerAgent)})`
                        : 'Claim spec history diff & run via SpecFlow Coordinator queue'
                "
                @click="handleExplore"
              >
                <svg
                  class="sf-explore-ico"
                  :class="{
                    'is-spin':
                      sf.exploringPath === activeSpecPath || activeSpecTask?.status === 'running',
                  }"
                  width="13"
                  height="13"
                  viewBox="0 0 16 16"
                  fill="none"
                >
                  <circle cx="8" cy="8" r="5.8" stroke="currentColor" stroke-width="1.4" />
                  <path
                    d="M10.4 5.6L9 9L5.6 10.4L7 7L10.4 5.6Z"
                    fill="currentColor"
                  />
                </svg>
                <span>{{ exploreButtonLabel }}</span>
                <span
                  v-if="activeSpecTask?.unclaimed_user_delta"
                  class="sf-diff-pill"
                  title="Unclaimed user edits typed since exploration started"
                >
                  +{{ activeSpecTask.unclaimed_user_delta.unclaimed_changes_count }}
                </span>
                <span
                  v-else-if="!activeIsBoard && !activeIsDeck && !activeSpecTask && sf.activeDiffEntries.length > 0"
                  class="sf-diff-pill"
                >
                  {{ sf.activeDiffEntries.length }}
                </span>
              </button>

              <div
                v-if="activeIsBoard && activeSubView !== 'context'"
                ref="exportMenuWrapEl"
                class="sf-menu-wrap"
              >
                <button
                  type="button"
                  class="sf-icon-square sf-export-pdf-btn"
                  data-testid="sf-export-board-btn"
                  title="Export diagram (PDF / PNG)"
                  aria-label="Export diagram"
                  aria-haspopup="menu"
                  :aria-expanded="exportMenuOpen"
                  @click.stop="
                    exportMenuOpen = !exportMenuOpen;
                    if (exportMenuOpen) {
                      overflowOpen = false;
                      ownerMenuOpen = false;
                    }
                  "
                >
                  <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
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
                </button>
                <div v-if="exportMenuOpen" class="sf-pop-menu" role="menu">
                  <template v-if="canvasSelectionCount > 0">
                    <button
                      type="button"
                      role="menuitem"
                      class="sf-pop-item"
                      data-testid="board-export-selected-pdf-btn"
                      @click="void handleExportActiveBoardSelectedPdf()"
                    >
                      <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                        <rect x="2.2" y="2.2" width="11.6" height="11.6" rx="1.6" stroke="currentColor" stroke-width="1.3" stroke-dasharray="2.4 1.8" />
                        <path d="M8 5.2v5.4m0 0-2-2m2 2 2-2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
                      </svg>
                      <span>Export Selected as PDF ({{ canvasSelectionCount }})</span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      class="sf-pop-item"
                      data-testid="board-export-selected-png-btn"
                      @click="void handleExportActiveBoardSelectedPng()"
                    >
                      <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                        <rect x="2.2" y="2.2" width="11.6" height="11.6" rx="1.6" stroke="currentColor" stroke-width="1.3" stroke-dasharray="2.4 1.8" />
                        <circle cx="5.8" cy="6" r="1.05" stroke="currentColor" stroke-width="1.15" />
                        <path d="M3.4 11.4 6.4 8.6l2 1.9 1.8-2 2.2 2.9" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" />
                      </svg>
                      <span>Export Selected as PNG ({{ canvasSelectionCount }})</span>
                    </button>
                    <div class="sf-pop-divider" role="separator" />
                  </template>
                  <button
                    type="button"
                    role="menuitem"
                    class="sf-pop-item"
                    data-testid="board-export-pdf-btn"
                    @click="void handleExportActiveBoardPdf()"
                  >
                    <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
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
                    <span>Export as PDF</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    class="sf-pop-item"
                    data-testid="board-export-png-btn"
                    @click="void handleExportActiveBoardPng()"
                  >
                    <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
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
                    <span>Export as PNG (2x)</span>
                  </button>
                </div>
              </div>

              <div
                v-else-if="activeIsDeck && activeSubView !== 'context'"
                ref="exportMenuWrapEl"
                class="sf-menu-wrap"
              >
                <button
                  type="button"
                  class="sf-icon-square sf-export-pdf-btn"
                  data-testid="sf-export-deck-btn"
                  title="Export presentation (.pptx / PDF / HTML)"
                  aria-label="Export presentation"
                  aria-haspopup="menu"
                  :aria-expanded="exportMenuOpen"
                  @click.stop="
                    exportMenuOpen = !exportMenuOpen;
                    if (exportMenuOpen) {
                      overflowOpen = false;
                      ownerMenuOpen = false;
                    }
                  "
                >
                  <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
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
                </button>
                <div v-if="exportMenuOpen" class="sf-pop-menu" role="menu">
                  <button
                    type="button"
                    role="menuitem"
                    class="sf-pop-item"
                    data-testid="sf-deck-export-pptx-btn"
                    @click="void handleExportActiveDeck('pptx')"
                  >
                    <span>Export PowerPoint (.pptx)</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    class="sf-pop-item"
                    data-testid="sf-deck-export-pdf-btn"
                    @click="void handleExportActiveDeck('pdf')"
                  >
                    <span>Export as PDF</span>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    class="sf-pop-item"
                    data-testid="sf-deck-export-html-btn"
                    @click="void handleExportActiveDeck('html')"
                  >
                    <span>Export Standalone HTML</span>
                  </button>
                </div>
              </div>

              <button
                v-else
                type="button"
                class="sf-icon-square sf-export-pdf-btn"
                data-testid="sf-export-md-pdf-btn"
                :disabled="exportingMdPdf"
                title="Export note as PDF"
                aria-label="Export note as PDF"
                @click="void handleExportActiveMarkdownPdf()"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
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
              </button>

              <div class="sf-menu-wrap">
                <button
                  type="button"
                  class="sf-icon-square"
                  aria-label="Spec actions"
                  @click="
                    overflowOpen = !overflowOpen;
                    if (overflowOpen) {
                      ownerMenuOpen = false;
                      exportMenuOpen = false;
                    }
                  "
                >
                  ···
                </button>
                <div v-if="overflowOpen" class="sf-pop-menu">
                  <button
                    v-if="!activeIsBoard && !activeIsDeck"
                    type="button"
                    class="sf-pop-item"
                    @click="
                      overflowOpen = false;
                      createModal = { kind: 'comment', folder: null, value: '' };
                    "
                  >
                    + Add General Comment
                  </button>
                  <button
                    type="button"
                    class="sf-pop-item"
                    @click="
                      overflowOpen = false;
                      sf.dispatchPromptForSpec(
                        activeSpecPath,
                        `Review and advance the spec in &quot;${activeSpecPath}&quot;.`,
                        { intent: 'build' }
                      );
                    "
                  >
                    Send to Team
                  </button>
                  <button
                    type="button"
                    class="sf-pop-item"
                    @click="
                      overflowOpen = false;
                      activeDrawer = 'routing';
                    "
                  >
                    Auto-Routing Preferences
                  </button>
                  <button
                    v-if="activeIsBoard"
                    type="button"
                    class="sf-pop-item"
                    data-testid="sf-overflow-export-pdf"
                    @click="void handleExportActiveBoardPdf()"
                  >
                    Export Diagram as PDF
                  </button>
                  <button
                    v-if="activeIsBoard"
                    type="button"
                    class="sf-pop-item"
                    data-testid="sf-overflow-export-png"
                    @click="void handleExportActiveBoardPng()"
                  >
                    Export Diagram as PNG
                  </button>
                  <button
                    v-if="activeIsDeck"
                    type="button"
                    class="sf-pop-item"
                    data-testid="sf-overflow-export-pptx"
                    @click="void handleExportActiveDeck('pptx')"
                  >
                    Export Presentation as PowerPoint (.pptx)
                  </button>
                  <button
                    v-if="activeIsDeck"
                    type="button"
                    class="sf-pop-item"
                    data-testid="sf-overflow-export-deck-pdf"
                    @click="void handleExportActiveDeck('pdf')"
                  >
                    Export Presentation as PDF
                  </button>
                  <button
                    v-if="activeIsDeck"
                    type="button"
                    class="sf-pop-item"
                    data-testid="sf-overflow-export-deck-html"
                    @click="void handleExportActiveDeck('html')"
                  >
                    Export Presentation as HTML
                  </button>
                  <button
                    v-if="(!activeIsBoard && !activeIsDeck) || activeSubView === 'context'"
                    type="button"
                    class="sf-pop-item"
                    data-testid="sf-overflow-export-md-pdf"
                    :disabled="exportingMdPdf"
                    @click="void handleExportActiveMarkdownPdf()"
                  >
                    Export as PDF
                  </button>
                  <button
                    v-if="(!activeIsBoard && !activeIsDeck) || activeSubView === 'context'"
                    type="button"
                    class="sf-pop-item"
                    @click="handleInsertInlineCanvas"
                  >
                    + Insert Inline Canvas
                  </button>
                  <button
                    v-if="(!activeIsBoard && !activeIsDeck) || activeSubView === 'context'"
                    type="button"
                    class="sf-pop-item"
                    @click="handleInsertMermaidDiagram"
                  >
                    + Insert Mermaid Diagram
                  </button>
                  <button
                    v-if="(!activeIsBoard && !activeIsDeck) || activeSubView === 'context'"
                    type="button"
                    class="sf-pop-item"
                    @click="
                      rawSourceMode = !rawSourceMode;
                      overflowOpen = false;
                    "
                  >
                    {{ rawSourceMode ? 'Switch to Live Editor' : 'View Raw Markdown' }}
                  </button>
                  <button
                    v-if="activeHasContext"
                    type="button"
                    class="sf-pop-item"
                    @click="
                      overflowOpen = false;
                      void sf.clearActiveContext();
                    "
                  >
                    Clear Twin .context
                  </button>
                  <button
                    type="button"
                    class="sf-pop-item"
                    @click="
                      overflowOpen = false;
                      moveEntryTarget = null;
                      moveTargetFolder = activeBreadcrumb.folder;
                      moveModalOpen = true;
                    "
                  >
                    Move to Folder…
                  </button>
                  <div class="sf-pop-divider" />
                  <div class="sf-pop-label">Set Status</div>
                  <button
                    v-for="st in (['draft', 'ready_review', 'completed'] as SpecFlowStatus[])"
                    :key="st"
                    type="button"
                    class="sf-pop-item"
                    @click="
                      sf.setSpecStatus(activeSpecPath, st);
                      overflowOpen = false;
                    "
                  >
                    <SfStatusIcon :status="st" :size="12" />
                    <span>{{ STATUS_META[st].label }}</span>
                  </button>
                  <div class="sf-pop-divider" />
                  <button
                    type="button"
                    class="sf-pop-item"
                    @click="openShipModal"
                  >
                    Ship &amp; Archive as Contract
                  </button>
                  <button
                    type="button"
                    class="sf-pop-item sf-pop-item--danger"
                    @click="handleDeleteActiveSpec"
                  >
                    Delete Spec
                  </button>
                </div>
              </div>
            </div>
          </header>

          <!-- STICKY TOP NEEDS-INPUT PERMISSION STRIP ON DOC VIEW -->
          <div
            v-if="
              activeSpecPath &&
              activeSubView === 'doc' &&
              (linkedInteractivePrompts.length > 0 || linkedPendingApprovals.length > 0)
            "
            class="sf-note-perm-strip"
          >
            <SfStatusIcon status="needs_input" :size="14" />
            <div class="sf-note-perm-strip__text">
              <template v-if="linkedInteractivePrompts.length > 0">
                <strong>{{ sf.agentDisplayName(linkedInteractivePrompts[0].agent) }}</strong>
                needs permission:
                <span>{{ linkedInteractivePrompts[0].prompt.prompt_text.slice(0, 120) }}</span>
              </template>
              <template v-else>
                <strong>{{ linkedPendingApprovals[0].title }}</strong>
                — {{ linkedPendingApprovals[0].summary }}
              </template>
            </div>
            <div class="sf-note-perm-strip__acts">
              <template v-if="linkedInteractivePrompts.length > 0">
                <button
                  type="button"
                  class="sf-strip-btn sf-strip-btn--bright"
                  @click="
                    handleInteractiveChoice(
                      linkedInteractivePrompts[0].agent.entity_id,
                      'allow_once',
                      0
                    )
                  "
                >
                  Allow Once
                </button>
                <button
                  type="button"
                  class="sf-strip-btn"
                  @click="
                    handleInteractiveChoice(
                      linkedInteractivePrompts[0].agent.entity_id,
                      'deny',
                      2
                    )
                  "
                >
                  Deny
                </button>
              </template>
              <button
                type="button"
                class="sf-strip-btn"
                @click="activeSubView = 'activity'"
              >
                Review All
              </button>
            </div>
          </div>

          <!-- MAIN DOCUMENT / CANVAS / ACTIVITY CONTENT -->
          <div class="sf-stage-body">
            <div
              v-if="!activeSpecPath"
              class="sf-empty-stage"
              @contextmenu="openEmptyStageContextMenu"
            >
              <h2>SpecFlow</h2>
              <p>
                Write living specs and spatial boards. Click <strong>Explore</strong> to verify your diff with deterministic tests across your connected team.
              </p>
              <div class="sf-empty-stage__acts">
                <button
                  type="button"
                  class="sf-btn-primary"
                  @click="createModal = { kind: 'note', folder: null, value: '' }"
                >
                  + New Spec Note
                </button>
                <button
                  type="button"
                  class="sf-btn-ghost"
                  @click="createModal = { kind: 'board', folder: null, value: '' }"
                >
                  + New Canvas Board
                </button>
              </div>
            </div>

            <SfActivityFeed
              v-else-if="activeSubView === 'activity'"
              :spec-path="activeSpecPath"
              @open-agent="handleSelectAgent"
              @open-comment-fullscreen="(id) => (fullscreenCommentId = id)"
              @open-context="activeSubView = 'context'"
            />

            <div v-else-if="activeSubView === 'context'" class="sf-context-stage">
              <div class="sf-context-banner">
                <div class="sf-context-banner__info">
                  <span class="sf-context-badge mono">.context</span>
                  <span class="sf-context-banner__path mono">{{ activeContextPath }}</span>
                  <span class="sf-context-banner__hint">
                    Agent exploration &amp; brain-dump layer — keeps {{ activeBreadcrumb.title }} clean.
                  </span>
                </div>
                <div class="sf-context-banner__acts">
                  <button
                    type="button"
                    class="sf-strip-btn"
                    @click="activeSubView = 'doc'"
                  >
                    Back to {{ activeIsBoard ? 'Canvas' : activeIsDeck ? 'Presentation' : 'Spec' }}
                  </button>
                  <button
                    v-if="sf.activeContextContent.trim().length > 0"
                    type="button"
                    class="sf-strip-btn"
                    @click="sf.clearActiveContext()"
                  >
                    Clear
                  </button>
                </div>
              </div>
              <SfSpecEditor
                ref="contextEditorRef"
                :title="`${activeBreadcrumb.title} — Context`"
                :subtitle="activeContextPath ? `Twin layer · ${activeContextPath}` : ''"
                :doc-key="activeContextPath || ''"
                placeholder="Agents dump exploration notes, codebase traces, test logs, and progress context here so your spec stays clean. Click here to add manual context or run Explore…"
                :model-value="sf.activeContextContent"
                :raw-source-mode="rawSourceMode"
                :comments="[]"
                :active-comment-id="null"
                :comments-enabled="false"
                :is-context-view="true"
                @update:model-value="sf.updateActiveContext"
                @send-bottom-prompt="handleBottomNotePrompt"
                @open-wikilink="handleOpenWikilink"
                @dispatch-selection="handleCanvasDispatch"
                @toggle-raw-mode="rawSourceMode = !rawSourceMode"
                @open-history="toggleDrawer('history')"
                @toggle-context="activeSubView = 'doc'"
                @run-explore="handleExplore"
              />
            </div>

            <div v-else-if="activeIsBoard" class="sf-canvas-wrap">
              <AeCanvasBoard
                ref="canvasBoardRef"
                :key="activeBoardViewportKey || sf.activeSpecPath || 'empty'"
                :viewport-key="activeBoardViewportKey"
                :model-value="activeBoardModelValue"
                :board-title="activeBreadcrumb.title"
                :controlled-history="true"
                :can-undo="sf.canUndoPath(activeSpecPath)"
                :can-redo="sf.canRedoPath(activeSpecPath)"
                @update:model-value="sf.updateActiveContent"
                @selection-change="canvasSelectionCount = $event"
                @undo="handleUndoActive"
                @redo="handleRedoActive"
                @dispatch-selection="handleCanvasDispatch"
                @exported-pdf="handleBoardExportedPdf"
                @exported-png="handleBoardExportedPng"
              />
            </div>

            <div v-else-if="activeIsDeck" class="sf-canvas-wrap">
              <AePresentationDeck
                ref="presentationDeckRef"
                :key="sf.activeSpecPath || 'empty-deck'"
                :model-value="activeDeckModelValue"
                :deck-title="activeBreadcrumb.title"
                :controlled-history="true"
                :can-undo="sf.canUndoPath(activeSpecPath)"
                :can-redo="sf.canRedoPath(activeSpecPath)"
                @update:model-value="sf.updateActiveContent"
                @undo="handleUndoActive"
                @redo="handleRedoActive"
                @exported="handleDeckExported"
                @dispatch-selection="handleCanvasDispatch"
              />
            </div>

            <SfSpecEditor
              v-else
              ref="specEditorRef"
              :title="activeBreadcrumb.title"
              :doc-key="activeSpecPath || ''"
              :model-value="sf.activeContent"
              :raw-source-mode="rawSourceMode"
              :comments="activeMeta?.comments ?? []"
              :active-comment-id="activeCommentId"
              @update:model-value="sf.updateActiveContent"
              @select-comment="(id) => (activeCommentId = id)"
              @open-comment-fullscreen="(id) => (fullscreenCommentId = id)"
              @create-comment="handleCreateComment"
              @reply-comment="handleReplyComment"
              @close-comment-manual="handleCloseCommentManual"
              @send-bottom-prompt="handleBottomNotePrompt"
              @open-wikilink="handleOpenWikilink"
              @dispatch-selection="handleCanvasDispatch"
              @toggle-raw-mode="rawSourceMode = !rawSourceMode"
              @open-history="toggleDrawer('history')"
              @toggle-context="activeSubView = 'context'"
              @run-explore="handleExplore"
            />
          </div>
        </template>
      </template>

      <!-- ================================================================
           MODE B: DIRECT AGENTS COCKPIT
           ================================================================ -->
      <div v-else class="sf-agent-cockpit">
        <header class="sf-topbar">
          <div class="sf-topbar__left">
            <button
              type="button"
              class="sf-mobile-nav-btn"
              aria-label="Toggle SpecFlow sidebar"
              @click="mobileSidebarOpen = !mobileSidebarOpen"
            >
              <svg width="16" height="16" viewBox="0 0 16 16" fill="none">
                <path
                  d="M2.5 4.2H13.5M2.5 8H13.5M2.5 11.8H13.5"
                  stroke="currentColor"
                  stroke-width="1.5"
                  stroke-linecap="round"
                />
              </svg>
            </button>
            <template v-if="selectedAgent">
              <SfStatusIcon :status="sf.getAgentStatus(selectedAgent)" :size="15" />
              <span class="sf-crumb__title">{{ sf.agentDisplayName(selectedAgent) }}</span>
              <span class="sf-muted-pill">
                {{ selectedAgent.model || selectedAgent.runtime }}
              </span>
              <span class="sf-muted-pill">
                {{ sf.getMachineLabelForAgent(selectedAgent).label }}
              </span>
            </template>
            <span v-else class="sf-crumb__title">No Agent Selected</span>
          </div>

          <div v-if="selectedAgent" class="sf-topbar__center">
            <div class="sf-view-toggle">
              <button
                type="button"
                class="sf-view-toggle__btn"
                :class="{ 'is-active': agentCockpitTab === 'transcript' }"
                @click="agentCockpitTab = 'transcript'"
              >
                Transcript
              </button>
              <button
                type="button"
                class="sf-view-toggle__btn"
                :class="{ 'is-active': agentCockpitTab === 'terminal' }"
                @click="agentCockpitTab = 'terminal'"
              >
                Terminal
              </button>
            </div>
          </div>

          <div v-if="selectedAgent" class="sf-topbar__right">
            <button
              type="button"
              class="sf-btn-quiet"
              @click="openAgentInWork(selectedAgent.entity_id)"
            >
              Open in Work ↗
            </button>
          </div>
        </header>

        <div v-if="!selectedAgent" class="sf-empty-stage">
          <h2>Team Agents</h2>
          <p>
            Spawn persistent agents across your connected MetroDeck machines so SpecFlow can auto-route Explore checks and build work.
          </p>
          <button type="button" class="sf-btn-primary" @click="openNewAgentModal">
            + New Agent
          </button>
        </div>

        <template v-else>
          <!-- Editable Smart Router Tags Bar -->
          <div v-if="selectedAgentMeta" class="sf-agent-meta-bar">
            <label class="sf-meta-field">
              <span>Domain</span>
              <input
                v-model="selectedAgentMeta.domain"
                type="text"
                class="sf-meta-input"
                placeholder="e.g. Core & Backend"
                @change="sf.scheduleSaveState()"
              />
            </label>
            <label class="sf-meta-field sf-meta-field--grow">
              <span>Specialty Keywords (for Auto-Router)</span>
              <input
                v-model="selectedAgentMeta.specialty"
                type="text"
                class="sf-meta-input"
                placeholder="rust, sqlite, auth, tauri, vue"
                @change="sf.scheduleSaveState()"
              />
            </label>
            <label class="sf-meta-check">
              <input
                v-model="selectedAgentMeta.auto_route"
                type="checkbox"
                @change="sf.scheduleSaveState()"
              />
              <span>Auto-route</span>
            </label>
          </div>

          <!-- Agent Cockpit Body -->
          <div v-if="agentCockpitTab === 'terminal'" class="sf-term-wrap">
            <AeTmuxTerminal
              :agent-id="selectedAgent.entity_id"
              :session-label="sf.agentDisplayName(selectedAgent)"
              :visible="isSpecFlowActive && sidebarMode === 'agents' && agentCockpitTab === 'terminal'"
            />
          </div>

          <div v-else class="sf-agent-stream-wrap">
            <div class="sf-agent-stream-scroll">
              <div class="sf-agent-stream-inner">
                <!-- Pinned Permissions -->
                <div
                  v-if="selectedAgentTranscript?.interactive_prompt"
                  class="sf-perm-box"
                >
                  <div class="sf-perm-box__title">Permission Required</div>
                  <p class="sf-perm-box__text">
                    {{ selectedAgentTranscript.interactive_prompt.prompt_text }}
                  </p>
                  <div class="sf-perm-box__acts">
                    <button
                      type="button"
                      class="sf-strip-btn sf-strip-btn--bright"
                      @click="handleInteractiveChoice(selectedAgent.entity_id, 'allow_once', 0)"
                    >
                      Allow Once
                    </button>
                    <button
                      type="button"
                      class="sf-strip-btn"
                      @click="handleInteractiveChoice(selectedAgent.entity_id, 'allow_always', 1)"
                    >
                      Always Allow
                    </button>
                    <button
                      type="button"
                      class="sf-strip-btn"
                      @click="handleInteractiveChoice(selectedAgent.entity_id, 'deny', 2)"
                    >
                      Deny
                    </button>
                  </div>
                </div>

                <AeApprovalCard
                  v-for="ap in selectedAgentApprovals"
                  :key="ap.id"
                  :item="ap"
                  compact
                  @decide="handleApprovalDecide"
                />

                <div
                  v-if="!selectedAgentTranscript?.messages?.length"
                  class="sf-empty-transcript"
                >
                  No messages yet for {{ sf.agentDisplayName(selectedAgent) }}. Send a direct message below.
                </div>

                <AeChatFeed
                  ref="agentChatFeedRef"
                  :items="selectedAgentFeedItems"
                  :agent-label="selectedAgentRuntimeLabel"
                  :working="selectedAgentBusy"
                  :attachment-base-url="attachmentBaseUrl"
                  :can-manage-queued="findQueuedItemByText"
                  @turn-contextmenu="openAgentTurnContextMenu"
                  @edit-queued="(t) => { const q = findQueuedItemByText(t); if (q) startEditQueued(q); }"
                  @revoke-queued="(t) => { const q = findQueuedItemByText(t); if (q) void revokeQueued(q); }"
                />
              </div>
            </div>

            <!-- Docked queue tray: the same Send now / inline Edit / Revoke controls as Work -->
            <div v-if="selectedAgentQueue.length > 0" class="sf-queue-tray">
              <div class="sf-queue-tray__head">
                <div class="sf-queue-tray__title">
                  <span class="sf-queue-dot" aria-hidden="true" />
                  <span>Queued ({{ selectedAgentQueue.length }})</span>
                </div>
                <span class="sf-queue-tray__hint">
                  {{ queueTrayHint({ status: selectedAgentStatus }) }}
                </span>
              </div>

              <div class="sf-queue-list">
                <div
                  v-for="(qItem, qIdx) in selectedAgentQueue"
                  :key="qItem.id"
                  class="sf-queue-item"
                  :class="{
                    'sf-queue-item--sending': sendingQueueIds.has(qItem.id),
                    'sf-queue-item--recalled': recalledQueueItem?.id === qItem.id,
                  }"
                >
                  <span class="sf-queue-idx mono">{{ qIdx + 1 }}</span>

                  <form
                    v-if="editingQueueId === qItem.id"
                    class="sf-queue-edit"
                    @submit.prevent="saveEditQueued(qItem)"
                  >
                    <input
                      v-model="editingQueueText"
                      type="text"
                      class="sf-input sf-queue-edit__input"
                      @keydown.escape.prevent="cancelEditQueued"
                    />
                    <button
                      type="submit"
                      class="sf-btn-primary sf-btn-xs"
                      :disabled="savingQueueEdit || !editingQueueText.trim()"
                    >
                      {{ savingQueueEdit ? 'Saving…' : 'Save' }}
                    </button>
                    <button type="button" class="sf-btn-ghost sf-btn-xs" @click="cancelEditQueued">
                      Cancel
                    </button>
                  </form>

                  <template v-else>
                    <span class="sf-queue-text" :title="qItem.prompt">{{ qItem.prompt }}</span>
                    <span
                      v-if="qItem.waiting_for_infra"
                      class="sf-queue-pill"
                    >
                      waiting for machine
                    </span>
                    <div class="sf-queue-actions">
                      <button
                        type="button"
                        class="sf-queue-send"
                        :disabled="sendingQueueIds.has(qItem.id)"
                        title="Interrupt the current turn and send immediately"
                        @click="sendQueuedNow(qItem)"
                      >
                        {{ sendingQueueIds.has(qItem.id) ? 'Sending…' : 'Send now' }}
                      </button>
                      <button
                        type="button"
                        class="sf-queue-icon"
                        :disabled="sendingQueueIds.has(qItem.id)"
                        title="Edit queued prompt inline"
                        aria-label="Edit queued prompt"
                        @click="startEditQueued(qItem)"
                      >
                        <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                          <path d="M11.3 2.5a1.5 1.5 0 0 1 2.2 2.1l-7.2 7.3-3 .8.8-3 7.2-7.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
                        </svg>
                      </button>
                      <button
                        type="button"
                        class="sf-queue-icon sf-queue-icon--danger"
                        :disabled="sendingQueueIds.has(qItem.id)"
                        title="Revoke from queue"
                        aria-label="Revoke queued prompt"
                        @click="revokeQueued(qItem)"
                      >
                        <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                          <path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                        </svg>
                      </button>
                    </div>
                  </template>
                </div>
              </div>
            </div>

            <form class="sf-fs-composer" @submit.prevent="handleAgentComposerSubmit">
              <!-- Editing a queued prompt recalled with Up: Enter saves it, it does not send -->
              <div v-if="isRecalling" class="sf-recall-bar">
                <span class="sf-queue-dot" aria-hidden="true" />
                <span class="sf-recall-bar__label">
                  Editing queued message <strong>{{ recallLabel }}</strong>
                </span>
                <span class="sf-recall-bar__keys mono">Enter saves · Esc cancels · ↑↓ to browse</span>
              </div>
              <div class="sf-fs-composer__inner">
                <textarea
                  ref="agentComposerEl"
                  v-model="agentComposer"
                  rows="1"
                  class="sf-input sf-composer-area"
                  :placeholder="
                    selectedAgentBusy
                      ? `Queue a follow-up for ${sf.agentDisplayName(selectedAgent)}…`
                      : `Message ${sf.agentDisplayName(selectedAgent)} directly…`
                  "
                  :disabled="agentSending"
                  @keydown="onAgentComposerKeydown"
                  @input="autoResizeAgentComposer"
                />
                <button
                  v-if="selectedAgentBusy && agentComposer.trim()"
                  type="button"
                  class="sf-btn-ghost sf-composer-now"
                  :class="{ 'sf-composer-now--armed': sfComposerCtrlCue.highlightSendNow }"
                  title="Send now, interrupting the current turn (Ctrl/Cmd + Enter)"
                  :disabled="agentSending"
                  @click="sendDirectAgentMessage(true)"
                >
                  Now
                </button>
                <button
                  type="submit"
                  class="sf-btn-primary"
                  :class="{
                    'sf-btn-primary--demoted': sfComposerCtrlCue.demoteSubmitButton,
                    'sf-btn-primary--force-queued': sfComposerCtrlCue.forceShowSubmitForQueued,
                  }"
                  :disabled="(!agentComposer.trim() && !sfComposerCtrlCue.forceShowSubmitForQueued) || agentSendProgress.busy"
                  :aria-busy="agentSendProgress.busy"
                  :title="
                    agentSendProgress.busy
                      ? agentSendProgress.title
                      : sfComposerCtrlCue.forceShowSubmitForQueued
                        ? 'Send queued message now (Ctrl/Cmd + Enter)'
                        : selectedAgentBusy
                          ? 'Queue follow-up (Enter)'
                          : 'Send message (Enter)'
                  "
                >
                  <span v-if="agentSendProgress.busy" class="sf-send-spinner" aria-hidden="true" />
                  {{
                    agentSendProgress.busy
                      ? agentSendProgress.label
                      : sfComposerCtrlCue.forceShowSubmitForQueued
                        ? 'Send all'
                        : selectedAgentBusy
                          ? 'Queue'
                          : 'Send'
                  }}
                </button>
              </div>
            </form>
          </div>
        </template>
      </div>
    </section>

    <!-- ================================================================
         RIGHT SLIDE-OVER DRAWERS (HISTORY / INBOX / CONTRACTS / MEMORY / ROUTING)
         ================================================================ -->
    <SfHistoryDrawer
      v-if="activeDrawer === 'history'"
      :target="historyTarget"
      :file-path="historyFilePath"
      @close="activeDrawer = null"
      @open-agent="handleSelectAgent"
    />
    <aside v-else-if="activeDrawer" class="sf-drawer">
      <header class="sf-drawer__head">
        <span class="sf-drawer__title">
          {{
            activeDrawer === 'inbox'
              ? 'Approvals Inbox'
              : activeDrawer === 'contracts'
                ? 'Shipped Contracts'
                : activeDrawer === 'memory'
                  ? 'Central ACP Memory'
                  : 'Smart Auto-Router & Machines'
          }}
        </span>
        <button
          type="button"
          class="sf-icon-square"
          aria-label="Close drawer"
          @click="activeDrawer = null"
        >
          ×
        </button>
      </header>

      <div class="sf-drawer__body">
        <!-- INBOX DRAWER -->
        <template v-if="activeDrawer === 'inbox'">
          <div
            v-if="allTeamInteractivePrompts.length === 0 && app.activeProjectPendingApprovals.length === 0"
            class="sf-drawer-empty"
          >
            All clear — no pending tool permissions or approvals.
          </div>

          <div
            v-for="item in allTeamInteractivePrompts"
            :key="`dr-ip-${item.agent.entity_id}`"
            class="sf-perm-box"
          >
            <div class="sf-perm-box__title">{{ sf.agentDisplayName(item.agent) }}</div>
            <p class="sf-perm-box__text">{{ item.prompt.prompt_text }}</p>
            <div class="sf-perm-box__acts">
              <button
                type="button"
                class="sf-strip-btn sf-strip-btn--bright"
                @click="handleInteractiveChoice(item.agent.entity_id, 'allow_once', 0)"
              >
                Allow Once
              </button>
              <button
                type="button"
                class="sf-strip-btn"
                @click="handleInteractiveChoice(item.agent.entity_id, 'deny', 2)"
              >
                Deny
              </button>
            </div>
          </div>

          <AeApprovalCard
            v-for="ap in app.activeProjectPendingApprovals"
            :key="ap.id"
            :item="ap"
            compact
            @decide="handleApprovalDecide"
          />
        </template>

        <!-- CONTRACTS DRAWER -->
        <template v-else-if="activeDrawer === 'contracts'">
          <div v-if="sf.archivedContracts.length === 0" class="sf-drawer-empty">
            No archived contracts yet. Open any spec's <strong>···</strong> menu and choose <strong>Ship &amp; Archive as Contract</strong>.
          </div>

          <div
            v-for="c in sf.archivedContracts"
            :key="c.path"
            class="sf-drawer-card"
          >
            <div class="sf-drawer-card__top">
              <strong>{{ c.title }}</strong>
              <span class="sf-muted-pill">{{ c.meta.shipped_at || 'Shipped' }}</span>
            </div>
            <div v-if="c.meta.owned_globs" class="sf-mono-sm">{{ c.meta.owned_globs }}</div>
            <div v-if="c.meta.verify_cmd" class="sf-mono-sm">
              Verify: {{ c.meta.verify_cmd }}
            </div>
            <div class="sf-drawer-card__acts">
              <button
                type="button"
                class="sf-btn-quiet"
                @click="verifyArchivedContract(c.path, c.meta.verify_cmd)"
              >
                Run Verify
              </button>
              <button
                type="button"
                class="sf-btn-quiet"
                @click="sf.reopenContract(c.path)"
              >
                Reopen
              </button>
            </div>
          </div>
        </template>

        <!-- CENTRAL ACP MEMORY DRAWER -->
        <template v-else-if="activeDrawer === 'memory'">
          <form class="sf-mem-form" @submit.prevent="addMemoryEntry">
            <select v-model="newMemDomain" class="sf-select">
              <option
                v-for="m in sf.state.domain_memory"
                :key="m.id"
                :value="m.domain"
              >
                {{ m.domain }}
              </option>
            </select>
            <input
              v-model="newMemItem"
              type="text"
              class="sf-input"
              placeholder="Add durable project invariant or gotcha…"
            />
            <button
              type="submit"
              class="sf-btn-primary"
              :disabled="!newMemItem.trim()"
            >
              Save
            </button>
          </form>

          <div
            v-for="m in sf.state.domain_memory"
            :key="m.id"
            class="sf-drawer-card"
          >
            <div class="sf-drawer-card__top">
              <strong>{{ m.domain }}</strong>
              <span class="sf-muted-pill">{{ m.items.length }}</span>
            </div>
            <div class="sf-mono-sm">{{ m.files }}</div>
            <ul v-if="m.items.length" class="sf-mem-list">
              <li v-for="(item, idx) in m.items" :key="idx">
                <span>{{ item }}</span>
                <button
                  type="button"
                  class="sf-x-mini"
                  title="Remove memory item"
                  @click="sf.removeMemoryItem(m.id, idx)"
                >
                  ×
                </button>
              </li>
            </ul>
            <div v-else class="sf-drawer-empty sf-drawer-empty--sm">
              Empty — agents automatically save gotchas here via <code>specflow_memory_save</code>.
            </div>
          </div>
        </template>

        <!-- ROUTING & MACHINES DRAWER -->
        <template v-else-if="activeDrawer === 'routing'">
          <div class="sf-drawer-card">
            <div class="sf-drawer-card__top">
              <strong>Routing Policy</strong>
            </div>
            <select
              class="sf-select"
              :value="sf.state.routing_prefs.policy"
              @change="
                updateRoutingPolicy(
                  ($event.target as HTMLSelectElement).value as SpecFlowRoutingPolicy
                )
              "
            >
              <option value="auto_warm">Auto-match warm team (spawn if cold/busy)</option>
              <option value="reuse_only">Reuse warm team only</option>
              <option value="spawn_fresh">Always spawn fresh worker</option>
              <option value="pinned">Pin to specific agent</option>
            </select>

            <label v-if="sf.state.routing_prefs.policy === 'pinned'" class="sf-field">
              <span>Pinned Agent</span>
              <select
                v-model="sf.state.routing_prefs.pinned_agent_id"
                class="sf-select"
                @change="sf.scheduleSaveState()"
              >
                <option :value="null">Choose agent…</option>
                <option
                  v-for="ag in sf.projectAgents"
                  :key="ag.entity_id"
                  :value="ag.entity_id"
                >
                  {{ sf.agentDisplayName(ag) }}
                </option>
              </select>
            </label>

            <label class="sf-field">
              <span>Explore Model Preference</span>
              <input
                v-model="sf.state.routing_prefs.explore_model"
                type="text"
                class="sf-input"
                @change="sf.scheduleSaveState()"
              />
            </label>
            <label class="sf-field">
              <span>Build Model Preference</span>
              <input
                v-model="sf.state.routing_prefs.build_model"
                type="text"
                class="sf-input"
                @change="sf.scheduleSaveState()"
              />
            </label>
          </div>

          <div class="sf-drawer-card">
            <div class="sf-drawer-card__top">
              <strong>Connected Machines</strong>
              <span class="sf-muted-pill">{{ app.managedInfras.length }}</span>
            </div>
            <div v-if="app.managedInfras.length === 0" class="sf-drawer-empty sf-drawer-empty--sm">
              Running on local MetroDeck daemon.
            </div>
            <div
              v-for="inf in app.managedInfras"
              :key="inf.id"
              class="sf-mach-row"
            >
              <span
                class="sf-mach-dot"
                :class="
                  (inf.health || '').toLowerCase() === 'offline' ? 'is-off' : 'is-on'
                "
              />
              <span>{{ inf.name }}</span>
              <span class="sf-muted-pill">{{ inf.health || 'online' }}</span>
            </div>
          </div>
        </template>
      </div>
    </aside>

    <!-- ================================================================
         MODALS (QUICK ASK / CREATE / MOVE / SHIP / NEW AGENT)
         ================================================================ -->
    <!-- Quick Ask (Ctrl+K) -->
    <div v-if="quickAskOpen" class="sf-modal-overlay" @click.self="quickAskOpen = false">
      <div class="sf-modal sf-modal--lg">
        <div class="sf-modal__head">
          <strong>Quick Ask</strong>
          <span class="sf-muted-pill">Uses Central ACP Memory · temporary unless saved</span>
          <button type="button" class="sf-icon-square" @click="quickAskOpen = false">×</button>
        </div>
        <form class="sf-qa-form" @submit.prevent="submitQuickAsk">
          <input
            v-model="quickAskQuery"
            type="text"
            class="sf-input"
            autofocus
            placeholder="Ask anything about this codebase or active specs…"
          />
          <button
            type="submit"
            class="sf-btn-primary"
            :disabled="!quickAskQuery.trim()"
          >
            Ask
          </button>
        </form>
        <div class="sf-qa-list">
          <div v-if="sf.quickAskHistory.length === 0" class="sf-drawer-empty">
            No quick questions yet. Press <strong>Enter</strong> to route to the best warm agent.
          </div>
          <div v-for="item in sf.quickAskHistory" :key="item.id" class="sf-drawer-card">
            <div class="sf-drawer-card__top">
              <strong>{{ item.q }}</strong>
              <span class="sf-muted-pill">{{ item.at }}</span>
            </div>
            <p class="sf-qa-ans">{{ item.a }}</p>
            <div class="sf-drawer-card__acts">
              <button
                v-if="item.agentId"
                type="button"
                class="sf-btn-quiet"
                @click="
                  quickAskOpen = false;
                  handleSelectAgent(item.agentId!);
                "
              >
                Open {{ item.agentName }}
              </button>
              <button
                type="button"
                class="sf-btn-quiet"
                @click="promoteQuickAskToNote(item.q, item.a)"
              >
                Save as Spec Note
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- Create Note / Board / Folder / General Comment Modal -->
    <div v-if="createModal" class="sf-modal-overlay" @click.self="createModal = null">
      <form class="sf-modal" @submit.prevent="handleCreateSubmit">
        <div class="sf-modal__head">
          <strong>
            {{
              createModal.kind === 'note'
                ? 'New Spec Note'
                : createModal.kind === 'board'
                  ? 'New Spatial Canvas Board'
                  : createModal.kind === 'deck'
                    ? 'New Presentation'
                    : createModal.kind === 'folder'
                      ? 'New Folder'
                      : 'New General Comment'
            }}
          </strong>
          <button type="button" class="sf-icon-square" @click="createModal = null">×</button>
        </div>
        <div v-if="createModal.kind === 'deck'" class="sf-field">
          <span>Presentation Mode</span>
          <div class="sf-deck-mode-picker">
            <button
              type="button"
              class="sf-deck-mode-opt"
              :class="{ 'is-active': (createModal.deckMode ?? 'slides') === 'slides' }"
              data-testid="sf-deck-mode-slides"
              @click="createModal.deckMode = 'slides'"
            >
              <strong>Slide Builder</strong>
              <span>PowerPoint-style structured slides &amp; layouts</span>
            </button>
            <button
              type="button"
              class="sf-deck-mode-opt"
              :class="{ 'is-active': createModal.deckMode === 'html' }"
              data-testid="sf-deck-mode-html"
              @click="createModal.deckMode = 'html'"
            >
              <strong>HTML-Driven</strong>
              <span>Custom HTML / CSS / JS slides for rich agent visuals</span>
            </button>
          </div>
        </div>
        <label v-if="createModal.kind !== 'comment'" class="sf-field">
          <span>Parent Folder</span>
          <select
            :value="createModal.folder ?? ''"
            class="sf-select"
            @change="createModal.folder = ($event.target as HTMLSelectElement).value || null"
          >
            <option v-for="f in folderOptions" :key="f" :value="f">
              {{ formatFolderSelectLabel(f) }}
            </option>
          </select>
        </label>
        <input
          v-model="createModal.value"
          type="text"
          class="sf-input"
          autofocus
          :placeholder="
            createModal.kind === 'comment'
              ? 'Ask the team a question about this spec…'
              : createModal.kind === 'folder'
                ? 'Folder name or nested path (e.g. Mobile/Auth)'
                : createModal.kind === 'deck'
                  ? 'Deck title (e.g. Q3-Architecture-Review)'
                  : 'Title (e.g. Auth-Session-Refresh)'
          "
        />
        <div class="sf-modal__foot">
          <button type="button" class="sf-btn-ghost" @click="createModal = null">Cancel</button>
          <button type="submit" class="sf-btn-primary" :disabled="!createModal.value.trim()">
            Create
          </button>
        </div>
      </form>
    </div>

    <!-- Move to Folder Modal -->
    <div v-if="moveModalOpen" class="sf-modal-overlay" @click.self="moveModalOpen = false">
      <form class="sf-modal" @submit.prevent="handleMoveConfirm">
        <div class="sf-modal__head">
          <strong>
            {{ moveEntryTarget?.kind === 'folder' ? 'Move Folder' : 'Move to Folder' }}
          </strong>
          <button type="button" class="sf-icon-square" @click="moveModalOpen = false">×</button>
        </div>
        <select v-model="moveTargetFolder" class="sf-select">
          <option v-for="f in moveFolderOptions" :key="f" :value="f">
            {{ formatFolderSelectLabel(f) }}
          </option>
        </select>
        <div class="sf-modal__foot">
          <button type="button" class="sf-btn-ghost" @click="moveModalOpen = false">Cancel</button>
          <button type="submit" class="sf-btn-primary">Move</button>
        </div>
      </form>
    </div>

    <!-- Ship & Archive as Contract Modal -->
    <div v-if="shipModal" class="sf-modal-overlay" @click.self="shipModal = null">
      <form class="sf-modal" @submit.prevent="confirmShipContract">
        <div class="sf-modal__head">
          <strong>Ship &amp; Archive as Contract</strong>
          <button type="button" class="sf-icon-square" @click="shipModal = null">×</button>
        </div>
        <label class="sf-field">
          <span>Owned Files / Globs (optional)</span>
          <input
            v-model="shipModal.ownedGlobs"
            type="text"
            class="sf-input"
            placeholder="crates/metrodeck-server/src/auth/**"
          />
        </label>
        <label class="sf-field">
          <span>Deterministic Verify Command</span>
          <input
            v-model="shipModal.verifyCmd"
            type="text"
            class="sf-input"
            placeholder="cargo test -p metrodeck-server auth"
          />
        </label>
        <div class="sf-modal__foot">
          <button type="button" class="sf-btn-ghost" @click="shipModal = null">Cancel</button>
          <button type="submit" class="sf-btn-primary">Archive Contract</button>
        </div>
      </form>
    </div>

    <!-- New Agent Modal -->
    <div v-if="newAgentModal" class="sf-modal-overlay" @click.self="newAgentModal = null">
      <form class="sf-modal" @submit.prevent="confirmNewAgent">
        <div class="sf-modal__head">
          <strong>Spawn Team Agent</strong>
          <button type="button" class="sf-icon-square" @click="newAgentModal = null">×</button>
        </div>
        <label class="sf-field">
          <span>Agent Name</span>
          <input
            v-model="newAgentModal.name"
            type="text"
            class="sf-input"
            autofocus
            placeholder="e.g. rust-core"
          />
        </label>
        <div class="sf-field-grid">
          <label class="sf-field">
            <span>Runtime</span>
            <select v-model="newAgentModal.runtime" class="sf-select">
              <option value="agy">Antigravity (agy)</option>
              <option value="claude">Claude Code</option>
              <option value="codex">Codex</option>
            </select>
          </label>
          <label class="sf-field">
            <span>Transport</span>
            <select v-model="newAgentModal.transport" class="sf-select">
              <option value="acp">ACP</option>
              <option value="tmux">Terminal (PTY)</option>
            </select>
          </label>
        </div>
        <label class="sf-field">
          <span>Target Machine</span>
          <select v-model="newAgentModal.infraId" class="sf-select">
            <option value="">Default / Local Daemon</option>
            <option v-for="inf in app.managedInfras" :key="inf.id" :value="inf.id">
              {{ inf.name }} ({{ inf.health || 'online' }})
            </option>
          </select>
        </label>
        <div class="sf-field-grid">
          <label class="sf-field">
            <span>Domain</span>
            <input v-model="newAgentModal.domain" type="text" class="sf-input" />
          </label>
          <label class="sf-field">
            <span>Router Keywords</span>
            <input
              v-model="newAgentModal.specialty"
              type="text"
              class="sf-input"
              placeholder="rust, db, mcp"
            />
          </label>
        </div>
        <div class="sf-modal__foot">
          <button type="button" class="sf-btn-ghost" @click="newAgentModal = null">Cancel</button>
          <button type="submit" class="sf-btn-primary" :disabled="!newAgentModal.name.trim()">
            Spawn Agent
          </button>
        </div>
      </form>
    </div>

    <AeNoteDeleteModal
      :target="pendingDeleteSpec"
      :entries="sf.notesTree"
      :deleting="deletingSpec"
      :error-msg="deleteSpecError"
      noun-override="Spec"
      @cancel="cancelDeleteActiveSpec"
      @confirm="confirmDeleteActiveSpec"
    />
  </div>
</template>

<style scoped>
.sf-shell {
  position: relative;
  display: flex;
  width: 100%;
  height: 100%;
  min-height: 0;
  overflow: hidden;
  background: var(--ae-bg-base, #0b0d12);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-sidebar-slot {
  height: 100%;
  flex-shrink: 0;
  display: flex;
}

.sf-backdrop {
  display: none;
}

.sf-stage {
  flex: 1 1 auto;
  min-width: 0;
  height: 100%;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

/* Opinionated Minimal Top Bar */
.sf-topbar {
  height: 48px;
  flex-shrink: 0;
  padding: 0 16px;
  display: grid;
  grid-template-columns: 1fr auto 1fr;
  align-items: center;
  gap: 12px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, #10121a);
}

.sf-topbar__left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.sf-topbar__center {
  display: flex;
  align-items: center;
  justify-content: center;
}

.sf-topbar__right {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
}

.sf-history-group {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.sf-hist-toggle-btn {
  height: 30px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 12px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.sf-hist-toggle-btn:hover {
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-hist-toggle-btn.is-active {
  border-color: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 48%, transparent);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-hist-badge {
  font-size: 10.5px;
  padding: 0 5px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.08);
  color: var(--ae-text-muted, #9aa3b8);
}

.sf-icon-square:disabled {
  opacity: 0.35;
  cursor: default;
}

.sf-mobile-nav-btn {
  display: none;
  width: 30px;
  height: 30px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  border-radius: 7px;
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.sf-status-btn {
  width: 26px;
  height: 26px;
  border: none;
  border-radius: 6px;
  background: transparent;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.sf-status-btn:hover {
  background: rgba(255, 255, 255, 0.06);
}

.sf-crumb {
  display: flex;
  align-items: baseline;
  gap: 5px;
  min-width: 0;
  overflow: hidden;
}

.sf-crumb__folder {
  font-size: 12.5px;
  color: var(--ae-text-muted, #8a92a6);
  white-space: nowrap;
}

.sf-crumb__title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary, #f3f4fa);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-saving-tag {
  font-size: 11px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-view-toggle {
  display: inline-flex;
  padding: 2px;
  border-radius: 8px;
  background: var(--ae-bg-base, #0b0d12);
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.sf-view-toggle__btn {
  height: 26px;
  padding: 0 12px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.sf-view-toggle__btn.is-active {
  background: var(--ae-bg-surface, #1a1e2c);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-view-dot--alert {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-amber-fg, #f59e0b);
}

.sf-view-dot--ctx {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-accent-primary, #8b7dff);
}

.sf-context-stage {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-height: 0;
  height: 100%;
}

.sf-context-banner {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 18px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 6%, var(--ae-bg-elevated, #10121a));
  flex-wrap: wrap;
}

.sf-context-banner__info {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex-wrap: wrap;
}

.sf-context-badge {
  font-size: 10.5px;
  font-weight: 700;
  padding: 2px 7px;
  border-radius: 5px;
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 18%, transparent);
  color: var(--ae-accent-primary, #a5b4fc);
  border: 1px solid color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 36%, transparent);
}

.sf-context-banner__path {
  font-size: 11.5px;
  color: var(--ae-text-secondary, #c2c9d6);
}

.sf-context-banner__hint {
  font-size: 12px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-context-banner__acts {
  display: flex;
  align-items: center;
  gap: 6px;
}

.sf-explore-btn {
  height: 30px;
  padding: 0 11px;
  border-radius: 7px;
  border: 1px solid color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 48%, transparent);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
}

.sf-explore-btn:hover:not(:disabled) {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 26%, transparent);
}

.sf-explore-btn:disabled {
  opacity: 0.65;
  cursor: wait;
}

.sf-explore-ico.is-spin {
  animation: sf-spin 1.1s linear infinite;
}

@keyframes sf-spin {
  to {
    transform: rotate(360deg);
  }
}

.sf-diff-pill {
  font-size: 10.5px;
  font-weight: 700;
  padding: 0 6px;
  border-radius: 999px;
  background: var(--ae-accent-primary, #8b7dff);
  color: #0b0d12;
}

.sf-menu-wrap {
  position: relative;
}

.sf-owner-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 30px;
  max-width: 170px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  white-space: nowrap;
  transition: background 120ms ease, border-color 120ms ease, color 120ms ease;
}

.sf-owner-btn:hover {
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-owner-btn.is-assigned {
  border-color: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 42%, transparent);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 12%, transparent);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-owner-btn.is-missing {
  border-color: color-mix(in srgb, var(--ae-warning, #f59e0b) 45%, transparent);
  color: var(--ae-warning, #f59e0b);
}

.sf-owner-btn__lbl {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-owner-menu {
  min-width: 235px;
  max-height: 320px;
  overflow-y: auto;
}

.sf-owner-opt__check {
  width: 12px;
  font-size: 11px;
  color: var(--ae-accent-primary, #a59bff);
  flex-shrink: 0;
  text-align: center;
}

.sf-owner-opt__name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-owner-opt__meta {
  font-size: 10.5px;
  color: var(--ae-text-muted, #8a92a6);
  font-family: var(--ae-font-mono, monospace);
}

.sf-owner-menu__empty {
  padding: 6px 10px;
  font-size: 11.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-icon-square {
  width: 30px;
  height: 30px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 15px;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.sf-icon-square:hover {
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-pop-menu {
  position: absolute;
  top: 36px;
  right: 0;
  min-width: 215px;
  padding: 6px;
  border-radius: 10px;
  background: var(--ae-bg-surface, #161925);
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  box-shadow: 0 12px 32px rgba(0, 0, 0, 0.5);
  z-index: 40;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.sf-pop-item {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 7px 10px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12.5px;
  cursor: pointer;
  text-align: left;
}

.sf-pop-item:hover {
  background: rgba(255, 255, 255, 0.07);
}

.sf-pop-item--muted {
  color: var(--ae-text-muted, #8a92a6);
}

.sf-pop-item--danger {
  color: var(--ae-danger-fg, #f87171);
}

.sf-pop-divider {
  height: 1px;
  margin: 4px 6px;
  background: var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.sf-pop-label {
  padding: 4px 10px 2px;
  font-size: 10.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--ae-text-muted, #8a92a6);
}

/* Sticky Needs Input permission strip directly on Note */
.sf-note-perm-strip {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 18px;
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 16%, var(--ae-bg-elevated, #12151e));
  border-bottom: 1px solid color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 55%, transparent);
  font-size: 12.5px;
}

.sf-note-perm-strip__text {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-note-perm-strip__acts {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.sf-strip-btn {
  height: 26px;
  padding: 0 10px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.22));
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}

.sf-strip-btn--bright {
  background: var(--ae-amber-fg, #f59e0b);
  border-color: var(--ae-amber-fg, #f59e0b);
  color: #0b0d12;
}

.sf-stage-body {
  flex: 1 1 auto;
  min-height: 0;
  overflow: clip;
  display: flex;
  flex-direction: column;
}

.sf-canvas-wrap {
  flex: 1 1 auto;
  min-height: 0;
  overflow: clip;
  display: flex;
}

.sf-empty-stage {
  margin: auto;
  max-width: 440px;
  padding: 32px;
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
}

.sf-empty-stage h2 {
  margin: 0;
  font-size: 20px;
  font-weight: 700;
}

.sf-empty-stage p {
  margin: 0;
  font-size: 13.5px;
  line-height: 1.5;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-empty-stage__acts {
  display: flex;
  gap: 10px;
  margin-top: 6px;
}

/* Full-screen Comment Chat */
.sf-fs-chat {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
}

.sf-sep {
  opacity: 0.35;
}

.sf-fs-who {
  font-weight: 600;
  font-size: 13.5px;
}

.sf-fs-anchor {
  font-size: 12.5px;
  color: var(--ae-text-muted, #8a92a6);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-state-chip {
  font-size: 11.5px;
  padding: 3px 9px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.07);
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-fs-scroll {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 24px 28px;
}

.sf-fs-inner {
  max-width: 720px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.sf-fs-quote {
  margin: 0;
  padding: 10px 14px;
  border-left: 3px solid var(--ae-accent-primary, #8b7dff);
  background: rgba(255, 255, 255, 0.03);
  border-radius: 0 8px 8px 0;
  font-size: 13px;
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-fs-msg,
.sf-fs-msg__who,
.sf-tr-msg__who {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-fs-msg--user .sf-fs-msg__who,
.sf-tr-msg--user .sf-tr-msg__who {
  color: var(--ae-accent-primary, #a59bff);
}

.sf-fs-msg__body,
.sf-tr-msg__body {
  font-size: 14px;
  line-height: 1.55;
}

.sf-fs-composer {
  flex-shrink: 0;
  padding: 12px 24px 16px;
  border-top: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, #10121a);
}

.sf-fs-composer__inner {
  max-width: 720px;
  margin: 0 auto;
  display: flex;
  gap: 8px;
}

/* Recall mode has to be obvious: Enter means "save this queued message", not "send". */
.sf-recall-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  max-width: 720px;
  width: calc(100% - 48px);
  margin: 0 auto 8px;
  padding: 6px 10px;
  border-radius: 8px;
  background: var(--ae-amber-bg, rgba(234, 179, 8, 0.1));
  border: 1px solid var(--ae-amber-border, rgba(234, 179, 8, 0.32));
  font-size: 11.5px;
  color: var(--ae-amber-fg, #eab308);
}

.sf-recall-bar__label {
  font-weight: 600;
}

.sf-recall-bar__keys {
  margin-left: auto;
  font-size: 10.5px;
  color: var(--ae-text-muted, #8b93a7);
}

.sf-queue-item--recalled {
  background: var(--ae-amber-bg, rgba(234, 179, 8, 0.1));
}

/* Docked queued-prompt tray (mirrors Work's `.t3-queue-tray`) */
.sf-queue-tray {
  flex-shrink: 0;
  /* Matches `.sf-fs-composer__inner`'s effective width (its form adds 24px of side padding), so
     the tray stays aligned with the composer at every pane width. */
  max-width: 720px;
  width: calc(100% - 48px);
  margin: 0 auto 10px;
  border-radius: 10px;
  overflow: hidden;
  background: var(--ae-bg-surface, #141720);
  border: 1px solid var(--ae-amber-border, rgba(234, 179, 8, 0.32));
}

.sf-queue-tray__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 12px;
  background: var(--ae-amber-bg, rgba(234, 179, 8, 0.1));
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.sf-queue-tray__title {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 11.5px;
  font-weight: 650;
  color: var(--ae-amber-fg, #eab308);
}

.sf-queue-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--ae-amber-fg, #eab308);
  flex-shrink: 0;
  animation: sf-queue-pulse 1.6s ease-in-out infinite;
}

@keyframes sf-queue-pulse {
  50% {
    opacity: 0.4;
  }
}

.sf-queue-tray__hint {
  font-size: 11px;
  color: var(--ae-text-muted, #8b93a7);
}

.sf-queue-list {
  display: flex;
  flex-direction: column;
  max-height: 156px;
  overflow-y: auto;
}

.sf-queue-item {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 7px 10px 7px 12px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.sf-queue-item:last-child {
  border-bottom: none;
}

.sf-queue-item--sending {
  opacity: 0.85;
}

.sf-queue-idx {
  width: 18px;
  height: 18px;
  border-radius: 5px;
  background: var(--ae-bg-sunken, #0d0f16);
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  color: var(--ae-text-muted, #8b93a7);
  font-size: 10.5px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.sf-queue-text {
  flex: 1;
  min-width: 0;
  font-size: 12.5px;
  line-height: 1.4;
  color: var(--ae-text-primary, #f3f4fa);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
}

.sf-queue-pill {
  flex-shrink: 0;
  padding: 1px 6px;
  border-radius: 999px;
  border: 1px solid var(--ae-amber-border, rgba(234, 179, 8, 0.32));
  background: var(--ae-amber-bg, rgba(234, 179, 8, 0.1));
  color: var(--ae-amber-fg, #eab308);
  font-size: 10px;
}

.sf-queue-edit {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 6px;
}

.sf-queue-edit__input {
  flex: 1;
  min-width: 0;
  height: 28px;
}

.sf-btn-xs {
  height: 26px;
  padding: 0 9px;
  font-size: 11px;
}

.sf-queue-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.sf-queue-send {
  height: 24px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-accent-border, rgba(139, 125, 255, 0.4));
  background: var(--ae-accent-primary-soft, rgba(139, 125, 255, 0.14));
  color: var(--ae-accent-primary, #8b7dff);
  font-family: inherit;
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}

.sf-queue-send:hover:not(:disabled) {
  background: var(--ae-accent-primary, #8b7dff);
  color: #0b0d12;
}

.sf-queue-send:disabled,
.sf-queue-icon:disabled {
  opacity: 0.6;
  cursor: default;
}

.sf-queue-icon {
  width: 24px;
  height: 24px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted, #8b93a7);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.sf-queue-icon:hover:not(:disabled) {
  background: var(--ae-bg-sunken, #0d0f16);
  border-color: var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-queue-icon--danger:hover:not(:disabled) {
  background: var(--ae-rose-bg, rgba(244, 63, 94, 0.12));
  border-color: var(--ae-rose-border, rgba(244, 63, 94, 0.32));
  color: var(--ae-rose-fg, #fb7185);
}

/* Agents Cockpit */
.sf-agent-cockpit {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
}

.sf-agent-meta-bar {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 8px 16px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
  background: var(--ae-bg-base, #0b0d12);
  flex-wrap: wrap;
}

.sf-meta-field {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 11.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-meta-field--grow {
  flex: 1 1 240px;
}

.sf-meta-input {
  height: 26px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: var(--ae-bg-elevated, #10121a);
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12px;
  flex: 1 1 auto;
  min-width: 120px;
}

.sf-meta-check {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--ae-text-secondary, #b5bccb);
  cursor: pointer;
}

.sf-term-wrap {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
}

.sf-agent-stream-wrap {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.sf-agent-stream-scroll {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 20px 28px;
}

.sf-agent-stream-inner {
  max-width: 780px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.sf-empty-transcript {
  font-size: 13px;
  color: var(--ae-text-muted, #8a92a6);
  padding: 20px 0;
}

.sf-perm-box {
  padding: 12px 14px;
  border-radius: 9px;
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 12%, var(--ae-bg-elevated, #12151e));
  border: 1px solid color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 50%, transparent);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sf-perm-box__title {
  font-size: 12px;
  font-weight: 700;
  color: var(--ae-amber-fg, #fbbf24);
}

.sf-perm-box__text {
  margin: 0;
  font-size: 13px;
  line-height: 1.45;
  white-space: pre-wrap;
}

.sf-perm-box__acts {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}

/* Right Slide-Over Drawer */
.sf-drawer {
  width: 360px;
  max-width: 92vw;
  flex-shrink: 0;
  height: 100%;
  display: flex;
  flex-direction: column;
  background: var(--ae-bg-elevated, #10121a);
  border-left: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.1));
  z-index: 20;
}

.sf-drawer__head {
  height: 48px;
  padding: 0 14px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.sf-drawer__title {
  font-size: 13.5px;
  font-weight: 700;
}

.sf-drawer__body {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 14px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.sf-drawer-empty {
  font-size: 12.5px;
  color: var(--ae-text-muted, #8a92a6);
  line-height: 1.5;
}

.sf-drawer-empty--sm {
  font-size: 11.5px;
}

.sf-drawer-card {
  padding: 12px;
  border-radius: 9px;
  background: var(--ae-bg-base, #0b0d12);
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sf-drawer-card__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 13px;
}

.sf-drawer-card__acts {
  display: flex;
  align-items: center;
  gap: 8px;
}

.sf-mono-sm {
  font-family: var(--ae-font-mono, monospace);
  font-size: 11.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-mem-form {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sf-mem-list {
  margin: 0;
  padding-left: 16px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  font-size: 12.5px;
}

.sf-mem-list li {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
}

.sf-x-mini {
  border: none;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  cursor: pointer;
  padding: 0 4px;
}

.sf-x-mini:hover {
  color: var(--ae-danger-fg, #f87171);
}

.sf-mach-row {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12.5px;
}

.sf-mach-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
}

.sf-mach-dot.is-on {
  background: var(--ae-emerald-fg, #34d399);
}

.sf-mach-dot.is-off {
  background: var(--ae-danger-fg, #f87171);
}

/* Modals */
.sf-modal-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.62);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  z-index: 60;
}

.sf-modal {
  width: 420px;
  max-width: 100%;
  padding: 16px;
  border-radius: 12px;
  background: var(--ae-bg-elevated, #12151e);
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  box-shadow: 0 20px 50px rgba(0, 0, 0, 0.55);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.sf-modal--lg {
  width: 580px;
  max-height: 82vh;
}

.sf-modal__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 14px;
}

.sf-modal__foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}

.sf-qa-form {
  display: flex;
  gap: 8px;
}

.sf-qa-list {
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
  max-height: 46vh;
}

.sf-qa-ans {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
  font-size: 12px;
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-field-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}

.sf-deck-mode-picker {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}

.sf-deck-mode-opt {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 3px;
  padding: 9px 11px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  background: var(--ae-bg-base, #0b0d12);
  color: var(--ae-text-secondary, #c7cee0);
  text-align: left;
  cursor: pointer;
  transition: border-color 120ms ease, background 120ms ease;
}

.sf-deck-mode-opt strong {
  font-size: 12.5px;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-deck-mode-opt span {
  font-size: 11px;
  line-height: 1.35;
  color: var(--ae-text-muted, #8e96aa);
}

.sf-deck-mode-opt.is-active {
  border-color: var(--ae-accent-primary, #8b7dff);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 12%, var(--ae-bg-base, #0b0d12));
}

.sf-input,
.sf-select {
  height: 35px;
  padding: 0 11px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  background: var(--ae-bg-base, #0b0d12);
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 13px;
  outline: none;
  flex: 1 1 auto;
}

.sf-input:focus,
.sf-select:focus {
  border-color: var(--ae-accent-primary, #8b7dff);
}

/* `.sf-input` pins a 35px height, which a growing textarea cannot live with. */
.sf-composer-area {
  height: auto;
  min-height: 35px;
  max-height: 160px;
  padding: 8px 11px;
  /* A textarea does not inherit the UI font on its own. */
  font-family: inherit;
  line-height: 1.5;
  resize: none;
  overflow-y: auto;
}

/* Keep the buttons on the baseline as the textarea grows upward. */
.sf-fs-composer__inner {
  align-items: flex-end;
}

.sf-composer-now {
  flex: 0 0 auto;
  transition: background-color 110ms ease, border-color 110ms ease, color 110ms ease, box-shadow 110ms ease;
}

.sf-composer-now--armed {
  background: var(--ae-accent-primary, #8b7dff);
  border-color: var(--ae-accent-primary, #8b7dff);
  color: #0b0d12;
  font-weight: 700;
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 26%, transparent);
}

.sf-btn-primary--demoted {
  background: transparent;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.16));
  color: var(--ae-text-muted, #8a92a6);
  font-weight: 600;
}

.sf-btn-primary--force-queued {
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 26%, transparent);
}

.sf-muted-pill {
  font-size: 11px;
  padding: 2px 7px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.07);
  color: var(--ae-text-muted, #8a92a6);
}

.sf-btn-primary {
  height: 35px;
  padding: 0 14px;
  border-radius: 7px;
  border: none;
  background: var(--ae-accent-primary, #8b7dff);
  color: #0b0d12;
  font-size: 12.5px;
  font-weight: 700;
  cursor: pointer;
}

.sf-btn-primary:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

/*
 * A send in flight. The button is disabled while sending, and `:disabled` alone just dims it —
 * motion is what separates "working on it" from "broken".
 */
.sf-btn-primary[aria-busy='true'] {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  /* Full strength while busy: this is activity, not an unavailable control. */
  opacity: 1;
  cursor: progress;
}

.sf-send-spinner {
  width: 12px;
  height: 12px;
  border-radius: 999px;
  border: 1.5px solid rgba(11, 13, 18, 0.3);
  border-top-color: #0b0d12;
  animation: sf-send-spin 0.85s linear infinite;
  flex-shrink: 0;
}

@keyframes sf-send-spin {
  to {
    transform: rotate(360deg);
  }
}

@media (prefers-reduced-motion: reduce) {
  .sf-send-spinner {
    animation-duration: 2.4s;
  }
}

.sf-btn-ghost {
  height: 35px;
  padding: 0 13px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.16));
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
}

.sf-btn-quiet {
  height: 28px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 12px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.sf-btn-quiet:hover {
  color: var(--ae-text-primary, #f3f4fa);
  border-color: var(--ae-border-default, rgba(255, 255, 255, 0.2));
}

@media (max-width: 959px) {
  .sf-mobile-nav-btn {
    display: inline-flex;
  }

  .sf-sidebar-slot {
    position: fixed;
    top: calc(50px + var(--ae-safe-top, 0px));
    left: 0;
    bottom: calc(var(--ae-bottom-nav-height, 58px) + var(--ae-safe-bottom, 0px));
    z-index: 50;
    transform: translateX(-105%);
    transition: transform 0.18s ease;
  }

  .sf-sidebar-slot.is-mobile-open {
    transform: translateX(0);
  }

  .sf-backdrop {
    display: block;
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.55);
    z-index: 45;
  }

  .sf-topbar {
    grid-template-columns: auto minmax(0, 1fr) auto;
    gap: 6px;
    padding: 0 10px;
  }

  .sf-topbar__left,
  .sf-topbar__center,
  .sf-topbar__right {
    min-width: 0;
  }

  .sf-topbar__right {
    overflow-x: auto;
    scrollbar-width: none;
  }

  .sf-topbar__right::-webkit-scrollbar {
    display: none;
  }

  .sf-hist-toggle-lbl {
    display: none;
  }
}

@media (max-width: 640px) {
  .sf-topbar {
    grid-template-columns: auto minmax(0, 1fr);
    height: auto;
    min-height: 46px;
    padding: 6px 10px;
  }

  .sf-topbar__right {
    grid-column: 1 / -1;
    justify-content: flex-start;
    padding-top: 2px;
  }
}
</style>

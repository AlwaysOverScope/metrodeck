<script setup lang="ts">
import { computed, nextTick, onActivated, onDeactivated, onMounted, onUnmounted, reactive, ref, shallowReactive, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore, type QueuedPromptItem } from '@/stores/app';
import { useCollabStore } from '@/stores/collab';
import { useSettingsStore } from '@/stores/settings';
import {
  formatCollaboratorLabel,
  makeDraftRoomId,
  makeProjectRoomId,
  reconcileIncomingDraftClear,
  shouldAutoPublishLocalDraftOnSnapshot,
} from '@/utils/collabReconcile';
import {
  dedupeLegacyHostsAgainstInfras,
  dedupeManagedInfrasWithAliases,
  isLocalSubEnvironmentHost,
  isRawIpOrUrlName,
  isSelfDesktopMachineInfra,
} from '@/utils/cloudPeerMerge';
import {
  evaluateSpawnRuntimeAvailability,
  pickPreferredEnabledRuntime,
  type SpawnRuntimeAvailability,
  type SpawnRuntimeId,
} from '@/utils/spawnRuntimeAuth';
import {
  applyTextOp,
  assignCollaboratorColor,
  CollabDraftOtSession,
  transformCursorRange,
} from '@/utils/collabTextOt';
import AeCollabCursorsOverlay from '@/components/AeCollabCursorsOverlay.vue';
import AgentCapsulesModal from '@/components/AgentCapsulesModal.vue';
import { base64ToUint8Array, formatCapsuleBytes } from '@/utils/agentCapsules';
import { durableStorage } from '@/services/storage';
import {
  formatCompactDuration,
  formatExactClock,
  formatRelativeAgeShort,
} from '@/utils/sessionTiming';
import {
  sessionScrollStore,
  shouldAutoScrollOnUpdate,
  shouldIgnoreProgrammaticScrollEvent,
} from '@/utils/chatScroll';
import {
  deduplicateSessionName,
  nextIncrementedSessionName,
} from '@/utils/sessionNaming';
import {
  CUSTOM_MODEL_VALUE,
  formatSessionModelBadge,
  getEffortOptionsForRuntime,
  getModelOptionsForRuntime,
  normalizeModelRuntimeKey,
  parseStoredModelSelection,
  resolveModelAndEffortForSubmission,
  type ModelRuntimeKey,
} from '@/utils/modelCatalog';
import {
  resolveWorkHotkeyAction,
  shouldAutoFocusComposerOnKey,
} from '@/utils/workHotkeys';
import { queueTrayHint } from '@/utils/queueHint';
import { compareManualOrder, pruneManualOrder, reorderSessionKeys } from '@/utils/sessionOrder';
import {
  dragCarriesText,
  dropTargetRefusalMessage,
  droppedPromptRefusalMessage,
  prepareDroppedPrompt,
  resolveDropTarget,
} from '@/utils/dropTextToAgent';
import {
  SCROLL_SETTLE_MS,
  browserScrollWorkTiming,
  createScrollWorkScheduler,
} from '@/utils/scrollWorkScheduler';
import {
  backgroundPillCompactLabel,
  backgroundPillLabel,
  splitBackgroundActivity,
} from '@/utils/backgroundActivity';
import { sendProgress } from '@/utils/sendProgress';
import {
  computeProgressRingMetrics,
  nextSimulatedUploadProgress,
  resolveAttachmentsForSend,
  type AttachmentUploadResult,
  type AttachmentUploadStatus,
} from '@/utils/attachmentUpload';
import {
  RESUME_IMPORTANT_AWAY_MS,
  evaluateSessionSyncIndicator,
  mergeSessionSyncReason,
  shouldSkipRedundantTranscriptFetch,
  type SessionSyncReason,
} from '@/utils/sessionSyncIndicator';
import {
  buildChatFeedQueueNorms,
  findOrphanedOutboxPrompts,
  loadPersistedLocalPending,
  normalizePendingBubbleId,
  resolveBubbleDeliveryStage,
  savePersistedLocalPending,
} from '@/utils/messageDelivery';
import {
  resolveInfraRowUpdateState,
  resolveSelfRowUpdateState,
} from '@/utils/machineUpdateState';
import { transcriptHasCommand } from '@/utils/promptIdentity';
import {
  applyPendingSpawnRename,
  attachPendingSpawnCommandId,
  consumeDirectPendingSpawn,
  dropPendingSpawnByCommandId,
  enqueuePendingSpawnPrompt,
  markPendingSpawnForDelete,
  reconcilePendingSpawnList,
  removePendingSpawnPrompt,
  updatePendingSpawnPrompt,
  type PendingSpawnEntry,
  type PendingSpawnPrompt,
} from '@/utils/pendingSpawn';
import {
  buildQueuedPromptNormSet,
  echoCandidatesForPendingPrompt,
  isLocalSlashCommand,
  isPendingPromptReflected,
  newestDeliveredUserTimestamp,
  newestTranscriptMessageTimestamp,
  normalizeQueuedPromptText,
  recentUserPromptNorms,
  findQueueItemForText,
  isDuplicateQueuedTranscriptMessage,
  isLocalPendingRepresentedInQueue,
  shouldOptimisticallyQueuePrompt,
} from '@/utils/chatQueueDedup';
import { buildChatTurnMenu } from '@/utils/chatTurnMenu';
import {
  effectiveDraftTextForFlush,
  resolveInitialSelectedSessionKey,
  shouldFlushDraftValue,
} from '@/utils/chatDraftGate';
import {
  normalizeSessionQueryParam,
  resolveSessionQueryDeepLink,
  stripQueryKey,
} from '@/utils/sessionDeepLink';
import { resizeTextareaToContent } from '@/utils/composerResize';
import { describeAgentIdRefs } from '@/utils/agentIdRefs';
import {
  formatSessionNotificationTooltip,
  notificationLevelTone,
  sessionNotificationBadgeLabel,
  type SessionNotificationAlert,
  type SessionNotificationTone,
} from '@/utils/sessionNotifications';
import { compareSessionSeed, compareSessionStatus } from '@/utils/sessionOrder';
import { DRAFT_TYPING_IDLE_MS, draftTypingVisible } from '@/utils/draftTyping';
import { resolveComposerCtrlCue, resolveSendNowTarget } from '@/utils/sendNowTarget';
import { canCoreHostLocalSessions } from '@/utils/localCorePolicy';
import {
  buildUserQuestionPayload,
  isMultiSelectQuestion,
  toggleQuestionSelection,
} from '@/utils/userQuestion';
import { shouldTriggerHoverRenameKey } from '@/utils/hoverRenameShortcut';
import { interpretPromptAck } from '@/utils/promptAck';
import {
  newestFeedTimestamp,
  resolveUnreadBoundary,
  shouldMarkRead,
} from '@/utils/unreadDivider';
import {
  evaluateTranscriptSupersession,
  pendingPromptDisposition,
  shouldKeepPendingPrompt,
} from '@/utils/pendingPromptLifecycle';
import {
  formatSubwaySyncError,
  formatTranscriptFetchError,
  transcriptLoadLabel,
  transcriptLoadState,
  transcriptShowsSkeleton,
  type TranscriptLoadState,
} from '@/utils/transcriptLoadState';
import { nextNearBottomState, shouldAutoLoadOlderHistory } from '@/utils/chatScroll';
import { backgroundWorkBadge } from '@/utils/backgroundWorkBadge';
import {
  BACKGROUND_POLL_BASE_MS,
  nextUnchangedStreak,
  shouldFetchBackgroundNow,
} from '@/utils/backgroundPoll';
import { canStartRecall } from '@/utils/queueRecall';
import { useQueuedPromptEdit } from '@/composables/useQueuedPromptEdit';
import { indexLatestAgentOutputs, latestOutputForSession } from '@/utils/agentOutputIndex';
import {
  anchoredScrollTop,
  pickScrollAnchor,
  type AnchorCandidate,
  type ScrollAnchor,
} from '@/utils/scrollAnchor';
import {
  interruptTagLabel,
  parseUserInterruptMarker,
  type InterruptKind,
} from '@/utils/chatInterrupted';
import {
  formatPromptPreview,
  parsePromptMessage,
  parsePromptMessageSegments,
  type SpecialChatMessage,
} from '@/utils/specialChatMessages';
import { reconcileChatAgentStatus } from '@/utils/agentTurnStatus';
import {
  formatWorkingActivityRail,
  formatWorkingActivityStage,
  inferActivityFromTranscriptMessages,
} from '@/utils/agentActivity';
import {
  isPalerThinkingStatus,
  resolveSessionRowStateLabel,
  resolveSessionStateClass,
  resolveSessionStatusDotClass,
} from '@/utils/sessionStatusDisplay';
import {
  correlateTranscript,
  parseUserMessageParts,
  trailingInterruptDivider,
} from '@/utils/chatMessage';
import { isAndroidNativeApp, triggerHaptic } from '@/services/androidBridge';
import {
  isLocalhostUrl,
  isSafeBearerEndpoint,
  transportAwareFetch,
} from '@/services/endpointRace';
import { mergeTranscriptSnapshotForPersistence } from '@/utils/notesReconcile';
import { safeHttpUrl } from '@/utils/urlSafety';
import {
  isNativeDaemonTerminal,
  resolveActiveProjectTerminal,
  resolveConnectedRemoteInfra,
  resolveFallbackVmFolderId,
} from '@/utils/sessionGrouping';
import {
  mergeTailTranscriptPage,
  prependOlderTranscriptPage,
  trimTranscriptWindowToTail,
} from '@/utils/transcriptPagination';
import {
  formatOutboxOriginHost,
  isOutboxEntryStranded,
  shouldShowOutboxEntryInQueueTray,
} from '@/utils/syncReconcile';
import {
  DEFAULT_SECURITY_PROFILE,
  SECURITY_PROFILES,
  securityProfile,
  securityProfileFromSession,
  type SecurityProfileId,
} from '@/utils/securityProfiles';
import {
  eventToHotkeyString,
  formatHotkeyLabel,
  matchesHotkeyDown,
  matchesHotkeyUp,
} from '@/services/voiceHotkey';
import {
  isTauriRuntime,
  sshNativeClose,
  sshNativeList,
  type NativeSshSessionInfo,
} from '@/services/tauriBridge';
import {
  formatKind,
  type AgentRuntime,
  type BrowserPreviewTab,
  type ClawtreeStatus,
  type GitStatusResponse,
  type McpServerIntegration,
  type ProjectResource,
  type ProjectResourceKind,
  type ProjectVmTarget,
  type SessionExecutionTarget,
  type VmTerminalSession,
} from '@/types/protocol';
import AeTmuxTerminal from '@/components/AeTmuxTerminal.vue';
import AeVmTerminalPane from '@/components/AeVmTerminalPane.vue';
import AeBrowserPane from '@/components/AeBrowserPane.vue';
import AeMarkdown from '@/components/AeMarkdown.vue';
import AeChatFeed from '@/components/AeChatFeed.vue';
import AeSpecialMessageCard from '@/components/AeSpecialMessageCard.vue';
import AeUsageLimitsPanel from '@/components/AeUsageLimitsPanel.vue';
import AeMcpEditorModal from '@/components/AeMcpEditorModal.vue';
import { copyTextWithToast, openContextMenu, type ContextMenuItem } from '@/composables/useContextMenu';
import AeProjectGitFields, {
  buildProjectGitSetup,
  createDefaultGitFormState,
  type ProjectGitFormState,
} from '@/components/AeProjectGitFields.vue';

const app = useAppStore();
const settings = useSettingsStore();
const collab = useCollabStore();
const route = useRoute();
const router = useRouter();

const isAndroidMobile = computed(
  () => isAndroidNativeApp() || Boolean(app.platform?.is_mobile)
);

interface UnifiedSession {
  key: string;
  label: string;
  /** Daemon creation timestamp, for agent-backed rows. Seeds the rail order. */
  createdAt?: string | null;
  runtime: string;
  status: ClawtreeStatus;
  entityId?: string;
  clawtreeName?: string;
  hostId?: string;
  sandboxId?: string;
  infraId?: string | null;
  environmentId?: string | null;
  integrationId?: string | null;
  role?: string;
  folder?: string;
  projectId?: string | null;
  executionTarget?: SessionExecutionTarget;
  executionDistro?: string | null;
  /** Optimistic row shown between "Start" and the daemon reporting the real session. */
  pending?: boolean;
}

type PendingSpawn = PendingSpawnEntry;

const pendingSpawns = ref<PendingSpawn[]>([]);
/** Live agent IDs currently shutting down (or auto-deleting after an early cancel) so they vanish immediately with zero flicker. */
const deletingAgentIds = ref<Set<string>>(new Set());
/** Maps recently resolved pending placeholder keys to their live daemon entity_id. */
const resolvedPendingAgentIds = new Map<string, string>();
/** Give up on a placeholder after this long and tell the user rather than spinning forever. */
const PENDING_SPAWN_TIMEOUT_MS = 90_000;
const PENDING_SPAWN_REFRESH_DELAYS_MS = [120, 600, 1600, 4000];

function addDeletingAgentId(agentId: string) {
  if (deletingAgentIds.value.has(agentId)) return;
  const next = new Set(deletingAgentIds.value);
  next.add(agentId);
  deletingAgentIds.value = next;
}

function removeDeletingAgentId(agentId: string) {
  if (!deletingAgentIds.value.has(agentId)) return;
  const next = new Set(deletingAgentIds.value);
  next.delete(agentId);
  deletingAgentIds.value = next;
}

function isOfflineNetworkError(err: unknown): boolean {
  if (typeof navigator !== 'undefined' && navigator.onLine === false) return true;
  if (!(err instanceof Error)) return false;
  const msg = err.message.toLowerCase();
  return (
    err.name === 'TypeError' ||
    msg.includes('failed to fetch') ||
    msg.includes('networkerror') ||
    msg.includes('network request failed') ||
    msg.includes('load failed')
  );
}

async function autoShutdownCancelledAgent(agentId: string) {
  addDeletingAgentId(agentId);
  if (selectedKey.value === `agent:${agentId}`) {
    selectedKey.value = sessions.value.find((item) => item.entityId !== agentId)?.key ?? null;
  }
  try {
    await app.shutdownAgent(agentId, { silent: true });
  } catch (err) {
    app.addToast(
      'warning',
      'Could not clean up cancelled session',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    removeDeletingAgentId(agentId);
  }
}

function registerPendingSpawn(
  init: Omit<
    PendingSpawn,
    'key' | 'createdAt' | 'knownAgentIds' | 'requestedLabel' | 'pendingRename' | 'markedForDelete' | 'commandId'
  >
): PendingSpawn {
  const entry: PendingSpawn = {
    ...init,
    requestedLabel: init.label,
    pendingRename: null,
    markedForDelete: false,
    commandId: null,
    key: `pending:${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    createdAt: Date.now(),
    knownAgentIds: new Set(app.agents.map((a) => a.entity_id)),
  };
  pendingSpawns.value = [...pendingSpawns.value, entry];
  return entry;
}

function dropPendingSpawn(key: string) {
  if (!pendingSpawns.value.some((p) => p.key === key)) return;
  const wasSelected = selectedKey.value === key;
  pendingSpawns.value = pendingSpawns.value.filter((p) => p.key !== key);
  if (wasSelected) {
    selectedKey.value = sessions.value.find((item) => item.key !== key)?.key ?? null;
  }
}

function mapEntityStatusToClawtree(s: string): ClawtreeStatus {
  if (s === 'working' || s === 'provisioning') return 'working';
  if (s === 'needs_input') return 'needs_input';
  return 'idle';
}

// Track Clawtree-style "Completed" highlight: when a session finishes a turn (working -> idle),
// highlight it in emerald until the user selects/views it.
const completedKeys = ref<Set<string>>(new Set());
const prevStatusByKey = new Map<string, ClawtreeStatus>();

function isCompleted(s: UnifiedSession): boolean {
  return s.status === 'idle' && completedKeys.value.has(s.key);
}

// Custom Right-Click Context Menu for Sessions, VM Terminals, and VM Folders
const sessionCtxMenu = ref<{
  x: number;
  y: number;
  session: UnifiedSession;
} | null>(null);
const vmTermCtxMenu = ref<{
  x: number;
  y: number;
  terminal: VmTerminalSession;
} | null>(null);
const vmFolderCtxMenu = ref<{
  x: number;
  y: number;
  folder: SessionVmFolder;
} | null>(null);
const activeVmPaneRef = ref<InstanceType<typeof AeVmTerminalPane> | null>(null);
const ctxBusyShutdown = ref(false);
const ctxBusyFork = ref(false);
const showRenameModal = ref(false);
const renameTargetSession = ref<UnifiedSession | null>(null);
const renameDraft = ref('');
const renameInputEl = ref<HTMLInputElement | null>(null);
const renamingSession = ref(false);
const hoveredSessionKey = ref<string | null>(null);
const ctrlHeld = ref(false);
const interrupting = ref(false);

const projectDefaultSessionId = computed(
  () => app.getDefaultSessionForProject(activeProject.value?.id ?? null)?.entity_id ?? null
);

function ctxSetAsDefaultSession() {
  const s = sessionCtxMenu.value?.session;
  closeSessionContextMenu();
  if (!s?.entityId) return;
  app.setDefaultSessionForProject(activeProject.value?.id ?? null, s.entityId);
  app.addToast(
    'success',
    `Default quick-send target: ${s.label}`,
    'Selecting text + Ctrl+Space or Space sends directly here'
  );
}

const inFlightInterruptByAgent = new Map<string, Promise<void>>();

async function interruptActiveSession(targetEntityId?: string) {
  const entityId = targetEntityId ?? activeSession.value?.entityId;
  if (!entityId || interrupting.value) return;
  interrupting.value = true;
  let run!: Promise<void>;
  run = (async () => {
    try {
      if (localPendingPrompts[entityId]) {
        localPendingPrompts[entityId] = [];
      }
      await app.interruptAgent(entityId);
      if (activeSession.value?.entityId === entityId) {
        void fetchLiveTranscript(entityId, false);
      }
    } catch (err) {
      app.addToast('danger', 'Interrupt failed', String(err));
    } finally {
      interrupting.value = false;
      if (inFlightInterruptByAgent.get(entityId) === run) {
        inFlightInterruptByAgent.delete(entityId);
      }
    }
  })();
  inFlightInterruptByAgent.set(entityId, run);
  await run;
}

async function ctxForkSession() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId || ctxBusyFork.value) return;
  ctxBusyFork.value = true;
  try {
    const forked = await app.forkAgent(s.entityId);
    closeSessionContextMenu();
    selectSession(`agent:${forked.entity_id}`, { focusComposer: true });
  } catch (err) {
    app.addToast('danger', 'Fork failed', String(err));
  } finally {
    ctxBusyFork.value = false;
  }
}

const ctxBusyMcpReconnect = ref(false);

async function ctxReconnectSessionMcp() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId || ctxBusyMcpReconnect.value) return;
  ctxBusyMcpReconnect.value = true;
  try {
    const resp = await workAuthorizedFetch(
      `/api/v1/agents/${encodeURIComponent(s.entityId)}/mcp/reconnect`,
      { method: 'POST', body: '{}' },
      true,
      60_000
    );
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) {
      throw new Error(data?.error || `MCP reconnect failed (${resp.status})`);
    }
    closeSessionContextMenu();
    app.addToast(
      'success',
      'MCP reconnected',
      `${s.label} (${data?.transport || 'session'}) refreshed with latest MetroDeck tools`
    );
    if (activeSession.value?.entityId === s.entityId) {
      void fetchLiveTranscript(s.entityId, false, false, 'reconnect');
    }
  } catch (err) {
    app.addToast(
      'danger',
      'MCP reconnect failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    ctxBusyMcpReconnect.value = false;
  }
}

const showCapsulesModal = ref(false);
const capsulesModalInitialTab = ref<'capsules' | 'pool'>('capsules');
const capsulesTransferAgentId = ref<string | null>(null);
const capsulesTransferAgentLabel = ref<string | null>(null);
const capsulesSeedPoolAgentId = ref<string | null>(null);
const capsulesSeedPoolAgentLabel = ref<string | null>(null);
const ctxBusyCapsule = ref(false);

function openCapsulesModal(opts?: {
  tab?: 'capsules' | 'pool';
  transferAgentId?: string | null;
  transferAgentLabel?: string | null;
  seedPoolAgentId?: string | null;
  seedPoolAgentLabel?: string | null;
}) {
  capsulesModalInitialTab.value = opts?.tab || 'capsules';
  capsulesTransferAgentId.value = opts?.transferAgentId ?? null;
  capsulesTransferAgentLabel.value = opts?.transferAgentLabel ?? null;
  capsulesSeedPoolAgentId.value = opts?.seedPoolAgentId ?? null;
  capsulesSeedPoolAgentLabel.value = opts?.seedPoolAgentLabel ?? null;
  showCapsulesModal.value = true;
}

async function ctxSaveSessionCapsule() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId || ctxBusyCapsule.value) return;
  ctxBusyCapsule.value = true;
  try {
    const res = await app.api.createAgentCapsule(s.entityId, {
      label: `${s.label} snapshot`,
    });
    closeSessionContextMenu();
    app.addToast(
      'success',
      'Agent capsule saved',
      `${res.capsule.label} (${res.capsule.file_count} files, ${formatCapsuleBytes(res.capsule.size_bytes)})`
    );
  } catch (err) {
    app.addToast('danger', 'Capsule snapshot failed', String(err));
  } finally {
    ctxBusyCapsule.value = false;
  }
}

async function ctxExportSessionCapsule() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId || ctxBusyCapsule.value) return;
  ctxBusyCapsule.value = true;
  try {
    const created = await app.api.createAgentCapsule(s.entityId, {
      label: `${s.label} export`,
    });
    const exp = await app.api.exportCapsuleJson(created.capsule.capsule_id);
    const bytes = base64ToUint8Array(exp.mdk_agent_base64);
    const blob = new Blob([bytes.buffer as ArrayBuffer], { type: 'application/octet-stream' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = exp.filename || `${created.capsule.capsule_id}.mdk-agent`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 5_000);
    closeSessionContextMenu();
    app.addToast('success', 'Capsule exported', `Saved ${exp.filename}`);
  } catch (err) {
    app.addToast('danger', 'Capsule export failed', String(err));
  } finally {
    ctxBusyCapsule.value = false;
  }
}

function ctxOpenTransferModal() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId) return;
  closeSessionContextMenu();
  openCapsulesModal({
    tab: 'capsules',
    transferAgentId: s.entityId,
    transferAgentLabel: s.label,
  });
}

function ctxPromoteToSubagentPool() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId) return;
  closeSessionContextMenu();
  openCapsulesModal({
    tab: 'pool',
    seedPoolAgentId: s.entityId,
    seedPoolAgentLabel: s.label,
  });
}

function openSessionContextMenu(e: MouseEvent, session: UnifiedSession) {
  closeVmTermContextMenu();
  closeVmFolderContextMenu();
  const menuW = 220;
  const menuH = 240;
  const x = Math.min(e.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(e.clientY, Math.max(8, window.innerHeight - menuH - 8));
  sessionCtxMenu.value = { x, y, session };
}

function closeSessionContextMenu() {
  sessionCtxMenu.value = null;
}

function openVmTermContextMenu(e: MouseEvent, terminal: VmTerminalSession) {
  closeSessionContextMenu();
  closeVmFolderContextMenu();
  const menuW = 224;
  const menuH = 270;
  const x = Math.min(e.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(e.clientY, Math.max(8, window.innerHeight - menuH - 8));
  vmTermCtxMenu.value = { x, y, terminal };
}

function closeVmTermContextMenu() {
  vmTermCtxMenu.value = null;
}

function openVmFolderContextMenu(e: MouseEvent, folder: SessionVmFolder) {
  closeSessionContextMenu();
  closeVmTermContextMenu();
  const menuW = 220;
  const menuH = 210;
  const x = Math.min(e.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(e.clientY, Math.max(8, window.innerHeight - menuH - 8));
  vmFolderCtxMenu.value = { x, y, folder };
}

function closeVmFolderContextMenu() {
  vmFolderCtxMenu.value = null;
}

function ctxOpenVmTerminal() {
  const t = vmTermCtxMenu.value?.terminal;
  closeVmTermContextMenu();
  if (!t) return;
  selectWorkspaceTerminal(t);
}

function ctxReconnectVmTerminal() {
  const t = vmTermCtxMenu.value?.terminal;
  closeVmTermContextMenu();
  if (!t) return;
  const wasActive = activeVmTerminal.value?.id === t.id;
  selectWorkspaceTerminal(t);
  if (wasActive) {
    activeVmPaneRef.value?.reconnect();
  } else {
    void nextTick(() => {
      activeVmPaneRef.value?.reconnect();
    });
  }
}

function ctxNewShellOnVmTermHost() {
  const t = vmTermCtxMenu.value?.terminal;
  closeVmTermContextMenu();
  if (!t) return;
  void openWorkspaceTerminalForHostId(t.host_id, t.host_name);
}

function ctxNewAgentOnVmTermHost() {
  const t = vmTermCtxMenu.value?.terminal;
  closeVmTermContextMenu();
  if (!t) return;
  openSpawnModal(undefined, resolveTargetKeyForHostId(t.host_id));
}

function ctxCloseVmTerminal() {
  const t = vmTermCtxMenu.value?.terminal;
  closeVmTermContextMenu();
  if (!t) return;
  void closeWorkspaceVmTerminal(t.id);
}

function ctxOpenProjectVmsPage() {
  closeVmTermContextMenu();
  closeVmFolderContextMenu();
  void router.push('/vms');
}

function ctxOpenMode(mode: 'chat' | 'tmux') {
  const s = sessionCtxMenu.value?.session;
  closeSessionContextMenu();
  if (!s) return;
  workMode.value = mode;
  selectSession(s.key, { focusComposer: mode === 'chat' });
}

async function ctxCopyText(label: string, text: string) {
  closeSessionContextMenu();
  closeVmTermContextMenu();
  closeVmFolderContextMenu();
  try {
    await navigator.clipboard.writeText(text);
    app.addToast('success', `Copied ${label}`, text);
  } catch {
    app.addToast('warning', 'Copy failed', text);
  }
}

function ctxOpenAgentsConfig() {
  closeSessionContextMenu();
  void router.push('/config/agents');
}

async function deleteOrCancelSession(s: UnifiedSession) {
  if (ctxBusyShutdown.value) return;

  // Allow reactive deletion while a session is still spinning up: remove it from the rail
  // immediately, cancel any unsent outbox command, and automatically shut down the live
  // session if the in-flight daemon spawn finishes moments later.
  if (s.pending || (!s.entityId && s.key.startsWith('pending:'))) {
    closeSessionContextMenu();
    const resolvedId = resolvedPendingAgentIds.get(s.key);
    if (resolvedId) {
      addDeletingAgentId(resolvedId);
      if (selectedKey.value === s.key || selectedKey.value === `agent:${resolvedId}`) {
        selectedKey.value =
          sessions.value.find((item) => item.key !== s.key && item.entityId !== resolvedId)?.key ??
          null;
      }
      ctxBusyShutdown.value = true;
      try {
        await app.shutdownAgent(resolvedId);
      } catch (err) {
        app.addToast('danger', 'Shutdown failed', String(err));
      } finally {
        removeDeletingAgentId(resolvedId);
        ctxBusyShutdown.value = false;
      }
      return;
    }

    const res = markPendingSpawnForDelete(pendingSpawns.value, s.key);
    if (res.updated) {
      pendingSpawns.value = res.list;
      if (selectedKey.value === s.key) {
        selectedKey.value = sessions.value.find((item) => item.key !== s.key)?.key ?? null;
      }
      if (renameTargetSession.value?.key === s.key) {
        showRenameModal.value = false;
        renameTargetSession.value = null;
      }
      if (res.entry?.commandId) {
        const cancelled = await app.cancelQueuedOutboxCommand(res.entry.commandId);
        if (cancelled) {
          dropPendingSpawn(s.key);
        }
      }
      app.addToast('info', 'Session marked for deletion', s.label);
    }
    return;
  }

  if (!s.entityId) return;
  const targetId = s.entityId;
  addDeletingAgentId(targetId);
  if (selectedKey.value === s.key) {
    selectedKey.value = sessions.value.find((item) => item.key !== s.key)?.key ?? null;
  }
  closeSessionContextMenu();
  ctxBusyShutdown.value = true;
  try {
    await app.shutdownAgent(targetId);
  } catch (err) {
    app.addToast('danger', 'Shutdown failed', String(err));
  } finally {
    removeDeletingAgentId(targetId);
    ctxBusyShutdown.value = false;
  }
}

async function ctxShutdownSession() {
  const s = sessionCtxMenu.value?.session;
  if (!s) return;
  await deleteOrCancelSession(s);
}

function openRenameModal(session?: UnifiedSession) {
  const s = session ?? sessionCtxMenu.value?.session ?? activeSession.value;
  closeSessionContextMenu();
  if (!s) return;
  renameTargetSession.value = s;
  renameDraft.value = s.label;
  showRenameModal.value = true;
  void nextTick(() => {
    renameInputEl.value?.focus();
    renameInputEl.value?.select();
  });
}

async function submitRenameSession() {
  const s = renameTargetSession.value;
  const nextName = renameDraft.value.trim();
  if (!s || !nextName || renamingSession.value) return;

  // If the session is still spinning up, apply the rename immediately to the optimistic
  // placeholder and persist it automatically the moment the daemon reports the live entity_id.
  if (s.pending || (!s.entityId && s.key.startsWith('pending:'))) {
    const res = applyPendingSpawnRename(pendingSpawns.value, s.key, nextName);
    if (res.updated) {
      pendingSpawns.value = res.list;
      showRenameModal.value = false;
      renameTargetSession.value = null;
      app.addToast('success', 'Session renamed', nextName);
      return;
    }
    const resolvedId = resolvedPendingAgentIds.get(s.key);
    if (!resolvedId) {
      app.addToast('warning', 'Session still starting', 'Try renaming again once it appears.');
      return;
    }
    renameTargetSession.value = {
      ...s,
      key: `agent:${resolvedId}`,
      entityId: resolvedId,
      pending: false,
    };
  }

  const targetEntityId = renameTargetSession.value?.entityId;
  if (!targetEntityId) {
    app.addToast('danger', 'Rename unavailable', 'External sessions cannot be renamed from MetroDeck.');
    return;
  }
  if (settings.simulatedOffline || app.hasNoDaemonBackend) {
    app.addToast('danger', 'Rename failed', 'Reconnect to your daemon to save a session rename.');
    return;
  }
  // Closed before the save, not after. The store applies the new name to the rail immediately and
  // puts it back if the request fails, so holding a modal open over a round trip only hides the
  // result the reader is waiting to see — and a failure is surfaced by its own toast either way.
  showRenameModal.value = false;
  renameTargetSession.value = null;
  renamingSession.value = false;
  try {
    await app.renameAgent(targetEntityId, nextName);
  } catch (err) {
    app.addToast('danger', 'Rename failed', err instanceof Error ? err.message : String(err));
  }
}

// --- Converting a live session's security profile ---
const showSecurityModal = ref(false);
const securityTargetSession = ref<UnifiedSession | null>(null);
const securityDraft = ref<SecurityProfileId>(DEFAULT_SECURITY_PROFILE);
const convertingSecurity = ref(false);

function sessionSecurityProfile(s: UnifiedSession) {
  const spec = s.entityId ? app.agents.find((a) => a.entity_id === s.entityId) : null;
  return securityProfileFromSession(spec ?? {});
}

function openSecurityModal(session?: UnifiedSession) {
  const s = session ?? activeSession.value;
  closeSessionContextMenu();
  if (!s?.entityId) return;
  securityTargetSession.value = s;
  securityDraft.value = sessionSecurityProfile(s).id;
  showSecurityModal.value = true;
}

/** Tells the user when a change will only bite after the session restarts. */
const activeSecurityConversionNote = computed<string | null>(() => {
  const s = securityTargetSession.value;
  if (!s?.entityId) return null;
  if (securityDraft.value === sessionSecurityProfile(s).id) return null;
  const spec = app.agents.find((a) => a.entity_id === s.entityId);
  if (spec?.transport === 'acp') {
    return 'Applies on this session’s next turn — the conversation is preserved.';
  }
  return 'This terminal session keeps its launch-time permissions until it is restarted.';
});

async function submitSecurityChange() {
  const s = securityTargetSession.value;
  if (!s?.entityId || convertingSecurity.value) return;
  const next = securityProfile(securityDraft.value);
  if (next.id === sessionSecurityProfile(s).id) {
    showSecurityModal.value = false;
    return;
  }
  convertingSecurity.value = true;
  try {
    const { appliesNow } = await app.setAgentPermissionMode(s.entityId, next.permissionMode);
    showSecurityModal.value = false;
    securityTargetSession.value = null;
    if (!appliesNow) {
      app.addToast(
        'warning',
        `${s.label} is now ${next.title}`,
        'This terminal session keeps its current permissions until it is restarted.'
      );
    }
  } catch (err) {
    app.addToast(
      'danger',
      'Could not change security profile',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    convertingSecurity.value = false;
  }
}

// --- Changing a live session's model & reasoning effort ---
const showModelModal = ref(false);
const modelTargetSession = ref<UnifiedSession | null>(null);
const modelDraftChoice = ref('');
const modelDraftCustom = ref('');
const modelDraftEffort = ref('');
const savingModel = ref(false);

const activeSessionModelRuntime = computed<ModelRuntimeKey | null>(() => {
  const s = activeSession.value;
  if (!s?.entityId) return null;
  const spec = app.agents.find((a) => a.entity_id === s.entityId);
  return normalizeModelRuntimeKey(spec?.runtime ?? s.runtime);
});

/** Model the active session's newest assistant reply reports (the version actually running). */
const activeSessionReportedModel = computed<string | null>(() => {
  const id = activeSession.value?.entityId;
  const msgs = id ? transcriptCache[id]?.messages : undefined;
  if (!msgs) return null;
  for (let i = msgs.length - 1; i >= 0; i--) {
    const m = msgs[i];
    if (m.role === 'assistant' && m.model?.trim()) return m.model.trim();
  }
  return null;
});

const activeSessionModelBadge = computed<string>(() => {
  const s = activeSession.value;
  if (!s?.entityId) return 'Default';
  const spec = app.agents.find((a) => a.entity_id === s.entityId);
  return formatSessionModelBadge(
    spec?.runtime ?? s.runtime,
    spec?.model,
    spec?.effort,
    activeSessionReportedModel.value
  );
});

const modelModalRuntime = computed<ModelRuntimeKey | null>(() => {
  const s = modelTargetSession.value;
  if (!s?.entityId) return null;
  const spec = app.agents.find((a) => a.entity_id === s.entityId);
  return normalizeModelRuntimeKey(spec?.runtime ?? s.runtime);
});

const modelModalTargetTransport = computed<'acp' | 'tmux'>(() => {
  const s = modelTargetSession.value;
  if (!s?.entityId) return 'tmux';
  const spec = app.agents.find((a) => a.entity_id === s.entityId);
  return spec?.transport === 'acp' ? 'acp' : 'tmux';
});

const modelModalOptions = computed(() =>
  modelModalRuntime.value ? getModelOptionsForRuntime(modelModalRuntime.value) : []
);

const modelModalEffortOptions = computed(() =>
  modelModalRuntime.value ? getEffortOptionsForRuntime(modelModalRuntime.value) : []
);

const modelModalCanSubmit = computed(() => {
  if (savingModel.value || !modelModalRuntime.value) return false;
  if (modelDraftChoice.value === CUSTOM_MODEL_VALUE && !modelDraftCustom.value.trim()) {
    return false;
  }
  return true;
});

function openModelModal(session?: UnifiedSession) {
  const s = session ?? activeSession.value;
  closeSessionContextMenu();
  if (!s?.entityId) return;
  const spec = app.agents.find((a) => a.entity_id === s.entityId);
  const rk = normalizeModelRuntimeKey(spec?.runtime ?? s.runtime);
  if (!rk) return;
  const parsed = parseStoredModelSelection(rk, spec?.model, spec?.effort);
  modelTargetSession.value = s;
  modelDraftChoice.value = parsed.modelChoice;
  modelDraftCustom.value = parsed.customModel;
  modelDraftEffort.value = parsed.effort;
  showModelModal.value = true;
}

async function submitModelChange(restartTmux = false) {
  const s = modelTargetSession.value;
  const rk = modelModalRuntime.value;
  if (!s?.entityId || !rk || savingModel.value) return;
  if (modelDraftChoice.value === CUSTOM_MODEL_VALUE && !modelDraftCustom.value.trim()) {
    return;
  }
  const resolved = resolveModelAndEffortForSubmission(
    rk,
    modelDraftChoice.value,
    modelDraftCustom.value,
    modelDraftEffort.value
  );
  savingModel.value = true;
  try {
    const res = await app.setAgentModel(s.entityId, {
      model: resolved.model,
      effort: resolved.effort,
      restartTmux,
    });
    showModelModal.value = false;
    modelTargetSession.value = null;
    const label = formatSessionModelBadge(rk, res.agent?.model ?? resolved.model, res.agent?.effort ?? resolved.effort);
    if (res.tmuxRestarted) {
      app.addToast(
        'success',
        `${s.label} restarted with ${label}`,
        'Terminal session relaunched with the updated model and resumed your conversation.'
      );
    } else if (res.appliedLive) {
      app.addToast('success', `${s.label} switched to ${label}`, 'Applied live on the running ACP session.');
    } else if (res.appliesNow) {
      app.addToast('success', `${s.label} set to ${label}`, 'Applies on this session’s next turn.');
    } else {
      app.addToast(
        'info',
        `${s.label} saved as ${label}`,
        'This terminal session keeps its current model until restarted.'
      );
    }
  } catch (err) {
    app.addToast(
      'danger',
      'Could not update model',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    savingModel.value = false;
  }
}

function selectSession(
  key: string,
  opts?: { focusComposer?: boolean; fromQueryDeepLink?: boolean }
) {
  if (!opts?.fromQueryDeepLink && route.query.session !== undefined) {
    const rawSession = normalizeSessionQueryParam(route.query.session);
    if (rawSession) {
      lastConsumedSessionParam = rawSession;
    }
    void router.replace({
      path: route.path,
      query: stripQueryKey(route.query as Record<string, unknown>, 'session') as typeof route.query,
    });
  }
  const prevKey = selectedKey.value;
  const wasViewingAuxPane = Boolean(selectedTerminalId.value || selectedBrowserTabId.value);
  const switchingSession = prevKey !== key;
  if (prevKey && !wasViewingAuxPane) {
    // The DOM is about to change under the deferred measurement, so run it now — against the
    // session it was taken on, not the one being switched to.
    streamScrollWork.flush();
    saveCurrentSessionScroll(prevKey);
  }
  selectedTerminalId.value = null;
  selectedBrowserTabId.value = null;
  if (prevKey && prevKey !== key) {
    flushDraftSync(
      prevKey,
      effectiveDraftTextForFlush({
        liveText: promptText.value,
        isRecalling: isRecalling.value,
        stashedDraft: recallStashedDraft.value,
      })
    );
  }
  selectedKey.value = key;
  saveLastSessionKey(activeProject.value?.id, key);
  if (switchingSession || wasViewingAuxPane) {
    requestSessionScrollRestore(key);
  }
  if (completedKeys.value.has(key)) {
    const next = new Set(completedKeys.value);
    next.delete(key);
    completedKeys.value = next;
  }
  const selectedSessionObj = sessions.value.find((s) => s.key === key);
  if (selectedSessionObj?.entityId) {
    app.acknowledgeSessionNotification(selectedSessionObj.entityId);
  }
  if (typeof window !== 'undefined' && window.innerWidth <= 820) {
    railOpen.value = false;
  }
  if (opts?.focusComposer) {
    focusComposerInput();
  }
}

const activeProject = computed(() => app.activeProject);

// Live background shells & subagents cache (hoisted above `sessions` to reconcile stale `waiting_on_subagents`)
const bgActivityByAgent = reactive<Record<string, AgentBackgroundActivity>>({});

// Project-scoped sessions (all sessions linked to activeProject; if no projects exist, show unscoped)
/**
 * Stable rail ordering.
 *
 * The rail used to sort by status, so a session hopped to the top the moment it started working
 * or asked for input — and back down when it went idle. Rows moved under the pointer and the list
 * never looked the same twice. Instead, every session keeps the slot it first appeared in; status
 * is still obvious from the dot and the state label, which don't require moving anything.
 *
 * Ranks are never reclaimed: a session that briefly vanishes during a sync blip returns to its
 * own slot rather than being shoved to the bottom.
 */
const sessionOrderRank = new Map<string, number>();
let nextSessionOrderRank = 0;

function rememberSessionOrder(key: string): void {
  if (!sessionOrderRank.has(key)) {
    sessionOrderRank.set(key, nextSessionOrderRank++);
  }
}

function sessionOrderOf(key: string): number {
  return sessionOrderRank.get(key) ?? Number.MAX_SAFE_INTEGER;
}

/**
 * A manual rail order, read by the `sessions` comparator below.
 *
 * Declared *above* that computed on purpose. A watcher further down evaluates `sessions.value`
 * during setup, so the comparator can run before this file has finished executing — and a `const`
 * declared later is in its temporal dead zone at that moment. The getter then throws, Vue leaves
 * the computed holding `undefined`, and the next reader gets `undefined.filter(...)` from a line
 * nowhere near the cause.
 */
const MANUAL_ORDER_STORAGE_KEY = 'metrodeck.rail.manualOrder.v1';

function readManualSessionOrder(): string[] {
  try {
    const raw = window.localStorage.getItem(MANUAL_ORDER_STORAGE_KEY);
    const parsed = raw ? JSON.parse(raw) : null;
    return Array.isArray(parsed) ? parsed.filter((k): k is string => typeof k === 'string') : [];
  } catch {
    return [];
  }
}

function persistManualSessionOrder(next: string[]) {
  manualSessionOrder.value = next;
  try {
    window.localStorage.setItem(MANUAL_ORDER_STORAGE_KEY, JSON.stringify(next));
  } catch {
    // A full or disabled store costs the arrangement on next load, nothing more.
  }
}

const manualSessionOrder = ref<string[]>(readManualSessionOrder());

const sessions = computed<UnifiedSession[]>(() => {
  const pid = activeProject.value?.id ?? null;
  const out: UnifiedSession[] = [];
  const seenEntityIds = new Set<string>();
  const seenClawtreeKeys = new Set<string>();

  for (const a of app.agents) {
    if (deletingAgentIds.value.has(a.entity_id)) continue;
    if (pid && a.project_id !== pid) continue;
    const ct = app.clawtreeSessions.find((c) => c.entity_id === a.entity_id);
    const displayLabel = a.name?.trim() || ct?.nickname || a.clawtree_session || a.entity_id;
    seenEntityIds.add(a.entity_id);
    if (ct) seenClawtreeKeys.add(ct.name);
    if (a.clawtree_session) seenClawtreeKeys.add(a.clawtree_session);
    const agentStatus = mapEntityStatusToClawtree(a.status);
    // Prefer authoritative agent status (kept live by SSE `agent.status_changed` + `/transcript`)
    // over potentially stale `clawtreeSessions` snapshots so `needs_input` permission cards never hide.
    const rawStatus =
      agentStatus === 'needs_input' ? 'needs_input' : (agentStatus || ct?.status || 'idle');
    const knownBg = bgActivityByAgent[a.entity_id];
    const effectiveStatus: ClawtreeStatus =
      rawStatus === 'waiting_on_subagents' && knownBg && knownBg.active_count === 0
        ? 'idle'
        : rawStatus === 'idle' && knownBg && knownBg.active_count > 0
          ? 'waiting_on_subagents'
          : rawStatus;
    out.push({
      key: `agent:${a.entity_id}`,
      label: displayLabel,
      runtime: formatKind(a.runtime),
      status: effectiveStatus,
      entityId: a.entity_id,
      clawtreeName: ct?.name ?? a.clawtree_session ?? undefined,
      hostId: a.host_id,
      sandboxId: a.sandbox_id,
      infraId: a.infra_id ?? null,
      environmentId: a.environment_id ?? null,
      integrationId: a.integration_id,
      role: a.role,
      folder: ct?.folder,
      projectId: a.project_id,
      executionTarget: a.execution_target ?? 'native',
      executionDistro: a.execution_distro ?? null,
      createdAt: a.created_at ?? null,
    });
  }

  for (const c of app.clawtreeSessions) {
    if (c.entity_id && deletingAgentIds.value.has(c.entity_id)) continue;
    if (c.entity_id && seenEntityIds.has(c.entity_id)) continue;
    if (seenClawtreeKeys.has(c.name)) continue;
    if (pid && c.project_id !== pid) continue;
    out.push({
      key: `ct:${c.name}`,
      label: c.nickname || c.name,
      runtime: c.agent,
      status: c.status,
      entityId: c.entity_id ?? undefined,
      clawtreeName: c.name,
      folder: c.folder,
      projectId: c.project_id,
    });
  }

  // Sessions the user just asked for — rendered as soon as "Start" is pressed.
  for (const p of pendingSpawns.value) {
    if (p.markedForDelete) continue;
    if (p.projectId !== pid) continue;
    out.push({
      key: p.key,
      label: p.label,
      runtime: p.runtime,
      status: 'working',
      hostId: p.hostId,
      sandboxId: p.sandboxId,
      infraId: p.infraId,
      projectId: p.projectId,
      pending: true,
    });
  }

  // Claim slots in a deterministic pass (never inside the comparator, whose call order the
  // engine is free to choose) so first-seen order is reproducible.
  //
  // Seeded by creation order rather than by the order the API returned, which is
  // `ORDER BY updated_at DESC` and therefore different on every launch — that is what made the
  // rail hold still within a session but shuffle between them.
  for (const s of [...out].sort(compareSessionSeed)) {
    rememberSessionOrder(s.key);
  }

  return out.sort((a, b) => {
    // Orchestrators stay pinned above workers — a role never changes, so this can't cause a jump.
    const aOrch = app.isOrchestratorRole(a.role);
    const bOrch = app.isOrchestratorRole(b.role);
    if (aOrch !== bOrch) return aOrch ? -1 : 1;
    // Opt-in triage ordering. Off by default, because this is the list you build muscle memory
    // for — the first-seen slot below is what makes that possible.
    if (settings.sortSessionsByStatus) {
      const byStatus = compareSessionStatus(a.status, b.status);
      if (byStatus !== 0) return byStatus;
    }
    // A slot chosen by dragging outranks the first-seen one: it is the only ordering here the
    // reader asked for explicitly. Rows never dragged return `null` and fall through unchanged.
    const byHand = compareManualOrder(manualSessionOrder.value, a.key, b.key);
    if (byHand !== null) return byHand;
    return sessionOrderOf(a.key) - sessionOrderOf(b.key);
  });
});

const projectResources = computed<ProjectResource[]>(
  () => activeProject.value?.resources ?? []
);

// Integration IDs actively used by sessions in the currently selected project
function runtimeToUsageProviderKey(runtime: string): string | null {
  const rt = runtime.trim().toLowerCase();
  if (rt === 'claude') return 'anthropic';
  if (rt === 'agy' || rt === 'gemini') return 'gemini';
  if (rt === 'codex') return 'openai';
  return null;
}

const activeProjectUsageProviders = computed<string[]>(() => {
  const provs = new Set<string>();
  for (const s of sessions.value) {
    const prov = runtimeToUsageProviderKey(s.runtime);
    if (prov) provs.add(prov);
  }
  return Array.from(provs);
});

const activeProjectIntegrationIds = computed<string[]>(() => {
  const ids = new Set<string>();
  const defaultByProvider = new Map<string, string>();
  for (const intg of app.integrations) {
    if (intg.status !== 'connected') continue;
    const k = formatKind(intg.provider);
    if (!defaultByProvider.has(k)) {
      defaultByProvider.set(k, intg.id);
    }
  }
  for (const s of sessions.value) {
    const infraPrefix = s.infraId && s.infraId !== 'local-pc' ? s.infraId : null;
    if (s.integrationId) {
      ids.add(s.integrationId);
      if (infraPrefix && !s.integrationId.includes('::')) {
        ids.add(`${infraPrefix}::${s.integrationId}`);
      }
    } else {
      const prov = runtimeToUsageProviderKey(s.runtime);
      if (!prov) continue;
      if (infraPrefix) {
        const peerMatch = (app.peerIntegrationsByInfra[infraPrefix] ?? []).find(
          (i) => i.status === 'connected' && formatKind(i.provider) === prov
        );
        if (peerMatch) {
          ids.add(`${infraPrefix}::${peerMatch.id}`);
          ids.add(peerMatch.id);
          continue;
        }
      }
      const fallback = defaultByProvider.get(prov);
      if (fallback) ids.add(fallback);
    }
  }
  return Array.from(ids);
});

const selectedKey = ref<string | null>(null);
const workMode = ref<'chat' | 'tmux'>('chat');
const selectedTerminalId = ref<string | null>(null);
const selectedBrowserTabId = ref<string | null>(null);

// Honor `?session=<entity_id>` once when jumping directly from SpecFlow, Scratchpad, or Command Palette,
// then strip `session` from the URL so subsequent session list updates never yank the user back.
let lastConsumedSessionParam: string | null = null;

function applySessionQueryDeepLink() {
  const res = resolveSessionQueryDeepLink({
    routePath: route.path,
    rawSessionParam: route.query.session,
    lastConsumedParam: lastConsumedSessionParam,
    sessions: sessions.value,
  });
  lastConsumedSessionParam = res.nextConsumedParam;
  if (res.matchKey) {
    selectSession(res.matchKey, { fromQueryDeepLink: true });
  }
  if (res.shouldStripQuery && route.query.session !== undefined) {
    void router.replace({
      path: route.path,
      query: stripQueryKey(route.query as Record<string, unknown>, 'session') as typeof route.query,
    });
  }
}

watch(
  () => [route.path, route.query.session, sessions.value.length] as const,
  () => applySessionQueryDeepLink()
);

onMounted(() => {
  applySessionQueryDeepLink();
});
const railOpen = ref(typeof window === 'undefined' ? true : window.innerWidth > 820);
const RAIL_WIDTH_STORAGE_KEY = 'ae.work.railWidth';
const RAIL_DEFAULT_WIDTH = 252;
const RAIL_MIN_WIDTH = 190;
const RAIL_MAX_WIDTH = 460;

function loadSavedRailWidth(): number {
  try {
    const raw = window.localStorage.getItem(RAIL_WIDTH_STORAGE_KEY);
    if (raw) {
      const parsed = Number(raw);
      if (Number.isFinite(parsed) && parsed >= RAIL_MIN_WIDTH && parsed <= RAIL_MAX_WIDTH) {
        return Math.round(parsed);
      }
    }
  } catch {
    // ignore storage errors
  }
  return RAIL_DEFAULT_WIDTH;
}

const railWidth = ref<number>(typeof window === 'undefined' ? RAIL_DEFAULT_WIDTH : loadSavedRailWidth());
const isResizingRail = ref(false);
let railDragStartX = 0;
let railDragStartWidth = RAIL_DEFAULT_WIDTH;

function onRailResizeMove(ev: PointerEvent) {
  if (!isResizingRail.value) return;
  const maxAllowed = Math.min(RAIL_MAX_WIDTH, Math.max(RAIL_MIN_WIDTH, Math.floor(window.innerWidth * 0.45)));
  const next = Math.round(
    Math.min(maxAllowed, Math.max(RAIL_MIN_WIDTH, railDragStartWidth + (ev.clientX - railDragStartX)))
  );
  railWidth.value = next;
}

function stopRailResize() {
  if (!isResizingRail.value) return;
  isResizingRail.value = false;
  window.removeEventListener('pointermove', onRailResizeMove);
  window.removeEventListener('pointerup', stopRailResize);
  window.removeEventListener('pointercancel', stopRailResize);
  document.body.style.userSelect = '';
  document.body.style.cursor = '';
  try {
    window.localStorage.setItem(RAIL_WIDTH_STORAGE_KEY, String(railWidth.value));
  } catch {
    // ignore storage errors
  }
}

function startRailResize(ev: PointerEvent) {
  if (ev.button !== 0) return;
  ev.preventDefault();
  isResizingRail.value = true;
  railDragStartX = ev.clientX;
  railDragStartWidth = railWidth.value;
  document.body.style.userSelect = 'none';
  document.body.style.cursor = 'col-resize';
  window.addEventListener('pointermove', onRailResizeMove);
  window.addEventListener('pointerup', stopRailResize);
  window.addEventListener('pointercancel', stopRailResize);
}

function resetRailWidth() {
  railWidth.value = RAIL_DEFAULT_WIDTH;
  try {
    window.localStorage.setItem(RAIL_WIDTH_STORAGE_KEY, String(RAIL_DEFAULT_WIDTH));
  } catch {
    // ignore
  }
}
const showDetails = ref(false);
const stageMoreOpen = ref(false);
const stageMoreRef = ref<HTMLElement | null>(null);

function handleStageMoreOutsideClick(ev: MouseEvent) {
  if (!stageMoreOpen.value) return;
  const target = ev.target as Node | null;
  if (stageMoreRef.value && target && stageMoreRef.value.contains(target)) return;
  stageMoreOpen.value = false;
}

function handleStageMoreKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape' && stageMoreOpen.value) {
    stageMoreOpen.value = false;
  }
}

watch(railOpen, (open) => {
  if (open && stageMoreOpen.value && typeof window !== 'undefined' && window.innerWidth <= 820) {
    stageMoreOpen.value = false;
  }
});

watch(stageMoreOpen, (open) => {
  if (typeof window === 'undefined') return;
  if (open) {
    window.addEventListener('pointerdown', handleStageMoreOutsideClick, true);
    window.addEventListener('keydown', handleStageMoreKeydown, true);
  } else {
    window.removeEventListener('pointerdown', handleStageMoreOutsideClick, true);
    window.removeEventListener('keydown', handleStageMoreKeydown, true);
  }
});

const nowClockMs = ref(Date.now());
let nowClockTimer: number | null = null;
if (typeof window !== 'undefined') {
  nowClockTimer = window.setInterval(() => {
    if (typeof document !== 'undefined' && document.hidden) return;
    if (!isWorkViewActive.value) return;
    nowClockMs.value = Date.now();
  }, 30000);
}

onUnmounted(() => {
  // Measuring a stream that is going away would touch a detached DOM for nothing.
  streamScrollWork.cancel();
  if (draftTypingTimer) {
    clearTimeout(draftTypingTimer);
    draftTypingTimer = null;
  }
  if (nowClockTimer !== null) {
    window.clearInterval(nowClockTimer);
    nowClockTimer = null;
  }
  if (typeof window === 'undefined') return;
  window.removeEventListener('pointerdown', handleStageMoreOutsideClick, true);
  window.removeEventListener('keydown', handleStageMoreKeydown, true);
});
const showSpawnModal = ref(false);
const showProjectModal = ref(false);
const showResourceModal = ref(false);
const inspectingResource = ref<ProjectResource | null>(null);
const promptText = ref('');
const composerEl = ref<HTMLTextAreaElement | null>(null);
const composerCursorLayoutTick = ref(0);

const COMPOSER_MAX_HEIGHT_PX = 180;

let composerResizeRafId: number | null = null;

function scheduleComposerResize() {
  if (typeof requestAnimationFrame !== 'function') {
    autoResizeComposer();
    return;
  }
  if (composerResizeRafId !== null) return;
  composerResizeRafId = requestAnimationFrame(() => {
    composerResizeRafId = null;
    autoResizeComposer();
  });
}

function autoResizeComposer() {
  const el = composerEl.value;
  if (!el) return;
  const changed = resizeTextareaToContent(
    el,
    isRecalling.value ? Math.round(window.innerHeight * 0.5) : COMPOSER_MAX_HEIGHT_PX
  );
  if (settings.collabEnabled && collabComposerCursorPeers.value.length > 0) {
    composerCursorLayoutTick.value += 1;
  }
  if (!changed) return;
  const stream = streamEl.value;
  if (
    isUserNearBottom.value &&
    !isStreamPointerDown &&
    !isStreamTouching &&
    isStreamDomLive(stream)
  ) {
    const maxScroll = Math.max(0, stream.scrollHeight - stream.clientHeight);
    if (maxScroll - stream.scrollTop > 1) {
      applyProgrammaticScroll(stream, maxScroll, true, selectedKey.value, false);
    } else {
      lastStreamClientHeight = stream.clientHeight;
    }
  }
}

let composerFocusedBeforeLeave = false;
let composerSavedSelection: { start: number; end: number } | null = null;

function snapshotComposerFocusIfActive() {
  const el = composerEl.value;
  if (el && typeof document !== 'undefined' && document.activeElement === el) {
    composerFocusedBeforeLeave = true;
    composerSavedSelection = {
      start: el.selectionStart ?? el.value.length,
      end: el.selectionEnd ?? el.value.length,
    };
  }
}

function restoreComposerFocusIfRemembered() {
  if (!composerFocusedBeforeLeave) return;
  composerFocusedBeforeLeave = false;
  if (
    !isWorkViewActive.value ||
    isAndroidMobile.value ||
    workMode.value !== 'chat' ||
    !activeSession.value ||
    activeVmTerminal.value ||
    activeBrowserTab.value ||
    anyOverlayOpen()
  ) {
    return;
  }
  const saved = composerSavedSelection;
  composerSavedSelection = null;
  void nextTick(() => {
    const el = composerEl.value;
    if (!el || anyOverlayOpen() || workMode.value !== 'chat') return;
    const active = typeof document !== 'undefined' ? document.activeElement : null;
    if (
      active &&
      active !== document.body &&
      active !== document.documentElement &&
      isTypingTarget(active)
    ) {
      return;
    }
    el.focus({ preventScroll: true });
    if (saved) {
      const len = el.value.length;
      const start = Math.max(0, Math.min(len, saved.start));
      const end = Math.max(start, Math.min(len, saved.end));
      el.setSelectionRange(start, end);
    }
  });
}

function focusComposerInput() {
  if (isAndroidMobile.value || workMode.value !== 'chat') return;
  void nextTick(() => {
    const el = composerEl.value;
    if (!el || workMode.value !== 'chat' || activeVmTerminal.value || activeBrowserTab.value) {
      return;
    }
    el.focus({ preventScroll: true });
    const len = el.value.length;
    el.setSelectionRange(len, len);
  });
}

/** Clicking a control that then disappears drops focus on the page, where typing hits hotkeys. */
function returnFocusToComposer() {
  if (document.activeElement !== composerEl.value) focusComposerInput();
}

function onComposerFocus() {
  composerFocusedBeforeLeave = false;
  composerSavedSelection = null;
  if (activeSession.value?.entityId) {
    app.acknowledgeSessionNotification(activeSession.value.entityId);
  }
  scheduleCollabCursorPresence(true);
  if (!isUserNearBottom.value || isStreamTouching || isStreamPointerDown) return;
  const focusedAt = Date.now();
  setTimeout(() => {
    if (
      !isUserNearBottom.value ||
      isStreamTouching ||
      isStreamPointerDown ||
      userScrolledUpAt >= focusedAt ||
      lastStreamTouchEndAt >= focusedAt
    ) {
      return;
    }
    scrollChatToBottom(false);
  }, 120);
}

interface PastedImageItem {
  id: string;
  name: string;
  mimeType: string;
  sizeBytes: number;
  dataUrl: string;
  status: AttachmentUploadStatus;
  progress: number;
  uploadedPath?: string | null;
  uploadedUrl?: string | null;
  uploadedForAgentId?: string | null;
  uploadError?: string | null;
  uploadPromise?: Promise<AttachmentUploadResult> | null;
}

const pastedImages = ref<PastedImageItem[]>([]);
const attachmentProgressTimers = new Map<string, ReturnType<typeof setInterval>>();
const uploadingImages = ref(false);
const dragOverComposer = ref(false);
const imageInputEl = ref<HTMLInputElement | null>(null);
const lightboxImageUrl = ref<string | null>(null);

function stopAttachmentProgressTimer(id: string) {
  const timer = attachmentProgressTimers.get(id);
  if (timer) {
    clearInterval(timer);
    attachmentProgressTimers.delete(id);
  }
}

function updatePastedImage(id: string, patch: Partial<PastedImageItem>) {
  const idx = pastedImages.value.findIndex((item) => item.id === id);
  if (idx < 0) return;
  const next = pastedImages.value.slice();
  next[idx] = { ...next[idx], ...patch };
  pastedImages.value = next;
}

function startAttachmentUpload(item: PastedImageItem, entityId: string): Promise<AttachmentUploadResult> {
  stopAttachmentProgressTimer(item.id);
  updatePastedImage(item.id, {
    status: 'uploading',
    progress: 12,
    uploadedForAgentId: entityId,
    uploadError: null,
  });

  const timer = setInterval(() => {
    const current = pastedImages.value.find((p) => p.id === item.id);
    if (!current || current.status !== 'uploading') {
      stopAttachmentProgressTimer(item.id);
      return;
    }
    updatePastedImage(item.id, {
      progress: nextSimulatedUploadProgress(current.progress),
    });
  }, 180);
  attachmentProgressTimers.set(item.id, timer);

  const uploadPromise: Promise<AttachmentUploadResult> = app
    .uploadAgentAttachment(entityId, {
      filename: item.name,
      mime_type: item.mimeType,
      data_base64: item.dataUrl,
    })
    .then((res) => {
      stopAttachmentProgressTimer(item.id);
      updatePastedImage(item.id, {
        status: 'uploaded',
        progress: 100,
        uploadedPath: res.path,
        uploadedUrl: res.url,
        uploadedForAgentId: entityId,
        uploadError: null,
        uploadPromise: null,
      });
      return { path: res.path, url: res.url };
    })
    .catch((err) => {
      stopAttachmentProgressTimer(item.id);
      const msg = err instanceof Error ? err.message : String(err);
      updatePastedImage(item.id, {
        status: 'error',
        progress: 0,
        uploadError: msg,
        uploadPromise: null,
      });
      throw err;
    });

  updatePastedImage(item.id, { uploadPromise });
  return uploadPromise;
}

function retryPastedImageUpload(item: PastedImageItem) {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return;
  void startAttachmentUpload(item, entityId).catch(() => {});
}

function readFileAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ''));
    reader.onerror = () => reject(reader.error ?? new Error('Failed to read image'));
    reader.readAsDataURL(file);
  });
}

async function addImageFiles(files: FileList | File[]) {
  const arr = Array.from(files).filter((f) => f.type.startsWith('image/'));
  if (arr.length === 0) return;
  const liveEntityId =
    activeSession.value && !activeSession.value.pending && activeSession.value.entityId
      ? activeSession.value.entityId
      : null;
  const canEagerUpload = Boolean(
    liveEntityId && !app.hasNoDaemonBackend && app.syncState !== 'offline'
  );
  for (const file of arr) {
    if (file.size > 20 * 1024 * 1024) {
      app.addToast('warning', 'Image too large', `${file.name || 'Image'} exceeds 20 MB limit`);
      continue;
    }
    try {
      const dataUrl = await readFileAsDataUrl(file);
      if (!dataUrl) continue;
      const item: PastedImageItem = {
        id: `img-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        name: file.name || `pasted-image.${(file.type.split('/')[1] || 'png').replace('jpeg', 'jpg')}`,
        mimeType: file.type || 'image/png',
        sizeBytes: file.size,
        dataUrl,
        status: canEagerUpload ? 'uploading' : 'pending',
        progress: canEagerUpload ? 12 : 0,
        uploadedForAgentId: liveEntityId,
      };
      pastedImages.value = [...pastedImages.value, item];
      if (canEagerUpload && liveEntityId) {
        void startAttachmentUpload(item, liveEntityId).catch(() => {
          // Error badge is rendered directly on the thumbnail; retryable via click or Send.
        });
      }
    } catch {
      app.addToast('danger', 'Failed to read pasted image');
    }
  }
}

function removePastedImage(id: string) {
  stopAttachmentProgressTimer(id);
  pastedImages.value = pastedImages.value.filter((img) => img.id !== id);
}

function triggerImagePicker() {
  imageInputEl.value?.click();
}

function onImageFilePicked(e: Event) {
  const input = e.target as HTMLInputElement | null;
  if (input?.files && input.files.length > 0) {
    void addImageFiles(input.files);
    input.value = '';
  }
}

function onComposerPaste(e: ClipboardEvent) {
  const cd = e.clipboardData;
  if (!cd) return;
  const imgFiles: File[] = [];
  if (cd.items) {
    for (let i = 0; i < cd.items.length; i++) {
      const item = cd.items[i];
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const f = item.getAsFile();
        if (f) imgFiles.push(f);
      }
    }
  }
  if (imgFiles.length === 0 && cd.files && cd.files.length > 0) {
    for (let i = 0; i < cd.files.length; i++) {
      if (cd.files[i].type.startsWith('image/')) imgFiles.push(cd.files[i]);
    }
  }
  if (imgFiles.length > 0) {
    const plain = cd.getData('text/plain');
    if (!plain) {
      e.preventDefault();
    }
    void addImageFiles(imgFiles);
  }
}

function onComposerDragOver(e: DragEvent) {
  if (e.dataTransfer?.types.includes('Files')) {
    e.preventDefault();
    dragOverComposer.value = true;
  }
}

function onComposerDragLeave(e: DragEvent) {
  const el = e.currentTarget as HTMLElement | null;
  if (el && e.relatedTarget instanceof Node && el.contains(e.relatedTarget)) return;
  dragOverComposer.value = false;
}

function onComposerDrop(e: DragEvent) {
  dragOverComposer.value = false;
  const files = e.dataTransfer?.files;
  if (files && files.length > 0) {
    const imgs = Array.from(files).filter((f) => f.type.startsWith('image/'));
    if (imgs.length > 0) {
      e.preventDefault();
      void addImageFiles(imgs);
    }
  }
}

const isWorkViewActive = ref(true);

async function onWindowPaste(e: ClipboardEvent) {
  if (!isWorkViewActive.value) return;
  if (workMode.value !== 'tmux' || !activeSession.value?.entityId) return;
  const target = e.target as HTMLElement | null;
  if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA')) return;
  const cd = e.clipboardData;
  if (!cd || cd.getData('text/plain')) return;
  const imgFiles: File[] = [];
  if (cd.items) {
    for (let i = 0; i < cd.items.length; i++) {
      const item = cd.items[i];
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const f = item.getAsFile();
        if (f) imgFiles.push(f);
      }
    }
  }
  if (imgFiles.length === 0) return;
  e.preventDefault();
  const entityId = activeSession.value.entityId;
  try {
    const paths: string[] = [];
    for (const f of imgFiles) {
      const dataUrl = await readFileAsDataUrl(f);
      const res = await app.uploadAgentAttachment(entityId, {
        filename: f.name || undefined,
        mime_type: f.type || 'image/png',
        data_base64: dataUrl,
      });
      paths.push(res.path);
    }
    if (app.hasNoDaemonBackend) return;
    for (const p of paths) {
      await workAuthorizedFetch(
        `/api/v1/agents/${encodeURIComponent(entityId)}/tmux/send`,
        {
          method: 'POST',
          body: JSON.stringify({ keys: p, enter: false, bracketed_paste: true }),
        },
        true
      );
    }
    app.addToast('success', 'Pasted image into tmux', paths[0]);
  } catch (err) {
    app.addToast('danger', 'Image paste failed', err instanceof Error ? err.message : String(err));
  }
}

/** Base the feed resolves image attachments against; empty when running without a daemon backend. */
const attachmentBaseUrl = computed(() =>
  app.hasNoDaemonBackend
    ? ''
    : settings.serverUrl.replace(/\/+$/, '')
);

const chatFeedRef = ref<InstanceType<typeof AeChatFeed> | null>(null);
function onComposerKeydown(e: KeyboardEvent) {
  const el = composerEl.value;
  const plainKey = !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;

  // Only from the first line (Up) or last line (Down), so the arrows still move the caret inside a
  // long message.
  if (
    e.key === 'ArrowUp' &&
    plainKey &&
    el &&
    canStartRecall({
      value: el.value,
      selectionStart: el.selectionStart ?? 0,
      selectionEnd: el.selectionEnd ?? 0,
      queueLength: activeQueuedPrompts.value.length,
    }) &&
    queueEdit.step('older')
  ) {
    e.preventDefault();
    return;
  }

  if (
    e.key === 'ArrowDown' &&
    plainKey &&
    el &&
    isRecalling.value &&
    !el.value.slice(el.selectionEnd ?? 0).includes('\n') &&
    queueEdit.step('newer')
  ) {
    e.preventDefault();
    return;
  }

  if (e.key === 'Escape' && isRecalling.value) {
    e.preventDefault();
    e.stopPropagation();
    queueEdit.cancel();
    return;
  }

  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault();
    // Mid-recall there is no new message to jump the queue with; save the edit instead.
    if (isRecalling.value) {
      void queueEdit.save();
      return;
    }
    // One chord, one meaning — "send now" — with the context deciding what it acts on. With an
    // empty composer that is the first (FIFO head) queued prompt, so pressing Ctrl+Enter drains
    // queued messages in order without opening the tray.
    const target = resolveSendNowTarget({
      composerHasContent: Boolean(promptText.value.trim()) || pastedImages.value.length > 0,
      isRecalling: isRecalling.value,
      queued: activeQueuedPrompts.value.map((q) => ({
        id: q.id,
        createdAt: q.created_at,
        waitingForInfra: q.waiting_for_infra,
      })),
    });
    if (target.kind === 'composer') {
      void sendPrompt(true);
      return;
    }
    if (target.kind === 'queued') {
      const item = activeQueuedPrompts.value.find((q) => q.id === target.id);
      if (item) void quickSendQueuedPrompt(item);
    }
    return;
  }
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    if (isRecalling.value) {
      void queueEdit.save();
      return;
    }
    void sendPrompt(false);
  }
}


function openBrowserTabContextMenu(ev: MouseEvent, tab: BrowserPreviewTab) {
  const isDocked = showSideDock.value && activeSidePane.value?.browserTabId === tab.id;
  const items: ContextMenuItem[] = [
    {
      id: 'open-tab',
      label: 'Open Preview',
      icon: 'open',
      action: () => selectBrowserTab(tab),
    },
    {
      id: 'dock-tab',
      label: isDocked ? 'Undock Split Pane' : 'Dock Side-by-Side',
      icon: 'split',
      action: () => dockBrowserTab(tab),
    },
    {
      id: 'copy-url',
      label: 'Copy URL',
      icon: 'copy',
      separatorBefore: true,
      action: () => void copyTextWithToast(tab.url, 'URL', app.addToast),
    },
    {
      id: 'open-external',
      label: 'Open in External Browser',
      icon: 'external',
      action: () => {
        const safe = safeHttpUrl(tab.url);
        if (safe) {
          window.open(safe, '_blank', 'noopener,noreferrer');
        }
      },
    },
    {
      id: 'close-tab',
      label: 'Close Browser Tab',
      icon: 'close',
      danger: true,
      separatorBefore: true,
      action: () => void handleCloseBrowserTab(tab.id),
    },
  ];
  openContextMenu(ev, {
    title: tab.title || 'Browser Preview',
    subtitle: tab.url,
    items,
  });
}

function openFeedTurnContextMenu(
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
  // Never replace a right-click the user made to copy their own selection.
  const sel = typeof window !== 'undefined' ? window.getSelection()?.toString().trim() : '';
  if (sel) return;
  // Item set, order and labels live in `buildChatTurnMenu` so SpecFlow's turn menu is the same
  // menu rather than a second implementation of it.
  const menu = buildChatTurnMenu<UnifiedQueuedPrompt>(item, {
    agentLabel: activeSession.value?.runtime,
    userText: (t) => parseUserMessageParts(t.text, t.images, attachmentBaseUrl.value).text,
    copy: (text, label) => void copyTextWithToast(text, label, app.addToast),
    composer: {
      get: () => promptText.value,
      set: (next) => {
        promptText.value = next;
      },
    },
    isActivityExpanded: (id) => Boolean(chatFeedRef.value?.isActivityExpanded(id)),
    toggleActivity: (id) => chatFeedRef.value?.toggleActivityGroup(id),
    findQueued: findMatchingServerQueueItem,
    editQueued: startEditQueuedPrompt,
    revokeQueued: removeQueuedPrompt,
  });
  if (!menu) return;
  openContextMenu(ev, menu);
}

const recordingVoice = ref(false);
const voiceProcessing = ref(false);
const voiceInterim = ref('');
const voiceEngine = ref<'speech' | 'media' | null>(null);
const showVoicePopover = ref(false);
const voicePopoverEl = ref<HTMLElement | null>(null);
const voicePopoverPos = ref<{ left: number; top: number; placement: 'above' | 'below' }>({
  left: 16,
  top: 120,
  placement: 'above',
});
const capturingHotkey = ref(false);
const hotkeyHeld = ref(false);
const VOICE_HOTKEY_PRESETS = ['Alt+Space', 'Ctrl+Shift+V', 'F9', 'Alt+V'];

function computeVoicePopoverPos(ev: MouseEvent, placement: 'above' | 'below') {
  const el = ev.currentTarget as HTMLElement | null;
  const rect = el?.getBoundingClientRect();
  const popWidth = 284;
  const rawLeft = rect ? rect.left : ev.clientX;
  const maxLeft = Math.max(12, window.innerWidth - popWidth - 12);
  const left = Math.min(Math.max(12, rawLeft), maxLeft);
  const top =
    placement === 'below'
      ? (rect ? rect.bottom : ev.clientY) + 8
      : (rect ? rect.top : ev.clientY) - 8;
  return { left, top, placement };
}

function openVoicePopover(ev: MouseEvent, placement: 'above' | 'below' = 'above') {
  voicePopoverPos.value = computeVoicePopoverPos(ev, placement);
  capturingHotkey.value = false;
  showVoicePopover.value = true;
}

function toggleVoicePopover(ev: MouseEvent, placement: 'above' | 'below' = 'above') {
  if (showVoicePopover.value && voicePopoverPos.value.placement === placement) {
    showVoicePopover.value = false;
    capturingHotkey.value = false;
    return;
  }
  openVoicePopover(ev, placement);
}

const voicePopoverStyle = computed(() => {
  const p = voicePopoverPos.value;
  return {
    left: `${Math.round(p.left)}px`,
    top: `${Math.round(p.top)}px`,
    transform: p.placement === 'above' ? 'translateY(-100%)' : 'none',
  };
});

function handleVoicePopoverOutsidePointer(ev: PointerEvent) {
  if (!showVoicePopover.value) return;
  const target = ev.target as HTMLElement | null;
  if (voicePopoverEl.value && target && voicePopoverEl.value.contains(target)) return;
  if (target?.closest?.('.t3-hotkey-pill, .topbar-mic-btn')) return;
  showVoicePopover.value = false;
  capturingHotkey.value = false;
}

watch(showVoicePopover, (open) => {
  if (typeof window === 'undefined') return;
  if (open) {
    window.addEventListener('pointerdown', handleVoicePopoverOutsidePointer, true);
  } else {
    window.removeEventListener('pointerdown', handleVoicePopoverOutsidePointer, true);
  }
});

onUnmounted(() => {
  if (typeof window === 'undefined') return;
  window.removeEventListener('pointerdown', handleVoicePopoverOutsidePointer, true);
});

watch(
  sessions,
  (list) => {
    let nextCompleted: Set<string> | null = null;
    for (const s of list) {
      const prev = prevStatusByKey.get(s.key);
      if (prev === 'working' && s.status === 'idle') {
        if (!nextCompleted) nextCompleted = new Set(completedKeys.value);
        nextCompleted.add(s.key);
      } else if (s.status === 'working' && completedKeys.value.has(s.key)) {
        if (!nextCompleted) nextCompleted = new Set(completedKeys.value);
        nextCompleted.delete(s.key);
      }
      prevStatusByKey.set(s.key, s.status);
    }
    if (nextCompleted) {
      completedKeys.value = nextCompleted;
    }

    const nextSelected = resolveInitialSelectedSessionKey({
      currentKey: selectedKey.value,
      savedKey:
        readSavedSessionKey(activeProject.value?.id) ??
        settings.getSelectedSessionForProject(activeProject.value?.id ?? null),
      sessionKeys: list.map((s) => s.key),
    });
    if (selectedKey.value !== nextSelected) {
      selectedKey.value = nextSelected;
    }
  },
  { immediate: true }
);

function applyResolvedPendingSpawn(
  p: PendingSpawn,
  match: { entity_id: string; name?: string | null },
  deferredRename: string | null
) {
  resolvedPendingAgentIds.set(p.key, match.entity_id);
  const liveKey = `agent:${match.entity_id}`;
  // Carry over any half-written draft typed into the spinning-up placeholder so switching from
  // `pending:...` to `agent:<id>` never wipes what the user was typing.
  const pendingDraft =
    selectedKey.value === p.key
      ? effectiveDraftTextForFlush({
          liveText: promptText.value,
          isRecalling: isRecalling.value,
          stashedDraft: recallStashedDraft.value,
        })
      : (readSyncDraft(p.key) ?? '');
  if (pendingDraft && !readSyncDraft(liveKey)) {
    flushDraftSync(liveKey, pendingDraft, { forceClear: true });
    flushDraftSync(p.key, '', { forceClear: true });
  }
  if (selectedKey.value === p.key) {
    selectedKey.value = liveKey;
    saveLastSessionKey(activeProject.value?.id, liveKey);
  }
  if (renameTargetSession.value?.key === p.key) {
    renameTargetSession.value = {
      ...renameTargetSession.value,
      key: liveKey,
      entityId: match.entity_id,
      pending: false,
    };
  }
  if (deferredRename) {
    const previousServerName = match.name ?? '';
    // Apply optimistically right away so swapping placeholder -> real session never flickers.
    match.name = deferredRename;
    void app.renameAgent(match.entity_id, deferredRename).catch((err) => {
      const live = app.agents.find((a) => a.entity_id === match.entity_id);
      if (live && live.name === deferredRename) {
        live.name = previousServerName;
      }
      app.addToast(
        'warning',
        'Could not save rename',
        err instanceof Error ? err.message : String(err)
      );
    });
  }
  if (p.pendingPrompts && p.pendingPrompts.length > 0) {
    void flushPendingSpawnPrompts(match.entity_id, p.pendingPrompts);
  }
}

/**
 * Swap each optimistic placeholder for the real session once the daemon reports it, carrying the
 * user's selection across so the chat they are already looking at becomes the live one.
 * Also auto-shuts down any session whose placeholder was marked for deletion while spinning up.
 */
function reconcilePendingSpawns() {
  if (pendingSpawns.value.length === 0) return;
  const { remaining, resolved, autoDelete, expired, changed } = reconcilePendingSpawnList(
    pendingSpawns.value,
    app.agents,
    Date.now(),
    PENDING_SPAWN_TIMEOUT_MS
  );

  for (const { pending: p, agent: match, deferredRename } of resolved) {
    applyResolvedPendingSpawn(p, match, deferredRename);
  }

  for (const { agent: match } of autoDelete) {
    void autoShutdownCancelledAgent(match.entity_id);
  }

  for (const p of expired) {
    if (selectedKey.value === p.key) {
      if (p.pendingPrompts?.length && !promptText.value.trim()) {
        const unsent = p.pendingPrompts
          .map((item) => item.text.trim())
          .filter(Boolean)
          .join('\n\n');
        if (unsent) {
          promptText.value = unsent;
        }
      }
      selectedKey.value = sessions.value.find((item) => item.key !== p.key)?.key ?? null;
    }
    app.addToast(
      'warning',
      'Session did not start',
      `"${p.label}" never reported in — check the target machine.`
    );
  }

  if (changed) {
    pendingSpawns.value = remaining;
  }
}

function handleCommandAckFailed(event: Event) {
  const detail = (event as CustomEvent<{ commandId?: string; error?: string }>).detail;
  if (!detail?.commandId) return;
  const res = dropPendingSpawnByCommandId(pendingSpawns.value, detail.commandId);
  if (!res.dropped) return;
  const wasSelected = selectedKey.value === res.dropped.key;
  pendingSpawns.value = res.list;
  if (wasSelected) {
    selectedKey.value = sessions.value.find((item) => item.key !== res.dropped!.key)?.key ?? null;
  }
}

if (typeof window !== 'undefined') {
  window.addEventListener('ae-command-ack-failed', handleCommandAckFailed);
}

watch(
  () => app.agents.map((a) => `${a.entity_id}:${a.name ?? ''}`).join(','),
  () => reconcilePendingSpawns()
);

// Placeholders that never resolve still need to expire, even if `app.agents` never changes.
let pendingSpawnSweepTimer: ReturnType<typeof setInterval> | null = null;
watch(
  () => pendingSpawns.value.length > 0,
  (hasPending) => {
    if (hasPending && !pendingSpawnSweepTimer) {
      pendingSpawnSweepTimer = setInterval(reconcilePendingSpawns, 2000);
    } else if (!hasPending && pendingSpawnSweepTimer) {
      clearInterval(pendingSpawnSweepTimer);
      pendingSpawnSweepTimer = null;
    }
  }
);

onUnmounted(() => {
  if (typeof window !== 'undefined') {
    window.removeEventListener('ae-command-ack-failed', handleCommandAckFailed);
  }
  if (pendingSpawnSweepTimer) {
    clearInterval(pendingSpawnSweepTimer);
    pendingSpawnSweepTimer = null;
  }
});

// Support navigation deep-links from Ops Dashboard & Project VMs Manager:
//   /?project=<id>&agent=<entityId>&mode=chat|tmux
//   /?project=<id>&newSessionHost=<hostOrInfraId>
//   /?project=<id>&terminal=<terminalId>
// Privileged actions (quickSpawn, openVmTerminal) are triggered exclusively via in-memory
// Pinia store intents (`app.pendingQuickSpawnIntent` / `app.pendingVmTerminalHostId`) so
// external URLs cannot spawn agents or open host terminals without user interaction.
function applyWorkspaceQueryDeepLink() {
  const qProject = route.query.project;
  const qAgent = route.query.agent;
  const qMode = route.query.mode;
  const qNewSessionHost = route.query.newSessionHost;
  const qTerminal = route.query.terminal;
  const hasIgnoredPrivilegedQuery =
    route.query.quickSpawn !== undefined ||
    route.query.spicy !== undefined ||
    route.query.openVmTerminal !== undefined;
  const list = sessions.value;

  const projId = typeof qProject === 'string' && qProject.trim() ? qProject.trim() : null;
  const agentId = typeof qAgent === 'string' && qAgent.trim() ? qAgent.trim() : null;
  const newSessionHost =
    typeof qNewSessionHost === 'string' && qNewSessionHost.trim() ? qNewSessionHost.trim() : null;
  const termId = typeof qTerminal === 'string' && qTerminal.trim() ? qTerminal.trim() : null;
  const mode = qMode === 'tmux' || qMode === 'chat' ? qMode : null;
  const hasQuickSpawnIntent = Boolean(app.pendingQuickSpawnIntent);
  const hasVmTerminalIntent = Boolean(app.pendingVmTerminalHostId);
  const hasJumpSessionIntent = Boolean(app.pendingJumpToSession);

  if (
    !projId &&
    !agentId &&
    !mode &&
    !newSessionHost &&
    !termId &&
    !hasQuickSpawnIntent &&
    !hasVmTerminalIntent &&
    !hasJumpSessionIntent &&
    !hasIgnoredPrivilegedQuery
  ) {
    return;
  }

  if (projId && app.activeProject?.id !== projId && app.projects.some((p) => p.id === projId)) {
    app.setActiveProject(projId);
    return; // wait for sessions computed to recompute for the new project
  }

  if (mode) {
    workMode.value = mode;
  }

  // Consume in-memory command-palette spawn intent (never read from URL query parameters).
  const spawnIntent = app.consumeQuickSpawnIntent();
  if (spawnIntent) {
    if (Object.keys(route.query).length > 0) {
      void router.replace({ path: route.path, query: {} });
    }
    void quickSpawn(spawnIntent.runtime, Boolean(spawnIntent.spicy));
    return;
  }

  if (newSessionHost) {
    const targetKey = resolveTargetKeyForHostId(newSessionHost);
    void router.replace({ path: route.path, query: {} });
    openSpawnModal(undefined, targetKey);
    return;
  }

  // Consume in-memory VM terminal intent (never read from URL query parameters).
  const vmTerminalHost = app.consumeOpenVmTerminalHostId();
  if (vmTerminalHost) {
    if (Object.keys(route.query).length > 0) {
      void router.replace({ path: route.path, query: {} });
    }
    void openWorkspaceTerminalForHostId(vmTerminalHost);
    return;
  }

  if (termId) {
    selectedTerminalId.value = termId;
    void refreshWorkspaceTerminals();
    void router.replace({ path: route.path, query: {} });
    return;
  }

  // Consume in-memory jump-to-session intent (e.g. clicking a notified project tab bell badge).
  const jumpAgentId = app.consumePendingJumpToSession(activeProject.value?.id);
  if (jumpAgentId) {
    const target = list.find(
      (s) => s.entityId === jumpAgentId || s.key === jumpAgentId || s.clawtreeName === jumpAgentId
    );
    if (target) {
      selectSession(target.key, { focusComposer: true });
      return;
    }
    // Session list for the newly activated project may still be hydrating; re-queue once if pending.
    if (app.agents.some((a) => a.entity_id === jumpAgentId)) {
      app.requestJumpToSession(activeProject.value?.id ?? null, jumpAgentId);
    }
    return;
  }

  if (agentId) {
    const target = list.find(
      (s) => s.entityId === agentId || s.key === agentId || s.clawtreeName === agentId
    );
    if (target) {
      selectSession(target.key);
      void router.replace({ path: route.path, query: {} });
    }
  } else if (Object.keys(route.query).length > 0) {
    void router.replace({ path: route.path, query: {} });
  }
}

watch(
  () =>
    [
      route.query.project,
      route.query.agent,
      route.query.mode,
      route.query.newSessionHost,
      route.query.terminal,
      route.query.quickSpawn,
      route.query.spicy,
      route.query.openVmTerminal,
      app.pendingQuickSpawnIntent,
      app.pendingVmTerminalHostId,
      app.pendingJumpToSession,
      sessions.value,
    ] as const,
  () => applyWorkspaceQueryDeepLink()
);

onMounted(() => {
  applyWorkspaceQueryDeepLink();
});

const activeSession = computed(
  () => sessions.value.find((s) => s.key === selectedKey.value) ?? null
);

const activeSessionNotification = computed(() => {
  const s = activeSession.value;
  if (!s?.entityId) return null;
  const alert = app.getSessionNotification(s.entityId);
  if (!alert) return null;
  return {
    alert,
    tone: notificationLevelTone(alert.level),
    badgeLabel: sessionNotificationBadgeLabel(alert.level),
    tooltip: formatSessionNotificationTooltip(alert, s.label),
  };
});

const activeSessionHostLabel = computed(() => {
  const s = activeSession.value;
  if (!s) return 'this machine';
  const id = s.infraId || s.hostId;
  if (!id || LOCAL_SESSION_HOST_IDS.has(id) || id === 'local-pc') return 'this machine';
  return app.managedInfras.find((m) => m.id === id)?.name || app.hosts.find((h) => h.id === id)?.name || id;
});

const activeSessionSpec = computed(() => {
  const aid = activeSession.value?.entityId;
  if (!aid) return null;
  return app.agents.find((a) => a.entity_id === aid) ?? null;
});

const activeSessionTransport = computed<'acp' | 'tmux'>(() =>
  activeSessionSpec.value?.transport === 'acp' ? 'acp' : 'tmux'
);

const activeSessionSupportsAcp = computed(() => Boolean(activeSessionSpec.value));

const switchingTransport = ref(false);

async function toggleActiveSessionTransport() {
  const spec = activeSessionSpec.value;
  if (!spec || switchingTransport.value || !activeSessionSupportsAcp.value) return;
  const next: 'acp' | 'tmux' = spec.transport === 'acp' ? 'tmux' : 'acp';
  switchingTransport.value = true;
  try {
    await app.setAgentTransport(spec.entity_id, next);
    if (next === 'acp') {
      workMode.value = 'chat';
    }
    void fetchLiveTranscript(spec.entity_id, false, false, 'reconnect');
  } catch (err) {
    app.addToast(
      'danger',
      'Transport switch failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    switchingTransport.value = false;
  }
}

watch(
  [() => activeSession.value?.entityId, activeSessionTransport],
  ([, transport]) => {
    if (transport === 'acp' && workMode.value === 'tmux') {
      workMode.value = 'chat';
    }
  },
  { immediate: true }
);

const activeSessionDegraded = computed(() => {
  const aid = activeSession.value?.entityId;
  if (!aid) return false;
  const ag = app.agents.find((a) => a.entity_id === aid);
  return ag?.status === 'degraded' || ag?.status === 'error';
});

const recoveringSession = ref(false);

async function recoverDegradedSession() {
  const aid = activeSession.value?.entityId;
  if (!aid || recoveringSession.value) return;
  recoveringSession.value = true;
  try {
    const resp = await workAuthorizedFetch(
      `/api/v1/agents/${encodeURIComponent(aid)}/tmux/recover`,
      {
        method: 'POST',
        body: JSON.stringify({ force: true }),
      },
      true,
      60_000
    );
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) {
      throw new Error(data?.error || `Recovery failed (${resp.status})`);
    }
    const ag = app.agents.find((a) => a.entity_id === aid);
    if (ag) ag.status = 'idle';
    app.addToast('success', 'Session recovered', activeSession.value?.label || aid);
    void fetchLiveTranscript(aid, false, false, 'reconnect');
  } catch (err) {
    app.addToast('danger', 'Recovery failed', err instanceof Error ? err.message : String(err));
  } finally {
    recoveringSession.value = false;
  }
}

const streamEl = ref<HTMLElement | null>(null);

interface TranscriptToolCall {
  name: string;
  summary: string;
  args?: unknown;
}

interface TranscriptMessage {
  id: string;
  role: 'user' | 'assistant' | 'error' | 'system';
  text: string;
  thinking?: string;
  tool_calls?: TranscriptToolCall[];
  model?: string;
  created_at?: string;
  queued?: boolean;
  images?: string[];
  command_id?: string | null;
}

interface LocalPendingPrompt {
  id: string;
  text: string;
  createdAt: string;
  /** Local epoch ms. Bounds the 15s sweep. */
  sentAt: number;
  /**
   * Newest server prompt timestamp when this was sent. Bounds which transcript prompts can be
   * its echo, compared server-clock to server-clock so skew plays no part.
   */
  afterServerTs: string | null;
  /** Newest non-synthetic transcript message timestamp (user or assistant) at send time. */
  baselineServerTs?: string | null;
  /**
   * Outbox command that carried this prompt. Its absence from the outbox is the daemon's ack —
   * the signal that the prompt is not lost, independent of whether the transcript has echoed it.
   */
  commandId?: string;
  /** Whether the daemon already acked the command carrying this prompt (persisted across reload). */
  accepted?: boolean;
  /** Explicit daemon rejection or delivery failure message so the user can retry without losing text. */
  failedError?: string;
}

interface AgentGoalState {
  id: string;
  objective: string;
  criteria?: string | null;
  status: 'active' | 'paused' | 'completed' | 'failed' | 'cancelled' | string;
  iteration: number;
  max_iterations: number;
  delay_secs?: number;
  started_at?: string;
  updated_at?: string;
  last_summary?: string | null;
}

interface AgentBackgroundShell {
  id: string;
  pid: number;
  command: string;
  status: string;
  tmux_window?: string | null;
  output_preview?: string | null;
}

interface AgentSubagentInfo {
  id: string;
  name: string;
  kind: string;
  status: string;
  summary?: string | null;
  updated_at?: string | null;
}

interface AgentBackgroundActivity {
  agent_id: string;
  shells: AgentBackgroundShell[];
  subagents: AgentSubagentInfo[];
  active_count: number;
}

interface InteractivePromptInfo {
  kind: string;
  prompt_text: string;
  options?: string[];
  tool_name?: string | null;
}

interface CachedTranscript {
  source: 'agy_jsonl' | 'claude_jsonl' | 'codex_jsonl' | 'events' | string | null;
  messages: TranscriptMessage[];
  fingerprint: string;
  totalCount: number;
  startIndex: number;
  hasMore: boolean;
  partial?: boolean;
}

const transcriptCache = shallowReactive<Record<string, CachedTranscript>>({});
const loadingOlderByAgent = reactive<Record<string, boolean>>({});
const transcriptErrorByAgent = reactive<Record<string, string | null>>({});
const transcriptLoadingIds = ref<Set<string>>(new Set());
const transcriptFetchedIds = ref<Set<string>>(new Set());
const localPendingPrompts = reactive<Record<string, LocalPendingPrompt[]>>(
  loadPersistedLocalPending(settings.serverUrl)
);
let switchingPendingServer = false;
watch(
  () => settings.serverUrl,
  (nextUrl, prevUrl) => {
    if (nextUrl === prevUrl) return;
    if (prevUrl) {
      savePersistedLocalPending(prevUrl, localPendingPrompts);
    }
    switchingPendingServer = true;
    try {
      for (const k of Object.keys(localPendingPrompts)) {
        delete localPendingPrompts[k];
      }
      const reloaded = loadPersistedLocalPending(nextUrl);
      for (const [k, list] of Object.entries(reloaded)) {
        localPendingPrompts[k] = list;
      }
    } finally {
      switchingPendingServer = false;
    }
  },
  { flush: 'sync' }
);
watch(
  () =>
    Object.entries(localPendingPrompts).map(([k, v]) => [
      k,
      v.map(
        (p) => `${p.id}:${p.commandId ?? ''}:${p.accepted ? '1' : '0'}:${p.failedError ?? ''}`
      ),
    ]),
  () => {
    if (switchingPendingServer) return;
    savePersistedLocalPending(settings.serverUrl, localPendingPrompts);
  },
  { deep: true }
);

// Lightweight reactive clock ticked ONLY while `localPendingPrompts` is non-empty so age-based
// settling/expiration and grace transitions in `feedItems` fire without waiting on unrelated state.
const pendingClockNow = ref(Date.now());
let pendingClockTimer: ReturnType<typeof setInterval> | null = null;
const hasAnyLocalPendingPrompts = computed(() =>
  Object.values(localPendingPrompts).some((list) => Array.isArray(list) && list.length > 0)
);
watch(
  hasAnyLocalPendingPrompts,
  (active) => {
    if (active) {
      pendingClockNow.value = Date.now();
      if (!pendingClockTimer) {
        pendingClockTimer = setInterval(() => {
          pendingClockNow.value = Date.now();
          const activeId = activeSession.value?.entityId;
          if (activeId && localPendingPrompts[activeId]?.length) {
            pruneLocalPendingForAgent(activeId, displayMessages.value);
          }
        }, 3_000);
      }
    } else if (pendingClockTimer) {
      clearInterval(pendingClockTimer);
      pendingClockTimer = null;
    }
  },
  { immediate: true }
);
onUnmounted(() => {
  if (pendingClockTimer) {
    clearInterval(pendingClockTimer);
    pendingClockTimer = null;
  }
});
const activeGoalByAgent = reactive<Record<string, AgentGoalState | null>>({});
const liveInteractivePrompts = reactive<Record<string, InteractivePromptInfo | null>>({});
const dismissedInteractivePromptKey = ref<string | null>(null);
const interactivePromptMisses = new Map<string, number>();
const interactivePromptSeenAt = new Map<string, number>();

function interactivePromptKey(p: InteractivePromptInfo): string {
  return `${p.kind}:${p.tool_name ?? ''}:${p.prompt_text}:${(p.options ?? []).join('|')}`;
}

function updateLiveInteractivePrompt(
  agentId: string,
  next: InteractivePromptInfo | null,
  opts?: { immediateClear?: boolean }
) {
  if (next) {
    interactivePromptMisses.set(agentId, 0);
    interactivePromptSeenAt.set(agentId, Date.now());
    app.markLivePromptSighted(agentId, true);
    const cur = liveInteractivePrompts[agentId];
    if (cur && interactivePromptKey(cur) === interactivePromptKey(next)) {
      return;
    }
    liveInteractivePrompts[agentId] = next;
    return;
  }
  if (!liveInteractivePrompts[agentId]) {
    interactivePromptMisses.delete(agentId);
    app.markLivePromptSighted(agentId, false);
    return;
  }
  if (opts?.immediateClear) {
    interactivePromptMisses.delete(agentId);
    interactivePromptSeenAt.delete(agentId);
    app.markLivePromptSighted(agentId, false);
    liveInteractivePrompts[agentId] = null;
    return;
  }
  // Hysteresis against single-frame tmux redraw flickers: require 3 consecutive misses
  // AND >= 3.5s since last positive sighting before clearing an active permission popup.
  const misses = (interactivePromptMisses.get(agentId) ?? 0) + 1;
  interactivePromptMisses.set(agentId, misses);
  const ageMs = Date.now() - (interactivePromptSeenAt.get(agentId) ?? 0);
  if (misses >= 3 && ageMs >= 3500) {
    interactivePromptMisses.delete(agentId);
    interactivePromptSeenAt.delete(agentId);
    app.markLivePromptSighted(agentId, false);
    liveInteractivePrompts[agentId] = null;
  }
}
const isFinalizingResponse = ref(false);
let finalizingResetTimer: ReturnType<typeof setTimeout> | null = null;
const qaFreeAnswer = ref('');
const qaSelectedOptions = ref<string[]>([]);
const locallySettledIdleFp = reactive<Record<string, string>>({});
const suppressNextFinalizingByAgent = new Set<string>();
const lastFinalizingAtByAgent = new Map<string, number>();
const isUserNearBottom = ref(true);
const unseenMessagesCount = ref(0);
const sessionPreviews = reactive<
  Record<string, { role: string; snippet: string; prefix?: string }>
>({});
let transcriptTimer: ReturnType<typeof setTimeout> | null = null;
let activeTranscriptAbort: AbortController | null = null;
const inFlightPrefetches = new Set<string>();
const transcriptStablePolls = new Map<string, number>();
const activeFetchTokenByAgent = new Map<string, number>();
let nextFetchToken = 0;

function isClientOffline(): boolean {
  return (
    settings.simulatedOffline ||
    (typeof navigator !== 'undefined' && navigator.onLine === false)
  );
}

function setTranscriptLoading(agentId: string, isLoading: boolean) {
  const has = transcriptLoadingIds.value.has(agentId);
  if (has === isLoading) return;
  const next = new Set(transcriptLoadingIds.value);
  if (isLoading) next.add(agentId);
  else next.delete(agentId);
  transcriptLoadingIds.value = next;
}

function markTranscriptFetched(agentId: string) {
  if (transcriptFetchedIds.value.has(agentId)) return;
  const next = new Set(transcriptFetchedIds.value);
  next.add(agentId);
  transcriptFetchedIds.value = next;
}

function hydratePrefetchedTranscript(agentId: string | undefined) {
  if (!agentId) return;
  const pre = app.prefetchedTranscripts[agentId];
  if (!pre) return;
  const msgs = (pre.messages ?? []) as TranscriptMessage[];
  const existing = transcriptCache[agentId];
  if (existing && (existing.messages.length > 0 || msgs.length === 0)) return;
  const src = (pre.source ?? null) as CachedTranscript['source'];
  transcriptCache[agentId] = {
    source: src,
    messages: msgs,
    fingerprint: fingerprintTranscript(src, msgs),
    totalCount: pre.totalCount ?? msgs.length,
    startIndex: pre.startIndex ?? 0,
    hasMore: Boolean(pre.hasMore),
    partial: pre.partial ?? (Boolean(pre.hasMore) && (pre.startIndex ?? 0) <= 0),
  };
  const prevBlock = extractLastBlockPreview(msgs);
  if (prevBlock) {
    sessionPreviews[agentId] = prevBlock;
  }
  markTranscriptFetched(agentId);
}

// Reactively hydrate cached/prefetched transcripts as soon as app.init() or offline snapshot populates them.
// Watches top-level map entries (shallow) rather than deep-traversing every nested message & tool_call payload.
watch(
  () => Object.entries(app.prefetchedTranscripts),
  (entries) => {
    for (const [preId] of entries) {
      hydratePrefetchedTranscript(preId);
    }
  },
  { immediate: true }
);

function normalizePromptText(s: string, extraImages?: readonly string[]): string {
  return normalizeQueuedPromptText(s, extraImages);
}

/**
 * Drop the local copies of prompts that now exist somewhere durable.
 *
 * Unaccepted/offline prompts are kept and labelled rather than silently dropped; accepted prompts
 * settle once reflected, superseded by newer transcript turns, or expired past the hard ceiling.
 */
function localPendingOutboxEntry(item: LocalPendingPrompt) {
  if (!item.commandId) return null;
  return app.outbox.find((e) => e.command.command_id === item.commandId) ?? null;
}

function localPendingWasAccepted(item: LocalPendingPrompt): boolean {
  if (item.failedError) return false;
  if (item.accepted) return true;
  if (!item.commandId) return false;
  return app.isCommandAcked(item.commandId);
}

/**
 * The sync engine is still carrying this command.
 *
 * `failed` is excluded on purpose: that one genuinely needs surfacing, and it is the only outbox
 * state that does.
 */
function localPendingIsInOutbox(item: LocalPendingPrompt): boolean {
  if (!item.commandId || item.failedError) return false;
  return app.outbox.some(
    (e) => e.command.command_id === item.commandId && e.status !== 'failed'
  );
}

/**
 * Whether a turn is in flight for this agent.
 *
 * Read from the store rather than the active session, because pruning runs for agents that are not
 * on screen. ACP turns append no user echo until they finish, so this is what keeps the
 * unacknowledged badge off a prompt the agent is visibly answering.
 */
function agentTurnActive(agentId: string): boolean {
  const status = app.agents.find((a) => a.entity_id === agentId)?.status;
  return status === 'working' || status === 'waiting_on_subagents';
}

function pruneLocalPendingForAgent(agentId: string, messages: TranscriptMessage[]) {
  const list = localPendingPrompts[agentId];
  if (!list || list.length === 0) return;
  const now = Date.now();
  const queuedNorms = buildQueuedPromptNormSet(app.agentQueues[agentId] ?? []);
  const remaining = list.filter((item) => {
    // Keep explicitly failed prompts visible until the user clicks Retry or Dismiss.
    if (item.failedError) return true;
    const tailUsers = echoCandidatesForPendingPrompt(messages, {
      afterServerTs: item.afterServerTs,
    });
    const supersession = evaluateTranscriptSupersession(messages, {
      sentAtMs: item.sentAt,
      afterServerTs: item.afterServerTs,
      baselineServerTs: item.baselineServerTs,
    });
    return shouldKeepPendingPrompt(
      pendingPromptDisposition({
        // Identity first: the daemon says which message this command became, so the text match
        // below is only a fallback for prompts it could not attribute.
        reflected:
          transcriptHasCommand(messages, item.commandId) ||
          tailUsers.some((u) => isPendingPromptReflected(item.text, u)),
        queued: isLocalPendingRepresentedInQueue(item.text, queuedNorms),
        ageMs: now - item.sentAt,
        accepted: localPendingWasAccepted(item),
        inOutbox: localPendingIsInOutbox(item),
        turnActive: agentTurnActive(agentId),
        supersededByUser: supersession.supersededByUser,
        supersededByAssistant: supersession.supersededByAssistant,
      })
    );
  });
  if (remaining.length !== list.length) {
    localPendingPrompts[agentId] = remaining;
  }
}

function fingerprintTranscript(
  source: CachedTranscript['source'],
  messages: TranscriptMessage[]
): string {
  const n = messages.length;
  if (n === 0) return `${source ?? 'none'}:0`;
  const first = messages[0];
  const last = messages[n - 1];
  const lastText = last.text ?? '';
  const tail = lastText.length > 64 ? lastText.slice(-64) : lastText;
  const toolLen = last.tool_calls?.length ?? 0;
  let queuedCount = 0;
  let commandIdCount = 0;
  const overlaySig: string[] = [];
  for (let i = 0; i < n; i++) {
    const m = messages[i];
    if (m.queued) queuedCount++;
    if (m.command_id) commandIdCount++;
    if (m.queued || m.id.startsWith('pending-ev-')) {
      overlaySig.push(`${i}:${m.id}:${m.queued ? 1 : 0}:${(m.text ?? '').length}`);
    }
  }
  const overlayPart = overlaySig.length > 0 ? `:ov[${overlaySig.join(',')}]` : '';
  return `${source ?? 'none'}:${n}:q${queuedCount}:c${commandIdCount}${overlayPart}:${first.id}:${last.id}:${lastText.length}:${toolLen}:${tail}`;
}

function extractLastBlockPreview(
  messages: TranscriptMessage[]
): { role: string; snippet: string; prefix?: string } | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m.role === 'system') continue;
    const raw = (m.text || '').trim();
    if (!raw) continue;
    if (m.role === 'user') {
      const formatted = formatPromptPreview(raw);
      if (formatted.text) {
        return {
          role: formatted.isSpecial ? 'special' : 'user',
          prefix: formatted.prefix,
          snippet: formatted.text.slice(0, 140),
        };
      }
      continue;
    }
    const firstLines = raw
      .split(/\r?\n/)
      .map((l) => l.replace(/^[#>*\-\s`]+/, '').trim())
      .filter(Boolean)
      .slice(0, 2)
      .join(' ');
    if (firstLines) {
      return { role: m.role, snippet: firstLines.slice(0, 140) };
    }
  }
  return null;
}

function sessionPreviewFor(
  s: UnifiedSession
): { role: string; snippet: string; prefix?: string } | null {
  const key = s.entityId || s.key;
  if (sessionPreviews[key]) return sessionPreviews[key];
  // Instant fallback from local durable eventLog before transcript fetch completes
  for (let i = 0; i < app.eventLog.length; i++) {
    const ev = app.eventLog[i];
    if (
      ev.event_type !== 'agent.output' &&
      ev.event_type !== 'agent.prompted' &&
      ev.event_type !== 'clawtree.message_sent'
    ) {
      continue;
    }
    const matches =
      (s.entityId && ev.entity_id === s.entityId) ||
      (s.clawtreeName && ev.entity_id === s.clawtreeName);
    if (!matches) continue;
    const f = formatEventLine(ev);
    if (f.kind === 'user' && f.text) {
      const formatted = formatPromptPreview(f.text);
      if (formatted.text) {
        return {
          role: formatted.isSpecial ? 'special' : 'user',
          prefix: formatted.prefix,
          snippet: formatted.text.slice(0, 140),
        };
      }
    }
    const firstLines = (f.text || '')
      .split(/\r?\n/)
      .map((l) => l.replace(/^[#>*\-\s`]+/, '').trim())
      .filter(Boolean)
      .slice(0, 2)
      .join(' ');
    if (firstLines) {
      return {
        role: f.kind === 'user' ? 'user' : 'assistant',
        snippet: firstLines.slice(0, 140),
      };
    }
  }
  return null;
}

interface SessionResponseTiming {
  hoverShort: string;
  tooltipDetail: string;
}

const latestAgentOutputs = computed(() => indexLatestAgentOutputs(app.eventLog));

function sessionLastResponseTiming(s: UnifiedSession): SessionResponseTiming | null {
  const nowMs = nowClockMs.value;
  let tsMs: number | null = null;
  let durationSecs: number | null = null;
  let kindLabel = 'Last response';

  // 1. Prefer cached transcript's most recent assistant/error response timestamp
  const cached = s.entityId ? transcriptCache[s.entityId] : undefined;
  if (cached && cached.messages.length > 0) {
    for (let i = cached.messages.length - 1; i >= 0; i--) {
      const m = cached.messages[i];
      if (m.role !== 'assistant' && m.role !== 'error') continue;
      if (!m.created_at) continue;
      const parsed = Date.parse(m.created_at);
      if (Number.isNaN(parsed)) continue;
      tsMs = parsed;
      // Pair with the immediately preceding user message for turn duration when reasonable (< 6h)
      for (let j = i - 1; j >= 0; j--) {
        if (cached.messages[j].role === 'user' && cached.messages[j].created_at) {
          const uMs = Date.parse(cached.messages[j].created_at!);
          if (!Number.isNaN(uMs) && parsed > uMs) {
            const delta = (parsed - uMs) / 1000;
            if (delta >= 0.2 && delta < 6 * 3600) {
              durationSecs = delta;
            }
          }
          break;
        }
      }
      break;
    }
  }

  // 2. Fold in the newest `agent.output` event and its explicit `duration_seconds`.
  // Read from a shared one-pass index rather than scanning the log per row — see
  // `indexLatestAgentOutputs` for why that mattered.
  const latestOutput = latestOutputForSession(latestAgentOutputs.value, [
    s.entityId,
    s.clawtreeName,
  ]);
  if (latestOutput) {
    const evMs = Date.parse(latestOutput.createdAt);
    const payloadDur = latestOutput.durationSeconds;
    if (!Number.isNaN(evMs)) {
      if (tsMs === null || evMs >= tsMs) {
        tsMs = evMs;
        if (payloadDur !== null) durationSecs = payloadDur;
      } else if (durationSecs === null && payloadDur !== null && Math.abs(evMs - tsMs) < 15000) {
        durationSecs = payloadDur;
      }
    }
  }

  // 3. Fallback to agent `updated_at` if transcript hasn't loaded yet
  if (tsMs === null && s.entityId) {
    const ag = app.agents.find((a) => a.entity_id === s.entityId);
    if (ag?.updated_at) {
      const parsed = Date.parse(ag.updated_at);
      if (!Number.isNaN(parsed)) {
        tsMs = parsed;
        kindLabel = 'Last activity';
      }
    }
  }

  if (tsMs === null) return null;

  const rel = formatRelativeAgeShort(tsMs, nowMs);
  const exact = formatExactClock(tsMs, nowMs);
  const dur = durationSecs !== null ? formatCompactDuration(durationSecs) : '';
  const hoverShort = dur ? `${rel} · ${dur}` : rel;
  const tooltipDetail = dur
    ? `${kindLabel} ${rel} (${exact} · took ${dur})`
    : `${kindLabel} ${rel} (${exact})`;

  return { hoverShort, tooltipDetail };
}

/** Takes the already-computed timing: deriving it again here doubled the rail's work per row. */
/**
 * Dragging a session row to a new slot in the rail.
 *
 * Deliberately not `text/plain`: a selection dragged onto a row is sent to that agent as a prompt
 * (`onSessionRowDrop`), and a session being reordered must not look like one. Both handlers read
 * the drag's types and ignore anything that is not theirs, so the two gestures cannot collide.
 */
const SESSION_DRAG_TYPE = 'application/x-metrodeck-session';
/** The row a dragged session is currently hovering. */
const reorderTargetKey = ref<string | null>(null);
const draggingSessionKey = ref<string | null>(null);



function dragCarriesSession(ev: DragEvent): boolean {
  return Boolean(ev.dataTransfer?.types?.includes(SESSION_DRAG_TYPE));
}

function onSessionRowDragStart(ev: DragEvent, s: UnifiedSession) {
  draggingSessionKey.value = s.key;
  // `setData` is required for the drag to carry at all; the key is also read back on drop so a
  // drag begun in another window cannot move a row here.
  ev.dataTransfer?.setData(SESSION_DRAG_TYPE, s.key);
  if (ev.dataTransfer) ev.dataTransfer.effectAllowed = 'move';
}

function onSessionRowDragEnd() {
  draggingSessionKey.value = null;
  reorderTargetKey.value = null;
}

function onSessionRowReorderOver(ev: DragEvent, s: UnifiedSession) {
  if (!dragCarriesSession(ev) || !draggingSessionKey.value || draggingSessionKey.value === s.key)
    return;
  ev.preventDefault();
  if (ev.dataTransfer) ev.dataTransfer.dropEffect = 'move';
  reorderTargetKey.value = s.key;
}

function onSessionRowReorderDrop(ev: DragEvent, s: UnifiedSession) {
  if (!dragCarriesSession(ev)) return;
  ev.preventDefault();
  const moved = ev.dataTransfer?.getData(SESSION_DRAG_TYPE) || draggingSessionKey.value;
  reorderTargetKey.value = null;
  draggingSessionKey.value = null;
  if (!moved || moved === s.key) return;
  // Recorded against the rows actually on screen, so the saved arrangement is always a real one.
  const visible = railSessionKeys();
  persistManualSessionOrder(reorderSessionKeys(visible, moved, s.key));
}

/** Every session key in the rail, in the order currently rendered. */
function railSessionKeys(): string[] {
  return sessionVmFolders.value.flatMap((f) => f.sessions.map((s) => s.key));
}

// Sessions end. Keeping their keys would slowly fill the saved arrangement with rows that no
// longer exist, and a recycled key would inherit a stranger's slot.
watch(
  () => sessions.value.length,
  () => {
    if (manualSessionOrder.value.length === 0) return;
    const pruned = pruneManualOrder(manualSessionOrder.value, railSessionKeys());
    if (pruned.length !== manualSessionOrder.value.length) {
      persistManualSessionOrder(pruned);
    }
  }
);

/** The row a dragged selection is currently hovering, for the drop affordance. */
const dropTargetSessionKey = ref<string | null>(null);

/**
 * A selection dragged onto a session row is sent there as a prompt.
 *
 * Browsers already make a text selection draggable, so there is no drag source to write — only
 * this receiving half. It saves the copy / switch session / click composer / paste / send round
 * trip, which is most of the cost of quoting one agent to another.
 */
function onSessionRowDragOver(ev: DragEvent, s: UnifiedSession) {
  if (!dragCarriesText(ev.dataTransfer?.types)) return;
  if (!resolveDropTarget({ entityId: s.entityId }, activeSession.value?.entityId).ok) return;
  // Only after both checks: preventDefault is what tells the browser this is a drop target, and
  // claiming to be one we would then refuse is worse than not lighting up at all.
  ev.preventDefault();
  if (ev.dataTransfer) ev.dataTransfer.dropEffect = 'copy';
  dropTargetSessionKey.value = s.key;
}

function onSessionRowDragLeave(s: UnifiedSession) {
  if (dropTargetSessionKey.value === s.key) {
    dropTargetSessionKey.value = null;
  }
}

async function onSessionRowDrop(ev: DragEvent, s: UnifiedSession) {
  // A session being dragged to a new slot is not a prompt. Without this the reorder drop would be
  // followed by a "Not sent — that drag carried no text" toast on every rearrange.
  if (dragCarriesSession(ev)) return;
  ev.preventDefault();
  dropTargetSessionKey.value = null;

  const target = resolveDropTarget({ entityId: s.entityId }, activeSession.value?.entityId);
  if (!target.ok) {
    app.addToast('warning', 'Not sent', dropTargetRefusalMessage(target.reason));
    return;
  }
  const prompt = prepareDroppedPrompt(ev.dataTransfer?.getData('text/plain'));
  if (!prompt.ok) {
    app.addToast('warning', 'Not sent', droppedPromptRefusalMessage(prompt.reason));
    return;
  }

  try {
    await app.promptAgent(target.agentId, { prompt: prompt.text, source: 'workspace_drop' });
    // Named rather than generic: a drop lands on whichever row was under the cursor, and the
    // reader should be able to tell at a glance that it was the one they meant.
    app.addToast('success', `Sent to ${s.label}`, firstLineOf(prompt.text));
  } catch (err) {
    app.addToast('danger', `Could not send to ${s.label}`, String(err));
  }
}

/** A one-line preview of what was sent, for the confirmation toast. */
function firstLineOf(text: string): string {
  const line = text.split('\n').find((l) => l.trim().length > 0)?.trim() ?? '';
  return line.length > 80 ? `${line.slice(0, 79)}…` : line;
}

function sessionRowTooltip(
  s: UnifiedSession,
  timing: SessionResponseTiming | null,
  notification: SessionNotificationAlert | null
): string {
  const base = `${s.label}${app.isOrchestratorRole(s.role) ? ' (Project Orchestrator)' : ''} — ${statusLabel(s.status, isCompleted(s))}`;
  const notifLine = notification
    ? `\n${formatSessionNotificationTooltip(notification, s.label)}`
    : '';
  return timing
    ? `${base}${notifLine}\n${timing.tooltipDetail}`
    : `${base}${notifLine}\nNo responses yet`;
}

const SESSION_SKELETON_WIDTHS = ['58%', '72%', '64%', '78%', '52%', '68%'];

function sessionSkeletonWidth(key: string): string {
  let hash = 0;
  for (let i = 0; i < key.length; i++) {
    hash = (hash * 31 + key.charCodeAt(i)) >>> 0;
  }
  return SESSION_SKELETON_WIDTHS[hash % SESSION_SKELETON_WIDTHS.length];
}

function isSessionPreviewLoading(s: UnifiedSession): boolean {
  if (!s.entityId) return false;
  if (transcriptFetchedIds.value.has(s.entityId)) return false;
  if (transcriptErrorByAgent[s.entityId]) return false;
  if (isClientOffline()) return false;
  if (app.hasNoDaemonBackend) return false;
  return true;
}

/**
 * Everything the rail needs to draw one session row, computed once per data change.
 *
 * The template used to call ~25 helpers per row per render — `sessionEnvBadge` five times,
 * `queuedCountForAgent` four, `sessionPendingReviewCount` three — and several of those scan
 * `managedInfras`, `outbox` or `approvals` end to end. Because WorkView re-renders on every
 * keystroke (the composer binds `promptText`) and on every transcript poll, that was hundreds
 * of array walks a second with nothing to show for them.
 *
 * Draft text is deliberately NOT in here: it changes on every keypress, and folding it in would
 * invalidate the whole map exactly as often as the old code recomputed it. The template reads
 * `sessionDraftPreview()` separately, which is a single property read.
 */
interface SessionRowView {
  completed: boolean;
  notification: {
    alert: SessionNotificationAlert;
    tone: SessionNotificationTone;
    badgeLabel: string;
    tooltip: string;
  } | null;
  dotClass: string;
  palerThinking: boolean;
  stateLabel: string;
  stateClass: string;
  tooltip: string;
  isOrchestrator: boolean;
  isDefaultTarget: boolean;
  envBadge: { label: string; title: string; tone: 'win' | 'wsl' | 'vm' } | null;
  collabPeers: { count: number; typing: boolean; tooltip: string } | null;
  queuedCount: number;
  reviewCount: number;
  activityLabel: string | null;
  preview: { role: string; snippet: string; prefix?: string } | null;
  previewLoading: boolean;
  skeletonWidth: string;
  timing: SessionResponseTiming | null;
}

function liveActivityForSession(s: UnifiedSession | null | undefined) {
  if (!s || s.pending || s.status !== 'working' || !s.entityId) return null;
  return (
    app.agentActivities[s.entityId] ??
    inferActivityFromTranscriptMessages(transcriptCache[s.entityId]?.messages)
  );
}

const activeSessionWorkingDisplay = computed(() =>
  formatWorkingActivityStage(
    activeSession.value?.runtime ?? 'agent',
    liveActivityForSession(activeSession.value)
  )
);

const activeSessionStatusVisual = computed(() => {
  const s = activeSession.value;
  if (!s) {
    return {
      status: 'idle' as ClawtreeStatus,
      completed: false,
      activityKind: null as string | null,
      activeBackgroundCount: 0,
    };
  }
  const liveActivity = liveActivityForSession(s);
  return {
    status: s.status,
    completed: isCompleted(s),
    activityKind: liveActivity?.kind ?? null,
    activeBackgroundCount: s.entityId ? (bgActivityByAgent[s.entityId]?.active_count ?? 0) : 0,
  };
});

const isActiveSessionPalerThinking = computed(() =>
  isPalerThinkingStatus(activeSessionStatusVisual.value)
);

const activeSessionDotClass = computed(() =>
  resolveSessionStatusDotClass(activeSessionStatusVisual.value)
);

const activeSessionStateClass = computed(() =>
  resolveSessionStateClass(activeSessionStatusVisual.value)
);

const sessionRowViews = computed<Map<string, SessionRowView>>(() => {
  const defaultTargetId = projectDefaultSessionId.value;
  const activePid = activeProject.value?.id ?? 'global';
  const out = new Map<string, SessionRowView>();
  for (const s of sessions.value) {
    const completed = isCompleted(s);
    const notifAlert = s.entityId ? app.getSessionNotification(s.entityId) : null;
    const notification = notifAlert
      ? {
          alert: notifAlert,
          tone: notificationLevelTone(notifAlert.level),
          badgeLabel: sessionNotificationBadgeLabel(notifAlert.level),
          tooltip: formatSessionNotificationTooltip(notifAlert, s.label),
        }
      : null;
    const peerList =
      collab.connectionState === 'connected' && !s.pending
        ? collab.getOtherPeersInSession(activePid, s.key)
        : [];
    const collabPeers =
      peerList.length > 0
        ? {
            count: peerList.length,
            typing: peerList.some((p) => p.activity === 'typing'),
            tooltip: peerList
              .map((p) => {
                const name = formatCollaboratorLabel(p.actor, collab.selfActor?.user_id);
                return p.activity === 'typing' ? `${name} typing` : `${name} viewing`;
              })
              .join(', '),
          }
        : null;
    const timing = sessionLastResponseTiming(s);
    const liveActivity = liveActivityForSession(s);
    const activeBackgroundCount = s.entityId ? (bgActivityByAgent[s.entityId]?.active_count ?? 0) : 0;
    const statusVisual = {
      status: s.status,
      completed,
      activityKind: liveActivity?.kind ?? null,
      activeBackgroundCount,
    };
    out.set(s.key, {
      completed,
      notification,
      dotClass: resolveSessionStatusDotClass(statusVisual),
      palerThinking: isPalerThinkingStatus(statusVisual),
      stateLabel: resolveSessionRowStateLabel({
        ...statusVisual,
        pending: s.pending,
        runtime: s.runtime,
      }),
      stateClass: resolveSessionStateClass(statusVisual),
      tooltip: sessionRowTooltip(s, timing, notifAlert),
      isOrchestrator: app.isOrchestratorRole(s.role),
      isDefaultTarget: Boolean(s.entityId && s.entityId === defaultTargetId),
      envBadge: sessionEnvBadge(s),
      collabPeers,
      queuedCount: app.queuedCountForAgent(s.entityId),
      reviewCount: sessionPendingReviewCount(s.entityId),
      activityLabel: formatWorkingActivityRail(liveActivity),
      preview: sessionPreviewFor(s),
      previewLoading: isSessionPreviewLoading(s),
      skeletonWidth: sessionSkeletonWidth(s.key),
      timing,
    });
  }
  return out;
});

const FALLBACK_ROW_VIEW: SessionRowView = {
  completed: false,
  notification: null,
  dotClass: 'sdot--idle',
  palerThinking: false,
  stateLabel: '',
  stateClass: 'state-text--idle',
  tooltip: '',
  isOrchestrator: false,
  isDefaultTarget: false,
  envBadge: null,
  collabPeers: null,
  queuedCount: 0,
  reviewCount: 0,
  activityLabel: null,
  preview: null,
  previewLoading: false,
  skeletonWidth: '64%',
  timing: null,
};

/** O(1) lookup — safe to call several times while rendering a row. */
function rowView(key: string): SessionRowView {
  return sessionRowViews.value.get(key) ?? FALLBACK_ROW_VIEW;
}

let prefetchPreviewsTimer: ReturnType<typeof setTimeout> | null = null;
let lastStreamUserScrollActivityAt = 0;

async function prefetchSessionPreviews() {
  if (Date.now() - lastStreamUserScrollActivityAt < 900) {
    schedulePrefetchSessionPreviews(1000);
    return;
  }
  const targets = sessions.value
    .filter(
      (s) =>
        s.entityId &&
        s.entityId !== activeSession.value?.entityId &&
        !transcriptCache[s.entityId] &&
        !app.prefetchedTranscripts[s.entityId]
    )
    .slice(0, 8);
  if (targets.length === 0) return;
  // Concurrency 1: sequential low-priority background prefetch so the active session's
  // transcript and queue ALWAYS win the HTTP/1.1 connection slots, and defer whenever the
  // user is actively scrolling so prefetch state updates never cause scroll frame spikes.
  for (const next of targets) {
    if (!isWorkViewActive.value || isClientOffline()) return;
    if (Date.now() - lastStreamUserScrollActivityAt < 900) {
      schedulePrefetchSessionPreviews(1000);
      return;
    }
    if (next?.entityId && !transcriptCache[next.entityId]) {
      await fetchLiveTranscript(next.entityId, false, true);
      await new Promise((r) => setTimeout(r, 120));
    }
  }
}

function schedulePrefetchSessionPreviews(delayMs = 2000) {
  if (prefetchPreviewsTimer) clearTimeout(prefetchPreviewsTimer);
  prefetchPreviewsTimer = setTimeout(() => {
    prefetchPreviewsTimer = null;
    if (!isWorkViewActive.value) return;
    void prefetchSessionPreviews();
  }, delayMs);
}

watch(
  () => sessions.value.map((s) => s.entityId).filter(Boolean).join(','),
  () => {
    if (!isWorkViewActive.value) return;
    schedulePrefetchSessionPreviews(2000);
  },
  { immediate: true }
);


let activeTranscriptFetchAgentId: string | null = null;
let pendingTranscriptRefresh: {
  agentId: string;
  forceScroll: boolean;
  reason: SessionSyncReason;
} | null = null;
const activeTranscriptSyncByAgent = reactive<
  Record<string, { startedAt: number; reason: SessionSyncReason }>
>({});
const lastFullTranscriptFetchedAtByAgent = new Map<string, number>();
let lastWorkAwayAt = 0;

function shouldSkipFreshTranscriptSync(
  agentId: string,
  reason: SessionSyncReason,
  forceScroll = false,
  awayMs = 0
): boolean {
  const cached = transcriptCache[agentId];
  const ag =
    app.agents.find((a) => a.entity_id === agentId) ??
    app.clawtreeSessions.find((c) => c.entity_id === agentId);
  return shouldSkipRedundantTranscriptFetch({
    reason,
    nowMs: Date.now(),
    lastFullFetchedAtMs: lastFullTranscriptFetchedAtByAgent.get(agentId) ?? null,
    hasFullCache: Boolean(cached && !cached.partial),
    hasError: Boolean(transcriptErrorByAgent[agentId]),
    forceScroll,
    liveSseHealthy: app.syncState === 'live_sse' && app.syncTransportMode === 'sse',
    sessionStatus: ag?.status,
    hasActiveGoal: activeGoalByAgent[agentId]?.status === 'active',
    isFinalizing: activeSession.value?.entityId === agentId && isFinalizingResponse.value,
    awayMs,
  });
}

async function fetchLiveTranscript(
  agentId: string | undefined,
  forceScroll = false,
  prefetchOnly = false,
  reason: SessionSyncReason = 'background'
) {
  if (!agentId) return;
  const fetchStartedAt = Date.now();
  if (isClientOffline()) {
    if (!prefetchOnly) markTranscriptFetched(agentId);
    return;
  }
  if (app.hasNoDaemonBackend) {
    if (!prefetchOnly) markTranscriptFetched(agentId);
    return;
  }
  let fetchToken = 0;
  if (prefetchOnly) {
    if (inFlightPrefetches.has(agentId)) return;
    inFlightPrefetches.add(agentId);
  } else {
    delete transcriptErrorByAgent[agentId];
    // Coalesce bursty refresh triggers for the SAME agent instead of aborting the in-flight GET:
    // aborting on every back-to-back SSE event (`agent.transcript_updated` + `agent.status_changed`)
    // starved Chat whenever a fetch took >50ms. Only abort when switching to a different session.
    if (activeTranscriptFetchAgentId === agentId) {
      const currentSync = activeTranscriptSyncByAgent[agentId];
      if (currentSync) {
        currentSync.reason = mergeSessionSyncReason(currentSync.reason, reason);
      }
      pendingTranscriptRefresh = {
        agentId,
        forceScroll:
          Boolean(
            pendingTranscriptRefresh?.agentId === agentId && pendingTranscriptRefresh.forceScroll
          ) || forceScroll,
        reason: mergeSessionSyncReason(
          pendingTranscriptRefresh?.agentId === agentId ? pendingTranscriptRefresh.reason : null,
          reason
        ),
      };
      return;
    }
    if (activeTranscriptFetchAgentId && activeTranscriptFetchAgentId !== agentId) {
      delete activeTranscriptSyncByAgent[activeTranscriptFetchAgentId];
    }
    fetchToken = ++nextFetchToken;
    activeFetchTokenByAgent.set(agentId, fetchToken);
    activeTranscriptSyncByAgent[agentId] = { startedAt: fetchStartedAt, reason };
    if (!transcriptCache[agentId]) {
      setTranscriptLoading(agentId, true);
    }
    activeTranscriptAbort?.abort();
    activeTranscriptAbort = new AbortController();
    activeTranscriptFetchAgentId = agentId;
    if (pendingTranscriptRefresh?.agentId !== agentId) {
      pendingTranscriptRefresh = null;
    }
  }
  const signal = prefetchOnly ? undefined : activeTranscriptAbort?.signal;
  const startQueueSeq = app.getQueueMutationSeq(agentId);
  const pageLimit = prefetchOnly ? 10 : isAndroidMobile.value ? 45 : 75;
  try {
    const data = await app.getAgentTranscript(agentId, {
      limit: pageLimit,
      signal,
    });
    const tailMsgs = (data.messages ?? []) as TranscriptMessage[];
    if (data.active_goal !== undefined) {
      activeGoalByAgent[agentId] = data.active_goal ?? null;
    }
    if (data.activity !== undefined) {
      app.setAgentActivity(agentId, data.activity ?? null);
    } else if (data.status && data.status !== 'working' && data.status !== 'provisioning') {
      app.setAgentActivity(agentId, null);
    }
    if (data.interactive_prompt !== undefined) {
      if (data.interactive_prompt) {
        updateLiveInteractivePrompt(agentId, data.interactive_prompt);
        const liveAgPrompt = app.agents.find((a) => a.entity_id === agentId);
        if (liveAgPrompt && liveAgPrompt.status !== 'needs_input') {
          liveAgPrompt.status = 'needs_input';
        }
        const liveCtPrompt = app.clawtreeSessions.find((c) => c.entity_id === agentId);
        if (liveCtPrompt && liveCtPrompt.status !== 'needs_input') {
          liveCtPrompt.status = 'needs_input';
        }
      } else if (!prefetchOnly) {
        // Sidebar prefetches (`limit=10`) skip tmux pane capture and always return
        // `interactive_prompt: null`; never let a prefetch clear an active live prompt.
        updateLiveInteractivePrompt(agentId, null);
      }
    } else if (!prefetchOnly && data.status && data.status !== 'needs_input') {
      updateLiveInteractivePrompt(agentId, null);
    }
    // Only apply `/transcript` queue snapshot if no newer SSE `agent.queue_updated`, ack, or
    // local edit/send mutated this agent's queue while this GET was in flight (prevents flicker).
    if (Array.isArray(data.queued_prompts) && app.getQueueMutationSeq(agentId) === startQueueSeq) {
      const serverItems = data.queued_prompts;
      const nowMs = Date.now();
      const serverNorms = new Set(serverItems.map((q) => normalizePromptText(q.prompt)));
      const tailUserNorms = recentUserPromptNorms(tailMsgs, { includeQueued: true });
      const pendingOutboxNorms = new Set(
        app.outbox
          .filter(
            (e) =>
              e.command.action.type === 'prompt_agent' &&
              e.command.action.agent_id === agentId &&
              (e.status === 'queued' || e.status === 'in_flight' || e.status === 'ambiguous_retry')
          )
          .map((e) =>
            normalizePromptText(
              e.command.action.type === 'prompt_agent' ? e.command.action.request.prompt : ''
            )
          )
      );
      const retainedOptimistic = (app.agentQueues[agentId] ?? []).filter((q) => {
        if (!q.id.startsWith('opt-q-')) return false;
        const ageMs = nowMs - Date.parse(q.created_at);
        if (Number.isNaN(ageMs) || ageMs > 4000) return false;
        const n = normalizePromptText(q.prompt);
        if (serverNorms.has(n) || tailUserNorms.has(n)) return false;
        // Only retain an optimistic queue item while its outbox command is still in flight;
        // once acked by the server it is either in `serverItems` or already dispatched.
        return pendingOutboxNorms.has(n);
      });
      app.setAgentQueue(agentId, [...serverItems, ...retainedOptimistic], {
        serverSeq: data.queue_seq,
      });
    }
    const nextSource = data.source ?? null;
    const prev = transcriptCache[agentId];
    // For prefetchOnly (limit=10), never shrink a richer already-loaded session cache
    const pageMerged = mergeTailTranscriptPage(prev, {
      messages: tailMsgs,
      totalCount: data.total_count,
      startIndex: data.start_index,
      hasMore: data.has_more,
    });
    const mergedWindow =
      prefetchOnly && prev && prev.messages.length > pageMerged.messages.length
        ? (() => {
            const safeSnap = mergeTranscriptSnapshotForPersistence(
              {
                source: prev.source,
                messages: prev.messages,
                fingerprint: prev.fingerprint,
                savedAt: Date.now(),
                totalCount: prev.totalCount,
                startIndex: prev.startIndex,
                hasMore: prev.hasMore,
              },
              {
                source: nextSource,
                messages: tailMsgs,
                fingerprint: fingerprintTranscript(nextSource, tailMsgs),
                savedAt: Date.now(),
                totalCount: pageMerged.totalCount,
                startIndex: pageMerged.startIndex,
                hasMore: pageMerged.hasMore,
              }
            );
            return {
              messages: safeSnap.messages as TranscriptMessage[],
              totalCount: safeSnap.totalCount ?? safeSnap.messages.length,
              startIndex: safeSnap.startIndex ?? 0,
              hasMore: Boolean(safeSnap.hasMore),
            };
          })()
        : pageMerged;
    const isActiveStream =
      !prefetchOnly && activeSession.value?.entityId === agentId && workMode.value === 'chat';
    const isPinnedAtBottom =
      isActiveStream &&
      isUserNearBottom.value &&
      !isStreamTouching &&
      !loadingOlderByAgent[agentId] &&
      !(selectedKey.value && pendingScrollRestoreKey === selectedKey.value);
    const nextPartial =
      prefetchOnly && prev && prev.messages.length > pageMerged.messages.length
        ? Boolean(prev.partial)
        : Boolean(data.partial) && mergedWindow.startIndex === 0;
    const maxDomMsgs = isAndroidMobile.value ? 140 : 240;
    const keepTail = isAndroidMobile.value ? 60 : 90;
    const trimmedWindow =
      isPinnedAtBottom && mergedWindow.messages.length > maxDomMsgs
        ? trimTranscriptWindowToTail(mergedWindow, keepTail, maxDomMsgs)
        : mergedWindow;
    const finalWindow =
      nextPartial && trimmedWindow !== mergedWindow
        ? {
            ...trimmedWindow,
            startIndex: 0,
            totalCount: trimmedWindow.messages.length,
            hasMore: true,
          }
        : trimmedWindow;
    const nextMsgs = finalWindow.messages;
    const nextFp = fingerprintTranscript(nextSource, nextMsgs);
    // A refresh can widen the loaded window upward (the rail only prefetches a 10-message tail,
    // so the first full fetch after a session switch prepends ~65 turns), which is handled by
    // anchoring on a visible turn below, exactly like "Load older messages" does.
    const anchorEl = isActiveStream ? streamEl.value : null;
    const grewUpward = Boolean(prev) && finalWindow.startIndex < (prev?.startIndex ?? 0);
    const shouldApply =
      nextMsgs.length > 0 || !prev || prev.messages.length === 0;
    const changed =
      shouldApply &&
      (!prev ||
        prev.fingerprint !== nextFp ||
        prev.hasMore !== finalWindow.hasMore ||
        prev.totalCount !== finalWindow.totalCount ||
        Boolean(prev.partial) !== nextPartial);

    if (changed) {
      delete locallySettledIdleFp[agentId];
      transcriptCache[agentId] = {
        source: nextSource,
        messages: nextMsgs,
        fingerprint: nextFp,
        totalCount: finalWindow.totalCount,
        startIndex: finalWindow.startIndex,
        hasMore: finalWindow.hasMore,
        partial: nextPartial,
      };
      transcriptStablePolls.set(agentId, 0);
      const prevBlock = extractLastBlockPreview(nextMsgs);
      if (prevBlock) {
        sessionPreviews[agentId] = prevBlock;
      }
      const persistSrc =
        nextSource === 'agy_jsonl' ||
        nextSource === 'claude_jsonl' ||
        nextSource === 'codex_jsonl' ||
        nextSource === 'events'
          ? nextSource
          : 'events';
      void durableStorage.saveTranscriptSnapshot(agentId, {
        source: persistSrc,
        messages: nextMsgs,
        fingerprint: nextFp,
        totalCount: finalWindow.totalCount,
        startIndex: finalWindow.startIndex,
        hasMore: finalWindow.hasMore,
      });
    } else {
      transcriptStablePolls.set(agentId, (transcriptStablePolls.get(agentId) ?? 0) + 1);
    }
    delete transcriptErrorByAgent[agentId];
    markTranscriptFetched(agentId);
    if (!prefetchOnly) {
      lastFullTranscriptFetchedAtByAgent.set(agentId, Date.now());
    }
    pruneLocalPendingForAgent(agentId, nextMsgs);

    // Keep live agent status (and matching clawtree session mirror) in sync so Chat never gets
    // stuck showing "working…" after tmux finishes or hides live `needs_input` permission cards.
    const liveAg = app.agents.find((a) => a.entity_id === agentId);
    const liveCt = app.clawtreeSessions.find((c) => c.entity_id === agentId);
    if (liveAg) {
      const lastMsg = nextMsgs[nextMsgs.length - 1];
      const hasQueued = (app.agentQueues[agentId]?.length ?? 0) > 0;
      const stableCount = transcriptStablePolls.get(agentId) ?? 0;
      const statusPlan = reconcileChatAgentStatus({
        serverStatus: data.status ?? null,
        currentStatus: liveAg.status,
        lastMessage: lastMsg ?? null,
        hasQueued,
        hasInteractivePrompt: Boolean(data.interactive_prompt),
        stablePolls: stableCount,
        settledFingerprintMatches: locallySettledIdleFp[agentId] === nextFp,
      });

      if (statusPlan.clearSettledIdle) {
        delete locallySettledIdleFp[agentId];
        suppressNextFinalizingByAgent.delete(agentId);
      } else if (statusPlan.markSettledIdle) {
        locallySettledIdleFp[agentId] = nextFp;
        suppressNextFinalizingByAgent.add(agentId);
      }
      if (statusPlan.nextStatus && liveAg.status !== statusPlan.nextStatus) {
        liveAg.status = statusPlan.nextStatus as (typeof app.agents)[number]['status'];
      }
      if (liveCt) {
        const mapped = mapEntityStatusToClawtree(liveAg.status);
        if (liveCt.status !== mapped) {
          liveCt.status = mapped;
        }
      }
    }

    if (isActiveStream) {
      if (selectedKey.value && pendingScrollRestoreKey === selectedKey.value) {
        void applyPendingSessionScrollRestore();
      } else if (!forceScroll && changed && grewUpward && anchorEl && !isUserNearBottom.value) {
        // Reading mid-history: hold the same turn under the cursor instead of letting the
        // newly prepended history shove the viewport (and the scrollbar) upward.
        //
        // Element-anchored for the same reason as `loadOlderTranscriptMessages`: this fires on
        // the first full fetch after opening a session, which prepends ~65 turns onto the rail's
        // 10-message prefetch. Those turns are offscreen, so a height-delta measurement reads
        // their `content-visibility` placeholders and undershoots — which is the jump you see
        // moments after landing on a session.
        const anchor = isStreamDomLive(anchorEl) && !isStreamTouching
          ? measureTurnAnchor(anchorEl)
          : null;
        await nextTick();
        if (anchor && isStreamDomLive(anchorEl) && activeSession.value?.entityId === agentId) {
          holdTurnAnchorThroughGrowth(anchorEl, anchor);
        }
      } else if (forceScroll || changed) {
        const effectiveForce =
          forceScroll &&
          !isStreamTouching &&
          userScrolledUpAt < fetchStartedAt &&
          lastStreamTouchEndAt < fetchStartedAt;
        scrollChatToBottom(effectiveForce);
      }
    }
  } catch (err) {
    // NEVER call markTranscriptFetched(agentId) inside catch: an empty-cache failure must
    // surface an honest error + Retry button instead of a blank Welcome screen or stuck skeleton!
    if (!signal?.aborted && !prefetchOnly) {
      transcriptErrorByAgent[agentId] = formatTranscriptFetchError(err);
    }
  } finally {
    if (prefetchOnly) {
      inFlightPrefetches.delete(agentId);
    } else if (activeFetchTokenByAgent.get(agentId) === fetchToken) {
      if (activeTranscriptFetchAgentId === agentId) {
        activeTranscriptFetchAgentId = null;
      }
      delete activeTranscriptSyncByAgent[agentId];
      setTranscriptLoading(agentId, false);
      if (activeSession.value?.entityId === agentId && isFinalizingResponse.value) {
        isFinalizingResponse.value = false;
        if (finalizingResetTimer) {
          clearTimeout(finalizingResetTimer);
          finalizingResetTimer = null;
        }
      }
      if (pendingTranscriptRefresh?.agentId === agentId) {
        const queued = pendingTranscriptRefresh;
        pendingTranscriptRefresh = null;
        if (
          isWorkViewActive.value &&
          workMode.value === 'chat' &&
          activeSession.value?.entityId === agentId &&
          !isClientOffline()
        ) {
          void fetchLiveTranscript(queued.agentId, queued.forceScroll, false, queued.reason);
        }
      }
    }
  }
}

const activeTranscriptPagination = computed(() => {
  const entityId = activeSession.value?.entityId;
  const offline =
    isClientOffline() ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting';
  if (!entityId) {
    return { hasMore: false, remainingCount: 0, loading: false, offline };
  }
  const cached = transcriptCache[entityId];
  if (!cached || !cached.hasMore || (cached.startIndex <= 0 && !cached.partial)) {
    return {
      hasMore: false,
      remainingCount: 0,
      loading: Boolean(loadingOlderByAgent[entityId]),
      offline,
    };
  }
  return {
    hasMore: true,
    remainingCount: cached.startIndex,
    loading: Boolean(loadingOlderByAgent[entityId]),
    offline,
  };
});

/**
 * Hold the turn the reader is looking at still while older history is prepended above it.
 *
 * `.stage-stream` sets `overflow-anchor: none`, so the browser will not do this, and the previous
 * approach — measure the height gained, add it to `scrollTop` — cannot work here: the prepended
 * turns are offscreen, and `content-visibility: auto` makes them report a 96px placeholder
 * instead of their real height. The gain was a large underestimate, the correction landed short,
 * and then the real heights arrived and slid the content further. That is the jump you get by
 * scrolling to the top of a long session right after opening it.
 *
 * Anchoring on an element that is already on screen sidesteps the measurement entirely, and the
 * re-apply below is driven by observed growth rather than a deadline, so it holds for exactly as
 * long as the heights keep resolving.
 */
let anchorHoldObserver: ResizeObserver | null = null;

function releaseTurnAnchorHold() {
  anchorHoldObserver?.disconnect();
  anchorHoldObserver = null;
}

function measureTurnAnchor(container: HTMLElement): ScrollAnchor | null {
  const containerTop = container.getBoundingClientRect().top;
  const candidates: AnchorCandidate[] = [];
  for (const node of container.querySelectorAll<HTMLElement>('[data-turn-id]')) {
    const id = node.dataset.turnId;
    if (!id) continue;
    const rect = node.getBoundingClientRect();
    candidates.push({ id, top: rect.top - containerTop, height: rect.height });
  }
  return pickScrollAnchor(candidates);
}

function applyTurnAnchor(container: HTMLElement, anchor: ScrollAnchor): boolean {
  const node = container.querySelector<HTMLElement>(
    `[data-turn-id="${CSS.escape(anchor.id)}"]`
  );
  if (!node) return false;
  const screenOffsetAfter = node.getBoundingClientRect().top - container.getBoundingClientRect().top;
  const next = anchoredScrollTop({
    currentScrollTop: container.scrollTop,
    screenOffsetBefore: anchor.screenOffset,
    screenOffsetAfter,
  });
  if (Math.abs(next - container.scrollTop) < 1) return true;
  ignoreProgrammaticScrollUntil = nowMonotonicMs() + 180;
  container.scrollTop = next;
  programmaticScrollTargetTop = container.scrollTop;
  lastStreamScrollTop = container.scrollTop;
  lastStreamClientHeight = container.clientHeight;
  streamPeakScrollTop = container.scrollTop;
  return true;
}

/**
 * Re-apply the anchor for as long as the feed is still resolving heights.
 *
 * Stops once the height has been stable across two callbacks, when the anchor leaves the DOM, or
 * the moment the reader touches the stream — fighting a deliberate scroll is the complaint this
 * is meant to fix, not a side effect worth accepting.
 */
function holdTurnAnchorThroughGrowth(container: HTMLElement, anchor: ScrollAnchor) {
  releaseTurnAnchorHold();
  applyTurnAnchor(container, anchor);
  const feed = streamFeedEl.value;
  if (!feed || typeof ResizeObserver === 'undefined') return;
  let lastHeight = -1;
  let stablePasses = 0;
  anchorHoldObserver = new ResizeObserver(() => {
    if (!isStreamDomLive(container) || isStreamTouching) {
      releaseTurnAnchorHold();
      return;
    }
    const height = container.scrollHeight;
    if (height === lastHeight) {
      stablePasses += 1;
      if (stablePasses >= 2) releaseTurnAnchorHold();
      return;
    }
    lastHeight = height;
    stablePasses = 0;
    if (!applyTurnAnchor(container, anchor)) releaseTurnAnchorHold();
  });
  anchorHoldObserver.observe(feed);
}

async function loadOlderTranscriptMessages(agentId = activeSession.value?.entityId) {
  if (!agentId || isClientOffline()) return;
  if (app.hasNoDaemonBackend) return;
  const cached = transcriptCache[agentId];
  if (
    !cached ||
    !cached.hasMore ||
    (cached.startIndex <= 0 && !cached.partial) ||
    loadingOlderByAgent[agentId]
  ) {
    return;
  }
  loadingOlderByAgent[agentId] = true;
  const pageSize = isAndroidMobile.value ? 45 : 75;
  const needsPartialHydration = cached.startIndex <= 0 && Boolean(cached.partial);
  const anchorId = needsPartialHydration
    ? cached.messages.find(
        (m) => !m.id.startsWith('pending-ev-') && !m.id.startsWith('claude-q-')
      )?.id
    : undefined;
  try {
    const data = await app.getAgentTranscript(
      agentId,
      needsPartialHydration
        ? anchorId
          ? { limit: pageSize, beforeId: anchorId }
          : { limit: pageSize }
        : { limit: pageSize, beforeIndex: cached.startIndex }
    );
    const latestCached = transcriptCache[agentId];
    if (!latestCached) return;
    const incomingMsgs = (data.messages ?? []) as TranscriptMessage[];
    const existingIds = new Set(latestCached.messages.map((m) => m.id));
    const allIncomingOverlapCached =
      incomingMsgs.length > 0 && incomingMsgs.every((m) => existingIds.has(m.id));
    const isOlderDaemonTailFallback =
      needsPartialHydration &&
      !data.partial &&
      allIncomingOverlapCached &&
      typeof data.start_index === 'number' &&
      data.start_index > 0;

    const updated = isOlderDaemonTailFallback
      ? mergeTailTranscriptPage(latestCached, {
          messages: incomingMsgs,
          totalCount: data.total_count,
          startIndex: data.start_index,
          hasMore: data.has_more,
        })
      : prependOlderTranscriptPage(latestCached, {
          messages: incomingMsgs,
          totalCount: data.total_count,
          startIndex: data.start_index,
          hasMore: data.has_more,
        });
    const nextPartial = Boolean(data.partial) && updated.startIndex === 0;
    const nextFp = fingerprintTranscript(latestCached.source, updated.messages);
    transcriptCache[agentId] = {
      source: latestCached.source,
      messages: updated.messages,
      fingerprint: nextFp,
      totalCount: updated.totalCount,
      startIndex: updated.startIndex,
      hasMore: updated.hasMore,
      partial: nextPartial,
    };
    void durableStorage.saveTranscriptSnapshot(agentId, {
      source: latestCached.source,
      messages: updated.messages,
      fingerprint: nextFp,
      totalCount: updated.totalCount,
      startIndex: updated.startIndex,
      hasMore: updated.hasMore,
    });
    // Keep the turn the reader is on exactly where it is. Measured here rather than before the
    // request: during a slow fetch the reader keeps scrolling, and the old code restored them to
    // wherever they were when it started.
    const el = activeSession.value?.entityId === agentId ? streamEl.value : null;
    if (el && isStreamDomLive(el) && workMode.value === 'chat' && !isStreamTouching) {
      const anchor = measureTurnAnchor(el);
      await nextTick();
      if (
        anchor &&
        isStreamDomLive(el) &&
        activeSession.value?.entityId === agentId &&
        workMode.value === 'chat'
      ) {
        holdTurnAnchorThroughGrowth(el, anchor);
      }
    }
  } catch {
    // Keep existing loaded messages intact on transient network failure
  } finally {
    loadingOlderByAgent[agentId] = false;
  }
}

const sessionEvents = computed(() => {
  const s = activeSession.value;
  if (!s) return [];
  return [...app.eventLog]
    .filter((ev) => {
      if (
        ev.event_type !== 'agent.prompted' &&
        ev.event_type !== 'agent.output' &&
        ev.event_type !== 'clawtree.message_sent'
      ) {
        return false;
      }
      if (s.entityId) return ev.entity_id === s.entityId;
      if (s.clawtreeName && ev.entity_id === s.clawtreeName) return true;
      return false;
    })
    .sort((a, b) => a.seq - b.seq);
});

const displayMessages = computed<TranscriptMessage[]>(() => {
  const entityId = activeSession.value?.entityId;
  const cached = entityId ? transcriptCache[entityId] : undefined;
  if (cached && cached.messages.length > 0) {
    return cached.messages;
  }
  return sessionEvents.value.map((ev) => {
    const f = formatEventLine(ev);
    return {
      id: `ev-${ev.seq}`,
      role: f.kind === 'user' ? 'user' : f.kind === 'error' ? 'error' : f.kind === 'sys' ? 'system' : 'assistant',
      text: f.text,
      model: f.meta,
      created_at: ev.created_at,
    };
  });
});

interface CorrelatedTurnItem {
  id: string;
  role: 'user' | 'assistant' | 'error' | 'system';
  text: string;
  calls: TranscriptToolCall[];
  thoughts: string[];
  notes: string[];
  model?: string;
  created_at?: string;
  queued?: boolean;
  images?: string[];
  interruptedKind?: InterruptKind;
  /** A sent prompt the agent has still not acknowledged. Work view only. */
  unconfirmed?: boolean;
  /** Honest live delivery stage before the durable transcript copy arrives. */
  sendStatus?: 'queued_offline' | 'sending' | 'verifying' | 'sent' | 'failed';
  sendError?: string;
  pendingCommandId?: string;
  /** The "new messages" line, spliced in for rendering only. */
  unreadDivider?: boolean;
  specialMessage?: SpecialChatMessage;
  systemNotice?: string;
}


// Correlate consecutive assistant thinking + tool calls + final reply into ONE unified
// response block right underneath the prompt (handles both Gemini AGY & Claude multi-step turns).
const feedItems = computed<CorrelatedTurnItem[]>(() => {
  const items: CorrelatedTurnItem[] = [];
  let pendingInterrupt: { id: string; kind: InterruptKind; created_at?: string } | null = null;

  
  const curEntityId = activeSession.value?.entityId;
  const curLocalList = curEntityId ? localPendingPrompts[curEntityId] ?? [] : [];
  const curLocalNorms = new Set(
    curLocalList.map((lp) => normalizePromptText(lp.text)).filter(Boolean)
  );
  const isDisconnectedForTray =
    isClientOffline() ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting' ||
    app.syncState === 'ambiguous_retry';
  const isSyncingForTray = app.syncState === 'syncing';
  const nowTrayMs = Date.now();
  // Single-home invariant: ONLY suppress a bubble for prompts actually owned by the server queue
  // or visibly rendered in the offline Queue Tray — NEVER for transient online in-flight outbox
  // commands that belong to `localPendingPrompts` (which previously caused messages to vanish
  // into the void between Enter and the tmux/ACP transcript echo!).
  // Computed directly from `app.outbox` here (never referencing `activeQueuedPrompts`, which is
  // declared further down in `<script setup>` and would hit a TDZ error during immediate watchers).
  const visibleTrayOfflinePrompts: Array<{ prompt: string }> = [];
  if (curEntityId) {
    for (const e of app.outbox) {
      if (e.command.action.type !== 'prompt_agent' || e.command.action.agent_id !== curEntityId) {
        continue;
      }
      const stranded = isOutboxEntryStranded(e, settings.serverUrl, app.managedInfras);
      // Single-home invariant: non-stranded failed `prompt_agent` entries live exclusively in
      // the chat feed (with Retry/Dismiss), never duplicated in the Queue Tray.
      if (e.status === 'failed' && !stranded) {
        continue;
      }
      const pText = e.command.action.request.prompt;
      const norm = normalizePromptText(pText);
      if (!norm || curLocalNorms.has(norm)) continue;
      if (
        shouldShowOutboxEntryInQueueTray({
          status: e.status,
          attempts: e.attempts,
          queuedAtMs: Date.parse(e.command.queued_at),
          isDisconnected: isDisconnectedForTray,
          isSyncing: isSyncingForTray,
          nowMs: nowTrayMs,
          isStranded: stranded,
          hasLocalPendingBubble: false,
        })
      ) {
        visibleTrayOfflinePrompts.push({ prompt: pText });
      }
    }
  }
  const activeQueueNorms = buildChatFeedQueueNorms({
    serverQueue: curEntityId ? app.agentQueues[curEntityId] ?? [] : [],
    visibleTrayOfflinePrompts,
  });

  // Correlation lives in `correlateTranscript` so SpecFlow groups turns identically; what stays
  // here is the Work-only overlay of queue, outbox and local pending prompts.
  const correlated = correlateTranscript(displayMessages.value, {
    queuedNorms: activeQueueNorms,
  });
  items.push(...correlated.items);
  pendingInterrupt = correlated.trailingInterrupt;

  const entityId = activeSession.value?.entityId;
  const localList = entityId ? localPendingPrompts[entityId] ?? [] : [];
  const clientOfflineNow =
    isClientOffline() || app.syncState === 'offline' || app.syncState === 'reconnecting';
  if (localList.length > 0) {
    const nowMs = pendingClockNow.value;
    for (const lp of localList) {
      const tailUsers = echoCandidatesForPendingPrompt(displayMessages.value, {
        afterServerTs: lp.afterServerTs,
      });
      const supersession = evaluateTranscriptSupersession(displayMessages.value, {
        sentAtMs: lp.sentAt,
        afterServerTs: lp.afterServerTs,
        baselineServerTs: lp.baselineServerTs,
      });
      const outboxEntry = localPendingOutboxEntry(lp);
      const effectiveError =
        lp.failedError || (outboxEntry?.status === 'failed' ? outboxEntry.lastError : undefined);
      const accepted = localPendingWasAccepted(lp);
      const disposition = pendingPromptDisposition({
        reflected:
          transcriptHasCommand(displayMessages.value, lp.commandId) ||
          tailUsers.some((u) => isPendingPromptReflected(lp.text, u)),
        queued: !effectiveError && isLocalPendingRepresentedInQueue(lp.text, activeQueueNorms),
        ageMs: nowMs - lp.sentAt,
        accepted,
        inOutbox: localPendingIsInOutbox(lp),
        turnActive: entityId ? agentTurnActive(entityId) : false,
        supersededByUser: supersession.supersededByUser,
        supersededByAssistant: supersession.supersededByAssistant,
      });
      const stage = resolveBubbleDeliveryStage({
        disposition,
        accepted,
        outboxStatus: outboxEntry?.status ?? null,
        failedError: effectiveError ?? null,
        isOffline: clientOfflineNow,
      });
      if (stage !== null) {
        const attachedInterrupt = pendingInterrupt?.kind;
        pendingInterrupt = null;
        const segments = parsePromptMessageSegments(lp.text);
        for (let segIdx = 0; segIdx < segments.length; segIdx++) {
          const parsedPrompt = segments[segIdx];
          items.push({
            id: segIdx === 0 ? lp.id : `${lp.id}#seg-${segIdx}`,
            role: 'user',
            text: parsedPrompt.cleanText,
            calls: [],
            thoughts: [],
            notes: [],
            created_at: lp.createdAt,
            queued: false,
            interruptedKind: segIdx === 0 ? attachedInterrupt : undefined,
            specialMessage: parsedPrompt.special ?? undefined,
            systemNotice: parsedPrompt.systemNotice ?? undefined,
            unconfirmed: stage === 'unconfirmed',
            sendStatus: stage === 'unconfirmed' ? undefined : stage,
            sendError: stage === 'failed' ? effectiveError : undefined,
            pendingCommandId: lp.commandId,
          });
        }
      }
    }
  }

  // Zero-loss recovery: if an outbox `prompt_agent` command for this session exists without a
  // `localPendingPrompts` entry or Queue Tray entry (e.g. after a reload or failed send), render
  // it right in the chat feed so no message can ever vanish silently.
  if (entityId) {
    const outboxPrompts = app.outbox
      .filter(
        (e) =>
          e.command.action.type === 'prompt_agent' && e.command.action.agent_id === entityId
      )
      .map((e) => ({
        commandId: e.command.command_id,
        agentId: entityId,
        prompt:
          e.command.action.type === 'prompt_agent' ? e.command.action.request.prompt : '',
        queuedAt: e.command.queued_at,
        status: e.status,
        lastError: e.lastError,
        serverOrigin: e.serverOrigin,
        stranded: isOutboxEntryStranded(e, settings.serverUrl, app.managedInfras),
      }));
    const orphaned = findOrphanedOutboxPrompts({
      entityId,
      outboxPrompts,
      localPending: localList,
      queueTrayNorms: activeQueueNorms,
      transcriptMessages: displayMessages.value,
      activeServerUrl: settings.serverUrl,
      knownInfras: app.managedInfras,
    });
    for (const entry of orphaned) {
      const stage = resolveBubbleDeliveryStage({
        disposition: 'pending',
        accepted: false,
        outboxStatus: entry.status,
        failedError: entry.status === 'failed' ? entry.lastError || 'Delivery failed' : null,
        isOffline: clientOfflineNow,
      });
      if (stage !== null) {
        const segments = parsePromptMessageSegments(entry.prompt);
        for (let segIdx = 0; segIdx < segments.length; segIdx++) {
          const parsedPrompt = segments[segIdx];
          items.push({
            id:
              segIdx === 0
                ? `outbox-bubble:${entry.commandId}`
                : `outbox-bubble:${entry.commandId}#seg-${segIdx}`,
            role: 'user',
            text: parsedPrompt.cleanText,
            calls: [],
            thoughts: [],
            notes: [],
            created_at: entry.queuedAt,
            queued: false,
            specialMessage: parsedPrompt.special ?? undefined,
            systemNotice: parsedPrompt.systemNotice ?? undefined,
            unconfirmed: stage === 'unconfirmed',
            sendStatus: stage === 'unconfirmed' ? undefined : stage,
            sendError: stage === 'failed' ? entry.lastError || 'Delivery failed' : undefined,
            pendingCommandId: entry.commandId,
          });
        }
      }
    }
  }

  if (pendingInterrupt) {
    items.push(trailingInterruptDivider(pendingInterrupt));
    pendingInterrupt = null;
  }

  return items;
});

/**
 * Where this visit's "new messages" line sits, if anywhere.
 *
 * Held in a ref rather than derived fresh each render so the line stays put while you read past
 * it. It is cleared on session switch, which is what makes the next visit compute a new one.
 */
const unreadBoundaryId = ref<string | null>(null);

/**
 * The feed as rendered, with the unread divider spliced in.
 *
 * Kept separate from `feedItems` on purpose: that one's length drives the "New messages (N)"
 * pill and the empty-state checks, and an injected divider would quietly inflate both.
 */
const renderedFeedItems = computed(() => {
  const boundary = unreadBoundaryId.value;
  if (!boundary) return feedItems.value;
  const at = feedItems.value.findIndex((i) => i.id === boundary);
  if (at <= 0) return feedItems.value;
  const out = feedItems.value.slice();
  out.splice(at, 0, {
    id: `unread-divider:${boundary}`,
    role: 'system' as const,
    text: 'New',
    calls: [],
    thoughts: [],
    notes: [],
    unreadDivider: true,
  });
  return out;
});

let lastStreamScrollTop = 0;
let streamPeakScrollTop = 0;
/**
 * Viewport height as of the last scroll event.
 *
 * Carried so a scroll event caused by the viewport changing size can be told apart from the
 * reader scrolling — see `nextNearBottomState`. Without it, growing the composer by one line
 * unpinned the chat and raised the jump-to-bottom pill.
 */
let lastStreamClientHeight = 0;
let programmaticScrollTargetTop: number | null = null;
let userScrolledUpAt = 0;
let ignoreProgrammaticScrollUntil = 0;
let isStreamTouching = false;
let isStreamPointerDown = false;
let streamTouchStartX = 0;
let streamTouchStartY = 0;
let streamTouchLastX = 0;
let streamTouchLastY = 0;
let streamTouchDraggedUp = false;
let lastStreamTouchEndAt = 0;
let pendingScrollRestoreKey: string | null = null;
let scrollRestoreRafId: number | null = null;
let scrollRestoreSeq = 0;

function nowMonotonicMs(): number {
  return typeof performance !== 'undefined' ? performance.now() : Date.now();
}

function cancelPendingRestoreRaf() {
  scrollRestoreSeq += 1;
  if (scrollRestoreRafId !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(scrollRestoreRafId);
    scrollRestoreRafId = null;
  }
}

function isStreamDomLive(el: HTMLElement | null): el is HTMLElement {
  return Boolean(el && el.isConnected && el.clientHeight > 0);
}

/** Set by the frame pass, consumed by the settle pass. */
let pendingScrollSaveKey: string | null = null;

/**
 * Paces the scroll handler: cheap viewport bookkeeping once per frame, the expensive turn-anchor
 * measurement once after scrolling stops.
 */
const streamScrollWork = createScrollWorkScheduler({
  onFrame: runStreamScrollFrame,
  onSettled: () => {
    const key = pendingScrollSaveKey;
    pendingScrollSaveKey = null;
    if (key) saveCurrentSessionScroll(key);
  },
  settleMs: SCROLL_SETTLE_MS,
  timing: browserScrollWorkTiming(),
});

function saveCurrentSessionScroll(key = selectedKey.value) {
  if (!key || !isWorkViewActive.value || workMode.value !== 'chat') return;
  if (activeVmTerminal.value || activeBrowserTab.value) return;
  if (pendingScrollRestoreKey === key) return;
  if (isSessionTranscriptLoading.value) return;
  if (feedItems.value.length === 0 && pendingPrompts.value.length === 0) return;
  const el = streamEl.value;
  if (!isStreamDomLive(el)) return;
  sessionScrollStore.capture(
    key,
    {
      scrollTop: el.scrollTop,
      scrollHeight: el.scrollHeight,
      clientHeight: el.clientHeight,
    },
    // Which TURN was at the top, not just how far down we were. The pixel offset alone cannot
    // survive a round trip: on the way back the turns report `content-visibility` placeholders,
    // so the saved offset gets clamped into a much shorter `scrollHeight` and lands near the top.
    { anchor: measureTurnAnchor(el) }
  );
}

function applyProgrammaticScroll(
  el: HTMLElement,
  targetTop: number,
  atBottom: boolean,
  key: string | null,
  persistSnapshot = false
) {
  ignoreProgrammaticScrollUntil = nowMonotonicMs() + 120;
  el.scrollTop = targetTop;
  programmaticScrollTargetTop = el.scrollTop;
  lastStreamScrollTop = el.scrollTop;
  lastStreamClientHeight = el.clientHeight;
  streamPeakScrollTop = el.scrollTop;
  isUserNearBottom.value = atBottom;
  if (atBottom) {
    unseenMessagesCount.value = 0;
  }
  if (
    persistSnapshot &&
    key &&
    !isSessionTranscriptLoading.value &&
    (feedItems.value.length > 0 || pendingPrompts.value.length > 0)
  ) {
    if (atBottom) {
      sessionScrollStore.markPinnedToBottom(key, {
        scrollTop: el.scrollTop,
        scrollHeight: el.scrollHeight,
        clientHeight: el.clientHeight,
      });
    } else {
      sessionScrollStore.capture(key, {
        scrollTop: el.scrollTop,
        scrollHeight: el.scrollHeight,
        clientHeight: el.clientHeight,
      });
    }
  }
}

/**
 * Hold the view at the newest message while late layout lands.
 *
 * A session swap paints the feed, but markdown, syntax highlighting, images, and web fonts all
 * resolve over the following frames and keep growing `scrollHeight`. A single post-paint frame
 * therefore pins to a "bottom" that stops being the bottom a moment later, stranding the reader
 * mid-history (and nudging the scrollbar). Re-pin each frame until the height stops moving.
 */
let bottomSettleRafId: number | null = null;

function cancelBottomSettle() {
  if (bottomSettleRafId !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(bottomSettleRafId);
  }
  bottomSettleRafId = null;
}

function settleStreamToBottom(key: string | null) {
  if (!key || typeof requestAnimationFrame !== 'function') return;
  cancelBottomSettle();
  bottomSettleRafId = requestAnimationFrame(() => {
    bottomSettleRafId = null;
    if (selectedKey.value !== key) return;
    pinStreamToBottomIfFollowing();
  });
}

/**
 * Re-pin to the newest message, if that is still where the reader is meant to be.
 *
 * Every guard here is a reason to leave the scroll position alone: the user moved to another
 * session, took the keyboard elsewhere, is dragging, scrolled up, or a restore is mid-flight.
 */
function pinStreamToBottomIfFollowing() {
  if (!isWorkViewActive.value || workMode.value !== 'chat') return;
  if (activeVmTerminal.value || activeBrowserTab.value) return;
  if (pendingScrollRestoreKey) return;
  if (
    !shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: isUserNearBottom.value,
      hasActiveSelection: hasActiveDomSelection(),
      nowMs: Date.now(),
      userScrolledUpAtMs: userScrolledUpAt,
      isTouching: isStreamTouching,
      isPointerDown: isStreamPointerDown,
      lastTouchEndAtMs: lastStreamTouchEndAt,
    })
  ) {
    return;
  }

  const el = streamEl.value;
  if (!isStreamDomLive(el)) return;

  const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
  if (maxScroll - el.scrollTop <= 1) return;
  applyProgrammaticScroll(el, maxScroll, true, selectedKey.value, true);
}

/**
 * Keep the view glued to the newest message while the feed is still growing.
 *
 * The time-boxed loop this replaces could not win against `content-visibility: auto` on
 * `.t3-turn`. Offscreen turns report `contain-intrinsic-size` (96px) until the browser actually
 * renders them, so a fresh session's `scrollHeight` is a large underestimate — 75 turns guess
 * ~7200px where the truth may be 30000px. Scrolling to that guessed bottom renders the turns
 * around it, their real heights land, `scrollHeight` jumps, and the bottom moves further away.
 * Each pass only renders about a viewport's worth, so a long transcript needs many passes and
 * the old 900ms budget ran out partway — leaving the reader stranded near the top. That is why
 * it only happened "sometimes": short sessions converged, long ones did not.
 *
 * Driving this off the observed size instead means it re-pins exactly as many times as the
 * content actually grows, with no deadline to lose to. Pinning changes `scrollTop`, never the
 * content box, so this cannot feed itself — only genuine growth schedules another pass.
 */
const streamFeedEl = ref<HTMLElement | null>(null);
let streamResizeObserver: ResizeObserver | null = null;

function observeStreamFeed(el: HTMLElement | null) {
  streamResizeObserver?.disconnect();
  if (typeof ResizeObserver === 'undefined') return;
  streamResizeObserver = new ResizeObserver(() => pinStreamToBottomIfFollowing());
  if (el) streamResizeObserver.observe(el);
  // Also watch the scroll container, not just its content. The composer is a sibling of the
  // stream in a flex column, so growing a multi-line draft shrinks the stream's viewport from
  // the bottom — the content box never changes, so observing the feed alone misses it entirely
  // and the newest message slides out of sight behind the composer as you type.
  if (streamEl.value) streamResizeObserver.observe(streamEl.value);
}

// The feed element is swapped out whenever the stage shows the skeleton or the welcome card,
// so follow the ref rather than observing once on mount.
watch([streamFeedEl, streamEl], () => observeStreamFeed(streamFeedEl.value), {
  immediate: true,
});

function cancelAutoRestoreOnUserInteraction(scrolledUp = false) {
  cancelPendingRestoreRaf();
  cancelBottomSettle();
  if (composerResizeRafId !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(composerResizeRafId);
    composerResizeRafId = null;
  }
  releaseTurnAnchorHold();
  ignoreProgrammaticScrollUntil = 0;
  programmaticScrollTargetTop = null;
  const hasVisibleContent =
    !isSessionTranscriptLoading.value &&
    (feedItems.value.length > 0 || pendingPrompts.value.length > 0);
  if (scrolledUp || hasVisibleContent) {
    pendingScrollRestoreKey = null;
  }
  if (scrolledUp) {
    isUserNearBottom.value = false;
    userScrolledUpAt = Date.now();
  }
}

function clearStreamPointerDown() {
  isStreamPointerDown = false;
}

function onStreamPointerDown() {
  isStreamPointerDown = true;
  cancelAutoRestoreOnUserInteraction(false);
  if (typeof window !== 'undefined') {
    window.addEventListener('pointerup', clearStreamPointerDown, { once: true });
    window.addEventListener('pointercancel', clearStreamPointerDown, { once: true });
  }
}

function onStreamTouchStart(e: TouchEvent) {
  isStreamTouching = true;
  streamTouchDraggedUp = false;
  if (e.touches.length > 0) {
    streamTouchStartX = e.touches[0].clientX;
    streamTouchStartY = e.touches[0].clientY;
    streamTouchLastX = streamTouchStartX;
    streamTouchLastY = streamTouchStartY;
  }
  cancelAutoRestoreOnUserInteraction(false);
  onSessionSwipeStart(e, true);
}

function onStreamTouchMove(e: TouchEvent) {
  if (e.touches.length === 1) {
    const x = e.touches[0].clientX;
    const y = e.touches[0].clientY;
    const dxFromStart = x - streamTouchStartX;
    const dyFromStart = y - streamTouchStartY;
    const dxStep = x - streamTouchLastX;
    const dyStep = y - streamTouchLastY;
    streamTouchLastX = x;
    streamTouchLastY = y;
    // Finger dragging downward (positive dy) scrolls chat UP toward older messages.
    // Unpin immediately so background polls/SSE updates can never fight an upward drag.
    if (
      (dyFromStart > 6 && dyFromStart >= Math.abs(dxFromStart) * 0.75) ||
      (dyStep > 3 && dyStep >= Math.abs(dxStep))
    ) {
      streamTouchDraggedUp = true;
      cancelAutoRestoreOnUserInteraction(true);
    } else if (dyFromStart < -6 && Math.abs(dyFromStart) >= Math.abs(dxFromStart) * 0.75) {
      streamTouchDraggedUp = false;
      cancelAutoRestoreOnUserInteraction(false);
    }
  }
  onSessionSwipeMove(e);
}

function onStreamTouchEnd(e: TouchEvent) {
  if (e.touches.length === 0) {
    isStreamTouching = false;
    lastStreamTouchEndAt = Date.now();
    if (streamTouchDraggedUp) {
      userScrolledUpAt = Math.max(userScrolledUpAt, lastStreamTouchEndAt);
      isUserNearBottom.value = false;
    }
    streamTouchDraggedUp = false;
  }
  onSessionSwipeEnd(e);
}

function onStreamTouchCancel() {
  isStreamTouching = false;
  lastStreamTouchEndAt = Date.now();
  streamTouchDraggedUp = false;
  onSessionSwipeCancel();
}

function onStreamWheel(ev: WheelEvent) {
  lastStreamUserScrollActivityAt = Date.now();
  if (ev.deltaY < 0) {
    cancelAutoRestoreOnUserInteraction(true);
  } else if (ev.deltaY > 0) {
    cancelAutoRestoreOnUserInteraction(false);
  }
}

/**
 * The scroll handler proper. Runs at most once per frame.
 *
 * It reads `scrollHeight` / `clientHeight`, each of which forces a synchronous layout, so running
 * it per scroll event meant dozens of forced layouts a second on a list the browser is already
 * resolving `content-visibility` placeholders for.
 */
function runStreamScrollFrame() {
  const el = streamEl.value;
  if (!isStreamDomLive(el)) return;
  const key = selectedKey.value;
  const top = el.scrollTop;
  const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
  const dist = Math.max(0, maxScroll - top);

  // Ignore synthetic browser scroll echoes from programmatic restores/session swaps,
  // but NEVER ignore real user touches or upward motion away from the programmatic target.
  if (
    shouldIgnoreProgrammaticScrollEvent({
      nowMonoMs: nowMonotonicMs(),
      ignoreUntilMonoMs: ignoreProgrammaticScrollUntil,
      hasPendingRestore: Boolean(key && pendingScrollRestoreKey === key),
      isTouching: isStreamTouching,
      isPointerDown: isStreamPointerDown,
      currentScrollTop: top,
      lastScrollTop: lastStreamScrollTop,
      programmaticTargetTop: programmaticScrollTargetTop,
    })
  ) {
    lastStreamScrollTop = top;
    lastStreamClientHeight = el.clientHeight;
    streamPeakScrollTop = Math.max(streamPeakScrollTop, top);
    return;
  }

  const next = nextNearBottomState({
    scrollTop: top,
    scrollHeight: el.scrollHeight,
    clientHeight: el.clientHeight,
    prevScrollTop: lastStreamScrollTop,
    prevClientHeight: lastStreamClientHeight,
    peakScrollTop: streamPeakScrollTop,
    wasNearBottom: isUserNearBottom.value,
    isTouching: isStreamTouching,
    touchDraggedUp: streamTouchDraggedUp,
    scrolledUpAtMs: userScrolledUpAt,
    nowMs: Date.now(),
  });

  lastStreamScrollTop = top;
  lastStreamClientHeight = el.clientHeight;
  streamPeakScrollTop = next.peakScrollTop;
  userScrolledUpAt = next.scrolledUpAtMs;
  isUserNearBottom.value = next.nearBottom;

  // A resize carries no intent, so it must not save a position or clear the unseen badge.
  if (next.viewportResized) return;

  // Deliberately above the scroll-up early return: reaching the top of the stream IS a scroll up,
  // so this check never ran where it used to sit at the end of this function, and history only
  // ever loaded from the explicit button. The loader anchors the turn the reader is on.
  if (
    shouldAutoLoadOlderHistory({
      scrollTop: top,
      viewportResized: next.viewportResized,
      nearBottom: next.nearBottom,
      hasMore: activeTranscriptPagination.value.hasMore,
      alreadyLoading: activeTranscriptPagination.value.loading,
      transcriptLoading: isSessionTranscriptLoading.value,
      isTouching: isStreamTouching,
    })
  ) {
    void loadOlderTranscriptMessages();
  }

  // The save itself is deferred to `streamScrollWork`'s settle pass: it measures every turn, and
  // the position is about to change again anyway while the scroll is still moving.
  if (next.sawScrollUp) {
    pendingScrollSaveKey = key;
    return;
  }

  if (next.nearBottom && unseenMessagesCount.value > 0) {
    unseenMessagesCount.value = 0;
  }
  pendingScrollSaveKey = key;
}

/**
 * Every scroll event lands here and does nothing but pace the real work.
 *
 * `measureTurnAnchor` — a `getBoundingClientRect()` on each of ~75 turns — used to run from here
 * via `saveCurrentSessionScroll` on every single event. The anchor is only read when leaving or
 * restoring a session, so measuring it while the scroll is still moving was pure waste.
 */
function onStreamScroll() {
  lastStreamUserScrollActivityAt = Date.now();
  streamScrollWork.notify();
}

function hasActiveDomSelection(): boolean {
  if (typeof window === 'undefined') return false;
  const activeTag = document.activeElement?.tagName;
  if (activeTag === 'TEXTAREA' || activeTag === 'INPUT') return false;
  const sel = window.getSelection();
  return Boolean(sel && sel.rangeCount > 0 && !sel.isCollapsed && sel.toString().length > 0);
}

function requestSessionScrollRestore(key: string | null) {
  cancelPendingRestoreRaf();
  if (!key) {
    pendingScrollRestoreKey = null;
    return;
  }
  pendingScrollRestoreKey = key;
  const saved = sessionScrollStore.get(key);
  isUserNearBottom.value = saved ? saved.atBottom : true;
  userScrolledUpAt = 0;
  unseenMessagesCount.value = 0;
  ignoreProgrammaticScrollUntil = nowMonotonicMs() + 300;
  void applyPendingSessionScrollRestore();
}

async function applyPendingSessionScrollRestore() {
  const key = pendingScrollRestoreKey;
  if (!key || selectedKey.value !== key) return;
  if (!isWorkViewActive.value || workMode.value !== 'chat') return;

  const seq = ++scrollRestoreSeq;
  await nextTick();
  if (seq !== scrollRestoreSeq || pendingScrollRestoreKey !== key || selectedKey.value !== key) {
    return;
  }
  if (!isWorkViewActive.value || workMode.value !== 'chat') return;
  if (activeVmTerminal.value || activeBrowserTab.value) return;

  const el = streamEl.value;
  if (!isStreamDomLive(el) || isStreamTouching) return;

  const hasContent = feedItems.value.length > 0 || pendingPrompts.value.length > 0;
  if (isSessionTranscriptLoading.value || !hasContent) {
    const entityId = activeSession.value?.entityId;
    const confirmedEmpty =
      !isSessionTranscriptLoading.value && (!entityId || transcriptFetchedIds.value.has(entityId));
    if (confirmedEmpty) {
      pendingScrollRestoreKey = null;
      isUserNearBottom.value = true;
    }
    return;
  }

  const target = sessionScrollStore.computeRestoreTarget(key, {
    scrollTop: el.scrollTop,
    scrollHeight: el.scrollHeight,
    clientHeight: el.clientHeight,
  });

  // Mid-history with a saved turn: put that turn back where it was and hold it there while the
  // feed resolves its heights. This is the case the pixel offset could never get right — the
  // offset was clamped into a `scrollHeight` built from `content-visibility` placeholders, which
  // is why switching back to a long session sometimes landed at the top.
  if (!target.atBottom && target.anchorTurnId) {
    const anchor = { id: target.anchorTurnId, screenOffset: target.anchorOffset ?? 0 };
    if (applyTurnAnchor(el, anchor)) {
      isUserNearBottom.value = false;
      pendingScrollRestoreKey = null;
      holdTurnAnchorThroughGrowth(el, anchor);
      return;
    }
    // The anchored turn is not in the DOM yet. Leaving the restore pending retries it on the
    // next transcript update rather than falling back to the offset that lands wrong.
    if (target.heightNotSettled) return;
  }

  // Do not overwrite a saved mid-history offset before the post-paint layout pass finishes.
  // For the bottom case, overshoot and let the browser clamp — immune to measurement rounding.
  applyProgrammaticScroll(
    el,
    target.atBottom ? el.scrollHeight : target.scrollTop,
    target.atBottom,
    key,
    target.atBottom
  );
  pendingScrollRestoreKey = null;

  if (typeof requestAnimationFrame === 'function') {
    scrollRestoreRafId = requestAnimationFrame(() => {
      scrollRestoreRafId = null;
      if (seq !== scrollRestoreSeq || selectedKey.value !== key) return;
      if (!isWorkViewActive.value || workMode.value !== 'chat') return;
      if (activeVmTerminal.value || activeBrowserTab.value) return;
      const liveEl = streamEl.value;
      if (!isStreamDomLive(liveEl) || isStreamTouching) return;
      const refined = sessionScrollStore.computeRestoreTarget(key, {
        scrollTop: liveEl.scrollTop,
        scrollHeight: liveEl.scrollHeight,
        clientHeight: liveEl.clientHeight,
      });
      applyProgrammaticScroll(
        liveEl,
        refined.atBottom ? liveEl.scrollHeight : refined.scrollTop,
        refined.atBottom,
        key,
        refined.atBottom
      );
      // Markdown/images/highlighting keep growing the feed past this frame — hold the bottom.
      if (refined.atBottom) {
        settleStreamToBottom(key);
      }
    });
  }
}

function scrollChatToBottom(force = false) {
  if (
    !shouldAutoScrollOnUpdate({
      force,
      isUserNearBottom: isUserNearBottom.value,
      hasActiveSelection: hasActiveDomSelection(),
      nowMs: Date.now(),
      userScrolledUpAtMs: userScrolledUpAt,
      isTouching: isStreamTouching,
      isPointerDown: isStreamPointerDown,
      lastTouchEndAtMs: lastStreamTouchEndAt,
    })
  ) {
    return;
  }
  if (force) {
    cancelPendingRestoreRaf();
    pendingScrollRestoreKey = null;
    userScrolledUpAt = 0;
    streamTouchDraggedUp = false;
  }
  void nextTick(() => {
    const el = streamEl.value;
    if (!isStreamDomLive(el)) return;
    if (
      !shouldAutoScrollOnUpdate({
        force,
        isUserNearBottom: isUserNearBottom.value,
        hasActiveSelection: hasActiveDomSelection(),
        nowMs: Date.now(),
        userScrolledUpAtMs: userScrolledUpAt,
        isTouching: isStreamTouching,
        isPointerDown: isStreamPointerDown,
        lastTouchEndAtMs: lastStreamTouchEndAt,
      })
    ) {
      return;
    }
    applyProgrammaticScroll(el, el.scrollHeight, true, selectedKey.value, true);
    settleStreamToBottom(selectedKey.value);
  });
}

function maybeTrimPinnedTranscriptCache(agentId: string | undefined) {
  if (!agentId || activeSession.value?.entityId !== agentId) return;
  if (workMode.value !== 'chat') return;
  if (!isUserNearBottom.value || isStreamTouching || loadingOlderByAgent[agentId]) return;
  const cached = transcriptCache[agentId];
  if (!cached) return;
  const maxDomMsgs = isAndroidMobile.value ? 140 : 240;
  const keepTail = isAndroidMobile.value ? 60 : 90;
  if (cached.messages.length <= maxDomMsgs) return;
  const trimmed = trimTranscriptWindowToTail(cached, keepTail, maxDomMsgs);
  if (trimmed === cached) return;
  const isPartial = Boolean(cached.partial) && cached.startIndex === 0;
  const nextWindow = isPartial
    ? {
        ...trimmed,
        startIndex: 0,
        totalCount: trimmed.messages.length,
        hasMore: true,
      }
    : trimmed;
  const nextFp = fingerprintTranscript(cached.source, nextWindow.messages);
  transcriptCache[agentId] = {
    source: cached.source,
    messages: nextWindow.messages,
    fingerprint: nextFp,
    totalCount: nextWindow.totalCount,
    startIndex: nextWindow.startIndex,
    hasMore: nextWindow.hasMore,
    partial: isPartial,
  };
}

function jumpToBottomSmooth() {
  cancelPendingRestoreRaf();
  pendingScrollRestoreKey = null;
  userScrolledUpAt = 0;
  lastStreamTouchEndAt = 0;
  streamTouchDraggedUp = false;
  unseenMessagesCount.value = 0;
  isUserNearBottom.value = true;
  maybeTrimPinnedTranscriptCache(activeSession.value?.entityId);
  void nextTick(() => {
    const el = streamEl.value;
    if (!isStreamDomLive(el)) return;
    ignoreProgrammaticScrollUntil = nowMonotonicMs() + 350;
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    const bottomTop = Math.max(0, el.scrollHeight - el.clientHeight);
    programmaticScrollTargetTop = bottomTop;
    lastStreamScrollTop = bottomTop;
    lastStreamClientHeight = el.clientHeight;
    streamPeakScrollTop = bottomTop;
    if (selectedKey.value) {
      sessionScrollStore.markPinnedToBottom(selectedKey.value, {
        scrollTop: el.scrollHeight,
        scrollHeight: el.scrollHeight,
        clientHeight: el.clientHeight,
      });
    }
  });
}

// Ensure tmux on demand (only when opening the Tmux tab or sending a prompt, NEVER on
// passive chat mount), with a strict 6s AbortController timeout.
const ensuredTmuxAt = new Map<string, number>();

async function ensureSingleTmuxSession(agentId: string) {
  if (settings.simulatedOffline) return;
  if (app.hasNoDaemonBackend) return;
  const spec = app.agents.find((a) => a.entity_id === agentId);
  if (spec?.transport === 'acp') return;
  const now = Date.now();
  const prev = ensuredTmuxAt.get(agentId) ?? 0;
  if (now - prev < 60_000) return;
  ensuredTmuxAt.set(agentId, now);
  try {
    const resp = await workAuthorizedFetch(
      `/api/v1/agents/${encodeURIComponent(agentId)}/tmux/ensure`,
      { method: 'POST' },
      false,
      6_000
    );
    if (!resp.ok) {
      ensuredTmuxAt.delete(agentId);
    }
  } catch {
    ensuredTmuxAt.delete(agentId);
  }
}

// Keep per-session transcript cache warm without ever wiping messages to empty on switch!
watch(
  [workMode, () => activeSession.value?.entityId],
  ([mode, entityId], prev) => {
    const prevMode = prev?.[0];
    const prevEntityId = prev?.[1];
    const switchedTarget = entityId !== prevEntityId || mode !== prevMode;
    if (!switchedTarget && prev !== undefined) return;
    if (entityId !== prevEntityId) {
      isFinalizingResponse.value = false;
      if (finalizingResetTimer) {
        clearTimeout(finalizingResetTimer);
        finalizingResetTimer = null;
      }
      qaFreeAnswer.value = '';
    }
    if (isWorkViewActive.value && mode === 'tmux' && typeof entityId === 'string') {
      void ensureSingleTmuxSession(entityId);
    }
    if (isWorkViewActive.value && mode === 'chat' && typeof entityId === 'string') {
      hydratePrefetchedTranscript(entityId);
      if (switchedTarget && selectedKey.value) {
        requestSessionScrollRestore(selectedKey.value);
      }
      // Fetch lightweight queue immediately in parallel (~15ms) so queued prompts appear
      // right away after reload/switch without waiting for full remote transcript parsing.
      void app.loadAgentQueue(entityId);
      if (!shouldSkipFreshTranscriptSync(entityId, 'switch', false)) {
        void fetchLiveTranscript(entityId, false, false, 'switch');
      }
    }
  },
  { immediate: true }
);

const pendingPrompts = computed(() => {
  const s = activeSession.value;
  if (!s) return [];
  // Show durable outbox items whenever offline/reconnecting/ambiguous_retry (e.g. subway tunnel)
  // without flashing transient "queued" bubbles on healthy instant online sends.
  const isDisconnected =
    settings.simulatedOffline ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting' ||
    app.syncState === 'ambiguous_retry';
  const localTexts = new Set(
    (s.entityId ? localPendingPrompts[s.entityId] ?? [] : []).map((p) => normalizePromptText(p.text))
  );
  const queuedNorms = buildQueuedPromptNormSet(s.entityId ? app.agentQueues[s.entityId] ?? [] : []);
  const recentDeliveredTexts = recentUserPromptNorms(displayMessages.value);
  return app.outbox
    .filter((e) => {
      if (isOutboxEntryStranded(e, settings.serverUrl, app.managedInfras)) return false;
      if (!isDisconnected && e.status !== 'ambiguous_retry') return false;
      if (e.command.action.type === 'prompt_agent' && s.entityId) {
        if (e.command.action.agent_id !== s.entityId) return false;
        const norm = normalizePromptText(e.command.action.request.prompt);
        return !localTexts.has(norm) && !queuedNorms.has(norm) && !recentDeliveredTexts.has(norm);
      }
      if (e.command.action.type === 'clawtree_send' && s.clawtreeName) {
        return e.command.action.to === s.clawtreeName;
      }
      return false;
    })
    .map((e) => {
      const text =
        e.command.action.type === 'prompt_agent'
          ? e.command.action.request.prompt
          : e.command.action.type === 'clawtree_send'
            ? e.command.action.message
            : e.summary;
      return { id: e.command.command_id, text };
    });
});

/**
 * Whether the stage is waiting on messages, and why.
 *
 * The `why` is the point: this used to be a single boolean that went false the moment the sync
 * connection dropped, so "reconnecting and pulling your history" looked exactly like "this
 * session is empty".
 */
const sessionTranscriptState = computed<TranscriptLoadState>(() => {
  const s = activeSession.value;
  if (!s?.entityId) return 'ready';
  return transcriptLoadState({
    hasContent: feedItems.value.length > 0 || pendingPrompts.value.length > 0,
    inFlight: transcriptLoadingIds.value.has(s.entityId),
    fetched: transcriptFetchedIds.value.has(s.entityId),
    hasCache: Boolean(transcriptCache[s.entityId]),
    clientOffline: isClientOffline(),
    syncState: app.syncState,
    hasError: Boolean(transcriptErrorByAgent[s.entityId]),
  });
});

const isSessionTranscriptLoading = computed(() =>
  transcriptShowsSkeleton(sessionTranscriptState.value)
);

const sessionTranscriptLoadLabel = computed(() =>
  transcriptLoadLabel(sessionTranscriptState.value, activeSession.value?.label ?? '')
);

/** Offline with nothing stored for this session, so there is nothing coming and nothing to show. */
const isSessionTranscriptOffline = computed(() => sessionTranscriptState.value === 'offline');

/** Last transcript fetch failed with nothing cached; surface honest error + Retry button. */
const isSessionTranscriptError = computed(() => sessionTranscriptState.value === 'error');
const activeTranscriptError = computed(() => {
  const id = activeSession.value?.entityId;
  return id ? transcriptErrorByAgent[id] ?? null : null;
});

function retryActiveTranscript() {
  const id = activeSession.value?.entityId;
  if (!id) return;
  delete transcriptErrorByAgent[id];
  void fetchLiveTranscript(id, false, false, 'manual');
}

const sessionSyncIndicator = ref<{
  visible: boolean;
  label: 'Syncing…' | 'Reconnecting…';
  tone: 'syncing' | 'reconnecting';
  tooltip: string;
}>({
  visible: false,
  label: 'Syncing…',
  tone: 'syncing',
  tooltip: '',
});
let syncIndicatorTimer: ReturnType<typeof setTimeout> | null = null;
let syncIndicatorVisibleSince: number | null = null;
let syncIndicatorLastReason: SessionSyncReason | null = null;
let syncIndicatorLastTone: 'syncing' | 'reconnecting' | null = null;
let syncIndicatorAgentId: string | null = null;
let reconnectingSinceMs: number | null = null;
const lastBgSyncHiddenAtByAgent = new Map<string, number>();

function clearSyncIndicatorTimer() {
  if (syncIndicatorTimer) {
    clearTimeout(syncIndicatorTimer);
    syncIndicatorTimer = null;
  }
}

function resetSyncIndicatorState() {
  clearSyncIndicatorTimer();
  syncIndicatorVisibleSince = null;
  syncIndicatorLastReason = null;
  syncIndicatorLastTone = null;
  sessionSyncIndicator.value = {
    visible: false,
    label: 'Syncing…',
    tone: 'syncing',
    tooltip: '',
  };
}

function recomputeSessionSyncIndicator() {
  clearSyncIndicatorTimer();
  const agentId = workMode.value === 'chat' ? activeSession.value?.entityId ?? null : null;
  const nowMs = Date.now();

  if (agentId !== syncIndicatorAgentId) {
    syncIndicatorAgentId = agentId;
    syncIndicatorVisibleSince = null;
    syncIndicatorLastReason = null;
    syncIndicatorLastTone = null;
  }

  const isGlobalReconnecting =
    app.syncState === 'reconnecting' || app.syncState === 'ambiguous_retry';
  if (isGlobalReconnecting) {
    if (reconnectingSinceMs === null) reconnectingSinceMs = nowMs;
  } else {
    reconnectingSinceMs = null;
  }

  const inFlight = agentId ? activeTranscriptSyncByAgent[agentId] ?? null : null;
  const view = evaluateSessionSyncIndicator({
    agentId,
    showsSkeleton: isSessionTranscriptLoading.value,
    clientOffline: isClientOffline(),
    syncState: app.syncState,
    hasContent: feedItems.value.length > 0 || pendingPrompts.value.length > 0,
    inFlightStartedAt: inFlight?.startedAt ?? null,
    inFlightReason: inFlight?.reason ?? null,
    reconnectingSince: reconnectingSinceMs,
    visibleSince: syncIndicatorVisibleSince,
    lastVisibleReason: syncIndicatorLastReason,
    lastVisibleTone: syncIndicatorLastTone,
    lastBackgroundHiddenAt: agentId ? lastBgSyncHiddenAtByAgent.get(agentId) ?? null : null,
    nowMs,
  });

  if (view.visible) {
    if (syncIndicatorVisibleSince === null) {
      syncIndicatorVisibleSince = nowMs;
    }
    syncIndicatorLastReason = inFlight?.reason ?? (isGlobalReconnecting ? 'reconnect' : syncIndicatorLastReason);
    syncIndicatorLastTone = view.tone;
  } else if (syncIndicatorVisibleSince !== null) {
    if (agentId && syncIndicatorLastReason === 'background') {
      lastBgSyncHiddenAtByAgent.set(agentId, nowMs);
    }
    syncIndicatorVisibleSince = null;
    syncIndicatorLastReason = null;
    syncIndicatorLastTone = null;
  }

  sessionSyncIndicator.value = {
    visible: view.visible,
    label: view.label,
    tone: view.tone,
    tooltip: view.tooltip,
  };

  if (view.nextCheckInMs !== null) {
    syncIndicatorTimer = setTimeout(() => {
      syncIndicatorTimer = null;
      recomputeSessionSyncIndicator();
    }, view.nextCheckInMs);
  }
}

watch(
  [
    () => activeSession.value?.entityId,
    workMode,
    () => {
      const id = activeSession.value?.entityId;
      const entry = id ? activeTranscriptSyncByAgent[id] : undefined;
      return entry ? `${entry.startedAt}:${entry.reason}` : '';
    },
    isSessionTranscriptLoading,
    () => settings.simulatedOffline,
    () => app.syncState,
    () => feedItems.value.length > 0 || pendingPrompts.value.length > 0,
  ],
  () => {
    recomputeSessionSyncIndicator();
  },
  { immediate: true }
);

const isWorkspaceHydrating = computed(
  () =>
    !isClientOffline() &&
    sessions.value.length === 0 &&
    (app.loading || !app.initialSyncDone)
);

watch(
  () => [settings.serverUrl, app.syncState] as const,
  ([, nextSync], [, prevSync]) => {
    if (!isWorkViewActive.value) return;
    const entityId = activeSession.value?.entityId;
    if (
      workMode.value === 'chat' &&
      entityId &&
      !isClientOffline() &&
      (nextSync === 'live_sse' || nextSync === 'syncing') &&
      (prevSync === 'offline' || prevSync === 'reconnecting' || prevSync === 'ambiguous_retry')
    ) {
      void fetchLiveTranscript(entityId, !transcriptCache[entityId], false, 'reconnect');
    }
  }
);

watch(
  () => app.outbox.length,
  (nextLen, prevLen) => {
    if (!isWorkViewActive.value) return;
    const entityId = activeSession.value?.entityId;
    if (
      typeof prevLen === 'number' &&
      nextLen < prevLen &&
      workMode.value === 'chat' &&
      entityId &&
      !isClientOffline()
    ) {
      void fetchLiveTranscript(entityId, false);
    }
  }
);

// Save previous session scroll BEFORE Vue patches the DOM on session or mode switches
watch(
  selectedKey,
  (nextKey, prevKey) => {
    if (prevKey && prevKey !== nextKey) {
      // The DOM is about to change under the deferred measurement, so run it now — against the
    // session it was taken on, not the one being switched to.
    streamScrollWork.flush();
    saveCurrentSessionScroll(prevKey);
    }
    if (nextKey && nextKey !== prevKey && workMode.value === 'chat') {
      requestSessionScrollRestore(nextKey);
    }
  },
  { flush: 'pre' }
);

watch(
  workMode,
  (nextMode, prevMode) => {
    if (prevMode === 'chat' && nextMode !== 'chat') {
      saveCurrentSessionScroll(selectedKey.value);
    } else if (nextMode === 'chat' && prevMode !== 'chat' && selectedKey.value) {
      requestSessionScrollRestore(selectedKey.value);
    }
  },
  { flush: 'pre' }
);

// Restore scroll whenever streamEl freshly mounts (initial mount, mobile route return,
// or returning from a VM terminal / browser preview tab).
watch(
  streamEl,
  (el, prevEl) => {
    if (!el || prevEl) return;
    if (!selectedKey.value || workMode.value !== 'chat') return;
    if (pendingScrollRestoreKey === selectedKey.value) {
      void applyPendingSessionScrollRestore();
    } else {
      requestSessionScrollRestore(selectedKey.value);
    }
  },
  { flush: 'post' }
);

watch(
  [
    workMode,
    selectedKey,
    () => feedItems.value.length,
    isSessionTranscriptLoading,
    () => activeSession.value?.status,
  ],
  ([mode, key, nextFeedLen], prev) => {
    const prevKey = prev?.[1];
    const prevFeedLen = typeof prev?.[2] === 'number' ? prev[2] : nextFeedLen;
    if (mode !== 'chat') return;
    if (key && pendingScrollRestoreKey === key) {
      void applyPendingSessionScrollRestore();
      return;
    }
    if (key && key !== prevKey) {
      requestSessionScrollRestore(key);
      return;
    }
    if (nextFeedLen > prevFeedLen && !isUserNearBottom.value) {
      unseenMessagesCount.value += nextFeedLen - prevFeedLen;
      return;
    }
    scrollChatToBottom(false);
  },
  { flush: 'post', immediate: true }
);

/**
 * Maintain the unread divider and the per-session read marker.
 *
 * Reading is only credited when the reader could actually have seen the messages — active
 * session, chat open, window visible, scrolled to the bottom. A marker that advances while the
 * app sits behind another window stops being trustworthy, and an untrustworthy one is worse than
 * none at all.
 */
watch(
  [
    () => selectedKey.value,
    () => feedItems.value,
    () => isUserNearBottom.value,
    () => isWorkViewActive.value,
    () => workMode.value,
  ],
  ([key], [prevKey]) => {
    if (key !== prevKey) {
      // A new visit gets a new line, computed from where the last one left off.
      unreadBoundaryId.value = null;
    }
    if (!key) return;

    unreadBoundaryId.value = resolveUnreadBoundary({
      items: feedItems.value.map((i) => ({
        id: i.id,
        createdAt: i.created_at,
        role: i.role,
      })),
      lastReadAt: settings.lastReadBySession[key],
      pinnedId: unreadBoundaryId.value,
    });

    if (
      shouldMarkRead({
        isActiveSession: Boolean(activeSession.value),
        isChatVisible: workMode.value === 'chat' && isWorkViewActive.value,
        documentVisible: typeof document === 'undefined' || !document.hidden,
        nearBottom: isUserNearBottom.value,
      })
    ) {
      const newest = newestFeedTimestamp(
        feedItems.value.map((i) => ({ id: i.id, createdAt: i.created_at, role: i.role }))
      );
      if (newest) settings.markSessionRead(key, newest);
    }
  },
  { flush: 'post', immediate: true }
);

// Detect working -> idle transition on active session to keep fast-syncing until the final reply lands
const showFinalizingSkeleton = computed(() => {
  if (!isFinalizingResponse.value) return false;
  const last = feedItems.value[feedItems.value.length - 1];
  if (last && last.role === 'assistant' && Boolean(last.text?.trim())) {
    return false;
  }
  return true;
});

watch(
  [() => activeSession.value?.entityId, () => activeSession.value?.status],
  ([entityId, nextStatus], prev) => {
    const prevId = prev?.[0];
    const prevStatus = prev?.[1];
    if (
      isWorkViewActive.value &&
      entityId &&
      entityId === prevId &&
      prevStatus === 'working' &&
      nextStatus === 'idle' &&
      workMode.value === 'chat' &&
      !isClientOffline()
    ) {
      if (suppressNextFinalizingByAgent.delete(entityId)) {
        return;
      }
      const cached = transcriptCache[entityId];
      const lastMsg = cached?.messages[cached.messages.length - 1];
      const stableCount = transcriptStablePolls.get(entityId) ?? 0;
      if (
        cached &&
        (locallySettledIdleFp[entityId] === cached.fingerprint ||
          (stableCount >= 2 && lastMsg?.role === 'assistant' && Boolean(lastMsg.text?.trim())))
      ) {
        return;
      }
      const now = Date.now();
      if (now - (lastFinalizingAtByAgent.get(entityId) ?? 0) < 3500) {
        return;
      }
      lastFinalizingAtByAgent.set(entityId, now);
      isFinalizingResponse.value = true;
      if (finalizingResetTimer) clearTimeout(finalizingResetTimer);
      finalizingResetTimer = setTimeout(() => {
        isFinalizingResponse.value = false;
        finalizingResetTimer = null;
      }, 4500);
      void fetchLiveTranscript(entityId, false);
    }
  }
);

// React to SSE events for live transcript refresh, interactive prompts, and /goal updates
let lastProcessedEventSeq = 0;
let lastWatchedActiveEntityId: string | undefined;
let lastWatchedActiveStatus: string | undefined;
const TRANSCRIPT_RELEVANT_EVENT_TYPES = new Set([
  'agent.transcript_updated',
  'agent.output',
  'agent.prompted',
  'agent.status_changed',
  'agent.interactive_prompt',
  'agent.approval_responded',
  'agent.interactive_prompt_cleared',
]);

let lastStreamTranscriptFetchAt = 0;
let streamTranscriptThrottleTimer: ReturnType<typeof setTimeout> | null = null;

function scheduleThrottledTranscriptRefresh(entityId: string) {
  if (!isWorkViewActive.value || workMode.value !== 'chat' || isClientOffline()) return;
  const elapsed = Date.now() - lastStreamTranscriptFetchAt;
  if (elapsed >= 350) {
    lastStreamTranscriptFetchAt = Date.now();
    void fetchLiveTranscript(entityId, false);
    return;
  }
  if (streamTranscriptThrottleTimer !== null) return;
  streamTranscriptThrottleTimer = setTimeout(() => {
    streamTranscriptThrottleTimer = null;
    if (
      isWorkViewActive.value &&
      workMode.value === 'chat' &&
      activeSession.value?.entityId === entityId &&
      !isClientOffline()
    ) {
      lastStreamTranscriptFetchAt = Date.now();
      void fetchLiveTranscript(entityId, false);
    }
  }, Math.max(50, 350 - elapsed));
}

// Live ephemeral `agent.transcript_updated` pings bump `app.transcriptVersions[entityId]`
// without writing to SQLite or mutating `app.eventLog`; watch only the active session's counter.
watch(
  () => {
    const eid = activeSession.value?.entityId;
    return eid ? (app.transcriptVersions[eid] ?? 0) : 0;
  },
  (ver, prev) => {
    const entityId = activeSession.value?.entityId;
    if (!entityId || !ver || ver === prev) return;
    scheduleThrottledTranscriptRefresh(entityId);
  }
);

watch(
  [
    () => app.eventLog.length,
    () => app.eventLog[0]?.seq ?? 0,
    () => activeSession.value?.status,
  ],
  ([, , nextStatus]) => {
    const entityId = activeSession.value?.entityId;
    let hasRelevantEventForActive = false;
    const statusChangedForActive =
      Boolean(entityId) &&
      entityId === lastWatchedActiveEntityId &&
      nextStatus !== lastWatchedActiveStatus;
    lastWatchedActiveEntityId = entityId;
    lastWatchedActiveStatus = nextStatus;

    if (entityId && app.eventLog.length > 0) {
      // Scan recent newest-first events in chronological order so multi-event bursts
      // (e.g. `agent.interactive_prompt` followed immediately by `agent.status_changed`) never drop the prompt!
      const recentBatch = app.eventLog
        .slice(0, 12)
        .filter((ev) => ev.seq > lastProcessedEventSeq)
        .reverse();
      for (const latest of recentBatch) {
        if (latest.seq > lastProcessedEventSeq) {
          lastProcessedEventSeq = latest.seq;
        }
        if (latest.entity_id !== entityId) {
          continue;
        }
        if (TRANSCRIPT_RELEVANT_EVENT_TYPES.has(latest.event_type)) {
          hasRelevantEventForActive = true;
        }
        if (!latest.payload || typeof latest.payload !== 'object') {
          continue;
        }
        const p = latest.payload as Record<string, unknown>;
        if (latest.event_type === 'agent.goal_updated' && 'goal' in p) {
          activeGoalByAgent[entityId] = (p.goal as AgentGoalState | null) ?? null;
        } else if (latest.event_type === 'agent.interactive_prompt') {
          updateLiveInteractivePrompt(entityId, {
            kind: String(p.kind ?? 'permission'),
            prompt_text: String(p.prompt_text ?? p.prompt ?? p.message ?? 'Agent is waiting for approval'),
            options: Array.isArray(p.options) ? p.options.map(String) : undefined,
            tool_name: typeof p.tool_name === 'string' ? p.tool_name : null,
          });
          dismissedInteractivePromptKey.value = null;
          const liveAg = app.agents.find((a) => a.entity_id === entityId);
          if (liveAg && liveAg.status !== 'needs_input') liveAg.status = 'needs_input';
          const liveCt = app.clawtreeSessions.find((c) => c.entity_id === entityId);
          if (liveCt && liveCt.status !== 'needs_input') liveCt.status = 'needs_input';
        } else if (
          (latest.event_type === 'agent.prompted' && p.queued !== true) ||
          latest.event_type === 'agent.approval_responded' ||
          latest.event_type === 'agent.interactive_prompt_cleared'
        ) {
          updateLiveInteractivePrompt(entityId, null, { immediateClear: true });
        }
      }
    }
    if (
      (hasRelevantEventForActive || statusChangedForActive) &&
      isWorkViewActive.value &&
      workMode.value === 'chat' &&
      entityId &&
      !isClientOffline()
    ) {
      void fetchLiveTranscript(entityId, false);
    }
  }
);

interface BrowserSpeechRecognition {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((ev: {
    resultIndex: number;
    results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }>;
  }) => void) | null;
  onerror: ((ev: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
}

let activeRecognition: BrowserSpeechRecognition | null = null;
let activeRecorder: MediaRecorder | null = null;
let activeStream: MediaStream | null = null;
let mediaChunks: BlobPart[] = [];
let sessionFinalTranscript = '';
let stopGraceTimer: ReturnType<typeof setTimeout> | null = null;
let keepAliveWhileHeld = false;

function clearStopGraceTimer() {
  if (stopGraceTimer) {
    clearTimeout(stopGraceTimer);
    stopGraceTimer = null;
  }
}

async function commitVoiceTranscript(text: string) {
  const cleaned = text.trim();
  if (!cleaned) return;

  if (workMode.value === 'tmux' && activeSession.value?.entityId) {
    try {
      await workAuthorizedFetch(
        `/api/v1/agents/${encodeURIComponent(activeSession.value.entityId)}/tmux/send`,
        {
          method: 'POST',
          body: JSON.stringify({ keys: cleaned, enter: settings.voiceAutoSend }),
        },
        true
      );
    } catch {
      app.addToast('warning', 'Voice → Terminal', 'Could not deliver voice input to terminal.');
    }
    return;
  }

  promptText.value = promptText.value ? `${promptText.value.trimEnd()} ${cleaned}` : cleaned;
  if (settings.voiceAutoSend && activeSession.value) {
    await sendPrompt();
  }
}

const isVoiceExtensionEnabled = computed<boolean>(() => {
  const ext = app.extensions.find((e) => e.id === 'core.stt');
  if (ext) return ext.enabled;
  return settings.voiceEnabled;
});

const isBrowserExtensionEnabled = computed<boolean>(() => {
  const ext = app.extensions.find((e) => e.id === 'core.browser');
  if (ext) return ext.enabled;
  return true;
});

async function disableVoiceExtension() {
  showVoicePopover.value = false;
  capturingHotkey.value = false;
  stopVoice(true);
  settings.voiceEnabled = false;
  const ext = app.extensions.find((e) => e.id === 'core.stt');
  if (ext && ext.enabled) {
    try {
      await app.updateExtension('core.stt', { enabled: false });
    } catch {
      // local fallback still hides mic controls immediately
    }
  }
  app.addToast('info', 'Voice & Speech disabled', 'Re-enable anytime in Settings → Extensions & Tools.');
}

watch(isVoiceExtensionEnabled, (enabled) => {
  if (!enabled) {
    showVoicePopover.value = false;
    capturingHotkey.value = false;
    if (recordingVoice.value || hotkeyHeld.value) {
      stopVoice(true);
    }
  }
});

let webSpeechUnavailable = false;
let startingMediaVoice = false;

watch(
  () => [settings.voiceHotkey, settings.voiceMode],
  () => {
    hotkeyHeld.value = false;
  }
);

async function startMediaFallback(): Promise<boolean> {
  if (!navigator.mediaDevices?.getUserMedia || typeof MediaRecorder === 'undefined') {
    hotkeyHeld.value = false;
    recordingVoice.value = false;
    voiceProcessing.value = false;
    app.addToast(
      'warning',
      'Voice Input',
      'No browser speech recognition or microphone access available.'
    );
    return false;
  }
  startingMediaVoice = true;
  recordingVoice.value = true;
  voiceProcessing.value = false;
  voiceInterim.value = '';
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    startingMediaVoice = false;
    if (settings.voiceMode === 'hold' && !keepAliveWhileHeld) {
      stream.getTracks().forEach((t) => t.stop());
      recordingVoice.value = false;
      voiceProcessing.value = false;
      hotkeyHeld.value = false;
      return false;
    }
    activeStream = stream;
    mediaChunks = [];
    const recorder = new MediaRecorder(stream);
    activeRecorder = recorder;
    voiceEngine.value = 'media';
    recordingVoice.value = true;
    voiceProcessing.value = false;
    voiceInterim.value = '';

    recorder.ondataavailable = (ev) => {
      if (ev.data && ev.data.size > 0) mediaChunks.push(ev.data);
    };
    recorder.onstop = async () => {
      const mimeType = recorder.mimeType || 'audio/webm';
      const blob = new Blob(mediaChunks, { type: mimeType });
      mediaChunks = [];
      activeStream?.getTracks().forEach((t) => t.stop());
      activeStream = null;
      activeRecorder = null;
      voiceEngine.value = null;
      recordingVoice.value = false;
      hotkeyHeld.value = false;

      if (blob.size < 200) {
        voiceProcessing.value = false;
        return;
      }
      voiceProcessing.value = true;
      try {
        const buf = await blob.arrayBuffer();
        const bytes = new Uint8Array(buf);
        let bin = '';
        for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
        const audio_base64 = btoa(bin);
        const res = (await app.invokeToolQueued('stt.transcribe', {
          audio_base64,
          mime_type: mimeType,
          language: 'en',
          agent_id: activeSession.value?.entityId ?? null,
        })) as { result?: { text?: string; transcript?: string }; text?: string } | null;
        const transcript =
          res?.result?.text || res?.result?.transcript || res?.text || '';
        if (transcript.trim()) {
          await commitVoiceTranscript(transcript);
        } else {
          app.addToast('info', 'Voice Captured', 'Sent audio clip to stt.transcribe.');
        }
      } catch (err) {
        app.addToast(
          'warning',
          'Transcription Failed',
          err instanceof Error ? err.message : String(err)
        );
      } finally {
        voiceProcessing.value = false;
      }
    };

    recorder.start();
    return true;
  } catch (err) {
    startingMediaVoice = false;
    recordingVoice.value = false;
    voiceProcessing.value = false;
    hotkeyHeld.value = false;
    app.addToast(
      'warning',
      'Microphone Blocked',
      err instanceof Error ? err.message : 'Allow microphone access to use voice input.'
    );
    return false;
  }
}

function startVoice() {
  if (isAndroidMobile.value || !isVoiceExtensionEnabled.value) return;
  if (!activeSession.value) return;
  // If user re-presses during the post-release grace window, keep the active capture alive!
  if (stopGraceTimer) {
    clearStopGraceTimer();
    recordingVoice.value = true;
    voiceProcessing.value = false;
    keepAliveWhileHeld = settings.voiceMode === 'hold';
    return;
  }
  if (recordingVoice.value || voiceProcessing.value || startingMediaVoice) return;

  keepAliveWhileHeld = settings.voiceMode === 'hold';

  const SpeechRecognitionCtor = !webSpeechUnavailable
    ? (window as unknown as Record<string, unknown>).SpeechRecognition ||
      (window as unknown as Record<string, unknown>).webkitSpeechRecognition
    : null;

  if (typeof SpeechRecognitionCtor === 'function') {
    try {
      const rec = new (SpeechRecognitionCtor as new () => BrowserSpeechRecognition)();
      rec.lang = 'en-US';
      rec.continuous = true;
      rec.interimResults = true;
      sessionFinalTranscript = '';
      voiceInterim.value = '';
      voiceEngine.value = 'speech';
      recordingVoice.value = true;
      voiceProcessing.value = false;
      activeRecognition = rec;

      let committedBeforeRestart = '';

      rec.onresult = (ev) => {
        let finals = '';
        let interim = '';
        for (let i = 0; i < ev.results.length; i++) {
          const res = ev.results[i];
          const text = res?.[0]?.transcript ?? '';
          if (res.isFinal) {
            finals = finals ? `${finals} ${text.trim()}` : text.trim();
          } else {
            interim += text;
          }
        }
        sessionFinalTranscript = [committedBeforeRestart, finals].filter(Boolean).join(' ').trim();
        voiceInterim.value = interim.trim();
      };

      rec.onerror = (ev) => {
        const err = ev?.error ?? '';
        // Ignore benign no-speech while user is still holding the key
        if (err === 'no-speech' && keepAliveWhileHeld && recordingVoice.value) {
          return;
        }
        clearStopGraceTimer();
        const shouldFallback =
          err === 'service-not-allowed' ||
          err === 'network' ||
          err === 'language-not-supported' ||
          err === 'bad-grammar';
        activeRecognition = null;
        recordingVoice.value = false;
        voiceProcessing.value = false;
        voiceEngine.value = null;
        voiceInterim.value = '';
        if (shouldFallback) {
          webSpeechUnavailable = true;
          void startMediaFallback();
        } else {
          keepAliveWhileHeld = false;
          hotkeyHeld.value = false;
          if (err === 'not-allowed') {
            app.addToast('warning', 'Microphone Blocked', 'Allow microphone permission to talk.');
          } else if (err && err !== 'aborted' && err !== 'no-speech') {
            app.addToast('warning', 'Voice Capture Error', `Speech engine returned: ${err}`);
          }
        }
      };

      rec.onend = () => {
        // Some WebView/Chrome engines auto-stop continuous recognition after a pause;
        // if the user is STILL holding the hotkey, keep capturing seamlessly!
        if (keepAliveWhileHeld && recordingVoice.value && activeRecognition === rec) {
          committedBeforeRestart = [sessionFinalTranscript, voiceInterim.value]
            .filter(Boolean)
            .join(' ')
            .trim();
          voiceInterim.value = '';
          try {
            rec.start();
            return;
          } catch {
            // fall through and finalize
          }
        }

        clearStopGraceTimer();
        const combined = [sessionFinalTranscript, voiceInterim.value]
          .filter(Boolean)
          .join(' ')
          .trim();
        sessionFinalTranscript = '';
        voiceInterim.value = '';
        activeRecognition = null;
        voiceEngine.value = null;
        recordingVoice.value = false;
        voiceProcessing.value = false;
        hotkeyHeld.value = false;
        if (combined) {
          void commitVoiceTranscript(combined);
        }
      };

      rec.start();
      return;
    } catch {
      webSpeechUnavailable = true;
      recordingVoice.value = false;
      voiceProcessing.value = false;
      activeRecognition = null;
    }
  }

  void startMediaFallback();
}

function finalizeVoiceCaptureNow() {
  clearStopGraceTimer();
  if (activeRecognition) {
    try {
      activeRecognition.stop();
    } catch {
      recordingVoice.value = false;
      voiceProcessing.value = false;
      activeRecognition = null;
    }
    return;
  }
  if (activeRecorder && activeRecorder.state !== 'inactive') {
    activeRecorder.stop();
    return;
  }
  recordingVoice.value = false;
  voiceProcessing.value = false;
  voiceInterim.value = '';
  voiceEngine.value = null;
}

function stopVoice(immediate = false) {
  hotkeyHeld.value = false;
  keepAliveWhileHeld = false;
  if (!recordingVoice.value && !activeRecognition && !activeRecorder) {
    voiceProcessing.value = false;
    return;
  }

  // Transition immediately to "Processing voice..." and keep capturing trailing audio for
  // 750ms (hold mode) / 350ms (toggle mode) so the last syllable is never cut off!
  recordingVoice.value = false;
  voiceProcessing.value = true;

  if (immediate) {
    finalizeVoiceCaptureNow();
    return;
  }

  clearStopGraceTimer();
  const graceMs = settings.voiceMode === 'hold' ? 750 : 350;
  stopGraceTimer = setTimeout(() => {
    finalizeVoiceCaptureNow();
  }, graceMs);
}

function toggleVoice() {
  if (recordingVoice.value) {
    stopVoice();
  } else {
    startVoice();
  }
}

function onMicPointerDown(e: PointerEvent) {
  if (e.button !== 0) return;
  if (settings.voiceMode === 'hold') {
    e.preventDefault();
    startVoice();
  }
}

function onMicPointerUp() {
  if (settings.voiceMode === 'hold' && recordingVoice.value) {
    stopVoice();
  }
}

function onMicClick() {
  if (settings.voiceMode === 'toggle') {
    toggleVoice();
  }
}

const composerCtrlCue = computed(() =>
  resolveComposerCtrlCue({
    ctrlHeld: ctrlHeld.value && !anyOverlayOpen() && workMode.value === 'chat',
    isSessionBusy: isSessionActivelyWorking.value,
    composerHasContent: Boolean(promptText.value.trim()) || pastedImages.value.length > 0,
    isRecalling: isRecalling.value,
    queued: activeQueuedPrompts.value.map((q) => ({
      id: q.id,
      createdAt: q.created_at,
      waitingForInfra: q.waiting_for_infra,
    })),
  })
);

function handleComposerSubmit() {
  returnFocusToComposer();
  if (isRecalling.value) {
    void queueEdit.save();
    return;
  }
  const cue = composerCtrlCue.value;
  if (cue.forceShowSubmitForQueued && cue.target.kind === 'queued') {
    const targetId = cue.target.id;
    const item = activeQueuedPrompts.value.find((q) => q.id === targetId);
    if (item) {
      void quickSendQueuedPrompt(item);
      return;
    }
  }
  if (cue.armed && cue.target.kind === 'composer') {
    void sendPrompt(true);
    return;
  }
  void sendPrompt(false);
}

function clearHoveredSession(key: string) {
  if (hoveredSessionKey.value === key) {
    hoveredSessionKey.value = null;
  }
}

function onKeyDown(e: KeyboardEvent) {
  if (!isWorkViewActive.value) return;
  if (e.ctrlKey || e.metaKey || e.key === 'Control' || e.key === 'Meta') {
    ctrlHeld.value = true;
  }
  if (capturingHotkey.value) {
    e.preventDefault();
    e.stopPropagation();
    if (e.key === 'Escape') {
      capturingHotkey.value = false;
      return;
    }
    const combo = eventToHotkeyString(e);
    if (combo) {
      settings.voiceHotkey = combo;
      capturingHotkey.value = false;
    }
    return;
  }

  if (e.key === 'Escape' && showHotkeyHelp.value) {
    e.preventDefault();
    showHotkeyHelp.value = false;
    return;
  }

  if (e.key === 'Escape' && (sessionCtxMenu.value || vmTermCtxMenu.value || vmFolderCtxMenu.value)) {
    e.preventDefault();
    closeSessionContextMenu();
    closeVmTermContextMenu();
    closeVmFolderContextMenu();
    return;
  }

  // Pressing Esc in Chat mode while the agent is actively working interrupts the turn!
  if (e.key === 'Escape' && lightboxImageUrl.value) {
    e.preventDefault();
    lightboxImageUrl.value = null;
    return;
  }

  if (e.key === 'Escape' && showRenameModal.value) {
    e.preventDefault();
    showRenameModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showNotesDrawer.value) {
    e.preventDefault();
    showNotesDrawer.value = false;
    return;
  }
  if (e.key === 'Escape' && showSpawnModal.value) {
    e.preventDefault();
    showSpawnModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showHookGitModal.value) {
    e.preventDefault();
    showHookGitModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showProjectModal.value) {
    e.preventDefault();
    showProjectModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showResourceModal.value) {
    e.preventDefault();
    showResourceModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showModelModal.value) {
    e.preventDefault();
    showModelModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showSecurityModal.value) {
    e.preventDefault();
    showSecurityModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showHotkeyHelp.value) {
    e.preventDefault();
    showHotkeyHelp.value = false;
    return;
  }
  if (e.key === 'Escape' && showVoicePopover.value) {
    e.preventDefault();
    showVoicePopover.value = false;
    return;
  }

  if (
    e.key === 'Escape' &&
    workMode.value === 'chat' &&
    activeSession.value?.status === 'working' &&
    activeSession.value?.entityId &&
    !anyOverlayOpen() &&
    !isRecalling.value
  ) {
    e.preventDefault();
    void interruptActiveSession(activeSession.value.entityId);
    return;
  }

  if ((e.ctrlKey || e.metaKey) && e.key === '\\') {
    e.preventDefault();
    railOpen.value = !railOpen.value;
    return;
  }

  if (
    shouldTriggerHoverRenameKey(e, {
      hasHoveredTarget: Boolean(hoveredSessionKey.value),
      overlayOpen: anyOverlayOpen(),
      alreadyRenaming: showRenameModal.value,
    })
  ) {
    const hovered = sessions.value.find((s) => s.key === hoveredSessionKey.value);
    if (hovered && (hovered.entityId || hovered.pending)) {
      e.preventDefault();
      e.stopPropagation();
      openRenameModal(hovered);
      return;
    }
  }

  // --- Session hotkeys (Alt-chords only; bare single-letter keys never spawn sessions) ---
  const targetIsTyping =
    isTypingTarget(e.target) ||
    (typeof document !== 'undefined' && isTypingTarget(document.activeElement));
  const overlayOpen = anyOverlayOpen();
  const hasActive = Boolean(
    activeSession.value && (activeSession.value.entityId || activeSession.value.pending)
  );
  const chordAction = resolveWorkHotkeyAction(e, {
    isTypingTarget: targetIsTyping,
    overlayOpen,
    hasActiveSession: hasActive,
  });
  if (chordAction) {
    e.preventDefault();
    switch (chordAction.type) {
      case 'step_session':
        stepSession(chordAction.delta);
        return;
      case 'quick_spawn':
        void quickSpawn(chordAction.runtime, chordAction.spicy);
        return;
      case 'open_spawn_modal':
        openSpawnModal();
        return;
      case 'rename_active':
        if (activeSession.value) openRenameModal(activeSession.value);
        return;
      case 'toggle_help':
        showHotkeyHelp.value = !showHotkeyHelp.value;
        return;
    }
  }

  // If focus dropped out of the chat prompt (e.g. after Alt-Tabbing back in WebView2 or clicking
  // non-interactive chat space), typing any printable character automatically focuses the prompt
  // so the keystroke lands in your message instead of getting lost.
  if (
    composerEl.value &&
    shouldAutoFocusComposerOnKey(e, {
      workMode: workMode.value,
      hasActiveSession: Boolean(activeSession.value),
      isMobile: isAndroidMobile.value,
      overlayOpen,
      hasAuxiliaryPaneOpen: Boolean(activeVmTerminal.value || activeBrowserTab.value),
      isTypingTarget: targetIsTyping,
      isInteractiveControlTarget:
        isInteractiveControlTarget(e.target) ||
        (typeof document !== 'undefined' && isInteractiveControlTarget(document.activeElement)),
      hasDomSelection: hasActiveDomSelection(),
    })
  ) {
    composerEl.value.focus({ preventScroll: true });
    return;
  }

  if (targetIsTyping || e.ctrlKey || e.metaKey || e.altKey) return;
  if (overlayOpen) return;

  if (isVoiceExtensionEnabled.value && activeSession.value && matchesHotkeyDown(e, settings.voiceHotkey)) {
    e.preventDefault();
    e.stopPropagation();
    e.stopImmediatePropagation();
    if (e.repeat) return;

    if (settings.voiceMode === 'hold') {
      // Self-heal if a prior keyup was swallowed by the OS/window menu
      if (!hotkeyHeld.value || (!recordingVoice.value && !voiceProcessing.value && !startingMediaVoice)) {
        hotkeyHeld.value = true;
        startVoice();
      }
    } else {
      toggleVoice();
    }
  }
}

const showHotkeyHelp = ref(false);

/** Bare keys must never steal a character from a field the user is typing into. */
function isTypingTarget(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el || typeof el.closest !== 'function') return false;
  if (el.isContentEditable) return true;
  return Boolean(el.closest('input, textarea, select, [contenteditable="true"]'));
}

function isInteractiveControlTarget(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el || typeof el.closest !== 'function') return false;
  return Boolean(
    el.closest('button, a, [role="button"], [role="menuitem"], [role="tab"], [role="option"], summary, .xterm')
  );
}

/** Any modal/drawer owns the keyboard while it is up. */
function anyOverlayOpen(): boolean {
  return Boolean(
    app.commandPaletteOpen ||
      showSpawnModal.value ||
      showProjectModal.value ||
      showResourceModal.value ||
      showHookGitModal.value ||
      showRenameModal.value ||
      showSecurityModal.value ||
      showModelModal.value ||
      showSessionMcpsModal.value ||
      showCapsulesModal.value ||
      showOpenBrowserModal.value ||
      showHotkeyHelp.value ||
      stageMoreOpen.value ||
      showVoicePopover.value ||
      showNotesDrawer.value ||
      lightboxImageUrl.value ||
      inspectingResource.value ||
      sessionCtxMenu.value ||
      vmTermCtxMenu.value ||
      vmFolderCtxMenu.value
  );
}

/** Rows for the shortcut cheat sheet (`Ctrl / ⌘ + /` or `Alt + /`). An empty `keys` marks a section heading. */
const HOTKEY_HELP_ROWS: Array<{ keys: string; label: string }> = [
  { keys: '', label: 'Start a session' },
  { keys: 'Alt + C', label: 'Claude Code' },
  { keys: 'Alt + A', label: 'Gemini AGY' },
  { keys: 'Alt + X', label: 'Codex' },
  { keys: 'Alt + Shift + C / A / X', label: 'Same, but Spicy (unrestricted, one-off)' },
  { keys: 'Alt + N', label: 'New session panel (pick machine, model, security…)' },
  { keys: '', label: 'Move around' },
  { keys: 'Ctrl / ⌘ + K', label: 'Command palette — search everything' },
  { keys: 'Alt + ↑ / ↓  ·  Alt + J / K', label: 'Previous / next session (works while typing)' },
  { keys: 'Ctrl + \\', label: 'Toggle the session rail' },
  { keys: '', label: 'This session' },
  { keys: 'Alt + R', label: 'Rename active session' },
  { keys: 'F2', label: 'Rename hovered session or project' },
  { keys: 'Esc', label: 'Interrupt the current turn' },
  { keys: 'Enter', label: 'Send  ·  Ctrl + Enter sends past a running turn' },
  { keys: '↑ at the top', label: 'Edit a queued message  ·  ↑↓ to browse, Esc to cancel' },
  { keys: 'Ctrl / ⌘ + /', label: 'Show or hide this list' },
];

function onKeyUp(e: KeyboardEvent) {
  if (!isWorkViewActive.value) return;
  ctrlHeld.value = Boolean(e.ctrlKey || e.metaKey);
  if (settings.voiceMode === 'hold' && (hotkeyHeld.value || recordingVoice.value) && matchesHotkeyUp(e, settings.voiceHotkey)) {
    e.preventDefault();
    e.stopPropagation();
    stopVoice();
  }
}

function onWindowBlur() {
  snapshotComposerFocusIfActive();
  ctrlHeld.value = false;
  hoveredSessionKey.value = null;
  if (hotkeyHeld.value || (settings.voiceMode === 'hold' && recordingVoice.value)) {
    stopVoice();
  }
  hotkeyHeld.value = false;
}

function onWindowFocus() {
  restoreComposerFocusIfRemembered();
}

// --- Active Goal State & /goal Support ---
const activeSessionGoal = computed<AgentGoalState | null>(() => {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return null;
  const ag = app.agents.find((a) => a.entity_id === entityId) as
    | ((typeof app.agents)[number] & { active_goal?: AgentGoalState | null })
    | undefined;
  return activeGoalByAgent[entityId] ?? ag?.active_goal ?? null;
});

const isTypingGoalCommand = computed(() => /^\s*\/goal(?:\s|$)/i.test(promptText.value));
const goalActionBusy = ref<'pause' | 'resume' | 'stop' | null>(null);

function apiBaseAndHeaders(json = false): { base: string; headers: Record<string, string> } {
  const base = settings.serverUrl.replace(/\/+$/, '');
  const headers: Record<string, string> = {};
  if (json) headers['Content-Type'] = 'application/json';
  if (settings.authToken && isSafeBearerEndpoint(base)) {
    headers.Authorization = `Bearer ${settings.authToken}`;
  }
  const loopbackToken = app.loopbackTokenForUrl(base);
  if (loopbackToken) {
    headers['X-MetroDeck-Loopback-Token'] = loopbackToken;
  }
  return { base, headers };
}

async function workAuthorizedFetch(
  path: string,
  init: RequestInit = {},
  json = false,
  timeoutMs = 6_000
): Promise<Response> {
  const { base, headers: baseHeaders } = apiBaseAndHeaders(json);
  const url = `${base}${path}`;
  const headers: Record<string, string> = {
    ...baseHeaders,
    ...((init.headers as Record<string, string> | undefined) ?? {}),
  };
  const runOnce = async (reqHeaders: Record<string, string>): Promise<Response> => {
    const controller = new AbortController();
    const outerSignal = init.signal;
    const onOuterAbort = () => controller.abort();
    if (outerSignal) {
      if (outerSignal.aborted) controller.abort();
      else outerSignal.addEventListener('abort', onOuterAbort, { once: true });
    }
    const tid = setTimeout(() => controller.abort(), timeoutMs);
    try {
      return await transportAwareFetch(
        url,
        { ...init, headers: reqHeaders, signal: controller.signal },
        timeoutMs
      );
    } finally {
      clearTimeout(tid);
      if (outerSignal) outerSignal.removeEventListener('abort', onOuterAbort);
    }
  };
  let resp = await runOnce(headers);
  if (resp.status === 401 && isSafeBearerEndpoint(url)) {
    const fresh = await app.refreshOidcAuthToken().catch(() => null);
    if (fresh) {
      resp = await runOnce({ ...headers, Authorization: `Bearer ${fresh}` });
    }
  }
  return resp;
}

async function controlActiveGoal(action: 'pause' | 'resume' | 'stop') {
  const entityId = activeSession.value?.entityId;
  if (!entityId || goalActionBusy.value) return;
  goalActionBusy.value = action;
  try {
    let resp: Response | null = null;
    if (!isClientOffline() && !app.hasNoDaemonBackend) {
      resp = await workAuthorizedFetch(
        `/api/v1/agents/${encodeURIComponent(entityId)}/goal`,
        {
          method: action === 'stop' ? 'DELETE' : 'POST',
          body: action === 'stop' ? undefined : JSON.stringify({ action }),
        },
        action !== 'stop'
      ).catch(() => null);
    }
    if (resp && resp.ok) {
      const payload = await resp.json().catch(() => null);
      if (action === 'stop') {
        activeGoalByAgent[entityId] = null;
      } else if (payload && typeof payload === 'object' && 'goal' in payload) {
        activeGoalByAgent[entityId] = (payload as { goal?: AgentGoalState | null }).goal ?? null;
      } else if (activeSessionGoal.value) {
        activeGoalByAgent[entityId] = {
          ...activeSessionGoal.value,
          status: action === 'pause' ? 'paused' : 'active',
        };
      }
    } else {
      // Fallback via prompt command interception (supported by daemon engine)
      const cmd = action === 'stop' ? '/goal stop' : action === 'pause' ? '/goal pause' : '/goal resume';
      await app.promptAgent(entityId, { prompt: cmd, source: 'workspace' });
      if (action === 'stop') {
        activeGoalByAgent[entityId] = null;
      } else if (activeSessionGoal.value) {
        activeGoalByAgent[entityId] = {
          ...activeSessionGoal.value,
          status: action === 'pause' ? 'paused' : 'active',
        };
      }
    }
    void app.refreshAll(true);
    void fetchLiveTranscript(entityId, false);
  } catch (err) {
    app.addToast('danger', `Goal ${action} failed`, err instanceof Error ? err.message : String(err));
  } finally {
    goalActionBusy.value = null;
  }
}

// --- Adaptive SSE-Aware Polling + Resume Refresh ---
// When live SSE is connected, push events (`agent.transcript_updated`, `agent.status_changed`,
// `agent.queue_updated`, `agent.interactive_prompt`) drive real-time updates, so fallback
// HTTP polling stays gentle to let mobile cellular/Wi-Fi radios drop to low-power sleep.
let lastBgPollAt = 0;

function desiredPollIntervalMs(): number {
  const st = activeSession.value?.status;
  const hasActiveGoal = activeSessionGoal.value?.status === 'active';
  const liveSse = app.syncState === 'live_sse' && app.syncTransportMode === 'sse';
  const mobile = isAndroidMobile.value;
  if (
    st === 'working' ||
    st === 'waiting_on_subagents' ||
    hasActiveGoal ||
    isFinalizingResponse.value
  ) {
    if (liveSse) return mobile ? 6000 : 5000;
    return 2000;
  }
  if (st === 'needs_input') {
    return liveSse ? 6000 : 3500;
  }
  if (liveSse) return mobile ? 25000 : 15000;
  return 8000;
}

function clearTranscriptPoll() {
  if (transcriptTimer) {
    clearTimeout(transcriptTimer);
    transcriptTimer = null;
  }
}

function scheduleTranscriptPoll() {
  clearTranscriptPoll();
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
  if (!isWorkViewActive.value) return;
  if (isClientOffline()) return;
  const delay = desiredPollIntervalMs();
  transcriptTimer = setTimeout(async () => {
    transcriptTimer = null;
    if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
    if (!isWorkViewActive.value) return;
    if (isClientOffline()) return;
    const entityId = activeSession.value?.entityId;
    if (
      workMode.value === 'chat' &&
      entityId &&
      !shouldSkipFreshTranscriptSync(entityId, 'background', false)
    ) {
      await fetchLiveTranscript(entityId, false, false, 'background');
    }
    const now = Date.now();
    // During an active chat turn with the panel closed, `bgDuringTurnTimer` already polls with
    // adaptive backoff & in-flight dedup — avoid firing a second parallel `/background` poll here.
    const handledByTurnBgTimer =
      workMode.value === 'chat' && isSessionActivelyWorking.value && !showBgPanel.value;
    const bgDue = showBgPanel.value || now - lastBgPollAt >= 8000;
    if (
      entityId &&
      !handledByTurnBgTimer &&
      bgDue &&
      (showBgPanel.value ||
        activeSession.value?.status === 'working' ||
        activeSession.value?.status === 'waiting_on_subagents' ||
        (bgActivityByAgent[entityId]?.active_count ?? 0) > 0)
    ) {
      lastBgPollAt = now;
      void fetchBackgroundActivity(entityId);
    }
    scheduleTranscriptPoll();
  }, delay);
}

watch(
  [
    () => activeSession.value?.entityId,
    () => activeSession.value?.status,
    () => activeSessionGoal.value?.status,
    workMode,
    () => settings.simulatedOffline,
    isFinalizingResponse,
    () => app.syncState,
    () => app.syncTransportMode,
  ],
  () => {
    scheduleTranscriptPoll();
  }
);

function handleWorkResumeSync() {
  if (!isWorkViewActive.value) return;
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
  if (isClientOffline()) return;
  const awayMs = lastWorkAwayAt > 0 ? Math.max(0, Date.now() - lastWorkAwayAt) : 0;
  lastWorkAwayAt = 0;
  // App.vue & syncEngine already trigger the coalesced workspace refresh on resume;
  // only refresh the active session's live queue, transcript, and background activity here.
  const entityId = activeSession.value?.entityId;
  if (entityId) {
    void app.loadAgentQueue(entityId);
    if (!shouldSkipFreshTranscriptSync(entityId, 'resume', false, awayMs)) {
      const reason: SessionSyncReason =
        awayMs >= RESUME_IMPORTANT_AWAY_MS ? 'resume' : 'background';
      void fetchLiveTranscript(entityId, false, false, reason);
    }
    void fetchBackgroundActivity(entityId);
  }
  scheduleTranscriptPoll();
}

function onWorkVisibilityChange() {
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
    snapshotComposerFocusIfActive();
    lastWorkAwayAt = Date.now();
    flushCurrentDraft();
    clearTranscriptPoll();
    return;
  }
  handleWorkResumeSync();
  restoreComposerFocusIfRemembered();
}

function onWindowOnline() {
  handleWorkResumeSync();
}

function onWindowBeforeUnload() {
  flushCurrentDraft();
}

function onSignOutClearCaches() {
  for (const k of Object.keys(transcriptCache)) delete transcriptCache[k];
  for (const k of Object.keys(localPendingPrompts)) delete localPendingPrompts[k];
  for (const k of Object.keys(sessionPreviews)) delete sessionPreviews[k];
  for (const k of Object.keys(activeGoalByAgent)) delete activeGoalByAgent[k];
  for (const k of Object.keys(liveInteractivePrompts)) delete liveInteractivePrompts[k];
  for (const k of Object.keys(bgActivityByAgent)) delete bgActivityByAgent[k];
  for (const k of Object.keys(loadingOlderByAgent)) delete loadingOlderByAgent[k];
  for (const k of Object.keys(transcriptErrorByAgent)) delete transcriptErrorByAgent[k];
  for (const k of Object.keys(locallySettledIdleFp)) delete locallySettledIdleFp[k];
  for (const k of Object.keys(draftCache)) delete draftCache[k];
  for (const k of Object.keys(activeTranscriptSyncByAgent)) delete activeTranscriptSyncByAgent[k];
  lastFullTranscriptFetchedAtByAgent.clear();
  lastBgSyncHiddenAtByAgent.clear();
  resetSyncIndicatorState();
  transcriptFetchedIds.value = new Set();
  transcriptLoadingIds.value = new Set();
  transcriptStablePolls.clear();
  selectedKey.value = null;
  promptText.value = '';
  notepadContent.value = '';
  notepadSavedContent.value = '';
}

onMounted(() => {
  window.addEventListener('keydown', onKeyDown, true);
  window.addEventListener('keyup', onKeyUp, true);
  window.addEventListener('blur', onWindowBlur);
  window.addEventListener('focus', onWindowFocus);
  window.addEventListener('paste', onWindowPaste);
  window.addEventListener('online', onWindowOnline);
  window.addEventListener('beforeunload', onWindowBeforeUnload);
  window.addEventListener('ae-sign-out-clear-caches', onSignOutClearCaches);
  document.addEventListener('visibilitychange', onWorkVisibilityChange);
  hydrateDraftPreviewsFromStorage();
  // `watch(sessions, ..., { immediate: true })` may already have populated `selectedKey`
  // synchronously during setup (e.g. returning from Settings, where WorkView remounts) before
  // `watch(selectedKey)` was registered. Hydrate the saved draft immediately on mount so it
  // never appears blank or gets overwritten with ''.
  if (selectedKey.value && hydratedDraftKey !== selectedKey.value) {
    void loadDraftIntoComposer(selectedKey.value);
  }
  scheduleTranscriptPoll();
});

let hasCompletedInitialActivation = false;

onActivated(() => {
  isWorkViewActive.value = true;
  if (selectedKey.value && hydratedDraftKey !== selectedKey.value) {
    void loadDraftIntoComposer(selectedKey.value);
  }
  // On initial mount under <KeepAlive>, onActivated runs right after onMounted where immediate
  // watchers ALREADY dispatched refreshWorkspaceTerminals, loadAgentQueue, fetchLiveTranscript,
  // and schedulePrefetchSessionPreviews. Skip duplicate boot fetches on the first activation!
  if (!hasCompletedInitialActivation) {
    hasCompletedInitialActivation = true;
    scheduleTranscriptPoll();
    if (
      selectedKey.value &&
      workMode.value === 'chat' &&
      !activeVmTerminal.value &&
      !activeBrowserTab.value
    ) {
      requestSessionScrollRestore(selectedKey.value);
    }
    return;
  }
  void refreshWorkspaceTerminals();
  const activeIds = sessions.value
    .map((s) => s.entityId)
    .filter((id): id is string => Boolean(id));
  if (activeIds.length > 0) {
    schedulePrefetchSessionPreviews(2000);
  }
  const entityId = activeSession.value?.entityId;
  const awayMs = lastWorkAwayAt > 0 ? Math.max(0, Date.now() - lastWorkAwayAt) : 0;
  lastWorkAwayAt = 0;
  if (entityId) {
    // Silently catch up any messages/activity that arrived while viewing Settings/other tabs,
    // without clearing the kept-alive transcript cache or flashing a loading state.
    void app.loadAgentQueue(entityId);
    if (workMode.value === 'chat') {
      if (!shouldSkipFreshTranscriptSync(entityId, 'resume', false, awayMs)) {
        const reason: SessionSyncReason =
          awayMs >= RESUME_IMPORTANT_AWAY_MS ? 'resume' : 'background';
        void fetchLiveTranscript(entityId, false, false, reason);
      }
    } else if (workMode.value === 'tmux') {
      void ensureSingleTmuxSession(entityId);
    }
    void fetchBackgroundActivity(entityId);
  }
  scheduleTranscriptPoll();
  if (
    selectedKey.value &&
    workMode.value === 'chat' &&
    !activeVmTerminal.value &&
    !activeBrowserTab.value
  ) {
    requestSessionScrollRestore(selectedKey.value);
  }
  restoreComposerFocusIfRemembered();
});

onDeactivated(() => {
  snapshotComposerFocusIfActive();
  lastWorkAwayAt = Date.now();
  ctrlHeld.value = false;
  hoveredSessionKey.value = null;
  flushCurrentDraft();
  saveCurrentSessionScroll(selectedKey.value);
  cancelPendingRestoreRaf();
  cancelBottomSettle();
  if (composerResizeRafId !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(composerResizeRafId);
    composerResizeRafId = null;
  }
  resetSyncIndicatorState();
  if (activeTranscriptFetchAgentId) {
    delete activeTranscriptSyncByAgent[activeTranscriptFetchAgentId];
  }
  isStreamTouching = false;
  isStreamPointerDown = false;
  streamTouchDraggedUp = false;
  isWorkViewActive.value = false;
  if (hotkeyHeld.value || recordingVoice.value) {
    stopVoice(true);
  }
  hotkeyHeld.value = false;
  stopRailResize();
  clearTranscriptPoll();
  activeTranscriptAbort?.abort();
  activeTranscriptAbort = null;
});

onUnmounted(() => {
  flushCurrentDraft();
  saveCurrentSessionScroll(selectedKey.value);
  cancelPendingRestoreRaf();
  cancelBottomSettle();
  if (composerResizeRafId !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(composerResizeRafId);
    composerResizeRafId = null;
  }
  streamResizeObserver?.disconnect();
  streamResizeObserver = null;
  releaseTurnAnchorHold();
  isStreamTouching = false;
  isStreamPointerDown = false;
  streamTouchDraggedUp = false;
  window.removeEventListener('pointerup', clearStreamPointerDown);
  window.removeEventListener('pointercancel', clearStreamPointerDown);
  stopRailResize();
  window.removeEventListener('keydown', onKeyDown, true);
  window.removeEventListener('keyup', onKeyUp, true);
  window.removeEventListener('blur', onWindowBlur);
  window.removeEventListener('focus', onWindowFocus);
  window.removeEventListener('paste', onWindowPaste);
  window.removeEventListener('online', onWindowOnline);
  window.removeEventListener('beforeunload', onWindowBeforeUnload);
  window.removeEventListener('ae-sign-out-clear-caches', onSignOutClearCaches);
  document.removeEventListener('visibilitychange', onWorkVisibilityChange);
  clearTranscriptPoll();
  resetSyncIndicatorState();
  clearSwipeTimers();
  if (finalizingResetTimer) {
    clearTimeout(finalizingResetTimer);
    finalizingResetTimer = null;
  }
  if (draftTimer) {
    clearTimeout(draftTimer);
    draftTimer = null;
  }
  clearHeaderLongPress();
  activeTranscriptAbort?.abort();
  activeTranscriptAbort = null;
  if (recordingVoice.value) stopVoice();
});

// --- Race-Free Per-Session Prompt Drafts (sync in-memory + localStorage + IDB) ---
const draftCache: Record<string, string> = {};
let draftLoadSeq = 0;
let suppressDraftWatch = false;
let hydratedDraftKey: string | null = null;
let draftTimer: ReturnType<typeof setTimeout> | null = null;

const DRAFT_LS_PREFIX = 'ae_draft:';

function lsDraftKey(sessionKey: string): string {
  return `${DRAFT_LS_PREFIX}${sessionKey}`;
}

function lastSessionStorageKey(projectId: string | null | undefined): string {
  return `ae_last_session:${projectId || '_default'}`;
}

function readSavedSessionKey(projectId: string | null | undefined): string | null {
  try {
    return localStorage.getItem(lastSessionStorageKey(projectId));
  } catch {
    return null;
  }
}

function saveLastSessionKey(projectId: string | null | undefined, sessionKey: string | null | undefined) {
  if (!sessionKey || sessionKey.startsWith('pending:')) return;
  try {
    localStorage.setItem(lastSessionStorageKey(projectId), sessionKey);
  } catch {
    // ignore storage errors
  }
}

/**
 * Draft text mirrored out of `draftCache` for the session rail's second line.
 *
 * Written straight through on every keystroke. An earlier debounce here was pointless: the
 * composer binds `promptText` with `v-model`, so WorkView's render function already reruns on
 * every keypress — delaying this write saved no work and only made the rail lag the caret.
 *
 * Mutated in place rather than replaced. `ref` wraps the object in a reactive proxy, so a
 * single-key write is enough to refresh the rail without allocating a copy per keystroke.
 */
const draftPreviewByKey = ref<Record<string, string>>({});

/**
 * Which session is being typed into right now, or `null`.
 *
 * A self-expiring timeout rather than a clock: the only thing that needs to happen on idle is
 * clearing this, and the view's shared `nowClockMs` ticks every 30s — three orders of magnitude
 * too coarse for something that should fade a second after you stop.
 *
 * One key rather than a map because only one composer can have focus.
 */
const draftTypingKey = ref<string | null>(null);
let draftTypingTimer: ReturnType<typeof setTimeout> | null = null;
const remoteDraftTypingByKey = ref<Record<string, boolean>>({});
const remoteDraftTypingTimers = new Map<string, ReturnType<typeof setTimeout>>();

function markDraftTyping(sessionKey: string) {
  draftTypingKey.value = sessionKey;
  if (draftTypingTimer) clearTimeout(draftTypingTimer);
  draftTypingTimer = setTimeout(() => {
    draftTypingTimer = null;
    draftTypingKey.value = null;
  }, DRAFT_TYPING_IDLE_MS);
}

function markRemoteDraftTyping(sessionKey: string) {
  remoteDraftTypingByKey.value[sessionKey] = true;
  const existing = remoteDraftTypingTimers.get(sessionKey);
  if (existing) clearTimeout(existing);
  remoteDraftTypingTimers.set(
    sessionKey,
    setTimeout(() => {
      remoteDraftTypingTimers.delete(sessionKey);
      delete remoteDraftTypingByKey.value[sessionKey];
    }, DRAFT_TYPING_IDLE_MS)
  );
}

function clearRemoteDraftTyping(sessionKey: string) {
  const existing = remoteDraftTypingTimers.get(sessionKey);
  if (existing) {
    clearTimeout(existing);
    remoteDraftTypingTimers.delete(sessionKey);
  }
  if (remoteDraftTypingByKey.value[sessionKey]) {
    delete remoteDraftTypingByKey.value[sessionKey];
  }
}

function clearAllRemoteDraftTyping() {
  for (const timer of remoteDraftTypingTimers.values()) {
    clearTimeout(timer);
  }
  remoteDraftTypingTimers.clear();
  remoteDraftTypingByKey.value = {};
}

function sessionDraftTyping(s: UnifiedSession): boolean {
  const hasPreview = Boolean(sessionDraftPreview(s));
  if (!hasPreview) return false;
  return (
    draftTypingVisible(draftTypingKey.value, s.key, hasPreview) ||
    Boolean(remoteDraftTypingByKey.value[s.key])
  );
}

function setDraftPreview(sessionKey: string, text: string) {
  const trimmed = text.trim();
  const current = draftPreviewByKey.value[sessionKey] ?? '';
  if (current === trimmed) return;
  if (trimmed) {
    draftPreviewByKey.value[sessionKey] = trimmed;
  } else {
    delete draftPreviewByKey.value[sessionKey];
  }
}

/** Surface drafts saved by an earlier visit so their sessions show them before being opened. */
function hydrateDraftPreviewsFromStorage() {
  try {
    for (let i = 0; i < localStorage.length; i += 1) {
      const lsKey = localStorage.key(i);
      if (!lsKey?.startsWith(DRAFT_LS_PREFIX)) continue;
      const sessionKey = lsKey.slice(DRAFT_LS_PREFIX.length);
      const text = (localStorage.getItem(lsKey) ?? '').trim();
      if (sessionKey && text) draftPreviewByKey.value[sessionKey] = text;
    }
  } catch {
    // ignore storage errors
  }
}

function sessionDraftPreview(s: UnifiedSession): string {
  return draftPreviewByKey.value[s.key] ?? '';
}

function readSyncDraft(sessionKey: string): string | undefined {
  if (Object.prototype.hasOwnProperty.call(draftCache, sessionKey)) {
    return draftCache[sessionKey];
  }
  try {
    const raw = localStorage.getItem(lsDraftKey(sessionKey));
    if (raw !== null) {
      draftCache[sessionKey] = raw;
      setDraftPreview(sessionKey, raw);
      return raw;
    }
  } catch {
    // ignore storage errors
  }
  return undefined;
}

function flushDraftSync(
  sessionKey: string | null | undefined,
  text: string,
  opts?: { forceClear?: boolean }
) {
  if (
    !shouldFlushDraftValue({
      value: text,
      sessionKey,
      hydratedKey: hydratedDraftKey,
      forceClear: opts?.forceClear,
    }) ||
    !sessionKey
  ) {
    return;
  }
  if (draftTimer) {
    clearTimeout(draftTimer);
    draftTimer = null;
  }
  draftCache[sessionKey] = text;
  setDraftPreview(sessionKey, text);
  try {
    if (text) {
      localStorage.setItem(lsDraftKey(sessionKey), text);
    } else {
      localStorage.removeItem(lsDraftKey(sessionKey));
    }
  } catch {
    // ignore storage quota errors
  }
  void durableStorage.saveDraft(`work:${sessionKey}`, text);
  if (opts?.forceClear && !text && !sessionKey.startsWith('pending:')) {
    // Cancel any queued debounced publish for this same session so an old draft cannot
    // race behind the clear and resurrect the text on another device.
    if (pendingCollabDraftPublish?.sessionKey === sessionKey) {
      if (collabDraftPublishTimer) {
        clearTimeout(collabDraftPublishTimer);
        collabDraftPublishTimer = null;
      }
      pendingCollabDraftPublish = null;
    }
    clearRemoteDraftTyping(sessionKey);
    dirtyOfflineDraftKeys.delete(sessionKey);
    const ot = collabOtSessions.get(sessionKey);
    const nextVer = Math.max(collabDraftVersions.get(sessionKey) ?? 0, ot?.serverVersion ?? 0) + 1;
    collabDraftVersions.set(sessionKey, nextVer);
    // Keep ot.serverVersion at the last server-confirmed version (never locally bump ahead of the
    // server, which would cause the next peer edit to be dropped as `version <= serverVersion`).
    ot?.handleClear(ot.serverVersion);
    clearCollabAckFallbackTimer();
    if (collab.connectionState === 'connected') {
      const pid = activeProject.value?.id ?? 'global';
      const roomId = makeDraftRoomId(pid, sessionKey);
      collab.publishDraftClear({
        roomId,
        projectId: pid,
        sessionKey,
        version: nextVer,
      });
    }
  }
}

function flushCurrentDraft() {
  if (!selectedKey.value) return;
  flushDraftSync(
    selectedKey.value,
    effectiveDraftTextForFlush({
      liveText: promptText.value,
      isRecalling: isRecalling.value,
      stashedDraft: recallStashedDraft.value,
    })
  );
}

async function loadDraftIntoComposer(nextKey: string | null) {
  const seq = ++draftLoadSeq;
  if (!nextKey) {
    hydratedDraftKey = null;
    suppressDraftWatch = true;
    promptText.value = '';
    suppressDraftWatch = false;
    return;
  }
  if (!nextKey.startsWith('pending:')) {
    settings.setSelectedSessionForProject(activeProject.value?.id ?? null, nextKey);
  }

  saveLastSessionKey(activeProject.value?.id, nextKey);
  const syncDraft = readSyncDraft(nextKey);
  hydratedDraftKey = nextKey;
  suppressDraftWatch = true;
  promptText.value = syncDraft ?? '';
  suppressDraftWatch = false;
  getCollabOtSession(nextKey, '').syncLocalOnly(promptText.value);
  setDraftPreview(nextKey, syncDraft ?? '');
  void nextTick(() => autoResizeComposer());

  if (syncDraft === undefined) {
    const loaded = await durableStorage.loadDraft(`work:${nextKey}`);
    if (seq !== draftLoadSeq || selectedKey.value !== nextKey) return;
    if (loaded && promptText.value === '') {
      draftCache[nextKey] = loaded;
      setDraftPreview(nextKey, loaded);
      try {
        localStorage.setItem(lsDraftKey(nextKey), loaded);
      } catch {
        // ignore
      }
      suppressDraftWatch = true;
      promptText.value = loaded;
      suppressDraftWatch = false;
      getCollabOtSession(nextKey, '').syncLocalOnly(loaded);
      void nextTick(() => autoResizeComposer());
    } else if (!Object.prototype.hasOwnProperty.call(draftCache, nextKey)) {
      draftCache[nextKey] = promptText.value;
    }
  }
}

watch(selectedKey, async (nextKey, prevKey) => {
  // Synchronously flush previous session's draft BEFORE switching
  if (prevKey && prevKey !== nextKey) {
    flushDraftSync(
      prevKey,
      effectiveDraftTextForFlush({
        liveText: promptText.value,
        isRecalling: isRecalling.value,
        stashedDraft: recallStashedDraft.value,
      })
    );
  }
  showDetails.value = false;
  pastedImages.value = [];
  editingPendingId.value = null;

  await loadDraftIntoComposer(nextKey);
});

watch(promptText, (val) => {
  void nextTick(() => autoResizeComposer());
  // Mid-recall the composer holds a QUEUED prompt, not your draft. Persisting it would
  // overwrite the draft you stashed and show the queued text as the rail's "typing" preview.
  // Closing the editor clears `isRecalling` before restoring the draft, so the restore still lands.
  if (suppressDraftWatch || isRecalling.value || !selectedKey.value) return;
  const sessionKey = selectedKey.value;
  hydratedDraftKey = sessionKey;
  draftCache[sessionKey] = val;
  setDraftPreview(sessionKey, val);
  // Below the guards above on purpose: a draft being restored or recalled is not you typing.
  markDraftTyping(sessionKey);
  // `draftCache` and the rail are already up to date; the two persisted mirrors are only there
  // to survive a reload, so they are debounced together. localStorage in particular is a
  // synchronous, disk-backed write — doing it per keystroke janked the caret on long drafts.
  // `flushDraftSync` still writes both immediately on session switch, send, and unmount.
  const idbKey = `work:${sessionKey}`;
  if (draftTimer) clearTimeout(draftTimer);
  draftTimer = setTimeout(() => {
    draftTimer = null;
    try {
      if (val) {
        localStorage.setItem(lsDraftKey(sessionKey), val);
      } else {
        localStorage.removeItem(lsDraftKey(sessionKey));
      }
    } catch {
      // ignore storage quota errors
    }
  void durableStorage.saveDraft(idbKey, val);
  }, 200);
  scheduleCollabDraftPublish(sessionKey, val);
}, { flush: 'sync' });

// --- Optional WebSocket Realtime Collaboration (Google-Docs OT Prompt Drafts & Live Multi-Cursors) ---
const activeCollabDraftRoom = ref<string | null>(null);
const activeCollabProjectRoom = ref<string | null>(null);
const collabDraftVersions = new Map<string, number>();
const collabOtSessions = new Map<string, CollabDraftOtSession>();
/**
 * Tracks session keys that the user explicitly edited locally while collab was disconnected.
 * Prevents a sleeping/waking device from resurrecting an already-cleared pre-sleep draft on
 * reconnect while still publishing genuine offline-authored drafts when back online.
 */
const dirtyOfflineDraftKeys = new Set<string>();
const collabMirrorSourceLabel = ref<string | null>(null);
let collabMirrorClearTimer: ReturnType<typeof setTimeout> | null = null;
let collabDraftPublishTimer: ReturnType<typeof setTimeout> | null = null;
let collabAckFallbackTimer: ReturnType<typeof setTimeout> | null = null;
let hubSupportsDraftAck = false;
let lastCollabDraftSendAt = 0;
let pendingCollabDraftPublish: {
  roomId: string;
  projectId: string;
  sessionKey: string;
  text: string;
  op: import('@/types/protocol').CollabTextOp;
} | null = null;
let collabCursorPresenceTimer: ReturnType<typeof setTimeout> | null = null;
let lastSentCursorSig = '';
let leaveCollabDraftRoom: (() => void) | null = null;
let leaveCollabProjectRoom: (() => void) | null = null;
let unsubCollabDraftSnapshot: (() => void) | null = null;
let unsubCollabAnyDraftUpdate: (() => void) | null = null;
let unsubCollabAnyDraftAck: (() => void) | null = null;
let unsubCollabAnyDraftClear: (() => void) | null = null;

const collabDraftPeers = computed(() =>
  activeCollabDraftRoom.value ? collab.getOtherPeersInRoom(activeCollabDraftRoom.value) : []
);

function isSameCollabUserActor(actor: import('@/types/protocol').CollabActor | null | undefined): boolean {
  if (!actor) return false;
  const self = collab.selfActor;
  if (!self) return false;
  if (actor.user_id === self.user_id) return true;
  // In Personal scope, also match verified same-email actors in case one device authenticated via
  // OIDC and another via a local profile fallback on the same personal hub.
  if (
    collab.scope?.kind === 'personal' &&
    self.email?.trim() &&
    actor.email?.trim() &&
    self.email.trim().toLowerCase() === actor.email.trim().toLowerCase()
  ) {
    return true;
  }
  return false;
}

const collabComposerCursorPeers = computed(() => {
  const self = collab.selfActor;
  return collabDraftPeers.value.filter(
    (p) =>
      typeof p.cursor_start === 'number' &&
      (!self || isSameCollabUserActor(p.actor))
  );
});

const collabTeammateDrafts = computed(() =>
  activeCollabDraftRoom.value ? collab.getTeammateDraftsInRoom(activeCollabDraftRoom.value) : []
);

function getCollabOtSession(sessionKey: string, initialText = ''): CollabDraftOtSession {
  const myClientId = collab.effectiveClientId;
  let sess = collabOtSessions.get(sessionKey);
  if (!sess) {
    sess = new CollabDraftOtSession(myClientId, initialText);
    if (hubSupportsDraftAck) {
      sess.markServerSupportsAck(true);
    }
    collabOtSessions.set(sessionKey, sess);
  } else {
    sess.setSelfClientId(myClientId);
    if (hubSupportsDraftAck) {
      sess.markServerSupportsAck(true);
    }
  }
  return sess;
}

function clearCollabAckFallbackTimer() {
  if (collabAckFallbackTimer) {
    clearTimeout(collabAckFallbackTimer);
    collabAckFallbackTimer = null;
  }
}

function armCollabAckFallbackTimer(roomId: string, projectId: string, sessionKey: string) {
  clearCollabAckFallbackTimer();
  // Once the connected hub has emitted any `draft_ack`, never run the legacy pre-OT fallback timer.
  if (hubSupportsDraftAck) return;
  collabAckFallbackTimer = setTimeout(() => {
    collabAckFallbackTimer = null;
    if (hubSupportsDraftAck) return;
    if (collab.connectionState !== 'connected' || activeCollabDraftRoom.value !== roomId) return;
    const ot = collabOtSessions.get(sessionKey);
    if (!ot) return;
    const nextOp = ot.flushUnackedTimeout();
    if (nextOp) {
      sendCollabDraftOpNow({
        roomId,
        projectId,
        sessionKey,
        text: ot.localText,
        op: nextOp,
      });
    }
  }, 1500);
}

function resetCollabDraftVersions() {
  clearCollabAckFallbackTimer();
  hubSupportsDraftAck = false;
  collabDraftVersions.clear();
  for (const [key, sess] of collabOtSessions.entries()) {
    const curText =
      selectedKey.value === key ? promptText.value : (draftCache[key] ?? '');
    sess.markServerSupportsAck(false);
    sess.resetTransportState(curText);
  }
  lastSentCursorSig = '';
}

function sendCollabDraftOpNow(payload: {
  roomId: string;
  projectId: string;
  sessionKey: string;
  text: string;
  op: import('@/types/protocol').CollabTextOp;
}) {
  const ot = collabOtSessions.get(payload.sessionKey);
  if (!settings.collabEnabled || !settings.collabDraftSync || collab.connectionState !== 'connected') {
    // Never leave a stranded `inFlight` op blocking future keystrokes if a transient disconnect
    // or settings toggle intercepted a throttled publish.
    if (ot) {
      ot.resetTransportState(ot.localText);
      if (ot.localText.trim()) {
        dirtyOfflineDraftKeys.add(payload.sessionKey);
      } else {
        dirtyOfflineDraftKeys.delete(payload.sessionKey);
      }
    }
    return;
  }
  if (!payload.roomId || payload.sessionKey.startsWith('pending:')) return;
  const liveOp =
    ot?.inFlight && ot.inFlight.client_op_id === payload.op.client_op_id
      ? ot.inFlight
      : payload.op;
  // Send the EXACT op-consistent document (`applyTextOp(syncedText, liveOp)`), never `ot.localText`
  // which may already contain unsent `pendingOps` — otherwise a server diff fallback would bake
  // `pendingOps` into `ack.text`, and `handleAck` would re-apply `pendingOps` a second time (doubling!).
  const opConsistentText = ot ? applyTextOp(ot.syncedText, liveOp) : payload.text;
  const nextVer = Math.max(collabDraftVersions.get(payload.sessionKey) ?? 0, liveOp.base_version) + 1;
  collabDraftVersions.set(payload.sessionKey, nextVer);
  const el = selectedKey.value === payload.sessionKey ? composerEl.value : null;
  const rawCursorStart =
    typeof el?.selectionStart === 'number' ? el.selectionStart : opConsistentText.length;
  const rawCursorEnd =
    typeof el?.selectionEnd === 'number' ? el.selectionEnd : rawCursorStart;
  const cursorStart = Math.max(0, Math.min(opConsistentText.length, rawCursorStart));
  const cursorEnd = Math.max(0, Math.min(opConsistentText.length, rawCursorEnd));
  lastCollabDraftSendAt = Date.now();
  collab.publishDraftUpdate({
    roomId: payload.roomId,
    projectId: payload.projectId,
    sessionKey: payload.sessionKey,
    text: opConsistentText,
    cursorStart,
    cursorEnd,
    version: nextVer,
    op: liveOp,
  });
  armCollabAckFallbackTimer(payload.roomId, payload.projectId, payload.sessionKey);
}

function dispatchCollabDraftOp(payload: {
  roomId: string;
  projectId: string;
  sessionKey: string;
  text: string;
  op: import('@/types/protocol').CollabTextOp;
}, immediate = false) {
  const elapsed = Date.now() - lastCollabDraftSendAt;
  if (immediate || elapsed >= 25) {
    if (collabDraftPublishTimer) {
      clearTimeout(collabDraftPublishTimer);
      collabDraftPublishTimer = null;
    }
    pendingCollabDraftPublish = null;
    sendCollabDraftOpNow(payload);
    return;
  }
  pendingCollabDraftPublish = payload;
  if (!collabDraftPublishTimer) {
    collabDraftPublishTimer = setTimeout(() => {
      collabDraftPublishTimer = null;
      const queued = pendingCollabDraftPublish;
      pendingCollabDraftPublish = null;
      if (queued) {
        sendCollabDraftOpNow(queued);
      }
    }, Math.max(5, 25 - elapsed));
  }
}

function flushPendingCollabDraftPublish() {
  if (collabDraftPublishTimer) {
    clearTimeout(collabDraftPublishTimer);
    collabDraftPublishTimer = null;
  }
  const pending = pendingCollabDraftPublish;
  pendingCollabDraftPublish = null;
  if (pending) {
    sendCollabDraftOpNow(pending);
  }
}

function publishCollabCursorPresenceNow(force = false) {
  if (!settings.collabEnabled || collab.connectionState !== 'connected') return;
  const roomId = activeCollabDraftRoom.value;
  const el = composerEl.value;
  if (!roomId || !el || !isWorkViewActive.value || isRecalling.value) return;
  const start = typeof el.selectionStart === 'number' ? el.selectionStart : null;
  const end = typeof el.selectionEnd === 'number' ? el.selectionEnd : start;
  const activity = promptText.value.trim().length > 0 ? 'typing' : 'viewing';
  const sig = `${roomId}|${activity}|${start ?? 'n'}|${end ?? 'n'}`;
  if (!force && sig === lastSentCursorSig) return;
  lastSentCursorSig = sig;
  collab.publishPresence(roomId, activity, null, null, {
    cursorStart: start,
    cursorEnd: end,
  });
}

function scheduleCollabCursorPresence(immediate = false) {
  if (!settings.collabEnabled || collab.connectionState !== 'connected') return;
  if (!activeCollabDraftRoom.value) return;
  if (immediate) {
    if (collabCursorPresenceTimer) {
      clearTimeout(collabCursorPresenceTimer);
      collabCursorPresenceTimer = null;
    }
    publishCollabCursorPresenceNow(false);
    return;
  }
  if (collabCursorPresenceTimer) return;
  collabCursorPresenceTimer = setTimeout(() => {
    collabCursorPresenceTimer = null;
    publishCollabCursorPresenceNow(false);
  }, 55);
}

function detachCollabDraftRoom() {
  flushPendingCollabDraftPublish();
  clearCollabAckFallbackTimer();
  if (collabCursorPresenceTimer) {
    clearTimeout(collabCursorPresenceTimer);
    collabCursorPresenceTimer = null;
  }
  if (collabMirrorClearTimer) {
    clearTimeout(collabMirrorClearTimer);
    collabMirrorClearTimer = null;
  }
  unsubCollabDraftSnapshot?.();
  unsubCollabDraftSnapshot = null;
  leaveCollabDraftRoom?.();
  leaveCollabDraftRoom = null;
  activeCollabDraftRoom.value = null;
  collabMirrorSourceLabel.value = null;
  lastSentCursorSig = '';
}

function detachCollabProjectRoom() {
  leaveCollabProjectRoom?.();
  leaveCollabProjectRoom = null;
  activeCollabProjectRoom.value = null;
}

function persistMergedCollabDraft(sessionKey: string, text: string) {
  draftCache[sessionKey] = text;
  setDraftPreview(sessionKey, text);
  try {
    if (text) localStorage.setItem(lsDraftKey(sessionKey), text);
    else localStorage.removeItem(lsDraftKey(sessionKey));
  } catch {
    // ignore storage quota errors
  }
  void durableStorage.saveDraft(`work:${sessionKey}`, text);
}

function applyComposerTextPreservingCaret(opts: {
  sessionKey: string;
  nextText: string;
  prevSelStart: number | null;
  prevSelEnd: number | null;
  ops: ReadonlyArray<import('@/types/protocol').CollabTextOp>;
  biasAfterInsertAtPos: boolean;
}) {
  const { sessionKey, nextText, prevSelStart, prevSelEnd, ops, biasAfterInsertAtPos } = opts;
  const el = composerEl.value;
  const wasFocused = Boolean(el && document.activeElement === el);
  const nextSel =
    prevSelStart !== null && prevSelEnd !== null
      ? transformCursorRange(
          prevSelStart,
          prevSelEnd,
          ops,
          nextText.length,
          biasAfterInsertAtPos
        )
      : null;

  hydratedDraftKey = sessionKey;
  suppressDraftWatch = true;
  try {
    promptText.value = nextText;
    // Apply DOM value + selection SYNCHRONOUSLY in the same JS turn so fast keystrokes cannot
    // sneak between `promptText.value = ...` and `nextTick` and get their caret yanked backward.
    if (el && selectedKey.value === sessionKey) {
      if (el.value !== nextText) {
        el.value = nextText;
      }
      if (wasFocused && nextSel) {
        el.setSelectionRange(nextSel.start, nextSel.end);
      }
    }
  } finally {
    suppressDraftWatch = false;
  }

  void nextTick(() => {
    autoResizeComposer();
    const curEl = composerEl.value;
    // Only re-apply selection if the user hasn't already typed newer text since this update.
    if (
      curEl &&
      selectedKey.value === sessionKey &&
      curEl.value === nextText &&
      wasFocused &&
      nextSel &&
      document.activeElement === curEl &&
      (curEl.selectionStart !== nextSel.start || curEl.selectionEnd !== nextSel.end)
    ) {
      curEl.setSelectionRange(nextSel.start, nextSel.end);
    }
  });
}

function applyIncomingCollabDraftAck(ack: import('@/types/protocol').CollabDraftAck) {
  const sessionKey = ack.session_key;
  if (!sessionKey) return;
  if (!hubSupportsDraftAck) {
    hubSupportsDraftAck = true;
    for (const sess of collabOtSessions.values()) {
      sess.markServerSupportsAck(true);
    }
  }
  clearCollabAckFallbackTimer();
  const ot = collabOtSessions.get(sessionKey);
  if (!ot) {
    collabDraftVersions.set(sessionKey, Math.max(collabDraftVersions.get(sessionKey) ?? 0, ack.version));
    return;
  }
  const isSelected = selectedKey.value === sessionKey;
  const el = isSelected ? composerEl.value : null;
  const prevSelStart = typeof el?.selectionStart === 'number' ? el.selectionStart : null;
  const prevSelEnd = typeof el?.selectionEnd === 'number' ? el.selectionEnd : null;

  const { nextOpToSend, reconciledText, reconciledOps } = ot.handleAck(ack);
  collabDraftVersions.set(sessionKey, ot.serverVersion);

  if (reconciledText !== null) {
    persistMergedCollabDraft(sessionKey, reconciledText);
    if (isSelected && !isRecalling.value && promptText.value !== reconciledText) {
      applyComposerTextPreservingCaret({
        sessionKey,
        nextText: reconciledText,
        prevSelStart,
        prevSelEnd,
        ops: reconciledOps,
        biasAfterInsertAtPos: true,
      });
    }
  }

  if (nextOpToSend && activeCollabDraftRoom.value === ack.room_id) {
    // Jupiter OT already enforces at-most-one op in flight; flush the coalesced next batch
    // immediately on ack without adding an extra 25ms defer timer.
    dispatchCollabDraftOp(
      {
        roomId: ack.room_id,
        projectId: ack.project_id,
        sessionKey,
        text: applyTextOp(ot.syncedText, nextOpToSend),
        op: nextOpToSend,
      },
      true
    );
  }
}

function applyIncomingCollabDraft(
  incoming: import('@/types/protocol').CollabDraftState,
  opts?: { fromSnapshot?: boolean }
) {
  const sessionKey = incoming.session_key;
  if (!sessionKey) return;
  if (incoming.updated_by.client_id === collab.effectiveClientId) {
    collabDraftVersions.set(
      sessionKey,
      Math.max(collabDraftVersions.get(sessionKey) ?? 0, incoming.version)
    );
    const existingOt = collabOtSessions.get(sessionKey);
    if (existingOt && opts?.fromSnapshot) {
      existingOt.hydrateFromSnapshot({ text: incoming.text, version: incoming.version });
    }
    return;
  }

  if (!isSameCollabUserActor(incoming.updated_by)) {
    // Org teammate draft: never modify local composer (shown as teammate preview chip).
    return;
  }

  const isSelected = selectedKey.value === sessionKey;
  const localText = isSelected
    ? promptText.value
    : (draftCache[sessionKey] ?? readSyncDraft(sessionKey) ?? '');
  const ot = getCollabOtSession(sessionKey, localText);

  if (opts?.fromSnapshot) {
    // When hydrating from snapshot, don't clobber an offline unsynced local draft if we already
    // have local edits pending.
    if (ot.inFlight || ot.pendingOps.length > 0) return;
    if (ot.serverVersion === 0 && localText.trim().length > 0 && incoming.text.trim().length === 0) {
      return;
    }
    const hydrated = ot.hydrateFromSnapshot({ text: incoming.text, version: incoming.version });
    collabDraftVersions.set(sessionKey, ot.serverVersion);
    dirtyOfflineDraftKeys.delete(sessionKey);
    if (!hydrated.changed) return;
    persistMergedCollabDraft(sessionKey, hydrated.nextLocalText);
    if (!hydrated.nextLocalText.trim()) {
      clearRemoteDraftTyping(sessionKey);
    }
    if (isSelected && !isRecalling.value) {
      hydratedDraftKey = sessionKey;
      suppressDraftWatch = true;
      try {
        promptText.value = hydrated.nextLocalText;
      } finally {
        suppressDraftWatch = false;
      }
      void nextTick(() => autoResizeComposer());
    }
    return;
  }

  // Capture local caret BEFORE merging the remote OT edit so we shift it smoothly without jumping.
  const el = isSelected ? composerEl.value : null;
  const prevSelStart = typeof el?.selectionStart === 'number' ? el.selectionStart : null;
  const prevSelEnd = typeof el?.selectionEnd === 'number' ? el.selectionEnd : null;

  const merged = ot.handleRemoteBroadcast(incoming);
  collabDraftVersions.set(sessionKey, ot.serverVersion);
  dirtyOfflineDraftKeys.delete(sessionKey);

  // Align the authoring peer's cursor in the roomPeers overlay with our local OT state
  if (merged.remoteCursorStart !== null) {
    collab.updatePeerCursorInRoom(
      incoming.room_id,
      incoming.updated_by.client_id,
      merged.remoteCursorStart,
      merged.remoteCursorEnd
    );
  }

  if (merged.nextLocalText.trim().length > 0) {
    markRemoteDraftTyping(sessionKey);
  } else {
    clearRemoteDraftTyping(sessionKey);
  }

  if (merged.changed) {
    persistMergedCollabDraft(sessionKey, merged.nextLocalText);
    if (isSelected && !isRecalling.value) {
      applyComposerTextPreservingCaret({
        sessionKey,
        nextText: merged.nextLocalText,
        prevSelStart,
        prevSelEnd,
        ops: merged.remoteOpsAppliedToLocal,
        biasAfterInsertAtPos: false,
      });
      collabMirrorSourceLabel.value = formatCollaboratorLabel(
        incoming.updated_by,
        collab.selfActor?.user_id
      );
      if (collabMirrorClearTimer) clearTimeout(collabMirrorClearTimer);
      collabMirrorClearTimer = setTimeout(() => {
        collabMirrorSourceLabel.value = null;
      }, 3500);
    }
  } else if (isSelected) {
    composerCursorLayoutTick.value += 1;
  }
}

function applyIncomingCollabDraftClear(payload: {
  roomId: string;
  projectId: string;
  sessionKey: string;
  version: number;
  clearedBy: import('@/types/protocol').CollabActor;
}) {
  const sessionKey = payload.sessionKey;
  if (!sessionKey) return;
  const res = reconcileIncomingDraftClear({
    localVersion: collabDraftVersions.get(sessionKey) ?? 0,
    incomingVersion: payload.version,
    clearedByUserId: payload.clearedBy.user_id,
    clearedByClientId: payload.clearedBy.client_id,
    selfUserId: collab.selfActor?.user_id,
    selfClientId: collab.effectiveClientId,
  });
  if (res.action === 'clear_local') {
    collabDraftVersions.set(sessionKey, res.version);
    collabOtSessions.get(sessionKey)?.handleClear(res.version);
    dirtyOfflineDraftKeys.delete(sessionKey);
    draftCache[sessionKey] = '';
    setDraftPreview(sessionKey, '');
    clearRemoteDraftTyping(sessionKey);
    try {
      localStorage.removeItem(lsDraftKey(sessionKey));
    } catch {
      // ignore
    }
    void durableStorage.saveDraft(`work:${sessionKey}`, '');
    if (selectedKey.value === sessionKey && !isRecalling.value) {
      suppressDraftWatch = true;
      promptText.value = '';
      suppressDraftWatch = false;
      collabMirrorSourceLabel.value = null;
      void nextTick(() => autoResizeComposer());
    }
  }
}

function attachCollabProjectRoom(projectId: string) {
  const roomId = makeProjectRoomId(projectId);
  if (activeCollabProjectRoom.value === roomId && leaveCollabProjectRoom) return;
  detachCollabProjectRoom();
  activeCollabProjectRoom.value = roomId;
  leaveCollabProjectRoom = collab.joinRoom(roomId);
  for (const draft of collab.getProjectDrafts(projectId)) {
    applyIncomingCollabDraft(draft, { fromSnapshot: true });
  }
}

function attachCollabDraftRoom(sessionKey: string | null) {
  detachCollabDraftRoom();
  if (!sessionKey || sessionKey.startsWith('pending:') || !isWorkViewActive.value) return;
  const pid = activeProject.value?.id ?? 'global';
  const roomId = makeDraftRoomId(pid, sessionKey);
  activeCollabDraftRoom.value = roomId;
  // When the hub's snapshot for this session arrives, if we already have a non-empty local draft
  // (e.g. typed offline or before collab finished connecting) and the hub has no draft for us yet,
  // publish it once via OT so other devices immediately see it without waiting for another keystroke.
  unsubCollabDraftSnapshot = collab.onRoomSnapshot(roomId, ({ drafts }) => {
    if (
      selectedKey.value !== sessionKey ||
      isRecalling.value ||
      !settings.collabEnabled ||
      !settings.collabDraftSync
    ) {
      return;
    }
    const localVal = promptText.value;
    const hubHasOwnUserDraft = drafts.some(
      (d) => d.text.trim().length > 0 && (!collab.selfActor || isSameCollabUserActor(d.updated_by))
    );
    if (!hubHasOwnUserDraft) {
      // Authoritative snapshot says the hub has no active draft for this user (e.g. room was
      // evicted, hub restarted, or another device cleared/sent it). Reset stale version tracking.
      // Only auto-publish local text if it was genuinely edited offline on this visible window —
      // never resurrect a stale pre-sleep draft from a sleeping/waking laptop!
      collabDraftVersions.set(sessionKey, 0);
      const ot = getCollabOtSession(sessionKey, '');
      const shouldPublish = shouldAutoPublishLocalDraftOnSnapshot({
        localText: localVal,
        hubHasOwnUserDraft,
        hasUnsyncedOfflineEdit: dirtyOfflineDraftKeys.has(sessionKey),
        isDocumentHidden: typeof document !== 'undefined' && document.hidden === true,
      });
      if (shouldPublish) {
        dirtyOfflineDraftKeys.delete(sessionKey);
        ot.resetTransportState('');
        const { opToSend } = ot.applyLocalEdit(localVal);
        if (opToSend) {
          dispatchCollabDraftOp(
            { roomId, projectId: pid, sessionKey, text: localVal, op: opToSend },
            true
          );
        }
      } else {
        ot.resetTransportState(localVal);
      }
    }
    if (composerEl.value && document.activeElement === composerEl.value) {
      publishCollabCursorPresenceNow(true);
    }
  });
  leaveCollabDraftRoom = collab.joinRoom(roomId);
  const cachedDrafts = Object.values(collab.roomDrafts[roomId] ?? {});
  for (const draft of cachedDrafts) {
    applyIncomingCollabDraft(draft, { fromSnapshot: true });
  }
}

function scheduleCollabDraftPublish(sessionKey: string, val: string) {
  if (!settings.collabEnabled || !settings.collabDraftSync) return;
  const roomId = activeCollabDraftRoom.value;
  if (!roomId || sessionKey.startsWith('pending:')) return;
  collabMirrorSourceLabel.value = null;
  const ot = getCollabOtSession(sessionKey, '');
  if (collab.connectionState !== 'connected') {
    ot.syncLocalOnly(val);
    if (val.trim()) {
      dirtyOfflineDraftKeys.add(sessionKey);
    } else {
      dirtyOfflineDraftKeys.delete(sessionKey);
    }
    return;
  }
  dirtyOfflineDraftKeys.delete(sessionKey);
  const pid = activeProject.value?.id ?? 'global';
  const { opToSend, appliedLocalOps } = ot.applyLocalEdit(val);
  if (appliedLocalOps.length > 0) {
    // Shift remote peers' cursors locally on every keystroke so their carets move forward smoothly
    collab.transformPeerCursorsInRoom(roomId, appliedLocalOps, val.length, {
      excludeClientId: collab.effectiveClientId,
      onlyUserId: collab.selfActor?.user_id,
    });
    composerCursorLayoutTick.value += 1;
  }
  if (opToSend) {
    dispatchCollabDraftOp({
      roomId,
      projectId: pid,
      sessionKey,
      text: val,
      op: opToSend,
    });
  }
}

// Subscribe once to project-wide draft updates, OT acks & clears so ALL sessions stay in sync.
unsubCollabAnyDraftUpdate = collab.onAnyDraftUpdate((incoming, meta) => {
  applyIncomingCollabDraft(incoming, meta);
});
unsubCollabAnyDraftAck = collab.onAnyDraftAck((ack) => {
  applyIncomingCollabDraftAck(ack);
});
unsubCollabAnyDraftClear = collab.onAnyDraftClear((payload) => {
  applyIncomingCollabDraftClear(payload);
});

watch(
  () => activeProject.value?.id ?? 'global',
  (pid) => {
    attachCollabProjectRoom(pid);
  },
  { immediate: true }
);

watch(
  [selectedKey, () => activeProject.value?.id ?? 'global', isWorkViewActive],
  ([key, , active]) => {
    if (active && key) {
      attachCollabDraftRoom(key);
    } else {
      detachCollabDraftRoom();
    }
  },
  { immediate: true }
);

watch(
  [() => collab.connectionState, () => collab.activeHubUrl],
  ([state], prev) => {
    if (state !== 'connected' || (prev && prev[1] !== collab.activeHubUrl)) {
      resetCollabDraftVersions();
      clearAllRemoteDraftTyping();
    }
  }
);

watch(
  () => collab.selfActor?.user_id,
  (uid) => {
    if (!uid) return;
    const pid = activeProject.value?.id ?? 'global';
    for (const draft of collab.getProjectDrafts(pid)) {
      applyIncomingCollabDraft(draft, { fromSnapshot: true });
    }
    const roomId = activeCollabDraftRoom.value;
    if (roomId && isWorkViewActive.value) {
      for (const draft of Object.values(collab.roomDrafts[roomId] ?? {})) {
        applyIncomingCollabDraft(draft, { fromSnapshot: true });
      }
    }
  }
);

onUnmounted(() => {
  detachCollabDraftRoom();
  detachCollabProjectRoom();
  unsubCollabAnyDraftUpdate?.();
  unsubCollabAnyDraftUpdate = null;
  unsubCollabAnyDraftAck?.();
  unsubCollabAnyDraftAck = null;
  unsubCollabAnyDraftClear?.();
  unsubCollabAnyDraftClear = null;
  clearAllRemoteDraftTyping();
});

// --- Unified Subway-Tunnel Offline Banner ---
const reconnectingNow = ref(false);
const reconnectFeedback = ref<{ tone: 'ok' | 'fail'; text: string } | null>(null);
let reconnectFeedbackTimer: ReturnType<typeof setTimeout> | null = null;
const showOfflineBanner = computed(
  () =>
    settings.simulatedOffline ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting' ||
    app.syncState === 'ambiguous_retry'
);

const offlineBannerText = computed(() => {
  if (settings.simulatedOffline) return 'Simulated offline mode';
  if (app.autoStartingLocalDaemon) return 'Starting local MetroDeck daemon…';
  if (app.syncAuthExpired) return 'Daemon session expired — sign in to reconnect';
  if (app.syncState === 'reconnecting') {
    const sec = app.reconnectInSec;
    const base =
      sec && sec > 0 ? `Reconnecting to daemon in ${sec}s…` : 'Reconnecting to daemon…';
    const cleanErr = formatSubwaySyncError(app.syncError);
    return cleanErr ? `${base} (${cleanErr})` : base;
  }
  if (app.syncState === 'ambiguous_retry') return 'Verifying message delivery…';
  return 'Offline — messages queue safely until reconnected';
});

const signingInFromBanner = ref(false);
async function openReconnectSetup() {
  if (isTauriRuntime() && !isAndroidNativeApp()) {
    if (signingInFromBanner.value) return;
    signingInFromBanner.value = true;
    try {
      const res = await app.signInWithBroker('google');
      if (!res.ok) {
        app.addToast('danger', 'Sign-in failed', res.error || 'Open Setup to sign in');
        void router.push('/setup?step=1');
      }
    } finally {
      signingInFromBanner.value = false;
    }
    return;
  }
  void router.push(isAndroidNativeApp() ? '/connect' : '/setup?step=1');
}

const offlineQueuedCount = computed(() =>
  Math.max(app.pendingOutboxCount, pendingPrompts.value.length)
);

async function handleReconnectNow() {
  if (reconnectingNow.value) return;
  reconnectingNow.value = true;
  reconnectFeedback.value = null;
  if (reconnectFeedbackTimer) {
    clearTimeout(reconnectFeedbackTimer);
    reconnectFeedbackTimer = null;
  }
  const startedAt = Date.now();
  let connected = false;
  try {
    const maybeForce = (app as unknown as { forceReconnect?: () => Promise<boolean> | boolean })
      .forceReconnect;
    if (typeof maybeForce === 'function') {
      connected = Boolean(await maybeForce());
    } else {
      app.handleForegroundResume?.();
      connected = await app.refreshAll(true);
    }
    const elapsed = Date.now() - startedAt;
    if (elapsed < 380) {
      await new Promise((r) => setTimeout(r, 380 - elapsed));
    }
    connected = connected || app.syncState === 'live_sse';
    if (connected) {
      reconnectFeedback.value = { tone: 'ok', text: 'Reconnected' };
      if (activeSession.value?.entityId && !isClientOffline()) {
        void fetchLiveTranscript(activeSession.value.entityId, false);
      }
    } else {
      const reason =
        typeof navigator !== 'undefined' && navigator.onLine === false
          ? 'Device is offline'
          : app.syncAuthExpired
            ? 'Sign-in required'
            : 'Still unreachable';
      reconnectFeedback.value = { tone: 'fail', text: reason };
    }
    reconnectFeedbackTimer = setTimeout(() => {
      reconnectFeedback.value = null;
      reconnectFeedbackTimer = null;
    }, 3500);
  } finally {
    reconnectingNow.value = false;
  }
}

// --- Inline Interactive Prompt & ask_user Q&A Bar ---
const pendingOutboxApprovalIds = computed<Set<string>>(() => {
  const ids = new Set<string>();
  for (const entry of app.outbox) {
    if (entry.command.action.type === 'decide_approval') {
      ids.add(entry.command.action.approval_id);
    }
  }
  return ids;
});

const activeSessionInteractiveApproval = computed(() => {
  const aid = activeSession.value?.entityId;
  if (!aid) return null;
  const queuedIds = pendingOutboxApprovalIds.value;
  const candidates = app.approvals
    .filter(
      (a) =>
        a.status === 'pending' &&
        a.requester_entity_id === aid &&
        !queuedIds.has(a.id)
    )
    .filter((a) => formatKind(a.kind) !== 'code_review');
  if (candidates.length === 0) return null;
  const priority = (k: string) =>
    k === 'user_question' ? 0 : k === 'access_request' ? 1 : 2;
  return [...candidates].sort(
    (a, b) => priority(formatKind(a.kind)) - priority(formatKind(b.kind))
  )[0];
});

function approvalQuestionFullText(item: { title: string; summary: string; preview: unknown }): string {
  const p = approvalPreviewObj(item);
  return String(p.question || item.summary || item.title || '').trim();
}

function approvalQuestionContext(item: { title: string; summary: string; preview: unknown }): string {
  const p = approvalPreviewObj(item);
  const ctx = String(p.context || p.details || p.background || '').trim();
  const q = approvalQuestionFullText(item);
  if (!ctx || ctx === q) return '';
  return ctx;
}

function approvalAllowsFreeText(item: { preview: unknown }): boolean {
  const p = approvalPreviewObj(item);
  return p.allow_free_text !== false;
}

function approvalIsMultiSelect(item: { preview: unknown }): boolean {
  return isMultiSelectQuestion(approvalPreviewObj(item));
}

let lastRenderedQuestionApprovalId: string | null = null;
watch(
  () => activeSessionInteractiveApproval.value?.id ?? null,
  (nextId) => {
    // Only reset draft selections/text when switching to a DIFFERENT question ID; never wipe
    // in-progress answers if an identical question ever re-renders after a transient sync gap.
    if (nextId && nextId !== lastRenderedQuestionApprovalId) {
      qaSelectedOptions.value = [];
      qaFreeAnswer.value = '';
      lastRenderedQuestionApprovalId = nextId;
    }
  }
);

const activeLiveInteractivePrompt = computed<InteractivePromptInfo | null>(() => {
  const s = activeSession.value;
  const aid = s?.entityId;
  if (!aid || !s) return null;
  const p = liveInteractivePrompts[aid];
  if (!p) return null;
  const key = `${aid}:${p.kind}:${p.prompt_text}`;
  if (dismissedInteractivePromptKey.value === key) return null;
  // Once sighted, keep the prompt docked steadily (like queued prompts) even while other
  // actions/subagents emit `working`/`waiting_on_subagents` status updates; it clears cleanly
  // on `agent.approval_responded`, `agent.interactive_prompt_cleared`, `agent.prompted`, or
  // consecutive non-prefetch transcript confirmations.
  return p;
});

const formattedLiveInteractivePrompt = computed(() => {
  const p = activeLiveInteractivePrompt.value;
  if (!p) return null;

  const isNoiseLine = (line: string): boolean => {
    const low = line.toLowerCase();
    if (
      /\b\d+(?:\.\d+)?[kKmM]?\s+in\s*[|·]\s*\d+/i.test(line) ||
      low.includes('ctrl+o to expand') ||
      low.includes('ctrl+e to expand') ||
      low.includes('shift+tab to cycle') ||
      low.includes('? for shortcuts')
    ) {
      return true;
    }
    return /^[○✔✓⎿]\s+/.test(line);
  };

  let lines = (p.prompt_text || '')
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0 && !isNoiseLine(l));

  // If an explicit dialog anchor (`MCP`, `Bash command`, `Tool:`) is present, start there
  const anchorIdx = lines.reduce((acc, l, idx) => {
    const low = l.toLowerCase();
    if (
      low === 'mcp' ||
      low.startsWith('mcp tool') ||
      low === 'bash command' ||
      low === 'edit file' ||
      low === 'write file' ||
      low.startsWith('tool:')
    ) {
      return idx;
    }
    return acc;
  }, -1);
  if (anchorIdx > 0) {
    lines = lines.slice(anchorIdx);
  }

  let isMcp = false;
  let toolLabel = p.tool_name || '';

  if (lines.length > 0 && /^mcp(?:\s+tool)?$/i.test(lines[0])) {
    isMcp = true;
    lines = lines.slice(1);
    if (lines.length > 0 && /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(lines[0])) {
      toolLabel = lines[0];
      lines = lines.slice(1);
    }
  } else if (toolLabel.startsWith('mcp__') || toolLabel.includes('/')) {
    isMcp = true;
  }

  // Drop redundant line if it merely repeats the tool header
  if (
    toolLabel &&
    lines.length > 1 &&
    lines[0].toLowerCase() === toolLabel.toLowerCase()
  ) {
    lines = lines.slice(1);
  }

  // Pick the actual human question line (prefer the last line ending with `?` or matching Allow/Proceed)
  let headlineIdx = lines.findIndex((l) =>
    /allow calling this tool|do you want to proceed|allow tool call|yes, i accept|\?$/i.test(l)
  );
  if (headlineIdx === -1 && lines.length > 0) {
    headlineIdx = lines.length - 1;
  }

  const headline =
    headlineIdx >= 0
      ? lines[headlineIdx]
      : isMcp && toolLabel
        ? `Allow calling MCP tool ${toolLabel}?`
        : 'Agent is waiting for approval.';
  const detailLines = lines.filter((_l, idx) => idx !== headlineIdx);

  return {
    badge: p.kind === 'bypass_permissions' ? 'BYPASS MODE' : 'PERMISSION REQUIRED',
    category: isMcp ? 'MCP' : null,
    toolLabel: toolLabel || null,
    headline,
    details: detailLines.join('\n').trim() || null,
  };
});

const submittingInteractive = ref(false);
const recentlyAnsweredBanner = ref<{
  agentId: string;
  answer: string;
  sending: boolean;
} | null>(null);
let answeredBannerTimer: ReturnType<typeof setTimeout> | null = null;

function approvalPreviewObj(item: { preview: unknown }): Record<string, unknown> {
  if (item.preview && typeof item.preview === 'object' && !Array.isArray(item.preview)) {
    return item.preview as Record<string, unknown>;
  }
  return {};
}

function questionOptionSortKey(opt: string): [number, number] | null {
  const trimmed = opt.trim().replace(/^option\s+/i, '');
  const letterMatch = /^([A-Z])\s*[—–\-:.)]\s*/i.exec(trimmed);
  if (letterMatch) {
    return [0, letterMatch[1].toUpperCase().charCodeAt(0) - 65];
  }
  const numMatch = /^(\d{1,3})\s*[—–\-:.)]\s*/.exec(trimmed);
  if (numMatch) {
    return [1, parseInt(numMatch[1], 10)];
  }
  return null;
}

function isRecommendedOption(opt: string): boolean {
  return /\(recommended\)/i.test(opt);
}

function displayQuestionOptionLabel(opt: string): string {
  // Strip redundant leading numeric prefix since each button shows its 1-based number badge.
  return opt.trim().replace(/^\d{1,2}\s*[—–\-:.)]\s+/, '');
}

function approvalQuestionOptions(item: { preview: unknown }): string[] {
  const p = approvalPreviewObj(item);
  const raw = p.options ?? p.choices;
  if (!Array.isArray(raw)) return [];
  const parsed = raw
    .map((o) => {
      if (typeof o === 'string') return o.trim();
      if (o && typeof o === 'object') {
        const obj = o as Record<string, unknown>;
        return String(obj.label ?? obj.value ?? obj.title ?? '').trim();
      }
      return '';
    })
    .filter(Boolean);

  const indexed = parsed.map((text, idx) => ({
    text,
    idx,
    key: questionOptionSortKey(text),
  }));
  const keyed = indexed.filter((x) => x.key !== null);
  if (keyed.length < 2) return parsed;
  const unkeyed = indexed.filter((x) => x.key === null);
  keyed.sort((a, b) => {
    const ka = a.key!;
    const kb = b.key!;
    if (ka[0] !== kb[0]) return ka[0] - kb[0];
    if (ka[1] !== kb[1]) return ka[1] - kb[1];
    return a.idx - b.idx;
  });
  return [...keyed, ...unkeyed].map((x) => x.text);
}

function onInlineQuestionOptionClick(
  approval: { id: string; preview: unknown },
  opt: string
) {
  if (approvalIsMultiSelect(approval)) {
    qaSelectedOptions.value = toggleQuestionSelection(qaSelectedOptions.value, opt);
    return;
  }
  void submitUserQuestionAnswer(approval.id, opt);
}

async function submitUserQuestionAnswer(approvalId: string, answerText?: string) {
  if (submittingInteractive.value) return;
  let answer = '';
  let selectedOptions: string[] = [];
  if (answerText !== undefined) {
    answer = answerText.trim();
  } else {
    const active = activeSessionInteractiveApproval.value;
    const multi = Boolean(active && active.id === approvalId && approvalIsMultiSelect(active));
    const payload = buildUserQuestionPayload({
      multiSelect: multi,
      selectedOptions: multi ? qaSelectedOptions.value : [],
      freeText: qaFreeAnswer.value,
    });
    if (!payload) return;
    answer = payload.answer;
    selectedOptions = payload.selectedOptions;
  }
  if (!answer) return;
  const aid = activeSession.value?.entityId ?? null;
  submittingInteractive.value = true;
  qaFreeAnswer.value = '';
  qaSelectedOptions.value = [];
  if (answeredBannerTimer) clearTimeout(answeredBannerTimer);
  if (aid) {
    recentlyAnsweredBanner.value = { agentId: aid, answer, sending: true };
    // Optimistically mark agent working so the live indicator responds immediately.
    const aIdx = app.agents.findIndex((a) => a.entity_id === aid);
    if (aIdx >= 0 && app.agents[aIdx].status !== 'working') {
      const nextAgents = [...app.agents];
      nextAgents[aIdx] = { ...nextAgents[aIdx], status: 'working' };
      app.agents = nextAgents;
    }
  }
  try {
    await app.decideApproval(approvalId, {
      approve: true,
      note: answer,
      override_args:
        selectedOptions.length > 0
          ? { answer, selected_options: selectedOptions }
          : { answer },
    });
    if (recentlyAnsweredBanner.value && recentlyAnsweredBanner.value.agentId === aid) {
      recentlyAnsweredBanner.value = { agentId: aid!, answer, sending: false };
      answeredBannerTimer = setTimeout(() => {
        if (recentlyAnsweredBanner.value?.agentId === aid) {
          recentlyAnsweredBanner.value = null;
        }
      }, 2800);
    }
    if (aid) {
      setTimeout(() => void fetchLiveTranscript(aid, false), 350);
      setTimeout(() => void fetchLiveTranscript(aid, false), 1100);
      setTimeout(() => void fetchLiveTranscript(aid, false), 2200);
    }
    if (!pendingOutboxApprovalIds.value.has(approvalId)) {
      void app.refreshAll(true);
    }
  } catch (err) {
    recentlyAnsweredBanner.value = null;
    app.addToast('danger', 'Failed to send answer', err instanceof Error ? err.message : String(err));
  } finally {
    submittingInteractive.value = false;
  }
}

async function decideInlineApproval(approvalId: string, approve: boolean) {
  if (submittingInteractive.value) return;
  submittingInteractive.value = true;
  try {
    await app.decideApproval(approvalId, { approve });
    void app.refreshAll(true);
    if (activeSession.value?.entityId) {
      void fetchLiveTranscript(activeSession.value.entityId, false);
    }
  } catch (err) {
    app.addToast('danger', 'Approval decision failed', err instanceof Error ? err.message : String(err));
  } finally {
    submittingInteractive.value = false;
  }
}

async function respondLiveInteractivePrompt(choice: 'allow_once' | 'allow_always' | 'deny') {
  const aid = activeSession.value?.entityId;
  const promptInfo = activeLiveInteractivePrompt.value;
  if (!aid || !promptInfo || submittingInteractive.value) return;
  submittingInteractive.value = true;
  try {
    const resp = await workAuthorizedFetch(
      `/api/v1/agents/${encodeURIComponent(aid)}/approval-response`,
      {
        method: 'POST',
        body: JSON.stringify({
          choice,
          always_allow: choice === 'allow_always',
          tool_pattern: promptInfo.tool_name || undefined,
          expected_prompt_text: promptInfo.prompt_text || undefined,
        }),
      },
      true
    );
    if (!resp.ok) {
      throw new Error(`Approval response failed (${resp.status})`);
    }
    updateLiveInteractivePrompt(aid, null, { immediateClear: true });
    dismissedInteractivePromptKey.value = `${aid}:${promptInfo.kind}:${promptInfo.prompt_text}`;
    void fetchLiveTranscript(aid, false);
  } catch (err) {
    app.addToast('danger', 'Failed to respond to prompt', err instanceof Error ? err.message : String(err));
  } finally {
    submittingInteractive.value = false;
  }
}

// --- Background Shells & Subagents Panel ---
/**
 * Background work split into what the session is still waiting on and what has finished.
 *
 * The pill used to print `subagents.length`, which counted every subagent seen this turn — so one
 * agent still working alongside four finished ones advertised five.
 */
const activeBgSplit = computed(() =>
  splitBackgroundActivity(activeBgActivity.value.subagents, activeBgActivity.value.shells)
);

/** Finished subagents are collapsed behind a disclosure in the panel rather than dropped. */
const showCompletedSubagents = ref(false);

const showBgPanel = ref(false);
const bgLoading = ref(false);
const bgInputTargetId = ref<string | null>(null);
const bgInputText = ref('');
const bgSendingInput = ref(false);

const activeBgActivity = computed<AgentBackgroundActivity>(() => {
  const aid = activeSession.value?.entityId;
  if (!aid) return { agent_id: '', shells: [], subagents: [], active_count: 0 };
  return bgActivityByAgent[aid] ?? { agent_id: aid, shells: [], subagents: [], active_count: 0 };
});

async function fetchBackgroundActivity(agentId?: string, manual = false) {
  const aid = agentId ?? activeSession.value?.entityId;
  if (!aid || isClientOffline() || app.hasNoDaemonBackend) {
    return;
  }
  if (manual) {
    bgLoading.value = true;
  }
  try {
    const resp = await workAuthorizedFetch(`/api/v1/agents/${encodeURIComponent(aid)}/background`);
    if (!resp.ok) return;
    const data = (await resp.json()) as Partial<AgentBackgroundActivity>;
    const nextBg: AgentBackgroundActivity = {
      agent_id: aid,
      shells: Array.isArray(data.shells) ? data.shells : [],
      subagents: Array.isArray(data.subagents) ? data.subagents : [],
      active_count:
        typeof data.active_count === 'number'
          ? data.active_count
          : (data.shells?.length ?? 0) + (data.subagents?.length ?? 0),
    };
    const prevBg = bgActivityByAgent[aid];
    const bgUnchanged =
      prevBg &&
      prevBg.active_count === nextBg.active_count &&
      prevBg.shells.length === nextBg.shells.length &&
      prevBg.subagents.length === nextBg.subagents.length &&
      (nextBg.shells.length === 0 && nextBg.subagents.length === 0
        ? true
        : JSON.stringify(prevBg) === JSON.stringify(nextBg));
    if (!bgUnchanged) {
      bgActivityByAgent[aid] = nextBg;
    }
  } catch {
    // ignore background poll errors
  } finally {
    if (manual) {
      bgLoading.value = false;
    }
  }
}

// Reconcile any session reporting `waiting_on_subagents` against live `/background` activity
// so stale federated/remote statuses without real background tasks never stay stuck as "waiting".
// Keyed by session rather than by `id:updated_at`: the composite key changes on every status
// write, so as a Set it grew one entry per status change for as long as the view stayed open and
// never dropped one. A Map still re-verifies when `updated_at` moves, but is bounded by session
// count.
const verifiedWaitingBgAt = new Map<string, string>();
watch(
  () =>
    app.agents
      .filter(
        (a) =>
          mapEntityStatusToClawtree(a.status) === 'waiting_on_subagents' ||
          (bgActivityByAgent[a.entity_id]?.active_count ?? 0) > 0
      )
      .map((a) => `${a.entity_id}:${a.status}:${a.updated_at}`)
      .join(','),
  () => {
    if (!isWorkViewActive.value) return;
    for (const a of app.agents) {
      const mapped = mapEntityStatusToClawtree(a.status);
      const hasCachedBg = (bgActivityByAgent[a.entity_id]?.active_count ?? 0) > 0;
      if (mapped !== 'waiting_on_subagents' && !hasCachedBg) continue;
      const stamp = `${a.status}:${String(a.updated_at ?? '')}`;
      if (verifiedWaitingBgAt.get(a.entity_id) === stamp) continue;
      verifiedWaitingBgAt.set(a.entity_id, stamp);
      void fetchBackgroundActivity(a.entity_id);
    }
  },
  { immediate: true }
);

function toggleBgPanel() {
  showBgPanel.value = !showBgPanel.value;
  if (showBgPanel.value && activeSession.value?.entityId) {
    void fetchBackgroundActivity(activeSession.value.entityId);
  }
}

function isKnownChildSession(subagentId: string): boolean {
  return app.agents.some((a) => a.entity_id === subagentId);
}

function openSubagentSession(subagentId: string) {
  const target = app.agents.find((a) => a.entity_id === subagentId);
  if (!target) {
    if (activeSessionTransport.value !== 'acp') {
      workMode.value = 'tmux';
    }
    return;
  }
  if (target.project_id && target.project_id !== app.activeProject?.id) {
    app.setActiveProject(target.project_id);
  }
  showBgPanel.value = false;
  selectSession(`agent:${target.entity_id}`);
}

// Keep background-activity badge fresh on initial load, when switching sessions, or when status changes
watch(
  [() => activeSession.value?.entityId, () => activeSession.value?.status],
  ([entityId, status], prev) => {
    if (!isWorkViewActive.value || !entityId) return;
    const prevId = prev?.[0];
    const prevStatus = prev?.[1];
    if (prev !== undefined && entityId === prevId && status === prevStatus) return;
    if (
      entityId !== prevId ||
      status === 'working' ||
      status === 'waiting_on_subagents' ||
      prevStatus === 'waiting_on_subagents' ||
      (prevStatus === 'working' && status === 'idle') ||
      (bgActivityByAgent[entityId]?.active_count ?? 0) > 0
    ) {
      void fetchBackgroundActivity(entityId);
    }
  },
  { immediate: true }
);

async function sendBgShellInput() {
  const aid = activeSession.value?.entityId;
  const keys = bgInputText.value;
  if (!aid || !keys.trim() || bgSendingInput.value) return;
  bgSendingInput.value = true;
  try {
    await workAuthorizedFetch(
      `/api/v1/agents/${encodeURIComponent(aid)}/tmux/send`,
      {
        method: 'POST',
        body: JSON.stringify({ keys, enter: true }),
      },
      true
    );
    bgInputText.value = '';
    bgInputTargetId.value = null;
    app.addToast('success', 'Sent input to session');
  } catch (err) {
    app.addToast('danger', 'Failed to send input', err instanceof Error ? err.message : String(err));
  } finally {
    bgSendingInput.value = false;
  }
}

// --- Quick 1-Tap Spec Notepad Drawer ---
const showNotesDrawer = ref(false);
const notepadFiles = ref<Array<{ name: string; rel_path: string }>>([]);
const notepadSelectedPath = ref('Scratchpad.md');
const notepadContent = ref('');
const notepadSavedContent = ref('');
const notepadMode = ref<'edit' | 'preview'>('edit');
const notepadLoading = ref(false);
const notepadSaving = ref(false);
const notepadError = ref<string | null>(null);

const notepadDirty = computed(() => notepadContent.value !== notepadSavedContent.value);

async function loadNotepadList(autoSelect = true) {
  notepadLoading.value = true;
  notepadError.value = null;
  try {
    const pid = activeProject.value?.id ?? null;
    const res = await app.notesList(pid);
    const files = (res.entries ?? [])
      .filter((e) => e.kind === 'file')
      .map((e) => ({ name: e.name, rel_path: e.rel_path }));
    notepadFiles.value = files;
    if (autoSelect) {
      const preferred =
        files.find((f) => f.rel_path.toLowerCase() === 'scratchpad.md') ??
        files.find((f) => f.name.toLowerCase().includes('spec')) ??
        files[0];
      const nextPath = preferred?.rel_path ?? 'Scratchpad.md';
      notepadSelectedPath.value = nextPath;
      await loadNotepadFile(nextPath);
    }
  } catch (err) {
    notepadError.value = err instanceof Error ? err.message : String(err);
  } finally {
    notepadLoading.value = false;
  }
}

async function loadNotepadFile(relPath: string) {
  if (!relPath) return;
  notepadSelectedPath.value = relPath;
  notepadLoading.value = true;
  notepadError.value = null;
  const pid = activeProject.value?.id ?? null;
  try {
    const res = await app.notesReadFile(relPath, pid);
    notepadContent.value = res.content ?? '';
    notepadSavedContent.value = res.content ?? '';
    void durableStorage.saveCachedNoteEntry({
      projectId: pid || 'global',
      relPath,
      kind: 'note',
      content: res.content ?? '',
      versionCount: res.version_count ?? 0,
    });
  } catch {
    const cached = await durableStorage.loadCachedNoteEntry(pid, relPath);
    if (cached) {
      notepadContent.value = cached.content;
      notepadSavedContent.value = cached.content;
    } else {
      // File may not exist yet (e.g. fresh Scratchpad.md)
      notepadContent.value = '';
      notepadSavedContent.value = '';
    }
  } finally {
    notepadLoading.value = false;
  }
}

async function saveNotepadFile() {
  if (notepadSaving.value || !notepadSelectedPath.value) return;
  notepadSaving.value = true;
  notepadError.value = null;
  try {
    const pid = activeProject.value?.id ?? null;
    await app.notesWriteFile(notepadSelectedPath.value, notepadContent.value, pid);
    notepadSavedContent.value = notepadContent.value;
    if (!notepadFiles.value.some((f) => f.rel_path === notepadSelectedPath.value)) {
      notepadFiles.value = [
        { name: notepadSelectedPath.value, rel_path: notepadSelectedPath.value },
        ...notepadFiles.value,
      ];
    }
    app.addToast('success', 'Saved note', notepadSelectedPath.value);
  } catch (err) {
    notepadError.value = err instanceof Error ? err.message : String(err);
  } finally {
    notepadSaving.value = false;
  }
}

function toggleNotesDrawer() {
  if (!isAndroidMobile.value) {
    if (showNotesDrawer.value && sideDockOpen.value && activeSidePaneId.value === 'notes') {
      closeSidePane('notes');
    } else {
      openNotesSidePane();
    }
    return;
  }
  showNotesDrawer.value = !showNotesDrawer.value;
  if (showNotesDrawer.value) {
    void loadNotepadList(true);
  }
}

watch(
  () => activeProject.value?.id,
  () => {
    if (showNotesDrawer.value) {
      void loadNotepadList(true);
    }
  }
);

// --- Mobile Session Header Long-Press + Horizontal Swipe Session Switching ---
let headerLongPressTimer: ReturnType<typeof setTimeout> | null = null;
let headerLongPressFired = false;
let headerPressOrigin = { x: 0, y: 0 };

function clearHeaderLongPress() {
  if (headerLongPressTimer) {
    clearTimeout(headerLongPressTimer);
    headerLongPressTimer = null;
  }
}

function onSessionHeaderPointerDown(e: PointerEvent) {
  const s = activeSession.value;
  if (!s) return;
  headerLongPressFired = false;
  headerPressOrigin = { x: e.clientX, y: e.clientY };
  clearHeaderLongPress();
  headerLongPressTimer = setTimeout(() => {
    headerLongPressFired = true;
    headerLongPressTimer = null;
    const menuW = 220;
    const menuH = 260;
    const x = Math.min(headerPressOrigin.x, Math.max(8, window.innerWidth - menuW - 8));
    const y = Math.min(Math.max(52, headerPressOrigin.y + 8), Math.max(8, window.innerHeight - menuH - 8));
    sessionCtxMenu.value = { x, y, session: s };
  }, 450);
}

function onSessionHeaderPointerMove(e: PointerEvent) {
  if (!headerLongPressTimer) return;
  if (
    Math.abs(e.clientX - headerPressOrigin.x) > 10 ||
    Math.abs(e.clientY - headerPressOrigin.y) > 10
  ) {
    clearHeaderLongPress();
  }
}

function onSessionHeaderPointerUp() {
  clearHeaderLongPress();
}

function onSessionHeaderClick() {
  if (headerLongPressFired) {
    headerLongPressFired = false;
    return;
  }
  railOpen.value = !railOpen.value;
}

let swipeOrigin: {
  x: number;
  y: number;
  t: number;
  active: boolean;
  axis: 'none' | 'x' | 'y';
  hapticFired: boolean;
} = { x: 0, y: 0, t: 0, active: false, axis: 'none', hapticFired: false };

// Direct DOM refs for 60/120fps compositor-only drag transforms (zero Vue re-renders per pixel,
// zero idle GPU layers allocated when not actively swiping)
const swipeTrackEl = ref<HTMLElement | null>(null);
const swipeBarEl = ref<HTMLElement | null>(null);
const swipePeek = ref<{ dir: 'prev' | 'next'; label: string; ready: boolean } | null>(null);
let swipeCommitTimer: ReturnType<typeof setTimeout> | null = null;
let swipeCleanupTimer: ReturnType<typeof setTimeout> | null = null;
let swipeRafId: number | null = null;
let pendingSwipeX = 0;
let pendingSwipeOpacity = 1;
let swipeHasPendingFrame = false;

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

function clearSwipeTimers() {
  if (swipeCommitTimer) {
    clearTimeout(swipeCommitTimer);
    swipeCommitTimer = null;
  }
  if (swipeCleanupTimer) {
    clearTimeout(swipeCleanupTimer);
    swipeCleanupTimer = null;
  }
  if (swipeRafId !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(swipeRafId);
    swipeRafId = null;
  }
  swipeHasPendingFrame = false;
}

function applySwipeDomTransform(x: number, opacity: number, transitionCss: string | null) {
  const track = swipeTrackEl.value;
  if (track) {
    track.style.willChange = 'transform, opacity';
    track.style.transition = transitionCss ?? 'none';
    track.style.transform = `translate3d(${x}px, 0, 0)`;
    track.style.opacity = String(opacity);
  }
  const bar = swipeBarEl.value;
  if (bar) {
    bar.style.willChange = 'transform, opacity';
    bar.style.transition = transitionCss ?? 'none';
    bar.style.transform = `translate3d(${Math.round(x * 0.22)}px, 0, 0)`;
    bar.style.opacity = String(Math.max(0.5, opacity));
  }
}

function resetSwipeDomStyles() {
  for (const el of [swipeTrackEl.value, swipeBarEl.value]) {
    if (!el) continue;
    el.style.transition = '';
    el.style.transform = '';
    el.style.opacity = '';
    el.style.willChange = '';
  }
}

function scheduleSwipeDomFrame(x: number, opacity: number) {
  pendingSwipeX = x;
  pendingSwipeOpacity = opacity;
  if (swipeHasPendingFrame) return;
  swipeHasPendingFrame = true;
  swipeRafId = requestAnimationFrame(() => {
    swipeRafId = null;
    swipeHasPendingFrame = false;
    applySwipeDomTransform(pendingSwipeX, pendingSwipeOpacity, null);
  });
}

function onSessionSwipeStart(e: TouchEvent, checkScrollableChild = false) {
  if (checkScrollableChild) {
    cancelAutoRestoreOnUserInteraction(false);
  }
  if (e.touches.length !== 1 || sessions.value.length <= 1 || hasActiveDomSelection()) {
    swipeOrigin.active = false;
    return;
  }
  if (checkScrollableChild) {
    const target = e.target as HTMLElement | null;
    if (target?.closest('.md-table-wrap, .md-pre, pre, table, input, textarea, select')) {
      swipeOrigin.active = false;
      return;
    }
  }
  clearSwipeTimers();
  resetSwipeDomStyles();
  if (swipePeek.value !== null) swipePeek.value = null;
  const t = e.touches[0];
  swipeOrigin = {
    x: t.clientX,
    y: t.clientY,
    t: Date.now(),
    active: true,
    axis: 'none',
    hapticFired: false,
  };
}

function onSessionSwipeMove(e: TouchEvent) {
  if (!swipeOrigin.active || e.touches.length !== 1) return;
  if (hasActiveDomSelection()) {
    onSessionSwipeCancel();
    return;
  }
  const list = sessions.value;
  if (list.length <= 1) return;
  const t = e.touches[0];
  const dx = t.clientX - swipeOrigin.x;
  const dy = t.clientY - swipeOrigin.y;

  if (swipeOrigin.axis === 'none') {
    if (Math.hypot(dx, dy) < 10) return;
    if (Math.abs(dx) > Math.abs(dy) * 1.35) {
      swipeOrigin.axis = 'x';
    } else {
      swipeOrigin.axis = 'y';
      swipeOrigin.active = false;
      return;
    }
  }
  if (swipeOrigin.axis !== 'x') return;

  const vw = typeof window !== 'undefined' ? window.innerWidth : 390;
  const maxDrag = Math.min(vw * 0.58, 240);
  // Subtle edge rubber-band feel without triggering any Vue re-renders
  const raw = dx * 0.92;
  const clamped = Math.max(-maxDrag, Math.min(maxDrag, raw));
  const opacity = Math.max(0.58, 1 - Math.abs(clamped) / (vw * 1.45));
  scheduleSwipeDomFrame(clamped, opacity);

  const curIdx = list.findIndex((s) => s.key === selectedKey.value);
  const baseIdx = curIdx >= 0 ? curIdx : 0;
  const nextIdx =
    dx < 0 ? (baseIdx + 1) % list.length : (baseIdx - 1 + list.length) % list.length;
  const dir: 'prev' | 'next' = dx < 0 ? 'next' : 'prev';
  const label = list[nextIdx].label;
  const ready = Math.abs(dx) >= 58;
  if (ready && !swipeOrigin.hapticFired) {
    swipeOrigin.hapticFired = true;
    triggerHaptic('tick');
  } else if (!ready && swipeOrigin.hapticFired) {
    swipeOrigin.hapticFired = false;
  }

  // Only update Vue reactive pill when direction, label, or ready state actually flips
  const prevPeek = swipePeek.value;
  if (!prevPeek || prevPeek.dir !== dir || prevPeek.label !== label || prevPeek.ready !== ready) {
    swipePeek.value = { dir, label, ready };
  }
}

function onSessionSwipeCancel() {
  const hadOffset = swipeOrigin.axis === 'x' || pendingSwipeX !== 0;
  if (!swipeOrigin.active && !hadOffset) return;
  swipeOrigin.active = false;
  swipeOrigin.axis = 'none';
  if (swipePeek.value !== null) swipePeek.value = null;
  clearSwipeTimers();
  pendingSwipeX = 0;
  pendingSwipeOpacity = 1;
  if (prefersReducedMotion()) {
    resetSwipeDomStyles();
    return;
  }
  applySwipeDomTransform(
    0,
    1,
    'transform 185ms cubic-bezier(0.22, 1, 0.36, 1), opacity 150ms ease-out'
  );
  swipeCleanupTimer = setTimeout(() => {
    swipeCleanupTimer = null;
    resetSwipeDomStyles();
  }, 195);
}

function onSessionSwipeEnd(e: TouchEvent) {
  if (!swipeOrigin.active || e.changedTouches.length === 0) return;
  const axis = swipeOrigin.axis;
  const startX = swipeOrigin.x;
  const startY = swipeOrigin.y;
  const startT = swipeOrigin.t;
  swipeOrigin.active = false;
  swipeOrigin.axis = 'none';
  if (swipePeek.value !== null) swipePeek.value = null;

  const list = sessions.value;
  if (list.length <= 1) {
    clearSwipeTimers();
    resetSwipeDomStyles();
    return;
  }
  const t = e.changedTouches[0];
  const dx = t.clientX - startX;
  const dy = t.clientY - startY;
  const dt = Math.max(1, Date.now() - startT);
  const vx = Math.abs(dx) / dt;
  const shouldCommit =
    (axis === 'x' && (Math.abs(dx) >= 58 || (Math.abs(dx) >= 30 && vx >= 0.38))) ||
    (axis === 'none' && Math.abs(dx) > 65 && Math.abs(dx) > Math.abs(dy) * 1.8);

  if (!shouldCommit) {
    clearSwipeTimers();
    pendingSwipeX = 0;
    pendingSwipeOpacity = 1;
    if (axis === 'x' && !prefersReducedMotion()) {
      applySwipeDomTransform(
        0,
        1,
        'transform 185ms cubic-bezier(0.22, 1, 0.36, 1), opacity 150ms ease-out'
      );
      swipeCleanupTimer = setTimeout(() => {
        swipeCleanupTimer = null;
        resetSwipeDomStyles();
      }, 195);
    } else {
      resetSwipeDomStyles();
    }
    return;
  }

  const curIdx = list.findIndex((s) => s.key === selectedKey.value);
  const baseIdx = curIdx >= 0 ? curIdx : 0;
  const nextIdx =
    dx < 0 ? (baseIdx + 1) % list.length : (baseIdx - 1 + list.length) % list.length;
  const targetKey = list[nextIdx].key;

  if (!swipeOrigin.hapticFired) {
    triggerHaptic('tick');
  }
  clearSwipeTimers();
  pendingSwipeX = 0;
  pendingSwipeOpacity = 1;

  if (prefersReducedMotion()) {
    resetSwipeDomStyles();
    selectSession(targetKey);
    return;
  }

  const vw = typeof window !== 'undefined' ? window.innerWidth : 390;
  const exitX = dx < 0 ? -Math.min(vw * 0.36, 165) : Math.min(vw * 0.36, 165);
  const enterX = dx < 0 ? 36 : -36;

  // Phase 1: Snappy GPU-composited exit glide
  applySwipeDomTransform(
    exitX,
    0,
    'transform 95ms cubic-bezier(0.32, 0, 0.67, 0), opacity 90ms ease-in'
  );

  swipeCommitTimer = setTimeout(() => {
    swipeCommitTimer = null;
    // Phase 2: Swap session while opacity is 0, then wait for Vue DOM patch before sliding in
    selectSession(targetKey);
    applySwipeDomTransform(enterX, 0, null);
    void nextTick(() => {
      swipeRafId = requestAnimationFrame(() => {
        swipeRafId = null;
        // Force style flush once so the off-axis start position commits cleanly before transition
        void swipeTrackEl.value?.offsetWidth;
        applySwipeDomTransform(
          0,
          1,
          'transform 180ms cubic-bezier(0.22, 1, 0.36, 1), opacity 150ms ease-out'
        );
        swipeCleanupTimer = setTimeout(() => {
          swipeCleanupTimer = null;
          resetSwipeDomStyles();
        }, 190);
      });
    });
  }, 95);
}

// --- Queued Prompts (Unified Server Queue + Offline Outbox + Pending Spawn Tray) Inline Edit, Send Now & Revoke ---
interface UnifiedQueuedPrompt extends QueuedPromptItem {
  origin?: 'server' | 'offline_outbox' | 'pending_spawn';
  pendingSpawnKey?: string;
  outboxCommandId?: string;
  outboxStatus?: 'queued' | 'in_flight' | 'ambiguous_retry' | 'failed';
  outboxStranded?: boolean;
  outboxServerOrigin?: string;
}

const sendingQueueIds = ref<Set<string>>(new Set());
const queueSendChainByAgent = new Map<string, Promise<void>>();

const editingPendingId = ref<string | null>(null);
const editingPendingDraft = ref('');

function setQueueItemSending(id: string, active: boolean) {
  const next = new Set(sendingQueueIds.value);
  if (active) next.add(id);
  else next.delete(id);
  sendingQueueIds.value = next;
}

const activeQueuedPrompts = computed<UnifiedQueuedPrompt[]>(() => {
  const s = activeSession.value;
  if (!s) return [];
  if (s.pending || (!s.entityId && s.key.startsWith('pending:'))) {
    const pendingEntry = pendingSpawns.value.find((p) => p.key === s.key && !p.markedForDelete);
    return (pendingEntry?.pendingPrompts ?? []).map((item) => ({
      id: item.id,
      agent_id: s.key,
      prompt:
        item.text.trim() ||
        (item.images.length === 1 ? '[1 attached image]' : `[${item.images.length} attached images]`),
      source: 'pending_spawn',
      created_at: item.createdAt,
      origin: 'pending_spawn' as const,
      pendingSpawnKey: s.key,
    }));
  }
  const entityId = s.entityId;
  const serverItems: UnifiedQueuedPrompt[] = entityId
    ? (app.agentQueues[entityId] ?? []).map((q) => ({ ...q, origin: 'server' as const }))
    : [];

  const isDisconnected =
    isClientOffline() ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting' ||
    app.syncState === 'ambiguous_retry';
  const isSyncing = app.syncState === 'syncing';
  const nowMs = Date.now();

  const seenNorms = new Set(serverItems.map((q) => normalizePromptText(q.prompt)));
  if (entityId) {
    for (const lp of localPendingPrompts[entityId] ?? []) {
      const n = normalizePromptText(lp.text);
      if (n) seenNorms.add(n);
    }
  }
  const recentDeliveredTexts = recentUserPromptNorms(displayMessages.value);

  const offlineOutboxItems: UnifiedQueuedPrompt[] = [];
  for (const entry of app.outbox) {
    const stranded = isOutboxEntryStranded(entry, settings.serverUrl, app.managedInfras);
    // Single-home invariant: non-stranded failed `prompt_agent` outbox entries surface with
    // Retry/Dismiss exclusively in the chat feed (`feedItems`), never duplicated in the Queue Tray.
    if (
      entry.status === 'failed' &&
      !stranded &&
      entry.command.action.type === 'prompt_agent' &&
      entityId &&
      entry.command.action.agent_id === entityId
    ) {
      continue;
    }
    if (
      !shouldShowOutboxEntryInQueueTray({
        status: entry.status,
        attempts: entry.attempts,
        queuedAtMs: Date.parse(entry.command.queued_at),
        isDisconnected,
        isSyncing,
        nowMs,
        isStranded: stranded,
        hasLocalPendingBubble: false,
      })
    ) {
      continue;
    }
    let promptText = '';
    if (entry.command.action.type === 'prompt_agent' && entityId) {
      if (entry.command.action.agent_id !== entityId) continue;
      promptText = entry.command.action.request.prompt;
    } else if (entry.command.action.type === 'clawtree_send' && s.clawtreeName) {
      if (entry.command.action.to !== s.clawtreeName) continue;
      promptText = entry.command.action.message;
    } else {
      continue;
    }
    const norm = normalizePromptText(promptText);
    if (!norm || seenNorms.has(norm) || recentDeliveredTexts.has(norm)) continue;
    seenNorms.add(norm);
    offlineOutboxItems.push({
      id: `outbox:${entry.command.command_id}`,
      agent_id: entityId ?? s.key,
      prompt: promptText,
      source: 'offline_outbox',
      created_at: entry.command.queued_at,
      origin: 'offline_outbox',
      outboxCommandId: entry.command.command_id,
      outboxStatus: entry.status,
      outboxStranded: stranded,
      outboxServerOrigin: entry.serverOrigin,
    });
  }

  return [...serverItems, ...offlineOutboxItems];
});

async function quickSendQueuedPrompt(item: UnifiedQueuedPrompt) {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return;
  if (item.origin === 'offline_outbox') {
    if (item.outboxStatus === 'failed' && item.outboxCommandId) {
      setQueueItemSending(item.id, true);
      try {
        await app.retryFailedWithNewId(item.outboxCommandId);
      } finally {
        setQueueItemSending(item.id, false);
      }
      return;
    }
    void handleReconnectNow();
    return;
  }
  if (sendingQueueIds.value.has(item.id)) return;
  // Immediately mark this item as sending so spamming Send Now across multiple items reacts
  // visibly on EVERY clicked item while serializing delivery in click order per agent.
  setQueueItemSending(item.id, true);
  returnFocusToComposer();

  const prevChain = queueSendChainByAgent.get(entityId) ?? Promise.resolve();
  const nextChain = prevChain
    .catch(() => {})
    .then(async () => {
      // If a Stop/Esc interrupt is still in flight for this session, wait for it before firing
      // Send Now so the lagging POST /interrupt cannot overtake and cancel the newly sent item.
      const pendingInterrupt = inFlightInterruptByAgent.get(entityId);
      if (pendingInterrupt) {
        await pendingInterrupt;
      }
      const previousQueue = [...(app.agentQueues[entityId] ?? [])];
      const localId = `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
      try {
        // Move atomically out of the Queue Tray before rendering the optimistic user bubble
        // so the message never appears in both Queued (N) and the chat stream simultaneously.
        app.setAgentQueue(
          entityId,
          previousQueue.filter((q) => q.id !== item.id),
          { replaceOptimistic: true }
        );
        if (!localPendingPrompts[entityId]) {
          localPendingPrompts[entityId] = [];
        }
        localPendingPrompts[entityId].push({
          id: localId,
          text: item.prompt,
          createdAt: new Date().toISOString(),
          sentAt: Date.now(),
          afterServerTs: newestDeliveredUserTimestamp(displayMessages.value),
          baselineServerTs: newestTranscriptMessageTimestamp(displayMessages.value),
          commandId: item.command_id,
        });
        scrollChatToBottom(true);

        if (item.id.startsWith('opt-q-')) {
          const targetNorm = normalizePromptText(item.prompt);
          const matchingQueuedOutbox = app.outbox.find(
            (e) =>
              e.status === 'queued' &&
              e.command.action.type === 'prompt_agent' &&
              e.command.action.agent_id === entityId &&
              normalizePromptText(e.command.action.request.prompt) === targetNorm
          );
          if (matchingQueuedOutbox) {
            await app.cancelQueuedCommand(matchingQueuedOutbox.command.command_id);
          }
          const promptRes = await app.promptAgent(entityId, {
            prompt: item.prompt,
            source: 'workspace',
            metadata: { immediate: 'true' },
          });
          const cmdId = promptRes?.command?.command_id;
          const carried = localPendingPrompts[entityId]?.find((lp) => lp.id === localId);
          if (carried && cmdId) {
            carried.commandId = cmdId;
          }
          if (cmdId) {
            void app.waitForCommandAck(cmdId).then((ack) => {
              if (ack?.ok) {
                app.recordAckedCommandId(cmdId);
                const lp = localPendingPrompts[entityId]?.find((x) => x.id === localId);
                if (lp) lp.accepted = true;
              }
              const outcome = interpretPromptAck<QueuedPromptItem>(ack);
              if (outcome.rejected) {
                const lp = localPendingPrompts[entityId]?.find((x) => x.id === localId);
                if (lp) lp.failedError = outcome.error || 'Prompt rejected by daemon';
              } else if (ack?.ok && !outcome.queued && isLocalSlashCommand(item.prompt)) {
                if (localPendingPrompts[entityId]) {
                  localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
                    (lp) => lp.id !== localId
                  );
                }
              }
              void fetchLiveTranscript(entityId, false);
            });
          }
        } else {
          const res = await app.sendQueuedPromptNow(entityId, item.id);
          const resolvedCmdId =
            (res as { command_id?: string } | null | undefined)?.command_id ||
            item.command_id ||
            item.id;
          const carried = localPendingPrompts[entityId]?.find((lp) => lp.id === localId);
          if (carried) {
            carried.commandId = resolvedCmdId;
            carried.accepted = true;
          }
          if (resolvedCmdId) {
            app.recordAckedCommandId(resolvedCmdId);
          }
          if (isLocalSlashCommand(item.prompt) && localPendingPrompts[entityId]) {
            localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
              (lp) => lp.id !== localId
            );
          }
        }
        void fetchLiveTranscript(entityId, false);
        setTimeout(() => {
          if (activeSession.value?.entityId === entityId && workMode.value === 'chat') {
            void fetchLiveTranscript(entityId, false);
          }
        }, 450);
      } catch (err) {
        app.setAgentQueue(entityId, previousQueue);
        if (localPendingPrompts[entityId]) {
          localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
            (lp) => lp.id !== localId
          );
        }
        app.addToast(
          'danger',
          'Quick send failed',
          err instanceof Error ? err.message : String(err)
        );
      } finally {
        setQueueItemSending(item.id, false);
      }
    });

  queueSendChainByAgent.set(entityId, nextChain);
  await nextChain;
}

function startEditQueuedPrompt(item: UnifiedQueuedPrompt) {
  if (sendingQueueIds.value.has(item.id)) return;
  void queueEdit.begin(item);
}

/** Resolves false when the edit did not reach the queue. */
async function saveEditQueuedPrompt(
  item: UnifiedQueuedPrompt,
  nextPrompt: string
): Promise<boolean> {
  const entityId = activeSession.value?.entityId;
  try {
    if (item.origin === 'pending_spawn' && item.pendingSpawnKey) {
      const res = updatePendingSpawnPrompt(
        pendingSpawns.value,
        item.pendingSpawnKey,
        item.id,
        nextPrompt
      );
      if (res.updated) {
        pendingSpawns.value = res.list;
      }
      return true;
    }
    if (item.origin === 'offline_outbox' && item.outboxCommandId) {
      const entry = app.outbox.find((e) => e.command.command_id === item.outboxCommandId);
      if (entry) {
        if (entry.command.action.type === 'prompt_agent') {
          entry.command.action.request.prompt = nextPrompt;
        } else if (entry.command.action.type === 'clawtree_send') {
          entry.command.action.message = nextPrompt;
        }
        await durableStorage.upsertOutboxEntry(entry);
      }
      return true;
    }
    if (!entityId) return false;
    if (item.id.startsWith('opt-q-')) {
      app.setAgentQueue(
        entityId,
        (app.agentQueues[entityId] ?? []).map((q) =>
          q.id === item.id ? { ...q, prompt: nextPrompt } : q
        ),
        { replaceOptimistic: true }
      );
      return true;
    }
    const resp = await workAuthorizedFetch(
      `/api/v1/agents/${encodeURIComponent(entityId)}/queue/${encodeURIComponent(item.id)}`,
      {
        method: 'PATCH',
        body: JSON.stringify({ prompt: nextPrompt }),
      },
      true
    );
    if (resp.ok) {
      app.setAgentQueue(
        entityId,
        (app.agentQueues[entityId] ?? []).map((q) =>
          q.id === item.id ? { ...q, prompt: nextPrompt } : q
        )
      );
    } else if (resp.status === 404 || resp.status === 405) {
      // Fallback for daemons without PATCH: revoke + re-queue
      await app.deleteQueuedPrompt(entityId, item.id);
      await app.promptAgent(entityId, { prompt: nextPrompt, source: 'workspace' });
      void fetchLiveTranscript(entityId, false);
    } else {
      throw new Error(`Update queued prompt failed (${resp.status})`);
    }
    return true;
  } catch (err) {
    app.addToast('danger', 'Could not edit queued message', err instanceof Error ? err.message : String(err));
    return false;
  }
}

async function removeQueuedPrompt(item: UnifiedQueuedPrompt) {
  if (sendingQueueIds.value.has(item.id)) return;
  returnFocusToComposer();
  if (item.origin === 'pending_spawn' && item.pendingSpawnKey) {
    const res = removePendingSpawnPrompt(pendingSpawns.value, item.pendingSpawnKey, item.id);
    if (res.updated) {
      pendingSpawns.value = res.list;
    }
    return;
  }
  if (item.origin === 'offline_outbox' && item.outboxCommandId) {
    if (item.outboxStatus === 'failed') {
      await app.dismissFailedCommand(item.outboxCommandId);
    } else if (item.outboxStatus === 'queued' && !item.outboxStranded) {
      await app.cancelQueuedCommand(item.outboxCommandId);
    } else {
      await app.discardOutboxCommand(item.outboxCommandId);
    }
    return;
  }
  const entityId = activeSession.value?.entityId;
  if (!entityId) return;
  try {
    if (item.id.startsWith('opt-q-')) {
      app.setAgentQueue(
        entityId,
        (app.agentQueues[entityId] ?? []).filter((q) => q.id !== item.id),
        { replaceOptimistic: true }
      );
    } else {
      await app.deleteQueuedPrompt(entityId, item.id);
    }
  } catch (err) {
    app.addToast('danger', 'Could not remove queued message', err instanceof Error ? err.message : String(err));
  }
}

/**
 * Editing queued prompts in the composer, opened from the queue tray, a queued bubble, or by
 * pressing Up at the top of the composer. Enter saves the edit to the queue rather than sending a
 * new message, and the prompt keeps its place in the running order.
 */
const recallItemId = ref<string | null>(null);
const recallStashedDraft = ref('');
const isRecalling = computed(() => recallItemId.value !== null);
const queueEdit = useQueuedPromptEdit<UnifiedQueuedPrompt>({
  editingId: recallItemId,
  stashedDraft: recallStashedDraft,
  text: promptText,
  queue: () => activeQueuedPrompts.value,
  scope: () => selectedKey.value,
  canHold: (item) => item.origin === 'server' && !item.id.startsWith('opt-q-'),
  setHold: (item, hold) => app.holdQueuedPrompt(item.agent_id, item.id, hold),
  save: saveEditQueuedPrompt,
  remove: removeQueuedPrompt,
  focus: (where) => {
    void nextTick(() => {
      autoResizeComposer();
      // Closing the editor on a phone should not pop the keyboard back up.
      if (where === 'closed') return focusComposerInput();
      const el = composerEl.value;
      if (!el) return;
      el.focus({ preventScroll: true });
      const caret = where === 'start' ? 0 : el.value.length;
      el.setSelectionRange(caret, caret);
      el.scrollTop = where === 'start' ? 0 : el.scrollHeight;
    });
  },
  onGone: (kept) => {
    app.addToast(
      'info',
      'That queued message is gone',
      kept
        ? 'It was sent or removed before you saved. Your edit is still in the prompt box.'
        : 'It was sent or removed while you had it open.'
    );
  },
});
const { item: recalledQueueItem, label: recallLabel, holdState: queueHoldState } = queueEdit;

function isHeldElsewhere(item: UnifiedQueuedPrompt): boolean {
  return (
    recallItemId.value !== item.id &&
    Boolean(item.held_until) &&
    Date.parse(item.held_until ?? '') > Date.now()
  );
}

function startEditPendingBubble(id: string, text: string) {
  editingPendingId.value = id;
  editingPendingDraft.value = text;
}

function cancelEditPendingBubble() {
  editingPendingId.value = null;
  editingPendingDraft.value = '';
}

async function saveEditPendingBubble(commandId: string) {
  const nextText = editingPendingDraft.value.trim();
  if (!nextText) return;
  const entry = app.outbox.find((e) => e.command.command_id === commandId);
  if (entry) {
    if (entry.command.action.type === 'prompt_agent') {
      entry.command.action.request.prompt = nextText;
    } else if (entry.command.action.type === 'clawtree_send') {
      entry.command.action.message = nextText;
    }
    await durableStorage.upsertOutboxEntry(entry);
    cancelEditPendingBubble();
    return;
  }
  // If it matched a server-queued bubble from transcript
  const matchQ = activeQueuedPrompts.value.find(
    (q) => q.id === commandId || normalizePromptText(q.prompt) === normalizePromptText(editingPendingDraft.value)
  );
  if (matchQ) {
    await saveEditQueuedPrompt(matchQ, nextText);
  }
  cancelEditPendingBubble();
}

async function revokePendingBubble(commandId: string) {
  if (editingPendingId.value === commandId) {
    cancelEditPendingBubble();
  }
  const inOutbox = app.outbox.some((e) => e.command.command_id === commandId);
  if (inOutbox) {
    await app.cancelQueuedCommand(commandId);
  }
}

function findMatchingServerQueueItem(text: string): QueuedPromptItem | null {
  return findQueueItemForText(text, activeQueuedPrompts.value);
}

function onFeedEditQueued(text: string) {
  const q = findMatchingServerQueueItem(text);
  if (q) startEditQueuedPrompt(q);
}

function onFeedRevokeQueued(text: string) {
  const q = findMatchingServerQueueItem(text);
  if (q) void removeQueuedPrompt(q);
}

async function flushPendingSpawnPrompts(entityId: string, prompts: PendingSpawnPrompt[]) {
  for (let i = 0; i < prompts.length; i++) {
    const item = prompts[i];
    let text = item.text.trim();
    if (item.images.length > 0) {
      try {
        const uploaded = await Promise.all(
          item.images.map((img) =>
            app.uploadAgentAttachment(entityId, {
              filename: img.name,
              mime_type: img.mimeType,
              data_base64: img.dataUrl,
            })
          )
        );
        const attachLines = uploaded.map((u) => `[Attached image: ${u.path}]`).join('\n');
        text = text ? `${text}\n\n${attachLines}` : attachLines;
      } catch (err) {
        app.addToast(
          'danger',
          'Failed to upload queued image',
          err instanceof Error ? err.message : String(err)
        );
        if (!text) continue;
      }
    }
    if (!text) continue;

    delete locallySettledIdleFp[entityId];
    suppressNextFinalizingByAgent.delete(entityId);
    transcriptStablePolls.set(entityId, 0);

    let localId: string | null = null;
    if (i === 0) {
      localId = `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
      if (!localPendingPrompts[entityId]) {
        localPendingPrompts[entityId] = [];
      }
      localPendingPrompts[entityId].push({
        id: localId,
        text,
        createdAt: item.createdAt,
        sentAt: Date.now(),
        afterServerTs: newestDeliveredUserTimestamp(displayMessages.value),
        baselineServerTs: newestTranscriptMessageTimestamp(displayMessages.value),
      });
      scrollChatToBottom(true);
    }

    try {
      void ensureSingleTmuxSession(entityId);
      const promptRes = await app.promptAgent(entityId, {
        prompt: text,
        source: 'workspace',
        metadata: item.immediate ? { immediate: 'true' } : undefined,
      });
      const cmdId = promptRes?.command?.command_id;
      if (localId && cmdId) {
        const carried = localPendingPrompts[entityId]?.find((lp) => lp.id === localId);
        if (carried) {
          carried.commandId = cmdId;
        }
      }
      // The outbox resolves before the round trip, so the server's actual answer has to be waited
      // for. Read off the ack rather than the entry: `OutboxEntry` has no `result`, and the cast
      // that used to pretend otherwise meant this branch never ran.
      const ack = await app.waitForCommandAck(promptRes.command.command_id);
      if (ack?.ok) {
        app.recordAckedCommandId(promptRes.command.command_id);
        if (localId) {
          const carried = localPendingPrompts[entityId]?.find((lp) => lp.id === localId);
          if (carried) carried.accepted = true;
        }
      }
      const outcome = interpretPromptAck<QueuedPromptItem>(ack);
      if (outcome.queued) {
        if (localId && localPendingPrompts[entityId]) {
          localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
            (lp) => lp.id !== localId
          );
        }
        if (outcome.items) {
          app.setAgentQueue(entityId, outcome.items, { serverSeq: ack?.event_seq ?? undefined });
        }
      } else if (ack?.ok && isLocalSlashCommand(text)) {
        if (localId && localPendingPrompts[entityId]) {
          localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
            (lp) => lp.id !== localId
          );
        }
      }
    } catch (err) {
      if (localId && localPendingPrompts[entityId]) {
        localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
          (lp) => lp.id !== localId
        );
      }
      app.addToast(
        'danger',
        'Could not send queued message',
        err instanceof Error ? err.message : String(err)
      );
    }
  }
  void fetchLiveTranscript(entityId, false);
  setTimeout(() => {
    if (activeSession.value?.entityId === entityId && workMode.value === 'chat') {
      void fetchLiveTranscript(entityId, false);
    }
  }, 450);
}

/**
 * A send in flight.
 *
 * A `ref` rather than a `let` because the composer has to show it: the send path waits on the
 * daemon's ack (up to 8s, and the server's answer only exists there), and with no visible state
 * that wait looked like the app having stalled.
 */
const sendingPrompt = ref(false);

/** What the composer's buttons should say and whether they should refuse input. */
const composerSendProgress = computed(() =>
  sendProgress({
    uploading: uploadingImages.value,
    sending: sendingPrompt.value,
    willQueue: isSessionActivelyWorking.value,
  })
);

async function sendPrompt(immediate = false) {
  const s = activeSession.value;
  const rawText = promptText.value.trim();
  const imagesToUpload = [...pastedImages.value];
  if (!s || (!rawText && imagesToUpload.length === 0) || uploadingImages.value || sendingPrompt.value) {
    return;
  }
  if (s.entityId) {
    app.acknowledgeSessionNotification(s.entityId);
  }
  sendingPrompt.value = true;
  try {
  // If the user sends a prompt while a brand-new session placeholder is still spinning up,
  // queue it on the pending spawn entry so it dispatches automatically the instant the daemon
  // creates the live session — never clearing and dropping the message!
  if (s.pending || (!s.entityId && s.key.startsWith('pending:'))) {
    const pendingPrompt: PendingSpawnPrompt = {
      id: `pending-p-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
      text: rawText,
      images: imagesToUpload,
      immediate,
      createdAt: new Date().toISOString(),
    };
    const res = enqueuePendingSpawnPrompt(pendingSpawns.value, s.key, pendingPrompt);
    suppressDraftWatch = true;
    promptText.value = '';
    suppressDraftWatch = false;
    pastedImages.value = [];
    flushDraftSync(s.key, '', { forceClear: true });
    void nextTick(() => autoResizeComposer());
    if (res.updated) {
      pendingSpawns.value = res.list;
      return;
    }
    const resolvedEntityId = resolvedPendingAgentIds.get(s.key);
    if (resolvedEntityId) {
      void flushPendingSpawnPrompts(resolvedEntityId, [pendingPrompt]);
      return;
    }
    // Placeholder was already dropped/cancelled: restore text so user does not lose it.
    promptText.value = rawText;
    pastedImages.value = imagesToUpload;
    return;
  }

  let text = rawText;
  if (imagesToUpload.length > 0 && s.entityId) {
    const targetEntityId = s.entityId;
    const needsWait = imagesToUpload.some(
      (img) =>
        img.status !== 'uploaded' ||
        !img.uploadedPath ||
        img.uploadedForAgentId !== targetEntityId
    );
    if (needsWait) {
      uploadingImages.value = true;
    }
    try {
      const uploaded = await resolveAttachmentsForSend(
        imagesToUpload,
        targetEntityId,
        (img, entityId) => startAttachmentUpload(img, entityId)
      );
      const attachLines = uploaded.map((u) => `[Attached image: ${u.path}]`).join('\n');
      text = text ? `${text}\n\n${attachLines}` : attachLines;
    } catch (err) {
      app.addToast(
        'danger',
        'Failed to upload image',
        err instanceof Error ? err.message : String(err)
      );
      return;
    } finally {
      uploadingImages.value = false;
    }
  }

  for (const img of imagesToUpload) {
    stopAttachmentProgressTimer(img.id);
  }

  suppressDraftWatch = true;
  promptText.value = '';
  suppressDraftWatch = false;
  pastedImages.value = [];
  flushDraftSync(s.key, '', { forceClear: true });
  void nextTick(() => autoResizeComposer());

  if (s.entityId) {
    const targetId = s.entityId;
    // If an interrupt for this session is still in flight, wait for it to finish before firing
    // POST /prompt so the interrupt cannot overtake and cancel the brand-new message.
    const pendingInterrupt = inFlightInterruptByAgent.get(targetId);
    if (pendingInterrupt) {
      await pendingInterrupt;
    }
    delete locallySettledIdleFp[targetId];
    suppressNextFinalizingByAgent.delete(targetId);
    transcriptStablePolls.set(targetId, 0);
    const isWorking = isSessionActivelyWorking.value;
    const isGoalCmd = /^\s*\/goal(?:\s|$)/i.test(text);
    const isClientDisconnected =
      isClientOffline() ||
      app.syncState === 'offline' ||
      app.syncState === 'reconnecting' ||
      app.syncState === 'ambiguous_retry';
    const isOfflineInfraTarget = Boolean(activeSessionOfflineInfra.value);
    const liveAgentStatus = app.agents.find((a) => a.entity_id === targetId)?.status ?? null;
    const willQueue = shouldOptimisticallyQueuePrompt({
      isActivelyWorking: isWorking,
      isOfflineInfra: isOfflineInfraTarget,
      agentStatus: liveAgentStatus,
      immediate,
      isGoalCmd,
    });

    // Route ALL queued prompts (client offline, machine offline, provisioning, or agent busy) strictly
    // into the docked Queued Prompts tray — never posting them prematurely into the chat message stream.
    if (isClientDisconnected) {
      await app.promptAgent(targetId, { prompt: text, source: 'workspace' });
    } else if (willQueue) {
      void ensureSingleTmuxSession(targetId);
      // Optimistically add directly into the docked Queue Tray above the composer (0ms feedback)
      const currentQueue = app.agentQueues[targetId] ?? [];
      const normText = normalizePromptText(text);
      const nowMs = Date.now();
      const optQueueId = `opt-q-${nowMs}-${Math.random().toString(36).slice(2, 6)}`;
      const sendAfterServerTs = newestDeliveredUserTimestamp(displayMessages.value);
      const sendBaselineServerTs = newestTranscriptMessageTimestamp(displayMessages.value);
      const alreadyQueuedRecently = currentQueue.some(
        (q) =>
          normalizePromptText(q.prompt) === normText &&
          Math.abs(nowMs - Date.parse(q.created_at)) < 4000
      );
      if (!alreadyQueuedRecently) {
        app.setAgentQueue(targetId, [
          ...currentQueue,
          {
            id: optQueueId,
            agent_id: targetId,
            prompt: text,
            source: 'workspace',
            waiting_for_infra: isOfflineInfraTarget ? activeSessionOfflineInfra.value?.id : undefined,
            created_at: new Date(nowMs).toISOString(),
          },
        ]);
      }
      const promptRes = await app.promptAgent(targetId, { prompt: text, source: 'workspace' });
      const cmdId = promptRes?.command?.command_id;
      if (cmdId && !alreadyQueuedRecently) {
        const curQ = app.agentQueues[targetId] ?? [];
        if (curQ.some((q) => q.id === optQueueId)) {
          app.setAgentQueue(
            targetId,
            curQ.map((q) => (q.id === optQueueId ? { ...q, command_id: cmdId } : q)),
            { replaceOptimistic: true }
          );
        }
      }
      if (cmdId) {
        void app.waitForCommandAck(cmdId).then((ack) => {
          if (ack?.ok) {
            app.recordAckedCommandId(cmdId);
          }
          const outcome = interpretPromptAck<QueuedPromptItem>(ack);
          if (outcome.rejected) {
            app.setAgentQueue(
              targetId,
              (app.agentQueues[targetId] ?? []).filter((q) => q.id !== optQueueId),
              { replaceOptimistic: true }
            );
            if (!localPendingPrompts[targetId]) localPendingPrompts[targetId] = [];
            localPendingPrompts[targetId].push({
              id: `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
              text,
              createdAt: new Date(nowMs).toISOString(),
              sentAt: nowMs,
              afterServerTs: sendAfterServerTs,
              baselineServerTs: sendBaselineServerTs,
              commandId: cmdId,
              failedError: outcome.error || 'Prompt rejected by daemon',
            });
            app.addToast('danger', 'Prompt rejected', outcome.error ?? undefined);
          } else if (outcome.queued) {
            if (outcome.items) {
              app.setAgentQueue(targetId, outcome.items, { serverSeq: ack?.event_seq ?? undefined });
            }
          } else if (outcome.unknown) {
            // The VM/daemon did not ack within the wait window (e.g. overloaded VM or subway drop).
            // Hand off from the temporary `opt-q-*` placeholder to the durable outbox entry so the
            // Queue Tray shows honest `verifying`/`offline` status with working Retry/Discard controls.
            if (app.outbox.some((e) => e.command.command_id === cmdId)) {
              app.setAgentQueue(
                targetId,
                (app.agentQueues[targetId] ?? []).filter((q) => q.id !== optQueueId),
                { replaceOptimistic: true }
              );
            }
          } else if (ack?.ok && !outcome.unknown) {
            // Race: agent went idle right before dispatch so server delivered immediately (`queued: false`).
            // Promote from the optimistic Queue Tray into `localPendingPrompts` so the prompt stays
            // visible until the transcript poll reflects it.
            app.setAgentQueue(
              targetId,
              outcome.items ?? (app.agentQueues[targetId] ?? []).filter((q) => q.id !== optQueueId),
              { serverSeq: ack?.event_seq ?? undefined, replaceOptimistic: true }
            );
            if (!isLocalSlashCommand(text)) {
              const existingLocal = localPendingPrompts[targetId] ?? [];
              if (!existingLocal.some((lp) => lp.commandId === cmdId)) {
                if (!localPendingPrompts[targetId]) localPendingPrompts[targetId] = [];
                localPendingPrompts[targetId].push({
                  id: `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
                  text,
                  createdAt: new Date(nowMs).toISOString(),
                  sentAt: nowMs,
                  afterServerTs: sendAfterServerTs,
                  baselineServerTs: sendBaselineServerTs,
                  commandId: cmdId,
                  accepted: true,
                });
                scrollChatToBottom(true);
              }
            }
          }
          void fetchLiveTranscript(targetId, false);
        });
      }
      // Let `/api/v1/sync` ack + SSE `agent.queue_updated` update the queue cleanly instead of
      // racing an immediate `GET /transcript` before the command has even reached the server.
      setTimeout(() => {
        if (activeSession.value?.entityId === targetId && workMode.value === 'chat') {
          void fetchLiveTranscript(targetId, false);
        }
      }, 450);
    } else {
      const localId = `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
      if (!localPendingPrompts[targetId]) {
        localPendingPrompts[targetId] = [];
      }
      localPendingPrompts[targetId].push({
        id: localId,
        text,
        createdAt: new Date().toISOString(),
        sentAt: Date.now(),
        afterServerTs: newestDeliveredUserTimestamp(displayMessages.value),
        baselineServerTs: newestTranscriptMessageTimestamp(displayMessages.value),
      });
      scrollChatToBottom(true);

      void ensureSingleTmuxSession(targetId);
      const promptRes = await app.promptAgent(targetId, {
        prompt: text,
        source: 'workspace',
        metadata: immediate ? { immediate: 'true' } : undefined,
      });
      // If the daemon queued this prompt (e.g., turn started right before send arrived),
      // drop the optimistic chat bubble immediately so it only lives in Queued (N).
      // Remember which command carried this prompt so explicit ack tracking confirms acceptance.
      const carried = localPendingPrompts[targetId]?.find((lp) => lp.id === localId);
      if (carried) {
        carried.commandId = promptRes?.command?.command_id;
      }
      // Reconcile the server's ack in the background so `sendingPrompt` unlocks the composer
      // immediately once the command is durably queued and dispatched (the optimistic bubble
      // continues showing its "sending" badge until the ack settles).
      void app.waitForCommandAck(promptRes.command.command_id).then((ack) => {
        if (ack?.ok) {
          app.recordAckedCommandId(promptRes.command.command_id);
          const item = localPendingPrompts[targetId]?.find((lp) => lp.id === localId);
          if (item) {
            item.accepted = true;
          }
        }
        const outcome = interpretPromptAck<QueuedPromptItem>(ack);
        if (outcome.rejected) {
          const item = localPendingPrompts[targetId]?.find((lp) => lp.id === localId);
          if (item) {
            item.failedError = outcome.error || 'Prompt rejected by daemon';
          }
          app.addToast('danger', 'Prompt rejected', outcome.error ?? undefined);
        }
        if (outcome.queued) {
          if (localPendingPrompts[targetId]) {
            localPendingPrompts[targetId] = localPendingPrompts[targetId].filter(
              (lp) => lp.id !== localId
            );
          }
          if (outcome.items) {
            app.setAgentQueue(targetId, outcome.items, { serverSeq: ack?.event_seq ?? undefined });
          }
        } else if (ack?.ok && isLocalSlashCommand(text)) {
          // Local slash commands (`/goal`, `/compact`, `/clear`, `/model`, `/status`, `/help`)
          // execute immediately on server ack and do not produce a user echo in the transcript.
          if (localPendingPrompts[targetId]) {
            localPendingPrompts[targetId] = localPendingPrompts[targetId].filter(
              (lp) => lp.id !== localId
            );
          }
        }
        if (isGoalCmd) {
          void app.refreshAll(true);
        }
        void fetchLiveTranscript(targetId, false);
        setTimeout(() => {
          if (activeSession.value?.entityId === targetId && workMode.value === 'chat') {
            void fetchLiveTranscript(targetId, false);
          }
        }, 450);
      });
    }
  } else if (s.clawtreeName) {
    await app.clawtreeSend({ to: s.clawtreeName, message: text });
  }
  } finally {
    sendingPrompt.value = false;
  }
}

async function handleResendPendingBubble(item: CorrelatedTurnItem) {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return;
  const { baseId, outboxCommandId } = normalizePendingBubbleId(item.id);
  const cmdId = item.pendingCommandId || outboxCommandId || undefined;
  const failedOutbox = cmdId
    ? app.outbox.find((e) => e.command.command_id === cmdId && e.status === 'failed')
    : null;

  // Clear the previous failed/unconfirmed local bubble before resending so it never duplicates.
  if (localPendingPrompts[entityId]) {
    localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
      (lp) => lp.id !== baseId && lp.id !== item.id && (!cmdId || lp.commandId !== cmdId)
    );
  }

  if (failedOutbox) {
    await app.retryFailedWithNewId(failedOutbox.command.command_id);
    return;
  }

  const localId = `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
  if (!localPendingPrompts[entityId]) {
    localPendingPrompts[entityId] = [];
  }
  localPendingPrompts[entityId].push({
    id: localId,
    text: item.text,
    createdAt: new Date().toISOString(),
    sentAt: Date.now(),
    afterServerTs: newestDeliveredUserTimestamp(displayMessages.value),
    baselineServerTs: newestTranscriptMessageTimestamp(displayMessages.value),
  });
  scrollChatToBottom(true);

  void ensureSingleTmuxSession(entityId);
  const promptRes = await app.promptAgent(entityId, {
    prompt: item.text,
    source: 'workspace',
  });
  const carried = localPendingPrompts[entityId]?.find((lp) => lp.id === localId);
  if (carried) {
    carried.commandId = promptRes?.command?.command_id;
  }
  void app.waitForCommandAck(promptRes.command.command_id).then((ack) => {
    if (ack?.ok) {
      app.recordAckedCommandId(promptRes.command.command_id);
      const lp = localPendingPrompts[entityId]?.find((x) => x.id === localId);
      if (lp) lp.accepted = true;
    }
    const outcome = interpretPromptAck<QueuedPromptItem>(ack);
    if (outcome.rejected) {
      const lp = localPendingPrompts[entityId]?.find((x) => x.id === localId);
      if (lp) lp.failedError = outcome.error || 'Prompt rejected by daemon';
      app.addToast('danger', 'Prompt rejected', outcome.error ?? undefined);
    }
    if (outcome.queued && localPendingPrompts[entityId]) {
      localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
        (lp) => lp.id !== localId
      );
      if (outcome.items) {
        app.setAgentQueue(entityId, outcome.items, { serverSeq: ack?.event_seq ?? undefined });
      }
    } else if (ack?.ok && isLocalSlashCommand(item.text) && localPendingPrompts[entityId]) {
      localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
        (lp) => lp.id !== localId
      );
    }
    void fetchLiveTranscript(entityId, false);
  });
}

async function handleDismissPendingBubble(item: CorrelatedTurnItem) {
  const entityId = activeSession.value?.entityId;
  const { baseId, outboxCommandId } = normalizePendingBubbleId(item.id);
  const cmdId = item.pendingCommandId || outboxCommandId || undefined;
  if (entityId && localPendingPrompts[entityId]) {
    localPendingPrompts[entityId] = localPendingPrompts[entityId].filter(
      (lp) => lp.id !== baseId && lp.id !== item.id && (!cmdId || lp.commandId !== cmdId)
    );
  }
  if (cmdId) {
    const outboxEntry = app.outbox.find((e) => e.command.command_id === cmdId);
    if (outboxEntry) {
      await app.discardOutboxCommand(cmdId);
    }
  }
}

/**
 * What the agent_ids in the current draft point at, shown under the composer before sending.
 *
 * A pasted id is correct and unreadable, and a *wrong* one is indistinguishable from a right one
 * until an agent acts on it. Resolving it here is the last point where that is cheap to catch.
 */
const draftAgentIdHints = computed(() =>
  describeAgentIdRefs(promptText.value, (id) => {
    const s = app.agents.find((a) => a.entity_id === id);
    const name = s?.name?.trim();
    if (!s || !name) return null;
    return { name, runtime: String(s.runtime ?? ''), status: String(s.status ?? '') };
  })
);

function projectTabStatus(projectId: string): ClawtreeStatus | null {
  const projAgents = app.agents.filter((a) => a.project_id === projectId);
  if (projAgents.length === 0) return null;
  if (projAgents.some((a) => a.status === 'needs_input' || a.status === 'error')) {
    return 'needs_input';
  }
  if (projAgents.some((a) => a.status === 'working' || a.status === 'provisioning')) {
    return 'working';
  }
  return 'idle';
}

function projectSessionCount(projectId: string): number {
  return app.agents.filter((a) => a.project_id === projectId).length;
}

const isSessionActivelyWorking = computed(() => {
  const s = activeSession.value;
  if (!s || s.status !== 'working') return false;
  // An empty feed deliberately does NOT suppress this. It used to, and that produced the exact
  // case it was meant to avoid: a session that is genuinely working but has not produced output
  // yet — switched into before its transcript loaded, or spawned with an `initial_prompt` whose
  // first tool call runs for a while — rendered the idle welcome card with no indicator at all.
  // The gate was also self-defeating: the welcome card hides itself when `isSessionRunning`, so
  // an empty feed forced this to false, which forced the welcome card back on. "We don't know
  // yet" is already handled by `isSessionTranscriptLoading`, which owns the skeleton branch
  // ahead of both.
  if (
    s.entityId &&
    locallySettledIdleFp[s.entityId] &&
    transcriptCache[s.entityId]?.fingerprint === locallySettledIdleFp[s.entityId] &&
    (app.agentQueues[s.entityId]?.length ?? 0) === 0
  ) {
    return false;
  }
  return true;
});

/**
 * The agent's own turn is over, but agents or shells it launched are still running.
 *
 * Deliberately NOT folded into `isSessionActivelyWorking`: the two answer different questions.
 * ClawTree draws this state with its own muted spinner yet treats the session as ready for a
 * message — the CLI is sitting at its input prompt, so a follow-up goes straight in rather than
 * queueing behind a turn that already finished.
 */
const isSessionAwaitingBackgroundWork = computed(() => {
  const s = activeSession.value;
  if (!s || s.status !== 'waiting_on_subagents') return false;
  // A stale `waiting_on_subagents` whose background list has since come back empty is just idle.
  const bg = s.entityId ? bgActivityByAgent[s.entityId] : undefined;
  return !bg || bg.active_count > 0;
});

/** Anything that should keep a spinner on screen: the agent's own turn, or work it awaits. */
const isSessionRunning = computed(
  () => isSessionActivelyWorking.value || isSessionAwaitingBackgroundWork.value
);

/** How many background shells / subagents the active session is still waiting on. */
const awaitingBackgroundCount = computed(() => {
  const id = activeSession.value?.entityId;
  return id ? (bgActivityByAgent[id]?.active_count ?? 0) : 0;
});

/**
 * Background work to mention while the agent's own turn is still running.
 *
 * `null` when there is nothing to say, or when the session is already in the deep
 * `waiting_on_subagents` state whose label says it in full.
 */
const activeSessionBackgroundBadge = computed(() =>
  backgroundWorkBadge({
    activeCount: awaitingBackgroundCount.value,
    awaitingBackground: isSessionAwaitingBackgroundWork.value,
  })
);

/**
 * Keep the background count fresh while a turn runs.
 *
 * The status-change watcher below fetches once, at the moment the session becomes `working` —
 * which is BEFORE the agent has spawned anything. So a shell or subagent launched mid-turn was
 * invisible for the rest of the turn, which is exactly the stretch that reads as dead air.
 *
 * Only the session being looked at, and only while it is working: the server side of this walks
 * tmux panes, `/proc` and the subagent transcripts, so it is not something to ask about every
 * session on a timer.
 *
 * Paced by `backgroundPoll` rather than fetching on every tick: a fetch still outstanding is
 * never doubled up on, and the gap widens while consecutive answers come back identical, which
 * is most of a long turn. Any change snaps it straight back to the base cadence.
 */
let bgDuringTurnTimer: ReturnType<typeof setInterval> | null = null;
let bgPollInFlight = false;
let bgPollLastFetchAt = 0;
let bgPollUnchangedStreak = 0;
let bgPollLastCount: number | null = null;
let bgPollAgentId: string | null = null;

if (typeof window !== 'undefined') {
  bgDuringTurnTimer = setInterval(() => {
    if (typeof document !== 'undefined' && document.hidden) return;
    if (!isWorkViewActive.value || workMode.value !== 'chat') return;
    if (!isSessionActivelyWorking.value) return;
    const id = activeSession.value?.entityId;
    if (!id) return;

    // A different session is a different question, so none of the pacing state carries over.
    if (id !== bgPollAgentId) {
      bgPollAgentId = id;
      bgPollInFlight = false;
      bgPollLastFetchAt = 0;
      bgPollUnchangedStreak = 0;
      bgPollLastCount = null;
    }

    if (
      !shouldFetchBackgroundNow({
        nowMs: Date.now(),
        lastFetchAtMs: bgPollLastFetchAt,
        inFlight: bgPollInFlight,
        unchangedStreak: bgPollUnchangedStreak,
      })
    ) {
      return;
    }

    bgPollInFlight = true;
    bgPollLastFetchAt = Date.now();
    void fetchBackgroundActivity(id).finally(() => {
      bgPollInFlight = false;
      // Read back through the store so a failed fetch counts as "nothing changed" rather than
      // resetting the cadence — a daemon that is struggling is the worst thing to poll harder.
      const count = bgActivityByAgent[id]?.active_count ?? 0;
      bgPollUnchangedStreak = nextUnchangedStreak(bgPollUnchangedStreak, bgPollLastCount, count);
      bgPollLastCount = count;
    });
    // Still a 5s tick: every interval the pacing picks is a multiple of it, so a finer timer
    // would only add wake-ups.
  }, BACKGROUND_POLL_BASE_MS);
}

onUnmounted(() => {
  if (bgDuringTurnTimer !== null) {
    clearInterval(bgDuringTurnTimer);
    bgDuringTurnTimer = null;
  }
});

function statusLabel(st: ClawtreeStatus, completed = false) {
  if (st === 'needs_input') return 'Needs input';
  if (st === 'working') return 'Working';
  if (st === 'waiting_on_subagents') return 'Waiting on subagents';
  if (completed) return 'Completed';
  return 'Ready';
}

function resourceKindTag(k: ProjectResourceKind): string {
  const s = formatKind(k);
  if (s === 'github_repo') return 'github';
  if (s === 'gitlab_repo') return 'gitlab';
  if (s === 'git_repo') return 'git';
  if (s === 'lock_ai_host') return 'host';
  if (s === 'lock_ai_sandbox') return 'sandbox';
  return s;
}

function isRepoResource(k: ProjectResourceKind): boolean {
  const s = formatKind(k);
  return s === 'github_repo' || s === 'gitlab_repo' || s === 'git_repo';
}

function cleanAgentOutput(raw: string): string {
  const lines = raw.split('\n').map((l) => l.trimEnd());
  const isRule = (s: string) => {
    const t = s.trim();
    return t.length > 0 && /^[─━═╌┄\-_╭╮╰╯│┃\s]+$/.test(t);
  };
  const isChrome = (s: string) => {
    const t = s.trim();
    if (!t || isRule(t)) return true;
    if (/^[❯>›$%]+$/.test(t)) return true;
    const low = t.toLowerCase();
    return (
      low.includes('shift+tab to cycle') ||
      low.includes('? for shortcuts') ||
      low.includes('esc to interrupt') ||
      low.includes('auto mode on') ||
      low.includes('accept edits on') ||
      low.includes('bypass permissions') ||
      (low.includes('· done ') && /^[✳✻✶*·]/.test(t))
    );
  };

  while (lines.length > 0 && isChrome(lines[lines.length - 1])) {
    lines.pop();
  }
  while (lines.length > 0 && (!lines[0].trim() || isRule(lines[0]))) {
    lines.shift();
  }

  const out: string[] = [];
  let prevBlank = false;
  for (const l of lines) {
    if (!l.trim()) {
      if (!prevBlank) out.push('');
      prevBlank = true;
    } else {
      prevBlank = false;
      out.push(l);
    }
  }
  if (out.length > 0) {
    out[0] = out[0].replace(/^\s*[●•]\s+/, '');
  }
  return out.join('\n').trim() || raw.trim();
}

function formatEventLine(ev: { event_type: string; payload: unknown }) {
  if (ev.payload && typeof ev.payload === 'object') {
    const p = ev.payload as Record<string, unknown>;
    if (ev.event_type === 'agent.output' && typeof p.output === 'string') {
      const dur =
        typeof p.duration_seconds === 'number' ? `${p.duration_seconds.toFixed(1)}s` : undefined;
      return {
        kind: p.ok === false ? 'error' : 'agent',
        text: cleanAgentOutput(p.output),
        meta: dur,
      };
    }
    if (typeof p.prompt === 'string') return { kind: 'user', text: p.prompt, meta: undefined };
    if (typeof p.message === 'string') return { kind: 'user', text: p.message, meta: undefined };
  }
  return { kind: 'sys', text: ev.event_type, meta: undefined };
}


const SPAWN_MODEL_PREFS_KEY = 'ae_spawn_model_prefs_v1';
function loadSpawnModelPrefs(): {
  claude_model: string;
  claude_custom_model: string;
  claude_effort: string;
  agy_model: string;
  agy_custom_model: string;
  agy_effort: string;
  codex_model: string;
  codex_custom_model: string;
  codex_effort: string;
} {
  try {
    const raw = localStorage.getItem(SPAWN_MODEL_PREFS_KEY);
    if (raw) {
      const p = JSON.parse(raw) as Record<string, string>;
      return {
        claude_model: p.claude_model ?? '',
        claude_custom_model: p.claude_custom_model ?? '',
        claude_effort: p.claude_effort ?? '',
        agy_model: p.agy_model ?? '',
        agy_custom_model: p.agy_custom_model ?? '',
        agy_effort: p.agy_effort ?? '',
        codex_model: p.codex_model ?? '',
        codex_custom_model: p.codex_custom_model ?? '',
        codex_effort: p.codex_effort ?? '',
      };
    }
  } catch {
    // ignore
  }
  return {
    claude_model: '',
    claude_custom_model: '',
    claude_effort: '',
    agy_model: '',
    agy_custom_model: '',
    agy_effort: '',
    codex_model: '',
    codex_custom_model: '',
    codex_effort: '',
  };
}

const initialModelPrefs = loadSpawnModelPrefs();

// Spawn Session Modal (Execution Mode on top, Station + Options middle, Runtime + Start bottom)
const SPAWN_RUNTIME_PREF_KEY = 'ae_spawn_runtime_pref_v1';
function loadPreferredSpawnRuntime(): 'agy' | 'claude' | 'codex' | 'custom' {
  try {
    const v = localStorage.getItem(SPAWN_RUNTIME_PREF_KEY);
    if (v === 'agy' || v === 'claude' || v === 'codex' || v === 'custom') return v;
  } catch {
    // ignore
  }
  return 'claude';
}

const SPAWN_SECURITY_PREF_KEY = 'ae_spawn_security_profile_v1';
function loadPreferredSecurityProfile(): SecurityProfileId {
  try {
    const v = localStorage.getItem(SPAWN_SECURITY_PREF_KEY);
    if (v === 'isolated' || v === 'guarded' || v === 'spicy') return v;
  } catch {
    // ignore
  }
  return DEFAULT_SECURITY_PROFILE;
}

const showSpawnOptions = ref(false);
const spawningRuntime = ref<string | null>(null);
const selectedSpawnRuntime = ref<'agy' | 'claude' | 'codex' | 'custom'>(loadPreferredSpawnRuntime());
const spawnForm = reactive({
  name: '',
  customRuntime: '',
  role: 'worker',
  integration_id: '',
  mcp_ids: [] as string[],
  infra_id: '',
  target_key: 'local',
  sandbox_id: '',
  workspace_seed: '',
  worktree_choice: 'isolated',
  initial_prompt: '',
  security_profile: DEFAULT_SECURITY_PROFILE as SecurityProfileId,
  execution_target: 'native' as SessionExecutionTarget,
  execution_distro: '',
  claude_model: initialModelPrefs.claude_model,
  claude_custom_model: initialModelPrefs.claude_custom_model,
  claude_effort: initialModelPrefs.claude_effort,
  agy_model: initialModelPrefs.agy_model,
  agy_custom_model: initialModelPrefs.agy_custom_model,
  agy_effort: initialModelPrefs.agy_effort,
  codex_model: initialModelPrefs.codex_model,
  codex_custom_model: initialModelPrefs.codex_custom_model,
  codex_effort: initialModelPrefs.codex_effort,
});

const selectedSecurityProfile = computed(() => securityProfile(spawnForm.security_profile));

watch(
  () => spawnForm.security_profile,
  (id) => {
    try {
      localStorage.setItem(SPAWN_SECURITY_PREF_KEY, id);
    } catch {
      // ignore
    }
  }
);

watch(selectedSpawnRuntime, (rt) => {
  try {
    localStorage.setItem(SPAWN_RUNTIME_PREF_KEY, rt);
  } catch {
    // ignore
  }
});

watch(
  [
    () => spawnForm.claude_model,
    () => spawnForm.claude_custom_model,
    () => spawnForm.claude_effort,
    () => spawnForm.agy_model,
    () => spawnForm.agy_custom_model,
    () => spawnForm.agy_effort,
    () => spawnForm.codex_model,
    () => spawnForm.codex_custom_model,
    () => spawnForm.codex_effort,
  ],
  ([cm, ccm, ce, am, acm, ae, xm, xcm, xe]) => {
    try {
      localStorage.setItem(
        SPAWN_MODEL_PREFS_KEY,
        JSON.stringify({
          claude_model: cm,
          claude_custom_model: ccm,
          claude_effort: ce,
          agy_model: am,
          agy_custom_model: acm,
          agy_effort: ae,
          codex_model: xm,
          codex_custom_model: xcm,
          codex_effort: xe,
        })
      );
    } catch {
      // ignore
    }
  }
);

const spawnModelRuntimeKey = computed<ModelRuntimeKey | null>(() =>
  normalizeModelRuntimeKey(selectedSpawnRuntime.value)
);

const spawnModelOptions = computed(() =>
  spawnModelRuntimeKey.value ? getModelOptionsForRuntime(spawnModelRuntimeKey.value) : []
);

const spawnEffortOptions = computed(() =>
  spawnModelRuntimeKey.value ? getEffortOptionsForRuntime(spawnModelRuntimeKey.value) : []
);

const activeSpawnModelChoice = computed({
  get(): string {
    if (selectedSpawnRuntime.value === 'claude') return spawnForm.claude_model;
    if (selectedSpawnRuntime.value === 'agy') return spawnForm.agy_model;
    if (selectedSpawnRuntime.value === 'codex') return spawnForm.codex_model;
    return '';
  },
  set(v: string) {
    if (selectedSpawnRuntime.value === 'claude') spawnForm.claude_model = v;
    else if (selectedSpawnRuntime.value === 'agy') spawnForm.agy_model = v;
    else if (selectedSpawnRuntime.value === 'codex') spawnForm.codex_model = v;
  },
});

const activeSpawnCustomModel = computed({
  get(): string {
    if (selectedSpawnRuntime.value === 'claude') return spawnForm.claude_custom_model;
    if (selectedSpawnRuntime.value === 'agy') return spawnForm.agy_custom_model;
    if (selectedSpawnRuntime.value === 'codex') return spawnForm.codex_custom_model;
    return '';
  },
  set(v: string) {
    if (selectedSpawnRuntime.value === 'claude') spawnForm.claude_custom_model = v;
    else if (selectedSpawnRuntime.value === 'agy') spawnForm.agy_custom_model = v;
    else if (selectedSpawnRuntime.value === 'codex') spawnForm.codex_custom_model = v;
  },
});

const activeSpawnEffortChoice = computed({
  get(): string {
    if (selectedSpawnRuntime.value === 'claude') return spawnForm.claude_effort;
    if (selectedSpawnRuntime.value === 'agy') return spawnForm.agy_effort;
    if (selectedSpawnRuntime.value === 'codex') return spawnForm.codex_effort;
    return '';
  },
  set(v: string) {
    if (selectedSpawnRuntime.value === 'claude') spawnForm.claude_effort = v;
    else if (selectedSpawnRuntime.value === 'agy') spawnForm.agy_effort = v;
    else if (selectedSpawnRuntime.value === 'codex') spawnForm.codex_effort = v;
  },
});

interface SpawnTargetOption {
  key: string;
  kind: 'local' | 'infra' | 'host';
  targetRole: 'local' | 'direct_machine' | 'vm_orchestrator';
  id: string;
  label: string;
  detail: string;
  isOffline: boolean;
  isDefault: boolean;
  allocationMode?: string;
}

const ORCHESTRATOR_PROVIDERS_OR_DRIVERS = new Set([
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
  'aws',
  'gcp',
  'hetzner',
]);

const spawnProjectVms = ref<ProjectVmTarget[]>([]);
const spawnInfraEnvs = ref<
  Array<{
    id: string;
    agent_id?: string;
    name: string;
    driver?: string;
    allocation_mode?: string;
    status?: string;
  }>
>([]);
const loadingSpawnInfraEnvs = ref(false);
const spawnInfraEnvsWarning = ref<string | null>(null);

function shortHostFromEndpoint(endpoint?: string | null): string {
  if (!endpoint) return '';
  try {
    const u = new URL(endpoint);
    return u.hostname || endpoint;
  } catch {
    return endpoint.replace(/^https?:\/\//, '').split('/')[0] || endpoint;
  }
}

const hostEnv = computed(() => app.hostEnvironments);

const usableWslDistros = computed<string[]>(() =>
  (hostEnv.value?.wsl_distros ?? []).filter((d) => {
    const clean = d.trim();
    if (!clean) return false;
    const lower = clean.toLowerCase();
    return (
      !lower.startsWith('docker-desktop') &&
      !lower.includes('windows subsystem') &&
      !lower.includes('no installed distributions')
    );
  })
);

const crossBoundaryEnvAvailable = computed(() => {
  const env = hostEnv.value;
  if (!env) return false;
  if (env.daemon_os === 'wsl' && env.windows_interop_available) return true;
  if (env.daemon_os === 'windows' && env.wsl_available && usableWslDistros.value.length > 0) {
    return true;
  }
  return false;
});

const windowsDetectedCliNames = computed(() => {
  const clis = hostEnv.value?.windows_clis ?? {};
  return (['claude', 'agy', 'codex'] as const)
    .filter((k) => Boolean(clis[k]))
    .map((k) => `${k}.exe`);
});

function spawnWindowsCliHint(rt: 'agy' | 'claude' | 'codex' | 'custom'): string | null {
  if (
    selectedSpawnTarget.value.kind !== 'local' ||
    spawnForm.execution_target !== 'windows' ||
    hostEnv.value?.daemon_os !== 'wsl'
  ) {
    return null;
  }
  if (rt === 'custom') return 'PowerShell';
  const found = hostEnv.value?.windows_clis?.[rt];
  return found ? `${rt}.exe` : 'Not installed on Windows';
}

function sessionEnvBadge(
  s: UnifiedSession
): { label: string; title: string; tone: 'win' | 'wsl' | 'vm' } | null {
  if (s.infraId && s.infraId !== 'local-pc') {
    const inf = app.managedInfras.find((m) => m.id === s.infraId);
    const name = (inf?.name || s.infraId).slice(0, 14);
    const envPart = s.environmentId || s.sandboxId;
    return {
      label: name,
      title: `Running on Machine ${inf?.name || s.infraId}${envPart ? ` · ${envPart}` : ''}`,
      tone: 'vm',
    };
  }
  if (
    s.hostId &&
    s.hostId !== 'local-default' &&
    s.hostId !== 'local-workspace' &&
    s.hostId !== 'local-pc' &&
    s.hostId !== 'windows-host'
  ) {
    const host = app.hosts.find((h) => h.id === s.hostId);
    const inf = app.managedInfras.find((m) => m.id === s.hostId);
    const name = (host?.name || inf?.name || s.hostId).slice(0, 14);
    return {
      label: name,
      title: `Running on VM / Host ${host?.name || inf?.name || s.hostId}${s.sandboxId ? ` · ${s.sandboxId}` : ''}`,
      tone: 'vm',
    };
  }
  if (s.executionTarget === 'windows') {
    return {
      label: 'WIN',
      title: 'Running in Windows Host environment',
      tone: 'win',
    };
  }
  if (s.executionTarget === 'wsl') {
    const d = s.executionDistro ? ` (${s.executionDistro})` : '';
    return {
      label: 'WSL',
      title: `Running in WSL Linux environment${d}`,
      tone: 'wsl',
    };
  }
  return null;
}

const activeProjectInfraBindings = computed(() => {
  const bindings = activeProject.value?.infra_bindings ?? [];
  return bindings.map((b) => {
    const inf = app.managedInfras.find((m) => m.id === b.infra_id);
    const mode = inf?.mode || 'host_node';
    const locallyOnline = Boolean(inf && app.isInfraReachableLocally(inf));
    const health = locallyOnline ? 'healthy' : inf?.health ?? 'unknown';
    const isOffline = Boolean(inf && !locallyOnline && mode !== 'local_hosted' && health === 'offline');
    return {
      infra_id: b.infra_id,
      label: b.label || inf?.name || b.infra_id,
      workspace_path: b.workspace_path || null,
      mode,
      health,
      isOffline,
    };
  });
});

interface SessionVmFolder {
  id: string;
  hostId: string;
  targetKey: string;
  name: string;
  kind: 'vm' | 'local';
  isOffline?: boolean;
  isUpdating?: boolean;
  updateNote?: string | null;
  sessions: UnifiedSession[];
  terminals: VmTerminalSession[];
}

const LOCAL_SESSION_HOST_IDS = new Set([
  'local-default',
  'local-workspace',
  'local-pc',
  'windows-host',
]);

// Unified Workspace VM Terminals (live SSH / local / federated peer shells synced via app.vmTerminals + SSE)
const nativeWsTerminals = ref<VmTerminalSession[]>([]);
const wsTerminals = computed<VmTerminalSession[]>(() => [
  ...app.vmTerminals,
  ...nativeWsTerminals.value,
]);
const spawningWsTerminalHostId = ref<string | null>(null);

const activeProjectWsTerminals = computed<VmTerminalSession[]>(() => {
  const pid = activeProject.value?.id;
  if (!pid) return wsTerminals.value;
  return wsTerminals.value.filter((t) => !t.project_id || t.project_id === pid);
});

const activeVmTerminal = computed<VmTerminalSession | null>(() =>
  resolveActiveProjectTerminal(
    selectedTerminalId.value,
    activeProjectWsTerminals.value,
    activeProject.value?.id ?? null
  )
);

function toWsNativeTerminal(s: NativeSshSessionInfo): VmTerminalSession {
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

async function refreshWorkspaceTerminals() {
  const nativeSessions = isTauriRuntime()
    ? (await sshNativeList().catch(() => [])).map(toWsNativeTerminal)
    : [];
  nativeWsTerminals.value = nativeSessions;
  if (app.syncState === 'offline' || app.isCloudSyncMode) {
    return;
  }
  try {
    const pid = activeProject.value?.id ?? null;
    const [, vmList] = await Promise.all([
      app.listVmTerminals(null).catch(() => []),
      pid && !pid.startsWith('offline_') ? app.listProjectVms(pid).catch(() => []) : Promise.resolve([]),
    ]);
    if (vmList.length > 0 && activeProject.value?.id === pid) {
      spawnProjectVms.value = vmList;
    }
  } catch {
    // keep latest synced terminals
  }
}

const healthyInfraSignature = computed(() =>
  app.managedInfras
    .map((m) => `${m.id}:${m.health}:${Boolean(app.updatingInfras[m.id]) ? 'u' : 'r'}`)
    .sort()
    .join('|')
);

watch(
  [() => activeProject.value?.id, () => app.syncState, healthyInfraSignature],
  ([newPid], oldVal) => {
    const oldPid = oldVal?.[0];
    if (oldPid !== undefined && newPid !== oldPid) {
      selectedTerminalId.value = null;
    }
    void refreshWorkspaceTerminals();
  },
  { immediate: true }
);

function selectWorkspaceTerminal(term: VmTerminalSession) {
  selectedBrowserTabId.value = null;
  selectedTerminalId.value = term.id;
  if (window.innerWidth <= 820) {
    railOpen.value = false;
  }
}

async function openWorkspaceTerminalForHostId(hostId: string, preferredName?: string) {
  if (spawningWsTerminalHostId.value) return;
  const pid = activeProject.value?.id ?? null;

  // In offline/cloud-only mode, use the Project VMs page for direct SSH credential prompts
  if (app.syncState === 'offline' || app.isCloudSyncMode) {
    void router.push({ path: '/vms', query: { host: hostId, open: '1' } });
    return;
  }

  spawningWsTerminalHostId.value = hostId;
  try {
    const vmTarget = spawnProjectVms.value.find((v) => v.host_id === hostId) ?? null;
    if (vmTarget && !vmTarget.can_connect) {
      void router.push({ path: '/vms', query: { host: hostId, open: '1' } });
      return;
    }
    const baseName =
      preferredName ??
      vmTarget?.name ??
      app.managedInfras.find((m) => m.id === hostId)?.name ??
      app.hosts.find((h) => h.id === hostId)?.name ??
      (LOCAL_SESSION_HOST_IDS.has(hostId) ? 'Local' : hostId);
    const existingCount = wsTerminals.value.filter((t) => t.host_id === hostId).length;
    const label = existingCount > 0 ? `${baseName} #${existingCount + 1}` : baseName;

    const created = await app.createVmTerminal({
      project_id: pid,
      host_id: hostId,
      label,
      ssh_target: vmTarget?.ssh_target ?? null,
    });
    selectedBrowserTabId.value = null;
    selectedTerminalId.value = created.id;
    // Ensure folder is expanded
    const resolvedFolderHostId = created.host_id || hostId;
    const folderId = sessionVmFolders.value.find(
      (f) => f.hostId === resolvedFolderHostId || f.hostId === hostId
    )?.id;
    if (folderId && collapsedSessionFolders.value.has(folderId)) {
      toggleSessionFolder(folderId);
    }
    if (window.innerWidth <= 820) {
      railOpen.value = false;
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (msg.toLowerCase().includes('ssh_target')) {
      void router.push({ path: '/vms', query: { host: hostId, open: '1' } });
    } else {
      app.addToast('danger', 'Could not open VM terminal', msg);
    }
  } finally {
    spawningWsTerminalHostId.value = null;
  }
}

async function closeWorkspaceVmTerminal(id: string) {
  try {
    if (id.startsWith('native-ssh-')) {
      await sshNativeClose(id);
      nativeWsTerminals.value = nativeWsTerminals.value.filter((t) => t.id !== id);
    } else {
      await app.closeVmTerminal(id);
    }
  } catch {
    if (id.startsWith('native-ssh-')) {
      nativeWsTerminals.value = nativeWsTerminals.value.filter((t) => t.id !== id);
    } else {
      app.removeVmTerminalLocal(id);
    }
  }
  if (selectedTerminalId.value === id) {
    const remaining = activeProjectWsTerminals.value;
    selectedTerminalId.value = remaining.length > 0 ? remaining[remaining.length - 1].id : null;
  }
}

function handleWorkspaceTerminalStatus(id: string, status: 'running' | 'exited') {
  if (id.startsWith('native-ssh-')) {
    nativeWsTerminals.value = nativeWsTerminals.value.map((t) =>
      t.id === id ? { ...t, status } : t
    );
    return;
  }
  const existing = app.vmTerminals.find((t) => t.id === id);
  if (existing && existing.status !== status) {
    app.upsertVmTerminalLocal({ ...existing, status });
  }
}

// Built-in Desktop Browser Preview Tabs (core.browser MCP extension + manual preview)
const showOpenBrowserModal = ref(false);
const browserUrlDraft = ref('http://localhost:5173');
const browserTitleDraft = ref('');
const openingBrowserTab = ref(false);
const browserUrlInputRef = ref<HTMLInputElement | null>(null);

const projectBrowserTabs = computed<BrowserPreviewTab[]>(() => {
  const pid = activeProject.value?.id;
  if (!pid) return app.browserTabs;
  return app.browserTabs.filter((t) => !t.project_id || t.project_id === pid);
});

const activeBrowserTab = computed<BrowserPreviewTab | null>(() => {
  if (!selectedBrowserTabId.value) return null;
  return (
    projectBrowserTabs.value.find((t) => t.id === selectedBrowserTabId.value) ??
    app.browserTabs.find((t) => t.id === selectedBrowserTabId.value) ??
    null
  );
});

// Preserve & restore chat scroll when switching to/from VM Terminals or Browser Preview tabs
watch(
  () => Boolean(activeVmTerminal.value || activeBrowserTab.value),
  (viewingAux, wasViewingAux) => {
    if (viewingAux && !wasViewingAux) {
      saveCurrentSessionScroll(selectedKey.value);
    } else if (!viewingAux && wasViewingAux && selectedKey.value && workMode.value === 'chat') {
      requestSessionScrollRestore(selectedKey.value);
    }
  },
  { flush: 'pre' }
);

function formatBrowserHostTag(url: string): string {
  try {
    const parsed = new URL(url);
    return parsed.port ? `:${parsed.port}` : parsed.hostname.replace(/^www\./, '');
  } catch {
    return 'web';
  }
}

// Generalized Side-by-Side Workspace Split Dock (Spec Notes + Browser Previews + future extension panes)
type WorkspaceAuxPaneKind = 'notes' | 'browser';
interface WorkspaceAuxPane {
  id: string;
  kind: WorkspaceAuxPaneKind;
  title: string;
  subtitle?: string;
  browserTabId?: string;
}

const SIDE_DOCK_WIDTH_KEY = 'ae.work.sideDockWidth';
const SIDE_DOCK_DEFAULT_WIDTH = 440;
const SIDE_DOCK_MIN_WIDTH = 300;

function readInitialSideDockWidth(): number {
  if (typeof window === 'undefined') return SIDE_DOCK_DEFAULT_WIDTH;
  try {
    const raw = Number(window.localStorage.getItem(SIDE_DOCK_WIDTH_KEY));
    if (Number.isFinite(raw) && raw >= SIDE_DOCK_MIN_WIDTH && raw <= 960) {
      return Math.round(raw);
    }
  } catch {
    // ignore
  }
  return SIDE_DOCK_DEFAULT_WIDTH;
}

const sideDockWidth = ref<number>(readInitialSideDockWidth());
const isResizingSideDock = ref(false);
const sideDockOpen = ref(false);
const activeSidePaneId = ref<string | null>(null);
const dockedBrowserTabIds = ref<string[]>([]);

function startSideDockResize(ev: PointerEvent) {
  if (ev.button !== 0 || isAndroidMobile.value) return;
  ev.preventDefault();
  isResizingSideDock.value = true;
  const startX = ev.clientX;
  const startW = sideDockWidth.value;
  const maxW = Math.max(420, Math.floor(window.innerWidth * 0.65));

  const onMove = (e: PointerEvent) => {
    const next = Math.min(maxW, Math.max(SIDE_DOCK_MIN_WIDTH, startW + (startX - e.clientX)));
    sideDockWidth.value = Math.round(next);
  };

  const onUp = () => {
    isResizingSideDock.value = false;
    window.removeEventListener('pointermove', onMove);
    window.removeEventListener('pointerup', onUp);
    window.removeEventListener('pointercancel', onUp);
    document.body.style.cursor = '';
    document.body.style.userSelect = '';
    try {
      window.localStorage.setItem(SIDE_DOCK_WIDTH_KEY, String(sideDockWidth.value));
    } catch {
      // ignore
    }
  };

  document.body.style.cursor = 'col-resize';
  document.body.style.userSelect = 'none';
  window.addEventListener('pointermove', onMove);
  window.addEventListener('pointerup', onUp);
  window.addEventListener('pointercancel', onUp);
}

function resetSideDockWidth() {
  sideDockWidth.value = SIDE_DOCK_DEFAULT_WIDTH;
  try {
    window.localStorage.setItem(SIDE_DOCK_WIDTH_KEY, String(SIDE_DOCK_DEFAULT_WIDTH));
  } catch {
    // ignore
  }
}

const sideDockPanes = computed<WorkspaceAuxPane[]>(() => {
  const panes: WorkspaceAuxPane[] = [];
  if (showNotesDrawer.value) {
    panes.push({
      id: 'notes',
      kind: 'notes',
      title: 'Spec Notes',
      subtitle: notepadSelectedPath.value,
    });
  }
  const seen = new Set<string>();
  for (const tabId of dockedBrowserTabIds.value) {
    if (tabId === selectedBrowserTabId.value) continue;
    const tab =
      projectBrowserTabs.value.find((t) => t.id === tabId) ??
      app.browserTabs.find((t) => t.id === tabId);
    if (!tab || seen.has(tab.id)) continue;
    seen.add(tab.id);
    panes.push({
      id: `browser:${tab.id}`,
      kind: 'browser',
      title: tab.title || formatBrowserHostTag(tab.url),
      subtitle: formatBrowserHostTag(tab.url),
      browserTabId: tab.id,
    });
  }
  return panes;
});

const activeSidePane = computed<WorkspaceAuxPane | null>(() => {
  const panes = sideDockPanes.value;
  if (panes.length === 0) return null;
  if (activeSidePaneId.value) {
    const match = panes.find((p) => p.id === activeSidePaneId.value);
    if (match) return match;
  }
  return panes[0];
});

const activeSideDockBrowserTab = computed<BrowserPreviewTab | null>(() => {
  const pane = activeSidePane.value;
  if (!pane || pane.kind !== 'browser' || !pane.browserTabId) return null;
  return (
    projectBrowserTabs.value.find((t) => t.id === pane.browserTabId) ??
    app.browserTabs.find((t) => t.id === pane.browserTabId) ??
    null
  );
});

const showSideDock = computed(
  () =>
    !isAndroidMobile.value &&
    sideDockOpen.value &&
    sideDockPanes.value.length > 0 &&
    !activeBrowserTab.value
);

function openNotesSidePane() {
  const wasOpen = showNotesDrawer.value;
  showNotesDrawer.value = true;
  selectedBrowserTabId.value = null;
  sideDockOpen.value = true;
  activeSidePaneId.value = 'notes';
  if (!wasOpen) {
    void loadNotepadList(true);
  }
}

function dockBrowserTab(tab: BrowserPreviewTab) {
  if (!dockedBrowserTabIds.value.includes(tab.id)) {
    dockedBrowserTabIds.value = [...dockedBrowserTabIds.value, tab.id];
  }
  selectedBrowserTabId.value = null;
  sideDockOpen.value = true;
  activeSidePaneId.value = `browser:${tab.id}`;
}

function expandSidePaneToFullStage(pane: WorkspaceAuxPane) {
  if (pane.kind === 'browser' && pane.browserTabId) {
    selectedTerminalId.value = null;
    selectedBrowserTabId.value = pane.browserTabId;
  }
}

function closeSidePane(paneId: string) {
  if (paneId === 'notes') {
    showNotesDrawer.value = false;
  } else if (paneId.startsWith('browser:')) {
    const tabId = paneId.slice('browser:'.length);
    dockedBrowserTabIds.value = dockedBrowserTabIds.value.filter((id) => id !== tabId);
    void app.closeBrowserTab(tabId);
  }
  const remaining = sideDockPanes.value.filter((p) => p.id !== paneId);
  if (remaining.length === 0) {
    sideDockOpen.value = false;
    activeSidePaneId.value = null;
  } else if (activeSidePaneId.value === paneId) {
    activeSidePaneId.value = remaining[remaining.length - 1].id;
  }
}

function closeSideDock() {
  sideDockOpen.value = false;
  showNotesDrawer.value = false;
}

function selectBrowserTab(tab: BrowserPreviewTab) {
  if (!isAndroidMobile.value) {
    // Open side-by-side next to the active session so you never lose your chat/tmux context
    dockBrowserTab(tab);
    return;
  }
  selectedTerminalId.value = null;
  selectedBrowserTabId.value = tab.id;
  if (typeof window !== 'undefined' && window.innerWidth <= 820) {
    railOpen.value = false;
  }
}

function openNewBrowserModal(prefillUrl?: string) {
  if (prefillUrl) browserUrlDraft.value = prefillUrl;
  browserTitleDraft.value = '';
  showOpenBrowserModal.value = true;
  void nextTick(() => {
    browserUrlInputRef.value?.focus();
    browserUrlInputRef.value?.select();
  });
}

async function submitNewBrowserTab() {
  const url = browserUrlDraft.value.trim();
  if (!url || openingBrowserTab.value) return;
  openingBrowserTab.value = true;
  try {
    const tab = await app.openBrowserTab({
      url,
      title: browserTitleDraft.value.trim() || undefined,
      project_id: activeProject.value?.id ?? null,
      focus: true,
    });
    if (tab) {
      dockBrowserTab(tab);
      showOpenBrowserModal.value = false;
    }
  } finally {
    openingBrowserTab.value = false;
  }
}

async function handleBrowserTabNavigate(url: string, targetTab?: BrowserPreviewTab | null) {
  const current = targetTab ?? activeBrowserTab.value ?? activeSideDockBrowserTab.value;
  if (!current) return;
  const updated = await app.openBrowserTab({
    tab_id: current.id,
    url,
    project_id: current.project_id ?? activeProject.value?.id ?? null,
    viewport:
      current.viewport === 'mobile' || current.viewport === 'tablet'
        ? current.viewport
        : 'desktop',
    focus: true,
  });
  if (updated && selectedBrowserTabId.value === current.id) {
    selectedBrowserTabId.value = updated.id;
  }
}

async function handleCloseBrowserTab(id: string) {
  dockedBrowserTabIds.value = dockedBrowserTabIds.value.filter((tid) => tid !== id);
  await app.closeBrowserTab(id);
  if (selectedBrowserTabId.value === id) {
    selectedBrowserTabId.value = null;
  }
  if (activeSidePaneId.value === `browser:${id}`) {
    const remaining = sideDockPanes.value.filter((p) => p.id !== `browser:${id}`);
    activeSidePaneId.value = remaining.length > 0 ? remaining[remaining.length - 1].id : null;
    if (remaining.length === 0) sideDockOpen.value = false;
  }
}

watch(
  () => app.pendingFocusBrowserTabId,
  (tabId) => {
    if (!tabId || isAndroidMobile.value) return;
    const tab = app.browserTabs.find((t) => t.id === tabId);
    if (!tab) return;
    if (tab.project_id && activeProject.value?.id !== tab.project_id) {
      const targetProj = app.projects.find((p) => p.id === tab.project_id);
      if (targetProj) {
        app.setActiveProject(targetProj.id);
      }
    }
    dockBrowserTab(tab);
    app.clearPendingFocusBrowserTab();
  },
  { immediate: true }
);

watch(
  () => app.browserTabs,
  (list) => {
    const validIds = new Set(list.map((t) => t.id));
    if (selectedBrowserTabId.value && !validIds.has(selectedBrowserTabId.value)) {
      selectedBrowserTabId.value = null;
    }
    if (dockedBrowserTabIds.value.some((id) => !validIds.has(id))) {
      dockedBrowserTabIds.value = dockedBrowserTabIds.value.filter((id) => validIds.has(id));
    }
  }
);

const collapsedSessionFolders = ref<Set<string>>(new Set());

function isSessionFolderExpanded(id: string): boolean {
  return !collapsedSessionFolders.value.has(id);
}

function toggleSessionFolder(id: string) {
  const next = new Set(collapsedSessionFolders.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  collapsedSessionFolders.value = next;
}

function resolveTargetKeyForHostId(rawHostId: string): string {
  if (!rawHostId || LOCAL_SESSION_HOST_IDS.has(rawHostId)) return 'local';
  if (rawHostId.startsWith('infra:') || rawHostId.startsWith('host:')) return rawHostId;
  if (app.managedInfras.some((m) => m.id === rawHostId && m.mode !== 'local_hosted')) {
    return `infra:${rawHostId}`;
  }
  return `host:${rawHostId}`;
}

function openTerminalForSessionFolder(folder: SessionVmFolder) {
  void openWorkspaceTerminalForHostId(folder.hostId, folder.name);
}

const sessionVmFolders = computed<SessionVmFolder[]>(() => {
  const folders: SessionVmFolder[] = [];
  const byHostId = new Map<string, SessionVmFolder>();

  function ensureFolder(
    hostId: string,
    name: string,
    targetKey: string,
    kind: 'vm' | 'local',
    isOffline?: boolean
  ): SessionVmFolder {
    const existing = byHostId.get(hostId);
    if (existing) return existing;
    const folder: SessionVmFolder = {
      id: targetKey,
      hostId,
      targetKey,
      name,
      kind,
      isOffline,
      sessions: [],
      terminals: [],
    };
    folders.push(folder);
    byHostId.set(hostId, folder);
    return folder;
  }

  // 1. Seed all VMs / machines already linked to the active project (shown even when empty)
  const proj = activeProject.value;
  if (proj) {
    for (const b of activeProjectInfraBindings.value) {
      if (!b.infra_id || b.infra_id === 'local-pc' || b.mode === 'local_hosted') continue;
      ensureFolder(b.infra_id, b.label, `infra:${b.infra_id}`, 'vm', b.isOffline);
    }
    if (proj.default_infra_id && proj.default_infra_id !== 'local-pc') {
      const inf = app.managedInfras.find((m) => m.id === proj.default_infra_id);
      if (inf && inf.mode !== 'local_hosted') {
        ensureFolder(
          inf.id,
          inf.name,
          `infra:${inf.id}`,
          'vm',
          !app.isInfraReachableLocally(inf) && inf.health === 'offline'
        );
      }
    }
    for (const r of proj.resources ?? []) {
      if (r.kind !== 'lock_ai_host') continue;
      const inf = app.managedInfras.find(
        (m) => m.id === r.target || m.name.toLowerCase() === r.target.toLowerCase()
      );
      if (inf && inf.id !== 'local-pc' && inf.mode !== 'local_hosted') {
        ensureFolder(
          inf.id,
          inf.name,
          `infra:${inf.id}`,
          'vm',
          !app.isInfraReachableLocally(inf) && inf.health === 'offline'
        );
        continue;
      }
      const host = app.hosts.find(
        (h) => h.id === r.target || h.name.toLowerCase() === r.target.toLowerCase()
      );
      if (host && !LOCAL_SESSION_HOST_IDS.has(host.id)) {
        ensureFolder(host.id, host.name, `host:${host.id}`, 'vm');
      }
    }
    if (proj.default_host_id && !LOCAL_SESSION_HOST_IDS.has(proj.default_host_id)) {
      const host = app.hosts.find((h) => h.id === proj.default_host_id);
      if (host) {
        ensureFolder(host.id, host.name, `host:${host.id}`, 'vm');
      }
    }
  }

  // Detect when the UI is connected to (or showing offline cached state from) a remote managed
  // machine (e.g. homelab). Sessions native to that daemon have infraId = null / hostId =
  // 'local-default', so they MUST stay under that VM/machine's folder both online AND offline,
  // while a live localhost daemon keeps its own dedicated machine folder!
  const isOfflineNow =
    isClientOffline() ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting' ||
    app.syncState === 'ambiguous_retry';
  const effectiveServerUrl = (
    isOfflineNow
      ? (!isLocalhostUrl(settings.serverUrl) && settings.serverUrl) ||
        app.lastConnectedServerUrl ||
        settings.serverUrl
      : settings.serverUrl || app.lastConnectedServerUrl
  )
    .trim()
    .replace(/\/+$/, '')
    .toLowerCase();
  const isRemoteServer = Boolean(effectiveServerUrl) && !isLocalhostUrl(effectiveServerUrl);
  let serverHostname = '';
  if (isRemoteServer) {
    try {
      serverHostname = new URL(effectiveServerUrl).hostname.toLowerCase();
    } catch {
      serverHostname = '';
    }
  }
  const localInfraUrls = [
    ...(app.localInfra?.detected_urls ?? []),
    ...(app.localInfra?.endpoints ?? []).map((e) => e.url),
    ...(app.localInfra?.peer_listener_urls ?? []),
    app.localInfra?.config?.public_url ?? '',
    app.localInfra?.tailscale?.dns_name ? `http://${app.localInfra.tailscale.dns_name}` : '',
    app.localInfra?.tailscale?.ip ? `http://${app.localInfra.tailscale.ip}` : '',
  ].filter(Boolean);
  const connectedRemoteInfra = resolveConnectedRemoteInfra({
    serverUrl: settings.serverUrl,
    lastConnectedServerUrl: app.lastConnectedServerUrl,
    lastConnectedInfraId: app.lastConnectedInfraId,
    localInfraNodeName: app.localInfra?.tailscale?.dns_name?.split('.')[0] ?? null,
    localInfraUrls,
    managedInfras: app.managedInfras,
    infraLiveEndpoints: app.infraLiveEndpoints,
    isLocalhost: isLocalhostUrl,
    isOffline: isOfflineNow,
  });

  const seededVmFolderIds = folders.filter((f) => f.kind === 'vm').map((f) => f.hostId);
  const localMachineFolderName =
    app.localInfra?.tailscale?.dns_name?.split('.')[0]?.trim() || 'Local PC';

  const ensureNativeDaemonFolder = () => {
    const fallbackVmId = resolveFallbackVmFolderId({
      connectedRemoteInfraId: connectedRemoteInfra?.id ?? null,
      seededVmFolderIds,
      projectDefaultInfraId: proj?.default_infra_id ?? null,
      isOfflineOrRemote: isOfflineNow || isRemoteServer,
      isAndroidMobile: isAndroidMobile.value,
    });
    if (fallbackVmId) {
      const existingSeeded = byHostId.get(fallbackVmId);
      if (existingSeeded) return existingSeeded;
      const inf =
        (connectedRemoteInfra && connectedRemoteInfra.id === fallbackVmId
          ? connectedRemoteInfra
          : app.managedInfras.find((m) => m.id === fallbackVmId)) ?? null;
      if (inf) {
        return ensureFolder(
          inf.id,
          inf.name,
          `infra:${inf.id}`,
          'vm',
          !app.isInfraReachableLocally(inf) && inf.health === 'offline'
        );
      }
    }
    if (isRemoteServer && serverHostname) {
      return ensureFolder('local-workspace', serverHostname, 'local', 'vm');
    }
    return ensureFolder('local-workspace', localMachineFolderName, 'local', 'local');
  };

  // 2. Group all project agentic sessions into their matching VM folder (or connected machine)
  for (const s of sessions.value) {
    const infraId = s.infraId && s.infraId !== 'local-pc' ? s.infraId : null;
    const remoteHostId =
      s.hostId && !LOCAL_SESSION_HOST_IDS.has(s.hostId) ? s.hostId : null;
    const rawVmId = infraId ?? remoteHostId;

    if (rawVmId) {
      let folder = byHostId.get(rawVmId);
      if (!folder) {
        const inf = app.managedInfras.find((m) => m.id === rawVmId);
        const host = app.hosts.find((h) => h.id === rawVmId);
        const resolvedName = inf?.name || host?.name || rawVmId;
        folder =
          folders.find((f) => f.kind === 'vm' && f.name.toLowerCase() === resolvedName.toLowerCase()) ??
          ensureFolder(
            rawVmId,
            resolvedName,
            inf && inf.mode !== 'local_hosted' ? `infra:${inf.id}` : `host:${rawVmId}`,
            'vm'
          );
      }
      folder.sessions.push(s);
    } else {
      const nativeFolder = ensureNativeDaemonFolder();
      nativeFolder.sessions.push(s);
    }
  }

  // 3. Group all active project VM & peer terminals into their matching machine folder
  const localMachineInfraId = app.localInfra?.machine_infra_id ?? null;
  for (const term of activeProjectWsTerminals.value) {
    const isLocalTerm = isNativeDaemonTerminal(term, localMachineInfraId);
    if (isLocalTerm) {
      const nativeFolder = ensureNativeDaemonFolder();
      nativeFolder.terminals.push(term);
    } else {
      let folder = byHostId.get(term.host_id);
      if (!folder) {
        const inf = app.managedInfras.find((m) => m.id === term.host_id);
        const host = app.hosts.find((h) => h.id === term.host_id);
        const resolvedName = inf?.name || host?.name || term.host_name || term.label;
        folder =
          folders.find((f) => f.kind === 'vm' && f.name.toLowerCase() === resolvedName.toLowerCase()) ??
          ensureFolder(
            term.host_id,
            resolvedName,
            inf && inf.mode !== 'local_hosted' ? `infra:${inf.id}` : `host:${term.host_id}`,
            'vm'
          );
      }
      folder.terminals.push(term);
    }
  }

  // 4. Resolve live machine-updating signals (both remote peers via auth-guarded telemetry/SSE
  //    and the local connected daemon) so Work's sessions list shows "Machine is updating"
  //    instead of silently dimming the machine as offline during an update/restart.
  const localSelfUpd = app.isLocalDaemonUpdating
    ? resolveSelfRowUpdateState({
        jobState: app.localDaemonUpdateState?.state,
        jobMessage: app.localDaemonUpdateState?.message,
        desktopUpdateInFlight: app.desktopUpdateInFlight,
      })
    : { updating: false, label: '', note: null };

  for (const folder of folders) {
    const inf = app.managedInfras.find((m) => m.id === folder.hostId) ?? null;
    const isNativeDaemonFolder =
      folder.kind === 'local' ||
      folder.hostId === 'local-workspace' ||
      Boolean(inf && app.isInfraReachableLocally(inf)) ||
      Boolean(connectedRemoteInfra && connectedRemoteInfra.id === folder.hostId);

    const remoteUpd = inf
      ? resolveInfraRowUpdateState({
          updatingEntry: app.updatingInfras[inf.id] ?? null,
          metadataUpdateState: inf.metadata?.update_state ?? null,
          metadataUpdateStartedAt: inf.metadata?.update_started_at ?? null,
          metadataUpdateMessage: inf.metadata?.update_message ?? null,
        })
      : { updating: false, label: '', note: null };

    if (remoteUpd.updating) {
      folder.isUpdating = true;
      folder.updateNote = remoteUpd.note;
      folder.isOffline = false;
    } else if (isNativeDaemonFolder && localSelfUpd.updating) {
      folder.isUpdating = true;
      folder.updateNote = localSelfUpd.note;
      folder.isOffline = false;
    }
  }

  return folders;
});

const spawnTargetOptions = computed<SpawnTargetOption[]>(() => {
  const proj = activeProject.value;
  const bindingMap = new Map((proj?.infra_bindings ?? []).map((b) => [b.infra_id, b]));
  const seenInfraIds = new Set<string>();
  const out: SpawnTargetOption[] = [];

  // Only offer the active daemon as a "Local PC" target when actually connected to localhost.
  // When pointed at a remote daemon (e.g. homelab), avoid showing a misleading "Local PC" entry
  // that would silently spawn on the remote server instead of the user's own PC!
  const serverUrlNormalized = settings.serverUrl.trim().replace(/\/+$/, '').toLowerCase();
  const isConnectedToRemoteServer =
    Boolean(serverUrlNormalized) && !isLocalhostUrl(serverUrlNormalized);
  const spawnLocalInfraUrls = [
    ...(app.localInfra?.detected_urls ?? []),
    ...(app.localInfra?.endpoints ?? []).map((e) => e.url),
    ...(app.localInfra?.peer_listener_urls ?? []),
    app.localInfra?.config?.public_url ?? '',
    app.localInfra?.tailscale?.dns_name ? `http://${app.localInfra.tailscale.dns_name}` : '',
    app.localInfra?.tailscale?.ip ? `http://${app.localInfra.tailscale.ip}` : '',
  ].filter(Boolean);
  const connectedRemoteForSpawn = resolveConnectedRemoteInfra({
    serverUrl: settings.serverUrl,
    lastConnectedServerUrl: app.lastConnectedServerUrl,
    lastConnectedInfraId: app.lastConnectedInfraId,
    localInfraNodeName: app.localInfra?.tailscale?.dns_name?.split('.')[0] ?? null,
    localInfraUrls: spawnLocalInfraUrls,
    managedInfras: app.managedInfras,
    infraLiveEndpoints: app.infraLiveEndpoints,
    isLocalhost: isLocalhostUrl,
    isOffline: false,
  });
  const serverMatchesManagedInfra =
    Boolean(connectedRemoteForSpawn) ||
    app.managedInfras.some(
      (m) =>
        m.mode !== 'local_hosted' &&
        m.id !== 'local-pc' &&
        (m.endpoint.trim().replace(/\/+$/, '').toLowerCase() === serverUrlNormalized ||
          (m.endpoints ?? []).some(
            (e) => e.url.trim().replace(/\/+$/, '').toLowerCase() === serverUrlNormalized
          ))
    );
  const localCoreCanHost = canCoreHostLocalSessions({
    daemonClientOnly: app.daemonClientOnly,
    canHostLocalSessions: app.canHostLocalSessions,
    isAndroid: isAndroidMobile.value,
  });
  const showLocalDaemonTarget = localCoreCanHost && !isConnectedToRemoteServer;
  const showSwitchToLocalTarget =
    isTauriRuntime() && localCoreCanHost && isConnectedToRemoteServer;
  const showUnlistedRemoteHostTarget =
    isConnectedToRemoteServer &&
    !serverMatchesManagedInfra &&
    (!isAndroidMobile.value || (app.syncState === 'live_sse' && Boolean(hostEnv.value?.daemon_os)));

  if (showLocalDaemonTarget || showUnlistedRemoteHostTarget) {
    const localMachineLabel =
      app.localInfra?.tailscale?.dns_name?.split('.')[0]?.trim() || 'Local PC';
    const remoteHostLabel = shortHostFromEndpoint(settings.serverUrl) || 'Host Daemon';
    const localDetail = isConnectedToRemoteServer
      ? 'Connected Daemon'
      : hostEnv.value?.daemon_os === 'wsl'
        ? `WSL${hostEnv.value.current_wsl_distro ? ` · ${hostEnv.value.current_wsl_distro}` : ''}`
        : hostEnv.value?.daemon_os === 'windows'
          ? 'Windows'
          : hostEnv.value?.daemon_os === 'macos'
            ? 'macOS'
            : 'Local Daemon';
    out.push({
      key: 'local',
      kind: 'local',
      targetRole: 'local',
      id: 'local-pc',
      label: isConnectedToRemoteServer ? remoteHostLabel : localMachineLabel,
      detail: localDetail,
      isOffline: false,
      isDefault:
        !isAndroidMobile.value &&
        !isConnectedToRemoteServer &&
        (!proj?.default_infra_id || proj.default_infra_id === 'local-pc'),
    });
  }

  if (showSwitchToLocalTarget) {
    out.push({
      key: 'switch-local',
      kind: 'local',
      targetRole: 'local',
      id: 'local-pc',
      label: 'This Machine',
      detail: 'Local Daemon (127.0.0.1:8420)',
      isOffline: false,
      isDefault: false,
    });
  }

  const { items: remoteCandidateInfras, droppedIds: dedupedInfraIds } =
    dedupeManagedInfrasWithAliases(
      app.managedInfras.filter((inf) => {
        if (inf.mode === 'local_hosted' || inf.id === 'local-pc') return false;
        if (!isConnectedToRemoteServer && isSelfDesktopMachineInfra(inf, app.localInfra)) {
          seenInfraIds.add(inf.id);
          return false;
        }
        return true;
      }),
      app.infraLiveEndpoints
    );
  for (const droppedId of dedupedInfraIds) {
    seenInfraIds.add(droppedId);
  }

  for (const inf of remoteCandidateInfras) {
    seenInfraIds.add(inf.id);
    const b = bindingMap.get(inf.id);
    const liveEp = app.infraLiveEndpoints[inf.id];
    const locallyOnline = app.isInfraReachableLocally(inf);
    const preferredEpUrl =
      liveEp?.online
        ? liveEp.url
        : isAndroidMobile.value || inf.auth_mode === 'oidc'
          ? inf.endpoints?.find((e) => e.kind === 'tailscale' || e.kind === 'netbird')?.url ?? inf.endpoint
          : inf.endpoint;
    const hostHint = shortHostFromEndpoint(preferredEpUrl);
    const healthLabel = liveEp?.online
      ? liveEp.latencyMs > 0
        ? `${liveEp.kind} · ${liveEp.latencyMs}ms`
        : liveEp.kind
      : locallyOnline
        ? 'connected'
        : inf.health === 'offline'
          ? 'offline'
          : inf.health || 'online';
    const isVmOrchestrator = Boolean(
      (inf.allocation_mode && inf.allocation_mode !== 'shared_host') ||
      (inf.drivers ?? []).some((d) =>
        ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(d.trim().toLowerCase())
      )
    );
    const preferredLabel =
      (b?.label && !isRawIpOrUrlName(b.label) ? b.label : null) ||
      inf.name ||
      b?.label ||
      inf.id;
    out.push({
      key: `infra:${inf.id}`,
      kind: 'infra',
      targetRole: isVmOrchestrator ? 'vm_orchestrator' : 'direct_machine',
      id: inf.id,
      label: preferredLabel,
      detail: hostHint ? `${hostHint} · ${healthLabel}` : healthLabel,
      isOffline: !locallyOnline && inf.health === 'offline',
      isDefault: proj?.default_infra_id === inf.id,
      allocationMode: inf.allocation_mode,
    });
  }

  // Include any project-bound infra IDs not yet in managedInfras
  for (const b of proj?.infra_bindings ?? []) {
    if (b.infra_id === 'local-pc' || seenInfraIds.has(b.infra_id)) continue;
    seenInfraIds.add(b.infra_id);
    out.push({
      key: `infra:${b.infra_id}`,
      kind: 'infra',
      targetRole: 'direct_machine',
      id: b.infra_id,
      label: b.label || b.infra_id,
      detail: 'bound machine',
      isOffline: false,
      isDefault: proj?.default_infra_id === b.infra_id,
    });
  }

  // Include registered non-local compute Hosts / VMs (Proxmox, Docker, SSH, AWS, GCP, etc.).
  // Local cross-boundary sub-environments (WSL distros, Windows host interop) are grouped under
  // "Local PC" via the Windows/WSL execution toggle rather than listed as separate computers.
  const seenHostIds = new Set<string>(seenInfraIds);
  for (const vm of spawnProjectVms.value) {
    if (isLocalSubEnvironmentHost(vm) || seenHostIds.has(vm.host_id)) continue;
    seenHostIds.add(vm.host_id);
    const prov = String(vm.provider);
    const isOrch = ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(prov.trim().toLowerCase());
    out.push({
      key: `host:${vm.host_id}`,
      kind: 'host',
      targetRole: isOrch ? 'vm_orchestrator' : 'direct_machine',
      id: vm.host_id,
      label: vm.name,
      detail: vm.ssh_target ? `${prov} · ${vm.ssh_target}` : prov,
      isOffline: false,
      isDefault: proj?.default_host_id === vm.host_id,
    });
  }
  for (const h of dedupeLegacyHostsAgainstInfras(app.hosts, app.managedInfras)) {
    if (isLocalSubEnvironmentHost(h) || seenHostIds.has(h.id)) continue;
    seenHostIds.add(h.id);
    const prov = String(h.provider);
    const isOrch =
      ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(prov.trim().toLowerCase()) ||
      ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(String(h.default_driver || '').trim().toLowerCase());
    out.push({
      key: `host:${h.id}`,
      kind: 'host',
      targetRole: isOrch ? 'vm_orchestrator' : 'direct_machine',
      id: h.id,
      label: h.name,
      detail: `${prov} · ${h.default_driver}`,
      isOffline: false,
      isDefault: proj?.default_host_id === h.id,
    });
  }

  // On Android, if no target is marked default yet, mark the first remote Infra/Host as default
  if (isAndroidMobile.value && out.length > 0 && !out.some((o) => o.isDefault)) {
    const firstOnline = out.find((o) => !o.isOffline) ?? out[0];
    firstOnline.isDefault = true;
  }

  if (out.length === 0) {
    out.push({
      key: 'none',
      kind: 'infra',
      targetRole: 'direct_machine',
      id: '',
      label: 'No Machine Host',
      detail: 'Add a Machine in Settings → Machines',
      isOffline: true,
      isDefault: true,
    });
  }

  return out;
});

const selectedSpawnTarget = computed<SpawnTargetOption>(() => {
  return (
    spawnTargetOptions.value.find((t) => t.key === spawnForm.target_key) ??
    spawnTargetOptions.value.find((t) => t.isDefault) ??
    spawnTargetOptions.value[0]
  );
});

watch(
  spawnTargetOptions,
  (opts) => {
    if (opts.length === 0) return;
    if (!opts.some((t) => t.key === spawnForm.target_key)) {
      const next = opts.find((t) => t.isDefault) ?? opts[0];
      spawnForm.target_key = next.key;
      spawnForm.infra_id = next.kind === 'infra' ? next.id : '';
    }
  },
  { immediate: true }
);

const SHARED_HOST_SANDBOX_IDS = new Set([
  '',
  'host-default',
  'shared',
  'shared-host',
  'shared_host',
  'host',
  'direct',
  'local',
  'default',
]);

function isSharedHostSandboxId(sb?: string | null): boolean {
  const norm = (sb ?? '').trim().toLowerCase();
  return SHARED_HOST_SANDBOX_IDS.has(norm);
}

interface SpawnVmOption {
  id: string;
  name: string;
  meta: string;
  agents: Array<{ id: string; name: string; runtime: string; status: string }>;
}

const selectedSpawnUsesSharedHostDefault = computed<boolean>(() => {
  const mode = (selectedSpawnTarget.value.allocationMode || '').toLowerCase();
  return !mode || mode === 'shared_host' || mode === 'host' || mode === 'direct';
});

// Isolated only delivers its sandbox promise when the session gets its own VM; warn instead of
// silently pretending a shared-host target is locked down.
const securityProfileSandboxCaveat = computed<string | null>(() => {
  if (!selectedSecurityProfile.value.needsSandbox) return null;
  const target = selectedSpawnTarget.value;
  if (target.kind === 'local') {
    return 'Runs directly on this machine — no VM isolation here.';
  }
  const landsOnSharedHost =
    spawnForm.sandbox_id === 'host-default' ||
    (spawnForm.sandbox_id === '' && selectedSpawnUsesSharedHostDefault.value);
  return landsOnSharedHost
    ? `Runs directly on ${target.label} — pick a VM above for real isolation.`
    : null;
});

const spawnTargetAgents = computed(() => {
  const target = selectedSpawnTarget.value;
  if (target.kind === 'local') return [];
  return app.agents.filter(
    (a) =>
      (target.kind === 'infra' && a.infra_id === target.id) ||
      (target.kind === 'host' && a.host_id === target.id)
  );
});

function isSharedHostInfraEnv(env: {
  id?: string;
  agent_id?: string;
  driver?: string;
  allocation_mode?: string;
}): boolean {
  const drv = (env.driver || '').trim().toLowerCase();
  const mode = (env.allocation_mode || '').trim().toLowerCase();
  if (isSharedHostSandboxId(env.id)) return true;
  if (drv === 'local' || mode === 'shared_host' || mode === 'host' || mode === 'direct') {
    return true;
  }
  return false;
}

const spawnSharedHostAgents = computed(() => {
  const realEnvIds = new Set(
    spawnInfraEnvs.value.filter((e) => !isSharedHostInfraEnv(e)).map((e) => e.id).filter(Boolean)
  );
  const byId = new Map<string, { id: string; name: string; runtime: string; status: string }>();

  for (const a of spawnTargetAgents.value) {
    const sb = (a.environment_id || a.sandbox_id || '').trim();
    const onSharedHost =
      isSharedHostSandboxId(sb) ||
      (selectedSpawnTarget.value.kind === 'infra' && realEnvIds.size > 0 && !realEnvIds.has(sb)) ||
      (selectedSpawnTarget.value.kind === 'infra' &&
        selectedSpawnUsesSharedHostDefault.value &&
        realEnvIds.size === 0);
    if (!onSharedHost) continue;
    byId.set(a.entity_id, {
      id: a.entity_id,
      name: a.name || a.clawtree_session || a.entity_id,
      runtime: formatKind(a.runtime),
      status: a.status,
    });
  }

  // Also include shared-host sessions returned directly by /infra/v1/environments
  for (const env of spawnInfraEnvs.value) {
    if (!isSharedHostInfraEnv(env)) continue;
    const aid = (env.agent_id || env.id || '').trim();
    if (!aid || byId.has(aid)) continue;
    byId.set(aid, {
      id: aid,
      name: env.name || aid,
      runtime: env.driver && env.driver !== 'local' ? env.driver : 'session',
      status: env.status || 'idle',
    });
  }

  return Array.from(byId.values());
});

const spawnSubVmOptions = computed<SpawnVmOption[]>(() => {
  const target = selectedSpawnTarget.value;
  if (target.kind === 'local') return [];

  const byId = new Map<string, SpawnVmOption>();

  if (target.kind === 'infra') {
    for (const env of spawnInfraEnvs.value) {
      if (!env.id || isSharedHostInfraEnv(env) || byId.has(env.id)) continue;
      const metaParts: string[] = [];
      if (env.driver) metaParts.push(env.driver);
      if (env.status) metaParts.push(env.status);
      byId.set(env.id, {
        id: env.id,
        name: env.name || env.id,
        meta: metaParts.join(' · '),
        agents: [],
      });
    }
  }

  // Only include non-host VMs from project VM metadata when not a pure shared-host infra
  const vmMatch = spawnProjectVms.value.find((v) => v.host_id === target.id);
  for (const sb of vmMatch?.sandbox_ids ?? []) {
    const clean = (sb || '').trim();
    if (!clean || isSharedHostSandboxId(clean) || byId.has(clean)) continue;
    if (target.kind === 'infra' && selectedSpawnUsesSharedHostDefault.value && byId.size === 0) {
      continue;
    }
    byId.set(clean, { id: clean, name: clean, meta: '', agents: [] });
  }

  // Attach running agents to their matching VM bucket (deduplicated per VM!)
  for (const a of spawnTargetAgents.value) {
    const sb = (a.environment_id || a.sandbox_id || '').trim();
    if (!sb || isSharedHostSandboxId(sb)) continue;
    const entry = byId.get(sb);
    if (entry) {
      entry.agents.push({
        id: a.entity_id,
        name: a.name || a.clawtree_session || a.entity_id,
        runtime: formatKind(a.runtime),
        status: a.status,
      });
    }
  }

  return Array.from(byId.values());
});

const showRunInPicker = ref(false);
const runInPickerRef = ref<HTMLElement | null>(null);

function handleRunInPickerOutside(ev: PointerEvent) {
  if (!showRunInPicker.value) return;
  const target = ev.target as Node | null;
  if (runInPickerRef.value && target && runInPickerRef.value.contains(target)) return;
  showRunInPicker.value = false;
}

watch(showRunInPicker, (open) => {
  if (typeof window === 'undefined') return;
  if (open) {
    window.addEventListener('pointerdown', handleRunInPickerOutside, true);
  } else {
    window.removeEventListener('pointerdown', handleRunInPickerOutside, true);
  }
});

onUnmounted(() => {
  if (typeof window === 'undefined') return;
  window.removeEventListener('pointerdown', handleRunInPickerOutside, true);
});

watch(
  () => [spawnForm.target_key, spawnForm.sandbox_id, showSpawnModal.value],
  () => {
    showRunInPicker.value = false;
  }
);

const selectedRunInLabel = computed<string>(() => {
  const target = selectedSpawnTarget.value;
  const sb = spawnForm.sandbox_id;
  if (!sb) {
    return selectedSpawnUsesSharedHostDefault.value
      ? `${target.label} (Host)`
      : 'New isolated VM (auto)';
  }
  if (sb === 'host-default') {
    return `${target.label} (Host)`;
  }
  return spawnSubVmOptions.value.find((e) => e.id === sb)?.name ?? sb;
});

function pickRunInOption(val: string) {
  spawnForm.sandbox_id = val;
  showRunInPicker.value = false;
}

const selectedRunInAgents = computed(() => {
  const target = selectedSpawnTarget.value;
  if (target.kind !== 'infra' && target.kind !== 'host') return [];
  const sb = spawnForm.sandbox_id;
  if (!sb) {
    return selectedSpawnUsesSharedHostDefault.value ? spawnSharedHostAgents.value : [];
  }
  if (sb === 'host-default') {
    return spawnSharedHostAgents.value;
  }
  return spawnSubVmOptions.value.find((e) => e.id === sb)?.agents ?? [];
});

async function loadSpawnInfraEnvs(infraId: string) {
  if (!infraId || infraId === 'local-pc') {
    spawnInfraEnvs.value = [];
    spawnInfraEnvsWarning.value = null;
    return;
  }
  loadingSpawnInfraEnvs.value = true;
  spawnInfraEnvsWarning.value = null;
  try {
    const res = await app.listInfraEnvironments(infraId);
    // Ignore stale response if user already switched targets
    if (selectedSpawnTarget.value.kind !== 'infra' || selectedSpawnTarget.value.id !== infraId) {
      return;
    }
    spawnInfraEnvs.value = res.environments ?? [];
    spawnInfraEnvsWarning.value = res.warning ?? null;
  } catch (err) {
    if (selectedSpawnTarget.value.kind === 'infra' && selectedSpawnTarget.value.id === infraId) {
      spawnInfraEnvs.value = [];
      spawnInfraEnvsWarning.value = err instanceof Error ? err.message : String(err);
    }
  } finally {
    loadingSpawnInfraEnvs.value = false;
  }
}

const spawnSeedManuallyEdited = ref(false);

function isLocalPcPath(p?: string | null): boolean {
  const s = (p ?? '').trim();
  if (!s) return false;
  return s.startsWith('/mnt/') || /^[a-zA-Z]:[\\/]/.test(s);
}

function isRemoteRepoUrl(p?: string | null): boolean {
  const s = (p ?? '').trim();
  return (
    s.startsWith('http://') ||
    s.startsWith('https://') ||
    s.startsWith('ssh://') ||
    s.startsWith('git@')
  );
}

const activeProjectRemoteRepoUrl = computed<string>(() => {
  const proj = activeProject.value;
  if (!proj) return '';
  const metaUrl = proj.metadata?.git_remote_url?.trim();
  if (metaUrl && isRemoteRepoUrl(metaUrl)) return metaUrl;
  const repoRes = projectResources.value.find(
    (r) => isRepoResource(r.kind) && isRemoteRepoUrl(r.target)
  );
  return repoRes?.target?.trim() ?? '';
});

function resolveDefaultWorkspaceSeedForTarget(
  target: SpawnTargetOption,
  seedOverride?: string
): string {
  const proj = activeProject.value;
  const trimmedOverride = (seedOverride ?? '').trim();
  if (target.kind === 'local') {
    if (trimmedOverride) return trimmedOverride;
    const firstRepo = projectResources.value.find((r) => isRepoResource(r.kind));
    return proj?.workspace_seed?.trim() || firstRepo?.target?.trim() || '';
  }

  // Remote VM / Infra target: NEVER default to a local-PC-only path (e.g. /mnt/m/... or M:\...)
  if (trimmedOverride && !isLocalPcPath(trimmedOverride)) {
    return trimmedOverride;
  }
  if (target.kind === 'infra') {
    const bindingPath = proj?.infra_bindings
      ?.find((b) => b.infra_id === target.id)
      ?.workspace_path?.trim();
    if (bindingPath) return bindingPath;
  }
  if (activeProjectRemoteRepoUrl.value) {
    return activeProjectRemoteRepoUrl.value;
  }
  const projSeed = proj?.workspace_seed?.trim() ?? '';
  if (projSeed && isRemoteRepoUrl(projSeed)) {
    return projSeed;
  }
  return '';
}

const spawnSeedLooksLocalOnRemote = computed(() => {
  if (selectedSpawnTarget.value.kind === 'local') return false;
  return isLocalPcPath(spawnForm.workspace_seed);
});

const spawnSeedShortLabel = computed(() => {
  const s = spawnForm.workspace_seed.trim();
  if (!s) return '';
  if (isRemoteRepoUrl(s)) {
    return s.replace(/^https?:\/\/[^/]+\//, '').replace(/^git@[^:]+:/, '');
  }
  const parts = s.replace(/\\/g, '/').split('/').filter(Boolean);
  return parts.length > 2 ? `…/${parts.slice(-2).join('/')}` : s;
});

watch(
  () => spawnForm.target_key,
  (nextKey) => {
    spawnForm.sandbox_id = '';
    if (nextKey.startsWith('infra:')) {
      const infraId = nextKey.slice('infra:'.length);
      spawnForm.infra_id = infraId;
      void loadSpawnInfraEnvs(infraId);
    } else {
      spawnForm.infra_id = '';
      spawnInfraEnvs.value = [];
      spawnInfraEnvsWarning.value = null;
    }

    const nextTarget =
      spawnTargetOptions.value.find((t) => t.key === nextKey) ?? spawnTargetOptions.value[0];
    if (
      !spawnSeedManuallyEdited.value ||
      (nextTarget.kind !== 'local' && isLocalPcPath(spawnForm.workspace_seed))
    ) {
      spawnForm.workspace_seed = resolveDefaultWorkspaceSeedForTarget(nextTarget);
      spawnSeedManuallyEdited.value = false;
    }
  }
);

const activeSessionOfflineInfra = computed(() => {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return null;
  const agent = app.agents.find((a) => a.entity_id === entityId);
  if (!agent?.infra_id) return null;
  const inf = app.managedInfras.find((m) => m.id === agent.infra_id);
  if (
    inf &&
    inf.mode !== 'local_hosted' &&
    inf.health === 'offline' &&
    !app.isInfraReachableLocally(inf)
  ) {
    return inf;
  }
  return null;
});

const healthyFallbackInfra = computed(() => {
  return activeProjectInfraBindings.value.find((b) => !b.isOffline) ?? null;
});

const selectedSpawnInfraOffline = computed(() => {
  const t = selectedSpawnTarget.value;
  if (t.kind !== 'infra' || !t.isOffline) return null;
  return { infra_id: t.id, label: t.label };
});

const probingOfflineInfra = ref(false);
async function retryOfflineInfraProbe(infraId: string) {
  if (probingOfflineInfra.value) return;
  probingOfflineInfra.value = true;
  try {
    await app.probeManagedInfra(infraId);
    if (selectedSpawnTarget.value.kind === 'infra' && selectedSpawnTarget.value.id === infraId) {
      void loadSpawnInfraEnvs(infraId);
    }
  } finally {
    probingOfflineInfra.value = false;
  }
}

function openSpawnModalOnInfra(infraId: string) {
  openSpawnModal();
  if (infraId && infraId !== 'local-pc') {
    spawnForm.target_key = `infra:${infraId}`;
    spawnForm.infra_id = infraId;
  } else {
    spawnForm.target_key = 'local';
    spawnForm.infra_id = '';
  }
}

const SPAWN_AGENT_OPTIONS: Array<{
  id: 'agy' | 'claude' | 'codex' | 'custom';
  title: string;
  accent: 'blue' | 'amber' | 'emerald' | 'muted';
}> = [
  { id: 'agy', title: 'Gemini AGY', accent: 'blue' },
  { id: 'claude', title: 'Claude Code', accent: 'amber' },
  { id: 'codex', title: 'Codex', accent: 'emerald' },
  { id: 'custom', title: 'Custom Shell', accent: 'muted' },
];

const selectedSpawnRuntimeTitle = computed(
  () => SPAWN_AGENT_OPTIONS.find((o) => o.id === selectedSpawnRuntime.value)?.title ?? 'Session'
);

const spawnRuntimeAvailabilityMap = computed<Record<SpawnRuntimeId, SpawnRuntimeAvailability>>(() => {
  const target = selectedSpawnTarget.value;
  const targetOffline = Boolean(selectedSpawnInfraOffline.value) || Boolean(target.isOffline);
  const base = {
    targetKind: target.kind,
    targetId: target.id,
    targetLabel: target.label,
    targetOffline,
    executionTarget: spawnForm.execution_target,
    localIntegrations: app.integrations,
    peerIntegrationsByInfra: app.peerIntegrationsByInfra,
    hostEnv: hostEnv.value,
  };
  return {
    agy: evaluateSpawnRuntimeAvailability({ ...base, runtime: 'agy' }),
    claude: evaluateSpawnRuntimeAvailability({ ...base, runtime: 'claude' }),
    codex: evaluateSpawnRuntimeAvailability({ ...base, runtime: 'codex' }),
    custom: evaluateSpawnRuntimeAvailability({ ...base, runtime: 'custom' }),
  };
});

const selectedSpawnRuntimeAvailability = computed<SpawnRuntimeAvailability>(
  () => spawnRuntimeAvailabilityMap.value[selectedSpawnRuntime.value]
);

watch(
  () => [spawnForm.target_key, spawnForm.execution_target, showSpawnModal.value] as const,
  ([, , open]) => {
    if (!open) return;
    selectedSpawnRuntime.value = pickPreferredEnabledRuntime(
      selectedSpawnRuntime.value,
      spawnRuntimeAvailabilityMap.value
    );
  }
);

function openSpawnRuntimeSignIn(avail: SpawnRuntimeAvailability) {
  showSpawnModal.value = false;
  if (avail.providerKey && selectedSpawnTarget.value.kind === 'local') {
    void router.push({ path: '/integrations', query: { login: avail.providerKey } });
  } else {
    void router.push({ path: '/integrations' });
  }
}

function switchSpawnTargetToWsl() {
  spawnForm.execution_target = 'wsl';
  if (!spawnForm.execution_distro && usableWslDistros.value.length > 0) {
    spawnForm.execution_distro = usableWslDistros.value[0];
  }
}

function handleSpawnPrimaryAction() {
  const avail = selectedSpawnRuntimeAvailability.value;
  if (avail.enabled) {
    void spawnWithRuntime(selectedSpawnRuntime.value);
    return;
  }
  if (avail.switchToWslHint) {
    switchSpawnTargetToWsl();
    return;
  }
  if (avail.canSignIn) {
    openSpawnRuntimeSignIn(avail);
  }
}

// One-line digest of everything tucked behind "More options"
const spawnOptionsSummary = computed(() => {
  const parts: string[] = [];
  if (spawnForm.name.trim()) parts.push(spawnForm.name.trim());
  if (spawnForm.worktree_choice === 'shared') {
    parts.push('shared folder');
  } else if (spawnForm.worktree_choice.startsWith('agent:')) {
    const peerId = spawnForm.worktree_choice.slice('agent:'.length);
    const peer = app.agents.find((a) => a.entity_id === peerId);
    parts.push(`shared w/ ${peer?.name || peerId.slice(0, 8)}`);
  } else {
    parts.push('own worktree');
  }
  if (spawnSeedShortLabel.value) parts.push(spawnSeedShortLabel.value);
  if (spawnForm.initial_prompt.trim()) parts.push('prompt');
  if (settings.useAcpMode) parts.push('acp');
  return parts.join(' · ');
});

const shareableWorktreeSessions = computed(() => {
  const pid = activeProject.value?.id;
  return app.agents.filter(
    (a) => (!pid || a.project_id === pid) && Boolean(a.worktree_path)
  );
});

const activeSessionWorktreeInfo = computed<{
  branch: string;
  path: string;
  shared: boolean;
} | null>(() => {
  const eid = activeSession.value?.entityId;
  if (!eid) return null;
  const spec = app.agents.find((a) => a.entity_id === eid);
  if (!spec?.worktree_path && !spec?.worktree_branch) return null;
  return {
    branch: spec.worktree_branch || 'worktree',
    path: spec.worktree_path || '',
    shared: spec.worktree_mode === 'shared',
  };
});

function integrationsForRuntime(rt: 'agy' | 'claude' | 'codex' | 'custom') {
  return app.connectedIntegrations.filter((i) => {
    const p = formatKind(i.provider);
    if (rt === 'claude') return p === 'anthropic' || i.supported_runtimes.includes('claude');
    if (rt === 'agy') return p === 'gemini' || i.supported_runtimes.includes('agy');
    if (rt === 'codex') return p === 'openai' || i.supported_runtimes.includes('codex');
    return true;
  });
}

const allAiConnectedIntegrations = computed(() =>
  app.connectedIntegrations.filter((i) => {
    const p = formatKind(i.provider);
    return p === 'anthropic' || p === 'gemini' || p === 'openai' || i.supported_runtimes.length > 0;
  })
);

function existingProjectSessionNames(): string[] {
  const pid = activeProject.value?.id ?? null;
  const names: string[] = [];
  for (const s of sessions.value) {
    if (s.label) names.push(s.label);
  }
  for (const a of app.agents) {
    if (deletingAgentIds.value.has(a.entity_id)) continue;
    if (pid && a.project_id !== pid) continue;
    if (a.name) names.push(a.name);
  }
  return names;
}

function nextDefaultSessionName(): string {
  return nextIncrementedSessionName(
    activeProject.value?.name,
    existingProjectSessionNames(),
    'session'
  );
}

/**
 * Populate `spawnForm` with the defaults a new session would start from: last-used agent and
 * security profile, the project's preferred machine, and a workspace seed resolved for it.
 *
 * Split out of `openSpawnModal` so a keyboard quick-spawn can reuse exactly the same resolution
 * without ever showing the panel — that one-keypress path is the whole point.
 */
function prepareSpawnDefaults(seedOverride?: string, targetKeyOverride?: string) {
  spawnForm.name = nextDefaultSessionName();
  spawnForm.role = 'worker';
  spawnForm.integration_id = '';
  spawnForm.sandbox_id = '';
  spawnSeedManuallyEdited.value = false;

  const preferredDefault = activeProject.value?.default_infra_id ?? '';
  const preferredHost = activeProject.value?.default_host_id ?? '';
  const defaultBinding = activeProjectInfraBindings.value.find((b) => b.infra_id === preferredDefault);
  const firstHealthyBinding = activeProjectInfraBindings.value.find((b) => !b.isOffline);
  const linkedResourceInfra = activeProject.value?.resources
    ?.filter((r) => r.kind === 'lock_ai_host')
    .map((r) =>
      app.managedInfras.find(
        (m) => m.id === r.target || m.name.toLowerCase() === r.target.toLowerCase()
      )
    )
    .find((m) => Boolean(m && m.mode !== 'local_hosted' && m.health !== 'offline'));
  const firstRemoteInfra = app.managedInfras.find(
    (m) => m.mode !== 'local_hosted' && m.id !== 'local-pc' && m.health !== 'offline'
  ) ?? app.managedInfras.find((m) => m.mode !== 'local_hosted' && m.id !== 'local-pc');

  const defaultInfraId =
    (defaultBinding && !defaultBinding.isOffline ? defaultBinding.infra_id : null) ??
    firstHealthyBinding?.infra_id ??
    (preferredDefault && preferredDefault !== 'local-pc' ? preferredDefault : null) ??
    (isAndroidMobile.value ? linkedResourceInfra?.id ?? firstRemoteInfra?.id ?? null : null) ??
    '';

  const resolvedDefaultInfraId = (() => {
    if (!defaultInfraId || defaultInfraId === 'local-pc') return '';
    const match = app.managedInfras.find((m) => m.id === defaultInfraId);
    if (match && isSelfDesktopMachineInfra(match, app.localInfra)) return '';
    return defaultInfraId;
  })();

  let preselectWslDistro = '';
  if (targetKeyOverride) {
    spawnForm.target_key = targetKeyOverride;
    if (targetKeyOverride.startsWith('infra:')) {
      const infId = targetKeyOverride.slice('infra:'.length);
      spawnForm.infra_id = infId;
      void loadSpawnInfraEnvs(infId);
    } else {
      spawnForm.infra_id = '';
    }
  } else if (resolvedDefaultInfraId) {
    spawnForm.target_key = `infra:${resolvedDefaultInfraId}`;
    spawnForm.infra_id = resolvedDefaultInfraId;
    void loadSpawnInfraEnvs(resolvedDefaultInfraId);
  } else if (preferredHost && isLocalSubEnvironmentHost({ id: preferredHost })) {
    spawnForm.target_key = 'local';
    spawnForm.infra_id = '';
    if (preferredHost.toLowerCase().startsWith('wsl-')) {
      const rawDistro = preferredHost.slice('wsl-'.length).toLowerCase();
      preselectWslDistro =
        usableWslDistros.value.find((d) => d.toLowerCase() === rawDistro) ??
        usableWslDistros.value[0] ??
        '';
    }
  } else if (preferredHost) {
    spawnForm.target_key = `host:${preferredHost}`;
    spawnForm.infra_id = '';
  } else if (isAndroidMobile.value) {
    const fallbackOpt = spawnTargetOptions.value[0];
    spawnForm.target_key = fallbackOpt?.key ?? 'none';
    spawnForm.infra_id = fallbackOpt?.kind === 'infra' ? fallbackOpt.id : '';
    if (fallbackOpt?.kind === 'infra' && fallbackOpt.id) {
      void loadSpawnInfraEnvs(fallbackOpt.id);
    }
  } else {
    spawnForm.target_key = 'local';
    spawnForm.infra_id = '';
  }

  // Always snap `spawnForm.target_key` onto a valid rendered `<option>` so the Host <select>
  // is never blank when a stored default refers to a removed, deduplicated, or local-only host.
  const initialTarget =
    spawnTargetOptions.value.find((t) => t.key === spawnForm.target_key) ??
    spawnTargetOptions.value.find((t) => t.isDefault) ??
    spawnTargetOptions.value[0];
  if (initialTarget && spawnForm.target_key !== initialTarget.key) {
    spawnForm.target_key = initialTarget.key;
    spawnForm.infra_id = initialTarget.kind === 'infra' ? initialTarget.id : '';
    if (initialTarget.kind === 'infra' && initialTarget.id) {
      void loadSpawnInfraEnvs(initialTarget.id);
    }
  }
  spawnForm.workspace_seed = resolveDefaultWorkspaceSeedForTarget(initialTarget, seedOverride);

  spawnForm.initial_prompt = '';
  spawnForm.customRuntime = '';
  spawnForm.security_profile = loadPreferredSecurityProfile();
  // Reset alongside the other per-spawn fields (#39 added it but left it out). It is held only
  // in memory with no preference key behind it, so without this a one-off "shared" pick in the
  // panel silently carried into the next spawn — including a keyboard one, where there is no UI
  // to notice it in.
  spawnForm.worktree_choice = 'isolated';
  spawnForm.execution_target = preselectWslDistro ? 'wsl' : 'native';
  spawnForm.execution_distro = preselectWslDistro || usableWslDistros.value[0] || '';
  if (!hostEnv.value) {
    void app.refreshHostEnvironments();
  }
  if (activeProject.value?.id) {
    const pid = activeProject.value.id;
    void app
      .listProjectVms(pid)
      .then((list) => {
        if (activeProject.value?.id === pid) {
          spawnProjectVms.value = list;
        }
      })
      .catch(() => {});
  } else {
    spawnProjectVms.value = [];
  }
  showSpawnOptions.value = false;
  spawningRuntime.value = null;
}

function openSpawnModal(seedOverride?: string, targetKeyOverride?: string) {
  prepareSpawnDefaults(seedOverride, targetKeyOverride);
  void app.refreshIntegrations().catch(() => {});
  selectedSpawnRuntime.value = pickPreferredEnabledRuntime(
    selectedSpawnRuntime.value,
    spawnRuntimeAvailabilityMap.value
  );
  showSpawnModal.value = true;
}

/**
 * Start a session in one keypress, with no panel: last-used machine and security profile,
 * chosen agent, go. `spicy` overrides the profile for the throwaway-sandbox case.
 *
 * Deliberately does not touch the stored security preference — a one-off Spicy run should not
 * silently become the default for every session you start afterwards.
 */
async function quickSpawn(rt: 'agy' | 'claude' | 'codex' | 'custom', spicy = false) {
  if (spawningRuntime.value) return;
  prepareSpawnDefaults();
  selectedSpawnRuntime.value = rt;
  // Passed as an override rather than written into `spawnForm`: that field is watched and
  // persisted to localStorage on change, so assigning 'spicy' there would save it as the new
  // default the moment it was set. Restoring it afterwards is not enough — if WorkView unmounts
  // mid-spawn (navigate away right after pressing the key) the restoring write never runs and
  // every later session silently starts unrestricted.
  await spawnWithRuntime(rt, spicy ? 'spicy' : undefined);
}

/** Move the selection through the rail in the order it is drawn. */
function stepSession(delta: 1 | -1) {
  const list = sessions.value;
  if (list.length === 0) return;
  const cur = list.findIndex((x) => x.key === selectedKey.value);
  // No current selection: enter from whichever end the user is moving towards.
  const next = cur === -1 ? (delta > 0 ? 0 : list.length - 1) : cur + delta;
  if (next < 0 || next >= list.length) return;
  selectSession(list[next].key);
}

async function spawnWithRuntime(
  rt: 'agy' | 'claude' | 'codex' | 'custom',
  profileOverride?: SecurityProfileId
) {
  if (spawningRuntime.value) return;

  const target = selectedSpawnTarget.value;
  if (selectedSpawnInfraOffline.value) {
    app.addToast(
      'warning',
      `${selectedSpawnInfraOffline.value.label} is offline`,
      'Retry the connection or pick another host before starting a session.'
    );
    return;
  }
  if (target.key === 'none' || (isAndroidMobile.value && target.kind === 'infra' && !target.id)) {
    app.addToast(
      'warning',
      'No Machine configured',
      'Add a homelab or remote Machine in Settings → Machines to run coding agents from Android.'
    );
    return;
  }

  spawningRuntime.value = rt;

  // If the Desktop app is currently connected to a remote daemon (e.g. homelab) and the user
  // chose "This Machine", start/attach to the bundled local daemon (127.0.0.1:8420) first so the
  // session genuinely spawns on this PC while keeping remote machines federated alongside it.
  if (target.key === 'switch-local') {
    const switched = await app.switchToLocalDesktopDaemon(activeProject.value?.id ?? null);
    if (!switched.ok) {
      spawningRuntime.value = null;
      app.addToast(
        'danger',
        'Could not start local daemon',
        switched.error || 'Ensure MetroDeck Core is installed in Settings → Setup.'
      );
      return;
    }
  }

  const runtime: AgentRuntime =
    rt === 'custom' ? { custom: spawnForm.customRuntime.trim() || 'shell' } : rt;

  const existingNames = existingProjectSessionNames();
  const chosenName = spawnForm.name.trim()
    ? deduplicateSessionName(spawnForm.name, existingNames)
    : nextIncrementedSessionName(rt, existingNames, 'session');
  // Only apply an explicit account override if it's compatible with the chosen agent runtime
  const compatIds = new Set(integrationsForRuntime(rt).map((i) => i.id));
  const chosenIntegration =
    spawnForm.integration_id && compatIds.has(spawnForm.integration_id)
      ? spawnForm.integration_id
      : null;

  const chosenInfraId = target.kind === 'infra' ? target.id : 'local-pc';
  const chosenHostId =
    target.kind === 'host' ? target.id : target.kind === 'infra' ? target.id : null;
  const chosenSandboxId = target.kind === 'local' ? null : spawnForm.sandbox_id.trim() || null;

  const bindingWorkspace =
    target.kind === 'infra'
      ? activeProject.value?.infra_bindings?.find((b) => b.infra_id === target.id)
          ?.workspace_path ?? null
      : null;

  const rawSeed = spawnForm.workspace_seed.trim();
  const resolvedSeed =
    target.kind === 'local'
      ? rawSeed || null
      : (rawSeed && !isLocalPcPath(rawSeed) ? rawSeed : null) ||
        bindingWorkspace ||
        activeProjectRemoteRepoUrl.value ||
        null;

  const resolvedModelChoice =
    rt === 'claude'
      ? resolveModelAndEffortForSubmission(
          'claude',
          spawnForm.claude_model,
          spawnForm.claude_custom_model,
          spawnForm.claude_effort
        )
      : rt === 'agy'
        ? resolveModelAndEffortForSubmission(
            'agy',
            spawnForm.agy_model,
            spawnForm.agy_custom_model,
            spawnForm.agy_effort
          )
        : rt === 'codex'
          ? resolveModelAndEffortForSubmission(
              'codex',
              spawnForm.codex_model,
              spawnForm.codex_custom_model,
              spawnForm.codex_effort
            )
          : { model: null, effort: null };
  const chosenModel = resolvedModelChoice.model;
  const chosenEffort = resolvedModelChoice.effort;

  // An override applies to this spawn only and never reaches `spawnForm`, whose
  // `security_profile` is watched and persisted — see `quickSpawn`.
  const permissionMode = (
    profileOverride ? securityProfile(profileOverride) : selectedSecurityProfile.value
  ).permissionMode;
  const isSharedWithAgent = spawnForm.worktree_choice.startsWith('agent:');
  const sharedAgentId = isSharedWithAgent
    ? spawnForm.worktree_choice.slice('agent:'.length)
    : null;
  const worktreeMode =
    spawnForm.worktree_choice === 'shared' || isSharedWithAgent ? 'shared' : 'isolated';

  const spawnPayload = {
    name: chosenName,
    runtime,
    role: spawnForm.role.trim() || 'worker',
    host_id: chosenHostId,
    sandbox_id: chosenSandboxId,
    project_id: activeProject.value?.id ?? null,
    integration_id: chosenIntegration,
    mcp_ids: spawnForm.mcp_ids.slice(),
    infra_id: chosenInfraId,
    workspace_seed: resolvedSeed,
    initial_prompt: spawnForm.initial_prompt.trim() || null,
    yolo: permissionMode === 'yolo',
    permission_mode: permissionMode,
    execution_target: target.kind === 'local' ? spawnForm.execution_target : 'native',
    execution_distro:
      target.kind === 'local' && spawnForm.execution_target === 'wsl'
        ? spawnForm.execution_distro.trim() || null
        : null,
    model: chosenModel,
    effort: chosenEffort,
    transport: (settings.useAcpMode ? 'acp' : 'tmux') as 'acp' | 'tmux',
    worktree_mode: worktreeMode as 'isolated' | 'shared',
    shared_worktree_agent_id: sharedAgentId,
  };

  // Register the session in the rail and focus it *before* the round-trip so the click feels
  // instant; `reconcilePendingSpawns` swaps in the real session the moment the daemon reports it.
  const placeholder = registerPendingSpawn({
    label: chosenName,
    runtime: rt === 'custom' ? spawnForm.customRuntime.trim() || 'shell' : rt,
    projectId: activeProject.value?.id ?? null,
    infraId: target.kind === 'infra' ? target.id : null,
    hostId: chosenHostId ?? undefined,
    sandboxId: chosenSandboxId ?? undefined,
  });
  selectSession(placeholder.key, { focusComposer: true });

  showSpawnModal.value = false;
  spawnForm.name = '';
  spawnForm.initial_prompt = '';
  spawnForm.mcp_ids = [];
  // Release the modal guard right away so users can fire multiple starts back-to-back.
  spawningRuntime.value = null;

  const scheduleFallbackRefreshes = () => {
    for (const delay of PENDING_SPAWN_REFRESH_DELAYS_MS) {
      setTimeout(() => {
        if (pendingSpawns.value.some((p) => p.key === placeholder.key)) {
          void app.refreshAll(true);
        }
      }, delay);
    }
  };

  const enqueueOfflineFallback = async () => {
    const outboxEntry = await app.spawnAgent(spawnPayload as Parameters<typeof app.spawnAgent>[0]);
    const current = pendingSpawns.value.find((p) => p.key === placeholder.key);
    if (current?.markedForDelete) {
      const cancelled = await app.cancelQueuedOutboxCommand(outboxEntry.command.command_id);
      if (cancelled) {
        dropPendingSpawn(placeholder.key);
        return;
      }
    }
    pendingSpawns.value = attachPendingSpawnCommandId(
      pendingSpawns.value,
      placeholder.key,
      outboxEntry.command.command_id
    );
    scheduleFallbackRefreshes();
  };

  const canSpawnDirectly =
    !settings.simulatedOffline && !app.hasNoDaemonBackend;

  if (!canSpawnDirectly) {
    try {
      await enqueueOfflineFallback();
    } catch (err) {
      dropPendingSpawn(placeholder.key);
      app.addToast(
        'danger',
        'Could not start session',
        err instanceof Error ? err.message : String(err)
      );
    }
    return;
  }

  try {
    const created = await app.spawnAgentDirect(
      spawnPayload as Parameters<typeof app.spawnAgentDirect>[0]
    );
    const outcome = consumeDirectPendingSpawn(pendingSpawns.value, placeholder.key, created);
    pendingSpawns.value = outcome.list;
    if (outcome.action === 'auto_delete') {
      void autoShutdownCancelledAgent(created.entity_id);
    } else if (outcome.action === 'resolved') {
      applyResolvedPendingSpawn(outcome.pending, created, outcome.deferredRename);
    }
  } catch (err) {
    const stillEntry = pendingSpawns.value.find((p) => p.key === placeholder.key);
    if (stillEntry?.markedForDelete) {
      // User already cancelled/deleted this placeholder while the spawn was failing — clean up silently.
      dropPendingSpawn(placeholder.key);
      return;
    }
    if (isOfflineNetworkError(err)) {
      try {
        await enqueueOfflineFallback();
        app.addToast(
          'info',
          'Session queued offline',
          `"${placeholder.label}" will start automatically when reconnected.`
        );
        return;
      } catch (queueErr) {
        dropPendingSpawn(placeholder.key);
        app.addToast(
          'danger',
          'Could not start session',
          queueErr instanceof Error ? queueErr.message : String(queueErr)
        );
        return;
      }
    }
    dropPendingSpawn(placeholder.key);
    app.addToast(
      'danger',
      'Could not start session',
      err instanceof Error ? err.message : String(err)
    );
  }
}

// Create Project Modal (with optional Git hookup: Clone / New Remote / Local Init)
const projectForm = reactive({
  name: '',
  description: '',
});
const projectGitForm = ref<ProjectGitFormState>(createDefaultGitFormState('none'));
const creatingProject = ref(false);
const createProjectError = ref<string | null>(null);

async function submitProject() {
  if (!projectForm.name.trim() || creatingProject.value) return;
  creatingProject.value = true;
  createProjectError.value = null;
  try {
    const git = buildProjectGitSetup(projectGitForm.value);
    const created = await app.createProject({
      name: projectForm.name.trim(),
      description: projectForm.description.trim(),
      workspace_seed: null,
      resources: [],
      git,
    });
    const createdId = created && 'project' in created ? created.project?.id : null;
    if (createdId) {
      if (
        settings.favoriteProjectIds.length > 0 &&
        !settings.favoriteProjectIds.includes(createdId)
      ) {
        settings.setFavoriteProjectIds([...settings.favoriteProjectIds, createdId]);
      }
      app.setActiveProject(createdId);
    }
    projectForm.name = '';
    projectForm.description = '';
    projectGitForm.value = createDefaultGitFormState('none');
    showProjectModal.value = false;
  } catch (err) {
    createProjectError.value = err instanceof Error ? err.message : String(err);
  } finally {
    creatingProject.value = false;
  }
}

// Active Project Git Quick Actions (Hook up Git modal)
const gitBusyAction = ref<'status' | 'fetch' | 'pull' | 'push' | 'init' | null>(null);
const showHookGitModal = ref(false);
const hookGitForm = ref<ProjectGitFormState>(createDefaultGitFormState('clone'));
const hookGitError = ref<string | null>(null);

async function submitHookGit() {
  const pid = activeProject.value?.id;
  const setup = buildProjectGitSetup(hookGitForm.value);
  if (!pid || !setup || gitBusyAction.value) return;
  gitBusyAction.value = 'init';
  hookGitError.value = null;
  try {
    await app.projectGitInit(pid, setup);
    showHookGitModal.value = false;
  } catch (err) {
    hookGitError.value = err instanceof Error ? err.message : String(err);
  } finally {
    gitBusyAction.value = null;
  }
}

// Link Resource Modal
const resourceForm = reactive({
  kind: 'github_repo' as
    | 'github_repo'
    | 'gitlab_repo'
    | 'git_repo'
    | 'lock_ai_sandbox'
    | 'lock_ai_host'
    | 'tool'
    | 'url',
  label: '',
  target: '',
});

async function submitLinkResource() {
  if (!activeProject.value || !resourceForm.target.trim()) return;
  const target = resourceForm.target.trim();
  const label =
    resourceForm.label.trim() ||
    target
      .replace(/^https?:\/\/(github|gitlab)\.com\//, '')
      .replace(/\.git$/, '');
  await app.linkProjectResource(activeProject.value.id, {
    kind: resourceForm.kind,
    label,
    target,
  });
  resourceForm.label = '';
  resourceForm.target = '';
  showResourceModal.value = false;
}

async function unlinkResource(res: ProjectResource) {
  if (!activeProject.value) return;
  await app.unlinkProjectResource(activeProject.value.id, res.id);
  inspectingResource.value = null;
}

// Per-session account switcher for the active session
const switchingAccount = ref(false);

const activeSessionCompatibleAccounts = computed(() => {
  const s = activeSession.value;
  if (!s?.entityId) return [];
  const rt = s.runtime;
  return app.connectedIntegrations.filter((i) => {
    const p = formatKind(i.provider);
    if (rt === 'claude') return p === 'anthropic' || i.supported_runtimes.includes('claude');
    if (rt === 'agy') return p === 'gemini' || i.supported_runtimes.includes('agy');
    if (rt === 'codex') return p === 'openai' || i.supported_runtimes.includes('codex');
    return i.supported_runtimes.some((r) => formatKind(r) === rt);
  });
});

async function handleActiveSessionAccountChange(nextId: string) {
  const s = activeSession.value;
  if (!s?.entityId) return;
  switchingAccount.value = true;
  try {
    await app.setAgentIntegration(s.entityId, nextId || null);
  } catch (err) {
    app.addToast('danger', 'Failed to switch account', String(err));
  } finally {
    switchingAccount.value = false;
  }
}

// --- Session MCP Server Controls (Sessions Tab & New Session Modal) ---
const showSessionMcpsModal = ref(false);
const showWorkMcpEditor = ref(false);
const workMcpEditorTarget = ref<'spawn' | 'session'>('session');
const updatingSessionMcpId = ref<string | null>(null);

const activeSessionAgentSpec = computed(() => {
  const aid = activeSession.value?.entityId;
  if (!aid) return null;
  return app.agents.find((a) => a.entity_id === aid) ?? null;
});

function mcpIsActiveForAgent(mcp: McpServerIntegration, agentId: string | null | undefined, specMcpIds?: string[]): boolean {
  if (!mcp.enabled || !agentId) return false;
  if (mcp.access_policy === 'all_agents') return true;
  if (mcp.access_policy === 'no_agents') return false;
  return (mcp.allowed_agent_ids || []).includes(agentId) || (specMcpIds || []).includes(mcp.id);
}

const activeSessionMcpCount = computed(() => {
  const spec = activeSessionAgentSpec.value;
  if (!spec) return 0;
  return app.mcpIntegrations.filter((m) =>
    mcpIsActiveForAgent(m, spec.entity_id, spec.mcp_ids)
  ).length;
});

function toggleSpawnMcp(mcpId: string) {
  const idx = spawnForm.mcp_ids.indexOf(mcpId);
  if (idx >= 0) spawnForm.mcp_ids.splice(idx, 1);
  else spawnForm.mcp_ids.push(mcpId);
}

async function toggleActiveSessionMcp(mcp: McpServerIntegration) {
  const spec = activeSessionAgentSpec.value;
  if (!spec || mcp.access_policy === 'all_agents') return;
  updatingSessionMcpId.value = mcp.id;
  try {
    const currentIds = new Set<string>(
      app.mcpIntegrations
        .filter(
          (m) =>
            m.access_policy !== 'all_agents' &&
            mcpIsActiveForAgent(m, spec.entity_id, spec.mcp_ids)
        )
        .map((m) => m.id)
    );
    const willAttach = !currentIds.has(mcp.id);
    if (willAttach) currentIds.add(mcp.id);
    else currentIds.delete(mcp.id);
    await app.setAgentMcps(spec.entity_id, Array.from(currentIds));
    app.addToast(
      willAttach ? 'success' : 'info',
      willAttach ? `Attached ${mcp.name}` : `Removed ${mcp.name}`,
      willAttach
        ? 'Updated session MCP config. New turns or session reload will pick up the server.'
        : 'Detached MCP server from this session.'
    );
  } catch (err) {
    app.addToast('danger', 'Failed to update session MCPs', String(err));
  } finally {
    updatingSessionMcpId.value = null;
  }
}

function openAddMcpFromWork(target: 'spawn' | 'session') {
  workMcpEditorTarget.value = target;
  showWorkMcpEditor.value = true;
}

async function handleWorkMcpSaved(saved: McpServerIntegration) {
  if (workMcpEditorTarget.value === 'spawn') {
    if (saved.access_policy !== 'all_agents' && !spawnForm.mcp_ids.includes(saved.id)) {
      spawnForm.mcp_ids.push(saved.id);
    }
  } else if (workMcpEditorTarget.value === 'session') {
    const spec = activeSessionAgentSpec.value;
    if (spec && saved.access_policy === 'selective_agents') {
      const currentIds = new Set<string>(spec.mcp_ids || []);
      if (!currentIds.has(saved.id)) {
        currentIds.add(saved.id);
        await app.setAgentMcps(spec.entity_id, Array.from(currentIds));
      }
    }
  }
}

// --- VS Code & Branch-Approval Code Review Pipeline controls inside Session Stage ---
const togglingPipelineMode = ref(false);
const submittingSessionReview = ref(false);
const quickApprovingReviewId = ref<string | null>(null);

const activeProjectPipelineMode = computed<'direct' | 'branch_approval'>(() =>
  app.projectPipelineMode(activeProject.value?.id)
);

const activeSessionPendingReviews = computed(() => {
  const pid = activeProject.value?.id;
  const aid = activeSession.value?.entityId;
  return app.approvals
    .filter((a) => a.status === 'pending' && a.kind === 'code_review')
    .filter((a) => {
      if (aid && a.requester_entity_id === aid) return true;
      if (pid && a.project_id === pid) return true;
      return false;
    })
    .sort((a, b) => {
      const aOwn = aid && a.requester_entity_id === aid ? 1 : 0;
      const bOwn = aid && b.requester_entity_id === aid ? 1 : 0;
      if (aOwn !== bOwn) return bOwn - aOwn;
      return b.created_at.localeCompare(a.created_at);
    });
});

const totalProjectQueuedCount = computed(() => {
  let total = 0;
  for (const s of sessions.value) {
    total += app.queuedCountForAgent(s.entityId);
  }
  return total;
});

function sessionPendingReviewCount(entityId?: string): number {
  if (!entityId) return 0;
  return app.approvals.filter(
    (a) => a.status === 'pending' && a.kind === 'code_review' && a.requester_entity_id === entityId
  ).length;
}

function reviewPreview(item: { preview: unknown }) {
  if (item.preview && typeof item.preview === 'object' && !Array.isArray(item.preview)) {
    return item.preview as Record<string, unknown>;
  }
  return {} as Record<string, unknown>;
}

async function toggleProjectPipelineMode() {
  const pid = activeProject.value?.id;
  if (!pid || togglingPipelineMode.value) return;
  togglingPipelineMode.value = true;
  try {
    const next = activeProjectPipelineMode.value === 'branch_approval' ? 'direct' : 'branch_approval';
    await app.setProjectPipelineMode(pid, next);
  } catch (err) {
    app.addToast('danger', 'Failed to toggle pipeline mode', String(err));
  } finally {
    togglingPipelineMode.value = false;
  }
}

async function handleOpenProjectVsCode(ev?: MouseEvent) {
  if (ev?.shiftKey) {
    void router.push({ path: '/code', query: { tab: 'vscode' } });
    return;
  }
  try {
    await app.openInVsCode({
      project_id: activeProject.value?.id,
      mode: 'desktop',
    });
  } catch (err) {
    app.addToast('warning', 'VS Code launch failed', String(err));
  }
}

async function handleSessionSubmitReview() {
  const pid = activeProject.value?.id;
  if (!pid || submittingSessionReview.value) return;
  submittingSessionReview.value = true;
  try {
    const s = activeSession.value;
    const res = await app.submitCodeReview({
      project_id: pid,
      agent_id: s?.entityId,
      agent_name: s?.label,
      title: s ? `Changes from ${s.label}` : undefined,
    });
    if (res.approval) {
      void router.push({ path: '/code', query: { review: res.approval.id } });
    }
  } catch (err) {
    app.addToast('warning', 'Could not submit code review', String(err));
  } finally {
    submittingSessionReview.value = false;
  }
}

async function quickApproveSessionReview(approvalId: string) {
  if (quickApprovingReviewId.value) return;
  quickApprovingReviewId.value = approvalId;
  try {
    await app.decideApproval(approvalId, { approve: true });
    await app.refreshAll(true);
  } finally {
    quickApprovingReviewId.value = null;
  }
}
</script>

<template>
  <div class="work-root">
    <div class="work-canvas" :class="{ 'work-canvas--rail-hidden': !railOpen }">
      <!-- Tap-outside backdrop for mobile slide-over session rail -->
      <div
        v-if="railOpen"
        class="mobile-rail-scrim"
        aria-hidden="true"
        @click="railOpen = false"
      />
      <!-- Collapsible & Resizable Project-Scoped Sidebar (Sessions & Usage) -->
      <aside
        v-if="railOpen"
        class="session-rail"
        :class="{ 'session-rail--resizing': isResizingRail }"
        :style="{ width: `${railWidth}px` }"
        aria-label="Project Workspace"
      >
        <div
          class="session-rail__resizer"
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize sidebar"
          title="Drag to resize sidebar (double-click to reset)"
          @pointerdown="startRailResize"
          @dblclick="resetRailWidth"
        />

      <!-- Rail Sections Scoped Strictly to the Selected Project -->
      <div class="rail-scroll">
        <!-- 1. Project Sessions (lock-ai + Clawtree) -->
        <div class="rail-section">
          <div class="rail-section__head">
            <div class="rail-heading-group">
              <span class="rail-heading">Sessions</span>
              <span
                v-if="totalProjectQueuedCount > 0"
                class="rail-queue-badge mono"
                :title="`${totalProjectQueuedCount} queued message(s) across project sessions`"
              >
                {{ totalProjectQueuedCount }} queued
              </span>
            </div>
            <div style="display: flex; align-items: center; gap: 3px">
              <button
                v-if="!isAndroidMobile && isBrowserExtensionEnabled"
                type="button"
                class="rail-mini-btn stage-desktop-only"
                title="Open built-in browser preview tab"
                aria-label="Open built-in browser preview tab"
                @click="openNewBrowserModal()"
              >
                <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                  <circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.35" />
                  <ellipse cx="8" cy="8" rx="2.7" ry="6" stroke="currentColor" stroke-width="1.2" />
                  <path d="M2.3 6h11.4M2.3 10h11.4" stroke="currentColor" stroke-width="1.15" />
                </svg>
              </button>
              <button
                type="button"
                class="rail-mini-btn"
                title="New session in this project"
                aria-label="New session in this project"
                @click="openSpawnModal()"
              >
                +
              </button>
              <button
                type="button"
                class="rail-mini-btn stage-mobile-only"
                title="Close sessions drawer"
                aria-label="Close sessions drawer"
                @click="railOpen = false"
              >
                <svg viewBox="0 0 12 12" width="11" height="11" fill="none" aria-hidden="true">
                  <path d="M3 3l6 6M9 3 3 9" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
              </button>
            </div>
          </div>

          <div v-if="sessionVmFolders.length === 0" class="rail-muted">
            <div v-if="app.isLocalDaemonUpdating" class="ws-vm-folder__updating-row" role="status" aria-live="polite">
              <span class="ws-vm-folder__updating-spinner" aria-hidden="true" />
              <span class="ws-vm-folder__updating-text">Machine is updating</span>
            </div>
            <template v-else>
              {{ isWorkspaceHydrating ? 'Loading sessions…' : 'No sessions yet' }}
            </template>
          </div>

          <div v-else class="ws-vm-tree" role="tree" aria-label="Project Sessions by VM">
            <div
              v-for="folder in sessionVmFolders"
              :key="folder.id"
              class="ws-vm-folder"
              role="treeitem"
              :aria-expanded="isSessionFolderExpanded(folder.id)"
            >
              <!-- VM Folder Header Row (expanded by default; hover shows + session & >_ terminal) -->
              <div
                class="ws-vm-folder__row"
                :class="{
                  'ws-vm-folder__row--offline': folder.isOffline && !folder.isUpdating,
                  'ws-vm-folder__row--updating': folder.isUpdating,
                }"
                :title="
                  folder.isUpdating
                    ? `${folder.name} — Machine is updating${folder.updateNote ? ` (${folder.updateNote})` : ''}`
                    : folder.isOffline
                      ? `${folder.name} (offline)`
                      : folder.name
                "
                @click="toggleSessionFolder(folder.id)"
                @contextmenu.prevent="openVmFolderContextMenu($event, folder)"
              >
                <svg
                  class="ws-vm-folder__chev"
                  :class="{ 'ws-vm-folder__chev--open': isSessionFolderExpanded(folder.id) }"
                  width="11"
                  height="11"
                  viewBox="0 0 12 12"
                  fill="none"
                  aria-hidden="true"
                >
                  <path d="M4.25 2.75L7.75 6L4.25 9.25" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
                </svg>

                <svg
                  class="ws-vm-folder__icon"
                  :class="{ 'ws-vm-folder__icon--active': folder.sessions.length + folder.terminals.length > 0 }"
                  width="13"
                  height="13"
                  viewBox="0 0 16 16"
                  fill="none"
                  aria-hidden="true"
                >
                  <path
                    d="M2 4.5C2 3.67 2.67 3 3.5 3H6.2L7.55 4.5H12.5C13.33 4.5 14 5.17 14 6V11.5C14 12.33 13.33 13 12.5 13H3.5C2.67 13 2 12.33 2 11.5V4.5Z"
                    stroke="currentColor"
                    stroke-width="1.4"
                    stroke-linejoin="round"
                  />
                </svg>

                <span class="ws-vm-folder__name">{{ folder.name }}</span>

                <span
                  v-if="folder.isUpdating"
                  class="ws-vm-folder__updating-pill mono"
                  :title="folder.updateNote || 'Machine is updating'"
                >
                  <span class="ws-vm-folder__updating-spinner" aria-hidden="true" />
                  <span>Updating</span>
                </span>

                <span
                  v-else-if="folder.sessions.length + folder.terminals.length > 0"
                  class="ws-vm-folder__count mono"
                >
                  {{ folder.sessions.length + folder.terminals.length }}
                </span>

                <div class="ws-vm-folder__actions" @click.stop>
                  <button
                    type="button"
                    class="ws-vm-folder__act-btn"
                    :title="`New session on ${folder.name}`"
                    :aria-label="`New session on ${folder.name}`"
                    @click="openSpawnModal(undefined, folder.targetKey)"
                  >
                    <svg width="12" height="12" viewBox="0 0 14 14" fill="none" aria-hidden="true">
                      <path d="M7 2.75V11.25M2.75 7H11.25" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>
                    </svg>
                  </button>
                  <button
                    v-if="!isAndroidMobile"
                    type="button"
                    class="ws-vm-folder__act-btn stage-desktop-only"
                    :disabled="spawningWsTerminalHostId === folder.hostId"
                    :title="`Open SSH terminal on ${folder.name}`"
                    :aria-label="`Open SSH terminal on ${folder.name}`"
                    @click="openTerminalForSessionFolder(folder)"
                  >
                    <svg width="12" height="12" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                      <path d="M3 4.5L6.75 8L3 11.5M8.5 11.5H13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
                    </svg>
                  </button>
                </div>
              </div>

              <!-- Agentic sessions & SSH terminals inside this VM folder (also shown while updating) -->
              <div
                v-if="isSessionFolderExpanded(folder.id) && (folder.isUpdating || folder.sessions.length > 0 || folder.terminals.length > 0)"
                class="ws-vm-folder__children session-list"
                role="group"
              >
                <div
                  v-if="folder.isUpdating"
                  class="ws-vm-folder__updating-row"
                  role="status"
                  aria-live="polite"
                  :title="folder.updateNote || 'Machine is updating'"
                >
                  <span class="ws-vm-folder__updating-spinner" aria-hidden="true" />
                  <span class="ws-vm-folder__updating-text">Machine is updating</span>
                </div>
                <button
                  v-for="s in folder.sessions"
                  :key="s.key"
                  type="button"
                  class="session-row"
                  :class="[
                    {
                      'session-row--active': !activeVmTerminal && !activeBrowserTab && selectedKey === s.key,
                      'session-row--completed': rowView(s.key).completed && !rowView(s.key).notification,
                      'session-row--notified': Boolean(rowView(s.key).notification),
                      'session-row--orchestrator': rowView(s.key).isOrchestrator,
                      'session-row--drop-target': dropTargetSessionKey === s.key,
                      'session-row--reorder-target': reorderTargetKey === s.key,
                      'session-row--dragging': draggingSessionKey === s.key,
                    },
                    rowView(s.key).notification
                      ? `session-row--notified-${rowView(s.key).notification!.tone}`
                      : '',
                  ]"
                  :title="rowView(s.key).tooltip"
                  @click="selectSession(s.key, { focusComposer: true })"
                  @mouseenter="hoveredSessionKey = s.key"
                  @mouseleave="clearHoveredSession(s.key)"
                  @contextmenu.prevent="openSessionContextMenu($event, s)"
                  draggable="true"
                  @dragstart="onSessionRowDragStart($event, s)"
                  @dragend="onSessionRowDragEnd"
                  @dragover="
                    onSessionRowReorderOver($event, s);
                    onSessionRowDragOver($event, s);
                  "
                  @dragleave="onSessionRowDragLeave(s)"
                  @drop="
                    onSessionRowReorderDrop($event, s);
                    onSessionRowDrop($event, s);
                  "
                >
                  <div class="session-row__top">
                    <span class="sdot" :class="rowView(s.key).dotClass" />
                    <span class="session-row__name">{{ s.label }}</span>
                    <span
                      v-if="rowView(s.key).isOrchestrator"
                      class="orch-badge mono"
                      title="Project Orchestrator"
                    >
                      orch
                    </span>
                    <span
                      v-else-if="rowView(s.key).isDefaultTarget"
                      class="default-target-badge mono"
                      title="Default quick-send session"
                    >
                      def
                    </span>
                    <span
                      v-if="rowView(s.key).envBadge && !(folder.kind === 'vm' && rowView(s.key).envBadge?.tone === 'vm')"
                      class="env-badge mono"
                      :class="`env-badge--${rowView(s.key).envBadge?.tone}`"
                      :title="rowView(s.key).envBadge?.title"
                    >
                      {{ rowView(s.key).envBadge?.label }}
                    </span>
                    <span
                      v-if="rowView(s.key).collabPeers"
                      class="collab-peer-pill-mini mono"
                      :class="{ 'collab-peer-pill-mini--typing': rowView(s.key).collabPeers!.typing }"
                      :title="rowView(s.key).collabPeers!.tooltip"
                      aria-hidden="true"
                    >
                      <span class="collab-peer-pill-mini__dot" />
                      <span v-if="rowView(s.key).collabPeers!.count > 1">{{ rowView(s.key).collabPeers!.count }}</span>
                    </span>
                    <span
                      v-if="rowView(s.key).queuedCount > 0"
                      class="queue-pill-mini mono"
                      :title="`${rowView(s.key).queuedCount} queued message(s)`"
                      :aria-label="`${rowView(s.key).queuedCount} queued messages`"
                    >
                      <svg viewBox="0 0 12 12" width="9" height="9" fill="none" aria-hidden="true">
                        <path
                          d="M2 3.2h8M2 6h6.5M2 8.8h4.5"
                          stroke="currentColor"
                          stroke-width="1.35"
                          stroke-linecap="round"
                        />
                      </svg>
                      <span>{{ rowView(s.key).queuedCount }}</span>
                    </span>
                    <span
                      v-if="rowView(s.key).reviewCount > 0"
                      class="review-pill-mini mono"
                      :title="`${rowView(s.key).reviewCount} pending code review(s)`"
                    >
                      PR {{ rowView(s.key).reviewCount }}
                    </span>
                    <span
                      v-if="rowView(s.key).notification"
                      class="notified-pill-mini mono"
                      :class="`notified-pill-mini--${rowView(s.key).notification!.tone}`"
                      :title="rowView(s.key).notification!.tooltip"
                    >
                      <svg viewBox="0 0 14 14" width="9" height="9" fill="none" aria-hidden="true">
                        <path
                          d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
                          stroke="currentColor"
                          stroke-width="1.45"
                          stroke-linejoin="round"
                        />
                        <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" />
                      </svg>
                      <span>{{ rowView(s.key).notification!.badgeLabel }}</span>
                    </span>
                    <span class="session-row__state mono" :class="rowView(s.key).stateClass">
                      {{ rowView(s.key).stateLabel }}
                    </span>
                  </div>
                  <div class="session-row__preview">
                    <span v-if="s.pending" class="session-row__preview-empty">
                      Starting {{ s.runtime }}…
                    </span>
                    <template v-else-if="sessionDraftPreview(s)">
                      <span class="preview-draft">Draft:</span>
                      <span
                        class="session-row__preview-text session-row__preview-text--draft"
                        :class="{ 'ae-shimmer-text': sessionDraftTyping(s) }"
                      >
                        {{ sessionDraftPreview(s) }}
                      </span>
                    </template>
                    <span
                      v-else-if="rowView(s.key).activityLabel"
                      class="session-row__preview-text session-row__preview-text--activity"
                      :class="{ 'session-row__preview-text--activity-pale': rowView(s.key).palerThinking }"
                      :title="rowView(s.key).activityLabel!"
                    >
                      {{ rowView(s.key).activityLabel }}
                    </span>
                    <template v-else-if="rowView(s.key).notification">
                      <span
                        class="preview-notified"
                        :class="`preview-notified--${rowView(s.key).notification!.tone}`"
                      >
                        Notified:
                      </span>
                      <span class="session-row__preview-text">
                        {{ rowView(s.key).notification!.alert.title }}
                      </span>
                    </template>
                    <template v-else-if="rowView(s.key).preview">
                      <span
                        v-if="rowView(s.key).preview?.role === 'special' && rowView(s.key).preview?.prefix"
                        class="preview-special"
                      >
                        {{ rowView(s.key).preview?.prefix }}:
                      </span>
                      <span v-else-if="rowView(s.key).preview?.role === 'user'" class="preview-you">You:</span>
                      <span class="session-row__preview-text">{{ rowView(s.key).preview?.snippet }}</span>
                    </template>
                    <span
                      v-else-if="rowView(s.key).previewLoading"
                      class="session-row__skeleton"
                      :style="{ width: rowView(s.key).skeletonWidth }"
                      aria-hidden="true"
                    />
                    <span v-else class="session-row__preview-empty">No messages yet</span>
                    <span v-if="rowView(s.key).timing" class="session-row__timing mono">
                      {{ rowView(s.key).timing!.hoverShort }}
                    </span>
                  </div>
                </button>

                <!-- SSH / VM Terminals on this VM (Desktop unified sidebar; Mobile keeps dedicated Terminals tab) -->
                <template v-if="!isAndroidMobile">
                <div
                  v-for="term in folder.terminals"
                  :key="term.id"
                  class="ws-term-row stage-desktop-only"
                  :class="{ 'ws-term-row--active': activeVmTerminal?.id === term.id }"
                  role="treeitem"
                  :aria-selected="activeVmTerminal?.id === term.id"
                  :title="`${term.target_summary} — right-click for actions`"
                  @click="selectWorkspaceTerminal(term)"
                  @contextmenu.prevent="openVmTermContextMenu($event, term)"
                >
                  <span
                    class="ws-term-row__dot"
                    :class="term.status === 'running' ? 'ws-term-row__dot--live' : 'ws-term-row__dot--dead'"
                  />
                  <svg class="ws-term-row__icon" width="12" height="12" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                    <path d="M3 4.5L6.75 8L3 11.5M8.5 11.5H13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
                  </svg>
                  <span class="ws-term-row__label">{{ term.label }}</span>
                  <span class="ws-term-row__tag mono">ssh</span>
                  <button
                    type="button"
                    class="ws-term-row__close"
                    title="Close terminal"
                    aria-label="Close terminal"
                    @click.stop="closeWorkspaceVmTerminal(term.id)"
                  >
                    <svg width="11" height="11" viewBox="0 0 12 12" fill="none" aria-hidden="true">
                      <path d="M3 3L9 9M9 3L3 9" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>
                    </svg>
                  </button>
                </div>
                </template>
              </div>
            </div>
          </div>
        </div>

        <!-- 2. Built-in Desktop Browser Preview Tabs (opened by core.browser MCP tools or manually) -->
        <div v-if="!isAndroidMobile && projectBrowserTabs.length > 0" class="rail-section ws-browser-section stage-desktop-only">
          <div class="rail-section__head">
            <span class="rail-heading">Browser</span>
            <button
              type="button"
              class="rail-mini-btn"
              title="Open another browser preview tab"
              aria-label="Open another browser preview tab"
              @click="openNewBrowserModal()"
            >
              +
            </button>
          </div>
          <div class="ws-browser-list" role="list" aria-label="Browser Preview Tabs">
            <div
              v-for="tab in projectBrowserTabs"
              :key="tab.id"
              class="ws-browser-row"
              :class="{
                'ws-browser-row--active':
                  activeBrowserTab?.id === tab.id ||
                  (showSideDock && activeSidePane?.browserTabId === tab.id),
              }"
              role="listitem"
              :title="tab.url"
              @click="selectBrowserTab(tab)"
              @contextmenu="openBrowserTabContextMenu($event, tab)"
            >
              <svg class="ws-browser-row__icon" width="12" height="12" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                <circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.35" />
                <ellipse cx="8" cy="8" rx="2.7" ry="6" stroke="currentColor" stroke-width="1.2" />
                <path d="M2.3 6h11.4M2.3 10h11.4" stroke="currentColor" stroke-width="1.15" />
              </svg>
              <span class="ws-browser-row__label">{{ tab.title }}</span>
              <span class="ws-browser-row__tag mono">{{ formatBrowserHostTag(tab.url) }}</span>
              <button
                type="button"
                class="ws-browser-row__close"
                title="Close browser tab"
                aria-label="Close browser tab"
                @click.stop="handleCloseBrowserTab(tab.id)"
              >
                <svg width="11" height="11" viewBox="0 0 12 12" fill="none" aria-hidden="true">
                  <path d="M3 3L9 9M9 3L3 9" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>
                </svg>
              </button>
            </div>
          </div>
        </div>
      </div>

      <!-- Pinned Clawtree-Inspired Session Limits & Unified API Spend Footer -->
      <AeUsageLimitsPanel
        compact
        :filter-integration-ids="activeProjectIntegrationIds"
        :filter-providers="activeProjectUsageProviders"
        :project-scoped="true"
      />
    </aside>

    <!-- Primary Uncluttered Focus Area (Maximum FOV + Generalized Side-by-Side Split Dock) -->
    <section
      class="focus-stage"
      :class="{
        'focus-stage--split': showSideDock,
        'focus-stage--resizing': isResizingSideDock,
      }"
    >
      <div class="stage-primary-pane">
      <!-- Full-Stage Expanded Browser Preview Pane -->
      <div v-if="activeBrowserTab" class="ws-browser-stage">
        <AeBrowserPane
          :tab="activeBrowserTab"
          :rail-open="railOpen"
          @toggle-rail="railOpen = !railOpen"
          @toggle-dock="dockBrowserTab(activeBrowserTab)"
          @navigate="(u) => handleBrowserTabNavigate(u, activeBrowserTab)"
          @close="handleCloseBrowserTab"
        />
      </div>

      <!-- Live VM SSH Terminal Pane (when an SSH terminal is selected from a VM folder) -->
      <div v-else-if="activeVmTerminal" class="ws-term-stage">
        <div
          class="stage-bar"
          @contextmenu.prevent="openVmTermContextMenu($event, activeVmTerminal)"
        >
          <div class="stage-bar__left">
            <button
              type="button"
              class="stage-icon-btn stage-desktop-only"
              :title="railOpen ? 'Hide sidebar (Ctrl+\\)' : 'Show sidebar (Ctrl+\\)'"
              @click="railOpen = !railOpen"
            >
              <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                <rect x="2" y="2.5" width="12" height="11" rx="1.6" stroke="currentColor" stroke-width="1.35" />
                <path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35" />
              </svg>
            </button>
            <span
              class="ws-term-row__dot"
              :class="activeVmTerminal.status === 'running' ? 'ws-term-row__dot--live' : 'ws-term-row__dot--dead'"
            />
            <span class="stage-title">{{ activeVmTerminal.label }}</span>
            <span class="ws-term-stage__hint mono muted">{{ activeVmTerminal.target_summary }}</span>
          </div>
          <div class="stage-bar__right">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="spawningWsTerminalHostId === activeVmTerminal.host_id"
              @click="openWorkspaceTerminalForHostId(activeVmTerminal.host_id, activeVmTerminal.host_name)"
            >
              + Shell
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="closeWorkspaceVmTerminal(activeVmTerminal.id)"
            >
              Close
            </button>
          </div>
        </div>
        <div class="ws-term-stage__body">
          <AeVmTerminalPane
            ref="activeVmPaneRef"
            :key="activeVmTerminal.id"
            :terminal="activeVmTerminal"
            :active="true"
            :show-header="false"
            @close="closeWorkspaceVmTerminal"
            @status="handleWorkspaceTerminalStatus"
          />
        </div>
      </div>

      <template v-else>
      <!-- Slim Stage Header (Horizontal Swipe Switches Sessions on Touch) -->
      <div
        class="stage-bar"
        @touchstart.passive="onSessionSwipeStart($event, false)"
        @touchmove.passive="onSessionSwipeMove"
        @touchend.passive="onSessionSwipeEnd"
        @touchcancel="onSessionSwipeCancel"
      >
        <div
          ref="swipeBarEl"
          class="stage-bar__left"
        >
          <button
            type="button"
            class="stage-icon-btn stage-desktop-only"
            :title="railOpen ? 'Hide sidebar (Ctrl+\\)' : 'Show sidebar (Ctrl+\\)'"
            @click="railOpen = !railOpen"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
              <rect x="2" y="2.5" width="12" height="11" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35" />
            </svg>
          </button>

          <template v-if="activeSession">
            <button
              type="button"
              class="stage-session-trigger"
              :title="`${activeSession.label} — tap for sessions, hold or right-click for actions`"
              @click="onSessionHeaderClick"
              @pointerdown="onSessionHeaderPointerDown"
              @pointermove="onSessionHeaderPointerMove"
              @pointerup="onSessionHeaderPointerUp"
              @pointercancel="onSessionHeaderPointerUp"
              @contextmenu.prevent="openSessionContextMenu($event, activeSession)"
            >
              <span class="sdot" :class="activeSessionDotClass" />
              <span class="stage-title">{{ activeSession.label }}</span>
              <svg
                viewBox="0 0 12 12"
                width="10"
                height="10"
                fill="none"
                class="stage-trigger-chev stage-mobile-only"
                aria-hidden="true"
              >
                <path d="M3 4.5L6 7.5L9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>
            <span class="stage-rt mono">{{ activeSession.runtime }}</span>
            <span
              class="stage-status"
              :class="activeSessionStateClass"
            >
              {{ statusLabel(activeSession.status, isCompleted(activeSession)) }}
            </span>
            <Transition name="stage-sync-fade">
              <span
                v-if="sessionSyncIndicator.visible"
                class="stage-sync-pill mono"
                :class="`stage-sync-pill--${sessionSyncIndicator.tone}`"
                role="status"
                aria-live="polite"
                :title="sessionSyncIndicator.tooltip"
              >
                <svg
                  class="stage-sync-pill__spinner"
                  viewBox="0 0 14 14"
                  width="11"
                  height="11"
                  fill="none"
                  aria-hidden="true"
                >
                  <circle
                    cx="7"
                    cy="7"
                    r="5"
                    stroke="currentColor"
                    stroke-opacity="0.24"
                    stroke-width="1.5"
                  />
                  <path
                    d="M7 2a5 5 0 0 1 5 5"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                  />
                </svg>
                <span>{{ sessionSyncIndicator.label }}</span>
              </span>
            </Transition>
            <button
              v-if="activeSessionNotification"
              type="button"
              class="stage-notified-pill mono"
              :class="`stage-notified-pill--${activeSessionNotification.tone}`"
              :title="`${activeSessionNotification.tooltip} — click to dismiss`"
              @click="app.acknowledgeSessionNotification(activeSession.entityId)"
            >
              <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
                <path
                  d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linejoin="round"
                />
                <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
              </svg>
              <span class="stage-notified-pill__text">{{ activeSessionNotification.alert.title }}</span>
              <span class="stage-notified-pill__close" aria-hidden="true">×</span>
            </button>
          </template>
          <button
            v-else
            type="button"
            class="stage-session-trigger"
            @click="railOpen = !railOpen"
          >
            <span class="stage-title muted">
              {{ activeProject ? activeProject.name : 'Workspace' }}
            </span>
          </button>
        </div>

        <div class="stage-bar__right">
          <!-- Tmux Mode Top-Bar Speech-to-Text Controls & Live Indicator (Desktop only; gated by core.stt) -->
          <div v-if="activeSession && workMode === 'tmux' && !isAndroidMobile && isVoiceExtensionEnabled" class="topbar-voice">
            <div
              v-if="recordingVoice || voiceProcessing"
              class="topbar-voice-pill"
              :class="{ 'topbar-voice-pill--proc': voiceProcessing && !recordingVoice }"
            >
              <span
                class="voice-live-dot"
                :class="{ 'voice-live-dot--processing': voiceProcessing && !recordingVoice }"
              />
              <span class="topbar-voice-text">
                {{
                  voiceProcessing && !recordingVoice
                    ? 'Processing…'
                    : voiceInterim
                      ? `“${voiceInterim}”`
                      : settings.voiceMode === 'hold'
                        ? `Listening (release ${formatHotkeyLabel(settings.voiceHotkey)})`
                        : 'Listening…'
                }}
              </span>
            </div>

            <button
              type="button"
              class="topbar-mic-btn"
              :class="{
                'topbar-mic-btn--rec': recordingVoice,
                'topbar-mic-btn--proc': voiceProcessing && !recordingVoice,
              }"
              :title="
                settings.voiceMode === 'hold'
                  ? `Hold to speak into terminal (${formatHotkeyLabel(settings.voiceHotkey)}) — Right-click for options`
                  : `Toggle voice to terminal (${formatHotkeyLabel(settings.voiceHotkey)}) — Right-click for options`
              "
              @pointerdown="onMicPointerDown"
              @pointerup="onMicPointerUp"
              @pointerleave="onMicPointerUp"
              @pointercancel="onMicPointerUp"
              @click="onMicClick"
              @contextmenu.prevent="openVoicePopover($event, 'below')"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                <rect x="5.75" y="2" width="4.5" height="7.5" rx="2.25" stroke="currentColor" stroke-width="1.4" />
                <path
                  d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.2"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linecap="round"
                />
              </svg>
              <span class="mono" style="font-size: 10px">{{ formatHotkeyLabel(settings.voiceHotkey) }}</span>
            </button>
          </div>

          <!-- Live Background Shells & Subagents Pill (visible immediately when active) -->
          <button
            v-if="activeSession?.entityId && activeBgSplit.activeCount > 0"
            type="button"
            class="stage-bg-pill"
            :class="{ 'stage-bg-pill--open': showBgPanel }"
            :title="`${backgroundPillLabel(activeBgSplit)} — show active background shells, tasks & subagents`"
            :aria-label="`${backgroundPillLabel(activeBgSplit)} — show active background shells, tasks and subagents`"
            @click="toggleBgPanel"
          >
            <span class="stage-bg-pill__dot" aria-hidden="true" />
            <span class="stage-bg-pill__full mono">{{ backgroundPillLabel(activeBgSplit) }}</span>
            <span class="stage-bg-pill__compact mono">{{ backgroundPillCompactLabel(activeBgSplit) }}</span>
          </button>

          <!-- Desktop: ACP badge (for ACP sessions) OR 2-button Chat | Tmux switch -->
          <div
            v-if="activeSession?.entityId && activeSessionTransport === 'acp'"
            class="stage-acp-pill mono"
            title="Running over native Agent Client Protocol (JSON-RPC streaming, no terminal wrapper)"
          >
            <span class="stage-acp-pill__dot" aria-hidden="true" />
            <span>ACP</span>
          </div>
          <div
            v-else-if="activeSession?.entityId"
            class="ae-segmented stage-desktop-only"
            role="tablist"
            aria-label="Session Mode"
          >
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': workMode === 'chat' }"
              title="Clean message view of this terminal session"
              @click="workMode = 'chat'"
            >
              Chat
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': workMode === 'tmux' }"
              title="Live interactive terminal (same session)"
              @click="workMode = 'tmux'"
            >
              Terminal
            </button>
          </div>

          <!-- Mobile: compact single-word Chat / Terminal mode swap button (hidden for ACP sessions) -->
          <button
            v-if="activeSession?.entityId && activeSessionTransport !== 'acp'"
            type="button"
            class="stage-mode-swap-btn stage-mobile-only"
            :class="{ 'stage-mode-swap-btn--tmux': workMode === 'tmux' }"
            :title="workMode === 'chat' ? 'Switch to Terminal view' : 'Switch to Chat view'"
            :aria-label="workMode === 'chat' ? 'Chat mode — tap to switch to Terminal' : 'Terminal mode — tap to switch to Chat'"
            @click="workMode = workMode === 'chat' ? 'tmux' : 'chat'"
          >
            <span class="stage-mode-swap-dot" />
            <span>{{ workMode === 'chat' ? 'Chat' : 'Terminal' }}</span>
          </button>

          <!-- Active session worktree badge -->
          <span
            v-if="activeSessionWorktreeInfo"
            class="stage-worktree-pill mono stage-desktop-only"
            :class="{ 'stage-worktree-pill--shared': activeSessionWorktreeInfo.shared }"
            :title="`${activeSessionWorktreeInfo.shared ? 'Shared worktree' : 'Isolated git worktree'}: ${activeSessionWorktreeInfo.path}`"
          >
            <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
              <circle cx="4.5" cy="3.8" r="1.5" stroke="currentColor" stroke-width="1.3" />
              <circle cx="4.5" cy="12.2" r="1.5" stroke="currentColor" stroke-width="1.3" />
              <circle cx="11.5" cy="6.2" r="1.5" stroke="currentColor" stroke-width="1.3" />
              <path d="M4.5 5.3v5.4M6 11.4c2.8-.6 5.5-1.5 5.5-3.6" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
            </svg>
            <span class="stage-worktree-pill__branch">{{ activeSessionWorktreeInfo.branch }}</span>
          </span>

          <!-- Compact MCPs quick-manage button for active session (Desktop; Mobile accesses via overflow menu) -->
          <button
            v-if="activeSession?.entityId"
            type="button"
            class="stage-mcp-btn stage-desktop-only"
            :class="{ 'stage-mcp-btn--active': activeSessionMcpCount > 0 }"
            title="Manage external MCP servers for this session"
            @click="showSessionMcpsModal = true"
          >
            <svg viewBox="0 0 20 20" width="13" height="13" fill="none" aria-hidden="true">
              <path
                d="M7 4v4m6-4v4M5 8h10v2a5 5 0 0 1-10 0V8Zm5 7v2"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span>MCPs</span>
            <span v-if="activeSessionMcpCount > 0" class="stage-mcp-count mono">{{ activeSessionMcpCount }}</span>
          </button>

          <!-- Compact Overflow Menu (Account, Git Pipeline, Background Shells, Notes, VS Code, Session Info) -->
          <div
            v-if="activeSession || activeProject"
            ref="stageMoreRef"
            class="stage-more-wrap"
            @touchstart.stop
            @touchmove.stop
            @touchend.stop
          >
            <button
              type="button"
              class="stage-icon-btn stage-more-btn"
              :class="{ 'stage-more-btn--open': stageMoreOpen }"
              title="Session tools & details"
              aria-label="Session tools and details"
              :aria-expanded="stageMoreOpen"
              @click="stageMoreOpen = !stageMoreOpen"
            >
              <svg viewBox="0 0 16 16" width="14" height="14" fill="currentColor" aria-hidden="true">
                <circle cx="3.2" cy="8" r="1.25" />
                <circle cx="8" cy="8" r="1.25" />
                <circle cx="12.8" cy="8" r="1.25" />
              </svg>
              <span
                v-if="
                  activeBgActivity.active_count > 0 ||
                  showDetails ||
                  showNotesDrawer ||
                  activeProjectPipelineMode === 'direct'
                "
                class="stage-more-dot"
                aria-hidden="true"
              />
            </button>

            <div v-if="stageMoreOpen" v-edge-guard class="stage-more-menu" role="menu">
              <div
                v-if="activeSession?.entityId && activeSessionCompatibleAccounts.length > 0"
                class="stage-more-section"
              >
                <span class="stage-more-label">Account</span>
                <select
                  :value="activeSession.integrationId ?? ''"
                  class="stage-more-select"
                  :disabled="switchingAccount"
                  aria-label="Session Account"
                  @change="handleActiveSessionAccountChange(($event.target as HTMLSelectElement).value)"
                >
                  <option value="">
                    Default ({{
                      activeSessionCompatibleAccounts.find((a) => a.is_default)?.account_label ||
                      activeSessionCompatibleAccounts[0].account_label ||
                      activeSessionCompatibleAccounts[0].name
                    }})
                  </option>
                  <option
                    v-for="acc in activeSessionCompatibleAccounts"
                    :key="acc.id"
                    :value="acc.id"
                  >
                    {{
                      acc.account_label ||
                      (acc.credential_hint && !/^oauth(\s*\(.*\))?$/i.test(acc.credential_hint.trim())
                        ? acc.credential_hint
                        : acc.name)
                    }}
                  </option>
                </select>
              </div>

              <button
                v-if="activeSession?.entityId"
                type="button"
                class="stage-more-item"
                role="menuitem"
                @click="
                  stageMoreOpen = false;
                  showSessionMcpsModal = true;
                "
              >
                <span>MCP Servers</span>
                <span class="mono muted" style="font-size: 11px">{{ activeSessionMcpCount }}</span>
              </button>

              <button
                v-if="activeSession?.entityId && activeSessionSupportsAcp"
                type="button"
                class="stage-more-item"
                :class="{ 'stage-more-item--active': activeSessionTransport === 'acp' }"
                :disabled="switchingTransport"
                role="menuitemcheckbox"
                :aria-checked="activeSessionTransport === 'acp'"
                :title="
                  activeSessionTransport === 'acp'
                    ? 'ACP Mode active: click to hand off this conversation to Terminal mode'
                    : 'Terminal Mode active: click to hand off this conversation to native ACP'
                "
                @click="toggleActiveSessionTransport"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <path d="M2.5 5.5h7.5M10 5.5 7.8 3.3M10 5.5 7.8 7.7M13.5 10.5H6M6 10.5l2.2-2.2M6 10.5l2.2 2.2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <span class="stage-more-item__label">
                  {{ switchingTransport ? 'Switching…' : 'ACP Mode' }}
                </span>
                <span class="stage-more-badge mono">
                  {{ activeSessionTransport === 'acp' ? 'ON' : 'OFF' }}
                </span>
              </button>

              <button
                v-if="activeSession?.entityId && activeSessionModelRuntime"
                type="button"
                class="stage-more-item"
                role="menuitem"
                title="Choose model version & reasoning effort for this session"
                @click="openModelModal(); stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <rect x="3" y="3" width="10" height="10" rx="2" stroke="currentColor" stroke-width="1.3" />
                  <path d="M6 6.5h4M6 9.5h2.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
                </svg>
                <span class="stage-more-item__label">Model</span>
                <span class="stage-more-badge mono">{{ activeSessionModelBadge }}</span>
              </button>

              <button
                v-if="activeSession?.entityId"
                type="button"
                class="stage-more-item"
                role="menuitem"
                title="Convert this session to a different security profile"
                @click="openSecurityModal(); stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <path d="M8 1.8 13.2 4v3.9c0 3-2.1 5.4-5.2 6.3C4.9 13.3 2.8 10.9 2.8 7.9V4L8 1.8Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" />
                </svg>
                <span class="stage-more-item__label">Security</span>
                <span class="stage-more-badge mono">
                  {{ activeSession ? sessionSecurityProfile(activeSession).title : '' }}
                </span>
              </button>

              <button
                v-if="activeProject"
                type="button"
                class="stage-more-item"
                :class="{ 'stage-more-item--active': activeProjectPipelineMode === 'branch_approval' }"
                :disabled="togglingPipelineMode"
                role="menuitem"
                :title="
                  activeProjectPipelineMode === 'branch_approval'
                    ? 'Branch → Approval active: click to switch to Direct Push'
                    : 'Direct Push active: click to require Branch → Approval'
                "
                @click="toggleProjectPipelineMode"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <circle cx="4.5" cy="3.8" r="1.6" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="4.5" cy="12.2" r="1.6" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="11.5" cy="6.2" r="1.6" stroke="currentColor" stroke-width="1.35" />
                  <path d="M4.5 5.4v5.2M6 11.4c2.8-.6 5.5-1.5 5.5-3.6" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
                </svg>
                <span class="stage-more-item__label">Git Push Mode</span>
                <span class="stage-more-badge mono">
                  {{ activeProjectPipelineMode === 'branch_approval' ? 'PR' : 'Direct' }}
                </span>
              </button>

              <button
                v-if="activeProject && activeProjectPipelineMode === 'branch_approval'"
                type="button"
                class="stage-more-item"
                :disabled="submittingSessionReview"
                role="menuitem"
                title="Create branch from current edits & submit for review"
                @click="handleSessionSubmitReview(); stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <path d="M3 8.5 6.5 12 13 4.5" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <span class="stage-more-item__label">
                  {{ submittingSessionReview ? 'Submitting PR…' : 'Submit PR for Review' }}
                </span>
              </button>

              <button
                v-if="activeSession?.entityId"
                type="button"
                class="stage-more-item"
                :class="{ 'stage-more-item--active': showBgPanel }"
                role="menuitem"
                @click="toggleBgPanel(); stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <rect x="2" y="2.8" width="12" height="10.4" rx="1.8" stroke="currentColor" stroke-width="1.35" />
                  <path d="M4.8 6.4 7 8.2 4.8 10M8.2 10h3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <span class="stage-more-item__label">Background Shells</span>
                <span v-if="activeBgActivity.active_count > 0" class="stage-more-badge mono">
                  {{ activeBgActivity.active_count }}
                </span>
              </button>

              <button
                type="button"
                class="stage-more-item"
                :class="{ 'stage-more-item--active': showNotesDrawer }"
                role="menuitem"
                @click="toggleNotesDrawer(); stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <rect x="3" y="2" width="10" height="12" rx="1.6" stroke="currentColor" stroke-width="1.35" />
                  <path d="M5.5 5.5h5M5.5 8h5M5.5 10.5h3.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
                </svg>
                <span class="stage-more-item__label">Spec Notes</span>
              </button>

              <button
                type="button"
                class="stage-more-item"
                role="menuitem"
                @click="openCapsulesModal({ tab: 'capsules' }); stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <path d="M2.5 5.2 8 2.4l5.5 2.8v5.6L8 13.6 2.5 10.8V5.2Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" />
                  <path d="M2.5 5.2 8 8l5.5-2.8M8 8v5.6" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round" />
                </svg>
                <span class="stage-more-item__label">Capsules &amp; Subagent Pool</span>
              </button>

              <button
                v-if="activeProject && !isAndroidMobile"
                type="button"
                class="stage-more-item stage-desktop-only"
                role="menuitem"
                title="Open workspace in Desktop VS Code (Shift+Click for embedded VS Code tab)"
                @click="handleOpenProjectVsCode($event); stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <path d="M5.5 4.5 2 8l3.5 3.5M10.5 4.5 14 8l-3.5 3.5M9 3.2 7 12.8" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <span class="stage-more-item__label">Open in VS Code</span>
              </button>

              <button
                v-if="activeSession"
                type="button"
                class="stage-more-item"
                :class="{ 'stage-more-item--active': showDetails }"
                role="menuitem"
                @click="showDetails = !showDetails; stageMoreOpen = false"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.35" />
                  <path d="M8 7.2v3.6M8 5.2h.01" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" />
                </svg>
                <span class="stage-more-item__label">{{ showDetails ? 'Hide Session Info' : 'Session Info' }}</span>
              </button>
            </div>
          </div>

          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm stage-session-btn stage-mobile-only"
            title="New session"
            aria-label="New session"
            @click="openSpawnModal()"
          >
            <svg viewBox="0 0 14 14" width="14" height="14" fill="none" aria-hidden="true">
              <path d="M7 2.5v9M2.5 7h9" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" />
            </svg>
            <span class="stage-session-btn__label">Session</span>
          </button>
        </div>
      </div>

      <!-- On-Demand Session Details Strip -->
      <div v-if="activeSession && showDetails" class="stage-details mono">
        <span v-if="activeSession.entityId">id: {{ activeSession.entityId }}</span>
        <span v-if="activeProject">project: {{ activeProject.name }}</span>
        <span v-if="activeSession.folder">{{ activeSession.folder }}</span>
        <span v-if="activeSession.hostId">host: {{ activeSession.hostId }}</span>
        <span v-if="activeSession.sandboxId">sandbox: {{ activeSession.sandboxId }}</span>
        <span v-if="activeSession.integrationId">creds: {{ activeSession.integrationId }}</span>
      </div>

      <!-- Degraded / Crash-Loop Recovery Strip -->
      <div v-if="activeSession?.entityId && activeSessionDegraded" class="goal-strip goal-strip--degraded">
        <div class="goal-strip__left">
          <span class="sdot sdot--rose" />
          <span class="goal-strip__badge mono">CRASH RECOVERY PAUSED</span>
          <span class="goal-strip__obj">
            This session hit repeated unexpected exits. Reset the circuit breaker and resume its transcript.
          </span>
        </div>
        <div class="goal-strip__actions">
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            :disabled="recoveringSession"
            @click="recoverDegradedSession"
          >
            {{ recoveringSession ? 'Recovering…' : 'Recover Session' }}
          </button>
        </div>
      </div>

      <!-- Active /goal Status Strip -->
      <div
        v-if="
          activeSession?.entityId &&
          activeSessionGoal &&
          (activeSessionGoal.status === 'active' || activeSessionGoal.status === 'paused')
        "
        class="goal-strip"
        :class="{ 'goal-strip--paused': activeSessionGoal.status === 'paused' }"
      >
        <div class="goal-strip__left">
          <span
            class="sdot"
            :class="activeSessionGoal.status === 'active' ? 'sdot--blue sdot--working' : 'sdot--amber'"
          />
          <span class="goal-strip__badge mono">
            {{ activeSessionGoal.status === 'paused' ? 'GOAL PAUSED' : 'GOAL' }}
          </span>
          <span class="goal-strip__obj" :title="activeSessionGoal.objective">
            {{ activeSessionGoal.objective }}
          </span>
          <span class="goal-strip__iter mono">
            iter {{ activeSessionGoal.iteration }}/{{ activeSessionGoal.max_iterations }}
          </span>
        </div>
        <div class="goal-strip__actions">
          <button
            v-if="activeSessionGoal.status === 'active'"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="goalActionBusy !== null"
            @click="controlActiveGoal('pause')"
          >
            {{ goalActionBusy === 'pause' ? 'Pausing…' : 'Pause' }}
          </button>
          <button
            v-else
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            :disabled="goalActionBusy !== null"
            @click="controlActiveGoal('resume')"
          >
            {{ goalActionBusy === 'resume' ? 'Resuming…' : 'Resume' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm goal-stop-btn"
            :disabled="goalActionBusy !== null"
            @click="controlActiveGoal('stop')"
          >
            {{ goalActionBusy === 'stop' ? 'Stopping…' : 'Stop' }}
          </button>
        </div>
      </div>

      <!-- Collapsible Background Shells & Subagents Panel -->
      <div v-if="showBgPanel && activeSession?.entityId" class="bg-panel">
        <div class="bg-panel__head">
          <span class="bg-panel__title">
            Background Activity
            <span class="mono muted">
              ({{ activeBgSplit.activeShells.length }} shells ·
              {{ activeBgSplit.activeSubagents.length }} subagents)
            </span>
          </span>
          <div class="bg-panel__head-actions">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm bg-panel__refresh-btn"
              :disabled="bgLoading"
              @click="fetchBackgroundActivity(activeSession.entityId, true)"
            >
              {{ bgLoading ? 'Refreshing…' : 'Refresh' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="workMode = 'tmux'"
            >
              Open Terminal
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showBgPanel = false"
            >
              Close
            </button>
          </div>
        </div>

        <div
          v-if="activeBgActivity.shells.length === 0 && activeBgActivity.subagents.length === 0"
          class="bg-panel__empty"
        >
          No active background shells or subagents detected for this session.
        </div>

        <div v-else class="bg-panel__grid">
          <div v-if="activeBgActivity.shells.length > 0" class="bg-panel__section">
            <div class="bg-panel__subhead mono">SHELLS &amp; TASKS</div>
            <div v-for="sh in activeBgActivity.shells" :key="sh.id" class="bg-item">
              <div class="bg-item__row">
                <span class="sdot" :class="sh.status === 'running' ? 'sdot--blue sdot--working' : 'sdot--idle'" />
                <span class="bg-item__cmd mono" :title="sh.command">{{ sh.command }}</span>
                <span class="bg-item__meta mono">
                  {{ sh.pid > 0 ? `pid ${sh.pid} · ${sh.status || 'running'}` : (sh.status || 'running') }}
                </span>
                <div v-if="activeSessionTransport !== 'acp'" class="bg-item__btns">
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    @click="bgInputTargetId = bgInputTargetId === sh.id ? null : sh.id"
                  >
                    Input
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    @click="workMode = 'tmux'"
                  >
                    Terminal
                  </button>
                </div>
              </div>
              <pre v-if="sh.output_preview" class="bg-item__preview mono">{{ sh.output_preview }}</pre>
              <form
                v-if="activeSessionTransport !== 'acp' && bgInputTargetId === sh.id"
                class="bg-input-row"
                @submit.prevent="sendBgShellInput"
              >
                <input
                  v-model="bgInputText"
                  type="text"
                  class="ae-input mono bg-input-field"
                  placeholder="Send keys to terminal…"
                />
                <button
                  type="submit"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  :disabled="bgSendingInput || !bgInputText.trim()"
                >
                  Send
                </button>
              </form>
            </div>
          </div>

          <div
            v-if="activeBgSplit.activeSubagents.length > 0 || activeBgSplit.completedSubagents.length > 0"
            class="bg-panel__section"
          >
            <div class="bg-panel__subhead mono">SUBAGENTS</div>
            <div v-for="sa in activeBgSplit.activeSubagents" :key="sa.id" class="bg-item">
              <div class="bg-item__row">
                <span class="sdot sdot--working-pale" />
                <span class="bg-item__name">{{ sa.name }}</span>
                <span v-if="sa.kind" class="bg-item__tag mono">{{ sa.kind }}</span>
                <span class="bg-item__meta mono">{{ sa.status || 'active' }}</span>
                <button
                  v-if="isKnownChildSession(sa.id)"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  @click="openSubagentSession(sa.id)"
                >
                  Open
                </button>
                <button
                  v-else-if="activeSessionTransport !== 'acp'"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  @click="workMode = 'tmux'"
                >
                  Terminal
                </button>
              </div>
              <div v-if="sa.summary" class="bg-item__summary">{{ sa.summary }}</div>
            </div>

            <div
              v-if="activeBgSplit.activeSubagents.length === 0"
              class="bg-panel__none mono"
            >
              None still running
            </div>

            <!--
              Finished subagents, folded away rather than deleted: they are not work the session
              is waiting on, so they must not be counted, but which agents ran is worth keeping.
            -->
            <div v-if="activeBgSplit.completedSubagents.length > 0" class="bg-panel__done">
              <button
                type="button"
                class="bg-panel__done-toggle mono"
                :aria-expanded="showCompletedSubagents"
                @click="showCompletedSubagents = !showCompletedSubagents"
              >
                <svg
                  class="bg-panel__done-chevron"
                  :class="{ 'bg-panel__done-chevron--open': showCompletedSubagents }"
                  viewBox="0 0 16 16"
                  width="11"
                  height="11"
                  fill="none"
                  aria-hidden="true"
                >
                  <path
                    d="M6 4l4 4-4 4"
                    stroke="currentColor"
                    stroke-width="1.6"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
                <span>
                  Completed ({{ activeBgSplit.completedSubagents.length }})
                </span>
              </button>

              <div v-if="showCompletedSubagents" class="bg-panel__done-list">
                <div
                  v-for="sa in activeBgSplit.completedSubagents"
                  :key="sa.id"
                  class="bg-item bg-item--done"
                >
                  <div class="bg-item__row">
                    <span class="sdot sdot--idle" />
                    <span class="bg-item__name">{{ sa.name }}</span>
                    <span v-if="sa.kind" class="bg-item__tag mono">{{ sa.kind }}</span>
                    <span class="bg-item__meta mono">done</span>
                    <button
                      v-if="isKnownChildSession(sa.id)"
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--xs"
                      @click="openSubagentSession(sa.id)"
                    >
                      Open
                    </button>
                  </div>
                  <div v-if="sa.summary" class="bg-item__summary">{{ sa.summary }}</div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- Inline Session Code Review Strip (viewable directly from the session itself!) -->
      <div
        v-if="activeSessionPendingReviews.length > 0"
        class="session-review-strip"
      >
        <div class="srs-left">
          <span class="srs-badge mono">REVIEW PENDING</span>
          <span class="srs-title">{{ activeSessionPendingReviews[0].title }}</span>
          <span
            v-if="reviewPreview(activeSessionPendingReviews[0]).branch"
            class="srs-branch mono"
          >
            {{ reviewPreview(activeSessionPendingReviews[0]).base_branch ?? 'main' }} ←
            {{ reviewPreview(activeSessionPendingReviews[0]).branch }}
          </span>
          <span class="srs-stats mono">
            <span class="srs-ins">+{{ reviewPreview(activeSessionPendingReviews[0]).total_insertions ?? 0 }}</span>
            <span class="srs-del">-{{ reviewPreview(activeSessionPendingReviews[0]).total_deletions ?? 0 }}</span>
            <span v-if="activeSessionPendingReviews.length > 1" class="muted">
              (+{{ activeSessionPendingReviews.length - 1 }} more)
            </span>
          </span>
        </div>
        <div class="srs-actions">
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @click="router.push({ path: '/code', query: { review: activeSessionPendingReviews[0].id } })"
          >
            Inspect Diff
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="router.push({ path: '/approvals', query: { id: activeSessionPendingReviews[0].id } })"
          >
            Approval Link
          </button>
          <button
            v-if="!isAndroidMobile"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="
              app.openInVsCode({
                project_id: activeProject?.id,
                path: String(reviewPreview(activeSessionPendingReviews[0]).repo_path ?? '') || undefined,
                mode: 'desktop',
              })
            "
          >
            VS Code
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--success ae-btn--sm"
            :disabled="quickApprovingReviewId === activeSessionPendingReviews[0].id"
            @click="quickApproveSessionReview(activeSessionPendingReviews[0].id)"
          >
            {{ quickApprovingReviewId === activeSessionPendingReviews[0].id ? 'Running…' : 'Approve' }}
          </button>
        </div>
      </div>

      <!-- Voice Live Bar (Chat mode on Desktop; Android uses native keyboard dictation) -->
      <div
        v-if="activeSession && workMode === 'chat' && !isAndroidMobile && (recordingVoice || voiceProcessing)"
        class="voice-live-bar"
        :class="{ 'voice-live-bar--processing': voiceProcessing && !recordingVoice }"
      >
        <span
          class="voice-live-dot"
          :class="{ 'voice-live-dot--processing': voiceProcessing && !recordingVoice }"
        />
        <span class="voice-live-state">
          {{
            voiceProcessing && !recordingVoice
              ? 'Processing voice…'
              : settings.voiceMode === 'hold'
                ? `Listening · release ${formatHotkeyLabel(settings.voiceHotkey)} when done`
                : `Listening · press ${formatHotkeyLabel(settings.voiceHotkey)} to stop`
          }}
        </span>
        <span v-if="voiceInterim" class="voice-live-interim">“{{ voiceInterim }}”</span>
        <button
          v-if="recordingVoice"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          style="margin-left: auto"
          @click="stopVoice(true)"
        >
          Finish
        </button>
      </div>

      <!-- Stacked Stage Body: Tmux & Chat stay mounted with preserved geometry for 0ms flicker-free switching -->
      <div class="stage-body">
        <div
          v-if="swipePeek"
          class="session-swipe-peek"
          :class="[
            swipePeek.dir === 'next' ? 'session-swipe-peek--next' : 'session-swipe-peek--prev',
            { 'session-swipe-peek--ready': swipePeek.ready },
          ]"
          aria-hidden="true"
        >
          <span v-if="swipePeek.dir === 'prev'" class="session-swipe-peek__arrow">‹</span>
          <span class="session-swipe-peek__label">{{ swipePeek.label }}</span>
          <span v-if="swipePeek.dir === 'next'" class="session-swipe-peek__arrow">›</span>
        </div>

        <div
          ref="swipeTrackEl"
          class="stage-swipe-track"
        >
        <AeTmuxTerminal
          class="stage-layer"
          :class="{ 'stage-layer--active': Boolean(activeSession?.entityId && activeSessionTransport !== 'acp' && workMode === 'tmux') }"
          :agent-id="activeSessionTransport === 'acp' ? '' : (activeSession?.entityId ?? '')"
          :session-label="activeSession?.label"
          :visible="Boolean(activeSession?.entityId && activeSessionTransport !== 'acp' && workMode === 'tmux')"
        />

        <div
          v-if="activeSession"
          class="chat-pane stage-layer"
          :class="{ 'stage-layer--active': activeSessionTransport === 'acp' || workMode !== 'tmux' || !activeSession.entityId }"
        >
        <div
          ref="streamEl"
          class="stage-stream"
          @scroll.passive="onStreamScroll"
          @wheel.passive="onStreamWheel"
          @pointerdown.passive="onStreamPointerDown"
          @touchstart.passive="onStreamTouchStart"
          @touchmove.passive="onStreamTouchMove"
          @touchend.passive="onStreamTouchEnd"
          @touchcancel="onStreamTouchCancel"
        >
            <div
              v-if="isSessionTranscriptLoading"
              class="stream-loading"
              role="status"
              aria-live="polite"
              aria-busy="true"
            >
              <div class="stream-loading__head">
                <span class="stream-loading__spinner" aria-hidden="true" />
                <span class="stream-loading__text">{{ sessionTranscriptLoadLabel }}</span>
              </div>
              <div class="stream-skeleton" aria-hidden="true">
                <div class="skel-turn skel-turn--user">
                  <span class="skel-bar skel-bar--user" />
                </div>
                <div class="skel-turn skel-turn--agent">
                  <span class="skel-bar skel-bar--meta" />
                  <span class="skel-bar skel-bar--lg" />
                  <span class="skel-bar skel-bar--md" />
                  <span class="skel-bar skel-bar--sm" />
                </div>
                <div class="skel-turn skel-turn--user">
                  <span class="skel-bar skel-bar--user-sm" />
                </div>
                <div class="skel-turn skel-turn--agent">
                  <span class="skel-bar skel-bar--meta" />
                  <span class="skel-bar skel-bar--md" />
                  <span class="skel-bar skel-bar--lg" />
                </div>
              </div>
            </div>

            <div
              v-else-if="
                feedItems.length === 0 &&
                pendingPrompts.length === 0 &&
                !isSessionRunning
              "
              class="stream-welcome"
            >
              <div class="welcome-mark mono">{{ activeSession.runtime }}</div>
              <div class="welcome-name">{{ activeSession.label }}</div>
              <div v-if="activeSession.pending" class="welcome-starting">
                <span class="stream-loading__spinner" aria-hidden="true" />
                <span>Starting on {{ activeSessionHostLabel }}…</span>
                <button
                  type="button"
                  class="welcome-starting__cancel"
                  @click="deleteOrCancelSession(activeSession)"
                >
                  <svg viewBox="0 0 14 14" width="12" height="12" fill="none" aria-hidden="true">
                    <path
                      d="M3.5 3.5l7 7M10.5 3.5l-7 7"
                      stroke="currentColor"
                      stroke-width="1.4"
                      stroke-linecap="round"
                    />
                  </svg>
                  <span>Delete</span>
                </button>
              </div>
              <div
                v-else-if="isSessionTranscriptError"
                class="welcome-error-note"
                role="alert"
              >
                <div class="welcome-error-note__text">
                  {{ activeTranscriptError }}
                </div>
                <button
                  type="button"
                  class="ae-btn ae-btn--sm welcome-error-note__retry"
                  @click="retryActiveTranscript"
                >
                  Retry
                </button>
              </div>
              <div
                v-else-if="isSessionTranscriptOffline || activeTranscriptPagination.offline"
                class="welcome-offline-note"
              >
                Offline — no messages cached on this device for this session. They will sync once
                the connection is back.
              </div>
            </div>

          <div v-else ref="streamFeedEl" class="stream-feed">
            <div v-if="activeTranscriptPagination.hasMore" class="t3-load-older-bar">
              <button
                type="button"
                class="t3-load-older-btn"
                :disabled="activeTranscriptPagination.loading || activeTranscriptPagination.offline"
                @click="loadOlderTranscriptMessages()"
              >
                <span
                  v-if="activeTranscriptPagination.loading"
                  class="t3-inline-spinner"
                  aria-hidden="true"
                />
                <span>
                  {{
                    activeTranscriptPagination.loading
                      ? 'Loading older messages…'
                      : activeTranscriptPagination.offline
                        ? activeTranscriptPagination.remainingCount > 0
                          ? `Reconnect to load ${activeTranscriptPagination.remainingCount} earlier messages`
                          : 'Reconnect to load earlier messages'
                        : activeTranscriptPagination.remainingCount > 0
                          ? `Load older messages (${activeTranscriptPagination.remainingCount} earlier)`
                          : 'Load older messages'
                  }}
                </span>
              </button>
            </div>
            <AeChatFeed
              ref="chatFeedRef"
              :items="renderedFeedItems"
              :agent-label="activeSession.runtime"
              :working="activeSession.status === 'working'"
              :attachment-base-url="attachmentBaseUrl"
              :can-manage-queued="findMatchingServerQueueItem"
              @turn-contextmenu="openFeedTurnContextMenu"
              @edit-queued="onFeedEditQueued"
              @revoke-queued="onFeedRevokeQueued"
              @resend-pending="handleResendPendingBubble"
              @dismiss-pending="handleDismissPendingBubble"
            />

            <div
              v-if="isSessionRunning"
              class="t3-working-row"
              :class="{ 't3-working-row--awaiting': isSessionAwaitingBackgroundWork || isActiveSessionPalerThinking }"
            >
              <span
                class="sdot"
                :class="
                  isSessionAwaitingBackgroundWork || isActiveSessionPalerThinking
                    ? 'sdot--working-pale'
                    : 'sdot--blue sdot--working'
                "
              />
              <span v-if="isSessionAwaitingBackgroundWork">
                Waiting on
                {{ awaitingBackgroundCount > 0 ? awaitingBackgroundCount : '' }}
                background {{ awaitingBackgroundCount === 1 ? 'job' : 'jobs' }}…
              </span>
              <span
                v-else
                class="t3-working-label t3-working-activity"
                :title="activeSessionWorkingDisplay.title"
              >
                <span
                  class="ae-shimmer-text t3-working-activity__label"
                  :class="{
                    't3-working-activity__label--descriptive': activeSessionWorkingDisplay.descriptive,
                  }"
                >
                  {{ activeSessionWorkingDisplay.label.replace(/…$/, '') }}
                </span>
                <code v-if="activeSessionWorkingDisplay.detail" class="t3-working-activity__detail mono">
                  {{ activeSessionWorkingDisplay.detail }}
                </code>
                <span class="t3-working-dots" aria-hidden="true"><i /><i /><i /></span>
              </span>
              <button
                v-if="activeSessionBackgroundBadge && activeSession.entityId"
                type="button"
                class="t3-bg-badge"
                :title="`Show background shells & subagents (${activeSessionBackgroundBadge})`"
                @click="showBgPanel = true; void fetchBackgroundActivity(activeSession.entityId, false)"
              >
                <span class="sdot sdot--working-pale" />
                <span>{{ activeSessionBackgroundBadge }}</span>
              </button>
              <button
                v-if="activeSession.entityId && !isSessionAwaitingBackgroundWork"
                type="button"
                class="t3-interrupt-link"
                :disabled="interrupting"
                title="Interrupt current turn (Esc)"
                @click="interruptActiveSession()"
              >
                <span class="t3-interrupt-link__full">{{ interrupting ? 'Stopping…' : 'Esc to interrupt' }}</span>
                <span class="t3-interrupt-link__short">{{ interrupting ? 'Stopping…' : 'Stop' }}</span>
              </button>
              <button
                v-else-if="activeSession.entityId"
                type="button"
                class="t3-interrupt-link"
                title="Show background shells & subagents"
                @click="showBgPanel = true; void fetchBackgroundActivity(activeSession.entityId, false)"
              >
                View
              </button>
            </div>
            <div
              v-else-if="showFinalizingSkeleton"
              class="t3-finalizing-skeleton skel-turn skel-turn--agent"
              role="status"
              aria-live="polite"
              aria-label="Loading response"
            >
              <span class="skel-bar skel-bar--meta" aria-hidden="true" />
              <span class="skel-bar skel-bar--lg" aria-hidden="true" />
              <span class="skel-bar skel-bar--md" aria-hidden="true" />
              <span class="skel-bar skel-bar--sm" aria-hidden="true" />
            </div>
          </div>
        </div>

        <!-- Floating Non-Forcing Scroll Jump-to-Bottom Toast -->
        <div v-if="!isUserNearBottom && feedItems.length > 0" class="t3-jump-wrap">
          <button
            type="button"
            class="t3-jump-pill"
            @click="jumpToBottomSmooth"
          >
            <svg viewBox="0 0 12 12" width="11" height="11" fill="none" aria-hidden="true">
              <path d="M2.5 4.5L6 8L9.5 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <span>
              {{
                unseenMessagesCount > 0
                  ? `New messages (${unseenMessagesCount}) · Jump to bottom`
                  : 'Jump to bottom'
              }}
            </span>
          </button>
        </div>

        <!-- Floating T3 Code Multi-Line Composer Dock + Queued Chats Tray -->
        <div class="t3-composer-shell">
          <!-- Unified Subway-Tunnel Offline / Reconnecting Banner -->
          <div v-if="showOfflineBanner" class="t3-offline-banner" role="status" aria-live="polite">
            <div class="t3-offline-banner__left">
              <span class="sdot sdot--amber sdot--pulse" />
              <span class="t3-offline-banner__text">{{ offlineBannerText }}</span>
              <span v-if="offlineQueuedCount > 0" class="t3-offline-banner__queue mono">
                {{ offlineQueuedCount }} queued
              </span>
            </div>
            <div style="display: inline-flex; align-items: center; gap: 6px; flex-shrink: 0">
              <button
                v-if="app.syncAuthExpired"
                type="button"
                class="ae-btn ae-btn--sm ae-btn--primary"
                :disabled="signingInFromBanner"
                @click="openReconnectSetup"
              >
                {{ signingInFromBanner ? 'Signing in…' : 'Sign in' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm t3-offline-reconnect-btn"
                :class="{ 't3-offline-reconnect-btn--busy': reconnectingNow }"
                :disabled="reconnectingNow || settings.simulatedOffline"
                @click="handleReconnectNow"
              >
                <span v-if="reconnectingNow" class="t3-inline-spinner" aria-hidden="true" />
                <span>{{ reconnectingNow ? 'Reconnecting…' : 'Reconnect now' }}</span>
              </button>
              <span
                v-if="reconnectFeedback && !reconnectingNow"
                class="t3-reconnect-feedback mono"
                :class="
                  reconnectFeedback.tone === 'ok'
                    ? 't3-reconnect-feedback--ok'
                    : 't3-reconnect-feedback--fail'
                "
              >
                {{ reconnectFeedback.text }}
              </span>
            </div>
          </div>

          <!-- Disconnected-Station Guard Banner: session lives on a currently offline remote Station -->
          <div
            v-if="activeSessionOfflineInfra"
            class="t3-station-offline-banner"
          >
            <div class="t3-station-offline-banner__left">
              <span class="sdot sdot--amber sdot--pulse" />
              <span>
                <strong>{{ activeSessionOfflineInfra.name }}</strong> is offline — prompts sent here queue safely on the server and auto-run when it reconnects.
              </span>
            </div>
            <div class="t3-station-offline-banner__actions">
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="probingOfflineInfra"
                @click="retryOfflineInfraProbe(activeSessionOfflineInfra.id)"
              >
                {{ probingOfflineInfra ? 'Probing…' : 'Retry Probe' }}
              </button>
              <button
                v-if="healthyFallbackInfra"
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="openSpawnModalOnInfra(healthyFallbackInfra.infra_id)"
              >
                New on {{ healthyFallbackInfra.label }}
              </button>
            </div>
          </div>

          <!-- Instant Answer-Sent Confirmation Pill -->
          <div
            v-if="
              recentlyAnsweredBanner &&
              recentlyAnsweredBanner.agentId === activeSession.entityId &&
              !activeSessionInteractiveApproval
            "
            class="t3-answered-pill"
            role="status"
          >
            <span
              class="sdot"
              :class="recentlyAnsweredBanner.sending ? 'sdot--blue sdot--working' : 'sdot--emerald'"
            />
            <span class="t3-answered-pill__label">
              {{ recentlyAnsweredBanner.sending ? 'Sending answer:' : 'Answer sent:' }}
            </span>
            <span class="t3-answered-pill__text">{{ recentlyAnsweredBanner.answer }}</span>
          </div>

          <!-- Inline Interactive Approval / ask_user Q&A Bar -->
          <div
            v-if="activeSessionInteractiveApproval"
            class="t3-interactive-card"
            role="region"
            aria-label="Interactive session request"
          >
            <div class="t3-interactive-card__head">
              <span class="sdot sdot--amber sdot--pulse" />
              <span class="t3-interactive-badge mono">
                {{
                  formatKind(activeSessionInteractiveApproval.kind) === 'user_question'
                    ? 'QUESTION'
                    : formatKind(activeSessionInteractiveApproval.kind) === 'access_request'
                      ? 'ACCESS REQUEST'
                      : 'APPROVAL'
                }}
              </span>
              <span class="t3-interactive-title">
                {{ activeSessionInteractiveApproval.title }}
              </span>
              <span
                v-if="
                  formatKind(activeSessionInteractiveApproval.kind) === 'user_question' &&
                  approvalIsMultiSelect(activeSessionInteractiveApproval) &&
                  approvalQuestionOptions(activeSessionInteractiveApproval).length > 0
                "
                class="t3-qa-multi-tag mono"
              >
                Select all that apply
              </span>
            </div>

            <div
              v-if="
                formatKind(activeSessionInteractiveApproval.kind) === 'user_question'
                  ? approvalQuestionFullText(activeSessionInteractiveApproval) !==
                    activeSessionInteractiveApproval.title.trim()
                  : Boolean(
                      String(
                        approvalPreviewObj(activeSessionInteractiveApproval).question ||
                          activeSessionInteractiveApproval.summary ||
                          ''
                      ).trim()
                    )
              "
              class="t3-interactive-body"
            >
              {{
                formatKind(activeSessionInteractiveApproval.kind) === 'user_question'
                  ? approvalQuestionFullText(activeSessionInteractiveApproval)
                  : String(
                      approvalPreviewObj(activeSessionInteractiveApproval).question ||
                        activeSessionInteractiveApproval.summary
                    )
              }}
            </div>
            <div
              v-if="
                formatKind(activeSessionInteractiveApproval.kind) === 'user_question' &&
                approvalQuestionContext(activeSessionInteractiveApproval)
              "
              class="t3-interactive-context"
            >
              {{ approvalQuestionContext(activeSessionInteractiveApproval) }}
            </div>

            <!-- Case 1: user_question Q&A options + free-text answer -->
            <template v-if="formatKind(activeSessionInteractiveApproval.kind) === 'user_question'">
              <div
                v-if="approvalQuestionOptions(activeSessionInteractiveApproval).length > 0"
                class="t3-qa-options"
              >
                <button
                  v-for="(opt, optIdx) in approvalQuestionOptions(activeSessionInteractiveApproval)"
                  :key="opt"
                  type="button"
                  class="t3-qa-opt-btn"
                  :role="approvalIsMultiSelect(activeSessionInteractiveApproval) ? 'checkbox' : undefined"
                  :aria-checked="
                    approvalIsMultiSelect(activeSessionInteractiveApproval)
                      ? qaSelectedOptions.includes(opt)
                      : undefined
                  "
                  :class="{
                    't3-qa-opt-btn--recommended': isRecommendedOption(opt),
                    't3-qa-opt-btn--selected':
                      approvalIsMultiSelect(activeSessionInteractiveApproval) &&
                      qaSelectedOptions.includes(opt),
                  }"
                  :disabled="submittingInteractive"
                  @click="onInlineQuestionOptionClick(activeSessionInteractiveApproval, opt)"
                >
                  <span
                    v-if="approvalIsMultiSelect(activeSessionInteractiveApproval)"
                    class="t3-qa-opt-check"
                    :class="{ 't3-qa-opt-check--on': qaSelectedOptions.includes(opt) }"
                    aria-hidden="true"
                  >
                    <svg
                      v-if="qaSelectedOptions.includes(opt)"
                      viewBox="0 0 12 12"
                      width="10"
                      height="10"
                      fill="none"
                    >
                      <path
                        d="M2.4 6.2L5 8.8L9.6 3.5"
                        stroke="currentColor"
                        stroke-width="1.75"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                      />
                    </svg>
                  </span>
                  <span class="t3-qa-opt-num mono">{{ optIdx + 1 }}</span>
                  <span class="t3-qa-opt-label">{{ displayQuestionOptionLabel(opt) }}</span>
                </button>
              </div>
              <form
                v-if="
                  approvalAllowsFreeText(activeSessionInteractiveApproval) ||
                  approvalQuestionOptions(activeSessionInteractiveApproval).length === 0
                "
                class="t3-qa-form"
                @submit.prevent="submitUserQuestionAnswer(activeSessionInteractiveApproval.id)"
              >
                <input
                  v-model="qaFreeAnswer"
                  type="text"
                  class="ae-input t3-qa-input"
                  :placeholder="
                    approvalIsMultiSelect(activeSessionInteractiveApproval) &&
                    approvalQuestionOptions(activeSessionInteractiveApproval).length > 0
                      ? 'Add optional note…'
                      : 'Type your answer…'
                  "
                  :disabled="submittingInteractive"
                />
                <button
                  type="submit"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="
                    submittingInteractive ||
                    (approvalIsMultiSelect(activeSessionInteractiveApproval)
                      ? qaSelectedOptions.length === 0 && !qaFreeAnswer.trim()
                      : !qaFreeAnswer.trim())
                  "
                >
                  {{
                    submittingInteractive
                      ? 'Sending…'
                      : approvalIsMultiSelect(activeSessionInteractiveApproval) &&
                          qaSelectedOptions.length > 0
                        ? `Submit (${qaSelectedOptions.length})`
                        : 'Submit'
                  }}
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  :disabled="submittingInteractive"
                  @click="decideInlineApproval(activeSessionInteractiveApproval.id, false)"
                >
                  Dismiss
                </button>
              </form>
              <div v-else class="t3-interactive-actions">
                <button
                  v-if="approvalIsMultiSelect(activeSessionInteractiveApproval)"
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="submittingInteractive || qaSelectedOptions.length === 0"
                  @click="submitUserQuestionAnswer(activeSessionInteractiveApproval.id)"
                >
                  {{
                    submittingInteractive
                      ? 'Sending…'
                      : qaSelectedOptions.length > 0
                        ? `Submit (${qaSelectedOptions.length})`
                        : 'Submit'
                  }}
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  :disabled="submittingInteractive"
                  @click="decideInlineApproval(activeSessionInteractiveApproval.id, false)"
                >
                  Dismiss
                </button>
              </div>
            </template>

            <!-- Case 2: access_request / generic approval -->
            <div v-else class="t3-interactive-actions">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="submittingInteractive"
                @click="decideInlineApproval(activeSessionInteractiveApproval.id, true)"
              >
                Allow
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm t3-deny-btn"
                :disabled="submittingInteractive"
                @click="decideInlineApproval(activeSessionInteractiveApproval.id, false)"
              >
                Deny
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="workMode = 'tmux'"
              >
                Open Terminal
              </button>
            </div>
          </div>

          <!-- Live TUI Interactive Approval Prompt (Auto mode / permission prompt) -->
          <div
            v-else-if="activeLiveInteractivePrompt && formattedLiveInteractivePrompt"
            class="t3-interactive-card"
            role="region"
            aria-label="Live terminal permission prompt"
          >
            <div class="t3-interactive-card__head">
              <span class="sdot sdot--amber sdot--pulse" />
              <span class="t3-interactive-badge mono">{{ formattedLiveInteractivePrompt.badge }}</span>
              <span
                v-if="formattedLiveInteractivePrompt.category"
                class="t3-interactive-cat mono"
              >
                {{ formattedLiveInteractivePrompt.category }}
              </span>
              <span
                v-if="formattedLiveInteractivePrompt.toolLabel"
                class="t3-interactive-tool mono"
              >
                {{ formattedLiveInteractivePrompt.toolLabel }}
              </span>
            </div>
            <div class="t3-interactive-headline">
              {{ formattedLiveInteractivePrompt.headline }}
            </div>
            <pre
              v-if="formattedLiveInteractivePrompt.details"
              class="t3-interactive-details mono"
            >{{ formattedLiveInteractivePrompt.details }}</pre>
            <div class="t3-interactive-actions">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="submittingInteractive"
                @click="respondLiveInteractivePrompt('allow_once')"
              >
                Allow Once
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm t3-always-allow-btn"
                :disabled="submittingInteractive"
                @click="respondLiveInteractivePrompt('allow_always')"
              >
                Always Allow
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm t3-deny-btn"
                :disabled="submittingInteractive"
                @click="respondLiveInteractivePrompt('deny')"
              >
                Deny
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="workMode = 'tmux'"
              >
                Open Terminal
              </button>
            </div>
          </div>

          <!-- Docked Queued Chats Tray (always visible above composer with Quick Send / Inline Edit / Revoke) -->
          <div v-if="activeQueuedPrompts.length > 0" class="t3-queue-tray">
            <div class="t3-queue-tray__head">
              <div class="t3-queue-tray__title">
                <span class="sdot sdot--amber sdot--pulse" />
                <span>Queued ({{ activeQueuedPrompts.length }})</span>
              </div>
              <span class="t3-queue-tray__hint">
                {{
                  queueTrayHint({
                    pending: activeSession.pending,
                    offline: showOfflineBanner,
                    infraOffline:
                      !!activeSessionOfflineInfra ||
                      activeQueuedPrompts.some((q) => Boolean(q.waiting_for_infra)),
                    status: activeSession.status,
                  })
                }}
              </span>
            </div>

            <div class="t3-queue-list">
              <div
                v-for="(qItem, qIdx) in activeQueuedPrompts"
                :key="qItem.id"
                class="t3-queue-item"
                :class="{
                  't3-queue-item--editing': recalledQueueItem?.id === qItem.id,
                  't3-queue-item--sending': sendingQueueIds.has(qItem.id),
                }"
              >
                <span class="t3-queue-idx mono">{{ qIdx + 1 }}</span>

                <span class="t3-queue-text" :title="qItem.prompt">{{ qItem.prompt }}</span>
                <span v-if="recalledQueueItem?.id === qItem.id" class="ae-pill ae-pill--amber t3-queue-pill">
                  editing
                </span>
                <span
                  v-else-if="isHeldElsewhere(qItem)"
                  class="ae-pill ae-pill--muted t3-queue-pill"
                  title="Being edited on another screen. It will send once that edit is finished."
                >
                  paused
                </span>
                <span
                  v-else-if="qItem.origin === 'pending_spawn'"
                  class="ae-pill ae-pill--amber"
                  style="font-size: 10px; padding: 1px 6px; flex-shrink: 0"
                >
                  starting…
                </span>
                <span
                  v-else-if="qItem.origin === 'offline_outbox'"
                  class="ae-pill"
                  :class="
                    qItem.outboxStranded
                      ? 'ae-pill--amber'
                      : qItem.outboxStatus === 'failed'
                        ? 'ae-pill--rose'
                        : qItem.outboxStatus === 'ambiguous_retry'
                          ? 'ae-pill--violet'
                          : qItem.outboxStatus === 'in_flight'
                            ? 'ae-pill--blue'
                            : 'ae-pill--amber'
                  "
                  :title="
                    qItem.outboxStranded
                      ? `Recorded for ${formatOutboxOriginHost(qItem.outboxServerOrigin) || 'another server'} — will not auto-send to this server. Click × to discard.`
                      : qItem.outboxStatus === 'ambiguous_retry'
                        ? 'Transmitted before disconnect — verifying outcome with idempotency key. Click × to discard.'
                        : undefined
                  "
                  style="font-size: 10px; padding: 1px 6px; flex-shrink: 0"
                >
                  {{
                    qItem.outboxStranded
                      ? 'other server'
                      : qItem.outboxStatus === 'failed'
                        ? 'send failed'
                        : qItem.outboxStatus === 'ambiguous_retry'
                          ? 'verifying'
                          : qItem.outboxStatus === 'in_flight'
                            ? 'sending…'
                            : 'offline'
                  }}
                </span>
                <span
                  v-else-if="qItem.waiting_for_infra"
                  class="ae-pill ae-pill--amber"
                  style="font-size: 10px; padding: 1px 6px; flex-shrink: 0"
                >
                  waiting for machine
                </span>
                <div v-if="recalledQueueItem?.id !== qItem.id" class="t3-queue-actions">
                  <button
                    v-if="
                      qItem.origin !== 'pending_spawn' &&
                      !qItem.outboxStranded &&
                      (qItem.origin !== 'offline_outbox' || qItem.outboxStatus === 'failed')
                    "
                    type="button"
                    class="t3-queue-send-btn"
                    :class="{
                      't3-queue-send-btn--sending': sendingQueueIds.has(qItem.id),
                      't3-queue-send-btn--armed':
                        composerCtrlCue.target.kind === 'queued' &&
                        composerCtrlCue.target.id === qItem.id,
                    }"
                    :disabled="sendingQueueIds.has(qItem.id)"
                    :title="
                      qItem.outboxStatus === 'failed'
                        ? 'Retry sending queued prompt'
                        : activeSessionTransport === 'acp'
                          ? 'Push into active turn without interrupting'
                          : 'Interrupt current turn & send immediately'
                    "
                    @click="quickSendQueuedPrompt(qItem)"
                  >
                    <span
                      v-if="sendingQueueIds.has(qItem.id)"
                      class="t3-inline-spinner"
                      aria-hidden="true"
                    />
                    <svg v-else viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
                      <path d="M9.2 1.8L3.8 9h4l-1 5.2L12.2 7h-4l1-5.2Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
                    </svg>
                    <span>
                      <template v-if="sendingQueueIds.has(qItem.id)">Sending…</template>
                      <template v-else-if="qItem.outboxStatus === 'failed'">Retry</template>
                      <template v-else>
                        Send now<span class="t3-queue-send-hint"> (Ctrl+Enter sends the newest)</span>
                      </template>
                    </span>
                  </button>
                  <button
                    v-if="qItem.origin !== 'offline_outbox' || (qItem.outboxStatus === 'queued' && !qItem.outboxStranded)"
                    type="button"
                    class="t3-queue-icon-btn"
                    :disabled="sendingQueueIds.has(qItem.id)"
                    title="Edit in the prompt box"
                    aria-label="Edit queued prompt"
                    @click="startEditQueuedPrompt(qItem)"
                  >
                    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                      <path d="M11.3 2.5a1.5 1.5 0 0 1 2.2 2.1l-7.2 7.3-3 .8.8-3 7.2-7.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
                    </svg>
                  </button>
                  <button
                    type="button"
                    class="t3-queue-icon-btn t3-queue-icon-btn--danger"
                    :disabled="sendingQueueIds.has(qItem.id)"
                    :title="
                      qItem.outboxStranded
                        ? 'Discard stranded outbox entry'
                        : qItem.outboxStatus === 'ambiguous_retry' || qItem.outboxStatus === 'in_flight'
                          ? 'Discard from outbox (may have already reached server)'
                          : 'Revoke from queue'
                    "
                    :aria-label="
                      qItem.outboxStranded || qItem.outboxStatus === 'ambiguous_retry' || qItem.outboxStatus === 'in_flight'
                        ? 'Discard outbox prompt'
                        : 'Revoke queued prompt'
                    "
                    @click="removeQueuedPrompt(qItem)"
                  >
                    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                      <path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                    </svg>
                  </button>
                </div>
              </div>
            </div>
          </div>

          <form
            class="t3-composer-box"
            :class="{ 't3-composer-box--drag': dragOverComposer }"
            @submit.prevent="handleComposerSubmit"
            @dragover="onComposerDragOver"
            @dragleave="onComposerDragLeave"
            @drop="onComposerDrop"
          >
            <!-- Editing a queued prompt: Enter saves it, it does not send -->
            <div v-if="isRecalling" class="t3-recall-bar">
              <span class="t3-recall-bar__dot" aria-hidden="true" />
              <span class="t3-recall-bar__label">
                Editing queued message <strong>{{ recallLabel }}</strong>
              </span>
              <span v-if="queueHoldState === 'paused'" class="t3-recall-bar__state">
                Paused until you save or cancel
              </span>
              <span v-else-if="queueHoldState === 'off'" class="t3-recall-bar__state">
                Can't be paused, so it may send before you save
              </span>
              <span class="t3-recall-bar__actions">
                <button type="button" class="ae-btn ae-btn--ghost ae-btn--xs" @click="queueEdit.cancel()">
                  Cancel
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  :disabled="queueEdit.saving.value"
                  @click="queueEdit.save()"
                >
                  {{ queueEdit.saving.value ? 'Saving…' : 'Save' }}
                </button>
              </span>
            </div>

            <!-- Subtle /goal Command Hint Pill -->
            <div v-if="isTypingGoalCommand" class="t3-goal-hint-bar">
              <span class="t3-goal-hint-pill mono">/goal</span>
              <span class="t3-goal-hint-desc">
                Autonomous continuation loop · also supports <span class="mono">/goal pause</span>, <span class="mono">resume</span>, <span class="mono">stop</span>
              </span>
            </div>
            <!-- Pasted / Attached Image Thumbnails -->
            <div v-if="pastedImages.length > 0" class="t3-attach-strip">
              <div
                v-for="img in pastedImages"
                :key="img.id"
                class="t3-attach-thumb"
                :class="{
                  't3-attach-thumb--uploading': img.status === 'uploading',
                  't3-attach-thumb--error': img.status === 'error',
                }"
              >
                <img
                  :src="img.dataUrl"
                  :alt="img.name"
                  class="t3-attach-thumb__img"
                  @click="lightboxImageUrl = img.dataUrl"
                />
                <div
                  v-if="img.status === 'uploading'"
                  class="t3-attach-thumb__overlay"
                  role="progressbar"
                  :aria-valuenow="Math.round(img.progress)"
                  aria-valuemin="0"
                  aria-valuemax="100"
                  aria-label="Uploading screenshot"
                  title="Uploading to session host (you can still send)"
                >
                  <svg class="t3-attach-ring" viewBox="0 0 32 32" width="28" height="28" aria-hidden="true">
                    <circle class="t3-attach-ring__track" cx="16" cy="16" r="12" />
                    <circle
                      class="t3-attach-ring__fill"
                      cx="16"
                      cy="16"
                      r="12"
                      :stroke-dasharray="computeProgressRingMetrics(img.progress, 12).circumference"
                      :stroke-dashoffset="computeProgressRingMetrics(img.progress, 12).dashoffset"
                    />
                  </svg>
                </div>
                <button
                  v-else-if="img.status === 'error'"
                  type="button"
                  class="t3-attach-thumb__overlay t3-attach-thumb__overlay--error"
                  :title="`Upload failed: ${img.uploadError || 'Click to retry'}`"
                  aria-label="Retry screenshot upload"
                  @click.stop="retryPastedImageUpload(img)"
                >
                  <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M21 12a9 9 0 1 1-2.64-6.36" />
                    <polyline points="21 3 21 9 15 9" />
                  </svg>
                </button>
                <button
                  type="button"
                  class="t3-attach-thumb__remove"
                  title="Remove image"
                  aria-label="Remove image"
                  @click="removePastedImage(img.id)"
                >
                  ×
                </button>
              </div>
            </div>

            <!-- Optional WebSocket Live Collab Indicator (Multi-Cursor Presence & Org Teammate Previews) -->
            <div
              v-if="
                settings.collabEnabled &&
                (collabMirrorSourceLabel || collabTeammateDrafts.length > 0 || collabDraftPeers.length > 0)
              "
              class="t3-collab-strip"
            >
              <span
                v-if="collabMirrorSourceLabel"
                class="t3-collab-pill t3-collab-pill--live"
              >
                <span class="t3-collab-dot" aria-hidden="true" />
                Live draft from {{ collabMirrorSourceLabel }}
              </span>
              <span
                v-for="peer in collabDraftPeers"
                :key="peer.actor.client_id"
                class="t3-collab-pill"
                :class="{ 't3-collab-pill--live': peer.activity === 'typing' }"
              >
                <span
                  class="t3-collab-dot"
                  :style="{ backgroundColor: assignCollaboratorColor(peer.actor.client_id).caret }"
                  aria-hidden="true"
                />
                {{ formatCollaboratorLabel(peer.actor, collab.selfActor?.user_id) }}
                <span v-if="peer.activity === 'typing'" class="t3-collab-pill__state">typing</span>
              </span>
              <div
                v-for="td in collabTeammateDrafts"
                :key="td.updated_by.user_id"
                class="t3-collab-teammate"
              >
                <span class="t3-collab-dot" aria-hidden="true" />
                <strong class="t3-collab-teammate__who">
                  {{ formatCollaboratorLabel(td.updated_by, collab.selfActor?.user_id) }} drafting:
                </strong>
                <span class="t3-collab-teammate__text">{{ td.text }}</span>
              </div>
            </div>

            <div class="t3-composer-editor-wrap">
              <AeCollabCursorsOverlay
                v-if="settings.collabEnabled && !isRecalling && collabComposerCursorPeers.length > 0"
                :textarea-el="composerEl"
                :text="promptText"
                :peers="collabComposerCursorPeers"
                :self-user-id="collab.selfActor?.user_id"
                :layout-tick="composerCursorLayoutTick"
              />
              <textarea
                ref="composerEl"
                v-model="promptText"
                rows="1"
                class="t3-composer-textarea"
                :class="{ 't3-composer-textarea--editing': isRecalling }"
                placeholder=""
                aria-label="Message"
                @focus="onComposerFocus"
                @keydown="onComposerKeydown"
                @keyup="scheduleCollabCursorPresence(false)"
                @mouseup="scheduleCollabCursorPresence(false)"
                @click="scheduleCollabCursorPresence(false)"
                @select="scheduleCollabCursorPresence(false)"
                @paste="onComposerPaste"
                @input="scheduleComposerResize"
              />
            </div>

            <input
              ref="imageInputEl"
              type="file"
              accept="image/*"
              multiple
              style="display: none"
              @change="onImageFilePicked"
            />

            <div v-if="draftAgentIdHints.length" class="t3-composer-idhints">
              <span
                v-for="h in draftAgentIdHints"
                :key="h.id"
                class="t3-composer-idhint"
                :class="{ 't3-composer-idhint--unknown': !h.resolved }"
                :title="h.id"
              >
                <template v-if="h.resolved">
                  {{ h.resolved.name }}
                  <span class="t3-composer-idhint__meta"
                    >{{ h.resolved.runtime }} &middot; {{ h.resolved.status }}</span
                  >
                </template>
                <template v-else>{{ h.id }} &mdash; not a known session</template>
              </span>
            </div>

            <div class="t3-composer-bar">
              <div class="t3-composer-bar__left">
                <button
                  type="button"
                  class="t3-dock-btn"
                  title="Attach image (or paste with Ctrl+V / drag & drop)"
                  aria-label="Attach image"
                  @click="triggerImagePicker"
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                    <rect x="2" y="2.6" width="12" height="10.8" rx="2" stroke="currentColor" stroke-width="1.35" />
                    <circle cx="5.6" cy="6.1" r="1.1" fill="currentColor" />
                    <path d="M2.6 11.4l3.1-3 2.3 2.2 1.9-1.8 3.5 3.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                </button>

                <div v-if="!isAndroidMobile && isVoiceExtensionEnabled" class="voice-group">
                  <button
                    type="button"
                    class="t3-dock-btn"
                    :class="{
                      't3-dock-btn--rec': recordingVoice,
                      't3-dock-btn--proc': voiceProcessing && !recordingVoice,
                    }"
                    :title="
                      settings.voiceMode === 'hold'
                        ? `Hold to talk (${formatHotkeyLabel(settings.voiceHotkey)}) — Right-click for options`
                        : `Toggle voice (${formatHotkeyLabel(settings.voiceHotkey)}) — Right-click for options`
                    "
                    @pointerdown="onMicPointerDown"
                    @pointerup="onMicPointerUp"
                    @pointerleave="onMicPointerUp"
                    @pointercancel="onMicPointerUp"
                    @click="onMicClick"
                    @contextmenu.prevent="openVoicePopover($event, 'above')"
                  >
                    <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                      <rect x="5.75" y="2" width="4.5" height="7.5" rx="2.25" stroke="currentColor" stroke-width="1.4" />
                      <path
                        d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.2"
                        stroke="currentColor"
                        stroke-width="1.4"
                        stroke-linecap="round"
                      />
                    </svg>
                  </button>

                  <button
                    type="button"
                    class="t3-hotkey-pill mono"
                    :class="{ 't3-hotkey-pill--open': showVoicePopover }"
                    title="Voice hotkey & Hold/Toggle mode"
                    @click.stop="toggleVoicePopover($event, 'above')"
                    @contextmenu.prevent="openVoicePopover($event, 'above')"
                  >
                    <span>{{ settings.voiceMode === 'hold' ? 'Hold' : 'Toggle' }}</span>
                    <span class="t3-hotkey-kbd">{{ formatHotkeyLabel(settings.voiceHotkey) }}</span>
                  </button>
                </div>

                <button
                  v-if="activeSession.entityId && activeSessionModelRuntime"
                  type="button"
                  class="t3-model-pill mono"
                  :title="`Model & effort: ${activeSessionModelBadge} (click to change)`"
                  aria-label="Choose model version and reasoning effort"
                  @click="openModelModal()"
                >
                  <span class="t3-model-pill__rt">{{ activeSession.runtime }}</span>
                  <span class="t3-model-pill__sep" aria-hidden="true">·</span>
                  <span class="t3-model-pill__val">{{ activeSessionModelBadge }}</span>
                  <svg viewBox="0 0 12 12" width="10" height="10" fill="none" class="t3-model-pill__chev" aria-hidden="true">
                    <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                </button>
                <span v-else class="t3-dock-meta mono">{{ activeSession.runtime }}</span>
              </div>

              <div class="t3-composer-bar__right">
                <button
                  v-if="isSessionActivelyWorking && activeSession.entityId"
                  type="button"
                  class="t3-stop-btn"
                  :disabled="interrupting"
                  title="Interrupt current turn (Esc)"
                  @click="interruptActiveSession()"
                >
                  <span class="t3-stop-square" />
                  <span>{{ interrupting ? 'Stopping' : 'Stop' }}</span>
                </button>

                <button
                  v-if="
                    !isRecalling &&
                    isSessionActivelyWorking &&
                    activeSession.entityId &&
                    (promptText.trim() || pastedImages.length > 0)
                  "
                  type="button"
                  class="t3-quick-send-btn"
                  :class="{ 't3-quick-send-btn--armed': composerCtrlCue.highlightSendNow }"
                  :disabled="composerSendProgress.busy"
                  :aria-busy="composerSendProgress.busy"
                  :title="
                    activeSessionTransport === 'acp'
                      ? 'Push into active turn without interrupting (Ctrl+Enter)'
                      : 'Interrupt current turn & send immediately (Ctrl+Enter)'
                  "
                  @click="sendPrompt(true)"
                >
                  <span
                    v-if="composerSendProgress.busy"
                    class="stream-loading__spinner stream-loading__spinner--xs"
                    aria-hidden="true"
                  />
                  <svg v-else viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                    <path d="M9.2 1.8L3.8 9h4l-1 5.2L12.2 7h-4l1-5.2Z" stroke="currentColor" stroke-width="1.45" stroke-linejoin="round" />
                  </svg>
                  <span class="t3-quick-send-label">{{
                    composerSendProgress.busy ? composerSendProgress.label : 'Send now'
                  }}</span>
                  <span class="t3-quick-send-short">{{
                    composerSendProgress.busy ? composerSendProgress.shortLabel : 'Now'
                  }}</span>
                </button>

                <button
                  v-if="
                    promptText.trim() ||
                    pastedImages.length > 0 ||
                    !isSessionActivelyWorking ||
                    composerCtrlCue.forceShowSubmitForQueued
                  "
                  type="submit"
                  class="t3-send-btn"
                  :class="{
                    't3-send-btn--queue':
                      isSessionActivelyWorking &&
                      !composerCtrlCue.demoteSubmitButton &&
                      !composerCtrlCue.forceShowSubmitForQueued,
                    't3-send-btn--demoted': composerCtrlCue.demoteSubmitButton,
                    't3-send-btn--force-queued': composerCtrlCue.forceShowSubmitForQueued,
                  }"
                  :disabled="
                    (!promptText.trim() &&
                      pastedImages.length === 0 &&
                      !composerCtrlCue.forceShowSubmitForQueued) ||
                    composerSendProgress.busy
                  "
                  :aria-busy="composerSendProgress.busy"
                  :aria-label="composerSendProgress.label"
                  :title="
                    composerSendProgress.busy
                      ? composerSendProgress.title
                      : composerCtrlCue.forceShowSubmitForQueued
                        ? 'Send queued message now (Ctrl+Enter)'
                        : composerCtrlCue.highlightSendNow
                          ? 'Queue follow-up (Enter) — Ctrl+Enter sends now'
                          : composerSendProgress.title
                  "
                >
                  <span
                    v-if="composerSendProgress.busy"
                    class="stream-loading__spinner"
                    aria-hidden="true"
                  />
                  <svg v-else-if="composerCtrlCue.showDoubleArrow" viewBox="0 0 16 16" width="14" height="14" fill="none">
                    <path
                      d="M4.2 11.4L8 7.6l3.8 3.8M4.2 7.2L8 3.4l3.8 3.8"
                      stroke="currentColor"
                      stroke-width="1.75"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                  <svg v-else viewBox="0 0 16 16" width="14" height="14" fill="none">
                    <path
                      d="M8 12.5V3.5M8 3.5L4.2 7.3M8 3.5L11.8 7.3"
                      stroke="currentColor"
                      stroke-width="1.75"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                </button>
              </div>
            </div>
          </form>
        </div>
        </div>

        <!-- Clean Centered Empty State -->
        <div v-else class="stage-empty stage-layer stage-layer--active">
          <div v-if="isWorkspaceHydrating" class="stage-hydrating" role="status" aria-live="polite" aria-busy="true">
            <span class="stream-loading__spinner stream-loading__spinner--lg" aria-hidden="true" />
            <div class="stage-hydrating__title">Loading workspace…</div>
          </div>
          <div v-else class="empty-card">
            <template v-if="!activeProject">
              <h2 style="margin: 0; font-size: 18px; font-weight: 600">Select or Create a Project</h2>
              <p class="muted" style="margin: 6px 0 18px; font-size: 13px">
                Link GitHub repos and <span class="mono">lock-ai</span> sessions to each project.
              </p>
              <button type="button" class="ae-btn ae-btn--primary" @click="showProjectModal = true">
                + New Project
              </button>
            </template>
            <template v-else>
              <h2 style="margin: 0; font-size: 18px; font-weight: 600">{{ activeProject.name }}</h2>
              <p class="muted" style="margin: 6px 0 18px; font-size: 13px">
                Start an agent session or link a GitHub repo / <span class="mono">lock-ai</span> sandbox.
              </p>
              <div style="display: flex; gap: 8px; justify-content: center">
                <button type="button" class="ae-btn ae-btn--primary" @click="openSpawnModal()">
                  + Start Session
                </button>
                <button type="button" class="ae-btn" @click="showResourceModal = true">
                  + Link Resource
                </button>
              </div>
            </template>
          </div>
        </div>
        </div>
      </div>
      </template>
      </div>

      <!-- Resizable Divider + Generalized Side-by-Side Workspace Split Dock (Spec Notes, Browser Previews, Extensions) -->
      <div
        v-if="showSideDock"
        class="stage-split-resizer"
        :class="{ 'stage-split-resizer--active': isResizingSideDock }"
        title="Drag to resize side panel (double-click to reset)"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize side panel"
        @pointerdown="startSideDockResize"
        @dblclick="resetSideDockWidth"
      />
      <aside
        v-if="showSideDock && activeSidePane"
        class="stage-side-dock"
        :style="{ width: `${sideDockWidth}px` }"
        aria-label="Workspace Side Panel"
      >
        <header class="side-dock-bar">
          <div class="side-dock-tabs" role="tablist" aria-label="Open side panels">
            <div
              v-for="pane in sideDockPanes"
              :key="pane.id"
              class="side-dock-tab"
              :class="{ 'side-dock-tab--active': activeSidePane.id === pane.id }"
              role="tab"
              :aria-selected="activeSidePane.id === pane.id"
              :title="pane.subtitle ? `${pane.title} — ${pane.subtitle}` : pane.title"
              @click="activeSidePaneId = pane.id"
            >
              <svg
                v-if="pane.kind === 'notes'"
                viewBox="0 0 16 16"
                width="12"
                height="12"
                fill="none"
                class="side-dock-tab__icon"
                aria-hidden="true"
              >
                <rect x="3" y="2" width="10" height="12" rx="1.6" stroke="currentColor" stroke-width="1.35" />
                <path d="M5.5 5.5h5M5.5 8h5M5.5 10.5h3.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
              </svg>
              <svg
                v-else
                viewBox="0 0 16 16"
                width="12"
                height="12"
                fill="none"
                class="side-dock-tab__icon"
                aria-hidden="true"
              >
                <circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.35" />
                <ellipse cx="8" cy="8" rx="2.7" ry="6" stroke="currentColor" stroke-width="1.2" />
                <path d="M2.3 6h11.4M2.3 10h11.4" stroke="currentColor" stroke-width="1.15" />
              </svg>
              <span class="side-dock-tab__label">{{ pane.title }}</span>
              <span
                v-if="pane.kind === 'notes' && notepadDirty"
                class="side-dock-tab__dirty"
                title="Unsaved changes"
              />
              <button
                type="button"
                class="side-dock-tab__close"
                :title="`Close ${pane.title}`"
                :aria-label="`Close ${pane.title}`"
                @click.stop="closeSidePane(pane.id)"
              >
                <svg viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
                  <path d="M3 3l6 6M9 3 3 9" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" />
                </svg>
              </button>
            </div>
          </div>

          <div class="side-dock-actions">
            <button
              v-if="!showNotesDrawer"
              type="button"
              class="side-dock-icon-btn"
              title="Open Spec Notes tab"
              aria-label="Open Spec Notes tab"
              @click="openNotesSidePane"
            >
              <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                <rect x="3" y="2" width="10" height="12" rx="1.6" stroke="currentColor" stroke-width="1.35" />
                <path d="M5.5 5.5h5M5.5 8h5M5.5 10.5h3.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
              </svg>
            </button>
            <button
              type="button"
              class="side-dock-icon-btn"
              title="Open another browser preview tab"
              aria-label="Open another browser preview tab"
              @click="openNewBrowserModal()"
            >
              <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                <path d="M8 3.2v9.6M3.2 8h9.6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
              </svg>
            </button>
            <button
              v-if="activeSidePane.kind === 'browser'"
              type="button"
              class="side-dock-icon-btn"
              title="Expand to full stage"
              aria-label="Expand to full stage"
              @click="expandSidePaneToFullStage(activeSidePane)"
            >
              <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                <path d="M6 2.75H2.75V6M10 2.75h3.25V6M6 13.25H2.75V10M10 13.25h3.25V10" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>
            <button
              type="button"
              class="side-dock-icon-btn"
              title="Hide side panel"
              aria-label="Hide side panel"
              @click="closeSideDock"
            >
              <svg viewBox="0 0 12 12" width="11" height="11" fill="none" aria-hidden="true">
                <path d="M3 3l6 6M9 3 3 9" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
              </svg>
            </button>
          </div>
        </header>

        <div class="side-dock-body">
          <!-- Spec Notes Pane (Inline Side-by-Side) -->
          <div v-if="activeSidePane.kind === 'notes'" class="side-dock-notes">
            <div class="side-dock-notes__toolbar">
              <select
                :value="notepadSelectedPath"
                class="side-dock-notes__select mono"
                aria-label="Select note or spec file"
                @change="loadNotepadFile(($event.target as HTMLSelectElement).value)"
              >
                <option
                  v-if="!notepadFiles.some((f) => f.rel_path === 'Scratchpad.md')"
                  value="Scratchpad.md"
                >
                  Scratchpad.md
                </option>
                <option v-for="f in notepadFiles" :key="f.rel_path" :value="f.rel_path">
                  {{ f.rel_path }}
                </option>
              </select>

              <div class="ae-segmented">
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': notepadMode === 'edit' }"
                  @click="notepadMode = 'edit'"
                >
                  Edit
                </button>
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': notepadMode === 'preview' }"
                  @click="notepadMode = 'preview'"
                >
                  Preview
                </button>
              </div>

              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="notepadSaving || !notepadDirty"
                @click="saveNotepadFile"
              >
                {{ notepadSaving ? 'Saving…' : 'Save' }}
              </button>
            </div>

            <div v-if="notepadError" class="notepad-error">{{ notepadError }}</div>

            <div class="side-dock-notes__content">
              <div v-if="notepadLoading" class="notepad-loading muted">Loading note…</div>
              <textarea
                v-else-if="notepadMode === 'edit'"
                v-model="notepadContent"
                class="notepad-editor mono"
                placeholder="Write project specs, scratchpad notes, or requirements…"
                @keydown.ctrl.s.prevent="saveNotepadFile"
                @keydown.meta.s.prevent="saveNotepadFile"
              />
              <div v-else class="notepad-preview">
                <AeMarkdown
                  v-if="notepadContent.trim()"
                  :text="notepadContent"
                />
                <div v-else class="muted" style="font-size: 12.5px">Empty note. Switch to Edit to write.</div>
              </div>
            </div>
          </div>

          <!-- Embedded Browser Preview Pane (Inline Side-by-Side) -->
          <AeBrowserPane
            v-else-if="activeSidePane.kind === 'browser' && activeSideDockBrowserTab"
            :key="activeSideDockBrowserTab.id"
            :tab="activeSideDockBrowserTab"
            :embedded="true"
            @navigate="(u) => handleBrowserTabNavigate(u, activeSideDockBrowserTab)"
            @close="handleCloseBrowserTab"
          />
        </div>
      </aside>
    </section>

    <!-- Custom Session Context Menu (Right-click or Mobile Header Long-press) -->
    <Teleport to="body">
      <div
        v-if="sessionCtxMenu"
        class="ctx-backdrop"
        @click="closeSessionContextMenu"
        @contextmenu.prevent="closeSessionContextMenu"
      >
        <div
          v-viewport-clamp
          class="ctx-menu"
          :style="{ left: `${sessionCtxMenu.x}px`, top: `${sessionCtxMenu.y}px` }"
          @click.stop
        >
          <div class="ctx-menu__header">
            <span class="ctx-menu__title">{{ sessionCtxMenu.session.label }}</span>
            <span class="ctx-menu__sub mono">
              {{ sessionCtxMenu.session.entityId || sessionCtxMenu.session.runtime }}
            </span>
          </div>

          <button type="button" class="ctx-item" @click="openRenameModal(sessionCtxMenu.session)">
            <span>Rename Session</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="openSecurityModal(sessionCtxMenu.session)"
          >
            <span>Change Security</span>
            <span class="ctx-item__tag mono">
              {{ sessionSecurityProfile(sessionCtxMenu.session).title }}
            </span>
          </button>
          <button type="button" class="ctx-item" @click="ctxOpenMode('chat')">
            <span>Open in Chat</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxOpenMode('tmux')"
          >
            <span>Open Terminal</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="
              selectSession(sessionCtxMenu.session.key);
              showBgPanel = true;
              void fetchBackgroundActivity(sessionCtxMenu.session.entityId, false);
              closeSessionContextMenu();
            "
          >
            <span>Background Shells &amp; Subagents</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId && sessionCtxMenu.session.status === 'working'"
            type="button"
            class="ctx-item"
            @click="
              interruptActiveSession(sessionCtxMenu.session.entityId);
              closeSessionContextMenu();
            "
          >
            <span>Interrupt Turn</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            :disabled="ctxBusyMcpReconnect || sessionCtxMenu.session.status === 'working'"
            @click="ctxReconnectSessionMcp"
          >
            <span>{{ ctxBusyMcpReconnect ? 'Reconnecting MCP…' : 'Reconnect MCP' }}</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            :disabled="ctxBusyFork"
            @click="ctxForkSession"
          >
            <span>{{ ctxBusyFork ? 'Forking…' : 'Fork Session' }}</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            :disabled="ctxBusyCapsule"
            @click="ctxSaveSessionCapsule"
          >
            <span>{{ ctxBusyCapsule ? 'Saving Capsule…' : 'Save State Capsule' }}</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxOpenTransferModal"
          >
            <span>Transfer to Machine…</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            :disabled="ctxBusyCapsule"
            @click="ctxExportSessionCapsule"
          >
            <span>Export Capsule (.mdk-agent)</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxPromoteToSubagentPool"
          >
            <span>Promote to Subagent Pool…</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxSetAsDefaultSession"
          >
            <span>
              {{
                sessionCtxMenu.session.entityId === projectDefaultSessionId
                  ? 'Default Quick-Send Target ✓'
                  : 'Set as Default Quick-Send Target'
              }}
            </span>
          </button>

          <div class="ctx-sep" />

          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxCopyText('Agent ID', sessionCtxMenu.session.entityId)"
          >
            <span>Copy Agent ID</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="
              ctxCopyText(
                'attach command',
                `metrodeck attach ae-${sessionCtxMenu.session.entityId.toLowerCase()}`
              )
            "
          >
            <span>Copy attach command</span>
          </button>
          <button type="button" class="ctx-item" @click="ctxOpenAgentsConfig">
            <span>Inspect in Agents</span>
          </button>

          <template v-if="sessionCtxMenu.session.entityId || sessionCtxMenu.session.pending">
            <div class="ctx-sep" />
            <button
              type="button"
              class="ctx-item ctx-item--danger"
              :disabled="ctxBusyShutdown"
              @click="ctxShutdownSession"
            >
              <span>
                {{
                  sessionCtxMenu.session.pending
                    ? 'Cancel & Delete Session'
                    : ctxBusyShutdown
                      ? 'Shutting down…'
                      : 'Shut Down Session'
                }}
              </span>
            </button>
          </template>
        </div>
      </div>

      <!-- Custom VM Terminal Context Menu (Right-click on VM SSH session row or header) -->
      <div
        v-if="vmTermCtxMenu"
        class="ctx-backdrop"
        @click="closeVmTermContextMenu"
        @contextmenu.prevent="closeVmTermContextMenu"
      >
        <div
          v-viewport-clamp
          class="ctx-menu"
          role="menu"
          aria-label="VM session actions"
          :style="{ left: `${vmTermCtxMenu.x}px`, top: `${vmTermCtxMenu.y}px` }"
          @click.stop
        >
          <div class="ctx-menu__header">
            <span class="ctx-menu__title">{{ vmTermCtxMenu.terminal.label }}</span>
            <span class="ctx-menu__sub mono">
              {{ vmTermCtxMenu.terminal.target_summary }}
            </span>
          </div>

          <button type="button" class="ctx-item" role="menuitem" @click="ctxOpenVmTerminal">
            <span>Open Terminal</span>
          </button>
          <button type="button" class="ctx-item" role="menuitem" @click="ctxReconnectVmTerminal">
            <span>Reconnect Stream</span>
          </button>
          <button
            type="button"
            class="ctx-item"
            role="menuitem"
            :disabled="spawningWsTerminalHostId === vmTermCtxMenu.terminal.host_id"
            @click="ctxNewShellOnVmTermHost"
          >
            <span>New Shell on {{ vmTermCtxMenu.terminal.host_name || 'VM' }}</span>
          </button>
          <button type="button" class="ctx-item" role="menuitem" @click="ctxNewAgentOnVmTermHost">
            <span>New Agent Session</span>
          </button>

          <div class="ctx-sep" />

          <button
            type="button"
            class="ctx-item"
            role="menuitem"
            @click="ctxCopyText('SSH Target', vmTermCtxMenu.terminal.target_summary)"
          >
            <span>Copy Target</span>
          </button>
          <button
            type="button"
            class="ctx-item"
            role="menuitem"
            @click="ctxCopyText('Terminal ID', vmTermCtxMenu.terminal.id)"
          >
            <span>Copy Terminal ID</span>
          </button>
          <button type="button" class="ctx-item" role="menuitem" @click="ctxOpenProjectVmsPage">
            <span>Manage Project VMs</span>
          </button>

          <div class="ctx-sep" />

          <button
            type="button"
            class="ctx-item ctx-item--danger"
            role="menuitem"
            @click="ctxCloseVmTerminal"
          >
            <span>Close Terminal</span>
          </button>
        </div>
      </div>

      <!-- Custom VM Folder Context Menu (Right-click on VM folder row in sidebar) -->
      <div
        v-if="vmFolderCtxMenu"
        class="ctx-backdrop"
        @click="closeVmFolderContextMenu"
        @contextmenu.prevent="closeVmFolderContextMenu"
      >
        <div
          v-viewport-clamp
          class="ctx-menu"
          role="menu"
          aria-label="VM folder actions"
          :style="{ left: `${vmFolderCtxMenu.x}px`, top: `${vmFolderCtxMenu.y}px` }"
          @click.stop
        >
          <div class="ctx-menu__header">
            <span class="ctx-menu__title">{{ vmFolderCtxMenu.folder.name }}</span>
            <span class="ctx-menu__sub mono">
              {{ vmFolderCtxMenu.folder.hostId || vmFolderCtxMenu.folder.targetKey }}
            </span>
          </div>

          <button
            type="button"
            class="ctx-item"
            role="menuitem"
            @click="
              openSpawnModal(undefined, vmFolderCtxMenu.folder.targetKey);
              closeVmFolderContextMenu();
            "
          >
            <span>New Agent Session</span>
          </button>
          <button
            v-if="!isAndroidMobile"
            type="button"
            class="ctx-item"
            role="menuitem"
            :disabled="spawningWsTerminalHostId === vmFolderCtxMenu.folder.hostId"
            @click="
              openTerminalForSessionFolder(vmFolderCtxMenu.folder);
              closeVmFolderContextMenu();
            "
          >
            <span>Open SSH Terminal</span>
          </button>
          <button
            type="button"
            class="ctx-item"
            role="menuitem"
            @click="
              toggleSessionFolder(vmFolderCtxMenu.folder.id);
              closeVmFolderContextMenu();
            "
          >
            <span>{{ isSessionFolderExpanded(vmFolderCtxMenu.folder.id) ? 'Collapse Folder' : 'Expand Folder' }}</span>
          </button>

          <div class="ctx-sep" />

          <button
            v-if="vmFolderCtxMenu.folder.hostId"
            type="button"
            class="ctx-item"
            role="menuitem"
            @click="ctxCopyText('Host ID', vmFolderCtxMenu.folder.hostId)"
          >
            <span>Copy Host ID</span>
          </button>
          <button type="button" class="ctx-item" role="menuitem" @click="ctxOpenProjectVmsPage">
            <span>Manage Project VMs</span>
          </button>
        </div>
      </div>
    </Teleport>

    <!-- Resource Detail Slide-Over Drawer (Click any linked resource) -->
    <Teleport to="body">
      <div
        v-if="inspectingResource"
        class="drawer-scrim"
        @click.self="inspectingResource = null"
      >
        <aside class="drawer-panel">
          <header class="drawer-head">
            <div>
              <div class="muted" style="font-size: 11px; text-transform: uppercase">
                {{ resourceKindTag(inspectingResource.kind) }}
              </div>
              <h2 style="margin: 2px 0 0; font-size: 16px">{{ inspectingResource.label }}</h2>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="inspectingResource = null"
            >
              Close
            </button>
          </header>
          <div class="drawer-body">
            <div class="ae-field">
              <label class="ae-label">Target</label>
              <div class="target-box mono">{{ inspectingResource.target }}</div>
            </div>
            <div style="display: flex; gap: 8px; flex-wrap: wrap">
              <button
                v-if="isRepoResource(inspectingResource.kind)"
                type="button"
                class="ae-btn ae-btn--primary"
                @click="
                  openSpawnModal(inspectingResource.target);
                  inspectingResource = null;
                "
              >
                + Start Session with Repo
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--danger"
                @click="unlinkResource(inspectingResource)"
              >
                Unlink Resource
              </button>
            </div>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Link Resource Modal -->
    <Teleport to="body">
      <div v-if="showResourceModal" class="ae-scrim" @click.self="showResourceModal = false">
        <form class="ae-modal" @submit.prevent="submitLinkResource">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">
              Link Resource to {{ activeProject?.name }}
            </h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showResourceModal = false"
            >
              Close
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <div class="ae-field">
              <label class="ae-label">Type</label>
              <select v-model="resourceForm.kind" class="ae-select">
                <option value="github_repo">GitHub Repository</option>
                <option value="gitlab_repo">GitLab Repository</option>
                <option value="git_repo">Git Repository</option>
                <option value="lock_ai_sandbox">lock-ai Sandbox / Session</option>
                <option value="lock_ai_host">lock-ai Host</option>
                <option value="tool">Tool Capability</option>
                <option value="url">Link / Documentation</option>
              </select>
            </div>
            <div class="ae-field">
              <label class="ae-label">
                {{
                  resourceForm.kind === 'github_repo' ||
                  resourceForm.kind === 'gitlab_repo' ||
                  resourceForm.kind === 'git_repo'
                    ? 'Repository URL'
                    : resourceForm.kind === 'lock_ai_sandbox'
                      ? 'Sandbox ID'
                      : resourceForm.kind === 'lock_ai_host'
                        ? 'Host ID'
                        : resourceForm.kind === 'tool'
                          ? 'Tool Name'
                          : 'URL'
                }}
              </label>
              <input
                v-model="resourceForm.target"
                type="text"
                class="ae-input mono"
                :placeholder="
                  resourceForm.kind === 'github_repo'
                    ? 'https://github.com/org/repo'
                    : resourceForm.kind === 'gitlab_repo'
                      ? 'https://gitlab.com/group/repo'
                      : resourceForm.kind === 'git_repo'
                        ? 'https://git.example.com/org/repo.git'
                        : resourceForm.kind === 'lock_ai_sandbox'
                          ? 'sbx-contract-a'
                          : resourceForm.kind === 'lock_ai_host'
                            ? 'pve-lockai-01'
                            : resourceForm.kind === 'tool'
                              ? 'invoice.create_draft'
                              : 'https://docs.example.com'
                "
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Display Label (optional)</label>
              <input
                v-model="resourceForm.label"
                type="text"
                class="ae-input"
                placeholder="Auto-filled from target if blank"
              />
            </div>
            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showResourceModal = false">Cancel</button>
              <button type="submit" class="ae-btn ae-btn--primary">Link</button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- New Project Modal (with GitHub / GitLab / Local Git Hookup) -->
    <Teleport to="body">
      <div v-if="showProjectModal" class="ae-scrim" @click.self="showProjectModal = false">
        <form class="ae-modal project-modal-wide" @submit.prevent="submitProject">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">New Project</h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showProjectModal = false"
            >
              Close
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <div class="ae-field">
              <label class="ae-label">Project Name</label>
              <input
                v-model="projectForm.name"
                type="text"
                class="ae-input"
                placeholder="e.g. MetroDeck"
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Notes (optional)</label>
              <textarea v-model="projectForm.description" class="ae-textarea" rows="2" />
            </div>

            <AeProjectGitFields
              v-model="projectGitForm"
              :project-name-hint="projectForm.name"
            />

            <div v-if="createProjectError" class="git-err-box">{{ createProjectError }}</div>

            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showProjectModal = false">Cancel</button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="creatingProject"
              >
                {{
                  creatingProject
                    ? projectGitForm.mode === 'none'
                      ? 'Creating…'
                      : 'Setting up Git…'
                    : projectGitForm.mode === 'none'
                      ? 'Create'
                      : 'Create & Hook up Git'
                }}
              </button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- Hook up Git to Existing Project Modal -->
    <Teleport to="body">
      <div v-if="showHookGitModal" class="ae-scrim" @click.self="showHookGitModal = false">
        <form class="ae-modal project-modal-wide" @submit.prevent="submitHookGit">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">
              Hook up Git · {{ activeProject?.name }}
            </h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showHookGitModal = false"
            >
              Close
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <AeProjectGitFields
              v-model="hookGitForm"
              :allow-none="false"
              :project-name-hint="activeProject?.name ?? ''"
            />
            <div v-if="hookGitError" class="git-err-box">{{ hookGitError }}</div>
            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showHookGitModal = false">Cancel</button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="gitBusyAction === 'init'"
              >
                {{ gitBusyAction === 'init' ? 'Setting up Git…' : 'Hook up Git' }}
              </button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- New Session Modal — Agent → Host → Security, with everything else behind "More options" -->
    <Teleport to="body">
      <div v-if="showSpawnModal" class="ae-scrim" @click.self="showSpawnModal = false">
        <div class="ae-modal spawn-modal-quick" role="dialog" aria-modal="true" aria-label="New Session">
          <div class="spawn-head">
            <h2 class="spawn-head__title">New Session</h2>
            <button
              type="button"
              class="spawn-head__close"
              aria-label="Close"
              @click="showSpawnModal = false"
            >
              <svg viewBox="0 0 14 14" width="13" height="13" fill="none" aria-hidden="true">
                <path d="M3.6 3.6l6.8 6.8M10.4 3.6l-6.8 6.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
              </svg>
            </button>
          </div>

          <!-- 1. Agent (dynamically enabled/disabled for the selected Host machine) -->
          <div class="spawn-step">
            <span class="spawn-step__label">Agent</span>
            <div class="spawn-agent-grid">
              <button
                v-for="opt in SPAWN_AGENT_OPTIONS"
                :key="opt.id"
                type="button"
                class="spawn-agent-card"
                :class="[
                  `spawn-agent-card--${opt.accent}`,
                  {
                    'spawn-agent-card--selected': selectedSpawnRuntime === opt.id,
                    'spawn-agent-card--unready': !spawnRuntimeAvailabilityMap[opt.id].enabled,
                  },
                ]"
                :aria-pressed="selectedSpawnRuntime === opt.id"
                :aria-disabled="!spawnRuntimeAvailabilityMap[opt.id].enabled"
                :title="
                  spawnRuntimeAvailabilityMap[opt.id].accountLabel ||
                  spawnRuntimeAvailabilityMap[opt.id].statusLabel ||
                  opt.title
                "
                @click="selectedSpawnRuntime = opt.id"
                @dblclick="
                  spawnRuntimeAvailabilityMap[opt.id].enabled
                    ? spawnWithRuntime(opt.id)
                    : spawnRuntimeAvailabilityMap[opt.id].switchToWslHint
                      ? switchSpawnTargetToWsl()
                      : spawnRuntimeAvailabilityMap[opt.id].canSignIn
                        ? openSpawnRuntimeSignIn(spawnRuntimeAvailabilityMap[opt.id])
                        : undefined
                "
              >
                <div class="spawn-agent-icon" :class="`spawn-agent-icon--${opt.accent}`" aria-hidden="true">
                  <!-- AGY Spark Icon -->
                  <svg v-if="opt.id === 'agy'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M10 2.2l2.1 5.7 5.7 2.1-5.7 2.1L10 17.8l-2.1-5.7-5.7-2.1 5.7-2.1L10 2.2Z"
                      stroke="currentColor"
                      stroke-width="1.5"
                      stroke-linejoin="round"
                    />
                  </svg>
                  <!-- Claude Sunburst Icon -->
                  <svg v-else-if="opt.id === 'claude'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M10 2.5v15M2.5 10h15M4.7 4.7l10.6 10.6M15.3 4.7L4.7 15.3"
                      stroke="currentColor"
                      stroke-width="1.6"
                      stroke-linecap="round"
                    />
                  </svg>
                  <!-- Codex Code Icon -->
                  <svg v-else-if="opt.id === 'codex'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M7 5.5L2.8 10 7 14.5M13 5.5L17.2 10 13 14.5M11.2 4.2L8.8 15.8"
                      stroke="currentColor"
                      stroke-width="1.55"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                  <!-- Custom Terminal Icon -->
                  <svg v-else viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M3.5 6l4.2 4-4.2 4M10 14h6.5"
                      stroke="currentColor"
                      stroke-width="1.6"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                </div>
                <span class="spawn-agent-meta">
                  <span class="spawn-agent-title">{{ opt.title }}</span>
                  <span
                    v-if="spawnRuntimeAvailabilityMap[opt.id].statusLabel"
                    class="spawn-agent-status mono"
                    :class="{
                      'spawn-agent-status--wsl': spawnRuntimeAvailabilityMap[opt.id].switchToWslHint,
                    }"
                  >
                    {{ spawnRuntimeAvailabilityMap[opt.id].statusLabel }}
                  </span>
                  <span
                    v-else-if="spawnWindowsCliHint(opt.id)"
                    class="spawn-win-chip mono"
                    :class="{ 'spawn-win-chip--ready': spawnWindowsCliHint(opt.id)?.endsWith('.exe') }"
                  >
                    {{ spawnWindowsCliHint(opt.id) }}
                  </span>
                </span>
              </button>
            </div>

            <!-- Inline action strip when selected agent is unavailable on the selected Host -->
            <div
              v-if="!selectedSpawnRuntimeAvailability.enabled && !selectedSpawnInfraOffline"
              class="spawn-auth-notice"
            >
              <span class="spawn-auth-notice__text">
                <template v-if="selectedSpawnRuntimeAvailability.reason === 'wsl_only'">
                  <strong>{{ selectedSpawnRuntimeTitle }}</strong> is installed in WSL
                  <template v-if="usableWslDistros[0]">({{ usableWslDistros[0] }})</template>, not native Windows.
                </template>
                <template v-else-if="selectedSpawnRuntimeAvailability.reason === 'not_signed_in'">
                  <strong>{{ selectedSpawnRuntimeTitle }}</strong> isn't signed in on
                  <strong>{{ selectedSpawnTarget.label }}</strong> yet.
                </template>
                <template v-else-if="selectedSpawnRuntimeAvailability.reason === 'not_installed'">
                  <strong>{{ selectedSpawnRuntimeTitle }}</strong> CLI wasn't detected on this target.
                </template>
              </span>
              <button
                v-if="selectedSpawnRuntimeAvailability.switchToWslHint"
                type="button"
                class="ae-btn ae-btn--primary ae-btn--xs"
                @click="switchSpawnTargetToWsl"
              >
                Switch to WSL
              </button>
              <button
                v-else-if="selectedSpawnRuntimeAvailability.canSignIn"
                type="button"
                class="ae-btn ae-btn--primary ae-btn--xs"
                @click="openSpawnRuntimeSignIn(selectedSpawnRuntimeAvailability)"
              >
                Sign in
              </button>
            </div>
          </div>

          <!-- 2. Host -->
          <div class="spawn-step">
            <span class="spawn-step__label">Host</span>

            <select
              v-if="spawnTargetOptions.length > 1"
              v-model="spawnForm.target_key"
              class="ae-select spawn-step__control"
              aria-label="Host machine"
            >
              <option v-for="t in spawnTargetOptions" :key="t.key" :value="t.key">
                {{ t.isDefault ? '★ ' : '' }}{{ t.label }} · {{ t.detail }}
              </option>
            </select>
            <div v-else class="spawn-step__static">
              {{ selectedSpawnTarget.label }}
              <span class="mono muted">{{ selectedSpawnTarget.detail }}</span>
            </div>

            <div
              v-if="selectedSpawnTarget.key === 'switch-local'"
              class="spawn-step__hint muted"
              style="font-size: 11.5px; margin-top: 4px"
            >
              Starts your local MetroDeck daemon (<code>127.0.0.1:8420</code>) so this session runs
              on your machine while keeping remote machines connected via peer federation.
            </div>

            <!-- Offline warning for an unreachable remote machine -->
            <div v-if="selectedSpawnInfraOffline" class="spawn-offline-warn">
              <span><strong>{{ selectedSpawnInfraOffline.label }}</strong> is offline</span>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="probingOfflineInfra"
                @click="retryOfflineInfraProbe(selectedSpawnInfraOffline.infra_id)"
              >
                {{ probingOfflineInfra ? 'Probing…' : 'Retry' }}
              </button>
            </div>

            <!-- Where on that machine: shared host OS vs an isolated VM / sandbox -->
            <template v-else-if="selectedSpawnTarget.kind === 'infra'">
              <div class="spawn-step__row">
                <div ref="runInPickerRef" class="spawn-vm-picker">
                  <button
                    type="button"
                    class="spawn-vm-picker__trigger"
                    :class="{ 'spawn-vm-picker__trigger--open': showRunInPicker }"
                    aria-haspopup="listbox"
                    :aria-expanded="showRunInPicker"
                    @click="showRunInPicker = !showRunInPicker"
                  >
                    <span class="spawn-vm-picker__label">{{ selectedRunInLabel }}</span>
                    <span v-if="selectedRunInAgents.length > 0" class="spawn-vm-picker__count mono">
                      {{ selectedRunInAgents.length }}
                    </span>
                    <svg class="spawn-vm-picker__chev" viewBox="0 0 12 12" width="11" height="11" fill="none" aria-hidden="true">
                      <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
                    </svg>
                  </button>

                  <div v-if="showRunInPicker" v-edge-guard class="spawn-vm-picker__menu" role="listbox" aria-label="Select VM">
                    <button
                      v-if="!selectedSpawnUsesSharedHostDefault"
                      type="button"
                      class="spawn-vm-picker__opt"
                      :class="{ 'spawn-vm-picker__opt--active': spawnForm.sandbox_id === '' }"
                      role="option"
                      :aria-selected="spawnForm.sandbox_id === ''"
                      @click="pickRunInOption('')"
                    >
                      <div class="spawn-vm-picker__opt-main">
                        <span class="spawn-vm-picker__opt-name">New isolated VM</span>
                      </div>
                      <span class="spawn-vm-picker__opt-badge mono">auto</span>
                    </button>

                    <button
                      type="button"
                      class="spawn-vm-picker__opt"
                      :class="{
                        'spawn-vm-picker__opt--active': selectedSpawnUsesSharedHostDefault
                          ? spawnForm.sandbox_id === ''
                          : spawnForm.sandbox_id === 'host-default',
                      }"
                      role="option"
                      :aria-selected="
                        selectedSpawnUsesSharedHostDefault
                          ? spawnForm.sandbox_id === ''
                          : spawnForm.sandbox_id === 'host-default'
                      "
                      @click="pickRunInOption(selectedSpawnUsesSharedHostDefault ? '' : 'host-default')"
                    >
                      <div class="spawn-vm-picker__opt-main">
                        <span class="spawn-vm-picker__opt-name">{{ selectedSpawnTarget.label }} (Host)</span>
                      </div>
                      <span class="spawn-vm-picker__opt-badge mono">
                        {{ spawnSharedHostAgents.length }}
                      </span>
                    </button>

                    <template v-if="spawnSubVmOptions.length > 0">
                      <div class="spawn-vm-picker__group-lbl">VMs</div>
                      <button
                        v-for="env in spawnSubVmOptions"
                        :key="env.id"
                        type="button"
                        class="spawn-vm-picker__opt"
                        :class="{ 'spawn-vm-picker__opt--active': spawnForm.sandbox_id === env.id }"
                        role="option"
                        :aria-selected="spawnForm.sandbox_id === env.id"
                        @click="pickRunInOption(env.id)"
                      >
                        <div class="spawn-vm-picker__opt-main">
                          <span class="spawn-vm-picker__opt-name">{{ env.name }}</span>
                          <span v-if="env.meta" class="spawn-vm-picker__opt-sub mono">{{ env.meta }}</span>
                        </div>
                        <span class="spawn-vm-picker__opt-badge mono">{{ env.agents.length }}</span>
                      </button>
                    </template>
                  </div>
                </div>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm spawn-step__refresh"
                  title="Refresh VMs on this host"
                  aria-label="Refresh VMs on this host"
                  :disabled="loadingSpawnInfraEnvs"
                  @click="loadSpawnInfraEnvs(selectedSpawnTarget.id)"
                >
                  {{ loadingSpawnInfraEnvs ? '…' : '↻' }}
                </button>
              </div>
              <div v-if="spawnInfraEnvsWarning" class="spawn-step__warn mono">
                {{ spawnInfraEnvsWarning }}
              </div>
            </template>

            <!-- Registered host: pick a fresh sandbox or an existing one -->
            <select
              v-else-if="selectedSpawnTarget.kind === 'host'"
              v-model="spawnForm.sandbox_id"
              class="ae-select spawn-step__control"
              aria-label="Sandbox on target host"
            >
              <option value="">New sandbox (auto)</option>
              <option v-for="sb in spawnSubVmOptions" :key="sb.id" :value="sb.id">
                {{ sb.name }}
              </option>
            </select>

            <!-- Local PC cross-boundary execution (WSL ↔ Windows) -->
            <template v-else-if="selectedSpawnTarget.kind === 'local' && crossBoundaryEnvAvailable">
              <div class="spawn-env-seg" role="group" aria-label="Session execution environment">
                <template v-if="hostEnv?.daemon_os === 'wsl'">
                  <button
                    type="button"
                    class="spawn-env-btn"
                    :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'native' }"
                    @click="spawnForm.execution_target = 'native'"
                  >
                    WSL{{ hostEnv.current_wsl_distro ? ` · ${hostEnv.current_wsl_distro}` : '' }}
                  </button>
                  <button
                    type="button"
                    class="spawn-env-btn"
                    :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'windows' }"
                    @click="spawnForm.execution_target = 'windows'"
                  >
                    Windows
                  </button>
                </template>
                <template v-else-if="hostEnv?.daemon_os === 'windows' && usableWslDistros.length > 0">
                  <button
                    type="button"
                    class="spawn-env-btn"
                    :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'native' }"
                    @click="spawnForm.execution_target = 'native'"
                  >
                    Windows
                  </button>
                  <button
                    type="button"
                    class="spawn-env-btn"
                    :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'wsl' }"
                    @click="
                      spawnForm.execution_target = 'wsl';
                      if (!spawnForm.execution_distro && usableWslDistros.length > 0) {
                        spawnForm.execution_distro = usableWslDistros[0];
                      }
                    "
                  >
                    WSL{{ usableWslDistros.length === 1 ? ` · ${usableWslDistros[0]}` : '' }}
                  </button>
                </template>
              </div>
              <select
                v-if="
                  hostEnv?.daemon_os === 'windows' &&
                  spawnForm.execution_target === 'wsl' &&
                  usableWslDistros.length > 1
                "
                v-model="spawnForm.execution_distro"
                class="ae-select spawn-step__control"
                aria-label="WSL distro"
              >
                <option v-for="d in usableWslDistros" :key="d" :value="d">{{ d }}</option>
              </select>
            </template>
          </div>

          <!-- 3. Security profile -->
          <div class="spawn-step">
            <span class="spawn-step__label">Security</span>
            <div class="sec-grid" role="radiogroup" aria-label="Session security profile">
              <button
                v-for="prof in SECURITY_PROFILES"
                :key="prof.id"
                type="button"
                role="radio"
                class="sec-card"
                :class="[`sec-card--${prof.accent}`, { 'sec-card--active': spawnForm.security_profile === prof.id }]"
                :aria-checked="spawnForm.security_profile === prof.id"
                @click="spawnForm.security_profile = prof.id"
              >
                <span class="sec-card__idx mono">{{ prof.index }}</span>
                <span class="sec-card__title">{{ prof.title }}</span>
                <span class="sec-card__tag mono">{{ prof.tag }}</span>
              </button>
            </div>
            <p class="sec-blurb">{{ selectedSecurityProfile.blurb }}</p>
            <p v-if="securityProfileSandboxCaveat" class="sec-caveat">
              {{ securityProfileSandboxCaveat }}
            </p>
          </div>

          <!-- 4. Model & Effort (visible top-level for Claude, AGY, and Codex) -->
          <div v-if="spawnModelRuntimeKey" class="spawn-step">
            <span class="spawn-step__label">Model</span>
            <div class="spawn-model-single-row">
              <select
                v-model="activeSpawnModelChoice"
                class="ae-select spawn-model-select"
                :aria-label="`${selectedSpawnRuntimeTitle} model version`"
              >
                <option v-for="m in spawnModelOptions" :key="m.value" :value="m.value">
                  {{ m.label }}
                </option>
              </select>
              <select
                v-model="activeSpawnEffortChoice"
                class="ae-select spawn-effort-select"
                :aria-label="`${selectedSpawnRuntimeTitle} reasoning effort`"
              >
                <option v-for="e in spawnEffortOptions" :key="e.value" :value="e.value">
                  {{ e.value ? e.label : 'Effort: Default' }}
                </option>
              </select>
            </div>
            <input
              v-if="activeSpawnModelChoice === CUSTOM_MODEL_VALUE"
              v-model="activeSpawnCustomModel"
              type="text"
              class="ae-input mono spawn-model-custom-input"
              :placeholder="
                spawnModelRuntimeKey === 'claude'
                  ? 'e.g. claude-opus-5-6'
                  : spawnModelRuntimeKey === 'agy'
                    ? 'e.g. gemini-4-neon-xhigh'
                    : 'e.g. gpt-5.4'
              "
              aria-label="Custom model ID"
            />
          </div>

          <!-- Optional: everything else -->
          <div class="spawn-opts-wrap">
            <button
              type="button"
              class="spawn-opts-toggle"
              :aria-expanded="showSpawnOptions"
              @click="showSpawnOptions = !showSpawnOptions"
            >
              <svg
                viewBox="0 0 12 12"
                width="10"
                height="10"
                fill="none"
                class="t3-chevron"
                :class="{ 't3-chevron--open': showSpawnOptions }"
                aria-hidden="true"
              >
                <path d="M4.2 2.5L7.8 6L4.2 9.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
              <span>More options</span>
              <span class="spawn-opts-summary mono">{{ spawnOptionsSummary }}</span>
            </button>

            <div v-if="showSpawnOptions" class="spawn-opts-body">
              <div class="ae-field">
                <label class="ae-label">Name</label>
                <input v-model="spawnForm.name" type="text" class="ae-input" placeholder="Auto" />
              </div>

              <div class="ae-field">
                <label class="ae-label">First prompt</label>
                <textarea
                  v-model="spawnForm.initial_prompt"
                  class="ae-textarea"
                  rows="2"
                  placeholder="What should this agent work on?"
                />
              </div>

              <div class="ae-field">
                <label class="ae-label">Git Worktree</label>
                <select v-model="spawnForm.worktree_choice" class="ae-input">
                  <option value="isolated">Own worktree &amp; branch (isolated — recommended)</option>
                  <option value="shared">Shared project folder (work directly in main)</option>
                  <option
                    v-for="peer in shareableWorktreeSessions"
                    :key="peer.entity_id"
                    :value="`agent:${peer.entity_id}`"
                  >
                    Share worktree with {{ peer.name || peer.entity_id }} ({{ peer.worktree_branch || 'worktree' }})
                  </option>
                </select>
                <span class="muted" style="font-size: 11px">
                  Git repos default to a separate per-session worktree so parallel agents don't collide. Pick Shared only when collaborating in one worktree.
                </span>
              </div>

              <div class="ae-field">
                <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
                  <label class="ae-label" style="margin: 0">MCP Servers</label>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    @click="openAddMcpFromWork('spawn')"
                  >
                    + Add MCP
                  </button>
                </div>
                <div v-if="app.mcpIntegrations.length === 0" class="muted" style="font-size: 11.5px">
                  No external MCP servers configured yet. Click + Add MCP to add one now.
                </div>
                <div v-else class="spawn-mcp-chips">
                  <template v-for="mcp in app.mcpIntegrations" :key="mcp.id">
                    <span
                      v-if="mcp.enabled && mcp.access_policy === 'all_agents'"
                      class="spawn-mcp-chip spawn-mcp-chip--all"
                      title="Automatically included for all agents"
                    >
                      <span>{{ mcp.name }}</span>
                      <span class="spawn-mcp-badge mono">All</span>
                    </span>
                    <button
                      v-else
                      type="button"
                      class="spawn-mcp-chip"
                      :class="{ 'spawn-mcp-chip--on': spawnForm.mcp_ids.includes(mcp.id) }"
                      @click="toggleSpawnMcp(mcp.id)"
                    >
                      <span>{{ mcp.name }}</span>
                      <span v-if="mcp.access_policy === 'no_agents'" class="spawn-mcp-badge mono">Off</span>
                    </button>
                  </template>
                </div>
              </div>

              <div v-if="allAiConnectedIntegrations.length > 0" class="ae-field">
                <label class="ae-label">Account</label>
                <select v-model="spawnForm.integration_id" class="ae-select">
                  <option value="">Default</option>
                  <option v-for="intg in allAiConnectedIntegrations" :key="intg.id" :value="intg.id">
                    [{{ formatKind(intg.provider) }}]
                    {{
                      intg.account_label ||
                      (intg.credential_hint && !/^oauth(\s*\(.*\))?$/i.test(intg.credential_hint.trim())
                        ? intg.credential_hint
                        : intg.name)
                    }}
                  </option>
                </select>
              </div>

              <div class="ae-field">
                <label class="ae-label">
                  {{ selectedSpawnTarget.kind === 'local' ? 'Workspace path' : `Path or repo on ${selectedSpawnTarget.label}` }}
                </label>
                <input
                  v-model="spawnForm.workspace_seed"
                  type="text"
                  class="ae-input mono"
                  :placeholder="
                    selectedSpawnTarget.kind === 'local'
                      ? 'Pre-filled from project'
                      : 'https://github.com/org/repo.git or ~/projects/repo'
                  "
                  @input="spawnSeedManuallyEdited = true"
                />
                <div v-if="spawnSeedLooksLocalOnRemote" class="spawn-seed-warn">
                  <span>Desktop path won't exist on {{ selectedSpawnTarget.label }}</span>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    @click="
                      spawnForm.workspace_seed = resolveDefaultWorkspaceSeedForTarget(selectedSpawnTarget);
                      spawnSeedManuallyEdited = false;
                    "
                  >
                    {{ activeProjectRemoteRepoUrl ? 'Use Git URL' : 'Clear' }}
                  </button>
                </div>
              </div>

              <div v-if="selectedSpawnRuntime === 'custom'" class="ae-field">
                <label class="ae-label">Custom command</label>
                <input
                  v-model="spawnForm.customRuntime"
                  type="text"
                  class="ae-input mono"
                  placeholder="shell"
                />
              </div>

              <div class="spawn-adv-row">
                <div class="spawn-adv-row__text">
                  <span class="ae-label">ACP Mode</span>
                  <span class="spawn-adv-row__hint mono">AGY · Claude · Codex — no tmux</span>
                </div>
                <button
                  type="button"
                  role="switch"
                  class="ae-bool-switch"
                  :class="{ 'ae-bool-switch--on': settings.useAcpMode }"
                  :aria-checked="settings.useAcpMode"
                  aria-label="Enable ACP Mode for new sessions"
                  @click="settings.toggleUseAcpMode()"
                >
                  <span class="ae-bool-switch__thumb" />
                </button>
              </div>
            </div>
          </div>

          <button
            type="button"
            class="ae-btn ae-btn--primary spawn-start-btn"
            :disabled="
              Boolean(spawningRuntime) ||
              Boolean(selectedSpawnInfraOffline) ||
              (!selectedSpawnRuntimeAvailability.enabled &&
                !selectedSpawnRuntimeAvailability.canSignIn &&
                !selectedSpawnRuntimeAvailability.switchToWslHint)
            "
            @click="handleSpawnPrimaryAction"
          >
            <template v-if="spawningRuntime">Starting…</template>
            <template v-else-if="selectedSpawnRuntimeAvailability.enabled">
              Start {{ selectedSpawnRuntimeTitle }}
            </template>
            <template v-else-if="selectedSpawnRuntimeAvailability.switchToWslHint">
              Switch to WSL{{ usableWslDistros[0] ? ` · ${usableWslDistros[0]}` : '' }}
            </template>
            <template v-else-if="selectedSpawnRuntimeAvailability.canSignIn">
              Sign in to {{ selectedSpawnRuntimeTitle }}
            </template>
            <template v-else>
              {{ selectedSpawnRuntimeTitle }} unavailable
            </template>
          </button>
        </div>
      </div>
    </Teleport>

    <!-- Rename Session Modal -->
    <Teleport to="body">
      <div v-if="showRenameModal" class="ae-scrim" @mousedown.self="showRenameModal = false">
        <form class="ae-modal rename-modal" @submit.prevent="submitRenameSession">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">Rename Session</h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showRenameModal = false"
            >
              Close
            </button>
          </div>
          <div class="ae-field">
            <label class="ae-label">Session Name</label>
            <input
              ref="renameInputEl"
              v-model="renameDraft"
              type="text"
              class="ae-input"
              placeholder="Session name"
              required
              autofocus
              @keydown.enter.prevent="submitRenameSession"
            />
          </div>
          <div style="display: flex; justify-content: flex-end; gap: 8px; margin-top: 12px">
            <button type="button" class="ae-btn" @click="showRenameModal = false">Cancel</button>
            <button
              type="submit"
              class="ae-btn ae-btn--primary"
              :disabled="renamingSession || !renameDraft.trim()"
            >
              {{ renamingSession ? 'Saving…' : 'Save Name' }}
            </button>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- Hotkey cheat sheet (?) -->
    <Teleport to="body">
      <div v-if="showHotkeyHelp" class="ae-scrim" @click.self="showHotkeyHelp = false">
        <div class="ae-modal hk-modal" role="dialog" aria-modal="true" aria-label="Keyboard shortcuts">
          <div class="spawn-head">
            <h2 class="spawn-head__title">Keyboard shortcuts</h2>
            <button
              type="button"
              class="spawn-head__close"
              aria-label="Close"
              @click="showHotkeyHelp = false"
            >
              <svg viewBox="0 0 14 14" width="13" height="13" fill="none" aria-hidden="true">
                <path d="M3.6 3.6l6.8 6.8M10.4 3.6l-6.8 6.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
              </svg>
            </button>
          </div>

          <dl class="hk-list">
            <template v-for="(row, i) in HOTKEY_HELP_ROWS" :key="i">
              <div v-if="!row.keys" class="hk-section">{{ row.label }}</div>
              <div v-else class="hk-row">
                <dt class="hk-keys mono">{{ row.keys }}</dt>
                <dd class="hk-label">{{ row.label }}</dd>
              </div>
            </template>
          </dl>

          <p class="hk-foot">
            Session shortcuts use Alt chords so typing never accidentally spawns sessions or switches tabs.
          </p>
        </div>
      </div>
    </Teleport>

    <!-- Convert a live session to a different security profile -->
    <Teleport to="body">
      <div v-if="showSecurityModal" class="ae-scrim" @click.self="showSecurityModal = false">
        <div class="ae-modal sec-modal" role="dialog" aria-modal="true" aria-label="Session security">
          <div class="spawn-head">
            <h2 class="spawn-head__title">
              Security · {{ securityTargetSession?.label }}
            </h2>
            <button
              type="button"
              class="spawn-head__close"
              aria-label="Close"
              @click="showSecurityModal = false"
            >
              <svg viewBox="0 0 14 14" width="13" height="13" fill="none" aria-hidden="true">
                <path d="M3.6 3.6l6.8 6.8M10.4 3.6l-6.8 6.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
              </svg>
            </button>
          </div>

          <div class="sec-list" role="radiogroup" aria-label="Session security profile">
            <button
              v-for="prof in SECURITY_PROFILES"
              :key="prof.id"
              type="button"
              role="radio"
              class="sec-row"
              :class="[`sec-row--${prof.accent}`, { 'sec-row--active': securityDraft === prof.id }]"
              :aria-checked="securityDraft === prof.id"
              @click="securityDraft = prof.id"
            >
              <span class="sec-row__idx mono">{{ prof.index }}</span>
              <span class="sec-row__body">
                <span class="sec-row__head">
                  <span class="sec-row__title">{{ prof.title }}</span>
                  <span class="sec-row__tag mono">{{ prof.tag }}</span>
                </span>
                <span class="sec-row__blurb">{{ prof.blurb }}</span>
              </span>
            </button>
          </div>

          <p v-if="activeSecurityConversionNote" class="sec-caveat">
            {{ activeSecurityConversionNote }}
          </p>

          <div class="sec-modal__actions">
            <button type="button" class="ae-btn" @click="showSecurityModal = false">Cancel</button>
            <button
              type="button"
              class="ae-btn ae-btn--primary"
              :disabled="convertingSecurity"
              @click="submitSecurityChange"
            >
              {{ convertingSecurity ? 'Applying…' : 'Apply' }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <!-- Switch model version & reasoning effort for an active ACP or tmux session -->
    <Teleport to="body">
      <div v-if="showModelModal" class="ae-scrim" @click.self="showModelModal = false">
        <div class="ae-modal sec-modal model-modal" role="dialog" aria-modal="true" aria-label="Session model">
          <div class="spawn-head">
            <h2 class="spawn-head__title">
              Model · {{ modelTargetSession?.label }}
            </h2>
            <button
              type="button"
              class="spawn-head__close"
              aria-label="Close"
              @click="showModelModal = false"
            >
              <svg viewBox="0 0 14 14" width="13" height="13" fill="none" aria-hidden="true">
                <path d="M3.6 3.6l6.8 6.8M10.4 3.6l-6.8 6.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
              </svg>
            </button>
          </div>

          <div class="model-modal__fields">
            <div class="ae-field">
              <label class="ae-label">Model Version</label>
              <select
                v-model="modelDraftChoice"
                class="ae-select"
                aria-label="Session model version"
              >
                <option v-for="m in modelModalOptions" :key="m.value" :value="m.value">
                  {{ m.label }}
                </option>
              </select>
            </div>

            <div v-if="modelDraftChoice === CUSTOM_MODEL_VALUE" class="ae-field">
              <label class="ae-label">Custom Model ID</label>
              <input
                v-model="modelDraftCustom"
                type="text"
                class="ae-input mono"
                :placeholder="
                  modelModalRuntime === 'claude'
                    ? 'e.g. claude-opus-5-6'
                    : modelModalRuntime === 'agy'
                      ? 'e.g. gemini-4-neon-xhigh'
                      : 'e.g. gpt-5.4'
                "
                aria-label="Custom session model ID"
              />
            </div>

            <div class="ae-field">
              <label class="ae-label">Reasoning Effort</label>
              <select
                v-model="modelDraftEffort"
                class="ae-select"
                aria-label="Session reasoning effort"
              >
                <option v-for="e in modelModalEffortOptions" :key="e.value" :value="e.value">
                  {{ e.label }}
                </option>
              </select>
            </div>
          </div>

          <p class="sec-caveat">
            <template v-if="modelModalTargetTransport === 'acp'">
              {{
                modelModalRuntime === 'agy'
                  ? 'Switches live on the running ACP session without interrupting background subagents (clearing back to Default applies on the next turn).'
                  : 'Applies on this session’s next turn — conversation history is preserved.'
              }}
            </template>
            <template v-else>
              Save updates this session for future restarts, or choose Save &amp; Restart to relaunch the terminal session immediately with the new model while resuming your conversation.
            </template>
          </p>

          <div class="sec-modal__actions">
            <button type="button" class="ae-btn" @click="showModelModal = false">Cancel</button>
            <button
              v-if="modelModalTargetTransport === 'tmux'"
              type="button"
              class="ae-btn"
              :disabled="!modelModalCanSubmit"
              @click="submitModelChange(false)"
            >
              {{ savingModel ? 'Saving…' : 'Save' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--primary"
              :disabled="!modelModalCanSubmit"
              @click="submitModelChange(modelModalTargetTransport === 'tmux')"
            >
              {{
                savingModel
                  ? 'Applying…'
                  : modelModalTargetTransport === 'tmux'
                    ? 'Save & Restart'
                    : 'Apply'
              }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <!-- Quick 1-Tap Spec Notepad Slide-Over Drawer (Mobile only; Desktop uses side-by-side Split Dock) -->
    <Teleport to="body">
      <div
        v-if="showNotesDrawer && isAndroidMobile"
        class="drawer-scrim"
        @click.self="showNotesDrawer = false"
      >
        <aside class="drawer-panel notepad-drawer" aria-label="Quick Spec Notepad">
          <header class="drawer-head notepad-drawer__head">
            <div class="notepad-drawer__title-group">
              <div class="notepad-drawer__eyebrow mono">SPEC NOTEPAD</div>
              <div class="notepad-drawer__file-bar">
                <select
                  :value="notepadSelectedPath"
                  class="ae-select notepad-file-select mono"
                  aria-label="Select note or spec file"
                  @change="loadNotepadFile(($event.target as HTMLSelectElement).value)"
                >
                  <option
                    v-if="!notepadFiles.some((f) => f.rel_path === 'Scratchpad.md')"
                    value="Scratchpad.md"
                  >
                    Scratchpad.md
                  </option>
                  <option v-for="f in notepadFiles" :key="f.rel_path" :value="f.rel_path">
                    {{ f.rel_path }}
                  </option>
                </select>
              </div>
            </div>
            <div class="notepad-drawer__head-actions">
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="
                  showNotesDrawer = false;
                  router.push('/projects');
                "
              >
                Full Notes
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="showNotesDrawer = false"
              >
                Close
              </button>
            </div>
          </header>

          <div class="notepad-toolbar">
            <div class="ae-segmented">
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': notepadMode === 'edit' }"
                @click="notepadMode = 'edit'"
              >
                Edit
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': notepadMode === 'preview' }"
                @click="notepadMode = 'preview'"
              >
                Preview
              </button>
            </div>

            <div class="notepad-toolbar__right">
              <span v-if="notepadDirty" class="notepad-dirty-pill mono">unsaved</span>
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="notepadSaving || !notepadDirty"
                @click="saveNotepadFile"
              >
                {{ notepadSaving ? 'Saving…' : 'Save' }}
              </button>
            </div>
          </div>

          <div v-if="notepadError" class="notepad-error">{{ notepadError }}</div>

          <div class="notepad-body">
            <div v-if="notepadLoading" class="notepad-loading muted">Loading note…</div>
            <textarea
              v-else-if="notepadMode === 'edit'"
              v-model="notepadContent"
              class="notepad-editor mono"
              placeholder="Write project specs, scratchpad notes, or requirements…"
              @keydown.ctrl.s.prevent="saveNotepadFile"
              @keydown.meta.s.prevent="saveNotepadFile"
            />
            <div v-else class="notepad-preview">
              <AeMarkdown
                v-if="notepadContent.trim()"
                :text="notepadContent"
              />
              <div v-else class="muted" style="font-size: 12.5px">Empty note. Switch to Edit to write.</div>
            </div>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Open Built-In Desktop Browser Preview Tab Modal -->
    <Teleport to="body">
      <div
        v-if="showOpenBrowserModal"
        class="ae-modal-backdrop"
        @click.self="showOpenBrowserModal = false"
      >
        <div class="ae-modal ws-browser-modal" role="dialog" aria-label="Open Browser Preview">
          <div class="ws-browser-modal__head">
            <div>
              <h3 class="ae-modal-title">Open Browser Preview</h3>
              <p class="ws-browser-modal__sub muted">
                Render a local dev server or web URL inside Workspace. Agents can also open tabs via MCP <code>browser_open</code>.
              </p>
            </div>
            <button
              type="button"
              class="ae-icon-btn"
              aria-label="Close"
              @click="showOpenBrowserModal = false"
            >
              ×
            </button>
          </div>
          <form class="ws-browser-modal__form" @submit.prevent="submitNewBrowserTab">
            <label class="ae-field">
              <span class="ae-field-label">URL</span>
              <input
                ref="browserUrlInputRef"
                v-model="browserUrlDraft"
                type="text"
                class="ae-input mono"
                placeholder="http://localhost:5173"
                autocomplete="off"
                spellcheck="false"
                required
              />
            </label>
            <div class="ws-browser-presets">
              <button
                v-for="preset in ['http://localhost:5173', 'http://localhost:3000', 'http://localhost:8080', 'http://localhost:8000']"
                :key="preset"
                type="button"
                class="ws-browser-preset-chip mono"
                @click="browserUrlDraft = preset"
              >
                {{ preset.replace('http://', '') }}
              </button>
            </div>
            <label class="ae-field">
              <span class="ae-field-label">Tab label <span class="muted">(optional)</span></span>
              <input
                v-model="browserTitleDraft"
                type="text"
                class="ae-input"
                placeholder="Frontend Preview"
                autocomplete="off"
              />
            </label>
            <div class="ws-browser-modal__actions">
              <button
                type="button"
                class="ae-btn ae-btn--ghost"
                @click="showOpenBrowserModal = false"
              >
                Cancel
              </button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="!browserUrlDraft.trim() || openingBrowserTab"
              >
                {{ openingBrowserTab ? 'Opening…' : 'Open Preview' }}
              </button>
            </div>
          </form>
        </div>
      </div>
    </Teleport>

    <!-- Voice Hotkey Settings Popover (Teleported so Chat & Tmux triggers never clip) -->
    <Teleport to="body">
      <div
        v-if="showVoicePopover"
        ref="voicePopoverEl"
        class="voice-popover voice-popover--floating"
        :style="voicePopoverStyle"
        role="dialog"
        aria-label="Voice Hotkey Options"
      >
        <div class="voice-popover__head">
          <span>Voice Hotkey</span>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="
              showVoicePopover = false;
              capturingHotkey = false;
            "
          >
            Done
          </button>
        </div>

        <div class="voice-popover__row">
          <span class="voice-popover__label">Mode</span>
          <div class="ae-segmented">
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': settings.voiceMode === 'hold' }"
              @click="settings.voiceMode = 'hold'"
            >
              Hold
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': settings.voiceMode === 'toggle' }"
              @click="settings.voiceMode = 'toggle'"
            >
              Toggle
            </button>
          </div>
        </div>

        <div class="voice-popover__row">
          <span class="voice-popover__label">Keybinding</span>
          <button
            type="button"
            class="hotkey-capture-btn mono"
            :class="{ 'hotkey-capture-btn--active': capturingHotkey }"
            @click="capturingHotkey = !capturingHotkey"
          >
            {{
              capturingHotkey
                ? 'Press keys… (Esc)'
                : formatHotkeyLabel(settings.voiceHotkey)
            }}
          </button>
        </div>

        <div class="voice-presets">
          <button
            v-for="preset in VOICE_HOTKEY_PRESETS"
            :key="preset"
            type="button"
            class="voice-preset-chip mono"
            :class="{ 'voice-preset-chip--active': settings.voiceHotkey === preset }"
            @click="
              settings.voiceHotkey = preset;
              capturingHotkey = false;
            "
          >
            {{ formatHotkeyLabel(preset) }}
          </button>
        </div>

        <label class="voice-autosend">
          <input v-model="settings.voiceAutoSend" type="checkbox" />
          <span>Send automatically after speaking</span>
        </label>

        <div class="voice-popover__foot">
          <button
            type="button"
            class="voice-popover__link"
            @click="
              showVoicePopover = false;
              router.push('/tools');
            "
          >
            Extensions &amp; Tools →
          </button>
          <button
            type="button"
            class="voice-popover__link voice-popover__link--danger"
            @click="disableVoiceExtension"
          >
            Disable Voice
          </button>
        </div>
      </div>
    </Teleport>

    <!-- Click-to-Zoom Image Attachment Lightbox -->
    <Teleport to="body">
      <div
        v-if="lightboxImageUrl"
        class="t3-lightbox"
        @click.self="lightboxImageUrl = null"
      >
        <button
          type="button"
          class="t3-lightbox__close"
          aria-label="Close image preview"
          @click="lightboxImageUrl = null"
        >
          ×
        </button>
        <img :src="lightboxImageUrl" alt="Attachment preview" class="t3-lightbox__img" />
      </div>
    </Teleport>

    <!-- Active Session MCP Servers Modal -->
    <Teleport to="body">
      <div
        v-if="showSessionMcpsModal && activeSession?.entityId"
        class="ae-scrim"
        @click.self="showSessionMcpsModal = false"
      >
        <div class="ae-modal session-mcps-modal" role="dialog" aria-modal="true" aria-label="Session MCP Servers">
          <div class="ae-section-header">
            <div>
              <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">
                MCP Servers · {{ activeSession.label }}
              </h2>
              <div class="muted" style="font-size: 12px; margin-top: 2px">
                Attach or remove external MCP servers for this session, or add a new one
              </div>
            </div>
            <div style="display: flex; align-items: center; gap: 6px">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="openAddMcpFromWork('session')"
              >
                + Add MCP
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="showSessionMcpsModal = false"
              >
                Close
              </button>
            </div>
          </div>

          <div v-if="app.mcpIntegrations.length === 0" class="session-mcps-empty">
            <div style="font-size: 13px; font-weight: 600">No external MCP servers configured</div>
            <div class="muted" style="font-size: 12px">
              Add an MCP server (stdio or Streamable HTTP) right here, or manage policies for all agents in Integrations.
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              style="align-self: flex-start; margin-top: 6px"
              @click="openAddMcpFromWork('session')"
            >
              + Add MCP Server
            </button>
          </div>

          <div v-else class="session-mcps-list">
            <div
              v-for="mcp in app.mcpIntegrations"
              :key="mcp.id"
              class="session-mcp-row"
              :class="{
                'session-mcp-row--active': mcpIsActiveForAgent(
                  mcp,
                  activeSession.entityId,
                  activeSessionAgentSpec?.mcp_ids
                ),
              }"
            >
              <div class="session-mcp-row__info">
                <div class="session-mcp-row__title">
                  <span>{{ mcp.name }}</span>
                  <span class="mono muted" style="font-size: 11px">{{ mcp.server_key }}</span>
                  <span class="session-mcp-pill mono">{{ mcp.transport }}</span>
                </div>
                <div class="muted mono" style="font-size: 11px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap">
                  {{ mcp.transport === 'http' ? mcp.url : [mcp.command, ...(mcp.args || [])].filter(Boolean).join(' ') }}
                </div>
              </div>

              <div class="session-mcp-row__ctrl">
                <span
                  v-if="mcp.enabled && mcp.access_policy === 'all_agents'"
                  class="session-mcp-all-badge"
                >
                  All Agents
                </span>
                <button
                  v-else
                  type="button"
                  class="ae-btn ae-btn--sm"
                  :class="
                    mcpIsActiveForAgent(mcp, activeSession.entityId, activeSessionAgentSpec?.mcp_ids)
                      ? 'ae-btn--ghost'
                      : 'ae-btn--primary'
                  "
                  :disabled="updatingSessionMcpId === mcp.id"
                  @click="toggleActiveSessionMcp(mcp)"
                >
                  {{
                    mcpIsActiveForAgent(mcp, activeSession.entityId, activeSessionAgentSpec?.mcp_ids)
                      ? 'Remove'
                      : 'Attach'
                  }}
                </button>
              </div>
            </div>
          </div>

          <div class="muted" style="font-size: 11.5px; display: flex; justify-content: space-between; align-items: center; gap: 8px; flex-wrap: wrap">
            <span>Built-in <code class="mono">metrodeck</code> MCP is always connected.</span>
            <RouterLink to="/integrations" class="ae-btn ae-btn--ghost ae-btn--xs" @click="showSessionMcpsModal = false">
              Manage all in Integrations →
            </RouterLink>
          </div>
        </div>
      </div>
    </Teleport>

    <AeMcpEditorModal
      :open="showWorkMcpEditor"
      :default-agent-id="workMcpEditorTarget === 'session' ? activeSession?.entityId ?? null : null"
      @close="showWorkMcpEditor = false"
      @saved="handleWorkMcpSaved"
    />

    <AgentCapsulesModal
      :open="showCapsulesModal"
      :initial-tab="capsulesModalInitialTab"
      :project-id="activeProject?.id ?? null"
      :transfer-agent-id="capsulesTransferAgentId"
      :transfer-agent-label="capsulesTransferAgentLabel"
      :seed-pool-agent-id="capsulesSeedPoolAgentId"
      :seed-pool-agent-label="capsulesSeedPoolAgentLabel"
      @close="showCapsulesModal = false"
      @select-agent="(aid) => selectSession(`agent:${aid}`, { focusComposer: true })"
    />
    </div>
  </div>
</template>

<style scoped>
.work-root {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--ae-bg-canvas);
}

.stage-worktree-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 170px;
  padding: 3px 8px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-accent-primary, #60a5fa);
  font-size: 11px;
  line-height: 1.2;
}

.stage-worktree-pill--shared {
  color: var(--ae-amber-fg, #fbbf24);
}

.stage-worktree-pill__branch {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.stage-mcp-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
  white-space: nowrap;
}

.stage-mcp-btn:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}

.stage-mcp-btn--active {
  border-color: rgba(99, 102, 241, 0.4);
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.12));
  color: var(--ae-text-primary);
}

.stage-mcp-count {
  font-size: 10.5px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.22));
}

.spawn-mcp-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.spawn-mcp-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  cursor: pointer;
}

.spawn-mcp-chip--on,
.spawn-mcp-chip--all {
  border-color: var(--ae-accent, #6366f1);
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.16));
  color: var(--ae-text-primary);
}

.spawn-mcp-chip--all {
  cursor: default;
}

.spawn-mcp-badge {
  font-size: 10px;
  opacity: 0.78;
}

.session-mcps-modal {
  width: min(520px, calc(100vw - 28px));
  max-height: calc(100vh - 60px);
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.session-mcps-empty {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 14px;
  border-radius: 10px;
  border: 1px dashed var(--ae-border-subtle);
}

.session-mcps-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.session-mcp-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.02));
}

.session-mcp-row--active {
  border-color: rgba(99, 102, 241, 0.45);
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.08));
}

.session-mcp-row__info {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.session-mcp-row__title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  font-weight: 600;
}

.session-mcp-pill {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}

.session-mcp-all-badge {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-green, #22c55e);
  background: rgba(34, 197, 94, 0.12);
  border: 1px solid rgba(34, 197, 94, 0.28);
  padding: 3px 9px;
  border-radius: 999px;
  white-space: nowrap;
}

/* Chrome-style Pinned Project Tabs Strip */
.project-tabbar {
  height: 36px;
  min-height: 36px;
  background: var(--ae-bg-chrome);
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  padding: 4px 8px 0 8px;
  gap: 8px;
  flex-shrink: 0;
}

.project-tabbar__tabs {
  display: flex;
  align-items: flex-end;
  gap: 2px;
  min-width: 0;
  flex: 1;
  overflow-x: auto;
  scrollbar-width: none;
}

.project-tabbar__tabs::-webkit-scrollbar {
  display: none;
}

.chrome-tab {
  position: relative;
  height: 31px;
  max-width: 210px;
  min-width: 96px;
  padding: 0 12px;
  border: 1px solid transparent;
  border-bottom: none;
  border-radius: 8px 8px 0 0;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  cursor: pointer;
  flex-shrink: 0;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.chrome-tab:hover:not(.chrome-tab--active) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.chrome-tab--active {
  background: var(--ae-bg-canvas);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
  font-weight: 600;
  margin-bottom: -1px;
  padding-bottom: 1px;
}

.chrome-tab__dot {
  flex-shrink: 0;
}

.chrome-tab__name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.chrome-tab__count {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 99px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.chrome-tab-add {
  width: 26px;
  height: 26px;
  margin: 0 0 3px 4px;
  border-radius: 6px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 16px;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.chrome-tab-add:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.tab-pin-btn {
  width: 26px;
  height: 26px;
  margin-bottom: 4px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.tab-pin-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.tab-pin-btn--pinned {
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
}

.work-canvas {
  position: relative;
  flex: 1;
  display: flex;
  min-height: 0;
  overflow: hidden;
  background: var(--ae-bg-canvas);
}

.mobile-rail-scrim {
  display: none;
}

/* Slim Project-Scoped Rail */
.session-rail {
  position: relative;
  width: 252px;
  min-width: 190px;
  max-width: 460px;
  flex-shrink: 0;
  background: var(--ae-bg-rail);
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.session-rail__resizer {
  position: absolute;
  top: 0;
  right: -3px;
  bottom: 0;
  width: 7px;
  cursor: col-resize;
  z-index: 15;
  touch-action: none;
}

.session-rail__resizer::after {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  left: 3px;
  width: 2px;
  background: transparent;
  transition: background 120ms ease;
}

.session-rail__resizer:hover::after,
.session-rail--resizing .session-rail__resizer::after {
  background: var(--ae-accent-primary);
}

.project-picker-bar {
  height: 44px;
  padding: 0 8px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.project-select {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 8px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
}

.project-select:focus {
  outline: none;
  border-color: var(--ae-accent-primary);
}

.project-empty-btn {
  flex: 1;
  height: 28px;
  border-radius: 5px;
  border: 1px dashed var(--ae-border-default);
  background: transparent;
  color: var(--ae-accent-primary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.rail-add-btn {
  width: 26px;
  height: 26px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 15px;
  line-height: 1;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.rail-add-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.rail-scroll {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  overflow-x: hidden;
  padding: 10px 6px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.rail-section {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.rail-section__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 6px 2px;
}

.rail-heading {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.rail-mini-btn {
  width: 20px;
  height: 20px;
  border-radius: 4px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 14px;
  line-height: 1;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.rail-mini-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.orch-spawn-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 21px;
  padding: 0 7px;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--ae-violet-border);
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  transition: all var(--ae-duration-instant) var(--ae-ease-standard);
}

.orch-spawn-pill:hover:not(:disabled) {
  filter: brightness(1.1);
}

.orch-spawn-pill:disabled {
  opacity: 0.6;
  cursor: default;
}

.session-row--orchestrator {
  border: 1px solid var(--ae-violet-border);
  background: color-mix(in srgb, var(--ae-violet-bg) 55%, transparent);
}

.orch-badge {
  font-size: 9.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
  border: 1px solid var(--ae-violet-border);
  flex-shrink: 0;
}

.default-target-badge {
  font-size: 9.5px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  padding: 1px 4px;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.rail-muted {
  padding: 6px 8px;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.ws-vm-tree {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ws-vm-folder {
  display: flex;
  flex-direction: column;
  min-width: 0;
  max-width: 100%;
}

.ws-vm-folder__row {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 6px;
  border-radius: 6px;
  cursor: pointer;
  user-select: none;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  box-sizing: border-box;
  color: var(--ae-text-secondary);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard),
    color var(--ae-duration-instant) var(--ae-ease-standard);
}

.ws-vm-folder__row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ws-vm-folder__row--offline {
  opacity: 0.72;
}

.ws-vm-folder__row--updating {
  color: var(--ae-text-primary);
}

.ws-vm-folder__updating-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 1px 6px;
  border-radius: 999px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 9.5px;
  font-weight: 600;
  line-height: 1.4;
  flex-shrink: 0;
}

.ws-vm-folder__row:hover .ws-vm-folder__updating-pill {
  display: none;
}

.ws-vm-folder__updating-row {
  display: flex;
  align-items: center;
  gap: 7px;
  margin: 2px 4px 4px;
  padding: 5px 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11px;
  font-weight: 550;
  line-height: 1.3;
}

.ws-vm-folder__updating-text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ws-vm-folder__updating-spinner {
  width: 10px;
  height: 10px;
  border-radius: 50%;
  border: 1.5px solid color-mix(in srgb, var(--ae-accent-primary) 30%, transparent);
  border-top-color: var(--ae-accent-primary);
  animation: ae-vm-updating-spin 0.8s linear infinite;
  flex-shrink: 0;
}

@keyframes ae-vm-updating-spin {
  to {
    transform: rotate(360deg);
  }
}

.ws-vm-folder__chev {
  flex-shrink: 0;
  color: var(--ae-text-muted);
  transition: transform 140ms ease;
}

.ws-vm-folder__chev--open {
  transform: rotate(90deg);
}

.ws-vm-folder__icon {
  flex-shrink: 0;
  color: var(--ae-text-muted);
}

.ws-vm-folder__icon--active {
  color: var(--ae-accent-primary);
}

.ws-vm-folder__name {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ws-vm-folder__count {
  font-size: 10px;
  color: var(--ae-text-muted);
  padding: 0 4px;
  flex-shrink: 0;
}

.ws-vm-folder__actions {
  display: none;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}

.ws-vm-folder__row:hover .ws-vm-folder__count {
  display: none;
}

.ws-vm-folder__row:hover .ws-vm-folder__actions {
  display: flex;
}

.ws-vm-folder__act-btn {
  width: 21px;
  height: 21px;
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

.ws-vm-folder__act-btn:hover {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.ws-vm-folder__children {
  margin-bottom: 6px;
}

.ws-term-row {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 28px;
  padding: 0 6px 0 8px;
  border-radius: 6px;
  cursor: pointer;
  user-select: none;
  color: var(--ae-text-secondary);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard),
    color var(--ae-duration-instant) var(--ae-ease-standard);
}

.ws-term-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ws-term-row--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.ws-term-row__dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  flex-shrink: 0;
}

.ws-term-row__dot--live {
  background: var(--ae-emerald-fg);
}

.ws-term-row__dot--dead {
  background: var(--ae-rose-fg);
}

.ws-term-row__icon {
  flex-shrink: 0;
  color: var(--ae-text-muted);
}

.ws-term-row--active .ws-term-row__icon {
  color: var(--ae-accent-primary);
}

.ws-term-row__label {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12px;
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ws-term-row__tag {
  font-size: 9.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.ws-term-row:hover .ws-term-row__tag,
.ws-term-row--active .ws-term-row__tag {
  display: none;
}

.ws-term-row__close {
  display: none;
  width: 20px;
  height: 20px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted);
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.ws-term-row:hover .ws-term-row__close,
.ws-term-row--active .ws-term-row__close {
  display: inline-flex;
}

.ws-term-row__close:hover {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.ws-term-stage {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-height: 0;
  min-width: 0;
}

.ws-term-stage__hint {
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 340px;
}

.ws-term-stage__body {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  padding: 6px;
  background: var(--ae-term-bg, #08080b);
}

.ws-browser-section {
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.ws-browser-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ws-browser-row {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 8px;
  border-radius: 6px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard);
}

.ws-browser-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ws-browser-row--active {
  background: var(--ae-accent-bg);
  color: var(--ae-text-primary);
}

.ws-browser-row__icon {
  flex-shrink: 0;
  color: var(--ae-text-muted);
}

.ws-browser-row--active .ws-browser-row__icon {
  color: var(--ae-accent-primary);
}

.ws-browser-row__label {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12px;
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ws-browser-row__tag {
  font-size: 9.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
  max-width: 78px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ws-browser-row:hover .ws-browser-row__tag,
.ws-browser-row--active .ws-browser-row__tag {
  display: none;
}

.ws-browser-row__close {
  display: none;
  width: 20px;
  height: 20px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted);
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.ws-browser-row:hover .ws-browser-row__close,
.ws-browser-row--active .ws-browser-row__close {
  display: inline-flex;
}

.ws-browser-row__close:hover {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.ws-browser-stage {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-height: 0;
  min-width: 0;
}

.ws-browser-modal {
  width: min(460px, calc(100vw - 32px));
}

.ws-browser-modal__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 14px;
}

.ws-browser-modal__sub {
  margin: 4px 0 0;
  font-size: 12px;
  line-height: 1.45;
}

.ws-browser-modal__form {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.ws-browser-presets {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.ws-browser-preset-chip {
  height: 24px;
  padding: 0 8px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-secondary);
  font-size: 11px;
  cursor: pointer;
  transition: all var(--ae-duration-instant) var(--ae-ease-standard);
}

.ws-browser-preset-chip:hover {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-bg);
  color: var(--ae-text-primary);
}

.ws-browser-modal__actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 4px;
}

.session-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  max-width: 100%;
}

/*
 * A session row under a dragged selection. Deliberately louder than hover and distinct from
 * `--active`: a drop sends the text, so the row about to receive it has to be unmistakable.
 * Pointer events on children are off during the drag so the row is one target rather than several,
 * which is what stops `dragleave` firing as the cursor crosses a child element.
 */
.session-row--drop-target {
  border-color: var(--ae-accent-primary, #8b7dff);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 14%, transparent);
  box-shadow: inset 0 0 0 1px var(--ae-accent-primary, #8b7dff);
}

.session-row--drop-target * {
  pointer-events: none;
}

/*
 * A row being dragged to a new slot. Quieter than the send-to-agent target above, because this
 * rearranges a list rather than delivering anything — and the two gestures land on the same rows,
 * so they must not look alike.
 */
.session-row--dragging {
  opacity: 0.45;
}

.session-row--reorder-target {
  border-color: var(--ae-text-muted);
  box-shadow: inset 0 2px 0 0 var(--ae-text-default);
}

.session-row[draggable='true'] {
  /* Keeps the row's own click-to-select feel; the drag is a deliberate gesture, not a hover hint. */
  -webkit-user-drag: element;
}

.session-row {
  width: 100%;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  box-sizing: border-box;
  text-align: left;
  border: 1px solid transparent;
  background: transparent;
  padding: 7px 9px;
  border-radius: 7px;
  display: flex;
  flex-direction: column;
  gap: 3px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard),
    border-color var(--ae-duration-instant) var(--ae-ease-standard);
}

.session-row__top {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  overflow: hidden;
}

.session-row__preview {
  padding-left: 15px;
  height: 15px;
  min-height: 15px;
  width: 100%;
  min-width: 0;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  gap: 3px;
  font-size: 11px;
  line-height: 15px;
  color: var(--ae-text-muted);
  overflow: hidden;
  max-width: 100%;
}

.session-row__preview-text {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-row__preview-empty {
  flex: 1 1 auto;
  min-width: 0;
  opacity: 0.55;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/*
 * Deliberately not transitioned. `max-width` and `margin-left` are layout properties, so
 * animating them re-flowed the row's subtitle for the whole 140ms — on the way in AND on the way
 * out. Running the mouse down the session list meant two rows reflowing continuously, and the
 * timestamp visibly lingered on the row you had just left. Appearing and disappearing in a single
 * frame is both cheaper and what "instant" actually looks like.
 */
.session-row__timing {
  flex: 0 0 auto;
  max-width: 0;
  margin-left: 0;
  opacity: 0;
  overflow: hidden;
  white-space: nowrap;
  font-size: 10px;
  color: var(--ae-text-secondary);
}

.session-row:hover .session-row__timing,
.session-row:focus-visible .session-row__timing {
  opacity: 1;
  max-width: 120px;
  margin-left: 6px;
}

.session-row__skeleton {
  display: inline-block;
  height: 8px;
  border-radius: 4px;
  background: var(--ae-bg-hover, rgba(255, 255, 255, 0.1));
  will-change: opacity;
  animation: ae-session-shimmer 1.35s ease-in-out infinite;
}

/* GPU-composited opacity pulse (avoids 60Hz main-thread RecalcStyle from background-position). */
@keyframes ae-session-shimmer {
  0%, 100% { opacity: 0.42; }
  50% { opacity: 0.95; }
}

.preview-you {
  color: var(--ae-text-secondary);
  font-weight: 600;
  flex-shrink: 0;
}

/* Unsent draft takes over the subtitle line so you can see what you were mid-way through. */
.preview-draft {
  color: var(--ae-amber-fg);
  font-weight: 600;
  flex-shrink: 0;
}

.session-row__preview-text--draft {
  color: var(--ae-text-secondary);
  font-style: italic;
}

.session-row__preview-text--activity {
  color: var(--ae-blue-fg, var(--ae-accent));
  font-weight: 500;
}

.session-row__preview-text--activity-pale {
  color: var(--ae-working-pale);
  font-weight: 450;
}

.resource-row {
  width: 100%;
  text-align: left;
  border: none;
  background: transparent;
  padding: 7px 8px;
  border-radius: 6px;
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard);
}

.session-row:hover,
.resource-row:hover {
  background: var(--ae-bg-surface);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

/*
 * Selection lands in the frame you clicked. The 90ms fade on `.session-row` is right for hover —
 * it smooths the pointer sweeping across rows — but applied to the click it reads as the app
 * thinking about it. The row being left still fades out under that base rule, which is what makes
 * the switch look like the highlight moved rather than blinked.
 */
.session-row--active {
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, var(--ae-bg-elevated));
  border-color: color-mix(in srgb, var(--ae-accent-primary) 40%, var(--ae-border-default));
  box-shadow: inset 3px 0 0 var(--ae-accent-primary);
  color: var(--ae-text-primary);
  transition: none;
}

.session-row--active .session-row__name {
  font-weight: 600;
}

.res-icon {
  width: 14px;
  height: 14px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.session-row__name {
  flex: 1 1 auto;
  min-width: 56px;
  font-size: 12.5px;
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-row__rt,
.session-row__state {
  flex-shrink: 0;
  white-space: nowrap;
  font-size: 10px;
  color: var(--ae-text-muted);
}

.state-text--working { color: var(--ae-accent-primary); font-weight: 600; }
.state-text--working-pale,
.state-text--waiting_on_subagents { color: var(--ae-working-pale); font-weight: 500; }
.state-text--needs_input { color: var(--ae-amber-fg); font-weight: 600; }
.state-text--completed { color: var(--ae-emerald-fg); font-weight: 600; }
.state-text--idle { color: var(--ae-text-muted); }

.session-row--completed {
  background: var(--ae-emerald-bg);
  border-left: 2px solid var(--ae-emerald-fg);
  color: var(--ae-text-primary);
}

.session-row--notified {
  color: var(--ae-text-primary);
}

.session-row--notified-emerald {
  background: var(--ae-emerald-bg);
  border-left: 2px solid var(--ae-emerald-fg);
}

.session-row--notified-amber {
  background: var(--ae-amber-bg);
  border-left: 2px solid var(--ae-amber-fg);
}

.session-row--notified-rose {
  background: var(--ae-rose-bg);
  border-left: 2px solid var(--ae-rose-fg);
}

.session-row--notified-cyan {
  background: var(--ae-cyan-bg);
  border-left: 2px solid var(--ae-cyan-fg);
}

.preview-notified {
  font-weight: 650;
  flex-shrink: 0;
}

.preview-notified--emerald { color: var(--ae-emerald-fg); }
.preview-notified--amber { color: var(--ae-amber-fg); }
.preview-notified--rose { color: var(--ae-rose-fg); }
.preview-notified--cyan { color: var(--ae-cyan-fg); }

.stage-notified-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 260px;
  padding: 2px 8px;
  border-radius: 99px;
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  border: 1px solid var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
  transition: opacity var(--ae-duration-fast) ease;
}

.stage-notified-pill:hover {
  opacity: 0.85;
}

.stage-notified-pill--amber {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.stage-notified-pill--rose {
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.stage-notified-pill--cyan {
  border-color: var(--ae-cyan-border);
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
}

.stage-notified-pill__text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.stage-notified-pill__close {
  opacity: 0.72;
  font-size: 12px;
  line-height: 1;
}

.unauth-banner {
  padding: 8px 16px;
  background: var(--ae-amber-bg);
  border-bottom: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 12.5px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-shrink: 0;
}

.stage-status {
  font-size: 11.5px;
  font-weight: 500;
}

.stage-sync-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px;
  border-radius: 99px;
  font-size: 10.5px;
  font-weight: 600;
  line-height: 1.3;
  flex-shrink: 0;
  white-space: nowrap;
  user-select: none;
  border: 1px solid var(--ae-cyan-border);
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
}

.stage-sync-pill--reconnecting {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.stage-sync-pill__spinner {
  flex-shrink: 0;
  animation: stageSyncSpin 0.85s linear infinite;
}

@keyframes stageSyncSpin {
  from {
    transform: rotate(0deg);
  }
  to {
    transform: rotate(360deg);
  }
}

@media (prefers-reduced-motion: reduce) {
  .stage-sync-pill__spinner {
    animation: none;
  }
}

.stage-sync-fade-enter-active,
.stage-sync-fade-leave-active {
  transition: opacity 150ms ease, transform 150ms ease;
}

.stage-sync-fade-enter-from,
.stage-sync-fade-leave-to {
  opacity: 0;
  transform: translateY(-1px);
}

/* `.sdot` and its variants are global — see styles/global.css. */

/* Main Uncluttered Focus Stage + Generalized Side-by-Side Split Dock */
.focus-stage {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: row;
  min-height: 0;
  overflow: hidden;
}

.stage-primary-pane {
  flex: 1 1 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.focus-stage--resizing :deep(iframe) {
  pointer-events: none;
}

.stage-split-resizer {
  width: 5px;
  margin-left: -2px;
  margin-right: -3px;
  cursor: col-resize;
  position: relative;
  z-index: 25;
  flex-shrink: 0;
}

.stage-split-resizer::after {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  left: 2px;
  width: 1px;
  background: var(--ae-border-subtle);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard), width 120ms ease;
}

.stage-split-resizer:hover::after,
.stage-split-resizer--active::after {
  width: 2px;
  background: var(--ae-accent-primary);
}

.stage-side-dock {
  flex: 0 0 auto;
  min-width: 300px;
  max-width: 68%;
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--ae-bg-canvas);
  overflow: hidden;
}

.side-dock-bar {
  height: 44px;
  padding: 0 8px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  flex-shrink: 0;
}

.side-dock-tabs {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: 1 1 auto;
  min-width: 0;
  overflow-x: auto;
  scrollbar-width: none;
}

.side-dock-tabs::-webkit-scrollbar {
  display: none;
}

.side-dock-tab {
  height: 28px;
  max-width: 170px;
  padding: 0 6px 0 8px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
  flex-shrink: 0;
  transition: background var(--ae-duration-instant) var(--ae-ease-standard), color var(--ae-duration-instant) var(--ae-ease-standard);
}

.side-dock-tab:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.side-dock-tab--active {
  background: var(--ae-bg-canvas);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.side-dock-tab__icon {
  flex-shrink: 0;
  color: var(--ae-text-muted);
}

.side-dock-tab--active .side-dock-tab__icon {
  color: var(--ae-accent-primary);
}

.side-dock-tab__label {
  font-size: 11.5px;
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.side-dock-tab__dirty {
  width: 5px;
  height: 5px;
  border-radius: 99px;
  background: var(--ae-amber-fg);
  flex-shrink: 0;
}

.side-dock-tab__close {
  width: 18px;
  height: 18px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  opacity: 0.65;
}

.side-dock-tab__close:hover {
  opacity: 1;
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.side-dock-actions {
  display: flex;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}

.side-dock-icon-btn {
  width: 26px;
  height: 26px;
  border-radius: 5px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.side-dock-icon-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.side-dock-body {
  flex: 1 1 auto;
  min-height: 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.side-dock-notes {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--ae-bg-canvas);
}

.side-dock-notes__toolbar {
  height: 38px;
  padding: 0 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.side-dock-notes__select {
  flex: 1 1 auto;
  min-width: 0;
  height: 26px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 11.5px;
}

.side-dock-notes__content {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.stage-bar {
  position: relative;
  z-index: 25;
  height: 44px;
  padding: 0 14px;
  border-bottom: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-shrink: 0;
}

.stage-bar__left,
.stage-bar__right {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.stage-icon-btn {
  width: 28px;
  height: 28px;
  border-radius: 5px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.stage-icon-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.stage-bg-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 9px;
  border-radius: 999px;
  border: 1px solid var(--ae-indigo-border);
  background: var(--ae-indigo-bg);
  color: var(--ae-indigo-fg);
  font-size: 11px;
  font-weight: 550;
  white-space: nowrap;
  cursor: pointer;
  transition: background-color 120ms ease, border-color 120ms ease;
}

.stage-bg-pill:hover,
.stage-bg-pill--open {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.stage-bg-pill__compact {
  display: none;
}

.stage-bg-pill__dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-indigo-fg);
  animation: ae-pulse-dot 1.8s ease-in-out infinite;
}

@keyframes ae-pulse-dot {
  0%, 100% { opacity: 1; transform: scale(1); }
  50% { opacity: 0.45; transform: scale(0.82); }
}

.stage-more-wrap {
  position: relative;
  display: inline-flex;
  align-items: center;
}

.stage-more-btn {
  position: relative;
}

.stage-more-btn--open {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.stage-more-dot {
  position: absolute;
  top: 5px;
  right: 5px;
  width: 5px;
  height: 5px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
}

.stage-more-menu {
  position: absolute;
  top: calc(100% + 6px);
  right: 0;
  min-width: 214px;
  max-width: calc(100vw - 20px);
  max-height: calc(100dvh - 140px);
  overflow-y: auto;
  padding: 6px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 2px;
  z-index: 60;
}

.stage-more-section {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding: 4px 6px 8px;
  margin-bottom: 4px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.stage-more-label {
  font-size: 10px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.stage-more-select {
  width: 100%;
  height: 28px;
  padding: 0 8px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12px;
  cursor: pointer;
}

.stage-more-select:hover {
  border-color: var(--ae-border-strong);
}

.stage-more-item {
  width: 100%;
  height: 30px;
  padding: 0 8px;
  border-radius: var(--ae-radius-sm);
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  text-align: left;
  transition: background var(--ae-duration-instant) var(--ae-ease-standard);
}

.stage-more-item:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.stage-more-item--active {
  background: var(--ae-accent-bg);
  color: var(--ae-text-primary);
}

.stage-more-item__label {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.stage-more-badge {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-accent-bg);
  color: var(--ae-accent-primary);
  border: 1px solid var(--ae-accent-border);
}

.stage-title {
  font-size: 13.5px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.stage-rt {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.stage-account-select {
  height: 24px;
  max-width: 190px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  cursor: pointer;
}

.stage-account-select:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.stage-details {
  padding: 7px 16px;
  background: var(--ae-bg-sunken);
  border-bottom: 1px solid var(--ae-border-subtle);
  font-size: 11px;
  color: var(--ae-text-muted);
  display: flex;
  gap: 16px;
  flex-wrap: wrap;
}

.stage-body {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.stage-swipe-track {
  position: absolute;
  inset: 0;
  contain: layout style;
}

.session-swipe-peek {
  position: absolute;
  top: 50%;
  transform: translateY(-50%);
  z-index: 12;
  pointer-events: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 62vw;
  padding: 7px 12px;
  border-radius: 999px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 600;
  box-shadow: var(--ae-shadow-popover);
  transition:
    border-color 120ms ease,
    background-color 120ms ease,
    color 120ms ease;
}

.session-swipe-peek--prev {
  left: 12px;
}

.session-swipe-peek--next {
  right: 12px;
}

.session-swipe-peek--ready {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.session-swipe-peek__label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-swipe-peek__arrow {
  font-size: 15px;
  line-height: 1;
}

.stage-layer {
  position: absolute;
  inset: 0;
  visibility: hidden;
  opacity: 0;
  pointer-events: none;
  z-index: 0;
}

.stage-layer--active {
  visibility: visible;
  opacity: 1;
  pointer-events: auto;
  z-index: 2;
}

.chat-pane {
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.stage-stream {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  overflow-x: hidden;
  overflow-anchor: none;
  overscroll-behavior-y: contain;
  -webkit-overflow-scrolling: touch;
  padding: 20px 24px;
  display: flex;
  flex-direction: column;
}

.stream-welcome {
  margin: auto;
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  max-width: 420px;
}

.welcome-mark {
  padding: 4px 10px;
  border-radius: 5px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 12px;
  font-weight: 600;
}

.welcome-name {
  font-size: 18px;
  font-weight: 600;
}

.welcome-starting {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  margin-top: 10px;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.welcome-starting__cancel {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-left: 6px;
  padding: 3px 9px;
  border-radius: 999px;
  border: 1px solid color-mix(in srgb, var(--ae-danger, #ef4444) 36%, transparent);
  background: color-mix(in srgb, var(--ae-danger, #ef4444) 10%, transparent);
  color: var(--ae-danger, #ef4444);
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
  transition: background 120ms ease, border-color 120ms ease;
}

.welcome-starting__cancel:hover {
  background: color-mix(in srgb, var(--ae-danger, #ef4444) 18%, transparent);
  border-color: color-mix(in srgb, var(--ae-danger, #ef4444) 55%, transparent);
}

.welcome-offline-note {
  margin-top: 10px;
  max-width: 320px;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-muted);
  text-align: center;
}

.welcome-error-note {
  margin-top: 12px;
  max-width: 360px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 10px;
  padding: 12px 14px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-amber-border);
  background: var(--ae-amber-bg);
  color: var(--ae-text-secondary);
  font-size: 12px;
  line-height: 1.45;
  text-align: center;
}

.welcome-error-note__text {
  color: var(--ae-text-primary);
  word-break: break-word;
}

.welcome-error-note__retry {
  min-width: 84px;
}

.stream-loading {
  max-width: 780px;
  width: 100%;
  margin: 0 auto;
  padding-top: 8px;
  display: flex;
  flex-direction: column;
  gap: 24px;
}

.stream-loading__head {
  display: inline-flex;
  align-items: center;
  gap: 10px;
  align-self: center;
  padding: 6px 12px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
}

.stream-loading__text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 240px;
}

.stream-loading__spinner {
  width: 14px;
  height: 14px;
  border-radius: 999px;
  border: 1.75px solid var(--ae-border-default);
  border-top-color: var(--ae-accent-primary);
  animation: ae-stream-spin 0.85s linear infinite;
  flex-shrink: 0;
}

/* Matches the 12px glyph in the quick-send chip, so the chip keeps its width while sending. */
.stream-loading__spinner--xs {
  width: 12px;
  height: 12px;
  border-width: 1.5px;
}

.stream-loading__spinner--lg {
  width: 24px;
  height: 24px;
  border-width: 2px;
}

.stage-hydrating {
  margin: auto;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  color: var(--ae-text-muted);
}

.stage-hydrating__title {
  font-size: 13px;
  font-weight: 500;
  color: var(--ae-text-secondary);
}

.stream-skeleton {
  display: flex;
  flex-direction: column;
  gap: 22px;
}

.skel-turn {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.skel-turn--user {
  align-items: flex-end;
}

.skel-turn--agent {
  align-items: flex-start;
}

.skel-bar {
  display: block;
  border-radius: 8px;
  background: var(--ae-bg-hover);
  will-change: opacity;
  animation: ae-skel-shimmer 1.4s ease-in-out infinite;
}

.skel-bar--user {
  width: 58%;
  max-width: 320px;
  height: 38px;
  border-radius: 14px 14px 4px 14px;
}

.skel-bar--user-sm {
  width: 42%;
  max-width: 220px;
  height: 34px;
  border-radius: 14px 14px 4px 14px;
}

.skel-bar--meta {
  width: 96px;
  height: 11px;
  border-radius: 5px;
  opacity: 0.7;
}

.skel-bar--lg {
  width: 92%;
  height: 14px;
}

.skel-bar--md {
  width: 74%;
  height: 14px;
}

.skel-bar--sm {
  width: 48%;
  height: 14px;
}

@keyframes ae-stream-spin {
  to {
    transform: rotate(360deg);
  }
}

/* GPU-composited opacity pulse (avoids 60Hz main-thread RecalcStyle on mobile WebViews). */
@keyframes ae-skel-shimmer {
  0%, 100% {
    opacity: 0.4;
  }
  50% {
    opacity: 0.92;
  }
}

.stream-feed {
  max-width: min(920px, 100%);
  width: 100%;
  min-width: 0;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 18px;
  padding-bottom: 18px;
  box-sizing: border-box;
}

/* ---- T3 Code Editorial Chat Turns ---- */
.t3-load-older-bar {
  display: flex;
  justify-content: center;
  padding: 2px 0 6px;
}

.t3-load-older-btn {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 6px 14px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 550;
  cursor: pointer;
  touch-action: manipulation;
  transition: background-color 110ms ease, border-color 110ms ease, color 110ms ease;
}

.t3-load-older-btn:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}

.t3-load-older-btn:disabled {
  opacity: 0.7;
  cursor: default;
}

.preview-special {
  color: var(--ae-violet-fg, #a78bfa);
  font-weight: 600;
  margin-right: 3px;
  flex-shrink: 0;
}

.t3-chevron {
  flex-shrink: 0;
  transition: transform 0.14s ease;
}

.t3-chevron--open {
  transform: rotate(90deg);
}

.t3-working-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 2px 13px;
  font-size: 12px;
  color: var(--ae-text-muted);
  width: 100%;
  max-width: 100%;
  min-width: 0;
  overflow: hidden;
  box-sizing: border-box;
}

.t3-working-row > span:not(.sdot):not(.t3-working-activity) {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.t3-working-activity {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex: 0 1 auto;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
}

.t3-working-activity__label {
  flex: 0 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.t3-working-activity__label--descriptive {
  color: var(--ae-text-secondary);
  font-weight: 500;
}

.t3-working-activity__detail {
  flex: 0 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--ae-bg-sunken, rgba(255, 255, 255, 0.06)) 80%, transparent);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}

/* The agent's own turn is done — only work it launched is still out. Muted so a glance tells
   "the agent is doing this itself" apart from "the agent is waiting on something". */
.t3-working-row--awaiting {
  opacity: 0.88;
}

.t3-working-label {
  display: inline-flex;
  align-items: baseline;
}

/*
 * The trailing "…" was a single static character, which made the row the only part of a
 * running turn that never moved. Three staggered dots cost one compositor-only animation
 * (`translateY` and `opacity`, no layout) and are hidden from assistive tech, which still
 * reads "<runtime> is working".
 */
/*
 * Subordinate to the working label on purpose: the agent IS working, and this is extra context
 * about work it launched and moved past — not a competing status.
 */
.t3-bg-badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  flex-shrink: 0;
  max-width: 40%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  margin-left: 2px;
  padding: 1px 7px;
  border-radius: 999px;
  border: 1px solid var(--ae-working-pale-border);
  background: var(--ae-working-pale-bg);
  color: var(--ae-working-pale);
  font: inherit;
  font-size: 10.5px;
  cursor: pointer;
}

.t3-bg-badge:hover {
  border-color: var(--ae-working-pale);
}

.t3-working-dots {
  display: inline-flex;
  align-items: flex-end;
  flex-shrink: 0;
  gap: 2px;
  margin-left: 2px;
}

.t3-working-dots i {
  width: 3px;
  height: 3px;
  border-radius: 50%;
  /* Not `currentColor`: the shimmering label next to these sets `color: transparent`, and the
     dots used to inherit it and vanish. */
  background: var(--ae-text-muted);
  opacity: 0.35;
  animation: t3-working-dot 1.25s ease-in-out infinite;
}

.t3-working-dots i:nth-child(2) {
  animation-delay: 0.16s;
}

.t3-working-dots i:nth-child(3) {
  animation-delay: 0.32s;
}

@keyframes t3-working-dot {
  0%, 70%, 100% { transform: translateY(0); opacity: 0.35; }
  35% { transform: translateY(-3px); opacity: 1; }
}

.t3-interrupt-link {
  flex-shrink: 0;
  white-space: nowrap;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  padding: 2px 6px;
  border-radius: 4px;
  cursor: pointer;
  text-decoration: underline;
  text-underline-offset: 2px;
}

.t3-interrupt-link__short {
  display: none;
}

.t3-interrupt-link:hover {
  color: var(--ae-rose-fg);
}

/* ---- T3 Code Floating Multi-Line Composer Dock + Queued Chats Tray ---- */
.t3-composer-shell {
  padding: 10px 20px 16px;
  border-top: 1px solid var(--ae-border-subtle);
  background: color-mix(in srgb, var(--ae-bg-rail) 68%, var(--ae-bg-canvas));
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.t3-queue-tray {
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
  border-radius: 12px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-amber-border);
  box-shadow: 0 3px 14px rgba(0, 0, 0, 0.16);
  overflow: hidden;
}

.t3-queue-tray__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 12px;
  background: color-mix(in srgb, var(--ae-amber-bg) 45%, var(--ae-bg-sunken));
  border-bottom: 1px solid var(--ae-border-subtle);
}

.t3-queue-tray__title {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 11.5px;
  font-weight: 650;
  color: var(--ae-amber-fg);
}

.t3-queue-tray__hint {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.t3-queue-list {
  display: flex;
  flex-direction: column;
  max-height: 156px;
  overflow-y: auto;
}

.t3-queue-item {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 7px 10px 7px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  transition: background-color 110ms ease;
}

.t3-queue-item:last-child {
  border-bottom: none;
}

.t3-queue-item:hover {
  background: var(--ae-bg-hover);
}

.t3-queue-idx {
  width: 18px;
  height: 18px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.t3-queue-text {
  flex: 1;
  min-width: 0;
  font-size: 12.5px;
  line-height: 1.4;
  color: var(--ae-text-primary);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
}

.t3-queue-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.t3-queue-send-btn {
  height: 24px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11px;
  font-weight: 600;
  font-family: inherit;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-queue-send-btn:hover:not(:disabled) {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: #ffffff;
}

.t3-queue-send-btn:disabled {
  opacity: 0.7;
  cursor: default;
}

.t3-queue-send-btn--sending {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
}

.t3-queue-item--sending {
  opacity: 0.85;
}

.t3-inline-spinner {
  width: 11px;
  height: 11px;
  border-radius: 50%;
  border: 1.7px solid currentColor;
  border-top-color: transparent;
  display: inline-block;
  flex-shrink: 0;
  animation: t3-spin 0.65s linear infinite;
}

@keyframes t3-spin {
  to {
    transform: rotate(360deg);
  }
}

.t3-queue-icon-btn {
  width: 24px;
  height: 24px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-queue-icon-btn:hover {
  background: var(--ae-bg-sunken);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.t3-queue-icon-btn--danger:hover {
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
  color: var(--ae-rose-fg);
}

.t3-composer-box {
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
  border-radius: 14px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: 0 4px 20px rgba(0, 0, 0, 0.24);
  display: flex;
  flex-direction: column;
  transition: border-color 0.14s ease, box-shadow 0.14s ease;
}

.t3-composer-box:focus-within {
  border-color: var(--ae-border-strong);
  box-shadow: 0 4px 24px rgba(0, 0, 0, 0.28), 0 0 0 1px var(--ae-accent-primary-soft);
}

.t3-composer-box--drag {
  border-color: var(--ae-accent-primary);
  box-shadow: 0 0 0 2px var(--ae-accent-primary-soft);
}

.t3-attach-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  padding: 10px 12px 2px;
}

.t3-attach-thumb {
  position: relative;
  width: 58px;
  height: 58px;
  border-radius: 8px;
  overflow: visible;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  flex-shrink: 0;
}

.t3-attach-thumb__img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  border-radius: 7px;
  cursor: zoom-in;
  display: block;
}

.t3-attach-thumb__remove {
  position: absolute;
  top: -6px;
  right: -6px;
  width: 18px;
  height: 18px;
  border-radius: 99px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 12px;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.t3-attach-thumb__remove:hover {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
}

.t3-attach-thumb--error {
  border-color: var(--ae-rose-solid);
}

.t3-attach-thumb__overlay {
  position: absolute;
  inset: 0;
  border-radius: 7px;
  background: rgba(8, 12, 20, 0.52);
  backdrop-filter: blur(1.5px);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  pointer-events: none;
}

.t3-attach-thumb__overlay--error {
  border: none;
  padding: 0;
  background: rgba(127, 29, 29, 0.62);
  color: #fecaca;
  pointer-events: auto;
  cursor: pointer;
}

.t3-attach-thumb__overlay--error:hover {
  background: rgba(153, 27, 27, 0.78);
  color: #ffffff;
}

.t3-attach-ring {
  transform: rotate(-90deg);
  animation: t3-attach-ring-spin 1.8s linear infinite;
}

.t3-attach-ring__track {
  fill: none;
  stroke: rgba(255, 255, 255, 0.24);
  stroke-width: 2.5;
}

.t3-attach-ring__fill {
  fill: none;
  stroke: var(--ae-accent-primary, #38bdf8);
  stroke-width: 2.5;
  stroke-linecap: round;
  transition: stroke-dashoffset 160ms ease-out;
}

@keyframes t3-attach-ring-spin {
  from {
    transform: rotate(-90deg);
  }
  to {
    transform: rotate(270deg);
  }
}

.t3-bubble-images {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 6px;
}

.t3-bubble-images:last-child {
  margin-bottom: 0;
}

.t3-bubble-img-btn {
  padding: 0;
  border: 1px solid var(--ae-border-default);
  border-radius: 8px;
  overflow: hidden;
  background: var(--ae-bg-sunken);
  cursor: zoom-in;
  display: block;
}

.t3-bubble-img {
  display: block;
  max-width: 240px;
  max-height: 180px;
  object-fit: cover;
}

.t3-composer-editor-wrap {
  position: relative;
  width: 100%;
  display: flex;
  flex-direction: column;
}

.t3-composer-textarea {
  position: relative;
  z-index: 1;
  width: 100%;
  min-height: 44px;
  max-height: 180px;
  padding: 12px 15px 6px;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: inherit;
  font-size: 15px;
  line-height: 1.54;
  resize: none;
  outline: none;
}

.t3-composer-textarea::placeholder {
  color: var(--ae-text-muted);
}

/* Who the ids in the current draft point at — the last cheap place to catch a wrong address. */
.t3-composer-idhints {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 2px 4px 0;
}

.t3-composer-idhint {
  display: inline-flex;
  align-items: baseline;
  gap: 5px;
  padding: 1px 7px;
  border-radius: 10px;
  font-size: 11px;
  font-weight: 500;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  cursor: help;
}

.t3-composer-idhint__meta {
  font-family: var(--ae-font-mono);
  font-size: 10px;
  font-weight: 400;
  opacity: 0.75;
}

/* Unresolved reads as a caution, not an error: it may simply be an id-shaped word. */
.t3-composer-idhint--unknown {
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  font-family: var(--ae-font-mono);
  font-weight: 400;
}

.t3-composer-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px 9px;
  overflow: hidden;
}

.t3-composer-bar__left {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1 1 auto;
  overflow: hidden;
}

.t3-composer-bar__right {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
}

.t3-quick-send-short {
  display: none;
}

.spawn-model-box {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 9px 10px;
  border-radius: 9px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.spawn-model-row {
  display: grid;
  grid-template-columns: 56px minmax(0, 1.35fr) minmax(0, 1fr);
  align-items: center;
  gap: 6px;
}

.spawn-model-tag {
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.01em;
  color: var(--ae-text-secondary);
}

.spawn-model-tag--amber {
  color: var(--ae-amber-fg, #f5b025);
}

.spawn-model-tag--indigo {
  color: var(--ae-indigo-fg, #818cf8);
}

.spawn-model-select,
.spawn-effort-select {
  height: 30px;
  padding: 0 8px;
  font-size: 12px;
  min-width: 0;
  width: 100%;
}

.t3-dock-btn {
  width: 28px;
  height: 28px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.t3-dock-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.t3-dock-btn--rec {
  background: var(--ae-rose-solid);
  color: #ffffff;
  box-shadow: 0 0 0 3px var(--ae-rose-bg);
}

.t3-dock-btn--proc {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.t3-hotkey-pill {
  height: 26px;
  padding: 0 7px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 10.5px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.t3-hotkey-pill:hover,
.t3-hotkey-pill--open {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.t3-hotkey-kbd {
  padding: 0 4px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 10px;
}

.spawn-model-single-row {
  display: grid;
  grid-template-columns: minmax(0, 1.45fr) minmax(0, 1fr);
  align-items: center;
  gap: 8px;
}

.spawn-model-custom-input {
  margin-top: 6px;
  height: 30px;
  font-size: 12px;
}

.model-modal__fields {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin-bottom: 10px;
}

.t3-model-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 240px;
  min-width: 0;
  height: 24px;
  padding: 0 8px;
  border-radius: 99px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 11px;
  cursor: pointer;
  transition: border-color 120ms ease, color 120ms ease, background 120ms ease;
}

.t3-model-pill:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
  background: var(--ae-bg-elevated);
}

.t3-model-pill__rt {
  flex-shrink: 0;
  opacity: 0.72;
}

.t3-model-pill__sep {
  flex-shrink: 0;
  opacity: 0.45;
}

.t3-model-pill__val {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
}

.t3-model-pill__chev {
  flex-shrink: 0;
  opacity: 0.65;
}

.t3-dock-meta {
  font-size: 11px;
  color: var(--ae-text-muted);
  padding: 0 4px;
  opacity: 0.75;
}

.t3-stop-btn {
  height: 28px;
  padding: 0 10px;
  border-radius: 99px;
  border: 1px solid var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
  font-size: 11.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
}

.t3-stop-btn:hover {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
}

.t3-stop-square {
  width: 7px;
  height: 7px;
  border-radius: 1.5px;
  background: currentColor;
}

.t3-quick-send-btn {
  height: 28px;
  padding: 0 10px;
  border-radius: 99px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11.5px;
  font-weight: 600;
  font-family: inherit;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-quick-send-btn:hover,
.t3-quick-send-btn--armed {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
}

.t3-quick-send-btn--armed {
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ae-accent-primary) 26%, transparent);
}

.t3-send-btn {
  width: 28px;
  height: 28px;
  border-radius: 99px;
  border: 1px solid transparent;
  background: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background-color 110ms ease, border-color 110ms ease, color 110ms ease, opacity 0.12s ease, transform 0.1s ease, box-shadow 110ms ease;
}

.t3-send-btn--queue {
  background: var(--ae-amber-fg);
  color: #101218;
}

.t3-send-btn--demoted {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-default);
  color: var(--ae-text-muted);
}

.t3-send-btn--force-queued {
  background: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ae-accent-primary) 26%, transparent);
}

.t3-queue-send-btn--armed {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ae-accent-primary) 24%, transparent);
}

.t3-send-btn:hover:not(:disabled) {
  opacity: 0.92;
}

.t3-send-btn:disabled {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-muted);
  cursor: default;
}

/*
 * A send in flight. The button is disabled while sending so a second Enter cannot double-fire it,
 * but the disabled styling above reads as "unavailable" — this says "working on it" instead.
 */
.t3-send-btn[aria-busy='true'],
.t3-quick-send-btn[aria-busy='true'] {
  cursor: progress;
}

.t3-send-btn[aria-busy='true'] {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-default);
}

.msg-line {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 14px;
  padding: 11px 14px;
  border-radius: 7px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  font-size: 13.5px;
  line-height: 1.55;
}

.msg-line__content {
  min-width: 0;
  flex: 1;
}

.msg-line__who {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-muted);
  margin-bottom: 4px;
}

.msg-line--user {
  border-left: 2px solid var(--ae-accent-primary);
}

.msg-line--agent {
  background: var(--ae-bg-elevated);
}

.msg-line--error {
  border-left: 2px solid var(--ae-rose-fg);
  background: var(--ae-rose-bg);
}

.working-indicator {
  display: inline-flex;
  align-items: center;
  gap: 9px;
  padding: 10px 14px;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.msg-line--sys {
  background: transparent;
  border-color: transparent;
  padding: 4px 8px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.msg-line--queued {
  border-style: dashed;
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.activity-group {
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  overflow: hidden;
}

.activity-group--with-text {
  margin-bottom: 10px;
}

.activity-thought {
  font-size: 13px;
  line-height: 1.55;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
  padding: 6px 8px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.02);
  border-left: 2px solid var(--ae-border-strong);
}

.topbar-voice {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.topbar-voice-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 240px;
  padding: 3px 9px;
  border-radius: 99px;
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 11px;
  font-weight: 600;
}

.topbar-voice-pill--proc {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.topbar-voice-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.topbar-mic-btn {
  height: 28px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.topbar-mic-btn:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.topbar-mic-btn--rec {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
}

.topbar-mic-btn--proc {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
}

.activity-toggle {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 12px;
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  cursor: pointer;
  text-align: left;
}

.activity-toggle:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.activity-toggle--working {
  color: var(--ae-accent-primary);
}

.activity-chevron {
  font-size: 11px;
  color: var(--ae-text-muted);
  transition: transform 0.14s ease;
  display: inline-block;
}

.activity-chevron--open {
  transform: rotate(90deg);
}

.activity-label {
  font-weight: 600;
  white-space: nowrap;
}

.activity-latest {
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.activity-body {
  padding: 8px 12px 10px;
  border-top: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.activity-note {
  font-size: 12px;
  color: var(--ae-text-secondary);
  font-style: italic;
}

.tool-pills {
  display: flex;
  flex-direction: column;
  gap: 5px;
  margin-bottom: 6px;
}

.tool-pill-wrap {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.tool-pill {
  align-self: flex-start;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 4px 9px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 11px;
  cursor: pointer;
  max-width: 100%;
}

.tool-pill:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.tool-pill__dot {
  width: 6px;
  height: 6px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
  flex-shrink: 0;
}

.tool-pill__name {
  font-weight: 600;
  color: var(--ae-text-primary);
}

.tool-pill__sum {
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.msg-line__ts {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.stage-composer {
  padding: 12px 18px 16px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-canvas);
  display: flex;
  align-items: center;
  gap: 8px;
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
}

.composer-mic {
  width: 36px;
  height: 36px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.composer-mic:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

.composer-mic--rec {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
  box-shadow: 0 0 0 3px var(--ae-rose-bg);
}

.composer-mic--proc {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
}

.voice-live-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 7px 16px;
  background: var(--ae-rose-bg);
  border-bottom: 1px solid var(--ae-rose-border);
  font-size: 12px;
  color: var(--ae-rose-fg);
  flex-shrink: 0;
}

.voice-live-bar--processing {
  background: var(--ae-accent-primary-soft);
  border-bottom-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.voice-live-dot {
  width: 8px;
  height: 8px;
  border-radius: 99px;
  background: var(--ae-rose-solid);
  animation: ae-pulse 1s ease-in-out infinite;
  flex-shrink: 0;
}

.voice-live-dot--processing {
  background: var(--ae-accent-primary);
}

.voice-live-state {
  font-weight: 600;
  white-space: nowrap;
}

.voice-live-interim {
  color: var(--ae-text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  min-width: 0;
}

.voice-group {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.voice-hotkey-chip {
  height: 36px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.voice-hotkey-chip:hover,
.voice-hotkey-chip--open {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.voice-hotkey-kbd {
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 10px;
}

.voice-popover {
  position: absolute;
  bottom: calc(100% + 8px);
  left: 0;
  width: 280px;
  padding: 12px;
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 10px;
  z-index: 45;
}

.voice-popover--floating {
  position: fixed;
  bottom: auto;
  z-index: 260;
}

.voice-popover__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12.5px;
  font-weight: 600;
}

.voice-popover__row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.voice-popover__label {
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.hotkey-capture-btn {
  padding: 5px 10px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  cursor: pointer;
}

.hotkey-capture-btn--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.voice-presets {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.voice-preset-chip {
  padding: 3px 7px;
  border-radius: 4px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  cursor: pointer;
}

.voice-preset-chip:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

.voice-preset-chip--active {
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.voice-autosend {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--ae-text-secondary);
  cursor: pointer;
  padding-top: 4px;
  border-top: 1px solid var(--ae-border-subtle);
}

.voice-popover__foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.voice-popover__link {
  border: none;
  background: transparent;
  padding: 2px 4px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 500;
  color: var(--ae-text-muted);
  cursor: pointer;
}

.voice-popover__link:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.voice-popover__link--danger:hover {
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
}

.composer-input {
  flex: 1;
  height: 36px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-default);
  border-radius: 6px;
  padding: 0 12px;
  font-size: 13.5px;
  color: var(--ae-text-primary);
}

.composer-input:focus {
  outline: none;
  border-color: var(--ae-accent-primary);
  box-shadow: 0 0 0 3px var(--ae-accent-primary-soft);
}

.stage-empty {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
}

.empty-card {
  text-align: center;
  max-width: 380px;
}

/* Mobile-only & Interactive Session Header Trigger */
.stage-mobile-only {
  display: none;
}

.stage-session-trigger {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  max-width: 100%;
  padding: 4px 8px 4px 6px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-primary);
  cursor: pointer;
  user-select: none;
  -webkit-user-select: none;
  touch-action: manipulation;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard),
    border-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.stage-session-trigger:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
}

.stage-trigger-chev {
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.stage-mode-swap-btn {
  display: none;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
  white-space: nowrap;
}

.stage-mode-swap-btn--tmux {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.stage-mode-swap-dot {
  width: 6px;
  height: 6px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
}

.stage-bg-btn,
.stage-notes-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  white-space: nowrap;
  flex-shrink: 0;
}

.stage-bg-btn--open,
.stage-notes-btn--open {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.stage-bg-btn--active {
  border-color: var(--ae-accent-border);
  color: var(--ae-text-primary);
}

.stage-bg-count {
  padding: 0 5px;
  border-radius: 99px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 10px;
  font-weight: 700;
}

/* Active /goal Status Strip */
.goal-strip {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 14px;
  background: color-mix(in srgb, var(--ae-accent-primary-soft) 55%, var(--ae-bg-sunken));
  border-bottom: 1px solid var(--ae-accent-border);
  flex-shrink: 0;
  flex-wrap: wrap;
}

.goal-strip--paused {
  background: color-mix(in srgb, var(--ae-amber-bg) 45%, var(--ae-bg-sunken));
  border-bottom-color: var(--ae-amber-border);
}

.goal-strip--degraded {
  background: color-mix(in srgb, var(--ae-rose-bg) 48%, var(--ae-bg-sunken));
  border-bottom-color: var(--ae-rose-border);
}

.goal-strip__left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1;
}

.goal-strip__badge {
  font-size: 10px;
  font-weight: 700;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  border: 1px solid var(--ae-accent-border);
  flex-shrink: 0;
}

.goal-strip--paused .goal-strip__badge {
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  border-color: var(--ae-amber-border);
}

.goal-strip--degraded .goal-strip__badge {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
  border-color: var(--ae-rose-border);
}

.goal-strip__obj {
  font-size: 12.5px;
  font-weight: 500;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.goal-strip__iter {
  font-size: 11px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.goal-strip__actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.goal-stop-btn:hover {
  color: var(--ae-rose-fg);
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
}

/* Collapsible Background Shells & Subagents Panel */
.bg-panel {
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  padding: 9px 14px 11px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 230px;
  overflow-y: auto;
  flex-shrink: 0;
}

.bg-panel__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.bg-panel__title {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.bg-panel__head-actions {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}

.bg-panel__refresh-btn {
  min-width: 72px;
  justify-content: center;
}

.bg-panel__empty {
  font-size: 12px;
  color: var(--ae-text-muted);
  padding: 4px 0;
}

.bg-panel__grid {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.bg-panel__section {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.bg-panel__subhead {
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.05em;
  color: var(--ae-text-muted);
}

/* "None still running", shown when every subagent this turn has finished. */
.bg-panel__none {
  font-size: 11px;
  color: var(--ae-text-muted);
  padding: 2px 1px;
}

/*
 * Finished subagents. Folded away rather than deleted: they are not work the session is waiting
 * on, so they must not be counted, but which agents ran is worth being able to look at.
 */
.bg-panel__done {
  margin-top: 2px;
  border-top: 1px solid var(--ae-border-subtle);
  padding-top: 6px;
}

.bg-panel__done-toggle {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 1px;
  background: none;
  border: none;
  cursor: pointer;
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.05em;
  color: var(--ae-text-muted);
}

.bg-panel__done-toggle:hover {
  color: var(--ae-text-default);
}

.bg-panel__done-chevron {
  transition: transform 0.15s ease;
}

.bg-panel__done-chevron--open {
  transform: rotate(90deg);
}

@media (prefers-reduced-motion: reduce) {
  .bg-panel__done-chevron {
    transition: none;
  }
}

.bg-panel__done-list {
  display: flex;
  flex-direction: column;
  gap: 5px;
  margin-top: 5px;
}

/* Quieter than a live row, so the eye goes to what is still running. */
.bg-item--done {
  opacity: 0.68;
}

.bg-item {
  padding: 7px 9px;
  border-radius: 7px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.bg-item__row {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.bg-item__cmd,
.bg-item__name {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  flex: 1;
  min-width: 0;
}

.bg-item__tag {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  flex-shrink: 0;
}

.bg-item__meta {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.bg-item__btns {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.bg-item__summary {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  line-height: 1.4;
}

.bg-item__preview {
  margin: 0;
  padding: 5px 8px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 10.5px;
  color: var(--ae-text-muted);
  max-height: 60px;
  overflow: auto;
  white-space: pre-wrap;
}

.bg-input-row {
  display: flex;
  align-items: center;
  gap: 6px;
}

.bg-input-field {
  flex: 1;
  height: 26px;
  font-size: 11.5px;
}

.t3-queued-edit-form {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 220px;
}

.t3-queued-edit-input {
  font-size: 13px;
  padding: 6px 8px;
}

.t3-queued-edit-actions {
  display: flex;
  justify-content: flex-end;
  gap: 6px;
}



/* Subtle Assistant Skeleton while waiting on the final reply after working -> idle */
.t3-finalizing-skeleton {
  width: 100%;
  max-width: 560px;
  padding: 6px 0 4px 13px;
}

/* Floating Bottom Jump-to-Bottom Pill */
.t3-jump-wrap {
  position: relative;
  height: 0;
  display: flex;
  justify-content: center;
  pointer-events: none;
  z-index: 12;
}

.t3-jump-pill {
  position: absolute;
  bottom: 10px;
  pointer-events: auto;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 12px;
  border-radius: 999px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 550;
  box-shadow: var(--ae-shadow-popover);
  cursor: pointer;
  transition: transform 110ms ease, background-color 110ms ease, border-color 110ms ease;
}

.t3-jump-pill:hover {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
  transform: translateY(-1px);
}

/* Unified Subway-Tunnel Offline Banner & Station Offline Banner */
.t3-offline-banner,
.t3-station-offline-banner {
  max-width: 780px;
  width: 100%;
  margin: 0 auto;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 7px 12px;
  border-radius: 10px;
  border: 1px solid var(--ae-amber-border);
  background: color-mix(in srgb, var(--ae-amber-bg) 55%, var(--ae-bg-surface));
  font-size: 12px;
  color: var(--ae-text-primary);
}

.t3-offline-banner__left,
.t3-station-offline-banner__left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1;
}

.t3-offline-banner__text {
  font-weight: 500;
}

.t3-offline-banner__queue {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  flex-shrink: 0;
}

.t3-offline-reconnect-btn {
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.t3-offline-reconnect-btn--busy {
  opacity: 0.85;
}

.t3-reconnect-feedback {
  font-size: 11px;
  font-weight: 600;
  white-space: nowrap;
}

.t3-reconnect-feedback--ok {
  color: var(--ae-emerald-fg);
}

.t3-reconnect-feedback--fail {
  color: var(--ae-amber-fg);
}

.t3-station-offline-banner__actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

/* Inline Interactive Approval / ask_user Q&A Card */
.t3-interactive-card {
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
  padding: 12px 15px;
  border-radius: 12px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-amber-border);
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.24);
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.t3-interactive-card__head {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex-wrap: wrap;
}

.t3-interactive-badge {
  font-size: 10.5px;
  font-weight: 700;
  padding: 2px 7px;
  border-radius: 5px;
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  border: 1px solid var(--ae-amber-border);
  flex-shrink: 0;
}

.t3-interactive-cat {
  font-size: 10.5px;
  font-weight: 700;
  padding: 2px 7px;
  border-radius: 5px;
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
  border: 1px solid var(--ae-cyan-border);
  flex-shrink: 0;
}

.t3-interactive-tool {
  font-size: 12px;
  font-weight: 600;
  padding: 2px 8px;
  border-radius: 5px;
  background: var(--ae-bg-canvas);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-primary);
  overflow-wrap: anywhere;
}

.t3-interactive-headline {
  font-size: 14px;
  font-weight: 600;
  line-height: 1.45;
  color: var(--ae-text-primary);
}

.t3-interactive-details {
  margin: 0;
  padding: 8px 11px;
  border-radius: 7px;
  background: var(--ae-bg-canvas);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 120px;
  overflow-y: auto;
}

.t3-interactive-title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.t3-interactive-body {
  font-size: 12.5px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
  max-height: 120px;
  overflow-y: auto;
}

.t3-interactive-context {
  font-size: 11.5px;
  line-height: 1.4;
  color: var(--ae-text-muted);
  white-space: pre-wrap;
  max-height: 96px;
  overflow-y: auto;
}

.t3-qa-options {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.t3-qa-opt-btn {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 5px 10px 5px 7px;
  border-radius: 7px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 12px;
  font-weight: 550;
  text-align: left;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-qa-opt-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 19px;
  height: 19px;
  padding: 0 5px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.14);
  border: 1px solid currentColor;
  font-size: 11px;
  font-weight: 700;
  line-height: 1;
  flex-shrink: 0;
}

.t3-qa-opt-label {
  line-height: 1.35;
}

.t3-qa-opt-btn:hover:not(:disabled) {
  background: var(--ae-accent-primary);
  color: #ffffff;
}

.t3-qa-opt-btn--recommended {
  border-color: var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
}

.t3-qa-opt-btn--recommended:hover:not(:disabled) {
  background: var(--ae-emerald-fg);
  color: #ffffff;
}

.t3-qa-multi-tag {
  margin-left: auto;
  font-size: 10px;
  font-weight: 600;
  padding: 2px 6px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.t3-qa-opt-check {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 15px;
  height: 15px;
  border-radius: 4px;
  border: 1.5px solid currentColor;
  background: transparent;
  flex-shrink: 0;
  transition: background-color 110ms ease, border-color 110ms ease, color 110ms ease;
}

.t3-qa-opt-check--on {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
}

.t3-qa-opt-btn--selected {
  border-color: var(--ae-accent-primary);
  background: color-mix(in srgb, var(--ae-accent-primary) 22%, var(--ae-bg-elevated));
  color: var(--ae-text-primary);
  box-shadow: 0 0 0 1px color-mix(in srgb, var(--ae-accent-primary) 40%, transparent);
}

.t3-qa-opt-btn--selected:hover:not(:disabled) {
  background: color-mix(in srgb, var(--ae-accent-primary) 30%, var(--ae-bg-elevated));
  color: var(--ae-text-primary);
}

.t3-answered-pill {
  max-width: 780px;
  width: 100%;
  margin: 0 auto;
  padding: 7px 12px;
  border-radius: 9px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-emerald-border);
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.t3-answered-pill__label {
  font-weight: 600;
  color: var(--ae-emerald-fg);
  flex-shrink: 0;
}

.t3-answered-pill__text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-primary);
}

.t3-qa-form {
  display: flex;
  align-items: center;
  gap: 6px;
}

.t3-qa-input {
  flex: 1;
  min-width: 0;
  height: 30px;
  font-size: 12.5px;
}

.t3-interactive-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.t3-always-allow-btn {
  border-color: var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
}

.t3-always-allow-btn:hover:not(:disabled) {
  filter: brightness(1.08);
}

.t3-deny-btn:hover:not(:disabled) {
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

/* Composer /goal Hint Strip */
/* Recall mode has to be obvious: Enter means "save this queued message", not "send". */
.t3-recall-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  padding: 7px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: color-mix(in srgb, var(--ae-amber-bg) 55%, transparent);
  border-radius: 14px 14px 0 0;
  font-size: 11.5px;
  color: var(--ae-amber-fg);
}

.t3-recall-bar__dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.t3-recall-bar__label {
  font-weight: 600;
}

.t3-recall-bar__state {
  color: var(--ae-text-secondary);
}

.t3-recall-bar__actions {
  display: flex;
  gap: 6px;
  margin-left: auto;
}

.t3-queue-pill {
  flex-shrink: 0;
  padding: 1px 6px;
  font-size: 10px;
}

/* A queued message is often long; give it room to be read, not a four-line slot. */
.t3-composer-textarea--editing {
  max-height: 50vh;
}

.t3-goal-hint-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px 0;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.t3-goal-hint-pill {
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
  font-size: 10.5px;
  font-weight: 700;
}

.t3-goal-hint-desc {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* Custom Session Context Menu */
.ctx-backdrop {
  position: fixed;
  inset: 0;
  z-index: 90;
}

.ctx-menu {
  position: fixed;
  width: 220px;
  padding: 6px;
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ctx-menu__header {
  padding: 5px 8px 7px;
  border-bottom: 1px solid var(--ae-border-subtle);
  margin-bottom: 3px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ctx-menu__title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ctx-menu__sub {
  font-size: 10px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ctx-item {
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

.ctx-item__tag {
  font-size: 10px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.ctx-item:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ctx-item--danger {
  color: var(--ae-rose-fg);
}

.ctx-item--danger:hover:not(:disabled) {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.ctx-sep {
  height: 1px;
  background: var(--ae-border-subtle);
  margin: 4px 2px;
}

/* Resource Detail Drawer */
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
  width: min(420px, 100vw);
  height: 100%;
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
  padding: 18px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.target-box {
  padding: 10px 12px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12px;
  word-break: break-all;
}

.git-rail-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 9px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.git-rail-branch-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.git-branch-chip {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
  padding: 1px 6px;
  border-radius: 4px;
  max-width: 120px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.git-delta-chip {
  font-size: 10.5px;
  color: var(--ae-accent-primary);
}

.git-dirty-chip {
  font-size: 10.5px;
  color: var(--ae-amber-fg);
}

.git-rail-commit {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.git-rail-actions {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 4px;
}

.git-hook-btn {
  width: 100%;
  text-align: left;
  padding: 7px 9px;
  font-size: 12px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-default);
  background: transparent;
  color: var(--ae-text-secondary);
  cursor: pointer;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.git-hook-btn:hover {
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.project-modal-wide {
  max-width: 560px;
  width: min(560px, 94vw);
}

.git-err-box {
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

@media (max-width: 820px), (hover: none), (pointer: coarse) {
  .ws-vm-folder__actions {
    display: inline-flex;
  }

  .ws-vm-folder__row:hover .ws-vm-folder__count {
    display: inline;
  }

  .ws-vm-folder__act-btn {
    width: 30px;
    height: 30px;
  }
}

@media (max-width: 820px) {
  .mobile-rail-scrim {
    display: block;
    position: absolute;
    inset: 0;
    z-index: 28;
    background: var(--ae-bg-overlay);
    backdrop-filter: blur(2px);
    -webkit-backdrop-filter: blur(2px);
  }

  .session-rail {
    position: absolute;
    z-index: 30;
    top: 0;
    bottom: 0;
    left: 0;
    width: min(300px, 84vw) !important;
    max-width: 84vw;
    box-shadow: var(--ae-shadow-popover);
  }

  .session-rail__resizer,
  .stage-split-resizer {
    display: none;
  }

  .stage-side-dock {
    position: absolute;
    inset: 0;
    width: 100% !important;
    max-width: 100%;
    min-width: 0;
    z-index: 35;
  }

  .side-dock-icon-btn {
    width: 32px;
    height: 32px;
  }

  .rail-mini-btn {
    width: 30px;
    height: 30px;
  }

  .session-row {
    padding: 9px 10px;
    min-height: 48px;
  }

  .stage-mobile-only {
    display: inline-flex;
  }

  .stage-mode-swap-btn {
    display: inline-flex;
    height: 32px;
    padding: 0 8px;
  }

  .stage-bar {
    height: 48px;
    padding: 0 10px;
    gap: 6px;
    overflow: visible;
  }

  .stage-more-menu {
    min-width: min(240px, calc(100vw - 20px));
    padding: 8px;
  }

  .stage-more-item {
    height: 38px;
    font-size: 13px;
    padding: 0 10px;
  }

  .stage-more-select {
    height: 34px;
    font-size: 13px;
  }

  .stage-stream {
    padding: 14px 12px;
  }

  .t3-composer-shell {
    padding: 4px 10px 10px;
  }

  .t3-interactive-card {
    padding: 10px 12px;
    gap: 7px;
    max-height: 46dvh;
    overflow-y: auto;
    overscroll-behavior-y: contain;
  }

  .t3-interactive-actions {
    gap: 6px;
  }

  .t3-interactive-actions .ae-btn {
    flex: 1 1 auto;
    justify-content: center;
  }

  .t3-qa-opt-btn {
    min-height: 38px;
    padding: 7px 10px;
  }

  .t3-qa-input {
    min-height: 38px;
    font-size: 16px;
  }

  .stage-bar__left {
    flex: 1 1 0;
    min-width: 112px;
    gap: 6px;
    overflow: hidden;
  }

  .stage-session-trigger {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 100%;
    min-height: 36px;
    padding: 4px 8px 4px 6px;
  }

  .stage-bar__right {
    flex: 0 0 auto;
    gap: 5px;
  }

  .stage-desktop-only,
  .stage-rt,
  .stage-status,
  .stage-info-btn,
  .ws-term-stage__hint {
    display: none !important;
  }

  /* Compact subagent/background pill on mobile so it never crowds out the session name */
  .stage-bg-pill {
    height: 32px;
    min-width: 34px;
    padding: 0 8px;
    gap: 5px;
    justify-content: center;
    flex-shrink: 0;
  }

  .stage-bg-pill__full {
    display: none;
  }

  .stage-bg-pill__compact {
    display: inline;
  }

  .stage-acp-pill {
    height: 32px;
    padding: 0 8px;
  }

  .stage-sync-pill {
    padding: 2px 6px;
    font-size: 10px;
  }

  .stage-notified-pill {
    max-width: 96px;
    padding: 2px 6px;
    flex-shrink: 1;
  }

  .stage-notes-btn {
    padding: 0 8px;
  }

  .bg-panel {
    max-height: 44vh;
    padding: 8px 10px 10px;
  }

  .topbar-mic-btn .mono {
    display: none;
  }

  .stage-compact-btn {
    white-space: nowrap;
    flex-shrink: 0;
    padding-left: 10px;
    padding-right: 10px;
  }

  .stage-session-btn {
    width: 34px;
    height: 34px;
    min-width: 34px;
    min-height: 34px !important;
    padding: 0 !important;
    justify-content: center;
    flex-shrink: 0;
  }

  .stage-session-btn__label {
    display: none;
  }

  .stage-icon-btn {
    width: 34px;
    height: 34px;
    flex-shrink: 0;
  }

  .stage-account-select {
    display: none;
  }

  .composer-input,
  .t3-composer-textarea {
    font-size: 16px;
  }

  .t3-working-row {
    flex-wrap: wrap;
    row-gap: 4px;
    padding: 2px 6px;
  }

  .t3-bg-badge {
    max-width: 100%;
  }

  .t3-interrupt-link__full {
    display: none;
  }

  .t3-interrupt-link__short {
    display: inline;
  }

  .t3-queue-send-hint {
    display: none;
  }

  .t3-queue-send-btn {
    height: 30px;
    padding: 0 10px;
  }

  .t3-queue-icon-btn {
    width: 30px;
    height: 30px;
  }

  .t3-composer-bar {
    gap: 5px;
    padding: 5px 8px 8px;
  }

  .t3-composer-bar__left {
    gap: 4px;
  }

  .t3-composer-bar__right {
    gap: 5px;
  }

  .t3-dock-btn {
    width: 34px;
    height: 34px;
  }

  .t3-send-btn {
    width: 34px;
    height: 34px;
  }

  .t3-hotkey-pill {
    display: none !important;
  }

  .t3-model-pill {
    height: 30px;
    max-width: 148px;
  }

  .t3-model-pill__rt,
  .t3-model-pill__sep {
    display: none;
  }

  .t3-dock-meta {
    display: none;
  }

  .t3-stop-btn {
    height: 34px;
    padding: 0 10px;
    font-size: 12px;
    white-space: nowrap;
  }

  .t3-quick-send-btn {
    height: 34px;
    padding: 0 10px;
    font-size: 12px;
    white-space: nowrap;
  }

  .t3-quick-send-label {
    display: none;
  }

  .t3-quick-send-short {
    display: inline;
  }

  .spawn-model-row {
    grid-template-columns: 50px minmax(0, 1.25fr) minmax(0, 1fr);
    gap: 5px;
  }

  .spawn-model-select,
  .spawn-effort-select {
    height: 40px;
    font-size: 16px;
  }
}

@media (max-width: 560px) {
  .stage-sync-pill > span {
    display: none;
  }

  .stage-notified-pill {
    padding: 3px 6px;
  }

  .stage-notified-pill__text,
  .stage-notified-pill__close {
    display: none;
  }

  .t3-queue-tray__hint {
    display: none;
  }

  .t3-queue-item {
    flex-wrap: wrap;
    row-gap: 6px;
  }

  .t3-queue-actions {
    margin-left: auto;
  }
}
</style>

<style>
.t3-lightbox {
  position: fixed;
  inset: 0;
  z-index: 1500;
  background: rgba(6, 8, 12, 0.84);
  backdrop-filter: blur(4px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 32px;
}

.t3-lightbox__img {
  max-width: min(92vw, 1280px);
  max-height: 88vh;
  border-radius: 10px;
  box-shadow: 0 18px 50px rgba(0, 0, 0, 0.55);
  border: 1px solid var(--ae-border-default);
  object-fit: contain;
}

.t3-lightbox__close {
  position: fixed;
  top: 18px;
  right: 22px;
  width: 34px;
  height: 34px;
  border-radius: 99px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 20px;
  line-height: 1;
  cursor: pointer;
}

.t3-lightbox__close:hover {
  background: var(--ae-bg-hover);
}

/* ---- New Session Modal ---- */
.spawn-modal-quick {
  max-width: 440px;
  width: min(440px, 94vw);
  max-height: 90vh;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.spawn-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.spawn-head__title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.spawn-head__close {
  width: 26px;
  height: 26px;
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border-radius: var(--ae-radius-sm);
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
  transition: background-color 120ms ease, color 120ms ease;
}

.spawn-head__close:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

/* Each numbered step: a quiet label with its control stacked beneath it. */
.spawn-step {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.spawn-step__label {
  font-size: 10.5px;
  font-weight: 650;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.spawn-step__control {
  width: 100%;
  height: 32px;
  font-size: 12.5px;
}

.spawn-step__static {
  display: flex;
  align-items: baseline;
  gap: 7px;
  font-size: 12.5px;
  color: var(--ae-text-primary);
}

.spawn-step__static .mono {
  font-size: 11px;
}

.spawn-step__row {
  display: flex;
  align-items: center;
  gap: 6px;
}

.spawn-step__refresh {
  padding: 3px 7px;
  min-width: 28px;
  flex-shrink: 0;
}

.spawn-step__warn {
  font-size: 10.5px;
  line-height: 1.35;
  color: var(--ae-amber-fg);
}

.spawn-seed-warn {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  margin-top: 4px;
  font-size: 11px;
  color: var(--ae-amber-fg);
}

.spawn-adv-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.spawn-adv-row__text {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.spawn-adv-row__hint {
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

/* ---- Security profiles (Isolated / Guarded / Spicy) ---- */
.sec-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 7px;
}

.sec-card {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 8px 9px;
  border-radius: 9px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition: border-color 120ms ease, background-color 120ms ease;
}

.sec-card:hover {
  border-color: var(--ae-border-strong, var(--ae-border-default));
  background: var(--ae-bg-hover);
}

.sec-card__idx {
  font-size: 10px;
  color: var(--ae-text-muted);
}

.sec-card__title {
  font-size: 13px;
  font-weight: 650;
  line-height: 1.2;
}

.sec-card__tag {
  font-size: 8.5px;
  font-weight: 600;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sec-card--active {
  background: var(--ae-bg-elevated);
}

.sec-card--active.sec-card--cyan {
  border-color: color-mix(in srgb, var(--ae-cyan, #22d3ee) 55%, transparent);
  box-shadow: inset 2px 0 0 var(--ae-cyan, #22d3ee);
}

.sec-card--active.sec-card--violet {
  border-color: color-mix(in srgb, var(--ae-accent-primary) 60%, transparent);
  box-shadow: inset 2px 0 0 var(--ae-accent-primary);
}

.sec-card--active.sec-card--amber {
  border-color: var(--ae-amber-border);
  box-shadow: inset 2px 0 0 var(--ae-amber-fg);
}

.sec-card--active .sec-card__idx,
.sec-card--active .sec-card__tag {
  color: var(--ae-text-secondary);
}

.sec-blurb {
  margin: 0;
  font-size: 11px;
  line-height: 1.45;
  color: var(--ae-text-muted);
}

.sec-caveat {
  margin: 0;
  font-size: 11px;
  line-height: 1.45;
  color: var(--ae-amber-fg);
}

.hk-modal {
  max-width: 440px;
  width: min(440px, 94vw);
  max-height: 86vh;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.hk-list {
  margin: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.hk-section {
  font-size: 10.5px;
  font-weight: 650;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
  margin-top: 10px;
  margin-bottom: 4px;
}

.hk-section:first-child {
  margin-top: 0;
}

.hk-row {
  display: grid;
  grid-template-columns: 148px 1fr;
  align-items: baseline;
  gap: 12px;
  padding: 3px 0;
}

.hk-keys {
  margin: 0;
  font-size: 11.5px;
  color: var(--ae-text-primary);
  white-space: nowrap;
}

.hk-label {
  margin: 0;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.hk-foot {
  margin: 0;
  font-size: 11px;
  color: var(--ae-text-muted);
  border-top: 1px solid var(--ae-border-subtle);
  padding-top: 10px;
}

.sec-modal {
  max-width: 440px;
  width: min(440px, 94vw);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.sec-list {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.sec-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 10px 11px;
  border-radius: 9px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition: border-color 120ms ease, background-color 120ms ease;
}

.sec-row:hover {
  background: var(--ae-bg-hover);
}

.sec-row__idx {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  padding-top: 2px;
  flex-shrink: 0;
}

.sec-row__body {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.sec-row__head {
  display: flex;
  align-items: baseline;
  gap: 8px;
  flex-wrap: wrap;
}

.sec-row__title {
  font-size: 13.5px;
  font-weight: 650;
}

.sec-row__tag {
  font-size: 9px;
  font-weight: 600;
  letter-spacing: 0.07em;
  color: var(--ae-text-muted);
}

.sec-row__blurb {
  font-size: 11.5px;
  line-height: 1.45;
  color: var(--ae-text-muted);
}

.sec-row--active {
  background: var(--ae-bg-elevated);
}

.sec-row--active.sec-row--cyan {
  border-color: color-mix(in srgb, var(--ae-cyan, #22d3ee) 55%, transparent);
  box-shadow: inset 2px 0 0 var(--ae-cyan, #22d3ee);
}

.sec-row--active.sec-row--violet {
  border-color: color-mix(in srgb, var(--ae-accent-primary) 60%, transparent);
  box-shadow: inset 2px 0 0 var(--ae-accent-primary);
}

.sec-row--active.sec-row--amber {
  border-color: var(--ae-amber-border);
  box-shadow: inset 2px 0 0 var(--ae-amber-fg);
}

.sec-modal__actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}

.stage-acp-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 10px;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.05em;
}

.stage-acp-pill__dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--ae-emerald-fg);
}

.ae-bool-switch {
  position: relative;
  width: 38px;
  height: 22px;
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

.ae-bool-switch--on {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
}

.ae-bool-switch__thumb {
  width: 16px;
  height: 16px;
  border-radius: 999px;
  background: var(--ae-text-primary);
  transform: translateX(0);
  transition: transform 150ms ease, background-color 150ms ease;
}

.ae-bool-switch--on .ae-bool-switch__thumb {
  transform: translateX(16px);
  background: var(--ae-text-inverse);
}

.spawn-offline-warn {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-amber-border);
  background: var(--ae-amber-bg);
  font-size: 11.5px;
}

.spawn-agent-card--selected {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  box-shadow: 0 0 0 1px var(--ae-accent-border);
}

.spawn-start-btn {
  width: 100%;
  justify-content: center;
  height: 36px;
  font-size: 13px;
  font-weight: 600;
}

.rename-modal {
  max-width: 380px;
  width: min(380px, 92vw);
}

/* Quick 1-Tap Spec Notepad Drawer */
.notepad-drawer {
  width: min(520px, 100vw);
}

.notepad-drawer__head {
  align-items: center;
  padding: 12px 16px;
}

.notepad-drawer__title-group {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
  flex: 1;
}

.notepad-drawer__eyebrow {
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.notepad-drawer__file-bar {
  display: flex;
  align-items: center;
  gap: 6px;
}

.notepad-file-select {
  height: 28px;
  font-size: 12px;
  max-width: 240px;
  width: 100%;
}

.notepad-drawer__head-actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.notepad-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 16px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.notepad-toolbar__right {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.notepad-dirty-pill {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.notepad-error {
  padding: 8px 16px;
  background: var(--ae-rose-bg);
  border-bottom: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

.notepad-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.notepad-loading {
  padding: 20px 16px;
  font-size: 12.5px;
}

.notepad-editor {
  flex: 1;
  width: 100%;
  min-height: 0;
  padding: 14px 16px;
  border: none;
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
  font-size: 13px;
  line-height: 1.55;
  resize: none;
  outline: none;
}

.notepad-preview {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 14px 16px;
  background: var(--ae-bg-canvas);
}

.spawn-vm-picker {
  position: relative;
  max-width: 256px;
  width: 100%;
}

.spawn-vm-picker__trigger {
  width: 100%;
  height: 30px;
  padding: 0 9px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 500;
  display: flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
  text-align: left;
  transition: border-color var(--ae-duration-instant) var(--ae-ease-standard), background var(--ae-duration-instant) var(--ae-ease-standard);
}

.spawn-vm-picker__trigger:hover,
.spawn-vm-picker__trigger--open {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-elevated);
}

.spawn-vm-picker__label {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.spawn-vm-picker__count {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 99px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  flex-shrink: 0;
}

.spawn-vm-picker__chev {
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.spawn-vm-picker__menu {
  position: absolute;
  top: calc(100% + 5px);
  right: 0;
  width: 280px;
  max-height: 240px;
  overflow-y: auto;
  padding: 5px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 2px;
  z-index: 60;
}

.spawn-vm-picker__group-lbl {
  font-size: 10px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
  padding: 6px 8px 3px;
}

.spawn-vm-picker__opt {
  width: 100%;
  padding: 6px 8px;
  border: 1px solid transparent;
  border-radius: var(--ae-radius-sm);
  background: transparent;
  color: var(--ae-text-secondary);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  cursor: pointer;
  text-align: left;
  transition: background var(--ae-duration-instant) var(--ae-ease-standard);
}

.spawn-vm-picker__opt:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.spawn-vm-picker__opt--active {
  background: var(--ae-accent-bg);
  border-color: var(--ae-accent-border);
  color: var(--ae-text-primary);
}

.spawn-vm-picker__opt-main {
  display: flex;
  flex-direction: column;
  min-width: 0;
  flex: 1 1 auto;
}

.spawn-vm-picker__opt-name {
  font-size: 12px;
  font-weight: 500;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.spawn-vm-picker__opt-sub {
  font-size: 10px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.spawn-vm-picker__opt-badge {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  flex-shrink: 0;
}

.spawn-env-seg {
  display: inline-flex;
  padding: 2px;
  border-radius: 8px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  gap: 2px;
}

.spawn-env-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 550;
  padding: 4px 10px;
  border-radius: 6px;
  cursor: pointer;
  transition: background-color 120ms ease, color 120ms ease;
}

.spawn-env-btn:hover {
  color: var(--ae-text-primary);
}

.spawn-env-btn--active {
  background: var(--ae-accent-primary);
  color: #ffffff;
}

.spawn-win-chip {
  font-size: 9.5px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-hover);
  color: var(--ae-text-muted);
  border: 1px solid var(--ae-border-subtle);
}

.spawn-win-chip--ready {
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, transparent);
  color: var(--ae-accent-primary);
  border-color: color-mix(in srgb, var(--ae-accent-primary) 35%, transparent);
}

.env-badge {
  font-size: 9px;
  font-weight: 700;
  padding: 1px 4px;
  border-radius: 4px;
  letter-spacing: 0.03em;
  flex-shrink: 0;
}

.env-badge--win {
  background: color-mix(in srgb, #38bdf8 18%, transparent);
  color: #38bdf8;
  border: 1px solid color-mix(in srgb, #38bdf8 35%, transparent);
}

.env-badge--wsl {
  background: color-mix(in srgb, #a855f7 18%, transparent);
  color: #c084fc;
  border: 1px solid color-mix(in srgb, #a855f7 35%, transparent);
}

.env-badge--vm {
  background: color-mix(in srgb, #10b981 18%, transparent);
  color: #34d399;
  border: 1px solid color-mix(in srgb, #10b981 35%, transparent);
}

.spawn-agent-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 7px;
}

.spawn-agent-card {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 9px 10px;
  border-radius: 9px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition:
    border-color 120ms ease,
    background-color 120ms ease,
    transform 100ms ease,
    box-shadow 120ms ease;
}

.spawn-agent-card:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  border-color: var(--ae-accent-border);
  box-shadow: 0 3px 12px rgba(0, 0, 0, 0.22);
  transform: translateY(-1px);
}

.spawn-agent-card:active:not(:disabled) {
  transform: translateY(0);
}

.spawn-agent-card:disabled {
  opacity: 0.6;
  cursor: default;
}

.spawn-agent-card--unready {
  opacity: 0.58;
  border-style: dashed;
}

.spawn-agent-card--unready.spawn-agent-card--selected {
  opacity: 0.9;
}

.spawn-agent-meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.spawn-agent-status {
  font-size: 10px;
  color: var(--ae-text-muted);
  line-height: 1.2;
}

.spawn-agent-status--wsl {
  color: var(--ae-cyan-fg);
}

.spawn-auth-notice {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-top: 8px;
  padding: 8px 10px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.spawn-auth-notice__text {
  min-width: 0;
  line-height: 1.4;
}

.spawn-agent-icon {
  width: 28px;
  height: 28px;
  border-radius: 8px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  border: 1px solid var(--ae-border-subtle);
}

.spawn-agent-icon--blue {
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, transparent);
  border-color: color-mix(in srgb, var(--ae-accent-primary) 35%, transparent);
  color: var(--ae-accent-primary);
}

.spawn-agent-icon--amber {
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.spawn-agent-icon--emerald {
  background: var(--ae-emerald-bg);
  border-color: var(--ae-emerald-border);
  color: var(--ae-emerald-fg);
}

.spawn-agent-icon--muted {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-default);
  color: var(--ae-text-secondary);
}

.spawn-agent-title {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.spawn-opts-wrap {
  border-top: 1px solid var(--ae-border-subtle);
  padding-top: 10px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.spawn-opts-toggle {
  display: flex;
  align-items: center;
  gap: 7px;
  width: 100%;
  padding: 5px 7px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 550;
  font-family: inherit;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.spawn-opts-toggle:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.spawn-opts-summary {
  margin-left: auto;
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 240px;
}

.spawn-opts-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 2px 2px 0;
}

.stage-pipeline-pill {
  padding: 3px 9px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
}

.stage-pipeline-pill:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border);
}

.stage-pipeline-pill--protected {
  background: rgba(16, 185, 129, 0.14);
  border-color: rgba(16, 185, 129, 0.38);
  color: #34d399;
}

.rail-heading-group {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.rail-queue-badge {
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 9.5px;
  font-weight: 700;
  line-height: 1.3;
  letter-spacing: 0.01em;
  flex-shrink: 0;
}

.queue-pill-mini {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 9.5px;
  font-weight: 700;
  line-height: 1.25;
  flex-shrink: 0;
}

.review-pill-mini {
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(245, 158, 11, 0.18);
  color: #fbbf24;
  font-size: 9.5px;
  font-weight: 700;
  flex-shrink: 0;
}

.notified-pill-mini {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 5px;
  border-radius: 99px;
  font-size: 9.5px;
  font-weight: 700;
  line-height: 1.25;
  flex-shrink: 0;
  border: 1px solid var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
  animation: ae-pulse 1.8s ease-in-out infinite;
}

.notified-pill-mini--amber {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.notified-pill-mini--rose {
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.notified-pill-mini--cyan {
  border-color: var(--ae-cyan-border);
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
}

.collab-peer-pill-mini {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 4px;
  border-radius: 99px;
  font-size: 9.5px;
  font-weight: 600;
  line-height: 1.2;
  flex-shrink: 0;
  border: 1px solid var(--ae-cyan-border);
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
}

.collab-peer-pill-mini__dot {
  width: 5px;
  height: 5px;
  border-radius: 99px;
  background: var(--ae-cyan-fg);
}

.collab-peer-pill-mini--typing .collab-peer-pill-mini__dot {
  animation: ae-pulse 1.2s ease-in-out infinite;
}

.session-review-strip {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 7px 14px;
  border-bottom: 1px solid rgba(245, 158, 11, 0.25);
  background: rgba(245, 158, 11, 0.08);
  flex-wrap: wrap;
}

.srs-left,
.srs-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.srs-badge {
  font-size: 10px;
  font-weight: 700;
  padding: 2px 6px;
  border-radius: 4px;
  background: rgba(245, 158, 11, 0.2);
  color: #fbbf24;
}

.srs-title {
  font-size: 12.5px;
  font-weight: 600;
}

.srs-branch {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(59, 130, 246, 0.15);
  color: #60a5fa;
}

.srs-stats {
  display: inline-flex;
  gap: 5px;
  font-size: 11px;
}

.srs-ins {
  color: #34d399;
}

.srs-del {
  color: #fb7185;
}

.t3-collab-strip {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  padding: 4px 10px 0;
  font-size: 11px;
  color: var(--ae-text-muted);
}

.t3-collab-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 7px;
  border-radius: 999px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.t3-collab-pill--live {
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.t3-collab-pill__state {
  opacity: 0.78;
  font-size: 10px;
}

.t3-collab-teammate {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 100%;
  padding: 2px 8px;
  border-radius: 7px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.t3-collab-teammate__who {
  font-weight: 600;
  color: var(--ae-text-primary);
  flex-shrink: 0;
}

.t3-collab-teammate__text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.t3-collab-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-emerald-fg, #34d399);
  flex-shrink: 0;
}

.t3-collab-dot--idle {
  background: var(--ae-accent-primary);
  opacity: 0.8;
}
</style>

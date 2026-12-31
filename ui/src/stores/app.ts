import { defineStore } from 'pinia';
import { computed, ref, watch } from 'vue';
import {
  FEDERATED_PEER_BOOT_GRACE_MS,
  FEDERATED_PEER_WAKE_GRACE_MS,
  filterDismissedQueueItems,
  mergeApprovalUpsert,
  mergeLwwEntitiesWithTombstones,
  isOutboxEntryStranded,
  preserveLivePromptOnAgents,
  preserveLivePromptOnClawtree,
  reconcileApprovalsSnapshot,
  reconcileFederatedPeerAgents,
  shouldAcceptQueueServerSeq,
  shouldApplyTranscriptQueueSnapshot,
} from '@/utils/syncReconcile';
import {
  infraAttachPriority,
  infraMatchesServerUrl,
  pickBestReachableAttachCandidate,
  selectAttachableInfras,
  selectMatchingSavedProfiles,
} from '@/utils/endpointFailover';
import {
  extractLocalCollabEndpoints,
  mergeSyncedDevicesList,
  mergeSyncedManagedInfrasList,
  needsCloudMachinePublish,
} from '@/utils/cloudPeerMerge';
import {
  normalizeQueuedPromptText,
  retainInFlightOptimisticQueueItems,
} from '@/utils/chatQueueDedup';
import { createFollowUpRun } from '@/utils/followUpRun';
import { matchesApprovalProjectScope } from '@/utils/approvalScope';
import { reconcileVmTerminalsSnapshot } from '@/utils/sessionGrouping';
import { reconcileUsageSummary } from '@/utils/usageLimits';
import {
  isActiveUpdateJobState,
  isRemoteUpdateInProgressStatus,
  REMOTE_UPDATE_STATE_TTL_MS,
  type InfraUpdateTrackerEntry,
} from '@/utils/machineUpdateState';
import type {
  AccountProfileResponse,
  ActivateBranchRequest,
  AgentActivityInfo,
  AgentBackgroundActivity,
  AgentGoalState,
  AgentRuntime,
  AgentSessionSpec,
  ApprovalItem,
  BranchesOverviewResponse,
  BrowserPreviewTab,
  ClawtreeSendRequest,
  ClawtreeSendResponse,
  ClawtreeSession,
  CommandAck,
  CommandAction,
  CompleteOnboardingRequest,
  ConnectInfraRequest,
  CreateProjectRequest,
  CreateRemoteRepoRequest,
  CreateTaskRequest,
  CreateVmTerminalRequest,
  DashboardOverview,
  DecideApprovalRequest,
  DefaultSecretVaultResponse,
  Entity,
  ExtensionCatalogItem,
  ExtensionPackage,
  GitFetchRequest,
  GitOperationResponse,
  GitPullRequest,
  GitPushRequest,
  GitRepoSummary,
  GitStatusResponse,
  HealthResponse,
  HostEnvironmentCapabilities,
  HostRuntimeStatus,
  HostSpec,
  InfraAuthMode,
  InfraConnectivityMode,
  InfraEndpointCandidate,
  InfraEndpointKind,
  InfraSnapshot,
  InfraTelemetryIngest,
  InstallExtensionRequest,
  InstallInfraProviderRequest,
  InstallInfraSshRequest,
  JsonValue,
  LinkAccountRequest,
  LinkProjectResourceRequest,
  LocalInfraStatusResponse,
  ManagedInfraMode,
  ManagedInfraSpec,
  McpServerIntegration,
  MigrateStorageRequest,
  MigrateVaultSecretsResponse,
  NotificationRecord,
  OutboxEntry,
  PermissionRule,
  Project,
  ProjectGitSetup,
  ProjectTeardownSummary,
  ProjectVmTarget,
  PromptAgentRequest,
  ProviderIntegration,
  ProviderLoginSession,
  RecordUsageRequest,
  ServerEvent,
  SessionAllocationMode,
  SetProviderCredentialsRequest,
  SpawnAgentRequest,
  UpdateMcpIntegrationRequest,
  UpsertMcpIntegrationRequest,
  StartOAuthLinkRequest,
  StartProviderLoginRequest,
  StorageStatusResponse,
  SubmitCodeReviewRequest,
  SyncConnectionState,
  SystemUpdateStatusResponse,
  TaskItem,
  TestExtensionActionRequest,
  TierCapabilitiesResponse,
  ToolAllowRule,
  ToolDefinition,
  UpdateConfigPatch,
  UpdateExtensionRequest,
  UpdateLocalInfraRequest,
  UpdateProjectInfrasRequest,
  UpdateProjectSecretRequest,
  UpdateTaskRequest,
  UpdateUsageConfigRequest,
  UpsertProviderIntegrationRequest,
  UsageSummaryResponse,
  VmTerminalSession,
  VsCodeStatusResponse,
  ApplyUpdateRequest,
  CreateProjectSecretRequest,
  ExternalSecretClis,
  ProjectSecretSpec,
  SetupNetbirdRequest,
  SetupNetbirdResponse,
  SetupSyncBundle,
  SetupTailscaleRequest,
  SetupTailscaleResponse,
} from '@/types/protocol';
import { formatKind } from '@/types/protocol';
import { AeApiClient, ApiHttpError } from '@/services/api';
import { durableStorage } from '@/services/storage';
import { DurableSyncEngine } from '@/services/syncEngine';
import {
  applyDesktopAppUpdate as tauriApplyDesktopAppUpdate,
  bwsNativeConfigure,
  bwsNativeCreateSecret,
  bwsNativeDeleteSecret,
  bwsNativeDisconnect,
  bwsNativeListProjects,
  bwsNativeListSecrets,
  bwsNativeStatus,
  bwsNativeTestRef,
  checkDesktopAppUpdate as tauriCheckDesktopAppUpdate,
  desktopOAuthLoopback,
  ensureEmbeddedCore,
  ensureLocalDaemon,
  getPlatformInfo,
  isTauriRuntime,
  openEditorUri,
  setDaemonBackend,
  setEmbeddedCoreAuthToken,
  type DesktopAppApplyResult,
  type DesktopAppUpdateStatus,
  type PlatformInfo,
} from '@/services/tauriBridge';
import {
  planLocalCoreInfraRegistrations,
  resolveManagedCoreBinding,
} from '@/utils/localCorePolicy';
import {
  clearPendingOAuthCallbackState,
  clearPendingPkce,
  createBrokerOAuthStartUrl,
  createPendingOAuthCallbackState,
  exchangeBrokerOAuthCode,
  loadPendingPkce,
  type BrokerProvider,
} from '@/services/authBroker';
import { APP_VERSION } from '@/services/version';
import { safeEditorUri } from '@/utils/editorLinks';
import {
  isCloudSessionRefreshExpired,
  isPrimaryAccountSessionExpired,
  isSessionExpiredSyncError,
  isTransientAuthRefreshMiss,
  type AccountProfileSource,
} from '@/utils/sessionExpiry';
import { shouldRefreshDaemonBeforeDesktopUpdate, skewNotice, uiDaemonSkew } from '@/utils/updateAction';
import {
  clientNotesVault,
  getActiveCloudSyncProvider,
  mergeDaemonAndCloudProjects,
  mergeDaemonAndCloudTasks,
  type CloudSyncProvider,
} from '@/services/cloudSync';
import {
  CloudSyncAuthExpiredError,
  clearAllDeviceSessions,
  clearCloudSyncSession,
  createInitialCloudBundle,
  enrollDeviceSession,
  fetchGoogleUserInfo,
  getFreshCloudSession,
  getJwtExpMs,
  getLastCloudRefreshOutcome,
  hydrateAuthSessionsFromDurableStorage,
  loadCachedDriveBundle,
  loadCloudSyncSession,
  loadDeviceSession,
  markCloudRefreshTransientError,
  onCloudSessionRefreshed,
  refreshDeviceSession,
  resetCloudRefreshOutcome,
  revokeDeviceSession,
  saveCachedDriveBundle,
  saveCloudSyncSession,
  type CloudSyncSession,
  type DeviceSessionRecord,
} from '@/services/driveSync';
import {
  collectInfraCandidates,
  DesktopNotSetUpError,
  isLocalhostUrl,
  probeEndpointRole,
  probeIsDaemonEndpoint,
  raceInfraEndpoints,
} from '@/services/endpointRace';
import { clearSavedInfraTokens, loadSavedInfras } from '@/services/pairing';
import { deliverUserNotification } from '@/services/desktopNotifications';
import {
  formatExportLandingNotification,
  revealSavedExportFile,
  type SaveExportResult,
} from '@/services/fileExport';
import { normalizeNotificationLevel } from '@/utils/notificationChime';
import {
  acknowledgeProjectOnlyAlerts,
  acknowledgeSessionAlert,
  extractSessionNotificationAlert,
  getSessionAlert,
  summarizeProjectAlerts,
  upsertSessionNotificationAlert,
  type ProjectNotificationSummary,
  type SessionNotificationAlert,
} from '@/utils/sessionNotifications';
import { rankManagedInfrasForMatching } from '@/utils/sessionGrouping';
import { generateUuidV7 } from '@/services/uuid7';
import {
  getAndroidDeviceInfo,
  isAndroidNativeApp,
  sendMobileNotification,
  triggerHaptic,
} from '@/services/androidBridge';
import { useSettingsStore } from './settings';
import { mergeTranscriptSnapshotForPersistence } from '@/utils/notesReconcile';
import { applyRename, renameNeedsCorrection, revertRename } from '@/utils/optimisticRename';

export type OAuthFlowPhase =
  | 'idle'
  | 'waiting_browser'
  | 'exchanging'
  | 'syncing'
  | 'connecting'
  | 'error';

export interface OAuthFlowState {
  phase: OAuthFlowPhase;
  provider: string;
  title: string;
  detail: string;
  authUrl: string | null;
  error: string | null;
  startedAt: number;
}

function oauthProviderDisplayName(provider: string): string {
  const p = provider.trim().toLowerCase();
  if (p === 'google') return 'Google';
  if (p === 'github') return 'GitHub';
  if (p === 'gitlab') return 'GitLab';
  if (p === 'oidc') return 'SSO';
  return p ? p.charAt(0).toUpperCase() + p.slice(1) : 'Account';
}

export interface ToastItem {
  id: string;
  tone: 'info' | 'success' | 'warning' | 'danger';
  title: string;
  detail?: string;
  actionLabel?: string;
  onAction?: () => void;
}

export interface AddToastOptions {
  force?: boolean;
  actionLabel?: string;
  onAction?: () => void;
  durationMs?: number;
}

export interface QueuedPromptItem {
  id: string;
  agent_id: string;
  prompt: string;
  source: string;
  waiting_for_infra?: string | null;
  /** Someone is editing this prompt; it will not be sent before this time unless they finish. */
  held_until?: string | null;
  created_at: string;
  /** Optional originating outbox command ID for optimistic / tracked queue items. */
  command_id?: string;
}

export interface PendingQuickSpawnIntent {
  runtime: 'claude' | 'agy' | 'codex';
  spicy?: boolean;
}

export const useAppStore = defineStore('app', () => {
  const settings = useSettingsStore();

  const pendingQuickSpawnIntent = ref<PendingQuickSpawnIntent | null>(null);
  const pendingVmTerminalHostId = ref<string | null>(null);

  function requestQuickSpawn(runtime: 'claude' | 'agy' | 'codex', spicy = false) {
    pendingQuickSpawnIntent.value = { runtime, spicy };
  }

  function consumeQuickSpawnIntent(): PendingQuickSpawnIntent | null {
    const intent = pendingQuickSpawnIntent.value;
    pendingQuickSpawnIntent.value = null;
    return intent;
  }

  function requestOpenVmTerminal(hostId: string) {
    const clean = hostId.trim();
    if (clean) {
      pendingVmTerminalHostId.value = clean;
    }
  }

  function consumeOpenVmTerminalHostId(): string | null {
    const hostId = pendingVmTerminalHostId.value;
    pendingVmTerminalHostId.value = null;
    return hostId;
  }

  let inflightOidcRefresh: Promise<string | null> | null = null;
  const verifiedOriginInstanceIds = new Map<string, string>();
  const enrolledDeviceOrigins = new Set<string>();

  async function maybeEnrollDeviceSession(
    serverUrl = settings.serverUrl,
    bearerOverride?: string
  ): Promise<boolean> {
    const base = serverUrl.trim().replace(/\/+$/, '');
    if (!base || isLocalhostUrl(base)) return false;
    let origin = base.toLowerCase();
    try {
      origin = new URL(base).origin.toLowerCase();
    } catch {
      // keep raw
    }
    const siblings = siblingDeviceSessionUrls(base);
    const existing = loadDeviceSession(base, siblings);
    if (existing && existing.refreshExpiresAt - Date.now() > 7 * 24 * 3600 * 1000) {
      enrolledDeviceOrigins.add(origin);
      // Prefer the longer-lived rotating device access token on remote OIDC daemons
      if (
        existing.accessExpiresAt > Date.now() + 60_000 &&
        settings.serverUrl.trim().replace(/\/+$/, '').toLowerCase().startsWith(origin) &&
        settings.authToken !== existing.accessToken
      ) {
        settings.authToken = existing.accessToken;
      }
      return true;
    }
    if (enrolledDeviceOrigins.has(origin)) return false;

    const oidcToken = (bearerOverride ?? cloudSession.value?.idToken ?? settings.authToken ?? '').trim();
    if (!oidcToken || !oidcToken.startsWith('eyJ')) return false;

    const devInfo = getAndroidDeviceInfo();
    const deviceName = devInfo
      ? `${devInfo.manufacturer} ${devInfo.model}`.trim()
      : isAndroidNativeApp()
        ? 'Android Device'
        : 'MetroDeck Client';
    enrolledDeviceOrigins.add(origin);
    const activeHealthInstanceId = verifiedOriginInstanceIds.get(origin);
    const rec = await enrollDeviceSession(
      base,
      oidcToken,
      settings.clientId,
      deviceName,
      siblings,
      activeHealthInstanceId
    ).catch(() => null);
    if (rec && rec.accessToken) {
      if (settings.serverUrl.trim().replace(/\/+$/, '').toLowerCase().startsWith(origin)) {
        settings.authToken = rec.accessToken;
      }
      return true;
    }
    enrolledDeviceOrigins.delete(origin);
    return false;
  }

  async function checkCloudSessionHealth(force = false): Promise<CloudSyncSession | null> {
    if (!cloudSession.value || settings.simulatedOffline) return null;
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return null;
    const updated = await getFreshCloudSession(force).catch(() => null);
    if (updated?.accessToken) {
      cloudSession.value = updated;
      cloudSyncAuthExpired.value = false;
      return updated;
    }
    if (isCloudSessionRefreshExpired(getLastCloudRefreshOutcome())) {
      cloudSyncAuthExpired.value = true;
    }
    return null;
  }

  async function ensureFreshSessionTokens(force = false): Promise<string | null> {
    // 1. Prefer rotating daemon device session (`mdk_ds_` / `mdk_dr_`) when available — works
    //    for 30 days even across Android Doze, local LAN/Tailscale without public broker, etc.
    const siblings = siblingDeviceSessionUrls(settings.serverUrl);
    const devSess = loadDeviceSession(settings.serverUrl, siblings);
    if (devSess) {
      const DEV_TIMED_OUT = Symbol('dev_refresh_timeout');
      const refreshedDev = await withTimeout<DeviceSessionRecord | null | typeof DEV_TIMED_OUT>(
        refreshDeviceSession(settings.serverUrl, settings.clientId, force, siblings),
        12_000,
        DEV_TIMED_OUT
      );
      if (refreshedDev === DEV_TIMED_OUT) {
        markCloudRefreshTransientError();
        return null;
      }
      if (refreshedDev?.accessToken) {
        if (settings.authToken !== refreshedDev.accessToken) {
          settings.authToken = refreshedDev.accessToken;
        }
        // Keep Google Drive OAuth session warm opportunistically — and surface expiry if
        // Google revoked/expired the cloud session even while the 30d device session is still valid.
        if (cloudSession.value) {
          void checkCloudSessionHealth(false).catch(() => null);
        }
        return refreshedDev.accessToken;
      }
    }

    // 2. Fall back to Google OAuth broker refresh (`id_token`)
    if (!cloudSession.value) return null;
    if (!cloudSession.value.refreshToken) {
      const idExp = getJwtExpMs(cloudSession.value.idToken);
      const effectiveExp =
        idExp !== null && cloudSession.value.expiresAt > 0
          ? Math.min(cloudSession.value.expiresAt, idExp)
          : idExp ?? cloudSession.value.expiresAt;
      if (!cloudSession.value.accessToken || effectiveExp <= Date.now()) {
        cloudSyncAuthExpired.value = true;
      }
      return null;
    }
    const TIMED_OUT = Symbol('refresh_timeout');
    const updated = await withTimeout<CloudSyncSession | null | typeof TIMED_OUT>(
      getFreshCloudSession(force).catch(() => null),
      14_000,
      TIMED_OUT
    );
    if (updated === TIMED_OUT) {
      markCloudRefreshTransientError();
      return null;
    }
    if (updated?.idToken) {
      syncOidcAuthTokenFromSession(updated, cloudSession.value?.idToken);
      cloudSession.value = updated;
      cloudSyncAuthExpired.value = false;
      void maybeEnrollDeviceSession(settings.serverUrl, updated.idToken).catch(() => null);
      return updated.idToken;
    }
    if (!updated && isCloudSessionRefreshExpired(getLastCloudRefreshOutcome())) {
      cloudSyncAuthExpired.value = true;
    }
    return null;
  }

  async function refreshOidcAuthToken(): Promise<string | null> {
    if (isAndroidNativeApp() && isTauriRuntime() && isLocalhostUrl(settings.serverUrl)) {
      const st = await withTimeout(ensureEmbeddedCore().catch(() => null), 4_000, null);
      if (st?.running && st.url) {
        recordEmbeddedCoreStatus(st);
      }
    }
    const hasDeviceSess = Boolean(loadDeviceSessionWithSiblings(settings.serverUrl));
    if (!hasDeviceSess && !cloudSession.value?.refreshToken) return null;
    if (!inflightOidcRefresh) {
      inflightOidcRefresh = ensureFreshSessionTokens(true).finally(() => {
        inflightOidcRefresh = null;
      });
    }
    return inflightOidcRefresh;
  }

  const api = new AeApiClient(() => ({
    baseUrl: settings.serverUrl,
    authToken: settings.authToken,
    loopbackToken: loopbackTokenForUrl(settings.serverUrl),
    onUnauthorized: refreshOidcAuthToken,
    onAuthExpired: (path, payload) => {
      // Storage sync 401 (`session_expired: true`) means Google Drive OAuth expired on the daemon,
      // not the daemon bearer token — refresh accountProfile so `primaryAccountSessionExpired`
      // immediately boots the user to Sign-In without disturbing the daemon connection.
      if (path.startsWith('/api/v1/storage/') && payload?.session_expired === true) {
        void refreshAccountProfile().catch(() => null);
        void refreshStorageStatus().catch(() => null);
        return;
      }
      const devSess = loadDeviceSessionWithSiblings(settings.serverUrl);
      const hasUnexpiredDeviceSession = Boolean(
        devSess && devSess.refreshExpiresAt > Date.now()
      );
      if (
        !isTransientAuthRefreshMiss({
          authExpired: true,
          hasUnexpiredDeviceSession,
          hasCloudRefreshToken: Boolean(cloudSession.value?.refreshToken),
          lastCloudRefreshOutcome: getLastCloudRefreshOutcome(),
        })
      ) {
        syncAuthExpired.value = true;
      }
    },
  }));

  // Core domain state
  const overview = ref<DashboardOverview | null>(null);
  const projects = ref<Project[]>([]);
  const tasks = ref<TaskItem[]>([]);
  const agents = ref<AgentSessionSpec[]>([]);
  const entities = ref<Entity[]>([]);
  const approvals = ref<ApprovalItem[]>([]);
  const infraNodes = ref<InfraSnapshot[]>([]);
  const tools = ref<ToolDefinition[]>([]);
  const permissions = ref<PermissionRule[]>([]);
  const toolAllowRules = ref<ToolAllowRule[]>([]);
  const transcriptVersions = ref<Record<string, number>>({});
  const hosts = ref<HostSpec[]>([]);
  const hostStatuses = ref<Record<string, HostRuntimeStatus>>({});
  const hostEnvironments = ref<HostEnvironmentCapabilities | null>(null);
  const defaultSecretVault = ref<DefaultSecretVaultResponse | null>(null);
  const clawtreeSessions = ref<ClawtreeSession[]>([]);
  const notifications = ref<NotificationRecord[]>([]);
  /**
   * Second-layer "Notified" alerts keyed by session/project whenever a live notification chimes,
   * overlaid on top of normal session & project-tab statuses until the user acknowledges them.
   */
  const sessionNotificationAlerts = ref<SessionNotificationAlert[]>([]);
  const pendingJumpToSession = ref<{ projectId: string | null; agentId: string } | null>(null);
  const eventLog = ref<ServerEvent[]>([]);
  const agentQueues = ref<Record<string, QueuedPromptItem[]>>({});
  const agentActivities = ref<Record<string, AgentActivityInfo | null>>({});

  function setAgentActivity(agentId: string, activity: AgentActivityInfo | null | undefined) {
    if (!agentId) return;
    const normalized =
      activity && typeof activity.label === 'string' && activity.label.trim().length > 0
        ? {
            kind: typeof activity.kind === 'string' && activity.kind.trim() ? activity.kind.trim() : 'working',
            label: activity.label.trim(),
            detail:
              typeof activity.detail === 'string' && activity.detail.trim()
                ? activity.detail.trim()
                : null,
          }
        : null;
    const prev = agentActivities.value[agentId] ?? null;
    if (
      prev?.kind === normalized?.kind &&
      prev?.label === normalized?.label &&
      (prev?.detail ?? null) === (normalized?.detail ?? null)
    ) {
      return;
    }
    if (normalized) {
      agentActivities.value = { ...agentActivities.value, [agentId]: normalized };
    } else if (agentId in agentActivities.value) {
      const next = { ...agentActivities.value };
      delete next[agentId];
      agentActivities.value = next;
    }
  }
  const queueMutationSeqByAgent = new Map<string, number>();
  const lastQueueServerSeqByAgent = new Map<string, number>();
  const dismissedQueueIdsByAgent = new Map<string, Map<string, number>>();
  const terminalApprovalsCache = new Map<string, { item: ApprovalItem; at: number }>();
  const pendingApprovalsSeenAt = new Map<string, number>();
  const livePromptSightedAtByAgent = new Map<string, number>();
  const recentlySpawnedAgents = new Map<string, number>();

  function getQueueMutationSeq(agentId: string): number {
    return queueMutationSeqByAgent.get(agentId) ?? 0;
  }

  function markQueueItemDismissed(agentId: string, queueId: string) {
    if (!agentId || !queueId || queueId.startsWith('opt-q-')) return;
    let map = dismissedQueueIdsByAgent.get(agentId);
    if (!map) {
      map = new Map<string, number>();
      dismissedQueueIdsByAgent.set(agentId, map);
    }
    map.set(queueId, Date.now());
  }

  function resetQueueSyncWatermarks() {
    lastQueueServerSeqByAgent.clear();
    dismissedQueueIdsByAgent.clear();
  }

  function markLivePromptSighted(agentId: string, active: boolean) {
    if (!agentId) return;
    if (active) {
      livePromptSightedAtByAgent.set(agentId, Date.now());
    } else {
      livePromptSightedAtByAgent.delete(agentId);
    }
  }

  function upsertApprovalLocal(item: ApprovalItem) {
    approvals.value = mergeApprovalUpsert(
      approvals.value,
      item,
      terminalApprovalsCache,
      Date.now(),
      pendingApprovalsSeenAt
    );
  }
  const integrations = ref<ProviderIntegration[]>([]);
  const peerIntegrationsByInfra = ref<Record<string, ProviderIntegration[]>>({});
  const mcpIntegrations = ref<McpServerIntegration[]>([]);
  const activeLogins = ref<Record<string, ProviderLoginSession>>({});
  const usageSummary = ref<UsageSummaryResponse | null>(null);
  let usageSummaryReceivedAtMs = 0;

  function applyUsageSummary(
    next: UsageSummaryResponse,
    opts?: { authoritative?: boolean }
  ): UsageSummaryResponse {
    const nowMs = Date.now();
    const knownInfraIds = new Set(managedInfras.value.map((inf) => inf.id));
    const connectedLocalIntegrationIds = new Set(
      integrations.value
        .filter((i) => i.status === 'connected' || i.status === 'expired')
        .map((i) => i.id)
    );
    const reconciled = reconcileUsageSummary(usageSummary.value, next, {
      nowMs,
      prevReceivedAtMs: usageSummaryReceivedAtMs || undefined,
      authoritative: opts?.authoritative,
      knownInfraIds: knownInfraIds.size > 0 ? knownInfraIds : undefined,
      connectedLocalIntegrationIds:
        connectedLocalIntegrationIds.size > 0 ? connectedLocalIntegrationIds : undefined,
    });
    usageSummary.value = reconciled;
    if (
      opts?.authoritative ||
      next.subscriptions.length > 0 ||
      next.api_integrations.length > 0 ||
      next.api_cost_bar.total_spend_usd > 0
    ) {
      usageSummaryReceivedAtMs = nowMs;
    }
    return reconciled;
  }
  const managedInfras = ref<ManagedInfraSpec[]>([]);
  const localInfra = ref<LocalInfraStatusResponse | null>(null);
  const lastConnectedServerUrl = ref<string>('');
  const lastConnectedInfraId = ref<string | null>(null);
  const storageStatus = ref<StorageStatusResponse | null>(null);
  const extensions = ref<ExtensionPackage[]>([]);
  const extensionCatalog = ref<ExtensionCatalogItem[]>([]);
  const daemonSupportedApis = ref<string[]>([]);
  const browserTabs = ref<BrowserPreviewTab[]>([]);
  const pendingFocusBrowserTabId = ref<string | null>(null);
  const vmTerminals = ref<VmTerminalSession[]>([]);
  const vmTerminalMissCounts = new Map<string, number>();
  const closedVmTerminalTimestamps = new Map<string, number>();

  function getActiveClosedVmTerminalIds(nowMs = Date.now()): Set<string> {
    const out = new Set<string>();
    for (const [id, at] of closedVmTerminalTimestamps.entries()) {
      if (nowMs - at < 60_000) {
        out.add(id);
      } else {
        closedVmTerminalTimestamps.delete(id);
      }
    }
    return out;
  }

  function applyVmTerminalsSnapshot(incoming: VmTerminalSession[]) {
    const busyOrUnhealthyHostIds = new Set<string>();
    const knownInfraIds = new Set<string>();
    for (const inf of managedInfras.value) {
      knownInfraIds.add(inf.id);
      if (inf.health !== 'healthy' || Boolean(updatingInfras.value[inf.id])) {
        busyOrUnhealthyHostIds.add(inf.id);
      }
    }
    vmTerminals.value = reconcileVmTerminalsSnapshot(vmTerminals.value, incoming, {
      busyOrUnhealthyHostIds,
      knownInfraIds,
      closedTerminalIds: getActiveClosedVmTerminalIds(),
      missCounts: vmTerminalMissCounts,
      peerMissThreshold: 3,
    });
    scheduleOfflineSnapshotSave();
  }

  function upsertVmTerminalLocal(term: VmTerminalSession) {
    closedVmTerminalTimestamps.delete(term.id);
    vmTerminalMissCounts.delete(term.id);
    const idx = vmTerminals.value.findIndex((t) => t.id === term.id);
    if (idx >= 0) {
      const next = vmTerminals.value.slice();
      next[idx] = term;
      vmTerminals.value = next;
    } else {
      vmTerminals.value = [...vmTerminals.value, term];
    }
    scheduleOfflineSnapshotSave();
  }

  function removeVmTerminalLocal(id: string) {
    closedVmTerminalTimestamps.set(id, Date.now());
    vmTerminalMissCounts.delete(id);
    if (!vmTerminals.value.some((t) => t.id === id)) return;
    vmTerminals.value = vmTerminals.value.filter((t) => t.id !== id);
    scheduleOfflineSnapshotSave();
  }

  function upsertBrowserTabLocal(tab: BrowserPreviewTab) {
    const idx = browserTabs.value.findIndex((t) => t.id === tab.id);
    if (idx >= 0) {
      const next = browserTabs.value.slice();
      next[idx] = tab;
      browserTabs.value = next;
    } else {
      browserTabs.value = [...browserTabs.value, tab];
    }
  }
  const accountProfileRes = ref<AccountProfileResponse | null>(null);
  const accountProfileSource = ref<AccountProfileSource>(null);
  const accountProfile = computed(() => accountProfileRes.value?.profile ?? null);
  const primaryAccountSessionExpired = computed(() =>
    isPrimaryAccountSessionExpired(
      accountProfile.value,
      storageStatus.value?.config,
      accountProfileSource.value
    )
  );
  const lastAppliedProfileRevision = ref<number>(0);
  let applyingRemotePrefs = false;
  let localPrefsDirty = false;
  let localPrefEpoch = 0;
  let prefSyncInFlight = false;
  let lastSyncedPrefsSig = '';
  const projectSecrets = ref<ProjectSecretSpec[]>([]);
  const projectToDelete = ref<Project | null>(null);
  const externalSecretClis = ref<ExternalSecretClis>({
    one_password: false,
    bitwarden: false,
    hashicorp_vault: false,
    infisical: false,
  });
  const e2eeVaultPresent = ref<boolean>(false);
  const tierCapabilities = ref<TierCapabilitiesResponse | null>(null);

  // Sync & Outbox state
  const syncState = ref<SyncConnectionState>('offline');
  const syncTransportMode = ref<'sse' | 'http_poll'>('sse');
  const lastSeenSeq = ref<number>(0);
  const lastSyncedAt = ref<string | null>(null);
  const serverTime = ref<string | undefined>(undefined);
  const reconnectInSec = ref<number | undefined>(undefined);
  const syncError = ref<string | null>(null);
  const syncAuthExpired = ref<boolean>(false);
  const cloudSyncAuthExpired = ref<boolean>(false);
  const autoStartingLocalDaemon = ref<boolean>(false);
  const loginModalRequested = ref<boolean>(false);
  const ackedCommandIds = ref<Set<string>>(new Set());

  function recordAckedCommandId(commandId: string) {
    if (!commandId || ackedCommandIds.value.has(commandId)) return;
    const next = new Set(ackedCommandIds.value);
    next.add(commandId);
    if (next.size > 500) {
      const oldest = next.values().next().value;
      if (oldest !== undefined) next.delete(oldest);
    }
    ackedCommandIds.value = next;
  }

  function isCommandAcked(commandId?: string | null): boolean {
    if (!commandId) return false;
    if (ackedCommandIds.value.has(commandId)) return true;
    return recentAcks.value.some((a) => a.command_id === commandId && a.ok);
  }

  function requestLoginModal() {
    loginModalRequested.value = true;
    try {
      if (typeof sessionStorage !== 'undefined') {
        sessionStorage.removeItem('ae_first_run_dismissed');
      }
    } catch {
      // ignore storage failure
    }
  }

  function clearLoginModalRequest() {
    loginModalRequested.value = false;
  }

  // Unified browser/deep-link OAuth sign-in progress overlay state (Android + Desktop)
  const initialPendingPkce = isAndroidNativeApp() ? loadPendingPkce() : null;
  const freshMobilePkce =
    initialPendingPkce && Date.now() - initialPendingPkce.startedAt < 2 * 60 * 1000
      ? initialPendingPkce
      : null;
  const oauthFlow = ref<OAuthFlowState>(
    freshMobilePkce
      ? {
          phase: 'waiting_browser',
          provider: freshMobilePkce.provider,
          title: `Completing ${oauthProviderDisplayName(freshMobilePkce.provider)} sign-in…`,
          detail: 'Finish signing in in your browser — MetroDeck will continue automatically.',
          authUrl: null,
          error: null,
          startedAt: freshMobilePkce.startedAt,
        }
      : {
          phase: 'idle',
          provider: '',
          title: '',
          detail: '',
          authUrl: null,
          error: null,
          startedAt: 0,
        }
  );

  function beginOAuthFlow(
    provider: string,
    authUrl?: string | null,
    detail?: string
  ) {
    const label = oauthProviderDisplayName(provider);
    oauthFlow.value = {
      phase: 'waiting_browser',
      provider,
      title: `Continue with ${label}`,
      detail: detail || 'Finish signing in in your browser.',
      authUrl: authUrl ?? null,
      error: null,
      startedAt: Date.now(),
    };
  }

  function advanceOAuthFlow(
    phase: Exclude<OAuthFlowPhase, 'idle' | 'error'>,
    title: string,
    detail: string,
    provider?: string
  ) {
    oauthFlow.value = {
      ...oauthFlow.value,
      phase,
      provider: provider || oauthFlow.value.provider || 'google',
      title,
      detail,
      error: null,
      startedAt: oauthFlow.value.startedAt || Date.now(),
    };
  }

  function failOAuthFlow(error: string, provider?: string) {
    const prov = provider || oauthFlow.value.provider || 'account';
    const label = oauthProviderDisplayName(prov);
    oauthFlow.value = {
      ...oauthFlow.value,
      phase: 'error',
      provider: prov,
      title: `${label} sign-in didn't finish`,
      detail: 'No changes were made. You can try again below.',
      error,
    };
  }

  function clearOAuthFlow(clearPkce = false) {
    if (clearPkce) {
      clearPendingPkce();
    }
    oauthFlow.value = {
      phase: 'idle',
      provider: '',
      title: '',
      detail: '',
      authUrl: null,
      error: null,
      startedAt: 0,
    };
  }
  const outbox = ref<OutboxEntry[]>([]);
  const recentAcks = ref<CommandAck[]>([]);
  const outboxDrawerOpen = ref<boolean>(false);
  // Lives here rather than in App.vue so views can tell the palette owns the keyboard — WorkView
  // needs it to stop Escape from interrupting a running turn while the palette is being dismissed.
  const commandPaletteOpen = ref<boolean>(false);
  const presentationOverlayOpen = ref<boolean>(false);

  // Runtime & UI chrome
  const platform = ref<PlatformInfo | null>(null);
  const daemonClientOnly = ref<boolean>(isAndroidNativeApp());
  const canHostLocalSessions = ref<boolean>(!isAndroidNativeApp());
  const embeddedCoreUrl = ref<string | null>(null);
  const embeddedCoreLoopbackToken = ref<string | null>(null);

  function normalizeOriginKey(url?: string | null): string {
    const trimmed = (url ?? '').trim().replace(/\/+$/, '');
    if (!trimmed) return '';
    try {
      return new URL(trimmed).origin.toLowerCase();
    } catch {
      return trimmed.toLowerCase();
    }
  }

  function recordEmbeddedCoreStatus(st: unknown): void {
    if (!st || typeof st !== 'object') return;
    const obj = st as {
      running?: boolean;
      url?: string | null;
      loopback_token?: string | null;
    };
    if (obj.running && obj.url) {
      embeddedCoreUrl.value = obj.url;
    }
    const tok = typeof obj.loopback_token === 'string' ? obj.loopback_token.trim() : '';
    if (tok) {
      embeddedCoreLoopbackToken.value = tok;
    }
  }

  function loopbackTokenForUrl(targetUrl?: string | null): string | null {
    const tok = embeddedCoreLoopbackToken.value?.trim();
    const embUrl = embeddedCoreUrl.value?.trim();
    if (!tok || !embUrl) return null;
    const target = normalizeOriginKey(targetUrl ?? settings.serverUrl);
    const emb = normalizeOriginKey(embUrl);
    if (!target || !emb || target !== emb) return null;
    return tok;
  }

  function siblingDeviceSessionUrls(
    targetUrl?: string | null,
    extraUrls?: readonly string[]
  ): string[] {
    const target = (targetUrl ?? settings.serverUrl).trim().replace(/\/+$/, '');
    if (!target || isLocalhostUrl(target)) return [];
    const seen = new Set<string>([normalizeOriginKey(target)]);
    const urls: string[] = [];
    const add = (candidate?: string | null) => {
      const clean = (candidate ?? '').trim().replace(/\/+$/, '');
      if (!clean || isLocalhostUrl(clean)) return;
      const key = normalizeOriginKey(clean);
      if (!key || seen.has(key)) return;
      seen.add(key);
      urls.push(clean);
    };
    for (const extra of extraUrls ?? []) {
      add(extra);
    }
    for (const inf of managedInfras.value) {
      if (!infraMatchesServerUrl(inf, target)) continue;
      add(inf.endpoint);
      for (const ep of inf.endpoints ?? []) add(ep.url);
      const daemonList = inf.metadata?.daemon_endpoints;
      if (daemonList) {
        for (const part of daemonList.split(/[,;\n]+/)) add(part);
      }
      add(inf.metadata?.daemon_endpoint);
    }
    for (const prof of selectMatchingSavedProfiles(loadSavedInfras(), target)) {
      add(prof.url);
      for (const ep of prof.endpoints ?? []) add(ep.url);
    }
    return urls;
  }

  function loadDeviceSessionWithSiblings(
    targetUrl?: string | null,
    extraUrls?: readonly string[],
    expectedInstanceId?: string | null
  ): DeviceSessionRecord | null {
    const target = (targetUrl ?? settings.serverUrl).trim();
    if (!target) return null;
    return loadDeviceSession(
      target,
      siblingDeviceSessionUrls(target, extraUrls),
      expectedInstanceId !== undefined ? { expectedInstanceId } : undefined
    );
  }

  function revokeCurrentDeviceSession(): Promise<void> {
    return revokeDeviceSession(settings.serverUrl, siblingDeviceSessionUrls()).catch(() => {});
  }
  let pendingMigratedRemoteUrl: string | null = null;
  const syncedCoreInfraEndpoints = new Set<string>();
  const loading = ref<boolean>(false);
  const attachingInfra = ref<boolean>(false);
  const initialSyncDone = ref<boolean>(false);
  const bootStatus = ref<string>('Connecting to workspace…');
  const bootProgress = ref<number>(12);
  const lastRefreshError = ref<string | null>(null);
  const toasts = ref<ToastItem[]>([]);
  const prefetchedTranscripts = ref<
    Record<
      string,
      {
        source?: 'agy_jsonl' | 'claude_jsonl' | 'codex_jsonl' | 'events' | string;
        messages: Array<{
          id: string;
          role: string;
          text: string;
          thinking?: string | null;
          tool_calls?: Array<{ name: string; summary: string; args?: unknown }>;
          model?: string | null;
          created_at?: string | null;
          queued?: boolean;
          images?: string[];
        }>;
        totalCount?: number;
        startIndex?: number;
        hasMore?: boolean;
        partial?: boolean;
        queued_prompts?: QueuedPromptItem[];
        status?: AgentSessionSpec['status'];
      }
    >
  >({});

  // Serverless Cloud Sync (Direct Google Drive appDataFolder when no core daemon is attached)
  const cloudSession = ref<CloudSyncSession | null>(loadCloudSyncSession());
  const cloudSyncing = ref<boolean>(false);
  const desktopSetupMissing = ref<boolean>(false);

  function syncOidcAuthTokenFromSession(next: CloudSyncSession, prevIdToken?: string) {
    if (!next.idToken) return;
    const current = settings.authToken?.trim() ?? '';
    // Keep active rotating device session token (`mdk_ds_...`) intact unless expired
    if (current.startsWith('mdk_ds_')) {
      const dev = loadDeviceSessionWithSiblings(settings.serverUrl);
      if (dev && dev.accessExpiresAt > Date.now() + 60_000) {
        return;
      }
    }
    const isOidcLike =
      !current ||
      current === prevIdToken ||
      current === cloudSession.value?.accessToken ||
      current.startsWith('eyJ');
    if (isOidcLike && current !== next.idToken) {
      settings.authToken = next.idToken;
    }
  }

  onCloudSessionRefreshed((updated, prevIdToken) => {
    syncOidcAuthTokenFromSession(updated, prevIdToken);
    cloudSession.value = updated;
  });
  const infraLiveEndpoints = ref<
    Record<
      string,
      {
        url: string;
        kind: InfraEndpointKind;
        latencyMs: number;
        online: boolean;
        isDaemon: boolean;
        version?: string;
        source?: 'daemon' | 'client';
      }
    >
  >({});

  function inferEndpointKindFromUrl(url: string): InfraEndpointKind {
    try {
      const host = new URL(url).hostname.replace(/^\[|\]$/g, '').toLowerCase();
      if (host === 'localhost' || host === '127.0.0.1' || host === '::1') return 'localhost';
      if (host.endsWith('.ts.net') || /^100\.(6[4-9]|[7-9]\d|1[0-1]\d|12[0-7])\./.test(host)) {
        return 'tailscale';
      }
      if (host.endsWith('.netbird.cloud') || host.endsWith('.netbird.selfhosted')) {
        return 'netbird';
      }
      if (
        host.endsWith('.local') ||
        host.startsWith('10.') ||
        host.startsWith('192.168.') ||
        /^172\.(1[6-9]|2\d|3[01])\./.test(host)
      ) {
        return 'lan';
      }
      return 'public';
    } catch {
      return 'lan';
    }
  }

  function recordDaemonActiveEndpoint(
    infraId: string,
    url: string,
    kind?: string | null,
    online = true
  ) {
    const clean = url.trim().replace(/\/+$/, '');
    if (!infraId || !clean) return;
    const prev = infraLiveEndpoints.value[infraId];
    const inferredKind = inferEndpointKindFromUrl(clean);
    // Trust URL-derived LAN / Tailscale / localhost classification over any stale kind string
    // so e.g. a 192.168.x.x LAN route never displays as "tailscale".
    const resolvedKind: InfraEndpointKind =
      inferredKind === 'tailscale' ||
      inferredKind === 'netbird' ||
      inferredKind === 'lan' ||
      inferredKind === 'localhost'
        ? inferredKind
        : kind === 'tailscale' ||
            kind === 'netbird' ||
            kind === 'lan' ||
            kind === 'public' ||
            kind === 'localhost'
          ? kind
          : inferredKind;
    infraLiveEndpoints.value = {
      ...infraLiveEndpoints.value,
      [infraId]: {
        url: clean,
        kind: resolvedKind,
        latencyMs: prev?.url === clean ? prev.latencyMs : 0,
        online,
        isDaemon: true,
        version: prev?.version,
        source: 'daemon',
      },
    };
  }
  // Pure serverless cloud-sync mode applies ONLY on mobile web browsers with no native embedded
  // core and no remote daemon configured yet. Native Tauri Android always runs its own in-process
  // embedded client-only core on loopback and federates with remote compute machines.
  const hasNoDaemonBackend = computed(
    () => !isTauriRuntime() && isAndroidNativeApp() && isLocalhostUrl(settings.serverUrl)
  );
  const isCloudSyncMode = computed(
    () =>
      hasNoDaemonBackend.value &&
      Boolean(cloudSession.value) &&
      !lastConnectedServerUrl.value
  );

  // Derived counters & alerts
  const pendingApprovals = computed(() =>
    approvals.value.filter((a) => a.status === 'pending')
  );

  /**
   * Pending approvals visible for the active project, plus machine/fleet-wide `compute_access`
   * requests and unscoped global asks.
   *
   * Uses the shared `matchesApprovalProjectScope` helper alongside `ApprovalsView` so badges and
   * the Inbox list always agree.
   */
  const activeProjectPendingApprovals = computed(() => {
    const pid = activeProject.value?.id;
    return pendingApprovals.value.filter((a) => matchesApprovalProjectScope(a, pid, false));
  });

  /** Sessions awaiting input in the active project; counterpart to the approvals filter. */
  const activeProjectAgentsNeedingInput = computed(() => {
    const pid = activeProject.value?.id;
    if (!pid) return agentsNeedingInput.value;
    const ids = new Set<string>();
    for (const a of agents.value) {
      if (a.status === 'needs_input' && a.project_id === pid) {
        ids.add(a.entity_id);
      }
    }
    for (const c of clawtreeSessions.value) {
      if (c.status === 'needs_input' && c.project_id === pid) {
        ids.add(c.entity_id || `ct:${c.name}`);
      }
    }
    return ids.size;
  });

  const pendingOutboxCount = computed(
    () => outbox.value.filter((e) => e.status !== 'failed').length
  );

  const ambiguousOutboxCount = computed(
    () =>
      outbox.value.filter(
        (e) =>
          e.status === 'ambiguous_retry' &&
          !isOutboxEntryStranded(e, settings.serverUrl, managedInfras.value)
      ).length
  );

  const strandedOutboxCount = computed(
    () =>
      outbox.value.filter((e) =>
        isOutboxEntryStranded(e, settings.serverUrl, managedInfras.value)
      ).length
  );

  const failedOutboxCount = computed(
    () => outbox.value.filter((e) => e.status === 'failed').length
  );

  const criticalUpsNodes = computed(() =>
    infraNodes.value.filter((n) => {
      if (!n.ups) return false;
      const st = n.ups.status.toUpperCase();
      return st.includes('OB') || st.includes('LB') || n.health === 'critical';
    })
  );

  const criticalInfraAlerts = computed(() =>
    infraNodes.value.filter(
      (n) =>
        n.health === 'critical' ||
        n.health === 'warning' ||
        (n.ups && n.ups.status.toUpperCase().includes('OB'))
    )
  );

  const agentsNeedingInput = computed(() => {
    const ids = new Set<string>();
    for (const a of agents.value) {
      if (a.status === 'needs_input') {
        ids.add(a.entity_id);
      }
    }
    for (const c of clawtreeSessions.value) {
      if (c.status === 'needs_input') {
        ids.add(c.entity_id || `ct:${c.name}`);
      }
    }
    return ids.size;
  });

  const sttAvailable = computed(() =>
    tools.value.some((t) => t.name === 'stt.transcribe' && t.enabled)
  );

  const connectedIntegrations = computed(() =>
    integrations.value.filter((i) => i.status === 'connected')
  );

  const connectedGitIntegrations = computed(() =>
    integrations.value.filter(
      (i) => i.status === 'connected' && (i.provider === 'github' || i.provider === 'gitlab')
    )
  );

  const activeProject = computed(() => {
    if (!projects.value.length) return null;
    if (settings.activeProjectId) {
      const found = projects.value.find((p) => p.id === settings.activeProjectId);
      if (found) return found;
    }
    return projects.value[0];
  });

  const lastProjectId = computed(() => settings.lastProjectId);

  function getSessionNotification(agentId: string | null | undefined): SessionNotificationAlert | null {
    return getSessionAlert(sessionNotificationAlerts.value, agentId);
  }

  function getProjectNotificationSummary(
    projectId: string | null | undefined
  ): ProjectNotificationSummary | null {
    return summarizeProjectAlerts(sessionNotificationAlerts.value, projectId, agents.value);
  }

  function acknowledgeSessionNotification(agentId: string | null | undefined) {
    const next = acknowledgeSessionAlert(sessionNotificationAlerts.value, agentId);
    if (next !== sessionNotificationAlerts.value) {
      sessionNotificationAlerts.value = next;
    }
  }

  function acknowledgeProjectOnlyNotifications(projectId: string | null | undefined) {
    const next = acknowledgeProjectOnlyAlerts(sessionNotificationAlerts.value, projectId);
    if (next !== sessionNotificationAlerts.value) {
      sessionNotificationAlerts.value = next;
    }
  }

  function requestJumpToSession(projectId: string | null, agentId: string) {
    if (projectId) {
      setActiveProject(projectId);
    }
    pendingJumpToSession.value = { projectId, agentId };
  }

  function consumePendingJumpToSession(projectId?: string | null): string | null {
    const pending = pendingJumpToSession.value;
    if (!pending) return null;
    if (projectId && pending.projectId && pending.projectId !== projectId) return null;
    pendingJumpToSession.value = null;
    return pending.agentId;
  }

  function setActiveProject(projectId: string | null) {
    const currentId = activeProject.value?.id ?? settings.activeProjectId;
    if (projectId && currentId && currentId !== projectId) {
      settings.lastProjectId = currentId;
    }
    settings.activeProjectId = projectId;
    if (projectId) {
      acknowledgeProjectOnlyNotifications(projectId);
    }
  }

  function switchToLastProject(): boolean {
    const currentId = activeProject.value?.id ?? settings.activeProjectId;
    const prevId = settings.lastProjectId;
    if (prevId && prevId !== currentId && projects.value.some((p) => p.id === prevId)) {
      setActiveProject(prevId);
      return true;
    }
    const fallback = projects.value.find((p) => p.id !== currentId);
    if (fallback) {
      setActiveProject(fallback.id);
      return true;
    }
    return false;
  }

  function addToast(
    tone: ToastItem['tone'],
    title: string,
    detail?: string,
    opts?: AddToastOptions
  ) {
    // Only show critical in-app alerts (errors & actionable warnings) unless explicitly forced
    if ((tone === 'info' || tone === 'success') && !opts?.force) return;
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    toasts.value.push({
      id,
      tone,
      title,
      detail,
      actionLabel: opts?.actionLabel,
      onAction: opts?.onAction,
    });
    const ttl = opts?.durationMs ?? (opts?.actionLabel ? 7000 : 4600);
    setTimeout(() => {
      toasts.value = toasts.value.filter((t) => t.id !== id);
    }, ttl);
  }

  function notifyExportLanded(
    kind: 'PDF' | 'PNG' | 'PPTX' | 'HTML',
    result: Pick<SaveExportResult, 'filename' | 'path' | 'method' | 'saved' | 'cancelled'>,
    subject: 'Diagram' | 'Note' | 'Presentation' = 'Diagram'
  ) {
    if (result.cancelled || !result.saved) return;
    const { title, detail } = formatExportLandingNotification(kind, result, subject);
    const savedPath = result.path;
    addToast('success', title, detail, {
      force: true,
      actionLabel: savedPath ? 'Show in Folder' : undefined,
      onAction: savedPath ? () => void revealSavedExportFile(savedPath) : undefined,
    });
    void deliverUserNotification({
      title,
      body: detail,
      level: 'done',
      tag: `${subject.toLowerCase()}-export-${kind.toLowerCase()}-${Date.now()}`,
      forceOs: true,
      preferences: {
        notificationsEnabled: settings.notificationsEnabled,
        notifyWhenFocused: true,
        notificationChimeEnabled: settings.notificationChimeEnabled,
        notificationChimeSound: settings.notificationChimeSound,
        notificationChimeVolume: settings.notificationChimeVolume,
      },
    });
  }

  function dismissToast(id: string) {
    toasts.value = toasts.value.filter((t) => t.id !== id);
  }

  let refreshDebounce: ReturnType<typeof setTimeout> | null = null;
  function scheduleRefresh() {
    if (settings.simulatedOffline) return;
    if (refreshDebounce) clearTimeout(refreshDebounce);
    refreshDebounce = setTimeout(() => {
      void refreshAll(true, { allowSecondaryCooldown: true });
    }, 220);
  }

  function mergeEvents(incoming: ServerEvent[]) {
    if (incoming.length === 0) return;
    // Skip ephemeral live push events (`seq <= 0`, e.g. broadcast-only `agent.transcript_updated`)
    // so streaming ticks never churn `eventLog` or trigger sidebar recomputes.
    const durable = incoming.filter((ev) => typeof ev.seq === 'number' && ev.seq > 0);
    if (durable.length === 0) return;
    const current = eventLog.value;
    const currentHeadSeq = current.length > 0 ? current[0].seq : 0;
    let strictlyNewer = true;
    let prevSeq = currentHeadSeq;
    for (const ev of durable) {
      if (ev.seq <= prevSeq) {
        strictlyNewer = false;
        break;
      }
      prevSeq = ev.seq;
    }
    if (strictlyNewer) {
      const prepended = durable.length === 1 ? durable : [...durable].reverse();
      eventLog.value = [...prepended, ...current].slice(0, 200);
      return;
    }
    const map = new Map<number, ServerEvent>();
    for (const ev of current) map.set(ev.seq, ev);
    for (const ev of durable) map.set(ev.seq, ev);
    eventLog.value = Array.from(map.values())
      .sort((a, b) => b.seq - a.seq)
      .slice(0, 200);
  }

  let lastAutoHealAt = 0;

  async function syncEmbeddedMobileAuthToken(): Promise<void> {
    if (!isTauriRuntime() || !isAndroidNativeApp()) return;
    const token = cloudSession.value?.idToken || settings.authToken || null;
    await setEmbeddedCoreAuthToken(token).catch(() => false);
  }

  async function runWithConcurrency(
    tasks: ReadonlyArray<() => Promise<unknown>>,
    maxConcurrency = 2
  ): Promise<void> {
    if (tasks.length === 0) return;
    let cursor = 0;
    const workerCount = Math.min(maxConcurrency, tasks.length);
    const worker = async () => {
      while (cursor < tasks.length) {
        const idx = cursor++;
        await tasks[idx]().catch(() => {});
      }
    };
    await Promise.all(Array.from({ length: workerCount }, () => worker()));
  }

  let inFlightSyncRemoteInfras: Promise<boolean> | null = null;

  async function syncRemoteInfrasToLocalCore(
    daemonInfras: ManagedInfraSpec[],
    cloudInfras: ManagedInfraSpec[],
    extraRemoteUrl?: string | null
  ): Promise<boolean> {
    if (!isTauriRuntime() || !isLocalhostUrl(settings.serverUrl) || settings.simulatedOffline) {
      return false;
    }
    if (inFlightSyncRemoteInfras) {
      return inFlightSyncRemoteInfras;
    }
    const run = (async (): Promise<boolean> => {
      const planned = planLocalCoreInfraRegistrations({
        daemonInfras,
        cloudInfras,
        savedProfiles: loadSavedInfras(),
        migratedRemoteUrl: extraRemoteUrl,
        alreadyAttemptedEndpoints: syncedCoreInfraEndpoints,
        hasCloudOidcSession: Boolean(cloudSession.value?.idToken || cloudSession.value?.email),
      });

      let registeredAny = false;
      const tasks = planned.map((item) => async () => {
        const key = item.endpoint.toLowerCase();
        syncedCoreInfraEndpoints.add(key);
        try {
          await api.connectInfra({
            name: item.name,
            endpoint: item.endpoint,
            mode: item.mode,
            endpoints: item.endpoints as ManagedInfraSpec['endpoints'],
            auth_mode: item.auth_mode,
            use_account_oidc: item.use_account_oidc,
            auth_token: item.auth_token,
          });
          registeredAny = true;
        } catch {
          syncedCoreInfraEndpoints.delete(key);
        }
      });
      await runWithConcurrency(tasks, 2);
      if (extraRemoteUrl && pendingMigratedRemoteUrl === extraRemoteUrl) {
        pendingMigratedRemoteUrl = null;
      }
      if (registeredAny) {
        void refreshAll(true);
      }
      return registeredAny;
    })().finally(() => {
      inFlightSyncRemoteInfras = null;
    });
    inFlightSyncRemoteInfras = run;
    return run;
  }

  async function tryAutoStartDesktopLocalDaemon(): Promise<boolean> {
    if (!isTauriRuntime() || !isLocalhostUrl(settings.serverUrl)) {
      return false;
    }
    if (isAndroidNativeApp()) {
      const st = await withTimeout(ensureEmbeddedCore().catch(() => null), 4_000, null);
      if (st?.running && st.url) {
        recordEmbeddedCoreStatus(st);
        daemonClientOnly.value = st.client_only;
        canHostLocalSessions.value = st.can_host_local_sessions;
        if (settings.serverUrl !== st.url) {
          settings.setServerUrl(st.url);
        }
        void syncEmbeddedMobileAuthToken();
        return true;
      }
      return false;
    }
    if (autoStartingLocalDaemon.value) return false;
    autoStartingLocalDaemon.value = true;
    try {
      const st = await withTimeout(ensureLocalDaemon().catch(() => null), 9_000, null);
      return Boolean(st?.running);
    } finally {
      autoStartingLocalDaemon.value = false;
    }
  }

  function preferredBearerForUrl(targetUrl?: string | null): string | undefined {
    const dev = loadDeviceSessionWithSiblings(targetUrl ?? settings.serverUrl);
    if (dev && dev.accessExpiresAt > Date.now() + 30_000) {
      return dev.accessToken;
    }
    if (settings.authToken?.startsWith('mdk_ds_')) {
      return settings.authToken;
    }
    return cloudSession.value?.idToken || settings.authToken || undefined;
  }

  async function tryFailoverSavedEndpoint(): Promise<boolean> {
    if (settings.simulatedOffline || attachingInfra.value) return false;
    // On Desktop & Android Tauri, when configured for the managed local/embedded core on loopback,
    // never silently fail over onto a remote machine (e.g. homelab) — the local core stays online
    // and remote compute machines connect via peer federation.
    if (isTauriRuntime() && isLocalhostUrl(settings.serverUrl)) {
      return false;
    }
    const bearer = preferredBearerForUrl(settings.serverUrl);

    if (managedInfras.value.length > 0) {
      const attached = await withTimeout(
        tryAttachReachableInfraFromBundle(managedInfras.value, bearer, true),
        2_600,
        false
      );
      if (attached) return true;
    }

    // Fallback: also race persisted localStorage Infra profiles for the SAME machine
    // (e.g., LAN IP <-> Tailscale endpoints saved from previous sessions before Drive/bundle
    // hydration completes). Never jump from one configured remote machine onto a different one.
    const profiles = selectMatchingSavedProfiles(loadSavedInfras(), settings.serverUrl);
    for (const profile of profiles) {
      const candidates =
        profile.endpoints && profile.endpoints.length > 0
          ? profile.endpoints
          : [{ kind: 'lan' as const, url: profile.url, priority: 1 }];
      const nonLocal = candidates.filter((c) => !isLocalhostUrl(c.url));
      if (nonLocal.length === 0) continue;
      const race = await withTimeout(
        raceInfraEndpoints(nonLocal, profile.token || bearer, 2_000, {
          preferTailscale: isAndroidNativeApp(),
          fastFailover: isAndroidNativeApp(),
        }),
        2_400,
        null
      );
      if (race?.reachable && race.isDaemon && race.url !== settings.serverUrl) {
        const prevServerUrl = settings.serverUrl;
        const raceInstanceId =
          typeof race.info?.instance_id === 'string' && race.info.instance_id.trim()
            ? race.info.instance_id.trim()
            : null;
        const profileUrls = [
          profile.url,
          ...(profile.endpoints ?? []).map((e) => e.url),
        ];
        // Only include prevServerUrl in sibling lookup when it belongs to this same profile!
        const prevMatchesProfile = selectMatchingSavedProfiles([profile], prevServerUrl).length > 0;
        const siblingUrls = prevMatchesProfile ? [prevServerUrl, ...profileUrls] : profileUrls;
        const targetDev = loadDeviceSessionWithSiblings(race.url, siblingUrls, raceInstanceId);
        if (!targetDev && !prevMatchesProfile && settings.authToken?.startsWith('mdk_ds_')) {
          settings.clearAuthToken();
        }
        settings.setServerUrl(race.url);
        if (targetDev && targetDev.accessExpiresAt > Date.now() + 30_000) {
          settings.authToken = targetDev.accessToken;
        } else if (profile.token && !settings.authToken) {
          settings.authToken = profile.token;
        }
        return true;
      }
    }
    return false;
  }

  const deliveredNotificationIds = new Set<string>();
  const explicitlyRemovedAgentIds = new Set<string>();
  const explicitlyDeletedProjectIds = new Set<string>();
  const appBootStartedAt = Date.now();
  let lastForegroundResumeAt = 0;
  let lastFullRefreshCompletedAt = 0;
  let watchersArmed = false;

  const syncEngine = new DurableSyncEngine({
    getServerUrl: () => settings.serverUrl,
    getAuthToken: () => settings.authToken,
    getLoopbackToken: () => loopbackTokenForUrl(settings.serverUrl),
    onRefreshAuthToken: refreshOidcAuthToken,
    getClientId: () => settings.clientId,
    isSimulatedOffline: () => settings.simulatedOffline,
    getManagedInfras: () => managedInfras.value,
    onStateChange: (state, retrySec, errMsg, meta) => {
      syncState.value = state;
      syncTransportMode.value = meta?.transportMode ?? 'sse';
      if (state === 'live_sse' && typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('ae-sync-online'));
      }
      reconnectInSec.value = retrySec;
      syncError.value = errMsg ?? null;
      // Avoid flashing a false "Sign in" banner only on genuine transient network/Doze hiccups
      // or while a still-unexpired rotating device session is active.
      const devSess = loadDeviceSessionWithSiblings(settings.serverUrl);
      const hasUnexpiredDeviceSession = Boolean(
        devSess && devSess.refreshExpiresAt > Date.now()
      );
      const isTransientRefreshMiss = isTransientAuthRefreshMiss({
        authExpired: Boolean(meta?.authExpired),
        hasUnexpiredDeviceSession,
        hasCloudRefreshToken: Boolean(cloudSession.value?.refreshToken),
        lastCloudRefreshOutcome: getLastCloudRefreshOutcome(),
      });
      syncAuthExpired.value = Boolean(meta?.authExpired) && !isTransientRefreshMiss;
    },
    onReconnectFailed: ({ consecutiveFailures, isAuthError }) => {
      if (isAuthError || settings.simulatedOffline) return;
      const now = Date.now();
      // On Android, trigger fast Tailscale + LAN IP fan-out on the VERY FIRST reconnect failure
      // (10s cooldown) so a deadlocked route switches immediately instead of stalling 15s+.
      const minFailures = isAndroidNativeApp() ? 1 : 2;
      const cooldownMs = isAndroidNativeApp() ? 10_000 : 25_000;
      if (consecutiveFailures < minFailures || now - lastAutoHealAt < cooldownMs) return;
      lastAutoHealAt = now;
      if (isTauriRuntime() && isLocalhostUrl(settings.serverUrl)) {
        const prevUrl = settings.serverUrl;
        void tryAutoStartDesktopLocalDaemon().then((started) => {
          if (started && (!watchersArmed || settings.serverUrl === prevUrl)) {
            void syncEngine.forceReconnectNow().then((ok) => {
              if (ok) void refreshAll(true);
            });
          }
        });
      } else if (!isLocalhostUrl(settings.serverUrl)) {
        const prevUrl = settings.serverUrl;
        void tryFailoverSavedEndpoint().then((switched) => {
          // When `watchersArmed` is true and `settings.serverUrl` changed during failover,
          // `watch(() => settings.serverUrl)` ALREADY triggers `syncEngine.handleResume(true)`
          // and `refreshAll(true)`. Calling `forceReconnectNow()` again would abort that first pass!
          if (switched && (!watchersArmed || settings.serverUrl === prevUrl)) {
            void syncEngine.forceReconnectNow().then((ok) => {
              if (ok) void refreshAll(true);
            });
          }
        });
      }
    },
    onSyncSnapshot: (snap) => {
      if (lastSeenSeq.value !== snap.lastSeenSeq) {
        lastSeenSeq.value = snap.lastSeenSeq;
      }
      if (lastSyncedAt.value !== snap.lastSyncedAt) {
        lastSyncedAt.value = snap.lastSyncedAt;
      }
      if (serverTime.value !== snap.serverTime) {
        serverTime.value = snap.serverTime;
      }
      // Avoid replacing `outbox.value` with a fresh empty `[]` on every SSE tick, which would
      // unnecessarily invalidate `feedItems` and bust `AeChatFeed` `v-memo` on every event.
      if (outbox.value.length > 0 || snap.outbox.length > 0) {
        outbox.value = snap.outbox;
      }
      if (recentAcks.value.length > 0 || snap.recentAcks.length > 0) {
        recentAcks.value = snap.recentAcks;
      }
      for (const ack of snap.recentAcks) {
        if (ack.ok && ack.command_id) {
          recordAckedCommandId(ack.command_id);
        }
      }
    },
    onEvents: (events, fromLive) => {
      mergeEvents(events);
      let needsFullRefresh = false;
      // Immediately patch live agent/clawtree statuses with 0ms lag
      for (const ev of events) {
        if (
          ev.event_type === 'notification.created' &&
          ev.payload &&
          typeof ev.payload === 'object'
        ) {
          const payload = ev.payload as Record<string, unknown>;
          const notifId = String(payload.id || ev.event_id || ev.seq);
          if (!deliveredNotificationIds.has(notifId)) {
            deliveredNotificationIds.add(notifId);
            if (deliveredNotificationIds.size > 200) {
              const oldest = deliveredNotificationIds.values().next().value;
              if (oldest !== undefined) deliveredNotificationIds.delete(oldest);
            }
            const rawCreated =
              typeof payload.created_at === 'string'
                ? payload.created_at
                : typeof ev.created_at === 'string'
                  ? ev.created_at
                  : '';
            const createdMs = rawCreated ? Date.parse(rawCreated) : NaN;
            const isFreshPostBoot =
              initialSyncDone.value &&
              Number.isFinite(createdMs) &&
              Date.now() - createdMs <= 120_000;
            if (fromLive || isFreshPostBoot) {
              const data =
                payload.data && typeof payload.data === 'object'
                  ? (payload.data as Record<string, unknown>)
                  : {};
              const title =
                typeof payload.title === 'string' && payload.title.trim()
                  ? payload.title.trim()
                  : 'MetroDeck Notification';
              const body = typeof payload.body === 'string' ? payload.body.trim() : '';
              const level = normalizeNotificationLevel(
                data.level ??
                  (payload.priority === 'urgent'
                    ? 'attention'
                    : payload.priority === 'high'
                      ? 'warning'
                      : 'info')
              );
              const playSound = data.play_sound !== false;
              const toastKind =
                level === 'done'
                  ? 'success'
                  : level === 'error'
                    ? 'danger'
                    : level === 'attention' || level === 'warning'
                      ? 'warning'
                      : 'info';
              const alert = extractSessionNotificationAlert(
                {
                  event_id: ev.event_id,
                  seq: ev.seq,
                  entity_id: ev.entity_id,
                  project_id: ev.project_id,
                  created_at: ev.created_at,
                  payload,
                },
                agents.value
              );
              if (alert) {
                sessionNotificationAlerts.value = upsertSessionNotificationAlert(
                  sessionNotificationAlerts.value,
                  alert
                );
              }
              addToast(toastKind, title, body || undefined);
              void deliverUserNotification({
                title,
                body,
                level,
                tag: notifId,
                playSound,
                preferences: {
                  notificationsEnabled: settings.notificationsEnabled,
                  notifyWhenFocused: settings.notifyWhenFocused,
                  notificationChimeEnabled: settings.notificationChimeEnabled,
                  notificationChimeSound: settings.notificationChimeSound,
                  notificationChimeVolume: settings.notificationChimeVolume,
                },
              });
            }
          }
          continue;
        }
        if (
          ev.event_type === 'agent.spawned' &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'entity_id' in ev.payload &&
          'runtime' in ev.payload
        ) {
          const spawned = ev.payload as unknown as AgentSessionSpec;
          if (spawned.entity_id) {
            explicitlyRemovedAgentIds.delete(spawned.entity_id);
            const idx = agents.value.findIndex((a) => a.entity_id === spawned.entity_id);
            if (idx >= 0) {
              const next = agents.value.slice();
              next[idx] = spawned;
              agents.value = next;
            } else {
              agents.value = [spawned, ...agents.value];
            }
          }
          needsFullRefresh = true;
          continue;
        }
        if (ev.event_type === 'agent.shutdown' && ev.entity_id) {
          const deadId = ev.entity_id;
          explicitlyRemovedAgentIds.add(deadId);
          agents.value = agents.value.filter((a) => a.entity_id !== deadId);
          clawtreeSessions.value = clawtreeSessions.value.filter((c) => c.entity_id !== deadId);
          entities.value = entities.value.filter((e) => e.id !== deadId);
          setAgentActivity(deadId, null);
          acknowledgeSessionNotification(deadId);
          needsFullRefresh = true;
          continue;
        }
        if (
          (ev.event_type === 'terminal.created' || ev.event_type === 'terminal.updated') &&
          ev.payload &&
          typeof ev.payload === 'object'
        ) {
          const term = (ev.payload as { terminal?: VmTerminalSession }).terminal;
          if (term && term.id) {
            upsertVmTerminalLocal(term);
          }
          continue;
        }
        if (ev.event_type === 'terminal.peer_synced') {
          void listVmTerminals(null).catch(() => {});
          continue;
        }
        if (ev.event_type === 'terminal.closed') {
          const payloadId =
            ev.payload && typeof ev.payload === 'object'
              ? (ev.payload as { id?: string }).id
              : undefined;
          const closedId = payloadId || ev.entity_id;
          if (closedId) {
            removeVmTerminalLocal(closedId);
          }
          continue;
        }
        if (
          ev.event_type === 'agent.status_changed' &&
          ev.entity_id &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'status' in ev.payload
        ) {
          const payloadObj = ev.payload as Record<string, unknown>;
          const nextSt = String(payloadObj.status);
          const ag = agents.value.find((a) => a.entity_id === ev.entity_id);
          if (ag) ag.status = nextSt as AgentSessionSpec['status'];
          const ct = clawtreeSessions.value.find(
            (c) => c.entity_id === ev.entity_id || c.name === ag?.clawtree_session
          );
          if (ct) {
            ct.status =
              nextSt === 'working' || nextSt === 'provisioning'
                ? 'working'
                : nextSt === 'waiting_on_subagents'
                  ? 'waiting_on_subagents'
                  : nextSt === 'needs_input' || nextSt === 'error'
                    ? 'needs_input'
                    : 'idle';
          }
          if (nextSt !== 'working' && nextSt !== 'provisioning') {
            setAgentActivity(ev.entity_id, null);
          } else if ('activity' in payloadObj) {
            setAgentActivity(
              ev.entity_id,
              (payloadObj.activity as AgentActivityInfo | null | undefined) ?? null
            );
          }
          // Only trigger a full refresh if this agent wasn't already in local state
          if (!ag) needsFullRefresh = true;
          continue;
        }
        if (
          ev.event_type === 'agent.auto_recovered' &&
          ev.entity_id &&
          ev.payload &&
          typeof ev.payload === 'object'
        ) {
          const ag = agents.value.find((a) => a.entity_id === ev.entity_id);
          if (ag && (ag.status === 'degraded' || ag.status === 'error')) {
            ag.status = 'idle';
          }
          const payload = ev.payload as { reason?: string; attempt?: number };
          const label = ag?.name || ev.entity_id;
          const detail = payload.reason
            ? `Resumed automatically after ${payload.reason.replace(/_/g, ' ')}`
            : 'Session resumed automatically';
          addToast('info', `Recovered ${label}`, detail);
          needsFullRefresh = true;
          continue;
        }
        if (ev.event_type === 'agent.cli_restarted' && ev.entity_id) {
          const ag = agents.value.find((a) => a.entity_id === ev.entity_id);
          const payload = (ev.payload ?? {}) as { message?: string };
          addToast(
            'info',
            `Restarted ${ag?.name || ev.entity_id}`,
            payload.message || 'Moved onto the updated Claude Code; conversation resumed.'
          );
          continue;
        }
        if (
          ev.event_type === 'agent.crash_loop' &&
          ev.entity_id &&
          ev.payload &&
          typeof ev.payload === 'object'
        ) {
          const ag = agents.value.find((a) => a.entity_id === ev.entity_id);
          if (ag) ag.status = 'degraded';
          const label = ag?.name || ev.entity_id;
          addToast(
            'danger',
            `${label} paused after repeated crashes`,
            'Open the session and click Recover Session to reset and retry.'
          );
          needsFullRefresh = true;
          continue;
        }
        if (
          ev.event_type === 'agent.updated' &&
          ev.entity_id &&
          ev.payload &&
          typeof ev.payload === 'object'
        ) {
          const payload = ev.payload as {
            name?: string;
            permission_mode?: string | null;
            model?: string | null;
            effort?: string | null;
            agent?: AgentSessionSpec;
          };
          const nextName =
            typeof payload.name === 'string'
              ? payload.name
              : typeof payload.agent?.name === 'string'
                ? payload.agent.name
                : null;
          const ag = agents.value.find((a) => a.entity_id === ev.entity_id);
          if (nextName) {
            if (ag) ag.name = nextName;
            const ct = clawtreeSessions.value.find(
              (c) => c.entity_id === ev.entity_id || c.name === ag?.clawtree_session
            );
            if (ct) ct.nickname = nextName;
            const ent = entities.value.find((e) => e.id === ev.entity_id);
            if (ent) ent.name = nextName;
          }
          if (ag && payload.agent) {
            ag.model = payload.agent.model ?? null;
            ag.effort = payload.agent.effort ?? null;
            if (payload.agent.permission_mode !== undefined) {
              ag.permission_mode = payload.agent.permission_mode;
            }
            if (typeof payload.agent.yolo === 'boolean') {
              ag.yolo = payload.agent.yolo;
            }
          } else if (ag) {
            if ('model' in payload) ag.model = payload.model ?? null;
            if ('effort' in payload) ag.effort = payload.effort ?? null;
            if ('permission_mode' in payload) {
              ag.permission_mode = payload.permission_mode ?? null;
              ag.yolo = payload.permission_mode === 'yolo';
            }
          }
          if (!ag) needsFullRefresh = true;
          continue;
        }
        if (
          ev.event_type === 'agent.goal_updated' &&
          ev.entity_id &&
          ev.payload &&
          typeof ev.payload === 'object'
        ) {
          const payload = ev.payload as { goal?: AgentGoalState | null };
          const ag = agents.value.find((a) => a.entity_id === ev.entity_id);
          if (ag && 'goal' in payload) {
            ag.active_goal = payload.goal ?? null;
          }
          if (!ag) needsFullRefresh = true;
          continue;
        }
        if (
          ev.event_type === 'notes.file_updated' ||
          ev.event_type === 'notes.tree_changed'
        ) {
          const payloadObj =
            ev.payload && typeof ev.payload === 'object'
              ? (ev.payload as Record<string, unknown>)
              : {};
          const detail = {
            kind: ev.event_type === 'notes.tree_changed' ? 'tree_changed' : 'file_updated',
            eventType: ev.event_type,
            project_id: ev.project_id ?? null,
            projectId: ev.project_id ?? null,
            rel_path:
              typeof payloadObj.rel_path === 'string'
                ? payloadObj.rel_path
                : typeof payloadObj.path === 'string'
                  ? payloadObj.path
                  : undefined,
            from_path:
              ev.event_type === 'notes.tree_changed' && typeof payloadObj.path === 'string'
                ? payloadObj.path
                : undefined,
            to_path:
              typeof payloadObj.dest_path === 'string' ? payloadObj.dest_path : undefined,
            payload: payloadObj,
            seq: ev.seq,
          };
          if (isClientCloudNotesActive.value) {
            // An agent on a connected daemon updated a note via MCP in the cloud vault;
            // pull the fresh cloud snapshot into our client vault before refreshing views.
            void syncFromGoogleDrive(true).then(() => {
              if (typeof window !== 'undefined') {
                window.dispatchEvent(new CustomEvent('ae-notes-updated', { detail }));
              }
            });
          } else if (typeof window !== 'undefined') {
            window.dispatchEvent(new CustomEvent('ae-notes-updated', { detail }));
          }
          continue;
        }
        if (ev.event_type === 'specflow.state_updated') {
          const payloadObj =
            ev.payload && typeof ev.payload === 'object'
              ? (ev.payload as Record<string, unknown>)
              : {};
          const detail = {
            project_id: ev.project_id ?? null,
            projectId: ev.project_id ?? null,
            revision: typeof payloadObj.revision === 'number' ? payloadObj.revision : undefined,
            payload: payloadObj,
            seq: ev.seq,
          };
          if (isClientCloudNotesActive.value) {
            void syncFromGoogleDrive(true).then(() => {
              if (typeof window !== 'undefined') {
                window.dispatchEvent(new CustomEvent('ae-specflow-updated', { detail }));
              }
            });
          } else if (typeof window !== 'undefined') {
            window.dispatchEvent(new CustomEvent('ae-specflow-updated', { detail }));
          }
          continue;
        }
        if (ev.event_type === 'agent.transcript_updated') {
          const payload =
            ev.payload && typeof ev.payload === 'object'
              ? (ev.payload as {
                  agent_id?: string;
                  streaming?: boolean;
                  activity?: AgentActivityInfo | null;
                })
              : {};
          const targetAgentId = ev.entity_id || payload.agent_id;
          if (targetAgentId) {
            if (payload.streaming === false) {
              setAgentActivity(targetAgentId, null);
            } else if ('activity' in payload) {
              setAgentActivity(targetAgentId, payload.activity ?? null);
            }
            transcriptVersions.value = {
              ...transcriptVersions.value,
              [targetAgentId]: (transcriptVersions.value[targetAgentId] ?? 0) + 1,
            };
            if (typeof window !== 'undefined') {
              window.dispatchEvent(
                new CustomEvent('ae-agent-transcript-updated', {
                  detail: {
                    agentId: targetAgentId,
                    streaming: Boolean(payload.streaming),
                    seq: ev.seq,
                  },
                })
              );
            }
          }
          continue;
        }
        // Events already applied in-place below do not need a 25-request full refresh sweep.
        const handledInPlace =
          ev.event_type === 'agent.queue_updated' ||
          ev.event_type === 'approval.created' ||
          ev.event_type === 'approval.updated' ||
          ev.event_type === 'agent.interactive_prompt' ||
          ev.event_type === 'agent.approval_responded' ||
          ev.event_type === 'agent.interactive_prompt_cleared' ||
          ev.event_type === 'agent.prompted';
        if (!handledInPlace) {
          needsFullRefresh = true;
        }
        if (
          ev.event_type === 'agent.queue_updated' &&
          ev.entity_id &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'items' in ev.payload
        ) {
          const items = (ev.payload as { items?: QueuedPromptItem[] }).items ?? [];
          setAgentQueue(ev.entity_id, items, { serverSeq: ev.seq });
        }
        if (
          (ev.event_type === 'approval.created' || ev.event_type === 'approval.updated') &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'id' in ev.payload &&
          'status' in ev.payload
        ) {
          upsertApprovalLocal(ev.payload as unknown as ApprovalItem);
        }
        if (ev.event_type === 'agent.interactive_prompt' && ev.entity_id) {
          markLivePromptSighted(ev.entity_id, true);
        } else if (
          (ev.event_type === 'agent.approval_responded' ||
            ev.event_type === 'agent.interactive_prompt_cleared' ||
            ev.event_type === 'agent.prompted') &&
          ev.entity_id
        ) {
          markLivePromptSighted(ev.entity_id, false);
        }
        if (
          ev.event_type === 'infra.health_changed' &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'infra_id' in ev.payload &&
          'health' in ev.payload
        ) {
          const p = ev.payload as {
            infra_id: string;
            name?: string;
            health: ManagedInfraSpec['health'];
            version?: string | null;
            peer_reconnected?: boolean;
            update_state?: string | null;
            update_message?: string | null;
            update_started_at?: string | null;
          };
          const inf = managedInfras.value.find((m) => m.id === p.infra_id);
          const wasNotHealthy = Boolean(inf && inf.health !== 'healthy');
          const nextVer = typeof p.version === 'string' && p.version.trim() ? p.version.trim() : null;
          const versionChanged = Boolean(inf && nextVer && inf.version !== nextVer);
          if (inf && !isInfraReachableLocally(inf)) {
            inf.health = p.health;
            if (nextVer) {
              inf.version = nextVer;
            }
            if (isActiveUpdateJobState(p.update_state)) {
              const nextMeta: Record<string, string> = {
                ...(inf.metadata ?? {}),
                update_state: String(p.update_state),
                update_started_at: p.update_started_at || inf.metadata?.update_started_at || new Date().toISOString(),
              };
              if (p.update_message) nextMeta.update_message = p.update_message;
              inf.metadata = nextMeta;
            } else if (
              p.health === 'healthy' &&
              isActiveUpdateJobState(inf.metadata?.update_state) &&
              (versionChanged || p.peer_reconnected || p.update_state === null)
            ) {
              const nextMeta = { ...inf.metadata };
              delete nextMeta.update_state;
              delete nextMeta.update_started_at;
              delete nextMeta.update_message;
              delete nextMeta.update_target_version;
              inf.metadata = nextMeta;
            }
          }
          if (p.health === 'healthy' && (wasNotHealthy || p.peer_reconnected || versionChanged)) {
            void listVmTerminals(null).catch(() => {});
            scheduleRefresh();
          }
        }
        if (
          ev.event_type === 'infra.update_state_changed' &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'infra_id' in ev.payload
        ) {
          const p = ev.payload as {
            infra_id: string;
            health?: ManagedInfraSpec['health'];
            version?: string | null;
            updating?: boolean;
            update_state?: string | null;
            update_message?: string | null;
            update_target_version?: string | null;
            update_started_at?: string | null;
          };
          const inf = managedInfras.value.find((m) => m.id === p.infra_id);
          if (inf && !isInfraReachableLocally(inf)) {
            if (p.health) inf.health = p.health;
            if (typeof p.version === 'string' && p.version.trim()) inf.version = p.version.trim();
            const nextMeta: Record<string, string> = { ...(inf.metadata ?? {}) };
            if (p.updating && isActiveUpdateJobState(p.update_state)) {
              nextMeta.update_state = String(p.update_state);
              nextMeta.update_started_at = p.update_started_at || new Date().toISOString();
              if (p.update_message) nextMeta.update_message = p.update_message;
              else delete nextMeta.update_message;
              if (p.update_target_version) nextMeta.update_target_version = p.update_target_version;
              else delete nextMeta.update_target_version;
            } else {
              delete nextMeta.update_state;
              delete nextMeta.update_started_at;
              delete nextMeta.update_message;
              delete nextMeta.update_target_version;
            }
            inf.metadata = nextMeta;
          }
        }
        if (
          ev.event_type === 'system.update_state_changed' &&
          ev.payload &&
          typeof ev.payload === 'object'
        ) {
          const p = ev.payload as {
            updating?: boolean;
            update_state?: string | null;
            update_message?: string | null;
            update_target_version?: string | null;
            update_started_at?: string | null;
          };
          applyLocalDaemonUpdateSignal(p);
        }
        if (
          ev.event_type === 'infra.auto_update_triggered' &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'infra_id' in ev.payload
        ) {
          const p = ev.payload as { infra_id: string };
          const inf = managedInfras.value.find((m) => m.id === p.infra_id);
          if (inf && !isInfraReachableLocally(inf)) {
            inf.metadata = {
              ...(inf.metadata ?? {}),
              update_state: 'updating',
              update_started_at: new Date().toISOString(),
            };
          }
        }
        if (
          ev.event_type === 'integration.auth_expired' &&
          ev.payload &&
          typeof ev.payload === 'object' &&
          'integration_id' in ev.payload
        ) {
          const p = ev.payload as {
            integration_id: string;
            name?: string;
            provider?: string;
            reason?: string;
          };
          const intg = integrations.value.find((i) => i.id === p.integration_id);
          if (intg) {
            intg.status = 'expired';
            intg.metadata = { ...(intg.metadata ?? {}), auth_expired: 'true' };
            if (p.reason) intg.last_error = p.reason;
          }
          const title = `${p.name || p.provider || 'Integration'} login expired`;
          const detail = p.reason || 'Open Integrations to sign in again.';
          addToast('warning', title, detail);
          if (isAndroidNativeApp()) {
            triggerHaptic('warning');
            sendMobileNotification(title, detail, 'agents', `auth-expired-${p.integration_id}`);
          }
        }
        if (ev.event_type === 'account.session_expired' || ev.event_type === 'account.profile_updated') {
          void refreshAccountProfile();
          void refreshStorageStatus();
        }
        if (ev.event_type === 'account.oauth_completed') {
          lastOAuthError.value = null;
          syncAuthExpired.value = false;
          cloudSyncAuthExpired.value = false;
          resetCloudRefreshOutcome();
          void refreshAccountProfile();
          void refreshStorageStatus();
          const p = (ev.payload ?? {}) as {
            provider?: string;
            email?: string;
            display_name?: string;
            google_drive_sync?: string | null;
          };
          addToast(
            'success',
            `Signed in with ${p.provider || 'OAuth'}`,
            p.google_drive_sync || p.email || p.display_name || undefined
          );
        }
        if (ev.event_type === 'storage.synced') {
          void refreshStorageStatus();
        }
        if (ev.event_type === 'account.oauth_failed') {
          const p = (ev.payload ?? {}) as { provider?: string; error?: string };
          lastOAuthError.value = p.error || 'OAuth sign-in failed';
          addToast('danger', `${p.provider || 'OAuth'} sign-in failed`, lastOAuthError.value);
        }
        if (ev.event_type === 'browser.tab_opened') {
          const p = (ev.payload ?? {}) as { tab?: BrowserPreviewTab; focus?: boolean };
          if (p.tab?.id) {
            upsertBrowserTabLocal(p.tab);
            if (p.focus !== false) {
              pendingFocusBrowserTabId.value = p.tab.id;
            }
            if (fromLive) {
              addToast('info', `Browser preview: ${p.tab.title}`, p.tab.url);
            }
          }
        }
        if (ev.event_type === 'browser.tab_reloaded') {
          const p = (ev.payload ?? {}) as { tab?: BrowserPreviewTab };
          if (p.tab?.id) {
            upsertBrowserTabLocal(p.tab);
          }
        }
        if (ev.event_type === 'browser.tab_closed') {
          const p = (ev.payload ?? {}) as { tab_id?: string };
          if (p.tab_id) {
            browserTabs.value = browserTabs.value.filter((t) => t.id !== p.tab_id);
            if (pendingFocusBrowserTabId.value === p.tab_id) {
              pendingFocusBrowserTabId.value = null;
            }
          }
        }
        if (ev.event_type === 'project.deleted') {
          const p = (ev.payload ?? {}) as { project_id?: string };
          const pid = p.project_id ?? ev.project_id ?? null;
          if (pid) {
            explicitlyDeletedProjectIds.add(pid);
            pruneLocalProjectState(pid, true);
          }
          needsFullRefresh = true;
        }
        if (ev.event_type === 'project.resources_closed') {
          const p = (ev.payload ?? {}) as { project_id?: string };
          const pid = p.project_id ?? ev.project_id ?? null;
          if (pid) {
            pruneLocalProjectState(pid, false);
          }
          needsFullRefresh = true;
        }
      }
      if (needsFullRefresh && (fromLive || events.length > 0)) {
        const recentlyRefreshed = Date.now() - lastFullRefreshCompletedAt < 3_000;
        if (fromLive || !recentlyRefreshed) {
          scheduleRefresh();
        }
        scheduleOfflineSnapshotSave();
      }
    },
    onAcks: (acks) => {
      for (const ack of acks) {
        if (ack.ok && ack.command_id) {
          recordAckedCommandId(ack.command_id);
        }
        if (!ack.ok) {
          if (typeof window !== 'undefined') {
            window.dispatchEvent(
              new CustomEvent('ae-command-ack-failed', {
                detail: {
                  commandId: ack.command_id,
                  error: ack.error ?? 'Command rejected by server',
                },
              })
            );
          }
          addToast(
            'danger',
            `Command ${ack.command_id.slice(0, 8)} failed`,
            ack.error ?? 'See Outbox drawer for details'
          );
          continue;
        }
        if (ack.result && typeof ack.result === 'object') {
          if ('entity_id' in ack.result && 'runtime' in ack.result) {
            const spawned = ack.result as unknown as AgentSessionSpec;
            if (spawned.entity_id && !agents.value.some((a) => a.entity_id === spawned.entity_id)) {
              agents.value = [spawned, ...agents.value];
            }
          }
          const res = ack.result as {
            agent_id?: string;
            queued?: boolean;
            items?: QueuedPromptItem[];
            prompt?: string;
          };
          if (res.agent_id && Array.isArray(res.items)) {
            setAgentQueue(res.agent_id, res.items, { serverSeq: ack.event_seq ?? undefined });
          } else if (res.agent_id && !res.queued && typeof res.prompt === 'string') {
            const norm = res.prompt
              .replace(/^\[Attached image:[^\]]*\]\s*$/gm, '')
              .trim()
              .replace(/\s+/g, ' ');
            const cur = agentQueues.value[res.agent_id];
            if (cur && cur.length > 0) {
              const filtered = cur.filter(
                (q) =>
                  !(
                    q.id.startsWith('opt-q-') &&
                    q.prompt
                      .replace(/^\[Attached image:[^\]]*\]\s*$/gm, '')
                      .trim()
                      .replace(/\s+/g, ' ') === norm
                  )
              );
              if (filtered.length !== cur.length) {
                setAgentQueue(res.agent_id, filtered, { serverSeq: ack.event_seq ?? undefined });
              }
            }
          }
        }
      }
      scheduleRefresh();
    },
    onCursorReset: () => {
      resetQueueSyncWatermarks();
    },
  });

  watch(
    () => settings.simulatedOffline,
    (isSimOffline) => {
      syncEngine.handleSimulatedOfflineChange(isSimOffline);
    }
  );

  watch(
    () => settings.serverUrl,
    (nextUrl) => {
      if (!watchersArmed) return;
      resetQueueSyncWatermarks();
      durableStorage.setActiveServerKey(nextUrl);
      if (settings.setupComplete && nextUrl) {
        void durableStorage
          .saveMobileConnectionBackup({
            setupComplete: true,
            serverUrl: nextUrl,
            activeProjectId: settings.activeProjectId,
            clientId: settings.clientId,
            savedAt: new Date().toISOString(),
          })
          .catch(() => {});
      }
      if (!settings.simulatedOffline) {
        syncAuthExpired.value = false;
        syncEngine.handleResume(true);
        void refreshAll(true);
      }
    }
  );

  watch(
    () => settings.authToken,
    (nextToken, prevToken) => {
      if (!watchersArmed) return;
      if (nextToken === prevToken) return;
      void syncEmbeddedMobileAuthToken();
      // Complete no-op on localhost: loopback core does not use remote bearer tokens, so OIDC
      // token refreshes must NEVER abort in-flight sync or restart SSE on 127.0.0.1.
      if (isLocalhostUrl(settings.serverUrl)) return;
      if (!settings.simulatedOffline) {
        const wasExpired = syncAuthExpired.value;
        syncAuthExpired.value = false;
        // Update auth headers in place without aborting in-flight `/api/v1/sync` or demoting outbox!
        syncEngine.onAuthTokenRotated();
        if (wasExpired) {
          void refreshAll(true);
        }
      }
    }
  );

  watch(
    () => cloudSession.value?.idToken,
    () => {
      void syncEmbeddedMobileAuthToken();
    }
  );

  let lastResumeProfileCheckAt = 0;

  function handleForegroundResume() {
    lastForegroundResumeAt = Date.now();
    if (settings.simulatedOffline) return;
    if (cloudSession.value) {
      void checkCloudSessionHealth(false).catch(() => null);
    }
    if (isAndroidNativeApp() && isTauriRuntime() && isLocalhostUrl(settings.serverUrl)) {
      void ensureEmbeddedCore()
        .then((st) => {
          if (st) recordEmbeddedCoreStatus(st);
        })
        .catch(() => null);
      void syncEmbeddedMobileAuthToken();
    }
    syncEngine.handleResume(false);
    // Refresh account/storage status on wake (throttled to 30s) so a daemon-side Google token
    // that expired while the window was minimized/asleep triggers re-auth promptly.
    const now = Date.now();
    if (
      now - lastResumeProfileCheckAt > 30_000 &&
      (accountProfile.value?.linked_accounts?.some((a) => a.provider !== 'local') ||
        storageStatus.value?.config.backend === 'google_drive')
    ) {
      lastResumeProfileCheckAt = now;
      void refreshAccountProfile().catch(() => null);
      void refreshStorageStatus().catch(() => null);
    }
  }

  function skipBootScreen() {
    bootProgress.value = 100;
    bootStatus.value = 'Continuing offline';
    initialSyncDone.value = true;
  }

  function withTimeout<T>(promise: Promise<T>, ms: number, fallback: T): Promise<T> {
    let tid: ReturnType<typeof setTimeout> | null = null;
    const timer = new Promise<T>((resolve) => {
      tid = setTimeout(() => resolve(fallback), ms);
    });
    return Promise.race([promise, timer]).finally(() => {
      if (tid) clearTimeout(tid);
    });
  }

  function pickPrimaryAgentIdForActiveProject(): string | null {
    const pid = activeProject.value?.id ?? null;
    const candidates = agents.value.filter((a) => !pid || a.project_id === pid);
    if (candidates.length === 0) return null;
    const statusRank = (s: string) => {
      if (s === 'needs_input') return 0;
      if (s === 'working' || s === 'provisioning') return 1;
      if (s === 'waiting_on_subagents') return 2;
      return 3;
    };
    const sorted = [...candidates].sort((a, b) => {
      const aOrch = isOrchestratorRole(a.role);
      const bOrch = isOrchestratorRole(b.role);
      if (aOrch !== bOrch) return aOrch ? -1 : 1;
      const aCt = clawtreeSessions.value.find((c) => c.entity_id === a.entity_id);
      const bCt = clawtreeSessions.value.find((c) => c.entity_id === b.entity_id);
      return statusRank(aCt?.status ?? a.status) - statusRank(bCt?.status ?? b.status);
    });
    return sorted[0]?.entity_id ?? null;
  }

  async function prefetchActiveSessionTranscript(timeoutMs = 2600): Promise<void> {
    const agentId = pickPrimaryAgentIdForActiveProject();
    if (!agentId || settings.simulatedOffline) return;
    const controller = new AbortController();
    const tid = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const startQueueSeq = getQueueMutationSeq(agentId);
      const initialLimit = isAndroidNativeApp() ? 45 : 75;
      const data = await api.getAgentTranscript(agentId, {
        limit: initialLimit,
        signal: controller.signal,
      });
      const msgs = data.messages ?? [];
      const existingPre = prefetchedTranscripts.value[agentId];
      const mergedSnap = mergeTranscriptSnapshotForPersistence(
        existingPre
          ? {
              source: existingPre.source ?? null,
              messages: existingPre.messages,
              fingerprint: `${existingPre.source ?? 'none'}:${existingPre.messages.length}`,
              totalCount: existingPre.totalCount,
              startIndex: existingPre.startIndex,
              hasMore: existingPre.hasMore,
            }
          : null,
        {
          source: data.source ?? null,
          messages: msgs,
          fingerprint: `${data.source ?? 'none'}:${msgs.length}`,
          totalCount: data.total_count ?? msgs.length,
          startIndex: data.start_index ?? 0,
          hasMore: Boolean(data.has_more),
        }
      );
      prefetchedTranscripts.value = {
        ...prefetchedTranscripts.value,
        [agentId]: {
          source: mergedSnap.source ?? undefined,
          messages: mergedSnap.messages as typeof msgs,
          totalCount: mergedSnap.totalCount ?? mergedSnap.messages.length,
          startIndex: mergedSnap.startIndex ?? 0,
          hasMore: Boolean(mergedSnap.hasMore),
          partial: Boolean(data.partial) && (mergedSnap.startIndex ?? 0) === 0,
          queued_prompts: data.queued_prompts,
          status: data.status,
        },
      };
      void durableStorage.saveTranscriptSnapshot(agentId, {
        source: mergedSnap.source ?? null,
        messages: mergedSnap.messages,
        fingerprint: mergedSnap.fingerprint,
        totalCount: mergedSnap.totalCount,
        startIndex: mergedSnap.startIndex,
        hasMore: mergedSnap.hasMore,
      });
      if (
        Array.isArray(data.queued_prompts) &&
        shouldApplyTranscriptQueueSnapshot(startQueueSeq, getQueueMutationSeq(agentId))
      ) {
        setAgentQueue(agentId, data.queued_prompts, { serverSeq: data.queue_seq });
      }
    } catch {
      // Best-effort boot warm-up; WorkView will retry cleanly with its session loader
    } finally {
      clearTimeout(tid);
    }
  }

  let warmingCrossProjectTranscripts = false;
  /**
   * Low-concurrency background warmer for mobile subway-tunnel readiness: caches the latest
   * 30 messages for the 24 most recently active agent sessions ACROSS ALL projects (merging
   * non-destructively with any fuller cached history already in IndexedDB).
   */
  async function warmCrossProjectTranscriptsForOffline(): Promise<void> {
    if (warmingCrossProjectTranscripts || settings.simulatedOffline) return;
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return;
    warmingCrossProjectTranscripts = true;
    try {
      const recentAgents = [...agents.value]
        .sort((a, b) => (b.updated_at ?? '').localeCompare(a.updated_at ?? ''))
        .slice(0, 24);
      const batchSize = 3;
      for (let i = 0; i < recentAgents.length; i += batchSize) {
        if (
          settings.simulatedOffline ||
          (typeof navigator !== 'undefined' && navigator.onLine === false) ||
          (typeof document !== 'undefined' && document.hidden)
        ) {
          break;
        }
        const batch = recentAgents.slice(i, i + batchSize);
        await Promise.all(
          batch.map(async (ag) => {
            try {
              const data = await api.getAgentTranscript(ag.entity_id, { limit: 30 });
              const msgs = data.messages ?? [];
              if (msgs.length === 0) return;
              const existing = prefetchedTranscripts.value[ag.entity_id];
              const mergedSnap = mergeTranscriptSnapshotForPersistence(
                existing
                  ? {
                      source: existing.source ?? null,
                      messages: existing.messages,
                      fingerprint: `${existing.source ?? 'none'}:${existing.messages.length}`,
                      totalCount: existing.totalCount,
                      startIndex: existing.startIndex,
                      hasMore: existing.hasMore,
                    }
                  : null,
                {
                  source: data.source ?? null,
                  messages: msgs,
                  fingerprint: `${data.source ?? 'none'}:${msgs.length}`,
                  totalCount: data.total_count ?? msgs.length,
                  startIndex: data.start_index ?? 0,
                  hasMore: Boolean(data.has_more),
                }
              );
              prefetchedTranscripts.value = {
                ...prefetchedTranscripts.value,
                [ag.entity_id]: {
                  source: mergedSnap.source ?? undefined,
                  messages: mergedSnap.messages as typeof msgs,
                  totalCount: mergedSnap.totalCount ?? mergedSnap.messages.length,
                  startIndex: mergedSnap.startIndex ?? 0,
                  hasMore: Boolean(mergedSnap.hasMore),
                  partial: Boolean(data.partial) && (mergedSnap.startIndex ?? 0) === 0,
                  queued_prompts: data.queued_prompts,
                  status: data.status,
                },
              };
              await durableStorage.saveTranscriptSnapshot(ag.entity_id, {
                source: mergedSnap.source ?? null,
                messages: mergedSnap.messages,
                fingerprint: mergedSnap.fingerprint,
                totalCount: mergedSnap.totalCount,
                startIndex: mergedSnap.startIndex,
                hasMore: mergedSnap.hasMore,
              });
            } catch {
              // Best-effort offline warm-up
            }
          })
        );
      }
    } finally {
      warmingCrossProjectTranscripts = false;
    }
  }

  let remainingTranscriptsHydrationStarted = false;
  function hydrateRemainingTranscriptsLazily(serverUrl: string) {
    if (remainingTranscriptsHydrationStarted) return;
    remainingTranscriptsHydrationStarted = true;
    setTimeout(() => {
      void durableStorage
        .loadAllTranscriptSnapshots(serverUrl)
        .then((allSnaps) => {
          if (!allSnaps || Object.keys(allSnaps).length === 0) return;
          let added = false;
          const next = { ...prefetchedTranscripts.value };
          for (const [agentId, snap] of Object.entries(allSnaps)) {
            if (!next[agentId] && Array.isArray(snap.messages)) {
              next[agentId] = {
                source: snap.source ?? undefined,
                messages: snap.messages as typeof next[string]['messages'],
                totalCount: snap.totalCount ?? snap.messages.length,
                startIndex: snap.startIndex ?? 0,
                hasMore: Boolean(snap.hasMore),
              };
              added = true;
            }
          }
          if (added) {
            prefetchedTranscripts.value = next;
          }
        })
        .catch(() => {});
    }, 0);
  }

  let initialized = false;
  async function init() {
    if (initialized) {
      initialSyncDone.value = true;
      return;
    }
    initialized = true;
    bootProgress.value = 18;
    bootStatus.value = 'Restoring local state…';

    try {
      durableStorage.setActiveServerKey(settings.serverUrl);
      void durableStorage.requestPersistentStorage();
      if (settings.setupComplete && settings.serverUrl) {
        void durableStorage
          .saveMobileConnectionBackup({
            setupComplete: true,
            serverUrl: settings.serverUrl,
            activeProjectId: settings.activeProjectId,
            clientId: settings.clientId,
            savedAt: new Date().toISOString(),
          })
          .catch(() => {});
      }
      platform.value = await getPlatformInfo();

      // Unified Always-Local Core Architecture:
      // - Desktop Tauri always connects to its own local core (`127.0.0.1:8420`), unless an
      //   explicit developer/branch remote override is set.
      // - Android Tauri starts its in-process embedded client-only core on loopback and connects
      //   to it immediately (sub-5ms), eliminating the "choose your core daemon" step while
      //   preserving any previously-configured remote machine (e.g. homelab) as a peer infra.
      if (isTauriRuntime()) {
        const isAndroid = isAndroidNativeApp();
        let embeddedUrl: string | null = null;
        if (isAndroid) {
          bootStatus.value = 'Starting embedded core…';
          const embeddedStatus = await withTimeout(
            ensureEmbeddedCore().catch(() => null),
            4000,
            null
          );
          if (embeddedStatus?.running && embeddedStatus.url) {
            embeddedUrl = embeddedStatus.url;
            recordEmbeddedCoreStatus(embeddedStatus);
            daemonClientOnly.value = embeddedStatus.client_only;
            canHostLocalSessions.value = embeddedStatus.can_host_local_sessions;
          } else {
            daemonClientOnly.value = true;
            canHostLocalSessions.value = false;
          }
        }
        const allowRemoteOverride =
          typeof localStorage !== 'undefined' &&
          localStorage.getItem('mdt_allow_remote_core_override') === '1';
        const binding = resolveManagedCoreBinding({
          isTauri: true,
          isAndroid,
          currentServerUrl: settings.serverUrl,
          embeddedCoreUrl: embeddedUrl,
          allowRemoteOverride,
        });
        if (binding.migratedRemoteUrl) {
          pendingMigratedRemoteUrl = binding.migratedRemoteUrl;
          // Clear any legacy `remote_server_url` stored in daemon_supervisor.json so Desktop
          // supervises and auto-starts its own local core (`127.0.0.1:8420`) cleanly on upgrade.
          if (!isAndroid) {
            void setDaemonBackend({ remote_server_url: '' }).catch(() => null);
          }
        }
        if (binding.serverUrl && binding.serverUrl !== settings.serverUrl) {
          settings.setServerUrl(binding.serverUrl);
          durableStorage.setActiveServerKey(binding.serverUrl);
        }
        daemonClientOnly.value = binding.clientOnly;
        canHostLocalSessions.value = binding.canHostLocalSessions;
        if (isAndroid) {
          void syncEmbeddedMobileAuthToken();
        }
      }

      // Hydrate sync metadata, workspace snapshot, and auth sessions WITHOUT blocking boot on
      // scanning up to 80 cached transcripts from IndexedDB (we load ONLY the active session below).
      const [cached, offlineSnap, restoredCloud] = await Promise.all([
        syncEngine.hydrate(),
        durableStorage.loadWorkspaceSnapshot(settings.serverUrl).catch(() => null),
        hydrateAuthSessionsFromDurableStorage().catch(() => null),
      ]);
      if (!cloudSession.value && restoredCloud) {
        cloudSession.value = restoredCloud;
      }
      mergeEvents(cached);

      // Hydrate full durable workspace snapshot (projects, sessions, approvals, tasks, infras, hosts)
      // so cold-starting completely offline in a subway tunnel immediately shows your full workspace!
      if (offlineSnap) {
        if (offlineSnap.serverUrl) lastConnectedServerUrl.value = offlineSnap.serverUrl;
        if (offlineSnap.connectedInfraId !== undefined) {
          lastConnectedInfraId.value = offlineSnap.connectedInfraId;
        }
        if (offlineSnap.overview) overview.value = offlineSnap.overview as DashboardOverview;
        if (Array.isArray(offlineSnap.projects) && offlineSnap.projects.length > 0) {
          projects.value = offlineSnap.projects as typeof projects.value;
        }
        if (Array.isArray(offlineSnap.tasks)) tasks.value = offlineSnap.tasks as TaskItem[];
        if (Array.isArray(offlineSnap.agents)) agents.value = offlineSnap.agents as AgentSessionSpec[];
        if (Array.isArray(offlineSnap.entities)) entities.value = offlineSnap.entities as Entity[];
        if (Array.isArray(offlineSnap.approvals)) approvals.value = offlineSnap.approvals as ApprovalItem[];
        if (Array.isArray(offlineSnap.clawtreeSessions)) {
          clawtreeSessions.value = offlineSnap.clawtreeSessions as ClawtreeSession[];
        }
        if (Array.isArray(offlineSnap.managedInfras) && offlineSnap.managedInfras.length > 0) {
          managedInfras.value = offlineSnap.managedInfras as ManagedInfraSpec[];
        }
        if (Array.isArray(offlineSnap.hosts) && offlineSnap.hosts.length > 0) {
          hosts.value = offlineSnap.hosts as HostSpec[];
        }
        if (offlineSnap.localInfra) {
          localInfra.value = offlineSnap.localInfra as LocalInfraStatusResponse;
        }
        if (Array.isArray(offlineSnap.integrations)) {
          integrations.value = offlineSnap.integrations as ProviderIntegration[];
        }
        if (Array.isArray(offlineSnap.vmTerminals) && offlineSnap.vmTerminals.length > 0) {
          vmTerminals.value = offlineSnap.vmTerminals as VmTerminalSession[];
        }
        if (offlineSnap.agentQueues && typeof offlineSnap.agentQueues === 'object') {
          const hydratedQueues: Record<string, QueuedPromptItem[]> = {};
          for (const [aid, items] of Object.entries(offlineSnap.agentQueues)) {
            if (Array.isArray(items) && items.length > 0) {
              hydratedQueues[aid] = items as QueuedPromptItem[];
            }
          }
          if (Object.keys(hydratedQueues).length > 0) {
            agentQueues.value = hydratedQueues;
          }
        }
      }

      // Restore valid device session access token if active for current serverUrl
      const restoredDevSess = loadDeviceSessionWithSiblings(settings.serverUrl);
      if (restoredDevSess && restoredDevSess.accessExpiresAt > Date.now() + 60_000) {
        if (!settings.authToken || settings.authToken.startsWith('eyJ') || settings.authToken.startsWith('mdk_ds_')) {
          settings.authToken = restoredDevSess.accessToken;
        }
      }

      // Strict boot ordering: arm serverUrl & authToken watchers ONLY after Tauri core URL
      // resolution, setActiveServerKey, syncEngine.hydrate(), and loadWorkspaceSnapshot() complete!
      watchersArmed = true;

      // Lazy IndexedDB transcript hydration: synchronously load ONLY the active session's cached
      // transcript for instant first paint, then hydrate remaining transcripts after unlock.
      const lastActiveId =
        getDefaultSessionForProject(activeProject.value?.id)?.entity_id ??
        pickPrimaryAgentIdForActiveProject();
      let activeCachedTranscriptLoaded = false;
      if (lastActiveId) {
        const activeSnap = await durableStorage
          .loadTranscriptSnapshot(lastActiveId, settings.serverUrl)
          .catch(() => null);
        if (activeSnap && Array.isArray(activeSnap.messages)) {
          prefetchedTranscripts.value = {
            ...prefetchedTranscripts.value,
            [lastActiveId]: {
              source: activeSnap.source ?? undefined,
              messages: activeSnap.messages as typeof prefetchedTranscripts.value[string]['messages'],
              totalCount: activeSnap.totalCount ?? activeSnap.messages.length,
              startIndex: activeSnap.startIndex ?? 0,
              hasMore: Boolean(activeSnap.hasMore),
            },
          };
          activeCachedTranscriptLoaded = true;
        }
      }

      bootProgress.value = 38;

      const deviceOfflineNow =
        settings.simulatedOffline ||
        (typeof navigator !== 'undefined' && navigator.onLine === false);

      // Serverless-first: hydrate from cached Google Drive bundle without overwriting fresher
      // daemon `offlineSnap` projects/tasks!
      let cloudSyncPromise: Promise<unknown> | null = null;
      if (cloudSession.value) {
        const cachedBundle = loadCachedDriveBundle();
        if (cachedBundle) {
          hydrateFromCloudBundle(cachedBundle, offlineSnap?.savedAt);
        }
        if (!deviceOfflineNow) {
          cloudSyncPromise = syncFromGoogleDrive(true).catch(() => {});
        }
      }

      // Only skip localhost on non-Tauri mobile web browsers (which cannot run an embedded core).
      const skipUnconfiguredMobileLocalhost = hasNoDaemonBackend.value;

      // Instant warm-boot unlock (both Android AND Desktop Tauri):
      // Once `offlineSnap` + the active session's cached transcript hydrate from IndexedDB,
      // unlock WorkView immediately and run daemon startup, token refresh, live `refreshAll(true)`,
      // and remaining transcript hydration in the background! Keep AeBootScreen only for truly
      // cold/empty first runs.
      const hasWarmLocalWorkspace =
        Boolean(offlineSnap && ((offlineSnap.projects?.length ?? 0) > 0 || (offlineSnap.agents?.length ?? 0) > 0)) ||
        activeCachedTranscriptLoaded;

      if (
        (isAndroidNativeApp() || isTauriRuntime()) &&
        hasWarmLocalWorkspace &&
        !skipUnconfiguredMobileLocalhost
      ) {
        bootProgress.value = 100;
        bootStatus.value = deviceOfflineNow ? 'Offline mode' : 'Loaded cached workspace';
        initialSyncDone.value = true;
        hydrateRemainingTranscriptsLazily(settings.serverUrl);
        if (!deviceOfflineNow) {
          void (async () => {
            const devSess = loadDeviceSessionWithSiblings(settings.serverUrl);
            const jwtExp = getJwtExpMs(settings.authToken);
            const needsBootRefresh =
              (devSess && devSess.accessExpiresAt - Date.now() < 2 * 60 * 60 * 1000) ||
              (jwtExp !== null && jwtExp - Date.now() < 10 * 60 * 1000);
            if (needsBootRefresh) {
              await withTimeout(ensureFreshSessionTokens(false).catch(() => null), 4000, null);
            }
            if (
              !settings.simulatedOffline &&
              isTauriRuntime() &&
              !isAndroidNativeApp() &&
              isLocalhostUrl(settings.serverUrl)
            ) {
              const quickProbe = await withTimeout(
                checkDaemonHealth(),
                1200,
                { ok: false, latencyMs: 1200, error: 'timeout' }
              );
              if (!quickProbe.ok) {
                await tryAutoStartDesktopLocalDaemon();
              }
            }
            syncEngine.start();
            let synced = await withTimeout(refreshAll(true, { joinInFlight: true }), 4500, false);
            if (!synced && !(isTauriRuntime() && isLocalhostUrl(settings.serverUrl))) {
              const attached = await withTimeout(tryFailoverSavedEndpoint(), 2600, false);
              if (attached) {
                synced = await withTimeout(refreshAll(true, { joinInFlight: true }), 3500, false);
              }
            }
            if (synced) {
              void prefetchActiveSessionTranscript(2500);
              if (isAndroidNativeApp()) {
                void warmCrossProjectTranscriptsForOffline();
              }
            }
          })();
        } else {
          syncEngine.start();
        }
        return;
      }

      // Proactively refresh expiring tokens before booting syncEngine so waking from
      // overnight Doze connects cleanly on the very first request instead of hitting 401.
      if (!deviceOfflineNow && !skipUnconfiguredMobileLocalhost) {
        const devSess = loadDeviceSessionWithSiblings(settings.serverUrl);
        const jwtExp = getJwtExpMs(settings.authToken);
        const needsBootRefresh =
          (devSess && devSess.accessExpiresAt - Date.now() < 2 * 60 * 60 * 1000) ||
          (jwtExp !== null && jwtExp - Date.now() < 10 * 60 * 1000);
        if (needsBootRefresh) {
          await withTimeout(ensureFreshSessionTokens(false).catch(() => null), 4000, null);
        }
      }

      if (deviceOfflineNow) {
        if (!skipUnconfiguredMobileLocalhost) {
          syncEngine.start();
        }
        bootProgress.value = 100;
        bootStatus.value = 'Offline mode';
      } else if (!skipUnconfiguredMobileLocalhost) {
        // First-install & cold-boot desktop coordination: if targeting the local daemon on
        // desktop Tauri and it isn't listening yet, start & wait for it BEFORE firing syncEngine
        // so first installs land directly in Online instead of flashing "Reconnecting to daemon…".
        if (
          !settings.simulatedOffline &&
          isTauriRuntime() &&
          !isAndroidNativeApp() &&
          isLocalhostUrl(settings.serverUrl)
        ) {
          const quickProbe = await withTimeout(
            checkDaemonHealth(),
            1200,
            { ok: false, latencyMs: 1200, error: 'timeout' }
          );
          if (!quickProbe.ok && !initialSyncDone.value) {
            bootStatus.value = 'Starting local daemon…';
            bootProgress.value = 48;
            await tryAutoStartDesktopLocalDaemon();
          }
        }

        syncEngine.start();
        if (!settings.simulatedOffline) {
          bootStatus.value = 'Syncing workspace…';
          bootProgress.value = 62;
          let synced = await withTimeout(refreshAll(true, { joinInFlight: true }), 4500, false);

          // If saved serverUrl failed (e.g., laptop/phone moved between LAN and Tailscale),
          // race known Machines & saved profiles before giving up.
          if (!synced && !initialSyncDone.value) {
            bootStatus.value = 'Finding fastest route…';
            bootProgress.value = 72;
            const attached = await withTimeout(tryFailoverSavedEndpoint(), 3200, false);
            if (attached && !initialSyncDone.value) {
              bootStatus.value = 'Syncing workspace…';
              bootProgress.value = 80;
              synced = await withTimeout(refreshAll(true, { joinInFlight: true }), 4000, false);
            }
          }

          if (synced && !initialSyncDone.value) {
            bootStatus.value = 'Loading session…';
            bootProgress.value = 88;
            await prefetchActiveSessionTranscript(2500);
          }

          bootProgress.value = 100;
          bootStatus.value = synced ? 'Workspace synced' : 'Offline mode';
        } else {
          bootProgress.value = 100;
          bootStatus.value = 'Offline mode';
        }
      } else if (!settings.simulatedOffline) {
        // Mobile web browser with Google Drive cloud session & no saved daemon URL yet:
        // race cached/synced Infras BEFORE dismissing boot screen so we don't flash empty projects!
        bootStatus.value = 'Connecting to workspace…';
        bootProgress.value = 54;
        const bearer = cloudSession.value?.idToken || settings.authToken || undefined;
        let attached = false;
        if (managedInfras.value.length > 0) {
          attached = await withTimeout(
            tryAttachReachableInfraFromBundle(managedInfras.value, bearer, true),
            2800,
            false
          );
        }
        if (!attached && cloudSyncPromise && !initialSyncDone.value) {
          bootStatus.value = 'Syncing cloud workspace…';
          bootProgress.value = 64;
          await withTimeout(cloudSyncPromise, 3200, undefined);
          if (
            !initialSyncDone.value &&
            settings.serverUrl.includes('127.0.0.1') &&
            managedInfras.value.length > 0
          ) {
            attached = await withTimeout(
              tryAttachReachableInfraFromBundle(
                managedInfras.value,
                cloudSession.value?.idToken || bearer,
                true
              ),
              2400,
              false
            );
          }
        }
        if ((attached || !settings.serverUrl.includes('127.0.0.1')) && !initialSyncDone.value) {
          bootStatus.value = 'Syncing workspace…';
          bootProgress.value = 78;
          const synced = await withTimeout(refreshAll(true, { joinInFlight: true }), 4200, false);
          if (synced && !initialSyncDone.value) {
            bootStatus.value = 'Loading session…';
            bootProgress.value = 90;
            await prefetchActiveSessionTranscript(2500);
          }
          bootProgress.value = 100;
          bootStatus.value = synced ? 'Workspace synced' : 'Cloud workspace synced';
        } else {
          bootProgress.value = 100;
          bootStatus.value = 'Cloud workspace synced';
        }
      } else {
        bootProgress.value = 100;
        bootStatus.value = 'Offline mode';
      }

      if (!initialSyncDone.value) {
        await new Promise((resolve) => setTimeout(resolve, 70));
      }
    } finally {
      watchersArmed = true;
      bootProgress.value = 100;
      initialSyncDone.value = true;
      hydrateRemainingTranscriptsLazily(settings.serverUrl);
      startCloudPeerDiscoveryTimer();
    }
  }

  async function refreshHostEnvironments(): Promise<HostEnvironmentCapabilities | null> {
    try {
      const env = await api.getSystemEnvironments();
      hostEnvironments.value = env;
      return env;
    } catch {
      return hostEnvironments.value;
    }
  }

  let offlineSnapshotTimer: ReturnType<typeof setTimeout> | null = null;

  function resolveConnectedInfraId(): string | null {
    const rankedInfras = rankManagedInfrasForMatching(
      managedInfras.value.filter((m) => m.id !== 'local-pc')
    );
    const curUrl = settings.serverUrl.trim().replace(/\/+$/, '').toLowerCase();
    if (curUrl && !isLocalhostUrl(curUrl)) {
      let curHost = '';
      try {
        curHost = new URL(curUrl).hostname.toLowerCase();
      } catch {
        curHost = '';
      }
      const match = rankedInfras.find((m) => {
        const urls = [
          m.endpoint,
          ...(m.endpoints ?? []).map((e) => e.url),
          m.metadata?.daemon_endpoint ?? '',
          infraLiveEndpoints.value[m.id]?.url ?? '',
        ]
          .map((u) => u.trim().replace(/\/+$/, '').toLowerCase())
          .filter(Boolean);
        if (urls.includes(curUrl)) return true;
        if (curHost) {
          return urls.some((u) => {
            try {
              return new URL(u).hostname.toLowerCase() === curHost;
            } catch {
              return false;
            }
          });
        }
        return false;
      });
      if (match) return match.id;
    }
    const localUrls = [
      ...(localInfra.value?.detected_urls ?? []),
      ...(localInfra.value?.endpoints ?? []).map((e) => e.url),
      ...(localInfra.value?.peer_listener_urls ?? []),
      localInfra.value?.config?.public_url ?? '',
    ]
      .map((u) => u.trim().replace(/\/+$/, '').toLowerCase())
      .filter((u) => Boolean(u) && !isLocalhostUrl(u));
    if (localUrls.length > 0) {
      const localHosts = new Set(
        localUrls
          .map((u) => {
            try {
              return new URL(u).hostname.toLowerCase();
            } catch {
              return '';
            }
          })
          .filter(Boolean)
      );
      const byLocalUrl = rankedInfras.find((m) => {
        const mUrls = [
          m.endpoint,
          ...(m.endpoints ?? []).map((e) => e.url),
          m.metadata?.daemon_endpoint ?? '',
        ]
          .map((u) => u.trim().replace(/\/+$/, '').toLowerCase())
          .filter(Boolean);
        return mUrls.some((u) => {
          if (localUrls.includes(u)) return true;
          try {
            return localHosts.has(new URL(u).hostname.toLowerCase());
          } catch {
            return false;
          }
        });
      });
      if (byLocalUrl) return byLocalUrl.id;
    }
    const tsHost = localInfra.value?.tailscale?.dns_name?.trim().toLowerCase();
    if (tsHost) {
      const byTs = rankedInfras.find(
        (m) =>
          m.endpoint.toLowerCase().includes(tsHost) ||
          (m.endpoints ?? []).some((e) => e.url.toLowerCase().includes(tsHost))
      );
      if (byTs) return byTs.id;
    }
    if (curUrl && isLocalhostUrl(curUrl) && syncState.value === 'live_sse') {
      return null;
    }
    return lastConnectedInfraId.value;
  }

  function persistWorkspaceOfflineSnapshotNow() {
    const connectedId = resolveConnectedInfraId();
    if (settings.serverUrl) {
      if (!isLocalhostUrl(settings.serverUrl) || syncState.value === 'live_sse') {
        lastConnectedServerUrl.value = settings.serverUrl;
      }
    }
    if (connectedId) {
      lastConnectedInfraId.value = connectedId;
    } else if (settings.serverUrl && isLocalhostUrl(settings.serverUrl) && syncState.value === 'live_sse') {
      lastConnectedInfraId.value = null;
    }
    void durableStorage.saveWorkspaceSnapshot({
      savedAt: new Date().toISOString(),
      serverUrl: lastConnectedServerUrl.value || settings.serverUrl,
      connectedInfraId: connectedId,
      overview: overview.value,
      projects: projects.value,
      tasks: tasks.value,
      agents: agents.value,
      entities: entities.value,
      approvals: approvals.value,
      clawtreeSessions: clawtreeSessions.value,
      managedInfras: managedInfras.value,
      hosts: hosts.value,
      localInfra: localInfra.value,
      integrations: integrations.value,
      agentQueues: agentQueues.value,
      vmTerminals: vmTerminals.value,
    });
  }

  function scheduleOfflineSnapshotSave() {
    if (offlineSnapshotTimer) return;
    offlineSnapshotTimer = setTimeout(() => {
      offlineSnapshotTimer = null;
      persistWorkspaceOfflineSnapshotNow();
    }, 650);
  }

  let refreshEpoch = 0;
  let inFlightRefreshAll: {
    promise: Promise<boolean>;
    controller: AbortController;
    serverUrl: string;
    epoch: number;
  } | null = null;
  const refreshAfterInFlight = createFollowUpRun(
    (next: { silent: boolean; allowSecondaryCooldown: boolean }) =>
      refreshAll(next.silent, {
        allowSecondaryCooldown: next.allowSecondaryCooldown,
        joinInFlight: true,
      }),
    (queued, incoming) => ({
      silent: queued.silent && incoming.silent,
      allowSecondaryCooldown: queued.allowSecondaryCooldown && incoming.allowSecondaryCooldown,
    })
  );

  function clearInFlightForEpoch(ep: number) {
    if (inFlightRefreshAll && inFlightRefreshAll.epoch === ep) {
      inFlightRefreshAll = null;
      loading.value = false;
    }
  }
  let inFlightSecondaryRefresh: Promise<void> | null = null;
  let deferredSettingsTimer: ReturnType<typeof setTimeout> | null = null;
  let lastTier2AServerUrl = '';
  let lastTier2AAt = 0;
  let lastTier2BServerUrl = '';
  let lastTier2BAt = 0;

  async function refreshSecondaryState(
    myEpoch: number,
    managedInfraList: ManagedInfraSpec[],
    cachedCloudBundle: SetupSyncBundle | null,
    forceAll = false
  ): Promise<void> {
    if (forceAll) {
      lastTier2AAt = 0;
      lastTier2BAt = 0;
    }
    if (inFlightSecondaryRefresh) {
      if (!forceAll) return inFlightSecondaryRefresh;
      await inFlightSecondaryRefresh.catch(() => {});
      if (myEpoch !== refreshEpoch) return;
    }
    const nowSec = Date.now();
    const curUrl = settings.serverUrl;
    const skipTier2A = !forceAll && lastTier2AServerUrl === curUrl && nowSec - lastTier2AAt < 20_000;
    const skipTier2B = !forceAll && lastTier2BServerUrl === curUrl && nowSec - lastTier2BAt < 90_000;
    if (skipTier2A && skipTier2B) {
      return;
    }
    const run = (async () => {
      try {
        if (!skipTier2A) {
          lastTier2AServerUrl = curUrl;
          lastTier2AAt = Date.now();
        }
        // Tier 2A (interactive workspace needs): capped at concurrency 2 so active session
        // transcript + queue ALWAYS win the browser's 5 HTTP/1.1 connection slots!
        let intRes: Awaited<ReturnType<typeof api.listIntegrations>> | null = null;
        let localInfraRes: LocalInfraStatusResponse | null = null;
        let acctRes: AccountProfileResponse | null = null;
        let storageRes: StorageStatusResponse | null = null;
        let taskList: TaskItem[] | null = null;

        if (!skipTier2A) {
        await runWithConcurrency(
          [
            async () => {
              const list = await api.listVmTerminals(null).catch(() => null);
              if (list && myEpoch === refreshEpoch) {
                applyVmTerminalsSnapshot(list);
              }
            },
            async () => {
              intRes = await api.listIntegrations().catch(() => null);
            },
            async () => {
              localInfraRes = await api.getLocalInfra().catch(() => null);
            },
            async () => {
              acctRes = await api.getAccountProfile().catch(() => null);
            },
            async () => {
              storageRes = await api.getStorageStatus().catch(() => null);
            },
            async () => {
              taskList = await api.listTasks().catch(() => null);
            },
          ],
          2
        );

        if (myEpoch !== refreshEpoch) return;

        const resolvedStorage = storageRes as StorageStatusResponse | null;
        const daemonCloudSynced = Boolean(
          resolvedStorage?.config?.backend &&
            resolvedStorage.config.backend !== 'local' &&
            resolvedStorage.config.last_sync_at
        );
        if (taskList) {
          tasks.value = cachedCloudBundle
            ? mergeDaemonAndCloudTasks(
                taskList,
                cachedCloudBundle.tasks ?? [],
                cachedCloudBundle.tombstones,
                daemonCloudSynced
              )
            : taskList;
        }
        const resolvedInt = intRes as Awaited<ReturnType<typeof api.listIntegrations>> | null;
        if (resolvedInt) {
          integrations.value = resolvedInt.integrations ?? [];
          if (Array.isArray(resolvedInt.peer_integrations)) {
            const peerMap: Record<string, ProviderIntegration[]> = {
              ...peerIntegrationsByInfra.value,
            };
            for (const bucket of resolvedInt.peer_integrations) {
              if (bucket?.infra_id) {
                peerMap[bucket.infra_id] = bucket.integrations ?? [];
              }
            }
            peerIntegrationsByInfra.value = peerMap;
          }
          const loginMap: Record<string, ProviderLoginSession> = {};
          for (const l of resolvedInt.active_logins ?? []) {
            loginMap[l.integration_id] = l;
          }
          activeLogins.value = loginMap;
        }
        if (localInfraRes) {
          localInfra.value = localInfraRes;
          applyLocalDaemonUpdateSignal(localInfraRes);
        }
        if (resolvedStorage) storageStatus.value = resolvedStorage;
        const resolvedAcct = acctRes as AccountProfileResponse | null;
        if (resolvedAcct) {
          const cachedDevices = loadCachedDriveBundle()?.profile?.devices ?? [];
          const mergedDevices = mergeSyncedDevicesList(resolvedAcct.profile?.devices, cachedDevices);
          accountProfileRes.value = {
            ...resolvedAcct,
            profile: {
              ...resolvedAcct.profile,
              devices: mergedDevices,
            },
          };
          accountProfileSource.value = 'daemon';
          applySyncedPreferencesIfNewer(resolvedAcct.profile);
        }

        scheduleOfflineSnapshotSave();
        } // end !skipTier2A

        if (!skipTier2A && cloudSession.value && isLocalhostUrl(settings.serverUrl) && !settings.simulatedOffline) {
          void ensureCloudAccountLinkedToDaemon()
            .then(() => {
              if (!daemonClientOnly.value && !isAndroidNativeApp()) {
                return ensureLocalMachinePublishedToCloud();
              }
            })
            .catch(() => null);
        }
        if (
          !skipTier2A &&
          isTauriRuntime() &&
          isLocalhostUrl(settings.serverUrl) &&
          !settings.simulatedOffline
        ) {
          const cloudBundleInfras =
            lastPulledCloudBundle?.managed_infras ??
            cachedCloudBundle?.managed_infras ??
            loadCachedDriveBundle()?.managed_infras ??
            [];
          void syncRemoteInfrasToLocalCore(
            managedInfraList,
            cloudBundleInfras,
            pendingMigratedRemoteUrl
          ).catch(() => null);
        }

        // Tier 2B (settings-only / non-critical endpoints): deferred by ~1.5s, capped at
        // concurrency 2, and rate-limited to 90s per server so background refreshes stay light.
        if (skipTier2B) {
          return;
        }
        lastTier2BServerUrl = curUrl;
        lastTier2BAt = Date.now();
        if (deferredSettingsTimer) {
          clearTimeout(deferredSettingsTimer);
        }
        deferredSettingsTimer = setTimeout(() => {
          deferredSettingsTimer = null;
          if (myEpoch !== refreshEpoch || settings.simulatedOffline) return;
          void (async () => {
            let entList: Entity[] | null = null;
            let infraList: InfraSnapshot[] | null = null;
            let toolList: ToolDefinition[] | null = null;
            let permList: PermissionRule[] | null = null;
            let hostList: HostSpec[] | null = null;
            let notifList: NotificationRecord[] | null = null;
            let mcpRes: { mcps: McpServerIntegration[] } | null = null;
            let extRes: Awaited<ReturnType<typeof api.listExtensions>> | null = null;
            let secRes: Awaited<ReturnType<typeof api.listProjectSecrets>> | null = null;

            await runWithConcurrency(
              [
                async () => {
                  toolList = await api.listTools().catch(() => null);
                },
                async () => {
                  permList = await api.listPermissions().catch(() => null);
                },
                async () => {
                  extRes = await api.listExtensions().catch(() => null);
                },
                async () => {
                  secRes = await api.listProjectSecrets().catch(() => null);
                },
                async () => {
                  hostList = await api.listHosts().catch(() => null);
                },
                async () => {
                  entList = await api.listEntities().catch(() => null);
                },
                async () => {
                  infraList = await api.listInfra().catch(() => null);
                },
                async () => {
                  mcpRes = await api.listMcpIntegrations().catch(() => null);
                },
                async () => {
                  notifList = await api.listNotifications().catch(() => null);
                },
                async () => {
                  await refreshBrowserTabs().catch(() => null);
                },
                async () => {
                  await refreshUpdateStatus(true).catch(() => {});
                },
                async () => {
                  await refreshBitwardenStatus().catch(() => {});
                },
                async () => {
                  await refreshHostEnvironments().catch(() => {});
                },
              ],
              2
            );

            if (myEpoch !== refreshEpoch) return;
            if (entList) entities.value = entList;
            if (infraList) infraNodes.value = infraList;
            if (toolList) tools.value = toolList;
            if (permList) permissions.value = permList;
            if (hostList) hosts.value = hostList;
            if (notifList) notifications.value = notifList;
            const resolvedMcp = mcpRes as { mcps: McpServerIntegration[] } | null;
            if (resolvedMcp) mcpIntegrations.value = resolvedMcp.mcps ?? [];
            const resolvedExt = extRes as Awaited<ReturnType<typeof api.listExtensions>> | null;
            if (resolvedExt) {
              extensions.value = resolvedExt.installed;
              extensionCatalog.value = resolvedExt.catalog;
              if (resolvedExt.daemon_supported_apis && resolvedExt.daemon_supported_apis.length > 0) {
                daemonSupportedApis.value = resolvedExt.daemon_supported_apis;
              }
            }
            const resolvedSec = secRes as Awaited<ReturnType<typeof api.listProjectSecrets>> | null;
            if (resolvedSec) {
              projectSecrets.value = resolvedSec.secrets;
              externalSecretClis.value = resolvedSec.external_clis;
              e2eeVaultPresent.value = resolvedSec.e2ee_vault_backup_present;
            }
            scheduleOfflineSnapshotSave();
          })();
        }, 1_500);
      } finally {
        inFlightSecondaryRefresh = null;
      }
    })();
    inFlightSecondaryRefresh = run;
    return run;
  }

  async function refreshAll(
    silent = false,
    options?: { allowSecondaryCooldown?: boolean; joinInFlight?: boolean }
  ): Promise<boolean> {
    if (settings.simulatedOffline) return false;
    if (hasNoDaemonBackend.value) {
      return false;
    }
    const targetServerUrl = settings.serverUrl.trim().replace(/\/+$/, '');
    // A request made while a refresh is in flight gets one shared follow-up refresh, because the
    // current one may have read the daemon before the change the caller wants to see. Startup
    // passes `joinInFlight`: it only needs to know whether the daemon answers.
    // URL-tagged, abortable in-flight guard: coalesce ONLY when targeting the exact same URL;
    // if `settings.serverUrl` changed mid-flight, abort the old controller and start fresh!
    if (inFlightRefreshAll) {
      if (inFlightRefreshAll.serverUrl === targetServerUrl) {
        if (options?.joinInFlight) return inFlightRefreshAll.promise;
        return refreshAfterInFlight(inFlightRefreshAll.promise, {
          silent,
          allowSecondaryCooldown: options?.allowSecondaryCooldown ?? false,
        });
      }
      inFlightRefreshAll.controller.abort();
      inFlightRefreshAll = null;
    }

    const myEpoch = ++refreshEpoch;
    const controller = new AbortController();
    if (!silent) loading.value = true;
    lastRefreshError.value = null;

    const run = (async (): Promise<boolean> => {
      try {
        // Tier 1 (critical shell): 6 fast requests using Promise.allSettled so a single failing
        // endpoint never wipes already-populated `managedInfras` or `agents` state.
        const [ovSettled, projSettled, agentSettled, apprSettled, ctSettled, managedInfraSettled] =
          await Promise.allSettled([
            api.overview(controller.signal),
            api.listProjects(controller.signal),
            api.listAgents(controller.signal),
            api.listApprovals(false, controller.signal),
            api.listClawtreeSessions(controller.signal),
            api.listManagedInfrasDetailed(controller.signal),
          ]);

        // Discard stale or aborted refresh responses superseded by a newer refresh or URL switch
        if (myEpoch !== refreshEpoch || controller.signal.aborted) {
          return !controller.signal.aborted;
        }

        const anyCoreSucceeded =
          ovSettled.status === 'fulfilled' ||
          projSettled.status === 'fulfilled' ||
          agentSettled.status === 'fulfilled';
        if (!anyCoreSucceeded) {
          const firstErr =
            ovSettled.status === 'rejected'
              ? ovSettled.reason
              : projSettled.status === 'rejected'
                ? projSettled.reason
                : agentSettled.status === 'rejected'
                  ? agentSettled.reason
                  : 'Refresh failed';
          lastRefreshError.value = firstErr instanceof Error ? firstErr.message : String(firstErr);
          return false;
        }

        const nowMs = Date.now();
        const cachedCloudBundle = isClientCloudNotesActive.value ? loadCachedDriveBundle() : null;
        const daemonCloudSynced = Boolean(
          storageStatus.value?.config?.backend &&
            storageStatus.value.config.backend !== 'local' &&
            storageStatus.value.config.last_sync_at
        );

        // Process managedInfras BEFORE agents so federated peer grace reads up-to-date peer health
        let managedInfraList = managedInfras.value;
        if (managedInfraSettled.status === 'fulfilled') {
          const managedInfraRes = managedInfraSettled.value;
          managedInfraList = managedInfraRes.infras;
          if (managedInfraRes.resolved_endpoints) {
            for (const [infId, ep] of Object.entries(managedInfraRes.resolved_endpoints)) {
              if (ep?.url) {
                recordDaemonActiveEndpoint(infId, ep.url, ep.kind, ep.online);
              }
            }
          }
          const resolvedMap = managedInfraRes.resolved_endpoints ?? {};
          managedInfras.value = managedInfraList.map((inf) => {
            if (isInfraReachableLocally(inf)) {
              return { ...inf, health: 'healthy' };
            }
            if (resolvedMap[inf.id]?.online === false) {
              return { ...inf, health: 'offline' };
            }
            return inf;
          });
        }

        if (ovSettled.status === 'fulfilled') {
          const ov = ovSettled.value;
          overview.value = ov;
          if (ov.latest_seq > lastSeenSeq.value) {
            syncEngine.fastForwardCursor(ov.latest_seq);
            if (ov.latest_seq > lastSeenSeq.value) {
              lastSeenSeq.value = ov.latest_seq;
            }
          }
        }

        if (projSettled.status === 'fulfilled') {
          const projList = projSettled.value;
          const effectiveProjects = cachedCloudBundle
            ? mergeDaemonAndCloudProjects(
                projList,
                cachedCloudBundle.projects ?? [],
                cachedCloudBundle.tombstones,
                daemonCloudSynced
              )
            : projList;
          projects.value = effectiveProjects;
          // If the active project was an optimistic offline creation that has now synced to the daemon,
          // seamlessly hand off activeProjectId to the canonical server project ID so it stays open.
          if (
            settings.activeProjectId &&
            pendingOfflineProjectCreations.has(settings.activeProjectId)
          ) {
            const expectedName = pendingOfflineProjectCreations.get(settings.activeProjectId)!;
            const syncedMatch = effectiveProjects.find((p) => p.name === expectedName);
            if (syncedMatch) {
              pendingOfflineProjectCreations.delete(settings.activeProjectId);
              setActiveProject(syncedMatch.id);
            }
          }
        }

        if (agentSettled.status === 'fulfilled') {
          const inWakeGraceWindow =
            lastForegroundResumeAt > 0 && nowMs - lastForegroundResumeAt < FEDERATED_PEER_WAKE_GRACE_MS;
          const inBootGraceWindow = nowMs - appBootStartedAt < FEDERATED_PEER_BOOT_GRACE_MS;
          const withPeerGrace = reconcileFederatedPeerAgents({
            incoming: agentSettled.value,
            existing: agents.value,
            managedInfras: managedInfras.value,
            selfMachineInfraId: localInfra.value?.machine_infra_id ?? null,
            explicitlyRemovedAgentIds,
            explicitlyDeletedProjectIds,
            recentlySpawnedAgents,
            nowMs,
            inWakeGraceWindow,
            inBootGraceWindow,
          });
          for (const incomingAgent of agentSettled.value) {
            recentlySpawnedAgents.delete(incomingAgent.entity_id);
          }
          agents.value = preserveLivePromptOnAgents(
            withPeerGrace,
            livePromptSightedAtByAgent,
            nowMs
          );
        }

        if (apprSettled.status === 'fulfilled') {
          approvals.value = reconcileApprovalsSnapshot({
            incoming: apprSettled.value,
            existing: approvals.value,
            terminalCache: terminalApprovalsCache,
            pendingSeenAt: pendingApprovalsSeenAt,
            nowMs,
          });
        }

        if (ctSettled.status === 'fulfilled') {
          clawtreeSessions.value = preserveLivePromptOnClawtree(
            ctSettled.value,
            livePromptSightedAtByAgent,
            nowMs
          );
        }

        lastFullRefreshCompletedAt = Date.now();

        // Debounce offline workspace snapshot serialization so Tier 1 + Tier 2A + Tier 2B coalesce
        // into a single IndexedDB write instead of 3 deep JSON clones per refresh.
        scheduleOfflineSnapshotSave();
        // Quietly upgrade Google OIDC JWT to a 30-day rotating device session on remote daemons
        if (!isLocalhostUrl(settings.serverUrl) && settings.authToken?.startsWith('eyJ')) {
          void maybeEnrollDeviceSession(settings.serverUrl, settings.authToken).catch(() => null);
        }
        // Self-heal: if HTTP refresh succeeded, wake syncEngine out of any backoff/reconnecting state
        syncEngine.notifyDaemonReachable();

        // Tier 2 (non-blocking background hydration of interactive workspace + deferred settings)
        const forceSecondary = !(options?.allowSecondaryCooldown ?? false);
        void refreshSecondaryState(myEpoch, managedInfraList, cachedCloudBundle, forceSecondary);
        return true;
      } catch (err) {
        if (!controller.signal.aborted) {
          lastRefreshError.value = err instanceof Error ? err.message : String(err);
        }
        return false;
      } finally {
        clearInFlightForEpoch(myEpoch);
      }
    })();

    inFlightRefreshAll = {
      promise: run,
      controller,
      serverUrl: targetServerUrl,
      epoch: myEpoch,
    };
    return run;
  }

  async function syncNow(): Promise<boolean> {
    const ok = await syncEngine.syncNow();
    if (ok) {
      await refreshAll(true);
    }
    return ok;
  }

  async function signInWithBroker(
    provider: BrokerProvider = 'google',
    options?: { showOverlay?: boolean }
  ): Promise<{
    ok: boolean;
    email?: string;
    error?: string;
  }> {
    if (!isTauriRuntime() || isAndroidNativeApp()) {
      return { ok: false, error: 'Direct loopback sign-in is only supported on Desktop Tauri.' };
    }
    const showOverlay = options?.showOverlay !== false;
    const label = oauthProviderDisplayName(provider);
    try {
      const { authUrl } = await createBrokerOAuthStartUrl(provider, {
        targetServerUrl: settings.serverUrl,
        redirectTo: '{REDIRECT_URI}',
      });
      if (showOverlay) {
        beginOAuthFlow(provider, authUrl);
      }
      const cb = await desktopOAuthLoopback(authUrl);
      if (showOverlay) {
        advanceOAuthFlow(
          'exchanging',
          `Completing ${label} sign-in…`,
          'Verifying credentials with MetroDeck Auth.',
          provider
        );
      }
      const tokens = await exchangeBrokerOAuthCode(cb.callback_url);
      let email: string | undefined;
      let displayName: string | undefined;
      if (provider === 'google' && tokens.accessToken) {
        if (showOverlay) {
          advanceOAuthFlow(
            'syncing',
            'Syncing your workspace…',
            'Loading account profile and cloud preferences.',
            provider
          );
        }
        const info = await fetchGoogleUserInfo(tokens.accessToken).catch(() => null);
        email = info?.email;
        displayName = info?.name;
        const session: CloudSyncSession = {
          provider: 'google',
          accessToken: tokens.accessToken,
          refreshToken: tokens.refreshToken,
          idToken: tokens.idToken,
          expiresAt: Date.now() + (tokens.expiresIn ?? 3500) * 1000,
          email,
          displayName,
        };
        saveCloudSyncSession(session);
        cloudSession.value = session;
      }

      const bearer = tokens.idToken || '';
      if (bearer) {
        settings.authToken = bearer;
      }
      settings.setupComplete = true;
      settings.setSimulatedOffline(false);
      syncAuthExpired.value = false;
      cloudSyncAuthExpired.value = false;
      resetCloudRefreshOutcome();

      if (showOverlay) {
        advanceOAuthFlow(
          'connecting',
          'Connecting to your Machine…',
          'Refreshing workspace state.',
          provider
        );
      }
      await forceReconnect();
      if (provider === 'google' && tokens.accessToken) {
        // Push the fresh Google OAuth token bundle into the connected daemon's 0600 vault so
        // homelab / local daemon Google Drive sync heals immediately and LWW-merges cloud state
        // before pushing (preserving all synced projects, notes, and machines).
        await api
          .linkAccount({
            provider: 'google',
            email: email ?? null,
            display_name: displayName ?? email ?? null,
            access_token: tokens.accessToken,
            refresh_token: tokens.refreshToken ?? null,
            id_token: tokens.idToken ?? null,
            expires_in: tokens.expiresIn ?? null,
            make_primary: true,
          })
          .catch(() => null);
      }
      await refreshAccountProfile().catch(() => null);
      await refreshStorageStatus().catch(() => null);
      if (provider === 'google') {
        await syncFromGoogleDrive(true).catch(() => null);
      }
      if (showOverlay) {
        clearOAuthFlow();
      }
      return { ok: true, email };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (showOverlay) {
        failOAuthFlow(msg, provider);
      }
      return {
        ok: false,
        error: msg,
      };
    }
  }

  async function forceReconnect(): Promise<boolean> {
    if (settings.simulatedOffline) return false;
    if (syncAuthExpired.value && cloudSession.value?.refreshToken) {
      await refreshOidcAuthToken().catch(() => null);
    }
    if (isTauriRuntime() && isLocalhostUrl(settings.serverUrl)) {
      const quick = await withTimeout(
        checkDaemonHealth(),
        1200,
        { ok: false, latencyMs: 1200, error: 'timeout' }
      );
      if (!quick.ok) {
        await tryAutoStartDesktopLocalDaemon();
      }
    } else if (!isLocalhostUrl(settings.serverUrl)) {
      const quick = await withTimeout(
        checkDaemonHealth(),
        1500,
        { ok: false, latencyMs: 1500, error: 'timeout' }
      );
      if (!quick.ok) {
        await tryFailoverSavedEndpoint();
      }
    }
    const engineWithForce = syncEngine as DurableSyncEngine & {
      forceReconnectNow?: () => Promise<boolean> | void;
    };
    let ok = false;
    if (typeof engineWithForce.forceReconnectNow === 'function') {
      const res = await engineWithForce.forceReconnectNow();
      ok = res === undefined ? true : Boolean(res);
    } else {
      syncEngine.handleResume(true);
      ok = await syncEngine.syncNow();
    }
    if (ok) {
      await refreshAll(true);
    }
    return ok;
  }

  async function checkDaemonHealth(overrideUrl?: string): Promise<{
    ok: boolean;
    health?: HealthResponse;
    latencyMs: number;
    error?: string;
  }> {
    const targetUrl = (overrideUrl ?? settings.serverUrl).replace(/\/+$/, '');
    const client = new AeApiClient(() => ({
      baseUrl: targetUrl,
      authToken: settings.authToken,
      loopbackToken: loopbackTokenForUrl(targetUrl),
    }));
    const start = performance.now();
    try {
      const h = await client.health();
      const healthInstanceId =
        typeof (h as { instance_id?: unknown }).instance_id === 'string'
          ? ((h as { instance_id?: string }).instance_id ?? '').trim()
          : '';
      if (healthInstanceId) {
        const originKey = normalizeOriginKey(targetUrl);
        if (originKey) verifiedOriginInstanceIds.set(originKey, healthInstanceId);
      }
      const activeTarget = settings.serverUrl.replace(/\/+$/, '');
      if (targetUrl === activeTarget) {
        if (typeof h.client_only === 'boolean') {
          daemonClientOnly.value = h.client_only;
        }
        if (typeof h.can_host_local_sessions === 'boolean') {
          canHostLocalSessions.value = h.can_host_local_sessions;
        } else if (typeof h.client_only === 'boolean') {
          canHostLocalSessions.value = !h.client_only;
        }
      }
      return { ok: h.ok, health: h, latencyMs: Math.round(performance.now() - start) };
    } catch (err) {
      return {
        ok: false,
        latencyMs: Math.round(performance.now() - start),
        error: err instanceof Error ? err.message : String(err),
      };
    }
  }

  // --------------------------------------------------------------------------
  // Offline-safe Durable Command Actions (always go through UUIDv7 Outbox)
  // --------------------------------------------------------------------------

  async function queueCommand(action: CommandAction, summary?: string): Promise<OutboxEntry> {
    return await syncEngine.enqueueCommand(action, summary);
  }

  const pendingOfflineProjectCreations = new Map<string, string>();

  async function createProject(req: CreateProjectRequest) {
    // Serverless Cloud Sync Mode (Google Drive appDataFolder, zero core service needed)
    if (isCloudSyncMode.value) {
      const now = new Date().toISOString();
      const slug = req.name
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, '-')
        .replace(/^-+|-+$/g, '')
        .slice(0, 24) || 'project';
      const id = `${slug}-${generateUuidV7().replace(/-/g, '').slice(-8)}`;
      const proj: Project = {
        id,
        name: req.name,
        description: req.description ?? '',
        category: req.category ?? 'ops',
        status: 'active',
        workspace_seed: req.workspace_seed ?? null,
        default_host_id: req.default_host_id ?? null,
        allowed_capabilities: req.allowed_capabilities ?? [],
        resources: req.resources ?? [],
        metadata: { ...(req.metadata ?? {}) },
        created_at: now,
        updated_at: now,
      };
      projects.value.unshift(proj);
      setActiveProject(id);
      void pushCloudBundleToDrive(true);
      addToast('success', `Project "${proj.name}" saved`, 'Synced to Google Drive');
      return { project: proj };
    }

    // Online: call POST /api/v1/projects directly so we receive the canonical project ID
    // immediately (avoiding races with async outbox sync) and open the new project right away.
    if (!settings.simulatedOffline && syncState.value !== 'offline') {
      try {
        const res = await api.createProjectDirect(req);
        if (!projects.value.some((p) => p.id === res.project.id)) {
          projects.value = [...projects.value, res.project];
        }
        setActiveProject(res.project.id);
        await refreshAll(true);
        setActiveProject(res.project.id);
        if (req.git) {
          addToast(
            'success',
            `Project "${res.project.name}" created`,
            res.project.workspace_seed
              ? `Git hooked up at ${res.project.workspace_seed}`
              : 'Hooked up to Git.'
          );
        }
        return res;
      } catch (err) {
        const isClientValidationErr =
          err instanceof ApiHttpError && err.status >= 400 && err.status < 500 && err.status !== 408;
        // Surface validation errors and Git setup failures directly; fall back to offline outbox
        // only on genuine network/transport unavailability for plain project creation.
        if (req.git || isClientValidationErr) {
          throw err;
        }
      }
    }

    const now = new Date().toISOString();
    const entry = await queueCommand(
      { type: 'create_project', ...req },
      `Create project "${req.name}"`
    );
    const localId = `offline_${entry.command.command_id.slice(0, 8)}`;
    const optimisticProject: Project = {
      id: localId,
      name: req.name,
      description: req.description ?? '',
      category: req.category ?? 'ops',
      status: 'active',
      workspace_seed: req.workspace_seed ?? null,
      default_host_id: req.default_host_id ?? null,
      allowed_capabilities: req.allowed_capabilities ?? [],
      resources: req.resources ?? [],
      metadata: { ...req.metadata, _optimistic_cmd: entry.command.command_id },
      created_at: now,
      updated_at: now,
    };
    projects.value.unshift(optimisticProject);
    pendingOfflineProjectCreations.set(localId, req.name);
    setActiveProject(localId);
    return { project: optimisticProject, entry };
  }

  async function updateProject(
    projectId: string,
    patch: {
      name?: string;
      description?: string;
      category?: string;
      workspace_seed?: string;
    }
  ): Promise<Project> {
    if (isCloudSyncMode.value) {
      const idx = projects.value.findIndex((p) => p.id === projectId);
      if (idx === -1) throw new Error(`Project ${projectId} not found`);
      const next: Project = {
        ...projects.value[idx],
        ...(patch.name !== undefined ? { name: patch.name } : {}),
        ...(patch.description !== undefined ? { description: patch.description } : {}),
        ...(patch.workspace_seed !== undefined ? { workspace_seed: patch.workspace_seed } : {}),
        updated_at: new Date().toISOString(),
      };
      projects.value[idx] = next;
      void pushCloudBundleToDrive(true);
      addToast('success', patch.name ? `Renamed project to "${next.name}"` : `Updated "${next.name}"`, 'Synced to Google Drive');
      return next;
    }

    const res = await api.updateProject(projectId, patch);
    const idx = projects.value.findIndex((p) => p.id === projectId);
    if (idx !== -1) {
      projects.value[idx] = res.project;
    } else {
      projects.value.push(res.project);
    }
    const label = patch.name ? `Renamed project to "${res.project.name}"` : `Updated "${res.project.name}"`;
    addToast('success', label);
    return res.project;
  }

  function requestDeleteProject(project: Project) {
    projectToDelete.value = project;
  }

  function cancelDeleteProject() {
    projectToDelete.value = null;
  }

  function formatTeardownSummary(t?: ProjectTeardownSummary | null): string {
    if (!t) return 'All project resources closed';
    const parts: string[] = [];
    if (t.agents_deleted > 0) parts.push(`${t.agents_deleted} session${t.agents_deleted === 1 ? '' : 's'} removed`);
    else if (t.agents_stopped > 0) parts.push(`${t.agents_stopped} session${t.agents_stopped === 1 ? '' : 's'} stopped`);
    if (t.tmux_sessions_killed > 0) parts.push(`${t.tmux_sessions_killed} tmux killed`);
    if (t.remote_environments_destroyed > 0) parts.push(`${t.remote_environments_destroyed} remote env${t.remote_environments_destroyed === 1 ? '' : 's'} destroyed`);
    if (t.vm_terminals_closed > 0) parts.push(`${t.vm_terminals_closed} terminal${t.vm_terminals_closed === 1 ? '' : 's'} closed`);
    if (t.browser_tabs_closed > 0) parts.push(`${t.browser_tabs_closed} browser tab${t.browser_tabs_closed === 1 ? '' : 's'} closed`);
    if (t.queues_cleared > 0) parts.push(`${t.queues_cleared} queue${t.queues_cleared === 1 ? '' : 's'} cleared`);
    if (t.goals_cancelled > 0) parts.push(`${t.goals_cancelled} goal${t.goals_cancelled === 1 ? '' : 's'} stopped`);
    if (t.approvals_closed > 0) parts.push(`${t.approvals_closed} approval${t.approvals_closed === 1 ? '' : 's'} closed`);
    if (t.secrets_deleted > 0) parts.push(`${t.secrets_deleted} secret${t.secrets_deleted === 1 ? '' : 's'} removed`);
    return parts.length > 0 ? parts.join(' • ') : 'No active resources were open';
  }

  function pruneLocalProjectState(projectId: string, deleteProjectRecord: boolean) {
    const projectAgentIds = new Set(
      agents.value.filter((a) => a.project_id === projectId).map((a) => a.entity_id)
    );

    if (projectAgentIds.size > 0) {
      const nextQueues = { ...agentQueues.value };
      for (const aid of projectAgentIds) {
        delete nextQueues[aid];
      }
      agentQueues.value = nextQueues;
    }

    browserTabs.value = browserTabs.value.filter((t) => t.project_id !== projectId);

    approvals.value = approvals.value.map((a) => {
      if (
        a.status === 'pending' &&
        (a.project_id === projectId ||
          (a.requester_entity_id ? projectAgentIds.has(a.requester_entity_id) : false))
      ) {
        return { ...a, status: 'expired' as const };
      }
      return a;
    });

    if (deleteProjectRecord) {
      explicitlyDeletedProjectIds.add(projectId);
      for (const aid of projectAgentIds) explicitlyRemovedAgentIds.add(aid);
      agents.value = agents.value.filter((a) => a.project_id !== projectId);
      tasks.value = tasks.value.filter((t) => t.project_id !== projectId);
      projects.value = projects.value.filter((p) => p.id !== projectId);
      if (projectToDelete.value?.id === projectId) {
        projectToDelete.value = null;
      }
      if (settings.favoriteProjectIds.includes(projectId)) {
        settings.favoriteProjectIds = settings.favoriteProjectIds.filter((id) => id !== projectId);
      }
      if (settings.projectTabOrder.includes(projectId)) {
        settings.projectTabOrder = settings.projectTabOrder.filter((id) => id !== projectId);
      }
      if (settings.activeProjectId === projectId) {
        settings.activeProjectId = projects.value[0]?.id ?? null;
      }
    } else {
      agents.value = agents.value.map((a) =>
        a.project_id === projectId ? { ...a, status: 'idle' } : a
      );
    }
  }

  async function closeProjectResources(
    projectId: string,
    opts?: { remove_sessions?: boolean }
  ) {
    const proj = projects.value.find((p) => p.id === projectId);
    const label = proj?.name ?? projectId;

    if (isCloudSyncMode.value) {
      pruneLocalProjectState(projectId, false);
      addToast('success', `Closed resources for "${label}"`, 'Cloud-only workspace');
      return null;
    }

    const res = await api.closeProjectResources(projectId, opts);
    pruneLocalProjectState(projectId, false);
    if (opts?.remove_sessions) {
      for (const a of agents.value) {
        if (a.project_id === projectId) explicitlyRemovedAgentIds.add(a.entity_id);
      }
      agents.value = agents.value.filter((a) => a.project_id !== projectId);
    }
    addToast('success', `Closed resources for "${label}"`, formatTeardownSummary(res.teardown));
    void refreshAll(true);
    return res;
  }

  async function deleteProject(projectId: string) {
    const proj = projects.value.find((p) => p.id === projectId);
    const label = proj?.name ?? projectId;

    if (isCloudSyncMode.value) {
      pruneLocalProjectState(projectId, true);
      void pushCloudBundleToDrive(true);
      addToast('success', `Deleted project "${label}"`, 'Removed from Google Drive sync');
      return null;
    }

    const res = await api.deleteProject(projectId);
    pruneLocalProjectState(projectId, true);
    addToast('success', `Deleted project "${res.name || label}"`, formatTeardownSummary(res.teardown));
    void refreshAll(true);
    return res;
  }

  async function linkProjectResource(
    projectId: string,
    resource: LinkProjectResourceRequest
  ) {
    const target = projects.value.find((p) => p.id === projectId);
    if (target) {
      if (!target.resources) target.resources = [];
      target.resources.push({
        id: `pending_${Date.now()}`,
        kind: resource.kind,
        label: resource.label,
        target: resource.target,
        metadata: resource.metadata ?? {},
      });
    }
    const entry = await queueCommand(
      { type: 'link_project_resource', project_id: projectId, resource },
      `Link resource "${resource.label}"`
    );
    return entry;
  }

  async function unlinkProjectResource(projectId: string, resourceId: string) {
    const target = projects.value.find((p) => p.id === projectId);
    if (target?.resources) {
      target.resources = target.resources.filter((r) => r.id !== resourceId);
    }
    return queueCommand(
      { type: 'unlink_project_resource', project_id: projectId, resource_id: resourceId },
      `Unlink resource ${resourceId.slice(0, 10)}`
    );
  }

  async function createTask(req: CreateTaskRequest) {
    const now = new Date().toISOString();
    if (isCloudSyncMode.value) {
      const task: TaskItem = {
        id: `task-${generateUuidV7().replace(/-/g, '').slice(-8)}`,
        project_id: req.project_id,
        title: req.title,
        description: req.description ?? '',
        status: 'todo',
        priority: req.priority ?? 'normal',
        assignee_entity_id: req.assignee_entity_id ?? null,
        tags: [...(req.tags ?? [])],
        due_at: req.due_at ?? null,
        created_at: now,
        updated_at: now,
      };
      tasks.value.unshift(task);
      void pushCloudBundleToDrive(true);
      addToast('success', 'Task saved', 'Synced to Google Drive');
      return task;
    }

    const entry = await queueCommand(
      { type: 'create_task', ...req },
      `Create task "${req.title}"`
    );
    if (settings.simulatedOffline || syncState.value !== 'live_sse') {
      tasks.value.unshift({
        id: `offline_${entry.command.command_id.slice(0, 8)}`,
        project_id: req.project_id,
        title: req.title,
        description: req.description ?? '',
        status: 'todo',
        priority: req.priority ?? 'normal',
        assignee_entity_id: req.assignee_entity_id ?? null,
        tags: [...(req.tags ?? []), `queued:${entry.command.command_id.slice(0, 6)}`],
        due_at: req.due_at ?? null,
        created_at: now,
        updated_at: now,
      });
    }
    return entry;
  }

  async function updateTask(taskId: string, patch: UpdateTaskRequest) {
    // Optimistically reflect status/priority/assignee locally
    const target = tasks.value.find((t) => t.id === taskId);
    if (target) {
      if (patch.status) target.status = patch.status;
      if (patch.priority) target.priority = patch.priority;
      if (patch.title !== undefined) target.title = patch.title;
      if (patch.description !== undefined) target.description = patch.description;
      if ('assignee_entity_id' in patch) {
        target.assignee_entity_id = patch.assignee_entity_id ?? null;
      }
      target.updated_at = new Date().toISOString();
    }
    if (isCloudSyncMode.value) {
      void pushCloudBundleToDrive(true);
      return target;
    }
    return queueCommand(
      { type: 'update_task', task_id: taskId, patch },
      `Update task "${target?.title ?? taskId.slice(0, 10)}"`
    );
  }

  async function spawnAgent(req: SpawnAgentRequest) {
    return queueCommand(
      { type: 'spawn_agent', ...req },
      `Spawn ${typeof req.runtime === 'string' ? req.runtime : req.runtime.custom} agent "${req.name}"`
    );
  }

  async function spawnAgentDirect(req: SpawnAgentRequest): Promise<AgentSessionSpec> {
    const resp = await api.spawnAgentDirect(req);
    if (resp.agent?.entity_id) {
      explicitlyRemovedAgentIds.delete(resp.agent.entity_id);
      recentlySpawnedAgents.set(resp.agent.entity_id, Date.now());
    }
    if (resp.agent && !agents.value.some((a) => a.entity_id === resp.agent.entity_id)) {
      agents.value = [resp.agent, ...agents.value];
    }
    void refreshAll(true);
    return resp.agent;
  }

  function resolveActiveCloudProvider(): CloudSyncProvider | null {
    if (!cloudSession.value) return null;
    return getActiveCloudSyncProvider();
  }

  const activeCloudProviderId = computed(() => resolveActiveCloudProvider()?.id ?? null);
  const isClientCloudNotesActive = computed(() => Boolean(resolveActiveCloudProvider()));

  let lastKnownCloudAccountEmail: string | null = null;
  let pendingClientVaultHydration: Promise<void> | null = null;

  function clientNotesScopeKey(): string {
    const email =
      cloudSession.value?.email?.trim().toLowerCase() ||
      accountProfile.value?.primary_email?.trim().toLowerCase() ||
      lastKnownCloudAccountEmail ||
      loadCachedDriveBundle()?.profile?.primary_email?.trim().toLowerCase() ||
      null;
    if (email) {
      lastKnownCloudAccountEmail = email;
      return email;
    }
    return 'default';
  }

  const DAEMON_CLOUD_LINK_META_KEY = 'ae_last_daemon_cloud_link_v1';

  interface PersistedDaemonCloudLinkMeta {
    serverUrl: string;
    email: string;
    expMs: number;
  }

  function loadPersistedDaemonCloudLinkMeta(): PersistedDaemonCloudLinkMeta | null {
    try {
      if (typeof localStorage === 'undefined') return null;
      const raw = localStorage.getItem(DAEMON_CLOUD_LINK_META_KEY);
      if (!raw) return null;
      const parsed = JSON.parse(raw) as Partial<PersistedDaemonCloudLinkMeta>;
      if (
        typeof parsed.serverUrl === 'string' &&
        typeof parsed.email === 'string' &&
        typeof parsed.expMs === 'number'
      ) {
        return { serverUrl: parsed.serverUrl, email: parsed.email, expMs: parsed.expMs };
      }
    } catch {
      // ignore storage errors
    }
    return null;
  }

  function savePersistedDaemonCloudLinkMeta(meta: PersistedDaemonCloudLinkMeta | null): void {
    try {
      if (typeof localStorage === 'undefined') return;
      if (!meta) {
        localStorage.removeItem(DAEMON_CLOUD_LINK_META_KEY);
      } else {
        localStorage.setItem(DAEMON_CLOUD_LINK_META_KEY, JSON.stringify(meta));
      }
    } catch {
      // ignore storage errors
    }
  }

  let clientVaultPushTimer: ReturnType<typeof setTimeout> | null = null;
  let lastCloudStatCheckAt = 0;
  let lastKnownCloudRevision: string | null = null;
  let lastPulledCloudBundle: SetupSyncBundle | null = null;
  const initialLinkMeta = loadPersistedDaemonCloudLinkMeta();
  let cloudAccountAutoLinkedKey: string | null = initialLinkMeta
    ? `${initialLinkMeta.serverUrl}|${initialLinkMeta.email}`
    : null;
  let lastLinkedDaemonIdToken: string | null = null;
  let lastLinkedDaemonIdTokenExpMs = initialLinkMeta?.expMs ?? 0;
  let cloudMachinePublishCooldownUntil = 0;
  let cloudPeerPollTimer: ReturnType<typeof setInterval> | null = null;

  function startCloudPeerDiscoveryTimer() {
    if (cloudPeerPollTimer || typeof window === 'undefined') return;
    cloudPeerPollTimer = setInterval(() => {
      if (
        !cloudSession.value ||
        settings.simulatedOffline ||
        (typeof navigator !== 'undefined' && navigator.onLine === false) ||
        (typeof document !== 'undefined' && document.visibilityState === 'hidden')
      ) {
        return;
      }
      void checkCloudProviderForUpdates(false).catch(() => false);
      // Keep the local daemon's OIDC id_token fresh before 60-minute expiry so Homelab
      // peer federation never starts returning 401 and dropping sessions mid-usage.
      if (isLocalhostUrl(settings.serverUrl)) {
        void ensureCloudAccountLinkedToDaemon(false).catch(() => false);
      }
    }, 45_000);
  }

  async function ensureCloudAccountLinkedToDaemon(force = false): Promise<boolean> {
    let session = cloudSession.value;
    if (!session?.email || !isLocalhostUrl(settings.serverUrl) || settings.simulatedOffline) {
      return false;
    }
    const cleanServerUrl = settings.serverUrl.trim().replace(/\/+$/, '');
    const emailNorm = session.email.trim().toLowerCase();
    const linkKey = `${cleanServerUrl}|${emailNorm}`;
    const currentIdExp = session.idToken ? getJwtExpMs(session.idToken) : null;
    const persistedMeta = loadPersistedDaemonCloudLinkMeta();
    const persistedMatches = Boolean(
      persistedMeta &&
        persistedMeta.serverUrl === cleanServerUrl &&
        persistedMeta.email === emailNorm
    );
    const effectiveLinkedExpMs = lastLinkedDaemonIdTokenExpMs || (persistedMatches ? persistedMeta!.expMs : 0);
    const tokenExpiringSoon =
      !session.idToken ||
      (currentIdExp !== null && currentIdExp <= Date.now() + 5 * 60_000) ||
      (effectiveLinkedExpMs > 0 && effectiveLinkedExpMs <= Date.now() + 5 * 60_000);
    const tokenChanged = Boolean(
      (session.idToken && lastLinkedDaemonIdToken && session.idToken !== lastLinkedDaemonIdToken) ||
        (persistedMatches &&
          currentIdExp !== null &&
          persistedMeta!.expMs > 0 &&
          Math.abs(currentIdExp - persistedMeta!.expMs) > 5_000)
    );

    if (!force && cloudAccountAutoLinkedKey === linkKey && !tokenExpiringSoon && !tokenChanged) {
      return true;
    }

    const linked = accountProfileRes.value?.profile?.linked_accounts ?? [];
    const alreadyLinked = linked.some(
      (a) =>
        a.provider === 'google' &&
        a.has_vault_token &&
        (a.email?.trim().toLowerCase() === emailNorm || a.is_primary)
    );
    const localOidcReady = Boolean(localInfra.value?.account_oidc_available);
    // Trust already-linked daemon across reloads without re-calling linkAccount / pushing Drive
    // unless the token actually changed or is within 5 minutes of expiry!
    if (!force && alreadyLinked && localOidcReady && !tokenExpiringSoon && !tokenChanged) {
      cloudAccountAutoLinkedKey = linkKey;
      const expMs = currentIdExp ?? effectiveLinkedExpMs ?? Date.now() + 50 * 60_000;
      lastLinkedDaemonIdTokenExpMs = expMs;
      savePersistedDaemonCloudLinkMeta({ serverUrl: cleanServerUrl, email: emailNorm, expMs });
      return true;
    }

    // Refresh expired/missing OIDC id_token before pushing to the local daemon Vault so peer
    // federation & collab brokering immediately have a valid JWT without waiting for a 401 cycle.
    const idExp = session.idToken ? getJwtExpMs(session.idToken) : null;
    if (session.refreshToken && (!session.idToken || (idExp !== null && idExp <= Date.now() + 5 * 60_000))) {
      const refreshed = await getFreshCloudSession(false).catch(() => null);
      if (refreshed?.email) {
        cloudSession.value = refreshed;
        session = refreshed;
      }
    }

    cloudAccountAutoLinkedKey = linkKey;
    try {
      await api.linkAccount({
        provider: 'google',
        email: session.email,
        display_name: session.displayName ?? session.email,
        access_token: session.accessToken || null,
        refresh_token: session.refreshToken ?? null,
        id_token: session.idToken ?? null,
        make_primary: true,
      });
      lastLinkedDaemonIdToken = session.idToken ?? null;
      lastLinkedDaemonIdTokenExpMs = session.idToken
        ? (getJwtExpMs(session.idToken) ?? Date.now() + 50 * 60_000)
        : 0;
      savePersistedDaemonCloudLinkMeta({
        serverUrl: cleanServerUrl,
        email: emailNorm,
        expMs: lastLinkedDaemonIdTokenExpMs,
      });
      await Promise.all([
        refreshLocalInfra(),
        api
          .getAccountProfile()
          .then((res) => {
            if (res) {
              accountProfileRes.value = res;
              accountProfileSource.value = 'daemon';
            }
          })
          .catch(() => null),
      ]);
      const refreshedInfras = await api.listManagedInfras().catch(() => null);
      if (Array.isArray(refreshedInfras) && refreshedInfras.length > 0) {
        managedInfras.value = refreshedInfras.map((inf) =>
          isInfraReachableLocally(inf) ? { ...inf, health: 'healthy' } : inf
        );
      }
      return true;
    } catch {
      cloudAccountAutoLinkedKey = null;
      return false;
    }
  }

  async function ensureLocalMachinePublishedToCloud(): Promise<void> {
    if (
      daemonClientOnly.value ||
      isAndroidNativeApp() ||
      !cloudSession.value ||
      !isLocalhostUrl(settings.serverUrl) ||
      settings.simulatedOffline ||
      cloudSyncing.value ||
      Date.now() < cloudMachinePublishCooldownUntil
    ) {
      return;
    }
    const knownBundle = lastPulledCloudBundle ?? loadCachedDriveBundle();
    const needsPublish = needsCloudMachinePublish({
      cloudBundle: knownBundle,
      localManagedInfras: managedInfras.value,
      localInfra: localInfra.value,
      selfClientId: settings.clientId,
    });
    if (!needsPublish) return;
    cloudMachinePublishCooldownUntil = Date.now() + 30_000;
    await pushCloudBundleToDrive(true).catch(() => false);
  }

  function scheduleClientCloudVaultPush(): void {
    if (!isClientCloudNotesActive.value || settings.simulatedOffline) return;
    if (clientVaultPushTimer) clearTimeout(clientVaultPushTimer);
    clientVaultPushTimer = setTimeout(() => {
      clientVaultPushTimer = null;
      void pushCloudBundleToDrive(true);
    }, 1500);
  }

  clientNotesVault.onLocalMutation(() => {
    scheduleClientCloudVaultPush();
  });

  clientNotesVault.onChange((ev) => {
    if (ev.source !== 'remote' || typeof window === 'undefined') return;
    window.dispatchEvent(
      new CustomEvent('ae-notes-updated', {
        detail: {
          kind: 'tree_changed',
          eventType: 'notes.cloud_synced',
          project_id: ev.projectId,
          projectId: ev.projectId,
          rel_path: ev.relPath,
          payload: { rel_path: ev.relPath ?? null },
        },
      })
    );
    window.dispatchEvent(
      new CustomEvent('ae-specflow-updated', {
        detail: {
          project_id: ev.projectId,
          projectId: ev.projectId,
          force: true,
          payload: { action: 'cloud_synced' },
        },
      })
    );
  });

  async function ensureClientVaultReady(): Promise<void> {
    if (pendingClientVaultHydration) {
      await pendingClientVaultHydration.catch(() => {});
    }
    await clientNotesVault.ensureHydrated(clientNotesScopeKey());
  }

  async function getSpecFlowState(projectId?: string | null) {
    const pid = projectId ?? activeProject.value?.id ?? null;
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.getSpecFlowState(pid);
    }
    return api.getSpecFlowState(pid);
  }

  async function putSpecFlowState(
    sfState: import('@/types/specflow').SpecFlowState,
    projectId?: string | null,
    baseRevision?: number | null
  ) {
    const pid = projectId ?? activeProject.value?.id ?? null;
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.putSpecFlowState(sfState, pid, baseRevision);
    }
    return api.putSpecFlowState(sfState, pid, baseRevision);
  }

  async function mutateSpecFlowComment(
    req: import('@/types/specflow').SpecFlowCommentMutationRequest
  ) {
    const fullReq = {
      ...req,
      project_id: req.project_id ?? activeProject.value?.id ?? null,
    };
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.mutateSpecFlowComment(fullReq);
    }
    return api.mutateSpecFlowComment(fullReq);
  }

  async function saveSpecFlowMemory(
    req: import('@/types/specflow').SpecFlowMemorySaveRequest
  ) {
    const fullReq = {
      ...req,
      project_id: req.project_id ?? activeProject.value?.id ?? null,
    };
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.saveSpecFlowMemory(fullReq);
    }
    return api.saveSpecFlowMemory(fullReq);
  }

  async function getSpecFlowContext(specPath: string, projectId?: string | null) {
    const pid = projectId ?? activeProject.value?.id ?? null;
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.getSpecFlowContext(specPath, pid);
    }
    return api.getSpecFlowContext(specPath, pid);
  }

  async function putSpecFlowContext(
    req: import('@/types/specflow').SpecFlowContextWriteRequest
  ) {
    const fullReq = {
      ...req,
      project_id: req.project_id ?? activeProject.value?.id ?? null,
    };
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.putSpecFlowContext(fullReq);
    }
    return api.putSpecFlowContext(fullReq);
  }

  async function listSpecFlowTasks(projectId?: string | null, specPath?: string | null) {
    const pid = projectId ?? activeProject.value?.id ?? null;
    return api.listSpecFlowTasks(pid, specPath);
  }

  async function launchSpecFlowTask(
    req: import('@/types/specflow').LaunchExplorationTaskRequest
  ) {
    return api.launchSpecFlowTask({
      ...req,
      project_id: req.project_id ?? activeProject.value?.id ?? null,
    });
  }

  async function specFlowTaskAction(
    taskId: string,
    req: import('@/types/specflow').SpecFlowTaskActionRequest
  ) {
    return api.specFlowTaskAction(taskId, {
      ...req,
      project_id: req.project_id ?? activeProject.value?.id ?? null,
    });
  }

  async function promptAgent(agentId: string, request: PromptAgentRequest) {
    return queueCommand(
      { type: 'prompt_agent', agent_id: agentId, request },
      `Prompt agent ${agentId.slice(0, 12)}`
    );
  }

  /**
   * The server's answer for a sent command, or `null` if it has not arrived yet.
   *
   * `promptAgent` resolves as soon as the command is durably queued, which is what makes sending
   * instant and offline-safe — but it means the caller never sees whether the prompt was
   * delivered or parked in the agent's queue. This is how to find out.
   */
  async function waitForCommandAck(commandId: string, timeoutMs?: number) {
    return syncEngine.waitForAck(commandId, timeoutMs);
  }

  async function cancelQueuedOutboxCommand(commandId: string): Promise<boolean> {
    return syncEngine.cancelQueuedCommand(commandId);
  }

  async function shutdownAgent(agentId: string, opts?: { silent?: boolean }) {
    await api.shutdownAgent(agentId);
    explicitlyRemovedAgentIds.add(agentId);
    agents.value = agents.value.filter((a) => a.entity_id !== agentId);
    clawtreeSessions.value = clawtreeSessions.value.filter((c) => c.entity_id !== agentId);
    entities.value = entities.value.filter((e) => e.id !== agentId);
    if (!opts?.silent) {
      addToast('success', 'Agent shut down', agentId);
    }
    void refreshAll(true);
  }

  async function forkAgent(agentId: string): Promise<AgentSessionSpec> {
    const resp = await api.forkAgent(agentId);
    if (!agents.value.some((a) => a.entity_id === resp.agent.entity_id)) {
      agents.value = [resp.agent, ...agents.value];
    }
    addToast('success', 'Session forked', resp.agent.name || resp.agent.entity_id);
    void refreshAll(true);
    return resp.agent;
  }

  async function renameAgent(agentId: string, name: string): Promise<AgentSessionSpec> {
    const trimmed = name.trim();
    if (!trimmed) {
      throw new Error('Session name cannot be empty');
    }

    // Shown first, saved second. This used to await the round trip before changing anything, so
    // the reader watched the old name for however long the request took and could not tell a slow
    // save from one that had not registered. A rename only moves a label — nothing acts on it —
    // so the honest order is to show it, then put it back if the save fails.
    const target = agents.value.find((a) => a.entity_id === agentId);
    const renameTargets = {
      agent: target,
      clawtree: clawtreeSessions.value.find(
        (c) => c.entity_id === agentId || c.name === target?.clawtree_session
      ),
      entity: entities.value.find((e) => e.id === agentId),
    };
    const snapshot = applyRename(renameTargets, trimmed);
    // Invalidate any in-flight `refreshAll()` fetched before this rename so a lagging
    // `/api/v1/agents` response cannot overwrite the shown name back to the old one.
    refreshEpoch += 1;

    let resp: Awaited<ReturnType<typeof api.renameAgent>>;
    try {
      resp = await api.renameAgent(agentId, trimmed);
    } catch (err) {
      revertRename(renameTargets, snapshot);
      refreshEpoch += 1;
      scheduleOfflineSnapshotSave();
      throw err;
    }

    // The daemon is free to save something else — deduplicated, truncated — and when it does, the
    // name on screen is wrong and has to follow rather than be left looking accepted.
    const savedName = resp.agent?.name || trimmed;
    if (renameNeedsCorrection(trimmed, resp.agent?.name)) {
      applyRename(renameTargets, savedName);
    }
    scheduleOfflineSnapshotSave();
    return resp.agent;
  }

  async function setAgentPermissionMode(
    agentId: string,
    permissionMode: string
  ): Promise<{ agent: AgentSessionSpec; appliesNow: boolean }> {
    const res = await api.setAgentPermissionMode(agentId, permissionMode);
    refreshEpoch += 1;
    const target = agents.value.find((a) => a.entity_id === agentId);
    if (target) {
      target.permission_mode = res.agent?.permission_mode ?? permissionMode;
      target.yolo = res.agent?.yolo ?? permissionMode === 'yolo';
    }
    scheduleOfflineSnapshotSave();
    return { agent: res.agent, appliesNow: res.permission_mode_applies_now !== false };
  }

  async function setAgentModel(
    agentId: string,
    opts: { model: string | null; effort: string | null; restartTmux?: boolean }
  ): Promise<{
    agent: AgentSessionSpec;
    appliesNow: boolean;
    appliedLive: boolean;
    tmuxRestarted: boolean;
  }> {
    const res = await api.setAgentModel(agentId, {
      model: opts.model,
      effort: opts.effort,
      restart_tmux: opts.restartTmux,
    });
    refreshEpoch += 1;
    const target = agents.value.find((a) => a.entity_id === agentId);
    if (target) {
      target.model = res.agent?.model ?? opts.model ?? null;
      target.effort = res.agent?.effort ?? opts.effort ?? null;
    }
    scheduleOfflineSnapshotSave();
    return {
      agent: res.agent,
      appliesNow: res.model_applies_now !== false,
      appliedLive: Boolean(res.model_applied_live),
      tmuxRestarted: Boolean(res.tmux_restarted),
    };
  }

  async function interruptAgent(agentId: string) {
    // Optimistically clear working status right away for snappy UX
    const ag = agents.value.find((a) => a.entity_id === agentId);
    if (ag) ag.status = 'idle';
    const ct = clawtreeSessions.value.find((c) => c.entity_id === agentId);
    if (ct) ct.status = 'idle';

    await api.interruptAgent(agentId);
    addToast('info', 'Interrupted turn', ag?.name || agentId);
  }

  function setAgentQueue(
    agentId: string,
    items: QueuedPromptItem[],
    opts?: { serverSeq?: number; replaceOptimistic?: boolean }
  ): boolean {
    const incomingSeq = opts?.serverSeq;
    const lastSeq = lastQueueServerSeqByAgent.get(agentId);
    if (!shouldAcceptQueueServerSeq(incomingSeq, lastSeq)) {
      return false;
    }
    if (typeof incomingSeq === 'number' && Number.isFinite(incomingSeq)) {
      lastQueueServerSeqByAgent.set(
        agentId,
        lastSeq === undefined ? incomingSeq : Math.max(lastSeq, incomingSeq)
      );
    }
    const nowMs = Date.now();
    const dismissedMap = dismissedQueueIdsByAgent.get(agentId);
    const filtered = filterDismissedQueueItems(items, dismissedMap, nowMs);
    let nextItems = filtered;
    if (!opts?.replaceOptimistic) {
      const prevItems = agentQueues.value[agentId] ?? [];
      if (prevItems.some((q) => q.id.startsWith('opt-q-'))) {
        const inFlightOutboxCommandIds = new Set<string>();
        const inFlightOutboxNorms = new Set<string>();
        for (const e of outbox.value) {
          if (
            e.command.action.type === 'prompt_agent' &&
            e.command.action.agent_id === agentId &&
            (e.status === 'queued' || e.status === 'in_flight' || e.status === 'ambiguous_retry')
          ) {
            inFlightOutboxCommandIds.add(e.command.command_id);
            const norm = normalizeQueuedPromptText(e.command.action.request.prompt);
            if (norm) inFlightOutboxNorms.add(norm);
          }
        }
        nextItems = retainInFlightOptimisticQueueItems({
          previousItems: prevItems,
          incomingItems: filtered,
          nowMs,
          ackedCommandIds: ackedCommandIds.value,
          inFlightOutboxCommandIds,
          inFlightOutboxNorms,
          dismissedIds: dismissedMap,
        });
      }
    }
    queueMutationSeqByAgent.set(agentId, (queueMutationSeqByAgent.get(agentId) ?? 0) + 1);
    agentQueues.value = {
      ...agentQueues.value,
      [agentId]: nextItems,
    };
    scheduleOfflineSnapshotSave();
    return true;
  }

  const inFlightQueueLoads = new Map<string, Promise<QueuedPromptItem[] | null>>();

  /**
   * Lightweight queue fetch (`GET /api/v1/agents/{id}/queue`) that returns in ~15ms instead of
   * waiting behind full remote `/transcript` parsing after a client reload or session switch.
   */
  async function loadAgentQueue(agentId: string): Promise<QueuedPromptItem[] | null> {
    if (!agentId || settings.simulatedOffline) return null;
    if (!isTauriRuntime() && isAndroidNativeApp() && isLocalhostUrl(settings.serverUrl)) {
      return null;
    }
    const existing = inFlightQueueLoads.get(agentId);
    if (existing) return existing;
    const startSeq = getQueueMutationSeq(agentId);
    const run = api
      .listAgentQueue(agentId)
      .then((res) => {
        const items = Array.isArray(res.items) ? res.items : [];
        if (getQueueMutationSeq(agentId) === startSeq) {
          setAgentQueue(agentId, items);
        }
        return items;
      })
      .catch(() => null)
      .finally(() => {
        if (inFlightQueueLoads.get(agentId) === run) {
          inFlightQueueLoads.delete(agentId);
        }
      });
    inFlightQueueLoads.set(agentId, run);
    return run;
  }

  function queuedCountForAgent(entityId?: string | null): number {
    if (!entityId) return 0;
    const serverItems = agentQueues.value[entityId] ?? [];
    const seen = new Set(
      serverItems.map((q) => q.prompt.trim().replace(/\s+/g, ' '))
    );
    let extraOutbox = 0;
    for (const entry of outbox.value) {
      if (
        entry.status !== 'failed' &&
        entry.command.action.type === 'prompt_agent' &&
        entry.command.action.agent_id === entityId
      ) {
        const norm = entry.command.action.request.prompt.trim().replace(/\s+/g, ' ');
        if (norm && !seen.has(norm)) {
          seen.add(norm);
          extraOutbox += 1;
        }
      }
    }
    return serverItems.length + extraOutbox;
  }

  async function sendQueuedPromptNow(agentId: string, queueId: string) {
    const ag = agents.value.find((a) => a.entity_id === agentId);
    if (ag) ag.status = 'working';
    const res = await api.sendQueuedPromptNow(agentId, queueId);
    markQueueItemDismissed(agentId, queueId);
    setAgentQueue(agentId, res.items ?? [], { serverSeq: res.seq });
    return res;
  }

  async function deleteQueuedPrompt(agentId: string, queueId: string) {
    const prev = agentQueues.value[agentId] ?? [];
    markQueueItemDismissed(agentId, queueId);
    setAgentQueue(
      agentId,
      prev.filter((q) => q.id !== queueId)
    );
    const res = await api.deleteQueuedPrompt(agentId, queueId);
    setAgentQueue(agentId, res.items ?? [], { serverSeq: res.seq });
  }

  async function updateAgentQueuedPrompt(agentId: string, queueId: string, prompt: string) {
    const prev = agentQueues.value[agentId] ?? [];
    setAgentQueue(
      agentId,
      prev.map((q) => (q.id === queueId ? { ...q, prompt } : q))
    );
    const res = await api.updateAgentQueuedPrompt(agentId, queueId, prompt);
    setAgentQueue(agentId, res.items ?? [], { serverSeq: res.seq });
    return res;
  }

  async function holdQueuedPrompt(agentId: string, queueId: string, hold: boolean) {
    const res = await api.holdAgentQueuedPrompt(agentId, queueId, hold);
    if (res.items) setAgentQueue(agentId, res.items, { serverSeq: res.seq });
  }

  async function getAgentGoal(agentId: string) {
    const res = await api.getAgentGoal(agentId);
    const ag = agents.value.find((a) => a.entity_id === agentId);
    if (ag) ag.active_goal = res.goal ?? null;
    return res;
  }

  async function setAgentGoal(
    agentId: string,
    req: {
      objective: string;
      criteria?: string | null;
      max_iterations?: number;
      delay_secs?: number;
    }
  ) {
    const res = await api.setAgentGoal(agentId, req);
    const ag = agents.value.find((a) => a.entity_id === agentId);
    if (ag) ag.active_goal = res.goal;
    return res;
  }

  async function stopAgentGoal(
    agentId: string,
    status?: 'paused' | 'cancelled' | 'completed' | string
  ) {
    const res = await api.stopAgentGoal(agentId, status);
    const ag = agents.value.find((a) => a.entity_id === agentId);
    if (ag) ag.active_goal = res.goal ?? null;
    return res;
  }

  async function getAgentBackground(agentId: string): Promise<AgentBackgroundActivity> {
    return api.getAgentBackground(agentId);
  }

  async function respondAgentApproval(
    agentId: string,
    req: {
      choice?: string;
      decision?: 'allow_once' | 'allow_always' | 'deny' | string;
      always_allow?: boolean;
      tool_pattern?: string | null;
      scope?: string | null;
      runtime?: string | null;
      keys?: string | null;
      option_index?: number | null;
    }
  ) {
    const res = await api.respondAgentApproval(agentId, req);
    if (res.saved_rule) {
      toolAllowRules.value = [
        res.saved_rule,
        ...toolAllowRules.value.filter((r) => r.id !== res.saved_rule!.id),
      ];
    }
    return res;
  }

  async function uploadAgentAttachment(
    agentId: string,
    payload: { filename?: string; mime_type: string; data_base64: string }
  ) {
    return api.uploadAgentAttachment(agentId, payload);
  }

  async function getAgentTranscript(
    agentId: string,
    opts?: { limit?: number; beforeIndex?: number; beforeId?: string; signal?: AbortSignal }
  ) {
    return api.getAgentTranscript(agentId, opts);
  }

  async function captureAgentTmux(agentId: string) {
    return api.captureAgentTmux(agentId);
  }

  async function sendAgentTmux(agentId: string, keys: string, enter = true) {
    return api.sendAgentTmux(agentId, keys, enter);
  }

  async function decideApproval(approvalId: string, decision: DecideApprovalRequest) {
    const idx = approvals.value.findIndex((a) => a.id === approvalId);
    const prevItem = idx >= 0 ? { ...approvals.value[idx] } : null;
    const payload: DecideApprovalRequest = {
      ...decision,
      decided_by: decision.decided_by ?? settings.operatorName,
    };

    // Optimistic 0ms UI update so clicking a question option or approval feels instantaneous.
    if (idx >= 0) {
      const next = [...approvals.value];
      const optimistic: ApprovalItem = {
        ...next[idx],
        status: decision.approve ? 'approved' : 'denied',
        decision_note: decision.note ?? next[idx].decision_note ?? null,
        updated_at: new Date().toISOString(),
      };
      next[idx] = optimistic;
      approvals.value = next;
      terminalApprovalsCache.set(approvalId, { item: optimistic, at: Date.now() });
      pendingApprovalsSeenAt.delete(approvalId);
    }

    // When live online, submit directly to /api/v1/approvals/:id/decide for 0ms turnaround.
    // If a tunnel blackhole hits mid-flight (network/timeout error, NOT a 4xx business rejection),
    // keep the optimistic state and fall through into the durable UUIDv7 outbox instead of
    // losing the user's approval!
    if (!settings.simulatedOffline && syncState.value === 'live_sse') {
      try {
        const res = await api.decideApprovalDirect(approvalId, payload);
        if (res.approval) {
          upsertApprovalLocal(res.approval);
          if (formatKind(res.approval.kind) === 'code_review') {
            const exec =
              res.approval.execution_result &&
              typeof res.approval.execution_result === 'object' &&
              !Array.isArray(res.approval.execution_result)
                ? (res.approval.execution_result as Record<string, unknown>)
                : null;
            const deliveryMode = typeof exec?.delivery_mode === 'string' ? exec.delivery_mode : null;
            const agentLabel =
              (typeof exec?.notified_agent_name === 'string' && exec.notified_agent_name) ||
              (typeof exec?.notified_agent_id === 'string' && exec.notified_agent_id) ||
              'agent';
            const execErr = typeof exec?.error === 'string' ? exec.error : null;

            if (execErr) {
              const suffix =
                deliveryMode === 'queued'
                  ? ` Queued for ${agentLabel} to resolve.`
                  : deliveryMode === 'sent'
                    ? ` Sent to ${agentLabel} to resolve.`
                    : '';
              addToast('warning', 'Code review execution failed', `${execErr}${suffix}`);
            } else if (!decision.approve) {
              const detail =
                deliveryMode === 'queued'
                  ? `${agentLabel} is busy — feedback added to its queue.`
                  : deliveryMode === 'sent'
                    ? `Sent directly to ${agentLabel} to start working.`
                    : 'Review marked as changes requested.';
              addToast('info', 'Changes requested', detail);
            } else {
              const detail =
                deliveryMode === 'queued'
                  ? `Approved — queued follow-up for ${agentLabel}.`
                  : deliveryMode === 'sent'
                    ? `Approved — ${agentLabel} notified.`
                    : 'Code review approved and executed.';
              addToast('success', 'Code review approved', detail);
            }
          }
        }
        return res;
      } catch (err) {
        const isClientRejection =
          err instanceof ApiHttpError && err.status >= 400 && err.status < 500 && err.status !== 408;
        if (isClientRejection) {
          terminalApprovalsCache.delete(approvalId);
          if (prevItem) {
            const curIdx = approvals.value.findIndex((a) => a.id === approvalId);
            if (curIdx >= 0) {
              const next = [...approvals.value];
              next[curIdx] = prevItem;
              approvals.value = next;
            }
          }
          throw err;
        }
        // Network/tunnel drop or 5xx: fall through to durable IndexedDB outbox so the approval
        // survives underground reloads and replays idempotently once signal returns.
      }
    }

    return queueCommand(
      {
        type: 'decide_approval',
        approval_id: approvalId,
        decision: payload,
      },
      `${decision.approve ? 'Approve' : 'Deny'}: ${prevItem?.title ?? approvalId.slice(0, 12)}`
    );
  }

  async function invokeToolQueued(
    toolName: string,
    args: JsonValue,
    requesterEntityId?: string | null,
    projectId?: string | null
  ) {
    return queueCommand(
      {
        type: 'invoke_tool',
        tool_name: toolName,
        requester_entity_id: requesterEntityId ?? null,
        project_id: projectId ?? null,
        args,
      },
      `Invoke tool ${toolName}`
    );
  }

  async function clawtreeSend(req: ClawtreeSendRequest) {
    return queueCommand(
      { type: 'clawtree_send', to: req.to, message: req.message },
      `Clawtree → ${req.to}`
    );
  }

  async function cancelQueuedCommand(commandId: string) {
    const ok = await syncEngine.cancelQueuedCommand(commandId);
    if (ok) addToast('info', 'Cancelled queued command', commandId.slice(0, 8));
    return ok;
  }

  async function discardOutboxCommand(commandId: string) {
    const ok = await syncEngine.discardOutboxCommand(commandId);
    if (ok) addToast('info', 'Discarded outbox entry', commandId.slice(0, 8));
    return ok;
  }

  async function dismissFailedCommand(commandId: string) {
    await syncEngine.dismissFailedCommand(commandId);
  }

  async function retryFailedWithNewId(commandId: string) {
    await syncEngine.retryFailedWithNewId(commandId);
  }

  // --------------------------------------------------------------------------
  // Direct Admin / Provisioning Actions (Hosts, Infra, Tools, Permissions)
  // --------------------------------------------------------------------------

  async function upsertHost(spec: HostSpec): Promise<HostSpec> {
    const { host } = await api.upsertHost(spec);
    await refreshAll(true);
    addToast('success', `Host "${host.name}" saved`, `${host.provider} • ${host.lockai_endpoint}`);
    return host;
  }

  async function probeHostStatus(hostId: string): Promise<HostRuntimeStatus> {
    const status = await api.hostStatus(hostId);
    hostStatuses.value = { ...hostStatuses.value, [hostId]: status };
    return status;
  }

  async function spinUpHost(hostId: string): Promise<HostRuntimeStatus> {
    const status = await api.hostSpinUp(hostId);
    hostStatuses.value = { ...hostStatuses.value, [hostId]: status };
    addToast('success', `Host "${hostId}" started`, status.detail ?? status.endpoint);
    return status;
  }

  async function spinDownHost(hostId: string): Promise<HostRuntimeStatus> {
    const status = await api.hostSpinDown(hostId);
    hostStatuses.value = { ...hostStatuses.value, [hostId]: status };
    addToast('info', `Host "${hostId}" stopped`, status.detail ?? status.endpoint);
    return status;
  }

  async function ingestInfraTelemetry(payload: InfraTelemetryIngest): Promise<InfraSnapshot> {
    const { snapshot } = await api.ingestInfra(payload);
    await refreshAll(true);
    return snapshot;
  }

  async function sendSampleUpsTelemetry(mode: 'ob' | 'ob_lb' | 'ol') {
    const isOutage = mode === 'ob' || mode === 'ob_lb';
    const isLow = mode === 'ob_lb';
    const payload: InfraTelemetryIngest = {
      node_id: 'rack-ups-01',
      name: 'APC Smart-UPS 1500 (Rack 1)',
      kind: 'ups',
      health: isLow ? 'critical' : isOutage ? 'warning' : 'healthy',
      ups: {
        status: isLow ? 'OB LB' : isOutage ? 'OB' : 'OL',
        battery_charge_pct: isLow ? 14.0 : isOutage ? 78.5 : 100.0,
        battery_runtime_sec: isLow ? 290 : isOutage ? 2280 : 3960,
        load_pct: isOutage ? 44.2 : 36.8,
        input_voltage: isOutage ? 0.0 : 120.4,
        output_watts: isOutage ? 442 : 368,
      },
      labels: {
        location: 'homelab-rack-1',
        source: 'nut-upsc',
      },
    };
    const snap = await ingestInfraTelemetry(payload);
    addToast(
      isLow ? 'danger' : isOutage ? 'warning' : 'success',
      isLow
        ? 'UPS Critical Low Battery (OB LB) ingested'
        : isOutage
          ? 'UPS On-Battery (OB) alert ingested'
          : 'UPS restored to AC Online (OL)',
      `${snap.name} • ${snap.ups?.battery_charge_pct ?? 0}%`
    );
    return snap;
  }

  async function registerTool(tool: ToolDefinition): Promise<ToolDefinition> {
    const { tool: saved } = await api.registerTool(tool);
    tools.value = [saved, ...tools.value.filter((t) => t.name !== saved.name)];
    await refreshAll(true);
    addToast('success', `Tool "${saved.name}" registered`, saved.enabled ? 'Enabled' : 'Pending opt-in approval');
    return saved;
  }

  async function upsertPermission(rule: PermissionRule): Promise<PermissionRule> {
    const { rule: saved } = await api.upsertPermission(rule);
    permissions.value = [saved, ...permissions.value.filter((r) => r.id !== saved.id)];
    await refreshAll(true);
    addToast('success', `Policy rule saved`, `${saved.subject} → ${saved.capability} (${saved.effect})`);
    return saved;
  }

  async function listToolPermissions(): Promise<ToolAllowRule[]> {
    const rules = await api.listToolPermissions();
    toolAllowRules.value = rules;
    return rules;
  }

  async function addToolPermission(req: {
    tool_pattern: string;
    scope?: string;
    runtime?: string;
  }) {
    const res = await api.addToolPermission(req);
    if (Array.isArray(res.rules)) {
      toolAllowRules.value = res.rules;
    } else if (res.rule) {
      toolAllowRules.value = [
        res.rule,
        ...toolAllowRules.value.filter((r) => r.id !== res.rule.id),
      ];
    }
    return res;
  }

  async function deleteToolPermission(id: string) {
    const res = await api.deleteToolPermission(id);
    if (Array.isArray(res.rules)) {
      toolAllowRules.value = res.rules;
    } else {
      toolAllowRules.value = toolAllowRules.value.filter((r) => r.id !== id);
    }
    return res;
  }

  async function registerBuiltinInvoiceWorkflow() {
    const now = new Date().toISOString();
    const createDraftTool: ToolDefinition = {
      name: 'invoice.create_draft',
      provider_id: 'metrodeck-tools-invoice',
      category: 'billing',
      description: 'Generate a structured invoice draft for operator phone review before sending.',
      args_hint: '{"client": "XYZ Corp", "amount": 4250, "currency": "USD", "memo": "Q4 Sprint"}',
      transport: 'builtin',
      endpoint: '',
      args: [],
      timeout_ms: 15000,
      default_effect: 'allow',
      expose_to_lockai: true,
      declared_permissions: {
        lockai_capabilities: ['invoice.create_draft'],
        required_domains: [],
        required_secrets: [],
        requires_operator_opt_in: false,
      },
      review_workflow: {
        follow_up_tool: 'invoice.send',
        review_title: 'Review & Send Invoice',
        notify_priority: 'high',
      },
      enabled: true,
      metadata: { phase: '1-draft' },
      registered_at: now,
    };

    const sendTool: ToolDefinition = {
      name: 'invoice.send',
      provider_id: 'metrodeck-tools-invoice',
      category: 'billing',
      description: 'Trusted host-only follow-up tool that dispatches an approved invoice.',
      args_hint: '{"draft_id": "INV-...", "client": "XYZ Corp", "amount": 4250, "memo": "..."}',
      transport: 'builtin',
      endpoint: '',
      args: [],
      timeout_ms: 15000,
      default_effect: 'require_approval',
      expose_to_lockai: false,
      declared_permissions: {
        lockai_capabilities: [],
        required_domains: ['api.stripe.com'],
        required_secrets: ['STRIPE_API_KEY'],
        requires_operator_opt_in: false,
      },
      review_workflow: null,
      enabled: true,
      metadata: { phase: '2-send' },
      registered_at: now,
    };

    await api.registerTool(createDraftTool);
    await api.registerTool(sendTool);
    await api.upsertPermission({
      id: 'rule_allow_invoice_draft',
      subject: '*',
      capability: 'invoice.create_draft',
      effect: 'allow',
      expires_at: null,
      reason: 'Allow agents to draft invoices for 2-phase human review',
    });
    await refreshAll(true);
    addToast(
      'success',
      '2-Phase Invoice Workflow enabled',
      'invoice.create_draft → Human Review → invoice.send ready.'
    );
  }

  async function registerBuiltinSttTool() {
    const now = new Date().toISOString();
    await api.registerTool({
      name: 'stt.transcribe',
      provider_id: 'metrodeck-tools-stt',
      category: 'voice',
      description: 'Speech-to-text transcription for commuter mobile voice prompts.',
      args_hint: '{"audio_b64": "...", "language": "en"}',
      transport: 'builtin',
      endpoint: '',
      args: [],
      timeout_ms: 20000,
      default_effect: 'allow',
      expose_to_lockai: false,
      declared_permissions: {
        lockai_capabilities: [],
        required_domains: [],
        required_secrets: [],
        requires_operator_opt_in: false,
      },
      review_workflow: null,
      enabled: true,
      metadata: { engine: 'whisper-local' },
      registered_at: now,
    });
    await api.upsertPermission({
      id: 'rule_allow_stt',
      subject: '*',
      capability: 'stt.*',
      effect: 'allow',
      expires_at: null,
      reason: 'Allow voice-to-text transcription for operator prompts',
    });
    await refreshAll(true);
    addToast('success', 'STT Voice Tool enabled', 'stt.transcribe is now active.');
  }

  async function triggerDemoInvoiceDraft() {
    const hasInvoice = tools.value.some((t) => t.name === 'invoice.create_draft' && t.enabled);
    if (!hasInvoice) {
      await registerBuiltinInvoiceWorkflow();
    }
    const resp = await api.invokeTool('invoice.create_draft', {
      tool_name: 'invoice.create_draft',
      requester_entity_id: agents.value[0]?.entity_id ?? null,
      project_id: projects.value[0]?.id ?? null,
      args: {
        client: 'XYZ Corp',
        recipient: 'billing@xyzcorp.example',
        amount: 4250.0,
        currency: 'USD',
        memo: 'November sprint — API architecture & sync hardening',
        line_items: [
          { description: 'Backend API Architecture (20h @ $175)', amount: 3500 },
          { description: 'Offline Sync Hardening (5h @ $150)', amount: 750 },
        ],
      },
    });
    await refreshAll(true);
    addToast(
      'info',
      'Demo Invoice Draft created',
      resp.approval_id
        ? `Approval ${resp.approval_id.slice(0, 12)} queued for review.`
        : 'Check Pending Approvals.'
    );
    return resp;
  }

  // --------------------------------------------------------------------------
  // AI Provider Integrations (Isolated Credentials & Interactive Login)
  // --------------------------------------------------------------------------

  async function refreshIntegrations() {
    const res = await api.listIntegrations();
    integrations.value = res.integrations ?? [];
    if (Array.isArray(res.peer_integrations)) {
      const peerMap: Record<string, ProviderIntegration[]> = { ...peerIntegrationsByInfra.value };
      for (const bucket of res.peer_integrations) {
        if (bucket?.infra_id) {
          peerMap[bucket.infra_id] = bucket.integrations ?? [];
        }
      }
      peerIntegrationsByInfra.value = peerMap;
    }
    const loginMap: Record<string, ProviderLoginSession> = {};
    for (const l of res.active_logins ?? []) {
      loginMap[l.integration_id] = l;
    }
    activeLogins.value = loginMap;
    return res.integrations;
  }

  async function upsertIntegration(req: UpsertProviderIntegrationRequest) {
    const res = await api.upsertIntegration(req);
    await refreshIntegrations();
    addToast('success', 'Integration saved', `${res.integration.name} ready for login.`);
    return res.integration;
  }

  async function deleteIntegration(id: string) {
    await api.deleteIntegration(id);
    delete activeLogins.value[id];
    await refreshIntegrations();
    addToast('info', 'Integration removed', 'Isolated credential profile wiped.');
  }

  async function refreshMcpIntegrations() {
    const res = await api.listMcpIntegrations();
    mcpIntegrations.value = res.mcps ?? [];
    return mcpIntegrations.value;
  }

  async function upsertMcpIntegration(req: UpsertMcpIntegrationRequest) {
    const res = await api.upsertMcpIntegration(req);
    await Promise.all([refreshMcpIntegrations(), refreshAll(true)]);
    addToast('success', 'MCP server saved', `${res.mcp.name} (${res.mcp.server_key}) configured.`);
    return res.mcp;
  }

  async function patchMcpIntegration(id: string, req: UpdateMcpIntegrationRequest) {
    const res = await api.patchMcpIntegration(id, req);
    await Promise.all([refreshMcpIntegrations(), refreshAll(true)]);
    return res.mcp;
  }

  async function deleteMcpIntegration(id: string) {
    await api.deleteMcpIntegration(id);
    await Promise.all([refreshMcpIntegrations(), refreshAll(true)]);
    addToast('info', 'MCP server removed', 'Removed MCP integration and host vault secrets.');
  }

  async function setAgentMcps(agentId: string, mcpIds: string[]) {
    const res = await api.setAgentMcps(agentId, mcpIds);
    const ag = agents.value.find((a) => a.entity_id === agentId);
    if (ag) {
      ag.mcp_ids = res.agent.mcp_ids ?? mcpIds;
    }
    await refreshMcpIntegrations();
    return res.agent;
  }

  async function startIntegrationLogin(id: string, req: StartProviderLoginRequest = {}) {
    const res = await api.startIntegrationLogin(id, req);
    activeLogins.value = { ...activeLogins.value, [id]: res.login };
    await refreshIntegrations();
    return res.login;
  }

  async function pollIntegrationLogin(id: string) {
    const res = await api.getIntegrationLogin(id);
    if (res.login) {
      activeLogins.value = { ...activeLogins.value, [id]: res.login };
    }
    const idx = integrations.value.findIndex((i) => i.id === id);
    if (idx >= 0) {
      const next = [...integrations.value];
      next[idx] = res.integration;
      integrations.value = next;
    }
    return res;
  }

  async function sendIntegrationLoginInput(id: string, input: string) {
    await api.sendIntegrationLoginInput(id, input);
  }

  async function cancelIntegrationLogin(id: string) {
    await api.cancelIntegrationLogin(id);
    await refreshIntegrations();
  }

  async function openIntegrationLoginBrowser(id: string) {
    return api.openIntegrationLoginBrowser(id);
  }

  async function setIntegrationCredentials(id: string, req: SetProviderCredentialsRequest) {
    const res = await api.setIntegrationCredentials(id, req);
    await refreshIntegrations();
    addToast('success', 'Credentials saved', `${res.integration.name} is connected (isolated vault).`);
    return res.integration;
  }

  async function verifyIntegration(id: string) {
    const res = await api.verifyIntegration(id);
    await refreshIntegrations();
    addToast(
      res.integration.status === 'connected' ? 'success' : 'warning',
      `${res.integration.name}: ${res.integration.status}`,
      res.integration.account_label ?? res.integration.last_error ?? undefined
    );
    return res.integration;
  }

  async function logoutIntegration(id: string) {
    const res = await api.logoutIntegration(id);
    delete activeLogins.value[id];
    await refreshIntegrations();
    addToast('info', 'Logged out', `${res.integration.name} isolated credentials cleared.`);
    return res.integration;
  }

  async function setAgentIntegration(agentId: string, integrationId: string | null) {
    const res = await api.setAgentIntegration(agentId, integrationId, true);
    const idx = agents.value.findIndex((a) => a.entity_id === agentId);
    if (idx >= 0) {
      const next = [...agents.value];
      next[idx] = res.agent;
      agents.value = next;
    }
    const target = integrations.value.find((i) => i.id === integrationId);
    const targetHint =
      target?.credential_hint && !/^oauth(\s*\(.*\))?$/i.test(target.credential_hint.trim())
        ? target.credential_hint
        : null;
    const accName = target?.account_label || targetHint || target?.name || 'Default';
    addToast('success', 'Session account updated', `Switched to ${accName}.`);
    return res.agent;
  }

  async function setAgentTransport(
    agentId: string,
    transport: 'acp' | 'tmux'
  ): Promise<AgentSessionSpec> {
    refreshEpoch += 1;
    const res = await api.setAgentTransport(agentId, transport);
    refreshEpoch += 1;
    const idx = agents.value.findIndex((a) => a.entity_id === agentId);
    if (idx >= 0) {
      const next = [...agents.value];
      next[idx] = res.agent;
      agents.value = next;
    }
    addToast(
      'success',
      transport === 'acp' ? 'Switched to ACP Mode' : 'Switched to Terminal Mode',
      transport === 'acp'
        ? 'Direct JSON-RPC streaming & native approvals active on the same conversation.'
        : 'Interactive tmux terminal active on the same conversation.'
    );
    return res.agent;
  }

  /** `infraId`: the peer machine the account is signed in on (null = this daemon). */
  async function syncIntegrationSessions(integrationId: string, infraId: string | null = null) {
    const res = await api.syncIntegrationSessions(integrationId, true, true, infraId);
    await refreshAll(true);
    const resHint =
      res.integration.credential_hint &&
      !/^oauth(\s*\(.*\))?$/i.test(res.integration.credential_hint.trim())
        ? res.integration.credential_hint
        : null;
    const accName = res.integration.account_label || resHint || res.integration.name;
    const where = infraId
      ? managedInfras.value.find((m) => m.id === infraId)?.name || infraId
      : null;
    const already = res.already_on_count ?? 0;
    const plural = (n: number) => `${n} session${n === 1 ? '' : 's'}`;
    const alreadyNote = already > 0 ? ` ${plural(already)} already used it.` : '';
    if (res.updated_count === 0) {
      addToast(
        'info',
        already > 0 ? 'Already in sync' : 'No sessions to switch',
        already > 0
          ? `All ${plural(already)}${where ? ` on ${where}` : ''} already use ${accName}.`
          : `${accName} is now the default${where ? ` on ${where}` : ''}, but no sessions ${
              where ? 'there' : 'on this machine'
            } use this runtime.`
      );
    } else {
      addToast(
        'success',
        `Switched ${plural(res.updated_count)}`,
        `Matching sessions${where ? ` on ${where}` : ''} and the default now use ${accName}.${alreadyNote}`
      );
    }
    return res;
  }

  // --------------------------------------------------------------------------
  // GitHub / GitLab Repositories & Project Git Operations
  // --------------------------------------------------------------------------

  async function listIntegrationRepos(integrationId: string): Promise<GitRepoSummary[]> {
    return api.listIntegrationRepos(integrationId);
  }

  async function createIntegrationRepo(
    integrationId: string,
    req: CreateRemoteRepoRequest
  ): Promise<GitRepoSummary> {
    const res = await api.createIntegrationRepo(integrationId, req);
    addToast('success', 'Repository created', res.repo.full_name);
    return res.repo;
  }

  async function projectWorkspaceInfo(projectId: string, subpath?: string) {
    return api.projectWorkspaceInfo(projectId, subpath);
  }

  async function projectCodeOverview(projectId: string, repoId?: string | null) {
    return api.projectCodeOverview(projectId, repoId);
  }

  async function projectCodeDiff(
    projectId: string,
    subpath: string,
    opts?: { repo?: string | null; scope?: 'working' | 'commit'; sha?: string | null }
  ) {
    return api.projectCodeDiff(projectId, subpath, opts);
  }

  async function projectReadFile(projectId: string, subpath: string, repoId?: string | null) {
    return api.projectReadFile(projectId, subpath, repoId);
  }

  async function notesList(projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.listNotes(projectId);
    }
    return api.notesList(projectId);
  }

  async function notesReadFile(path: string, projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.readNote(path, projectId);
    }
    return api.notesReadFile(path, projectId);
  }

  async function notesWriteFile(
    path: string,
    content: string,
    projectId?: string | null,
    baseVersion?: number | null
  ) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.writeNote(path, content, projectId, { baseVersion });
    }
    return api.notesWriteFile(path, content, projectId, baseVersion);
  }

  async function notesCreateFolder(path: string, projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.createFolder(path, projectId);
    }
    return api.notesCreateFolder(path, projectId);
  }

  async function notesDeleteEntry(path: string, projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.deleteEntry(path, projectId);
    }
    return api.notesDeleteEntry(path, projectId);
  }

  async function notesHistory(path: string, projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.getHistory(path, projectId);
    }
    return api.notesHistory(path, projectId);
  }

  async function notesCheckpoint(payload: {
    project_id?: string | null;
    path: string;
    session_name: string;
    session_id?: string | null;
    runtime?: string | null;
  }) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.checkpoint(payload);
    }
    return api.notesCheckpoint(payload);
  }

  async function notesUndo(path: string, projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.undo(path, projectId);
    }
    return api.notesUndo(path, projectId);
  }

  async function notesRestore(path: string, versionId: string, projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.restore(path, versionId, projectId);
    }
    return api.notesRestore(path, versionId, projectId);
  }

  async function notesMoveEntry(fromPath: string, toFolder: string, projectId?: string | null) {
    if (isClientCloudNotesActive.value) {
      await ensureClientVaultReady();
      return clientNotesVault.moveEntry(fromPath, toFolder, projectId);
    }
    return api.notesMoveEntry(fromPath, toFolder, projectId);
  }

  async function exportNotesKeep(projectId?: string | null, path?: string | null) {
    return api.exportNotesKeep(projectId, path);
  }

  async function syncNotesGoogleDrive(
    req: {
      project_id?: string | null;
      direction?: 'push' | 'pull' | 'both' | string;
      folder_name?: string | null;
      access_token?: string | null;
    } = {}
  ) {
    const res = await api.syncNotesGoogleDrive(req);
    if (
      res &&
      typeof res === 'object' &&
      (res as { ok?: boolean; needs_reauth?: boolean; session_expired?: boolean; error?: string }).ok === false &&
      ((res as { session_expired?: boolean }).session_expired === true ||
        ((res as { needs_reauth?: boolean }).needs_reauth === true &&
          isSessionExpiredSyncError((res as { error?: string }).error)))
    ) {
      await refreshAccountProfile().catch(() => null);
      await refreshStorageStatus().catch(() => null);
    }
    return res;
  }

  async function projectGitStatus(projectId: string): Promise<GitStatusResponse> {
    return api.projectGitStatus(projectId);
  }

  async function projectGitInit(
    projectId: string,
    setup: ProjectGitSetup
  ): Promise<{ project: Project; operation: GitOperationResponse }> {
    const res = await api.projectGitInit(projectId, setup);
    await refreshAll(true);
    addToast('success', 'Git hooked up', res.project.workspace_seed ?? res.operation.local_path);
    return res;
  }

  async function projectGitFetch(
    projectId: string,
    req: GitFetchRequest = {}
  ): Promise<GitOperationResponse> {
    const res = await api.projectGitFetch(projectId, req);
    addToast('success', 'Git fetch complete', res.operation.branch ?? res.operation.remote ?? undefined);
    return res.operation;
  }

  async function projectGitPull(
    projectId: string,
    req: GitPullRequest = {}
  ): Promise<GitOperationResponse> {
    const res = await api.projectGitPull(projectId, req);
    addToast('success', 'Git pull complete', res.operation.stdout || res.operation.branch || undefined);
    return res.operation;
  }

  async function projectGitPush(
    projectId: string,
    req: GitPushRequest = {}
  ): Promise<GitOperationResponse> {
    const res = await api.projectGitPush(projectId, req);
    addToast('success', 'Git push complete', res.operation.branch ?? res.operation.remote ?? undefined);
    return res.operation;
  }

  async function switchProjectGitAccount(
    projectId: string,
    req: {
      integration_id: string;
      scope?: 'project' | 'repo' | 'global' | string | null;
      resource_id?: string | null;
      remote_url?: string | null;
      configure_credential_helper?: boolean;
    }
  ) {
    const res = await api.switchProjectGitAccount(projectId, req);
    if (res.project) {
      projects.value = projects.value.map((p) => (p.id === res.project!.id ? res.project! : p));
    }
    return res;
  }

  // --------------------------------------------------------------------------
  // Session Limits & Unified API Spend Bar
  // --------------------------------------------------------------------------

  async function loadUsage(): Promise<UsageSummaryResponse | null> {
    const summary = await api.getUsageSummary();
    return applyUsageSummary(summary);
  }

  async function refreshUsage(): Promise<UsageSummaryResponse | null> {
    const summary = await api.refreshUsageSummary();
    return applyUsageSummary(summary);
  }

  async function recordUsage(req: RecordUsageRequest): Promise<UsageSummaryResponse> {
    const res = await api.recordUsage(req);
    return applyUsageSummary(res.summary, { authoritative: true });
  }

  async function updateUsageConfig(req: UpdateUsageConfigRequest): Promise<UsageSummaryResponse> {
    const summary = await api.updateUsageConfig(req);
    const applied = applyUsageSummary(summary, { authoritative: true });
    addToast('success', 'Limits & budget updated');
    return applied;
  }

  // --------------------------------------------------------------------------
  // Project Orchestrator & Per-Project Default Quick-Send Session
  // --------------------------------------------------------------------------

  const DEFAULT_SESSION_STORAGE_KEY = 'ae_default_session_by_project_v1';

  function loadDefaultSessionMap(): Record<string, string> {
    try {
      const raw = localStorage.getItem(DEFAULT_SESSION_STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw) as Record<string, string>;
        if (parsed && typeof parsed === 'object') return parsed;
      }
    } catch {
      // ignore
    }
    return {};
  }

  const defaultSessionByProject = ref<Record<string, string>>(loadDefaultSessionMap());

  function isOrchestratorRole(role?: string | null): boolean {
    const r = (role ?? '').trim().toLowerCase();
    return r === 'orchestrator' || r === 'project-orchestrator' || r === 'coordinator';
  }

  function getProjectOrchestrator(projectId?: string | null): AgentSessionSpec | null {
    const pid = projectId ?? activeProject.value?.id ?? null;
    const pool = pid ? agents.value.filter((a) => a.project_id === pid) : agents.value;
    return pool.find((a) => isOrchestratorRole(a.role) && a.status !== 'stopped') ?? null;
  }

  function getDefaultSessionForProject(projectId?: string | null): AgentSessionSpec | null {
    const pid = projectId ?? activeProject.value?.id ?? null;
    const key = pid ?? '__global__';
    const pool = pid ? agents.value.filter((a) => a.project_id === pid) : agents.value;
    const preferredId = defaultSessionByProject.value[key];
    if (preferredId) {
      const exact = pool.find((a) => a.entity_id === preferredId);
      if (exact) return exact;
    }
    const orch = pool.find((a) => isOrchestratorRole(a.role) && a.status !== 'stopped');
    if (orch) return orch;
    return pool[0] ?? agents.value[0] ?? null;
  }

  function setDefaultSessionForProject(projectId: string | null, entityId: string | null) {
    const key = projectId ?? '__global__';
    const next = { ...defaultSessionByProject.value };
    if (entityId) {
      next[key] = entityId;
    } else {
      delete next[key];
    }
    defaultSessionByProject.value = next;
    try {
      localStorage.setItem(DEFAULT_SESSION_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // ignore
    }
  }

  async function spawnProjectOrchestrator(
    projectId: string,
    opts: {
      runtime?: AgentRuntime;
      name?: string;
      integration_id?: string | null;
      force_new?: boolean;
      extra_instructions?: string;
    } = {}
  ): Promise<{ agent: AgentSessionSpec; already_existed: boolean }> {
    const res = await api.spawnProjectOrchestrator(projectId, opts);
    await refreshAll(true);
    setDefaultSessionForProject(projectId, res.agent.entity_id);
    addToast(
      res.already_existed ? 'info' : 'success',
      res.already_existed
        ? `Orchestrator "${res.agent.name}" is already active`
        : `Spawned Project Orchestrator "${res.agent.name}"`,
      'Set as default quick-send target · routes prompts directly to project sessions'
    );
    return { agent: res.agent, already_existed: res.already_existed };
  }

  async function orchestratorSend(
    projectId: string,
    payload: {
      target: string;
      prompt: string;
      from_orchestrator_id?: string | null;
      note_path?: string | null;
      allow_orchestrator_target?: boolean;
      mode?: 'queue' | 'steer';
    }
  ) {
    return api.orchestratorSend(projectId, payload);
  }

  // --------------------------------------------------------------------------
  // Integrated VS Code Workspace & Branch-Approval Code Review Pipeline
  // --------------------------------------------------------------------------

  const pendingCodeReviews = computed(() =>
    approvals.value.filter((a) => a.status === 'pending' && a.kind === 'code_review')
  );

  function projectPipelineMode(projectId?: string | null): 'direct' | 'branch_approval' {
    const pid = projectId ?? activeProject.value?.id;
    const proj = projects.value.find((p) => p.id === pid);
    const raw = (proj?.metadata?.git_pipeline_mode ?? '').trim().toLowerCase();
    return raw === 'direct' ? 'direct' : 'branch_approval';
  }

  async function getVsCodeStatus(
    projectId?: string | null,
    path?: string | null
  ): Promise<VsCodeStatusResponse> {
    return api.getVsCodeStatus(projectId ?? activeProject.value?.id, path, settings.theme);
  }

  async function startVsCodeWeb(
    projectId?: string | null,
    path?: string | null
  ): Promise<VsCodeStatusResponse> {
    return api.startVsCodeWeb(projectId ?? activeProject.value?.id, path, settings.theme);
  }

  async function openInVsCode(payload: {
    project_id?: string | null;
    path?: string | null;
    file?: string | null;
    line?: number | null;
    mode?: 'desktop' | 'web';
  }) {
    const res = await api.openInVsCode({
      ...payload,
      project_id: payload.project_id ?? activeProject.value?.id,
    });
    if (res.launched) {
      addToast('success', 'Opened in VS Code', res.file ? `${res.file}` : res.target_path);
    } else if (res.vscode_uri) {
      const safeUri = safeEditorUri(res.vscode_uri);
      const isVsCodeScheme = Boolean(safeUri && /^vscode(?:-insiders)?:\/\//i.test(safeUri));
      if (safeUri && isVsCodeScheme) {
        if (isTauriRuntime() && !isAndroidNativeApp()) {
          await openEditorUri(safeUri);
        } else {
          window.open(safeUri, '_blank', 'noopener,noreferrer');
        }
        addToast('info', 'Opening VS Code URI', safeUri);
      } else {
        addToast(
          'warning',
          'Blocked invalid VS Code URI',
          'Only canonical vscode:// and vscode-insiders:// file or ssh-remote URIs are allowed.'
        );
      }
    } else if (res.error) {
      addToast('warning', 'Could not launch VS Code', res.error);
    }
    return res;
  }

  async function submitCodeReview(req: SubmitCodeReviewRequest) {
    const res = await api.submitCodeReview({
      ...req,
      project_id: req.project_id ?? activeProject.value?.id,
    });
    if (res.approval) {
      approvals.value = [
        res.approval,
        ...approvals.value.filter((a) => a.id !== res.approval.id),
      ];
      addToast(
        'success',
        'Code review submitted',
        `${res.approval.title} is now queued in Inbox & Code Reviews.`
      );
    }
    return res;
  }

  async function getApprovalDiff(approvalId: string, file?: string | null) {
    return api.getApprovalDiff(approvalId, file);
  }

  async function setProjectPipelineMode(
    projectId: string,
    mode: 'direct' | 'branch_approval'
  ) {
    refreshEpoch += 1;
    const res = await api.setProjectPipelineMode(projectId, mode);
    refreshEpoch += 1;
    if (res.project) {
      projects.value = projects.value.map((p) => (p.id === res.project.id ? res.project : p));
    }
    const label =
      mode === 'branch_approval' ? 'Branch → Approval Pipeline' : 'Direct Git Push';
    const bt = res.branch_transition;
    const parts: string[] = [];
    if (bt?.notice) {
      parts.push(bt.notice);
    } else if (bt?.action === 'isolated' && bt.current_branch) {
      parts.push(`Isolated on branch ${bt.current_branch}`);
    } else if (bt?.action === 'returned' && bt.current_branch) {
      parts.push(`Returned to branch ${bt.current_branch}`);
    }
    if (res.updated_sessions > 0) {
      parts.push(`Updated ${res.updated_sessions} session(s)`);
    }
    if (parts.length === 0) {
      parts.push('Applied to this project and all sessions.');
    }
    addToast(
      mode === 'branch_approval' ? 'info' : 'warning',
      `Pipeline mode: ${label}`,
      parts.join(' · ')
    );
    return res;
  }

  // --------------------------------------------------------------------------
  // Project VMs & Persistent Interactive VM Terminals
  // --------------------------------------------------------------------------

  async function listProjectVms(projectId: string): Promise<ProjectVmTarget[]> {
    return api.listProjectVms(projectId);
  }

  async function resolveLiveEndpointForInfra(
    infra: ManagedInfraSpec,
    forceProbe = false
  ): Promise<{
    url: string;
    kind: InfraEndpointKind;
    latencyMs: number;
    online: boolean;
    isDaemon: boolean;
    version?: string;
  } | null> {
    if (!forceProbe && infraLiveEndpoints.value[infra.id]?.online) {
      return infraLiveEndpoints.value[infra.id];
    }
    const candidates = collectInfraCandidates(infra).filter((c) => c.kind !== 'localhost');
    if (candidates.length === 0) {
      infraLiveEndpoints.value = {
        ...infraLiveEndpoints.value,
        [infra.id]: {
          url: infra.endpoint,
          kind: 'lan',
          latencyMs: 0,
          online: false,
          isDaemon: false,
        },
      };
      return infraLiveEndpoints.value[infra.id];
    }
    const bearer = cloudSession.value?.idToken || settings.authToken || undefined;
    const race = await raceInfraEndpoints(candidates, bearer, 2400, {
      preferTailscale: isAndroidNativeApp(),
    });
    const entry = {
      url: race.reachable ? race.url : infra.endpoint,
      kind: race.kind,
      latencyMs: race.latencyMs,
      online: race.reachable,
      isDaemon: race.isDaemon,
      version: typeof race.info?.version === 'string' ? race.info.version : undefined,
    };
    infraLiveEndpoints.value = {
      ...infraLiveEndpoints.value,
      [infra.id]: entry,
    };
    return entry;
  }

  async function listInfraEnvironments(infraId: string) {
    const fetchDirectly = async () => {
      const infra = managedInfras.value.find((m) => m.id === infraId);
      if (!infra) {
        return { ok: false, infra_id: infraId, environments: [], warning: 'Machine not found' };
      }
      const live = await resolveLiveEndpointForInfra(infra);
      if (!live?.online) {
        return {
          ok: false,
          infra_id: infraId,
          environments: [],
          warning: `${infra.name} is not reachable over Tailscale or LAN right now.`,
        };
      }
      let bearer = cloudSession.value?.idToken || settings.authToken || '';
      const buildHeaders = (tok: string): Record<string, string> => {
        const h: Record<string, string> = { Accept: 'application/json' };
        if (tok.trim()) h.Authorization = `Bearer ${tok.trim()}`;
        return h;
      };
      try {
        const envUrl = `${live.url.replace(/\/+$/, '')}/infra/v1/environments`;
        let resp = await fetch(envUrl, {
          method: 'GET',
          headers: buildHeaders(bearer),
        });
        if (resp.status === 401) {
          const fresh = await refreshOidcAuthToken().catch(() => null);
          if (fresh && fresh.trim()) {
            bearer = fresh.trim();
            resp = await fetch(envUrl, {
              method: 'GET',
              headers: buildHeaders(bearer),
            });
          }
        }
        if (!resp.ok) {
          return {
            ok: false,
            infra_id: infraId,
            environments: [],
            warning:
              resp.status === 401 || resp.status === 403
                ? `Connected to ${infra.name} via ${live.kind.toUpperCase()} (${live.latencyMs}ms) — sign in again to refresh OIDC token for environment list.`
                : `${infra.name} returned HTTP ${resp.status}`,
          };
        }
        const json = (await resp.json().catch(() => ({}))) as {
          environments?: Array<{
            id: string;
            agent_id?: string;
            name: string;
            driver?: string;
            allocation_mode?: string;
            status?: string;
            project_id?: string | null;
          }>;
        };
        return {
          ok: true,
          infra_id: infraId,
          environments: Array.isArray(json.environments) ? json.environments : [],
          warning: null,
        };
      } catch (err) {
        return {
          ok: false,
          infra_id: infraId,
          environments: [],
          warning: err instanceof Error ? err.message : String(err),
        };
      }
    };

    if (isCloudSyncMode.value || syncState.value === 'offline') {
      return fetchDirectly();
    }
    try {
      const res = await api.listInfraEnvironments(infraId);
      const warn = res.warning || '';
      if (
        warn &&
        (/401|missing Authorization|Unauthorized/i.test(warn)) &&
        (!res.environments || res.environments.length === 0)
      ) {
        const direct = await fetchDirectly();
        if (direct.ok) return direct;
      }
      return res;
    } catch (err) {
      if (/401|404|missing Authorization/i.test(String(err))) {
        return fetchDirectly();
      }
      throw err;
    }
  }

  async function listVmTerminals(projectId?: string | null): Promise<VmTerminalSession[]> {
    const list = await api.listVmTerminals(projectId);
    if (!projectId) {
      applyVmTerminalsSnapshot(list);
    } else {
      for (const t of list) upsertVmTerminalLocal(t);
    }
    return vmTerminals.value;
  }

  async function createVmTerminal(req: CreateVmTerminalRequest): Promise<VmTerminalSession> {
    const created = await api.createVmTerminal(req);
    upsertVmTerminalLocal(created);
    return created;
  }

  async function closeVmTerminal(id: string): Promise<{ ok: boolean; closed: boolean }> {
    const res = await api.closeVmTerminal(id);
    removeVmTerminalLocal(id);
    return res;
  }

  // --------------------------------------------------------------------------
  // Built-in Desktop Browser Preview Tabs (core.browser MCP extension)
  // --------------------------------------------------------------------------

  async function refreshBrowserTabs(projectId?: string | null): Promise<BrowserPreviewTab[]> {
    try {
      const list = await api.listBrowserTabs(projectId);
      if (projectId) {
        for (const tab of list) upsertBrowserTabLocal(tab);
      } else {
        // Keep any purely local fallback tabs while replacing synced daemon tabs
        const localOnly = browserTabs.value.filter((t) => t.id.startsWith('local-browser-'));
        browserTabs.value = [...list, ...localOnly];
      }
      return browserTabs.value;
    } catch {
      return browserTabs.value;
    }
  }

  function normalizeBrowserUrl(raw: string): string {
    const trimmed = raw.trim();
    if (!trimmed) return 'http://localhost:5173';
    if (/^https?:\/\//i.test(trimmed)) return trimmed;
    if (/^(localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0|\d+\.\d+\.\d+\.\d+)(:\d+)?(\/|$)/i.test(trimmed)) {
      return `http://${trimmed}`;
    }
    return `https://${trimmed}`;
  }

  function deriveBrowserTitle(url: string): string {
    try {
      const parsed = new URL(url);
      const path = parsed.pathname && parsed.pathname !== '/' ? parsed.pathname : '';
      return `${parsed.host}${path}`;
    } catch {
      return url;
    }
  }

  async function openBrowserTab(req: {
    url: string;
    title?: string;
    project_id?: string | null;
    viewport?: 'desktop' | 'tablet' | 'mobile';
    tab_id?: string;
    focus?: boolean;
  }): Promise<BrowserPreviewTab | null> {
    const url = normalizeBrowserUrl(req.url);
    const title = req.title?.trim() || deriveBrowserTitle(url);
    const now = new Date().toISOString();
    try {
      const res = await api.openBrowserTab({
        url,
        title,
        tab_id: req.tab_id,
        project_id: req.project_id,
        viewport: req.viewport,
        focus: req.focus,
      });
      if (res?.tab) {
        upsertBrowserTabLocal(res.tab);
        if (req.focus !== false) {
          pendingFocusBrowserTabId.value = res.tab.id;
        }
        return res.tab;
      }
    } catch {
      // Graceful local-only fallback when connected to an older daemon without /api/v1/browser/tabs
    }
    const existing = req.tab_id
      ? browserTabs.value.find((t) => t.id === req.tab_id)
      : undefined;
    const localTab: BrowserPreviewTab = {
      id: existing?.id ?? req.tab_id ?? `local-browser-${Date.now().toString(36)}`,
      url,
      title,
      project_id: req.project_id ?? existing?.project_id ?? null,
      requester_entity_id: existing?.requester_entity_id ?? null,
      viewport: req.viewport ?? existing?.viewport ?? 'desktop',
      reload_seq: (existing?.reload_seq ?? 0) + 1,
      created_at: existing?.created_at ?? now,
      updated_at: now,
    };
    upsertBrowserTabLocal(localTab);
    if (req.focus !== false) {
      pendingFocusBrowserTabId.value = localTab.id;
    }
    return localTab;
  }

  async function closeBrowserTab(tabId: string): Promise<void> {
    browserTabs.value = browserTabs.value.filter((t) => t.id !== tabId);
    if (pendingFocusBrowserTabId.value === tabId) {
      pendingFocusBrowserTabId.value = null;
    }
    if (!tabId.startsWith('local-browser-')) {
      try {
        await api.closeBrowserTab(tabId);
      } catch {
        // Best-effort cleanup on older daemons
      }
    }
  }

  function clearPendingFocusBrowserTab() {
    pendingFocusBrowserTabId.value = null;
  }

  // --------------------------------------------------------------------------
  // Managed Infras, Local Host Infra Mode, Multi-Infra & Portable Storage Sync
  // --------------------------------------------------------------------------

  async function refreshLocalInfra(): Promise<LocalInfraStatusResponse | null> {
    try {
      const res = await api.getLocalInfra();
      localInfra.value = res;
      applyLocalDaemonUpdateSignal(res);
      return res;
    } catch {
      return null;
    }
  }

  async function updateLocalInfra(
    req: UpdateLocalInfraRequest
  ): Promise<LocalInfraStatusResponse> {
    const res = await api.updateLocalInfra(req);
    localInfra.value = res;
    addToast(
      'success',
      res.config.enabled ? 'Local PC Hosting as Machine' : 'Local Machine Hosting Disabled',
      res.config.enabled
        ? `Auth: ${res.config.auth_mode} • ${res.pairing_url ?? res.detected_urls?.[0] ?? res.config.bind_addr}`
        : 'Remote clients can no longer reach this machine.'
    );
    await refreshAll(true);
    if (cloudSession.value) {
      void pushCloudBundleToDrive(true).catch(() => null);
    }
    return res;
  }

  async function setupLocalTailscale(
    req: SetupTailscaleRequest = {}
  ): Promise<SetupTailscaleResponse> {
    const res = await api.setupLocalTailscale(req);
    if (res.active) {
      addToast('success', 'Tailscale active on this PC', res.dns_name ?? res.ip ?? undefined);
    } else if (res.auth_url) {
      addToast('info', 'Tailscale installed — authorize in browser', res.auth_url);
    } else if (res.needs_sudo_password) {
      addToast('warning', 'Sudo password required', 'Enter your host sudo password to install Tailscale.');
    }
    await refreshLocalInfra();
    await refreshAll(true);
    return res;
  }

  async function setupInfraTailscale(
    id: string,
    req: SetupTailscaleRequest = {}
  ): Promise<SetupTailscaleResponse> {
    const res = await api.setupInfraTailscale(id, req);
    if (res.active) {
      addToast(
        'success',
        'Tailscale active on Machine',
        res.dns_name ?? res.ip ?? 'Endpoints updated'
      );
    } else if (res.auth_url) {
      addToast('info', 'Tailscale installed — authorize link ready', res.auth_url);
    } else if (res.needs_sudo_password) {
      addToast('warning', 'Sudo password required on remote host', 'Enter sudo password to continue.');
    }
    await refreshAll(true);
    return res;
  }

  async function setupLocalNetbird(
    req: SetupNetbirdRequest = {}
  ): Promise<SetupNetbirdResponse> {
    const res = await api.setupLocalNetbird(req);
    if (res.active) {
      addToast('success', 'NetBird active on this PC', res.fqdn ?? res.ip ?? undefined);
    } else if (res.auth_url) {
      addToast('info', 'NetBird installed — authorize in browser', res.auth_url);
    } else if (res.needs_sudo_password) {
      addToast('warning', 'Sudo password required', 'Enter your host sudo password to install NetBird.');
    }
    await refreshLocalInfra();
    await refreshAll(true);
    return res;
  }

  async function setupInfraNetbird(
    id: string,
    req: SetupNetbirdRequest = {}
  ): Promise<SetupNetbirdResponse> {
    const res = await api.setupInfraNetbird(id, req);
    if (res.active) {
      addToast(
        'success',
        'NetBird active on Machine',
        res.fqdn ?? res.ip ?? 'Endpoints updated'
      );
    } else if (res.auth_url) {
      addToast('info', 'NetBird installed — authorize link ready', res.auth_url);
    } else if (res.needs_sudo_password) {
      addToast('warning', 'Sudo password required on remote host', 'Enter sudo password to continue.');
    }
    await refreshAll(true);
    return res;
  }

  async function connectInfra(req: ConnectInfraRequest) {
    const res = await api.connectInfra(req);
    addToast('success', `Connected Machine "${res.infra.name}"`, res.infra.endpoint);
    await refreshAll(true);
    return res;
  }

  async function installInfraSsh(req: InstallInfraSshRequest) {
    const res = await api.installInfraSsh(req);
    addToast('success', `SSH Install dispatched for "${res.infra.name}"`, req.ssh_target);
    await refreshAll(true);
    return res;
  }

  async function installInfraProvider(req: InstallInfraProviderRequest) {
    const res = await api.installInfraProvider(req);
    addToast(
      'success',
      `Provisioned Machine "${res.infra.name}"`,
      `${req.provider} • ${res.provider_status ?? 'ready'}`
    );
    await refreshAll(true);
    return res;
  }

  async function deleteManagedInfra(id: string) {
    const res = await api.deleteManagedInfra(id);
    // Immediately remove locally so UI doesn't flash stale data
    managedInfras.value = managedInfras.value.filter((i) => i.id !== id);
    infraNodes.value = infraNodes.value.filter((n) => n.node_id !== id);
    // Record deletion tombstone in cached Google Drive bundle and push if cloud sync is active
    const cached = loadCachedDriveBundle();
    if (cached) {
      const nextTombstones = { ...(cached.tombstones ?? {}), [id]: new Date().toISOString() };
      saveCachedDriveBundle({
        ...cached,
        managed_infras: (cached.managed_infras ?? []).filter((i) => i.id !== id),
        tombstones: nextTombstones,
      });
    }
    if (cloudSession.value) {
      void pushCloudBundleToDrive(true).catch(() => {});
    }
    addToast('info', 'Removed Machine', id);
    await refreshAll(true);
    return res;
  }

  async function patchManagedInfra(
    id: string,
    patch: {
      name?: string;
      endpoint?: string;
      endpoints?: InfraEndpointCandidate[];
      connectivity?: InfraConnectivityMode;
      mode?: ManagedInfraMode;
      auth_mode?: InfraAuthMode;
      allocation_mode?: SessionAllocationMode;
      strict_mode?: boolean;
      ssh_target?: string | null;
      ssh_port?: number | null;
      ssh_secret_id?: string | null;
      tags?: string[];
      metadata?: Record<string, string>;
      [key: string]: unknown;
    }
  ) {
    const res = await api.patchManagedInfra(id, patch);
    if (res.infra) {
      managedInfras.value = managedInfras.value.map((m) => (m.id === id ? res.infra : m));
    }
    await refreshAll(true);
    return res;
  }

  async function retryManagedInfraInstall(
    id: string,
    req: {
      ssh_target?: string | null;
      ssh_port?: number | null;
      ssh_secret_id?: string | null;
      ssh_password?: string | null;
      sudo_password?: string | null;
      ssh_private_key?: string | null;
      enable_tailscale?: boolean;
      tailscale_auth_key?: string | null;
      [key: string]: unknown;
    } = {}
  ) {
    const res = await api.retryManagedInfraInstall(id, req);
    if (res.infra) {
      managedInfras.value = managedInfras.value.map((m) => (m.id === id ? res.infra : m));
    }
    await refreshAll(true);
    return res;
  }

  async function getManagedInfraAudit(id: string) {
    return api.getManagedInfraAudit(id);
  }

  async function getStackTopology(includeLiveEnvs = true, projectId?: string | null) {
    return api.getStackTopology(includeLiveEnvs, projectId);
  }

  async function probeManagedInfra(id: string) {
    if (isCloudSyncMode.value || syncState.value === 'offline') {
      const infra = managedInfras.value.find((m) => m.id === id);
      if (!infra) {
        throw new Error(`Machine '${id}' not found`);
      }
      const live = await resolveLiveEndpointForInfra(infra, true);
      const nextHealth = live?.online ? 'healthy' : 'offline';
      managedInfras.value = managedInfras.value.map((m) =>
        m.id === id
          ? {
              ...m,
              health: nextHealth,
              version: live?.version ?? m.version,
              last_seen_at: live?.online ? new Date().toISOString() : m.last_seen_at,
            }
          : m
      );
      const updated = managedInfras.value.find((m) => m.id === id) ?? infra;
      addToast(
        live?.online ? 'success' : 'warning',
        `Probed ${updated.name}`,
        live?.online
          ? `Online via ${live.kind.toUpperCase()} (${live.latencyMs}ms)${live.version ? ` • v${live.version}` : ''}`
          : 'Unreachable over Tailscale and LAN'
      );
      return { ok: Boolean(live?.online), infra: updated };
    }
    const res = await api.probeManagedInfra(id);
    const daemonReportedHealthy = Boolean(res.ok && res.infra.health !== 'offline');
    if (!daemonReportedHealthy) {
      // Fallback: if the connected daemon couldn't reach this Machine (e.g. different subnet
      // or older daemon), race LAN + Tailscale endpoints directly from this client as well.
      const directLive = await resolveLiveEndpointForInfra(res.infra, true).catch(() => null);
      if (directLive?.online) {
        const patched: ManagedInfraSpec = {
          ...res.infra,
          health: 'healthy',
          version: directLive.version ?? res.infra.version,
          last_seen_at: new Date().toISOString(),
        };
        managedInfras.value = managedInfras.value.map((m) => (m.id === id ? patched : m));
        addToast(
          'success',
          `Probed ${patched.name}`,
          `Online via ${directLive.kind.toUpperCase()} (${directLive.latencyMs}ms)${patched.version ? ` • v${patched.version}` : ''}`
        );
        return { ...res, ok: true, infra: patched };
      }
    }
    if (daemonReportedHealthy && res.probed_endpoint) {
      recordDaemonActiveEndpoint(id, res.probed_endpoint, null, true);
    }
    const routeHint = res.probed_endpoint
      ? (() => {
          try {
            return ` • ${new URL(res.probed_endpoint).host}`;
          } catch {
            return '';
          }
        })()
      : '';
    addToast(
      daemonReportedHealthy ? 'success' : 'warning',
      `Probed ${res.infra.name}`,
      daemonReportedHealthy
        ? `Health: ${res.infra.health}${routeHint}${res.infra.version ? ` • v${res.infra.version}` : ''}${res.update_recommended ? ' • Update available' : ''}`
        : `Health: ${res.infra.health}${res.probe_error ? ` • ${res.probe_error}` : ' • Unreachable over Tailscale and LAN'}`
    );
    await refreshAll(true);
    return res;
  }

  const localDaemonUpdateState = ref<{
    state: string;
    message?: string | null;
    targetVersion?: string | null;
    startedAt: number;
  } | null>(null);

  function applyLocalDaemonUpdateSignal(payload: {
    updating?: boolean;
    update_state?: string | null;
    update_message?: string | null;
    update_target_version?: string | null;
    update_started_at?: string | null;
  }) {
    if (payload.updating && isActiveUpdateJobState(payload.update_state)) {
      const parsedStart = payload.update_started_at ? Date.parse(payload.update_started_at) : NaN;
      localDaemonUpdateState.value = {
        state: String(payload.update_state),
        message: payload.update_message ?? null,
        targetVersion: payload.update_target_version ?? null,
        startedAt: Number.isFinite(parsedStart) ? parsedStart : Date.now(),
      };
      return;
    }
    // Keep the updating signal sticky if the daemon is currently disconnected/restarting;
    // clear it once we have a live response confirming no update is running.
    if (syncState.value === 'live_sse' || payload.updating === false) {
      localDaemonUpdateState.value = null;
    }
  }

  const isLocalDaemonUpdating = computed(() => {
    if (desktopUpdateInFlight.value) return true;
    const cur = localDaemonUpdateState.value;
    if (!cur) return false;
    return isActiveUpdateJobState(cur.state) && Date.now() - cur.startedAt < REMOTE_UPDATE_STATE_TTL_MS;
  });

  const updatingInfras = ref<Record<string, InfraUpdateTrackerEntry>>({});
  const infraUpdatePollTimers = new Map<string, ReturnType<typeof setTimeout>[]>();

  function clearInfraUpdateTracking(id: string) {
    const timers = infraUpdatePollTimers.get(id);
    if (timers) {
      for (const t of timers) clearTimeout(t);
      infraUpdatePollTimers.delete(id);
    }
    if (updatingInfras.value[id]) {
      const next = { ...updatingInfras.value };
      delete next[id];
      updatingInfras.value = next;
    }
  }

  function scheduleInfraUpdateCompletionProbes(id: string, previousVersion: string | null) {
    const prevTimers = infraUpdatePollTimers.get(id);
    if (prevTimers) {
      for (const t of prevTimers) clearTimeout(t);
    }
    const startedAt = updatingInfras.value[id]?.startedAt ?? Date.now();
    const delaysMs = [3000, 8000, 15_000, 25_000, 40_000, 60_000, 90_000];
    const timers: ReturnType<typeof setTimeout>[] = [];
    for (let i = 0; i < delaysMs.length; i += 1) {
      const isLast = i === delaysMs.length - 1;
      const timer = setTimeout(() => {
        if (!updatingInfras.value[id]) return;
        void api
          .probeManagedInfra(id)
          .then(async (probeRes) => {
            if (!updatingInfras.value[id]) return;
            const probed = probeRes.infra;
            const remoteUpdateState = probed?.metadata?.update_state ?? null;
            const versionChanged = Boolean(
              probed?.version && previousVersion && probed.version !== previousVersion
            );
            const settledAfterRestart =
              probed?.health === 'healthy' &&
              !remoteUpdateState &&
              (versionChanged || Date.now() - startedAt >= 8000);
            if (settledAfterRestart || isLast) {
              clearInfraUpdateTracking(id);
              await refreshAll(true).catch(() => null);
            }
          })
          .catch(() => {
            if (isLast) {
              clearInfraUpdateTracking(id);
            }
          });
      }, delaysMs[i]);
      timers.push(timer);
    }
    infraUpdatePollTimers.set(id, timers);
  }

  async function triggerInfraUpdate(
    id: string,
    payload: {
      target_version?: string | null;
      release_url?: string | null;
      auto_restart?: boolean;
      dry_run?: boolean;
      prefer_ssh_push?: boolean;
    } = {}
  ) {
    const existing = managedInfras.value.find((inf) => inf.id === id);
    const previousVersion = existing?.version ?? null;
    if (!payload.dry_run) {
      updatingInfras.value = {
        ...updatingInfras.value,
        [id]: {
          startedAt: Date.now(),
          phase: 'requesting',
          message: 'Checking and applying update…',
          previousVersion,
        },
      };
    }
    try {
      const res = await api.triggerInfraUpdate(id, payload);
      const msg = res.result?.message ?? (res.ok ? 'Machine update request completed' : 'Machine update failed');
      addToast(
        res.result?.updated ? 'success' : res.ok ? 'info' : 'warning',
        res.result?.updated ? 'Machine Updated' : 'Machine Update Check',
        msg
      );
      const stillUpdating =
        !payload.dry_run &&
        res.ok &&
        isRemoteUpdateInProgressStatus(
          res.result?.status,
          res.result?.restart_scheduled,
          res.result?.updated,
          payload.auto_restart
        );
      if (stillUpdating) {
        updatingInfras.value = {
          ...updatingInfras.value,
          [id]: {
            startedAt: updatingInfras.value[id]?.startedAt ?? Date.now(),
            phase: res.result?.restart_scheduled ? 'restarting' : 'applying',
            message: res.result?.message ?? 'Applying update and restarting…',
            previousVersion,
          },
        };
        scheduleInfraUpdateCompletionProbes(id, previousVersion);
      } else {
        clearInfraUpdateTracking(id);
      }
      return res;
    } catch (err) {
      clearInfraUpdateTracking(id);
      throw err;
    }
  }

  async function infraPowerAction(
    id: string,
    action: string,
    payload: Record<string, unknown> = {}
  ) {
    const res = await api.infraPowerAction(id, action, payload);
    addToast(
      res.ok ? 'success' : 'warning',
      `Machine power action: ${action}`,
      res.error ?? 'Dispatched cleanly'
    );
    return res;
  }

  async function getInfraRemoteConfig(id: string) {
    return api.getInfraRemoteConfig(id);
  }

  async function putInfraRemoteConfig(id: string, config: Record<string, unknown>) {
    const res = await api.putInfraRemoteConfig(id, config);
    addToast('success', 'Updated remote Machine configuration');
    await refreshAll(true);
    return res;
  }

  async function updateProjectInfras(projectId: string, req: UpdateProjectInfrasRequest) {
    const res = await api.updateProjectInfras(projectId, req);
    const idx = projects.value.findIndex((p) => p.id === projectId);
    if (idx >= 0) {
      projects.value[idx] = res.project;
    }
    addToast(
      'success',
      'Updated project Machines',
      `${res.project.infra_bindings?.length ?? 0} bound • default ${res.project.default_infra_id ?? 'auto'}`
    );
    await refreshAll(true);
    return res;
  }

  async function refreshStorageStatus(): Promise<StorageStatusResponse | null> {
    try {
      const res = await api.getStorageStatus();
      storageStatus.value = res;
      return res;
    } catch {
      return null;
    }
  }

  async function refreshTierCapabilities() {
    try {
      tierCapabilities.value = await api.getTierCapabilities();
    } catch {
      // optional on older daemons
    }
  }

  async function migrateStorage(req: MigrateStorageRequest) {
    const res = await api.migrateStorage(req);
    if (storageStatus.value) {
      storageStatus.value = { ...storageStatus.value, config: res.config };
    } else {
      await refreshStorageStatus();
    }
    await refreshTierCapabilities();
    addToast(
      'success',
      `Storage migrated to ${req.backend}`,
      res.message ?? `Exported ${res.config.last_exported_files} portable files`
    );
    return res;
  }

  async function syncStorageNow() {
    try {
      const res = await api.syncStorageNow();
      if (storageStatus.value) {
        storageStatus.value = { ...storageStatus.value, config: res.config };
      } else {
        await refreshStorageStatus();
      }
      addToast(
        'success',
        'Portable state synced',
        res.message ?? `Exported ${res.config.last_exported_files} secret-free files`
      );
      return res;
    } catch (err) {
      if (isSessionExpiredSyncError(err)) {
        await refreshAccountProfile().catch(() => null);
        await refreshStorageStatus().catch(() => null);
      }
      throw err;
    }
  }

  async function restoreStorage() {
    try {
      const res = await api.restoreStorage();
      await refreshStorageStatus();
      addToast(
        'success',
        'Restored portable state',
        `${res.restored_projects} projects • ${res.restored_tasks} tasks • ${res.restored_infras} machines`
      );
      await refreshAll(true);
      return res;
    } catch (err) {
      if (isSessionExpiredSyncError(err)) {
        await refreshAccountProfile().catch(() => null);
        await refreshStorageStatus().catch(() => null);
      }
      throw err;
    }
  }

  // --------------------------------------------------------------------------
  // Extensions v2 (Core & Custom Extensions, Vault Secrets, MCP, Test Runner)
  // --------------------------------------------------------------------------

  async function previewExtensionSource(
    req: import('@/types/protocol').PreviewExtensionSourceRequest
  ) {
    return api.previewExtensionSource(req);
  }

  async function installExtension(req: InstallExtensionRequest) {
    const res = await api.installExtension(req);
    addToast(
      'success',
      `Installed "${res.extension.name}"`,
      `${res.extension.actions.length} action(s) • ${res.extension.runtime}`
    );
    await refreshAll(true);
    return res;
  }

  async function updateExtension(id: string, req: UpdateExtensionRequest) {
    const res = await api.updateExtension(id, req);
    const idx = extensions.value.findIndex((e) => e.id === id);
    if (idx >= 0) {
      extensions.value[idx] = res.extension;
    }
    await refreshAll(true);
    return res;
  }

  function semverIsNewer(candidate?: string | null, current?: string | null): boolean {
    if (!candidate || !current) return false;
    const parse = (raw: string) => {
      const cleaned = raw.trim().replace(/^[vV]/, '').split(/[-+]/)[0] || '';
      const parts = cleaned.split('.').map((p) => Number.parseInt(p, 10) || 0);
      return [parts[0] || 0, parts[1] || 0, parts[2] || 0] as const;
    };
    const [a0, a1, a2] = parse(candidate);
    const [b0, b1, b2] = parse(current);
    if (a0 !== b0) return a0 > b0;
    if (a1 !== b1) return a1 > b1;
    return a2 > b2;
  }

  function extensionAvailableVersion(ext: ExtensionPackage): string | null {
    if (ext.available_version) return ext.available_version;
    const cat = extensionCatalog.value.find((c) => c.id === ext.id);
    return cat?.version ?? null;
  }

  function isExtensionUpdateAvailable(ext: ExtensionPackage): boolean {
    if (ext.update_available) return true;
    const avail = extensionAvailableVersion(ext);
    return semverIsNewer(avail, ext.version);
  }

  const outdatedExtensions = computed<ExtensionPackage[]>(() =>
    extensions.value.filter((ext) => isExtensionUpdateAvailable(ext))
  );

  const incompatibleExtensions = computed<ExtensionPackage[]>(() =>
    extensions.value.filter(
      (ext) =>
        ext.compatibility_report?.compatible === false || Boolean(ext.auto_disabled_reason)
    )
  );

  async function getUpdateCompatibility() {
    const res = await api.getUpdateCompatibility();
    if (res.daemon_supported_apis?.length) {
      daemonSupportedApis.value = res.daemon_supported_apis;
    }
    return res;
  }

  async function simulateUpdateCompatibility(
    req: import('@/types/protocol').SimulateCompatibilityRequest
  ) {
    const res = await api.simulateUpdateCompatibility(req);
    if (res.daemon_supported_apis?.length) {
      daemonSupportedApis.value = res.daemon_supported_apis;
    }
    if (req.apply) {
      await refreshAll(true);
    }
    return res;
  }

  async function runCompatibilitySelfTest() {
    return api.runCompatibilitySelfTest();
  }

  async function reconcileExtensions() {
    const res = await api.reconcileExtensions();
    await refreshAll(true);
    const s = res.report.summary;
    addToast(
      s.auto_disabled_count > 0 ? 'warning' : 'success',
      'Compatibility check complete',
      `${s.compatible_count} compatible · ${s.auto_upgraded_count} auto-updated · ${s.auto_disabled_count} auto-disabled`
    );
    return res;
  }

  async function upgradeExtension(id: string) {
    const res = await api.upgradeExtension(id);
    const idx = extensions.value.findIndex((e) => e.id === id);
    if (idx >= 0 && res.extension) {
      extensions.value[idx] = res.extension;
    }
    await refreshAll(true);
    addToast(
      'success',
      res.upgraded
        ? `Updated ${res.extension?.name || id} to v${res.version}`
        : `${res.extension?.name || id} is already on v${res.version}`,
      res.upgraded ? `v${res.previous_version} → v${res.version}` : undefined
    );
    return res;
  }

  async function upgradeAllExtensions() {
    const res = await api.upgradeAllExtensions();
    await refreshAll(true);
    if (res.upgraded_count > 0) {
      const names = res.upgraded.map((u) => `${u.name} (v${u.to})`).join(', ');
      addToast('success', `Updated ${res.upgraded_count} tool(s)`, names);
    } else {
      addToast('info', 'All tools up to date');
    }
    return res;
  }

  async function deleteExtension(id: string) {
    const res = await api.deleteExtension(id);
    addToast('info', 'Uninstalled extension', id);
    await refreshAll(true);
    return res;
  }

  async function discoverExtension(id: string) {
    const res = await api.discoverExtension(id);
    addToast(
      res.ok ? 'success' : 'warning',
      `Checked "${res.extension.name}"`,
      res.extension.health_detail ?? res.extension.health
    );
    await refreshAll(true);
    return res;
  }

  async function refreshExtensions() {
    try {
      const extRes = await api.listExtensions();
      extensions.value = extRes.installed;
      extensionCatalog.value = extRes.catalog;
    } catch {
      // ignore offline or unsupported daemon
    }
  }

  async function testExtensionAction(id: string, req: TestExtensionActionRequest) {
    return api.testExtensionAction(id, req);
  }

  async function deleteTool(name: string) {
    const res = await api.deleteTool(name);
    tools.value = tools.value.filter((t) => t.name !== name);
    addToast('info', 'Removed tool', name);
    await refreshAll(true);
    return res;
  }

  async function deletePermission(id: string) {
    const res = await api.deletePermission(id);
    permissions.value = permissions.value.filter((r) => r.id !== id);
    addToast('info', 'Removed policy rule', id);
    await refreshAll(true);
    return res;
  }

  // --------------------------------------------------------------------------
  // Setup Sync Profile, Linked Accounts & Desktop <-> Android Settings Sync
  // --------------------------------------------------------------------------

  function currentPrefsSignature(): string {
    return JSON.stringify({
      order: settings.projectTabOrder,
      favs: settings.favoriteProjectIds,
      theme: settings.theme,
      yolo: settings.spawnYoloMode,
      pinned: settings.pinnedProjectTabs,
    });
  }

  lastSyncedPrefsSig = currentPrefsSignature();

  function applySyncedPreferencesIfNewer(prof: AccountProfileResponse['profile']) {
    if (!prof.auto_sync_android || !prof.last_synced_at) return;
    if (prof.sync_revision <= lastAppliedProfileRevision.value) return;
    // Never clobber unpushed local preference edits (e.g., project star/tab toggles) with
    // an older server snapshot arriving from an overlapping SSE refresh.
    if (localPrefsDirty || prefSyncInFlight) return;
    applyingRemotePrefs = true;
    try {
      const p = prof.preferences;
      if (Array.isArray(p.project_tab_order) && p.project_tab_order.length > 0) {
        settings.setProjectTabOrder(p.project_tab_order);
      }
      if (p.theme === 'dark' || p.theme === 'light') {
        settings.theme = p.theme;
      }
      if (typeof p.spawn_yolo_mode === 'boolean') {
        settings.spawnYoloMode = p.spawn_yolo_mode;
      }
      if (typeof p.pinned_project_tabs === 'boolean') {
        settings.pinnedProjectTabs = p.pinned_project_tabs;
      }
      const remoteFavs = (p.extra as Record<string, unknown> | undefined)?.favorite_project_ids;
      if (Array.isArray(remoteFavs)) {
        settings.setFavoriteProjectIds(
          remoteFavs.filter((id): id is string => typeof id === 'string')
        );
      }
      lastAppliedProfileRevision.value = prof.sync_revision;
      lastSyncedPrefsSig = currentPrefsSignature();
    } finally {
      applyingRemotePrefs = false;
    }
  }

  function currentDeviceDescriptor(): { device_name: string; platform: string } {
    const androidInfo = getAndroidDeviceInfo();
    const isMob = isAndroidNativeApp() || Boolean(platform.value?.is_mobile);
    const os = platform.value?.os ?? 'desktop';
    const androidLabel = androidInfo
      ? androidInfo.model.toLowerCase().startsWith(androidInfo.manufacturer.toLowerCase())
        ? androidInfo.model
        : `${androidInfo.manufacturer} ${androidInfo.model}`
      : 'Android Device';
    return {
      device_name: isMob ? androidLabel : `${os.toUpperCase()} Desktop`,
      platform: isMob ? 'android' : platform.value?.runtime === 'web-spa' ? 'web' : 'desktop',
    };
  }

  async function refreshAccountProfile(): Promise<AccountProfileResponse | null> {
    try {
      const res = await api.getAccountProfile();
      accountProfileRes.value = res;
      accountProfileSource.value = 'daemon';
      applySyncedPreferencesIfNewer(res.profile);
      return res;
    } catch {
      return null;
    }
  }

  async function completeOnboarding(req: CompleteOnboardingRequest) {
    const res = await api.completeOnboarding(req);
    await refreshAccountProfile();
    addToast(
      'success',
      req.storage_mode === 'account_sync'
        ? 'Setup Sync Account Connected'
        : req.storage_mode === 'local_only'
          ? 'Local-Only Setup Ready'
          : `Setup Sync set to ${req.storage_mode}`,
      res.profile.primary_email ?? res.profile.display_name
    );
    return res;
  }

  async function linkAccount(req: LinkAccountRequest) {
    const res = await api.linkAccount(req);
    if (req.provider === 'google' && req.access_token) {
      cloudSyncAuthExpired.value = false;
      resetCloudRefreshOutcome();
      // The daemon just ran auto-sync (and one-time legacy disk notes migration if needed);
      // pull the freshly merged cloud bundle immediately into this client's vault.
      if (isClientCloudNotesActive.value) {
        await syncFromGoogleDrive(true).catch(() => null);
      }
    }
    await refreshAccountProfile();
    await refreshStorageStatus().catch(() => null);
    addToast(
      'success',
      `Linked ${req.provider} account`,
      res.account.email ?? res.account.display_name
    );
    return res;
  }

  async function syncLinkedGoogleTokensQuietly(req: LinkAccountRequest): Promise<void> {
    await api.linkAccount(req).catch(() => null);
    if (req.access_token) {
      cloudSyncAuthExpired.value = false;
      resetCloudRefreshOutcome();
      if (isClientCloudNotesActive.value) {
        await syncFromGoogleDrive(true).catch(() => null);
      }
    }
  }

  async function unlinkAccount(id: string) {
    const res = await api.unlinkAccount(id);
    await refreshAccountProfile();
    addToast('info', 'Unlinked account', id);
    return res;
  }

  async function setPrimaryAccount(id: string) {
    const res = await api.setPrimaryAccount(id);
    await refreshAccountProfile();
    addToast('success', 'Updated primary setup account', res.profile.display_name);
    return res;
  }

  async function clearAllSignOutSensitiveState() {
    if (isTauriRuntime()) {
      await bwsNativeDisconnect().catch(() => null);
    }
    const signedOutScope =
      cloudSession.value?.email ?? accountProfile.value?.primary_email ?? null;
    cloudSession.value = null;
    await clientNotesVault.purgePersistedAccount(signedOutScope).catch(() => {});
    await clientNotesVault.purgePersistedAccount(null).catch(() => {});
    lastKnownCloudAccountEmail = null;
    pendingClientVaultHydration = null;
    lastKnownCloudRevision = null;
    accountProfileSource.value = null;
    ackedCommandIds.value = new Set();
    explicitlyRemovedAgentIds.clear();
    explicitlyDeletedProjectIds.clear();
    cloudAccountAutoLinkedKey = null;
    lastLinkedDaemonIdToken = null;
    lastLinkedDaemonIdTokenExpMs = 0;
    savePersistedDaemonCloudLinkMeta(null);
    desktopSetupMissing.value = false;
    syncAuthExpired.value = false;
    cloudSyncAuthExpired.value = false;
    resetCloudRefreshOutcome();
    bitwardenStatus.value = null;
    bitwardenSmSecrets.value = [];
    onePasswordStatus.value = null;
    hashiCorpVaultStatus.value = null;
    projectSecrets.value = [];
    integrations.value = [];
    approvals.value = [];
    terminalApprovalsCache.clear();
    pendingApprovalsSeenAt.clear();
    prefetchedTranscripts.value = {};
    projects.value = [];
    tasks.value = [];
    agents.value = [];
    entities.value = [];
    clawtreeSessions.value = [];
    eventLog.value = [];
    agentQueues.value = {};
    outbox.value = [];
    recentAcks.value = [];
    hosts.value = [];
    managedInfras.value = [];
    overview.value = null;
    notifications.value = [];
    sessionNotificationAlerts.value = [];
    pendingJumpToSession.value = null;
    lastConnectedServerUrl.value = '';
    lastConnectedInfraId.value = null;
    resetQueueSyncWatermarks();
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('ae-sign-out-clear-caches'));
    }
    await durableStorage.clearAllLocalData().catch(() => {});
  }

  async function signOutAccount() {
    await revokeCurrentDeviceSession();
    clearAllDeviceSessions();
    enrolledDeviceOrigins.clear();
    let res: Awaited<ReturnType<typeof api.signOutAccount>> | null = null;
    try {
      res = await api.signOutAccount();
    } catch {
      // Best-effort server sign-out: if the token is already expired (HTTP 401) or the daemon
      // is unreachable, still wipe all local credentials so the user is never trapped signed in.
    }
    // Always stop syncEngine with discardPending=true BEFORE clearing IndexedDB so buffered SSE
    // events cannot flush right back into freshly wiped storage!
    if (isAndroidNativeApp() || !isLocalhostUrl(settings.serverUrl)) {
      syncEngine.stop(true);
    }
    clearCloudSyncSession();
    clearPendingPkce();
    clearPendingOAuthCallbackState();
    clearSavedInfraTokens();
    settings.clearAuthToken();
    await clearAllSignOutSensitiveState();

    if (res?.profile) {
      if (accountProfileRes.value) {
        accountProfileRes.value = { ...accountProfileRes.value, profile: res.profile };
      }
      await refreshAccountProfile().catch(() => null);
    } else {
      accountProfileRes.value = null;
    }

    if (isAndroidNativeApp()) {
      settings.setServerUrl('http://127.0.0.1:8420');
      settings.setupComplete = false;
    } else {
      requestLoginModal();
    }

    addToast(
      'info',
      res ? 'Signed out' : 'Signed out locally',
      'Choose Local Only or sign in again to continue.'
    );
    return res;
  }

  async function switchToLocalWorkspace(): Promise<boolean> {
    settings.clearAuthToken();
    syncAuthExpired.value = false;
    cloudSyncAuthExpired.value = false;
    resetCloudRefreshOutcome();
    settings.setServerUrl('http://127.0.0.1:8420');
    settings.setupComplete = true;
    settings.setSimulatedOffline(false);
    if (isTauriRuntime() && !isAndroidNativeApp()) {
      await tryAutoStartDesktopLocalDaemon().catch(() => false);
    }
    syncEngine.start();
    const ok = await syncEngine.forceReconnectNow().catch(() => false);
    await refreshAll(true).catch(() => {});
    return ok;
  }

  const lastOAuthError = ref<string | null>(null);

  async function saveOAuthClientConfig(req: {
    provider: string;
    client_id: string;
    client_secret?: string | null;
    oidc_issuer_url?: string | null;
  }) {
    const res = await api.saveOAuthClientConfig(req);
    await refreshAccountProfile();
    return res;
  }

  async function startOAuthLink(req: StartOAuthLinkRequest) {
    lastOAuthError.value = null;
    if (
      req.mobile_redirect_uri &&
      /^metrodeck:\/\/auth\/callback/i.test(req.mobile_redirect_uri) &&
      !req.mobile_redirect_uri.includes('state=')
    ) {
      const state = createPendingOAuthCallbackState(settings.serverUrl);
      const sep = req.mobile_redirect_uri.includes('?') ? '&' : '?';
      return api.startOAuthLink({
        ...req,
        mobile_redirect_uri: `${req.mobile_redirect_uri}${sep}state=${encodeURIComponent(state)}`,
      });
    }
    return api.startOAuthLink(req);
  }

  async function syncSetupBundleNow(silent = false, allowStaleRetry = true): Promise<Awaited<ReturnType<typeof api.pushSetupSyncBundle>>> {
    prefSyncInFlight = true;
    const pushEpoch = localPrefEpoch;
    const pushedSig = currentPrefsSignature();
    let shouldRetryWithFreshRev = false;
    try {
      const dev = currentDeviceDescriptor();
      const baseRevision = Math.max(
        accountProfile.value?.sync_revision ?? 1,
        lastAppliedProfileRevision.value
      );
      const res = await api.pushSetupSyncBundle({
        client_id: settings.clientId,
        device_name: dev.device_name,
        platform: dev.platform,
        base_revision: baseRevision,
        preferences: {
          project_tab_order: [...settings.projectTabOrder],
          active_project_id: settings.activeProjectId,
          theme: settings.theme,
          spawn_yolo_mode: settings.spawnYoloMode,
          pinned_project_tabs: settings.pinnedProjectTabs,
          extra: {
            ...(accountProfile.value?.preferences?.extra ?? {}),
            favorite_project_ids: [...settings.favoriteProjectIds],
          },
        },
      });
      lastAppliedProfileRevision.value = Math.max(
        lastAppliedProfileRevision.value,
        res.bundle.profile.sync_revision
      );
      if (accountProfileRes.value) {
        accountProfileRes.value = {
          ...accountProfileRes.value,
          profile: res.bundle.profile,
        };
      } else {
        await refreshAccountProfile();
      }
      if (!res.applied_preferences && res.bundle.profile.sync_revision > baseRevision && allowStaleRetry) {
        shouldRetryWithFreshRev = true;
      } else if (localPrefEpoch === pushEpoch) {
        localPrefsDirty = false;
        lastSyncedPrefsSig = pushedSig;
      }
      if (!silent) {
        addToast(
          'success',
          'Synced project settings',
          `Rev #${res.bundle.profile.sync_revision} • ${res.bundle.projects.length} projects ready for Android`
        );
      }
      return res;
    } finally {
      prefSyncInFlight = false;
      if (shouldRetryWithFreshRev) {
        void syncSetupBundleNow(true, false).catch(() => {});
      } else if (
        localPrefsDirty &&
        localPrefEpoch !== pushEpoch &&
        !settings.simulatedOffline &&
        accountProfile.value?.auto_sync_android &&
        accountProfile.value.storage_mode !== 'local_only'
      ) {
        if (prefSyncTimer) clearTimeout(prefSyncTimer);
        prefSyncTimer = setTimeout(() => {
          void syncSetupBundleNow(true).catch(() => {});
        }, 250);
      }
    }
  }

  // Automatically sync project tab order / favorites / theme / YOLO settings across Desktop & Android
  let prefSyncTimer: ReturnType<typeof setTimeout> | null = null;
  watch(
    currentPrefsSignature,
    (nextSig, prevSig) => {
      if (applyingRemotePrefs || nextSig === prevSig || nextSig === lastSyncedPrefsSig) {
        return;
      }
      localPrefsDirty = true;
      localPrefEpoch += 1;
      if (settings.simulatedOffline) return;
      if (!accountProfile.value?.auto_sync_android) return;
      if (accountProfile.value.storage_mode === 'local_only') return;
      if (prefSyncInFlight) return;
      if (prefSyncTimer) clearTimeout(prefSyncTimer);
      prefSyncTimer = setTimeout(() => {
        void syncSetupBundleNow(true).catch(() => {});
      }, 450);
    },
    { flush: 'sync' }
  );

  // --------------------------------------------------------------------------
  // System Versioning, Update Checks, Self-Update & Restart
  // --------------------------------------------------------------------------

  const systemUpdateStatus = ref<SystemUpdateStatusResponse | null>(null);
  const desktopAppUpdate = ref<DesktopAppUpdateStatus | null>(null);
  let lastDesktopUpdateCheckMs = 0;
  let lastDaemonNudgeCheckMs = 0;
  const DESKTOP_UPDATE_CACHE_MS = 5 * 60 * 1000;
  const DAEMON_NUDGE_COOLDOWN_MS = 60 * 1000;
  const checkingUpdates = ref(false);
  /**
   * This session has started an update or restart and is about to be replaced.
   *
   * Never cleared: the page it belongs to is going away. Read by the "What's New" screen, which
   * must stay quiet through the sequence — the restart refreshes the update status after the new
   * daemon is up but before the app relaunches, and the screen used to open in that window.
   */
  const updateRestartInFlight = ref(false);
  const desktopUpdateInFlight = ref(false);
  const branchesOverview = ref<BranchesOverviewResponse | null>(null);
  const loadingBranches = ref(false);

  const daemonVersion = computed(
    () => systemUpdateStatus.value?.version_info.version ?? null
  );

  const daemonRestartRequired = computed(() =>
    Boolean(
      systemUpdateStatus.value?.version_info.binary_drift_detected ||
        systemUpdateStatus.value?.job.restart_required ||
        systemUpdateStatus.value?.last_check?.restart_required
    )
  );

  const isBranchUpdateChannel = computed(() => {
    const ch = (systemUpdateStatus.value?.config?.channel ?? '').trim().toLowerCase();
    return ch === 'branch' || ch === 'git';
  });

  const daemonUpdateAvailable = computed(() =>
    Boolean(systemUpdateStatus.value?.last_check?.update_available)
  );

  const desktopUpdateAvailable = computed(() =>
    Boolean(
      isTauriRuntime() &&
        !isAndroidNativeApp() &&
        !isBranchUpdateChannel.value &&
        desktopAppUpdate.value?.update_available
    )
  );

  const updateAvailable = computed(() =>
    Boolean(daemonUpdateAvailable.value || desktopUpdateAvailable.value)
  );

  const versionMismatch = computed(() => {
    const dv = daemonVersion.value;
    return Boolean(dv && dv !== APP_VERSION);
  });

  async function syncDaemonUpdateCheck(): Promise<SystemUpdateStatusResponse | null> {
    if (settings.simulatedOffline) return null;
    try {
      const daemonRes = await api.checkForUpdates();
      const merged: SystemUpdateStatusResponse = {
        ...daemonRes,
        last_check: daemonRes.check ?? daemonRes.last_check ?? null,
      };
      systemUpdateStatus.value = merged;
      lastDaemonNudgeCheckMs = Date.now();
      return merged;
    } catch {
      return systemUpdateStatus.value;
    }
  }

  async function refreshDesktopAppUpdate(force = false): Promise<DesktopAppUpdateStatus | null> {
    if (settings.simulatedOffline || !isTauriRuntime() || isAndroidNativeApp()) return null;
    const now = Date.now();
    if (!force && desktopAppUpdate.value && now - lastDesktopUpdateCheckMs < DESKTOP_UPDATE_CACHE_MS) {
      return desktopAppUpdate.value;
    }
    try {
      // Desktop app self-updates are hard-pinned to AlwaysOverScope/metrodeck in Rust;
      // never forward remote daemon `config.release_repo` overrides to the native updater.
      const res = await tauriCheckDesktopAppUpdate();
      if (res) {
        desktopAppUpdate.value = res;
        lastDesktopUpdateCheckMs = Date.now();
        // If Desktop saw a newer release before the connected daemon's cached `last_check` did,
        // nudge the daemon to check GitHub too so pressing Update upgrades the daemon FIRST.
        if (
          res.update_available &&
          Date.now() - lastDaemonNudgeCheckMs >= DAEMON_NUDGE_COOLDOWN_MS &&
          shouldRefreshDaemonBeforeDesktopUpdate({
            daemonVersion: daemonVersion.value,
            daemonUpdateAvailable: daemonUpdateAvailable.value,
            desktopAvailableVersion: res.available_version,
            isBranchChannel: isBranchUpdateChannel.value,
          })
        ) {
          lastDaemonNudgeCheckMs = Date.now();
          void syncDaemonUpdateCheck();
        }
      }
      return res;
    } catch {
      return desktopAppUpdate.value;
    }
  }

  async function applyDesktopAppUpdate(
    targetVersion?: string | null
  ): Promise<DesktopAppApplyResult> {
    desktopUpdateInFlight.value = true;
    try {
      const res = await tauriApplyDesktopAppUpdate({
        targetVersion: targetVersion ?? desktopAppUpdate.value?.available_version ?? null,
      });
      if (!res.will_exit) {
        desktopUpdateInFlight.value = false;
      }
      return res;
    } catch (err) {
      desktopUpdateInFlight.value = false;
      throw err;
    }
  }

  function beginUpdateRestart() {
    updateRestartInFlight.value = true;
  }

  async function refreshUpdateStatus(silent = true) {
    if (settings.simulatedOffline) return null;
    try {
      const res = await api.getUpdateStatus();
      systemUpdateStatus.value = res;
      void refreshDesktopAppUpdate(false);
      return res;
    } catch (err) {
      void refreshDesktopAppUpdate(false);
      if (!silent) {
        addToast('warning', 'Could not load version status', String(err));
      }
      return null;
    }
  }

  async function checkForUpdates(silent = false) {
    if (settings.simulatedOffline) return null;
    checkingUpdates.value = true;
    try {
      const [daemonRes, desktopRes] = await Promise.all([
        api.checkForUpdates().catch((err) => {
          if (!isTauriRuntime() || isAndroidNativeApp()) throw err;
          return null;
        }),
        refreshDesktopAppUpdate(true),
      ]);
      if (daemonRes) {
        const merged: SystemUpdateStatusResponse = {
          ...daemonRes,
          last_check: daemonRes.check ?? daemonRes.last_check ?? null,
        };
        systemUpdateStatus.value = merged;
      }
      if (!silent) {
        const chk = systemUpdateStatus.value?.last_check ?? null;
        const hasDaemonUpd = Boolean(chk?.update_available);
        const hasDesktopUpd = Boolean(
          !isBranchUpdateChannel.value && desktopRes?.update_available
        );
        const nextVer =
          chk?.available_version ?? desktopRes?.available_version ?? 'latest';
        // Nothing to install is not the same as nothing to say. On the branch channel the
        // Desktop shell is deliberately never replaced from a release, so a daemon rebuilt from
        // source leaves the interface behind by design — and this used to call that "Up to date".
        const skew = uiDaemonSkew(APP_VERSION, daemonVersion.value);
        const notice =
          !hasDaemonUpd && !hasDesktopUpd && !chk?.restart_required
            ? skewNotice(skew, APP_VERSION, daemonVersion.value)
            : null;
        addToast(
          hasDaemonUpd || hasDesktopUpd || chk?.restart_required || notice ? 'info' : 'success',
          hasDaemonUpd && hasDesktopUpd
            ? `Update available: v${nextVer}`
            : hasDesktopUpd
              ? `Desktop App update available: v${desktopRes?.available_version ?? nextVer}`
              : hasDaemonUpd
                ? `Update available: v${nextVer}`
                : chk?.restart_required
                  ? 'Restart required to activate new build'
                  : (notice?.title ?? 'Up to date'),
          notice
            ? notice.detail
            : hasDesktopUpd && !hasDaemonUpd
              ? desktopRes?.status_message
              : chk?.status_message ?? desktopRes?.status_message
        );
      }
      return systemUpdateStatus.value;
    } catch (err) {
      if (!silent) {
        addToast('danger', 'Update check failed', String(err));
      }
      return null;
    } finally {
      checkingUpdates.value = false;
    }
  }

  async function saveUpdateConfig(patch: UpdateConfigPatch) {
    const res = await api.saveUpdateConfig(patch);
    if (systemUpdateStatus.value) {
      systemUpdateStatus.value = {
        ...systemUpdateStatus.value,
        config: res.config,
      };
    }
    addToast('success', 'Saved update settings', `Channel: ${res.config.channel}`);
    return res;
  }

  async function applySystemUpdate(req: ApplyUpdateRequest = {}) {
    const res = await api.applySystemUpdate(req);
    if (systemUpdateStatus.value && res.job) {
      systemUpdateStatus.value = {
        ...systemUpdateStatus.value,
        job: res.job,
      };
    }
    addToast('info', 'Update started', 'Streaming build / install progress in Updates.');
    return res;
  }

  async function rollbackSystemUpdate() {
    const res = await api.rollbackSystemUpdate();
    addToast('warning', 'Rollback staged', res.message);
    await refreshUpdateStatus(true);
    return res;
  }

  async function restartSystemDaemon() {
    const res = await api.restartSystemDaemon();
    addToast('info', 'Restarting metrodeck-daemon…', 'MetroDeck will reconnect automatically.');
    setTimeout(() => {
      void refreshAll(true);
      void refreshUpdateStatus(true);
    }, 2200);
    return res;
  }

  function buildUrlWithPort(baseUrl: string, port: number): string {
    try {
      const u = new URL(baseUrl);
      u.port = String(port);
      return u.origin;
    } catch {
      return `http://127.0.0.1:${port}`;
    }
  }

  async function refreshBranches(refresh = false): Promise<BranchesOverviewResponse | null> {
    loadingBranches.value = true;
    try {
      const res = await api.listBranches(refresh);
      branchesOverview.value = res;
      if (res.is_sandbox_daemon && res.sandbox_branch_name) {
        settings.activeBranchName = res.sandbox_branch_name;
        settings.activeBranchMode = 'sandbox';
      } else if (res.active) {
        settings.activeBranchName = res.active.branch;
        settings.activeBranchMode = res.active.mode;
      }
      return res;
    } catch {
      return null;
    } finally {
      loadingBranches.value = false;
    }
  }

  async function pollBranchStatus() {
    try {
      const res = await api.getBranchStatus();
      if (branchesOverview.value) {
        branchesOverview.value = {
          ...branchesOverview.value,
          is_sandbox_daemon: res.is_sandbox_daemon,
          sandbox_branch_name: res.sandbox_branch_name,
          alpha_fallback_available: res.alpha_fallback_available,
          active: res.active ?? null,
          job: res.job,
        };
      }
      if (res.active) {
        settings.activeBranchName = res.active.branch;
        settings.activeBranchMode = res.active.mode;
      }
      return res;
    } catch {
      return null;
    }
  }

  async function activateBranch(req: ActivateBranchRequest) {
    const res = await api.activateBranch(req);
    if (branchesOverview.value) {
      branchesOverview.value = {
        ...branchesOverview.value,
        job: res.job,
      };
    }
    return res;
  }

  async function connectThisDesktopToSandbox(branchName: string, sandboxPort: number) {
    const controlUrl = settings.branchReturnServerUrl || settings.serverUrl;
    const sandboxUrl = buildUrlWithPort(controlUrl, sandboxPort);
    if (!settings.branchReturnServerUrl) {
      settings.branchReturnServerUrl = controlUrl;
    }
    settings.activeBranchName = branchName;
    settings.activeBranchMode = 'sandbox';
    const prevUrl = settings.serverUrl;
    settings.setServerUrl(sandboxUrl);
    // Avoid double-reconnecting when `watch(() => settings.serverUrl)` already handles the URL change.
    if (!watchersArmed || settings.serverUrl === prevUrl) {
      void syncEngine.forceReconnectNow();
    }
    await refreshAll(true);
    await refreshBranches(false);
  }

  async function stopBranchAndReturnToAlpha(restoreLiveAlpha = false) {
    const returnUrl = settings.branchReturnServerUrl;
    if (returnUrl && returnUrl !== settings.serverUrl) {
      settings.setServerUrl(returnUrl);
      if (!watchersArmed) {
        void syncEngine.forceReconnectNow();
      }
    }
    const res = await api.stopBranch({ restore_live_alpha: restoreLiveAlpha });
    settings.activeBranchName = null;
    settings.activeBranchMode = null;
    settings.branchReturnServerUrl = null;
    try {
      await saveUpdateConfig({ channel: 'alpha' });
    } catch {
      // non-fatal if daemon is mid-restart after restoring live Alpha
    }
    if (!res.restored_live_alpha) {
      await refreshAll(true);
      await refreshBranches(false);
    }
    return res;
  }

  // --------------------------------------------------------------------------
  // Project & Cross-Project Secrets, External Managers & Optional E2EE Vault
  // --------------------------------------------------------------------------

  async function refreshProjectSecrets() {
    const res = await api.listProjectSecrets();
    projectSecrets.value = res.secrets;
    externalSecretClis.value = res.external_clis;
    e2eeVaultPresent.value = res.e2ee_vault_backup_present;
    return res;
  }

  async function createProjectSecret(req: CreateProjectSecretRequest) {
    const res = await api.createProjectSecret(req);
    addToast('success', `Saved secret "${res.secret.name}"`, `Source: ${res.secret.source}`);
    await refreshProjectSecrets();
    return res;
  }

  async function pushExternalSecret(
    req: import('@/types/protocol').PushExternalSecretRequest
  ) {
    // If saving to Bitwarden while using native Tauri BWS SDK, create via native SDK first
    // and then link the secret-free `bws://` reference in MetroDeck.
    if (
      req.source === 'bitwarden' &&
      (shouldUseNativeBws() || bitwardenStatus.value?.native_sdk)
    ) {
      let projectId = req.external_target?.trim() || null;
      if (!projectId) {
        const projects = await bwsNativeListProjects().catch(() => []);
        projectId = projects[0]?.id ?? null;
      }
      const created = await bwsNativeCreateSecret({
        key: req.name,
        value: req.value,
        projectId,
        note: req.description ?? null,
      });
      const linked = await api.createProjectSecret({
        name: req.name,
        description: req.description,
        kind: req.kind ?? 'ssh_key',
        source: 'bitwarden',
        external_ref: created.ref_by_id || created.ref_by_key,
        injection_mode: req.injection_mode ?? 'host_broker_only',
        env_var_name: req.env_var_name ?? null,
        owner_project_id: req.owner_project_id ?? null,
        target_infra_id: req.target_infra_id ?? null,
        ssh_host_hint: req.ssh_host_hint ?? null,
      });
      addToast(
        'success',
        `Saved "${req.name}" to Bitwarden`,
        created.ref_by_key || created.ref_by_id
      );
      await refreshProjectSecrets();
      return linked;
    }

    const res = await api.pushExternalSecret(req);
    const destLabel =
      res.secret.source === 'bitwarden'
        ? 'Bitwarden'
        : res.secret.source === 'one_password'
          ? '1Password'
          : res.secret.source === 'hashicorp_vault'
            ? 'HashiCorp Vault'
            : res.secret.source === 'infisical'
              ? 'Infisical'
              : 'Local Vault';
    addToast(
      'success',
      `Saved "${res.secret.name}" to ${destLabel}`,
      res.secret.external_ref ?? 'Stored in isolated 0600 Vault'
    );
    await refreshProjectSecrets();
    return res;
  }

  async function updateProjectSecret(id: string, req: UpdateProjectSecretRequest) {
    const res = await api.updateProjectSecret(id, req);
    addToast('success', `Updated secret "${res.secret.name}"`);
    await refreshProjectSecrets();
    return res;
  }

  async function deleteProjectSecret(id: string) {
    const res = await api.deleteProjectSecret(id);
    addToast('info', 'Deleted secret', id);
    await refreshProjectSecrets();
    return res;
  }

  async function verifyProjectSecret(id: string) {
    const res = await api.verifyProjectSecret(id);
    addToast(
      res.ok ? 'success' : 'warning',
      res.ok ? 'Secret resolved cleanly on host' : 'Secret resolution failed',
      res.message || res.error
    );
    return res;
  }

  async function exportE2eeVault(passphrase: string, copyToPortable = true) {
    const res = await api.exportE2eeVault(passphrase, copyToPortable);
    addToast('success', 'Encrypted Vault backup created', res.message);
    await refreshProjectSecrets();
    return res;
  }

  const bitwardenStatus = ref<import('@/types/protocol').BitwardenStatusResponse | null>(null);
  const bitwardenSmSecrets = ref<
    Array<{
      id: string;
      key: string;
      project_id?: string | null;
      ref_by_key: string;
      ref_by_id: string;
    }>
  >([]);

  function inferSecretKindFromKey(key: string): import('@/types/protocol').SecretKind {
    const up = key.toUpperCase();
    if (up.includes('SSH') || up.includes('PRIVATE_KEY') || up.includes('PEM') || up.includes('ID_ED25519') || up.includes('ID_RSA')) {
      return 'ssh_key';
    }
    if (up.includes('CERT') || up.includes('TLS') || up.includes('SSL')) {
      return 'certificate';
    }
    if (up.includes('TOKEN') || up.includes('API_KEY') || up.includes('PAT') || up.includes('SECRET')) {
      return 'api_token';
    }
    return 'env_var';
  }

  function shouldUseNativeBws(): boolean {
    if (!isTauriRuntime()) return false;
    return isAndroidNativeApp() || isCloudSyncMode.value || syncState.value === 'offline';
  }

  async function refreshBitwardenStatus() {
    let resolved: import('@/types/protocol').BitwardenStatusResponse | null = null;
    if (shouldUseNativeBws()) {
      resolved = await bwsNativeStatus();
    }
    if (!resolved) {
      try {
        resolved = await api.getBitwardenStatus();
      } catch {
        resolved = await bwsNativeStatus();
      }
    }
    if (resolved) {
      bitwardenStatus.value = resolved;
      if (resolved.connected && resolved.mode === 'secrets_manager') {
        void listBitwardenSmSecrets().catch(() => {});
      } else {
        bitwardenSmSecrets.value = [];
      }
    }
    return resolved;
  }

  async function verifyAllSecrets(
    backend?: import('@/types/protocol').SecretAccessBackend | null
  ): Promise<import('@/types/protocol').SecretAccessCheckResponse> {
    return api.verifyAllSecrets(backend);
  }

  async function getCliSessionSyncPolicy() {
    return (await api.getCliSessionSyncPolicy()).policy;
  }

  async function setCliSessionSyncPolicy(
    policy: Omit<import('@/types/protocol').CliSessionSyncPolicy, 'updated_at'>
  ) {
    return (await api.setCliSessionSyncPolicy(policy)).policy;
  }

  async function configureBitwarden(req: import('@/types/protocol').ConfigureBitwardenRequest) {
    if (shouldUseNativeBws() && req.mode !== 'vault') {
      const res = await bwsNativeConfigure(req.bws_access_token, req.server_url);
      bitwardenStatus.value = res;
      addToast('success', 'Bitwarden Secrets Manager connected on device');
      return res;
    }
    try {
      const res = await api.configureBitwarden(req);
      bitwardenStatus.value = res;
      // Only mirror BWS token into local Desktop Tauri storage when configuring a local daemon
      // (never silently copy a remote Homelab's machine token onto this laptop's local store).
      const connectedUrl = (settings.serverUrl || '').trim().toLowerCase();
      const isLocalDaemon =
        !connectedUrl ||
        connectedUrl.includes('127.0.0.1') ||
        connectedUrl.includes('localhost') ||
        connectedUrl.includes('[::1]');
      if (isTauriRuntime() && isLocalDaemon && req.mode === 'secrets_manager' && req.bws_access_token) {
        void bwsNativeConfigure(req.bws_access_token, req.server_url).catch(() => {});
      }
      addToast('success', 'Bitwarden settings saved');
      return res;
    } catch (err) {
      if (isTauriRuntime() && req.mode === 'secrets_manager') {
        const res = await bwsNativeConfigure(req.bws_access_token, req.server_url);
        bitwardenStatus.value = res;
        addToast('success', 'Bitwarden Secrets Manager connected on device');
        return res;
      }
      throw err;
    }
  }

  async function listInfraLeases(infraId: string) {
    return api.listInfraLeases(infraId);
  }

  async function issueInfraLease(
    infraId: string,
    req: import('@/types/protocol').IssueInfraLeaseRequest
  ) {
    return api.issueInfraLease(infraId, req);
  }

  async function revokeInfraLeases(
    infraId: string,
    req?: import('@/types/protocol').RevokeInfraLeaseRequest
  ) {
    return api.revokeInfraLeases(infraId, req);
  }

  async function unlockBitwarden(req: import('@/types/protocol').UnlockBitwardenRequest) {
    const res = await api.unlockBitwarden(req);
    bitwardenStatus.value = res;
    addToast('success', res.unlocked ? 'Bitwarden vault unlocked' : 'Bitwarden session updated');
    return res;
  }

  async function disconnectBitwarden() {
    if (isTauriRuntime()) {
      const nativeRes = await bwsNativeDisconnect().catch(() => null);
      if (shouldUseNativeBws() && nativeRes) {
        bitwardenStatus.value = nativeRes;
        addToast('info', 'Bitwarden disconnected from device');
        return nativeRes;
      }
    }
    const res = await api.disconnectBitwarden();
    bitwardenStatus.value = res;
    addToast('info', 'Bitwarden locked & disconnected');
    return res;
  }

  async function testBitwardenRef(secretRef: string) {
    if (shouldUseNativeBws() || bitwardenStatus.value?.native_sdk) {
      const res = await bwsNativeTestRef(secretRef);
      return {
        ok: res.ok,
        resolved_bytes: res.resolved_bytes ?? undefined,
        message: res.message ?? undefined,
        error: res.error ?? undefined,
      };
    }
    return api.testBitwardenRef(secretRef);
  }

  async function installBitwardenCli() {
    const res = await api.installBitwardenCli();
    bitwardenStatus.value = res;
    addToast('success', 'Bitwarden CLI installed');
    await refreshProjectSecrets();
    return res;
  }

  async function listBitwardenSmSecrets() {
    if (shouldUseNativeBws() || bitwardenStatus.value?.native_sdk) {
      const secrets = await bwsNativeListSecrets();
      bitwardenSmSecrets.value = secrets;
      return { ok: true, secrets };
    }
    const res = await api.listBitwardenSmSecrets();
    bitwardenSmSecrets.value = res.secrets ?? [];
    return res;
  }

  async function linkBitwardenSecretToVault(
    sec: { key: string; ref_by_key: string },
    opts?: {
      kind?: import('@/types/protocol').SecretKind;
      owner_project_id?: string | null;
      description?: string;
    }
  ) {
    const existing = projectSecrets.value.find(
      (s) =>
        s.source === 'bitwarden' &&
        (s.external_ref === sec.ref_by_key || s.name.toLowerCase() === sec.key.toLowerCase())
    );
    if (existing) return existing;
    const kind = opts?.kind ?? inferSecretKindFromKey(sec.key);
    const isSsh = kind === 'ssh_key';
    const res = await createProjectSecret({
      name: sec.key,
      kind,
      source: 'bitwarden',
      external_ref: sec.ref_by_key,
      injection_mode: isSsh ? 'host_broker_only' : 'scoped_agent_env',
      env_var_name: isSsh ? null : sec.key,
      owner_project_id: opts?.owner_project_id ?? null,
      description: opts?.description,
    });
    return res.secret;
  }

  async function listBitwardenSmProjects() {
    if (shouldUseNativeBws() || bitwardenStatus.value?.native_sdk) {
      const projects = await bwsNativeListProjects();
      return { ok: true, projects };
    }
    return api.listBitwardenSmProjects();
  }

  const onePasswordStatus = ref<import('@/types/protocol').OnePasswordStatusResponse | null>(null);
  const hashiCorpVaultStatus = ref<import('@/types/protocol').HashiCorpVaultStatusResponse | null>(
    null
  );

  async function refreshOnePasswordStatus() {
    try {
      const res = await api.getOnePasswordStatus();
      onePasswordStatus.value = res;
      return res;
    } catch {
      return onePasswordStatus.value;
    }
  }

  async function configureOnePassword(req: Parameters<typeof api.configureOnePassword>[0]) {
    const res = await api.configureOnePassword(req);
    await Promise.all([
      refreshOnePasswordStatus().catch(() => {}),
      refreshDefaultSecretVault().catch(() => {}),
    ]);
    return res;
  }

  async function testOnePassword(secretRef?: string) {
    return api.testOnePassword(secretRef);
  }

  async function disconnectOnePassword() {
    const res = await api.disconnectOnePassword();
    await Promise.all([
      refreshOnePasswordStatus().catch(() => {}),
      refreshDefaultSecretVault().catch(() => {}),
    ]);
    return res;
  }

  async function listOnePasswordVaults() {
    return api.listOnePasswordVaults();
  }

  async function refreshHashiCorpVaultStatus() {
    try {
      const res = await api.getHashiCorpVaultStatus();
      hashiCorpVaultStatus.value = res;
      return res;
    } catch {
      return hashiCorpVaultStatus.value;
    }
  }

  async function configureHashiCorpVault(req: Parameters<typeof api.configureHashiCorpVault>[0]) {
    const res = await api.configureHashiCorpVault(req);
    await Promise.all([
      refreshHashiCorpVaultStatus().catch(() => {}),
      refreshDefaultSecretVault().catch(() => {}),
    ]);
    return res;
  }

  async function testHashiCorpVault(secretRef?: string) {
    return api.testHashiCorpVault(secretRef);
  }

  async function disconnectHashiCorpVault() {
    const res = await api.disconnectHashiCorpVault();
    await Promise.all([
      refreshHashiCorpVaultStatus().catch(() => {}),
      refreshDefaultSecretVault().catch(() => {}),
    ]);
    return res;
  }

  async function listHashiCorpVaultSecrets() {
    return api.listHashiCorpVaultSecrets();
  }

  async function refreshDefaultSecretVault(): Promise<DefaultSecretVaultResponse | null> {
    try {
      const res = await api.getDefaultSecretVault();
      defaultSecretVault.value = res;
      return res;
    } catch {
      return defaultSecretVault.value;
    }
  }

  async function setDefaultSecretVault(
    vault: string,
    target?: string | null
  ): Promise<DefaultSecretVaultResponse> {
    const res = await api.setDefaultSecretVault({
      default_secret_vault: vault,
      default_vault_target: target ?? null,
    });
    defaultSecretVault.value = res;
    void refreshAccountProfile();
    return res;
  }

  async function migrateIntegrationsToVault(opts?: {
    target_vault?: string | null;
    target_project_id?: string | null;
    force_resync?: boolean;
    include_project_secrets?: boolean;
  }): Promise<MigrateVaultSecretsResponse> {
    const res = await api.migrateIntegrationsToVault(opts);
    await Promise.all([
      refreshIntegrations().catch(() => {}),
      refreshProjectSecrets().catch(() => {}),
      refreshDefaultSecretVault().catch(() => {}),
      refreshAccountProfile().catch(() => {}),
    ]);
    return res;
  }

  async function createBitwardenSmSecret(req: {
    key: string;
    value: string;
    project_id?: string | null;
    note?: string | null;
  }) {
    if (shouldUseNativeBws() || bitwardenStatus.value?.native_sdk) {
      const secret = await bwsNativeCreateSecret({
        key: req.key,
        value: req.value,
        projectId: req.project_id,
        note: req.note,
      });
      addToast('success', `Saved ${secret.key} to Bitwarden`, secret.ref_by_key);
      return { ok: true, secret };
    }
    const res = await api.createBitwardenSmSecret(req);
    addToast('success', `Saved ${res.secret.key} to Bitwarden`, res.secret.ref_by_key);
    return res;
  }

  async function deleteBitwardenSmSecret(id: string) {
    if (shouldUseNativeBws() || bitwardenStatus.value?.native_sdk) {
      await bwsNativeDeleteSecret(id);
      addToast('info', 'Deleted secret from Bitwarden');
      return { ok: true, deleted_id: id };
    }
    const res = await api.deleteBitwardenSmSecret(id);
    addToast('info', 'Deleted secret from Bitwarden');
    return res;
  }

  async function importE2eeVault(passphrase: string, path?: string | null) {
    const res = await api.importE2eeVault(passphrase, path);
    addToast('success', 'Unlocked encrypted Vault', res.message);
    await refreshAll(true);
    return res;
  }

  function setCloudSession(next: CloudSyncSession | null) {
    cloudSession.value = next;
    cloudSyncAuthExpired.value = false;
    if (next) {
      saveCloudSyncSession(next);
      void clientNotesVault.ensureHydrated(next.email?.trim().toLowerCase() || 'default');
    } else {
      clearCloudSyncSession();
      clientNotesVault.resetMemory();
      lastKnownCloudRevision = null;
    }
  }

  async function signOutCloudSession() {
    await revokeDeviceSession(settings.serverUrl, siblingDeviceSessionUrls()).catch(() => {});
    clearAllDeviceSessions();
    enrolledDeviceOrigins.clear();
    syncEngine.stop(true);
    clearCloudSyncSession();
    clearPendingPkce();
    clearPendingOAuthCallbackState();
    clearSavedInfraTokens();
    accountProfileRes.value = null;
    accountProfileSource.value = null;
    settings.clearAuthToken();
    await clearAllSignOutSensitiveState();
    settings.setServerUrl('http://127.0.0.1:8420');
    settings.setupComplete = false;
    addToast('info', 'Signed out', 'Sign in or scan a QR code to reconnect.');
  }

  function isInfraReachableLocally(inf: ManagedInfraSpec): boolean {
    if (infraLiveEndpoints.value[inf.id]?.online) return true;
    if (syncState.value === 'live_sse' && settings.serverUrl) {
      const cur = settings.serverUrl.trim().replace(/\/+$/, '').toLowerCase();
      let curHost = '';
      if (!isLocalhostUrl(cur)) {
        try {
          curHost = new URL(cur).hostname.replace(/^\[|\]$/g, '').toLowerCase();
        } catch {
          curHost = '';
        }
      }
      // Match against ALL known URLs for this Machine, including `metadata.daemon_endpoints`
      // (`:8420`) and `endpoints` (`:8430`) on the same non-loopback host, so being connected live
      // to a unified homelab daemon on `:8420` never flags that homelab as offline.
      const candidates = collectInfraCandidates(inf);
      for (const c of candidates) {
        const u = c.url.trim().replace(/\/+$/, '').toLowerCase();
        if (!u) continue;
        if (u === cur) return true;
        if (curHost && !isLocalhostUrl(u)) {
          try {
            const h = new URL(u).hostname.replace(/^\[|\]$/g, '').toLowerCase();
            if (h && h === curHost) return true;
          } catch {
            // ignore malformed candidate URL
          }
        }
      }
    }
    return false;
  }

  function hydrateFromCloudBundle(bundle: SetupSyncBundle, localSnapshotSavedAt?: string) {
    const localMs = localSnapshotSavedAt ? Date.parse(localSnapshotSavedAt) : Number.NaN;
    const bundleMs = bundle.exported_at ? Date.parse(bundle.exported_at) : Number.NaN;
    const bundleIsOlderThanLocal =
      Number.isFinite(localMs) && Number.isFinite(bundleMs) && bundleMs < localMs;
    const connectedToLiveDaemon =
      (syncState.value === 'live_sse' && !isCloudSyncMode.value) ||
      accountProfileSource.value === 'daemon';

    // Always apply tombstones to projects & tasks so deleted items are never resurrected,
    // and LWW-merge non-destructively when the bundle is not older than local snapshot.
    if (Array.isArray(bundle.projects) || bundle.tombstones) {
      const incomingProjects =
        projects.value.length === 0 || !bundleIsOlderThanLocal ? (bundle.projects ?? []) : [];
      projects.value = mergeLwwEntitiesWithTombstones(
        projects.value,
        incomingProjects,
        bundle.tombstones
      );
    }
    if (Array.isArray(bundle.managed_infras)) {
      // Merge with already-hydrated offlineSnap managedInfras so fresher local endpoint metadata
      // is never clobbered by a slightly older cached Google Drive bundle!
      // Ignore legacy `"local-pc"` entries from remote bundles so Mac & PC never collide.
      const merged = new Map<string, ManagedInfraSpec>();
      for (const inf of bundle.managed_infras) {
        if (!inf?.id || inf.id === 'local-pc') continue;
        merged.set(inf.id, isInfraReachableLocally(inf) ? { ...inf, health: 'healthy' } : inf);
      }
      for (const existing of managedInfras.value) {
        const fromBundle = merged.get(existing.id);
        if (!fromBundle) {
          merged.set(existing.id, existing);
        } else {
          const combinedEndpoints = [
            ...(existing.endpoints ?? []),
            ...(fromBundle.endpoints ?? []),
          ];
          const dedupEp: InfraEndpointCandidate[] = [];
          const seenUrl = new Set<string>();
          for (const ep of combinedEndpoints) {
            const k = ep.url.trim().replace(/\/+$/, '').toLowerCase();
            if (!k || seenUrl.has(k)) continue;
            seenUrl.add(k);
            dedupEp.push(ep);
          }
          const combined: ManagedInfraSpec = {
            ...fromBundle,
            endpoint: existing.endpoint || fromBundle.endpoint,
            endpoints: dedupEp,
          };
          // Health is device-local reachability — never let a synced Google Drive bundle
          // downgrade a locally healthy or live-connected Machine to `offline`.
          const preservedHealth =
            isInfraReachableLocally(combined) ||
            syncState.value === 'live_sse' ||
            (existing.health !== 'offline' && fromBundle.health === 'offline')
              ? isInfraReachableLocally(combined)
                ? 'healthy'
                : existing.health
              : fromBundle.health;
          merged.set(existing.id, {
            ...combined,
            health: preservedHealth,
            last_seen_at:
              existing.last_seen_at &&
              (!fromBundle.last_seen_at || existing.last_seen_at >= fromBundle.last_seen_at)
                ? existing.last_seen_at
                : fromBundle.last_seen_at,
          });
        }
      }
      managedInfras.value = Array.from(merged.values());
    }
    if (Array.isArray(bundle.tasks) || bundle.tombstones) {
      const incomingTasks =
        tasks.value.length === 0 || !bundleIsOlderThanLocal ? (bundle.tasks ?? []) : [];
      tasks.value = mergeLwwEntitiesWithTombstones(
        tasks.value,
        incomingTasks,
        bundle.tombstones
      );
    }
    // When connected to a live daemon, never clobber live daemon projectSecrets or accountProfileRes
    // with secret-free cloud bundles (which strip vault tokens and could falsely look expired!).
    if (!connectedToLiveDaemon) {
      const incomingSecrets = bundle.project_secrets ?? bundle.secrets;
      if (Array.isArray(incomingSecrets)) {
        projectSecrets.value = [...incomingSecrets];
      }
    }
    if (bundle.profile) {
      const mergedDevices = mergeSyncedDevicesList(
        accountProfileRes.value?.profile?.devices,
        bundle.profile.devices
      );
      if (connectedToLiveDaemon && accountProfileRes.value?.profile) {
        accountProfileRes.value = {
          ...accountProfileRes.value,
          profile: {
            ...accountProfileRes.value.profile,
            devices: mergedDevices,
          },
        };
      } else {
        accountProfileRes.value = {
          ok: true,
          profile: {
            ...bundle.profile,
            devices: mergedDevices,
          },
          oauth_configured: accountProfileRes.value?.oauth_configured ?? {
            google: true,
            github: false,
            gitlab: false,
            oidc: false,
          },
          linkable_integrations: accountProfileRes.value?.linkable_integrations ?? [],
          android_sync_uri: accountProfileRes.value?.android_sync_uri ?? '',
        };
        accountProfileSource.value = 'cloud_bundle';
      }
      applySyncedPreferencesIfNewer(bundle.profile);
    }
    // Persist cloud-synced peer Direct Machines & devices into the connected local daemon so
    // periodic `refreshAll()` polls never overwrite cloud-synced Mac/PC peers!
    const cloudPeerInfras = (bundle.managed_infras ?? []).filter((i) => i?.id && i.id !== 'local-pc');
    const cloudPeerDevices = bundle.profile?.devices ?? [];
    if (
      settings.serverUrl &&
      !settings.simulatedOffline &&
      (cloudPeerInfras.length > 0 || cloudPeerDevices.length > 0)
    ) {
      void api
        .mergeCloudPeerBundle({
          managed_infras: cloudPeerInfras,
          devices: cloudPeerDevices,
          tombstones: bundle.tombstones ?? {},
        })
        .then((res) => {
          if (res?.ok) {
            if (Array.isArray(res.managed_infras) && res.managed_infras.length > 0) {
              managedInfras.value = res.managed_infras.map((inf) =>
                isInfraReachableLocally(inf) ? { ...inf, health: 'healthy' } : inf
              );
            }
            if (Array.isArray(res.devices) && accountProfileRes.value?.profile) {
              accountProfileRes.value = {
                ...accountProfileRes.value,
                profile: {
                  ...accountProfileRes.value.profile,
                  devices: mergeSyncedDevicesList(res.devices, cloudPeerDevices),
                },
              };
            }
          }
        })
        .catch(() => null);
    }
    if (!settings.activeProjectId && projects.value.length > 0) {
      settings.activeProjectId = projects.value[0].id;
    }
    // Hydrate & LWW-merge client-owned notes, boards, SpecFlow state, and per-note tombstones.
    const scope =
      bundle.profile?.primary_email?.trim().toLowerCase() || clientNotesScopeKey();
    if (scope !== 'default') {
      lastKnownCloudAccountEmail = scope;
    }
    const prevHydration = pendingClientVaultHydration;
    const nextHydration = (async () => {
      if (prevHydration) {
        await prevHydration.catch(() => {});
      }
      await clientNotesVault.ensureHydrated(scope);
      clientNotesVault.mergeFromBundle(bundle);
    })();
    pendingClientVaultHydration = nextHydration;
    void nextHydration.finally(() => {
      if (pendingClientVaultHydration === nextHydration) {
        pendingClientVaultHydration = null;
      }
    });
    saveCachedDriveBundle(bundle);
  }

  async function tryAttachReachableInfraFromBundle(
    infras: ManagedInfraSpec[],
    bearerToken?: string,
    deferRefresh = false
  ): Promise<boolean> {
    // On Desktop & Android Tauri targeting the managed local/embedded core on localhost,
    // skip endpoint racing completely without flipping `attachingInfra = true`!
    const keepManagedLocalCore = isTauriRuntime() && isLocalhostUrl(settings.serverUrl);
    if (keepManagedLocalCore) {
      if (infras.length > 0 && !settings.simulatedOffline) {
        void api
          .listManagedInfras()
          .catch(() => [] as ManagedInfraSpec[])
          .then((daemonList) => syncRemoteInfrasToLocalCore(daemonList, infras, pendingMigratedRemoteUrl))
          .catch(() => null);
      }
      return false;
    }

    attachingInfra.value = true;
    try {
      // Auto-heal: ONLY reset settings.serverUrl if the endpoint actually answered HTTP 200 as a
      // standalone ae-infra (:8430) compute node. NEVER wipe a valid remote daemon URL just
      // because the phone is temporarily offline or the machine is asleep!
      if (
        isAndroidNativeApp() &&
        settings.serverUrl &&
        !settings.serverUrl.includes('127.0.0.1') &&
        !settings.serverUrl.includes('localhost')
      ) {
        const role = await probeEndpointRole(settings.serverUrl, bearerToken, 1800);
        if (role === 'standalone_infra') {
          syncEngine.stop();
          settings.setServerUrl('http://127.0.0.1:8420');
        }
      }

      if (!infras.length) return false;
      const ordered = [...infras].sort((a, b) => infraAttachPriority(a) - infraAttachPriority(b));
      // Only allow changing `settings.serverUrl` to alternate routes of the SAME configured
      // remote machine (never silently hijacking homelab onto a laptop peer during a restart!).
      // Initial bootstrap (empty/localhost on Android/cloud) may attach any reachable daemon
      // in deterministic priority order (`control_plane` -> `local_hosted` -> `host_node`).
      const attachable = selectAttachableInfras(ordered, settings.serverUrl);

      const preferTailscale = isAndroidNativeApp();

      const probeResultsById = new Map<
        string,
        Awaited<ReturnType<typeof raceInfraEndpoints>>
      >();

      await Promise.all(
        ordered.map(async (infra) => {
          const candidates = collectInfraCandidates(infra).filter((c) => c.kind !== 'localhost');
          if (candidates.length === 0) return;
          const usePreferTailscale =
            preferTailscale ||
            infra.auth_mode === 'oidc' ||
            infra.metadata?.daemon_auth_mode === 'oidc';
          const race = await raceInfraEndpoints(candidates, bearerToken, 2400, {
            preferTailscale: usePreferTailscale,
            fastFailover: usePreferTailscale,
          });
          probeResultsById.set(infra.id, race);
          const existingLive = infraLiveEndpoints.value[infra.id];
          if (!(existingLive?.source === 'daemon' && existingLive.online)) {
            infraLiveEndpoints.value = {
              ...infraLiveEndpoints.value,
              [infra.id]: {
                url: race.reachable ? race.url : infra.endpoint,
                kind: race.kind,
                latencyMs: race.latencyMs,
                online: race.reachable,
                isDaemon: race.isDaemon,
                version: typeof race.info?.version === 'string' ? race.info.version : undefined,
                source: 'client',
              },
            };
          }
          if (race.reachable) {
            managedInfras.value = managedInfras.value.map((m) =>
              m.id === infra.id ? { ...m, health: 'healthy' } : m
            );
          }
        })
      );

      // Only point settings.serverUrl at a core ae-daemon (/api/v1/*); never at standalone ae-infra (:8430),
      // never hijack Tauri Desktop or Android away from their managed local/embedded loopback core,
      // and never switch an already-configured remote machine onto a different machine.
      const winner = keepManagedLocalCore
        ? null
        : pickBestReachableAttachCandidate(attachable, probeResultsById);
      if (winner) {
        const { race, infra } = winner;
        const prevServerUrl = settings.serverUrl;
        const raceInstanceId =
          typeof race.info?.instance_id === 'string' && race.info.instance_id.trim()
            ? race.info.instance_id.trim()
            : null;
        const infraUrls = [
          infra.endpoint,
          ...(infra.endpoints ?? []).map((e) => e.url),
          ...(infra.metadata?.daemon_endpoint ? [infra.metadata.daemon_endpoint] : []),
          ...(infra.metadata?.daemon_endpoints
            ? infra.metadata.daemon_endpoints.split(/[,;\n]+/).map((s) => s.trim()).filter(Boolean)
            : []),
        ];
        // Never unconditionally seed siblingUrls with an unverified prevServerUrl of a different
        // origin — only include prevServerUrl when it matches this exact infra!
        const prevMatchesInfra = infraMatchesServerUrl(infra, prevServerUrl);
        const siblingUrls = prevMatchesInfra ? [prevServerUrl, ...infraUrls] : infraUrls;
        const activeDev = loadDeviceSessionWithSiblings(race.url, siblingUrls, raceInstanceId);
        if (!activeDev && !prevMatchesInfra && settings.authToken?.startsWith('mdk_ds_')) {
          settings.clearAuthToken();
        }
        settings.setServerUrl(race.url);
        // Never clobber an active 30-day rotating device session token (`mdk_ds_`) with a
        // shorter-lived or expired Google JWT during failover / attach!
        if (activeDev && activeDev.accessExpiresAt > Date.now() + 30_000) {
          settings.authToken = activeDev.accessToken;
        } else if (bearerToken && !settings.authToken?.startsWith('mdk_ds_')) {
          settings.authToken = bearerToken;
        }
        syncEngine.start();
        if (!deferRefresh) {
          void refreshAll(true);
        }
        return true;
      }
      return false;
    } finally {
      attachingInfra.value = false;
    }
  }

  /**
   * Desktop Tauri helper: ensure the bundled local daemon (`http://127.0.0.1:8420`) is running,
   * switch the active connection to localhost so sessions can spawn on this machine, and ensure
   * the previously connected remote machine (e.g. homelab) remains federated alongside it.
   */
  async function switchToLocalDesktopDaemon(
    projectIdToEnsure?: string | null
  ): Promise<{ ok: boolean; error?: string }> {
    if (!isTauriRuntime() || isAndroidNativeApp()) {
      return {
        ok: false,
        error: 'Local machine daemon is only available in the MetroDeck Desktop app.',
      };
    }

    const prevRemoteUrl = settings.serverUrl.trim().replace(/\/+$/, '');
    const prevWasRemote = Boolean(prevRemoteUrl) && !isLocalhostUrl(prevRemoteUrl);
    const prevInfras = [...managedInfras.value];
    const prevAuthToken = settings.authToken;

    let localOk = false;
    let lastError = 'Local daemon did not respond on http://127.0.0.1:8420.';
    try {
      const quick = await withTimeout(
        checkDaemonHealth('http://127.0.0.1:8420'),
        1500,
        { ok: false, latencyMs: 1500, error: 'timeout' }
      );
      if (quick.ok) {
        localOk = true;
      } else {
        const st = await withTimeout(ensureLocalDaemon(), 10_000, null);
        if (st?.running) {
          localOk = true;
        } else {
          for (let i = 0; i < 12; i += 1) {
            await new Promise((r) => setTimeout(r, 400));
            const probe = await checkDaemonHealth('http://127.0.0.1:8420');
            if (probe.ok) {
              localOk = true;
              break;
            }
            if (probe.error) lastError = probe.error;
          }
        }
      }
    } catch (err) {
      lastError = err instanceof Error ? err.message : String(err);
    }

    if (!localOk) {
      return { ok: false, error: lastError };
    }

    syncEngine.stop();
    settings.setServerUrl('http://127.0.0.1:8420');
    lastConnectedServerUrl.value = 'http://127.0.0.1:8420';
    lastConnectedInfraId.value = null;
    syncEngine.start();

    await withTimeout(refreshAll(true, { joinInFlight: true }), 4500, false);

    // Preserve the previously connected remote machine (e.g. homelab) as a federated peer on the
    // local daemon if it isn't already registered locally.
    if (prevWasRemote) {
      let prevHost = '';
      try {
        prevHost = new URL(prevRemoteUrl).hostname.toLowerCase();
      } catch {
        prevHost = '';
      }
      const alreadyRegistered = managedInfras.value.some((m) => {
        if (m.id === 'local-pc') return false;
        const urls = [m.endpoint, ...(m.endpoints ?? []).map((e) => e.url)];
        return urls.some((u) => {
          const norm = u.trim().replace(/\/+$/, '').toLowerCase();
          if (norm === prevRemoteUrl.toLowerCase()) return true;
          if (!prevHost) return false;
          try {
            return new URL(norm).hostname.toLowerCase() === prevHost;
          } catch {
            return false;
          }
        });
      });
      if (!alreadyRegistered) {
        const matchedPrev = prevInfras.find((m) => {
          if (m.id === 'local-pc') return false;
          const urls = [m.endpoint, ...(m.endpoints ?? []).map((e) => e.url)];
          return urls.some((u) => {
            const norm = u.trim().replace(/\/+$/, '').toLowerCase();
            if (norm === prevRemoteUrl.toLowerCase()) return true;
            if (!prevHost) return false;
            try {
              return new URL(norm).hostname.toLowerCase() === prevHost;
            } catch {
              return false;
            }
          });
        });
        const isPrevIpLiteral =
          /^\d{1,3}(?:\.\d{1,3}){3}$/.test(prevHost) ||
          (prevHost.includes(':') && /^[0-9a-f:[\]]+$/i.test(prevHost));
        const name =
          matchedPrev?.name ||
          (isPrevIpLiteral ? prevHost : prevHost.split('.')[0]) ||
          'remote-host';
        const authMode = matchedPrev?.auth_mode ?? (prevAuthToken ? 'oidc' : 'disabled');
        await connectInfra({
          name,
          endpoint: prevRemoteUrl,
          endpoints: matchedPrev?.endpoints?.length
            ? matchedPrev.endpoints
            : [{ kind: prevHost.endsWith('.ts.net') ? 'tailscale' : 'lan', url: prevRemoteUrl, priority: 10 }],
          connectivity: matchedPrev?.connectivity ?? (prevHost.endsWith('.ts.net') ? 'tailscale' : 'lan_only'),
          mode: 'host_node',
          auth_mode: authMode,
          use_account_oidc: authMode === 'oidc',
          auth_token: authMode === 'pairing_token' ? prevAuthToken || null : null,
          allocation_mode: matchedPrev?.allocation_mode ?? 'shared_host',
        }).catch(() => {});
      }
    }

    if (projectIdToEnsure && !projects.value.some((p) => p.id === projectIdToEnsure)) {
      if (cloudSession.value) {
        await withTimeout(syncFromGoogleDrive(true).catch(() => null), 3500, null);
      }
      await withTimeout(refreshAll(true, { joinInFlight: true }), 3500, false);
    }

    void refreshHostEnvironments().catch(() => {});
    return { ok: true };
  }

  async function checkCloudProviderForUpdates(force = false): Promise<boolean> {
    const provider = resolveActiveCloudProvider();
    if (!provider || settings.simulatedOffline || cloudSyncing.value) return false;
    const now = Date.now();
    // Deduplicate concurrent non-forced polls from the 30s App.vue and 45s cloud-peer timers.
    if (!force && now - lastCloudStatCheckAt < 25_000) return false;
    lastCloudStatCheckAt = now;

    if (typeof provider.statRemote === 'function') {
      try {
        const stat = await provider.statRemote();
        if (stat?.revision && lastKnownCloudRevision && stat.revision === lastKnownCloudRevision && !force) {
          return false;
        }
      } catch {
        // Fall through to full pull on stat error so expired tokens are surfaced cleanly
      }
    }
    const pulled = await syncFromGoogleDrive(true);
    return Boolean(pulled);
  }

  let inFlightCloudSync: Promise<SetupSyncBundle | null> | null = null;
  let inFlightCloudPush: Promise<boolean> | null = null;

  async function syncFromGoogleDrive(silent = false): Promise<SetupSyncBundle | null> {
    const provider = resolveActiveCloudProvider();
    if (!provider || settings.simulatedOffline) return null;
    if (inFlightCloudSync) {
      return inFlightCloudSync;
    }
    const run = (async (): Promise<SetupSyncBundle | null> => {
      cloudSyncing.value = true;
      try {
        await ensureClientVaultReady();
        const pulled = await provider.pullBundle();
        const bundle = pulled.bundle;
        lastPulledCloudBundle = bundle;
        if (pulled.revision) {
          lastKnownCloudRevision = pulled.revision;
        }
        const freshSession = loadCloudSyncSession();
        if (freshSession) {
          syncOidcAuthTokenFromSession(freshSession);
          cloudSession.value = freshSession;
        }
        cloudSyncAuthExpired.value = false;
        desktopSetupMissing.value = false;
        hydrateFromCloudBundle(bundle);
        await ensureClientVaultReady();
        // When connected to a live daemon, never clobber the daemon's authoritative `lastSyncedAt`.
        if (!(syncState.value === 'live_sse' && !isCloudSyncMode.value)) {
          lastSyncedAt.value = pulled.syncedAt ?? new Date().toISOString();
        }
        // Best-effort attach live compute Infra in background if any PC/homelab is reachable
        if (
          syncState.value !== 'live_sse' &&
          !attachingInfra.value &&
          !(isTauriRuntime() && isLocalhostUrl(settings.serverUrl))
        ) {
          void tryAttachReachableInfraFromBundle(
            bundle.managed_infras ?? [],
            freshSession?.idToken || settings.authToken || undefined
          );
        }
        return bundle;
      } catch (err) {
        if (err instanceof DesktopNotSetUpError) {
          desktopSetupMissing.value = true;
          const dev = currentDeviceDescriptor();
          const initial = createInitialCloudBundle({
            email: cloudSession.value?.email,
            displayName: cloudSession.value?.displayName,
            clientId: settings.clientId,
            deviceName: dev.device_name,
            theme: settings.theme,
          });
          const exportedNotes = clientNotesVault.exportForBundle();
          initial.notes = exportedNotes.notes;
          initial.note_meta = exportedNotes.note_meta;
          initial.note_tombstones = exportedNotes.note_tombstones;
          initial.profile.cloud_provider = provider.id;
          hydrateFromCloudBundle(initial);
          void provider.pushBundle(initial).catch((pushErr) => {
            if (
              pushErr instanceof CloudSyncAuthExpiredError ||
              (isSessionExpiredSyncError(pushErr) && getLastCloudRefreshOutcome() !== 'transient_error')
            ) {
              cloudSyncAuthExpired.value = true;
            }
          });
          return initial;
        }
        if (
          err instanceof CloudSyncAuthExpiredError ||
          (isSessionExpiredSyncError(err) && getLastCloudRefreshOutcome() !== 'transient_error')
        ) {
          cloudSyncAuthExpired.value = true;
        }
        void silent;
        return loadCachedDriveBundle();
      } finally {
        cloudSyncing.value = false;
        inFlightCloudSync = null;
      }
    })();
    inFlightCloudSync = run;
    return run;
  }

  async function pushCloudBundleToDrive(silent = true): Promise<boolean> {
    const provider = resolveActiveCloudProvider();
    if (!provider || settings.simulatedOffline) return false;
    if (inFlightCloudPush) {
      return inFlightCloudPush;
    }
    const run = (async (): Promise<boolean> => {
      if (inFlightCloudSync) {
        await inFlightCloudSync.catch(() => null);
      }
      cloudSyncing.value = true;
      try {
        await ensureClientVaultReady();
        // Pull & LWW-merge latest remote snapshot BEFORE pushing so edits from another device
        // (Mac, Desktop, Android) or a homelab agent MCP call are never overwritten.
        // Fail closed on ANY non-DesktopNotSetUpError pull failure so transient errors can never
        // overwrite Google Drive with stale or partial local state.
        let remoteBundle: SetupSyncBundle | null = null;
        try {
          const pulled = await provider.pullBundle();
          remoteBundle = pulled.bundle;
          clientNotesVault.mergeFromBundle(pulled.bundle);
        } catch (pullErr) {
          if (!(pullErr instanceof DesktopNotSetUpError)) {
            if (
              pullErr instanceof CloudSyncAuthExpiredError ||
              (isSessionExpiredSyncError(pullErr) && getLastCloudRefreshOutcome() !== 'transient_error')
            ) {
              cloudSyncAuthExpired.value = true;
            }
            if (!silent) {
              const msg = pullErr instanceof Error ? pullErr.message : String(pullErr);
              addToast(
                'warning',
                'Cloud sync paused',
                `Aborted push because pulling latest cloud snapshot failed: ${msg}`
              );
            }
            return false;
          }
        }

        const dev = currentDeviceDescriptor();
        const now = new Date().toISOString();
        const baseProfile =
          accountProfile.value ??
          remoteBundle?.profile ??
          createInitialCloudBundle({
            email: cloudSession.value?.email,
            displayName: cloudSession.value?.displayName,
            clientId: settings.clientId,
            deviceName: dev.device_name,
            theme: settings.theme,
          }).profile;

        const selfCollabEndpoints = extractLocalCollabEndpoints(localInfra.value);
        const mergedDevices = mergeSyncedDevicesList(
          [
            ...(baseProfile.devices ?? []),
            {
              client_id: settings.clientId,
              device_name: dev.device_name,
              platform: dev.platform,
              last_sync_at: now,
              collab_endpoints: selfCollabEndpoints.length > 0 ? selfCollabEndpoints : undefined,
            },
          ],
          remoteBundle?.profile?.devices
        );
        const existingCached = remoteBundle ?? loadCachedDriveBundle();
        const mergedTombstones: Record<string, string> = {
          ...(existingCached?.tombstones ?? {}),
          ...(remoteBundle?.tombstones ?? {}),
        };
        const mergedManagedInfras = mergeSyncedManagedInfrasList({
          localInfras: managedInfras.value,
          remoteInfras: remoteBundle?.managed_infras,
          tombstones: mergedTombstones,
          excludeLocalPc: true,
          selfMachineInfraId: localInfra.value?.machine_infra_id ?? null,
        });
        // LWW-merge projects and tasks against remoteBundle honoring tombstones so a fresh
        // desktop boot NEVER overwrites another device's projects or tasks on Google Drive!
        const mergedProjects = mergeLwwEntitiesWithTombstones(
          projects.value,
          remoteBundle?.projects ?? [],
          mergedTombstones
        );
        const mergedTasks = mergeLwwEntitiesWithTombstones(
          tasks.value,
          remoteBundle?.tasks ?? [],
          mergedTombstones
        );
        // Also feed remote peer Direct Machines & devices back into the local daemon immediately!
        if (
          remoteBundle &&
          settings.serverUrl &&
          ((remoteBundle.managed_infras?.length ?? 0) > 0 ||
            (remoteBundle.profile?.devices?.length ?? 0) > 0)
        ) {
          void api
            .mergeCloudPeerBundle({
              managed_infras: (remoteBundle.managed_infras ?? []).filter(
                (i) => i?.id && i.id !== 'local-pc'
              ),
              devices: remoteBundle.profile?.devices ?? [],
              tombstones: mergedTombstones,
            })
            .catch(() => null);
        }
        type SetupSyncBundleV2 = SetupSyncBundle & { integrations?: ProviderIntegration[] };
        const remoteIntegrations = (remoteBundle as SetupSyncBundleV2 | null)?.integrations;
        const cachedIntegrations = (existingCached as SetupSyncBundleV2 | null)?.integrations;
        const preservedIntegrations =
          integrations.value.length > 0
            ? integrations.value
            : Array.isArray(remoteIntegrations)
              ? remoteIntegrations
              : Array.isArray(cachedIntegrations)
                ? cachedIntegrations
                : [];
        const canonicalSecrets =
          projectSecrets.value.length > 0
            ? projectSecrets.value
            : (remoteBundle?.secrets ?? remoteBundle?.project_secrets ?? []);
        const vaultExport = clientNotesVault.exportForBundle();
        const bundle: SetupSyncBundleV2 = {
          schema_version: 2,
          profile: {
            ...baseProfile,
            cloud_provider: provider.id,
            sync_revision: Math.max(baseProfile.sync_revision ?? 0, remoteBundle?.profile?.sync_revision ?? 0) + 1,
            last_synced_at: now,
            updated_at: now,
            devices: mergedDevices,
            preferences: {
              project_tab_order: [...settings.projectTabOrder],
              active_project_id: settings.activeProjectId,
              theme: settings.theme,
              spawn_yolo_mode: settings.spawnYoloMode,
              pinned_project_tabs: settings.pinnedProjectTabs,
              extra: {
                ...(baseProfile.preferences?.extra ?? {}),
                favorite_project_ids: [...settings.favoriteProjectIds],
              },
            },
          },
          projects: mergedProjects,
          managed_infras: mergedManagedInfras,
          extensions: extensions.value.length > 0 ? extensions.value : (remoteBundle?.extensions ?? []),
          tasks: mergedTasks,
          notes: vaultExport.notes,
          note_meta: vaultExport.note_meta,
          note_tombstones: vaultExport.note_tombstones,
          secrets: canonicalSecrets,
          integrations: preservedIntegrations,
          tombstones: mergedTombstones,
          exported_at: now,
        };
        const res = await provider.pushBundle(bundle);
        lastPulledCloudBundle = bundle;
        saveCachedDriveBundle(bundle);
        if (res.revision) {
          lastKnownCloudRevision = res.revision;
        }
        cloudSyncAuthExpired.value = false;
        if (!(syncState.value === 'live_sse' && !isCloudSyncMode.value)) {
          lastSyncedAt.value = res.syncedAt;
        }
        return true;
      } catch (err) {
        if (
          err instanceof CloudSyncAuthExpiredError ||
          (isSessionExpiredSyncError(err) && getLastCloudRefreshOutcome() !== 'transient_error')
        ) {
          cloudSyncAuthExpired.value = true;
        } else if (!silent) {
          const msg = err instanceof Error ? err.message : String(err);
          addToast('warning', 'Cloud sync blocked', msg);
        }
        return false;
      } finally {
        cloudSyncing.value = false;
        inFlightCloudPush = null;
      }
    })();
    inFlightCloudPush = run;
    return run;
  }

  return {
    // Domain state
    overview,
    projects,
    tasks,
    agents,
    entities,
    approvals,
    infraNodes,
    tools,
    permissions,
    toolAllowRules,
    transcriptVersions,
    hosts,
    hostStatuses,
    clawtreeSessions,
    notifications,
    eventLog,
    agentQueues,
    agentActivities,
    integrations,
    mcpIntegrations,
    activeLogins,
    usageSummary,
    managedInfras,
    localInfra,
    storageStatus,
    extensions,
    extensionCatalog,
    daemonSupportedApis,
    accountProfileRes,
    accountProfileSource,
    accountProfile,
    projectSecrets,
    externalSecretClis,
    e2eeVaultPresent,
    tierCapabilities,
    refreshTierCapabilities,
    // Sync state
    syncState,
    syncTransportMode,
    lastSeenSeq,
    lastSyncedAt,
    serverTime,
    reconnectInSec,
    syncError,
    syncAuthExpired,
    cloudSyncAuthExpired,
    primaryAccountSessionExpired,
    autoStartingLocalDaemon,
    loginModalRequested,
    requestLoginModal,
    clearLoginModalRequest,
    switchToLocalWorkspace,
    outbox,
    recentAcks,
    isCommandAcked,
    recordAckedCommandId,
    outboxDrawerOpen,
    commandPaletteOpen,
    presentationOverlayOpen,
    // Runtime/UI
    platform,
    loading,
    attachingInfra,
    initialSyncDone,
    bootStatus,
    bootProgress,
    lastRefreshError,
    toasts,
    prefetchedTranscripts,
    // Computed
    pendingApprovals,
    activeProjectPendingApprovals,
    activeProjectAgentsNeedingInput,
    pendingOutboxCount,
    ambiguousOutboxCount,
    strandedOutboxCount,
    failedOutboxCount,
    criticalUpsNodes,
    criticalInfraAlerts,
    agentsNeedingInput,
    sttAvailable,
    connectedIntegrations,
    connectedGitIntegrations,
    activeProject,
    lastProjectId,
    // Methods
    init,
    skipBootScreen,
    refreshAll,
    syncNow,
    forceReconnect,
    signInWithBroker,
    oauthFlow,
    beginOAuthFlow,
    advanceOAuthFlow,
    failOAuthFlow,
    clearOAuthFlow,
    handleForegroundResume,
    checkDaemonHealth,
    addToast,
    notifyExportLanded,
    dismissToast,
    queueCommand,
    setActiveProject,
    switchToLastProject,
    createProject,
    updateProject,
    projectToDelete,
    requestDeleteProject,
    cancelDeleteProject,
    closeProjectResources,
    deleteProject,
    linkProjectResource,
    unlinkProjectResource,
    createTask,
    updateTask,
    spawnAgent,
    cancelQueuedOutboxCommand,
    waitForCommandAck,
    promptAgent,
    shutdownAgent,
    forkAgent,
    renameAgent,
    setAgentPermissionMode,
    setAgentModel,
    interruptAgent,
    setAgentQueue,
    setAgentActivity,
    getQueueMutationSeq,
    markLivePromptSighted,
    queuedCountForAgent,
    sendQueuedPromptNow,
    deleteQueuedPrompt,
    updateAgentQueuedPrompt,
    holdQueuedPrompt,
    getAgentGoal,
    setAgentGoal,
    stopAgentGoal,
    getAgentBackground,
    respondAgentApproval,
    uploadAgentAttachment,
    getAgentTranscript,
    captureAgentTmux,
    sendAgentTmux,
    decideApproval,
    invokeToolQueued,
    clawtreeSend,
    cancelQueuedCommand,
    discardOutboxCommand,
    dismissFailedCommand,
    retryFailedWithNewId,
    upsertHost,
    probeHostStatus,
    spinUpHost,
    spinDownHost,
    ingestInfraTelemetry,
    sendSampleUpsTelemetry,
    registerTool,
    upsertPermission,
    listToolPermissions,
    addToolPermission,
    deleteToolPermission,
    registerBuiltinInvoiceWorkflow,
    registerBuiltinSttTool,
    triggerDemoInvoiceDraft,
    refreshIntegrations,
    peerIntegrationsByInfra,
    upsertIntegration,
    deleteIntegration,
    refreshMcpIntegrations,
    upsertMcpIntegration,
    patchMcpIntegration,
    deleteMcpIntegration,
    setAgentMcps,
    startIntegrationLogin,
    pollIntegrationLogin,
    sendIntegrationLoginInput,
    cancelIntegrationLogin,
    openIntegrationLoginBrowser,
    setIntegrationCredentials,
    verifyIntegration,
    logoutIntegration,
    setAgentIntegration,
    setAgentTransport,
    syncIntegrationSessions,
    listIntegrationRepos,
    createIntegrationRepo,
    projectWorkspaceInfo,
    projectCodeOverview,
    projectCodeDiff,
    projectReadFile,
    notesList,
    notesReadFile,
    notesWriteFile,
    notesCreateFolder,
    notesDeleteEntry,
    notesHistory,
    notesCheckpoint,
    notesUndo,
    notesRestore,
    notesMoveEntry,
    exportNotesKeep,
    syncNotesGoogleDrive,
    projectGitStatus,
    projectGitInit,
    projectGitFetch,
    projectGitPull,
    projectGitPush,
    switchProjectGitAccount,
    loadUsage,
    loadAgentQueue,
    refreshUsage,
    recordUsage,
    updateUsageConfig,
    defaultSessionByProject,
    isOrchestratorRole,
    getProjectOrchestrator,
    getDefaultSessionForProject,
    setDefaultSessionForProject,
    spawnProjectOrchestrator,
    orchestratorSend,
    listProjectVms,
    listInfraEnvironments,
    vmTerminals,
    upsertVmTerminalLocal,
    removeVmTerminalLocal,
    listVmTerminals,
    createVmTerminal,
    closeVmTerminal,
    browserTabs,
    pendingFocusBrowserTabId,
    refreshBrowserTabs,
    openBrowserTab,
    closeBrowserTab,
    clearPendingFocusBrowserTab,
    pendingCodeReviews,
    projectPipelineMode,
    getVsCodeStatus,
    startVsCodeWeb,
    openInVsCode,
    submitCodeReview,
    getApprovalDiff,
    setProjectPipelineMode,
    refreshLocalInfra,
    lastConnectedServerUrl,
    lastConnectedInfraId,
    ensureFreshSessionTokens,
    maybeEnrollDeviceSession,
    refreshOidcAuthToken,
    hostEnvironments,
    refreshHostEnvironments,
    updateLocalInfra,
    setupLocalTailscale,
    setupInfraTailscale,
    setupLocalNetbird,
    setupInfraNetbird,
    connectInfra,
    installInfraSsh,
    installInfraProvider,
    deleteManagedInfra,
    patchManagedInfra,
    retryManagedInfraInstall,
    getManagedInfraAudit,
    getStackTopology,
    probeManagedInfra,
    triggerInfraUpdate,
    updatingInfras,
    localDaemonUpdateState,
    isLocalDaemonUpdating,
    desktopUpdateInFlight,
    infraPowerAction,
    getInfraRemoteConfig,
    putInfraRemoteConfig,
    updateProjectInfras,
    refreshStorageStatus,
    migrateStorage,
    syncStorageNow,
    restoreStorage,
    previewExtensionSource,
    installExtension,
    updateExtension,
    upgradeExtension,
    upgradeAllExtensions,
    outdatedExtensions,
    incompatibleExtensions,
    extensionAvailableVersion,
    isExtensionUpdateAvailable,
    getUpdateCompatibility,
    simulateUpdateCompatibility,
    runCompatibilitySelfTest,
    reconcileExtensions,
    deleteExtension,
    discoverExtension,
    refreshExtensions,
    testExtensionAction,
    deleteTool,
    deletePermission,
    refreshAccountProfile,
    completeOnboarding,
    linkAccount,
    syncLinkedGoogleTokensQuietly,
    unlinkAccount,
    setPrimaryAccount,
    signOutAccount,
    lastOAuthError,
    saveOAuthClientConfig,
    startOAuthLink,
    syncSetupBundleNow,
    systemUpdateStatus,
    updateRestartInFlight,
    beginUpdateRestart,
    desktopAppUpdate,
    checkingUpdates,
    daemonVersion,
    daemonRestartRequired,
    daemonUpdateAvailable,
    desktopUpdateAvailable,
    updateAvailable,
    versionMismatch,
    refreshUpdateStatus,
    syncDaemonUpdateCheck,
    refreshDesktopAppUpdate,
    applyDesktopAppUpdate,
    checkForUpdates,
    saveUpdateConfig,
    applySystemUpdate,
    rollbackSystemUpdate,
    restartSystemDaemon,
    branchesOverview,
    loadingBranches,
    refreshBranches,
    pollBranchStatus,
    activateBranch,
    connectThisDesktopToSandbox,
    stopBranchAndReturnToAlpha,
    refreshProjectSecrets,
    createProjectSecret,
    pushExternalSecret,
    updateProjectSecret,
    deleteProjectSecret,
    verifyProjectSecret,
    exportE2eeVault,
    importE2eeVault,
    listInfraLeases,
    issueInfraLease,
    revokeInfraLeases,
    bitwardenStatus,
    bitwardenSmSecrets,
    refreshBitwardenStatus,
    configureBitwarden,
    verifyAllSecrets,
    getCliSessionSyncPolicy,
    setCliSessionSyncPolicy,
    unlockBitwarden,
    disconnectBitwarden,
    testBitwardenRef,
    installBitwardenCli,
    listBitwardenSmSecrets,
    listBitwardenSmProjects,
    onePasswordStatus,
    refreshOnePasswordStatus,
    configureOnePassword,
    testOnePassword,
    disconnectOnePassword,
    listOnePasswordVaults,
    hashiCorpVaultStatus,
    refreshHashiCorpVaultStatus,
    configureHashiCorpVault,
    testHashiCorpVault,
    disconnectHashiCorpVault,
    listHashiCorpVaultSecrets,
    defaultSecretVault,
    refreshDefaultSecretVault,
    setDefaultSecretVault,
    migrateIntegrationsToVault,
    createBitwardenSmSecret,
    deleteBitwardenSmSecret,
    linkBitwardenSecretToVault,
    cloudSession,
    cloudSyncing,
    daemonClientOnly,
    canHostLocalSessions,
    embeddedCoreUrl,
    loopbackTokenForUrl,
    desktopSetupMissing,
    infraLiveEndpoints,
    recordDaemonActiveEndpoint,
    resolveLiveEndpointForInfra,
    isInfraReachableLocally,
    hasNoDaemonBackend,
    isCloudSyncMode,
    pendingQuickSpawnIntent,
    pendingVmTerminalHostId,
    sessionNotificationAlerts,
    pendingJumpToSession,
    getSessionNotification,
    getProjectNotificationSummary,
    acknowledgeSessionNotification,
    acknowledgeProjectOnlyNotifications,
    requestJumpToSession,
    consumePendingJumpToSession,
    requestQuickSpawn,
    consumeQuickSpawnIntent,
    requestOpenVmTerminal,
    consumeOpenVmTerminalHostId,
    setCloudSession,
    signOutCloudSession,
    ensureCloudAccountLinkedToDaemon,
    hydrateFromCloudBundle,
    activeCloudProviderId,
    isClientCloudNotesActive,
    checkCloudProviderForUpdates,
    syncFromGoogleDrive,
    pushCloudBundleToDrive,
    switchToLocalDesktopDaemon,
    spawnAgentDirect,
    getSpecFlowState,
    putSpecFlowState,
    mutateSpecFlowComment,
    saveSpecFlowMemory,
    getSpecFlowContext,
    putSpecFlowContext,
    listSpecFlowTasks,
    launchSpecFlowTask,
    specFlowTaskAction,
    api,
  };
});

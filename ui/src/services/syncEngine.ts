import type {
  ClientCommand,
  CommandAck,
  CommandAction,
  OutboxEntry,
  ServerEvent,
  SyncConnectionState,
  SyncResponse,
} from '@/types/protocol';
import { AeApiClient, ApiHttpError } from './api';
import { isLocalhostUrl, isSafeBearerEndpoint } from './endpointRace';
import { durableStorage } from './storage';
import { generateUuidV7 } from './uuid7';
import type { FailoverInfraLike } from '@/utils/endpointFailover';
import {
  normalizeSyncServerKey,
  reconcileCursorWithServerLatest,
  resolveInitialCursor,
  switchServerCursor,
} from '@/utils/syncCursor';
import {
  demoteInFlightToAmbiguous,
  filterDeliverableOutboxEntries,
  filterFreshSyncEvents,
  hasActiveServerAmbiguousOutbox,
  isOutboxEntryStranded,
  reconcileUnacknowledgedInFlight,
} from '@/utils/syncReconcile';

export interface SyncStateMeta {
  authExpired: boolean;
  consecutiveFailures: number;
  transportMode: 'sse' | 'http_poll';
}

export interface SyncEngineCallbacks {
  getServerUrl: () => string;
  getAuthToken: () => string;
  getLoopbackToken?: () => string | null;
  onRefreshAuthToken?: () => Promise<string | null>;
  getClientId: () => string;
  isSimulatedOffline: () => boolean;
  /** Optional known ManagedInfras for same-machine LAN <-> Tailscale outbox matching. */
  getManagedInfras?: () => readonly FailoverInfraLike[];
  onStateChange: (
    state: SyncConnectionState,
    reconnectInSec?: number,
    lastError?: string | null,
    meta?: SyncStateMeta
  ) => void;
  onReconnectFailed?: (info: {
    consecutiveFailures: number;
    isAuthError: boolean;
    error: string | null;
  }) => void;
  onSyncSnapshot: (payload: {
    lastSeenSeq: number;
    lastSyncedAt: string | null;
    serverTime?: string;
    outbox: OutboxEntry[];
    recentAcks: CommandAck[];
  }) => void;
  onEvents: (events: ServerEvent[], fromLiveSse: boolean) => void;
  onAcks: (acks: CommandAck[]) => void;
  onCursorReset?: () => void;
}

const BACKOFF_SCHEDULE_SEC = [1, 2, 3, 5, 8, 10];
const AUTH_BACKOFF_SCHEDULE_SEC = [12, 20, 30];

function formatUnauthorizedError(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err ?? '');
  const clean = raw
    .replace(/^HTTP\s+401\s*:?\s*/i, '')
    .replace(/^SSE\s+HTTP\s+401\s*:?\s*/i, '')
    .trim();
  if (!clean || /^unauthorized$/i.test(clean)) {
    return 'Authentication required (HTTP 401)';
  }
  return `Authentication required (HTTP 401): ${clean}`;
}

function isUnauthorizedError(err: unknown): boolean {
  if (err instanceof ApiHttpError && err.status === 401) {
    return true;
  }
  const msg = err instanceof Error ? err.message : String(err ?? '');
  return /\b401\b|missing Authorization|unauthorized|invalid or expired.*token/i.test(msg);
}

export function describeCommandAction(action: CommandAction): string {
  switch (action.type) {
    case 'upsert_entity':
      return `Upsert entity "${action.name}"`;
    case 'create_project':
      return `Create project "${action.name}"`;
    case 'link_project_resource':
      return `Link "${action.resource.label}" to project`;
    case 'unlink_project_resource':
      return `Unlink resource ${action.resource_id.slice(0, 10)}`;
    case 'create_task':
      return `Create task "${action.title}"`;
    case 'update_task':
      return `Update task ${action.task_id.slice(0, 10)}${action.patch.status ? ` → ${action.patch.status}` : ''}`;
    case 'spawn_agent':
      return `Spawn ${typeof action.runtime === 'string' ? action.runtime : action.runtime.custom} agent "${action.name}"`;
    case 'prompt_agent':
      return `Prompt ${action.agent_id.slice(0, 10)}: "${action.request.prompt.slice(0, 36)}"`;
    case 'decide_approval':
      return `${action.decision.approve ? 'Approve' : 'Deny'} ${action.approval_id.slice(0, 12)}`;
    case 'invoke_tool':
      return `Invoke tool ${action.tool_name}`;
    case 'clawtree_send':
      return `Clawtree → ${action.to}: "${action.message.slice(0, 32)}"`;
  }
}

export class DurableSyncEngine {
  private api: AeApiClient;
  private outbox: OutboxEntry[] = [];
  private recentAcks: CommandAck[] = [];

  /**
   * Callers waiting for a specific command's ack.
   *
   * The outbox deliberately returns before the network round trip, so a caller that needs the
   * server's actual answer — delivered, or parked in the agent's queue — has no way to get it.
   * This is that way, without making the send path itself blocking.
   */
  private ackWaiters = new Map<string, Array<(ack: CommandAck) => void>>();
  private lastSeenSeq = 0;
  private activeServerKey = '';
  private seqByServer: Record<string, number> = {};
  private lastSyncedAt: string | null = null;
  private serverTime: string | undefined;
  private state: SyncConnectionState = 'offline';
  private lastError: string | null = null;
  private authExpired = false;
  private consecutiveFailures = 0;
  private sseConsecutiveFailures = 0;
  private sseRetryAfterMs = 0;
  private httpPollFallbackActive = false;
  private lastHttpSyncOkAt = 0;

  private sseAbort: AbortController | null = null;
  private syncAbort: AbortController | null = null;
  private fastDispatchAborts = new Set<AbortController>();
  private sseUrl: string | null = null;
  private sseToken: string | null = null;
  private sseLoopbackToken: string | null = null;
  private sseConnectTimer: ReturnType<typeof setTimeout> | null = null;
  private sseIdleTimer: ReturnType<typeof setInterval> | null = null;
  private httpPollTimer: ReturnType<typeof setTimeout> | null = null;
  private fastRetryTimer: ReturnType<typeof setTimeout> | null = null;
  private livenessTimer: ReturnType<typeof setInterval> | null = null;
  private lastSseActivityAt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private countdownTimer: ReturnType<typeof setInterval> | null = null;
  private backoffIndex = 0;
  private syncing = false;
  private syncStartedAt = 0;
  private syncEpoch = 0;
  private syncRunId = 0;
  private syncPendingAfterCurrent = false;
  private needsReconnectOnVisible = false;
  private started = false;
  private pendingSseEventsToPersist: ServerEvent[] = [];
  private ssePersistTimer: ReturnType<typeof setTimeout> | null = null;
  private sseMetaDirty = false;
  private desktopHideSuspendTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(private cb: SyncEngineCallbacks) {
    this.api = new AeApiClient(() => ({
      baseUrl: this.cb.getServerUrl(),
      authToken: this.cb.getAuthToken(),
      loopbackToken: this.cb.getLoopbackToken?.() ?? null,
      onUnauthorized: this.cb.onRefreshAuthToken,
    }));
  }

  private abortFastDispatches(): void {
    for (const ctrl of this.fastDispatchAborts) {
      ctrl.abort();
    }
    this.fastDispatchAborts.clear();
  }

  getState(): SyncConnectionState {
    return this.state;
  }

  isAuthExpired(): boolean {
    return this.authExpired;
  }

  private hasAmbiguousOutbox(): boolean {
    const active = this.activeServerKey || normalizeSyncServerKey(this.cb.getServerUrl());
    return hasActiveServerAmbiguousOutbox(this.outbox, active, this.cb.getManagedInfras?.());
  }

  private setState(next: SyncConnectionState, reconnectInSec?: number) {
    this.state = next;
    if (next === 'live_sse') {
      this.lastError = null;
      this.authExpired = false;
      this.consecutiveFailures = 0;
    }
    this.cb.onStateChange(next, reconnectInSec, this.lastError, {
      authExpired: this.authExpired,
      consecutiveFailures: this.consecutiveFailures,
      transportMode: this.httpPollFallbackActive ? 'http_poll' : 'sse',
    });
  }

  /**
   * Fast-forwards the sync cursor after a fresh boot `refreshAll()` fetched canonical state,
   * avoiding up to 10 sequential `/api/v1/sync` catch-up pages when the outbox is empty and
   * `lastSeenSeq === 0` or behind by a huge gap.
   */
  fastForwardCursor(serverLatestSeq: number): void {
    if (typeof serverLatestSeq !== 'number' || !Number.isFinite(serverLatestSeq)) return;
    if (serverLatestSeq <= this.lastSeenSeq) return;
    this.alignCursorToActiveServer();
    const activeOrigin = this.activeServerKey || normalizeSyncServerKey(this.cb.getServerUrl());
    const deliverable = filterDeliverableOutboxEntries(
      this.outbox,
      activeOrigin,
      this.cb.getManagedInfras?.()
    );
    if (deliverable.length > 0) return;
    const gap = serverLatestSeq - this.lastSeenSeq;
    if (this.lastSeenSeq !== 0 && gap <= 200) return;

    this.lastSeenSeq = serverLatestSeq;
    if (this.activeServerKey) {
      this.seqByServer[this.activeServerKey] = serverLatestSeq;
    }
    this.lastSyncedAt = new Date().toISOString();
    void durableStorage
      .setSyncMeta({
        lastSeenSeq: this.lastSeenSeq,
        lastSyncedAt: this.lastSyncedAt,
        seqByServer: { ...this.seqByServer },
      })
      .catch(() => {});
    this.emitSnapshot();
  }

  /**
   * In-place auth token rotation for remote daemons: updates SSE Authorization header gently
   * WITHOUT aborting in-flight `/api/v1/sync` calls or demoting outbox entries to `ambiguous_retry`.
   */
  onAuthTokenRotated(): void {
    if (!this.started || this.isOfflineNow() || this.isDocumentHidden()) return;
    const nextToken = this.cb.getAuthToken().trim();
    const wasAuthExpired = this.authExpired;
    if (wasAuthExpired) {
      this.authExpired = false;
      this.backoffIndex = 0;
    }
    if (this.sseAbort && this.sseToken !== nextToken) {
      this.stopSse();
      this.ensureSseStream();
    }
    if (wasAuthExpired && !this.syncing) {
      this.clearTimers();
      void this.syncNow();
    }
  }

  private emitSnapshot() {
    this.cb.onSyncSnapshot({
      lastSeenSeq: this.lastSeenSeq,
      lastSyncedAt: this.lastSyncedAt,
      serverTime: this.serverTime,
      outbox: [...this.outbox],
      recentAcks: [...this.recentAcks],
    });
  }

  private isOfflineNow(): boolean {
    if (this.cb.isSimulatedOffline()) return true;
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return true;
    return false;
  }

  async hydrate(): Promise<ServerEvent[]> {
    const serverUrl = this.cb.getServerUrl();
    durableStorage.setActiveServerKey(serverUrl);
    const [meta, outbox, events, acks] = await Promise.all([
      durableStorage.getSyncMeta(),
      durableStorage.listOutbox(),
      durableStorage.listCachedEvents(150, serverUrl),
      durableStorage.getRecentAcks(),
    ]);
    const cursor = resolveInitialCursor(meta, this.cb.getServerUrl());
    this.activeServerKey = cursor.activeServerKey;
    this.lastSeenSeq = cursor.lastSeenSeq;
    this.seqByServer = cursor.seqByServer;
    this.lastSyncedAt = meta.lastSyncedAt;
    // Any command previously left in_flight across a browser reload/crash enters ambiguous_retry
    this.outbox = outbox.map((entry) =>
      entry.status === 'in_flight' ? { ...entry, status: 'ambiguous_retry' } : entry
    );
    this.recentAcks = acks;
    this.emitSnapshot();
    return events;
  }

  private alignCursorToActiveServer(): boolean {
    const switched = switchServerCursor(
      {
        activeServerKey: this.activeServerKey,
        lastSeenSeq: this.lastSeenSeq,
        seqByServer: this.seqByServer,
      },
      this.cb.getServerUrl()
    );
    if (!switched.changed) return false;
    this.activeServerKey = switched.activeServerKey;
    this.lastSeenSeq = switched.lastSeenSeq;
    this.seqByServer = switched.seqByServer;
    void durableStorage
      .setSyncMeta({
        lastSeenSeq: this.lastSeenSeq,
        seqByServer: { ...this.seqByServer },
      })
      .catch(() => {});
    this.emitSnapshot();
    return true;
  }

  start(): void {
    if (this.started) return;
    this.started = true;
    if (typeof window !== 'undefined') {
      window.addEventListener('online', this.handleNetworkOnline);
      window.addEventListener('offline', this.handleNetworkOffline);
      window.addEventListener('focus', this.handleWindowFocus);
      window.addEventListener('pointerdown', this.handleUserInteractionWake, { passive: true });
      window.addEventListener('keydown', this.handleUserInteractionWake, { passive: true });
    }
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', this.handleVisibilityChange);
    }
    this.startLivenessWatchdog();
    void this.syncNow();
  }

  stop(discardPending = false): void {
    this.started = false;
    this.syncEpoch += 1;
    this.abortFastDispatches();
    this.syncAbort?.abort();
    this.syncAbort = null;
    this.syncing = false;
    this.syncStartedAt = 0;
    this.syncPendingAfterCurrent = false;
    this.needsReconnectOnVisible = false;
    this.stopLivenessWatchdog();
    if (discardPending) {
      if (this.ssePersistTimer) {
        clearTimeout(this.ssePersistTimer);
        this.ssePersistTimer = null;
      }
      this.pendingSseEventsToPersist = [];
      this.sseMetaDirty = false;
      this.outbox = [];
      this.recentAcks = [];
      this.lastSeenSeq = 0;
      this.seqByServer = {};
      this.lastSyncedAt = null;
    } else {
      this.flushSsePersistenceNow();
    }
    this.stopSse();
    this.clearTimers();
    if (typeof window !== 'undefined') {
      window.removeEventListener('online', this.handleNetworkOnline);
      window.removeEventListener('offline', this.handleNetworkOffline);
      window.removeEventListener('focus', this.handleWindowFocus);
      window.removeEventListener('pointerdown', this.handleUserInteractionWake);
      window.removeEventListener('keydown', this.handleUserInteractionWake);
    }
    if (typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', this.handleVisibilityChange);
    }
  }

  private isDocumentHidden(): boolean {
    return typeof document !== 'undefined' && document.hidden;
  }

  private startLivenessWatchdog() {
    this.stopLivenessWatchdog();
    // Self-healing invariant: every 10s while visible & online, verify the engine is NEVER
    // stranded in `reconnecting`/`offline` without an active retry timer, and never wedged in `syncing`.
    this.livenessTimer = setInterval(() => {
      if (!this.started || this.isDocumentHidden() || this.isOfflineNow()) return;
      if (this.syncing && this.syncStartedAt > 0 && Date.now() - this.syncStartedAt > 35_000) {
        void this.forceReconnectNow();
        return;
      }
      if (
        this.state !== 'live_sse' &&
        !this.syncing &&
        !this.sseAbort &&
        this.reconnectTimer === null &&
        this.httpPollTimer === null
      ) {
        void this.syncNow();
      }
    }, 10_000);
  }

  private stopLivenessWatchdog() {
    if (this.livenessTimer) {
      clearInterval(this.livenessTimer);
      this.livenessTimer = null;
    }
  }

  private handleUserInteractionWake = () => {
    if (!this.started || this.isOfflineNow() || this.isDocumentHidden()) return;
    // Zero-overhead wakeup if Windows WebView2 restored a window without firing visibilitychange/focus
    if (
      this.needsReconnectOnVisible ||
      (this.state !== 'live_sse' &&
        !this.syncing &&
        !this.sseAbort &&
        this.reconnectTimer === null &&
        this.httpPollTimer === null)
    ) {
      this.handleResume(false);
    }
  };

  private handleWindowFocus = () => {
    if (!this.started) return;
    // Never abort an active, healthy `/api/v1/sync` pass on window focus (prevents flashing
    // "Verifying message delivery…" and demoting in-flight commands when alt-tabbing back).
    if (this.syncing && this.syncStartedAt > 0 && Date.now() - this.syncStartedAt < 30_000) {
      return;
    }
    if (
      this.needsReconnectOnVisible ||
      this.state !== 'live_sse' ||
      (!this.sseAbort && !this.httpPollTimer) ||
      Date.now() - this.lastSseActivityAt > 25_000
    ) {
      this.handleResume(false);
    }
  };

  private handleVisibilityChange = () => {
    if (typeof document === 'undefined') return;
    if (document.visibilityState === 'visible') {
      if (this.desktopHideSuspendTimer) {
        clearTimeout(this.desktopHideSuspendTimer);
        this.desktopHideSuspendTimer = null;
      }
      if (this.started && !this.livenessTimer) {
        this.startLivenessWatchdog();
      }
      this.handleResume(this.needsReconnectOnVisible);
    } else {
      const isMobileUa =
        typeof navigator !== 'undefined' && /android|iphone|ipad|ipod/i.test(navigator.userAgent);
      const suspendNow = () => {
        this.desktopHideSuspendTimer = null;
        if (typeof document !== 'undefined' && document.visibilityState === 'visible') return;
        this.stopSse();
        this.flushSsePersistenceNow();
        this.clearTimers();
        this.stopLivenessWatchdog();
        this.needsReconnectOnVisible = true;
      };
      if (isMobileUa) {
        // Suspend immediately on mobile so cellular/Wi-Fi radios enter deep sleep.
        suspendNow();
      } else {
        // On desktop, give quick alt-tabs a 45s grace period before tearing down live SSE so
        // tabbing away for a few seconds never triggers a reconnect cycle or banner flash.
        this.flushSsePersistenceNow();
        if (this.desktopHideSuspendTimer) clearTimeout(this.desktopHideSuspendTimer);
        this.desktopHideSuspendTimer = setTimeout(suspendNow, 45_000);
      }
    }
  };

  /**
   * Immediately cancels any pending backoff timer, aborts any stalled in-flight sync or
   * stale SSE stream, resets backoff to 0, and runs syncNow() immediately.
   * Ensures waking from pocket Doze, daemon restarts, or clicking "Reconnect now" never stalls.
   */
  async forceReconnectNow(opts?: { preserveSseFailures?: boolean }): Promise<boolean> {
    if (!this.started) {
      this.start();
    }
    this.clearTimers();
    this.backoffIndex = 0;
    this.authExpired = false;
    this.consecutiveFailures = 0;
    if (!opts?.preserveSseFailures) {
      this.sseConsecutiveFailures = 0;
      this.sseRetryAfterMs = 0;
      this.httpPollFallbackActive = false;
    }
    this.needsReconnectOnVisible = false;
    this.stopSse();

    // Abort any stalled in-flight `/api/v1/sync` OR `dispatchCommandFast` call so reconnect/failover
    // can NEVER be blocked or leave a command stranded in `in_flight` across an endpoint switch.
    // Demote ALL `in_flight` entries back to `ambiguous_retry` unconditionally BEFORE starting the
    // new sync pass — even when `this.syncing` was false (e.g. a fast-dispatched command sent during
    // `live_sse`), its aborted handler exits early on epoch mismatch, so without this those entries
    // would stay stranded in `in_flight` and be skipped by every subsequent flush!
    const reconnectEpoch = ++this.syncEpoch;
    this.abortFastDispatches();
    if (this.syncing) {
      this.syncAbort?.abort();
      this.syncAbort = null;
      this.syncing = false;
      this.syncStartedAt = 0;
      this.syncPendingAfterCurrent = false;
    }
    const demoted = demoteInFlightToAmbiguous(this.outbox);
    if (demoted.length > 0) {
      for (const item of demoted) {
        await durableStorage.upsertOutboxEntry(item).catch(() => {});
      }
      if (this.syncEpoch !== reconnectEpoch || !this.started) {
        return false;
      }
      this.emitSnapshot();
    }

    if (this.isOfflineNow()) {
      this.setState('offline');
      return false;
    }

    this.setState(this.hasAmbiguousOutbox() ? 'ambiguous_retry' : 'reconnecting', 0);
    return this.syncNow();
  }

  /**
   * Self-healing hook: called whenever an ordinary HTTP API refresh succeeds against the daemon.
   * Only wakes the sync engine when it is actually stranded in backoff/offline — NEVER aborts an
   * active sync or an in-flight SSE handshake.
   */
  notifyDaemonReachable(): void {
    if (!this.started || this.isOfflineNow() || this.isDocumentHidden()) return;
    if (
      (this.state === 'reconnecting' ||
        this.state === 'offline' ||
        this.state === 'ambiguous_retry') &&
      !this.syncing &&
      !this.sseAbort &&
      !this.httpPollTimer
    ) {
      // Preserve sseConsecutiveFailures so a buffering proxy that already fell back to clean
      // HTTP polling is NEVER forced back into a 25s SSE handshake hang loop.
      void this.forceReconnectNow({ preserveSseFailures: true });
    }
  }

  /**
   * Call when returning from background / Doze or changing network/server URL.
   * Tears down any potentially dead half-open SSE socket and immediately re-syncs.
   */
  handleResume(forceReconnect = false): void {
    if (!this.started) {
      if (forceReconnect) {
        this.start();
      }
      return;
    }
    if (this.isOfflineNow()) {
      this.stopSse();
      this.flushSsePersistenceNow();
      this.clearTimers();
      this.setState('offline');
      return;
    }
    // Never abort an active, healthy `/api/v1/sync` pass on non-forced focus/resume wakeups.
    if (
      !forceReconnect &&
      this.syncing &&
      this.syncStartedAt > 0 &&
      Date.now() - this.syncStartedAt < 30_000
    ) {
      return;
    }
    const staleMs = Date.now() - this.lastSseActivityAt;
    const syncStalled =
      this.syncing && this.syncStartedAt > 0 && Date.now() - this.syncStartedAt >= 30_000;
    const hasPendingOutbox = this.outbox.some(
      (e) => e.status === 'queued' || e.status === 'ambiguous_retry'
    );
    const waitingToReconnect =
      this.needsReconnectOnVisible ||
      this.state === 'reconnecting' ||
      this.state === 'ambiguous_retry' ||
      this.state === 'offline' ||
      this.reconnectTimer !== null;
    const hasActiveTransport = Boolean(this.sseAbort || (this.httpPollFallbackActive && this.httpPollTimer));
    if (
      forceReconnect ||
      syncStalled ||
      waitingToReconnect ||
      hasPendingOutbox ||
      !hasActiveTransport ||
      (!this.httpPollFallbackActive && staleMs > 25_000)
    ) {
      void this.forceReconnectNow({
        preserveSseFailures: !forceReconnect && this.httpPollFallbackActive,
      });
    }
  }

  private handleNetworkOnline = () => {
    if (!this.cb.isSimulatedOffline()) {
      void this.forceReconnectNow();
    }
  };

  private handleNetworkOffline = () => {
    this.stopSse();
    this.clearTimers();
    this.setState('offline');
  };

  handleSimulatedOfflineChange(simulated: boolean): void {
    if (simulated) {
      this.stopSse();
      this.flushSsePersistenceNow();
      this.clearTimers();
      this.setState('offline');
    } else {
      void this.forceReconnectNow();
    }
  }

  /**
   * NYC Subway Mode guarantee: ALWAYS persist ClientCommand with UUIDv7 to IndexedDB BEFORE network I/O.
   */
  async enqueueCommand(action: CommandAction, customSummary?: string): Promise<OutboxEntry> {
    const command: ClientCommand = {
      command_id: generateUuidV7(),
      client_id: this.cb.getClientId(),
      queued_at: new Date().toISOString(),
      action,
    };
    const entry: OutboxEntry = {
      command,
      status: 'queued',
      attempts: 0,
      summary: customSummary ?? describeCommandAction(action),
      serverOrigin: normalizeSyncServerKey(this.cb.getServerUrl()) || undefined,
    };

    await durableStorage.upsertOutboxEntry(entry);
    this.outbox.push(entry);
    this.emitSnapshot();

    if (!this.isOfflineNow()) {
      // Fast-path: when SSE is already live OR a catch-up `syncNow()` loop is already busy
      // paginating historical events, dispatch this command immediately on its own lightweight
      // `/api/v1/sync` round-trip so user prompts never wait behind background catch-up pages
      // and never flip the status pill to `Syncing`.
      if (this.state === 'live_sse' || this.syncing) {
        void this.dispatchCommandFast(entry);
      } else {
        void this.syncNow();
      }
    } else {
      this.setState('offline');
    }
    return entry;
  }

  /**
   * Immediately flushes a single newly-enqueued command without blocking behind an ongoing
   * multi-page catch-up `syncNow()` loop or touching `this.syncing` / `this.lastSeenSeq`.
   * Server-side idempotency (`command_id`) plus `status = 'in_flight'` guarantees at-most-once
   * execution even if a reconnect or catch-up sync overlaps.
   */
  private async dispatchCommandFast(entry: OutboxEntry): Promise<boolean> {
    if (!this.started || this.isOfflineNow()) return false;
    this.alignCursorToActiveServer();
    const activeOrigin = this.activeServerKey;
    if (
      entry.status !== 'queued' ||
      isOutboxEntryStranded(entry, activeOrigin, this.cb.getManagedInfras?.())
    ) {
      return false;
    }

    const epoch = this.syncEpoch;
    const controller = new AbortController();
    this.fastDispatchAborts.add(controller);

    const commandId = entry.command.command_id;
    entry.status = 'in_flight';
    entry.attempts += 1;
    entry.lastAttemptAt = new Date().toISOString();
    try {
      await durableStorage.upsertOutboxEntry(entry).catch(() => {});
      if (this.syncEpoch !== epoch || controller.signal.aborted) return false;
      this.emitSnapshot();

      const resp: SyncResponse = await this.api.sync(
        {
          client_id: this.cb.getClientId(),
          after_seq: this.lastSeenSeq,
          limit: 1,
          commands: [entry.command],
        },
        controller.signal
      );
      if (this.syncEpoch !== epoch || controller.signal.aborted) return false;

      this.serverTime = resp.server_time;
      this.lastHttpSyncOkAt = Date.now();

      if (resp.acks.length > 0) {
        const toRemove: string[] = [];
        for (const ack of resp.acks) {
          const idx = this.outbox.findIndex((e) => e.command.command_id === ack.command_id);
          if (ack.ok) {
            toRemove.push(ack.command_id);
            if (idx >= 0) this.outbox.splice(idx, 1);
          } else if (idx >= 0) {
            this.outbox[idx].status = 'failed';
            this.outbox[idx].lastError = ack.error ?? 'Command rejected by server';
            await durableStorage.upsertOutboxEntry(this.outbox[idx]).catch(() => {});
          }
        }
        if (toRemove.length > 0) {
          await durableStorage.removeOutboxCommands(toRemove).catch(() => {});
        }
        for (const ack of resp.acks) {
          const waiters = this.ackWaiters.get(ack.command_id);
          if (waiters) {
            this.ackWaiters.delete(ack.command_id);
            for (const resolve of waiters) resolve(ack);
          }
        }
        this.recentAcks = [...[...resp.acks].reverse(), ...this.recentAcks].slice(0, 20);
        await durableStorage.saveRecentAcks(this.recentAcks).catch(() => {});
        this.cb.onAcks(resp.acks);
      }
      if (this.syncEpoch !== epoch || controller.signal.aborted) return false;

      const stillUnacked = reconcileUnacknowledgedInFlight(this.outbox, new Set([commandId]));
      if (stillUnacked.length > 0) {
        for (const item of stillUnacked) {
          await durableStorage.upsertOutboxEntry(item).catch(() => {});
        }
        if (this.syncEpoch !== epoch || controller.signal.aborted) return false;
        this.emitSnapshot();
        if (!this.syncing) {
          void this.syncNow();
        }
        return false;
      }

      this.emitSnapshot();
      return true;
    } catch (err) {
      if (this.syncEpoch !== epoch || controller.signal.aborted) {
        return false;
      }
      const isAuth = isUnauthorizedError(err);
      if (isAuth) {
        this.authExpired = true;
        this.consecutiveFailures += 1;
        this.lastError = formatUnauthorizedError(err);
      }
      const idx = this.outbox.findIndex((e) => e.command.command_id === commandId);
      if (idx >= 0 && this.outbox[idx].status === 'in_flight') {
        this.outbox[idx].status = 'ambiguous_retry';
        this.outbox[idx].lastError = isAuth
          ? formatUnauthorizedError(err)
          : err instanceof Error
            ? err.message
            : String(err);
        await durableStorage.upsertOutboxEntry(this.outbox[idx]).catch(() => {});
        if (this.syncEpoch !== epoch || controller.signal.aborted) return false;
        this.emitSnapshot();
      }
      if (isAuth) {
        this.cb.onReconnectFailed?.({
          consecutiveFailures: this.consecutiveFailures,
          isAuthError: true,
          error: this.lastError ?? 'Authentication required',
        });
      }
      if (this.syncing) {
        this.syncPendingAfterCurrent = true;
      } else if (!this.isOfflineNow()) {
        // When live SSE (or healthy HTTP poll fallback) is active and this wasn't a 401 auth error,
        // keep the retry scoped to this command bubble (`ambiguous_retry` -> verifying) without
        // flipping the global connection banner offline/verifying!
        if (!isAuth && this.state === 'live_sse' && (this.sseAbort || this.httpPollFallbackActive)) {
          if (this.fastRetryTimer) clearTimeout(this.fastRetryTimer);
          this.fastRetryTimer = setTimeout(() => {
            this.fastRetryTimer = null;
            if (this.started && !this.isOfflineNow() && !this.syncing) {
              void this.syncNow();
            }
          }, 1_000);
        } else {
          this.scheduleReconnect(true);
        }
      }
      return false;
    } finally {
      this.fastDispatchAborts.delete(controller);
    }
  }

  /**
   * The server's answer for one command, or `null` if it does not arrive in time.
   *
   * `null` means *unknown*, never "failed" — the command is still in the durable outbox and will
   * be replayed. Callers must keep whatever local copy they are showing.
   */
  async waitForAck(commandId: string, timeoutMs = 12_000): Promise<CommandAck | null> {
    // It may already have landed: a fast daemon can ack before the caller gets here.
    const existing = this.recentAcks.find((a) => a.command_id === commandId);
    if (existing) return existing;

    return await new Promise<CommandAck | null>((resolve) => {
      let settled = false;
      const finish = (ack: CommandAck | null) => {
        if (settled) return;
        settled = true;
        const waiters = this.ackWaiters.get(commandId);
        if (waiters) {
          const next = waiters.filter((w) => w !== onAck);
          if (next.length > 0) this.ackWaiters.set(commandId, next);
          else this.ackWaiters.delete(commandId);
        }
        resolve(ack);
      };
      const onAck = (ack: CommandAck) => finish(ack);

      const waiters = this.ackWaiters.get(commandId) ?? [];
      waiters.push(onAck);
      this.ackWaiters.set(commandId, waiters);

      setTimeout(() => finish(null), Math.max(0, timeoutMs));
    });
  }

  async cancelQueuedCommand(commandId: string): Promise<boolean> {
    const entry = this.outbox.find((e) => e.command.command_id === commandId);
    if (!entry || entry.status !== 'queued') {
      return false;
    }
    await durableStorage.removeOutboxCommands([commandId]);
    this.outbox = this.outbox.filter((e) => e.command.command_id !== commandId);
    this.emitSnapshot();
    return true;
  }

  /**
   * Explicitly removes an outbox entry of ANY status (`queued`, `ambiguous_retry`,
   * `in_flight`, or `failed`) — e.g. when the user discards a stranded entry recorded
   * against a different server origin or clears an unverified `ambiguous_retry` entry.
   */
  async discardOutboxCommand(commandId: string): Promise<boolean> {
    const exists = this.outbox.some((e) => e.command.command_id === commandId);
    if (!exists) {
      return false;
    }
    await durableStorage.removeOutboxCommands([commandId]);
    this.outbox = this.outbox.filter((e) => e.command.command_id !== commandId);
    if (this.state === 'ambiguous_retry' && !this.hasAmbiguousOutbox()) {
      if (this.sseAbort) {
        this.setState('live_sse');
      } else if (this.isOfflineNow()) {
        this.setState('offline');
      } else {
        this.setState('reconnecting');
      }
    }
    this.emitSnapshot();
    return true;
  }

  async dismissFailedCommand(commandId: string): Promise<void> {
    await durableStorage.removeOutboxCommands([commandId]);
    this.outbox = this.outbox.filter((e) => e.command.command_id !== commandId);
    this.emitSnapshot();
  }

  async retryFailedWithNewId(commandId: string): Promise<void> {
    const entry = this.outbox.find((e) => e.command.command_id === commandId);
    if (!entry) return;
    await this.dismissFailedCommand(commandId);
    await this.enqueueCommand(entry.command.action, entry.summary);
  }

  async syncNow(): Promise<boolean> {
    if (this.syncing) {
      this.syncPendingAfterCurrent = true;
      return false;
    }
    if (this.isOfflineNow()) {
      this.stopSse();
      this.setState('offline');
      return false;
    }

    this.syncing = true;
    this.syncStartedAt = Date.now();
    const myEpoch = this.syncEpoch;
    const myRunId = ++this.syncRunId;
    const syncController = new AbortController();
    this.syncAbort = syncController;
    this.syncPendingAfterCurrent = false;
    this.clearTimers();
    // Avoid jarring banner flicker when doing background HTTP fallback polls while already live
    if (this.state !== 'live_sse') {
      this.setState('syncing');
    }

    // Ensure cursor matches the currently selected daemon before choosing deliverable commands
    this.alignCursorToActiveServer();
    durableStorage.setActiveServerKey(this.cb.getServerUrl());
    const activeOrigin = this.activeServerKey;

    const deliverable = filterDeliverableOutboxEntries(
      this.outbox,
      activeOrigin,
      this.cb.getManagedInfras?.()
    );
    const sentCommandIds = new Set(deliverable.map((d) => d.command.command_id));

    const nowIso = new Date().toISOString();
    const collectedEvents: ServerEvent[] = [];
    const collectedAcks: CommandAck[] = [];
    try {
      for (const item of deliverable) {
        item.status = 'in_flight';
        item.attempts += 1;
        item.lastAttemptAt = nowIso;
        await durableStorage.upsertOutboxEntry(item).catch(() => {});
      }
      this.emitSnapshot();

      // Ensure cursor matches the currently selected daemon before sending after_seq
      this.alignCursorToActiveServer();

      let hasMore = true;
      let batchCommands = deliverable.map((d) => d.command);
      let safetyLoops = 0;
      let didResetCursor = false;

      while (hasMore && safetyLoops < 10) {
        safetyLoops += 1;
        const resp: SyncResponse = await this.api.sync(
          {
            client_id: this.cb.getClientId(),
            after_seq: this.lastSeenSeq,
            limit: 500,
            commands: batchCommands,
          },
          syncController.signal
        );
        if (myEpoch !== this.syncEpoch || myRunId !== this.syncRunId) return false;
        batchCommands = [];

        this.serverTime = resp.server_time;
        this.lastSyncedAt = new Date().toISOString();

        if (resp.acks.length > 0) {
          const toRemove: string[] = [];
          for (const ack of resp.acks) {
            const idx = this.outbox.findIndex((e) => e.command.command_id === ack.command_id);
            if (ack.ok) {
              toRemove.push(ack.command_id);
              if (idx >= 0) this.outbox.splice(idx, 1);
            } else if (idx >= 0) {
              this.outbox[idx].status = 'failed';
              this.outbox[idx].lastError = ack.error ?? 'Command rejected by server';
              await durableStorage.upsertOutboxEntry(this.outbox[idx]).catch(() => {});
            }
          }
          if (toRemove.length > 0) {
            await durableStorage.removeOutboxCommands(toRemove).catch(() => {});
          }

          for (const ack of resp.acks) {
            const waiters = this.ackWaiters.get(ack.command_id);
            if (waiters) {
              this.ackWaiters.delete(ack.command_id);
              for (const resolve of waiters) resolve(ack);
            }
          }

          this.recentAcks = [...[...resp.acks].reverse(), ...this.recentAcks].slice(0, 20);
          await durableStorage.saveRecentAcks(this.recentAcks).catch(() => {});
          collectedAcks.push(...resp.acks);
        }

        if (sentCommandIds.size > 0) {
          const unacked = reconcileUnacknowledgedInFlight(this.outbox, sentCommandIds);
          sentCommandIds.clear();
          for (const item of unacked) {
            await durableStorage.upsertOutboxEntry(item).catch(() => {});
          }
        }

        const maxEvSeq =
          resp.events.length > 0 ? resp.events[resp.events.length - 1].seq : null;
        // Drop events that live SSE already delivered while `/api/v1/sync` was in flight
        // so stale `agent.queue_updated` replays can never resurrect an already-sent prompt.
        const freshEvents = filterFreshSyncEvents(resp.events, this.lastSeenSeq, didResetCursor);
        if (freshEvents.length > 0) {
          await durableStorage.appendCachedEvents(freshEvents, this.activeServerKey).catch(() => {});
          collectedEvents.push(...freshEvents);
        }

        const reconciled = reconcileCursorWithServerLatest(
          this.lastSeenSeq,
          resp.latest_seq,
          maxEvSeq,
          resp.has_more,
          didResetCursor
        );
        this.lastSeenSeq = reconciled.nextSeq;
        if (this.activeServerKey) {
          this.seqByServer[this.activeServerKey] = this.lastSeenSeq;
        }

        await durableStorage
          .setSyncMeta({
            lastSeenSeq: this.lastSeenSeq,
            lastSyncedAt: this.lastSyncedAt,
            seqByServer: { ...this.seqByServer },
          })
          .catch(() => {});

        if (reconciled.resetDetected) {
          didResetCursor = true;
          collectedEvents.length = 0;
          this.cb.onCursorReset?.();
          // Immediately replay from seq 0 on the same sync pass so we catch up to the
          // daemon's real latest_seq and open SSE from the exact right cursor.
          hasMore = true;
          continue;
        }

        hasMore = resp.has_more && this.lastSeenSeq < resp.latest_seq;
      }

      if (myEpoch !== this.syncEpoch || myRunId !== this.syncRunId) return false;

      // Deliver full catch-up event batch BEFORE acks in one synchronous tick so Vue never
      // paints an intermediate historical queued prompt from an earlier catch-up page or
      // lets an older ack overwrite a newer `agent.queue_updated` event from the same sync.
      if (collectedEvents.length > 0) {
        this.cb.onEvents(collectedEvents, false);
      }
      if (collectedAcks.length > 0) {
        this.cb.onAcks(collectedAcks);
      }

      this.backoffIndex = 0;
      this.consecutiveFailures = 0;
      this.authExpired = false;
      this.lastHttpSyncOkAt = Date.now();
      this.needsReconnectOnVisible = false;
      this.lastError = null;
      this.emitSnapshot();
      this.syncing = false;
      this.syncStartedAt = 0;
      this.syncAbort = null;

      if (this.syncPendingAfterCurrent) {
        this.syncPendingAfterCurrent = false;
        void this.syncNow();
        return true;
      }

      // Open or maintain resumable SSE stream, or stay cleanly in 8s HTTP poll fallback
      // when SSE previously failed twice (gently retrying SSE every 60s instead of looping 25s hangs).
      if (
        !this.authExpired &&
        this.sseConsecutiveFailures >= 2 &&
        Date.now() < this.sseRetryAfterMs
      ) {
        this.scheduleHttpPollFallback();
      } else {
        this.ensureSseStream();
      }
      return true;
    } catch (err) {
      if (myEpoch !== this.syncEpoch || myRunId !== this.syncRunId) {
        return false;
      }
      if (collectedEvents.length > 0) {
        this.cb.onEvents(collectedEvents, false);
      }
      if (collectedAcks.length > 0) {
        this.cb.onAcks(collectedAcks);
      }
      const isAuth = isUnauthorizedError(err);
      this.authExpired = isAuth;
      this.consecutiveFailures += 1;
      this.lastError = isAuth
        ? formatUnauthorizedError(err)
        : err instanceof Error
          ? err.message
          : String(err);
      // Mid-flight failure: mark in_flight entries as ambiguous_retry (NEVER discard!)
      const demoted = demoteInFlightToAmbiguous(this.outbox);
      const hasAmbiguous = demoted.length > 0;
      for (const item of demoted) {
        await durableStorage.upsertOutboxEntry(item).catch(() => {});
      }
      const sseRecentlyAlive =
        !isAuth &&
        Boolean(this.sseAbort) &&
        Date.now() - this.lastSseActivityAt < 25_000;
      if (sseRecentlyAlive) {
        // Live SSE is still flowing (likely a brief remote disk/SQLite stall on `/api/v1/sync`):
        // keep SSE alive instead of tearing it down and flashing the global disconnect banner,
        // and quietly retry syncing any pending outbox commands in 3s.
        this.emitSnapshot();
        this.syncing = false;
        this.syncStartedAt = 0;
        this.syncAbort = null;
        if (this.started && !this.isOfflineNow()) {
          if (this.fastRetryTimer) clearTimeout(this.fastRetryTimer);
          this.fastRetryTimer = setTimeout(() => {
            this.fastRetryTimer = null;
            if (
              this.started &&
              !this.isOfflineNow() &&
              filterDeliverableOutboxEntries(
                this.outbox,
                this.activeServerKey,
                this.cb.getManagedInfras?.()
              ).length > 0
            ) {
              void this.syncNow();
            }
          }, 3_000);
        }
        return false;
      }

      this.stopSse();
      this.emitSnapshot();
      this.syncing = false;
      this.syncStartedAt = 0;
      this.syncAbort = null;

      if (this.isOfflineNow()) {
        this.setState('offline');
      } else {
        this.cb.onReconnectFailed?.({
          consecutiveFailures: this.consecutiveFailures,
          isAuthError: isAuth,
          error: this.lastError,
        });
        this.scheduleReconnect(hasAmbiguous || this.hasAmbiguousOutbox());
      }
      return false;
    } finally {
      if (myEpoch === this.syncEpoch && myRunId === this.syncRunId) {
        this.syncing = false;
        this.syncStartedAt = 0;
        this.syncAbort = null;
      }
    }
  }

  private clearTimers() {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.countdownTimer) {
      clearInterval(this.countdownTimer);
      this.countdownTimer = null;
    }
    if (this.httpPollTimer) {
      clearTimeout(this.httpPollTimer);
      this.httpPollTimer = null;
    }
    if (this.fastRetryTimer) {
      clearTimeout(this.fastRetryTimer);
      this.fastRetryTimer = null;
    }
  }

  private scheduleHttpPollFallback() {
    if (!this.started || this.isOfflineNow() || this.isDocumentHidden()) return;
    this.clearTimers();
    this.httpPollFallbackActive = true;
    if (this.sseRetryAfterMs <= Date.now()) {
      const retryDelayMs = this.sseConsecutiveFailures <= 2 ? 7_500 : 60_000;
      this.sseRetryAfterMs = Date.now() + retryDelayMs;
    }
    this.setState('live_sse');
    this.httpPollTimer = setTimeout(() => {
      this.httpPollTimer = null;
      if (this.started && !this.isOfflineNow() && !this.isDocumentHidden()) {
        void this.syncNow();
      }
    }, 8_000);
  }

  private scheduleReconnect(ambiguous = false) {
    if (!this.started || this.isOfflineNow()) {
      this.setState('offline');
      return;
    }
    this.clearTimers();
    const isAmbiguous = ambiguous || this.hasAmbiguousOutbox();
    if (this.isDocumentHidden()) {
      // Mark for instant reconnect on visibility/focus/interaction AND keep a 15s check timer
      // so desktop WebView2 windows never stay stranded if visibilitychange misses.
      this.needsReconnectOnVisible = true;
      this.setState(isAmbiguous ? 'ambiguous_retry' : 'reconnecting', 15);
      this.reconnectTimer = setTimeout(() => {
        this.clearTimers();
        if (!this.isDocumentHidden() && this.started) {
          void this.syncNow();
        }
      }, 15_000);
      return;
    }
    const schedule = this.authExpired ? AUTH_BACKOFF_SCHEDULE_SEC : BACKOFF_SCHEDULE_SEC;
    const delaySec = schedule[Math.min(this.backoffIndex, schedule.length - 1)];
    this.backoffIndex = Math.min(this.backoffIndex + 1, schedule.length - 1);

    let remaining = delaySec;
    this.setState(isAmbiguous ? 'ambiguous_retry' : 'reconnecting', remaining);

    this.countdownTimer = setInterval(() => {
      remaining = Math.max(0, remaining - 1);
      if (this.state === 'reconnecting' || this.state === 'ambiguous_retry') {
        this.setState(isAmbiguous ? 'ambiguous_retry' : 'reconnecting', remaining);
      }
    }, 1000);

    this.reconnectTimer = setTimeout(() => {
      this.clearTimers();
      void this.syncNow();
    }, delaySec * 1000);
  }

  private flushSsePersistenceNow() {
    if (this.ssePersistTimer) {
      clearTimeout(this.ssePersistTimer);
      this.ssePersistTimer = null;
    }
    if (this.sseMetaDirty) {
      this.sseMetaDirty = false;
      void durableStorage
        .setSyncMeta({
          lastSeenSeq: this.lastSeenSeq,
          lastSyncedAt: this.lastSyncedAt,
          seqByServer: { ...this.seqByServer },
        })
        .catch(() => {});
    }
    if (this.pendingSseEventsToPersist.length > 0) {
      const batch = this.pendingSseEventsToPersist.splice(0, this.pendingSseEventsToPersist.length);
      void durableStorage.appendCachedEvents(batch, this.activeServerKey).catch(() => {});
    }
  }

  private scheduleSsePersistence(ev: ServerEvent, metaUpdated: boolean) {
    if (metaUpdated) this.sseMetaDirty = true;
    this.pendingSseEventsToPersist.push(ev);
    if (this.pendingSseEventsToPersist.length >= 25) {
      this.flushSsePersistenceNow();
      return;
    }
    if (this.ssePersistTimer === null) {
      this.ssePersistTimer = setTimeout(() => {
        this.flushSsePersistenceNow();
      }, 350);
    }
  }

  private stopSse() {
    if (this.sseConnectTimer) {
      clearTimeout(this.sseConnectTimer);
      this.sseConnectTimer = null;
    }
    if (this.sseIdleTimer) {
      clearInterval(this.sseIdleTimer);
      this.sseIdleTimer = null;
    }
    if (this.sseAbort) {
      this.sseAbort.abort();
      this.sseAbort = null;
    }
    this.sseUrl = null;
    this.sseToken = null;
    this.sseLoopbackToken = null;
  }

  private ensureSseStream(retried401 = false) {
    if (!this.started) return;
    if (this.isDocumentHidden()) {
      this.needsReconnectOnVisible = true;
      return;
    }
    if (this.isOfflineNow()) {
      this.stopSse();
      this.setState('offline');
      return;
    }
    const baseUrl = this.cb.getServerUrl().replace(/\/+$/, '');
    const token = this.cb.getAuthToken().trim();
    const loopbackToken = (this.cb.getLoopbackToken?.() ?? '').trim();

    // If endpoint, auth token, or loopback token changed (e.g., LAN -> Tailscale failover or JWT refresh),
    // tear down the old SSE socket so we never stay pinned to a stale endpoint.
    if (this.sseAbort) {
      if (
        this.sseUrl === baseUrl &&
        this.sseToken === token &&
        this.sseLoopbackToken === loopbackToken
      ) {
        this.setState('live_sse');
        return;
      }
      this.stopSse();
    }

    const controller = new AbortController();
    this.sseAbort = controller;
    this.sseUrl = baseUrl;
    this.sseToken = token;
    this.sseLoopbackToken = loopbackToken;
    this.lastSseActivityAt = Date.now();
    const url = `${baseUrl}/api/v1/events/stream?after_seq=${this.lastSeenSeq}`;
    const headers: Record<string, string> = {
      Accept: 'text/event-stream',
      'Last-Event-ID': String(this.lastSeenSeq),
    };
    if (token && isSafeBearerEndpoint(baseUrl)) headers.Authorization = `Bearer ${token}`;
    if (loopbackToken && isLocalhostUrl(baseUrl)) {
      headers['X-MetroDeck-Loopback-Token'] = loopbackToken;
    }

    // Handshake guard: 12s on loopback (survives brief SQLite/SSD contention) vs 25s on remote/WAN
    const handshakeTimeoutMs = isLocalhostUrl(baseUrl) ? 12_000 : 25_000;
    this.sseConnectTimer = setTimeout(() => {
      this.sseConnectTimer = null;
      if (this.sseAbort === controller) {
        this.lastError = 'SSE stream handshake timed out';
        this.sseConsecutiveFailures += 1;
        this.stopSse();
        if (this.started) {
          if (
            !this.authExpired &&
            this.sseConsecutiveFailures >= 2 &&
            Date.now() - this.lastHttpSyncOkAt < 30_000
          ) {
            const retryDelayMs = this.sseConsecutiveFailures <= 2 ? 7_500 : 60_000;
            this.sseRetryAfterMs = Date.now() + retryDelayMs;
            this.scheduleHttpPollFallback();
          } else {
            this.scheduleReconnect(this.hasAmbiguousOutbox());
          }
        }
      }
    }, handshakeTimeoutMs);

    // Watchdog: abort half-open zombie sockets after 40s of silence (>3x 12s server keepalive)
    this.sseIdleTimer = setInterval(() => {
      if (this.sseAbort !== controller || this.isDocumentHidden()) return;
      if (Date.now() - this.lastSseActivityAt > 40_000) {
        this.stopSse();
        if (this.started && !this.isOfflineNow()) {
          void this.syncNow();
        } else if (this.isOfflineNow()) {
          this.setState('offline');
        }
      }
    }, 10_000);

    void (async () => {
      try {
        const resp = await fetch(url, {
          method: 'GET',
          headers,
          signal: controller.signal,
        });
        if (this.sseConnectTimer && this.sseAbort === controller) {
          clearTimeout(this.sseConnectTimer);
          this.sseConnectTimer = null;
        }
        if (resp.status === 401) {
          if (!retried401) {
            const fresh = this.cb.onRefreshAuthToken
              ? await this.cb.onRefreshAuthToken().catch(() => null)
              : null;
            if (fresh && fresh.trim() && this.sseAbort === controller) {
              this.stopSse();
              this.ensureSseStream(true);
              return;
            }
          }
          if (this.sseAbort === controller) {
            this.authExpired = true;
            this.consecutiveFailures += 1;
            this.lastError = 'Authentication required (HTTP 401)';
            this.cb.onReconnectFailed?.({
              consecutiveFailures: this.consecutiveFailures,
              isAuthError: true,
              error: this.lastError,
            });
          }
        }
        if (!resp.ok || !resp.body) {
          throw new ApiHttpError(resp.status, `SSE HTTP ${resp.status}`);
        }
        this.sseConsecutiveFailures = 0;
        this.sseRetryAfterMs = 0;
        this.httpPollFallbackActive = false;
        this.setState('live_sse');
        this.backoffIndex = 0;
        this.lastSseActivityAt = Date.now();

        const reader = resp.body.getReader();
        const decoder = new TextDecoder('utf-8');
        let buffer = '';

        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          this.lastSseActivityAt = Date.now();
          buffer += decoder.decode(value, { stream: true });

          const frames = buffer.split(/\r?\n\r?\n/);
          buffer = frames.pop() ?? '';

          const parsedBatch: ServerEvent[] = [];
          let batchSnapshotDirty = false;
          for (const frame of frames) {
            const lines = frame.split(/\r?\n/);
            const dataLines: string[] = [];
            for (const line of lines) {
              if (line.startsWith('data:')) {
                dataLines.push(line.slice(5).trimStart());
              }
            }
            if (dataLines.length === 0) continue;
            const raw = dataLines.join('\n');
            try {
              const ev = JSON.parse(raw) as ServerEvent;
              if (typeof ev.seq === 'number') {
                let metaUpdated = false;
                if (ev.seq > this.lastSeenSeq) {
                  this.lastSeenSeq = ev.seq;
                  if (this.activeServerKey) {
                    this.seqByServer[this.activeServerKey] = this.lastSeenSeq;
                  }
                  this.lastSyncedAt = new Date().toISOString();
                  metaUpdated = true;
                  batchSnapshotDirty = true;
                }
                // Skip IndexedDB persistence for ephemeral live push pings (`seq === 0` or
                // `agent.transcript_updated`) so high-frequency streaming never thrashes storage.
                const isEphemeralPing =
                  ev.seq <= 0 || ev.event_type === 'agent.transcript_updated';
                if (!isEphemeralPing || metaUpdated) {
                  this.scheduleSsePersistence(ev, metaUpdated);
                }
                parsedBatch.push(ev);
              }
            } catch {
              // Keepalive or non-JSON comment
            }
          }
          if (parsedBatch.length > 0) {
            if (batchSnapshotDirty) {
              this.emitSnapshot();
            }
            this.cb.onEvents(parsedBatch, true);
          }
        }

        if (this.sseAbort === controller) {
          // Capture abort state BEFORE stopSse(), because stopSse() calls controller.abort()!
          const wasAborted = controller.signal.aborted;
          this.stopSse();
          if (!wasAborted && this.started) {
            if (this.isOfflineNow()) {
              this.setState('offline');
            } else {
              this.scheduleReconnect(this.hasAmbiguousOutbox());
            }
          }
        }
      } catch (err) {
        if (this.sseAbort === controller) {
          // Capture abort state BEFORE stopSse(), because stopSse() calls controller.abort()!
          const wasAborted = controller.signal.aborted;
          const isAuth = isUnauthorizedError(err);
          if (!wasAborted) {
            this.authExpired = isAuth;
            this.lastError = isAuth
              ? formatUnauthorizedError(err)
              : err instanceof Error
                ? err.message
                : String(err);
            if (!isAuth) {
              this.sseConsecutiveFailures += 1;
            }
          }
          this.stopSse();
          if (!wasAborted && this.started) {
            if (this.isOfflineNow()) {
              this.setState('offline');
            } else if (
              !isAuth &&
              this.sseConsecutiveFailures >= 2 &&
              Date.now() - this.lastHttpSyncOkAt < 30_000
            ) {
              // HTTP `/api/v1/sync` just succeeded — stay usable via 8s HTTP sync poll.
              // Retry SSE on the next 8s tick after 2 brief drops so choppy links recover fast,
              // then back off to 60s once 3+ consecutive SSE attempts fail (e.g. SSE-blocking proxy).
              const retryDelayMs = this.sseConsecutiveFailures <= 2 ? 7_500 : 60_000;
              this.sseRetryAfterMs = Date.now() + retryDelayMs;
              this.scheduleHttpPollFallback();
            } else {
              this.scheduleReconnect(this.hasAmbiguousOutbox());
            }
          }
        }
      }
    })();
  }
}

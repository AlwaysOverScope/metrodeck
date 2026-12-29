/**
 * Optional WebSocket Realtime Collaboration Client (`/api/v1/collab/ws`).
 *
 * Designed as a clean, non-blocking overlay on top of MetroDeck's durable sync:
 * - Zero overhead when disabled or offline.
 * - Gracefully pauses if connected to an older daemon without `/api/v1/collab/ws` or when
 *   disabled daemon-side.
 * - Automatically rejoins active rooms across reconnects.
 */

import type {
  CollabActor,
  CollabConfig,
  CollabDraftAck,
  CollabDraftState,
  CollabNoteLiveState,
  CollabPresenceEntry,
  CollabScope,
  CollabTextOp,
} from '@/types/protocol';
import {
  buildCollabWsUrl,
  type CollabEndpointMode,
} from '@/utils/collabReconcile';
import { isSafeBearerEndpoint } from './endpointRace';

export type CollabConnectionState = 'disabled' | 'offline' | 'connecting' | 'connected' | 'unavailable';

export type CollabWsTicketResult =
  | { status: 'ok'; ticket: string; hubUrl?: string }
  | { status: 'unsupported' }
  | { status: 'unauthorized'; error?: string }
  | { status: 'error'; error?: string };

export interface CollabClientOptions {
  isEnabled: () => boolean;
  isOffline: () => boolean;
  getMode: () => CollabEndpointMode;
  getServerUrl: () => string;
  getCustomRelayUrl: () => string;
  getResolvedAutoUrl?: () => string | null;
  /** Returns `true` when `auto` mode elected a `daemon_relay` so all relay security guards apply. */
  isResolvedAutoRelay?: () => boolean;
  getAuthToken: () => string;
  mintWsTicket?: (targetBaseUrl?: string, bearerToken?: string) => Promise<CollabWsTicketResult>;
  onAuthError?: (reason: string) => void;
  getResolvedAutoAuthToken?: () => string;
  onUnexpectedDisconnect?: () => void;
  getIdentity: () => {
    clientId: string;
    displayName: string;
    deviceName: string;
    platform: 'desktop' | 'web' | 'android';
    orgId?: string | null;
    workspaceId?: string | null;
  };
  onStateChange: (state: CollabConnectionState, info?: {
    scope?: CollabScope | null;
    actor?: CollabActor | null;
    config?: CollabConfig | null;
    connectedPeers?: number;
    scopePeers?: CollabActor[];
    activeTargetUrl?: string | null;
    error?: string | null;
  }) => void;
  onScopePeers?: (payload: {
    connectedPeers: number;
    peers: CollabActor[];
  }) => void;
  onRoomSnapshot: (payload: {
    roomId: string;
    peers: CollabPresenceEntry[];
    drafts: CollabDraftState[];
    note: CollabNoteLiveState | null;
  }) => void;
  onPresenceUpdate: (roomId: string, peer: CollabPresenceEntry) => void;
  onPeerLeft: (roomId: string, clientId: string, userId: string) => void;
  onDraftBroadcast: (draft: CollabDraftState) => void;
  onDraftAck?: (ack: CollabDraftAck) => void;
  onDraftCleared: (payload: {
    roomId: string;
    projectId: string;
    sessionKey: string;
    version: number;
    clearedBy: CollabActor;
  }) => void;
  onNoteLiveBroadcast: (note: CollabNoteLiveState) => void;
  onNotePersistedBroadcast: (payload: {
    roomId: string;
    projectId: string;
    relPath: string;
    persistedVersion: number;
    contentHash?: string | null;
    savedBy: CollabActor;
  }) => void;
}

const BACKOFF_MS = [1000, 2000, 5000, 10_000, 30_000];
const HEARTBEAT_MS = 25_000;
const MAX_CONSECUTIVE_POST_OPEN_QUICK_FAILS = 3;
const MAX_CONSECUTIVE_AUTH_FAILS = 2;

function isPlainRecord(val: unknown): val is Record<string, unknown> {
  return Boolean(val) && typeof val === 'object' && !Array.isArray(val);
}

function isSafeKey(val: unknown): val is string {
  return (
    typeof val === 'string' &&
    val.length > 0 &&
    val !== '__proto__' &&
    val !== 'constructor' &&
    val !== 'prototype'
  );
}

function isValidActor(val: unknown): val is CollabActor {
  if (!isPlainRecord(val)) return false;
  return (
    isSafeKey(val.user_id) &&
    isSafeKey(val.client_id) &&
    typeof val.display_name === 'string' &&
    typeof val.device_name === 'string' &&
    typeof val.platform === 'string'
  );
}

const MAX_COLLAB_TEXT_OP_INSERT_LEN = 65_536;
const MAX_COLLAB_OPS_PER_FRAME = 256;

export function isValidTextOp(val: unknown): val is CollabTextOp {
  if (!isPlainRecord(val)) return false;
  return (
    typeof val.base_version === 'number' &&
    Number.isInteger(val.base_version) &&
    val.base_version >= 0 &&
    typeof val.index === 'number' &&
    Number.isInteger(val.index) &&
    val.index >= 0 &&
    typeof val.delete_count === 'number' &&
    Number.isInteger(val.delete_count) &&
    val.delete_count >= 0 &&
    typeof val.insert === 'string' &&
    val.insert.length <= MAX_COLLAB_TEXT_OP_INSERT_LEN
  );
}

export function isValidPresenceEntry(val: unknown): val is CollabPresenceEntry {
  if (!isPlainRecord(val)) return false;
  const roomIdOk = val.room_id === undefined || isSafeKey(val.room_id);
  const csOk =
    val.cursor_start === undefined ||
    val.cursor_start === null ||
    (typeof val.cursor_start === 'number' && Number.isFinite(val.cursor_start));
  const ceOk =
    val.cursor_end === undefined ||
    val.cursor_end === null ||
    (typeof val.cursor_end === 'number' && Number.isFinite(val.cursor_end));
  const cxOk =
    val.cursor_x === undefined ||
    val.cursor_x === null ||
    (typeof val.cursor_x === 'number' && Number.isFinite(val.cursor_x));
  const cyOk =
    val.cursor_y === undefined ||
    val.cursor_y === null ||
    (typeof val.cursor_y === 'number' && Number.isFinite(val.cursor_y));
  const selOk =
    val.selected_ids === undefined ||
    val.selected_ids === null ||
    (Array.isArray(val.selected_ids) &&
      val.selected_ids.every((s) => typeof s === 'string'));
  const toolOk =
    val.active_tool === undefined ||
    val.active_tool === null ||
    typeof val.active_tool === 'string';
  return (
    roomIdOk &&
    isValidActor(val.actor) &&
    typeof val.activity === 'string' &&
    csOk &&
    ceOk &&
    cxOk &&
    cyOk &&
    selOk &&
    toolOk
  );
}

export function isValidDraftState(val: unknown): val is CollabDraftState {
  if (!isPlainRecord(val)) return false;
  const opsOk =
    val.ops === undefined ||
    (Array.isArray(val.ops) &&
      val.ops.length <= MAX_COLLAB_OPS_PER_FRAME &&
      val.ops.every(isValidTextOp));
  return (
    isSafeKey(val.room_id) &&
    typeof val.project_id === 'string' &&
    isSafeKey(val.session_key) &&
    typeof val.text === 'string' &&
    typeof val.version === 'number' &&
    Number.isFinite(val.version) &&
    opsOk &&
    isValidActor(val.updated_by) &&
    typeof val.updated_at === 'string'
  );
}

export function isValidDraftAck(val: unknown): val is CollabDraftAck {
  if (!isPlainRecord(val)) return false;
  const opsOk =
    val.ops === undefined ||
    (Array.isArray(val.ops) &&
      val.ops.length <= MAX_COLLAB_OPS_PER_FRAME &&
      val.ops.every(isValidTextOp));
  return (
    isSafeKey(val.room_id) &&
    typeof val.project_id === 'string' &&
    isSafeKey(val.session_key) &&
    typeof val.version === 'number' &&
    Number.isFinite(val.version) &&
    typeof val.text === 'string' &&
    opsOk
  );
}

function isValidNoteLiveState(val: unknown): val is CollabNoteLiveState {
  if (!isPlainRecord(val)) return false;
  const contentOk =
    val.content === undefined || val.content === null || typeof val.content === 'string';
  return (
    isSafeKey(val.room_id) &&
    typeof val.project_id === 'string' &&
    typeof val.rel_path === 'string' &&
    typeof val.revision === 'number' &&
    Number.isFinite(val.revision) &&
    typeof val.dirty === 'boolean' &&
    contentOk &&
    isValidActor(val.updated_by) &&
    typeof val.updated_at === 'string'
  );
}

function isValidScope(val: unknown): val is CollabScope {
  if (!isPlainRecord(val)) return false;
  return val.kind === 'personal' || val.kind === 'org';
}

export class RealtimeCollabClient {
  private ws: WebSocket | null = null;
  private state: CollabConnectionState = 'disabled';
  private started = false;
  private activeTargetKey: string | null = null;
  private connectSeq = 0;
  private backoffIdx = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private roomRefCounts = new Map<string, number>();
  private confirmedRooms = new Set<string>();
  private openedOnce = false;
  private consecutiveQuickFails = 0;
  private consecutiveAuthFails = 0;
  private lastScope: CollabScope | null = null;
  private lastActor: CollabActor | null = null;
  private lastConfig: CollabConfig | null = null;
  private connectedPeers = 0;
  private scopePeers: CollabActor[] = [];
  private activeTargetUrl: string | null = null;
  private rejoinAttemptsThisSocket = 0;

  constructor(private opts: CollabClientOptions) {}

  getState(): CollabConnectionState {
    return this.state;
  }

  getSelfActor(): CollabActor | null {
    return this.lastActor;
  }

  private setState(next: CollabConnectionState, error?: string | null) {
    this.state = next;
    this.opts.onStateChange(next, {
      scope: this.lastScope,
      actor: this.lastActor,
      config: this.lastConfig,
      connectedPeers: this.connectedPeers,
      scopePeers: this.scopePeers,
      activeTargetUrl: this.activeTargetUrl,
      error: error ?? null,
    });
  }

  start(): void {
    this.started = true;
    this.reconcileConnection(true);
  }

  stop(): void {
    this.started = false;
    this.connectSeq += 1;
    this.clearTimers();
    this.closeSocket();
    this.lastScope = null;
    this.lastActor = null;
    this.lastConfig = null;
    this.connectedPeers = 0;
    this.scopePeers = [];
    this.activeTargetUrl = null;
    this.setState(this.opts.isEnabled() ? 'offline' : 'disabled');
  }

  reconcileConnection(resetBackoff = false): void {
    if (!this.started) return;
    if (!this.opts.isEnabled()) {
      this.connectSeq += 1;
      this.clearTimers();
      this.closeSocket();
      this.connectedPeers = 0;
      this.scopePeers = [];
      this.activeTargetUrl = null;
      this.setState('disabled');
      return;
    }
    if (this.opts.isOffline()) {
      this.connectSeq += 1;
      this.clearTimers();
      this.closeSocket();
      this.connectedPeers = 0;
      this.scopePeers = [];
      this.activeTargetUrl = null;
      this.setState('offline');
      return;
    }

    const mode = this.opts.getMode();
    const serverUrl = this.opts.getServerUrl();
    const customRelayUrl = this.opts.getCustomRelayUrl();
    const resolvedAutoUrl = this.opts.getResolvedAutoUrl?.() ?? null;
    const isRelayTarget =
      mode === 'relay' || (mode === 'auto' && Boolean(this.opts.isResolvedAutoRelay?.()));
    const effectiveBase =
      mode === 'relay'
        ? customRelayUrl
        : mode === 'auto' && resolvedAutoUrl?.trim()
          ? resolvedAutoUrl.trim()
          : serverUrl;
    const authToken = isRelayTarget
      ? ''
      : mode === 'auto' && this.opts.getResolvedAutoAuthToken
        ? this.opts.getResolvedAutoAuthToken()
        : this.opts.getAuthToken();
    const isTargetingLocalServer =
      !isRelayTarget &&
      (mode === 'daemon' ||
        (mode === 'auto' &&
          (!resolvedAutoUrl?.trim() ||
            resolvedAutoUrl.trim().replace(/\/+$/, '').toLowerCase() ===
              serverUrl.trim().replace(/\/+$/, '').toLowerCase())));
    // Validate base endpoint without credentials first to obtain a stable target identity
    const canonicalBaseUrl = buildCollabWsUrl({
      mode,
      serverUrl,
      customRelayUrl,
      resolvedAutoUrl,
      attachToken: false,
      isRelayTarget,
    });

    if (!canonicalBaseUrl) {
      this.connectSeq += 1;
      this.clearTimers();
      this.closeSocket();
      this.connectedPeers = 0;
      this.scopePeers = [];
      this.activeTargetUrl = null;
      this.setState('offline');
      return;
    }

    const targetKey = `${mode}|${isRelayTarget ? 'relay' : 'direct'}|${canonicalBaseUrl}`;
    this.activeTargetUrl = canonicalBaseUrl;

    if (resetBackoff) {
      this.backoffIdx = 0;
      this.consecutiveQuickFails = 0;
      this.consecutiveAuthFails = 0;
      this.rejoinAttemptsThisSocket = 0;
      this.confirmedRooms.clear();
    }

    if (
      this.ws &&
      this.activeTargetKey === targetKey &&
      (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)
    ) {
      return;
    }

    const seq = ++this.connectSeq;
    this.clearTimers();
    this.closeSocket();
    this.activeTargetKey = targetKey;
    this.setState('connecting');

    if (
      !isRelayTarget &&
      (authToken.trim() || !isTargetingLocalServer) &&
      isSafeBearerEndpoint(effectiveBase) &&
      this.opts.mintWsTicket
    ) {
      void this.opts
        .mintWsTicket(effectiveBase, authToken.trim())
        .then((ticketRes) => {
          if (seq !== this.connectSeq || !this.started || !this.opts.isEnabled() || this.opts.isOffline()) {
            return;
          }
          if (ticketRes.status === 'ok' && ticketRes.ticket.trim()) {
            const ticketUrl = buildCollabWsUrl({
              mode,
              serverUrl,
              // The ticket is only valid on the hub that minted it: connect where Core minted it.
              resolvedAutoUrl: ticketRes.hubUrl || resolvedAutoUrl,
              wsTicket: ticketRes.ticket.trim(),
              attachToken: false,
              isRelayTarget: false,
            });
            if (ticketUrl) {
              this.openSocket(ticketUrl, targetKey, seq);
              return;
            }
            this.setState('offline');
            return;
          }
          if (ticketRes.status === 'unsupported') {
            // Graceful fallback for older daemons without POST /api/v1/collab/ws-ticket
            const legacyUrl = buildCollabWsUrl({
              mode,
              serverUrl,
              resolvedAutoUrl,
              authToken,
              attachToken: isSafeBearerEndpoint(effectiveBase),
              isRelayTarget: false,
            });
            if (legacyUrl) {
              this.openSocket(legacyUrl, targetKey, seq);
            } else {
              this.setState('offline');
            }
            return;
          }
          if (ticketRes.status === 'unauthorized') {
            this.handleAuthFailure(
              ticketRes.error || 'Authentication expired — sign in again to resume realtime collaboration'
            );
            return;
          }
          this.activeTargetKey = null;
          this.setState(
            'offline',
            ticketRes.status === 'error' ? (ticketRes.error ?? null) : 'Empty collab WS ticket'
          );
          this.scheduleReconnect();
        })
        .catch(() => {
          if (seq !== this.connectSeq || !this.started) return;
          this.activeTargetKey = null;
          this.setState('offline');
          this.scheduleReconnect();
        });
      return;
    }

    // Relay mode (including auto daemon_relay), remote auto-elected peer, or unauthenticated local loopback daemon
    const directUrl = buildCollabWsUrl({
      mode,
      serverUrl,
      customRelayUrl,
      resolvedAutoUrl,
      isRelayTarget,
      authToken:
        !isRelayTarget && (!isTargetingLocalServer || !this.opts.mintWsTicket)
          ? authToken
          : undefined,
      attachToken:
        !isRelayTarget &&
        (!isTargetingLocalServer || !this.opts.mintWsTicket) &&
        isSafeBearerEndpoint(effectiveBase),
    });
    if (!directUrl) {
      this.activeTargetKey = null;
      this.setState('offline');
      return;
    }
    this.openSocket(directUrl, targetKey, seq);
  }

  joinRoom(roomId: string): () => void {
    const clean = roomId.trim();
    if (!clean) return () => {};
    const prev = this.roomRefCounts.get(clean) ?? 0;
    this.roomRefCounts.set(clean, prev + 1);
    if (prev === 0) {
      this.send({ type: 'join', room_id: clean });
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      const cur = this.roomRefCounts.get(clean) ?? 0;
      if (cur <= 1) {
        this.roomRefCounts.delete(clean);
        this.confirmedRooms.delete(clean);
        this.send({ type: 'leave', room_id: clean });
      } else {
        this.roomRefCounts.set(clean, cur - 1);
      }
    };
  }

  sendPresence(
    roomId: string,
    activity: string,
    cursorLine?: number | null,
    cursorCol?: number | null,
    extra?: {
      cursorStart?: number | null;
      cursorEnd?: number | null;
      cursorX?: number | null;
      cursorY?: number | null;
      selectedIds?: string[] | null;
      activeTool?: string | null;
    }
  ): void {
    if (!this.roomRefCounts.has(roomId)) return;
    this.send({
      type: 'presence',
      room_id: roomId,
      activity,
      cursor_line: cursorLine ?? null,
      cursor_col: cursorCol ?? null,
      ...(extra
        ? {
            ...(extra.cursorStart !== undefined ? { cursor_start: extra.cursorStart } : {}),
            ...(extra.cursorEnd !== undefined ? { cursor_end: extra.cursorEnd } : {}),
            cursor_x: extra.cursorX ?? null,
            cursor_y: extra.cursorY ?? null,
            selected_ids: extra.selectedIds && extra.selectedIds.length > 0 ? extra.selectedIds : null,
            active_tool: extra.activeTool ?? null,
          }
        : {}),
    });
  }

  sendDraftUpdate(payload: {
    roomId: string;
    projectId: string;
    sessionKey: string;
    text: string;
    cursorStart?: number | null;
    cursorEnd?: number | null;
    version: number;
    op?: CollabTextOp | null;
  }): void {
    if (!this.roomRefCounts.has(payload.roomId)) return;
    this.send({
      type: 'draft_update',
      room_id: payload.roomId,
      project_id: payload.projectId,
      session_key: payload.sessionKey,
      text: payload.text,
      cursor_start: payload.cursorStart ?? null,
      cursor_end: payload.cursorEnd ?? null,
      version: payload.version,
      ...(payload.op ? { op: payload.op } : {}),
    });
  }

  sendDraftClear(payload: {
    roomId: string;
    projectId: string;
    sessionKey: string;
    version: number;
  }): void {
    if (!this.roomRefCounts.has(payload.roomId)) return;
    this.send({
      type: 'draft_clear',
      room_id: payload.roomId,
      project_id: payload.projectId,
      session_key: payload.sessionKey,
      version: payload.version,
    });
  }

  sendNoteLiveUpdate(payload: {
    roomId: string;
    projectId: string;
    relPath: string;
    baseVersion?: number | null;
    content?: string | null;
    cursorLine?: number | null;
    cursorCol?: number | null;
    revision: number;
    dirty: boolean;
  }): void {
    if (!this.roomRefCounts.has(payload.roomId)) return;
    this.send({
      type: 'note_live_update',
      room_id: payload.roomId,
      project_id: payload.projectId,
      rel_path: payload.relPath,
      base_version: payload.baseVersion ?? null,
      content: payload.content ?? null,
      cursor_line: payload.cursorLine ?? null,
      cursor_col: payload.cursorCol ?? null,
      revision: payload.revision,
      dirty: payload.dirty,
    });
  }

  sendNotePersisted(payload: {
    roomId: string;
    projectId: string;
    relPath: string;
    persistedVersion: number;
    contentHash?: string | null;
  }): void {
    if (!this.roomRefCounts.has(payload.roomId)) return;
    this.send({
      type: 'note_persisted',
      room_id: payload.roomId,
      project_id: payload.projectId,
      rel_path: payload.relPath,
      persisted_version: payload.persistedVersion,
      content_hash: payload.contentHash ?? null,
    });
  }

  private send(frame: Record<string, unknown>): void {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return;
    try {
      this.ws.send(JSON.stringify(frame));
    } catch {
      // ignore transient socket write error
    }
  }

  private clearTimers(): void {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.pingTimer) {
      clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
  }

  private closeSocket(): void {
    const sock = this.ws;
    this.ws = null;
    this.activeTargetKey = null;
    this.confirmedRooms.clear();
    if (sock) {
      sock.onopen = null;
      sock.onmessage = null;
      sock.onerror = null;
      sock.onclose = null;
      try {
        sock.close(1000, 'client_disconnect');
      } catch {
        // ignore
      }
    }
  }

  private handleAuthFailure(reason: string): void {
    this.consecutiveAuthFails += 1;
    this.clearTimers();
    this.closeSocket();
    this.lastActor = null;
    this.connectedPeers = 0;
    this.scopePeers = [];
    this.setState('offline', reason);
    try {
      this.opts.onAuthError?.(reason);
    } catch {
      // ignore listener errors
    }
    // Never spin an infinite 30s reconnect loop when credentials are rejected; wait for
    // explicit re-auth / token change (which triggers `reconcileConnection(true)`).
    if (this.consecutiveAuthFails >= MAX_CONSECUTIVE_AUTH_FAILS) {
      return;
    }
  }

  private openSocket(url: string, targetKey: string, seq: number): void {
    if (seq !== this.connectSeq) return;
    if (typeof WebSocket === 'undefined') {
      this.activeTargetKey = null;
      this.setState('unavailable');
      return;
    }
    this.clearTimers();
    this.closeSocket();
    this.activeTargetKey = targetKey;
    this.setState('connecting');

    let ws: WebSocket;
    try {
      ws = new WebSocket(url);
    } catch {
      this.activeTargetKey = null;
      this.scheduleReconnect();
      return;
    }
    this.ws = ws;
    const startedAt = Date.now();

    ws.onopen = () => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.openedOnce = true;
      this.backoffIdx = 0;
      this.consecutiveQuickFails = 0;
      this.consecutiveAuthFails = 0;
      this.rejoinAttemptsThisSocket = 0;
      this.confirmedRooms.clear();

      const id = this.opts.getIdentity();
      this.send({
        type: 'hello',
        client_id: id.clientId,
        display_name: id.displayName,
        device_name: id.deviceName,
        platform: id.platform,
        org_id: id.orgId ?? null,
        workspace_id: id.workspaceId ?? null,
      });

      // Rejoin all active rooms cleanly
      for (const roomId of this.roomRefCounts.keys()) {
        this.send({ type: 'join', room_id: roomId });
      }

      this.setState('connected');
      this.pingTimer = setInterval(() => {
        this.send({ type: 'ping', ts: Date.now() });
      }, HEARTBEAT_MS);
    };

    ws.onmessage = (ev) => {
      if (this.ws !== ws || seq !== this.connectSeq || typeof ev.data !== 'string') return;
      let parsed: unknown;
      try {
        parsed = JSON.parse(ev.data);
      } catch {
        return;
      }
      if (!isPlainRecord(parsed)) return;
      const frame = parsed;
      const kind = frame.type;
      if (kind === 'welcome') {
        this.lastScope = isValidScope(frame.scope) ? frame.scope : null;
        this.lastActor = isValidActor(frame.actor) ? frame.actor : null;
        this.lastConfig = isPlainRecord(frame.config) ? (frame.config as unknown as CollabConfig) : null;
        const peers = Array.isArray(frame.peers) ? frame.peers.filter(isValidActor) : [];
        const reportedCount =
          typeof frame.connected_peers === 'number' && Number.isFinite(frame.connected_peers)
            ? Math.max(0, Math.floor(frame.connected_peers))
            : 1;
        if (peers.length > 0) {
          this.scopePeers = peers;
          this.connectedPeers = Math.max(reportedCount, peers.length);
        } else {
          this.scopePeers = this.lastActor ? [this.lastActor] : [];
          this.connectedPeers = reportedCount;
        }
        this.setState('connected');
      } else if (kind === 'scope_peers') {
        const peers = Array.isArray(frame.peers) ? frame.peers.filter(isValidActor) : [];
        const reportedCount =
          typeof frame.connected_peers === 'number' && Number.isFinite(frame.connected_peers)
            ? Math.max(0, Math.floor(frame.connected_peers))
            : peers.length;
        this.scopePeers = peers;
        this.connectedPeers = Math.max(reportedCount, peers.length);
        this.opts.onScopePeers?.({
          connectedPeers: this.connectedPeers,
          peers: this.scopePeers,
        });
      } else if (kind === 'room_snapshot') {
        if (!isSafeKey(frame.room_id)) return;
        this.confirmedRooms.add(frame.room_id);
        const peers = Array.isArray(frame.peers)
          ? frame.peers.filter(isValidPresenceEntry)
          : [];
        const drafts = Array.isArray(frame.drafts)
          ? frame.drafts.filter(isValidDraftState)
          : [];
        const note = isValidNoteLiveState(frame.note) ? frame.note : null;
        this.opts.onRoomSnapshot({
          roomId: frame.room_id,
          peers,
          drafts,
          note,
        });
      } else if (kind === 'presence_update') {
        if (isSafeKey(frame.room_id) && isValidPresenceEntry(frame.peer)) {
          this.opts.onPresenceUpdate(frame.room_id, frame.peer);
        }
      } else if (kind === 'peer_left') {
        if (
          isSafeKey(frame.room_id) &&
          typeof frame.client_id === 'string' &&
          typeof frame.user_id === 'string'
        ) {
          this.opts.onPeerLeft(frame.room_id, frame.client_id, frame.user_id);
        }
      } else if (kind === 'draft_broadcast') {
        if (isValidDraftState(frame.draft)) {
          this.opts.onDraftBroadcast(frame.draft);
        }
      } else if (kind === 'draft_ack') {
        if (isValidDraftAck(frame)) {
          this.opts.onDraftAck?.(frame);
        }
      } else if (kind === 'draft_cleared') {
        if (
          isSafeKey(frame.room_id) &&
          typeof frame.project_id === 'string' &&
          isSafeKey(frame.session_key) &&
          typeof frame.version === 'number' &&
          Number.isFinite(frame.version) &&
          isValidActor(frame.cleared_by)
        ) {
          this.opts.onDraftCleared({
            roomId: frame.room_id,
            projectId: frame.project_id,
            sessionKey: frame.session_key,
            version: frame.version,
            clearedBy: frame.cleared_by,
          });
        }
      } else if (kind === 'note_live_broadcast') {
        if (isValidNoteLiveState(frame.note)) {
          this.opts.onNoteLiveBroadcast(frame.note);
        }
      } else if (kind === 'note_persisted_broadcast') {
        if (
          isSafeKey(frame.room_id) &&
          typeof frame.project_id === 'string' &&
          typeof frame.rel_path === 'string' &&
          typeof frame.persisted_version === 'number' &&
          Number.isFinite(frame.persisted_version) &&
          isValidActor(frame.saved_by)
        ) {
          this.opts.onNotePersistedBroadcast({
            roomId: frame.room_id,
            projectId: frame.project_id,
            relPath: frame.rel_path,
            persistedVersion: frame.persisted_version,
            contentHash: typeof frame.content_hash === 'string' ? frame.content_hash : null,
            savedBy: frame.saved_by,
          });
        }
      } else if (kind === 'error') {
        const code = typeof frame.code === 'string' ? frame.code : '';
        const msg = typeof frame.message === 'string' ? frame.message : '';
        if (code === 'disabled') {
          this.clearTimers();
          this.closeSocket();
          this.setState('unavailable', msg || 'Disabled on daemon');
        } else if (
          code === 'unauthorized' ||
          code === 'auth_expired' ||
          code === 'session_expired' ||
          code === 'forbidden'
        ) {
          this.handleAuthFailure(msg || 'Authentication required for realtime collaboration');
        } else if (
          (code === 'not_joined' || code === 'hello_required') &&
          this.rejoinAttemptsThisSocket < 5
        ) {
          this.rejoinAttemptsThisSocket += 1;
          this.confirmedRooms.clear();
          if (code === 'hello_required') {
            const id = this.opts.getIdentity();
            this.send({
              type: 'hello',
              client_id: id.clientId,
              display_name: id.displayName,
              device_name: id.deviceName,
              platform: id.platform,
              org_id: id.orgId ?? null,
              workspace_id: id.workspaceId ?? null,
            });
          }
          for (const roomId of this.roomRefCounts.keys()) {
            this.send({ type: 'join', room_id: roomId });
          }
        } else if (msg || code) {
          this.setState(this.state, msg || code);
        }
      }
    };

    ws.onerror = () => {
      // handled in onclose
    };

    ws.onclose = (closeEv) => {
      if (this.ws !== ws || seq !== this.connectSeq) return;
      this.clearTimers();
      this.ws = null;
      this.activeTargetKey = null;
      if (!this.started || !this.opts.isEnabled()) {
        this.setState('disabled');
        return;
      }
      if (this.opts.isOffline()) {
        this.setState('offline');
        return;
      }
      // Explicit auth/policy close codes from daemon/relay -> stop looping and surface auth check
      if (closeEv.code === 4401 || closeEv.code === 4403 || closeEv.code === 1008) {
        this.handleAuthFailure(closeEv.reason || 'Realtime session unauthorized');
        return;
      }
      const quickFail = Date.now() - startedAt < 1500;
      if (quickFail) {
        this.consecutiveQuickFails += 1;
        // Before first successful open: likely an older daemon without /api/v1/collab/ws
        if (!this.openedOnce && this.consecutiveQuickFails >= 3) {
          this.setState('unavailable');
          return;
        }
        // After a previously-working session: repeated instant handshake rejections (e.g. HTTP 401
        // after token expiry) should stop spinning 30s reconnect loops and trigger auth check.
        if (this.openedOnce && this.consecutiveQuickFails >= MAX_CONSECUTIVE_POST_OPEN_QUICK_FAILS) {
          this.handleAuthFailure(
            'Realtime connection rejected repeatedly — check authentication or sign in again'
          );
          return;
        }
      } else {
        this.consecutiveQuickFails = 0;
      }
      this.connectedPeers = 0;
      this.scopePeers = [];
      this.setState('offline');
      this.opts.onUnexpectedDisconnect?.();
      this.scheduleReconnect();
    };
  }

  private scheduleReconnect(): void {
    if (!this.started || !this.opts.isEnabled() || this.opts.isOffline()) return;
    if (this.reconnectTimer) return;
    const delay = BACKOFF_MS[Math.min(this.backoffIdx, BACKOFF_MS.length - 1)];
    this.backoffIdx += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.reconcileConnection(false);
    }, delay);
  }
}

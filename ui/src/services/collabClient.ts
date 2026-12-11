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
  CollabDraftState,
  CollabNoteLiveState,
  CollabPresenceEntry,
  CollabScope,
} from '@/types/protocol';
import {
  buildCollabWsUrl,
  type CollabEndpointMode,
} from '@/utils/collabReconcile';
import { isSafeBearerEndpoint } from './endpointRace';

export type CollabConnectionState = 'disabled' | 'offline' | 'connecting' | 'connected' | 'unavailable';

export interface CollabClientOptions {
  isEnabled: () => boolean;
  isOffline: () => boolean;
  getMode: () => CollabEndpointMode;
  getServerUrl: () => string;
  getCustomRelayUrl: () => string;
  getResolvedAutoUrl?: () => string | null;
  getAuthToken: () => string;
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
    error?: string | null;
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

export class RealtimeCollabClient {
  private ws: WebSocket | null = null;
  private state: CollabConnectionState = 'disabled';
  private started = false;
  private activeUrl: string | null = null;
  private backoffIdx = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private roomRefCounts = new Map<string, number>();
  private openedOnce = false;
  private consecutiveQuickFails = 0;
  private lastScope: CollabScope | null = null;
  private lastActor: CollabActor | null = null;
  private lastConfig: CollabConfig | null = null;
  private connectedPeers = 0;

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
      error: error ?? null,
    });
  }

  start(): void {
    this.started = true;
    this.reconcileConnection(true);
  }

  stop(): void {
    this.started = false;
    this.clearTimers();
    this.closeSocket();
    this.lastScope = null;
    this.lastActor = null;
    this.lastConfig = null;
    this.connectedPeers = 0;
    this.setState(this.opts.isEnabled() ? 'offline' : 'disabled');
  }

  reconcileConnection(resetBackoff = false): void {
    if (!this.started) return;
    if (!this.opts.isEnabled()) {
      this.clearTimers();
      this.closeSocket();
      this.setState('disabled');
      return;
    }
    if (this.opts.isOffline()) {
      this.clearTimers();
      this.closeSocket();
      this.setState('offline');
      return;
    }

    const mode = this.opts.getMode();
    const serverUrl = this.opts.getServerUrl();
    const customRelayUrl = this.opts.getCustomRelayUrl();
    const resolvedAutoUrl = this.opts.getResolvedAutoUrl?.() ?? null;
    const effectiveBase =
      mode === 'relay'
        ? customRelayUrl
        : mode === 'auto' && resolvedAutoUrl?.trim()
          ? resolvedAutoUrl.trim()
          : serverUrl;
    const authToken =
      mode === 'auto' && this.opts.getResolvedAutoAuthToken
        ? this.opts.getResolvedAutoAuthToken()
        : this.opts.getAuthToken();
    const targetUrl = buildCollabWsUrl({
      mode,
      serverUrl,
      customRelayUrl,
      resolvedAutoUrl,
      authToken,
      attachToken: mode !== 'relay' && isSafeBearerEndpoint(effectiveBase),
    });

    if (!targetUrl) {
      this.clearTimers();
      this.closeSocket();
      this.setState('offline');
      return;
    }

    if (resetBackoff) {
      this.backoffIdx = 0;
      this.consecutiveQuickFails = 0;
    }

    if (
      this.ws &&
      this.activeUrl === targetUrl &&
      (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)
    ) {
      return;
    }

    this.connect(targetUrl);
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
        this.send({ type: 'leave', room_id: clean });
      } else {
        this.roomRefCounts.set(clean, cur - 1);
      }
    };
  }

  sendPresence(roomId: string, activity: string, cursorLine?: number | null, cursorCol?: number | null): void {
    if (!this.roomRefCounts.has(roomId)) return;
    this.send({
      type: 'presence',
      room_id: roomId,
      activity,
      cursor_line: cursorLine ?? null,
      cursor_col: cursorCol ?? null,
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
    this.activeUrl = null;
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

  private connect(url: string): void {
    if (typeof WebSocket === 'undefined') {
      this.setState('unavailable');
      return;
    }
    this.clearTimers();
    this.closeSocket();
    this.activeUrl = url;
    this.setState('connecting');

    let ws: WebSocket;
    try {
      ws = new WebSocket(url);
    } catch {
      this.scheduleReconnect();
      return;
    }
    this.ws = ws;
    const startedAt = Date.now();

    ws.onopen = () => {
      if (this.ws !== ws) return;
      this.openedOnce = true;
      this.backoffIdx = 0;
      this.consecutiveQuickFails = 0;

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
      if (this.ws !== ws || typeof ev.data !== 'string') return;
      let frame: Record<string, unknown>;
      try {
        frame = JSON.parse(ev.data) as Record<string, unknown>;
      } catch {
        return;
      }
      const kind = frame.type;
      if (kind === 'welcome') {
        this.lastScope = (frame.scope as CollabScope) ?? null;
        this.lastActor = (frame.actor as CollabActor) ?? null;
        this.lastConfig = (frame.config as CollabConfig) ?? null;
        this.connectedPeers =
          typeof frame.connected_peers === 'number' ? frame.connected_peers : 1;
        this.setState('connected');
      } else if (kind === 'room_snapshot') {
        this.opts.onRoomSnapshot({
          roomId: String(frame.room_id ?? ''),
          peers: Array.isArray(frame.peers) ? (frame.peers as CollabPresenceEntry[]) : [],
          drafts: Array.isArray(frame.drafts) ? (frame.drafts as CollabDraftState[]) : [],
          note: (frame.note as CollabNoteLiveState | null | undefined) ?? null,
        });
      } else if (kind === 'presence_update') {
        if (typeof frame.room_id === 'string' && frame.peer) {
          this.opts.onPresenceUpdate(frame.room_id, frame.peer as CollabPresenceEntry);
        }
      } else if (kind === 'peer_left') {
        if (typeof frame.room_id === 'string') {
          this.opts.onPeerLeft(
            frame.room_id,
            String(frame.client_id ?? ''),
            String(frame.user_id ?? '')
          );
        }
      } else if (kind === 'draft_broadcast' && frame.draft) {
        this.opts.onDraftBroadcast(frame.draft as CollabDraftState);
      } else if (kind === 'draft_cleared') {
        this.opts.onDraftCleared({
          roomId: String(frame.room_id ?? ''),
          projectId: String(frame.project_id ?? ''),
          sessionKey: String(frame.session_key ?? ''),
          version: Number(frame.version ?? 0),
          clearedBy: frame.cleared_by as CollabActor,
        });
      } else if (kind === 'note_live_broadcast' && frame.note) {
        this.opts.onNoteLiveBroadcast(frame.note as CollabNoteLiveState);
      } else if (kind === 'note_persisted_broadcast') {
        this.opts.onNotePersistedBroadcast({
          roomId: String(frame.room_id ?? ''),
          projectId: String(frame.project_id ?? ''),
          relPath: String(frame.rel_path ?? ''),
          persistedVersion: Number(frame.persisted_version ?? 0),
          contentHash: (frame.content_hash as string | null | undefined) ?? null,
          savedBy: frame.saved_by as CollabActor,
        });
      } else if (kind === 'error') {
        const code = String(frame.code ?? '');
        const msg = String(frame.message ?? '');
        if (code === 'disabled') {
          this.clearTimers();
          this.closeSocket();
          this.setState('unavailable', msg || 'Disabled on daemon');
        }
      }
    };

    ws.onerror = () => {
      // handled in onclose
    };

    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.clearTimers();
      this.ws = null;
      this.activeUrl = null;
      if (!this.started || !this.opts.isEnabled()) {
        this.setState('disabled');
        return;
      }
      if (this.opts.isOffline()) {
        this.setState('offline');
        return;
      }
      // If an older daemon doesn't implement /api/v1/collab/ws, stop retrying rapidly after 3 quick failures
      if (!this.openedOnce && Date.now() - startedAt < 1500) {
        this.consecutiveQuickFails += 1;
        if (this.consecutiveQuickFails >= 3) {
          this.setState('unavailable');
          return;
        }
      }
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

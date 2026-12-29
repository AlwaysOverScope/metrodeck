/**
 * Pure reconciliation & addressing rules for MetroDeck's optional WebSocket collaboration overlay.
 *
 * Works identically across all 3 deployment modes:
 * 1. Standalone / Multi-Device Personal (same `user_id` across devices -> live draft mirroring)
 * 2. Data-Synced Notes overlay (orthogonal live buffer + `note_persisted` handoff)
 * 3. Teams & Organizations (different `user_id`s -> non-destructive teammate draft previews)
 */

import { isLoopbackHost } from './urlSafety.ts';

export type CollabEndpointMode = 'auto' | 'daemon' | 'relay';

/**
 * Resolves the persisted `collabEndpointMode` setting while performing a one-time migration from
 * the legacy `'daemon'` default (written before automatic same-account peer discovery existed)
 * to `'auto'`. Once `autoModeMigrated === true`, an explicit `'daemon'` choice is respected.
 */
export function resolvePersistedCollabEndpointMode(
  rawMode: unknown,
  autoModeMigrated: unknown
): CollabEndpointMode {
  if (rawMode === 'relay') return 'relay';
  if (rawMode === 'daemon') {
    return autoModeMigrated === true ? 'daemon' : 'auto';
  }
  return 'auto';
}

export interface CollabActorLike {
  user_id: string;
  client_id: string;
  display_name: string;
  email?: string | null;
  device_name: string;
  platform: string;
  role?: 'owner' | 'admin' | 'editor' | 'viewer';
}

export interface CollabDraftLike {
  room_id: string;
  project_id: string;
  session_key: string;
  text: string;
  cursor_start?: number | null;
  cursor_end?: number | null;
  version: number;
  updated_by: CollabActorLike;
  updated_at: string;
}

export interface CollabNoteLiveLike {
  room_id: string;
  project_id: string;
  rel_path: string;
  base_version?: number | null;
  content?: string | null;
  cursor_line?: number | null;
  cursor_col?: number | null;
  revision: number;
  dirty: boolean;
  updated_by: CollabActorLike;
  updated_at: string;
}

export function makeDraftRoomId(projectId: string | null | undefined, sessionKey: string): string {
  const pid = (projectId || 'global').trim().replace(/[\r\n\0]/g, '') || 'global';
  const key = sessionKey.trim().replace(/[\r\n\0]/g, '');
  return `draft:${pid}:${key}`;
}

export function makeNoteRoomId(projectId: string | null | undefined, relPath: string): string {
  const pid = (projectId || 'global').trim().replace(/[\r\n\0]/g, '') || 'global';
  const norm = relPath
    .trim()
    .replace(/\\/g, '/')
    .replace(/^\/+/, '')
    .replace(/[\r\n\0]/g, '');
  return `note:${pid}:${norm}`;
}

export function makeProjectRoomId(projectId: string): string {
  const pid = projectId.trim().replace(/[\r\n\0]/g, '');
  return `project:${pid}`;
}

function normalizeCollabHost(hostname: string): string {
  return hostname.trim().toLowerCase().replace(/^\[|\]$/g, '').replace(/\.+$/, '');
}

function isBlockedCollabHost(hostname: string): boolean {
  const host = normalizeCollabHost(hostname);
  if (!host) return true;
  if (
    host === 'metadata.google.internal' ||
    host === 'metadata.goog' ||
    host === 'metadata' ||
    host === 'instance-data'
  ) {
    return true;
  }
  if (
    host === '0.0.0.0' ||
    host === '::' ||
    host === '::ffff:0.0.0.0' ||
    host === '::ffff:0:0' ||
    /^(?:0{1,4}:){7}0{1,4}$/.test(host)
  ) {
    return true;
  }
  // IPv4 link-local (169.254.0.0/16 including AWS/GCP/Azure IMDS 169.254.169.254) and Alibaba IMDS
  if (/^169\.254\.\d{1,3}\.\d{1,3}$/.test(host) || host === '100.100.100.200') {
    return true;
  }
  // AWS IMDSv2 IPv6 (`fd00:ec2::254`)
  if (host === 'fd00:ec2::254' || /^fd00:0?ec2:(?:0{1,4}:){4}0?:?0?254$/.test(host)) {
    return true;
  }
  // IPv4-mapped IPv6 metadata (`::ffff:169.254.*` or WHATWG hex `::ffff:a9fe:*`)
  if (
    /^::ffff:169\.254\.\d{1,3}\.\d{1,3}$/.test(host) ||
    /^::ffff:a9fe:[0-9a-f]{1,4}$/.test(host) ||
    /^(?:0{1,4}:){5}ffff:(?:169\.254\.\d{1,3}\.\d{1,3}|a9fe:[0-9a-f]{1,4})$/.test(host)
  ) {
    return true;
  }
  // IPv6 link-local (`fe80::/10` -> fe80..febf) and deprecated site-local (`fec0::/10` -> fec0..feff)
  if (/^fe[89ab][0-9a-f]:/.test(host) || /^fe[cdef][0-9a-f]:/.test(host)) {
    return true;
  }
  return false;
}

function isTailscaleMeshHost(hostname: string): boolean {
  const host = normalizeCollabHost(hostname);
  if (!host || isBlockedCollabHost(host)) return false;
  if (host.endsWith('.ts.net')) return true;
  const v4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (v4) {
    const a = Number(v4[1]);
    const b = Number(v4[2]);
    const c = Number(v4[3]);
    const d = Number(v4[4]);
    if (a <= 255 && b <= 255 && c <= 255 && d <= 255) {
      // Tailscale CGNAT 100.64.0.0/10 (excluding 100.100.100.200 already blocked above)
      return a === 100 && b >= 64 && b <= 127;
    }
  }
  // Tailscale IPv6 ULA prefix fd7a:115c:a1e0::/48
  if (host.startsWith('fd7a:115c:a1e0:')) return true;
  return false;
}

/**
 * Converts a daemon HTTP(S) base URL or custom WS(S)/HTTP(S) relay URL into the canonical
 * `/api/v1/collab/ws` WebSocket URL.
 *
 * Security invariants:
 * - Rejects embedded credentials (`user:pass@`), control characters, and cloud metadata /
 *   link-local / unspecified addresses (`169.254.169.254`, `metadata.google.internal`, `fe80::*`,
 *   `fd00:ec2::254`, `::ffff:169.254.169.254`, etc.).
 * - In `relay` mode, requires `wss://` (or `https://` -> `wss://`) for all non-loopback,
 *   non-Tailscale hosts, and never attaches daemon bearer tokens or tickets.
 * - In `daemon` mode, prefers a single-use short-lived `?ticket=` over legacy `?token=`.
 */
export function buildCollabWsUrl(opts: {
  mode: CollabEndpointMode;
  serverUrl: string;
  customRelayUrl?: string | null;
  resolvedAutoUrl?: string | null;
  authToken?: string | null;
  wsTicket?: string | null;
  attachToken?: boolean;
  /** Treat an auto-elected `daemon_relay` target identically to explicit `relay` mode. */
  isRelayTarget?: boolean;
}): string | null {
  const effectiveRelay = opts.mode === 'relay' || opts.isRelayTarget === true;
  const rawBase =
    opts.mode === 'relay'
      ? (opts.customRelayUrl ?? '').trim()
      : opts.mode === 'auto' && opts.resolvedAutoUrl?.trim()
        ? opts.resolvedAutoUrl.trim()
        : (opts.serverUrl ?? '').trim();
  if (!rawBase || /[\u0000-\u001f\u007f]/.test(rawBase)) return null;

  let parsed: URL;
  try {
    parsed = new URL(rawBase);
  } catch {
    return null;
  }

  if (parsed.username || parsed.password) {
    return null;
  }

  if (parsed.protocol === 'http:') {
    parsed.protocol = 'ws:';
  } else if (parsed.protocol === 'https:') {
    parsed.protocol = 'wss:';
  } else if (parsed.protocol !== 'ws:' && parsed.protocol !== 'wss:') {
    return null;
  }

  if (isBlockedCollabHost(parsed.hostname)) {
    return null;
  }

  if (
    effectiveRelay &&
    parsed.protocol !== 'wss:' &&
    !isLoopbackHost(parsed.hostname) &&
    !isTailscaleMeshHost(parsed.hostname)
  ) {
    return null;
  }

  const cleanPath = parsed.pathname.replace(/\/+$/, '');
  if (!cleanPath.endsWith('/collab/ws')) {
    parsed.pathname = `${cleanPath}/api/v1/collab/ws`;
  } else {
    parsed.pathname = cleanPath;
  }

  const ticket = (opts.wsTicket ?? '').trim();
  const token = (opts.authToken ?? '').trim();
  if (!effectiveRelay) {
    if (ticket) {
      parsed.searchParams.delete('token');
      parsed.searchParams.set('ticket', ticket);
    } else if (opts.attachToken && token) {
      parsed.searchParams.set('token', token);
    }
  } else {
    parsed.searchParams.delete('token');
    parsed.searchParams.delete('ticket');
  }
  return parsed.toString();
}

/**
 * Verifies whether a relay-supplied `welcome.actor` matches one of the local user's verified
 * account identifiers (email or OIDC/provider `sub`). Prevents an unverified relay from
 * spoofing `user_id` to silently overwrite the local prompt composer (`mirror_local`).
 */
export function isVerifiedRelaySelfActor(
  actor: CollabActorLike | null | undefined,
  verifiedIdentifiers: ReadonlyArray<string | null | undefined>
): boolean {
  if (!actor || typeof actor.user_id !== 'string') return false;
  const actorUid = actor.user_id.trim().toLowerCase();
  const actorEmail = typeof actor.email === 'string' ? actor.email.trim().toLowerCase() : '';
  if (!actorUid) return false;

  const allowed = new Set<string>();
  for (const raw of verifiedIdentifiers) {
    const clean = (raw ?? '').trim().toLowerCase();
    if (!clean) continue;
    allowed.add(clean);
    allowed.add(`google:${clean}`);
    allowed.add(`oidc:${clean}`);
    allowed.add(`github:${clean}`);
    allowed.add(`gitlab:${clean}`);
  }
  if (allowed.size === 0) return false;
  if (allowed.has(actorUid)) return true;
  if (actorEmail && allowed.has(actorEmail) && actorUid === actorEmail) return true;
  return false;
}

export type DraftReconcileResult =
  | { action: 'ignore' }
  | { action: 'mirror_local'; text: string; version: number; actor: CollabActorLike }
  | { action: 'teammate_preview'; draft: CollabDraftLike };

/**
 * Reconciles an incoming live draft frame from another device or teammate:
 * - Same `client_id` -> ignore (own echo).
 * - Same `user_id` (your second computer / phone) -> mirror directly into the composer when
 *   version >= localVersion so you can start typing on Computer A and finish on Computer B.
 * - Different `user_id` (teammate in an Org) -> never clobber local composer; surface a
 *   non-destructive live preview instead.
 */
export function reconcileIncomingDraft(opts: {
  localText: string;
  localVersion: number;
  incoming: CollabDraftLike;
  selfUserId: string | null | undefined;
  selfClientId: string;
}): DraftReconcileResult {
  const { incoming, selfClientId, selfUserId, localVersion, localText } = opts;
  if (!incoming || incoming.updated_by.client_id === selfClientId) {
    return { action: 'ignore' };
  }

  const isSameUser = Boolean(selfUserId && incoming.updated_by.user_id === selfUserId);
  if (!isSameUser) {
    return { action: 'teammate_preview', draft: incoming };
  }

  if (incoming.version < localVersion) {
    return { action: 'ignore' };
  }
  if (incoming.text === localText && incoming.version === localVersion) {
    return { action: 'ignore' };
  }
  return {
    action: 'mirror_local',
    text: incoming.text,
    version: incoming.version,
    actor: incoming.updated_by,
  };
}

export type DraftClearReconcileResult =
  | { action: 'ignore' }
  | { action: 'clear_local'; version: number }
  | { action: 'clear_teammate_preview'; userId: string };

export function reconcileIncomingDraftClear(opts: {
  localVersion: number;
  incomingVersion: number;
  clearedByUserId: string;
  clearedByClientId: string;
  selfUserId: string | null | undefined;
  selfClientId: string;
}): DraftClearReconcileResult {
  if (opts.clearedByClientId === opts.selfClientId) {
    return { action: 'ignore' };
  }
  const isSameUser = Boolean(opts.selfUserId && opts.clearedByUserId === opts.selfUserId);
  if (!isSameUser) {
    return { action: 'clear_teammate_preview', userId: opts.clearedByUserId };
  }
  if (opts.incomingVersion < opts.localVersion) {
    return { action: 'ignore' };
  }
  return { action: 'clear_local', version: opts.incomingVersion };
}

export type NoteReconcileResult =
  | { action: 'ignore' }
  | { action: 'apply_live'; content: string; revision: number; actor: CollabActorLike }
  | { action: 'remote_editing_notice'; actor: CollabActorLike; revision: number };

/**
 * Reconciles an incoming live note buffer from another computer/teammate:
 * - Never interrupts the local user while they are actively typing (within `quietWindowMs` or
 *   when `localDirty` is true), surfacing a non-intrusive presence indicator instead.
 * - When idle & clean, smoothly applies the live remote content so two computers stay in sync
 *   in real time before the durable notes sync checkpoint even completes.
 */
export function reconcileIncomingNote(opts: {
  localContent: string;
  localDirty: boolean;
  lastLocalEditMs: number;
  nowMs: number;
  quietWindowMs?: number;
  incoming: CollabNoteLiveLike;
  selfClientId: string;
}): NoteReconcileResult {
  const { incoming, selfClientId, localContent, localDirty, lastLocalEditMs, nowMs } = opts;
  const quietMs = opts.quietWindowMs ?? 1200;
  if (!incoming || incoming.updated_by.client_id === selfClientId) {
    return { action: 'ignore' };
  }
  const content = incoming.content;
  if (typeof content !== 'string' || content === localContent) {
    return {
      action: 'remote_editing_notice',
      actor: incoming.updated_by,
      revision: incoming.revision,
    };
  }
  if (localDirty || nowMs - lastLocalEditMs < quietMs) {
    return {
      action: 'remote_editing_notice',
      actor: incoming.updated_by,
      revision: incoming.revision,
    };
  }
  return {
    action: 'apply_live',
    content,
    revision: incoming.revision,
    actor: incoming.updated_by,
  };
}

export function formatCollaboratorLabel(actor: CollabActorLike, selfUserId?: string | null): string {
  const isSameUser = Boolean(selfUserId && actor.user_id === selfUserId);
  if (isSameUser) {
    return actor.device_name || actor.platform || 'another device';
  }
  if (actor.display_name && actor.device_name && actor.device_name !== 'Device') {
    return `${actor.display_name} (${actor.device_name})`;
  }
  return actor.display_name || actor.email || actor.device_name || 'collaborator';
}

export interface CollabPresenceEntryLike {
  actor: CollabActorLike;
  room_id: string;
  activity: string;
}

function isSafeMapKey(key: string | null | undefined): key is string {
  return (
    typeof key === 'string' &&
    key.length > 0 &&
    key !== '__proto__' &&
    key !== 'constructor' &&
    key !== 'prototype'
  );
}

/**
 * Merges a `room_snapshot` frame into the store's `roomPeers` and `roomDrafts` maps.
 *
 * For `project:<project_id>` snapshots, the hub returns active drafts and peer presence entries
 * from all `draft:<project_id>:*` rooms alongside the project room itself. Routing each entry by
 * its own `room_id` (and pruning stale `draft:<project_id>:*` entries no longer present in the
 * snapshot) keeps the entire project's sidebar drafts & presence synchronized without having to
 * join every individual session room.
 *
 * Security invariants:
 * - Uses null-prototype maps and `Object.prototype.hasOwnProperty.call` so `__proto__`/`constructor`
 *   keys can never crash or pollute prototypes.
 * - Rejects cross-room entries outside `roomId` / `draft:<project_id>:*` on `project:*` snapshots.
 */
export function applyRoomSnapshotToMaps<
  TPeer extends CollabPresenceEntryLike,
  TDraft extends CollabDraftLike,
>(opts: {
  roomId: string;
  peers: ReadonlyArray<TPeer>;
  drafts: ReadonlyArray<TDraft>;
  currentPeers: Record<string, TPeer[]>;
  currentDrafts: Record<string, Record<string, TDraft>>;
}): {
  nextPeers: Record<string, TPeer[]>;
  nextDrafts: Record<string, Record<string, TDraft>>;
} {
  const { roomId, peers, drafts, currentPeers, currentDrafts } = opts;

  if (!isSafeMapKey(roomId)) {
    return { nextPeers: currentPeers, nextDrafts: currentDrafts };
  }

  if (roomId.startsWith('project:')) {
    const projectId = roomId.slice('project:'.length);
    const draftPrefix = `draft:${projectId}:`;

    const nextPeers: Record<string, TPeer[]> = Object.create(null);
    for (const [key, value] of Object.entries(currentPeers)) {
      if (isSafeMapKey(key) && key !== roomId && !key.startsWith(draftPrefix)) {
        nextPeers[key] = value;
      }
    }
    nextPeers[roomId] = [];
    for (const peer of peers) {
      const targetRoom = peer.room_id || roomId;
      if (
        !isSafeMapKey(targetRoom) ||
        (targetRoom !== roomId && !targetRoom.startsWith(draftPrefix))
      ) {
        continue;
      }
      if (!Object.prototype.hasOwnProperty.call(nextPeers, targetRoom)) {
        nextPeers[targetRoom] = [];
      }
      // Deduplicate by client_id within each target room
      nextPeers[targetRoom] = nextPeers[targetRoom].filter(
        (existing) => existing.actor.client_id !== peer.actor.client_id
      );
      nextPeers[targetRoom].push(peer);
    }

    const nextDrafts: Record<string, Record<string, TDraft>> = Object.create(null);
    for (const [key, value] of Object.entries(currentDrafts)) {
      if (isSafeMapKey(key) && key !== roomId && !key.startsWith(draftPrefix)) {
        nextDrafts[key] = value;
      }
    }
    for (const draft of drafts) {
      const targetRoom = draft.room_id || roomId;
      if (
        !isSafeMapKey(targetRoom) ||
        (targetRoom !== roomId && !targetRoom.startsWith(draftPrefix))
      ) {
        continue;
      }
      const userId = draft.updated_by?.user_id;
      if (!isSafeMapKey(userId)) continue;
      if (!Object.prototype.hasOwnProperty.call(nextDrafts, targetRoom)) {
        nextDrafts[targetRoom] = Object.create(null);
      }
      if (draft.text) {
        nextDrafts[targetRoom][userId] = draft;
      }
    }

    return { nextPeers, nextDrafts };
  }

  const draftMap: Record<string, TDraft> = Object.create(null);
  for (const d of drafts) {
    const userId = d.updated_by?.user_id;
    if (d.text && isSafeMapKey(userId)) {
      draftMap[userId] = d;
    }
  }
  const nextPeers: Record<string, TPeer[]> = Object.create(null);
  for (const [key, value] of Object.entries(currentPeers)) {
    if (isSafeMapKey(key)) nextPeers[key] = value;
  }
  nextPeers[roomId] = [...peers];

  const nextDrafts: Record<string, Record<string, TDraft>> = Object.create(null);
  for (const [key, value] of Object.entries(currentDrafts)) {
    if (isSafeMapKey(key)) nextDrafts[key] = value;
  }
  nextDrafts[roomId] = draftMap;

  return { nextPeers, nextDrafts };
}

/**
 * Decides whether a client receiving an empty `RoomSnapshot` (hub has no active draft for this
 * user) should auto-publish its local composer text.
 *
 * Only genuinely offline-authored edits on a visible, active window should auto-publish — NEVER
 * an old pre-sleep draft from a laptop waking up in the background (Power Nap / Dark Wake) or
 * reconnecting after another device already cleared/sent the draft.
 */
export function shouldAutoPublishLocalDraftOnSnapshot(opts: {
  localText: string;
  hubHasOwnUserDraft: boolean;
  hasUnsyncedOfflineEdit: boolean;
  isDocumentHidden: boolean;
}): boolean {
  if (opts.hubHasOwnUserDraft) return false;
  if (!opts.localText.trim()) return false;
  if (!opts.hasUnsyncedOfflineEdit) return false;
  if (opts.isDocumentHidden) return false;
  return true;
}

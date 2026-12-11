/**
 * Pure reconciliation & addressing rules for MetroDeck's optional WebSocket collaboration overlay.
 *
 * Works identically across all 3 deployment modes:
 * 1. Standalone / Multi-Device Personal (same `user_id` across devices -> live draft mirroring)
 * 2. Data-Synced Notes overlay (orthogonal live buffer + `note_persisted` handoff)
 * 3. Teams & Organizations (different `user_id`s -> non-destructive teammate draft previews)
 */

export type CollabEndpointMode = 'auto' | 'daemon' | 'relay';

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

/**
 * Converts a daemon HTTP(S) base URL or custom WS(S)/HTTP(S) relay URL into the canonical
 * `/api/v1/collab/ws` WebSocket URL. Only attaches `?token=` when `attachToken` is true.
 */
export function buildCollabWsUrl(opts: {
  mode: CollabEndpointMode;
  serverUrl: string;
  customRelayUrl?: string | null;
  resolvedAutoUrl?: string | null;
  authToken?: string | null;
  attachToken?: boolean;
}): string | null {
  const rawBase =
    opts.mode === 'relay'
      ? (opts.customRelayUrl ?? '').trim()
      : opts.mode === 'auto' && opts.resolvedAutoUrl?.trim()
        ? opts.resolvedAutoUrl.trim()
        : (opts.serverUrl ?? '').trim();
  if (!rawBase) return null;

  let parsed: URL;
  try {
    parsed = new URL(rawBase);
  } catch {
    return null;
  }

  if (parsed.protocol === 'http:') {
    parsed.protocol = 'ws:';
  } else if (parsed.protocol === 'https:') {
    parsed.protocol = 'wss:';
  } else if (parsed.protocol !== 'ws:' && parsed.protocol !== 'wss:') {
    return null;
  }

  const cleanPath = parsed.pathname.replace(/\/+$/, '');
  if (!cleanPath.endsWith('/collab/ws')) {
    parsed.pathname = `${cleanPath}/api/v1/collab/ws`;
  } else {
    parsed.pathname = cleanPath;
  }

  const token = (opts.authToken ?? '').trim();
  if (opts.attachToken && token && opts.mode !== 'relay') {
    parsed.searchParams.set('token', token);
  }
  return parsed.toString();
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

/**
 * Google-Docs-style Operational Transformation (OT) & live multi-cursor helpers for MetroDeck's
 * realtime collaborative prompt composer.
 *
 * All offsets are UTF-16 code-unit indices matching JavaScript `String`, `<textarea>.selectionStart`,
 * `<textarea>.selectionEnd`, and the Rust server's `utf16_len` / `utf16_offset_to_byte_index`.
 */

import type { CollabDraftAck, CollabDraftState, CollabTextOp } from '@/types/protocol';

interface ElemDelete {
  kind: 'delete';
  index: number;
  len: number;
}

interface ElemInsert {
  kind: 'insert';
  index: number;
  text: string;
}

type ElemOp = ElemDelete | ElemInsert;

function isHighSurrogate(code: number): boolean {
  return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
  return code >= 0xdc00 && code <= 0xdfff;
}

/**
 * Computes the minimal single-splice UTF-16 operation turning `prevText` into `nextText`,
 * never splitting UTF-16 surrogate pairs so indices match Rust `char`-boundary diffs.
 */
export function computeTextOp(
  prevText: string,
  nextText: string,
  baseVersion: number,
  clientOpId?: number | null
): CollabTextOp | null {
  if (prevText === nextText) return null;

  let prefix = 0;
  const minLen = Math.min(prevText.length, nextText.length);
  while (prefix < minLen && prevText.charCodeAt(prefix) === nextText.charCodeAt(prefix)) {
    prefix += 1;
  }
  // Never split a UTF-16 surrogate pair at the prefix boundary
  if (
    prefix > 0 &&
    isHighSurrogate(prevText.charCodeAt(prefix - 1)) &&
    ((prefix < prevText.length && isLowSurrogate(prevText.charCodeAt(prefix))) ||
      (prefix < nextText.length && isLowSurrogate(nextText.charCodeAt(prefix))))
  ) {
    prefix -= 1;
  }

  let prevEnd = prevText.length;
  let nextEnd = nextText.length;
  while (
    prevEnd > prefix &&
    nextEnd > prefix &&
    prevText.charCodeAt(prevEnd - 1) === nextText.charCodeAt(nextEnd - 1)
  ) {
    prevEnd -= 1;
    nextEnd -= 1;
  }
  // Never split a UTF-16 surrogate pair at the suffix boundary
  if (
    prevEnd < prevText.length &&
    isLowSurrogate(prevText.charCodeAt(prevEnd)) &&
    ((prevEnd > prefix && isHighSurrogate(prevText.charCodeAt(prevEnd - 1))) ||
      (nextEnd > prefix && isHighSurrogate(nextText.charCodeAt(nextEnd - 1))))
  ) {
    prevEnd += 1;
    nextEnd += 1;
  }

  const op: CollabTextOp = {
    base_version: baseVersion,
    index: prefix,
    delete_count: Math.max(0, prevEnd - prefix),
    insert: nextText.slice(prefix, nextEnd),
  };
  if (typeof clientOpId === 'number') {
    op.client_op_id = clientOpId;
  }
  return op;
}

export function applyTextOp(text: string, op: CollabTextOp): string {
  const start = Math.max(0, Math.min(text.length, Math.floor(op.index)));
  const del = Math.max(0, Math.floor(op.delete_count || 0));
  const end = Math.min(text.length, start + del);
  return text.slice(0, start) + (op.insert || '') + text.slice(end);
}

export function applyTextOps(text: string, ops: ReadonlyArray<CollabTextOp>): string {
  let cur = text;
  for (const op of ops) {
    cur = applyTextOp(cur, op);
  }
  return cur;
}

export const MAX_OT_TRANSFORMED_OPS = 1024;
const MAX_OT_TRANSFORM_STEPS = 32_768;
const MAX_REMOTE_OPS_FOR_OT = 256;

function opToElems(op: CollabTextOp): ElemOp[] {
  const out: ElemOp[] = [];
  const idx = Number.isFinite(op.index) ? Math.max(0, Math.floor(op.index)) : 0;
  const del = Number.isFinite(op.delete_count) ? Math.max(0, Math.floor(op.delete_count)) : 0;
  const ins = typeof op.insert === 'string' ? op.insert : '';
  if (del > 0) {
    out.push({ kind: 'delete', index: idx, len: del });
  }
  if (ins.length > 0) {
    out.push({ kind: 'insert', index: idx, text: ins });
  }
  return out;
}

function opsToElems(ops: ReadonlyArray<CollabTextOp>): ElemOp[] {
  const out: ElemOp[] = [];
  for (const op of ops) {
    out.push(...opToElems(op));
  }
  return out;
}

function elemsToOps(
  elems: ReadonlyArray<ElemOp>,
  baseVersion: number,
  clientOpId?: number | null
): CollabTextOp[] {
  const out: CollabTextOp[] = [];
  for (const elem of elems) {
    if (elem.kind === 'delete') {
      if (elem.len <= 0) continue;
      const op: CollabTextOp = {
        base_version: baseVersion,
        index: elem.index,
        delete_count: elem.len,
        insert: '',
      };
      if (typeof clientOpId === 'number') op.client_op_id = clientOpId;
      out.push(op);
    } else if (elem.text.length > 0) {
      const last = out[out.length - 1];
      if (last && last.insert.length === 0 && last.index === elem.index) {
        last.insert = elem.text;
        continue;
      }
      const op: CollabTextOp = {
        base_version: baseVersion,
        index: elem.index,
        delete_count: 0,
        insert: elem.text,
      };
      if (typeof clientOpId === 'number') op.client_op_id = clientOpId;
      out.push(op);
    }
  }
  return out;
}

function transformElemPair(
  a: ElemOp,
  b: ElemOp,
  aWinsTie: boolean
): { aPrime: ElemOp[]; bPrime: ElemOp[] } {
  if (a.kind === 'insert' && b.kind === 'insert') {
    if (a.index < b.index || (a.index === b.index && aWinsTie)) {
      return {
        aPrime: [{ kind: 'insert', index: a.index, text: a.text }],
        bPrime: [{ kind: 'insert', index: b.index + a.text.length, text: b.text }],
      };
    }
    return {
      aPrime: [{ kind: 'insert', index: a.index + b.text.length, text: a.text }],
      bPrime: [{ kind: 'insert', index: b.index, text: b.text }],
    };
  }

  if (a.kind === 'insert' && b.kind === 'delete') {
    const bEnd = b.index + b.len;
    if (a.index <= b.index) {
      return {
        aPrime: [{ kind: 'insert', index: a.index, text: a.text }],
        bPrime: [{ kind: 'delete', index: b.index + a.text.length, len: b.len }],
      };
    }
    if (a.index >= bEnd) {
      return {
        aPrime: [{ kind: 'insert', index: a.index - b.len, text: a.text }],
        bPrime: [{ kind: 'delete', index: b.index, len: b.len }],
      };
    }
    const leftLen = a.index - b.index;
    const rightLen = bEnd - a.index;
    const bOut: ElemOp[] = [];
    if (leftLen > 0) {
      bOut.push({ kind: 'delete', index: b.index, len: leftLen });
    }
    if (rightLen > 0) {
      bOut.push({ kind: 'delete', index: b.index + a.text.length, len: rightLen });
    }
    return {
      aPrime: [{ kind: 'insert', index: b.index, text: a.text }],
      bPrime: bOut,
    };
  }

  if (a.kind === 'delete' && b.kind === 'insert') {
    const swapped = transformElemPair(b, a, !aWinsTie);
    return { aPrime: swapped.bPrime, bPrime: swapped.aPrime };
  }

  // delete vs delete
  const da = a as ElemDelete;
  const db = b as ElemDelete;
  const aEnd = da.index + da.len;
  const bEnd = db.index + db.len;
  const ovStart = Math.max(da.index, db.index);
  const ovEnd = Math.min(aEnd, bEnd);
  const ovLen = Math.max(0, ovEnd - ovStart);

  const newDa = da.len - ovLen;
  const newIa = da.index <= db.index ? da.index : db.index + Math.max(0, da.index - bEnd);
  const newDb = db.len - ovLen;
  const newIb = db.index <= da.index ? db.index : da.index + Math.max(0, db.index - aEnd);

  return {
    aPrime: newDa > 0 ? [{ kind: 'delete', index: newIa, len: newDa }] : [],
    bPrime: newDb > 0 ? [{ kind: 'delete', index: newIb, len: newDb }] : [],
  };
}

interface TransformBudget {
  steps: number;
  overflow: boolean;
}

function transformElemLists(
  asList: ReadonlyArray<ElemOp>,
  bsList: ReadonlyArray<ElemOp>,
  aWinsTie: boolean,
  budget: TransformBudget = { steps: 0, overflow: false },
  depth = 0
): { aPrime: ElemOp[]; bPrime: ElemOp[] } {
  if (budget.overflow || depth > 64) {
    budget.overflow = true;
    return { aPrime: [], bPrime: [] };
  }
  if (asList.length > MAX_OT_TRANSFORMED_OPS || bsList.length > MAX_OT_TRANSFORMED_OPS) {
    budget.overflow = true;
    return { aPrime: [], bPrime: [] };
  }
  if (asList.length === 0) return { aPrime: [], bPrime: [...bsList] };
  if (bsList.length === 0) return { aPrime: [...asList], bPrime: [] };
  if (asList.length === 1 && bsList.length === 1) {
    budget.steps += 1;
    if (budget.steps > MAX_OT_TRANSFORM_STEPS) {
      budget.overflow = true;
      return { aPrime: [], bPrime: [] };
    }
    return transformElemPair(asList[0], bsList[0], aWinsTie);
  }
  if (bsList.length > 1) {
    let curAs: ElemOp[] = [...asList];
    const outBs: ElemOp[] = [];
    for (const b of bsList) {
      const res = transformElemLists(curAs, [b], aWinsTie, budget, depth + 1);
      if (budget.overflow) return { aPrime: [], bPrime: [] };
      curAs = res.aPrime;
      outBs.push(...res.bPrime);
      if (curAs.length > MAX_OT_TRANSFORMED_OPS || outBs.length > MAX_OT_TRANSFORMED_OPS) {
        budget.overflow = true;
        return { aPrime: [], bPrime: [] };
      }
    }
    return { aPrime: curAs, bPrime: outBs };
  }
  let curBs: ElemOp[] = [...bsList];
  const outAs: ElemOp[] = [];
  for (const a of asList) {
    const res = transformElemLists([a], curBs, aWinsTie, budget, depth + 1);
    if (budget.overflow) return { aPrime: [], bPrime: [] };
    outAs.push(...res.aPrime);
    curBs = res.bPrime;
    if (outAs.length > MAX_OT_TRANSFORMED_OPS || curBs.length > MAX_OT_TRANSFORMED_OPS) {
      budget.overflow = true;
      return { aPrime: [], bPrime: [] };
    }
  }
  return { aPrime: outAs, bPrime: curBs };
}

/**
 * Transforms two concurrent op lists `asOps` and `bsOps` authored against the same base state,
 * satisfying TP1: `applyTextOps(applyTextOps(s, asOps), bPrime) === applyTextOps(applyTextOps(s, bsOps), aPrime)`.
 *
 * Enforces strict op-count and step budgets (`MAX_OT_TRANSFORMED_OPS = 1024`) to prevent
 * adversarial $O(K^2)$ renderer freeze DoS; sets `overflow: true` when budgets are exceeded so
 * callers can fall back cleanly to snapshot convergence.
 */
export function transformOpLists(
  asOps: ReadonlyArray<CollabTextOp>,
  bsOps: ReadonlyArray<CollabTextOp>,
  aWinsTie: boolean,
  nextBaseVersion = 0,
  aClientOpId?: number | null
): { aPrime: CollabTextOp[]; bPrime: CollabTextOp[]; overflow?: boolean } {
  const budget: TransformBudget = { steps: 0, overflow: false };
  const { aPrime, bPrime } = transformElemLists(
    opsToElems(asOps),
    opsToElems(bsOps),
    aWinsTie,
    budget
  );
  if (budget.overflow) {
    return { aPrime: [], bPrime: [], overflow: true };
  }
  return {
    aPrime: elemsToOps(aPrime, nextBaseVersion, aClientOpId),
    bPrime: elemsToOps(bPrime, nextBaseVersion),
    overflow: false,
  };
}

/**
 * Transforms a single UTF-16 caret offset through an edit op.
 * When `biasAfterInsertAtPos` is `false` (default for remote edits), an insertion at the exact
 * caret position keeps the caret before the inserted text (Google Docs behavior).
 */
export function transformCursorPos(
  pos: number,
  op: CollabTextOp,
  biasAfterInsertAtPos = false
): number {
  let p = Math.max(0, Math.floor(pos));
  const opIndex = Number.isFinite(op.index) ? Math.max(0, Math.floor(op.index)) : 0;
  const opDel = Number.isFinite(op.delete_count) ? Math.max(0, Math.floor(op.delete_count)) : 0;
  const opInsLen = typeof op.insert === 'string' ? op.insert.length : 0;
  if (opDel > 0) {
    const delStart = opIndex;
    const delEnd = opIndex + opDel;
    if (p >= delEnd) {
      p -= opDel;
    } else if (p > delStart) {
      p = delStart;
    }
  }
  if (opInsLen > 0 && (opIndex < p || (biasAfterInsertAtPos && opIndex === p))) {
    p += opInsLen;
  }
  return Math.max(0, p);
}

export function transformCursorRange(
  start: number,
  end: number,
  ops: ReadonlyArray<CollabTextOp>,
  maxLen: number,
  biasAfterInsertAtPos = false
): { start: number; end: number } {
  let s = start;
  let e = end;
  for (const op of ops) {
    s = transformCursorPos(s, op, biasAfterInsertAtPos);
    e = transformCursorPos(e, op, biasAfterInsertAtPos);
  }
  return {
    start: Math.max(0, Math.min(maxLen, s)),
    end: Math.max(0, Math.min(maxLen, e)),
  };
}

const LEGACY_ACK_TIMEOUT_MS = 350;

export type PeerCursorIdlePhase = 'active' | 'fading' | 'hidden';

export const DEFAULT_PEER_CURSOR_FADE_MS = 6_000;
export const DEFAULT_PEER_CURSOR_HIDE_MS = 12_000;

/**
 * Computes the visibility phase of a remote collaborator's cursor based on how long they have
 * been idle since their last cursor move, selection change, or keystroke.
 */
export function computePeerCursorIdlePhase(
  lastActiveMs: number,
  nowMs: number,
  opts?: { fadeAfterMs?: number; hideAfterMs?: number }
): PeerCursorIdlePhase {
  const fadeAfterMs = opts?.fadeAfterMs ?? DEFAULT_PEER_CURSOR_FADE_MS;
  const hideAfterMs = opts?.hideAfterMs ?? DEFAULT_PEER_CURSOR_HIDE_MS;
  const idleMs = Math.max(0, nowMs - lastActiveMs);
  if (idleMs >= hideAfterMs) return 'hidden';
  if (idleMs >= fadeAfterMs) return 'fading';
  return 'active';
}

/**
 * Client-side Google Docs (Jupiter) OT state machine for a single session prompt draft.
 * Ensures concurrent typing across Mac, Windows, and Android converges cleanly without
 * overwriting each other's edits or jumping local cursors.
 */
export class CollabDraftOtSession {
  serverVersion = 0;
  syncedText = '';
  localText = '';
  inFlight: CollabTextOp | null = null;
  inFlightSentAt = 0;
  pendingOps: CollabTextOp[] = [];
  private nextClientOpId = 1;
  private selfClientId: string;
  private hasReceivedServerAck = false;

  constructor(selfClientId: string, initialText = '') {
    this.selfClientId = selfClientId;
    this.syncedText = initialText;
    this.localText = initialText;
  }

  setSelfClientId(clientId: string): void {
    this.selfClientId = clientId;
  }

  /**
   * Mark that the connected collab hub supports authoritative `draft_ack` frames so we never
   * trigger the legacy pre-OT 350ms fallback timeout while a real op is simply in flight on TCP.
   */
  markServerSupportsAck(supported = true): void {
    this.hasReceivedServerAck = supported;
  }

  resetTransportState(localText: string): void {
    this.serverVersion = 0;
    this.syncedText = '';
    this.localText = localText;
    this.inFlight = null;
    this.inFlightSentAt = 0;
    this.pendingOps = [];
  }

  /**
   * Align local text when switching sessions or loading from local cache while disconnected.
   * Never assumes the server already holds `text` when `serverVersion === 0` (`syncedText` only
   * advances from authoritative `hydrateFromSnapshot`, `handleAck`, or `handleRemoteBroadcast`).
   */
  syncLocalOnly(text: string): void {
    this.localText = text;
  }

  /**
   * Hydrate from an authoritative `RoomSnapshot` draft when joining a room.
   * Accepts lower snapshot versions too when idle (e.g. after room eviction or hub restart)
   * so a stale higher client version can never block future edits from peer devices.
   */
  hydrateFromSnapshot(draft: { text: string; version: number }): {
    nextLocalText: string;
    changed: boolean;
  } {
    if (this.inFlight || this.pendingOps.length > 0) {
      return { nextLocalText: this.localText, changed: false };
    }
    const changed = draft.text !== this.localText;
    this.serverVersion = draft.version;
    this.syncedText = draft.text;
    this.localText = draft.text;
    return { nextLocalText: this.localText, changed };
  }

  /**
   * Record a local edit from the user's `<textarea>` and return an op to transmit if the channel
   * is clear (or buffer in `pendingOps` while one op is in flight).
   */
  applyLocalEdit(
    nextLocalText: string,
    nowMs = Date.now()
  ): { opToSend: CollabTextOp | null; appliedLocalOps: CollabTextOp[] } {
    const diff = computeTextOp(this.localText, nextLocalText, this.serverVersion);
    if (!diff) {
      return { opToSend: null, appliedLocalOps: [] };
    }
    this.localText = nextLocalText;

    // Never fabricate a local version bump inside `applyLocalEdit`: if a connection's very first
    // `draft_ack` takes >350ms, sending a second op at a fabricated version while op 1 is still
    // in flight causes the server to OT-merge both copies and jumble words. Legacy pre-OT daemons
    // are handled exclusively by the explicit `flushUnackedTimeout` fallback timer.
    if (!this.inFlight) {
      // Compute clean op from syncedText -> localText so any buffered pending ops coalesce
      const opToSend = computeTextOp(
        this.syncedText,
        this.localText,
        this.serverVersion,
        this.nextClientOpId++
      );
      this.pendingOps = [];
      if (opToSend) {
        this.inFlight = opToSend;
        this.inFlightSentAt = nowMs;
      }
      return { opToSend, appliedLocalOps: [diff] };
    }

    this.pendingOps.push(diff);
    return { opToSend: null, appliedLocalOps: [diff] };
  }

  /**
   * Flush buffered `pendingOps` ONLY when talking to an older pre-OT daemon that does not emit
   * `draft_ack`. On modern OT hubs (`hasReceivedServerAck === true`), TCP WebSocket guarantees
   * ordered delivery of the in-flight op and its `draft_ack`, so retransmitting on a short timer
   * would double characters when RTT exceeds the timer.
   */
  flushUnackedTimeout(nowMs = Date.now()): CollabTextOp | null {
    if (!this.inFlight || this.hasReceivedServerAck) return null;
    if (nowMs - this.inFlightSentAt < LEGACY_ACK_TIMEOUT_MS) return null;

    this.syncedText = applyTextOp(this.syncedText, this.inFlight);
    this.serverVersion += 1;
    this.inFlight = null;
    this.inFlightSentAt = 0;

    if (this.pendingOps.length === 0) {
      return null;
    }
    const opToSend = computeTextOp(
      this.syncedText,
      this.localText,
      this.serverVersion,
      this.nextClientOpId++
    );
    this.pendingOps = [];
    if (opToSend) {
      this.inFlight = opToSend;
      this.inFlightSentAt = nowMs;
    }
    return opToSend;
  }

  /**
   * Handle authoritative `DraftAck` from the server for our own in-flight op, and flush any
   * locally buffered `pendingOps` immediately.
   */
  handleAck(
    ack: Pick<CollabDraftAck, 'version' | 'client_op_id' | 'text' | 'ops'>,
    nowMs = Date.now()
  ): {
    nextOpToSend: CollabTextOp | null;
    reconciledText: string | null;
    reconciledOps: CollabTextOp[];
  } {
    this.hasReceivedServerAck = true;
    if (
      this.inFlight &&
      (ack.client_op_id == null || this.inFlight.client_op_id === ack.client_op_id)
    ) {
      // Adopt exact authoritative server version (never Math.max, so optimistic/stale client
      // versions always self-heal downward to match the hub).
      const prevLocal = this.localText;
      this.serverVersion = ack.version;
      this.syncedText = ack.text;
      this.inFlight = null;
      this.inFlightSentAt = 0;

      if (this.pendingOps.length > 0) {
        const expectedLocal = applyTextOps(this.syncedText, this.pendingOps);
        const reconciled = expectedLocal !== prevLocal ? expectedLocal : null;
        const reconciledOp = reconciled
          ? computeTextOp(prevLocal, reconciled, this.serverVersion)
          : null;
        this.localText = expectedLocal;
        const nextOp = computeTextOp(
          this.syncedText,
          this.localText,
          this.serverVersion,
          this.nextClientOpId++
        );
        this.pendingOps = [];
        if (nextOp) {
          this.inFlight = nextOp;
          this.inFlightSentAt = nowMs;
        }
        return {
          nextOpToSend: nextOp,
          reconciledText: reconciled,
          reconciledOps: reconciledOp ? [reconciledOp] : [],
        };
      }

      if (prevLocal !== ack.text) {
        const reconciledOp = computeTextOp(prevLocal, ack.text, this.serverVersion);
        this.localText = ack.text;
        return {
          nextOpToSend: null,
          reconciledText: ack.text,
          reconciledOps: reconciledOp ? [reconciledOp] : [],
        };
      }
      return { nextOpToSend: null, reconciledText: null, reconciledOps: [] };
    }

    this.serverVersion = ack.version;
    return { nextOpToSend: null, reconciledText: null, reconciledOps: [] };
  }

  /**
   * Merge an incoming `DraftBroadcast` from another device into our local document via OT,
   * preserving any in-flight or pending local keystrokes and returning the exact ops applied to
   * our local buffer so the local caret transforms cleanly.
   */
  handleRemoteBroadcast(
    incoming: Pick<
      CollabDraftState,
      'text' | 'version' | 'ops' | 'cursor_start' | 'cursor_end' | 'updated_by'
    >
  ): {
    nextLocalText: string;
    remoteOpsAppliedToLocal: CollabTextOp[];
    changed: boolean;
    remoteCursorStart: number | null;
    remoteCursorEnd: number | null;
  } {
    if (
      incoming.version === this.serverVersion &&
      (this.inFlight !== null || this.pendingOps.length > 0 || incoming.text === this.localText)
    ) {
      return {
        nextLocalText: this.localText,
        remoteOpsAppliedToLocal: [],
        changed: false,
        remoteCursorStart: incoming.cursor_start ?? null,
        remoteCursorEnd: incoming.cursor_end ?? null,
      };
    }

    // WebSocket over TCP is strictly ordered, so a broadcast with `version < this.serverVersion`
    // means the server room was recreated/evicted or our client optimistically bumped ahead of
    // the hub. Resync cleanly to the hub's authoritative version instead of permanently dropping
    // edits from the peer device!
    if (incoming.version < this.serverVersion) {
      const prevLocal = this.localText;
      this.syncedText = incoming.text;
      this.serverVersion = incoming.version;

      let nextLocalText = incoming.text;
      if (this.inFlight || this.pendingOps.length > 0) {
        const localUnsentOps: CollabTextOp[] = [];
        if (this.inFlight) localUnsentOps.push(this.inFlight);
        if (this.pendingOps.length > 0) localUnsentOps.push(...this.pendingOps);
        nextLocalText = applyTextOps(incoming.text, localUnsentOps);
      }
      const resyncOp = computeTextOp(prevLocal, nextLocalText, incoming.version);
      const changed = nextLocalText !== prevLocal;
      this.localText = nextLocalText;

      const maxLen = this.localText.length;
      const remoteCs =
        typeof incoming.cursor_start === 'number'
          ? Math.max(0, Math.min(maxLen, incoming.cursor_start))
          : null;
      const remoteCe =
        typeof incoming.cursor_end === 'number'
          ? Math.max(0, Math.min(maxLen, incoming.cursor_end))
          : remoteCs;
      return {
        nextLocalText,
        remoteOpsAppliedToLocal: resyncOp ? [resyncOp] : [],
        changed,
        remoteCursorStart: remoteCs,
        remoteCursorEnd: remoteCe,
      };
    }

    const remoteOps: CollabTextOp[] =
      incoming.ops && incoming.ops.length > 0 && incoming.ops.length <= MAX_REMOTE_OPS_FOR_OT
        ? incoming.ops
        : (() => {
            const diff = computeTextOp(this.syncedText, incoming.text, this.serverVersion);
            return diff ? [diff] : [];
          })();

    this.syncedText = incoming.text;
    this.serverVersion = incoming.version;

    const aWinsTie = this.selfClientId < incoming.updated_by.client_id;
    let curRemote: CollabTextOp[] = remoteOps;
    let remoteCs = typeof incoming.cursor_start === 'number' ? incoming.cursor_start : null;
    let remoteCe =
      typeof incoming.cursor_end === 'number'
        ? incoming.cursor_end
        : remoteCs;
    let otOverflow = false;

    if (this.inFlight) {
      const clientOpId = this.inFlight.client_op_id;
      const { aPrime, bPrime, overflow } = transformOpLists(
        [this.inFlight],
        curRemote,
        aWinsTie,
        this.serverVersion,
        clientOpId
      );
      if (overflow) {
        otOverflow = true;
      } else {
        if (remoteCs !== null) {
          const transformed = transformCursorRange(
            remoteCs,
            remoteCe ?? remoteCs,
            aPrime,
            Number.MAX_SAFE_INTEGER,
            false
          );
          remoteCs = transformed.start;
          remoteCe = transformed.end;
        }
        if (aPrime.length === 1) {
          this.inFlight = aPrime[0];
        } else if (aPrime.length === 0) {
          // Keep tracking the client_op_id as a no-op until the server ack arrives
          this.inFlight = {
            base_version: this.serverVersion,
            index: 0,
            delete_count: 0,
            insert: '',
            client_op_id: clientOpId,
          };
        } else {
          this.inFlight = aPrime[0];
          this.pendingOps = [...aPrime.slice(1), ...this.pendingOps];
        }
        curRemote = bPrime;
      }
    }

    if (!otOverflow && this.pendingOps.length > 0) {
      const { aPrime, bPrime, overflow } = transformOpLists(
        this.pendingOps,
        curRemote,
        aWinsTie,
        this.serverVersion
      );
      if (overflow) {
        otOverflow = true;
      } else {
        if (remoteCs !== null) {
          const transformed = transformCursorRange(
            remoteCs,
            remoteCe ?? remoteCs,
            aPrime,
            Number.MAX_SAFE_INTEGER,
            false
          );
          remoteCs = transformed.start;
          remoteCe = transformed.end;
        }
        this.pendingOps = aPrime;
        curRemote = bPrime;
      }
    }

    if (otOverflow) {
      // Defensive snapshot convergence fallback when transformed op count exceeds safety cap.
      const prevLocal = this.localText;
      this.inFlight = null;
      this.inFlightSentAt = 0;
      this.pendingOps = [];
      this.localText = incoming.text;
      const snapOp = computeTextOp(prevLocal, incoming.text, this.serverVersion);
      const maxLen = this.localText.length;
      if (remoteCs !== null) {
        remoteCs = Math.max(0, Math.min(maxLen, remoteCs));
        remoteCe = Math.max(0, Math.min(maxLen, remoteCe ?? remoteCs));
      }
      return {
        nextLocalText: incoming.text,
        remoteOpsAppliedToLocal: snapOp ? [snapOp] : [],
        changed: incoming.text !== prevLocal,
        remoteCursorStart: remoteCs,
        remoteCursorEnd: remoteCe,
      };
    }

    let nextLocalText = applyTextOps(this.localText, curRemote);
    if (!this.inFlight && this.pendingOps.length === 0 && nextLocalText !== incoming.text) {
      // Exact convergence guard when no local edits are unacknowledged
      nextLocalText = incoming.text;
    }

    const changed = nextLocalText !== this.localText;
    this.localText = nextLocalText;

    const maxLen = this.localText.length;
    if (remoteCs !== null) {
      remoteCs = Math.max(0, Math.min(maxLen, remoteCs));
      remoteCe = Math.max(0, Math.min(maxLen, remoteCe ?? remoteCs));
    }

    return {
      nextLocalText,
      remoteOpsAppliedToLocal: curRemote,
      changed,
      remoteCursorStart: remoteCs,
      remoteCursorEnd: remoteCe,
    };
  }

  handleClear(version: number): void {
    this.serverVersion = Math.max(this.serverVersion, version);
    this.syncedText = '';
    this.localText = '';
    this.inFlight = null;
    this.inFlightSentAt = 0;
    this.pendingOps = [];
  }
}

export interface CollaboratorColorToken {
  caret: string;
  tagBg: string;
  tagText: string;
  selectionBg: string;
}

const COLLABORATOR_PALETTE: ReadonlyArray<CollaboratorColorToken> = [
  {
    caret: '#38bdf8',
    tagBg: '#0284c7',
    tagText: '#f8fafc',
    selectionBg: 'rgba(56, 189, 248, 0.11)',
  },
  {
    caret: '#a78bfa',
    tagBg: '#7c3aed',
    tagText: '#f8fafc',
    selectionBg: 'rgba(167, 139, 250, 0.11)',
  },
  {
    caret: '#34d399',
    tagBg: '#059669',
    tagText: '#f8fafc',
    selectionBg: 'rgba(52, 211, 153, 0.11)',
  },
  {
    caret: '#fbbf24',
    tagBg: '#d97706',
    tagText: '#ffffff',
    selectionBg: 'rgba(251, 191, 36, 0.11)',
  },
  {
    caret: '#fb7185',
    tagBg: '#e11d48',
    tagText: '#fff1f2',
    selectionBg: 'rgba(251, 113, 133, 0.11)',
  },
  {
    caret: '#60a5fa',
    tagBg: '#2563eb',
    tagText: '#f8fafc',
    selectionBg: 'rgba(96, 165, 250, 0.11)',
  },
];

/**
 * Deterministic high-contrast collaborator cursor palette keyed by `client_id`.
 */
export function assignCollaboratorColor(clientId: string): CollaboratorColorToken {
  let hash = 2166136261;
  for (let i = 0; i < clientId.length; i += 1) {
    hash ^= clientId.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const idx = Math.abs(hash) % COLLABORATOR_PALETTE.length;
  return COLLABORATOR_PALETTE[idx];
}

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  applyTextOp,
  applyTextOps,
  assignCollaboratorColor,
  CollabDraftOtSession,
  computePeerCursorIdlePhase,
  computeTextOp,
  transformCursorPos,
  transformCursorRange,
  transformOpLists,
} from '../src/utils/collabTextOt.ts';
import type { CollabActor, CollabDraftAck, CollabDraftState, CollabTextOp } from '../src/types/protocol.ts';

function makeActor(clientId: string, deviceName: string, userId = 'google:alex'): CollabActor {
  return {
    user_id: userId,
    client_id: clientId,
    display_name: 'Alex',
    email: 'alex@example.com',
    device_name: deviceName,
    platform: 'desktop',
    role: 'owner',
  };
}

test('computeTextOp and applyTextOp round-trip ASCII, Unicode, and UTF-16 surrogate pairs', () => {
  const cases: Array<[string, string]> = [
    ['', 'Hello world'],
    ['Hello world', ''],
    ['Hello world', 'Hello beautiful world'],
    ['Hello beautiful world', 'Hello world'],
    ['a😀bcdef', 'a😀XYZef'],
    ['line 1\nline 2', 'line 1\nmiddle\nline 2'],
    ['same', 'same'],
  ];

  for (const [prev, next] of cases) {
    const op = computeTextOp(prev, next, 3, 7);
    if (prev === next) {
      assert.equal(op, null);
    } else {
      assert.ok(op);
      assert.equal(op.base_version, 3);
      assert.equal(op.client_op_id, 7);
      assert.equal(applyTextOp(prev, op), next);
    }
  }
});

test('transformOpLists satisfies TP1 convergence across insert/delete/overlap combinations', () => {
  const base = 'abcdefghij';
  const ops: CollabTextOp[] = [
    { base_version: 1, index: 0, delete_count: 0, insert: 'PRE_' },
    { base_version: 1, index: 5, delete_count: 0, insert: 'MID' },
    { base_version: 1, index: 5, delete_count: 0, insert: 'ALT' },
    { base_version: 1, index: 10, delete_count: 0, insert: '_SUF' },
    { base_version: 1, index: 2, delete_count: 5, insert: '' },
    { base_version: 1, index: 4, delete_count: 4, insert: '' },
    { base_version: 1, index: 3, delete_count: 3, insert: 'REP' },
    { base_version: 1, index: 0, delete_count: 10, insert: 'ALL' },
  ];

  for (const a of ops) {
    for (const b of ops) {
      for (const aWinsTie of [true, false]) {
        const { aPrime, bPrime } = transformOpLists([a], [b], aWinsTie, 2);
        const ab = applyTextOps(applyTextOp(base, a), bPrime);
        const ba = applyTextOps(applyTextOp(base, b), aPrime);
        assert.equal(
          ab,
          ba,
          `TP1 violated for a=${JSON.stringify(a)} b=${JSON.stringify(b)} tie=${aWinsTie}`
        );
      }
    }
  }
});

test('transformCursorPos and transformCursorRange shift carets & selections cleanly', () => {
  const insBefore: CollabTextOp = { base_version: 1, index: 0, delete_count: 0, insert: 'Hey ' };
  assert.equal(transformCursorPos(5, insBefore, false), 9);

  const insAtCaret: CollabTextOp = { base_version: 1, index: 5, delete_count: 0, insert: 'abc' };
  assert.equal(transformCursorPos(5, insAtCaret, false), 5);
  assert.equal(transformCursorPos(5, insAtCaret, true), 8);

  const delAcross: CollabTextOp = { base_version: 1, index: 2, delete_count: 4, insert: '' };
  assert.equal(transformCursorPos(1, delAcross, false), 1);
  assert.equal(transformCursorPos(4, delAcross, false), 2);
  assert.equal(transformCursorPos(8, delAcross, false), 4);

  const range = transformCursorRange(3, 9, [insBefore, delAcross], 20, false);
  assert.deepEqual(range, { start: 3, end: 9 });
});

test('CollabDraftOtSession merges concurrent Mac & Windows edits without overwriting or cursor jumps', () => {
  const macActor = makeActor('mac-mbp', 'MacBook Pro');
  const winActor = makeActor('win-pc', 'Windows PC');

  const mac = new CollabDraftOtSession(macActor.client_id, 'Hello');
  const win = new CollabDraftOtSession(winActor.client_id, 'Hello');
  mac.hydrateFromSnapshot({ text: 'Hello', version: 1 });
  win.hydrateFromSnapshot({ text: 'Hello', version: 1 });

  let macCursor = 0;
  let winCursor = 5;

  // Both devices type simultaneously BEFORE either packet reaches the server:
  // Mac prepends "Hey " at 0; Windows appends " world" at 5.
  const macEdit1 = mac.applyLocalEdit('Hey Hello', 1000);
  macCursor = 4;
  assert.ok(macEdit1.opToSend);
  assert.equal(macEdit1.opToSend.base_version, 1);

  const winEdit1 = win.applyLocalEdit('Hello world', 1000);
  winCursor = 11;
  assert.ok(winEdit1.opToSend);
  assert.equal(winEdit1.opToSend.base_version, 1);

  // Mac even types an additional character while its first op is still in flight!
  const macEdit2 = mac.applyLocalEdit('Hey! Hello', 1010);
  macCursor = 5;
  assert.equal(macEdit2.opToSend, null); // buffered in pendingOps until ack

  // Simulated server commits Windows's op first (v2 -> "Hello world")
  const winAckV2: CollabDraftAck = {
    room_id: 'draft:p1:s1',
    project_id: 'p1',
    session_key: 's1',
    version: 2,
    client_op_id: winEdit1.opToSend.client_op_id,
    text: 'Hello world',
    ops: [winEdit1.opToSend],
    cursor_start: 11,
    cursor_end: 11,
  };
  const winBroadcastV2: CollabDraftState = {
    room_id: 'draft:p1:s1',
    project_id: 'p1',
    session_key: 's1',
    text: 'Hello world',
    cursor_start: 11,
    cursor_end: 11,
    version: 2,
    ops: [winEdit1.opToSend],
    updated_by: winActor,
    updated_at: '2026-12-15T20:00:00Z',
  };

  // Windows receives its own v2 ack
  const winAfterAck = win.handleAck(winAckV2, 1020);
  assert.equal(winAfterAck.nextOpToSend, null);
  assert.equal(winAfterAck.reconciledText, null);

  // Mac receives Windows's v2 broadcast WHILE Mac has both inFlight ("Hey ") and pending ("!")
  const macAfterWinV2 = mac.handleRemoteBroadcast(winBroadcastV2);
  assert.equal(macAfterWinV2.changed, true);
  assert.equal(macAfterWinV2.nextLocalText, 'Hey! Hello world');
  // Windows's remote cursor (11) shifts past Mac's local "Hey! " (len 5) -> 16!
  assert.equal(macAfterWinV2.remoteCursorStart, 16);
  // Mac's own caret stays cleanly at 5 (Windows edited after Mac's caret)
  macCursor = transformCursorRange(
    macCursor,
    macCursor,
    macAfterWinV2.remoteOpsAppliedToLocal,
    macAfterWinV2.nextLocalText.length,
    false
  ).start;
  assert.equal(macCursor, 5);

  // Server now commits Mac's first op ("Hey " at 0 -> v3 "Hey Hello world")
  const macOp1Committed: CollabTextOp = {
    base_version: 2,
    index: 0,
    delete_count: 0,
    insert: 'Hey ',
    client_op_id: macEdit1.opToSend.client_op_id,
  };
  const macAckV3 = mac.handleAck(
    {
      version: 3,
      client_op_id: macEdit1.opToSend.client_op_id,
      text: 'Hey Hello world',
      ops: [macOp1Committed],
    },
    1030
  );
  // Mac immediately flushes its buffered "!" edit against v3!
  assert.ok(macAckV3.nextOpToSend);
  assert.equal(macAckV3.nextOpToSend.base_version, 3);
  assert.equal(macAckV3.nextOpToSend.index, 3);
  assert.equal(macAckV3.nextOpToSend.insert, '!');

  // Windows receives Mac's v3 broadcast -> Windows's text becomes "Hey Hello world" & cursor shifts 11 -> 15!
  const winAfterMacV3 = win.handleRemoteBroadcast({
    text: 'Hey Hello world',
    version: 3,
    ops: [macOp1Committed],
    cursor_start: 4,
    cursor_end: 4,
    updated_by: macActor,
  });
  assert.equal(winAfterMacV3.nextLocalText, 'Hey Hello world');
  winCursor = transformCursorRange(
    winCursor,
    winCursor,
    winAfterMacV3.remoteOpsAppliedToLocal,
    winAfterMacV3.nextLocalText.length,
    false
  ).start;
  assert.equal(winCursor, 15);

  // Server commits Mac's flushed "!" op (v4 -> "Hey! Hello world")
  const macOp2Committed: CollabTextOp = { ...macAckV3.nextOpToSend };
  mac.handleAck(
    {
      version: 4,
      client_op_id: macOp2Committed.client_op_id,
      text: 'Hey! Hello world',
      ops: [macOp2Committed],
    },
    1040
  );
  const winAfterMacV4 = win.handleRemoteBroadcast({
    text: 'Hey! Hello world',
    version: 4,
    ops: [macOp2Committed],
    cursor_start: 5,
    cursor_end: 5,
    updated_by: macActor,
  });
  winCursor = transformCursorRange(
    winCursor,
    winCursor,
    winAfterMacV4.remoteOpsAppliedToLocal,
    winAfterMacV4.nextLocalText.length,
    false
  ).start;

  // EXACT CONVERGENCE ON BOTH DEVICES!
  assert.equal(mac.localText, 'Hey! Hello world');
  assert.equal(win.localText, 'Hey! Hello world');
  assert.equal(macCursor, 5);
  assert.equal(winCursor, 16);
  assert.equal(winAfterMacV4.remoteCursorStart, 5);
});

test('CollabDraftOtSession falls back cleanly when talking to a legacy daemon without draft_ack', () => {
  const win = new CollabDraftOtSession('win-pc', '');
  const first = win.applyLocalEdit('a', 1000);
  assert.ok(first.opToSend);
  // Rapid subsequent keystrokes queue in pendingOps while inFlight is waiting for ack
  const second = win.applyLocalEdit('ab', 1050);
  assert.equal(second.opToSend, null);
  const third = win.applyLocalEdit('abc', 1100);
  assert.equal(third.opToSend, null);

  // Before timeout (350ms), flushUnackedTimeout does nothing
  assert.equal(win.flushUnackedTimeout(1200), null);

  // Once the 350ms ack fallback timer fires on an older daemon without draft_ack, pendingOps
  // flush automatically without requiring another keystroke!
  const flushed = win.flushUnackedTimeout(1400);
  assert.ok(flushed);
  assert.equal(applyTextOp('a', flushed), 'abc');
});

test('CollabDraftOtSession reconciles equal-version remote broadcast when idle and local text differs', () => {
  const mac = new CollabDraftOtSession('mac-mbp', '');
  mac.handleClear(1);
  const res = mac.handleRemoteBroadcast({
    text: 'Typed on Desktop PC',
    version: 1,
    ops: [{ base_version: 0, index: 0, delete_count: 0, insert: 'Typed on Desktop PC' }],
    cursor_start: 19,
    cursor_end: 19,
    updated_by: makeActor('win-pc', 'Windows PC'),
  });
  assert.equal(res.changed, true);
  assert.equal(res.nextLocalText, 'Typed on Desktop PC');
  assert.equal(res.remoteCursorStart, 19);
});

test('assignCollaboratorColor is deterministic and returns valid translucent selection tokens', () => {
  const a1 = assignCollaboratorColor('mac-mbp-123');
  const a2 = assignCollaboratorColor('mac-mbp-123');
  assert.deepEqual(a1, a2);
  assert.ok(a1.caret.startsWith('#'));
  assert.ok(a1.tagBg.startsWith('#'));
  assert.ok(a1.selectionBg.startsWith('rgba('));
  assert.ok(a1.selectionBg.includes('0.11'));
});

test('computePeerCursorIdlePhase transitions active -> fading -> hidden as peer idles', () => {
  assert.equal(computePeerCursorIdlePhase(10_000, 10_000), 'active');
  assert.equal(computePeerCursorIdlePhase(10_000, 15_999), 'active');
  assert.equal(computePeerCursorIdlePhase(10_000, 16_000), 'fading');
  assert.equal(computePeerCursorIdlePhase(10_000, 21_999), 'fading');
  assert.equal(computePeerCursorIdlePhase(10_000, 22_000), 'hidden');
  assert.equal(computePeerCursorIdlePhase(10_000, 90_000), 'hidden');
  // Future/clock-skewed timestamp stays active
  assert.equal(computePeerCursorIdlePhase(20_000, 19_000), 'active');
});

test('CollabDraftOtSession resyncs downward when hub room resets so Mac -> Windows never drops text', () => {
  const macActor = makeActor('mac-mbp', 'MacBook Pro');
  const win = new CollabDraftOtSession('win-pc', '');

  // Windows previously reached serverVersion=12 before the room was evicted or hub restarted.
  win.hydrateFromSnapshot({ text: 'old draft', version: 12 });
  assert.equal(win.serverVersion, 12);

  // Mac starts fresh on the recreated hub room (v1, v2) and broadcasts to Windows.
  const b1 = win.handleRemoteBroadcast({
    text: 'Hello',
    version: 1,
    ops: [{ base_version: 0, index: 0, delete_count: 0, insert: 'Hello' }],
    cursor_start: 5,
    cursor_end: 5,
    updated_by: macActor,
  });
  assert.equal(b1.changed, true);
  assert.equal(b1.nextLocalText, 'Hello');
  assert.equal(win.serverVersion, 1);
  assert.equal(b1.remoteCursorStart, 5);

  const b2 = win.handleRemoteBroadcast({
    text: 'Hello from Mac',
    version: 2,
    ops: [{ base_version: 1, index: 5, delete_count: 0, insert: ' from Mac' }],
    cursor_start: 14,
    cursor_end: 14,
    updated_by: macActor,
  });
  assert.equal(b2.changed, true);
  assert.equal(b2.nextLocalText, 'Hello from Mac');
  assert.equal(win.serverVersion, 2);
});

test('CollabDraftOtSession handleAck and hydrateFromSnapshot adopt authoritative lower server version', () => {
  const win = new CollabDraftOtSession('win-pc', '');
  win.hydrateFromSnapshot({ text: 'stale', version: 10 });
  assert.equal(win.serverVersion, 10);

  // Authoritative RoomSnapshot at v2 heals version downward
  const snap = win.hydrateFromSnapshot({ text: 'fresh', version: 2 });
  assert.equal(snap.changed, true);
  assert.equal(snap.nextLocalText, 'fresh');
  assert.equal(win.serverVersion, 2);

  // Even if client somehow drifted to v9, an authoritative DraftAck at v3 resets to v3
  win.serverVersion = 9;
  const edit = win.applyLocalEdit('fresh!', 1000);
  assert.ok(edit.opToSend);
  win.handleAck(
    {
      version: 3,
      client_op_id: edit.opToSend.client_op_id,
      text: 'fresh!',
      ops: [{ base_version: 2, index: 5, delete_count: 0, insert: '!' }],
    },
    1020
  );
  assert.equal(win.serverVersion, 3);
});

test('CollabDraftOtSession does not retransmit or double words when RTT exceeds 350ms on modern ack hub', () => {
  const desktop = new CollabDraftOtSession('win-pc', '');
  let serverText = '';
  let serverVersion = 0;

  // First op establishes that the hub emits authoritative DraftAcks.
  const e1 = desktop.applyLocalEdit('N', 1000);
  assert.ok(e1.opToSend);
  serverText = applyTextOp(serverText, e1.opToSend);
  serverVersion += 1;
  desktop.handleAck(
    {
      version: serverVersion,
      client_op_id: e1.opToSend.client_op_id,
      text: serverText,
      ops: [e1.opToSend],
    },
    1020
  );

  // User types a full sentence rapidly while an ack takes 700ms (> LEGACY_ACK_TIMEOUT_MS).
  const sentence = 'Now my collab words are doubling (just like that) fix it';
  let cur = 'N';
  let t = 1100;
  let wireOp: CollabTextOp | null = null;
  for (let i = 1; i < sentence.length; i += 1) {
    cur += sentence[i];
    t += 45;
    const res = desktop.applyLocalEdit(cur, t);
    if (res.opToSend) {
      // Must NEVER have two ops simultaneously in flight on a modern ack hub!
      assert.equal(wireOp, null);
      wireOp = res.opToSend;
    }
    // Even if flushUnackedTimeout runs after 500ms while wireOp is in flight, it must NOT
    // retransmit with a new client_op_id or bump serverVersion (which caused character doubling!).
    assert.equal(desktop.flushUnackedTimeout(t + 500), null);

    // Deliver delayed ack every ~10 keystrokes (> 450ms after send)
    if (wireOp && (i % 10 === 0 || i === sentence.length - 1)) {
      const opText = applyTextOp(desktop.syncedText, wireOp);
      serverText = applyTextOp(serverText, wireOp);
      assert.equal(serverText, opText);
      serverVersion += 1;
      const ackRes = desktop.handleAck(
        {
          version: serverVersion,
          client_op_id: wireOp.client_op_id,
          text: serverText,
          ops: [wireOp],
        },
        t
      );
      // Solo rapid typing must NEVER rewrite/clobber the local composer text!
      assert.equal(ackRes.reconciledText, null);
      wireOp = ackRes.nextOpToSend;
    }
  }

  // Drain any remaining batched pending op
  while (wireOp) {
    serverText = applyTextOp(serverText, wireOp);
    serverVersion += 1;
    const ackRes = desktop.handleAck(
      {
        version: serverVersion,
        client_op_id: wireOp.client_op_id,
        text: serverText,
        ops: [wireOp],
      },
      t + 50
    );
    assert.equal(ackRes.reconciledText, null);
    wireOp = ackRes.nextOpToSend;
  }

  assert.equal(desktop.localText, sentence);
  assert.equal(serverText, sentence);
});

test('CollabDraftOtSession does not fire premature 350ms fallback before very first ack or lose cached local draft', () => {
  // 1. Pre-first-ack slow RTT (>350ms): applyLocalEdit must NOT fabricate serverVersion+=1 or send a 2nd op!
  const fresh = new CollabDraftOtSession('win-pc', '');
  const op1 = fresh.applyLocalEdit('H', 1000).opToSend;
  assert.ok(op1);
  // 500ms later, still waiting on the very first ack — typing more must buffer in pendingOps!
  const op2 = fresh.applyLocalEdit('He', 1500).opToSend;
  assert.equal(op2, null);
  const op3 = fresh.applyLocalEdit('Hel', 1550).opToSend;
  assert.equal(op3, null);
  assert.equal(fresh.serverVersion, 0);

  // When the first ack finally lands, pendingOps flush cleanly with zero text clobbering
  const ackRes = fresh.handleAck(
    { version: 1, client_op_id: op1.client_op_id, text: 'H', ops: [op1] },
    1600
  );
  assert.equal(ackRes.reconciledText, null);
  assert.ok(ackRes.nextOpToSend);
  assert.equal(applyTextOp('H', ackRes.nextOpToSend), 'Hel');

  // 2. LocalStorage cached draft loaded via syncLocalOnly on an empty hub room (v0):
  // typing before RoomSnapshot arrives must publish the full text (syncedText stays '').
  const cached = new CollabDraftOtSession('win-pc', '');
  cached.syncLocalOnly('cached draft');
  const firstEdit = cached.applyLocalEdit('cached draft!', 2000).opToSend;
  assert.ok(firstEdit);
  assert.equal(applyTextOp('', firstEdit), 'cached draft!');
});

test('UI-R7-M2: transformOpLists clamps negative indices and caps adversarial op-list blowup without freezing', () => {
  // Negative indices and delete counts are clamped defensively
  const negRes = transformOpLists(
    [{ base_version: 1, index: -50, delete_count: -10, insert: 'A' }],
    [{ base_version: 1, index: -5, delete_count: 2, insert: 'B' }],
    true,
    2
  );
  assert.equal(negRes.overflow, false);
  assert.ok(negRes.aPrime.every((op) => op.index >= 0 && op.delete_count >= 0));
  assert.ok(negRes.bPrime.every((op) => op.index >= 0 && op.delete_count >= 0));

  // Adversarial O(K^2) op list triggers bounded overflow quickly (<100ms) instead of freezing renderer
  const manyAs: CollabTextOp[] = Array.from({ length: 200 }, (_, i) => ({
    base_version: 1,
    index: i,
    delete_count: 10,
    insert: 'x',
  }));
  const manyBs: CollabTextOp[] = Array.from({ length: 200 }, (_, i) => ({
    base_version: 1,
    index: i + 1,
    delete_count: 0,
    insert: 'y',
  }));
  const t0 = Date.now();
  const capped = transformOpLists(manyAs, manyBs, true, 2);
  const elapsed = Date.now() - t0;
  assert.equal(capped.overflow, true);
  assert.ok(elapsed < 250, `bounded OT must bail out rapidly, took ${elapsed}ms`);

  // CollabDraftOtSession falls back cleanly to snapshot convergence on oversized op broadcast
  const sess = new CollabDraftOtSession('mac-1', 'hello');
  sess.hydrateFromSnapshot({ text: 'hello', version: 1 });
  sess.applyLocalEdit('hello world', 1000);
  const hugeOps: CollabTextOp[] = Array.from({ length: 400 }, (_, i) => ({
    base_version: 1,
    index: i % 5,
    delete_count: 0,
    insert: 'z',
  }));
  const merged = sess.handleRemoteBroadcast({
    text: 'authoritative snapshot text',
    version: 2,
    ops: hugeOps,
    cursor_start: 5,
    cursor_end: 5,
    updated_by: makeActor('win-1', 'Windows PC'),
  });
  assert.ok(typeof merged.nextLocalText === 'string');
  assert.equal(sess.serverVersion, 2);
});

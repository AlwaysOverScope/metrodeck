import test from 'node:test';
import assert from 'node:assert/strict';
import {
  createSerializedWriteRunner,
  shouldApplyServerStateRefresh,
  shouldApplySilentNoteRead,
} from '../src/utils/specflowSyncGuard.ts';

function deferred<T = void>() {
  let resolve!: (val: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test('createSerializedWriteRunner: flushAll cancels pending debounce and writes once with zero stale revision conflicts', async () => {
  let serverRevision = 1;
  let clientRevision = 1;
  let dirty = false;
  let conflicts = 0;
  let maxConcurrent = 0;
  let activeWrites = 0;
  let writeCount = 0;

  const runner = createSerializedWriteRunner({
    debounceMs: 60,
    isDirty: () => dirty,
    writeOnce: async () => {
      activeWrites += 1;
      maxConcurrent = Math.max(maxConcurrent, activeWrites);
      writeCount += 1;
      const sentBase = clientRevision;
      dirty = false;
      await new Promise((r) => setTimeout(r, 15));
      if (sentBase !== serverRevision) {
        conflicts += 1;
      } else {
        serverRevision += 1;
        clientRevision = serverRevision;
      }
      activeWrites -= 1;
    },
  });

  // Simulate createSpecFile() scheduling a debounced state save
  dirty = true;
  runner.schedule();
  assert.equal(runner.hasPendingTimer(), true);

  // Immediately simulate runExplore() flushing state before POST /api/v1/specflow/tasks
  await runner.flushAll();
  assert.equal(runner.hasPendingTimer(), false);
  assert.equal(runner.isInFlight(), false);

  // Server-side POST /api/v1/specflow/tasks bumps serverRevision
  serverRevision += 1;
  clientRevision = serverRevision;

  // Wait past the original debounce window to verify no stray timer fires with a stale revision
  await new Promise((r) => setTimeout(r, 90));

  assert.equal(writeCount, 1);
  assert.equal(maxConcurrent, 1);
  assert.equal(conflicts, 0);
});

test('createSerializedWriteRunner: flushAll awaits an already in-flight debounced write and drains mid-flight edits sequentially', async () => {
  let serverVersion = 1;
  let clientVersion = 1;
  let content = 'v1';
  let dirty = false;
  let conflicts = 0;
  let activeWrites = 0;
  let maxConcurrent = 0;
  const observedBases: number[] = [];
  const writtenContents: string[] = [];

  const firstWriteGate = deferred<void>();
  const firstWriteStarted = deferred<void>();
  let callIndex = 0;

  const runner = createSerializedWriteRunner({
    debounceMs: 10,
    isDirty: () => dirty,
    writeOnce: async () => {
      callIndex += 1;
      activeWrites += 1;
      maxConcurrent = Math.max(maxConcurrent, activeWrites);
      const myCall = callIndex;
      const sentContent = content;
      const sentBase = clientVersion;
      observedBases.push(sentBase);

      if (myCall === 1) {
        firstWriteStarted.resolve();
        await firstWriteGate.promise;
      } else {
        await new Promise((r) => setTimeout(r, 5));
      }

      if (sentBase !== serverVersion) {
        conflicts += 1;
      } else {
        serverVersion += 1;
        clientVersion = serverVersion;
        writtenContents.push(sentContent);
      }
      if (content === sentContent) {
        dirty = false;
      }
      activeWrites -= 1;
    },
  });

  // User types v2 and debounced write #1 begins
  content = 'v2';
  dirty = true;
  runner.schedule();
  await firstWriteStarted.promise;
  assert.equal(runner.isInFlight(), true);

  // While write #1 is STILL in flight, user types v3 and clicks Explore (calls flushAll)
  content = 'v3';
  dirty = true;
  let flushResolved = false;
  const flushPromise = runner.flushAll().then(() => {
    flushResolved = true;
  });

  // flushAll MUST NOT resolve early while write #1 is in flight!
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(flushResolved, false);
  assert.equal(maxConcurrent, 1);

  // Release write #1 -> runner immediately flushes v3 with updated baseVersion = 2
  firstWriteGate.resolve();
  await flushPromise;

  assert.equal(flushResolved, true);
  assert.equal(conflicts, 0);
  assert.equal(maxConcurrent, 1);
  assert.deepEqual(observedBases, [1, 2]);
  assert.deepEqual(writtenContents, ['v2', 'v3']);
  assert.equal(serverVersion, 3);
  assert.equal(dirty, false);
});

test('createSerializedWriteRunner: concurrent flushAll callers both wait until all dirty writes settle and onIdle fires once clean', async () => {
  let dirty = true;
  let idleCalls = 0;
  let activeWrites = 0;
  let maxConcurrent = 0;
  const gate = deferred<void>();
  const started = deferred<void>();

  const runner = createSerializedWriteRunner({
    debounceMs: 50,
    isDirty: () => dirty,
    writeOnce: async () => {
      activeWrites += 1;
      maxConcurrent = Math.max(maxConcurrent, activeWrites);
      started.resolve();
      await gate.promise;
      dirty = false;
      activeWrites -= 1;
    },
    onIdle: () => {
      idleCalls += 1;
    },
  });

  const p1 = runner.flushAll();
  await started.promise;
  const p2 = runner.flushAll();

  assert.equal(idleCalls, 0);
  gate.resolve();
  await Promise.all([p1, p2]);

  assert.equal(maxConcurrent, 1);
  assert.equal(dirty, false);
  assert.equal(idleCalls, 1);
});

test('shouldApplySilentNoteRead blocks stale reads that would roll version_count backwards or race active edits', () => {
  const base = {
    pathMatches: true,
    dirty: false,
    saving: false,
    startSeq: 4,
    currentSeq: 4,
    knownVersion: 3,
    serverVersion: 3,
  };

  assert.equal(shouldApplySilentNoteRead(base), true);
  assert.equal(shouldApplySilentNoteRead({ ...base, serverVersion: 4 }), true);

  // Must NEVER roll version backwards (e.g. an older GET resolving after a newer PUT bumped v2 -> v3)
  assert.equal(shouldApplySilentNoteRead({ ...base, serverVersion: 2 }), false);

  // Must ignore reads started before a local edit or write occurred
  assert.equal(shouldApplySilentNoteRead({ ...base, currentSeq: 5 }), false);

  // Must ignore reads while dirty, saving, or after switching active spec
  assert.equal(shouldApplySilentNoteRead({ ...base, dirty: true }), false);
  assert.equal(shouldApplySilentNoteRead({ ...base, saving: true }), false);
  assert.equal(shouldApplySilentNoteRead({ ...base, pathMatches: false }), false);
});

test('shouldApplyServerStateRefresh blocks overwriting pending local state saves or rolling revisions backwards', () => {
  const base = {
    projectMatches: true,
    savingState: false,
    stateDirty: false,
    timerPending: false,
    startSeq: 2,
    currentSeq: 2,
    currentRevision: 5,
    serverRevision: 6,
    force: false,
  };

  assert.equal(shouldApplyServerStateRefresh(base), true);
  // Same revision ignored unless forced
  assert.equal(shouldApplyServerStateRefresh({ ...base, serverRevision: 5, force: false }), false);
  assert.equal(shouldApplyServerStateRefresh({ ...base, serverRevision: 5, force: true }), true);
  // Backwards revision rejected even when forced
  assert.equal(shouldApplyServerStateRefresh({ ...base, serverRevision: 4, force: true }), false);
  // Blocked whenever any local save is dirty, armed, in-flight, or mutated mid-GET
  assert.equal(shouldApplyServerStateRefresh({ ...base, savingState: true }), false);
  assert.equal(shouldApplyServerStateRefresh({ ...base, stateDirty: true }), false);
  assert.equal(shouldApplyServerStateRefresh({ ...base, timerPending: true }), false);
  assert.equal(shouldApplyServerStateRefresh({ ...base, currentSeq: 3 }), false);
  assert.equal(shouldApplyServerStateRefresh({ ...base, projectMatches: false }), false);
});

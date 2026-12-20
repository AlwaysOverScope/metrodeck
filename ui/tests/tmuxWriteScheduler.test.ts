import test from 'node:test';
import assert from 'node:assert/strict';
import {
  BACKGROUND_PENDING_BYTES_CAP,
  BACKGROUND_WRITE_FLUSH_MS,
  clearScheduledWrites,
  enqueueScheduledWrite,
  flushScheduledWritesNow,
  isPaneForeground,
  type PaneWriteQueueState,
  type WriteScheduleHost,
} from '../src/utils/tmuxWriteScheduler.ts';

function createFakeHost() {
  let nextId = 1;
  const rafs = new Map<number, () => void>();
  const timers = new Map<number, { cb: () => void; ms: number }>();
  const cancelledRafs: number[] = [];
  const cancelledTimers: number[] = [];

  const host: WriteScheduleHost = {
    requestAnimationFrame(cb) {
      const id = nextId++;
      rafs.set(id, cb);
      return id;
    },
    cancelAnimationFrame(id) {
      cancelledRafs.push(id);
      rafs.delete(id);
    },
    setTimeout(cb, ms) {
      const id = nextId++;
      timers.set(id, { cb, ms });
      return id as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeout(id) {
      const numId = id as unknown as number;
      cancelledTimers.push(numId);
      timers.delete(numId);
    },
  };

  return {
    host,
    rafs,
    timers,
    cancelledRafs,
    cancelledTimers,
    runAllRafs() {
      const entries = Array.from(rafs.entries());
      rafs.clear();
      for (const [, cb] of entries) cb();
    },
    runAllTimers() {
      const entries = Array.from(timers.entries());
      timers.clear();
      for (const [, entry] of entries) entry.cb();
    },
  };
}

function createState(): PaneWriteQueueState {
  return {
    pendingWrites: [],
    pendingBytes: 0,
    writeRafId: null,
    bgWriteTimer: null,
  };
}

test('isPaneForeground distinguishes active visible panes from hidden warm panes', () => {
  assert.equal(
    isPaneForeground({ isActivePane: true, componentVisible: true, documentHidden: false }),
    true
  );
  assert.equal(
    isPaneForeground({ isActivePane: false, componentVisible: true, documentHidden: false }),
    false
  );
  assert.equal(
    isPaneForeground({ isActivePane: true, componentVisible: false, documentHidden: false }),
    false
  );
  assert.equal(
    isPaneForeground({ isActivePane: true, componentVisible: true, documentHidden: true }),
    false
  );
});

test('active pane schedules immediate rAF flush and coalesces multiple chunks into one frame', () => {
  const fake = createFakeHost();
  const state = createState();
  const flushed: Array<Array<Uint8Array | string>> = [];
  const flush = () => {
    state.writeRafId = null;
    state.bgWriteTimer = null;
    state.pendingBytes = 0;
    flushed.push(state.pendingWrites.splice(0));
  };

  enqueueScheduledWrite(state, 'hello ', true, flush, fake.host);
  enqueueScheduledWrite(state, 'world', true, flush, fake.host);

  assert.equal(fake.rafs.size, 1);
  assert.equal(fake.timers.size, 0);
  assert.equal(flushed.length, 0);

  fake.runAllRafs();
  assert.equal(flushed.length, 1);
  assert.deepEqual(flushed[0], ['hello ', 'world']);
  assert.equal(state.pendingWrites.length, 0);
  assert.equal(state.pendingBytes, 0);
});

test('background warm pane coalesces writes on 250ms timer without scheduling rAF', () => {
  const fake = createFakeHost();
  const state = createState();
  const flushed: Array<Array<Uint8Array | string>> = [];
  const flush = () => {
    state.writeRafId = null;
    state.bgWriteTimer = null;
    state.pendingBytes = 0;
    flushed.push(state.pendingWrites.splice(0));
  };

  enqueueScheduledWrite(state, new Uint8Array([1, 2, 3]), false, flush, fake.host);
  enqueueScheduledWrite(state, new Uint8Array([4, 5]), false, flush, fake.host);

  assert.equal(fake.rafs.size, 0);
  assert.equal(fake.timers.size, 1);
  const [, timerEntry] = Array.from(fake.timers.entries())[0];
  assert.equal(timerEntry.ms, BACKGROUND_WRITE_FLUSH_MS);
  assert.equal(state.pendingBytes, 5);
  assert.equal(flushed.length, 0);

  fake.runAllTimers();
  assert.equal(flushed.length, 1);
  assert.equal(flushed[0].length, 2);
  assert.equal(state.pendingBytes, 0);
  assert.equal(state.bgWriteTimer, null);
});

test('background warm pane flushes early when pending bytes exceed 512 KiB cap', () => {
  const fake = createFakeHost();
  const state = createState();
  let flushCount = 0;
  let flushedBytes = 0;
  const flush = () => {
    flushCount += 1;
    flushedBytes += state.pendingBytes;
    state.pendingWrites.length = 0;
    state.pendingBytes = 0;
    state.writeRafId = null;
    state.bgWriteTimer = null;
  };

  const chunkA = new Uint8Array(300 * 1024);
  const chunkB = new Uint8Array(BACKGROUND_PENDING_BYTES_CAP - 300 * 1024 + 1);

  enqueueScheduledWrite(state, chunkA, false, flush, fake.host);
  assert.equal(flushCount, 0);
  assert.equal(fake.timers.size, 1);

  enqueueScheduledWrite(state, chunkB, false, flush, fake.host);
  assert.equal(flushCount, 1);
  assert.equal(flushedBytes, BACKGROUND_PENDING_BYTES_CAP + 1);
  assert.equal(fake.timers.size, 0);
  assert.equal(fake.cancelledTimers.length, 1);
});

test('activating a background warm pane cancels its timer and flushes synchronously', () => {
  const fake = createFakeHost();
  const state = createState();
  const flushed: Array<Array<Uint8Array | string>> = [];
  const flush = () => {
    state.writeRafId = null;
    state.bgWriteTimer = null;
    state.pendingBytes = 0;
    flushed.push(state.pendingWrites.splice(0));
  };

  enqueueScheduledWrite(state, 'bg-line-1\n', false, flush, fake.host);
  enqueueScheduledWrite(state, 'bg-line-2\n', false, flush, fake.host);
  assert.equal(fake.timers.size, 1);
  assert.equal(flushed.length, 0);

  flushScheduledWritesNow(state, flush, fake.host);
  assert.equal(fake.timers.size, 0);
  assert.equal(fake.cancelledTimers.length, 1);
  assert.equal(flushed.length, 1);
  assert.deepEqual(flushed[0], ['bg-line-1\n', 'bg-line-2\n']);

  // Calling again when empty is a no-op
  flushScheduledWritesNow(state, flush, fake.host);
  assert.equal(flushed.length, 1);
});

test('clearScheduledWrites cancels both timers and drops pending writes', () => {
  const fake = createFakeHost();
  const state = createState();
  const flush = () => {
    throw new Error('should not flush after clear');
  };

  enqueueScheduledWrite(state, 'pending', false, flush, fake.host);
  assert.equal(fake.timers.size, 1);
  clearScheduledWrites(state, fake.host);
  assert.equal(fake.timers.size, 0);
  assert.equal(state.pendingWrites.length, 0);
  assert.equal(state.pendingBytes, 0);
  assert.equal(state.bgWriteTimer, null);
  assert.equal(state.writeRafId, null);
});

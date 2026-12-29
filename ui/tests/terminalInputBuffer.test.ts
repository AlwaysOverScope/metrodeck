import assert from 'node:assert/strict';
import test from 'node:test';

import {
  clearPendingTerminalInput,
  createPendingTerminalInputBuffer,
  drainPendingTerminalInput,
  enqueuePendingTerminalInput,
} from '../src/utils/terminalInputBuffer.ts';

test('buffers and drains fast interrupt + paste chunks in strict FIFO order while connecting', () => {
  const buf = createPendingTerminalInputBuffer();
  assert.equal(enqueuePendingTerminalInput(buf, '\x1b', 1000), true);
  assert.equal(enqueuePendingTerminalInput(buf, '\x1b[200~fix the race\x1b[201~', 1050), true);
  assert.equal(enqueuePendingTerminalInput(buf, '\r', 1080), true);

  assert.deepEqual(drainPendingTerminalInput(buf, 1200), [
    '\x1b',
    '\x1b[200~fix the race\x1b[201~',
    '\r',
  ]);
  assert.deepEqual(drainPendingTerminalInput(buf, 1250), []);
});

test('expires stale buffered keystrokes after TTL so a long outage never replays old input', () => {
  const buf = createPendingTerminalInputBuffer();
  assert.equal(enqueuePendingTerminalInput(buf, 'stale-paste', 1000, 1024, 5000), true);
  assert.equal(enqueuePendingTerminalInput(buf, 'fresh-paste', 7000, 1024, 5000), true);
  assert.deepEqual(drainPendingTerminalInput(buf, 8000, 5000), ['fresh-paste']);
});

test('enforces maxBytes cap without corrupting existing queued chunks', () => {
  const buf = createPendingTerminalInputBuffer();
  assert.equal(enqueuePendingTerminalInput(buf, 'abc', 1000, 5, 5000), true);
  assert.equal(enqueuePendingTerminalInput(buf, 'def', 1001, 5, 5000), false);
  assert.deepEqual(drainPendingTerminalInput(buf, 1002, 5000), ['abc']);
  clearPendingTerminalInput(buf);
  assert.equal(buf.bytes, 0);
});

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  interruptTagLabel,
  parseUserInterruptMarker,
} from '../src/utils/chatInterrupted.ts';

test('parseUserInterruptMarker classifies standalone and inline interrupt markers', () => {
  assert.deepEqual(parseUserInterruptMarker('[Request interrupted by user]'), {
    kind: 'turn',
    cleanText: '',
    isStandalone: true,
  });

  assert.deepEqual(
    parseUserInterruptMarker('  [Request interrupted by user for tool use]  '),
    {
      kind: 'tool_use',
      cleanText: '',
      isStandalone: true,
    }
  );

  assert.deepEqual(
    parseUserInterruptMarker('[Request interrupted by user]\nSwitch to SQLite instead'),
    {
      kind: 'turn',
      cleanText: 'Switch to SQLite instead',
      isStandalone: false,
    }
  );

  assert.deepEqual(parseUserInterruptMarker('Regular user prompt'), {
    kind: null,
    cleanText: 'Regular user prompt',
    isStandalone: false,
  });
});

test('interruptTagLabel distinguishes bubble tags from standalone dividers', () => {
  assert.equal(interruptTagLabel('turn', true), 'Interrupted turn');
  assert.equal(interruptTagLabel('tool_use', true), 'Interrupted tool');
  assert.equal(interruptTagLabel('turn', false), 'Request interrupted by user');
  assert.equal(interruptTagLabel('tool_use', false), 'Tool run interrupted by user');
});

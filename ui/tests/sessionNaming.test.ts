import test from 'node:test';
import assert from 'node:assert/strict';
import {
  deduplicateSessionName,
  nextIncrementedSessionName,
} from '../src/utils/sessionNaming.ts';

test('nextIncrementedSessionName increments past highest suffix even after deletions', () => {
  assert.equal(nextIncrementedSessionName('MetroDeck', []), 'metrodeck-1');
  assert.equal(
    nextIncrementedSessionName('MetroDeck', ['metrodeck-1', 'metrodeck-2']),
    'metrodeck-3'
  );
  // Regression: deleting metrodeck-1 leaves length=2 with metrodeck-2 & metrodeck-3;
  // old `length + 1` clashed on `metrodeck-3`!
  assert.equal(
    nextIncrementedSessionName('MetroDeck', ['metrodeck-2', 'metrodeck-3']),
    'metrodeck-4'
  );
  // Single surviving metrodeck-2 (length=1) must not clash on metrodeck-2
  assert.equal(nextIncrementedSessionName('MetroDeck', ['metrodeck-2']), 'metrodeck-3');
  // Case-insensitive match
  assert.equal(nextIncrementedSessionName('MetroDeck', ['MetroDeck-4']), 'metrodeck-5');
});

test('deduplicateSessionName resolves explicit clashes across dash, space, and fork suffixes', () => {
  assert.equal(deduplicateSessionName('metrodeck-3', ['metrodeck-1', 'metrodeck-3']), 'metrodeck-4');
  assert.equal(
    deduplicateSessionName('worker (fork)', ['worker', 'worker (fork)']),
    'worker (fork 2)'
  );
  assert.equal(
    deduplicateSessionName('worker (fork)', ['worker (fork)', 'worker (fork 2)']),
    'worker (fork 3)'
  );
  assert.equal(
    deduplicateSessionName('MetroDeck Orchestrator', ['MetroDeck Orchestrator']),
    'MetroDeck Orchestrator 2'
  );
  assert.equal(
    deduplicateSessionName('frontend', ['frontend', 'frontend-2']),
    'frontend-3'
  );
  // Non-clashing name is left untouched
  assert.equal(deduplicateSessionName('custom-debug', ['metrodeck-1']), 'custom-debug');
});

import test from 'node:test';
import assert from 'node:assert/strict';
import { isEndedSessionResponse } from '../src/utils/sessionEnded.ts';

test('a session the host no longer has is recognised as ended', () => {
  // What Core returned before this fix: the peer's "not found" wrapped in a 502.
  assert.equal(isEndedSessionResponse(502, { ok: false, error: 'not found: agent session metrodeck-1-b18ac450' }), true);
  // What Core returns now.
  assert.equal(isEndedSessionResponse(404, { ok: false, error: 'session ended: not found: agent session x' }), true);
  assert.equal(isEndedSessionResponse(410, null), true);
});

test('transient failures are not mistaken for an ended session', () => {
  assert.equal(isEndedSessionResponse(502, { ok: false, error: 'peer request timed out' }), false);
  assert.equal(isEndedSessionResponse(503, null), false);
  assert.equal(isEndedSessionResponse(404, { error: 'route not found' }), false);
  assert.equal(isEndedSessionResponse(500, 'not json'), false);
});

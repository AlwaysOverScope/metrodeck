import test from 'node:test';
import assert from 'node:assert/strict';
import { reconcileChatAgentStatus } from '../src/utils/agentTurnStatus.ts';

test('reconcileChatAgentStatus keeps working when daemon reports working even after AGY step progress text', () => {
  const res = reconcileChatAgentStatus({
    serverStatus: 'working',
    currentStatus: 'working',
    lastMessage: {
      role: 'assistant',
      text: 'Finished step 1, now running the test suite.',
      tool_calls: [{ name: 'update_steps' }, { name: 'run_command' }],
    },
    hasQueued: false,
    hasInteractivePrompt: false,
    stablePolls: 5,
    settledFingerprintMatches: true,
  });

  assert.equal(res.nextStatus, 'working');
  assert.equal(res.markSettledIdle, false);
  assert.equal(res.clearSettledIdle, true);
});

test('reconcileChatAgentStatus does not settle idle if last assistant message has tool_calls', () => {
  const res = reconcileChatAgentStatus({
    serverStatus: null,
    currentStatus: 'working',
    lastMessage: {
      role: 'assistant',
      text: 'Running cargo test next.',
      tool_calls: [{ name: 'run_command' }],
    },
    hasQueued: false,
    hasInteractivePrompt: false,
    stablePolls: 4,
    settledFingerprintMatches: false,
  });

  assert.equal(res.nextStatus, null);
  assert.equal(res.markSettledIdle, false);
});

test('reconcileChatAgentStatus settles idle cleanly on final assistant reply with no tool_calls', () => {
  const res = reconcileChatAgentStatus({
    serverStatus: 'idle',
    currentStatus: 'working',
    lastMessage: {
      role: 'assistant',
      text: 'All tests passed and the fix is complete.',
      tool_calls: [],
    },
    hasQueued: false,
    hasInteractivePrompt: false,
    stablePolls: 2,
    settledFingerprintMatches: false,
  });

  assert.equal(res.nextStatus, 'idle');
  assert.equal(res.markSettledIdle, true);
});

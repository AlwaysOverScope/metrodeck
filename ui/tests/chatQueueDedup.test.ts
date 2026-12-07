import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildQueuedPromptNormSet,
  isDuplicateQueuedTranscriptMessage,
  isLocalPendingRepresentedInQueue,
  shouldOptimisticallyQueuePrompt,
} from '../src/utils/chatQueueDedup.ts';

test('queued transcript overlay matching Queued (1) tray is suppressed without hiding delivered turns', () => {
  const queuedNorms = buildQueuedPromptNormSet([{ prompt: 'Run the test suite\n' }]);

  // Queued overlay in transcript matching the docked tray -> suppressed
  assert.equal(
    isDuplicateQueuedTranscriptMessage(
      { role: 'user', text: 'Run the test suite', queued: true },
      queuedNorms
    ),
    true
  );

  // Already-delivered / answered turn with identical text -> preserved!
  assert.equal(
    isDuplicateQueuedTranscriptMessage(
      { role: 'user', text: 'Run the test suite', queued: false },
      queuedNorms
    ),
    false
  );

  // Assistant messages are never suppressed
  assert.equal(
    isDuplicateQueuedTranscriptMessage(
      { role: 'assistant', text: 'Run the test suite', queued: true },
      queuedNorms
    ),
    false
  );
});

test('local pending optimistic bubble is hidden when prompt is already in Queued (1) tray', () => {
  const queuedNorms = buildQueuedPromptNormSet([
    { prompt: 'Check the logs\n\n[Attached image: /tmp/a.png]' },
  ]);
  assert.equal(isLocalPendingRepresentedInQueue('Check the logs', queuedNorms), true);
  assert.equal(isLocalPendingRepresentedInQueue('Something else', queuedNorms), false);
});

test('shouldOptimisticallyQueuePrompt routes working, provisioning, and offline-infra prompts straight to queue tray', () => {
  assert.equal(
    shouldOptimisticallyQueuePrompt({
      isActivelyWorking: false,
      isOfflineInfra: false,
      agentStatus: 'provisioning',
      immediate: false,
      isGoalCmd: false,
    }),
    true
  );
  assert.equal(
    shouldOptimisticallyQueuePrompt({
      isActivelyWorking: false,
      isOfflineInfra: true,
      agentStatus: 'idle',
      immediate: false,
      isGoalCmd: false,
    }),
    true
  );
  // Idle online session sends straight to chat
  assert.equal(
    shouldOptimisticallyQueuePrompt({
      isActivelyWorking: false,
      isOfflineInfra: false,
      agentStatus: 'idle',
      immediate: false,
      isGoalCmd: false,
    }),
    false
  );
  // Immediate override or /goal bypasses queue
  assert.equal(
    shouldOptimisticallyQueuePrompt({
      isActivelyWorking: true,
      isOfflineInfra: false,
      agentStatus: 'working',
      immediate: true,
      isGoalCmd: false,
    }),
    false
  );
  assert.equal(
    shouldOptimisticallyQueuePrompt({
      isActivelyWorking: true,
      isOfflineInfra: false,
      agentStatus: 'working',
      immediate: false,
      isGoalCmd: true,
    }),
    false
  );
});

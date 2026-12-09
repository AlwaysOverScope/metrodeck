import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildQueuedPromptNormSet,
  findQueueItemForText,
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

/**
 * `findQueueItemForText` resolves a rendered bubble back to its queue entry. The bubble comes
 * from the transcript and the entry from the queue API, so there is no shared id to match on —
 * which makes the normalisation rules load-bearing for Edit/Revoke hitting the right prompt.
 */

const queue = [
  { id: 'q1', prompt: 'Run the test suite' },
  { id: 'q2', prompt: 'Then deploy' },
];

test('a queued bubble resolves to its own queue entry, not merely the first one', () => {
  assert.equal(findQueueItemForText('Then deploy', queue)?.id, 'q2');
});

test('matching survives the whitespace and attachment markers a bubble picks up', () => {
  assert.equal(findQueueItemForText('  Run the test suite\n\n', queue)?.id, 'q1');
  assert.equal(
    findQueueItemForText('Run the test suite\n[Attached image: shot.png]', queue)?.id,
    'q1',
    'an uploaded screenshot appends a marker the queue entry never had'
  );
});

test('a bubble with no matching entry resolves to nothing rather than a near miss', () => {
  // Returning a wrong entry here would revoke or edit a prompt the user never pointed at.
  assert.equal(findQueueItemForText('Run the test suite twice', queue), null);
  assert.equal(findQueueItemForText('run the test suite', queue), null);
});

test('empty or marker-only text never matches', () => {
  assert.equal(findQueueItemForText('', queue), null);
  assert.equal(findQueueItemForText('   \n  ', queue), null);
  assert.equal(
    findQueueItemForText('[Attached image: shot.png]', [{ id: 'q3', prompt: '' }]),
    null,
    'two prompts that both normalise to empty are not the same prompt'
  );
});

test('an empty queue is handled without a match', () => {
  assert.equal(findQueueItemForText('anything', []), null);
});

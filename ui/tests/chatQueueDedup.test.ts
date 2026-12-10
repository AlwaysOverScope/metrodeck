import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildQueuedPromptNormSet,
  countDeliveredUserMessages,
  echoCandidatesForPendingPrompt,
  recentUserPromptNorms,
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

/**
 * The optimistic-bubble echo window.
 *
 * An optimistic bubble is dropped once its prompt comes back from the server. If the search for
 * that echo misses, the bubble renders beside the delivered message — the same prompt twice on
 * screen until a 15s TTL clears it. These pin the two things that made it miss.
 */

const u = (text: string, queued = false) => ({ role: 'user', text, queued });
const a = (text: string) => ({ role: 'assistant', text });

test('a queued overlay does not shift the window past the real echo', () => {
  // Queued overlays are appended after the delivered history rather than in timeline order. The
  // prompt was sent when 1 delivered prompt existed; the echo is "second", which sits BEFORE the
  // two overlays in the array. Counting overlays into the offset skipped straight past it.
  const transcript = [u('first'), a('reply'), u('second'), u('q-a', true), u('q-b', true)];
  const candidates = echoCandidatesForPendingPrompt(transcript, 1).map((m) => m.text);
  assert.ok(candidates.includes('second'), `window missed the echo: ${candidates.join(', ')}`);
});

test('the baseline counts delivered prompts only, so it matches the window', () => {
  const transcript = [u('first'), u('q-a', true), u('q-b', true)];
  assert.equal(countDeliveredUserMessages(transcript), 1);
  // Taken together: send when the count is 1, and the next delivered prompt is still in range.
  const after = [...transcript.slice(0, 1), u('second'), ...transcript.slice(1)];
  const candidates = echoCandidatesForPendingPrompt(
    after,
    countDeliveredUserMessages(transcript)
  ).map((m) => m.text);
  assert.deepEqual(candidates, ['second', 'q-a', 'q-b']);
});

test('queued overlays stay candidates regardless of the window', () => {
  // A prompt the agent's own CLI is holding is as good a reason to drop the optimistic copy as a
  // delivered one, so overlays are never windowed out.
  const transcript = [u('first'), u('second'), u('mine', true)];
  const candidates = echoCandidatesForPendingPrompt(transcript, 99).map((m) => m.text);
  assert.deepEqual(candidates, ['mine']);
});

test('history before the send is excluded, so an old identical prompt cannot satisfy it', () => {
  // Sent when one "deploy it" was already in the history. Only the second one — the echo of this
  // send — may satisfy the bubble; matching the older one would drop it before it was delivered.
  const transcript = [u('deploy it'), a('done'), u('deploy it')];
  const candidates = echoCandidatesForPendingPrompt(transcript, 1);
  assert.equal(candidates.length, 1);
  assert.equal(candidates[0], transcript[2], 'must be the newer of the two identical prompts');
});

test('nothing new yet yields no candidates rather than the whole history', () => {
  const transcript = [u('first'), a('reply')];
  assert.deepEqual(echoCandidatesForPendingPrompt(transcript, 1), []);
});

test('assistant turns are never echo candidates', () => {
  const transcript = [u('first'), a('first')];
  const candidates = echoCandidatesForPendingPrompt(transcript, 0).map((m) => m.text);
  assert.deepEqual(candidates, ['first']);
});

test('a negative or oversized baseline is clamped instead of throwing', () => {
  const transcript = [u('first'), u('second')];
  assert.equal(echoCandidatesForPendingPrompt(transcript, -5).length, 2);
  assert.deepEqual(echoCandidatesForPendingPrompt(transcript, 1000), []);
});

test('an empty transcript has no candidates and a zero baseline', () => {
  assert.deepEqual(echoCandidatesForPendingPrompt([], 0), []);
  assert.equal(countDeliveredUserMessages([]), 0);
});

/**
 * `recentUserPromptNorms` decides whether a prompt is recent enough to count as already
 * delivered, which is what stops the Queued tray and the pending bubbles from showing a prompt
 * that is already in the stream.
 */

test('a prompt stays recognised as delivered through the turn it triggered', () => {
  // The real regression: one prompt produces several assistant turns, so a window counted in raw
  // messages holds no prompts at all moments after sending and nothing gets suppressed.
  const transcript = [
    u('deploy it'),
    a('reading config'),
    a('running build'),
    a('build ok'),
    a('running tests'),
    a('tests ok'),
    a('done'),
  ];
  assert.ok(
    recentUserPromptNorms(transcript).has('deploy it'),
    'the prompt that started this turn must still read as delivered'
  );
});

test('trailing queued overlays do not crowd out delivered prompts', () => {
  const transcript = [u('deploy it'), a('ok'), u('q1', true), u('q2', true), u('q3', true)];
  const norms = recentUserPromptNorms(transcript, { count: 3 });
  assert.ok(norms.has('deploy it'), 'overlays must not consume the window');
  assert.ok(!norms.has('q1'), 'a prompt still waiting has not been delivered');
});

test('includeQueued adds waiting prompts without spending the window', () => {
  // Asked when the question is "is this represented at all" — e.g. whether an optimistic queue
  // item is still needed.
  const transcript = [u('deploy it'), u('q1', true), u('q2', true)];
  const norms = recentUserPromptNorms(transcript, { count: 1, includeQueued: true });
  assert.deepEqual([...norms].sort(), ['deploy it', 'q1', 'q2']);
});

test('the window is bounded, so an ancient identical prompt is not treated as recent', () => {
  const transcript = [u('old'), u('p1'), u('p2'), u('p3'), u('p4'), u('p5'), u('p6')];
  const norms = recentUserPromptNorms(transcript, { count: 6 });
  assert.equal(norms.size, 6);
  assert.ok(!norms.has('old'));
});

test('attachment markers and padding are normalised away before comparing', () => {
  const transcript = [u('  look at this \n[Attached image: shot.png]')];
  assert.ok(recentUserPromptNorms(transcript).has('look at this'));
});

test('empty prompts and assistant turns never enter the set', () => {
  const norms = recentUserPromptNorms([u('   '), a('hello')]);
  assert.equal(norms.size, 0);
});

test('a zero or negative window yields nothing rather than everything', () => {
  const transcript = [u('a'), u('b')];
  assert.equal(recentUserPromptNorms(transcript, { count: 0 }).size, 0);
  assert.equal(recentUserPromptNorms(transcript, { count: -1 }).size, 0);
});

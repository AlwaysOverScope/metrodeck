import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildQueuedPromptNormSet,
  echoCandidatesForPendingPrompt,
  isLocalSlashCommand,
  isPendingPromptReflected,
  newestDeliveredUserTimestamp,
  normalizeQueuedPromptText,
  recentUserPromptNorms,
  retainInFlightOptimisticQueueItems,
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
 * An optimistic bubble is dropped once its prompt comes back from the server. If that search
 * misses, the bubble renders beside the delivered message — the same prompt twice on screen until
 * a 15s sweep clears it.
 */

const u = (text: string, queued = false) => ({ role: 'user', text, queued });
const a = (text: string) => ({ role: 'assistant', text });
const at = (iso: string) => ({ created_at: iso });

/** The newest prompt timestamp that existed when the prompt under test was sent. */
const ANCHOR = '2026-12-10T02:00:00Z';

test('a prompt delivered after the anchor is found', () => {
  const transcript = [u('older'), a('reply'), { ...u('deploy it'), ...at('2026-12-10T02:20:24Z') }];
  const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs: ANCHOR }).map((m) => m.text);
  assert.ok(found.includes('deploy it'));
});

test('an identical prompt from earlier in the conversation is not mistaken for the echo', () => {
  // Dropping the bubble on this would hide a prompt that has not been delivered yet — exactly
  // what happens when you send "continue" twice in one session.
  const transcript = [{ ...u('continue'), ...at('2026-12-10T01:00:00Z') }, a('done')];
  const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs: ANCHOR });
  assert.deepEqual(found, []);
});

// The regression. The window used to be an INDEX — the user-message count captured at send time
// — and the feed derives its messages from the event log whenever the transcript cache is empty.
// A prompt sent before the transcript landed captured a count from one list and was matched
// against another; when they disagreed the window landed past the real echo and the bubble
// survived to the 15s sweep.
test('the echo is still found when the message list is not the one counted at send', () => {
  // The event-log fallback had reported far more prompts than the transcript that replaced it.
  const transcript = Array.from({ length: 12 }, (_, i) => ({
    ...u(`prompt ${i}`),
    ...at('2026-12-10T01:00:00Z'),
  }));
  transcript.push({ ...u('deploy it'), ...at('2026-12-10T02:20:24Z') });
  const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs: ANCHOR }).map((m) => m.text);
  assert.ok(
    found.includes('deploy it'),
    'a timestamp means the same thing in whichever list it is compared against'
  );
});

test('an echo landing in the same second as the anchor still counts', () => {
  // These timestamps are second-granularity; a prompt sent within the same second as the previous
  // one is concurrent, not history.
  const transcript = [{ ...u('deploy it'), ...at(ANCHOR) }];
  const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs: ANCHOR }).map((m) => m.text);
  assert.deepEqual(found, ['deploy it']);
});

test('queued overlays stay candidates regardless of the window', () => {
  // A prompt the agent's own CLI is holding is as good a reason to drop the optimistic copy as a
  // delivered one, and an overlay need not carry a usable timestamp.
  const transcript = [u('first'), u('mine', true)];
  const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs: ANCHOR }).map((m) => m.text);
  assert.ok(found.includes('mine'));
});

test('a prompt with no timestamp is still a candidate', () => {
  // Not every transcript source populates `created_at`; excluding those would bring the duplicate
  // straight back for whichever source is missing it.
  const transcript = [u('deploy it')];
  const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs: ANCHOR }).map((m) => m.text);
  assert.deepEqual(found, ['deploy it']);
});

test('an unparseable timestamp is treated as unknown, not as old', () => {
  const transcript = [{ ...u('deploy it'), created_at: 'not-a-date' }];
  const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs: ANCHOR }).map((m) => m.text);
  assert.deepEqual(found, ['deploy it']);
});

test('an unknown anchor leaves the bounded tail as the only window', () => {
  // A fresh session, or a source with no timestamps at all.
  const transcript = [{ ...u('old'), ...at('2020-01-01T00:00:00Z') }, u('deploy it')];
  for (const afterServerTs of [null, undefined, '', 'not-a-date']) {
    const found = echoCandidatesForPendingPrompt(transcript, { afterServerTs }).map((m) => m.text);
    assert.deepEqual(found, ['old', 'deploy it'], String(afterServerTs));
  }
});

test('the tail is bounded, so a long history cannot supply a false echo', () => {
  const transcript = Array.from({ length: 30 }, (_, i) => u(`prompt ${i}`));
  const found = echoCandidatesForPendingPrompt(transcript, { tail: 8 });
  assert.equal(found.length, 8);
  assert.equal(found[0].text, 'prompt 22');
});

test('assistant turns are never echo candidates', () => {
  const transcript = [u('first'), a('first')];
  const found = echoCandidatesForPendingPrompt(transcript).map((m) => m.text);
  assert.deepEqual(found, ['first']);
});

test('an empty transcript has no candidates', () => {
  assert.deepEqual(echoCandidatesForPendingPrompt([], { afterServerTs: ANCHOR }), []);
});

test('a zero tail still lets queued overlays through', () => {
  const transcript = [u('first'), u('mine', true)];
  const found = echoCandidatesForPendingPrompt(transcript, { tail: 0 }).map((m) => m.text);
  assert.deepEqual(found, ['mine']);
});

/**
 * The anchor itself. Picking it wrong moves the window, so it gets its own cases.
 */

test('the anchor is the newest delivered prompt timestamp', () => {
  const transcript = [
    { ...u('a'), ...at('2026-12-10T01:00:00Z') },
    { ...u('b'), ...at('2026-12-10T02:00:00Z') },
    { ...u('c'), ...at('2026-12-10T01:30:00Z') },
  ];
  assert.equal(newestDeliveredUserTimestamp(transcript), '2026-12-10T02:00:00Z');
});

test('a queued overlay is never the anchor', () => {
  // Its timestamp is newer than every delivered prompt, so using it as the floor would exclude
  // the echo that arrives next.
  const transcript = [
    { ...u('delivered'), ...at('2026-12-10T01:00:00Z') },
    { ...u('waiting', true), ...at('2026-12-10T03:00:00Z') },
  ];
  assert.equal(newestDeliveredUserTimestamp(transcript), '2026-12-10T01:00:00Z');
});

test('assistant timestamps are not the anchor', () => {
  const transcript = [
    { ...u('prompt'), ...at('2026-12-10T01:00:00Z') },
    { ...a('reply'), ...at('2026-12-10T02:00:00Z') },
  ];
  assert.equal(newestDeliveredUserTimestamp(transcript), '2026-12-10T01:00:00Z');
});

test('with no usable timestamps there is no anchor', () => {
  assert.equal(newestDeliveredUserTimestamp([u('a'), a('b')]), null);
  assert.equal(newestDeliveredUserTimestamp([{ ...u('a'), created_at: 'nope' }]), null);
  assert.equal(newestDeliveredUserTimestamp([]), null);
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

test('newestDeliveredUserTimestamp ignores synthetic pending-ev-* daemon overlays', () => {
  const transcript = [
    { id: 'u1', ...u('delivered'), ...at('2026-12-10T01:00:00Z') },
    { id: 'pending-ev-99', ...u('overlay'), ...at('2026-12-10T04:00:00Z') },
  ];
  assert.equal(newestDeliveredUserTimestamp(transcript), '2026-12-10T01:00:00Z');
});

test('echoCandidatesForPendingPrompt allows 30s clock-skew slack and scans >8 rapid messages', () => {
  // 15s older than anchor -> within 30s skew slack -> included
  const skewed = { ...u('skewed echo'), ...at('2026-12-10T01:59:45Z') };
  // 45s older than anchor -> outside 30s skew slack -> excluded
  const tooOld = { ...u('ancient echo'), ...at('2026-12-10T01:59:15Z') };
  // 14 rapid follow-up user messages after anchor -> none dropped by old 8-message cutoff
  const rapid = Array.from({ length: 14 }, (_, i) => ({
    ...u(`rapid ${i}`),
    ...at(`2026-12-10T02:00:${String(i + 1).padStart(2, '0')}Z`),
  }));
  const found = echoCandidatesForPendingPrompt([tooOld, skewed, ...rapid], {
    afterServerTs: ANCHOR,
  }).map((m) => m.text);
  assert.ok(!found.includes('ancient echo'), '45s before anchor must remain excluded');
  assert.ok(found.includes('skewed echo'), '15s clock skew must be tolerated');
  assert.ok(found.includes('rapid 0'), 'first of 14 rapid turns must not fall off an 8-item cap');
  assert.ok(found.includes('rapid 13'));
});

test('normalizeQueuedPromptText and isPendingPromptReflected handle image-only prompts, system notices, and short multi-line wrapping', () => {
  // Image-only prompts produce a non-empty signature and match transcript messages with images[] + empty text
  const imgNorm = normalizeQueuedPromptText('[attached image: /tmp/uploads/ag-1/ScreenShot.PNG]');
  assert.equal(imgNorm, '[image-only:screenshot.png]');
  assert.equal(
    isPendingPromptReflected('[Attached image: /tmp/uploads/ag-1/ScreenShot.PNG]', {
      text: '',
      images: ['/api/v1/attachments/ag-1/screenshot.png'],
    }),
    true
  );
  assert.equal(
    isPendingPromptReflected('[Attached image: /tmp/uploads/ag-1/ScreenShot.PNG]', {
      text: '',
      images: ['data:image/png;base64,iVBORw0KGgo='],
    }),
    true
  );
  assert.equal(
    isPendingPromptReflected('[Attached image: /tmp/uploads/ag-1/ScreenShot.PNG]', {
      text: 'some text prompt',
      images: [],
    }),
    false
  );

  // Leading [MetroDeck System Notice: ...] is stripped when normalizing
  assert.equal(
    normalizeQueuedPromptText('[MetroDeck System Notice: Context compacted]\n\nFix the parser'),
    'Fix the parser'
  );
  assert.equal(
    isPendingPromptReflected('Fix the parser', {
      text: '[MetroDeck System Notice: Resumed session]\n\nFix the parser',
    }),
    true
  );

  // Short (< 120 chars) multi-line prompts match even when CLI collapses or wraps newlines/prefixes
  assert.equal(
    isPendingPromptReflected('Check auth.ts\nFix token expiry', {
      text: 'Check auth.ts Fix token expiry',
    }),
    true
  );
  assert.equal(
    isPendingPromptReflected('Check auth.ts\nFix token expiry', {
      text: '> Check auth.ts — Fix token expiry [ok]',
    }),
    true
  );
  // Single-word short prompts still must not false-match unrelated text
  assert.equal(isPendingPromptReflected('ok', { text: 'looking good' }), false);
});

test('isLocalSlashCommand identifies local slash commands and ignores regular prompts', () => {
  for (const cmd of ['/goal ship it', '/compact', '/CLEAR', '/model opus', '/status', '/help']) {
    assert.equal(isLocalSlashCommand(cmd), true, cmd);
  }
  for (const prompt of ['hello', '/unknown-cmd', 'please run /compact later']) {
    assert.equal(isLocalSlashCommand(prompt), false, prompt);
  }
});

test('retainInFlightOptimisticQueueItems preserves fresh opt-q-* items across intermediate server ticks', () => {
  const now = 1_700_000_010_000;
  const opt1 = {
    id: 'opt-q-1',
    prompt: 'first follow-up',
    created_at: new Date(now - 1_500).toISOString(),
    command_id: 'cmd-1',
  };
  const opt2 = {
    id: 'opt-q-2',
    prompt: 'already on server',
    created_at: new Date(now - 1_000).toISOString(),
    command_id: 'cmd-2',
  };
  const opt3 = {
    id: 'opt-q-3',
    prompt: 'already acked',
    created_at: new Date(now - 1_000).toISOString(),
    command_id: 'cmd-3',
  };
  const optExpired = {
    id: 'opt-q-4',
    prompt: 'stale expired opt',
    created_at: new Date(now - 30_000).toISOString(),
  };

  const merged = retainInFlightOptimisticQueueItems({
    previousItems: [opt1, opt2, opt3, optExpired],
    incomingItems: [
      { id: 'srv-2', prompt: 'already on server', created_at: new Date(now - 500).toISOString() },
    ],
    nowMs: now,
    ackedCommandIds: new Set(['cmd-3']),
  });

  assert.deepEqual(
    merged.map((q) => q.id),
    ['srv-2', 'opt-q-1']
  );
});

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  isPalerThinkingStatus,
  resolveSessionRowStateLabel,
  resolveSessionStateClass,
  resolveSessionStatusDotClass,
} from '../src/utils/sessionStatusDisplay.ts';

test('waiting_on_subagents always renders with the paler thinking indicator', () => {
  const input = { status: 'waiting_on_subagents' as const };
  assert.equal(isPalerThinkingStatus(input), true);
  assert.equal(resolveSessionStatusDotClass(input), 'sdot--working-pale');
  assert.equal(resolveSessionStateClass(input), 'state-text--working-pale');
  assert.equal(resolveSessionRowStateLabel({ ...input, runtime: 'claude' }), 'waiting');
});

test('plain working renders with the bright working indicator', () => {
  const input = { status: 'working' as const, activityKind: 'shell', activeBackgroundCount: 0 };
  assert.equal(isPalerThinkingStatus(input), false);
  assert.equal(resolveSessionStatusDotClass(input), 'sdot--blue sdot--working');
  assert.equal(resolveSessionStateClass(input), 'state-text--working');
  assert.equal(resolveSessionRowStateLabel({ ...input, runtime: 'claude' }), 'working');
});

test('working while awaiting background agents switches to paler thinking and waiting label', () => {
  const input = { status: 'working' as const, activityKind: 'awaiting', activeBackgroundCount: 0 };
  assert.equal(isPalerThinkingStatus(input), true);
  assert.equal(resolveSessionStatusDotClass(input), 'sdot--working-pale');
  assert.equal(resolveSessionStateClass(input), 'state-text--working-pale');
  assert.equal(resolveSessionRowStateLabel({ ...input, runtime: 'claude' }), 'waiting');
});

test('working while running a subagent tool renders with the paler thinking indicator', () => {
  const input = { status: 'working' as const, activityKind: 'subagent', activeBackgroundCount: 0 };
  assert.equal(isPalerThinkingStatus(input), true);
  assert.equal(resolveSessionStatusDotClass(input), 'sdot--working-pale');
  assert.equal(resolveSessionStateClass(input), 'state-text--working-pale');
  assert.equal(resolveSessionRowStateLabel({ ...input, runtime: 'claude' }), 'working');
});

test('working with active background tasks or shells renders with the paler thinking indicator', () => {
  const input = { status: 'working' as const, activityKind: 'thinking', activeBackgroundCount: 2 };
  assert.equal(isPalerThinkingStatus(input), true);
  assert.equal(resolveSessionStatusDotClass(input), 'sdot--working-pale');
  assert.equal(resolveSessionStateClass(input), 'state-text--working-pale');
  assert.equal(resolveSessionRowStateLabel({ ...input, runtime: 'agy' }), 'working');
});

test('needs_input always takes priority over background work', () => {
  const input = {
    status: 'needs_input' as const,
    activityKind: 'awaiting',
    activeBackgroundCount: 3,
  };
  assert.equal(isPalerThinkingStatus(input), false);
  assert.equal(resolveSessionStatusDotClass(input), 'sdot--amber sdot--pulse');
  assert.equal(resolveSessionStateClass(input), 'state-text--needs_input');
  assert.equal(resolveSessionRowStateLabel({ ...input, runtime: 'claude' }), 'input');
});

test('idle, completed, and pending sessions keep their expected indicators', () => {
  assert.equal(resolveSessionStatusDotClass({ status: 'idle' }), 'sdot--idle');
  assert.equal(resolveSessionStateClass({ status: 'idle' }), 'state-text--idle');
  assert.equal(resolveSessionRowStateLabel({ status: 'idle', runtime: 'codex' }), 'codex');

  assert.equal(
    resolveSessionStatusDotClass({ status: 'idle', completed: true }),
    'sdot--emerald sdot--completed'
  );
  assert.equal(
    resolveSessionStateClass({ status: 'idle', completed: true }),
    'state-text--completed'
  );
  assert.equal(
    resolveSessionRowStateLabel({ status: 'idle', completed: true, runtime: 'codex' }),
    'done'
  );

  assert.equal(
    resolveSessionRowStateLabel({ status: 'working', pending: true, runtime: 'claude' }),
    'starting'
  );
});

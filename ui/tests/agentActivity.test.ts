import test from 'node:test';
import assert from 'node:assert/strict';
import {
  formatWorkingActivityRail,
  formatWorkingActivityStage,
  inferActivityFromTranscriptMessages,
} from '../src/utils/agentActivity.ts';

test('formatWorkingActivityStage renders descriptive tool label + detail and falls back cleanly', () => {
  const shell = formatWorkingActivityStage('claude', {
    kind: 'shell',
    label: 'Running shell',
    detail: 'cargo test --workspace',
  });
  assert.equal(shell.descriptive, true);
  assert.equal(shell.label, 'Running shell');
  assert.equal(shell.detail, 'cargo test --workspace');
  assert.equal(shell.title, 'Running shell: cargo test --workspace');

  const thinking = formatWorkingActivityStage('claude', {
    kind: 'thinking',
    label: 'Thinking',
    detail: null,
  });
  assert.equal(thinking.descriptive, true);
  assert.equal(thinking.label, 'Thinking…');
  assert.equal(thinking.detail, null);

  const fallback = formatWorkingActivityStage('codex', null);
  assert.equal(fallback.descriptive, false);
  assert.equal(fallback.label, 'codex is working…');
  assert.equal(fallback.detail, null);
});

test('formatWorkingActivityRail produces compact single-line summaries', () => {
  assert.equal(
    formatWorkingActivityRail({
      kind: 'edit',
      label: 'Editing file',
      detail: 'views/WorkView.vue',
    }),
    'Editing file: views/WorkView.vue'
  );
  assert.equal(
    formatWorkingActivityRail({ kind: 'thinking', label: 'Thinking', detail: null }),
    'Thinking…'
  );
  assert.equal(formatWorkingActivityRail(null), null);
});

test('inferActivityFromTranscriptMessages infers active tool, writing, or thinking from tail messages', () => {
  const runningBash = inferActivityFromTranscriptMessages([
    {
      role: 'assistant',
      text: '',
      tool_calls: [{ name: 'Bash', summary: 'npm run build' }],
    },
  ]);
  assert.equal(runningBash?.kind, 'shell');
  assert.equal(runningBash?.label, 'Running shell');
  assert.equal(runningBash?.detail, 'npm run build');

  // Completed tool call falls through to text/thinking rather than pretending the tool is still running.
  const finishedTool = inferActivityFromTranscriptMessages([
    {
      role: 'assistant',
      text: 'All tests passed.',
      tool_calls: [{ name: 'Bash', summary: 'npm test (completed)' }],
    },
  ]);
  assert.equal(finishedTool?.kind, 'responding');
  assert.equal(finishedTool?.label, 'Writing response');

  const thinkingOnly = inferActivityFromTranscriptMessages([
    {
      role: 'assistant',
      text: '',
      thinking: 'Checking the ACP event stream...',
      tool_calls: [],
    },
  ]);
  assert.equal(thinkingOnly?.kind, 'thinking');
  assert.equal(thinkingOnly?.label, 'Thinking');

  assert.equal(inferActivityFromTranscriptMessages([{ role: 'user', text: 'hi' }]), null);
});

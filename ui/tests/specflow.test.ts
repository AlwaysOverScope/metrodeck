import test from 'node:test';
import assert from 'node:assert/strict';
import {
  computeSpecDiff,
  contextPathForSpec,
  doesCommentMatchBlock,
  extractChecklistGroups,
  findTwinSpecForContext,
  isCommentAttachedToDoc,
  isContextPath,
} from '../src/utils/specflow.ts';
import {
  applyServerUndoToStack,
  createHistoryStack,
  recordHistoryBoundary,
  recordHistoryEdit,
  redoHistory,
  undoHistory,
} from '../src/utils/historyStack.ts';
import type { SpecFlowCommentCard } from '../src/types/specflow.ts';

function makeComment(
  quoteExact: string | null,
  lineHint: number | null = null
): SpecFlowCommentCard {
  return {
    id: 'c-1',
    agent_id: 'ag-1',
    agent_name: 'rust-core',
    anchor: { quote_exact: quoteExact, line_hint: lineHint },
    anchor_label: quoteExact || 'General',
    needs_user: true,
    resolved: false,
    agent_state: 'waiting',
    messages: [{ role: 'agent', text: 'Should we keep this?' }],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  };
}

test('computeSpecDiff detects checked, reopened, added, and removed lines without false deletions', () => {
  const prev = [
    '# Auth Spec',
    '- [ ] Refresh token rotation',
    '- [x] Keep legacy cookie',
    '- Old requirement to drop',
  ].join('\n');

  const cur = [
    '# Auth Spec',
    '- [x] Refresh token rotation',
    '- [ ] Keep legacy cookie',
    '- [x] Added already-done claim',
    '- New streaming requirement',
  ].join('\n');

  const diff = computeSpecDiff(prev, cur);
  assert.ok(diff.some((d) => d.kind === 'checked' && d.text === 'Refresh token rotation'));
  assert.ok(diff.some((d) => d.kind === 'unchecked' && d.text === 'Keep legacy cookie'));
  assert.ok(diff.some((d) => d.kind === 'checked_new' && d.text === 'Added already-done claim'));
  assert.ok(diff.some((d) => d.kind === 'added' && d.text === '- New streaming requirement'));
  assert.ok(diff.some((d) => d.kind === 'removed' && d.text === '- Old requirement to drop'));
  // Flipped checkboxes must NOT appear as removed lines
  assert.ok(!diff.some((d) => d.kind === 'removed' && d.text.includes('Refresh token rotation')));
  assert.ok(!diff.some((d) => d.kind === 'removed' && d.text.includes('Keep legacy cookie')));
});

test('extractChecklistGroups groups markdown tasks by nearest heading with exact line indices', () => {
  const md = [
    '# Overview',
    'Intro text',
    '- [ ] Top item',
    '## Backend',
    '- [x] Add state endpoint',
    '- [ ] Add MCP tools',
    '### Notes without tasks',
    'Just prose',
  ].join('\n');

  const groups = extractChecklistGroups(md);
  assert.equal(groups.length, 2);
  assert.equal(groups[0].heading, 'Overview');
  assert.equal(groups[0].items.length, 1);
  assert.equal(groups[0].items[0].lineIndex, 2);
  assert.equal(groups[0].items[0].checked, false);

  assert.equal(groups[1].heading, 'Backend');
  assert.equal(groups[1].items.length, 2);
  assert.equal(groups[1].items[0].lineIndex, 4);
  assert.equal(groups[1].items[0].checked, true);
  assert.equal(groups[1].items[1].lineIndex, 5);
  assert.equal(groups[1].items[1].checked, false);
});

test('comment anchor matching supports exact quotes, fuzzy edits near line_hint, and detached fallback', () => {
  const doc = [
    '# Sync Spec',
    'Use rotating device tokens with automatic fallback.',
    'Do not block Android Doze.',
  ].join('\n');

  const exact = makeComment('rotating device tokens', 1);
  assert.equal(doesCommentMatchBlock(exact, doc.split('\n')[1], 1), true);
  assert.equal(isCommentAttachedToDoc(exact, doc), true);

  // Slightly edited text still matches near line_hint via fuzzy word overlap
  const fuzzy = makeComment('rotating device tokens plus automatic refresh', 1);
  assert.equal(doesCommentMatchBlock(fuzzy, doc.split('\n')[1], 1), true);
  assert.equal(isCommentAttachedToDoc(fuzzy, doc), true);

  // Completely removed quote is detected as detached
  const detached = makeComment('deprecated xml polling transport', 1);
  assert.equal(isCommentAttachedToDoc(detached, doc), false);

  // General comments (no quote) are always attached
  const general = makeComment(null, null);
  assert.equal(isCommentAttachedToDoc(general, doc), true);
});

test('twin .context path helpers pair specs, boards, and nested folders consistently', () => {
  assert.equal(isContextPath('Auth.context'), true);
  assert.equal(isContextPath('Backend/Auth.CONTEXT'), true);
  assert.equal(isContextPath('Auth.md'), false);
  assert.equal(isContextPath(null), false);

  assert.equal(contextPathForSpec('Auth.md'), 'Auth.context');
  assert.equal(contextPathForSpec('Backend/Auth.md'), 'Backend/Auth.context');
  assert.equal(contextPathForSpec('Arch/Flow.board.json'), 'Arch/Flow.context');
  assert.equal(contextPathForSpec('Notes/Draft.txt'), 'Notes/Draft.context');
  assert.equal(contextPathForSpec('Auth.context'), 'Auth.context');

  const files = ['Auth.md', 'Auth.context', 'Arch/Flow.board.json', 'Arch/Flow.context', 'Orphan.context'];
  assert.equal(findTwinSpecForContext('Auth.context', files), 'Auth.md');
  assert.equal(findTwinSpecForContext('Arch/Flow.context', files), 'Arch/Flow.board.json');
  assert.equal(findTwinSpecForContext('Orphan.context', files), null);
});

test('HistoryStack supports discrete canvas undo/redo, prose coalescing, boundaries, and server fallback redo', () => {
  // Discrete edits (canvas actions, coalesceMs = 0)
  let s = createHistoryStack('v0');
  s = recordHistoryEdit(s, 'v1', { coalesceMs: 0, now: 100 });
  s = recordHistoryEdit(s, 'v2', { coalesceMs: 0, now: 120 });
  assert.equal(s.past.length, 2);

  const u1 = undoHistory(s)!;
  assert.equal(u1.value, 'v1');
  const u2 = undoHistory(u1.stack)!;
  assert.equal(u2.value, 'v0');
  assert.equal(undoHistory(u2.stack), null);

  const r1 = redoHistory(u2.stack)!;
  assert.equal(r1.value, 'v1');
  const r2 = redoHistory(r1.stack)!;
  assert.equal(r2.value, 'v2');
  assert.equal(redoHistory(r2.stack), null);

  // Branching edit after undo clears future
  const u3 = undoHistory(r2.stack)!;
  const branched = recordHistoryEdit(u3.stack, 'v1-branch', { coalesceMs: 0, now: 200 });
  assert.equal(branched.future.length, 0);
  assert.equal(branched.present, 'v1-branch');

  // Prose coalescing preserves initial baseline in past[0], merges rapid typing, splits after pause
  let p = createHistoryStack('hello');
  p = recordHistoryEdit(p, 'hello w', { coalesceMs: 800, now: 1000 });
  p = recordHistoryEdit(p, 'hello wo', { coalesceMs: 800, now: 1200 });
  p = recordHistoryEdit(p, 'hello world', { coalesceMs: 800, now: 1400 });
  assert.deepEqual(p.past, ['hello']);
  assert.equal(p.present, 'hello world');
  p = recordHistoryEdit(p, 'hello world!', { coalesceMs: 800, now: 3000 });
  assert.deepEqual(p.past, ['hello', 'hello world']);

  // External/restore boundary never coalesces with adjacent typing
  p = recordHistoryBoundary(p, 'agent edited');
  assert.deepEqual(p.past, ['hello', 'hello world', 'hello world!']);
  p = recordHistoryEdit(p, 'agent edited + user', { coalesceMs: 800, now: 3010 });
  assert.deepEqual(p.past, ['hello', 'hello world', 'hello world!', 'agent edited']);

  // Server fallback undo after reload still enables redo
  let reloaded = createHistoryStack('persisted-v2');
  reloaded = applyServerUndoToStack(reloaded, 'persisted-v1');
  assert.equal(reloaded.present, 'persisted-v1');
  const redone = redoHistory(reloaded)!;
  assert.equal(redone.value, 'persisted-v2');
});

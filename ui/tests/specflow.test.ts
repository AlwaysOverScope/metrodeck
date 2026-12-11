import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';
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
import { splitMarkdownBlocks } from '../src/utils/markdown.ts';
import {
  composeBlockMarkdown,
  DEFAULT_INLINE_CANVAS_HEIGHT,
  EMPTY_INLINE_CANVAS_JSON,
  mapVisualOffsetToRawOffset,
  parseBlockMeta,
  replaceRenderedSelection,
  summarizeInlineCanvasJson,
} from '../src/utils/obsidianEditor.ts';
import { findCanvasFences, findMermaidFences } from '../src/utils/cmObsidianLivePreview.ts';
import {
  DEFAULT_MERMAID_TEMPLATE,
  detectMermaidDiagramKind,
  isMermaidFenceHeader,
  sanitizeMermaidSvg,
  splitMarkdownWithMermaidSegments,
} from '../src/utils/mermaidRenderer.ts';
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

test('obsidianEditor maps visual click/selection offsets across inline markdown accurately', () => {
  const line = 'Use **bold** and `code` with [docs](https://example.com) now';
  // Visible: "Use bold and code with docs now"
  //           0123456789012345678901234567890
  assert.equal(mapVisualOffsetToRawOffset(line, 0), 0);
  // Clicking in the middle of "bold" (visual offset 6 -> "bo|ld")
  const midBold = mapVisualOffsetToRawOffset(line, 6);
  assert.equal(line.slice(midBold, midBold + 2), 'ld');
  // Clicking right after "bold" (visual offset 8) puts caret after closing **
  const afterBold = mapVisualOffsetToRawOffset(line, 8, { side: 'caret' });
  assert.equal(line.slice(afterBold, afterBold + 5), ' and ');
  // Selecting the whole word "bold" (visual 4..8) includes **bold** delimiters cleanly
  const selStart = mapVisualOffsetToRawOffset(line, 4, { side: 'selection-start' });
  const selEnd = mapVisualOffsetToRawOffset(line, 8, { side: 'selection-end' });
  assert.equal(line.slice(selStart, selEnd), '**bold**');
  // Clicking inside "docs" link (visual 25 -> "do|cs")
  const midLink = mapVisualOffsetToRawOffset(line, 25);
  assert.equal(line.slice(midLink, midLink + 2), 'cs');
});

test('obsidianEditor replaceRenderedSelection deletes single-block and multi-block selections cleanly', () => {
  const md = [
    '# Title',
    '- [ ] First **important** task',
    '- [ ] Second task item',
    'Final paragraph line',
  ].join('\n');
  const blocks = splitMarkdownBlocks(md);

  // 1. Delete highlighted word inside a single checklist item (visual "important" = 6..15)
  const r1 = replaceRenderedSelection(blocks, {
    startBlock: 1,
    startVisualOffset: 6,
    endBlock: 1,
    endVisualOffset: 15,
  });
  assert.equal(r1.nextMarkdown.split('\n')[1], '- [ ] First  task');
  assert.equal(r1.focusBlockIdx, 1);
  assert.equal(r1.focusCursorPos, 6);

  // 2. Replace highlighted range across multiple blocks (middle of block 1 to middle of block 3)
  const r2 = replaceRenderedSelection(
    blocks,
    {
      startBlock: 1,
      startVisualOffset: 6,
      endBlock: 3,
      endVisualOffset: 6,
    },
    'merged '
  );
  assert.equal(r2.nextMarkdown, ['# Title', '- [ ] First merged paragraph line'].join('\n'));
  assert.equal(r2.focusBlockIdx, 1);
  assert.equal(r2.focusCursorPos, 'First merged '.length);

  // 3. Delete entire multi-block range starting from col 0 of block 1 through end of block 3
  const r3 = replaceRenderedSelection(blocks, {
    startBlock: 1,
    startVisualOffset: 0,
    endBlock: 3,
    endVisualOffset: 20,
  });
  assert.equal(r3.nextMarkdown, ['# Title', ''].join('\n'));
  assert.equal(r3.focusBlockIdx, 1);
  assert.equal(r3.focusCursorPos, 0);
});

test('SpecFlowView setup() has no TDZ hazard when watchers evaluate computed refs synchronously', () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const src = readFileSync(resolve(here, '../src/views/SpecFlowView.vue'), 'utf8');
  const scriptMatch = src.match(/<script setup[^>]*>([\s\S]*?)<\/script>/);
  assert.ok(scriptMatch, 'SpecFlowView.vue should have a <script setup> block');
  const lines = scriptMatch[1].split('\n');

  const declLine = new Map<string, number>();
  for (let i = 0; i < lines.length; i++) {
    const m = lines[i].match(/^const\s+([A-Za-z_$][\w$]*)\s*=/);
    if (m) declLine.set(m[1], i);
  }

  for (const [name, start] of declLine) {
    if (!lines[start].includes('computed(') && !lines[start].includes('computed<')) continue;
    let body = '';
    let depth = 0;
    let started = false;
    for (let i = start; i < lines.length; i++) {
      body += lines[i] + '\n';
      for (const ch of lines[i]) {
        if (ch === '(') {
          depth++;
          started = true;
        } else if (ch === ')') {
          depth--;
        }
      }
      if (started && depth <= 0) break;
    }
    for (const [dep, depLine] of declLine) {
      if (dep === name || depLine <= start) continue;
      if (!new RegExp(`\\b${dep}\\b`).test(body)) continue;
      for (let i = start; i < depLine; i++) {
        const evalRe = new RegExp(`\\b(?:watch|watchEffect|useChatDraft)\\s*\\(\\s*${name}\\b`);
        assert.equal(
          evalRe.test(lines[i]),
          false,
          `TDZ bug in SpecFlowView.vue: '${name}' is evaluated at line ${i + 1} before its dependency '${dep}' is declared at line ${depLine + 1}`
        );
      }
    }
  }
});

test('inline canvas blocks parse, persist height, summarize stats, and roundtrip in markdown', () => {
  const sampleJson =
    '{"version":1,"viewport":{"x":0,"y":0,"zoom":1},"nodes":[{"id":"n1","type":"sticky","x":10,"y":10,"w":200,"h":160,"text":"API","color":"amber"},{"id":"n2","type":"shape","x":280,"y":10,"w":180,"h":90,"text":"DB","color":"sky"}],"connectors":[{"id":"c1","fromId":"n1","toId":"n2"}],"strokes":[]}';
  const md = [
    '# System Design',
    '```canvas h=460',
    sampleJson,
    '```',
    '- [ ] Wire gateway',
  ].join('\n');

  const blocks = splitMarkdownBlocks(md);
  assert.equal(blocks.length, 3);
  const canvasMeta = parseBlockMeta(blocks[1]);
  assert.equal(canvasMeta.kind, 'canvas');
  assert.equal(canvasMeta.height, 460);
  assert.equal(canvasMeta.inner, sampleJson);

  const stats = summarizeInlineCanvasJson(canvasMeta.inner);
  assert.equal(stats.nodes, 2);
  assert.equal(stats.connectors, 1);
  assert.equal(stats.strokes, 0);
  assert.equal(stats.label, '2 nodes · 1 link');

  // Roundtrip preserves non-default height and omits height when default
  assert.equal(
    composeBlockMarkdown(canvasMeta, canvasMeta.inner),
    `\`\`\`canvas h=460\n${sampleJson}\n\`\`\``
  );
  assert.equal(
    composeBlockMarkdown(
      { kind: 'canvas', indent: '', height: DEFAULT_INLINE_CANVAS_HEIGHT, inner: '' },
      ''
    ),
    `\`\`\`canvas\n${EMPTY_INLINE_CANVAS_JSON}\n\`\`\``
  );
});

test('findCanvasFences locates inline canvases while skipping regular code blocks', () => {
  const sampleJson =
    '{"version":1,"viewport":{"x":0,"y":0,"zoom":1},"nodes":[],"connectors":[],"strokes":[]}';
  const doc = [
    '# Architecture',
    '```ts',
    'const x = 1;',
    '```',
    '```canvas h=520',
    sampleJson,
    '```',
    'Middle text',
    '```metrodeck-canvas',
    sampleJson,
    '```',
  ].join('\n');

  const fences = findCanvasFences(doc);
  assert.equal(fences.length, 2);
  assert.equal(fences[0].ordinal, 0);
  assert.equal(fences[0].startLine, 5);
  assert.equal(fences[0].endLine, 7);
  assert.equal(fences[0].height, 520);
  assert.equal(fences[0].json, sampleJson);
  assert.equal(doc.slice(fences[0].from, fences[0].to), `\`\`\`canvas h=520\n${sampleJson}\n\`\`\``);

  assert.equal(fences[1].ordinal, 1);
  assert.equal(fences[1].startLine, 9);
  assert.equal(fences[1].endLine, 11);
  assert.equal(fences[1].height, DEFAULT_INLINE_CANVAS_HEIGHT);
});

test('mermaid helpers detect fence headers, diagram kinds, and sanitize SVG safely', () => {
  assert.equal(isMermaidFenceHeader('```mermaid'), true);
  assert.equal(isMermaidFenceHeader('  ```MERMAID  '), true);
  assert.equal(isMermaidFenceHeader('````mermaid'), true);
  assert.equal(isMermaidFenceHeader('```ts'), false);
  assert.equal(isMermaidFenceHeader('```canvas'), false);

  assert.equal(detectMermaidDiagramKind(DEFAULT_MERMAID_TEMPLATE), 'Flowchart');
  assert.equal(
    detectMermaidDiagramKind('%% comment\n---\ntitle: Auth\n---\nsequenceDiagram\n  A->>B: Hi'),
    'Sequence'
  );
  assert.equal(detectMermaidDiagramKind('stateDiagram-v2\n  [*] --> Ready'), 'State');
  assert.equal(detectMermaidDiagramKind('erDiagram\n  USER ||--o{ NOTE : owns'), 'ER Diagram');
  assert.equal(detectMermaidDiagramKind('gantt\n  title Plan'), 'Gantt');

  const dirty =
    '<svg viewBox="0 0 10 10"><script>alert(1)</script><a href="javascript:alert(2)" onclick="evil()"><rect width="5" height="5"/></a></svg>';
  const clean = sanitizeMermaidSvg(dirty);
  assert.equal(clean.includes('<script'), false);
  assert.equal(clean.includes('onclick'), false);
  assert.equal(clean.includes('javascript:'), false);
  assert.equal(clean.includes('<rect width="5" height="5"/>'), true);
});

test('splitMarkdownWithMermaidSegments isolates closed mermaid fences while preserving normal code blocks and streaming fences', () => {
  const md = [
    '# System Flow',
    '```ts',
    'const mermaidLike = "```mermaid";',
    '```',
    '```mermaid',
    'flowchart LR',
    '  Client --> Gateway',
    '```',
    'Trailing text',
    '```mermaid',
    'flowchart TD',
    '  Streaming --> Incomplete',
  ].join('\n');

  const segs = splitMarkdownWithMermaidSegments(md);
  assert.equal(segs.length, 3);
  assert.equal(segs[0].kind, 'markdown');
  assert.equal(segs[0].text.includes('const mermaidLike'), true);
  assert.equal(segs[1].kind, 'mermaid');
  assert.equal(segs[1].code, 'flowchart LR\n  Client --> Gateway');
  assert.equal(segs[2].kind, 'markdown');
  assert.equal(segs[2].text.includes('Streaming --> Incomplete'), true);
});

test('findMermaidFences locates mermaid blocks in documents while skipping canvas and code fences', () => {
  const doc = [
    '# Architecture',
    '```canvas',
    '{"version":1,"viewport":{"x":0,"y":0,"zoom":1},"nodes":[],"connectors":[],"strokes":[]}',
    '```',
    '```mermaid',
    'flowchart LR',
    '  A --> B',
    '```',
    '```ts',
    'export const x = 1;',
    '```',
    '```mermaid',
    'sequenceDiagram',
    '  User->>API: Request',
    '```',
  ].join('\n');

  const fences = findMermaidFences(doc);
  assert.equal(fences.length, 2);
  assert.equal(fences[0].ordinal, 0);
  assert.equal(fences[0].startLine, 5);
  assert.equal(fences[0].endLine, 8);
  assert.equal(fences[0].code, 'flowchart LR\n  A --> B');

  assert.equal(fences[1].ordinal, 1);
  assert.equal(fences[1].startLine, 12);
  assert.equal(fences[1].endLine, 15);
  assert.equal(fences[1].code, 'sequenceDiagram\n  User->>API: Request');
});

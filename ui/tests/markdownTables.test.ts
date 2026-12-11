import test from 'node:test';
import assert from 'node:assert/strict';
import {
  findMarkdownTables,
  parseTableSeparatorRow,
  renderMarkdownTableHtml,
  renderTableCellHtml,
  splitTableRowCells,
} from '../src/utils/markdownTables.ts';
import { renderMarkdown } from '../src/utils/markdown.ts';

const FARVEGUR_TABLE = [
  '| Data domain | Single writer of truth | Storage & replication path | Touched by Farvegur? |',
  '| --- | --- | --- | --- |',
  '| Accounts, identity, API keys, billing, entitlements, quotas | Global plane | Global HA store; read-only snapshots cached downward by PoPs as needed | **No** |',
  '| PoP registry, liveness heartbeats, Farvegur state/lag | Global plane (`global-registry`) | Global HA store (updated by PoP heartbeats + health probes) | **No** |',
  "| Desired resource state (`desired_vms`, monotonic `generation`) | Global plane | Global HA store → pushed/pulled downward into PoP's excluded local namespace | **No** |",
  '| Observed resource state (`observed_vms`, lifecycle events, errors) | Regional PoP | Local Spoke MongoDB RS → **Farvegur** → Global Hub MongoDB (`{ dc: 1, _id: 1 }`) | **Yes** |',
  '| Regional capacity summaries & usage/billing ledger | Regional PoP | Local Spoke MongoDB RS → **Farvegur** → Global Hub MongoDB | **Yes** |',
  '| High-frequency telemetry (CPU/net metrics, logs, serial console) | Regional PoP | Dedicated observability pipeline (Prometheus/OTel) — **never MongoDB** | **No** |',
  '| Data-plane state (VM root/data disks, volumes, custom images) | Regional PoP / Storage layer | Separate object/block replication pipeline (outside MongoDB) | **No** |',
].join('\n');

test('findMarkdownTables parses real multi-column GFM tables with inline code and bold cells', () => {
  const doc = `# Architecture\n\n${FARVEGUR_TABLE}\n\nClosing note.`;
  const tables = findMarkdownTables(doc);
  assert.equal(tables.length, 1);

  const tbl = tables[0];
  assert.equal(tbl.headers.length, 4);
  assert.deepEqual(tbl.headers, [
    'Data domain',
    'Single writer of truth',
    'Storage & replication path',
    'Touched by Farvegur?',
  ]);
  assert.equal(tbl.rows.length, 7);
  assert.equal(tbl.startLine, 3);
  assert.equal(tbl.endLine, 11);
  assert.equal(tbl.rows[3][3], '**Yes**');
  assert.equal(doc.slice(tbl.from, tbl.to), FARVEGUR_TABLE);

  const html = renderMarkdownTableHtml(tbl, { interactiveRows: true });
  assert.equal(html.includes('<table class="md-table">'), true);
  assert.equal(html.includes('<code class="md-inline-code">global-registry</code>'), true);
  assert.equal(html.includes('<code class="md-inline-code">{ dc: 1, _id: 1 }</code>'), true);
  assert.equal(html.includes('<strong>Farvegur</strong>'), true);
  assert.equal(html.includes('<strong>Yes</strong>'), true);
  assert.equal(html.includes('data-table-line="3"'), true);
  assert.equal(html.includes('data-table-line="5"'), true);
});

test('splitTableRowCells preserves escaped pipes and pipes inside inline code spans', () => {
  assert.deepEqual(splitTableRowCells('| `a | b` | left \\| right | plain |'), [
    '`a | b`',
    'left | right',
    'plain',
  ]);
  assert.deepEqual(parseTableSeparatorRow('| :--- | :---: | ---: | --- |'), [
    'left',
    'center',
    'right',
    null,
  ]);
  assert.equal(parseTableSeparatorRow('| not | a | separator |'), null);
});

test('findMarkdownTables ignores pipe tables inside fenced code blocks', () => {
  const doc = [
    '```markdown',
    '| A | B |',
    '| --- | --- |',
    '| 1 | 2 |',
    '```',
    '',
    '| Real | Col |',
    '| :--- | ---: |',
    '| X | 42 |',
  ].join('\n');

  const tables = findMarkdownTables(doc);
  assert.equal(tables.length, 1);
  assert.deepEqual(tables[0].headers, ['Real', 'Col']);
  assert.deepEqual(tables[0].alignments, ['left', 'right']);
});

test('renderTableCellHtml is XSS-safe and renderMarkdown renders GFM tables cleanly', () => {
  const safeCell = renderTableCellHtml('<script>alert(1)</script> [bad](javascript:alert(2)) [ok](https://example.com)');
  assert.equal(safeCell.includes('<script>'), false);
  assert.equal(safeCell.includes('href="javascript:'), false);
  assert.equal((safeCell.match(/<a\b/g) || []).length, 1);
  assert.equal(safeCell.includes('href="https://example.com"'), true);

  const rendered = renderMarkdown(FARVEGUR_TABLE);
  assert.equal(rendered.includes('<table class="md-table">'), true);
  assert.equal(rendered.includes('<th>Data domain</th>'), true);
  assert.equal(rendered.includes('<strong>never MongoDB</strong>'), true);
});

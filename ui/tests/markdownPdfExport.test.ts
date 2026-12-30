import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildMarkdownPdfBytes,
  parseInlineSpans,
  parseMarkdownBlocks,
  splitMarkdownTableRow,
} from '../src/utils/markdownPdfExport.ts';
import { sanitizePdfFilename } from '../src/utils/canvasPdfExport.ts';

function assertValidMultiPagePdf(bytes: Uint8Array, minPages = 1): { pageCount: number; latin1: string } {
  const latin1 = new TextDecoder('latin1').decode(bytes);
  assert.ok(latin1.startsWith('%PDF-1.4\n'), 'PDF must start with %PDF-1.4 header');
  assert.ok(latin1.trimEnd().endsWith('%%EOF'), 'PDF must end with %%EOF');

  const startxrefMatch = latin1.match(/startxref\n(\d+)\n%%EOF/);
  assert.ok(startxrefMatch, 'PDF must contain startxref offset');
  const xrefOffset = Number(startxrefMatch[1]);
  assert.equal(
    latin1.slice(xrefOffset, xrefOffset + 4),
    'xref',
    `startxref offset ${xrefOffset} must point directly to "xref"`
  );

  const xrefSection = latin1.slice(xrefOffset);
  const trailerIdx = xrefSection.indexOf('trailer');
  assert.ok(trailerIdx > 0, 'PDF must contain trailer after xref');
  const lines = xrefSection.slice(0, trailerIdx).trim().split('\n');
  const totalObjs = Number(lines[1].split(' ')[1]);
  assert.ok(totalObjs >= 8, `Expected >= 8 PDF objects, got ${totalObjs}`);

  for (let objNum = 1; objNum < totalObjs; objNum += 1) {
    const entry = lines[2 + objNum];
    const [offsetStr, genStr, flag] = entry.trim().split(/\s+/);
    assert.equal(genStr, '00000');
    assert.equal(flag, 'n');
    const off = Number(offsetStr);
    assert.ok(
      latin1.slice(off, off + 24).startsWith(`${objNum} 0 obj\n`),
      `Object ${objNum} offset ${off} mismatch: found ${JSON.stringify(latin1.slice(off, off + 24))}`
    );
  }

  const countMatch = latin1.match(/\/Type \/Pages \/Kids \[[^\]]+\] \/Count (\d+)/);
  assert.ok(countMatch, 'PDF must contain Pages object with /Count');
  const pageCount = Number(countMatch[1]);
  assert.ok(pageCount >= minPages, `Expected >= ${minPages} pages, got ${pageCount}`);
  return { pageCount, latin1 };
}

test('parseMarkdownBlocks and parseInlineSpans parse frontmatter, headings, lists, checkboxes, GFM tables, code, mermaid, and inline canvas', () => {
  const md = [
    '---',
    'title: Ignored Frontmatter',
    'tags: [spec, pdf]',
    '---',
    '',
    '# Replication Architecture',
    '',
    'This spec covers **global HA**, *regional PoPs*, `global-registry`, ~~deprecated~~, and [Docs](https://example.com).',
    '',
    '> Key invariant: keep control plane authoritative.',
    '',
    '- [x] Verify **Farvegur** pipeline',
    '- [ ] Add multi-page PDF export',
    '  - Nested bullet detail',
    '1. First ordered step',
    '2. Second ordered step',
    '',
    '| Data domain | Single writer | Touched by Farvegur? |',
    '| --- | --- | --- |',
    '| Accounts & billing | Global plane | **No** |',
    '| Observed VMs | Regional PoP | **Yes** |',
    '',
    '```ts',
    'export const ok = true;',
    '```',
    '',
    '```mermaid',
    'flowchart LR',
    '  PoP --> Hub',
    '```',
    '',
    '```metrodeck-canvas',
    '{"version":1,"nodes":[{"id":"n1","type":"shape","x":0,"y":0,"w":140,"h":60,"text":"API Gateway","color":"sky"}],"connectors":[],"strokes":[]}',
    '```',
    '',
    '---',
  ].join('\n');

  const blocks = parseMarkdownBlocks(md);
  const types = blocks.map((b) => b.type);
  assert.deepEqual(types, [
    'heading',
    'paragraph',
    'blockquote',
    'list-item',
    'list-item',
    'list-item',
    'list-item',
    'list-item',
    'table',
    'code',
    'mermaid',
    'canvas',
    'hr',
  ]);

  assert.deepEqual(splitMarkdownTableRow('| A \\| B | C |'), ['A | B', 'C']);

  const spans = parseInlineSpans('Use **bold**, *italics*, `code`, ~~old~~, and [MetroDeck](https://metrodeck.dev).');
  assert.ok(spans.some((s) => s.style === 'bold' && s.text === 'bold'));
  assert.ok(spans.some((s) => s.style === 'italic' && s.text === 'italics'));
  assert.ok(spans.some((s) => s.style === 'code' && s.text === 'code'));
  assert.ok(spans.some((s) => s.style === 'strike' && s.text === 'old'));
  assert.ok(spans.some((s) => s.style === 'link' && s.text === 'MetroDeck'));
});

test('buildMarkdownPdfBytes generates valid multi-page PDF-1.4 with exact xref offsets, repeating table headers, and embedded diagram images', () => {
  const fakeJpeg = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0xff, 0xd9]);

  // Construct a rich multi-page document with a 35-row GFM table so pagination + header repeat trigger
  const tableRows = Array.from({ length: 35 }, (_, idx) =>
    `| Domain ${idx + 1} | Regional PoP \`spoke-${idx + 1}\` | **${idx % 2 === 0 ? 'Yes' : 'No'}** |`
  );
  const md = [
    '# Farvegur Data Plane Spec',
    '',
    'Summary paragraph with **bold** and `inline_code` tokens.',
    '',
    '- [x] Task completed cleanly',
    '- [ ] Follow-up audit',
    '',
    '| Data domain | Storage & replication path | Touched by Farvegur? |',
    '| --- | --- | --- |',
    ...tableRows,
    '',
    '```mermaid',
    'flowchart LR',
    '  Spoke --> Farvegur --> Hub',
    '```',
    '',
    '```canvas',
    '{"version":1,"nodes":[{"id":"n1","type":"shape","x":0,"y":0,"w":140,"h":60,"text":"Hub DB","color":"emerald"}],"connectors":[],"strokes":[]}',
    '```',
  ].join('\n');

  const pdfBytes = buildMarkdownPdfBytes(md, {
    title: 'Farvegur Spec',
    exportedAt: '2026-12-16',
    mermaidImages: {
      0: { bytes: fakeJpeg, width: 420, height: 220 },
    },
    canvasImages: {
      0: { bytes: fakeJpeg, width: 480, height: 260 },
    },
  });

  const { pageCount, latin1 } = assertValidMultiPagePdf(pdfBytes, 2);
  assert.ok(latin1.includes('(Farvegur Spec) Tj'), 'PDF should include document title');
  assert.ok(latin1.includes(`(Page 1 of ${pageCount}) Tj`), 'PDF should include Page 1 footer');
  assert.ok(latin1.includes(`(Page ${pageCount} of ${pageCount}) Tj`), 'PDF should include final page footer');
  assert.ok(latin1.includes('/Subtype /Image'), 'PDF should embed diagram JPEG XObjects');
  assert.ok(latin1.includes('/Im0 Do'), 'PDF should draw Mermaid XObject');
  assert.ok(latin1.includes('/Im1 Do'), 'PDF should draw Inline Canvas XObject');
  // Table header should appear at least twice because table spans pages
  const headerOccurrences = latin1.split('(Touched by Farvegur?) Tj').length - 1;
  assert.ok(
    headerOccurrences >= 2,
    `Expected table header to repeat across page break, found ${headerOccurrences} occurrence(s)`
  );
});

test('buildMarkdownPdfBytes handles empty notes and sanitizePdfFilename strips .md and .context.md cleanly', () => {
  const emptyBytes = buildMarkdownPdfBytes('', { title: 'Blank.md', exportedAt: '2026-12-16' });
  const { latin1 } = assertValidMultiPagePdf(emptyBytes, 1);
  assert.ok(latin1.includes('(Empty Markdown note.) Tj'));

  assert.equal(sanitizePdfFilename('Architecture.md'), 'Architecture.pdf');
  assert.equal(sanitizePdfFilename('Architecture.context.md'), 'Architecture.context.pdf');
  assert.equal(sanitizePdfFilename('Design/Spec: v1.md'), 'Design-Spec- v1.pdf');

  // Verify high-contrast white-theme PDF palette (deep ink body + crisp slate table header/borders, no pale #94A3B8 footers)
  const contrastPdf = new TextDecoder('latin1').decode(
    buildMarkdownPdfBytes('# Contrast\n\nBody text with `code`.\n\n| A | B |\n| --- | --- |\n| 1 | 2 |', {
      title: 'Contrast Note',
      exportedAt: '2026-12-19',
    })
  );
  // Footer uses #475569 (0.28 0.33 0.41 rg), not washed-out #94A3B8 (0.58 0.64 0.72 rg)
  assert.ok(contrastPdf.includes('0.28 0.33 0.41 rg'), 'Footer/header text should use crisp #475569 slate');
  assert.ok(!contrastPdf.includes('0.58 0.64 0.72 rg'), 'Footer/header text should not use pale #94A3B8');
  // Table header uses #D8E2EF (0.85 0.89 0.94 rg), not barely-visible #F1F5F9
  assert.ok(contrastPdf.includes('0.85 0.89 0.94 rg'), 'Table header should use crisp #D8E2EF shading');
});

function extractPdfPageStreams(latin1: string): string[] {
  const streams: string[] = [];
  const re = /<< \/Length \d+ >>\nstream\n([\s\S]*?)\nendstream/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(latin1)) !== null) {
    streams.push(m[1]);
  }
  return streams;
}

test('buildMarkdownPdfBytes supports explicit page breaks, keeps headings attached to tables/code, and prevents mid-block splits', () => {
  // 1. Explicit page breaks (`<!-- pagebreak -->`, `\pagebreak`, `<div style="page-break-after: always"></div>`)
  const explicitMd = [
    '# Chapter One',
    '',
    'First page body.',
    '',
    '<!-- pagebreak -->',
    '<!-- pagebreak -->', // consecutive directive must NOT create a blank page
    '',
    '# Chapter Two',
    '',
    'Second page body.',
    '',
    '\\pagebreak',
    '',
    '# Chapter Three',
    '',
    'Third page body.',
    '',
    '<div style="page-break-after: always"></div>',
    '',
    '# Chapter Four',
    '',
    'Fourth page body.',
  ].join('\n');

  const parsedBlocks = parseMarkdownBlocks(explicitMd);
  assert.equal(parsedBlocks.filter((b) => b.type === 'page-break').length, 4);

  const explicitPdf = buildMarkdownPdfBytes(explicitMd, {
    title: 'Paged Spec',
    exportedAt: '2026-12-29',
  });
  const { pageCount: explicitPages, latin1: explicitText } = assertValidMultiPagePdf(explicitPdf, 4);
  assert.equal(explicitPages, 4, 'Consecutive pagebreaks must not create blank pages');
  const explicitStreams = extractPdfPageStreams(explicitText);
  assert.equal(explicitStreams.length, 4);
  assert.ok(explicitStreams[0].includes('(Chapter One) Tj'));
  assert.ok(explicitStreams[1].includes('(Chapter Two) Tj'));
  assert.ok(explicitStreams[2].includes('(Chapter Three) Tj'));
  assert.ok(explicitStreams[3].includes('(Chapter Four) Tj'));

  // 2. Keep heading + compact code block together on the same page instead of orphaning the heading
  const fillerParagraphs = Array.from(
    { length: 14 },
    (_, i) => `Filler paragraph ${i + 1}: This fills the first page cleanly so the upcoming section sits near the bottom margin of page one.`
  ).join('\n\n');

  const keepTogetherMd = [
    '# Intro',
    '',
    fillerParagraphs,
    '',
    '## Deployment Script',
    '',
    '```bash',
    'line 1',
    'line 2',
    'line 3',
    'line 4',
    'line 5',
    'line 6',
    'line 7',
    'line 8',
    '```',
  ].join('\n');

  const keepPdf = buildMarkdownPdfBytes(keepTogetherMd, {
    title: 'Keep Heading With Code',
    exportedAt: '2026-12-29',
  });
  const { pageCount: keepPages, latin1: keepText } = assertValidMultiPagePdf(keepPdf, 2);
  assert.equal(keepPages, 2);
  const keepStreams = extractPdfPageStreams(keepText);
  // Heading and ALL 8 lines of its compact code block must stay together on Page 2 (not orphaned on Page 1!)
  assert.equal(
    keepStreams[0].includes('(Deployment Script) Tj'),
    false,
    'Heading must move to Page 2 with its code block instead of being orphaned on Page 1'
  );
  assert.ok(keepStreams[1].includes('(Deployment Script) Tj'));
  assert.ok(keepStreams[1].includes('(line 1) Tj'));
  assert.ok(keepStreams[1].includes('(line 8) Tj'));

  // 3. Keep heading + compact table together on the same page
  const keepTableMd = [
    '# Overview',
    '',
    fillerParagraphs,
    '',
    '## Compact Summary Table',
    '',
    '| Service | Port | Owner |',
    '| --- | --- | --- |',
    '| Gateway | 443 | Edge |',
    '| Auth | 8443 | Security |',
    '| Ledger | 5432 | Core |',
    '| Worker | 9000 | Compute |',
  ].join('\n');

  const tablePdf = buildMarkdownPdfBytes(keepTableMd, {
    title: 'Keep Heading With Table',
    exportedAt: '2026-12-29',
  });
  const { pageCount: tablePages, latin1: tableText } = assertValidMultiPagePdf(tablePdf, 2);
  assert.equal(tablePages, 2);
  const tableStreams = extractPdfPageStreams(tableText);
  assert.equal(
    tableStreams[0].includes('(Compact Summary Table) Tj'),
    false,
    'Heading must move to Page 2 with its compact table'
  );
  assert.ok(tableStreams[1].includes('(Compact Summary Table) Tj'));
  assert.ok(tableStreams[1].includes('(Gateway) Tj'));
  assert.ok(tableStreams[1].includes('(Worker) Tj'));
});

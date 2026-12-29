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

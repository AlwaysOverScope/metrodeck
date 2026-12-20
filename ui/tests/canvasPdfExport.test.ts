import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildBoardPdfBytes,
  buildBoardSvgMarkup,
  computeBoardExportBounds,
  filterBoardToSelection,
  parseBoardJsonForExport,
  resolveSelectionExportTitle,
  sanitizePdfFilename,
  sanitizePdfText,
  sanitizePngFilename,
  type ExportBoardState,
} from '../src/utils/canvasPdfExport.ts';
import { CANVAS_SHAPES } from '../src/utils/canvasShapes.ts';

function assertValidPdfStructure(bytes: Uint8Array) {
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

  // Verify every non-free xref entry points to the exact byte offset of its object header
  const xrefSection = latin1.slice(xrefOffset);
  const trailerIdx = xrefSection.indexOf('trailer');
  assert.ok(trailerIdx > 0, 'PDF must contain trailer after xref');
  const lines = xrefSection.slice(0, trailerIdx).trim().split('\n');
  const countLine = lines[1].split(' ');
  const totalObjs = Number(countLine[1]);
  assert.ok(totalObjs >= 8, `Expected >= 8 PDF objects, got ${totalObjs}`);

  for (let objNum = 1; objNum < totalObjs; objNum += 1) {
    const entry = lines[2 + objNum];
    const [offsetStr, genStr, flag] = entry.trim().split(/\s+/);
    assert.equal(genStr, '00000');
    assert.equal(flag, 'n');
    const off = Number(offsetStr);
    assert.ok(
      latin1.slice(off, off + 20).startsWith(`${objNum} 0 obj\n`),
      `Object ${objNum} offset ${off} mismatch: found ${JSON.stringify(latin1.slice(off, off + 20))}`
    );
  }
}

test('buildBoardPdfBytes produces a valid PDF-1.4 with exact xref offsets for all 10 shapes, sections, stickies, connectors, strokes, and mermaid', () => {
  const shapeNodes = CANVAS_SHAPES.map((s, idx) => ({
    id: `shape-${s.id}`,
    type: 'shape' as const,
    x: 80 + (idx % 5) * 230,
    y: 120 + Math.floor(idx / 5) * 180,
    w: s.defaultW,
    h: s.defaultH,
    text: `${s.label} Node`,
    color: (['amber', 'sky', 'emerald', 'rose', 'violet', 'slate'] as const)[idx % 6],
    shape: s.id,
  }));

  const board: ExportBoardState = {
    version: 1,
    nodes: [
      {
        id: 'sec-1',
        type: 'section',
        x: 40,
        y: 60,
        w: 1240,
        h: 480,
        text: 'Core Architecture',
        color: 'sky',
      },
      ...shapeNodes,
      {
        id: 'sticky-1',
        type: 'sticky',
        x: 80,
        y: 580,
        w: 220,
        h: 140,
        text: 'Check latency budget -> keep under 50ms\nVerify failover.',
        color: 'amber',
      },
      {
        id: 'text-1',
        type: 'text',
        x: 340,
        y: 590,
        w: 260,
        h: 60,
        text: 'Production Traffic Flow — Region A',
        color: 'slate',
      },
      {
        id: 'mermaid-1',
        type: 'mermaid',
        x: 640,
        y: 560,
        w: 320,
        h: 200,
        text: 'flowchart LR\n  API --> Queue\n  Queue --> Worker',
        color: 'violet',
      },
    ],
    connectors: [
      {
        id: 'c-1',
        fromId: 'shape-rect',
        toId: 'shape-database',
        label: 'SQL Write',
        color: 'sky',
        direction: 'forward',
        fromAnchor: 'right',
        toAnchor: 'left',
      },
      {
        id: 'c-2',
        fromId: 'shape-cloud',
        toId: 'shape-hexagon',
        label: 'gRPC Sync',
        color: 'emerald',
        direction: 'both',
      },
      {
        id: 'c-3',
        fromId: 'shape-pill',
        toId: '',
        toPoint: { x: 1120, y: 650 },
        color: 'rose',
        direction: 'backward',
      },
      {
        id: 'c-4',
        fromId: 'shape-diamond',
        toId: 'shape-circle',
        color: 'slate',
        direction: 'none',
      },
    ],
    strokes: [
      {
        id: 'st-1',
        color: 'rose',
        width: 3,
        points: [
          [90, 740],
          [140, 760],
          [210, 735],
        ],
      },
    ],
  };

  const pdfBytes = buildBoardPdfBytes(board, {
    title: 'System Architecture Diagram',
    theme: 'light',
    exportedAt: '2026-12-15',
  });

  assertValidPdfStructure(pdfBytes);

  const text = new TextDecoder('latin1').decode(pdfBytes);
  assert.ok(text.includes('(System Architecture Diagram) Tj'), 'PDF should include board title');
  assert.ok(text.includes('(Core Architecture) Tj'), 'PDF should include section title');
  assert.ok(text.includes('(Database Node) Tj'), 'PDF should include database shape label');
  assert.ok(text.includes('(SQL Write) Tj'), 'PDF should include connector label');
  assert.ok(text.includes('(gRPC Sync) Tj'), 'PDF should include bidirectional connector label');
  assert.ok(text.includes('(Mermaid * Flowchart) Tj'), 'PDF should include Mermaid header fallback');
});

test('buildBoardPdfBytes embeds JPEG XObject cleanly for rendered Mermaid snapshots and supports empty boards', () => {
  const fakeJpeg = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0xff, 0xd9]);
  const board: ExportBoardState = {
    version: 1,
    nodes: [
      {
        id: 'm-snap',
        type: 'mermaid',
        x: 20,
        y: 20,
        w: 360,
        h: 240,
        text: 'sequenceDiagram\n  A->>B: Ping',
        color: 'sky',
      },
    ],
    connectors: [],
    strokes: [],
  };

  const withImg = buildBoardPdfBytes(board, {
    title: 'Sequence Snap',
    mermaidImages: {
      'm-snap': { bytes: fakeJpeg, width: 320, height: 200 },
    },
  });
  assertValidPdfStructure(withImg);
  const latin1 = new TextDecoder('latin1').decode(withImg);
  assert.ok(latin1.includes('/Subtype /Image'), 'PDF should embed Mermaid JPEG XObject');
  assert.ok(latin1.includes('/Im0 Do'), 'Content stream should draw /Im0 XObject');

  // Empty board still produces a valid PDF with notice
  const emptyPdf = buildBoardPdfBytes(parseBoardJsonForExport('{}'), { title: 'Blank Board' });
  assertValidPdfStructure(emptyPdf);
  assert.ok(new TextDecoder('latin1').decode(emptyPdf).includes('(Empty diagram board) Tj'));
});

test('sanitizePdfFilename, sanitizePdfText, and computeBoardExportBounds handle edge cases', () => {
  assert.equal(sanitizePdfFilename('System/Arch: v2.board.json'), 'System-Arch- v2.pdf');
  assert.equal(sanitizePdfFilename('   '), 'diagram-note.pdf');
  assert.equal(sanitizePdfFilename('Flow.pdf'), 'Flow.pdf');

  assert.equal(sanitizePdfText('A → B — “fast” …'), 'A -> B -- "fast" ...');

  const emptyBounds = computeBoardExportBounds({ nodes: [], connectors: [], strokes: [] });
  assert.equal(emptyBounds.isEmpty, true);
  assert.ok(emptyBounds.width > 0 && emptyBounds.height > 0);
});

test('buildBoardSvgMarkup renders standalone taint-free SVG for PNG export across all 10 shapes, connectors, strokes, mermaid snapshots, and empty boards', () => {
  const shapeNodes = CANVAS_SHAPES.map((s, idx) => ({
    id: `shape-${s.id}`,
    type: 'shape' as const,
    x: 80 + (idx % 5) * 230,
    y: 120 + Math.floor(idx / 5) * 180,
    w: s.defaultW,
    h: s.defaultH,
    text: `${s.label} <A&B>`,
    color: (['amber', 'sky', 'emerald', 'rose', 'violet', 'slate'] as const)[idx % 6],
    shape: s.id,
  }));

  const board: ExportBoardState = {
    version: 1,
    nodes: [
      {
        id: 'sec-1',
        type: 'section',
        x: 40,
        y: 60,
        w: 1240,
        h: 480,
        text: 'Core & Edge Architecture',
        color: 'sky',
      },
      ...shapeNodes,
      {
        id: 'sticky-1',
        type: 'sticky',
        x: 80,
        y: 580,
        w: 220,
        h: 140,
        text: 'Check latency < 50ms\nVerify failover.',
        color: 'amber',
      },
      {
        id: 'text-1',
        type: 'text',
        x: 340,
        y: 590,
        w: 260,
        h: 60,
        text: 'Traffic Flow "Region A"',
        color: 'slate',
      },
      {
        id: 'mermaid-fallback',
        type: 'mermaid',
        x: 640,
        y: 560,
        w: 320,
        h: 200,
        text: 'flowchart LR\n  API --> Queue',
        color: 'violet',
      },
      {
        id: 'mermaid-snap',
        type: 'mermaid',
        x: 980,
        y: 560,
        w: 320,
        h: 200,
        text: 'sequenceDiagram\n  A->>B: Ping',
        color: 'sky',
      },
    ],
    connectors: [
      {
        id: 'c-1',
        fromId: 'shape-rect',
        toId: 'shape-database',
        label: 'SQL & Write',
        color: 'sky',
        direction: 'forward',
        fromAnchor: 'right',
        toAnchor: 'left',
      },
      {
        id: 'c-2',
        fromId: 'shape-cloud',
        toId: 'shape-hexagon',
        label: 'gRPC Sync',
        color: 'emerald',
        direction: 'both',
      },
      {
        id: 'c-3',
        fromId: 'shape-pill',
        toId: '',
        toPoint: { x: 1120, y: 650 },
        color: 'rose',
        direction: 'backward',
      },
      {
        id: 'c-4',
        fromId: 'shape-diamond',
        toId: 'shape-circle',
        color: 'slate',
        direction: 'none',
      },
    ],
    strokes: [
      {
        id: 'st-1',
        color: 'rose',
        width: 3,
        points: [
          [90, 740],
          [140, 760],
          [210, 735],
        ],
      },
    ],
  };

  const fakeDataUrl = 'data:image/jpeg;base64,/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAA==';
  const rendered = buildBoardSvgMarkup(board, {
    title: 'Arch <v2> & Notes',
    theme: 'light',
    exportedAt: '2026-12-15',
    mermaidDataUrls: {
      'mermaid-snap': fakeDataUrl,
    },
  });

  assert.ok(rendered.width > 400 && rendered.height > 300);
  assert.ok(rendered.svg.startsWith('<svg xmlns="http://www.w3.org/2000/svg"'));
  assert.ok(rendered.svg.endsWith('</svg>'));
  assert.ok(
    !rendered.svg.includes('<foreignObject'),
    'Standalone PNG SVG must avoid <foreignObject> to prevent canvas tainting'
  );
  assert.ok(rendered.svg.includes('Arch &lt;v2&gt; &amp; Notes'), 'Title should be XML-escaped');
  assert.ok(rendered.svg.includes('Core &amp; Edge Architecture'), 'Section title should be rendered');
  assert.ok(rendered.svg.includes('Database &lt;A&amp;B&gt;'), 'Shape label should be XML-escaped');
  assert.ok(rendered.svg.includes('SQL &amp; Write'), 'Connector label should be XML-escaped');
  assert.ok(rendered.svg.includes('gRPC Sync'), 'Bidirectional connector label should be rendered');
  assert.ok(rendered.svg.includes('Mermaid · Flowchart'), 'Fallback Mermaid card should show kind');
  assert.ok(
    rendered.svg.includes('<image ') && rendered.svg.includes(`href="${fakeDataUrl}"`),
    'Rendered Mermaid snapshot should embed data URL <image>'
  );

  // Empty board still renders cleanly
  const emptySvg = buildBoardSvgMarkup(parseBoardJsonForExport('{}'), { title: 'Empty PNG' });
  assert.ok(emptySvg.svg.startsWith('<svg '));
  assert.ok(emptySvg.svg.includes('Empty diagram board'));
});

test('sanitizePngFilename handles extensions, path chars, and blank titles', () => {
  assert.equal(sanitizePngFilename('System/Arch: v2.board.json'), 'System-Arch- v2.png');
  assert.equal(sanitizePngFilename('   '), 'diagram-note.png');
  assert.equal(sanitizePngFilename('Flow.png'), 'Flow.png');
  assert.equal(sanitizePngFilename('ArchitectureDiagram'), 'ArchitectureDiagram.png');
});

test('white-theme diagram SVG and PDF exports use high-contrast non-pale colors', () => {
  const board: ExportBoardState = {
    version: 1,
    nodes: [
      { id: 'sec-1', type: 'section', x: 0, y: 0, w: 400, h: 240, text: 'Control Plane', color: 'sky' },
      { id: 'sh-1', type: 'shape', x: 40, y: 60, w: 180, h: 80, text: 'API Gateway', color: 'sky', shape: 'rect' },
      { id: 'st-1', type: 'sticky', x: 240, y: 60, w: 140, h: 100, text: 'Latency note', color: 'amber' },
    ],
    connectors: [{ id: 'c1', fromId: 'sh-1', toId: 'st-1', color: 'sky', direction: 'forward' }],
    strokes: [],
  };

  const { svg } = buildBoardSvgMarkup(board, { title: 'Contrast Board', theme: 'light' });
  // Deep sky border (#0369A1 -> rgb(3, 105, 161)) and saturated sticky (#FDE047 -> rgb(253, 224, 71))
  assert.ok(svg.includes('rgb(3, 105, 161)'), 'Light export should use deep high-contrast sky border/arrow');
  assert.ok(svg.includes('rgb(253, 224, 71)'), 'Light export should use vivid amber sticky fill');
  assert.ok(svg.includes('rgb(51, 65, 85)'), 'Light export should use deep slate muted text (#334155)');
  assert.ok(!svg.includes('rgb(248, 250, 252)'), 'Light export header/mermaid chrome should not use pale #F8FAFC');
});

test('diagram PDF and SVG exports render first-class Markdown table nodes cleanly', () => {
  const board: ExportBoardState = {
    version: 1,
    nodes: [
      {
        id: 'tbl-1',
        type: 'table',
        x: 60,
        y: 80,
        w: 460,
        h: 220,
        text: [
          '| Component | Owner | SLA |',
          '| --- | --- | ---: |',
          '| Gateway | Platform | 99.99% |',
          '| Queue | Infra | 99.95% |',
        ].join('\n'),
        color: 'sky',
      },
    ],
    connectors: [],
    strokes: [],
  };

  const pdfBytes = buildBoardPdfBytes(board, { title: 'Table Diagram', theme: 'light' });
  const pdfText = new TextDecoder('latin1').decode(pdfBytes);
  assert.ok(pdfText.startsWith('%PDF-1.4'));
  assert.ok(pdfText.includes('Table * 3x3'), 'PDF should include Table header dimension badge');
  assert.ok(pdfText.includes('Component'), 'PDF should render table header text');
  assert.ok(pdfText.includes('Gateway'), 'PDF should render table body cell text');
  assert.ok(pdfText.includes('99.99%'), 'PDF should render table metric cell text');

  const { svg } = buildBoardSvgMarkup(board, { title: 'Table Diagram', theme: 'light' });
  assert.ok(svg.includes('Table · 3×3'), 'SVG should include Table header badge');
  assert.ok(svg.includes('Component'), 'SVG should include table headers');
  assert.ok(svg.includes('Gateway') && svg.includes('Queue'), 'SVG should include table body cells');
  assert.ok(svg.includes('<line '), 'SVG should draw crisp internal table grid lines');
});

test('diagram PDF and SVG exports render first-class API Flow sequence nodes cleanly', () => {
  const board: ExportBoardState = {
    version: 1,
    nodes: [
      {
        id: 'af-1',
        type: 'api_flow',
        x: 60,
        y: 60,
        w: 760,
        h: 440,
        text: JSON.stringify({
          version: 1,
          title: 'Payment Flow',
          services: [
            { id: 'web', name: 'Web Client', kind: 'client', color: 'sky' },
            { id: 'gw', name: 'API Gateway', kind: 'gateway', color: 'violet' },
            { id: 'pay', name: 'Payments', kind: 'service', color: 'emerald' },
          ],
          steps: [
            { id: 's1', from: 'web', to: 'gw', method: 'POST', label: '/v1/charge', kind: 'request', latency: '15 ms' },
            { id: 's2', from: 'gw', to: 'pay', method: 'gRPC', label: 'CaptureFunds', kind: 'request' },
            { id: 's3', from: 'pay', to: 'gw', method: '200 OK', label: 'Captured', kind: 'response' },
          ],
        }),
        color: 'sky',
      },
    ],
    connectors: [],
    strokes: [],
  };

  const pdfBytes = buildBoardPdfBytes(board, { title: 'API Sequence Board', theme: 'light' });
  const pdfText = new TextDecoder('latin1').decode(pdfBytes);
  assert.ok(pdfText.startsWith('%PDF-1.4'));
  assert.ok(pdfText.includes('Payment Flow'), 'PDF should render API flow title');
  assert.ok(pdfText.includes('API Gateway'), 'PDF should render vertical service names');
  assert.ok(pdfText.includes('/v1/charge'), 'PDF should render horizontal step action labels');

  const { svg } = buildBoardSvgMarkup(board, { title: 'API Sequence Board', theme: 'light' });
  assert.ok(svg.includes('Payment Flow · 3 svc · 3 steps'), 'SVG should render API flow card header');
  assert.ok(svg.includes('CaptureFunds'), 'SVG should embed API flow step labels');
  assert.ok(svg.includes('15 ms'), 'SVG should include step latency pill');
  assert.equal(svg.includes('<foreignObject'), false);
});

test('filterBoardToSelection tightly bounds single node, section with children, or node group', () => {
  const board: ExportBoardState = {
    version: 1,
    nodes: [
      { id: 'sec-auth', type: 'section', x: 50, y: 50, w: 420, h: 260, text: 'Auth Plane', color: 'sky' },
      { id: 'n-gw', type: 'shape', x: 80, y: 110, w: 140, h: 80, text: 'Gateway', color: 'sky', shape: 'rect', parentId: 'sec-auth' },
      { id: 'n-id', type: 'shape', x: 280, y: 110, w: 140, h: 80, text: 'Identity', color: 'violet', shape: 'database', parentId: 'sec-auth' },
      { id: 'n-out', type: 'sticky', x: 800, y: 600, w: 200, h: 150, text: 'Outside Note', color: 'amber' },
    ],
    connectors: [
      { id: 'c-in', fromId: 'n-gw', toId: 'n-id', label: 'Verify', color: 'sky', direction: 'forward' },
      { id: 'c-out', fromId: 'n-id', toId: 'n-out', label: 'External', color: 'rose', direction: 'forward' },
    ],
    strokes: [
      { id: 'st-in', color: 'sky', width: 2, points: [[100, 220], [160, 240]] },
      { id: 'st-out', color: 'rose', width: 2, points: [[820, 620], [880, 640]] },
    ],
  };

  // 1. Selecting a section exports the section + nested children + internal connector + internal stroke,
  //    excluding unrelated outside nodes/arrows/strokes and tightly bounding the section!
  const secFiltered = filterBoardToSelection(board, { nodeIds: ['sec-auth'] });
  assert.deepEqual(
    secFiltered.nodes.map((n) => n.id),
    ['sec-auth', 'n-gw', 'n-id']
  );
  assert.deepEqual(secFiltered.connectors.map((c) => c.id), ['c-in']);
  assert.deepEqual(secFiltered.strokes.map((s) => s.id), ['st-in']);
  const secBounds = computeBoardExportBounds(secFiltered);
  assert.equal(secBounds.minX, 50);
  assert.equal(secBounds.maxX, 470);
  assert.equal(
    resolveSelectionExportTitle('SystemArch', board, { nodeIds: ['sec-auth'] }),
    'SystemArch - Auth Plane'
  );

  // 2. Selecting a single node tightly bounds ONLY that node
  const singleFiltered = filterBoardToSelection(board, { nodeIds: ['n-out'] });
  assert.deepEqual(singleFiltered.nodes.map((n) => n.id), ['n-out']);
  assert.equal(singleFiltered.connectors.length, 0);
  assert.equal(singleFiltered.strokes.length, 0);
  const singleBounds = computeBoardExportBounds(singleFiltered);
  assert.equal(singleBounds.width, 200);
  assert.equal(singleBounds.height, 150);
  assert.equal(
    resolveSelectionExportTitle('SystemArch', board, { nodeIds: ['n-out'] }),
    'SystemArch - Outside Note'
  );

  // 3. Selecting a group of nodes includes connectors between them and uses "Selection" title
  const groupFiltered = filterBoardToSelection(board, { nodeIds: ['n-gw', 'n-id'] });
  assert.deepEqual(groupFiltered.nodes.map((n) => n.id), ['n-gw', 'n-id']);
  assert.deepEqual(groupFiltered.connectors.map((c) => c.id), ['c-in']);
  assert.equal(
    resolveSelectionExportTitle('SystemArch', board, { nodeIds: ['n-gw', 'n-id'] }),
    'SystemArch - Selection'
  );

  const pdfBytes = buildBoardPdfBytes(singleFiltered, {
    title: resolveSelectionExportTitle('SystemArch', board, { nodeIds: ['n-out'] }),
    theme: 'light',
  });
  const pdfText = new TextDecoder('latin1').decode(pdfBytes);
  assertValidPdfStructure(pdfBytes);
  assert.ok(pdfText.includes('Outside Note'), 'Selected node PDF must include selected node text');
  assert.equal(pdfText.includes('Auth Plane'), false, 'Selected node PDF must omit unselected section');
});

import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  classifyDroppedPayload,
  extractMermaidFromDropText,
  getDefaultNodeDimensions,
  parseDroppedMetroDeckEntry,
} from '../src/utils/canvasDrop.ts';

describe('canvasDrop', () => {
  it('classifies MetroDeck sidebar entries into sections, shapes, and linked stickies', () => {
    const folder = classifyDroppedPayload({
      entryJson: JSON.stringify({ rel_path: 'Architecture/API', name: 'API', kind: 'folder' }),
    });
    assert.equal(folder?.type, 'section');
    assert.equal(folder?.text, 'API');

    const board = classifyDroppedPayload({
      entryJson: JSON.stringify({
        rel_path: 'Architecture/System.board.json',
        name: 'System.board.json',
        kind: 'file',
        isBoard: true,
      }),
    });
    assert.equal(board?.type, 'shape');
    assert.ok(board?.text.includes('[[System]]'));

    const note = classifyDroppedPayload({
      entryJson: JSON.stringify({
        rel_path: 'Specs/Auth.md',
        name: 'Auth.md',
        kind: 'file',
      }),
    });
    assert.equal(note?.type, 'sticky');
    assert.equal(note?.color, 'sky');
    assert.ok(note?.text.includes('[[Auth]]'));
    assert.ok(note?.text.includes('Specs/Auth.md'));
  });

  it('detects raw and fenced Mermaid diagrams when dropped as text or .mmd files', () => {
    const rawMmd = 'flowchart LR\n  A[Client] --> B[Daemon]';
    assert.equal(extractMermaidFromDropText(rawMmd), rawMmd);

    const fenced = '```mermaid\nsequenceDiagram\n  A->>B: Ping\n```';
    const specFromText = classifyDroppedPayload({ text: fenced });
    assert.equal(specFromText?.type, 'mermaid');
    assert.equal(specFromText?.text, 'sequenceDiagram\n  A->>B: Ping');

    const specFromFile = classifyDroppedPayload({
      fileName: 'flow.mmd',
      fileText: '%% comment\ngraph TD\n  X --> Y',
    });
    assert.equal(specFromFile?.type, 'mermaid');
    assert.ok(specFromFile?.text.includes('graph TD'));
  });

  it('turns single-line markdown headings into text nodes and general prose into stickies', () => {
    const heading = classifyDroppedPayload({ text: '## Deployment Topology' });
    assert.equal(heading?.type, 'text');
    assert.equal(heading?.text, 'Deployment Topology');

    const prose = classifyDroppedPayload({ text: 'Verify failover latency under 200ms.' });
    assert.equal(prose?.type, 'sticky');
    assert.equal(prose?.text, 'Verify failover latency under 200ms.');
  });

  it('handles invalid JSON and empty payloads safely and returns consistent dimensions', () => {
    assert.equal(parseDroppedMetroDeckEntry('{bad json'), null);
    assert.equal(classifyDroppedPayload({ text: '   ' }), null);
    assert.deepEqual(getDefaultNodeDimensions('sticky'), { w: 204, h: 168 });
    assert.deepEqual(getDefaultNodeDimensions('shape', 'diamond'), { w: 148, h: 148 });
    assert.deepEqual(getDefaultNodeDimensions('shape', 'database'), { w: 164, h: 124 });
    assert.deepEqual(getDefaultNodeDimensions('mermaid'), { w: 380, h: 240 });
    assert.deepEqual(getDefaultNodeDimensions('table'), { w: 460, h: 220 });

    const droppedTable = classifyDroppedPayload({
      text: '| Service | Tier |\n| --- | --- |\n| Auth | P0 |',
    });
    assert.equal(droppedTable?.type, 'table');
    assert.ok(droppedTable?.text.includes('| Auth | P0 |'));

    assert.deepEqual(getDefaultNodeDimensions('api_flow'), { w: 760, h: 460 });
    const droppedFlow = classifyDroppedPayload({
      text: JSON.stringify({
        version: 1,
        title: 'Drop Flow',
        services: [
          { id: 'c', name: 'Client' },
          { id: 's', name: 'Server' },
        ],
        steps: [{ id: 's1', from: 'c', to: 's', method: 'GET', label: '/ping' }],
      }),
    });
    assert.equal(droppedFlow?.type, 'api_flow');
    assert.ok(droppedFlow?.text.includes('/ping'));
  });
});

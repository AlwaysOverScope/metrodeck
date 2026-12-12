import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  getCollabColorForPeer,
  mergeCanvasBoardJson,
  mergeCanvasBoardStates,
  type CanvasBoardLike,
} from '../src/utils/canvasCollabMerge.ts';

function sampleBoard(): CanvasBoardLike {
  return {
    version: 1,
    viewport: { x: 100, y: 200, zoom: 1.25 },
    nodes: [
      { id: 'n1', type: 'sticky', x: 10, y: 20, w: 180, h: 120, text: 'Card A', color: 'amber' },
      { id: 'n2', type: 'sticky', x: 300, y: 40, w: 180, h: 120, text: 'Card B', color: 'sky' },
      { id: 'n3', type: 'shape', x: 500, y: 60, w: 160, h: 90, text: 'Old Box', color: 'slate', shape: 'rect' },
    ],
    connectors: [{ id: 'c1', fromId: 'n1', toId: 'n2', label: 'calls' }],
    strokes: [{ id: 's1', color: 'amber', width: 4, points: [[0, 0], [10, 10]] }],
  };
}

describe('canvasCollabMerge — FigJam-style 3-way per-object canvas merge', () => {
  it('preserves independent local viewport while merging simultaneous moves on different cards', () => {
    const base = sampleBoard();
    const local: CanvasBoardLike = {
      ...sampleBoard(),
      viewport: { x: -450, y: 310, zoom: 1.75 },
      nodes: base.nodes.map((n) => (n.id === 'n1' ? { ...n, x: 88, y: 99 } : { ...n })),
    };
    const remote: CanvasBoardLike = {
      ...sampleBoard(),
      viewport: { x: 999, y: -888, zoom: 0.5 },
      nodes: base.nodes.map((n) => (n.id === 'n2' ? { ...n, x: 420, y: 180 } : { ...n })),
    };

    const { merged, changed } = mergeCanvasBoardStates({ base, local, remote });
    assert.equal(changed, true);
    assert.deepEqual(merged.viewport, { x: -450, y: 310, zoom: 1.75 });
    const n1 = merged.nodes.find((n) => n.id === 'n1');
    const n2 = merged.nodes.find((n) => n.id === 'n2');
    assert.equal(n1?.x, 88);
    assert.equal(n1?.y, 99);
    assert.equal(n2?.x, 420);
    assert.equal(n2?.y, 180);
  });

  it('merges non-overlapping fields on the same node (Peer A moves while Peer B recolors & edits text)', () => {
    const base = sampleBoard();
    const local: CanvasBoardLike = {
      ...sampleBoard(),
      nodes: base.nodes.map((n) => (n.id === 'n1' ? { ...n, x: 250, y: 320 } : { ...n })),
    };
    const remote: CanvasBoardLike = {
      ...sampleBoard(),
      nodes: base.nodes.map((n) =>
        n.id === 'n1' ? { ...n, text: 'Updated copy', color: 'violet' } : { ...n }
      ),
    };

    const { merged } = mergeCanvasBoardStates({ base, local, remote });
    const n1 = merged.nodes.find((n) => n.id === 'n1');
    assert.equal(n1?.x, 250);
    assert.equal(n1?.y, 320);
    assert.equal(n1?.text, 'Updated copy');
    assert.equal(n1?.color, 'violet');
  });

  it('never overwrites locally protected (actively dragged or edited) nodes mid-gesture', () => {
    const base = sampleBoard();
    const local: CanvasBoardLike = {
      ...sampleBoard(),
      nodes: base.nodes.map((n) => (n.id === 'n1' ? { ...n, x: 145, y: 165 } : { ...n })),
    };
    const remote: CanvasBoardLike = {
      ...sampleBoard(),
      nodes: base.nodes.map((n) => (n.id === 'n1' ? { ...n, x: 999, y: 999 } : { ...n })),
    };

    const { merged, changed } = mergeCanvasBoardStates({
      base,
      local,
      remote,
      protectedNodeIds: new Set(['n1']),
      preferLocalOnConflict: false,
    });
    assert.equal(changed, false);
    const n1 = merged.nodes.find((n) => n.id === 'n1');
    assert.equal(n1?.x, 145);
    assert.equal(n1?.y, 165);
  });

  it('propagates remote additions, deletions, and strokes while pruning dangling connectors', () => {
    const base = sampleBoard();
    const local: CanvasBoardLike = {
      ...sampleBoard(),
      strokes: [
        ...base.strokes,
        { id: 's_local', color: 'emerald', width: 3, points: [[5, 5], [20, 20]] },
      ],
    };
    const remote: CanvasBoardLike = {
      ...sampleBoard(),
      nodes: [
        ...base.nodes.filter((n) => n.id !== 'n3' && n.id !== 'n2'),
        { id: 'n_new', type: 'sticky', x: 700, y: 100, w: 180, h: 120, text: 'Remote Note', color: 'rose' },
      ],
      connectors: [],
      strokes: [
        ...base.strokes,
        { id: 's_remote', color: 'violet', width: 5, points: [[1, 2], [3, 4]] },
      ],
    };

    const { merged } = mergeCanvasBoardStates({ base, local, remote });
    assert.deepEqual(
      merged.nodes.map((n) => n.id),
      ['n1', 'n_new']
    );
    // Connector c1 pointed to deleted n2, so it is pruned cleanly
    assert.equal(merged.connectors.length, 0);
    assert.deepEqual(
      merged.strokes.map((s) => s.id),
      ['s1', 's_local', 's_remote']
    );
  });

  it('handles JSON wrapper gracefully and assigns deterministic collaborator colors', () => {
    const baseJson = JSON.stringify(sampleBoard());
    const localJson = JSON.stringify(sampleBoard());
    const remoteBoard = sampleBoard();
    remoteBoard.nodes.push({
      id: 'n_added',
      type: 'text',
      x: 50,
      y: 50,
      w: 160,
      h: 40,
      text: 'Live!',
      color: 'sky',
    });
    const res = mergeCanvasBoardJson({
      baseJson,
      localJson,
      remoteJson: JSON.stringify(remoteBoard),
    });
    assert.ok(res);
    assert.equal(res.changed, true);
    assert.ok(res.mergedJson.includes('n_added'));

    // Invalid remote JSON returns null safely
    assert.equal(
      mergeCanvasBoardJson({ baseJson, localJson, remoteJson: '{not valid json' }),
      null
    );

    const c1 = getCollabColorForPeer('mac-client-1');
    const c2 = getCollabColorForPeer('mac-client-1');
    assert.deepEqual(c1, c2);
    assert.ok(c1.stroke.startsWith('#'));
  });
});

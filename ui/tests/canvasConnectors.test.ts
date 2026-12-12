import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  computeConnectorGeometry,
  findNearestHotspot,
  getNodeHotspot,
  type ConnectorBox,
} from '../src/utils/canvasConnectors.ts';

describe('canvasConnectors', () => {
  const boxA: ConnectorBox = { id: 'a', x: 100, y: 100, w: 200, h: 100 };
  const boxB: ConnectorBox = { id: 'b', x: 450, y: 100, w: 200, h: 100 };

  it('computes explicit hotspot anchors (top, right, bottom, left) accurately', () => {
    const map = new Map([
      [boxA.id, boxA],
      [boxB.id, boxB],
    ]);
    const geom = computeConnectorGeometry(
      { fromId: 'a', toId: 'b', fromAnchor: 'bottom', toAnchor: 'top' },
      (id) => map.get(id)
    );
    assert.ok(geom);
    assert.equal(geom.fromSide, 'bottom');
    assert.equal(geom.toSide, 'top');
    assert.equal(geom.x1, 200);
    assert.equal(geom.y1, 200);
    assert.equal(geom.x2, 550);
    assert.equal(geom.y2, 100);
  });

  it('supports detached free world-space endpoints so arrows can be moved freely', () => {
    const map = new Map([[boxA.id, boxA]]);
    const geom = computeConnectorGeometry(
      { fromId: 'a', toId: '', fromAnchor: 'right', toPoint: { x: 420, y: 260 } },
      (id) => map.get(id)
    );
    assert.ok(geom);
    assert.equal(geom.x1, 300);
    assert.equal(geom.y1, 150);
    assert.equal(geom.x2, 420);
    assert.equal(geom.y2, 260);
    assert.equal(geom.toSide, null);
  });

  it('finds the nearest magnetic hotspot port near an edge or inside a node', () => {
    // Near boxB's top hotspot (550, 100) -> exactPort = true
    const topHit = findNearestHotspot([boxA, boxB], 554, 92, 1);
    assert.equal(topHit?.nodeId, 'b');
    assert.equal(topHit?.side, 'top');
    assert.equal(topHit?.exactPort, true);

    // Inside boxA near its left edge (110, 150)
    const leftHit = findNearestHotspot([boxA, boxB], 110, 150, 1);
    assert.equal(leftHit?.nodeId, 'a');
    assert.equal(leftHit?.side, 'left');

    // Deep inside wide boxB center (550, 150) while dragging from boxA (200, 150) -> snaps to facing 'left' side
    const dragCenterHit = findNearestHotspot([boxA, boxB], 550, 150, 1, {
      excludeNodeId: 'a',
      sourcePoint: { x: 200, y: 150 },
    });
    assert.equal(dragCenterHit?.nodeId, 'b');
    assert.equal(dragCenterHit?.side, 'left');
    assert.equal(dragCenterHit?.exactPort, false);

    // Far away on blank canvas -> null (allows detaching to free point)
    const miss = findNearestHotspot([boxA, boxB], 900, 900, 1);
    assert.equal(miss, null);

    const hp = getNodeHotspot(boxA, 'bottom');
    assert.equal(hp.nx, 0);
    assert.equal(hp.ny, 1);
  });
});

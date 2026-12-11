import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  collectSectionDescendants,
  countSectionChildren,
  detachChildrenOfDeletedSections,
  findNodesFullyContainedByRect,
  reparentAfterDrag,
  reparentForSectionBounds,
  sortSectionsForRender,
  type SectionableNode,
} from '../src/utils/canvasSections.ts';

describe('canvasSections', () => {
  it('parents items AND smaller sections fully contained when drawing a new outer section', () => {
    const nodes: SectionableNode[] = [
      { id: 'inner-sec', type: 'section', x: 120, y: 120, w: 240, h: 180, parentId: null },
      { id: 'sticky-in-inner', type: 'sticky', x: 150, y: 150, w: 120, h: 80, parentId: 'inner-sec' },
      { id: 'sticky-loose', type: 'sticky', x: 400, y: 140, w: 120, h: 80, parentId: null },
      { id: 'sticky-outside', type: 'sticky', x: 900, y: 900, w: 120, h: 80, parentId: null },
      { id: 'outer-sec', type: 'section', x: 80, y: 80, w: 500, h: 300, parentId: null },
    ];

    const preview = findNodesFullyContainedByRect(nodes, nodes[4], 'outer-sec');
    assert.deepEqual(new Set(preview), new Set(['inner-sec', 'sticky-in-inner', 'sticky-loose']));

    const changed = reparentForSectionBounds(nodes, 'outer-sec');
    assert.equal(changed, true);
    // inner-sec becomes a child of outer-sec
    assert.equal(nodes[0].parentId, 'outer-sec');
    // sticky inside inner-sec KEEPS its tighter parent inner-sec
    assert.equal(nodes[1].parentId, 'inner-sec');
    // loose sticky fully inside outer-sec becomes a child of outer-sec
    assert.equal(nodes[2].parentId, 'outer-sec');
    // outside sticky stays unparented
    assert.equal(nodes[3].parentId, null);

    // Moving outer-sec collects inner-sec AND sticky-in-inner AND sticky-loose
    const moving = collectSectionDescendants(nodes, ['outer-sec']);
    assert.deepEqual(
      moving,
      new Set(['outer-sec', 'inner-sec', 'sticky-in-inner', 'sticky-loose'])
    );
    assert.equal(countSectionChildren(nodes, 'outer-sec'), 3);

    // Render sort places outer-sec BEFORE inner-sec so inner-sec paints and hit-tests on top
    const sorted = sortSectionsForRender(nodes, [nodes[0], nodes[4]]);
    assert.deepEqual(
      sorted.map((s) => s.id),
      ['outer-sec', 'inner-sec']
    );
  });

  it('reparents nodes when dragged into and out of sections', () => {
    const nodes: SectionableNode[] = [
      { id: 'sec', type: 'section', x: 100, y: 100, w: 300, h: 240, parentId: null },
      { id: 'card', type: 'sticky', x: 160, y: 160, w: 120, h: 80, parentId: null },
    ];

    // Drag card inside sec -> parented
    reparentAfterDrag(nodes, ['card']);
    assert.equal(nodes[1].parentId, 'sec');

    // Drag card outside sec -> unparented
    nodes[1].x = 600;
    nodes[1].y = 600;
    reparentAfterDrag(nodes, ['card']);
    assert.equal(nodes[1].parentId, null);
  });

  it('detaches children up to nearest surviving ancestor when deleting a section', () => {
    const nodes: SectionableNode[] = [
      { id: 'outer', type: 'section', x: 0, y: 0, w: 600, h: 400, parentId: null },
      { id: 'inner', type: 'section', x: 50, y: 50, w: 300, h: 200, parentId: 'outer' },
      { id: 'card', type: 'sticky', x: 80, y: 80, w: 120, h: 80, parentId: 'inner' },
    ];

    // Delete inner section -> card falls back to outer section
    detachChildrenOfDeletedSections(nodes, new Set(['inner']));
    assert.equal(nodes[2].parentId, 'outer');

    // Delete outer section -> card becomes top-level
    detachChildrenOfDeletedSections(nodes, new Set(['outer']));
    assert.equal(nodes[2].parentId, null);
  });
});

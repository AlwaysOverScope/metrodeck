import assert from 'node:assert/strict';
import test from 'node:test';

import {
  shouldTriggerHoverRenameKey,
  type HoverRenameActiveElementLike,
} from '../src/utils/hoverRenameShortcut.ts';

function fakeEl(matches: string[]): HoverRenameActiveElementLike {
  return {
    tagName: 'INPUT',
    closest: (selector: string) => {
      const parts = selector.split(',').map((s) => s.trim());
      return parts.some((p) => matches.includes(p)) ? {} : null;
    },
  };
}

test('bare F2 triggers when a session or project card is hovered', () => {
  assert.equal(
    shouldTriggerHoverRenameKey({ key: 'F2' }, { hasHoveredTarget: true, activeElement: null }),
    true
  );
  // Still works when focus sits in the chat composer textarea (F2 is non-printing)
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, activeElement: fakeEl(['.composer-input']) }
    ),
    true
  );
});

test('F2 is ignored when nothing is hovered, already renaming, or modifiers/repeat are set', () => {
  assert.equal(
    shouldTriggerHoverRenameKey({ key: 'F2' }, { hasHoveredTarget: false, activeElement: null }),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, alreadyRenaming: true, activeElement: null }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, overlayOpen: true, activeElement: null }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2', ctrlKey: true },
      { hasHoveredTarget: true, activeElement: null }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2', shiftKey: true },
      { hasHoveredTarget: true, activeElement: null }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2', repeat: true },
      { hasHoveredTarget: true, activeElement: null }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2', defaultPrevented: true },
      { hasHoveredTarget: true, activeElement: null }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey({ key: 'r' }, { hasHoveredTarget: true, activeElement: null }),
    false
  );
});

test('F2 does not steal focus from inline rename inputs, modals, CodeMirror, or xterm', () => {
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, activeElement: fakeEl(['.chrome-tab__rename-input']) }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, activeElement: fakeEl(['.ae-modal']) }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, activeElement: fakeEl(['.cm-editor']) }
    ),
    false
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, activeElement: fakeEl(['.xterm']) }
    ),
    false
  );
});

test('F2 inside the Projects dropdown popover works only when hovering a project row in that popover', () => {
  const plistSearch = fakeEl(['[role="dialog"]', '.plist-popover']);
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, allowInsideProjectList: true, activeElement: plistSearch }
    ),
    true
  );
  assert.equal(
    shouldTriggerHoverRenameKey(
      { key: 'F2' },
      { hasHoveredTarget: true, allowInsideProjectList: false, activeElement: plistSearch }
    ),
    false
  );
});

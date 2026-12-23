import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  resolveWorkHotkeyAction,
  shouldAutoFocusComposerOnKey,
} from '../src/utils/workHotkeys.ts';

const baseEvent = {
  altKey: false,
  ctrlKey: false,
  metaKey: false,
  shiftKey: false,
  isComposing: false,
};

const idleCtx = {
  isTypingTarget: false,
  overlayOpen: false,
  hasActiveSession: true,
};

describe('workHotkeys', () => {
  it('never triggers session spawn or navigation on bare single-letter keys', () => {
    for (const key of ['c', 'C', 'a', 'A', 'x', 'X', 'n', 'N', 'r', 'R', 'j', 'k', '?']) {
      assert.equal(
        resolveWorkHotkeyAction({ ...baseEvent, key }, idleCtx),
        null,
        `bare key "${key}" must not trigger a hotkey`
      );
    }
  });

  it('triggers quickSpawn, new session modal, rename, and help on Alt chords outside inputs', () => {
    assert.deepEqual(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'c', code: 'KeyC', altKey: true }, idleCtx),
      { type: 'quick_spawn', runtime: 'claude', spicy: false }
    );
    assert.deepEqual(
      resolveWorkHotkeyAction(
        { ...baseEvent, key: 'A', code: 'KeyA', altKey: true, shiftKey: true },
        idleCtx
      ),
      { type: 'quick_spawn', runtime: 'agy', spicy: true }
    );
    assert.deepEqual(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'x', code: 'KeyX', altKey: true }, idleCtx),
      { type: 'quick_spawn', runtime: 'codex', spicy: false }
    );
    assert.deepEqual(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'n', code: 'KeyN', altKey: true }, idleCtx),
      { type: 'open_spawn_modal' }
    );
    assert.deepEqual(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'r', code: 'KeyR', altKey: true }, idleCtx),
      { type: 'rename_active' }
    );
    assert.deepEqual(
      resolveWorkHotkeyAction({ ...baseEvent, key: '/', code: 'Slash', altKey: true }, idleCtx),
      { type: 'toggle_help' }
    );
  });

  it('allows Alt+Arrow/J/K session stepping while typing, but blocks Alt+C/A/X/N/R inside inputs', () => {
    const typingCtx = { ...idleCtx, isTypingTarget: true };
    assert.deepEqual(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'ArrowDown', altKey: true }, typingCtx),
      { type: 'step_session', delta: 1 }
    );
    assert.deepEqual(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'k', code: 'KeyK', altKey: true }, typingCtx),
      { type: 'step_session', delta: -1 }
    );
    assert.equal(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'c', code: 'KeyC', altKey: true }, typingCtx),
      null
    );
    assert.equal(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'n', code: 'KeyN', altKey: true }, typingCtx),
      null
    );
  });

  it('blocks all hotkeys while an overlay/modal is open', () => {
    const modalCtx = { ...idleCtx, overlayOpen: true };
    assert.equal(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'n', code: 'KeyN', altKey: true }, modalCtx),
      null
    );
    assert.equal(
      resolveWorkHotkeyAction({ ...baseEvent, key: 'ArrowDown', altKey: true }, modalCtx),
      null
    );
  });

  it('auto-focuses composer when a printable letter is typed after focus dropped in Chat view', () => {
    const chatCtx = {
      workMode: 'chat' as const,
      hasActiveSession: true,
      isMobile: false,
      overlayOpen: false,
      hasAuxiliaryPaneOpen: false,
      isTypingTarget: false,
      isInteractiveControlTarget: false,
      hasDomSelection: false,
    };

    assert.equal(shouldAutoFocusComposerOnKey({ ...baseEvent, key: 'c' }, chatCtx), true);
    assert.equal(shouldAutoFocusComposerOnKey({ ...baseEvent, key: ' ' }, chatCtx), false);
    assert.equal(shouldAutoFocusComposerOnKey({ ...baseEvent, key: 'Tab' }, chatCtx), false);
    assert.equal(
      shouldAutoFocusComposerOnKey({ ...baseEvent, key: 'c', ctrlKey: true }, chatCtx),
      false
    );
    assert.equal(
      shouldAutoFocusComposerOnKey({ ...baseEvent, key: 'c' }, { ...chatCtx, workMode: 'tmux' }),
      false
    );
    assert.equal(
      shouldAutoFocusComposerOnKey(
        { ...baseEvent, key: 'c' },
        { ...chatCtx, isInteractiveControlTarget: true }
      ),
      false
    );
    assert.equal(
      shouldAutoFocusComposerOnKey(
        { ...baseEvent, key: 'c' },
        { ...chatCtx, hasDomSelection: true }
      ),
      false
    );
  });
});

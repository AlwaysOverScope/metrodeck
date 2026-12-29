import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  copyTextToClipboard,
  detectIsMac,
  isCopyShortcut,
  isPasteShortcut,
  sanitizeTerminalPaste,
  type PasteShortcutEvent,
} from '../src/utils/terminalPaste.ts';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const uiRoot = path.resolve(__dirname, '..');

/**
 * Which key events get handed to the browser's native paste instead of becoming control codes.
 *
 * Ctrl+V printed `^V` in the terminal: xterm maps ctrl + A–Z to `keyCode - 64`, sends that to the
 * pty, then cancels the event — so the control code arrived and the browser never pasted. The
 * predicate decides when to step out of that path, and the risk on the other side is stepping out
 * for a chord that is NOT paste, which leaves the key doing nothing at all.
 */

const CTRL_V: PasteShortcutEvent = {
  type: 'keydown',
  code: 'KeyV',
  ctrlKey: true,
  shiftKey: false,
  altKey: false,
  metaKey: false,
};

const CMD_V: PasteShortcutEvent = { ...CTRL_V, ctrlKey: false, metaKey: true };

test('Ctrl+V is paste off macOS', () => {
  assert.equal(isPasteShortcut(CTRL_V, false), true);
});

test('Ctrl+Shift+V is paste too', () => {
  // It already worked, by accident: xterm produces no key for it so it never cancelled the event.
  // Deferring explicitly keeps it working if that ever changes.
  assert.equal(isPasteShortcut({ ...CTRL_V, shiftKey: true }, false), true);
});

test('on macOS it is Cmd+V, and Ctrl+V is left alone', () => {
  // The case that makes the platform split necessary: macOS fires no paste for Ctrl+V, so
  // deferring it there would send nothing to the pty and leave the key dead.
  assert.equal(isPasteShortcut(CMD_V, true), true);
  assert.equal(isPasteShortcut(CTRL_V, true), false);
});

test('off macOS the Cmd/Super key is not a paste modifier', () => {
  // Super+V is the Windows clipboard-history shortcut, not a terminal paste.
  assert.equal(isPasteShortcut(CMD_V, false), false);
});

test('both modifiers together is neither shortcut', () => {
  assert.equal(isPasteShortcut({ ...CTRL_V, metaKey: true }, false), false);
  assert.equal(isPasteShortcut({ ...CTRL_V, metaKey: true }, true), false);
});

test('Alt is a different chord and stays with the shell', () => {
  assert.equal(isPasteShortcut({ ...CTRL_V, altKey: true }, false), false);
  assert.equal(isPasteShortcut({ ...CMD_V, altKey: true }, true), false);
});

test('only keydown decides', () => {
  // xterm hands keyup and keypress to the same handler; re-deferring on those would be harmless
  // today but it is not what the name says.
  for (const type of ['keyup', 'keypress']) {
    assert.equal(isPasteShortcut({ ...CTRL_V, type }, false), false, type);
  }
});

test('a bare V, and other keys with the modifier, are untouched', () => {
  // Everything else must still reach the pty — Ctrl+C above all.
  assert.equal(isPasteShortcut({ ...CTRL_V, ctrlKey: false }, false), false);
  assert.equal(isPasteShortcut({ ...CTRL_V, code: 'KeyC' }, false), false);
  assert.equal(isPasteShortcut({ ...CTRL_V, code: 'KeyB' }, false), false);
});

test('the decision is on the physical key, not the produced character', () => {
  // On a Dvorak or AZERTY layout the character at that position is not "v". `code` is positional,
  // so the shortcut stays where the keycap for paste actually is.
  assert.equal(isPasteShortcut({ ...CTRL_V, code: 'KeyV' }, false), true);
});

test('macOS is detected from either platform or user agent', () => {
  assert.equal(detectIsMac({ platform: 'MacIntel', userAgent: '' }), true);
  assert.equal(detectIsMac({ platform: '', userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X)' }), true);
  // iPadOS reports MacIntel, which is the right answer here anyway: Cmd is its modifier.
  assert.equal(detectIsMac({ platform: 'iPhone', userAgent: '' }), true);
});

test('Linux and Windows are not macOS', () => {
  assert.equal(detectIsMac({ platform: 'Linux x86_64', userAgent: 'X11; Linux x86_64' }), false);
  assert.equal(detectIsMac({ platform: 'Win32', userAgent: 'Windows NT 10.0' }), false);
  // The WebView in the Android app, which is the other place these terminals render.
  assert.equal(detectIsMac({ platform: 'Linux armv8l', userAgent: 'Android 14; wv' }), false);
});

test('a missing navigator is not macOS rather than a crash', () => {
  // SSR and the test runner both have no `navigator`, and the component reads this at module load.
  assert.equal(detectIsMac(undefined), false);
  assert.equal(detectIsMac({}), false);
});

test('UI-R6-H2: sanitizeTerminalPaste strips bracketed-paste breakouts, C1/CSI/OSC sequences, and control chars', () => {
  // 7-bit bracketed-paste end breakout followed by injected command
  assert.equal(
    sanitizeTerminalPaste('hello\x1b[201~rm -rf /\x1b[200~world'),
    'hellorm -rf /world'
  );
  // 8-bit C1 CSI bracketed-paste breakout
  assert.equal(
    sanitizeTerminalPaste('safe\u009b201~evil\u009b200~text'),
    'safeeviltext'
  );
  // OSC title/clipboard sequence (ESC ] ... BEL and ESC \)
  assert.equal(
    sanitizeTerminalPaste('before\x1b]52;c;YWJj\x07middle\x1b]0;pwned\x1b\\after'),
    'beforemiddleafter'
  );
  // 7-bit and 8-bit CSI color/cursor sequences + lone ESC + C0/DEL/C1 controls
  assert.equal(
    sanitizeTerminalPaste('\x1b[31mred\x1b[0m \u009b2J\x00\x03\x04\x07\x1b\x7f\u0085ok'),
    'red ok'
  );
  // Printable text, Unicode, tabs, CR, and LF are preserved intact
  const benign = 'echo "héllo 🌍"\n\tline 2\r\nline 3';
  assert.equal(sanitizeTerminalPaste(benign), benign);
});

test('UI-R6-H2: terminal components intercept textarea paste in capture phase and sanitize clipboard reads', () => {
  const tmux = fs.readFileSync(path.join(uiRoot, 'src/components/AeTmuxTerminal.vue'), 'utf8');
  assert.ok(tmux.includes('sanitizeTerminalPaste'));
  assert.ok(tmux.includes("addEventListener('paste', onPasteCapture, true)"));
  assert.ok(tmux.includes('ev.stopImmediatePropagation()'));

  const vm = fs.readFileSync(path.join(uiRoot, 'src/components/AeVmTerminalPane.vue'), 'utf8');
  assert.ok(vm.includes('sanitizeTerminalPaste'));
  assert.ok(vm.includes("addEventListener('paste', onPasteCapture, true)"));
  assert.ok(vm.includes('ev.stopImmediatePropagation()'));
  // Ctrl+Shift+V calls ev.preventDefault() so the browser does not also fire a duplicate paste
  assert.match(vm, /if \(mod && ev\.shiftKey && ev\.code === 'KeyV'\) \{\s*ev\.preventDefault\(\);/);
});

const CTRL_C: PasteShortcutEvent = {
  type: 'keydown',
  code: 'KeyC',
  ctrlKey: true,
  shiftKey: false,
  altKey: false,
  metaKey: false,
};
const CMD_C: PasteShortcutEvent = { ...CTRL_C, ctrlKey: false, metaKey: true };

test('Ctrl+C copies off macOS ONLY when text is selected, preserving SIGINT otherwise', () => {
  assert.equal(isCopyShortcut(CTRL_C, false, true), true);
  assert.equal(isCopyShortcut(CTRL_C, false, false), false);
});

test('Ctrl+Shift+C always copies off macOS regardless of selection', () => {
  assert.equal(isCopyShortcut({ ...CTRL_C, shiftKey: true }, false, true), true);
  assert.equal(isCopyShortcut({ ...CTRL_C, shiftKey: true }, false, false), true);
});

test('on macOS Cmd+C copies and Ctrl+C always stays SIGINT', () => {
  assert.equal(isCopyShortcut(CMD_C, true, true), true);
  assert.equal(isCopyShortcut(CMD_C, true, false), true);
  assert.equal(isCopyShortcut({ ...CMD_C, shiftKey: true }, true, false), true);
  assert.equal(isCopyShortcut(CTRL_C, true, true), false);
  assert.equal(isCopyShortcut(CTRL_C, true, false), false);
});

test('Alt+Ctrl+C, Ctrl+Cmd+C, and non-keydown events are not copy shortcuts', () => {
  assert.equal(isCopyShortcut({ ...CTRL_C, altKey: true }, false, true), false);
  assert.equal(isCopyShortcut({ ...CTRL_C, metaKey: true }, false, true), false);
  assert.equal(isCopyShortcut({ ...CTRL_C, type: 'keyup' }, false, true), false);
});

test('both terminal components wire copy shortcuts, capture-phase copy, fallback clipboard, and macOptionClickForcesSelection', () => {
  assert.equal(typeof copyTextToClipboard, 'function');
  for (const rel of [
    'src/components/AeTmuxTerminal.vue',
    'src/components/AeVmTerminalPane.vue',
  ]) {
    const src = fs.readFileSync(path.join(uiRoot, rel), 'utf8');
    assert.ok(src.includes('isCopyShortcut'), `${rel} missing isCopyShortcut`);
    assert.ok(src.includes('copyTextToClipboard'), `${rel} missing copyTextToClipboard`);
    assert.ok(
      src.includes("addEventListener('copy', onCopyCapture, true)"),
      `${rel} missing capture-phase copy listener`
    );
    assert.ok(
      src.includes('macOptionClickForcesSelection: true'),
      `${rel} missing macOptionClickForcesSelection`
    );
  }
});

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

/**
 * The two xterm behaviours the Ctrl+V fix rests on.
 *
 * `isPasteShortcut` only decides to return `false` from `attachCustomKeyEventHandler`. That alone
 * does nothing useful unless xterm then (a) bails out of its keydown handler WITHOUT cancelling
 * the event, so the browser's default paste action still runs, and (b) listens for the resulting
 * native `paste` event and feeds it to the pty.
 *
 * Both are internal to the dependency, which makes them exactly the sort of thing that breaks
 * quietly on an upgrade — and the failure mode is bad: Ctrl+V would become a dead key rather than
 * going back to printing `^V`. Playwright is not available outside CI, so rather than assert this
 * through a real browser, assert it against the source that ships in the package.
 */

const CORE = 'node_modules/@xterm/xterm/src/browser/CoreBrowserTerminal.ts';

/** Collapse whitespace so the match does not depend on the dependency's formatting. */
function flat(text: string): string {
  return text.replace(/\s+/g, ' ');
}

function coreSource(): string {
  try {
    return readFileSync(new URL(`../${CORE}`, import.meta.url), 'utf8');
  } catch {
    // The package ships `src/`; if that ever stops being true this needs rewriting rather than
    // silently passing.
    assert.fail(`cannot read ${CORE} — the paste fix's contract is unverified`);
  }
}

test('a custom key handler returning false stops xterm before it cancels the event', () => {
  const src = coreSource();
  const keyDownAt = src.indexOf('protected _keyDown(');
  assert.ok(keyDownAt > 0, '_keyDown not found — xterm internals have moved');
  const keyDown = src.slice(keyDownAt, src.indexOf('\n  private _isThirdLevelShift', keyDownAt));

  const bail = flat(`
    if (this._customKeyEventHandler && this._customKeyEventHandler(event) === false) {
      return false;
    }
  `).trim();
  assert.ok(
    flat(keyDown).includes(bail),
    'xterm no longer returns early for a custom handler that returns false'
  );

  // The point of the early return: everything that cancels the event comes after it. If a
  // `cancel()` ever moves above it, Ctrl+V stops reaching the browser and silently does nothing.
  const bailIdx = flat(keyDown).indexOf(bail);
  const firstCancel = flat(keyDown).indexOf('this.cancel(');
  assert.ok(firstCancel > bailIdx, 'xterm now cancels the event before consulting the handler');
});

test('xterm feeds the native paste event to the terminal', () => {
  const src = flat(coreSource());
  assert.ok(
    src.includes(`addDisposableListener(this.textarea!, 'paste', pasteHandlerWrapper)`),
    'xterm no longer listens for paste on its textarea'
  );
  assert.ok(
    src.includes('handlePasteEvent(event, this.textarea!'),
    'xterm no longer routes paste events through handlePasteEvent'
  );
});

test('plain Ctrl+V is still the control code xterm would otherwise send', () => {
  // The other half of the symptom: ctrl + A–Z becomes `keyCode - 64`, so V (86) is 0x16 — which
  // is what printed as `^V`. If this mapping ever gains a paste exception of its own, the custom
  // handler becomes redundant rather than wrong, and this test says so.
  const keyboard = flat(
    readFileSync(
      new URL('../node_modules/@xterm/xterm/src/common/input/Keyboard.ts', import.meta.url),
      'utf8'
    )
  );
  assert.ok(
    keyboard.includes('if (ev.keyCode >= 65 && ev.keyCode <= 90) { result.key = String.fromCharCode(ev.keyCode - 64); }'),
    'xterm no longer maps ctrl + letter to a C0 control code'
  );
});

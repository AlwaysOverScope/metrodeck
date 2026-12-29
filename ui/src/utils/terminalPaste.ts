/**
 * Letting the browser's own paste reach an xterm terminal.
 *
 * Ctrl+V in the terminal printed `^V` instead of pasting. xterm maps Ctrl+V to the control code
 * `0x16` (`Keyboard.ts`: ctrl + A–Z becomes `keyCode - 64`), sends that to the pty, and then calls
 * `preventDefault()` — which is what stops the browser from ever firing its `paste` event. So the
 * control code arrived and the paste did not.
 *
 * The fix is not to read the clipboard ourselves. Returning `false` from
 * `attachCustomKeyEventHandler` makes xterm return out of its keydown handler *before* it cancels
 * the event, so the browser's default paste action proceeds and xterm's own `paste` listener
 * handles it — which is also the path that already normalises CRLF and applies bracketed-paste
 * mode. Re-implementing that with `navigator.clipboard.readText()` would need clipboard-read
 * permission and would get bracketed paste wrong.
 *
 * Ctrl+Shift+V and right-click → Paste already worked, for the same reason in reverse: xterm
 * produces no key for those, so it never cancels them.
 */

export interface PasteShortcutEvent {
  /** Only `keydown` decides anything; keyup/keypress for the same chord must not re-trigger. */
  type: string;
  /** Physical key, so the decision survives non-QWERTY layouts. */
  code: string;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  metaKey: boolean;
}

/**
 * Whether this key event is the platform's paste shortcut, and should therefore be handed to the
 * browser rather than turned into a control code.
 *
 * Platform-split on purpose. On macOS paste is Cmd+V and **Ctrl+V is not a paste shortcut at all**,
 * so deferring it there would send nothing to the pty and leave the key dead. Elsewhere Ctrl+V is
 * paste, and Ctrl+V as readline's quoted-insert is the thing being traded away — deliberately, the
 * same trade VS Code's integrated terminal makes.
 */
export function isPasteShortcut(ev: PasteShortcutEvent, isMac: boolean): boolean {
  if (ev.type !== 'keydown') return false;
  if (ev.code !== 'KeyV') return false;
  // Alt+Ctrl+V is a different chord, and belongs to whatever the shell binds it to.
  if (ev.altKey) return false;
  // Requiring the *other* modifier to be absent keeps Ctrl+Cmd+V out of it on either platform.
  return isMac ? ev.metaKey && !ev.ctrlKey : ev.ctrlKey && !ev.metaKey;
}

/**
 * Whether this key event should copy the terminal selection instead of being sent to the PTY.
 *
 * - `Ctrl+Shift+C` (off macOS) and `Cmd+Shift+C` / `Cmd+C` (on macOS): always copy (never SIGINT).
 * - Plain `Ctrl+C` (off macOS): copies ONLY when `hasSelection` is true; otherwise passes through
 *   so `Ctrl+C` continues to send `SIGINT` (`0x03`) to the running process.
 * - On macOS, `Ctrl+C` is always `SIGINT` regardless of selection.
 */
export function isCopyShortcut(
  ev: PasteShortcutEvent,
  isMac: boolean,
  hasSelection: boolean
): boolean {
  if (ev.type !== 'keydown') return false;
  if (ev.code !== 'KeyC') return false;
  if (ev.altKey) return false;
  if (isMac) {
    return ev.metaKey && !ev.ctrlKey;
  }
  if (!ev.ctrlKey || ev.metaKey) return false;
  return ev.shiftKey || hasSelection;
}

/**
 * Synchronous `document.execCommand('copy')` fallback for non-HTTPS origins (e.g. Tailscale/LAN
 * HTTP), Tauri WKWebView/WebView2 focus quirks, or clipboard permission denials.
 */
export function execCommandCopySync(text: string): boolean {
  if (!text || typeof document === 'undefined' || !document.body) return false;
  const prevActive = document.activeElement as HTMLElement | null;
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', '');
  ta.style.position = 'fixed';
  ta.style.top = '-9999px';
  ta.style.left = '-9999px';
  ta.style.opacity = '0';
  ta.style.pointerEvents = 'none';
  document.body.appendChild(ta);
  let ok = false;
  try {
    ta.focus({ preventScroll: true });
    ta.select();
    ta.setSelectionRange(0, text.length);
    ok = typeof document.execCommand === 'function' && document.execCommand('copy');
  } catch {
    ok = false;
  } finally {
    document.body.removeChild(ta);
    if (prevActive && typeof prevActive.focus === 'function') {
      try {
        prevActive.focus({ preventScroll: true });
      } catch {
        // ignore focus restore failure
      }
    }
  }
  return ok;
}

/**
 * Copy text to the system clipboard reliably across HTTPS browsers, plain-HTTP LAN/Tailscale
 * sessions, and Tauri WebView2 / WKWebView desktop apps.
 */
export async function copyTextToClipboard(text: string): Promise<boolean> {
  if (!text) return false;
  const canUseAsyncClipboard =
    typeof navigator !== 'undefined' &&
    Boolean(navigator.clipboard) &&
    typeof navigator.clipboard.writeText === 'function' &&
    (typeof window === 'undefined' || window.isSecureContext !== false);

  if (canUseAsyncClipboard) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to execCommand fallback (e.g. WKWebView gesture / focus restriction).
    }
  }
  return execCommandCopySync(text);
}

/** macOS needs the opposite modifier, and this is the only thing the decision needs about it. */
export function detectIsMac(nav: { platform?: string; userAgent?: string } | undefined): boolean {
  const platform = nav?.platform ?? '';
  const agent = nav?.userAgent ?? '';
  // `platform` is deprecated but still the most reliable of the two, and iPadOS reports `MacIntel`
  // — which is correct for this purpose anyway, since it means Cmd is the modifier.
  return /mac|iphone|ipad|ipod/i.test(platform) || /mac os x|iphone|ipad/i.test(agent);
}

/**
 * Sanitizes untrusted clipboard text before pasting into an xterm.js terminal.
 *
 * Strips bracketed-paste breakout markers (`\x1b[200~`, `\x1b[201~`, 8-bit `\x9b200~`/`\x9b201~`),
 * ANSI/VT100/C1 escape sequences (CSI, OSC, DCS/SOS/PM/APC, 2-byte ESC), lone ESC (`\x1b`), and
 * dangerous C0/DEL/C1 control characters while preserving printable Unicode text, `\t`, `\r`, and `\n`.
 */
export function sanitizeTerminalPaste(text: string): string {
  if (!text) return '';
  return String(text)
    // Bracketed-paste start/end markers (7-bit ESC[200~/201~ and 8-bit C1 CSI 200~/201~)
    .replace(/(?:\u001b\[|\u009b)20[01]~/g, '')
    // OSC sequences (7-bit ESC ] ... BEL/ST and 8-bit 0x9d ... BEL/ST/0x9c)
    .replace(/(?:\u001b\]|\u009d)[^\u0007\u001b\u009c]*(?:\u0007|\u001b\\|\u009c)/g, '')
    // DCS / SOS / PM / APC sequences (7-bit & 8-bit)
    .replace(/(?:\u001b[PX^_]|[\u0090\u0098\u009e\u009f])[\s\S]*?(?:\u001b\\|\u009c|$)/g, '')
    // 7-bit & 8-bit CSI sequences
    .replace(/(?:\u001b\[|\u009b)[0-?]*[ -/]*[@-~]/g, '')
    // 2-byte ESC sequences
    .replace(/\u001b[@-Z\\-_]/g, '')
    // Remaining C0 (except \t=0x09, \n=0x0a, \r=0x0d), lone ESC (0x1b), DEL (0x7f), and C1 (0x80-0x9f)
    .replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/g, '');
}

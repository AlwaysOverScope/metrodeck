export type WorkChordAction =
  | { type: 'quick_spawn'; runtime: 'claude' | 'agy' | 'codex'; spicy: boolean }
  | { type: 'open_spawn_modal' }
  | { type: 'rename_active' }
  | { type: 'step_session'; delta: 1 | -1 }
  | { type: 'toggle_help' };

export interface WorkKeyEventLike {
  key: string;
  code?: string;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
  isComposing?: boolean;
}

export interface WorkChordContext {
  isTypingTarget: boolean;
  overlayOpen: boolean;
  hasActiveSession: boolean;
}

/**
 * Resolve Work-view keyboard shortcuts.
 *
 * Bare single-letter keys (`c`, `a`, `x`, `n`, `r`, `j`, `k`) are intentionally NEVER bound to
 * session creation or navigation: if browser/WebView focus drops from the chat prompt after
 * Alt-Tabbing back or pressing Tab, typing normal prose must never spawn sessions or jump away.
 *
 * All Work session actions require an `Alt` chord (or `Ctrl/⌘ + /` for the shortcut help sheet).
 */
export function resolveWorkHotkeyAction(
  e: WorkKeyEventLike,
  ctx: WorkChordContext
): WorkChordAction | null {
  if (e.isComposing || ctx.overlayOpen) return null;

  // Ctrl/Cmd + / opens/closes the keyboard shortcut cheat sheet (works outside inputs).
  if ((e.ctrlKey || e.metaKey) && !e.altKey && (e.key === '/' || e.key === '?')) {
    if (ctx.isTypingTarget) return null;
    return { type: 'toggle_help' };
  }

  // Only Alt-chords trigger session actions (never bare letters, never Ctrl/Cmd combos).
  if (!e.altKey || e.ctrlKey || e.metaKey) return null;

  const lowerKey = e.key.toLowerCase();
  const code = e.code ?? '';

  // Alt + ↑/↓ or Alt + J/K step through sessions even while composing.
  if (lowerKey === 'arrowdown' || lowerKey === 'j' || code === 'KeyJ') {
    return { type: 'step_session', delta: 1 };
  }
  if (lowerKey === 'arrowup' || lowerKey === 'k' || code === 'KeyK') {
    return { type: 'step_session', delta: -1 };
  }

  // Remaining Alt-chords only fire outside editable fields (so macOS Option+letter accent
  // composition inside inputs/textareas is never hijacked).
  if (ctx.isTypingTarget) return null;

  if (lowerKey === 'c' || code === 'KeyC') {
    return { type: 'quick_spawn', runtime: 'claude', spicy: Boolean(e.shiftKey) };
  }
  if (lowerKey === 'a' || code === 'KeyA') {
    return { type: 'quick_spawn', runtime: 'agy', spicy: Boolean(e.shiftKey) };
  }
  if (lowerKey === 'x' || code === 'KeyX') {
    return { type: 'quick_spawn', runtime: 'codex', spicy: Boolean(e.shiftKey) };
  }
  if (lowerKey === 'n' || code === 'KeyN') {
    return { type: 'open_spawn_modal' };
  }
  if (lowerKey === 'r' || code === 'KeyR') {
    if (!ctx.hasActiveSession) return null;
    return { type: 'rename_active' };
  }
  if (e.key === '?' || e.key === '/' || code === 'Slash') {
    return { type: 'toggle_help' };
  }

  return null;
}

export interface AutoRefocusContext {
  workMode: 'chat' | 'tmux' | string;
  hasActiveSession: boolean;
  isMobile: boolean;
  overlayOpen: boolean;
  hasAuxiliaryPaneOpen: boolean;
  isTypingTarget: boolean;
  isInteractiveControlTarget: boolean;
  hasDomSelection: boolean;
}

/**
 * Whether a bare printable keystroke in Chat view should automatically focus the prompt textarea
 * (without preventing default, so the keystroke lands in the prompt immediately).
 *
 * Recovers seamlessly when WebView2/Chromium drops focus to `document.body` after Alt-Tabbing back
 * or clicking non-interactive chat space, without stealing focus from buttons, links, inputs, or
 * active text selections.
 */
export function shouldAutoFocusComposerOnKey(
  e: WorkKeyEventLike,
  ctx: AutoRefocusContext
): boolean {
  if (e.isComposing) return false;
  if (e.ctrlKey || e.metaKey || e.altKey) return false;
  if (e.key.length !== 1) return false;
  // Ignore bare Space so Space still scrolls the chat feed or activates focused buttons cleanly.
  if (e.key === ' ') return false;
  if (ctx.workMode !== 'chat' || !ctx.hasActiveSession || ctx.isMobile) return false;
  if (ctx.overlayOpen || ctx.hasAuxiliaryPaneOpen) return false;
  if (ctx.isTypingTarget || ctx.isInteractiveControlTarget || ctx.hasDomSelection) return false;
  return true;
}

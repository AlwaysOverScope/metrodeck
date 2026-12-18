/**
 * Shared guard for hover-triggered `F2` rename shortcuts on session cards/rows
 * and project tabs/cards across Work, SpecFlow, Dashboard, and the Project bar.
 *
 * Unlike printable single-letter hotkeys (`r`, `j`, `k`), `F2` is a non-printing
 * function key, so hovering a session or project card while keyboard focus sits
 * in the chat composer or project filter input should still trigger rename —
 * while never stealing `F2` from an active rename input, an open modal dialog,
 * a CodeMirror editor, or an xterm terminal.
 */

export interface HoverRenameKeyEventLike {
  key: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  repeat?: boolean;
  defaultPrevented?: boolean;
}

export interface HoverRenameActiveElementLike {
  tagName?: string;
  isContentEditable?: boolean;
  closest?: (selector: string) => unknown;
}

export interface HoverRenameContext {
  hasHoveredTarget: boolean;
  overlayOpen?: boolean;
  alreadyRenaming?: boolean;
  /** True when the hovered card lives inside the Projects dropdown popover. */
  allowInsideProjectList?: boolean;
  activeElement?: HoverRenameActiveElementLike | null;
}

export function shouldTriggerHoverRenameKey(
  e: HoverRenameKeyEventLike,
  ctx: HoverRenameContext
): boolean {
  if (e.defaultPrevented || e.repeat) return false;
  if (e.key !== 'F2') return false;
  if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return false;
  if (!ctx.hasHoveredTarget || ctx.overlayOpen || ctx.alreadyRenaming) return false;

  const active =
    ctx.activeElement !== undefined
      ? ctx.activeElement
      : typeof document !== 'undefined'
        ? (document.activeElement as HoverRenameActiveElementLike | null)
        : null;

  if (active && typeof active.closest === 'function') {
    // Never hijack F2 when the user is already inside an inline rename field
    if (
      active.closest(
        '.chrome-tab__rename-input, .plist-row__rename-input, .agent-row__rename-input, .sf-agent-rename-input, .rename-modal'
      )
    ) {
      return false;
    }
    // Never hijack F2 inside an open modal dialog (except the project list popover when hovering a project row)
    if (active.closest('.ae-modal, .ae-scrim')) {
      return false;
    }
    const dialog = active.closest('[role="dialog"]');
    if (dialog && !(ctx.allowInsideProjectList && active.closest('.plist-popover'))) {
      return false;
    }
    // Never steal F2 from code/markdown editors or live terminals (e.g. tmux/vim/CodeMirror)
    if (active.closest('.cm-editor, .xterm, .monaco-editor')) {
      return false;
    }
  }

  return true;
}

/**
 * The right-click menu for one chat turn.
 *
 * Shared by the Work and SpecFlow chat panes. This used to live inside WorkView, which is why
 * SpecFlow had no turn menu at all: the only copy of the logic was tangled up with Work's
 * composer ref and its queue tray. Everything view-specific now arrives through `ctx`, so the
 * item set, their order, labels and separators are decided in one place — and can be tested
 * without mounting either view.
 *
 * Deliberately has no imports: it is loaded by the bare node test runner as well as by Vite.
 * `ChatTurnMenuItem` is structurally assignable to `ContextMenuItem` from `useContextMenu`.
 */

export type ChatTurnMenuIcon = 'copy' | 'edit' | 'quote' | 'info' | 'trash' | 'external';

export interface ChatTurnMenuItem {
  id: string;
  label: string;
  icon?: ChatTurnMenuIcon;
  danger?: boolean;
  separatorBefore?: boolean;
  action: () => void | Promise<void>;
}

/** The subset of a rendered turn the menu needs. */
export interface ChatTurnMenuTurn {
  id: string;
  role: string;
  text: string;
  queued?: boolean;
  images?: string[];
  calls?: unknown[];
  thoughts?: unknown[];
  specialMessage?: { badge: string; body: string } | null;
}

/** Read/write access to the view's composer, so Quote and Reuse append rather than overwrite. */
export interface ChatTurnMenuComposer {
  get: () => string;
  set: (next: string) => void;
}

export interface ChatTurnMenuContext<Q> {
  /** Shown as the menu title for assistant turns; the runtime name in both views. */
  agentLabel?: string | null;
  /**
   * Plain text of a user bubble with `[Attached image: …]` markers already resolved. Falls back
   * to the raw text, which is what a view without attachment rendering wants.
   */
  userText?: (item: ChatTurnMenuTurn) => string;
  copy: (text: string, label: string) => void;
  composer?: ChatTurnMenuComposer;
  /** Omit both to drop the work-log entry (a view with no collapsible activity group). */
  isActivityExpanded?: (turnId: string) => boolean;
  toggleActivity?: (turnId: string) => void;
  /** Omit to drop the queued entries (a view with no queue). */
  findQueued?: (text: string) => Q | null;
  editQueued?: (queued: Q) => void;
  revokeQueued?: (queued: Q) => void | Promise<void>;
  /** Appended last, after a separator — e.g. SpecFlow's "Open Session in Work". */
  extraItems?: ChatTurnMenuItem[];
}

export interface ChatTurnMenu {
  title: string;
  items: ChatTurnMenuItem[];
}

/** Prefix the first few lines with `>` so a quote stays recognisable in the composer. */
export function quoteExcerpt(text: string, maxLines = 6): string {
  return text
    .split('\n')
    .slice(0, maxLines)
    .map((line) => `> ${line}`)
    .join('\n');
}

function appendToComposer(composer: ChatTurnMenuComposer, addition: string, blankLine: boolean) {
  const current = composer.get();
  const sep = blankLine ? '\n\n' : '\n';
  composer.set(current ? `${current.trimEnd()}${sep}${addition}` : addition);
}

/**
 * Build the menu for a turn, or `null` when there is nothing worth showing.
 *
 * Returning `null` rather than an empty menu matters: an empty popover that appears over the
 * message and swallows the next click is worse than no menu.
 */
export function buildChatTurnMenu<Q>(
  item: ChatTurnMenuTurn,
  ctx: ChatTurnMenuContext<Q>
): ChatTurnMenu | null {
  const special = item.specialMessage ?? null;
  const isUser = item.role === 'user';
  const text = special
    ? special.body || item.text
    : isUser
      ? (ctx.userText?.(item) ?? item.text)
      : item.text;

  const items: ChatTurnMenuItem[] = [];

  if (text) {
    const label = special ? special.badge : isUser ? 'Message' : 'Response';
    items.push({
      id: 'copy-msg',
      label: `Copy ${label}`,
      icon: 'copy',
      action: () => ctx.copy(text, label),
    });
    if (ctx.composer) {
      const composer = ctx.composer;
      if (isUser && !special) {
        // Your own prompt is reused verbatim — quoting your own words back at the agent reads
        // as if someone else said them.
        items.push({
          id: 'reuse-prompt',
          label: 'Reuse in Composer',
          icon: 'edit',
          action: () => appendToComposer(composer, text, false),
        });
      } else {
        items.push({
          id: 'quote-reply',
          label: 'Quote in Composer',
          icon: 'quote',
          // Trailing blank line so the cursor lands under the quote, ready to reply to it.
          action: () => appendToComposer(composer, `${quoteExcerpt(text)}\n\n`, true),
        });
      }
    }
  }

  const hasActivity = (item.calls?.length ?? 0) > 0 || (item.thoughts?.length ?? 0) > 0;
  if (!isUser && hasActivity && ctx.toggleActivity) {
    const toggle = ctx.toggleActivity;
    items.push({
      id: 'toggle-worklog',
      label: ctx.isActivityExpanded?.(item.id) ? 'Collapse Work Log' : 'Expand Work Log',
      icon: 'info',
      separatorBefore: items.length > 0,
      action: () => toggle(item.id),
    });
  }

  if (isUser && item.queued && ctx.findQueued) {
    const matched = ctx.findQueued(item.text);
    if (matched) {
      if (ctx.editQueued) {
        const edit = ctx.editQueued;
        items.push({
          id: 'edit-queued',
          label: 'Edit Queued Prompt',
          icon: 'edit',
          separatorBefore: items.length > 0,
          action: () => edit(matched),
        });
      }
      if (ctx.revokeQueued) {
        const revoke = ctx.revokeQueued;
        items.push({
          id: 'revoke-queued',
          label: 'Revoke Queued Prompt',
          icon: 'trash',
          danger: true,
          separatorBefore: items.length > 0 && !ctx.editQueued,
          action: () => void revoke(matched),
        });
      }
    }
  }

  for (const extra of ctx.extraItems ?? []) {
    items.push({ ...extra, separatorBefore: extra.separatorBefore ?? items.length > 0 });
  }

  if (items.length === 0) return null;

  return {
    title: special ? special.badge : isUser ? 'Message' : ctx.agentLabel || 'Assistant',
    items,
  };
}

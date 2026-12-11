import { safeHttpUrl } from './urlSafety.ts';

/**
 * Deciding when the app has to open a link itself.
 *
 * `target="_blank"` is a no-op inside the desktop webview: there is no tab to open and no
 * new-window handler configured, so the click is simply swallowed and the link appears broken.
 * Every `target="_blank"` anchor in the app had that problem — 24 of them across 8 files,
 * including every URL in a chat message — because each one relied on browser behaviour the
 * desktop shell does not provide.
 *
 * Handled once by delegation at the app root rather than per anchor, so a link added later works
 * without anyone remembering this. That is only safe if the predicate is conservative about what
 * it takes over, which is what this is.
 */

export interface ExternalLinkClick {
  /** The anchor's `href`. */
  href?: string | null;
  /** The anchor's `target`. */
  target?: string | null;
  /** Another handler has already claimed this click. */
  defaultPrevented?: boolean;
  /** A non-primary mouse button — let the platform do whatever it does. */
  button?: number;
}

/**
 * Whether to take over the click and open the URL ourselves.
 *
 * Returns the safe URL to open, or `null` to leave the click alone.
 */
export function externalLinkToOpen(click: ExternalLinkClick): string | null {
  // Something closer to the element already decided what this click means — the Android handler
  // in `AeMarkdown`, or a file chip opening an editor. Taking it over would double-handle it.
  if (click.defaultPrevented) return null;

  // Only primary-button clicks. `button` is absent for keyboard activation, which should work.
  if (typeof click.button === 'number' && click.button !== 0) return null;

  // Only links that asked for a new window. Anything targeting the current document is internal
  // navigation — a router link, an in-page anchor — and hijacking those would break the app.
  if ((click.target ?? '').trim().toLowerCase() !== '_blank') return null;

  // `safeHttpUrl` is the existing guard: http(s) only, so `javascript:` and `file:` cannot be
  // handed to the OS opener.
  return safeHttpUrl(click.href ?? null);
}

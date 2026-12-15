/**
 * Pure helpers for `?session=<id>` deep-link consumption in WorkView.
 *
 * When another view (such as SpecFlow's Agent Panel "Open in Work ↗" button,
 * Spec Notepad bubbles, or the Command Palette) navigates to `/?session=<id>`,
 * WorkView must select that session ONCE and immediately strip `session` from
 * the URL query. Leaving `?session=<id>` in the URL causes subsequent session
 * list changes or view reactivations to forcibly snap the user back to the
 * deep-linked session whenever they try to switch agents in Work.
 */

export interface SessionDeepLinkCandidate {
  key: string;
  entityId?: string | null;
  clawtreeName?: string | null;
}

export interface SessionQueryResolution {
  /** Session key to select, or null if nothing should be selected right now. */
  matchKey: string | null;
  /** Whether `session` should be stripped from `route.query` now. */
  shouldStripQuery: boolean;
  /** Value to record as `lastConsumedSessionParam` (null clears it). */
  nextConsumedParam: string | null;
}

export function normalizeSessionQueryParam(raw: unknown): string {
  if (typeof raw === 'string') return raw.trim();
  if (Array.isArray(raw) && typeof raw[0] === 'string') return raw[0].trim();
  return '';
}

export function isWorkRoutePath(path: string): boolean {
  return path === '/' || path === '/work';
}

export function resolveSessionQueryDeepLink(opts: {
  routePath: string;
  rawSessionParam: unknown;
  lastConsumedParam: string | null;
  sessions: readonly SessionDeepLinkCandidate[];
}): SessionQueryResolution {
  const targetId = normalizeSessionQueryParam(opts.rawSessionParam);
  if (!targetId) {
    return {
      matchKey: null,
      shouldStripQuery: false,
      nextConsumedParam: null,
    };
  }
  if (!isWorkRoutePath(opts.routePath)) {
    return {
      matchKey: null,
      shouldStripQuery: false,
      nextConsumedParam: opts.lastConsumedParam,
    };
  }
  if (opts.lastConsumedParam === targetId) {
    // Already applied this deep link; keep stripping if router.replace hasn't settled yet,
    // without re-selecting and overriding a manual session switch.
    return {
      matchKey: null,
      shouldStripQuery: true,
      nextConsumedParam: opts.lastConsumedParam,
    };
  }
  const match = opts.sessions.find(
    (s) =>
      s.entityId === targetId ||
      s.key === targetId ||
      s.key === `agent:${targetId}` ||
      s.clawtreeName === targetId
  );
  if (!match) {
    return {
      matchKey: null,
      shouldStripQuery: false,
      nextConsumedParam: opts.lastConsumedParam,
    };
  }
  return {
    matchKey: match.key,
    shouldStripQuery: true,
    nextConsumedParam: targetId,
  };
}

export function stripQueryKey<T extends Record<string, unknown>>(
  query: T,
  keyToRemove: string
): Record<string, unknown> {
  const next: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(query)) {
    if (k !== keyToRemove) {
      next[k] = v;
    }
  }
  return next;
}

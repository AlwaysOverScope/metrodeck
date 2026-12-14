/**
 * The "new messages" line, as Discord does it: a divider at the point you last read up to.
 *
 * Distinct from the existing `unseenMessagesCount` pill, which is about *this* visit — it counts
 * items that arrive while you are scrolled up and resets the moment you reach the bottom. This is
 * about the gap between visits: you leave a session, work lands while you are elsewhere, and on
 * your way back the divider says where to start reading.
 *
 * The one behaviour worth getting right is that the line **holds still**. A boundary recomputed
 * on every render would slide down as you read and never let you find your place, so once a visit
 * has a boundary it keeps it until the session is left — which is exactly why `pinnedId` is an
 * input here rather than state derived inside.
 */

/** Only the parts of a rendered turn this needs. */
export interface UnreadCandidate {
  id: string;
  createdAt?: string | null;
  role: string;
}

export interface UnreadBoundaryInput {
  /** Feed items in display order. */
  items: readonly UnreadCandidate[];
  /** Server timestamp this session was last read up to, or null if never. */
  lastReadAt?: string | null;
  /**
   * The boundary already chosen for this visit. Kept so the line does not move while reading,
   * and dropped automatically once the item it points at is gone.
   */
  pinnedId?: string | null;
}

/**
 * The id of the item the divider belongs above, or `null` for no divider.
 */
export function resolveUnreadBoundary(input: UnreadBoundaryInput): string | null {
  const { items } = input;

  // An established boundary wins while its item is still on screen. This is what keeps the line
  // from walking down the feed as more arrives, or vanishing the moment you catch up.
  if (input.pinnedId && items.some((i) => i.id === input.pinnedId)) {
    return input.pinnedId;
  }

  // Never visited: everything is technically unread, but a divider above the whole history tells
  // you nothing. The marker gets set on this visit, so the next one is meaningful.
  const lastRead = parseTime(input.lastReadAt);
  if (lastRead === null) return null;

  const first = items.find((item) => {
    // Your own prompts are not unread — sending one means you were here.
    if (item.role === 'user') return false;
    const ts = parseTime(item.createdAt);
    return ts !== null && ts > lastRead;
  });
  return first?.id ?? null;
}

/**
 * The newest timestamp in the feed, which is what "read up to here" means once you have seen it.
 *
 * Takes the maximum rather than the last item's: a feed can carry a local echo or a divider with
 * no timestamp at the end, and ordering is by correlation rather than strictly by clock.
 */
export function newestFeedTimestamp(items: readonly UnreadCandidate[]): string | null {
  let bestRaw: string | null = null;
  let bestMs = Number.NEGATIVE_INFINITY;
  for (const item of items) {
    const ms = parseTime(item.createdAt);
    if (ms !== null && ms > bestMs) {
      bestMs = ms;
      bestRaw = item.createdAt ?? null;
    }
  }
  return bestRaw;
}

/**
 * Whether what is on screen now counts as read.
 *
 * Deliberately strict: the window has to be visible and the reader at the bottom of the feed.
 * Marking a session read because it happened to be mounted behind another window is how an
 * unread marker stops being trustworthy, and an untrustworthy one is worse than none.
 */
export function shouldMarkRead(input: {
  isActiveSession: boolean;
  isChatVisible: boolean;
  documentVisible: boolean;
  nearBottom: boolean;
}): boolean {
  return (
    input.isActiveSession && input.isChatVisible && input.documentVisible && input.nearBottom
  );
}

/**
 * `null` for anything unusable, so a malformed stamp never reads as 1970.
 *
 * The `isFinite` check is about the contract rather than today's behaviour: `NaN` compares false
 * against everything, so letting it through happens to produce the same answers here — but this
 * returns `number | null`, and a `NaN` escaping into a future sort or `Math.min` would be wrong
 * in a way that is very hard to see.
 */
function parseTime(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

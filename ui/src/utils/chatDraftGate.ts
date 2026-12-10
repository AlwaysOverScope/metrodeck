/**
 * Whether a change to a composer field should be written through as the user's draft.
 *
 * Lives apart from `useChatDraft` so it can be exercised without a Vue reactivity scope or
 * IndexedDB, and because the three reasons not to persist are easy to collapse into each other by
 * accident — and each one corresponds to a different way of losing someone's half-written
 * message.
 */
export interface DraftPersistGate {
  /** We are populating the field ourselves while switching conversation. */
  loading: boolean;
  /** The composer is borrowed to edit something that is not a draft — e.g. a queued prompt. */
  paused: boolean;
  /** There is a conversation to file the draft under. */
  hasKey: boolean;
}

export function shouldPersistDraft({ loading, paused, hasKey }: DraftPersistGate): boolean {
  return !loading && !paused && hasKey;
}

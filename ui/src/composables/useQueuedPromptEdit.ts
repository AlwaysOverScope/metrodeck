import { computed, onScopeDispose, ref, watch, type Ref } from 'vue';
import {
  DRAFT_CURSOR,
  moveRecallCursor,
  queueIndexForCursor,
  type RecallDirection,
} from '../utils/queueRecall.ts';

/** Renew well inside the daemon's two-minute lease, so one lost request does not end the pause. */
const HOLD_RENEW_MS = 45_000;

export interface EditableQueueItem {
  id: string;
  prompt: string;
  command_id?: string;
}

/** `off`: this message cannot be paused, so it may still go out while it is being edited. */
export type QueueHoldState = 'pending' | 'paused' | 'off';

export interface QueuedPromptEditOptions<T extends EditableQueueItem> {
  /** Owned by the host, because its draft storage must know not to save a borrowed composer. */
  editingId: Ref<string | null>;
  stashedDraft: Ref<string>;
  text: Ref<string>;
  queue: () => readonly T[];
  /** The conversation on screen. An edit never follows the reader to another one. */
  scope: () => string | null;
  canHold: (item: T) => boolean;
  setHold: (item: T, hold: boolean) => Promise<unknown>;
  /** Resolves false when the edit did not reach the queue; the editor then stays open. */
  save: (item: T, text: string) => Promise<boolean>;
  remove: (item: T) => Promise<void>;
  /** Resize the composer and put the cursor in it. */
  focus: (where: 'start' | 'end' | 'closed') => void;
  /** The message was sent or revoked mid-edit. `kept` means the edit is now the draft. */
  onGone: (kept: boolean) => void;
}

/**
 * Editing a queued prompt in the composer.
 *
 * The message is tracked by id, never by position: while it is paused the ones behind it keep
 * running and new ones keep arriving, so its position moves under the editor.
 */
export function useQueuedPromptEdit<T extends EditableQueueItem>(opts: QueuedPromptEditOptions<T>) {
  const { editingId, stashedDraft, text } = opts;
  const holdState = ref<QueueHoldState>('off');
  const saving = ref(false);
  let original: T | null = null;
  let editScope: string | null = null;

  const index = computed(() => opts.queue().findIndex((q) => q.id === editingId.value));
  const item = computed<T | null>(() => opts.queue()[index.value] ?? null);
  const label = computed(() =>
    index.value < 0 ? '' : `${index.value + 1} of ${opts.queue().length}`
  );
  const isDirty = () => original !== null && text.value.trim() !== original.prompt.trim();

  // Requests run one at a time, so a release can never overtake the hold it cancels.
  let requests: Promise<unknown> = Promise.resolve();
  let held: T | null = null;
  let renewTimer: ReturnType<typeof setInterval> | null = null;

  function requestHold(target: T) {
    requests = requests.then(async () => {
      if (held !== target) return;
      let ok = true;
      try {
        await opts.setHold(target, true);
      } catch {
        ok = false;
      }
      if (held === target) holdState.value = ok ? 'paused' : 'off';
    });
  }

  function startHold(target: T) {
    stopHold(true);
    if (!opts.canHold(target)) return;
    held = target;
    holdState.value = 'pending';
    requestHold(target);
    renewTimer = setInterval(() => requestHold(target), HOLD_RENEW_MS);
  }

  function stopHold(release: boolean) {
    const target = held;
    held = null;
    holdState.value = 'off';
    if (renewTimer !== null) clearInterval(renewTimer);
    renewTimer = null;
    // A failed release is harmless: the lease runs out and the message goes back in line.
    if (target && release) requests = requests.then(() => opts.setHold(target, false)).catch(() => {});
  }

  function open(target: T, caret: 'start' | 'end') {
    if (editingId.value === null) stashedDraft.value = text.value;
    original = target;
    editScope = opts.scope();
    editingId.value = target.id;
    text.value = target.prompt;
    startHold(target);
    opts.focus(caret);
  }

  function close(nextText: string | null, release: boolean) {
    stopHold(release);
    // Cleared before the text changes, so the restored draft is saved as a draft again.
    editingId.value = null;
    original = null;
    stashedDraft.value = '';
    if (nextText !== null) text.value = nextText;
    opts.focus('closed');
  }

  /** Open a specific message, saving the one already open if it was changed. */
  async function begin(target: T) {
    if (editingId.value === target.id) {
      opts.focus('end');
      return;
    }
    if (editingId.value !== null && isDirty() && !(await save())) return;
    open(target, 'end');
  }

  /**
   * Arrow-key browsing. Returns false when the key should just move the caret, which includes
   * any time the open message has unsaved changes.
   */
  function step(direction: RecallDirection): boolean {
    const editing = editingId.value !== null;
    if (saving.value || (editing && isDirty())) return false;
    const queue = opts.queue();
    const cursor = editing && index.value >= 0 ? queue.length - 1 - index.value : DRAFT_CURSOR;
    const next = moveRecallCursor(cursor, direction, queue.length);
    if (next === cursor) return editing;
    const at = queueIndexForCursor(next, queue.length);
    if (at === null) cancel();
    // Caret at the top so another Up keeps walking back instead of moving within the text.
    else open(queue[at], 'start');
    return true;
  }

  function cancel() {
    if (editingId.value !== null) close(stashedDraft.value, true);
  }

  async function save(): Promise<boolean> {
    const target = item.value;
    if (!target || saving.value) return false;
    const next = text.value.trim();
    if (next && !isDirty()) {
      cancel();
      return true;
    }
    saving.value = true;
    // Saving releases the message, so a renewal still on its way must land first.
    stopHold(false);
    let ok = false;
    try {
      await requests;
      if (next) {
        ok = await opts.save(target, next);
      } else {
        // Clearing the composer is a request to drop the prompt, not to queue an empty one.
        await opts.remove(target);
        ok = true;
      }
    } catch {
      ok = false;
    } finally {
      saving.value = false;
    }
    // Switched conversation while the request ran: the composer is no longer ours to touch.
    if (editingId.value !== target.id) return ok;
    if (ok) close(stashedDraft.value, false);
    else if (item.value) startHold(item.value);
    return ok;
  }

  watch(
    () => editingId.value === null || saving.value || index.value >= 0,
    (present) => {
      if (present) return;
      if (opts.scope() !== editScope) {
        close(null, true);
        return;
      }
      // An optimistic entry swaps its temporary id for the daemon's once it is accepted.
      const was = original;
      const swapped = was?.id.startsWith('opt-q-')
        ? opts.queue().find((q) =>
            was.command_id ? q.command_id === was.command_id : q.prompt === was.prompt
          )
        : undefined;
      if (swapped) {
        original = swapped;
        editingId.value = swapped.id;
        startHold(swapped);
        return;
      }
      const kept = isDirty() && text.value.trim() !== '';
      const draft = stashedDraft.value;
      close(kept ? [text.value, draft].filter((t) => t.trim()).join('\n\n') : draft, false);
      opts.onGone(kept);
    }
  );

  watch(opts.scope, () => {
    if (editingId.value !== null && opts.scope() !== editScope) close(null, true);
  });

  onScopeDispose(() => stopHold(true));

  return { item, label, holdState, saving, begin, step, cancel, save };
}

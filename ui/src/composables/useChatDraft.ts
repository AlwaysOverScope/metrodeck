import { ref, watch, onUnmounted, type Ref } from 'vue';

import { durableStorage } from '@/services/storage';

/**
 * A per-conversation prompt draft that survives switching away and reloading.
 *
 * Work has had this for a while; the SpecFlow agent composer did not, so switching agents threw
 * away whatever you had half-written. The behaviour here is deliberately the same as Work's, so
 * the two composers feel identical rather than merely similar:
 *
 * - The in-memory cache is authoritative and updates on every keystroke, so switching away and
 *   back is instant with no flicker and no lost character.
 * - localStorage is read synchronously when switching in, because an async read would let an
 *   empty textarea paint first.
 * - Both persisted mirrors are written on a debounce. localStorage in particular is a
 *   synchronous, disk-backed write; doing it per keystroke janks the caret on long drafts.
 * - `flush()` writes immediately, for the moments that must not be lost to the debounce: sending,
 *   switching conversation, and unmount.
 */
export interface UseChatDraftOptions {
  /** Namespace so different composers cannot collide on the same conversation id. */
  storagePrefix: string;
  /** How long to wait before persisting. Matches Work's composer. */
  debounceMs?: number;
}

export interface UseChatDraft {
  /** The live draft. Bind this with `v-model`. */
  text: Ref<string>;
  /** Persist the current draft now, bypassing the debounce. */
  flush: () => void;
  /** Clear the draft for the active conversation, e.g. after a successful send. */
  clear: () => void;
}

export function useChatDraft(
  conversationKey: Ref<string | null | undefined>,
  opts: UseChatDraftOptions
): UseChatDraft {
  const debounceMs = opts.debounceMs ?? 200;
  const text = ref('');

  // Authoritative, synchronous, and never waits on storage.
  const cache: Record<string, string> = {};
  let timer: ReturnType<typeof setTimeout> | null = null;
  // Suppresses the persist watcher while we populate the field during a switch.
  let loading = false;
  // Guards against a slow IndexedDB read landing after the user moved on again.
  let loadSeq = 0;

  const lsKey = (key: string) => `${opts.storagePrefix}:${key}`;
  const idbKey = (key: string) => `${opts.storagePrefix}/${key}`;

  function persist(key: string, value: string) {
    try {
      if (value) localStorage.setItem(lsKey(key), value);
      else localStorage.removeItem(lsKey(key));
    } catch {
      // ignore quota / private-mode errors
    }
    void durableStorage.saveDraft(idbKey(key), value);
  }

  function flushKey(key: string | null | undefined, value: string) {
    if (!key) return;
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    cache[key] = value;
    persist(key, value);
  }

  function flush() {
    flushKey(conversationKey.value, text.value);
  }

  function clear() {
    const key = conversationKey.value;
    if (!key) {
      text.value = '';
      return;
    }
    loading = true;
    text.value = '';
    loading = false;
    flushKey(key, '');
  }

  function readSync(key: string): string | undefined {
    if (Object.prototype.hasOwnProperty.call(cache, key)) return cache[key];
    try {
      const raw = localStorage.getItem(lsKey(key));
      if (raw !== null) {
        cache[key] = raw;
        return raw;
      }
    } catch {
      // ignore storage errors
    }
    return undefined;
  }

  watch(
    conversationKey,
    async (nextKey, prevKey) => {
      // Flush synchronously BEFORE swapping, or the outgoing draft is lost.
      if (prevKey && prevKey !== nextKey) flushKey(prevKey, text.value);

      const seq = ++loadSeq;
      loading = true;
      text.value = nextKey ? readSync(nextKey) ?? '' : '';
      loading = false;
      if (!nextKey) return;

      // Only consult IndexedDB when neither memory nor localStorage knew about this key,
      // e.g. a fresh tab where localStorage was cleared but the durable store survived.
      if (readSync(nextKey) !== undefined) return;
      const stored = await durableStorage.loadDraft(idbKey(nextKey));
      if (seq !== loadSeq || conversationKey.value !== nextKey) return;
      if (stored && !text.value) {
        cache[nextKey] = stored;
        loading = true;
        text.value = stored;
        loading = false;
      }
    },
    { immediate: true }
  );

  watch(text, (value) => {
    if (loading) return;
    const key = conversationKey.value;
    if (!key) return;
    cache[key] = value;
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      persist(key, value);
    }, debounceMs);
  });

  onUnmounted(flush);

  return { text, flush, clear };
}

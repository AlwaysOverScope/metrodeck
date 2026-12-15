import { ref, unref, watch, onActivated, onDeactivated, onUnmounted, type MaybeRefOrGetter, type Ref } from 'vue';

import { durableStorage } from '@/services/storage';
import { useCollabStore } from '@/stores/collab';
import { useSettingsStore } from '@/stores/settings';
import { shouldFlushDraftValue, shouldPersistDraft } from '@/utils/chatDraftGate';
import {
  makeDraftRoomId,
  reconcileIncomingDraft,
  reconcileIncomingDraftClear,
} from '@/utils/collabReconcile';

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
  /**
   * While true, the field is not the user's draft and must not be persisted.
   *
   * Needed because the composer is reused to edit a queued prompt recalled with Up: writing that
   * text through would overwrite the draft the user stashed, and resurrect it on a reload.
   * `flush()` and `clear()` still work, so a caller can correct the stored value on the way out.
   */
  paused?: MaybeRefOrGetter<boolean>;
  /**
   * Optional project scope enabling live cross-device draft mirroring over the optional
   * WebSocket collaboration layer when enabled in Settings.
   */
  collabProjectId?: MaybeRefOrGetter<string | null | undefined>;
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
  const isPaused = () =>
    typeof opts.paused === 'function' ? opts.paused() : Boolean(unref(opts.paused));
  const resolveCollabProjectId = () =>
    opts.collabProjectId === undefined
      ? null
      : typeof opts.collabProjectId === 'function'
        ? opts.collabProjectId()
        : unref(opts.collabProjectId);
  const collabEnabledForDraft = opts.collabProjectId !== undefined;
  const settings = collabEnabledForDraft ? useSettingsStore() : null;
  const collab = collabEnabledForDraft ? useCollabStore() : null;
  let collabTimer: ReturnType<typeof setTimeout> | null = null;
  let leaveCollabRoom: (() => void) | null = null;
  let unsubDraftUpdate: (() => void) | null = null;
  let unsubDraftClear: (() => void) | null = null;
  let activeCollabRoomId: string | null = null;
  let isActiveView = true;
  const draftVersions: Record<string, number> = {};

  // Authoritative, synchronous, and never waits on storage.
  const cache: Record<string, string> = {};
  let timer: ReturnType<typeof setTimeout> | null = null;
  // Suppresses the persist watcher while we populate the field during a switch.
  let loading = false;
  // Tracks which conversation key has actually been hydrated into `text` so an unhydrated empty
  // mount can never overwrite a saved draft on disk.
  let hydratedKey: string | null = null;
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

  function flushKey(key: string | null | undefined, value: string, forceClear = false) {
    if (!shouldFlushDraftValue({ value, sessionKey: key, hydratedKey, forceClear }) || !key) {
      return;
    }
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    cache[key] = value;
    persist(key, value);
  }

  function flush() {
    if (isPaused()) return;
    flushKey(conversationKey.value, text.value);
  }

  function detachCollabRoom() {
    if (collabTimer) {
      clearTimeout(collabTimer);
      collabTimer = null;
    }
    unsubDraftUpdate?.();
    unsubDraftUpdate = null;
    unsubDraftClear?.();
    unsubDraftClear = null;
    leaveCollabRoom?.();
    leaveCollabRoom = null;
    activeCollabRoomId = null;
  }

  function attachCollabRoom(key: string | null | undefined) {
    detachCollabRoom();
    if (!isActiveView || !collab || !settings || !key) return;
    const pid = resolveCollabProjectId() || 'global';
    const roomId = makeDraftRoomId(pid, `${opts.storagePrefix}:${key}`);
    activeCollabRoomId = roomId;
    leaveCollabRoom = collab.joinRoom(roomId);
    unsubDraftUpdate = collab.onDraftUpdate(roomId, (incoming) => {
      if (conversationKey.value !== key || isPaused()) return;
      if (incoming.updated_by.client_id === collab.effectiveClientId) {
        draftVersions[key] = Math.max(draftVersions[key] ?? 0, incoming.version);
        return;
      }
      const res = reconcileIncomingDraft({
        localText: text.value,
        localVersion: draftVersions[key] ?? 0,
        incoming,
        selfUserId: collab.selfActor?.user_id,
        selfClientId: collab.effectiveClientId,
      });
      if (res.action === 'mirror_local') {
        draftVersions[key] = res.version;
        cache[key] = res.text;
        loading = true;
        text.value = res.text;
        loading = false;
        persist(key, res.text);
      }
    });
    unsubDraftClear = collab.onDraftClear(roomId, (payload) => {
      if (conversationKey.value !== key || isPaused()) return;
      const res = reconcileIncomingDraftClear({
        localVersion: draftVersions[key] ?? 0,
        incomingVersion: payload.version,
        clearedByUserId: payload.clearedBy.user_id,
        clearedByClientId: payload.clearedBy.client_id,
        selfUserId: collab.selfActor?.user_id,
        selfClientId: collab.effectiveClientId,
      });
      if (res.action === 'clear_local') {
        draftVersions[key] = res.version;
        cache[key] = '';
        loading = true;
        text.value = '';
        loading = false;
        persist(key, '');
      }
    });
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
    flushKey(key, '', true);
    if (collab && activeCollabRoomId) {
      const nextVer = (draftVersions[key] ?? 0) + 1;
      draftVersions[key] = nextVer;
      collab.publishDraftClear({
        roomId: activeCollabRoomId,
        projectId: resolveCollabProjectId() || 'global',
        sessionKey: `${opts.storagePrefix}:${key}`,
        version: nextVer,
      });
    }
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
      if (prevKey && prevKey !== nextKey && !isPaused()) flushKey(prevKey, text.value);

      const seq = ++loadSeq;
      loading = true;
      const syncVal = nextKey ? readSync(nextKey) : undefined;
      text.value = nextKey ? syncVal ?? '' : '';
      hydratedKey = nextKey ?? null;
      loading = false;
      attachCollabRoom(nextKey);
      if (!nextKey) return;

      // Only consult IndexedDB when neither memory nor localStorage knew about this key,
      // e.g. a fresh tab where localStorage was cleared but the durable store survived.
      if (syncVal !== undefined) return;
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
    const key = conversationKey.value;
    if (!shouldPersistDraft({ loading, paused: isPaused(), hasKey: Boolean(key) }) || !key) return;
    cache[key] = value;
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      persist(key, value);
    }, debounceMs);
    if (collab && activeCollabRoomId) {
      if (collabTimer) clearTimeout(collabTimer);
      const roomId = activeCollabRoomId;
      const pid = resolveCollabProjectId() || 'global';
      collabTimer = setTimeout(() => {
        collabTimer = null;
        const nextVer = (draftVersions[key] ?? 0) + 1;
        draftVersions[key] = nextVer;
        collab.publishDraftUpdate({
          roomId,
          projectId: pid,
          sessionKey: `${opts.storagePrefix}:${key}`,
          text: value,
          version: nextVer,
        });
      }, 80);
    }
  }, { flush: 'sync' });

  onActivated(() => {
    isActiveView = true;
    attachCollabRoom(conversationKey.value);
  });
  onDeactivated(() => {
    isActiveView = false;
    flush();
    detachCollabRoom();
  });
  onUnmounted(() => {
    isActiveView = false;
    flush();
    detachCollabRoom();
  });

  return { text, flush, clear };
}

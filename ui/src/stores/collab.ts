import { defineStore } from 'pinia';
import { computed, ref, watch } from 'vue';
import type {
  CollabActor,
  CollabConfig,
  CollabDraftAck,
  CollabDraftState,
  CollabNoteLiveState,
  CollabPresenceEntry,
  CollabScope,
  CollabStatusResponse,
  CollabTextOp,
  UpdateCollabConfigRequest,
} from '@/types/protocol';
import { AeApiClient, ApiHttpError } from '@/services/api';
import { getAndroidDeviceInfo, isAndroidNativeApp } from '@/services/androidBridge';
import {
  RealtimeCollabClient,
  type CollabConnectionState,
  type CollabWsTicketResult,
} from '@/services/collabClient';
import {
  getFreshCloudSession,
  getJwtExpMs,
  loadDeviceSession,
  refreshDeviceSession,
} from '@/services/driveSync';
import { isLocalhostUrl, raceInfraEndpoints } from '@/services/endpointRace';
import { loadSavedInfras } from '@/services/pairing';
import { isTauriRuntime } from '@/services/tauriBridge';
import {
  applyRoomSnapshotToMaps,
  isVerifiedRelaySelfActor,
  makeDraftRoomId,
} from '@/utils/collabReconcile';
import { transformCursorRange } from '@/utils/collabTextOt';
import {
  buildAutoCollabCandidates,
  classifyCollabCandidateKind,
  computeAutoCollabCandidateSignature,
  electAutoCollabHub,
  isCredentialSafeCollabUrl,
  type AutoCollabElectionResult,
} from '@/utils/collabAutoPeer';
import {
  buildCollabDeviceList,
  detectClientDeviceName,
  formatCollabHubHost,
} from '@/utils/collabDevices';
import { useAppStore } from './app';
import { useSettingsStore } from './settings';

type DraftHandler = (draft: CollabDraftState, meta?: { fromSnapshot?: boolean }) => void;
type DraftAckHandler = (ack: CollabDraftAck) => void;
type DraftClearHandler = (payload: {
  roomId: string;
  projectId: string;
  sessionKey: string;
  version: number;
  clearedBy: CollabActor;
}) => void;
type RoomSnapshotHandler = (payload: {
  roomId: string;
  peers: CollabPresenceEntry[];
  drafts: CollabDraftState[];
  note: CollabNoteLiveState | null;
}) => void;
type NoteLiveHandler = (note: CollabNoteLiveState) => void;
type NotePersistedHandler = (payload: {
  roomId: string;
  projectId: string;
  relPath: string;
  persistedVersion: number;
  contentHash?: string | null;
  savedBy: CollabActor;
}) => void;

export const useCollabStore = defineStore('collab', () => {
  const settings = useSettingsStore();
  const app = useAppStore();

  const connectionState = ref<CollabConnectionState>(
    settings.collabEnabled ? 'offline' : 'disabled'
  );
  const scope = ref<CollabScope | null>(null);
  const selfActor = ref<CollabActor | null>(null);
  const daemonConfig = ref<CollabConfig | null>(null);
  const daemonStatus = ref<CollabStatusResponse | null>(null);
  const connectedPeers = ref<number>(0);
  const scopePeers = ref<CollabActor[]>([]);
  const activeHubUrl = ref<string | null>(null);
  const lastError = ref<string | null>(null);
  const electedHub = ref<AutoCollabElectionResult | null>(null);
  const probingAutoPeer = ref<boolean>(false);

  const effectiveClientId = computed(() => selfActor.value?.client_id || settings.clientId);

  const collabDeviceSummary = computed(() =>
    buildCollabDeviceList({
      peers: scopePeers.value,
      selfActor: selfActor.value,
      selfClientId: effectiveClientId.value,
      connectionState: connectionState.value,
      connectedPeers: connectedPeers.value,
    })
  );

  const activeHubHost = computed(() => formatCollabHubHost(activeHubUrl.value));

  const roomPeers = ref<Record<string, CollabPresenceEntry[]>>({});
  const roomDrafts = ref<Record<string, Record<string, CollabDraftState>>>({});
  const roomNotes = ref<Record<string, CollabNoteLiveState | null>>({});

  const draftListeners = new Map<string, Set<DraftHandler>>();
  const draftAckListeners = new Map<string, Set<DraftAckHandler>>();
  const draftClearListeners = new Map<string, Set<DraftClearHandler>>();
  const anyDraftListeners = new Set<DraftHandler>();
  const anyDraftAckListeners = new Set<DraftAckHandler>();
  const anyDraftClearListeners = new Set<DraftClearHandler>();
  const roomSnapshotListeners = new Map<string, Set<RoomSnapshotHandler>>();
  const noteLiveListeners = new Map<string, Set<NoteLiveHandler>>();
  const notePersistedListeners = new Map<string, Set<NotePersistedHandler>>();

  const api = new AeApiClient(() => ({
    baseUrl: settings.serverUrl,
    authToken: settings.authToken,
  }));

  function detectDeviceName(): string {
    const androidInfo = getAndroidDeviceInfo();
    return detectClientDeviceName({
      isLocalDaemon: isLocalhostUrl(settings.serverUrl),
      tailscaleDnsName: app.localInfra?.tailscale?.dns_name ?? null,
      androidManufacturer: androidInfo?.manufacturer ?? null,
      androidModel: androidInfo?.model ?? null,
      userAgent: typeof navigator !== 'undefined' ? navigator.userAgent : null,
      isAndroid: isAndroidNativeApp(),
      isTauri: isTauriRuntime(),
    });
  }

  function detectPlatform(): 'desktop' | 'web' | 'android' {
    if (isAndroidNativeApp()) return 'android';
    return isTauriRuntime() ? 'desktop' : 'web';
  }

  function isDeviceOffline(): boolean {
    if (settings.simulatedOffline) return true;
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return true;
    return false;
  }

  function upsertPeer(roomId: string, peer: CollabPresenceEntry) {
    const existing = roomPeers.value[roomId] ?? [];
    const filtered = existing.filter((p) => p.actor.client_id !== peer.actor.client_id);
    roomPeers.value = {
      ...roomPeers.value,
      [roomId]: [...filtered, peer],
    };
  }

  function removePeer(roomId: string, clientId: string) {
    const existing = roomPeers.value[roomId];
    if (!existing) return;
    roomPeers.value = {
      ...roomPeers.value,
      [roomId]: existing.filter((p) => p.actor.client_id !== clientId),
    };
  }

  function emitDraftToListeners(draft: CollabDraftState, fromSnapshot: boolean) {
    const meta = { fromSnapshot };
    const set = draftListeners.get(draft.room_id);
    if (set) {
      for (const fn of set) {
        try {
          fn(draft, meta);
        } catch {
          // ignore listener failure
        }
      }
    }
    for (const fn of anyDraftListeners) {
      try {
        fn(draft, meta);
      } catch {
        // ignore listener failure
      }
    }
  }

  function updatePeerActivityInRoom(roomId: string, clientId: string, activity: string) {
    const existing = roomPeers.value[roomId];
    if (!existing || existing.length === 0) return;
    let changed = false;
    const next = existing.map((p) => {
      if (p.actor.client_id === clientId && p.activity !== activity) {
        changed = true;
        return { ...p, activity };
      }
      return p;
    });
    if (changed) {
      roomPeers.value = { ...roomPeers.value, [roomId]: next };
    }
  }

  function updatePeerCursorInRoom(
    roomId: string,
    clientId: string,
    cursorStart: number | null,
    cursorEnd: number | null
  ) {
    const existing = roomPeers.value[roomId];
    if (!existing || existing.length === 0) return;
    let changed = false;
    const next = existing.map((p) => {
      if (p.actor.client_id === clientId) {
        if (p.cursor_start !== cursorStart || p.cursor_end !== cursorEnd) {
          changed = true;
          return { ...p, cursor_start: cursorStart, cursor_end: cursorEnd };
        }
      }
      return p;
    });
    if (changed) {
      roomPeers.value = { ...roomPeers.value, [roomId]: next };
    }
  }

  function transformPeerCursorsInRoom(
    roomId: string,
    ops: ReadonlyArray<CollabTextOp>,
    maxLen: number,
    opts?: { excludeClientId?: string; onlyUserId?: string | null }
  ) {
    if (!ops.length) return;
    const existing = roomPeers.value[roomId];
    if (!existing || existing.length === 0) return;
    let changed = false;
    const next = existing.map((p) => {
      if (opts?.excludeClientId && p.actor.client_id === opts.excludeClientId) return p;
      if (opts?.onlyUserId && p.actor.user_id !== opts.onlyUserId) return p;
      if (typeof p.cursor_start !== 'number') return p;
      const start = p.cursor_start;
      const end = typeof p.cursor_end === 'number' ? p.cursor_end : start;
      const shifted = transformCursorRange(start, end, ops, maxLen, false);
      if (shifted.start !== p.cursor_start || shifted.end !== p.cursor_end) {
        changed = true;
        return { ...p, cursor_start: shifted.start, cursor_end: shifted.end };
      }
      return p;
    });
    if (changed) {
      roomPeers.value = { ...roomPeers.value, [roomId]: next };
    }
  }

  function notifyDraft(draft: CollabDraftState) {
    const curRoom = { ...(roomDrafts.value[draft.room_id] ?? {}) };
    if (draft.text) {
      curRoom[draft.updated_by.user_id] = draft;
    } else {
      delete curRoom[draft.updated_by.user_id];
    }
    roomDrafts.value = { ...roomDrafts.value, [draft.room_id]: curRoom };

    // Keep the authoring peer's live cursor & activity up to date in roomPeers,
    // and shift other same-user peers' cursors forward through the committed ops.
    const existingPeers = roomPeers.value[draft.room_id] ?? [];
    const authorActivity = draft.text.trim().length > 0 ? 'typing' : 'viewing';
    const hasAuthor = existingPeers.some((p) => p.actor.client_id === draft.updated_by.client_id);
    let nextPeers = existingPeers.map((p) => {
      if (p.actor.client_id === draft.updated_by.client_id) {
        return {
          ...p,
          activity: authorActivity,
          cursor_start:
            typeof draft.cursor_start === 'number' ? draft.cursor_start : p.cursor_start ?? null,
          cursor_end:
            typeof draft.cursor_end === 'number'
              ? draft.cursor_end
              : typeof draft.cursor_start === 'number'
                ? draft.cursor_start
                : p.cursor_end ?? null,
          last_seen_at: draft.updated_at,
        };
      }
      if (
        p.actor.user_id === draft.updated_by.user_id &&
        draft.ops &&
        draft.ops.length > 0 &&
        typeof p.cursor_start === 'number'
      ) {
        const end = typeof p.cursor_end === 'number' ? p.cursor_end : p.cursor_start;
        const shifted = transformCursorRange(p.cursor_start, end, draft.ops, draft.text.length, false);
        return { ...p, cursor_start: shifted.start, cursor_end: shifted.end };
      }
      return p;
    });
    if (!hasAuthor && draft.updated_by.client_id !== effectiveClientId.value) {
      nextPeers = [
        ...nextPeers,
        {
          actor: draft.updated_by,
          room_id: draft.room_id,
          activity: authorActivity,
          cursor_start: typeof draft.cursor_start === 'number' ? draft.cursor_start : null,
          cursor_end:
            typeof draft.cursor_end === 'number'
              ? draft.cursor_end
              : typeof draft.cursor_start === 'number'
                ? draft.cursor_start
                : null,
          last_seen_at: draft.updated_at,
        },
      ];
    }
    roomPeers.value = { ...roomPeers.value, [draft.room_id]: nextPeers };
    emitDraftToListeners(draft, false);
  }

  function syncOwnCachedDraftInRoom(opts: {
    roomId: string;
    projectId: string;
    sessionKey: string;
    text: string;
    version: number;
    cursorStart?: number | null;
    cursorEnd?: number | null;
    ops?: CollabTextOp[];
  }) {
    const self = selfActor.value;
    const curRoom = { ...(roomDrafts.value[opts.roomId] ?? {}) };
    if (opts.text) {
      if (!self) return;
      curRoom[self.user_id] = {
        room_id: opts.roomId,
        project_id: opts.projectId,
        session_key: opts.sessionKey,
        text: opts.text,
        cursor_start: opts.cursorStart ?? null,
        cursor_end: opts.cursorEnd ?? null,
        version: opts.version,
        ops: opts.ops ?? [],
        updated_by: self,
        updated_at: new Date().toISOString(),
      };
      roomDrafts.value = { ...roomDrafts.value, [opts.roomId]: curRoom };
    } else if (self) {
      if (self.user_id in curRoom) {
        delete curRoom[self.user_id];
        roomDrafts.value = { ...roomDrafts.value, [opts.roomId]: curRoom };
      }
    } else if (scope.value?.kind === 'personal' && Object.keys(curRoom).length > 0) {
      roomDrafts.value = { ...roomDrafts.value, [opts.roomId]: {} };
    }
  }

  function notifyDraftAck(ack: CollabDraftAck) {
    syncOwnCachedDraftInRoom({
      roomId: ack.room_id,
      projectId: ack.project_id,
      sessionKey: ack.session_key,
      text: ack.text,
      version: ack.version,
      cursorStart: ack.cursor_start,
      cursorEnd: ack.cursor_end,
      ops: ack.ops,
    });
    const set = draftAckListeners.get(ack.room_id);
    if (set) {
      for (const fn of set) {
        try {
          fn(ack);
        } catch {
          // ignore listener failure
        }
      }
    }
    for (const fn of anyDraftAckListeners) {
      try {
        fn(ack);
      } catch {
        // ignore listener failure
      }
    }
  }

  function notifyNoteLive(note: CollabNoteLiveState) {
    roomNotes.value = { ...roomNotes.value, [note.room_id]: note };
    const set = noteLiveListeners.get(note.room_id);
    if (set) {
      for (const fn of set) {
        try {
          fn(note);
        } catch {
          // ignore listener failure
        }
      }
    }
  }

  function clearRoomCaches() {
    roomPeers.value = {};
    roomDrafts.value = {};
    roomNotes.value = {};
  }

  function getLocallyVerifiedIdentifiers(): string[] {
    const ids: string[] = [];
    const profile = app.accountProfile;
    if (profile?.primary_email) ids.push(profile.primary_email);
    for (const acct of profile?.linked_accounts ?? []) {
      if (acct.email) ids.push(acct.email);
      if (acct.subject) ids.push(acct.subject);
    }
    return ids;
  }

  function isActiveRelayTarget(): boolean {
    return (
      settings.collabEndpointMode === 'relay' ||
      (settings.collabEndpointMode === 'auto' && electedHub.value?.source === 'daemon_relay')
    );
  }

  function resolveTrustedSelfActor(incomingActor: CollabActor | null): CollabActor | null {
    if (!incomingActor) return null;
    if (!isActiveRelayTarget()) {
      return incomingActor;
    }
    // In relay mode (including auto-elected daemon_relay), never trust an unverified relay
    // `welcome.actor.user_id` to auto-overwrite local prompt drafts (`mirror_local`) unless
    // the user explicitly opted in to draft sync AND the actor identity matches a locally
    // verified account email/sub.
    if (!settings.collabDraftSync) {
      return null;
    }
    return isVerifiedRelaySelfActor(incomingActor, getLocallyVerifiedIdentifiers())
      ? incomingActor
      : null;
  }

  function looksLikeJwt(token: string): boolean {
    const parts = token.trim().split('.');
    return parts.length === 3 && parts.every((p) => p.length > 0);
  }

  function resolveAutoAuthToken(): string {
    const hub = electedHub.value;
    if (!hub || !hub.isRemotePeer) {
      return settings.authToken;
    }
    // Never transmit bearer tokens, device sessions, or OIDC JWTs to a daemon_relay target!
    if (hub.source === 'daemon_relay') {
      return '';
    }
    const targetSafe =
      hub.credentialSafe !== undefined
        ? hub.credentialSafe
        : isCredentialSafeCollabUrl(hub.targetUrl);
    const targetNorm = hub.targetUrl.trim().replace(/\/+$/, '').toLowerCase();

    // Never automatically transmit OIDC ID tokens, device sessions, or saved HTTPS/mesh tokens
    // to plaintext LAN http:// peers!
    if (!targetSafe) {
      const exactPlaintextSaved = loadSavedInfras().find(
        (p) =>
          p.url.trim().replace(/\/+$/, '').toLowerCase() === targetNorm &&
          p.authMode === 'pairing_token' &&
          p.token?.trim() &&
          !looksLikeJwt(p.token)
      );
      return exactPlaintextSaved?.token?.trim() ?? '';
    }

    // 1. Prefer an enrolled 30-day rotating device session (`mdk_ds_...`) for this target hub
    const devSess = loadDeviceSession(hub.targetUrl);
    if (devSess?.accessToken?.trim()) {
      return devSess.accessToken.trim();
    }
    // 2. Saved pairing/bearer token for this target hub (by exact URL, or by infraId ONLY
    //    when the target URL itself is credential-safe — never downgrading an HTTPS/mesh profile
    //    token onto plaintext http://)
    const saved = loadSavedInfras().find(
      (p) =>
        (p.url.trim().replace(/\/+$/, '').toLowerCase() === targetNorm ||
          (hub.infraId && p.id === hub.infraId && isCredentialSafeCollabUrl(hub.targetUrl))) &&
        p.token?.trim()
    );
    if (saved?.token) {
      return saved.token.trim();
    }
    // 3. Shared Google OIDC ID token for same-account standalone peers & Homelab (credential-safe only)
    const oidcId = app.cloudSession?.idToken?.trim();
    if (oidcId) {
      return oidcId;
    }
    // 4. Fallback to an OIDC JWT already in `settings.authToken` (never leak a local pairing token)
    if (settings.authToken?.trim() && looksLikeJwt(settings.authToken)) {
      return settings.authToken.trim();
    }
    return '';
  }

  let autoElectSeq = 0;
  let autoElectDebounce: ReturnType<typeof setTimeout> | null = null;
  let autoPeerRescanTimer: ReturnType<typeof setInterval> | null = null;
  let lastAutoCandidateSig = '';

  function buildCurrentAutoCandidates() {
    return buildAutoCollabCandidates({
      managedInfras: app.managedInfras,
      syncedDevices: app.accountProfile?.devices ?? [],
      localInfra: app.localInfra,
      selfClientId: settings.clientId,
      selfMachineInfraId: app.localInfra?.machine_infra_id ?? null,
    });
  }

  async function refreshAutoHubElection(forceReconnect = false): Promise<AutoCollabElectionResult | null> {
    if (!settings.collabEnabled || settings.collabEndpointMode !== 'auto' || isDeviceOffline()) {
      electedHub.value = null;
      return null;
    }
    const seq = ++autoElectSeq;
    probingAutoPeer.value = true;
    try {
      const candidates = buildCurrentAutoCandidates();
      lastAutoCandidateSig = computeAutoCollabCandidateSignature({
        serverUrl: settings.serverUrl,
        daemonRelayUrl: daemonConfig.value?.relay_url ?? null,
        candidates,
      });
      const prevUrl = electedHub.value?.targetUrl ?? null;
      const result = await electAutoCollabHub({
        serverUrl: settings.serverUrl,
        daemonRelayUrl: daemonConfig.value?.relay_url ?? null,
        candidates,
        raceCandidateUrls: async (urls) => {
          const epCands = urls.map((url, idx) => ({
            kind: classifyCollabCandidateKind(url),
            url,
            priority: idx + 1,
          }));
          const hasEncrypted = epCands.some((c) => c.kind !== 'lan');
          const race = await raceInfraEndpoints(epCands, undefined, 1500, {
            preferTailscale: hasEncrypted,
            fastFailover: !hasEncrypted,
          });
          return race.reachable && race.isDaemon ? race.url : null;
        },
        rankRoutes: async (urls) => {
          try {
            return (await api.rankNetworkRoutes(urls)).routes ?? null;
          } catch {
            return null; // older Core: fall back to the local ordering
          }
        },
      });
      if (seq !== autoElectSeq) return null;
      electedHub.value = result;
      const targetChanged = result.targetUrl !== prevUrl;
      const shouldReconnect =
        forceReconnect ||
        targetChanged ||
        ((connectionState.value === 'offline' || connectionState.value === 'unavailable') &&
          !lastError.value);
      if (shouldReconnect) {
        client.reconcileConnection(true);
      }
      return result;
    } finally {
      if (seq === autoElectSeq) {
        probingAutoPeer.value = false;
      }
    }
  }

  function scheduleAutoHubElection(forceReconnect = false, delayMs = 250) {
    if (autoElectDebounce) clearTimeout(autoElectDebounce);
    autoElectDebounce = setTimeout(() => {
      autoElectDebounce = null;
      void refreshAutoHubElection(forceReconnect);
    }, delayMs);
  }

  const client = new RealtimeCollabClient({
    isEnabled: () => settings.collabEnabled,
    isOffline: isDeviceOffline,
    getMode: () => settings.collabEndpointMode,
    getServerUrl: () => settings.serverUrl,
    getCustomRelayUrl: () => settings.collabRelayUrl,
    getResolvedAutoUrl: () => electedHub.value?.targetUrl ?? null,
    isResolvedAutoRelay: () => electedHub.value?.source === 'daemon_relay',
    getAuthToken: () => settings.authToken,
    mintWsTicket: async (targetBaseUrl?: string, bearerToken?: string): Promise<CollabWsTicketResult> => {
      if (isActiveRelayTarget()) {
        return { status: 'error', error: 'Relay targets do not mint bearer WS tickets' };
      }
      const cleanTarget = (targetBaseUrl ?? settings.serverUrl).trim().replace(/\/+$/, '');
      const cleanLocal = settings.serverUrl.trim().replace(/\/+$/, '');
      const isRemoteTarget =
        Boolean(cleanTarget) && cleanTarget.toLowerCase() !== cleanLocal.toLowerCase();
      const isTargetCredentialSafe =
        !isRemoteTarget ||
        (electedHub.value?.credentialSafe !== undefined
          ? electedHub.value.credentialSafe
          : isCredentialSafeCollabUrl(cleanTarget));

      const refreshBearer = async (force: boolean, currentToken: string): Promise<string> => {
        if (!isRemoteTarget) {
          const jwtExp =
            currentToken && looksLikeJwt(currentToken) ? getJwtExpMs(currentToken) : null;
          const needsRefresh =
            force || !currentToken || (jwtExp !== null && jwtExp <= Date.now() + 60_000);
          if (needsRefresh) {
            const refreshed = await app.ensureFreshSessionTokens(force).catch(() => null);
            if (refreshed?.trim()) {
              return refreshed.trim();
            }
          }
          return currentToken;
        }
        if (!isTargetCredentialSafe) {
          // Never send/refresh OIDC ID tokens or device sessions onto a plaintext LAN http:// peer.
          return looksLikeJwt(currentToken) || currentToken.startsWith('mdk_ds_')
            ? ''
            : currentToken;
        }
        const devSess = loadDeviceSession(cleanTarget);
        if (devSess) {
          const refreshedDev = await refreshDeviceSession(
            cleanTarget,
            settings.clientId,
            force
          ).catch(() => null);
          if (refreshedDev?.accessToken?.trim()) {
            return refreshedDev.accessToken.trim();
          }
        }
        const jwtExp = currentToken && looksLikeJwt(currentToken) ? getJwtExpMs(currentToken) : null;
        const needsOidcRefresh =
          force ||
          !currentToken ||
          (jwtExp !== null && jwtExp <= Date.now() + 60_000);
        if (needsOidcRefresh && app.cloudSession?.refreshToken) {
          const updated = await getFreshCloudSession(
            force || (jwtExp !== null && jwtExp <= Date.now() + 60_000)
          ).catch(() => null);
          if (updated?.idToken?.trim()) {
            app.cloudSession = updated;
            return updated.idToken.trim();
          }
        }
        return currentToken;
      };

      const callMint = async (token: string): Promise<CollabWsTicketResult> => {
        const targetApi = isRemoteTarget
          ? new AeApiClient(() => ({
              baseUrl: cleanTarget,
              authToken: token,
            }))
          : new AeApiClient(() => ({
              baseUrl: settings.serverUrl,
              authToken: token || settings.authToken,
            }));
        const res = await targetApi.mintCollabWsTicket();
        if (res && typeof res.ticket === 'string' && res.ticket.trim()) {
          return { status: 'ok', ticket: res.ticket.trim() };
        }
        return { status: 'error', error: 'Invalid collab WS ticket response' };
      };

      const callLocalDaemonPeerBroker = async (allowAutoLinkRetry = true): Promise<CollabWsTicketResult | null> => {
        try {
          const res = await api.mintPeerCollabWsTicket({
            target_url: cleanTarget,
            infra_id: electedHub.value?.infraId ?? null,
          });
          if (res && typeof res.ticket === 'string' && res.ticket.trim()) {
            const hubUrl = typeof res.hub_url === 'string' ? res.hub_url.trim() : '';
            if (hubUrl && electedHub.value && electedHub.value.targetUrl !== hubUrl) {
              // Core reached the same hub over a secure route (e.g. Tailscale instead of LAN):
              // remember it so the label and later reconnects use it too.
              electedHub.value = { ...electedHub.value, targetUrl: hubUrl };
            }
            return hubUrl
              ? { status: 'ok', ticket: res.ticket.trim(), hubUrl }
              : { status: 'ok', ticket: res.ticket.trim() };
          }
          return { status: 'error', error: 'Invalid brokered collab WS ticket response' };
        } catch (brokerErr) {
          if (brokerErr instanceof ApiHttpError) {
            if (brokerErr.status === 404 || brokerErr.status === 405) {
              if (brokerErr.payload?.unsupported === true) {
                return { status: 'unsupported' };
              }
              // Older local daemon without `/api/v1/collab/peer-ws-ticket` — fall back to direct call
              return null;
            }
            if (brokerErr.status === 401 || brokerErr.status === 403) {
              // On fresh always-local Core boots, collab election can fire before the WebView's
              // Google cloud session finishes linking to the local daemon Vault. Link once and retry.
              if (
                allowAutoLinkRetry &&
                isLocalhostUrl(settings.serverUrl) &&
                app.cloudSession?.email
              ) {
                const linked = await app.ensureCloudAccountLinkedToDaemon(true).catch(() => false);
                if (linked) {
                  return callLocalDaemonPeerBroker(false);
                }
              }
              return { status: 'unauthorized', error: brokerErr.message };
            }
            return { status: 'error', error: brokerErr.message };
          }
          return {
            status: 'error',
            error: brokerErr instanceof Error ? brokerErr.message : String(brokerErr),
          };
        }
      };

      let effectiveToken = (bearerToken ?? (isRemoteTarget ? resolveAutoAuthToken() : settings.authToken)).trim();
      effectiveToken = await refreshBearer(false, effectiveToken);

      // Standalone Desktop Core keeps Google OIDC & infra pairing tokens in the local daemon's
      // Vault rather than browser storage. Broker the short-lived WS ticket server-side so
      // long-lived credentials never enter the WebView and remote hubs never see an empty Bearer.
      if (isRemoteTarget && !effectiveToken) {
        const brokered = await callLocalDaemonPeerBroker();
        if (brokered) {
          return brokered;
        }
      }

      try {
        return await callMint(effectiveToken);
      } catch (err) {
        if (err instanceof ApiHttpError) {
          if (err.status === 404 || err.status === 405) {
            return { status: 'unsupported' };
          }
          if (err.status === 401 || err.status === 403) {
            // Retry once after force-refreshing target device session or Google OIDC ID token
            let retryToken = await refreshBearer(true, effectiveToken);
            // If a stale device session or saved pairing token was rejected, fall back to a
            // fresh Google OIDC ID token from cloudSession ONLY when the target route is credential-safe.
            if (
              isRemoteTarget &&
              isTargetCredentialSafe &&
              (!retryToken || retryToken === effectiveToken) &&
              app.cloudSession
            ) {
              const updated = app.cloudSession.refreshToken
                ? await getFreshCloudSession(true).catch(() => null)
                : app.cloudSession;
              if (updated?.idToken?.trim() && updated.idToken.trim() !== effectiveToken) {
                if (updated !== app.cloudSession) app.cloudSession = updated;
                retryToken = updated.idToken.trim();
              }
            }
            if (retryToken && retryToken !== effectiveToken) {
              try {
                return await callMint(retryToken);
              } catch (retryErr) {
                if (isRemoteTarget) {
                  const brokered = await callLocalDaemonPeerBroker();
                  if (brokered) return brokered;
                }
                if (retryErr instanceof ApiHttpError && (retryErr.status === 401 || retryErr.status === 403)) {
                  return { status: 'unauthorized', error: retryErr.message };
                }
                return {
                  status: 'error',
                  error: retryErr instanceof Error ? retryErr.message : String(retryErr),
                };
              }
            }
            if (isRemoteTarget) {
              const brokered = await callLocalDaemonPeerBroker();
              if (brokered) return brokered;
            }
            return { status: 'unauthorized', error: err.message };
          }
        }
        return {
          status: 'error',
          error: err instanceof Error ? err.message : String(err),
        };
      }
    },
    onAuthError: () => {
      if (isActiveRelayTarget()) return;
      // Refresh expired OIDC/device tokens once cleanly — both for remote auto-elected peers AND
      // for the active connected daemon (e.g. Homelab after laptop sleep/token rotation).
      const hub = electedHub.value;
      if (settings.collabEndpointMode === 'auto' && hub?.isRemotePeer) {
        const targetSafe =
          hub.credentialSafe !== undefined
            ? hub.credentialSafe
            : isCredentialSafeCollabUrl(hub.targetUrl);
        if (!targetSafe) return;
        const devSess = loadDeviceSession(hub.targetUrl);
        if (devSess) {
          void refreshDeviceSession(hub.targetUrl, settings.clientId, true)
            .then((refreshed) => {
              if (refreshed?.accessToken) client.reconcileConnection(true);
            })
            .catch(() => null);
          return;
        }
        if (app.cloudSession?.refreshToken) {
          void getFreshCloudSession(true)
            .then((updated) => {
              if (updated?.idToken) {
                app.cloudSession = updated;
                client.reconcileConnection(true);
              }
            })
            .catch(() => null);
          return;
        }
      }
      void app
        .ensureFreshSessionTokens(true)
        .then((tok) => {
          if (tok) {
            client.reconcileConnection(true);
          } else {
            void refreshDaemonCollabStatus().catch(() => null);
          }
        })
        .catch(() => {
          void refreshDaemonCollabStatus().catch(() => null);
        });
    },
    getResolvedAutoAuthToken: resolveAutoAuthToken,
    onUnexpectedDisconnect: () => {
      // If our elected remote peer went to sleep/offline, automatically re-elect and fail over!
      if (settings.collabEndpointMode === 'auto' && electedHub.value?.isRemotePeer) {
        scheduleAutoHubElection(true, 400);
      }
    },
    getIdentity: () => ({
      clientId: settings.clientId,
      displayName:
        app.accountProfile?.display_name ||
        settings.operatorName ||
        'Operator',
      deviceName: detectDeviceName(),
      platform: detectPlatform(),
      // Only send org/workspace scope explicitly configured on the collab hub itself; never leak
      // storage-sync `org_id` onto a Personal-mode collab hub (which rejects `Hello` with `org_mismatch`).
      orgId: daemonConfig.value?.org_id ?? null,
      workspaceId: daemonConfig.value?.workspace_id ?? null,
    }),
    onStateChange: (next, info) => {
      connectionState.value = next;
      if (info?.scope !== undefined) scope.value = info.scope;
      if (info?.actor !== undefined) {
        selfActor.value = resolveTrustedSelfActor(info.actor);
      }
      // Security (UI-R7-H1): NEVER overwrite local `daemonConfig` (especially `relay_url`) from
      // untrusted WebSocket `welcome.config` frames; only trust `GET /api/v1/collab/status` from
      // the authenticated local/primary daemon.
      if (typeof info?.connectedPeers === 'number') {
        connectedPeers.value = info.connectedPeers;
      }
      if (Array.isArray(info?.scopePeers)) {
        scopePeers.value = info.scopePeers;
      }
      if (info?.activeTargetUrl !== undefined) {
        activeHubUrl.value = info.activeTargetUrl;
      }
      lastError.value = info?.error ?? null;
      if (next === 'disabled' || next === 'offline' || next === 'unavailable') {
        clearRoomCaches();
        scopePeers.value = [];
        connectedPeers.value = 0;
      }
    },
    onScopePeers: ({ connectedPeers: count, peers }) => {
      scopePeers.value = peers;
      connectedPeers.value = count;
    },
    onRoomSnapshot: ({ roomId, peers, drafts, note }) => {
      const { nextPeers, nextDrafts } = applyRoomSnapshotToMaps({
        roomId,
        peers,
        drafts,
        currentPeers: roomPeers.value,
        currentDrafts: roomDrafts.value,
      });
      roomPeers.value = nextPeers;
      roomDrafts.value = nextDrafts;
      for (const d of drafts) {
        emitDraftToListeners(d, true);
      }
      const snapSet = roomSnapshotListeners.get(roomId);
      if (snapSet) {
        for (const fn of snapSet) {
          try {
            fn({ roomId, peers, drafts, note });
          } catch {
            // ignore
          }
        }
      }
      if (note) {
        notifyNoteLive(note);
      }
    },
    onPresenceUpdate: (roomId, peer) => {
      upsertPeer(roomId, peer);
    },
    onPeerLeft: (roomId, clientId) => {
      removePeer(roomId, clientId);
    },
    onDraftBroadcast: (draft) => {
      notifyDraft(draft);
    },
    onDraftAck: (ack) => {
      notifyDraftAck(ack);
    },
    onDraftCleared: (payload) => {
      const curRoom = { ...(roomDrafts.value[payload.roomId] ?? {}) };
      delete curRoom[payload.clearedBy.user_id];
      roomDrafts.value = { ...roomDrafts.value, [payload.roomId]: curRoom };
      updatePeerActivityInRoom(payload.roomId, payload.clearedBy.client_id, 'viewing');
      const set = draftClearListeners.get(payload.roomId);
      if (set) {
        for (const fn of set) {
          try {
            fn(payload);
          } catch {
            // ignore
          }
        }
      }
      for (const fn of anyDraftClearListeners) {
        try {
          fn(payload);
        } catch {
          // ignore
        }
      }
    },
    onNoteLiveBroadcast: (note) => {
      notifyNoteLive(note);
    },
    onNotePersistedBroadcast: (payload) => {
      const set = notePersistedListeners.get(payload.roomId);
      if (set) {
        for (const fn of set) {
          try {
            fn(payload);
          } catch {
            // ignore
          }
        }
      }
    },
  });

  let onlineListenersBound = false;
  function handleNetworkChange() {
    if (settings.collabEndpointMode === 'auto') {
      scheduleAutoHubElection(true, 150);
    } else {
      client.reconcileConnection(true);
    }
  }

  function start() {
    if (!onlineListenersBound && typeof window !== 'undefined') {
      onlineListenersBound = true;
      window.addEventListener('online', handleNetworkChange);
      window.addEventListener('offline', handleNetworkChange);
    }
    client.start();
    if (settings.collabEnabled && !isDeviceOffline()) {
      void refreshDaemonCollabStatus().catch(() => null);
    }
    if (settings.collabEnabled && settings.collabEndpointMode === 'auto') {
      scheduleAutoHubElection(false, 100);
    }
    if (!autoPeerRescanTimer) {
      // Quietly re-check for higher-priority same-account peers every 60s ONLY when alone on localhost
      autoPeerRescanTimer = setInterval(() => {
        if (
          !settings.collabEnabled ||
          settings.collabEndpointMode !== 'auto' ||
          isDeviceOffline() ||
          !isLocalhostUrl(settings.serverUrl) ||
          connectedPeers.value > 1
        ) {
          return;
        }
        const candidates = buildAutoCollabCandidates({
          managedInfras: app.managedInfras,
          syncedDevices: app.accountProfile?.devices ?? [],
          localInfra: app.localInfra,
          selfClientId: settings.clientId,
          selfMachineInfraId: app.localInfra?.machine_infra_id ?? null,
        });
        if (candidates.some((c) => !c.isSelf)) {
          void refreshAutoHubElection(false);
        }
      }, 60_000);
    }
  }

  function stop() {
    if (onlineListenersBound && typeof window !== 'undefined') {
      onlineListenersBound = false;
      window.removeEventListener('online', handleNetworkChange);
      window.removeEventListener('offline', handleNetworkChange);
    }
    if (autoElectDebounce) {
      clearTimeout(autoElectDebounce);
      autoElectDebounce = null;
    }
    if (autoPeerRescanTimer) {
      clearInterval(autoPeerRescanTimer);
      autoPeerRescanTimer = null;
    }
    client.stop();
  }

  function reconnectNow() {
    if (settings.collabEndpointMode === 'auto') {
      void refreshAutoHubElection(true);
    } else {
      client.reconcileConnection(true);
    }
  }

  watch(
    [
      () => settings.collabEnabled,
      () => settings.collabEndpointMode,
      () => settings.collabRelayUrl,
      () => settings.serverUrl,
      () => settings.authToken,
      () => settings.simulatedOffline,
    ],
    (nextVals, prevVals) => {
      const endpointChanged =
        !prevVals ||
        nextVals[1] !== prevVals[1] ||
        nextVals[2] !== prevVals[2] ||
        nextVals[3] !== prevVals[3] ||
        nextVals[0] !== prevVals[0];
      if (endpointChanged) {
        clearRoomCaches();
        selfActor.value = null;
      }
      if (settings.collabEnabled && settings.collabEndpointMode === 'auto') {
        scheduleAutoHubElection(true, 100);
      } else {
        electedHub.value = null;
        client.reconcileConnection(true);
      }
    }
  );

  watch(
    [() => settings.collabDraftSync, () => app.accountProfile, () => electedHub.value?.source],
    () => {
      selfActor.value = resolveTrustedSelfActor(client.getSelfActor());
    }
  );

  // Automatically re-elect ONLY when the set of same-account candidate hubs/URLs actually changes
  // (ignoring routine CPU/RAM/heartbeat updates in `managedInfras` so we never spin in "Finding…").
  watch(
    [
      () => app.managedInfras,
      () => app.accountProfile?.devices,
      () => app.localInfra,
      () => daemonConfig.value?.relay_url,
    ],
    () => {
      if (!settings.collabEnabled || settings.collabEndpointMode !== 'auto') return;
      const nextSig = computeAutoCollabCandidateSignature({
        serverUrl: settings.serverUrl,
        daemonRelayUrl: daemonConfig.value?.relay_url ?? null,
        candidates: buildCurrentAutoCandidates(),
      });
      if (nextSig !== lastAutoCandidateSig) {
        scheduleAutoHubElection(false, 350);
      }
    },
    { deep: true }
  );

  // Re-try auto-collab authentication when credentials, local daemon OIDC readiness, or linked accounts change
  watch(
    [
      () => app.cloudSession?.idToken,
      () => app.accountProfile?.linked_accounts?.map((a) => `${a.id}:${a.has_vault_token}`).join(','),
      () => app.localInfra?.account_oidc_available ?? false,
    ],
    (nextVals, prevVals) => {
      if (!settings.collabEnabled || settings.collabEndpointMode !== 'auto') return;
      if (
        nextVals[0] !== prevVals?.[0] ||
        nextVals[1] !== prevVals?.[1] ||
        nextVals[2] !== prevVals?.[2]
      ) {
        scheduleAutoHubElection(true, 250);
      }
    }
  );

  function joinRoom(roomId: string): () => void {
    return client.joinRoom(roomId);
  }

  function onDraftUpdate(roomId: string, fn: DraftHandler): () => void {
    let set = draftListeners.get(roomId);
    if (!set) {
      set = new Set();
      draftListeners.set(roomId, set);
    }
    set.add(fn);
    return () => {
      set?.delete(fn);
      if (set && set.size === 0) draftListeners.delete(roomId);
    };
  }

  function onDraftClear(roomId: string, fn: DraftClearHandler): () => void {
    let set = draftClearListeners.get(roomId);
    if (!set) {
      set = new Set();
      draftClearListeners.set(roomId, set);
    }
    set.add(fn);
    return () => {
      set?.delete(fn);
      if (set && set.size === 0) draftClearListeners.delete(roomId);
    };
  }

  function onAnyDraftUpdate(fn: DraftHandler): () => void {
    anyDraftListeners.add(fn);
    return () => {
      anyDraftListeners.delete(fn);
    };
  }

  function onDraftAck(roomId: string, fn: DraftAckHandler): () => void {
    let set = draftAckListeners.get(roomId);
    if (!set) {
      set = new Set();
      draftAckListeners.set(roomId, set);
    }
    set.add(fn);
    return () => {
      set?.delete(fn);
      if (set && set.size === 0) draftAckListeners.delete(roomId);
    };
  }

  function onAnyDraftAck(fn: DraftAckHandler): () => void {
    anyDraftAckListeners.add(fn);
    return () => {
      anyDraftAckListeners.delete(fn);
    };
  }

  function onAnyDraftClear(fn: DraftClearHandler): () => void {
    anyDraftClearListeners.add(fn);
    return () => {
      anyDraftClearListeners.delete(fn);
    };
  }

  function onRoomSnapshot(roomId: string, fn: RoomSnapshotHandler): () => void {
    let set = roomSnapshotListeners.get(roomId);
    if (!set) {
      set = new Set();
      roomSnapshotListeners.set(roomId, set);
    }
    set.add(fn);
    return () => {
      set?.delete(fn);
      if (set && set.size === 0) roomSnapshotListeners.delete(roomId);
    };
  }

  function onNoteLiveUpdate(roomId: string, fn: NoteLiveHandler): () => void {
    let set = noteLiveListeners.get(roomId);
    if (!set) {
      set = new Set();
      noteLiveListeners.set(roomId, set);
    }
    set.add(fn);
    return () => {
      set?.delete(fn);
      if (set && set.size === 0) noteLiveListeners.delete(roomId);
    };
  }

  function onNotePersisted(roomId: string, fn: NotePersistedHandler): () => void {
    let set = notePersistedListeners.get(roomId);
    if (!set) {
      set = new Set();
      notePersistedListeners.set(roomId, set);
    }
    set.add(fn);
    return () => {
      set?.delete(fn);
      if (set && set.size === 0) notePersistedListeners.delete(roomId);
    };
  }

  function publishDraftUpdate(payload: {
    roomId: string;
    projectId: string;
    sessionKey: string;
    text: string;
    cursorStart?: number | null;
    cursorEnd?: number | null;
    version: number;
    op?: CollabTextOp | null;
  }) {
    if (!settings.collabEnabled || !settings.collabDraftSync) return;
    syncOwnCachedDraftInRoom({
      roomId: payload.roomId,
      projectId: payload.projectId,
      sessionKey: payload.sessionKey,
      text: payload.text,
      version: payload.version,
      cursorStart: payload.cursorStart,
      cursorEnd: payload.cursorEnd,
    });
    client.sendDraftUpdate(payload);
  }

  function publishDraftClear(payload: {
    roomId: string;
    projectId: string;
    sessionKey: string;
    version: number;
  }) {
    if (!settings.collabEnabled || !settings.collabDraftSync) return;
    syncOwnCachedDraftInRoom({
      roomId: payload.roomId,
      projectId: payload.projectId,
      sessionKey: payload.sessionKey,
      text: '',
      version: payload.version,
    });
    client.sendDraftClear(payload);
  }

  function publishNoteLiveUpdate(payload: {
    roomId: string;
    projectId: string;
    relPath: string;
    baseVersion?: number | null;
    content?: string | null;
    cursorLine?: number | null;
    cursorCol?: number | null;
    revision: number;
    dirty: boolean;
  }) {
    if (!settings.collabEnabled || !settings.collabNoteLiveSync) return;
    client.sendNoteLiveUpdate(payload);
  }

  function publishNotePersisted(payload: {
    roomId: string;
    projectId: string;
    relPath: string;
    persistedVersion: number;
    contentHash?: string | null;
  }) {
    if (!settings.collabEnabled || !settings.collabNoteLiveSync) return;
    client.sendNotePersisted(payload);
  }

  function publishPresence(
    roomId: string,
    activity: string,
    cursorLine?: number | null,
    cursorCol?: number | null,
    extra?: {
      cursorStart?: number | null;
      cursorEnd?: number | null;
      cursorX?: number | null;
      cursorY?: number | null;
      selectedIds?: string[] | null;
      activeTool?: string | null;
    }
  ) {
    if (!settings.collabEnabled) return;
    client.sendPresence(roomId, activity, cursorLine, cursorCol, extra);
  }

  function getOtherPeersInRoom(roomId: string): CollabPresenceEntry[] {
    const list = roomPeers.value[roomId] ?? [];
    const myCid = effectiveClientId.value;
    return list.filter((p) => p.actor.client_id !== myCid);
  }

  function getOtherPeersInSession(
    projectId: string | null | undefined,
    sessionKey: string
  ): CollabPresenceEntry[] {
    return getOtherPeersInRoom(makeDraftRoomId(projectId, sessionKey));
  }

  function getProjectDrafts(projectId: string | null | undefined): CollabDraftState[] {
    const pid = (projectId || 'global').trim() || 'global';
    const prefix = `draft:${pid}:`;
    const out: CollabDraftState[] = [];
    for (const [rid, map] of Object.entries(roomDrafts.value)) {
      if (!rid.startsWith(prefix)) continue;
      for (const d of Object.values(map)) {
        if (d.text) out.push(d);
      }
    }
    return out;
  }

  function getTeammateDraftsInRoom(roomId: string): CollabDraftState[] {
    const map = roomDrafts.value[roomId];
    if (!map) return [];
    const myUserId = selfActor.value?.user_id;
    const myCid = effectiveClientId.value;
    return Object.values(map).filter(
      (d) =>
        d.text.trim().length > 0 &&
        d.updated_by.client_id !== myCid &&
        (!myUserId || d.updated_by.user_id !== myUserId)
    );
  }

  async function refreshDaemonCollabStatus(): Promise<CollabStatusResponse | null> {
    try {
      const res = await api.getCollabStatus();
      daemonStatus.value = res;
      daemonConfig.value = res.config;
      scope.value = res.scope;
      return res;
    } catch {
      return null;
    }
  }

  /**
   * Refresh live collab status from whichever hub is actively serving WebSocket collaboration
   * (either the active daemon or an auto-elected remote peer). Keeps the Account dropdown's
   * connected devices list accurate even when connected to an older daemon without `scope_peers`.
   */
  async function refreshActiveHubCollabStatus(): Promise<CollabStatusResponse | null> {
    if (!settings.collabEnabled || isDeviceOffline()) return null;
    if (isActiveRelayTarget()) return null;
    const remoteHub =
      settings.collabEndpointMode === 'auto' && electedHub.value?.isRemotePeer
        ? electedHub.value
        : null;
    if (remoteHub && !resolveAutoAuthToken()) {
      // Remote peer auth is daemon-brokered via short-lived WS tickets; live `ScopePeers` frames
      // keep the peer roster updated without triggering unauthenticated browser HTTP 401s.
      return null;
    }
    try {
      const hubApi = remoteHub
        ? new AeApiClient(() => ({
            baseUrl: remoteHub.targetUrl,
            authToken: resolveAutoAuthToken(),
          }))
        : api;
      const res = await hubApi.getCollabStatus();
      if (!remoteHub) {
        daemonStatus.value = res;
        daemonConfig.value = res.config;
      }
      if (connectionState.value === 'connected') {
        scope.value = res.scope;
        if (Array.isArray(res.peers) && res.peers.length > 0) {
          scopePeers.value = res.peers;
          connectedPeers.value = Math.max(res.active_connections, res.peers.length);
        }
      }
      return res;
    } catch {
      return null;
    }
  }

  async function saveDaemonCollabConfig(req: UpdateCollabConfigRequest) {
    const res = await api.updateCollabConfig(req);
    daemonConfig.value = res.config;
    scope.value = res.scope;
    await refreshDaemonCollabStatus();
    client.reconcileConnection(true);
    return res;
  }

  return {
    connectionState,
    scope,
    selfActor,
    effectiveClientId,
    daemonConfig,
    daemonStatus,
    connectedPeers,
    scopePeers,
    activeHubUrl,
    activeHubHost,
    collabDeviceSummary,
    lastError,
    electedHub,
    probingAutoPeer,
    roomPeers,
    roomDrafts,
    roomNotes,
    start,
    stop,
    reconnectNow,
    refreshAutoHubElection,
    joinRoom,
    onDraftUpdate,
    onDraftAck,
    onDraftClear,
    onAnyDraftUpdate,
    onAnyDraftAck,
    onAnyDraftClear,
    onRoomSnapshot,
    onNoteLiveUpdate,
    onNotePersisted,
    publishDraftUpdate,
    publishDraftClear,
    publishNoteLiveUpdate,
    publishNotePersisted,
    publishPresence,
    updatePeerCursorInRoom,
    transformPeerCursorsInRoom,
    getOtherPeersInRoom,
    getOtherPeersInSession,
    getProjectDrafts,
    getTeammateDraftsInRoom,
    refreshDaemonCollabStatus,
    refreshActiveHubCollabStatus,
    saveDaemonCollabConfig,
  };
});

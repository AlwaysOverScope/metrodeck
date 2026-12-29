import assert from 'node:assert/strict';
import test from 'node:test';

import {
  applyRoomSnapshotToMaps,
  buildCollabWsUrl,
  formatCollaboratorLabel,
  isVerifiedRelaySelfActor,
  makeDraftRoomId,
  makeNoteRoomId,
  makeProjectRoomId,
  reconcileIncomingDraft,
  reconcileIncomingDraftClear,
  reconcileIncomingNote,
  resolvePersistedCollabEndpointMode,
  shouldAutoPublishLocalDraftOnSnapshot,
  type CollabActorLike,
  type CollabDraftLike,
  type CollabNoteLiveLike,
  type CollabPresenceEntryLike,
} from '../src/utils/collabReconcile.ts';

const selfDesktop: CollabActorLike = {
  user_id: 'google:alex-sub',
  client_id: 'pc-a',
  display_name: 'Alex',
  email: 'alex@example.com',
  device_name: 'Workstation',
  platform: 'desktop',
  role: 'owner',
};

const selfLaptop: CollabActorLike = {
  user_id: 'google:alex-sub',
  client_id: 'pc-b',
  display_name: 'Alex',
  email: 'alex@example.com',
  device_name: 'MacBook Pro',
  platform: 'desktop',
  role: 'owner',
};

const teammateBob: CollabActorLike = {
  user_id: 'google:bob-sub',
  client_id: 'bob-linux',
  display_name: 'Bob',
  email: 'bob@example.com',
  device_name: 'ThinkPad',
  platform: 'desktop',
  role: 'editor',
};

test('room ID builders produce canonical draft, note, and project identifiers', () => {
  assert.equal(makeDraftRoomId('proj_1', 'agent_abc'), 'draft:proj_1:agent_abc');
  assert.equal(makeDraftRoomId(null, 'agent_abc'), 'draft:global:agent_abc');
  assert.equal(makeNoteRoomId('proj_1', '/specs\\Plan.md'), 'note:proj_1:specs/Plan.md');
  assert.equal(makeProjectRoomId('proj_1'), 'project:proj_1');
});

test('buildCollabWsUrl handles active daemon and standalone peer/relay URLs safely', () => {
  assert.equal(
    buildCollabWsUrl({
      mode: 'daemon',
      serverUrl: 'http://127.0.0.1:8420',
      authToken: 'mdk_ds_abc',
      attachToken: true,
    }),
    'ws://127.0.0.1:8420/api/v1/collab/ws?token=mdk_ds_abc'
  );

  assert.equal(
    buildCollabWsUrl({
      mode: 'daemon',
      serverUrl: 'https://homelab.tailnet.ts.net:8420/',
      authToken: '',
      attachToken: true,
    }),
    'wss://homelab.tailnet.ts.net:8420/api/v1/collab/ws'
  );

  // Standalone multi-PC relay mode appends /api/v1/collab/ws if needed and never leaks daemon token
  assert.equal(
    buildCollabWsUrl({
      mode: 'relay',
      serverUrl: 'http://127.0.0.1:8420',
      customRelayUrl: 'https://peer-pc.tailnet.ts.net:8420',
      authToken: 'secret-local-token',
      attachToken: true,
    }),
    'wss://peer-pc.tailnet.ts.net:8420/api/v1/collab/ws'
  );

  assert.equal(
    buildCollabWsUrl({
      mode: 'relay',
      serverUrl: 'http://127.0.0.1:8420',
      customRelayUrl: 'wss://collab.metrodeck.app/api/v1/collab/ws',
    }),
    'wss://collab.metrodeck.app/api/v1/collab/ws'
  );

  assert.equal(
    buildCollabWsUrl({
      mode: 'relay',
      serverUrl: 'http://127.0.0.1:8420',
      customRelayUrl: 'ftp://invalid.example.com',
    }),
    null
  );
});

test('reconcileIncomingDraft mirrors same-user devices live and isolates org teammates as previews', () => {
  const fromLaptop: CollabDraftLike = {
    room_id: 'draft:proj_1:sess_1',
    project_id: 'proj_1',
    session_key: 'sess_1',
    text: 'Half typed prompt on my laptop...',
    version: 3,
    updated_by: selfLaptop,
    updated_at: '2026-12-11T20:00:00Z',
  };

  // Same user on second computer -> live mirror directly into composer
  const mirrored = reconcileIncomingDraft({
    localText: '',
    localVersion: 2,
    incoming: fromLaptop,
    selfUserId: selfDesktop.user_id,
    selfClientId: selfDesktop.client_id,
  });
  assert.equal(mirrored.action, 'mirror_local');
  if (mirrored.action === 'mirror_local') {
    assert.equal(mirrored.text, 'Half typed prompt on my laptop...');
    assert.equal(mirrored.version, 3);
  }

  // Older Lamport version is ignored so stale packets never revert newer typing
  assert.equal(
    reconcileIncomingDraft({
      localText: 'Newer text',
      localVersion: 5,
      incoming: fromLaptop,
      selfUserId: selfDesktop.user_id,
      selfClientId: selfDesktop.client_id,
    }).action,
    'ignore'
  );

  // Own echo is ignored
  assert.equal(
    reconcileIncomingDraft({
      localText: 'Hi',
      localVersion: 1,
      incoming: { ...fromLaptop, updated_by: selfDesktop },
      selfUserId: selfDesktop.user_id,
      selfClientId: selfDesktop.client_id,
    }).action,
    'ignore'
  );

  // Different user (Teams / Org teammate) -> non-destructive preview, never overwrites local composer
  const teammateRes = reconcileIncomingDraft({
    localText: 'My own draft',
    localVersion: 4,
    incoming: { ...fromLaptop, text: 'Bob is drafting a question', updated_by: teammateBob },
    selfUserId: selfDesktop.user_id,
    selfClientId: selfDesktop.client_id,
  });
  assert.equal(teammateRes.action, 'teammate_preview');
});

test('reconcileIncomingDraftClear clears same-user composer or clears teammate preview separately', () => {
  assert.deepEqual(
    reconcileIncomingDraftClear({
      localVersion: 3,
      incomingVersion: 4,
      clearedByUserId: selfLaptop.user_id,
      clearedByClientId: selfLaptop.client_id,
      selfUserId: selfDesktop.user_id,
      selfClientId: selfDesktop.client_id,
    }),
    { action: 'clear_local', version: 4 }
  );

  assert.deepEqual(
    reconcileIncomingDraftClear({
      localVersion: 3,
      incomingVersion: 1,
      clearedByUserId: teammateBob.user_id,
      clearedByClientId: teammateBob.client_id,
      selfUserId: selfDesktop.user_id,
      selfClientId: selfDesktop.client_id,
    }),
    { action: 'clear_teammate_preview', userId: teammateBob.user_id }
  );
});

test('reconcileIncomingNote applies live edits when idle and avoids interrupting active typing', () => {
  const incomingNote: CollabNoteLiveLike = {
    room_id: 'note:proj_1:Spec.md',
    project_id: 'proj_1',
    rel_path: 'Spec.md',
    base_version: 2,
    content: '# Spec\nUpdated from MacBook',
    revision: 5,
    dirty: true,
    updated_by: selfLaptop,
    updated_at: '2026-12-11T20:00:00Z',
  };

  // Idle & clean -> apply live immediately
  const applied = reconcileIncomingNote({
    localContent: '# Spec\nOld',
    localDirty: false,
    lastLocalEditMs: 1000,
    nowMs: 5000,
    incoming: incomingNote,
    selfClientId: selfDesktop.client_id,
  });
  assert.equal(applied.action, 'apply_live');

  // Actively typing locally -> surface notice without janking caret
  const guarded = reconcileIncomingNote({
    localContent: '# Spec\nTyping here',
    localDirty: true,
    lastLocalEditMs: 4800,
    nowMs: 5000,
    incoming: incomingNote,
    selfClientId: selfDesktop.client_id,
  });
  assert.equal(guarded.action, 'remote_editing_notice');
});

test('formatCollaboratorLabel shows device name for self and name+device for teammates', () => {
  assert.equal(formatCollaboratorLabel(selfLaptop, selfDesktop.user_id), 'MacBook Pro');
  assert.equal(formatCollaboratorLabel(teammateBob, selfDesktop.user_id), 'Bob (ThinkPad)');
});

test('COL-R6-M1/M2: buildCollabWsUrl prefers wsTicket, blocks metadata/credentials, and requires wss:// for remote relays', () => {
  // Single-use ticket takes precedence and never leaks raw authToken in URL
  assert.equal(
    buildCollabWsUrl({
      mode: 'daemon',
      serverUrl: 'https://homelab.tailnet.ts.net:8420',
      authToken: 'secret-oidc-jwt',
      wsTicket: 'tkt_single_use_nonce',
      attachToken: true,
    }),
    'wss://homelab.tailnet.ts.net:8420/api/v1/collab/ws?ticket=tkt_single_use_nonce'
  );

  // Relay mode allows loopback & Tailscale ws://, plus wss:// anywhere
  assert.equal(
    buildCollabWsUrl({
      mode: 'relay',
      serverUrl: '',
      customRelayUrl: 'ws://127.0.0.1:8420',
    }),
    'ws://127.0.0.1:8420/api/v1/collab/ws'
  );
  assert.equal(
    buildCollabWsUrl({
      mode: 'relay',
      serverUrl: '',
      customRelayUrl: 'ws://100.86.10.5:8420',
    }),
    'ws://100.86.10.5:8420/api/v1/collab/ws'
  );
  assert.equal(
    buildCollabWsUrl({
      mode: 'relay',
      serverUrl: '',
      customRelayUrl: 'ws://peer.tail1234.ts.net:8420',
    }),
    'ws://peer.tail1234.ts.net:8420/api/v1/collab/ws'
  );

  // Rejects cleartext public relay, embedded credentials, and cloud metadata endpoints
  for (const bad of [
    'ws://relay.evil.example.com/api/v1/collab/ws',
    'http://relay.evil.example.com:8420',
    'wss://user:pass@collab.metrodeck.app/api/v1/collab/ws',
    'http://169.254.169.254/latest/meta-data',
    'wss://169.254.169.254/api/v1/collab/ws',
    'wss://metadata.google.internal/api/v1/collab/ws',
    'wss://metadata.goog/api/v1/collab/ws',
    'wss://[fd00:ec2::254]/api/v1/collab/ws',
    'wss://[::ffff:169.254.169.254]/api/v1/collab/ws',
    'ws://[fe80::1]:8420/api/v1/collab/ws',
    'ws://0.0.0.0:8420/api/v1/collab/ws',
  ]) {
    assert.equal(
      buildCollabWsUrl({ mode: 'relay', serverUrl: '', customRelayUrl: bad }),
      null,
      `expected rejection for relay URL: ${bad}`
    );
  }
});

test('COL-R6-M3: isVerifiedRelaySelfActor blocks unverified relay actors from spoofing self user_id', () => {
  // No locally verified account -> never trust relay welcome.actor
  assert.equal(isVerifiedRelaySelfActor(selfDesktop, []), false);
  // Mismatched actor -> rejected
  assert.equal(isVerifiedRelaySelfActor(teammateBob, ['alex@example.com', 'alex-sub']), false);
  // Matching verified sub / email -> allowed
  assert.equal(isVerifiedRelaySelfActor(selfDesktop, ['alex@example.com', 'alex-sub']), true);
  assert.equal(
    isVerifiedRelaySelfActor({ ...selfDesktop, user_id: 'alex@example.com' }, ['alex@example.com']),
    true
  );
});

test('resolvePersistedCollabEndpointMode migrates legacy persisted daemon mode once to auto', () => {
  assert.equal(resolvePersistedCollabEndpointMode('daemon', undefined), 'auto');
  assert.equal(resolvePersistedCollabEndpointMode('daemon', false), 'auto');
  assert.equal(resolvePersistedCollabEndpointMode('daemon', true), 'daemon');
  assert.equal(resolvePersistedCollabEndpointMode('relay', undefined), 'relay');
  assert.equal(resolvePersistedCollabEndpointMode('auto', undefined), 'auto');
  assert.equal(resolvePersistedCollabEndpointMode(undefined, undefined), 'auto');
});

test('applyRoomSnapshotToMaps routes project snapshots into per-session rooms and prunes stale entries', () => {
  const staleDraft: CollabDraftLike = {
    room_id: 'draft:proj_1:sess_old',
    project_id: 'proj_1',
    session_key: 'sess_old',
    text: 'Old stale draft',
    version: 1,
    updated_by: selfLaptop,
    updated_at: '2026-12-15T01:00:00Z',
  };
  const otherProjectDraft: CollabDraftLike = {
    room_id: 'draft:proj_2:sess_x',
    project_id: 'proj_2',
    session_key: 'sess_x',
    text: 'Other project draft',
    version: 2,
    updated_by: selfLaptop,
    updated_at: '2026-12-15T01:00:00Z',
  };
  const liveDraftA: CollabDraftLike = {
    room_id: 'draft:proj_1:sess_a',
    project_id: 'proj_1',
    session_key: 'sess_a',
    text: 'Live on MacBook',
    version: 3,
    updated_by: selfLaptop,
    updated_at: '2026-12-15T02:00:00Z',
  };
  const livePeerA: CollabPresenceEntryLike = {
    actor: selfLaptop,
    room_id: 'draft:proj_1:sess_a',
    activity: 'typing',
  };
  const projectPeer: CollabPresenceEntryLike = {
    actor: selfDesktop,
    room_id: 'project:proj_1',
    activity: 'viewing',
  };

  const { nextPeers, nextDrafts } = applyRoomSnapshotToMaps({
    roomId: 'project:proj_1',
    peers: [projectPeer, livePeerA],
    drafts: [liveDraftA],
    currentPeers: {
      'draft:proj_1:sess_old': [{ actor: selfLaptop, room_id: 'draft:proj_1:sess_old', activity: 'viewing' }],
      'draft:proj_2:sess_x': [{ actor: selfLaptop, room_id: 'draft:proj_2:sess_x', activity: 'viewing' }],
    },
    currentDrafts: {
      'draft:proj_1:sess_old': { [selfLaptop.user_id]: staleDraft },
      'draft:proj_2:sess_x': { [selfLaptop.user_id]: otherProjectDraft },
    },
  });

  // Active session draft & presence are routed under their exact `draft:proj_1:sess_a` key
  assert.equal(nextDrafts['draft:proj_1:sess_a']?.[selfLaptop.user_id]?.text, 'Live on MacBook');
  assert.equal(nextPeers['draft:proj_1:sess_a']?.[0]?.activity, 'typing');
  // Stale session in the same project was pruned cleanly
  assert.equal(nextDrafts['draft:proj_1:sess_old'], undefined);
  assert.equal(nextPeers['draft:proj_1:sess_old'], undefined);
  // Other projects' cached drafts & peers remain untouched
  assert.equal(nextDrafts['draft:proj_2:sess_x']?.[selfLaptop.user_id]?.text, 'Other project draft');
  assert.equal(nextPeers['draft:proj_2:sess_x']?.length, 1);
});

test('shouldAutoPublishLocalDraftOnSnapshot prevents sleeping/waking laptop from resurrecting stale drafts', () => {
  // Sleeping Mac wakes briefly on Power Nap (document hidden) with old pre-sleep draft -> NEVER publish
  assert.equal(
    shouldAutoPublishLocalDraftOnSnapshot({
      localText: 'old draft from before sleep',
      hubHasOwnUserDraft: false,
      hasUnsyncedOfflineEdit: false,
      isDocumentHidden: true,
    }),
    false
  );

  // Even when visible, an old pre-sleep draft that was NOT edited offline while disconnected -> NEVER publish
  assert.equal(
    shouldAutoPublishLocalDraftOnSnapshot({
      localText: 'old draft already cleared on desktop',
      hubHasOwnUserDraft: false,
      hasUnsyncedOfflineEdit: false,
      isDocumentHidden: false,
    }),
    false
  );

  // Offline-authored edit on a background/hidden window waits until window is active/visible
  assert.equal(
    shouldAutoPublishLocalDraftOnSnapshot({
      localText: 'typed offline',
      hubHasOwnUserDraft: false,
      hasUnsyncedOfflineEdit: true,
      isDocumentHidden: true,
    }),
    false
  );

  // Genuine offline-authored edit on an active visible window with empty hub -> publishes cleanly!
  assert.equal(
    shouldAutoPublishLocalDraftOnSnapshot({
      localText: 'typed offline on subway',
      hubHasOwnUserDraft: false,
      hasUnsyncedOfflineEdit: true,
      isDocumentHidden: false,
    }),
    true
  );

  // Hub already has a live draft -> do not overwrite
  assert.equal(
    shouldAutoPublishLocalDraftOnSnapshot({
      localText: 'typed offline',
      hubHasOwnUserDraft: true,
      hasUnsyncedOfflineEdit: true,
      isDocumentHidden: false,
    }),
    false
  );
});

test('UI-R7-H1: buildCollabWsUrl treats auto-mode daemon_relay (isRelayTarget: true) identically to relay mode', () => {
  // Never attaches authToken or wsTicket to daemon_relay
  assert.equal(
    buildCollabWsUrl({
      mode: 'auto',
      serverUrl: 'http://127.0.0.1:8420',
      resolvedAutoUrl: 'https://relay.metrodeck.app',
      authToken: 'secret-bearer',
      wsTicket: 'tkt_secret',
      attachToken: true,
      isRelayTarget: true,
    }),
    'wss://relay.metrodeck.app/api/v1/collab/ws'
  );
  // Strips pre-existing ?token= or ?ticket= from daemon_relay URL
  assert.equal(
    buildCollabWsUrl({
      mode: 'auto',
      serverUrl: 'http://127.0.0.1:8420',
      resolvedAutoUrl: 'wss://relay.metrodeck.app/api/v1/collab/ws?token=leaked&ticket=old',
      isRelayTarget: true,
    }),
    'wss://relay.metrodeck.app/api/v1/collab/ws'
  );
  // Requires wss:// for non-loopback/non-Tailscale daemon_relay
  assert.equal(
    buildCollabWsUrl({
      mode: 'auto',
      serverUrl: 'http://127.0.0.1:8420',
      resolvedAutoUrl: 'http://relay.evil.example:8420',
      isRelayTarget: true,
    }),
    null
  );
  assert.equal(
    buildCollabWsUrl({
      mode: 'auto',
      serverUrl: 'http://127.0.0.1:8420',
      resolvedAutoUrl: 'ws://192.168.1.99:8420',
      isRelayTarget: true,
    }),
    null
  );
});

test('UI-R7-M3: applyRoomSnapshotToMaps blocks prototype pollution keys and cross-room state injection', () => {
  const crossRoomDraft: CollabDraftLike = {
    room_id: 'draft:other_proj:sess_secret',
    project_id: 'other_proj',
    session_key: 'sess_secret',
    text: 'Injected into another project!',
    version: 9,
    updated_by: selfLaptop,
    updated_at: '2026-12-29T00:00:00Z',
  };
  const protoPeer: CollabPresenceEntryLike = {
    actor: selfLaptop,
    room_id: 'constructor',
    activity: 'typing',
  };
  const crossRoomPeer: CollabPresenceEntryLike = {
    actor: teammateBob,
    room_id: 'draft:other_proj:sess_secret',
    activity: 'typing',
  };

  const { nextPeers, nextDrafts } = applyRoomSnapshotToMaps({
    roomId: 'project:proj_1',
    peers: [protoPeer, crossRoomPeer],
    drafts: [crossRoomDraft],
    currentPeers: {},
    currentDrafts: {},
  });

  assert.equal(Object.getPrototypeOf(nextPeers), null);
  assert.equal(Object.getPrototypeOf(nextDrafts), null);
  assert.equal(nextDrafts['draft:other_proj:sess_secret'], undefined);
  assert.equal(nextPeers['draft:other_proj:sess_secret'], undefined);
  assert.equal(Object.prototype.hasOwnProperty.call(nextPeers, 'constructor'), false);
});

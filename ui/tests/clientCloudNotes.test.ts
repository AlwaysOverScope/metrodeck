import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const uiRoot = path.resolve(__dirname, '..');

import type { SetupSyncBundle } from '../src/types/protocol.ts';
import {
  getActiveCloudSyncProvider,
  registerCloudSyncProvider,
  setPreferredCloudSyncProviderId,
  unregisterCloudSyncProvider,
  type CloudSyncProvider,
} from '../src/services/cloudSync/types.ts';
import {
  contextPathForSpec,
  isSyncableNotesRelPath,
  mergeDaemonAndCloudProjects,
  mergeDaemonAndCloudTasks,
  mergeNotesSnapshots,
  mergeSpecFlowStateJson,
  normalizeNoteRelPath,
} from '../src/services/cloudSync/mergeBundle.ts';
import {
  ClientNotesVault,
  setClientVaultKVBackend,
} from '../src/services/cloudSync/clientNotesVault.ts';

function makeBaseBundle(overrides: Partial<SetupSyncBundle> = {}): SetupSyncBundle {
  const now = new Date().toISOString();
  return {
    schema_version: 2,
    profile: {
      profile_id: 'prof_test',
      onboarding_completed: true,
      storage_mode: 'google_drive',
      display_name: 'Test User',
      primary_email: 'user@example.com',
      auto_sync_android: true,
      linked_accounts: [],
      devices: [],
      preferences: {
        project_tab_order: [],
        spawn_yolo_mode: false,
        pinned_project_tabs: true,
        extra: {},
      },
      collab_ready: true,
      sync_revision: 1,
      updated_at: now,
    },
    projects: [],
    managed_infras: [],
    extensions: [],
    tasks: [],
    notes: {},
    note_meta: {},
    note_tombstones: {},
    tombstones: {},
    exported_at: now,
    ...overrides,
  };
}

test('CloudSyncProvider registry supports future cloud providers like Apple iCloud', () => {
  const icloudMock: CloudSyncProvider = {
    id: 'apple_icloud',
    label: 'Apple iCloud',
    isAuthenticated: () => true,
    pullBundle: async () => ({
      bundle: makeBaseBundle(),
      revision: 'ck-1',
      syncedAt: new Date().toISOString(),
    }),
    pushBundle: async () => ({
      revision: 'ck-2',
      syncedAt: new Date().toISOString(),
    }),
  };

  try {
    registerCloudSyncProvider(icloudMock);
    setPreferredCloudSyncProviderId('apple_icloud');
    const active = getActiveCloudSyncProvider();
    assert.equal(active?.id, 'apple_icloud');
    assert.equal(active?.label, 'Apple iCloud');
  } finally {
    unregisterCloudSyncProvider('apple_icloud');
    setPreferredCloudSyncProviderId(null);
  }
});

test('mergeNotesSnapshots propagates note deletions via tombstones and preserves newer re-creates', () => {
  const t0 = '2026-12-01T10:00:00.000Z';
  const t1 = '2026-12-01T10:05:00.000Z';
  const t2 = '2026-12-01T10:10:00.000Z';

  const merged = mergeNotesSnapshots(
    {
      notes: {
        p1: {
          'DeletedOnMac.md': 'old content',
          'RecreatedOnWin.md': 'fresh content',
          'Keep.md': 'unchanged',
        },
      },
      noteMeta: {
        p1: {
          'DeletedOnMac.md': t0,
          'RecreatedOnWin.md': t2,
          'Keep.md': t0,
        },
      },
      noteTombstones: {},
    },
    {
      notes: {
        p1: {
          'NewFromMac.md': '# Hello Mac',
        },
      },
      noteMeta: {
        p1: {
          'NewFromMac.md': t1,
        },
      },
      noteTombstones: {
        p1: {
          'DeletedOnMac.md': t1, // newer than t0 -> must delete
          'RecreatedOnWin.md': t1, // older than t2 -> must survive
        },
      },
    },
    t1
  );

  assert.equal(merged.notes.p1['DeletedOnMac.md'], undefined);
  assert.equal(merged.notes.p1['RecreatedOnWin.md'], 'fresh content');
  assert.equal(merged.notes.p1['NewFromMac.md'], '# Hello Mac');
  assert.equal(merged.notes.p1['Keep.md'], 'unchanged');
  assert.deepEqual(merged.deletedPaths, [{ projectId: 'p1', relPath: 'DeletedOnMac.md' }]);
});

test('mergeSpecFlowStateJson merges domain memory semantically without regressing revision', () => {
  const localState = JSON.stringify({
    version: 1,
    revision: 4,
    updated_at: '2026-12-01T10:10:00.000Z',
    routing_prefs: {
      router_model: 'auto',
      policy: 'auto_warm',
      explore_model: 'auto',
      build_model: 'auto',
    },
    agent_meta: {},
    domain_memory: [{ id: 'm1', domain: 'Auth', files: '**', items: ['Local fact'] }],
    specs: {},
  });
  const remoteState = JSON.stringify({
    version: 1,
    revision: 3,
    updated_at: '2026-12-01T10:05:00.000Z',
    routing_prefs: {
      router_model: 'auto',
      policy: 'auto_warm',
      explore_model: 'auto',
      build_model: 'auto',
    },
    agent_meta: {},
    domain_memory: [{ id: 'm2', domain: 'Auth', files: '**', items: ['Remote fact'] }],
    specs: {},
  });

  const mergedRaw = mergeSpecFlowStateJson(localState, remoteState);
  assert.ok(mergedRaw);
  const merged = JSON.parse(mergedRaw) as {
    revision: number;
    domain_memory: Array<{ domain: string; items: string[] }>;
  };
  assert.equal(merged.revision, 4);
  assert.ok(merged.domain_memory[0].items.includes('Local fact'));
  assert.ok(merged.domain_memory[0].items.includes('Remote fact'));
});

test('ClientNotesVault keeps MacBook identical to Windows Desktop across edits, moves, deletes, and SpecFlow', async () => {
  const desktopVault = new ClientNotesVault();
  await desktopVault.ensureHydrated('desktop-test-scope');

  const v1 = await desktopVault.writeNote('Spec.md', '# Spec v1', 'proj_1');
  assert.equal(v1.version_count, 1);
  const v2 = await desktopVault.writeNote('Spec.md', '# Spec v2\n- [ ] Task', 'proj_1', {
    baseVersion: 1,
  });
  assert.equal(v2.version_count, 2);

  // Stale baseVersion throws structured 409 conflict
  let conflictCaught = false;
  try {
    await desktopVault.writeNote('Spec.md', 'stale overwrite', 'proj_1', { baseVersion: 1 });
  } catch (err) {
    const c = err as { status?: number; conflict?: boolean; current_version?: number };
    assert.equal(c.status, 409);
    assert.equal(c.conflict, true);
    assert.equal(c.current_version, 2);
    conflictCaught = true;
  }
  assert.equal(conflictCaught, true);

  const history = await desktopVault.getHistory('Spec.md', 'proj_1');
  assert.equal(history.versions.length, 2);

  await desktopVault.writeNote('Temp.md', 'will be deleted', 'proj_1');

  await desktopVault.mutateSpecFlowComment({
    project_id: 'proj_1',
    spec_path: 'Spec.md',
    action: 'open',
    role: 'user',
    text: 'Should sync to MacBook',
  });
  await desktopVault.saveSpecFlowMemory({
    project_id: 'proj_1',
    domain: 'Sync',
    item: 'Client owns notes, cloud syncs across devices',
  });
  await desktopVault.putSpecFlowContext({
    project_id: 'proj_1',
    spec_path: 'Spec.md',
    content: 'Brain dump context',
  });

  // First sync to Device B (MacBook) BEFORE move & delete
  const firstExport = desktopVault.exportForBundle();
  const macVault = new ClientNotesVault();
  await macVault.ensureHydrated('mac-test-scope');
  macVault.mergeFromBundle(
    makeBaseBundle({
      notes: firstExport.notes,
      note_meta: firstExport.note_meta,
      note_tombstones: firstExport.note_tombstones,
    })
  );

  const macTree1 = await macVault.listNotes('proj_1');
  assert.ok(macTree1.entries.some((e) => e.rel_path === 'Temp.md'));
  assert.ok(macTree1.entries.some((e) => e.rel_path === 'Spec.md'));

  // Device A deletes Temp.md and moves Spec.md -> Arch/Spec.md
  await desktopVault.deleteEntry('Temp.md', 'proj_1');
  await desktopVault.moveEntry('Spec.md', 'Arch', 'proj_1');

  // Second sync to Device B (MacBook)
  const secondExport = desktopVault.exportForBundle();
  macVault.mergeFromBundle(
    makeBaseBundle({
      notes: secondExport.notes,
      note_meta: secondExport.note_meta,
      note_tombstones: secondExport.note_tombstones,
    })
  );

  const macTree2 = await macVault.listNotes('proj_1');
  const paths = macTree2.entries.map((e) => e.rel_path);
  assert.equal(paths.includes('Temp.md'), false);
  assert.equal(paths.includes('Spec.md'), false);
  assert.equal(paths.includes('Arch/Spec.md'), true);

  const macSf = await macVault.getSpecFlowState('proj_1');
  assert.equal(
    macSf.state.specs['Arch/Spec.md']?.comments[0]?.messages[0]?.text,
    'Should sync to MacBook'
  );
  assert.equal(macSf.state.domain_memory[0]?.domain, 'Sync');

  const macCtx = await macVault.getSpecFlowContext('Spec.md', 'proj_1');
  assert.equal(macCtx.exists, true);
  assert.equal(macCtx.content, 'Brain dump context');
});

test('CLD-R6-H2: mergeNotesSnapshots, mergeSpecFlowStateJson, and ClientNotesVault block prototype pollution', async () => {
  const evilRemoteNotes = JSON.parse(
    '{"__proto__":{"polluted.md":"bad"},"constructor":{"bad.md":"x"},"p1":{"Normal.md":"ok","__proto__/x.md":"no"}}'
  ) as Record<string, Record<string, string>>;
  const evilRemoteMeta = JSON.parse(
    '{"__proto__":{"polluted.md":"2026-12-01T10:00:00Z"},"p1":{"Normal.md":"2026-12-01T10:00:00Z"}}'
  ) as Record<string, Record<string, string>>;
  const evilRemoteTombs = JSON.parse(
    '{"__proto__":{"x.md":"2026-12-01T10:00:00Z"},"prototype":{"y.md":"2026-12-01T10:00:00Z"}}'
  ) as Record<string, Record<string, string>>;

  const merged = mergeNotesSnapshots(
    { notes: {}, noteMeta: {}, noteTombstones: {} },
    { notes: evilRemoteNotes, noteMeta: evilRemoteMeta, noteTombstones: evilRemoteTombs },
    '2026-12-01T10:00:00Z'
  );

  assert.equal(({} as Record<string, unknown>)['polluted.md'], undefined);
  assert.equal(Object.hasOwn(merged.notes, '__proto__'), false);
  assert.equal(Object.hasOwn(merged.notes, 'constructor'), false);
  assert.equal(Object.hasOwn(merged.noteTombstones, 'prototype'), false);
  assert.equal(merged.notes.p1['Normal.md'], 'ok');
  assert.equal(Object.hasOwn(merged.notes.p1, '__proto__/x.md'), false);

  // SpecFlow state merge rejects reserved prototype keys in specs & agent_meta
  const evilSpecFlow = JSON.stringify({
    version: 1,
    revision: 2,
    updated_at: '2026-12-01T10:00:00Z',
    routing_prefs: {
      router_model: 'auto',
      policy: 'auto_warm',
      explore_model: 'auto',
      build_model: 'auto',
    },
    agent_meta: JSON.parse('{"__proto__":{"pwn":true},"ok":{"k":"v"}}'),
    domain_memory: [],
    specs: JSON.parse('{"__proto__":{"status":"draft"},"constructor":{"status":"draft"},"Good.md":{"status":"draft","comments":[],"auto_updates":[]}}'),
  });
  const mergedSfRaw = mergeSpecFlowStateJson(null, evilSpecFlow);
  assert.ok(mergedSfRaw);
  const parsedSf = JSON.parse(mergedSfRaw) as {
    specs: Record<string, unknown>;
    agent_meta: Record<string, unknown>;
  };
  assert.equal(Object.hasOwn(parsedSf.specs, '__proto__'), false);
  assert.equal(Object.hasOwn(parsedSf.specs, 'constructor'), false);
  assert.equal(Object.hasOwn(parsedSf.specs, 'Good.md'), true);
  assert.equal(Object.hasOwn(parsedSf.agent_meta, '__proto__'), false);
  assert.equal(Object.hasOwn(parsedSf.agent_meta, 'ok'), true);
  assert.equal(({} as Record<string, unknown>).pwn, undefined);

  // ClientNotesVault rejects reserved projectId / path segments
  const vault = new ClientNotesVault();
  await vault.ensureHydrated('proto-test');
  await assert.rejects(() => vault.writeNote('Note.md', 'x', '__proto__'));
  await assert.rejects(() => vault.writeNote('__proto__/Note.md', 'x', 'proj_1'));
});

test('CLD-R6-M2: ClientNotesVault.purgePersistedAccount wipes persisted KV entries on sign-out', async () => {
  const backing = new Map<string, unknown>();
  setClientVaultKVBackend({
    async getMetaValue<T>(k: string) {
      return (backing.get(k) as T) ?? null;
    },
    async setMetaValue(k: string, v: unknown) {
      backing.set(k, v);
    },
    async deleteMetaValue(k: string) {
      backing.delete(k);
    },
  });

  try {
    const vault = new ClientNotesVault();
    await vault.ensureHydrated('alice@example.com');
    await vault.writeNote('Private.md', 'Confidential note body', 'proj_1');
    assert.ok(backing.has('ae_client_notes_vault_v1:alice@example.com'));

    await vault.purgePersistedAccount('alice@example.com');
    assert.equal(backing.has('ae_client_notes_vault_v1:alice@example.com'), false);
    const treeAfter = await vault.listNotes('proj_1');
    assert.equal(treeAfter.entries.some((e) => e.rel_path === 'Private.md'), false);
  } finally {
    setClientVaultKVBackend(null);
  }
});

test('CLD-R6-H6/M2 & UI-R6-M1: driveSync and app store enforce secret scanning, fail-closed pull, v2 secrets/integrations, sign-out vault purge, and safeEditorUri', () => {
  const driveSyncSrc = fs.readFileSync(path.join(uiRoot, 'src/services/driveSync.ts'), 'utf8');
  assert.ok(driveSyncSrc.includes('orderBy=modifiedTime%20desc'));
  assert.ok(driveSyncSrc.includes('export function scanPayloadForSecrets('));
  assert.ok(driveSyncSrc.includes('scanPayloadForSecrets(serializedBundle)'));
  const findFnStart = driveSyncSrc.indexOf('async function findExistingDriveFileId');
  const findFnEnd = driveSyncSrc.indexOf('export async function pushDriveBundleDirect', findFnStart);
  assert.ok(findFnStart > 0 && findFnEnd > findFnStart);
  const findFnSrc = driveSyncSrc.slice(findFnStart, findFnEnd);
  assert.ok(findFnSrc.includes('throw new Error(`Google Drive list failed (HTTP ${resp.status})`)'));
  assert.ok(!findFnSrc.includes('if (!resp.ok) return null;'));

  const appStoreSrc = fs.readFileSync(path.join(uiRoot, 'src/stores/app.ts'), 'utf8');
  assert.ok(appStoreSrc.includes('safeEditorUri(res.vscode_uri)'));
  assert.ok(appStoreSrc.includes('await openEditorUri(safeUri)'));
  assert.ok(appStoreSrc.includes('clientNotesVault.purgePersistedAccount('));
  assert.ok(appStoreSrc.includes('integrations: preservedIntegrations'));
  assert.ok(appStoreSrc.includes('secrets: canonicalSecrets'));
  assert.ok(appStoreSrc.includes('Aborted push because pulling latest cloud snapshot failed'));
});

test('mergeDaemonAndCloudProjects preserves cloud projects when fresh Mac local daemon is empty or unsynced', () => {
  const cloudProj = {
    id: 'acme-data-center-b8e3dafb',
    name: 'Acme - Data Center',
    description: '',
    category: 'app',
    status: 'active' as const,
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-11T22:00:00Z',
  };
  const deletedProj = {
    id: 'deleted-proj',
    name: 'Deleted',
    description: '',
    category: 'app',
    status: 'active' as const,
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-05T00:00:00Z',
  };
  const tombstones = { 'deleted-proj': '2026-12-10T00:00:00Z' };

  // Fresh empty local daemon must NOT wipe cloud projects
  const onEmptyMac = mergeDaemonAndCloudProjects([], [cloudProj, deletedProj], tombstones, false);
  assert.deepEqual(
    onEmptyMac.map((p) => p.id),
    ['acme-data-center-b8e3dafb']
  );

  // Unsynced local daemon with 1 local project merges with cloud projects
  const localOnly = { ...cloudProj, id: 'mac-local', name: 'Mac Local' };
  const mergedUnsynced = mergeDaemonAndCloudProjects(
    [localOnly],
    [cloudProj, deletedProj],
    tombstones,
    false
  );
  assert.deepEqual(
    mergedUnsynced.map((p) => p.id).sort(),
    ['acme-data-center-b8e3dafb', 'mac-local']
  );

  // Cloud-synced tasks also preserved when local daemon has none yet
  const cloudTask = {
    id: 't1',
    project_id: cloudProj.id,
    title: 'Ship Mac sync',
    status: 'todo' as const,
    priority: 'normal' as const,
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-11T22:00:00Z',
  };
  const onEmptyTasks = mergeDaemonAndCloudTasks([], [cloudTask], {}, false);
  assert.equal(onEmptyTasks.length, 1);
  assert.equal(onEmptyTasks[0].id, 't1');
});

test('ClientNotesVault and mergeBundle preserve .deck.json presentations across cloud sync pull/edit/push', async () => {
  assert.equal(isSyncableNotesRelPath('Architecture.deck.json'), true);
  assert.equal(isSyncableNotesRelPath('Reviews/Launch.deck.json'), true);
  assert.equal(normalizeNoteRelPath('Architecture.deck.json', true), 'Architecture.deck.json');
  assert.equal(normalizeNoteRelPath('Reviews/Launch.DECK.JSON', true), 'Reviews/Launch.DECK.JSON');
  assert.equal(contextPathForSpec('Reviews/Launch.deck.json'), 'Reviews/Launch.context');

  const deckA = JSON.stringify({
    version: 1,
    title: 'Architecture Deck',
    mode: 'slides',
    theme: 'obsidian',
    slides: [{ id: 's1', kind: 'slide', layout: 'title', title: 'Architecture Deck' }],
  });
  const deckB = JSON.stringify({
    version: 1,
    title: 'Launch Demo',
    mode: 'html',
    theme: 'midnight',
    slides: [{ id: 's1', kind: 'html', layout: 'html', title: 'Live Demo', html: '<h1>Live</h1>' }],
  });
  const now = '2026-12-28T20:00:00.000Z';

  const vault = new ClientNotesVault();
  await vault.ensureHydrated('deck-sync-test');

  // 1. Pull remote cloud bundle containing two agent-created .deck.json presentations
  const remoteBundle = makeBaseBundle({
    notes: {
      proj_1: {
        'Scratchpad.md': '# Notes\n',
        'Architecture.deck.json': deckA,
        'Reviews/Launch.deck.json': deckB,
      },
    },
    note_meta: {
      proj_1: {
        'Scratchpad.md': now,
        'Architecture.deck.json': now,
        'Reviews/Launch.deck.json': now,
      },
    },
    exported_at: now,
  });

  const mergeRes = vault.mergeFromBundle(remoteBundle);
  assert.equal(mergeRes.changedCount, 3);

  // 2. Both presentations must appear in listNotes and read back intact
  const tree = await vault.listNotes('proj_1');
  const filePaths = tree.entries.filter((e) => e.kind === 'file').map((e) => e.rel_path);
  assert.ok(filePaths.includes('Architecture.deck.json'), 'Architecture.deck.json missing from listNotes');
  assert.ok(filePaths.includes('Reviews/Launch.deck.json'), 'Reviews/Launch.deck.json missing from listNotes');

  const readB = await vault.readNote('Reviews/Launch.deck.json', 'proj_1');
  assert.equal(readB.rel_path, 'Reviews/Launch.deck.json');
  assert.equal(readB.content, deckB);

  // 3. Writing a new presentation on the client keeps .deck.json (must NOT append .md)
  const written = await vault.writeNote('ClientPitch.deck.json', deckA, 'proj_1');
  assert.equal(written.rel_path, 'ClientPitch.deck.json');

  // 4. Twin .context for a presentation resolves to Reviews/Launch.context
  const ctxRes = await vault.putSpecFlowContext({
    project_id: 'proj_1',
    spec_path: 'Reviews/Launch.deck.json',
    content: '# Deck Context\n',
  });
  assert.equal(ctxRes.context_path, 'Reviews/Launch.context');

  // 5. Exporting the bundle back to Google Drive preserves all three .deck.json presentations
  const exported = vault.exportForBundle();
  assert.equal(exported.notes.proj_1['Architecture.deck.json'], deckA);
  assert.equal(exported.notes.proj_1['Reviews/Launch.deck.json'], deckB);
  assert.equal(exported.notes.proj_1['ClientPitch.deck.json'], deckA);
  assert.equal(exported.notes.proj_1['Reviews/Launch.context'], '# Deck Context\n');
});

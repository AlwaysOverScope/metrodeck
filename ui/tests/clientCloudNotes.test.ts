import assert from 'node:assert/strict';
import test from 'node:test';

import type { SetupSyncBundle } from '../src/types/protocol.ts';
import {
  getActiveCloudSyncProvider,
  registerCloudSyncProvider,
  setPreferredCloudSyncProviderId,
  unregisterCloudSyncProvider,
  type CloudSyncProvider,
} from '../src/services/cloudSync/types.ts';
import {
  mergeDaemonAndCloudProjects,
  mergeDaemonAndCloudTasks,
  mergeNotesSnapshots,
  mergeSpecFlowStateJson,
} from '../src/services/cloudSync/mergeBundle.ts';
import { ClientNotesVault } from '../src/services/cloudSync/clientNotesVault.ts';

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

test('mergeDaemonAndCloudProjects preserves cloud projects when fresh Mac local daemon is empty or unsynced', () => {
  const cloudProj = {
    id: 'panascais-data-center-b8e3dafb',
    name: 'Panascais - Data Center',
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
    ['panascais-data-center-b8e3dafb']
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
    ['mac-local', 'panascais-data-center-b8e3dafb']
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

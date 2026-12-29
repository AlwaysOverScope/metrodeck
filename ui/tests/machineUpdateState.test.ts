import assert from 'node:assert/strict';
import test from 'node:test';

import {
  isActiveUpdateJobState,
  isRemoteUpdateInProgressStatus,
  REMOTE_UPDATE_STATE_TTL_MS,
  resolveInfraRowUpdateState,
  resolveSelfRowUpdateState,
} from '../src/utils/machineUpdateState.ts';

test('isActiveUpdateJobState recognizes active updater job phases and ignores terminal states', () => {
  for (const s of ['checking', 'downloading', 'pulling', 'building', 'installing', 'updating', 'restarting']) {
    assert.equal(isActiveUpdateJobState(s), true, `expected ${s} to be active`);
  }
  for (const s of [null, undefined, '', 'idle', 'completed', 'failed', 'up_to_date']) {
    assert.equal(isActiveUpdateJobState(s), false, `expected ${String(s)} to be inactive`);
  }
});

test('isRemoteUpdateInProgressStatus detects in-progress remote updates and restarts', () => {
  assert.equal(isRemoteUpdateInProgressStatus('updating_restarting', true, true, true), true);
  assert.equal(isRemoteUpdateInProgressStatus('updating', false, false, true), true);
  assert.equal(isRemoteUpdateInProgressStatus('restarting', false, false, true), true);
  assert.equal(isRemoteUpdateInProgressStatus('ok', false, true, true), true);
  assert.equal(isRemoteUpdateInProgressStatus('up_to_date', false, false, true), false);
  assert.equal(isRemoteUpdateInProgressStatus('policy_disabled', false, false, true), false);
  assert.equal(isRemoteUpdateInProgressStatus('unauthorized', false, false, true), false);
});

test('resolveInfraRowUpdateState shows Updating from local tracker or fresh server metadata and expires safely', () => {
  const now = 1_000_000;
  const activeLocal = resolveInfraRowUpdateState({
    updatingEntry: { startedAt: now - 5_000, phase: 'applying', message: 'Downloading v0.3.13…' },
    nowMs: now,
  });
  assert.equal(activeLocal.updating, true);
  assert.equal(activeLocal.label, 'Updating');
  assert.equal(activeLocal.note, 'Downloading v0.3.13…');

  // Expired local entry does not stick forever
  const staleLocal = resolveInfraRowUpdateState({
    updatingEntry: { startedAt: now - REMOTE_UPDATE_STATE_TTL_MS - 1, phase: 'restarting' },
    nowMs: now,
  });
  assert.equal(staleLocal.updating, false);

  // Server-reported update_state from another client or self-update also shows Updating
  const serverActive = resolveInfraRowUpdateState({
    metadataUpdateState: 'downloading',
    metadataUpdateStartedAt: new Date(now - 10_000).toISOString(),
    metadataUpdateMessage: 'Downloading v0.3.18…',
    nowMs: now,
  });
  assert.equal(serverActive.updating, true);
  assert.equal(serverActive.label, 'Updating');
  assert.equal(serverActive.note, 'Downloading v0.3.18…');

  const serverRestarting = resolveInfraRowUpdateState({
    metadataUpdateState: 'restarting',
    metadataUpdateStartedAt: new Date(now - 15_000).toISOString(),
    nowMs: now,
  });
  assert.equal(serverRestarting.updating, true);
  assert.equal(serverRestarting.note, 'Restarting machine to activate update…');

  // Stale server metadata beyond TTL clears cleanly
  const serverStale = resolveInfraRowUpdateState({
    metadataUpdateState: 'updating',
    metadataUpdateStartedAt: new Date(now - REMOTE_UPDATE_STATE_TTL_MS - 5000).toISOString(),
    nowMs: now,
  });
  assert.equal(serverStale.updating, false);
});

test('resolveSelfRowUpdateState shows Updating for local daemon job, restart, or desktop installer', () => {
  assert.equal(resolveSelfRowUpdateState({ jobState: 'idle' }).updating, false);

  const daemonJob = resolveSelfRowUpdateState({
    jobState: 'downloading',
    jobMessage: 'Fetching release tarball…',
  });
  assert.equal(daemonJob.updating, true);
  assert.equal(daemonJob.label, 'Updating');
  assert.equal(daemonJob.note, 'Fetching release tarball…');

  const restarting = resolveSelfRowUpdateState({ jobState: 'completed', restartInFlight: true });
  assert.equal(restarting.updating, true);
  assert.equal(restarting.label, 'Updating');

  const desktop = resolveSelfRowUpdateState({ desktopUpdateInFlight: true });
  assert.equal(desktop.updating, true);
  assert.equal(desktop.label, 'Updating');
});

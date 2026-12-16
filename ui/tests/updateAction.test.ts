import assert from 'node:assert/strict';
import test from 'node:test';

import {
  isUpdateJobInProgress,
  planUpdateExecution,
  shouldRefreshDaemonBeforeDesktopUpdate,
  skewNotice,
  uiDaemonSkew,
  updateAction,
  UPDATE_JOB_IN_PROGRESS_STATES,
} from '../src/utils/updateAction.ts';

/**
 * The Updates page shows exactly one button. These pin the precedence that decides which, since
 * the whole point of the change was that competing buttons left you guessing which one moved the
 * update forward.
 */

test('an idle, up-to-date install offers only a check', () => {
  const a = updateAction({});
  assert.equal(a.kind, 'check');
  assert.equal(a.label, 'Check for Updates');
  assert.equal(a.busy, false);
});

test('a pending update reads as one word', () => {
  const a = updateAction({ updateAvailable: true });
  assert.equal(a.kind, 'update');
  assert.equal(a.label, 'Update');
});

test('a running job hides the action behind a loading state', () => {
  for (const jobState of UPDATE_JOB_IN_PROGRESS_STATES) {
    const a = updateAction({ updateAvailable: true, jobState });
    assert.equal(a.kind, 'updating', jobState);
    assert.equal(a.label, 'Updating…', 'the phase name is job-log detail, not a button label');
    assert.equal(a.busy, true, jobState);
  }
});

test('the window between pressing Update and the job appearing is still busy', () => {
  // Without this the button flicks back to "Update" for a beat and invites a second press.
  const a = updateAction({ updateAvailable: true, applying: true, jobState: 'idle' });
  assert.equal(a.kind, 'updating');
  assert.equal(a.busy, true);
});

test('a restart in flight outranks everything else', () => {
  const a = updateAction({
    restarting: true,
    applying: true,
    checking: true,
    jobState: 'building',
    updateAvailable: true,
    restartRequired: true,
  });
  assert.equal(a.kind, 'restarting');
  assert.equal(a.busy, true);
});

test('a build waiting on disk offers the restart, not another download', () => {
  // Both flags are set after an update completes: the new binary is installed AND the check still
  // remembers a newer version. Offering "Update" would re-download what is already there.
  const a = updateAction({ restartRequired: true, updateAvailable: true });
  assert.equal(a.kind, 'restart');
  assert.equal(a.label, 'Restart to Finish');
  assert.equal(a.busy, false);
});

test('a job still running outranks a restart that is merely required', () => {
  const a = updateAction({ restartRequired: true, jobState: 'installing' });
  assert.equal(a.kind, 'updating');
});

test('checking outranks nothing-to-do but not work already in flight', () => {
  assert.equal(updateAction({ checking: true }).kind, 'checking');
  assert.equal(updateAction({ checking: true, jobState: 'downloading' }).kind, 'updating');
  assert.equal(updateAction({ checking: true, restarting: true }).kind, 'restarting');
});

test('exactly one action is ever produced', () => {
  // A regression guard with teeth only because it is the bug being fixed: the page used to be
  // able to render three buttons at once.
  const flags = [true, false];
  for (const checking of flags) {
    for (const applying of flags) {
      for (const restarting of flags) {
        for (const updateAvailable of flags) {
          for (const restartRequired of flags) {
            for (const jobState of [null, 'idle', 'building', 'completed', 'failed']) {
              const a = updateAction({
                checking,
                applying,
                restarting,
                updateAvailable,
                restartRequired,
                jobState,
              });
              assert.ok(a.kind, 'every combination must resolve to an action');
              assert.ok(a.label.length > 0);
            }
          }
        }
      }
    }
  }
});

test('terminal and unknown job states are not treated as in progress', () => {
  for (const jobState of [null, undefined, '', 'idle', 'completed', 'failed', 'something-new']) {
    assert.equal(isUpdateJobInProgress(jobState), false, String(jobState));
  }
});

test('a finished job falls through to the next real step', () => {
  assert.equal(updateAction({ jobState: 'completed', restartRequired: true }).kind, 'restart');
  assert.equal(updateAction({ jobState: 'failed', updateAvailable: true }).kind, 'update');
});

test('desktop-only update surfaces Update even when the connected daemon is already current', () => {
  const a = updateAction({ updateAvailable: false, desktopUpdateAvailable: true });
  assert.equal(a.kind, 'update');
  assert.equal(a.label, 'Update');
  assert.equal(a.busy, false);

  const busy = updateAction({ desktopUpdateAvailable: true, desktopUpdating: true });
  assert.equal(busy.kind, 'updating');
  assert.equal(busy.label, 'Updating…');
  assert.equal(busy.busy, true);
});

test('planUpdateExecution coordinates daemon + desktop updates and excludes desktop releases on branch channel', () => {
  assert.deepEqual(
    planUpdateExecution({
      daemonUpdateAvailable: true,
      desktopUpdateAvailable: true,
      isBranchChannel: false,
    }),
    { updateDaemon: true, updateDesktop: true }
  );
  assert.deepEqual(
    planUpdateExecution({
      daemonUpdateAvailable: false,
      desktopUpdateAvailable: true,
      isBranchChannel: false,
    }),
    { updateDaemon: false, updateDesktop: true }
  );
  assert.deepEqual(
    planUpdateExecution({
      daemonUpdateAvailable: true,
      desktopUpdateAvailable: true,
      isBranchChannel: true,
    }),
    { updateDaemon: true, updateDesktop: false }
  );
});

test('shouldRefreshDaemonBeforeDesktopUpdate catches stale daemon cache before Desktop-only update', () => {
  // Desktop saw app-v0.2.21 live from GitHub while homelab daemon (0.2.20) still had a stale cache.
  assert.equal(
    shouldRefreshDaemonBeforeDesktopUpdate({
      daemonVersion: '0.2.20',
      daemonUpdateAvailable: false,
      desktopAvailableVersion: '0.2.21',
      isBranchChannel: false,
    }),
    true
  );
  // Daemon already knows about the update: no extra refresh needed.
  assert.equal(
    shouldRefreshDaemonBeforeDesktopUpdate({
      daemonVersion: '0.2.20',
      daemonUpdateAvailable: true,
      desktopAvailableVersion: '0.2.21',
      isBranchChannel: false,
    }),
    false
  );
  // Daemon is genuinely already on 0.2.21 while Desktop lags on 0.2.20: Desktop-only update is right.
  assert.equal(
    shouldRefreshDaemonBeforeDesktopUpdate({
      daemonVersion: '0.2.21',
      daemonUpdateAvailable: false,
      desktopAvailableVersion: '0.2.21',
      isBranchChannel: false,
    }),
    false
  );
  // Branch channel never runs Alpha Desktop release updates.
  assert.equal(
    shouldRefreshDaemonBeforeDesktopUpdate({
      daemonVersion: '0.2.20',
      daemonUpdateAvailable: false,
      desktopAvailableVersion: '0.2.21',
      isBranchChannel: true,
    }),
    false
  );
});

/**
 * "Check for update" said **Up to date** whenever neither the daemon nor the Desktop shell had an
 * update to install — which is a different question from whether the UI on screen matches the
 * daemon it is talking to.
 *
 * On the branch channel the Desktop shell is deliberately never replaced from a GitHub release
 * (`planUpdateExecution`), so a daemon rebuilt from source leaves the UI behind *by design* — and
 * the check then reported everything as current. The skew was already computed for the Updates
 * page and simply never reached the one place someone goes to ask.
 */

test('a UI older than its daemon is reported as behind', () => {
  // THE case: daemon redeployed, interface not.
  assert.equal(uiDaemonSkew('0.2.32', '0.2.34'), 'ui-behind');
});

test('matching versions are not skewed', () => {
  assert.equal(uiDaemonSkew('0.2.34', '0.2.34'), 'none');
});

test('a UI newer than its daemon is reported too', () => {
  // Normal while developing against a daemon you have not redeployed, and worth saying once: it
  // explains features that appear to do nothing.
  assert.equal(uiDaemonSkew('0.2.35', '0.2.34'), 'ui-ahead');
});

test('an unknown version is never guessed at', () => {
  // Not connected yet, or a build with no stamped version. Silence beats inventing a direction.
  for (const [ui, daemon] of [
    ['', '0.2.34'],
    ['0.2.34', ''],
    [null, '0.2.34'],
    ['0.2.34', undefined],
    [null, null],
  ] as [string | null | undefined, string | null | undefined][]) {
    assert.equal(uiDaemonSkew(ui, daemon), 'unknown', `${ui} / ${daemon}`);
  }
});

test('skew compares by version order, not string equality', () => {
  // `0.2.9` vs `0.2.10` is the case a `!==` check gets right by accident and an ASCII compare gets
  // backwards.
  assert.equal(uiDaemonSkew('0.2.9', '0.2.10'), 'ui-behind');
  assert.equal(uiDaemonSkew('0.2.10', '0.2.9'), 'ui-ahead');
});

test('a behind UI gets a notice naming both versions', () => {
  const notice = skewNotice('ui-behind', '0.2.32', '0.2.34');
  assert.ok(notice);
  assert.match(notice!.title, /0\.2\.32/);
  assert.match(notice!.title, /0\.2\.34/);
  // The branch-channel case is the one that produces this silently, so it has to be mentioned.
  assert.match(notice!.detail, /branch channel/i);
});

test('an ahead UI gets its own notice', () => {
  const notice = skewNotice('ui-ahead', '0.2.35', '0.2.34');
  assert.ok(notice);
  assert.match(notice!.title, /newer/i);
});

test('no skew and unknown skew produce no notice at all', () => {
  // So the caller keeps saying "Up to date" when that is actually true.
  assert.equal(skewNotice('none', '0.2.34', '0.2.34'), null);
  assert.equal(skewNotice('unknown', null, null), null);
});

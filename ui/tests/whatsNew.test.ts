import assert from 'node:assert/strict';
import test from 'node:test';

import { decideWhatsNew, resolveWhatsNewContent } from '../src/utils/whatsNew.ts';

/**
 * Every case here is one where showing the screen (or failing to record the version) would be
 * wrong in a way you would only notice by restarting the app at the wrong moment.
 */

const notes = '## v0.2.18\n- Fixed the thing';

test('an upgrade with notes shows the screen and records the version', () => {
  const d = decideWhatsNew({ currentVersion: '0.2.18', lastSeenVersion: '0.2.17', notes });
  assert.deepEqual(d, { show: true, recordSeen: '0.2.18' });
});

test('the same version does not show it again, however often the app restarts', () => {
  const d = decideWhatsNew({ currentVersion: '0.2.18', lastSeenVersion: '0.2.18', notes });
  assert.equal(d.show, false);
  assert.equal(d.recordSeen, null, 'nothing to write — avoids a pointless storage round-trip');
});

test('a fresh install opens on the app, not on a changelog', () => {
  for (const lastSeenVersion of [null, undefined, '', '   ']) {
    const d = decideWhatsNew({ currentVersion: '0.2.18', lastSeenVersion, notes });
    assert.equal(d.show, false);
    assert.equal(d.recordSeen, '0.2.18', 'recorded, so the next real upgrade is the first one shown');
  }
});

test('opting out records the version, so re-enabling does not dump an old changelog', () => {
  const d = decideWhatsNew({
    currentVersion: '0.2.18',
    lastSeenVersion: '0.2.17',
    optOut: true,
    notes,
  });
  assert.deepEqual(d, { show: false, recordSeen: '0.2.18' });
});

test('a rollback does not show notes for the build that was just undone', () => {
  const d = decideWhatsNew({ currentVersion: '0.2.16', lastSeenVersion: '0.2.18', notes });
  assert.equal(d.show, false);
  assert.equal(d.recordSeen, '0.2.16', 'still recorded, so re-upgrading shows it once');
});

test('notes that have not arrived yet leave the version unrecorded so it can still show', () => {
  // The daemon may serve the version before the changelog excerpt. Recording here would burn the
  // upgrade and the user would never see the notes.
  for (const n of [null, undefined, '', '\n  \n']) {
    const d = decideWhatsNew({ currentVersion: '0.2.18', lastSeenVersion: '0.2.17', notes: n });
    assert.deepEqual(d, { show: false, recordSeen: null });
  }
});

test('an unknown current version is never acted on', () => {
  for (const currentVersion of [null, undefined, '', '  ']) {
    assert.deepEqual(decideWhatsNew({ currentVersion, lastSeenVersion: '0.2.17', notes }), {
      show: false,
      recordSeen: null,
    });
  }
});

test('a v prefix on either side is not mistaken for a new version', () => {
  // The daemon and the UI build do not agree on the prefix, so the string check alone would
  // show the screen on every single launch.
  for (const [currentVersion, lastSeenVersion] of [
    ['v0.2.18', '0.2.18'],
    ['0.2.18', 'v0.2.18'],
  ]) {
    const d = decideWhatsNew({ currentVersion, lastSeenVersion, notes });
    assert.equal(d.show, false, `${currentVersion} vs ${lastSeenVersion}`);
  }
});

test('a prerelease upgrade shows, and dropping back to it from the release does not', () => {
  assert.equal(
    decideWhatsNew({ currentVersion: '0.3.0-rc.1', lastSeenVersion: '0.2.18', notes }).show,
    true
  );
  assert.equal(
    decideWhatsNew({ currentVersion: '0.3.0-rc.1', lastSeenVersion: '0.3.0', notes }).show,
    false
  );
});

test('a minor and a major bump both count as upgrades', () => {
  assert.equal(decideWhatsNew({ currentVersion: '0.3.0', lastSeenVersion: '0.2.99', notes }).show, true);
  assert.equal(decideWhatsNew({ currentVersion: '1.0.0', lastSeenVersion: '0.9.9', notes }).show, true);
});

test('a patch bump is not mistaken for a downgrade by string ordering', () => {
  // '0.2.9' > '0.2.10' lexicographically, which is why this compares numerically.
  assert.equal(decideWhatsNew({ currentVersion: '0.2.10', lastSeenVersion: '0.2.9', notes }).show, true);
  assert.equal(decideWhatsNew({ currentVersion: '0.2.9', lastSeenVersion: '0.2.10', notes }).show, false);
});

/**
 * The restart window.
 *
 * `handleRestartDaemon` brings the new daemon up, refreshes the update status, and only THEN
 * relaunches the app. For that moment the still-running page sees the new version — and used to
 * open the changelog right there, before the restart, then throw it away. It also recorded the
 * version as seen, so the screen never appeared at the moment it was for.
 */

test('an update in flight shows nothing and records nothing', () => {
  // Recording is the half that made this more than cosmetic: it burned the upgrade, so the
  // screen was lost after the restart too.
  assert.deepEqual(
    decideWhatsNew({
      currentVersion: '0.2.20',
      lastSeenVersion: '0.2.19',
      notes,
      restartPending: true,
    }),
    { show: false, recordSeen: null }
  );
});

test('the same upgrade shows normally once the restart is behind it', () => {
  // The counterweight: suppressing during the restart must not suppress it afterwards.
  assert.deepEqual(
    decideWhatsNew({
      currentVersion: '0.2.20',
      lastSeenVersion: '0.2.19',
      notes,
      restartPending: false,
    }),
    { show: true, recordSeen: '0.2.20' }
  );
});

test('a restart in flight suppresses the silent recording cases too', () => {
  // A first run or an opted-out upgrade normally records the version without showing anything.
  // Doing that mid-restart would still burn the upgrade for the session that comes after.
  assert.deepEqual(
    decideWhatsNew({ currentVersion: '0.2.20', lastSeenVersion: null, notes, restartPending: true }),
    { show: false, recordSeen: null }
  );
  assert.deepEqual(
    decideWhatsNew({
      currentVersion: '0.2.20',
      lastSeenVersion: '0.2.19',
      optOut: true,
      notes,
      restartPending: true,
    }),
    { show: false, recordSeen: null }
  );
});

test('restartPending defaults to false, so an ordinary launch is unaffected', () => {
  assert.equal(
    decideWhatsNew({ currentVersion: '0.2.20', lastSeenVersion: '0.2.19', notes }).show,
    true
  );
});

test('resolveWhatsNewContent falls back to bundled app notes when daemon omits them or lags behind', () => {
  const appNotes = '### Features\n\n- Bundled desktop release notes';
  // Same version, daemon omitted changelog_excerpt -> use appNotes
  assert.deepEqual(
    resolveWhatsNewContent({
      daemonVersion: '0.2.26',
      daemonNotes: null,
      appVersion: '0.2.26',
      appNotes,
    }),
    { version: '0.2.26', notes: appNotes }
  );
  // Desktop app upgraded to 0.2.26 while connected daemon is still 0.2.25 -> use 0.2.26 appNotes
  assert.deepEqual(
    resolveWhatsNewContent({
      daemonVersion: '0.2.25',
      daemonNotes: null,
      appVersion: '0.2.26',
      appNotes,
    }),
    { version: '0.2.26', notes: appNotes }
  );
  // No daemon connected yet -> still resolves appNotes
  assert.deepEqual(
    resolveWhatsNewContent({
      daemonVersion: null,
      daemonNotes: null,
      appVersion: '0.2.26',
      appNotes,
    }),
    { version: '0.2.26', notes: appNotes }
  );
  // Daemon is newer than app (e.g. remote Homelab updated while this client did not) ->
  // stay anchored to this client's appVersion so What's New does NOT pop up before this client updates.
  const unupdated = resolveWhatsNewContent({
    daemonVersion: '0.2.27',
    daemonNotes: '- Newer daemon notes',
    appVersion: '0.2.26',
    appNotes,
  });
  assert.deepEqual(unupdated, { version: '0.2.26', notes: appNotes });
  assert.deepEqual(
    decideWhatsNew({
      currentVersion: unupdated.version,
      lastSeenVersion: '0.2.26',
      notes: unupdated.notes,
    }),
    { show: false, recordSeen: null },
    'un-updated client connected to newer daemon must not open What\'s New or burn 0.2.27'
  );
  // Once this client actually updates to 0.2.27, What's New opens cleanly once.
  const afterClientUpdate = resolveWhatsNewContent({
    daemonVersion: '0.2.27',
    daemonNotes: '- Newer daemon notes',
    appVersion: '0.2.27',
    appNotes: '- Bundled 0.2.27 notes',
  });
  assert.deepEqual(afterClientUpdate, { version: '0.2.27', notes: '- Newer daemon notes' });
  assert.deepEqual(
    decideWhatsNew({
      currentVersion: afterClientUpdate.version,
      lastSeenVersion: '0.2.26',
      notes: afterClientUpdate.notes,
    }),
    { show: true, recordSeen: '0.2.27' }
  );
  // Fallback when appVersion is absent -> still resolves daemonVersion/daemonNotes
  assert.deepEqual(
    resolveWhatsNewContent({
      daemonVersion: '0.2.27',
      daemonNotes: '- Daemon-only notes',
      appVersion: null,
      appNotes: null,
    }),
    { version: '0.2.27', notes: '- Daemon-only notes' }
  );
});

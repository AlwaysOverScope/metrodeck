import assert from 'node:assert/strict';
import test from 'node:test';

import { decideWhatsNew } from '../src/utils/whatsNew.ts';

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

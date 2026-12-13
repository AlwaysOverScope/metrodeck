import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildChimePattern,
  clampNotificationVolume,
  DEFAULT_NOTIFICATION_CHIME,
  DEFAULT_NOTIFICATION_VOLUME,
  NOTIFICATION_CHIME_OPTIONS,
  normalizeNotificationLevel,
  resolveNotificationChime,
  shouldDispatchOsNotification,
} from '../src/utils/notificationChime.ts';

test('resolveNotificationChime validates presets and falls back to default', () => {
  for (const opt of NOTIFICATION_CHIME_OPTIONS) {
    assert.equal(resolveNotificationChime(opt.id), opt.id);
  }
  assert.equal(resolveNotificationChime('unknown-sound'), DEFAULT_NOTIFICATION_CHIME);
  assert.equal(resolveNotificationChime(undefined), DEFAULT_NOTIFICATION_CHIME);
});

test('clampNotificationVolume bounds values between 0 and 1', () => {
  assert.equal(clampNotificationVolume(-0.5), 0);
  assert.equal(clampNotificationVolume(1.8), 1);
  assert.equal(clampNotificationVolume(0.654), 0.65);
  assert.equal(clampNotificationVolume('not-a-number'), DEFAULT_NOTIFICATION_VOLUME);
});

test('normalizeNotificationLevel maps aliases consistently', () => {
  assert.equal(normalizeNotificationLevel('done'), 'done');
  assert.equal(normalizeNotificationLevel('completed'), 'done');
  assert.equal(normalizeNotificationLevel('attention'), 'attention');
  assert.equal(normalizeNotificationLevel('urgent'), 'attention');
  assert.equal(normalizeNotificationLevel('warn'), 'warning');
  assert.equal(normalizeNotificationLevel('failed'), 'error');
  assert.equal(normalizeNotificationLevel('other'), 'info');
});

test('shouldDispatchOsNotification respects enabled, notifyWhenFocused, and forceOs', () => {
  assert.equal(
    shouldDispatchOsNotification({
      enabled: false,
      notifyWhenFocused: true,
      documentHasFocus: false,
      forceOs: true,
    }),
    false
  );
  assert.equal(
    shouldDispatchOsNotification({
      enabled: true,
      notifyWhenFocused: false,
      documentHasFocus: true,
    }),
    false
  );
  assert.equal(
    shouldDispatchOsNotification({
      enabled: true,
      notifyWhenFocused: false,
      documentHasFocus: false,
    }),
    true
  );
  assert.equal(
    shouldDispatchOsNotification({
      enabled: true,
      notifyWhenFocused: false,
      documentHasFocus: true,
      forceOs: true,
    }),
    true
  );
});

test('buildChimePattern returns playable notes for every active preset and empty for none', () => {
  assert.deepEqual(buildChimePattern('none', 'done'), []);
  for (const preset of ['glass', 'marimba', 'ping', 'radar'] as const) {
    const doneNotes = buildChimePattern(preset, 'done');
    const attnNotes = buildChimePattern(preset, 'attention');
    assert.ok(doneNotes.length > 0, `${preset} done pattern should have notes`);
    assert.ok(attnNotes.length > 0, `${preset} attention pattern should have notes`);
  }
  // Attention glass pattern adds a 3rd resolving harmonic compared to normal 2-note done chime
  assert.equal(buildChimePattern('glass', 'done').length, 2);
  assert.equal(buildChimePattern('glass', 'attention').length, 3);
});

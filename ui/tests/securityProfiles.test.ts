import assert from 'node:assert/strict';
import test from 'node:test';

import {
  DEFAULT_SECURITY_PROFILE,
  SECURITY_PROFILES,
  securityProfile,
  securityProfileFromSession,
} from '../src/utils/securityProfiles.ts';

/**
 * The Isolated / Guarded / Spicy profiles are a renaming of the daemon's `permission_mode`, so
 * these pin the MAPPING rather than the labels. Getting one wrong silently changes how much a
 * session is allowed to do, which no amount of correct UI copy would reveal.
 */

test('each profile maps to the permission mode the daemon understands', () => {
  assert.equal(securityProfile('isolated').permissionMode, 'default');
  assert.equal(securityProfile('guarded').permissionMode, 'auto');
  assert.equal(securityProfile('spicy').permissionMode, 'yolo');
});

test('the default profile is the strictest, so renaming did not loosen anything', () => {
  // Before the rename, new sessions used permission_mode 'default'. The default profile must
  // still resolve to exactly that, or every new session silently gains permissions.
  assert.equal(DEFAULT_SECURITY_PROFILE, 'isolated');
  assert.equal(securityProfile(DEFAULT_SECURITY_PROFILE).permissionMode, 'default');
});

test('only Spicy skips the prompts', () => {
  const unrestricted = SECURITY_PROFILES.filter((p) => p.permissionMode === 'yolo');
  assert.deepEqual(unrestricted.map((p) => p.id), ['spicy']);
});

test('a stored session resolves back to the profile it was started with', () => {
  assert.equal(securityProfileFromSession({ permission_mode: 'default' }).id, 'isolated');
  assert.equal(securityProfileFromSession({ permission_mode: 'auto' }).id, 'guarded');
  assert.equal(securityProfileFromSession({ permission_mode: 'yolo' }).id, 'spicy');
});

test('the legacy yolo flag still reads as Spicy even without a permission mode', () => {
  // Older sessions carry `yolo: true` and no `permission_mode`; showing them as Isolated would
  // claim a sandbox they do not have.
  assert.equal(securityProfileFromSession({ yolo: true }).id, 'spicy');
  assert.equal(securityProfileFromSession({ yolo: true, permission_mode: 'default' }).id, 'spicy');
});

test('plan mode reads as Guarded rather than falling through to the default', () => {
  // `plan` is a real daemon mode with no profile of its own; Guarded is the closest behaviour
  // and, crucially, is not stricter than it actually is.
  assert.equal(securityProfileFromSession({ permission_mode: 'plan' }).id, 'guarded');
});

test('an unknown or missing mode falls back to the default profile, never to Spicy', () => {
  for (const mode of [undefined, null, '', 'something-new']) {
    const resolved = securityProfileFromSession({ permission_mode: mode as string | null });
    assert.equal(resolved.id, DEFAULT_SECURITY_PROFILE);
    assert.notEqual(resolved.permissionMode, 'yolo', 'a fallback must never be unrestricted');
  }
});

test('mode matching is case-insensitive and tolerates padding', () => {
  assert.equal(securityProfileFromSession({ permission_mode: '  YOLO ' }).id, 'spicy');
  assert.equal(securityProfileFromSession({ permission_mode: 'Auto' }).id, 'guarded');
});

test('only Isolated claims to need a sandbox', () => {
  // Drives the warning shown when Isolated is paired with a shared host that cannot sandbox it.
  const needing = SECURITY_PROFILES.filter((p) => p.needsSandbox).map((p) => p.id);
  assert.deepEqual(needing, ['isolated']);
});

test('the three profiles are presented in increasing permissiveness', () => {
  assert.deepEqual(SECURITY_PROFILES.map((p) => p.id), ['isolated', 'guarded', 'spicy']);
  assert.deepEqual(SECURITY_PROFILES.map((p) => p.index), ['01', '02', '03']);
});

test('securityProfile is total — an unknown id still returns a usable profile', () => {
  const resolved = securityProfile('nonsense' as never);
  assert.ok(resolved.permissionMode);
  assert.notEqual(resolved.permissionMode, 'yolo');
});

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  accountsLinkedElsewhere,
  linkedElsewhereHeadline,
  needsSignInOnThisDevice,
  type LinkedAccountCandidate,
} from '../src/utils/linkedAccounts.ts';

function intg(over: Partial<LinkedAccountCandidate>): LinkedAccountCandidate {
  return {
    id: 'int_x',
    name: 'X',
    provider: 'anthropic',
    auth_method: 'cli_oauth',
    status: 'disconnected',
    account_label: null,
    last_verified_at: null,
    metadata: {},
    ...over,
  };
}

test('a synced account with a label that is not connected here needs sign-in', () => {
  assert.equal(needsSignInOnThisDevice(intg({ account_label: '@AOS-Alex' })), true);
});

test('a synced account verified elsewhere (no label) needs sign-in', () => {
  assert.equal(needsSignInOnThisDevice(intg({ last_verified_at: '2026-12-04T21:34:48Z' })), true);
});

test('built-in placeholders that were never used are not counted', () => {
  assert.equal(needsSignInOnThisDevice(intg({})), false);
});

test('connected or in-progress accounts do not need sign-in', () => {
  assert.equal(needsSignInOnThisDevice(intg({ account_label: 'a', status: 'connected' })), false);
  assert.equal(needsSignInOnThisDevice(intg({ account_label: 'a', status: 'logging_in' })), false);
});

test('vault-backed accounts resolve on any device and are not counted', () => {
  assert.equal(
    needsSignInOnThisDevice(intg({ account_label: 'a', metadata: { external_secret_ref: 'bws://abc' } })),
    false
  );
});

test('accounts whose login expired on this device are reported separately', () => {
  assert.equal(
    needsSignInOnThisDevice(intg({ account_label: 'a', metadata: { auth_expired: 'true' } })),
    false
  );
});

test('accountsLinkedElsewhere filters and sorts by name', () => {
  const out = accountsLinkedElsewhere([
    intg({ id: '3', name: 'GitLab', account_label: '@a' }),
    intg({ id: '1', name: 'Claude Code', account_label: 'me' }),
    intg({ id: '2', name: 'Gemini' }),
    intg({ id: '4', name: 'GitHub', account_label: '@b', status: 'connected' }),
  ]);
  assert.deepEqual(out.map((i) => i.id), ['1', '3']);
});

test('headline pluralises', () => {
  assert.equal(linkedElsewhereHeadline(1), '1 account was linked on another device');
  assert.equal(linkedElsewhereHeadline(3), '3 accounts were linked on another device');
});

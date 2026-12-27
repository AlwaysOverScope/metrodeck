import assert from 'node:assert/strict';
import { describe, it } from 'node:test';

import {
  accountInfraId,
  peerAccountsForGroup,
  sessionsForAccountMachine,
} from '../src/utils/accountSessionSync.ts';
import type { AgentSessionSpec, ProviderIntegration } from '../src/types/protocol.ts';

const agent = (runtime: string, infra_id: string | null) =>
  ({ runtime, infra_id }) as unknown as Pick<AgentSessionSpec, 'runtime' | 'infra_id'>;

const acc = (over: Partial<ProviderIntegration>) =>
  ({
    id: 'int_anthropic',
    name: 'Claude',
    provider: 'anthropic',
    status: 'connected',
    is_default: true,
    metadata: {},
    ...over,
  }) as unknown as ProviderIntegration;

describe('sync all sessions across machines', () => {
  const peers = new Set(['labhost-daemon']);
  const agents = [
    agent('claude', 'labhost-daemon'),
    agent('claude', 'labhost-daemon'),
    agent('claude', null),
    agent('agy', 'labhost-daemon'),
  ];

  it('counts only the sessions on the account machine', () => {
    // This machine's account: the two federated homelab sessions are not its to switch.
    assert.equal(sessionsForAccountMachine(agents, 'anthropic', [], null, peers), 1);
    assert.equal(sessionsForAccountMachine(agents, 'anthropic', [], 'labhost-daemon', peers), 2);
    assert.equal(sessionsForAccountMachine(agents, 'gemini', [], 'labhost-daemon', peers), 1);
  });

  it('treats a session on a non-peer infra as local', () => {
    const local = [agent('claude', 'some-vm')];
    assert.equal(sessionsForAccountMachine(local, 'anthropic', [], null, peers), 1);
  });

  it('tags peer accounts with their machine and skips signed-out ones', () => {
    const list = peerAccountsForGroup(
      {
        'labhost-daemon': [
          acc({}),
          acc({ id: 'int_anthropic_2', is_default: false }),
          acc({ id: 'int_anthropic_3', status: 'disconnected' }),
          acc({ id: 'int_gemini', provider: 'gemini' }),
        ],
      },
      'anthropic',
      () => 'labhost'
    );
    assert.deepEqual(list.map((a) => a.id), ['int_anthropic', 'int_anthropic_2']);
    assert.equal(list.every((a) => accountInfraId(a) === 'labhost-daemon'), true);
    assert.equal(list[0].metadata?.infra_name, 'labhost');
  });

  it('leaves out machines whose accounts are already listed', () => {
    const list = peerAccountsForGroup(
      { 'labhost-daemon': [acc({})] },
      'anthropic',
      (id) => id,
      new Set(['labhost-daemon'])
    );
    assert.deepEqual(list, []);
  });

  it('reads no machine for a local account', () => {
    assert.equal(accountInfraId(acc({})), null);
  });
});

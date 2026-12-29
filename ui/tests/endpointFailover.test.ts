import test from 'node:test';
import assert from 'node:assert/strict';
import {
  infraMatchesServerUrl,
  pickBestReachableAttachCandidate,
  selectAttachableInfras,
  selectMatchingSavedProfiles,
  type FailoverInfraLike,
} from '../src/utils/endpointFailover.ts';

const homelab: FailoverInfraLike = {
  id: 'homelab-5ee2ef81',
  mode: 'control_plane',
  endpoint: 'http://192.168.77.95:8430',
  endpoints: [
    { kind: 'lan', url: 'http://192.168.77.95:8430', priority: 10 },
    { kind: 'tailscale', url: 'http://labhost.tailabc123.ts.net:8430', priority: 20 },
    { kind: 'tailscale', url: 'http://100.86.10.5:8430', priority: 22 },
  ],
  metadata: {
    daemon_endpoint: 'http://labhost.tailabc123.ts.net:8420',
    daemon_endpoints:
      'http://labhost.tailabc123.ts.net:8420,http://100.86.10.5:8420,http://192.168.77.95:8420',
  },
};

const macbook: FailoverInfraLike = {
  id: 'host-devuser-mbp-01a267f3',
  mode: 'host_node',
  endpoint: 'http://100.86.10.7:8420',
  endpoints: [
    { kind: 'lan', url: 'http://192.168.77.189:8420', priority: 10 },
    { kind: 'tailscale', url: 'http://100.86.10.7:8420', priority: 20 },
  ],
};

test('infraMatchesServerUrl matches daemon_endpoints and same non-loopback host', () => {
  assert.equal(infraMatchesServerUrl(homelab, 'http://192.168.77.95:8420'), true);
  assert.equal(infraMatchesServerUrl(homelab, 'http://100.86.10.5:8420/'), true);
  assert.equal(infraMatchesServerUrl(homelab, 'http://labhost.tailabc123.ts.net:8420'), true);
  assert.equal(infraMatchesServerUrl(macbook, 'http://192.168.77.95:8420'), false);
  assert.equal(infraMatchesServerUrl(homelab, 'http://127.0.0.1:8420'), false);
});

test('selectAttachableInfras NEVER fails over from homelab onto a MacBook peer during a restart', () => {
  const attachable = selectAttachableInfras([macbook, homelab], 'http://192.168.77.95:8420');
  assert.deepEqual(
    attachable.map((i) => i.id),
    ['homelab-5ee2ef81']
  );

  // Even when homelab is temporarily offline and MacBook is online, pickBestReachableAttachCandidate
  // MUST NOT hijack settings.serverUrl onto MacBook!
  const probes = new Map([
    [
      macbook.id,
      { reachable: true, isDaemon: true, url: 'http://192.168.77.189:8420' },
    ],
    [
      homelab.id,
      { reachable: false, isDaemon: false, url: 'http://192.168.77.95:8420' },
    ],
  ]);
  assert.equal(pickBestReachableAttachCandidate(attachable, probes), null);

  // Same-machine failover (homelab LAN -> homelab Tailscale) STILL works seamlessly!
  const probesTailscale = new Map([
    [
      macbook.id,
      { reachable: true, isDaemon: true, url: 'http://192.168.77.189:8420' },
    ],
    [
      homelab.id,
      { reachable: true, isDaemon: true, url: 'http://100.86.10.5:8420' },
    ],
  ]);
  const winner = pickBestReachableAttachCandidate(attachable, probesTailscale);
  assert.equal(winner?.infra.id, 'homelab-5ee2ef81');
  assert.equal(winner?.race.url, 'http://100.86.10.5:8420');
});

test('selectAttachableInfras returns empty when configured remote server is not in bundle', () => {
  assert.deepEqual(
    selectAttachableInfras([macbook, homelab], 'http://10.99.0.5:8420'),
    []
  );
});

test('initial bootstrap from localhost/empty prefers control_plane deterministically over laptop host_node', () => {
  const attachable = selectAttachableInfras([macbook, homelab], 'http://127.0.0.1:8420');
  assert.deepEqual(
    attachable.map((i) => i.id),
    ['homelab-5ee2ef81', 'host-devuser-mbp-01a267f3']
  );

  // Both reachable: control_plane wins deterministically regardless of probe completion order
  const probes = new Map([
    [macbook.id, { reachable: true, isDaemon: true, url: 'http://192.168.77.189:8420' }],
    [homelab.id, { reachable: true, isDaemon: true, url: 'http://192.168.77.95:8420' }],
  ]);
  const winner = pickBestReachableAttachCandidate(attachable, probes);
  assert.equal(winner?.infra.id, 'homelab-5ee2ef81');
});

test('selectMatchingSavedProfiles only fails over within the same saved machine profile', () => {
  const profiles = [
    {
      url: 'http://192.168.77.189:8420',
      endpoints: [
        { url: 'http://192.168.77.189:8420' },
        { url: 'http://100.86.10.7:8420' },
      ],
    },
    {
      url: 'http://192.168.77.95:8420',
      endpoints: [
        { url: 'http://192.168.77.95:8420' },
        { url: 'http://100.86.10.5:8420' },
      ],
    },
  ];
  const matched = selectMatchingSavedProfiles(profiles, 'http://192.168.77.95:8420');
  assert.equal(matched.length, 1);
  assert.equal(matched[0].url, 'http://192.168.77.95:8420');

  // Empty/localhost initial bootstrap keeps all profiles
  assert.equal(selectMatchingSavedProfiles(profiles, 'http://127.0.0.1:8420').length, 2);
});

test('WEB-R8-M3: infraMatchesServerUrl and selectMatchingSavedProfiles reject different ports on the same hostname', () => {
  assert.equal(infraMatchesServerUrl(homelab, 'http://192.168.77.95:9999'), false);
  assert.equal(infraMatchesServerUrl(homelab, 'http://100.86.10.5:9000'), false);
  assert.equal(infraMatchesServerUrl(macbook, 'http://192.168.77.189:8421'), false);

  const profiles = [
    {
      url: 'http://192.168.77.95:8420',
      endpoints: [{ url: 'http://100.86.10.5:8420' }],
    },
  ];
  assert.equal(selectMatchingSavedProfiles(profiles, 'http://192.168.77.95:9999').length, 0);
  assert.equal(selectMatchingSavedProfiles(profiles, 'http://192.168.77.95:8420').length, 1);
});

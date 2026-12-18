import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildAutoCollabCandidates,
  computeAutoCollabCandidateSignature,
  electAutoCollabHub,
  type AutoCollabDeviceLike,
  type AutoCollabInfraLike,
} from '../src/utils/collabAutoPeer.ts';
import { buildCollabWsUrl } from '../src/utils/collabReconcile.ts';

test('two standalone PCs on the same account deterministically converge on the exact same hub', async () => {
  const syncedDevices: AutoCollabDeviceLike[] = [
    {
      client_id: 'dev-bbb',
      device_name: 'MacBook Pro',
      platform: 'desktop',
      collab_endpoints: ['http://100.64.0.2:8420', 'http://192.168.1.22:8420'],
    },
    {
      client_id: 'dev-aaa',
      device_name: 'Workstation',
      platform: 'desktop',
      collab_endpoints: ['https://workstation.tailnet.ts.net:8420', 'http://192.168.1.10:8420'],
    },
    {
      client_id: 'phone-1',
      device_name: 'Pixel',
      platform: 'android',
      collab_endpoints: ['http://100.64.0.99:8420'], // ignored for android
    },
  ];

  // View from Workstation (dev-aaa)
  const candsA = buildAutoCollabCandidates({
    managedInfras: [],
    syncedDevices,
    localInfra: { detected_urls: ['https://workstation.tailnet.ts.net:8420'] },
    selfClientId: 'dev-aaa',
  });
  // View from MacBook Pro (dev-bbb)
  const candsB = buildAutoCollabCandidates({
    managedInfras: [],
    syncedDevices,
    localInfra: { detected_urls: ['http://100.64.0.2:8420'] },
    selfClientId: 'dev-bbb',
  });

  // Both machines compute the exact same order regardless of input ordering!
  assert.deepEqual(
    candsA.map((c) => c.id),
    ['device:dev-aaa', 'device:dev-bbb']
  );
  assert.deepEqual(
    candsB.map((c) => c.id),
    ['device:dev-aaa', 'device:dev-bbb']
  );

  // Both online -> Workstation hosts locally, MacBook connects automatically to Workstation
  const elecA = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: candsA,
    probeDaemonUrl: async () => true,
  });
  const elecB = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: candsB,
    probeDaemonUrl: async (url) => url === 'https://workstation.tailnet.ts.net:8420',
  });

  assert.equal(elecA.source, 'elected_self');
  assert.equal(elecA.targetUrl, 'http://127.0.0.1:8420');
  assert.equal(elecB.source, 'auto_peer');
  assert.equal(elecB.targetUrl, 'https://workstation.tailnet.ts.net:8420');
  assert.equal(elecB.hubLabel, 'Workstation');

  // If Workstation goes to sleep -> MacBook fails over cleanly to hosting itself
  const elecBFailover = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: candsB,
    probeDaemonUrl: async () => false,
  });
  assert.equal(elecBFailover.source, 'elected_self');
  assert.equal(elecBFailover.targetUrl, 'http://127.0.0.1:8420');
});

test('asymmetric standalone: if only one PC exposes Tailscale/LAN, the other still discovers it automatically', async () => {
  const syncedDevices: AutoCollabDeviceLike[] = [
    {
      client_id: 'laptop-loopback-only',
      device_name: 'Travel Laptop',
      platform: 'desktop',
      collab_endpoints: [],
    },
    {
      client_id: 'home-desktop',
      device_name: 'Home Desktop',
      platform: 'desktop',
      collab_endpoints: ['http://100.64.1.5:8420'],
    },
  ];

  const candsLaptop = buildAutoCollabCandidates({
    managedInfras: [],
    syncedDevices,
    localInfra: { detected_urls: ['http://127.0.0.1:8420'] },
    selfClientId: 'laptop-loopback-only',
  });
  const candsDesktop = buildAutoCollabCandidates({
    managedInfras: [],
    syncedDevices,
    localInfra: { detected_urls: ['http://100.64.1.5:8420'] },
    selfClientId: 'home-desktop',
  });

  const laptopRes = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: candsLaptop,
    probeDaemonUrl: async (url) => url === 'http://100.64.1.5:8420',
  });
  const desktopRes = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: candsDesktop,
    probeDaemonUrl: async () => true,
  });

  assert.equal(desktopRes.source, 'elected_self');
  assert.equal(laptopRes.source, 'auto_peer');
  assert.equal(laptopRes.targetUrl, 'http://100.64.1.5:8420');
});

test('always-on Homelab control_plane outranks standalone PCs on both computers', async () => {
  const infras: AutoCollabInfraLike[] = [
    {
      id: 'homelab-1',
      name: 'Homelab',
      mode: 'control_plane',
      endpoint: 'https://homelab.tailnet.ts.net:8420',
      auth_mode: 'oidc',
    },
  ];
  const syncedDevices: AutoCollabDeviceLike[] = [
    {
      client_id: 'dev-aaa',
      device_name: 'Workstation',
      platform: 'desktop',
      collab_endpoints: ['http://100.64.0.1:8420'],
    },
  ];

  const cands = buildAutoCollabCandidates({
    managedInfras: infras,
    syncedDevices,
    localInfra: { detected_urls: ['http://100.64.0.1:8420'] },
    selfClientId: 'dev-aaa',
  });

  assert.equal(cands[0].id, 'infra:homelab-1');
  assert.equal(cands[0].tier, 0);

  const res = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: cands,
    probeDaemonUrl: async (url) => url === 'https://homelab.tailnet.ts.net:8420',
  });
  assert.equal(res.source, 'auto_peer');
  assert.equal(res.hubLabel, 'Homelab');
  assert.equal(res.targetUrl, 'https://homelab.tailnet.ts.net:8420');
});

test('already connected to a remote daemon skips probing and uses it directly', async () => {
  let probed = false;
  const res = await electAutoCollabHub({
    serverUrl: 'https://homelab.tailnet.ts.net:8420',
    candidates: [],
    probeDaemonUrl: async () => {
      probed = true;
      return true;
    },
  });
  assert.equal(probed, false);
  assert.equal(res.source, 'connected_daemon');
  assert.equal(res.targetUrl, 'https://homelab.tailnet.ts.net:8420');
});

test('buildCollabWsUrl supports auto mode with resolved peer URL and safe token attachment', () => {
  assert.equal(
    buildCollabWsUrl({
      mode: 'auto',
      serverUrl: 'http://127.0.0.1:8420',
      resolvedAutoUrl: 'https://workstation.tailnet.ts.net:8420',
      authToken: 'eyJ.google-id-token',
      attachToken: true,
    }),
    'wss://workstation.tailnet.ts.net:8420/api/v1/collab/ws?token=eyJ.google-id-token'
  );
});

test('Tier-0 Homelab control_plane derives companion :8420 daemon URLs from :8430 endpoints and deduplicates auto_hosted_peer', async () => {
  const infras: AutoCollabInfraLike[] = [
    {
      id: 'host-labhost-deadbeef',
      name: 'labhost',
      mode: 'host_node',
      endpoint: 'http://100.64.0.10:8420',
      endpoints: [
        { kind: 'tailscale', url: 'http://100.64.0.10:8420' },
        { kind: 'lan', url: 'http://192.168.1.50:8420' },
      ],
      metadata: { auto_hosted_peer: 'true' },
      auth_mode: 'oidc',
    },
    {
      id: 'homelab-5ee2ef81',
      name: 'Homelab',
      mode: 'control_plane',
      endpoint: 'http://100.64.0.10:8430',
      endpoints: [
        { kind: 'tailscale', url: 'http://100.64.0.10:8430' },
        { kind: 'lan', url: 'http://192.168.1.50:8430' },
      ],
      auth_mode: 'oidc',
    },
  ];

  const cands = buildAutoCollabCandidates({
    managedInfras: infras,
    syncedDevices: [],
    localInfra: { detected_urls: ['http://100.64.0.99:8420'] },
    selfClientId: 'mac-1',
  });

  // Homelab is Tier 0 with derived :8420 URLs ahead of :8430, and duplicate labhost is deduplicated!
  assert.equal(cands.length, 1);
  assert.equal(cands[0].id, 'infra:homelab-5ee2ef81');
  assert.equal(cands[0].tier, 0);
  assert.equal(cands[0].urls[0], 'http://100.64.0.10:8420');
  assert.ok(cands[0].urls.includes('http://192.168.1.50:8420'));

  // Probe returns false for :8430 (ae-infra) and true for :8420 (metrodeck-daemon) -> elects Homelab!
  const elected = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: cands,
    probeDaemonUrl: async (url) => url.endsWith(':8420'),
  });
  assert.equal(elected.source, 'auto_peer');
  assert.equal(elected.hubLabel, 'Homelab');
  assert.equal(elected.targetUrl, 'http://100.64.0.10:8420');
});

test('computeAutoCollabCandidateSignature ignores telemetry noise and changes only on topology edits', () => {
  const baseInfra: AutoCollabInfraLike = {
    id: 'homelab-5ee2ef81',
    name: 'Homelab',
    mode: 'host_node',
    endpoint: 'http://100.64.0.10:8430',
    endpoints: [{ kind: 'tailscale', url: 'http://100.64.0.10:8430' }],
    auth_mode: 'oidc',
  };
  const cands1 = buildAutoCollabCandidates({
    managedInfras: [baseInfra],
    syncedDevices: [],
    selfClientId: 'pc-1',
  });
  const cands2 = buildAutoCollabCandidates({
    managedInfras: [{ ...baseInfra, name: 'Homelab (renamed)' }],
    syncedDevices: [],
    selfClientId: 'pc-1',
  });
  const sig1 = computeAutoCollabCandidateSignature({
    serverUrl: 'http://127.0.0.1:8420',
    daemonRelayUrl: null,
    candidates: cands1,
  });
  const sig2 = computeAutoCollabCandidateSignature({
    serverUrl: 'http://127.0.0.1:8420/',
    daemonRelayUrl: '',
    candidates: cands2,
  });
  assert.equal(sig1, sig2);

  const cands3 = buildAutoCollabCandidates({
    managedInfras: [
      { ...baseInfra, endpoints: [{ kind: 'tailscale', url: 'http://100.64.0.99:8430' }], endpoint: 'http://100.64.0.99:8430' },
    ],
    syncedDevices: [],
    selfClientId: 'pc-1',
  });
  const sig3 = computeAutoCollabCandidateSignature({
    serverUrl: 'http://127.0.0.1:8420',
    daemonRelayUrl: null,
    candidates: cands3,
  });
  assert.notEqual(sig1, sig3);
});

test('explicit Homelab registered as host_node outranks standalone desktop PCs and derives :8420', async () => {
  const infras: AutoCollabInfraLike[] = [
    {
      id: 'host-my-pc-11223344',
      name: 'My Windows PC',
      mode: 'host_node',
      endpoint: 'http://100.64.0.50:8420',
      endpoints: [{ kind: 'tailscale', url: 'http://100.64.0.50:8420' }],
      metadata: { auto_hosted_peer: 'true' },
      auth_mode: 'oidc',
    },
    {
      id: 'homelab-5ee2ef81',
      name: 'Homelab',
      mode: 'host_node',
      endpoint: 'http://100.64.0.10:8430',
      endpoints: [{ kind: 'tailscale', url: 'http://100.64.0.10:8430' }],
      auth_mode: 'oidc',
    },
  ];

  const cands = buildAutoCollabCandidates({
    managedInfras: infras,
    syncedDevices: [],
    localInfra: {
      machine_infra_id: 'host-my-pc-11223344',
      detected_urls: ['http://100.64.0.50:8420'],
    },
    selfClientId: 'pc-1',
  });

  // Explicit Homelab (even with mode: 'host_node') MUST be Tier 0 ahead of self PC (Tier 1)
  assert.equal(cands[0].id, 'infra:homelab-5ee2ef81');
  assert.equal(cands[0].tier, 0);
  assert.equal(cands[0].urls[0], 'http://100.64.0.10:8420');
  assert.equal(cands[1].id, 'infra:host-my-pc-11223344');
  assert.equal(cands[1].tier, 1);

  const elected = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: cands,
    probeDaemonUrl: async (url) => url === 'http://100.64.0.10:8420',
  });
  assert.equal(elected.source, 'auto_peer');
  assert.equal(elected.hubLabel, 'Homelab');
  assert.equal(elected.targetUrl, 'http://100.64.0.10:8420');
});

test('computeAutoCollabCandidateSignature ignores telemetry noise and changes only on topology edits', () => {
  const baseInfra: AutoCollabInfraLike = {
    id: 'homelab-5ee2ef81',
    name: 'Homelab',
    mode: 'host_node',
    endpoint: 'http://100.64.0.10:8430',
    endpoints: [{ kind: 'tailscale', url: 'http://100.64.0.10:8430' }],
    auth_mode: 'oidc',
  };
  const cands1 = buildAutoCollabCandidates({
    managedInfras: [baseInfra],
    syncedDevices: [],
    selfClientId: 'pc-1',
  });
  const cands2 = buildAutoCollabCandidates({
    managedInfras: [{ ...baseInfra, name: 'Homelab (renamed)' }],
    syncedDevices: [],
    selfClientId: 'pc-1',
  });
  const sig1 = computeAutoCollabCandidateSignature({
    serverUrl: 'http://127.0.0.1:8420',
    daemonRelayUrl: null,
    candidates: cands1,
  });
  const sig2 = computeAutoCollabCandidateSignature({
    serverUrl: 'http://127.0.0.1:8420/',
    daemonRelayUrl: '',
    candidates: cands2,
  });
  assert.equal(sig1, sig2);

  const cands3 = buildAutoCollabCandidates({
    managedInfras: [
      { ...baseInfra, endpoints: [{ kind: 'tailscale', url: 'http://100.64.0.99:8430' }], endpoint: 'http://100.64.0.99:8430' },
    ],
    syncedDevices: [],
    selfClientId: 'pc-1',
  });
  const sig3 = computeAutoCollabCandidateSignature({
    serverUrl: 'http://127.0.0.1:8420',
    daemonRelayUrl: null,
    candidates: cands3,
  });
  assert.notEqual(sig1, sig3);
});

test('electAutoCollabHub exits early when top-priority URL responds without waiting on slow dead URLs', async () => {
  const cands = buildAutoCollabCandidates({
    managedInfras: [
      {
        id: 'homelab-1',
        name: 'Homelab',
        mode: 'control_plane',
        endpoint: 'https://homelab.tailnet.ts.net:8420',
        endpoints: [
          { kind: 'tailscale', url: 'https://homelab.tailnet.ts.net:8420' },
          { kind: 'lan', url: 'http://192.168.1.50:8420' },
        ],
      },
    ],
    syncedDevices: [],
    selfClientId: 'laptop-1',
  });

  const t0 = Date.now();
  const res = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: cands,
    probeDaemonUrl: async (url) => {
      if (url === 'https://homelab.tailnet.ts.net:8420') {
        return true;
      }
      // Simulate a dead LAN/bridge IP that takes 2.5s to time out
      await new Promise((r) => {
        const t = setTimeout(r, 2500);
        (t as unknown as { unref?: () => void }).unref?.();
      });
      return false;
    },
  });
  const elapsedMs = Date.now() - t0;

  assert.equal(res.source, 'auto_peer');
  assert.equal(res.targetUrl, 'https://homelab.tailnet.ts.net:8420');
  assert.ok(elapsedMs < 500, `expected early-exit race <500ms, took ${elapsedMs}ms`);
});

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  applyCoreRouteRanking,
  classifyCollabCandidateKind,
  electAutoCollabHub,
} from '../src/utils/collabAutoPeer.ts';

const homelab = {
  id: 'homelab',
  name: 'homelab',
  tier: 0 as const,
  isSelf: false,
  urls: ['http://192.168.77.95:8420', 'http://100.86.10.5:8420', 'http://labhost.tail.ts.net:8420'],
};
const ranked = [
  { url: 'http://labhost.tail.ts.net:8420', rank: 1, label: 'Tailscale', credential_safe: true },
  { url: 'http://100.86.10.5:8420', rank: 1, label: 'Tailscale', credential_safe: true },
  { url: 'http://192.168.77.95:8420', rank: 4, label: 'LAN', credential_safe: false },
];

test("Core's ranking decides the route order", () => {
  const [c] = applyCoreRouteRanking([homelab], ranked);
  assert.equal(c.urls.at(-1), 'http://192.168.77.95:8420', 'plaintext LAN last');
  assert.equal(c.urls[0], 'http://100.86.10.5:8420', 'equal ranks keep their original order');
});

test('election picks the mesh route even when LAN answers too, and says which network', async () => {
  const res = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: [homelab],
    probeDaemonUrl: async () => true,
    rankRoutes: async () => ranked,
  });
  assert.equal(res.targetUrl, 'http://100.86.10.5:8420');
  assert.equal(res.routeLabel, 'Tailscale');
});

test('an older Core without ranking keeps the local order', async () => {
  const res = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: [homelab],
    probeDaemonUrl: async () => true,
    rankRoutes: async () => null,
  });
  assert.equal(res.targetUrl, homelab.urls[0]);
  assert.equal(res.routeLabel, undefined);
});

test('UI-R7-H2: credential_safe=false plaintext LAN cannot abort or outrace slower encrypted Tailscale/HTTPS route', async () => {
  const mixed = {
    id: 'homelab-mixed',
    name: 'Homelab',
    tier: 0 as const,
    isSelf: false,
    urls: ['http://192.168.77.95:8420', 'http://100.86.10.5:8420'],
  };
  const rankedWithBadLanRank = [
    { url: 'http://192.168.77.95:8420', rank: 0, label: 'LAN', credential_safe: false },
    { url: 'http://100.86.10.5:8420', rank: 2, label: 'Tailscale', credential_safe: true },
  ];
  // Even if LAN had a numerically lower rank, credential_safe=true MUST sort first
  const [sorted] = applyCoreRouteRanking([mixed], rankedWithBadLanRank);
  assert.equal(sorted.urls[0], 'http://100.86.10.5:8420');
  assert.equal(sorted.urls[1], 'http://192.168.77.95:8420');

  // Even when LAN answers in 5ms and Tailscale takes 200ms (>120ms legacy fastFailover), Tailscale MUST win
  let lanProbed = false;
  const elected = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: [mixed],
    rankRoutes: async () => rankedWithBadLanRank,
    probeDaemonUrl: async (url) => {
      if (url.includes('192.168.77.95')) {
        lanProbed = true;
        return true;
      }
      await new Promise((r) => setTimeout(r, 180));
      return true;
    },
  });
  assert.equal(elected.targetUrl, 'http://100.86.10.5:8420');
  assert.equal(elected.credentialSafe, true);
  assert.equal(lanProbed, false, 'plaintext LAN must not even be raced while credential_safe route succeeds');
});

test('WEB-R8-M2: classifyCollabCandidateKind parses hostname strictly without substring spoofing', () => {
  assert.equal(classifyCollabCandidateKind('http://peer.tail123.ts.net:8420'), 'tailscale');
  assert.equal(classifyCollabCandidateKind('http://100.86.10.5:8420'), 'tailscale');
  assert.equal(classifyCollabCandidateKind('http://node.netbird.cloud:8420'), 'netbird');
  assert.equal(classifyCollabCandidateKind('https://deck.example.com'), 'public');

  // Substring spoofs in path/query/middle label must NOT classify as Tailscale or NetBird!
  assert.equal(classifyCollabCandidateKind('http://192.168.1.50:8420/.ts.net'), 'lan');
  assert.equal(classifyCollabCandidateKind('http://evil.example/.netbird.cloud'), 'lan');
  assert.equal(classifyCollabCandidateKind('http://evil.netbird.attacker.com:8420'), 'lan');
  assert.equal(classifyCollabCandidateKind('http://100.100.100.200:8420'), 'lan');
});

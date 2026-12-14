import test from 'node:test';
import assert from 'node:assert/strict';
import { applyCoreRouteRanking, electAutoCollabHub } from '../src/utils/collabAutoPeer.ts';

const homelab = {
  id: 'homelab',
  name: 'homelab',
  tier: 0 as const,
  isSelf: false,
  urls: ['http://192.168.50.95:8420', 'http://100.70.189.55:8420', 'http://sorrerserver.tail.ts.net:8420'],
};
const ranked = [
  { url: 'http://sorrerserver.tail.ts.net:8420', rank: 1, label: 'Tailscale', credential_safe: true },
  { url: 'http://100.70.189.55:8420', rank: 1, label: 'Tailscale', credential_safe: true },
  { url: 'http://192.168.50.95:8420', rank: 4, label: 'LAN', credential_safe: false },
];

test("Core's ranking decides the route order", () => {
  const [c] = applyCoreRouteRanking([homelab], ranked);
  assert.equal(c.urls.at(-1), 'http://192.168.50.95:8420', 'plaintext LAN last');
  assert.equal(c.urls[0], 'http://100.70.189.55:8420', 'equal ranks keep their original order');
});

test('election picks the mesh route even when LAN answers too, and says which network', async () => {
  const res = await electAutoCollabHub({
    serverUrl: 'http://127.0.0.1:8420',
    candidates: [homelab],
    probeDaemonUrl: async () => true,
    rankRoutes: async () => ranked,
  });
  assert.equal(res.targetUrl, 'http://100.70.189.55:8420');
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

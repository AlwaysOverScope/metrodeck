import assert from 'node:assert/strict';
import test from 'node:test';

import type { CollabActor } from '../src/types/protocol.ts';
import {
  buildCollabDeviceList,
  detectClientDeviceName,
  formatCollabHubHost,
} from '../src/utils/collabDevices.ts';

function makeActor(partial: Partial<CollabActor> & { client_id: string }): CollabActor {
  return {
    user_id: 'google:u1',
    display_name: 'Alex',
    email: 'alex@example.com',
    device_name: 'Desktop',
    platform: 'desktop',
    role: 'owner',
    ...partial,
  };
}

test('buildCollabDeviceList returns empty list and zero count when not connected', () => {
  const res = buildCollabDeviceList({
    peers: [makeActor({ client_id: 'pc-1', device_name: 'Windows PC' })],
    selfActor: makeActor({ client_id: 'pc-1', device_name: 'Windows PC' }),
    selfClientId: 'pc-1',
    connectionState: 'offline',
    connectedPeers: 2,
  });
  assert.deepEqual(res, { devices: [], totalCount: 0, otherCount: 0 });
});

test('buildCollabDeviceList sorts self first, then same-account devices, then teammates', () => {
  const pc = makeActor({
    client_id: 'pc-1',
    device_name: 'Windows PC',
    platform: 'desktop',
  });
  const mac = makeActor({
    client_id: 'mbp-2',
    device_name: 'Mac',
    platform: 'desktop',
  });
  const phone = makeActor({
    client_id: 'pixel-3',
    device_name: 'Pixel 9',
    platform: 'android',
  });
  const teammate = makeActor({
    user_id: 'google:u2',
    client_id: 'bob-4',
    display_name: 'Bob',
    email: 'bob@example.com',
    device_name: 'Linux PC',
    platform: 'web',
    role: 'editor',
  });

  const res = buildCollabDeviceList({
    peers: [teammate, phone, pc, mac, mac],
    selfActor: pc,
    selfClientId: 'pc-1',
    connectionState: 'connected',
    connectedPeers: 4,
  });

  assert.equal(res.totalCount, 4);
  assert.equal(res.otherCount, 3);
  assert.deepEqual(
    res.devices.map((d) => d.actor.client_id),
    ['pc-1', 'mbp-2', 'pixel-3', 'bob-4']
  );
  assert.equal(res.devices[0].isSelf, true);
  assert.equal(res.devices[1].isSameAccount, true);
  assert.equal(res.devices[2].platformKind, 'android');
  assert.equal(res.devices[3].isSameAccount, false);
  assert.equal(res.devices[3].platformLabel, 'Browser');
});

test('buildCollabDeviceList falls back to selfActor when connected to older daemon without Welcome.peers', () => {
  const self = makeActor({ client_id: 'pc-1', device_name: 'Windows PC' });
  const res = buildCollabDeviceList({
    peers: [],
    selfActor: self,
    selfClientId: 'pc-1',
    connectionState: 'connected',
    connectedPeers: 2,
  });
  assert.equal(res.totalCount, 2);
  assert.equal(res.otherCount, 1);
  assert.equal(res.devices.length, 1);
  assert.equal(res.devices[0].isSelf, true);
});

test('detectClientDeviceName uses Tailscale short host only for localhost daemons', () => {
  assert.equal(
    detectClientDeviceName({
      isLocalDaemon: true,
      tailscaleDnsName: 'sorrer-pc.tail1234.ts.net',
      userAgent: 'Mozilla/5.0 (Windows NT 10.0)',
      isAndroid: false,
      isTauri: true,
    }),
    'sorrer-pc'
  );

  // Remote Homelab daemon must NOT stamp its own hostname onto a Mac or Windows PC client
  assert.equal(
    detectClientDeviceName({
      isLocalDaemon: false,
      tailscaleDnsName: 'sorrerserver.tail1234.ts.net',
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)',
      isAndroid: false,
      isTauri: true,
    }),
    'Mac'
  );

  assert.equal(
    detectClientDeviceName({
      isLocalDaemon: false,
      tailscaleDnsName: 'sorrerserver.tail1234.ts.net',
      userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
      isAndroid: false,
      isTauri: true,
    }),
    'Windows PC'
  );
});

test('detectClientDeviceName formats Android manufacturer and model without duplicating prefix', () => {
  assert.equal(
    detectClientDeviceName({
      isLocalDaemon: false,
      androidManufacturer: 'Google',
      androidModel: 'Pixel 9',
      isAndroid: true,
      isTauri: false,
    }),
    'Google Pixel 9'
  );

  assert.equal(
    detectClientDeviceName({
      isLocalDaemon: false,
      androidManufacturer: 'Samsung',
      androidModel: 'Samsung Galaxy S24',
      isAndroid: true,
      isTauri: false,
    }),
    'Samsung Galaxy S24'
  );
});

test('formatCollabHubHost extracts host:port from ws/http URLs and handles invalid values', () => {
  assert.equal(formatCollabHubHost('ws://100.64.0.5:8420/api/v1/collab/ws'), '100.64.0.5:8420');
  assert.equal(formatCollabHubHost('https://homelab.ts.net/api/v1/collab/ws'), 'homelab.ts.net');
  assert.equal(formatCollabHubHost(''), null);
  assert.equal(formatCollabHubHost('not-a-url'), null);
});

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const src = fs.readFileSync(path.join(__dirname, '..', 'src/components/AeTmuxTerminal.vue'), 'utf8');

test('a remote session whose host does not answer waits and retries instead of using the local daemon', () => {
  // The connected daemon's /tmux/ws only attaches its own tmux sessions, so falling back to it for a
  // session on another machine always ends in "[tmux error] not found: agent session …".
  const resolve = src.slice(src.indexOf('async function resolveWsTargetForAgent'), src.indexOf('function connectPane'));
  assert.match(resolve, /if \(!resp\.ok\) \{[\s\S]*?throw new PeerUnavailableError\(hostName\);/, 'non-OK ensure must throw');
  // Remote terminals go through the connected daemon's relay, never straight at the host: the
  // desktop web view can be blocked from plaintext LAN/Tailscale WebSockets.
  assert.doesNotMatch(resolve, /baseUrl:\s*data\.peer_base_url/);
  assert.match(resolve, /catch \(err\) \{[\s\S]*?throw new PeerUnavailableError\(hostName\);/, 'ensure timeout/network failure must throw');
  assert.doesNotMatch(resolve, /Fall back to default daemon URL/);

  const connect = src.slice(src.indexOf('function connectPane'));
  assert.match(connect, /err instanceof PeerUnavailableError[\s\S]*?pane\.waitingOnHost = err\.hostName;[\s\S]*?connectPane\(pane, false\)/);
  assert.match(src, /const ENSURE_TIMEOUT_MS = 20000;/);
  assert.match(src, /Waiting for \$\{waitingHost\.value\} to answer/);
});

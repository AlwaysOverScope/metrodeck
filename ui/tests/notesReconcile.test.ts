import test from 'node:test';
import assert from 'node:assert/strict';
import {
  mergeCanvasBoardJson,
  mergeSpecFlowStateConflict,
  mergeTranscriptSnapshotForPersistence,
  threeWayMergeText,
  trimTranscriptSnapshotForPersistence,
  type TranscriptSnapshotShape,
} from '../src/utils/notesReconcile.ts';
import {
  isRawPrivateIpHttpUrl,
  raceInfraEndpoints,
} from '../src/services/endpointRace.ts';
import type { SpecFlowState } from '../src/types/specflow.ts';

test('trimTranscriptSnapshotForPersistence preserves pagination startIndex/hasMore when trimming', () => {
  const msgs = Array.from({ length: 240 }, (_, i) => ({
    id: `m-${i}`,
    role: i % 2 === 0 ? 'user' : 'assistant',
    text: `Message #${i}`,
  }));
  const snap: TranscriptSnapshotShape = {
    source: 'claude_jsonl',
    messages: msgs,
    fingerprint: 'fp-240',
    updatedAt: 1_700_000_000_000,
    totalCount: 340,
    startIndex: 100,
    hasMore: true,
  };

  const trimmed = trimTranscriptSnapshotForPersistence(snap, 180);
  assert.equal(trimmed.messages.length, 180);
  // Dropped 60 oldest from the 240-message window -> startIndex advances from 100 to 160
  assert.equal(trimmed.startIndex, 160);
  assert.equal(trimmed.totalCount, 340);
  assert.equal(trimmed.hasMore, true);
  assert.equal((trimmed.messages[0] as { id: string }).id, 'm-60');
  assert.equal((trimmed.messages[179] as { id: string }).id, 'm-239');
});

test('mergeTranscriptSnapshotForPersistence never shrinks a richer cached transcript during small prefetch', () => {
  const richMsgs = Array.from({ length: 120 }, (_, i) => ({
    id: `m-${i}`,
    role: i % 2 === 0 ? 'user' : 'assistant',
    text: `Turn ${i}`,
  }));
  const existing: TranscriptSnapshotShape = {
    source: 'agy_jsonl',
    messages: richMsgs,
    fingerprint: 'fp-120',
    updatedAt: 1000,
    totalCount: 200,
    startIndex: 80,
    hasMore: true,
  };

  // Prefetch returns only latest 10 turns (overlapping m-112..m-119 plus 2 brand-new turns m-120..m-121)
  const prefetch: TranscriptSnapshotShape = {
    source: 'agy_jsonl',
    messages: [
      ...richMsgs.slice(112),
      { id: 'm-120', role: 'user', text: 'Turn 120' },
      { id: 'm-121', role: 'assistant', text: 'Turn 121' },
    ],
    fingerprint: 'fp-10',
    updatedAt: 2000,
    totalCount: 202,
    startIndex: 192,
    hasMore: true,
  };

  const merged = mergeTranscriptSnapshotForPersistence(existing, prefetch);
  assert.equal(merged.messages.length, 122);
  assert.equal((merged.messages[0] as { id: string }).id, 'm-0');
  assert.equal((merged.messages[121] as { id: string }).id, 'm-121');
  assert.equal(merged.startIndex, 80);
  assert.equal(merged.totalCount, 202);
  assert.equal(merged.hasMore, true);
});

test('mergeTranscriptSnapshotForPersistence strips synthetic pending-ev-*/queued overlays and rejects disjoint gaps', () => {
  const existing: TranscriptSnapshotShape = {
    source: 'claude_jsonl',
    messages: [
      { id: 'm-10', role: 'user', text: 'hello' },
      { id: 'm-11', role: 'assistant', text: 'world' },
      { id: 'pending-ev-1', role: 'user', text: 'ghost overlay' },
      { id: 'q-1', role: 'user', text: 'queued overlay', queued: true },
    ],
    fingerprint: 'fp-1',
    updatedAt: 1000,
    totalCount: 12,
    startIndex: 10,
    hasMore: true,
  };
  const incomingContiguous: TranscriptSnapshotShape = {
    source: 'claude_jsonl',
    messages: [
      { id: 'm-11', role: 'assistant', text: 'world' },
      { id: 'm-12', role: 'user', text: 'next' },
      { id: 'pending-ev-2', role: 'user', text: 'new ghost' },
    ],
    fingerprint: 'fp-2',
    updatedAt: 2000,
    totalCount: 13,
    startIndex: 11,
    hasMore: true,
  };

  const merged = mergeTranscriptSnapshotForPersistence(existing, incomingContiguous);
  assert.deepEqual(
    (merged.messages as Array<{ id: string }>).map((m) => m.id),
    ['m-10', 'm-11', 'm-12']
  );
  assert.equal(merged.startIndex, 10);

  // Disjoint gap (startIndex 50 > prevEnd 12, no shared ID) replaces cleanly instead of stitching across gap
  const incomingDisjoint: TranscriptSnapshotShape = {
    source: 'claude_jsonl',
    messages: [
      { id: 'm-50', role: 'user', text: 'far later' },
      { id: 'm-51', role: 'assistant', text: 'reply' },
    ],
    fingerprint: 'fp-3',
    updatedAt: 3000,
    totalCount: 52,
    startIndex: 50,
    hasMore: true,
  };
  const disjoint = mergeTranscriptSnapshotForPersistence(existing, incomingDisjoint);
  assert.deepEqual(
    (disjoint.messages as Array<{ id: string }>).map((m) => m.id),
    ['m-50', 'm-51']
  );
  assert.equal(disjoint.startIndex, 50);
});

test('threeWayMergeText auto-merges disjoint edits and flags overlapping edits with conflict markers', () => {
  const base = ['# Spec', '- [ ] Step 1', '- [ ] Step 2', '- [ ] Step 3'].join('\n');
  const ours = ['# Spec', '- [x] Step 1', '- [ ] Step 2', '- [ ] Step 3'].join('\n');
  const theirs = ['# Spec', '- [ ] Step 1', '- [ ] Step 2', '- [x] Step 3'].join('\n');

  const clean = threeWayMergeText(base, ours, theirs);
  assert.equal(clean.hasConflict, false);
  assert.equal(
    clean.merged,
    ['# Spec', '- [x] Step 1', '- [ ] Step 2', '- [x] Step 3'].join('\n')
  );

  // Overlapping edits on line 2 must preserve both sides with conflict markers
  const theirsConflict = ['# Spec', '- [ ] Step 1 (agent updated)', '- [ ] Step 2', '- [ ] Step 3'].join('\n');
  const conflicted = threeWayMergeText(base, ours, theirsConflict);
  assert.equal(conflicted.hasConflict, true);
  assert.ok(conflicted.merged.includes('<<<<<<< Your edits'));
  assert.ok(conflicted.merged.includes('- [x] Step 1'));
  assert.ok(conflicted.merged.includes('- [ ] Step 1 (agent updated)'));
  assert.ok(conflicted.merged.includes('>>>>>>> Server'));
});

test('mergeCanvasBoardJson unions concurrent node, connector, and stroke edits by ID', () => {
  const base = JSON.stringify({
    version: 1,
    viewport: { x: 0, y: 0, zoom: 1 },
    nodes: [{ id: 'n1', type: 'sticky', x: 10, y: 10, w: 180, h: 120, text: 'Shared', color: 'amber' }],
    connectors: [],
    strokes: [],
  });
  const ours = JSON.stringify({
    version: 1,
    viewport: { x: 20, y: 30, zoom: 1.2 },
    nodes: [
      { id: 'n1', type: 'sticky', x: 10, y: 10, w: 180, h: 120, text: 'Shared', color: 'amber' },
      { id: 'n-phone', type: 'sticky', x: 250, y: 10, w: 180, h: 120, text: 'Added offline', color: 'sky' },
    ],
    connectors: [{ id: 'c-phone', fromId: 'n1', toId: 'n-phone' }],
    strokes: [],
  });
  const theirs = JSON.stringify({
    version: 1,
    viewport: { x: 0, y: 0, zoom: 1 },
    nodes: [
      { id: 'n1', type: 'sticky', x: 10, y: 10, w: 180, h: 120, text: 'Updated on desktop', color: 'amber' },
      { id: 'n-desktop', type: 'shape', x: 10, y: 200, w: 180, h: 90, text: 'Desktop node', color: 'emerald' },
    ],
    connectors: [],
    strokes: [{ id: 's-desktop', color: 'rose', width: 4, points: [[0, 0], [10, 10]] }],
  });

  const merged = mergeCanvasBoardJson(base, ours, theirs);
  assert.equal(merged.ok, true);
  const parsed = JSON.parse(merged.merged) as {
    nodes: Array<{ id: string; text: string }>;
    connectors: Array<{ id: string }>;
    strokes: Array<{ id: string }>;
    viewport: { x: number; y: number; zoom: number };
  };
  assert.equal(parsed.nodes.length, 3);
  assert.equal(parsed.nodes.find((n) => n.id === 'n1')?.text, 'Updated on desktop');
  assert.ok(parsed.nodes.some((n) => n.id === 'n-phone'));
  assert.ok(parsed.nodes.some((n) => n.id === 'n-desktop'));
  assert.equal(parsed.connectors.length, 1);
  assert.equal(parsed.strokes.length, 1);
  // Preserves local viewport so the user's pan/zoom doesn't jump
  assert.equal(parsed.viewport.zoom, 1.2);
});

test('mergeSpecFlowStateConflict unions concurrent comments, messages, and memory without dropping either', () => {
  const local: SpecFlowState = {
    version: 1,
    revision: 3,
    specs: {
      'Auth.md': {
        status: 'draft',
        archived: false,
        linked_agent_ids: ['ag-1'],
        last_explored_content: '',
        last_explored_at: null,
        last_explore_summary: null,
        comments: [
          {
            id: 'cm-1',
            spec_path: 'Auth.md',
            anchor_label: 'Tokens',
            quote_exact: null,
            line_hint: 5,
            agent_id: 'ag-1',
            agent_name: 'Claude',
            model: null,
            machine: null,
            resolved: false,
            needs_user: false,
            messages: [
              { id: 'msg-1', role: 'user', author: 'Phone', text: 'Offline note', at: '10:00' },
            ],
          },
        ],
        auto_updates: [],
        deterministic_tests: [],
      },
    },
    domain_memory: [
      { id: 'm1', domain: 'Mobile', files: 'app.ts', items: ['Cache transcripts'], updated_at: '10:00' },
    ],
    agent_meta: {},
    routing_prefs: {
      policy: 'auto',
      pinned_agent_id: null,
      explore_model: 'claude',
      build_model: 'claude',
      auto_explore_on_edit: false,
    },
  };

  const server: SpecFlowState = {
    ...local,
    revision: 5,
    specs: {
      'Auth.md': {
        ...local.specs['Auth.md'],
        status: 'ready_review',
        linked_agent_ids: ['ag-2'],
        comments: [
          {
            ...local.specs['Auth.md'].comments[0],
            messages: [
              { id: 'msg-2', role: 'agent', author: 'Claude', text: 'Agent reply', at: '10:02' },
            ],
          },
          {
            id: 'cm-2',
            spec_path: 'Auth.md',
            anchor_label: 'Sync',
            quote_exact: null,
            line_hint: 12,
            agent_id: 'ag-2',
            agent_name: 'Agy',
            model: null,
            machine: null,
            resolved: false,
            needs_user: true,
            messages: [
              { id: 'msg-3', role: 'agent', author: 'Agy', text: 'Need decision', at: '10:03' },
            ],
          },
        ],
      },
    },
    domain_memory: [
      { id: 'm2', domain: 'Mobile', files: 'storage.ts', items: ['Scope IDB by origin'], updated_at: '10:03' },
    ],
  };

  const merged = mergeSpecFlowStateConflict(local, server);
  assert.equal(merged.revision, 5);
  assert.equal(merged.specs['Auth.md'].comments.length, 2);
  const cm1 = merged.specs['Auth.md'].comments.find((c) => c.id === 'cm-1');
  assert.equal(cm1?.messages.length, 2);
  assert.ok(merged.specs['Auth.md'].linked_agent_ids.includes('ag-1'));
  assert.ok(merged.specs['Auth.md'].linked_agent_ids.includes('ag-2'));
  const mem = merged.domain_memory.find((m) => m.domain === 'Mobile');
  assert.deepEqual(mem?.items.sort(), ['Cache transcripts', 'Scope IDB by origin']);
});

test('isRawPrivateIpHttpUrl allows RFC1918 & Tailscale CGNAT HTTP IPs and blocks public/link-local/HTTPS', () => {
  assert.equal(isRawPrivateIpHttpUrl('http://192.168.1.42:8420'), true);
  assert.equal(isRawPrivateIpHttpUrl('http://10.0.0.5:8420'), true);
  assert.equal(isRawPrivateIpHttpUrl('http://172.20.1.9:8420'), true);
  assert.equal(isRawPrivateIpHttpUrl('http://100.88.12.34:8420'), true);
  assert.equal(isRawPrivateIpHttpUrl('http://[fd7a:115c:a1e0::1]:8420'), true);

  // Must reject HTTPS (WebView handles directly), hostnames, public IPs, and AWS metadata/link-local
  assert.equal(isRawPrivateIpHttpUrl('https://192.168.1.42:8420'), false);
  assert.equal(isRawPrivateIpHttpUrl('http://homelab.ts.net:8420'), false);
  assert.equal(isRawPrivateIpHttpUrl('http://8.8.8.8:8420'), false);
  assert.equal(isRawPrivateIpHttpUrl('http://169.254.169.254/latest/meta-data'), false);
  assert.equal(isRawPrivateIpHttpUrl('http://0.0.0.0:8420'), false);
});

test('raceInfraEndpoints with fastFailover quickly switches to live LAN IP when Tailscale route hangs', async () => {
  const origFetch = globalThis.fetch;
  try {
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('homelab.ts.net')) {
        // Simulate deadlocked Tailscale socket hanging until aborted
        return await new Promise<Response>((_, reject) => {
          const onAbort = () => reject(new DOMException('Aborted', 'AbortError'));
          if (init?.signal?.aborted) {
            onAbort();
            return;
          }
          init?.signal?.addEventListener('abort', onAbort, { once: true });
        });
      }
      if (url.includes('192.168.1.50')) {
        return new Response(JSON.stringify({ ok: true, service: 'metrodeck', latest_seq: 42 }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      throw new Error('unreachable');
    }) as typeof fetch;

    const t0 = Date.now();
    const res = await raceInfraEndpoints(
      [
        { kind: 'tailscale', url: 'http://homelab.ts.net:8420' },
        { kind: 'lan', url: 'http://192.168.1.50:8420' },
      ],
      undefined,
      3000,
      { preferTailscale: true, fastFailover: true }
    );
    const elapsed = Date.now() - t0;

    assert.equal(res.reachable, true);
    assert.equal(res.url, 'http://192.168.1.50:8420');
    assert.equal(res.kind, 'lan');
    assert.ok(
      elapsed < 1000,
      `fastFailover should switch to live LAN IP within ~120ms instead of stalling (${elapsed}ms)`
    );
  } finally {
    globalThis.fetch = origFetch;
  }
});

/**
 * Which canned response a mocked request gets.
 *
 * Kept pure and separate from the shim that installs it, so the routing can be tested without a
 * browser — and so the failure mode of an unmatched route is a decision rather than an accident.
 *
 * Unmatched routes deliberately return a **404 with a named body** rather than a plausible empty
 * success. A mock that quietly answers everything with `{}` produces a UI that looks like it
 * works and is wrong in ways nobody can see; one that 404s tells you exactly which endpoint still
 * needs a fixture, in the console, the moment you open the page.
 */

import {
  MOCK_AGENTS,
  MOCK_HOSTS,
  MOCK_NOW,
  MOCK_PROJECTS,
  MOCK_QUEUE,
  MOCK_TRANSCRIPT,
  MOCK_VERSION_INFO,
} from './fixtures.ts';

export interface MockResponse {
  status: number;
  body: unknown;
}

/** Strip origin and query so routes match on path alone. */
export function normalizeMockPath(rawUrl: string): string {
  let path = rawUrl;
  try {
    path = new URL(rawUrl, 'http://mock.local').pathname;
  } catch {
    path = rawUrl.split('?')[0] ?? rawUrl;
  }
  return path.replace(/\/+$/, '') || '/';
}

/** `/api/v1/agents/{id}/queue` → `['agents', '{id}', 'queue']` */
function segments(path: string): string[] {
  return path.replace(/^\/api\/v1\/?/, '').split('/').filter(Boolean);
}

const OK = (body: unknown): MockResponse => ({ status: 200, body });

export function routeMockRequest(method: string, rawUrl: string): MockResponse {
  const path = normalizeMockPath(rawUrl);
  const verb = method.toUpperCase();
  const seg = segments(path);

  if (path === '/healthz' || path === '/health') {
    return OK({ ok: true, service: 'metrodeck-daemon', ...MOCK_VERSION_INFO });
  }

  // Anything that changes state is accepted and discarded. The preview is for looking at the UI,
  // not for exercising round trips, and a write that appeared to persist and then vanished on
  // reload would be more confusing than one that plainly does nothing.
  if (verb !== 'GET' && verb !== 'HEAD') {
    return OK({ ok: true, mocked: true });
  }

  switch (seg[0]) {
    case 'projects':
      return OK({ ok: true, projects: MOCK_PROJECTS });
    case 'agents': {
      if (seg.length === 1) return OK({ ok: true, agents: MOCK_AGENTS });
      const sub = seg[2];
      if (!sub) return OK({ ok: true, agent: MOCK_AGENTS.find((a) => a.entity_id === seg[1]) });
      if (sub === 'transcript') {
        return OK({
          ok: true,
          source: 'claude_jsonl',
          messages: MOCK_TRANSCRIPT,
          total_count: MOCK_TRANSCRIPT.length,
          start_index: 0,
          has_more: false,
          status: MOCK_AGENTS.find((a) => a.entity_id === seg[1])?.status ?? 'idle',
        });
      }
      if (sub === 'queue') return OK({ ok: true, items: MOCK_QUEUE });
      if (sub === 'background') {
        return OK({ ok: true, agent_id: seg[1], shells: [], subagents: [], active_count: 0 });
      }
      return OK({ ok: true });
    }
    case 'hosts':
    case 'infra':
      return OK({ ok: true, hosts: MOCK_HOSTS, infra: MOCK_HOSTS });
    case 'entities':
      return OK({ ok: true, entities: [] });
    case 'events':
      return OK({ ok: true, events: [], latest_seq: 1 });
    case 'sync':
      return OK({ ok: true, acks: [], events: [], latest_seq: 1 });
    case 'approvals':
      return OK({ ok: true, approvals: [] });
    case 'integrations':
      return OK({ ok: true, integrations: [] });
    case 'notes':
      return OK({ ok: true, notes: [] });
    case 'usage':
      return OK({ ok: true, usage: [], totals: {} });
    case 'system':
      return OK({
        ok: true,
        version_info: MOCK_VERSION_INFO,
        last_check: { update_available: false, checked_at: MOCK_NOW.toISOString() },
        config: { channel: 'branch' },
      });
    default:
      // Named, not silent. This is what tells you a fixture is missing.
      return {
        status: 404,
        body: { ok: false, error: `No mock fixture for ${verb} ${path}`, mocked: true },
      };
  }
}

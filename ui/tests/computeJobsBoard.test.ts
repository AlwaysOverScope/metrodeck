import { test } from 'node:test';
import assert from 'node:assert/strict';
import type {
  ApprovalItem,
  ComputeCatalogEntry,
  ComputeJobRecord,
} from '../src/types/protocol.ts';
import {
  buildKanbanColumns,
  buildMachineLanes,
  classifyJobColumn,
  extractComputeApprovalMeta,
  formatDurationMs,
  formatJobElapsed,
  formatJobLimitsSummary,
  isMachinesSubRoute,
} from '../src/utils/computeJobsBoard.ts';

function makeJob(overrides: Partial<ComputeJobRecord>): ComputeJobRecord {
  return {
    job_id: 'cjob_1',
    infra_id: 'host-workstation',
    infra_name: 'WORKSTATION',
    access_tier: 'isolated_build',
    isolation_used: 'container',
    command: 'cargo test --workspace',
    status: 'running',
    stdout_tail: '',
    stderr_tail: '',
    artifacts_fetched: [],
    created_at: '2026-12-29T10:00:00Z',
    started_at: '2026-12-29T10:00:02Z',
    finished_at: null,
    duration_ms: null,
    ...overrides,
  };
}

function makeApproval(overrides: Partial<ApprovalItem>): ApprovalItem {
  return {
    id: 'apr_cmp_1',
    kind: 'compute_access',
    title: 'Allow isolated build on WORKSTATION',
    summary: 'Run cargo build on WORKSTATION',
    status: 'pending',
    requester_entity_id: 'agent-1',
    target: 'WORKSTATION',
    preview: {
      infra_id: 'host-workstation',
      infra_name: 'WORKSTATION',
      access_tier: 'isolated_build',
      isolation: 'container',
      reason: 'Compile release binary',
      ttl_seconds: 3600,
    },
    created_at: '2026-12-29T10:05:00Z',
    updated_at: '2026-12-29T10:05:00Z',
    ...overrides,
  };
}

function makeCatalogEntry(overrides: Partial<ComputeCatalogEntry>): ComputeCatalogEntry {
  return {
    infra_id: 'host-workstation',
    name: 'WORKSTATION',
    is_local: false,
    mode: 'host_node',
    health: 'healthy',
    compute_mode: 'active',
    kill_switch_engaged: false,
    accepting_jobs: true,
    availability_reason: 'active',
    owner_present: false,
    supported_isolations: ['container'],
    allow_isolated_builds: true,
    allow_direct_ssh: false,
    active_jobs: 0,
    max_concurrent_jobs: 2,
    max_cpu_pct: 75,
    authorized_tiers: ['isolated_build'],
    requires_approval_for_isolated: true,
    requires_approval_for_direct_ssh: true,
    recommendation_score: 90,
    tags: [],
    ssh_configured: false,
    ...overrides,
  };
}

test('classifyJobColumn maps statuses to running, queued, and finished', () => {
  assert.equal(classifyJobColumn('running'), 'running');
  assert.equal(classifyJobColumn('queued'), 'queued');
  assert.equal(classifyJobColumn('syncing'), 'queued');
  assert.equal(classifyJobColumn('succeeded'), 'finished');
  assert.equal(classifyJobColumn('failed'), 'finished');
  assert.equal(classifyJobColumn('timed_out'), 'finished');
  assert.equal(classifyJobColumn('killed_by_switch'), 'finished');
  assert.equal(classifyJobColumn('cancelled'), 'finished');
});

test('buildKanbanColumns left-sorts running FIFO, syncing ahead of queued FIFO, approvals FIFO, and finished newest-first', () => {
  const jobs: ComputeJobRecord[] = [
    makeJob({ job_id: 'run-newer', status: 'running', started_at: '2026-12-29T10:10:00Z' }),
    makeJob({ job_id: 'run-older', status: 'running', started_at: '2026-12-29T10:01:00Z' }),
    makeJob({ job_id: 'q-second', status: 'queued', created_at: '2026-12-29T10:12:00Z' }),
    makeJob({ job_id: 'q-first', status: 'queued', created_at: '2026-12-29T10:08:00Z' }),
    makeJob({ job_id: 'q-syncing', status: 'syncing', created_at: '2026-12-29T10:15:00Z' }),
    makeJob({ job_id: 'fin-older', status: 'succeeded', finished_at: '2026-12-29T09:00:00Z' }),
    makeJob({ job_id: 'fin-newer', status: 'failed', finished_at: '2026-12-29T10:20:00Z' }),
  ];

  const approvals: ApprovalItem[] = [
    makeApproval({ id: 'apr-later', created_at: '2026-12-29T10:09:00Z' }),
    makeApproval({ id: 'apr-earlier', created_at: '2026-12-29T10:02:00Z' }),
    makeApproval({ id: 'apr-approved', status: 'approved', created_at: '2026-12-29T10:00:00Z' }),
    makeApproval({ id: 'apr-other-kind', kind: 'user_question', created_at: '2026-12-29T10:00:00Z' }),
  ];

  const cols = buildKanbanColumns(jobs, approvals);
  assert.deepEqual(
    cols.running.map((j) => j.job_id),
    ['run-older', 'run-newer']
  );
  assert.deepEqual(
    cols.queued.map((j) => j.job_id),
    ['q-syncing', 'q-first', 'q-second']
  );
  assert.deepEqual(
    cols.needsApproval.map((a) => a.id),
    ['apr-earlier', 'apr-later']
  );
  assert.deepEqual(
    cols.finished.map((j) => j.job_id),
    ['fin-newer', 'fin-older']
  );
});

test('buildKanbanColumns filters by machineId and query across jobs and compute approvals', () => {
  const jobs = [
    makeJob({ job_id: 'j-mac', infra_id: 'host-mac', infra_name: 'MacBook', command: 'cargo clippy', status: 'running' }),
    makeJob({ job_id: 'j-pc', infra_id: 'host-workstation', infra_name: 'WORKSTATION', command: 'npm run build', status: 'queued' }),
  ];
  const approvals = [
    makeApproval({
      id: 'apr-mac',
      preview: { infra_id: 'host-mac', infra_name: 'MacBook', access_tier: 'isolated_build', reason: 'cargo clippy' },
    }),
    makeApproval({
      id: 'apr-pc',
      preview: { infra_id: 'host-workstation', infra_name: 'WORKSTATION', access_tier: 'direct_ssh', reason: 'npm run build' },
    }),
  ];

  const macCols = buildKanbanColumns(jobs, approvals, { machineId: 'host-mac' });
  assert.deepEqual(macCols.running.map((j) => j.job_id), ['j-mac']);
  assert.equal(macCols.queued.length, 0);
  assert.deepEqual(macCols.needsApproval.map((a) => a.id), ['apr-mac']);

  const queryCols = buildKanbanColumns(jobs, approvals, { query: 'npm' });
  assert.equal(queryCols.running.length, 0);
  assert.deepEqual(queryCols.queued.map((j) => j.job_id), ['j-pc']);
  assert.deepEqual(queryCols.needsApproval.map((a) => a.id), ['apr-pc']);
});

test('buildMachineLanes sorts busiest machines leftmost and preserves machines referenced only by jobs', () => {
  const catalog = [
    makeCatalogEntry({ infra_id: 'host-offline', name: 'Old Box', health: 'offline', accepting_jobs: false }),
    makeCatalogEntry({ infra_id: 'host-idle', name: 'Idle Mac', health: 'healthy', accepting_jobs: true }),
    makeCatalogEntry({ infra_id: 'host-queued', name: 'Queued PC', health: 'healthy', accepting_jobs: true }),
    makeCatalogEntry({ infra_id: 'host-running', name: 'Busy PC', health: 'healthy', active_jobs: 1, max_concurrent_jobs: 2 }),
  ];

  const jobs = [
    makeJob({ job_id: 'j1', infra_id: 'host-running', infra_name: 'Busy PC', status: 'running' }),
    makeJob({ job_id: 'j2', infra_id: 'host-queued', infra_name: 'Queued PC', status: 'queued' }),
    makeJob({ job_id: 'j3', infra_id: 'host-orphan', infra_name: 'Ephemeral Runner', status: 'running' }),
  ];

  const lanes = buildMachineLanes(catalog, jobs, []);
  // Busy PC & Ephemeral Runner both have 1 running job; Busy PC is healthy/available so comes before unknown orphan
  assert.deepEqual(
    lanes.map((l) => l.infraId),
    ['host-running', 'host-orphan', 'host-queued', 'host-idle', 'host-offline']
  );
  assert.equal(lanes[0].slotUtilizationPct, 50);
  assert.equal(lanes[4].availabilityLabel, 'Offline');
});

test('extractComputeApprovalMeta extracts tier, isolation, machine, and TTL cleanly', () => {
  const meta = extractComputeApprovalMeta(
    makeApproval({
      preview: {
        infra_id: 'host-mac',
        infra_name: 'Alices-MBP',
        access_tier: 'direct_ssh',
        isolation: 'direct_ssh',
        reason: 'Inspect Docker daemon',
        ttl_seconds: 1800,
      },
    })
  );
  assert.equal(meta.infraId, 'host-mac');
  assert.equal(meta.infraName, 'Alices-MBP');
  assert.equal(meta.tierLabel, 'Direct SSH');
  assert.equal(meta.isolationLabel, 'Direct SSH');
  assert.equal(meta.ttlSeconds, 1800);
});

test('formatJobElapsed, formatDurationMs, formatJobLimitsSummary, and isMachinesSubRoute', () => {
  assert.equal(formatDurationMs(45_000), '45s');
  assert.equal(formatDurationMs(125_000), '2m 05s');
  assert.equal(formatDurationMs(3_720_000), '1h 02m');

  const running = makeJob({
    status: 'running',
    started_at: '2026-12-29T10:00:00Z',
    effective_cpus: 8,
    effective_memory_mb: 16384,
    effective_disk_mb: 65536,
    priority: 'low',
    cache_volume: 'cargo-ore',
  });
  assert.equal(formatJobElapsed(running, Date.parse('2026-12-29T10:01:30Z')), '1m 30s');
  assert.deepEqual(formatJobLimitsSummary(running), [
    '8c',
    '16 GB RAM',
    '64 GB disk',
    'low priority',
    'cache:cargo-ore',
  ]);

  assert.equal(isMachinesSubRoute('/infra'), true);
  assert.equal(isMachinesSubRoute('/infra/jobs'), true);
  assert.equal(isMachinesSubRoute('/machines/jobs'), true);
  assert.equal(isMachinesSubRoute('/overview'), false);
});

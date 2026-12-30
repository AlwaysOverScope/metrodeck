import {
  formatKind,
  type ApprovalItem,
  type ComputeCatalogEntry,
  type ComputeIsolationMode,
  type ComputeJobRecord,
  type ComputeJobStatus,
} from '../types/protocol.ts';

export type ComputeBoardColumnKey = 'running' | 'queued' | 'needs_approval' | 'finished';

export type MachineAvailabilityTone = 'emerald' | 'cyan' | 'amber' | 'rose' | 'muted';

export interface ComputeApprovalCardMeta {
  infraId: string | null;
  infraName: string;
  accessTier: string;
  tierLabel: string;
  isolation: string;
  isolationLabel: string;
  reason: string;
  ttlSeconds: number | null;
  requester: string | null;
}

export interface ComputeKanbanColumns {
  running: ComputeJobRecord[];
  queued: ComputeJobRecord[];
  needsApproval: ApprovalItem[];
  finished: ComputeJobRecord[];
  totalFinished: number;
}

export interface MachineQueueLane {
  infraId: string;
  name: string;
  isLocal: boolean;
  health: string;
  computeMode: string;
  killSwitchEngaged: boolean;
  acceptingJobs: boolean;
  availabilityLabel: string;
  availabilityTone: MachineAvailabilityTone;
  availabilityReason: string;
  activeSlots: number;
  maxConcurrentJobs: number;
  jobPriority: number;
  slotUtilizationPct: number;
  cpuPct: number | null;
  memoryPct: number | null;
  memoryLabel: string | null;
  archOsLabel: string | null;
  runningJobs: ComputeJobRecord[];
  queuedJobs: ComputeJobRecord[];
  pendingApprovals: ApprovalItem[];
  finishedJobs: ComputeJobRecord[];
  entry: ComputeCatalogEntry | null;
}

const MACHINES_PATHS = new Set([
  '/infra',
  '/infra/jobs',
  '/machines',
  '/machines/jobs',
  '/stations',
  '/stations/jobs',
]);

export function isMachinesSubRoute(path: string): boolean {
  const normalized = path.replace(/\/+$/, '') || '/';
  return MACHINES_PATHS.has(normalized) || normalized.startsWith('/infra/');
}

export function classifyJobColumn(status: ComputeJobStatus): 'running' | 'queued' | 'finished' {
  if (status === 'running') return 'running';
  if (status === 'queued' || status === 'syncing') return 'queued';
  return 'finished';
}

export function isJobActiveStatus(status: ComputeJobStatus): boolean {
  return status === 'running' || status === 'queued' || status === 'syncing';
}

export function isComputeAccessApproval(item: ApprovalItem): boolean {
  return formatKind(item.kind) === 'compute_access';
}

function asRecord(val: unknown): Record<string, unknown> {
  if (val && typeof val === 'object' && !Array.isArray(val)) {
    return val as Record<string, unknown>;
  }
  return {};
}

function pickStr(...values: unknown[]): string {
  for (const v of values) {
    if (typeof v === 'string' && v.trim()) return v.trim();
  }
  return '';
}

function pickNum(...values: unknown[]): number | null {
  for (const v of values) {
    if (typeof v === 'number' && Number.isFinite(v)) return v;
  }
  return null;
}

export function formatIsolationLabel(mode: ComputeIsolationMode | string): string {
  switch (mode) {
    case 'vm':
      return 'Isolated VM';
    case 'container':
      return 'Container';
    case 'sandbox_dir':
      return 'Sandbox';
    case 'direct_ssh':
      return 'Direct SSH';
    default:
      return 'Auto Isolation';
  }
}

export function formatJobStatusLabel(status: ComputeJobStatus): string {
  switch (status) {
    case 'running':
      return 'Running';
    case 'syncing':
      return 'Syncing';
    case 'queued':
      return 'Queued';
    case 'succeeded':
      return 'Done';
    case 'failed':
      return 'Failed';
    case 'timed_out':
      return 'Timed Out';
    case 'killed_by_switch':
      return 'Cut Off';
    case 'cancelled':
      return 'Rejected';
  }
}

export function extractComputeApprovalMeta(item: ApprovalItem): ComputeApprovalCardMeta {
  const preview = asRecord(item.preview);
  const action = asRecord(item.on_approve_action);

  const infraId = pickStr(preview.infra_id, action.infra_id) || null;
  const infraName = pickStr(preview.infra_name, infraId, item.target, 'Operator Fleet');
  const accessTier = pickStr(preview.access_tier, action.access_tier, 'isolated_build');
  const isolation = pickStr(preview.isolation, action.isolation, 'auto');
  const reason = pickStr(preview.reason, item.summary, item.title);
  const ttlSeconds = pickNum(preview.ttl_seconds, action.ttl_seconds);
  const requester = pickStr(item.requester_entity_id, preview.requester_entity_id) || null;

  let tierLabel = 'Machine Catalog';
  if (accessTier === 'direct_ssh') tierLabel = 'Direct SSH';
  else if (accessTier === 'isolated_build') tierLabel = 'Isolated Build';
  else if (accessTier === 'container_engine_setup') tierLabel = 'Container Setup';

  return {
    infraId,
    infraName,
    accessTier,
    tierLabel,
    isolation,
    isolationLabel: formatIsolationLabel(isolation),
    reason,
    ttlSeconds,
    requester,
  };
}

function parseTimestampMs(iso: string | null | undefined): number {
  if (!iso) return 0;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : 0;
}

function matchesQuery(haystackParts: Array<string | null | undefined>, normalizedQuery: string): boolean {
  if (!normalizedQuery) return true;
  const joined = haystackParts
    .filter((s): s is string => typeof s === 'string' && s.length > 0)
    .join(' ')
    .toLowerCase();
  return joined.includes(normalizedQuery);
}

export function filterJobsByMachineAndQuery(
  jobs: ComputeJobRecord[],
  machineId: string | null,
  query = ''
): ComputeJobRecord[] {
  const q = query.trim().toLowerCase();
  return jobs.filter((job) => {
    if (machineId && job.infra_id !== machineId) return false;
    return matchesQuery(
      [
        job.job_id,
        job.infra_id,
        job.infra_name,
        job.command,
        job.requester_entity_id,
        job.isolation_used,
        job.container_runtime,
        job.status,
      ],
      q
    );
  });
}

export function filterApprovalsByMachineAndQuery(
  approvals: ApprovalItem[],
  machineId: string | null,
  query = ''
): ApprovalItem[] {
  const q = query.trim().toLowerCase();
  return approvals.filter((item) => {
    if (item.status !== 'pending' || !isComputeAccessApproval(item)) return false;
    const meta = extractComputeApprovalMeta(item);
    if (machineId && meta.infraId !== machineId) return false;
    return matchesQuery(
      [item.id, item.title, item.summary, meta.infraId, meta.infraName, meta.reason, meta.requester, meta.tierLabel],
      q
    );
  });
}

/**
 * Partition jobs and pending compute approvals into left-sorted Kanban columns:
 * 1. Running (oldest-started first: what is actively being chewed away)
 * 2. Queued (syncing first, then FIFO oldest-created first: what runs next)
 * 3. Needs Approval (FIFO oldest-created first: pending operator decisions)
 * 4. Finished (newest-finished first: recent outcomes)
 */
export function buildKanbanColumns(
  jobs: ComputeJobRecord[],
  approvals: ApprovalItem[],
  options?: {
    machineId?: string | null;
    query?: string;
    finishedLimit?: number;
  }
): ComputeKanbanColumns {
  const machineId = options?.machineId ?? null;
  const query = options?.query ?? '';
  const finishedLimit = options?.finishedLimit ?? 30;

  const filteredJobs = filterJobsByMachineAndQuery(jobs, machineId, query);
  const running: ComputeJobRecord[] = [];
  const queued: ComputeJobRecord[] = [];
  const finishedAll: ComputeJobRecord[] = [];

  for (const job of filteredJobs) {
    const col = classifyJobColumn(job.status);
    if (col === 'running') running.push(job);
    else if (col === 'queued') queued.push(job);
    else finishedAll.push(job);
  }

  // Left-sorted FIFO: oldest-started running job first.
  running.sort((a, b) => {
    const ta = parseTimestampMs(a.started_at || a.created_at);
    const tb = parseTimestampMs(b.started_at || b.created_at);
    if (ta !== tb) return ta - tb;
    return a.job_id.localeCompare(b.job_id);
  });

  // Syncing jobs are actively starting, so keep them at the head of Queued, then FIFO by created_at.
  queued.sort((a, b) => {
    const aSync = a.status === 'syncing' ? 0 : 1;
    const bSync = b.status === 'syncing' ? 0 : 1;
    if (aSync !== bSync) return aSync - bSync;
    const ta = parseTimestampMs(a.created_at);
    const tb = parseTimestampMs(b.created_at);
    if (ta !== tb) return ta - tb;
    return a.job_id.localeCompare(b.job_id);
  });

  // Finished: newest-finished first.
  finishedAll.sort((a, b) => {
    const ta = parseTimestampMs(a.finished_at || a.started_at || a.created_at);
    const tb = parseTimestampMs(b.finished_at || b.started_at || b.created_at);
    if (tb !== ta) return tb - ta;
    return a.job_id.localeCompare(b.job_id);
  });

  const needsApproval = filterApprovalsByMachineAndQuery(approvals, machineId, query).sort((a, b) => {
    const ta = parseTimestampMs(a.created_at);
    const tb = parseTimestampMs(b.created_at);
    if (ta !== tb) return ta - tb;
    return a.id.localeCompare(b.id);
  });

  return {
    running,
    queued,
    needsApproval,
    finished: finishedAll.slice(0, finishedLimit),
    totalFinished: finishedAll.length,
  };
}

export function resolveMachineAvailability(entry: ComputeCatalogEntry): {
  label: string;
  tone: MachineAvailabilityTone;
  sortRank: number;
} {
  if (entry.health === 'offline') {
    return { label: 'Offline', tone: 'muted', sortRank: 4 };
  }
  if (entry.kill_switch_engaged) {
    return { label: 'Cut Off', tone: 'rose', sortRank: 3 };
  }
  if (entry.compute_mode === 'paused') {
    return { label: 'Paused', tone: 'rose', sortRank: 3 };
  }
  if (entry.compute_mode === 'draining') {
    return { label: 'Draining', tone: 'amber', sortRank: 2 };
  }
  if (entry.compute_mode === 'idle_only') {
    return entry.owner_present
      ? { label: 'Owner Active', tone: 'amber', sortRank: 2 }
      : { label: 'When Away', tone: 'cyan', sortRank: 1 };
  }
  return entry.accepting_jobs
    ? { label: 'Available', tone: 'emerald', sortRank: 0 }
    : { label: 'Unavailable', tone: 'amber', sortRank: 2 };
}

/**
 * Build left-sorted machine lanes:
 * Machines actively chewing away on jobs or holding queued jobs / pending approvals sort
 * leftmost, followed by healthy available machines, then draining/away, then cut-off/offline.
 */
export function buildMachineLanes(
  catalog: ComputeCatalogEntry[],
  jobs: ComputeJobRecord[],
  approvals: ApprovalItem[],
  query = ''
): MachineQueueLane[] {
  const byId = new Map<string, ComputeCatalogEntry>();
  for (const entry of catalog) {
    byId.set(entry.infra_id, entry);
  }

  // Ensure any job or pending approval referencing a machine not in catalog still appears.
  const allMachineIds = new Set<string>(byId.keys());
  const fallbackNames = new Map<string, string>();
  for (const job of jobs) {
    allMachineIds.add(job.infra_id);
    if (job.infra_name && !fallbackNames.has(job.infra_id)) {
      fallbackNames.set(job.infra_id, job.infra_name);
    }
  }
  for (const apr of approvals) {
    if (apr.status !== 'pending' || !isComputeAccessApproval(apr)) continue;
    const meta = extractComputeApprovalMeta(apr);
    if (meta.infraId) {
      allMachineIds.add(meta.infraId);
      if (meta.infraName && !fallbackNames.has(meta.infraId)) {
        fallbackNames.set(meta.infraId, meta.infraName);
      }
    }
  }

  const lanes: Array<{ lane: MachineQueueLane; availRank: number }> = [];

  for (const infraId of allMachineIds) {
    const entry = byId.get(infraId) ?? null;
    const cols = buildKanbanColumns(jobs, approvals, {
      machineId: infraId,
      query,
      finishedLimit: 12,
    });

    const avail = entry
      ? resolveMachineAvailability(entry)
      : { label: 'Unknown', tone: 'muted' as MachineAvailabilityTone, sortRank: 5 };

    const activeSlots = Math.max(entry?.active_jobs ?? 0, cols.running.length);
    const maxConcurrentJobs = Math.max(entry?.max_concurrent_jobs ?? 1, 1);
    const slotUtilizationPct = Math.min(100, Math.round((activeSlots / maxConcurrentJobs) * 100));

    const tel = entry?.compute_telemetry ?? null;
    const cpuPct =
      typeof tel?.cpu_usage_pct === 'number' && Number.isFinite(tel.cpu_usage_pct)
        ? Math.round(tel.cpu_usage_pct)
        : null;
    let memoryPct: number | null = null;
    let memoryLabel: string | null = null;
    if (
      typeof tel?.memory_used_mb === 'number' &&
      typeof tel?.memory_total_mb === 'number' &&
      tel.memory_total_mb > 0
    ) {
      memoryPct = Math.min(100, Math.round((tel.memory_used_mb / tel.memory_total_mb) * 100));
      const usedGb = (tel.memory_used_mb / 1024).toFixed(1);
      const totalGb = (tel.memory_total_mb / 1024).toFixed(0);
      memoryLabel = `${usedGb} / ${totalGb} GB`;
    }

    const caps = entry?.capabilities ?? null;
    const archOsLabel = caps
      ? `${caps.os} · ${caps.arch}${caps.cpu_cores ? ` · ${caps.cpu_cores}c` : ''}`
      : null;

    lanes.push({
      availRank: avail.sortRank,
      lane: {
        infraId,
        name: entry?.name || fallbackNames.get(infraId) || infraId,
        isLocal: Boolean(entry?.is_local || infraId === 'local-pc'),
        health: entry?.health || 'unknown',
        computeMode: entry?.compute_mode || 'active',
        killSwitchEngaged: Boolean(entry?.kill_switch_engaged),
        acceptingJobs: Boolean(entry?.accepting_jobs),
        availabilityLabel: avail.label,
        availabilityTone: avail.tone,
        availabilityReason: entry?.availability_reason || '',
        activeSlots,
        maxConcurrentJobs,
        jobPriority: entry?.job_priority ?? 50,
        slotUtilizationPct,
        cpuPct,
        memoryPct,
        memoryLabel,
        archOsLabel,
        runningJobs: cols.running,
        queuedJobs: cols.queued,
        pendingApprovals: cols.needsApproval,
        finishedJobs: cols.finished,
        entry,
      },
    });
  }

  lanes.sort((a, b) => {
    // 1. Running jobs leftmost
    if (b.lane.runningJobs.length !== a.lane.runningJobs.length) {
      return b.lane.runningJobs.length - a.lane.runningJobs.length;
    }
    // 2. Queued jobs next
    if (b.lane.queuedJobs.length !== a.lane.queuedJobs.length) {
      return b.lane.queuedJobs.length - a.lane.queuedJobs.length;
    }
    // 3. Pending approvals next
    if (b.lane.pendingApprovals.length !== a.lane.pendingApprovals.length) {
      return b.lane.pendingApprovals.length - a.lane.pendingApprovals.length;
    }
    // 4. Availability state (Available -> Away -> Draining -> Cut Off -> Offline)
    if (a.availRank !== b.availRank) {
      return a.availRank - b.availRank;
    }
    // 5. Higher operator-configured job routing priority leftmost
    if (b.lane.jobPriority !== a.lane.jobPriority) {
      return b.lane.jobPriority - a.lane.jobPriority;
    }
    // 6. Local machine ahead of ties, then alphabetical
    if (a.lane.isLocal !== b.lane.isLocal) {
      return a.lane.isLocal ? -1 : 1;
    }
    return a.lane.name.localeCompare(b.lane.name);
  });

  return lanes.map((item) => item.lane);
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return '0s';
  const totalSec = Math.floor(ms / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  if (mins < 60) return `${mins}m ${String(secs).padStart(2, '0')}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h ${String(remMins).padStart(2, '0')}m`;
}

export function formatJobElapsed(job: ComputeJobRecord, nowMs = Date.now()): string {
  if (typeof job.duration_ms === 'number' && Number.isFinite(job.duration_ms) && !isJobActiveStatus(job.status)) {
    return formatDurationMs(job.duration_ms);
  }
  const startIso = job.status === 'running' ? job.started_at || job.created_at : job.created_at;
  const startMs = parseTimestampMs(startIso);
  if (!startMs) return '0s';
  const endMs =
    !isJobActiveStatus(job.status) && job.finished_at
      ? parseTimestampMs(job.finished_at)
      : nowMs;
  return formatDurationMs(Math.max(0, endMs - startMs));
}

export function formatJobLimitsSummary(job: ComputeJobRecord): string[] {
  const pills: string[] = [];
  if (typeof job.effective_cpus === 'number' && Number.isFinite(job.effective_cpus) && job.effective_cpus > 0) {
    const cpuStr = Number.isInteger(job.effective_cpus)
      ? String(job.effective_cpus)
      : job.effective_cpus.toFixed(1);
    pills.push(`${cpuStr}c`);
  }
  if (
    typeof job.effective_memory_mb === 'number' &&
    Number.isFinite(job.effective_memory_mb) &&
    job.effective_memory_mb > 0
  ) {
    const gb = job.effective_memory_mb / 1024;
    const memStr = gb >= 1 ? `${Number.isInteger(gb) ? gb : gb.toFixed(1)} GB` : `${job.effective_memory_mb} MB`;
    pills.push(`${memStr} RAM`);
  }
  if (
    typeof job.effective_disk_mb === 'number' &&
    Number.isFinite(job.effective_disk_mb) &&
    job.effective_disk_mb > 0
  ) {
    const gb = job.effective_disk_mb / 1024;
    const diskStr = gb >= 1 ? `${Number.isInteger(gb) ? gb : gb.toFixed(1)} GB` : `${job.effective_disk_mb} MB`;
    pills.push(`${diskStr} disk`);
  }
  if (job.priority && job.priority !== 'normal') {
    pills.push(`${job.priority} priority`);
  }
  if (typeof job.timeout_secs === 'number' && Number.isFinite(job.timeout_secs) && job.timeout_secs > 0) {
    const mins = job.timeout_secs / 60;
    const limitStr =
      job.timeout_secs < 60
        ? `${job.timeout_secs}s`
        : Number.isInteger(mins)
          ? `${mins}m`
          : `${mins.toFixed(1)}m`;
    pills.push(`limit ${limitStr}`);
  }
  if (job.cache_volume) {
    pills.push(`cache:${job.cache_volume}`);
  }
  return pills;
}

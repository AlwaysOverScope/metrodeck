import type { ComputeTelemetry, DiskTelemetry } from '../types/protocol';

export interface DiskDisplayEntry {
  mountPoint: string;
  device: string | null;
  fsType: string | null;
  usedGb: number;
  totalGb: number;
  usedPct: number;
  readMbS: number | null;
  writeMbS: number | null;
  ioUtilPct: number | null;
  isDbDisk: boolean;
  stalling: boolean;
}

export interface MachineStallSummary {
  tone: 'amber' | 'rose';
  label: string;
  detail: string;
}

export function normalizeDiskList(
  telemetry: ComputeTelemetry | null | undefined
): DiskDisplayEntry[] {
  if (!telemetry) return [];
  const raw: DiskTelemetry[] =
    Array.isArray(telemetry.disks) && telemetry.disks.length > 0
      ? telemetry.disks
      : telemetry.disk_total_gb != null && telemetry.disk_total_gb > 0
        ? [
            {
              mount_point: '/',
              device: null,
              fs_type: null,
              used_gb: telemetry.disk_used_gb ?? 0,
              total_gb: telemetry.disk_total_gb,
              read_mb_s: null,
              write_mb_s: null,
              io_util_pct: null,
              is_db_disk: false,
            },
          ]
        : [];

  const entries: DiskDisplayEntry[] = raw
    .filter((d) => Number.isFinite(d.total_gb) && d.total_gb > 0)
    .map((d) => {
      const usedGb = Number.isFinite(d.used_gb) ? Math.max(0, d.used_gb) : 0;
      const usedPct = Math.min(100, Math.round((usedGb / d.total_gb) * 100));
      const ioUtilPct =
        d.io_util_pct != null && Number.isFinite(d.io_util_pct)
          ? Math.min(100, Math.max(0, Math.round(d.io_util_pct * 10) / 10))
          : null;
      return {
        mountPoint: d.mount_point || '/',
        device: d.device ?? null,
        fsType: d.fs_type ?? null,
        usedGb,
        totalGb: d.total_gb,
        usedPct,
        readMbS:
          d.read_mb_s != null && Number.isFinite(d.read_mb_s)
            ? Math.max(0, Math.round(d.read_mb_s * 10) / 10)
            : null,
        writeMbS:
          d.write_mb_s != null && Number.isFinite(d.write_mb_s)
            ? Math.max(0, Math.round(d.write_mb_s * 10) / 10)
            : null,
        ioUtilPct,
        isDbDisk: Boolean(d.is_db_disk),
        stalling: ioUtilPct != null && ioUtilPct >= 85,
      };
    });

  entries.sort((a, b) => {
    if (a.isDbDisk !== b.isDbDisk) return a.isDbDisk ? -1 : 1;
    const aRoot = a.mountPoint === '/' || a.mountPoint.toUpperCase() === 'C:\\';
    const bRoot = b.mountPoint === '/' || b.mountPoint.toUpperCase() === 'C:\\';
    if (aRoot !== bRoot) return aRoot ? -1 : 1;
    return a.mountPoint.localeCompare(b.mountPoint);
  });

  return entries;
}

export function formatLatencyMs(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms)) return '—';
  if (ms >= 1000) return `${(ms / 1000).toFixed(1)}s`;
  return `${Math.round(ms)}ms`;
}

export function formatDiskIoRate(
  readMbS: number | null | undefined,
  writeMbS: number | null | undefined
): string {
  const r = readMbS != null && Number.isFinite(readMbS) ? readMbS : 0;
  const w = writeMbS != null && Number.isFinite(writeMbS) ? writeMbS : 0;
  if (r < 0.05 && w < 0.05) return 'Idle';
  return `R ${r.toFixed(1)} · W ${w.toFixed(1)} MB/s`;
}

export function summarizeMachineStallHealth(
  telemetry: ComputeTelemetry | null | undefined
): MachineStallSummary | null {
  if (!telemetry) return null;
  const disks = normalizeDiskList(telemetry);
  const psi =
    telemetry.io_pressure_avg10_pct != null && Number.isFinite(telemetry.io_pressure_avg10_pct)
      ? telemetry.io_pressure_avg10_pct
      : null;
  const dbMs =
    telemetry.db_latency_ms != null && Number.isFinite(telemetry.db_latency_ms)
      ? telemetry.db_latency_ms
      : null;
  const lagMs =
    telemetry.event_loop_stall_ms != null && Number.isFinite(telemetry.event_loop_stall_ms)
      ? telemetry.event_loop_stall_ms
      : null;

  let tone: 'amber' | 'rose' | null = null;
  let primaryLabel: string | null = null;
  const details: string[] = [];

  const promote = (nextTone: 'amber' | 'rose', label: string) => {
    if (tone === null || (tone === 'amber' && nextTone === 'rose')) {
      tone = nextTone;
      primaryLabel = label;
    }
  };

  if (psi != null && psi >= 30) {
    promote('rose', 'Disk stalling');
    details.push(`I/O pressure ${Math.round(psi)}%`);
  } else if (psi != null && psi >= 15) {
    promote('amber', 'High disk I/O');
    details.push(`I/O pressure ${Math.round(psi)}%`);
  }

  for (const d of disks) {
    if (d.ioUtilPct != null && d.ioUtilPct >= 90) {
      promote(d.isDbDisk ? 'rose' : 'amber', d.isDbDisk ? 'DB disk stalling' : 'Disk stalling');
      details.push(`${d.mountPoint} ${Math.round(d.ioUtilPct)}% busy`);
    } else if (d.ioUtilPct != null && d.ioUtilPct >= 80) {
      promote('amber', 'High disk I/O');
      details.push(`${d.mountPoint} ${Math.round(d.ioUtilPct)}% busy`);
    }
  }

  if (dbMs != null && dbMs >= 1000) {
    promote('rose', 'DB stalling');
    details.push(`DB probe ${formatLatencyMs(dbMs)}`);
  } else if (dbMs != null && dbMs >= 250) {
    promote('amber', 'Slow DB I/O');
    details.push(`DB probe ${formatLatencyMs(dbMs)}`);
  }

  if (lagMs != null && lagMs >= 5000) {
    promote('rose', 'Daemon stalling');
    details.push(`event-loop lag ${formatLatencyMs(lagMs)}`);
  } else if (lagMs != null && lagMs >= 1500) {
    promote('amber', 'Daemon lag');
    details.push(`event-loop lag ${formatLatencyMs(lagMs)}`);
  }

  for (const d of disks) {
    if (d.usedPct >= 95) {
      promote('rose', `Disk ${d.usedPct}%`);
      details.push(`${d.mountPoint} ${d.usedPct}% full`);
    } else if (d.usedPct >= 90) {
      promote('amber', `Disk ${d.usedPct}%`);
      details.push(`${d.mountPoint} ${d.usedPct}% full`);
    }
  }

  if (!tone || !primaryLabel) return null;
  return {
    tone,
    label: primaryLabel,
    detail: details.join(' · '),
  };
}

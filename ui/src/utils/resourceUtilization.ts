import type { ComputeTelemetry, InfraSnapshot, ManagedInfraSpec, TelemetryHistoryPoint } from '../types/protocol';
import { extractComparableHost, extractMachineComparableHosts } from './cloudPeerMerge.ts';

export type UtilizationMetric = 'cpu' | 'memory';

export interface UtilizationPlotGeometry {
  linePath: string;
  areaPath: string;
  lastPoint: { x: number; y: number; value: number } | null;
  pointCount: number;
}

const DEFAULT_MAX_POINTS = 60;
const DEDUP_WINDOW_MS = 2500;

export function clampPct(val: number | null | undefined): number | null {
  if (val == null || !Number.isFinite(val)) return null;
  return Math.round(Math.max(0, Math.min(100, val)) * 10) / 10;
}

export function telemetryToHistoryPoint(
  telemetry: ComputeTelemetry | null | undefined,
  observedAt: string = new Date().toISOString()
): TelemetryHistoryPoint | null {
  if (!telemetry) return null;
  const cpu = clampPct(telemetry.cpu_usage_pct);
  const memPct =
    telemetry.memory_used_mb != null &&
    telemetry.memory_total_mb != null &&
    telemetry.memory_total_mb > 0
      ? clampPct((telemetry.memory_used_mb / telemetry.memory_total_mb) * 100)
      : null;
  const diskPct =
    telemetry.disk_used_gb != null &&
    telemetry.disk_total_gb != null &&
    telemetry.disk_total_gb > 0
      ? clampPct((telemetry.disk_used_gb / telemetry.disk_total_gb) * 100)
      : null;

  if (cpu == null && memPct == null && diskPct == null) return null;

  return {
    observed_at: observedAt,
    cpu_usage_pct: cpu,
    memory_pct: memPct,
    memory_used_mb: telemetry.memory_used_mb ?? null,
    memory_total_mb: telemetry.memory_total_mb ?? null,
    disk_pct: diskPct,
  };
}

/**
 * Merge daemon-supplied history points with client-accumulated samples, sorted oldest -> newest
 * and deduplicated within `DEDUP_WINDOW_MS` so refreshes never create overlapping spikes.
 */
export function mergeTelemetryHistory(
  existing: readonly TelemetryHistoryPoint[] | undefined,
  incoming: readonly TelemetryHistoryPoint[] | undefined,
  maxPoints: number = DEFAULT_MAX_POINTS
): TelemetryHistoryPoint[] {
  const combined: Array<{ ts: number; point: TelemetryHistoryPoint }> = [];
  for (const list of [existing ?? [], incoming ?? []]) {
    for (const p of list) {
      if (!p) continue;
      const parsed = Date.parse(p.observed_at);
      const ts = Number.isFinite(parsed) ? parsed : Date.now();
      combined.push({ ts, point: p });
    }
  }
  if (combined.length === 0) return [];
  combined.sort((a, b) => a.ts - b.ts);

  const merged: Array<{ ts: number; point: TelemetryHistoryPoint }> = [];
  for (const item of combined) {
    const prev = merged[merged.length - 1];
    if (prev && Math.abs(item.ts - prev.ts) <= DEDUP_WINDOW_MS) {
      merged[merged.length - 1] = item;
    } else {
      merged.push(item);
    }
  }

  const trimmed = merged.length > maxPoints ? merged.slice(-maxPoints) : merged;
  return trimmed.map((m) => m.point);
}

export function extractMetricValues(
  history: readonly TelemetryHistoryPoint[] | undefined,
  metric: UtilizationMetric
): number[] {
  if (!history || history.length === 0) return [];
  const out: number[] = [];
  for (const p of history) {
    const raw = metric === 'cpu' ? p.cpu_usage_pct : p.memory_pct;
    const clamped = clampPct(raw);
    if (clamped != null) out.push(clamped);
  }
  return out;
}

/**
 * Build crisp SVG polyline + area paths for 0..100% utilization values.
 * Even a single live reading renders a clean baseline + active dot so the graph is
 * immediately informative on page load rather than blank while waiting for multiple polls.
 */
export function buildUtilizationPaths(
  values: readonly number[],
  width: number,
  height: number,
  padTop: number = 8,
  padBottom: number = 6
): UtilizationPlotGeometry {
  if (values.length === 0 || width <= 0 || height <= 0) {
    return { linePath: '', areaPath: '', lastPoint: null, pointCount: 0 };
  }
  const usableH = Math.max(1, height - padTop - padBottom);
  const bottomY = height - padBottom;
  const yFor = (pct: number) => {
    const clamped = Math.max(0, Math.min(100, pct));
    return padTop + usableH * (1 - clamped / 100);
  };

  if (values.length === 1) {
    const v = values[0];
    const y = yFor(v);
    const linePath = `M0,${y.toFixed(1)} L${width.toFixed(1)},${y.toFixed(1)}`;
    const areaPath = `${linePath} L${width.toFixed(1)},${bottomY.toFixed(1)} L0,${bottomY.toFixed(1)} Z`;
    return {
      linePath,
      areaPath,
      lastPoint: { x: width, y, value: v },
      pointCount: 1,
    };
  }

  const step = width / (values.length - 1);
  const coords = values.map((v, i) => ({
    x: i * step,
    y: yFor(v),
    value: v,
  }));

  const linePath = coords
    .map((pt, i) => `${i === 0 ? 'M' : 'L'}${pt.x.toFixed(1)},${pt.y.toFixed(1)}`)
    .join(' ');
  const last = coords[coords.length - 1];
  const areaPath = `${linePath} L${last.x.toFixed(1)},${bottomY.toFixed(1)} L0,${bottomY.toFixed(1)} Z`;

  return {
    linePath,
    areaPath,
    lastPoint: last,
    pointCount: coords.length,
  };
}

/**
 * Filter standalone telemetry snapshots (`app.infraNodes`) so machines that already appear as
 * `ManagedInfraSpec` rows (like `homelab`) are never duplicated under "Monitored nodes".
 * Dedicated UPS/power snapshots without a matching managed machine remain visible.
 */
export function dedupeStandaloneInfraNodes(
  nodes: readonly InfraSnapshot[],
  managedInfras: readonly ManagedInfraSpec[],
  localInfraId?: string | null
): InfraSnapshot[] {
  const managedIds = new Set<string>();
  const managedNames = new Set<string>();
  const managedHosts = new Set<string>();
  if (localInfraId) managedIds.add(localInfraId);
  managedIds.add('local-pc');
  for (const inf of managedInfras) {
    managedIds.add(inf.id);
    if (inf.name.trim()) managedNames.add(inf.name.trim().toLowerCase());
    for (const h of extractMachineComparableHosts(inf)) managedHosts.add(h);
  }
  return nodes.filter((n) => {
    if (n.ups) return true;
    if (managedIds.has(n.node_id)) return false;
    const normName = n.name.trim().toLowerCase();
    if (normName && managedNames.has(normName)) return false;
    const extraEp =
      n.extra && typeof n.extra === 'object' && !Array.isArray(n.extra)
        ? (n.extra as Record<string, unknown>).endpoint
        : null;
    for (const candidate of [n.node_id, n.name, typeof extraEp === 'string' ? extraEp : '']) {
      const h = extractComparableHost(candidate);
      if (h && managedHosts.has(h)) return false;
    }
    return true;
  });
}

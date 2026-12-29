/** A machine's combined job budget as the daemon reports it; `null` means no combined limit. */
export interface HostJobBudget {
  cpus?: number | null;
  memory_mb?: number | null;
  disk_mb?: number | null;
}

/** What the jobs running on a machine have reserved between them. */
export interface HostJobBudgetUsage {
  jobs: number;
  cpus: number;
  memory_mb: number;
  disk_mb: number;
}

/** Read a settings field: blank means "no limit" (`null`); anything else must be a positive number. */
export function parseOptionalLimit(raw: string | number | null | undefined): number | null {
  if (raw == null) return null;
  const text = String(raw).trim();
  if (!text) return null;
  const n = Number(text);
  return Number.isFinite(n) && n > 0 ? n : null;
}

/** GiB typed into a field, as the MiB the daemon stores; blank stays blank. */
export function gibFieldToMib(raw: string | number | null | undefined): number | null {
  const gib = parseOptionalLimit(raw);
  return gib == null ? null : Math.round(gib * 1024);
}

/** MiB from the daemon, as GiB for a field; no limit shows as blank. */
export function mibToGibField(mib: number | null | undefined): string {
  if (mib == null) return '';
  const gib = mib / 1024;
  return Number.isInteger(gib) ? String(gib) : gib.toFixed(1);
}

function gib(mib: number): string {
  const v = mib / 1024;
  return v >= 10 || Number.isInteger(v) ? String(Math.round(v)) : v.toFixed(1);
}

/**
 * One line saying how much of the combined budget the running jobs use, for example
 * "2 builds running · 6 of 9 cores · 12 of 24 GiB memory". Empty when nothing is limited.
 */
export function describeBudgetUsage(
  budget: HostJobBudget | null | undefined,
  usage: HostJobBudgetUsage | null | undefined
): string {
  if (!budget) return '';
  const used = usage ?? { jobs: 0, cpus: 0, memory_mb: 0, disk_mb: 0 };
  const parts: string[] = [];
  if (budget.cpus != null) {
    const fmt = (n: number) => (Number.isInteger(n) ? String(n) : n.toFixed(1));
    parts.push(`${fmt(used.cpus)} of ${fmt(budget.cpus)} cores`);
  }
  if (budget.memory_mb != null) {
    parts.push(`${gib(used.memory_mb)} of ${gib(budget.memory_mb)} GiB memory`);
  }
  if (budget.disk_mb != null) {
    parts.push(`${gib(used.disk_mb)} of ${gib(budget.disk_mb)} GiB disk`);
  }
  if (parts.length === 0) return '';
  const running =
    used.jobs === 0 ? 'No builds running' : `${used.jobs} build${used.jobs === 1 ? '' : 's'} running`;
  return [running, ...parts].join(' · ');
}

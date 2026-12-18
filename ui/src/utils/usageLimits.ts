export interface UsageWindowLike {
  label?: string | null;
  window_minutes: number;
  used_pct: number;
  resets_at?: string | null;
}

export interface ApiSpendSegmentLike {
  spend_usd: number;
}

/**
 * Returns true when a usage limit bar has non-zero visible usage (rounds to >= 1%).
 * Unused / 0% bars are hidden to keep Limits & Spend compact and uncluttered.
 */
export function isUsageBarActive(usedPct: number): boolean {
  if (!Number.isFinite(usedPct)) return false;
  return Math.round(Math.max(0, usedPct)) > 0;
}

/** Filter limit windows to only those that have been used (> 0%). */
export function filterUsedLimitWindows<T extends { used_pct: number }>(
  windows: readonly T[]
): T[] {
  return windows.filter((w) => isUsageBarActive(w.used_pct));
}

/** Filter API spend segments to only providers with positive spend. */
export function filterUsedApiSpendSegments<T extends ApiSpendSegmentLike>(
  segments: readonly T[]
): T[] {
  return segments.filter((s) => Number.isFinite(s.spend_usd) && s.spend_usd > 0);
}

/** Concise inline label for a usage limit window (e.g. "5h", "7d", "3p 7d"). */
export function formatUsageWindowTag(win: Pick<UsageWindowLike, 'label' | 'window_minutes'>): string {
  const lbl = win.label?.trim();
  if (lbl) {
    const stripped = lbl.replace(/\s+(Session|Weekly)$/i, '').trim();
    if (stripped) return stripped;
  }
  if (win.window_minutes >= 1440) {
    return `${Math.max(1, Math.round(win.window_minutes / 1440))}d`;
  }
  return `${Math.max(1, Math.round(win.window_minutes / 60))}h`;
}

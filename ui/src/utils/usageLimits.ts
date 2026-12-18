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

export interface UsageSubscriptionLike {
  integration_id: string;
  name: string;
  provider: string | { custom: string };
  account_label?: string | null;
  plan_label?: string | null;
  session_window?: UsageWindowLike | null;
  weekly_window?: UsageWindowLike | null;
  windows?: readonly UsageWindowLike[];
  last_updated_at?: string | null;
}

export function normalizeUsageProviderKey(provider: string | { custom: string }): string {
  if (typeof provider === 'string') return provider.trim().toLowerCase();
  return (provider?.custom ?? 'custom').trim().toLowerCase();
}

/**
 * Normalize a provider account label so the same account across multiple hosts collapses cleanly
 * (e.g. `"alex@example.com (alex@example.com's Organization)"` -> `"alex@example.com"`).
 */
export function normalizeUsageAccountLabel(raw?: string | null): string | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) return null;
  const emailParen = trimmed.match(/^([^\s(]+@[^\s(]+)\s*\(.*\)$/);
  if (emailParen) {
    return emailParen[1].toLowerCase();
  }
  return trimmed.toLowerCase();
}

function stripPeerHostSuffix(name: string): string {
  return name.replace(/\s+\([^()]+\)$/, '').trim();
}

function subscriptionRichnessTuple(sub: UsageSubscriptionLike): [number, number, number, number] {
  const wins = sub.windows ?? [];
  const hasActivePct =
    wins.some((w) => isUsageBarActive(w.used_pct)) ||
    Boolean(sub.session_window && isUsageBarActive(sub.session_window.used_pct)) ||
    Boolean(sub.weekly_window && isUsageBarActive(sub.weekly_window.used_pct))
      ? 1
      : 0;
  const winCount =
    wins.length > 0
      ? wins.length
      : (sub.session_window ? 1 : 0) + (sub.weekly_window ? 1 : 0);
  const hasPlan = sub.plan_label?.trim() ? 1 : 0;
  const ts = sub.last_updated_at ? Date.parse(sub.last_updated_at) || 0 : 0;
  return [hasActivePct, winCount, hasPlan, ts];
}

function isRicherSubscription(a: UsageSubscriptionLike, b: UsageSubscriptionLike): boolean {
  const ta = subscriptionRichnessTuple(a);
  const tb = subscriptionRichnessTuple(b);
  for (let i = 0; i < ta.length; i++) {
    if (ta[i] !== tb[i]) return ta[i] > tb[i];
  }
  return false;
}

function addIdAliases(set: Set<string>, integrationId: string) {
  const clean = integrationId.trim();
  if (!clean) return;
  set.add(clean);
  const sepIdx = clean.indexOf('::');
  if (sepIdx > 0 && sepIdx + 2 < clean.length) {
    set.add(clean.slice(sepIdx + 2));
  }
}

export interface CollapsedUsageSubscription<T extends UsageSubscriptionLike> {
  item: T;
  providerKey: string;
  matchIds: Set<string>;
}

/**
 * Collapse duplicate subscription rows across local + remote hosts when they represent the exact
 * same provider and account, retaining the richest/freshest quota windows and collecting all
 * raw & peer-prefixed integration IDs as aliases so project-scoped filtering matches any host.
 */
export function collapseUsageSubscriptions<T extends UsageSubscriptionLike>(
  subs: readonly T[]
): Array<CollapsedUsageSubscription<T>> {
  const out: Array<CollapsedUsageSubscription<T> & { accountKey: string | null; collapsedCount: number }> = [];

  for (const sub of subs) {
    const providerKey = normalizeUsageProviderKey(sub.provider);
    const accountKey = normalizeUsageAccountLabel(sub.account_label);
    const existing = accountKey
      ? out.find((e) => e.providerKey === providerKey && e.accountKey === accountKey)
      : undefined;

    if (!existing) {
      const matchIds = new Set<string>();
      addIdAliases(matchIds, sub.integration_id);
      out.push({ item: sub, providerKey, matchIds, accountKey, collapsedCount: 1 });
      continue;
    }

    addIdAliases(existing.matchIds, sub.integration_id);
    existing.collapsedCount += 1;
    const preferIncoming = isRicherSubscription(sub, existing.item);
    const winner = preferIncoming ? sub : existing.item;
    const loser = preferIncoming ? existing.item : sub;
    const baseName =
      existing.collapsedCount > 1
        ? stripPeerHostSuffix(existing.item.name) || winner.name
        : winner.name;
    existing.item = {
      ...winner,
      integration_id: existing.item.integration_id,
      name: baseName,
      plan_label: winner.plan_label || loser.plan_label || null,
      account_label: winner.account_label || loser.account_label || null,
    };
  }

  return out.map(({ item, providerKey, matchIds }) => ({ item, providerKey, matchIds }));
}

/**
 * Filter collapsed subscriptions for a project-scoped sidebar: matches explicit local or remote
 * integration IDs (with or without `<infra_id>::` prefix) as well as active session providers
 * (so remote host / host-native sessions show their provider quotas automatically).
 */
export function filterProjectUsageSubscriptions<T extends UsageSubscriptionLike>(
  subs: readonly T[],
  opts: {
    projectScoped: boolean;
    filterIntegrationIds?: readonly string[];
    filterProviders?: readonly string[];
  }
): T[] {
  const collapsed = collapseUsageSubscriptions(subs);
  if (!opts.projectScoped) {
    return collapsed.map((e) => e.item);
  }
  const allowedIds = new Set<string>();
  for (const id of opts.filterIntegrationIds ?? []) {
    addIdAliases(allowedIds, id);
  }
  const allowedProviders = new Set(
    (opts.filterProviders ?? []).map((p) => p.trim().toLowerCase()).filter(Boolean)
  );
  if (allowedIds.size === 0 && allowedProviders.size === 0) {
    return [];
  }

  const matchedProvidersById = new Set<string>();
  const directMatches = new Set<number>();
  collapsed.forEach((entry, idx) => {
    for (const alias of entry.matchIds) {
      if (allowedIds.has(alias)) {
        directMatches.add(idx);
        matchedProvidersById.add(entry.providerKey);
        break;
      }
    }
  });

  return collapsed
    .filter((entry, idx) => {
      if (directMatches.has(idx)) return true;
      return allowedProviders.has(entry.providerKey) && !matchedProvidersById.has(entry.providerKey);
    })
    .map((e) => e.item);
}

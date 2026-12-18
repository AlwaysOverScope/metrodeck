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

export const USAGE_RECONCILE_GRACE_MS = 5 * 60_000;

export interface UsageSummaryResponseLike<
  TSub extends UsageSubscriptionLike = UsageSubscriptionLike,
  TApi extends UsageSubscriptionLike = UsageSubscriptionLike,
  TBar extends { total_spend_usd: number; segments: readonly ApiSpendSegmentLike[] } = {
    total_spend_usd: number;
    segments: readonly ApiSpendSegmentLike[];
  },
> {
  generated_at: string;
  subscriptions: TSub[];
  api_integrations: TApi[];
  api_cost_bar: TBar;
}

function isWindowActiveAt(win: UsageWindowLike | null | undefined, nowMs: number): boolean {
  if (!win) return false;
  if (!win.resets_at) return true;
  const resetMs = Date.parse(win.resets_at);
  return !Number.isFinite(resetMs) || resetMs > nowMs;
}

function subscriptionHasWindows(sub: UsageSubscriptionLike): boolean {
  return (
    (sub.windows?.length ?? 0) > 0 ||
    Boolean(sub.session_window) ||
    Boolean(sub.weekly_window)
  );
}

function retainUnexpiredWindows<T extends UsageSubscriptionLike>(prev: T, nowMs: number): Partial<T> | null {
  const activeWins = (prev.windows ?? []).filter((w) => isWindowActiveAt(w, nowMs));
  const sessionWin = isWindowActiveAt(prev.session_window, nowMs) ? prev.session_window : null;
  const weeklyWin = isWindowActiveAt(prev.weekly_window, nowMs) ? prev.weekly_window : null;
  if (activeWins.length === 0 && !sessionWin && !weeklyWin) {
    return null;
  }
  return {
    windows: activeWins,
    session_window: sessionWin,
    weekly_window: weeklyWin,
  } as unknown as Partial<T>;
}

function isEligibleForGraceRetention(
  integrationId: string,
  knownInfraIds?: ReadonlySet<string>,
  connectedLocalIntegrationIds?: ReadonlySet<string>
): boolean {
  const sepIdx = integrationId.indexOf('::');
  if (sepIdx > 0) {
    const infraId = integrationId.slice(0, sepIdx);
    return !knownInfraIds || knownInfraIds.size === 0 || knownInfraIds.has(infraId);
  }
  return (
    !connectedLocalIntegrationIds ||
    connectedLocalIntegrationIds.size === 0 ||
    connectedLocalIntegrationIds.has(integrationId)
  );
}

function subscriptionMatches(a: UsageSubscriptionLike, b: UsageSubscriptionLike): boolean {
  if (a.integration_id === b.integration_id) return true;
  const provA = normalizeUsageProviderKey(a.provider);
  const provB = normalizeUsageProviderKey(b.provider);
  if (provA !== provB) return false;
  const accA = normalizeUsageAccountLabel(a.account_label);
  const accB = normalizeUsageAccountLabel(b.account_label);
  return Boolean(accA && accB && accA === accB);
}

/**
 * Reconcile an incoming `UsageSummaryResponse` against the previously displayed summary so a
 * transient peer timeout, sleep/wake blip, or temporary live-probe hiccup never blanks out
 * Limits & Spend bars for minutes. Entries whose machine was deleted or whose local integration
 * was explicitly disconnected are never retained, and retention expires after `graceMs`.
 */
export function reconcileUsageSummary<
  TSub extends UsageSubscriptionLike,
  TApi extends UsageSubscriptionLike,
  TBar extends { total_spend_usd: number; segments: readonly ApiSpendSegmentLike[] },
  TResp extends UsageSummaryResponseLike<TSub, TApi, TBar>,
>(
  prev: TResp | null,
  next: TResp,
  opts?: {
    nowMs?: number;
    prevReceivedAtMs?: number;
    graceMs?: number;
    authoritative?: boolean;
    knownInfraIds?: ReadonlySet<string>;
    connectedLocalIntegrationIds?: ReadonlySet<string>;
  }
): TResp {
  if (!prev || opts?.authoritative) {
    return next;
  }
  const nowMs = opts?.nowMs ?? Date.now();
  const graceMs = opts?.graceMs ?? USAGE_RECONCILE_GRACE_MS;
  const prevAt =
    opts?.prevReceivedAtMs ?? (Date.parse(prev.generated_at) || 0);
  if (prevAt > 0 && nowMs - prevAt > graceMs) {
    return next;
  }

  const nextSubs: TSub[] = next.subscriptions.map((incoming) => {
    if (subscriptionHasWindows(incoming)) {
      return incoming;
    }
    const prevMatch = prev.subscriptions.find((p) => subscriptionMatches(p, incoming));
    if (!prevMatch) {
      return incoming;
    }
    const retained = retainUnexpiredWindows(prevMatch, nowMs);
    if (!retained) {
      return incoming;
    }
    return {
      ...incoming,
      ...retained,
      plan_label: incoming.plan_label || prevMatch.plan_label || null,
    };
  });

  for (const prevSub of prev.subscriptions) {
    if (nextSubs.some((s) => subscriptionMatches(s, prevSub))) {
      continue;
    }
    if (
      !isEligibleForGraceRetention(
        prevSub.integration_id,
        opts?.knownInfraIds,
        opts?.connectedLocalIntegrationIds
      )
    ) {
      continue;
    }
    const retained = retainUnexpiredWindows(prevSub, nowMs);
    if (retained) {
      nextSubs.push({
        ...prevSub,
        ...retained,
      });
    } else if (!subscriptionHasWindows(prevSub)) {
      nextSubs.push(prevSub);
    }
  }

  const shouldRetainApi =
    next.api_integrations.length === 0 &&
    next.api_cost_bar.total_spend_usd <= 0 &&
    prev.api_integrations.length > 0 &&
    prev.api_cost_bar.total_spend_usd > 0 &&
    prev.api_integrations.some((a) =>
      isEligibleForGraceRetention(
        a.integration_id,
        opts?.knownInfraIds,
        opts?.connectedLocalIntegrationIds
      )
    );

  return {
    ...next,
    subscriptions: nextSubs,
    api_integrations: shouldRetainApi ? prev.api_integrations : next.api_integrations,
    api_cost_bar: shouldRetainApi ? prev.api_cost_bar : next.api_cost_bar,
  };
}

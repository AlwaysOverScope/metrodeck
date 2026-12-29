//! Session Limits (Subscriptions) & Unified API Spend Tracking Engine.
//!
//! Combines three strictly isolated data sources (never reading the host OS user's personal `~/.claude`
//! or `~/.codex` directories):
//! 1. Durable SQLite `usage_records` captured automatically from agent turns and `/api/v1/usage/record`.
//! 2. Isolated profile log scanning inside `<credentials_dir>/<integration_id>/{claude,codex,agy,gemini}/`
//!    (including Claude Code JSONL `message.usage` / `costUSD` and Codex CLI `rate_limits` snapshots).
//! 3. Operator plan & budget settings persisted in SQLite `usage_settings` (e.g. Claude Pro / Max 5x /
//!    Max 20x, Codex Plus / Pro, Gemini AI Pro, monthly API budget cap, or manually synced % remaining).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration as StdDuration, Instant, SystemTime};

use metrodeck_protocol::{
    AiProviderKind, ApiCostBarSummary, ApiSpendSegment, BillingMode, IntegrationAuthMethod,
    IntegrationStatus, IntegrationUsageSummary, ProviderIntegration, RecordUsageRequest,
    UpdateUsageConfigRequest, UsageLimitWindow, UsageRecord, UsageSummaryResponse,
};
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::state::AppState;

const LIVE_QUOTA_TTL: StdDuration = StdDuration::from_secs(180);
const CLAUDE_LIVE_QUOTA_TTL: StdDuration = StdDuration::from_secs(300);
const LIVE_QUOTA_BACKOFF: StdDuration = StdDuration::from_secs(180);
const CLAUDE_429_MIN_BACKOFF: StdDuration = StdDuration::from_secs(600);
const DISK_CACHE_MAX_AGE_SECS: i64 = 24 * 3600;
const ANTIGRAVITY_QUOTA_UA: &str = "antigravity/99.0.0 linux/amd64";

enum LiveProbeOutcome {
    Ok(LiveQuotaProbe),
    RateLimited(StdDuration),
    Unavailable,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct ProbedWindow {
    label: String,
    window_minutes: u32,
    used_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resets_at: Option<DateTime<Utc>>,
    source: String,
    #[serde(default)]
    is_primary_session: bool,
    #[serde(default)]
    is_primary_weekly: bool,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct LiveQuotaProbe {
    #[serde(default)]
    windows: Vec<ProbedWindow>,
    #[serde(default)]
    plan_label: Option<String>,
    /// True when the provider's live quota API returned an authoritative response.
    /// Missing windows (e.g. Claude Max plans without a 5h bucket) stay absent instead of
    /// falling back to synthetic local token estimates.
    #[serde(default)]
    authoritative: bool,
    #[serde(default)]
    fetched_at_utc: Option<DateTime<Utc>>,
}

#[derive(Clone)]
struct CachedLiveProbe {
    fetched_at: Instant,
    backoff_until: Option<Instant>,
    probe: Option<LiveQuotaProbe>,
}

fn live_quota_cache() -> &'static Mutex<HashMap<String, CachedLiveProbe>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedLiveProbe>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const MAX_CONCURRENT_LIVE_QUOTA_PROBES: usize = 4;

fn live_quota_in_flight() -> &'static Mutex<HashMap<String, tokio::sync::watch::Receiver<bool>>> {
    static IN_FLIGHT: OnceLock<Mutex<HashMap<String, tokio::sync::watch::Receiver<bool>>>> =
        OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn disk_cache_path(profile_root: &Path) -> PathBuf {
    profile_root.join("live_quota_cache.json")
}

fn prune_expired_windows(mut probe: LiveQuotaProbe, now: DateTime<Utc>) -> Option<LiveQuotaProbe> {
    // If a cached window's reset timestamp has already passed, drop it so we never display stale usage from a prior period.
    probe
        .windows
        .retain(|w| w.resets_at.map(|r| r > now).unwrap_or(true));
    if probe.windows.is_empty() {
        return None;
    }
    Some(probe)
}

fn load_disk_live_probe(profile_root: &Path) -> Option<LiveQuotaProbe> {
    let raw = std::fs::read_to_string(disk_cache_path(profile_root)).ok()?;
    let probe: LiveQuotaProbe = serde_json::from_str(&raw).ok()?;
    if !probe.authoritative || probe.windows.is_empty() {
        return None;
    }
    let now = Utc::now();
    if let Some(ts) = probe.fetched_at_utc {
        if (now - ts).num_seconds() > DISK_CACHE_MAX_AGE_SECS {
            return None;
        }
    }
    prune_expired_windows(probe, now)
}

fn save_disk_live_probe(profile_root: &Path, probe: &LiveQuotaProbe) {
    if !probe.authoritative || probe.windows.is_empty() {
        return;
    }
    let path = disk_cache_path(profile_root);
    let tmp = path.with_extension("json.tmp");
    if let Ok(bytes) = serde_json::to_vec_pretty(probe) {
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn get_cached_live_probe(integration_id: &str, profile_root: &Path) -> Option<LiveQuotaProbe> {
    let now = Utc::now();
    if let Ok(mut m) = live_quota_cache().lock() {
        if let Some(entry) = m.get(integration_id) {
            if let Some(ref p) = entry.probe {
                return prune_expired_windows(p.clone(), now);
            }
        }
        // Hydrate from disk cache on cold start so restarts or 429s never revert to fake logs.
        if let Some(disk_probe) = load_disk_live_probe(profile_root) {
            m.insert(
                integration_id.to_string(),
                CachedLiveProbe {
                    fetched_at: Instant::now()
                        .checked_sub(LIVE_QUOTA_TTL)
                        .unwrap_or_else(Instant::now),
                    backoff_until: None,
                    probe: Some(disk_probe.clone()),
                },
            );
            return Some(disk_probe);
        }
    }
    None
}

fn should_skip_live_probe(
    integration_id: &str,
    provider: &AiProviderKind,
    force_refresh: bool,
) -> bool {
    let Ok(m) = live_quota_cache().lock() else {
        return false;
    };
    let Some(entry) = m.get(integration_id) else {
        return false;
    };
    let now = Instant::now();
    // Always respect active 429/error backoff unless explicitly forced AND past cooldown.
    if let Some(until) = entry.backoff_until {
        if now < until {
            if !force_refresh {
                return true;
            }
            let min_cooldown = if matches!(provider, AiProviderKind::Anthropic) {
                StdDuration::from_secs(60)
            } else {
                StdDuration::from_secs(15)
            };
            if entry.fetched_at.elapsed() < min_cooldown {
                return true;
            }
        }
    }
    let ttl = if matches!(provider, AiProviderKind::Anthropic) {
        CLAUDE_LIVE_QUOTA_TTL
    } else {
        LIVE_QUOTA_TTL
    };
    let has_active_windows = entry
        .probe
        .as_ref()
        .and_then(|p| prune_expired_windows(p.clone(), Utc::now()))
        .is_some();
    !force_refresh && has_active_windows && entry.fetched_at.elapsed() < ttl
}

fn store_live_probe_success(integration_id: &str, profile_root: &Path, probe: LiveQuotaProbe) {
    save_disk_live_probe(profile_root, &probe);
    if let Ok(mut m) = live_quota_cache().lock() {
        m.insert(
            integration_id.to_string(),
            CachedLiveProbe {
                fetched_at: Instant::now(),
                backoff_until: None,
                probe: Some(probe),
            },
        );
    }
}

fn record_live_probe_backoff(
    integration_id: &str,
    profile_root: &Path,
    backoff: StdDuration,
) {
    let disk_fallback = load_disk_live_probe(profile_root);
    if let Ok(mut m) = live_quota_cache().lock() {
        let prev_probe = m
            .get(integration_id)
            .and_then(|c| c.probe.clone())
            .or(disk_fallback);
        m.insert(
            integration_id.to_string(),
            CachedLiveProbe {
                fetched_at: Instant::now(),
                backoff_until: Some(Instant::now() + backoff),
                probe: prev_probe,
            },
        );
    }
}

async fn run_live_quota_probe_and_store(
    http: reqwest::Client,
    intg_id: String,
    provider: AiProviderKind,
    profile_root: PathBuf,
) {
    let outcome = match provider {
        AiProviderKind::Gemini => match probe_gemini_live_quota(&http, &profile_root).await {
            Some(p) => LiveProbeOutcome::Ok(p),
            None => LiveProbeOutcome::Unavailable,
        },
        AiProviderKind::Anthropic => probe_claude_live_quota(&http, &profile_root).await,
        _ => LiveProbeOutcome::Unavailable,
    };
    match outcome {
        LiveProbeOutcome::Ok(p) if p.authoritative && !p.windows.is_empty() => {
            store_live_probe_success(&intg_id, &profile_root, p);
        }
        LiveProbeOutcome::RateLimited(backoff) => {
            record_live_probe_backoff(&intg_id, &profile_root, backoff);
        }
        _ => {
            record_live_probe_backoff(&intg_id, &profile_root, LIVE_QUOTA_BACKOFF);
        }
    }
}

struct LiveQuotaInFlightGuard {
    key: String,
    tx: tokio::sync::watch::Sender<bool>,
}

impl Drop for LiveQuotaInFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = live_quota_in_flight().lock() {
            map.remove(&self.key);
        }
        let _ = self.tx.send(true);
    }
}

/// Acquire single-flight ownership for probing `integration_id`, or return a watch receiver
/// that resolves as soon as the already-running probe completes (PR242-R7-L2 coalescing).
fn acquire_live_quota_flight(
    integration_id: &str,
) -> Result<LiveQuotaInFlightGuard, tokio::sync::watch::Receiver<bool>> {
    let mut map = live_quota_in_flight()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(integration_id) {
        return Err(existing.clone());
    }
    let (tx, rx) = tokio::sync::watch::channel(false);
    map.insert(integration_id.to_string(), rx);
    Ok(LiveQuotaInFlightGuard {
        key: integration_id.to_string(),
        tx,
    })
}

/// Async entry point used by HTTP handlers: refreshes live provider quota APIs
/// (Gemini Antigravity Cloud Code Assist & Claude OAuth usage) with a 3-minute TTL,
/// 429 backoff, disk-backed fallback cache, single-flight coalescing across both cold
/// and `force_refresh` callers, and bounded concurrent probe fan-out.
pub async fn build_usage_summary_live(
    state: &AppState,
    force_refresh: bool,
) -> Result<UsageSummaryResponse, String> {
    use futures_util::StreamExt;

    let integrations = state.integrations.list()?;
    let client =
        crate::net_security::build_remote_http_client(StdDuration::from_secs(5)).ok();

    if let Some(http) = client {
        let mut owned_jobs = Vec::new();
        let mut wait_rxs = Vec::new();
        for intg in integrations {
            if intg.status != IntegrationStatus::Connected
                || billing_mode_for(&intg) != BillingMode::Subscription
            {
                continue;
            }
            if !matches!(
                intg.provider,
                AiProviderKind::Gemini | AiProviderKind::Anthropic
            ) {
                continue;
            }
            let profile_root = state.integrations.profile_dir(&intg.id);
            // Warm from disk cache before checking freshness
            let _ = get_cached_live_probe(&intg.id, &profile_root);
            if should_skip_live_probe(&intg.id, &intg.provider, force_refresh) {
                continue;
            }
            let http_clone = http.clone();
            let intg_id = intg.id.clone();
            let provider = intg.provider.clone();
            match acquire_live_quota_flight(&intg_id) {
                Ok(guard) => {
                    if !force_refresh {
                        tokio::spawn(async move {
                            let _guard = guard;
                            run_live_quota_probe_and_store(
                                http_clone,
                                intg_id,
                                provider,
                                profile_root,
                            )
                            .await;
                        });
                    } else {
                        owned_jobs.push((guard, http_clone, intg_id, provider, profile_root));
                    }
                }
                Err(rx) => {
                    // Another request is already probing this integration.
                    // Normal GET returns immediately; `force_refresh` awaits the in-flight probe
                    // instead of stampeding duplicate `agy` / OAuth requests.
                    if force_refresh {
                        wait_rxs.push(rx);
                    }
                }
            }
        }
        if !owned_jobs.is_empty() {
            futures_util::stream::iter(owned_jobs)
                .map(|(guard, http_clone, intg_id, provider, profile_root)| async move {
                    let _guard = guard;
                    run_live_quota_probe_and_store(http_clone, intg_id, provider, profile_root).await;
                })
                .buffer_unordered(MAX_CONCURRENT_LIVE_QUOTA_PROBES)
                .collect::<Vec<_>>()
                .await;
        }
        if !wait_rxs.is_empty() {
            let waiters = wait_rxs.into_iter().map(|mut rx| async move {
                let _ = tokio::time::timeout(
                    StdDuration::from_secs(10),
                    rx.wait_for(|done| *done),
                )
                .await;
            });
            futures_util::future::join_all(waiters).await;
        }
    }

    let state_bg = state.clone();
    tokio::task::spawn_blocking(move || build_usage_summary(&state_bg))
        .await
        .map_err(|e| format!("usage summary worker failed: {e}"))?
}

/// Record a token / cost usage event into the durable SQLite ledger.
pub fn record_usage(
    state: &AppState,
    req: RecordUsageRequest,
) -> Result<(UsageRecord, i64), String> {
    let integration = state.integrations.get(&req.integration_id)?;
    let billing_mode = billing_mode_for(&integration);
    let model = req
        .model
        .filter(|s| !s.trim().is_empty())
        .or_else(|| integration.default_model.clone());
    let cost_usd = req
        .cost_usd
        .filter(|c| c.is_finite() && *c >= 0.0)
        .unwrap_or_else(|| {
            estimate_cost_usd(
                &integration.provider,
                model.as_deref(),
                req.input_tokens,
                req.output_tokens,
                req.cache_read_tokens,
                req.cache_write_tokens,
            )
        });

    let record = UsageRecord {
        id: format!("usg_{}", Uuid::now_v7().simple()),
        integration_id: integration.id,
        provider: integration.provider,
        billing_mode,
        agent_id: req.agent_id,
        project_id: req.project_id,
        model,
        input_tokens: req.input_tokens,
        output_tokens: req.output_tokens,
        cache_read_tokens: req.cache_read_tokens,
        cache_write_tokens: req.cache_write_tokens,
        cost_usd,
        source: req
            .source
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "turn".into()),
        created_at: Utc::now(),
    };

    state
        .store
        .insert_usage_record(record)
        .map_err(|e| e.to_string())
}

/// Update global API monthly budget and/or per-integration subscription plan, limits, or manual sync.
pub fn update_usage_config(
    state: &AppState,
    req: UpdateUsageConfigRequest,
) -> Result<UsageSummaryResponse, String> {
    if let Some(budget) = req.monthly_api_budget_usd {
        if !budget.is_finite() || budget <= 0.0 {
            return Err("monthly_api_budget_usd must be a positive number".into());
        }
        state
            .store
            .set_monthly_api_budget_usd(budget)
            .map_err(|e| e.to_string())?;
    }

    if let Some(int_id) = req
        .integration_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = state.integrations.get(int_id)?;
        let mut cfg = state
            .store
            .get_integration_usage_config(int_id)
            .map_err(|e| e.to_string())?;

        if let Some(plan) = req.plan_label {
            let trimmed = plan.trim();
            cfg.plan_label = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(hours) = req.session_window_hours {
            cfg.session_window_hours = Some(hours.clamp(1, 168));
        }
        if let Some(toks) = req.session_limit_tokens {
            cfg.session_limit_tokens = Some(toks.max(10_000));
        }
        if let Some(toks) = req.weekly_limit_tokens {
            cfg.weekly_limit_tokens = Some(toks.max(50_000));
        }
        if let Some(b) = req.budget_usd {
            if b.is_finite() && b > 0.0 {
                cfg.budget_usd = Some(b);
            }
        }
        if req.clear_reported_override {
            cfg.reported_session_used_pct = None;
            cfg.reported_session_resets_at = None;
            cfg.reported_weekly_used_pct = None;
            cfg.reported_weekly_resets_at = None;
            cfg.reported_at = None;
        } else {
            if let Some(pct) = req.reported_session_used_pct {
                if pct.is_finite() {
                    cfg.reported_session_used_pct = Some(pct.clamp(0.0, 100.0));
                    cfg.reported_at = Some(Utc::now());
                }
            }
            if let Some(resets) = req.reported_session_resets_at {
                cfg.reported_session_resets_at = Some(resets);
                cfg.reported_at = Some(Utc::now());
            }
            if let Some(pct) = req.reported_weekly_used_pct {
                if pct.is_finite() {
                    cfg.reported_weekly_used_pct = Some(pct.clamp(0.0, 100.0));
                    cfg.reported_at = Some(Utc::now());
                }
            }
            if let Some(resets) = req.reported_weekly_resets_at {
                cfg.reported_weekly_resets_at = Some(resets);
                cfg.reported_at = Some(Utc::now());
            }
        }

        state
            .store
            .set_integration_usage_config(int_id, &cfg)
            .map_err(|e| e.to_string())?;
    }

    build_usage_summary(state)
}

/// Build the full subscription session-limits + unified segmented API cost bar summary.
pub fn build_usage_summary(state: &AppState) -> Result<UsageSummaryResponse, String> {
    let now = Utc::now();
    let month_start = Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .unwrap_or(now - Duration::days(30));
    let week_start = now - Duration::days(7);
    let query_since = if month_start < week_start {
        month_start
    } else {
        week_start
    };

    let integrations = state.integrations.list()?;
    let db_records = state
        .store
        .list_usage_records_since(query_since)
        .map_err(|e| e.to_string())?;
    let global_api_budget = state
        .store
        .get_monthly_api_budget_usd()
        .map_err(|e| e.to_string())?;

    let mut subscriptions = Vec::new();
    let mut api_integrations = Vec::new();

    // Aggregate segments for the single unified API cost bar keyed by provider_key.
    struct SegmentAcc {
        provider: AiProviderKind,
        label: String,
        color: String,
        spend_usd: f64,
        input_tokens: u64,
        output_tokens: u64,
        request_count: u64,
        integration_ids: Vec<String>,
    }
    let mut segment_map: BTreeMap<String, SegmentAcc> = BTreeMap::new();

    for intg in integrations
        .into_iter()
        .filter(|i| !i.provider.is_git_provider())
    {
        let cfg = state
            .store
            .get_integration_usage_config(&intg.id)
            .unwrap_or_default();
        let billing_mode = billing_mode_for(&intg);

        // Filter durable SQLite records for this integration
        let int_db_records: Vec<&UsageRecord> = db_records
            .iter()
            .filter(|r| r.integration_id == intg.id)
            .collect();

        // Surface connected or expired-auth integrations (so cached/local usage stays visible
        // while prompting re-auth), or any integration that already has recorded usage this period.
        if !matches!(
            intg.status,
            IntegrationStatus::Connected | IntegrationStatus::Expired
        ) && int_db_records.is_empty()
        {
            continue;
        }

        // Scan isolated CLI profile directory for real Claude/Codex/Gemini session logs & rate_limits.
        let profile_root = state.integrations.profile_dir(&intg.id);
        let mut scanned = scan_isolated_profile_usage(&intg, &profile_root, query_since);

        // Overlay live server-side provider quota probe (RAM or disk cache — never overwritten on 429).
        let live_probe = get_cached_live_probe(&intg.id, &profile_root);
        let live_authoritative = live_probe.as_ref().map(|p| p.authoritative).unwrap_or(false);
        // Providers with authoritative server-side quota APIs (Claude OAuth & Gemini Antigravity)
        // must NEVER fabricate synthetic 5h/7d token-guess percentages when auth is expired/revoked.
        let uses_live_quota_api = matches!(
            intg.provider,
            AiProviderKind::Anthropic | AiProviderKind::Gemini
        );
        let mut detected_plan_label = detect_local_plan_label(&intg.provider, &profile_root);
        let live_windows = live_probe
            .as_ref()
            .map(|p| p.windows.clone())
            .unwrap_or_default();
        if let Some(ref live) = live_probe {
            for w in &live.windows {
                if w.is_primary_session && scanned.primary_rate_limit.is_none() {
                    scanned.primary_rate_limit = Some(ProbedRateLimit {
                        used_pct: w.used_pct,
                        window_minutes: Some(w.window_minutes),
                        resets_at: w.resets_at,
                        observed_at: live.fetched_at_utc.unwrap_or(now),
                        source: w.source.clone(),
                    });
                }
                if w.is_primary_weekly && scanned.secondary_rate_limit.is_none() {
                    scanned.secondary_rate_limit = Some(ProbedRateLimit {
                        used_pct: w.used_pct,
                        window_minutes: Some(w.window_minutes),
                        resets_at: w.resets_at,
                        observed_at: live.fetched_at_utc.unwrap_or(now),
                        source: w.source.clone(),
                    });
                }
            }
            if live.plan_label.is_some() {
                detected_plan_label = live.plan_label.clone();
            }
        }

        let effective_plan_hint = cfg
            .plan_label
            .as_deref()
            .or(detected_plan_label.as_deref());
        let (default_plan, default_win_hours, default_sess_limit, default_week_limit) =
            default_subscription_limits(&intg.provider, effective_plan_hint);

        let session_window_hours = cfg.session_window_hours.unwrap_or(default_win_hours);
        let session_window_minutes = session_window_hours * 60;
        let session_since = now - Duration::minutes(session_window_minutes as i64);
        let session_limit_tokens = cfg.session_limit_tokens.unwrap_or(default_sess_limit);
        let weekly_limit_tokens = cfg.weekly_limit_tokens.unwrap_or(default_week_limit);

        // Aggregate DB records across rolling session, weekly, and current billing month windows.
        let mut db_sess_tokens = 0u64;
        let mut db_sess_reqs = 0u64;
        let mut db_sess_oldest: Option<DateTime<Utc>> = None;
        let mut db_week_tokens = 0u64;
        let mut db_week_reqs = 0u64;
        let mut db_week_oldest: Option<DateTime<Utc>> = None;
        let mut db_month_in = 0u64;
        let mut db_month_out = 0u64;
        let mut db_month_cache_r = 0u64;
        let mut db_month_cache_w = 0u64;
        let mut db_month_reqs = 0u64;
        let mut db_month_cost = 0.0f64;

        for rec in &int_db_records {
            let weighted = weighted_quota_tokens(
                rec.input_tokens,
                rec.output_tokens,
                rec.cache_read_tokens,
                rec.cache_write_tokens,
            );
            if rec.created_at >= session_since {
                db_sess_tokens = db_sess_tokens.saturating_add(weighted);
                db_sess_reqs += 1;
                if db_sess_oldest.map(|o| rec.created_at < o).unwrap_or(true) {
                    db_sess_oldest = Some(rec.created_at);
                }
            }
            if rec.created_at >= week_start {
                db_week_tokens = db_week_tokens.saturating_add(weighted);
                db_week_reqs += 1;
                if db_week_oldest.map(|o| rec.created_at < o).unwrap_or(true) {
                    db_week_oldest = Some(rec.created_at);
                }
            }
            if rec.created_at >= month_start {
                db_month_in = db_month_in.saturating_add(rec.input_tokens);
                db_month_out = db_month_out.saturating_add(rec.output_tokens);
                db_month_cache_r = db_month_cache_r.saturating_add(rec.cache_read_tokens);
                db_month_cache_w = db_month_cache_w.saturating_add(rec.cache_write_tokens);
                db_month_reqs += 1;
                db_month_cost += rec.cost_usd;
            }
        }

        // Aggregate scanned isolated CLI log turns over the same windows.
        let mut log_sess_tokens = 0u64;
        let mut log_sess_reqs = 0u64;
        let mut log_sess_oldest: Option<DateTime<Utc>> = None;
        let mut log_week_tokens = 0u64;
        let mut log_week_reqs = 0u64;
        let mut log_week_oldest: Option<DateTime<Utc>> = None;
        let mut log_month_in = 0u64;
        let mut log_month_out = 0u64;
        let mut log_month_cache_r = 0u64;
        let mut log_month_cache_w = 0u64;
        let mut log_month_reqs = 0u64;
        let mut log_month_cost = 0.0f64;

        for turn in &scanned.turns {
            let weighted = weighted_quota_tokens(
                turn.input_tokens,
                turn.output_tokens,
                turn.cache_read_tokens,
                turn.cache_write_tokens,
            );
            if turn.timestamp >= session_since {
                log_sess_tokens = log_sess_tokens.saturating_add(weighted);
                log_sess_reqs += 1;
                if log_sess_oldest.map(|o| turn.timestamp < o).unwrap_or(true) {
                    log_sess_oldest = Some(turn.timestamp);
                }
            }
            if turn.timestamp >= week_start {
                log_week_tokens = log_week_tokens.saturating_add(weighted);
                log_week_reqs += 1;
                if log_week_oldest.map(|o| turn.timestamp < o).unwrap_or(true) {
                    log_week_oldest = Some(turn.timestamp);
                }
            }
            if turn.timestamp >= month_start {
                log_month_in = log_month_in.saturating_add(turn.input_tokens);
                log_month_out = log_month_out.saturating_add(turn.output_tokens);
                log_month_cache_r = log_month_cache_r.saturating_add(turn.cache_read_tokens);
                log_month_cache_w = log_month_cache_w.saturating_add(turn.cache_write_tokens);
                log_month_reqs += 1;
                log_month_cost += turn.cost_usd;
            }
        }

        // Take the higher of isolated CLI logs vs DB records so turns executed via tmux (logs)
        // AND turns executed via `--print`/API (DB) are both accurately captured without double counting!
        let use_logs_sess = log_sess_tokens > db_sess_tokens;
        let eff_sess_tokens = db_sess_tokens.max(log_sess_tokens);
        let eff_sess_reqs = db_sess_reqs.max(log_sess_reqs);
        let eff_sess_oldest = if use_logs_sess {
            log_sess_oldest
        } else {
            db_sess_oldest.or(log_sess_oldest)
        };

        let use_logs_week = log_week_tokens > db_week_tokens;
        let eff_week_tokens = db_week_tokens.max(log_week_tokens);
        let eff_week_reqs = db_week_reqs.max(log_week_reqs);
        let eff_week_oldest = if use_logs_week {
            log_week_oldest
        } else {
            db_week_oldest.or(log_week_oldest)
        };

        let use_logs_month = log_month_cost > db_month_cost
            || (log_month_in + log_month_out) > (db_month_in + db_month_out);
        let (eff_in, eff_out, eff_cr, eff_cw, eff_reqs, eff_cost) = if use_logs_month {
            (
                log_month_in,
                log_month_out,
                log_month_cache_r,
                log_month_cache_w,
                log_month_reqs,
                log_month_cost,
            )
        } else {
            (
                db_month_in,
                db_month_out,
                db_month_cache_r,
                db_month_cache_w,
                db_month_reqs,
                db_month_cost,
            )
        };

        let (session_window, weekly_window, dynamic_windows) =
            if billing_mode == BillingMode::Subscription {
                // Check whether a manual reported override is still active (not past its reset time).
                let manual_sess_active = cfg.reported_session_used_pct.is_some()
                    && cfg
                        .reported_session_resets_at
                        .map(|r| r > now)
                        .unwrap_or(true);
                let manual_week_active = cfg.reported_weekly_used_pct.is_some()
                    && cfg
                        .reported_weekly_resets_at
                        .map(|r| r > now)
                        .unwrap_or(true);

                let sw = if manual_sess_active {
                    let used_pct = cfg.reported_session_used_pct.unwrap_or(0.0).clamp(0.0, 100.0);
                    Some(UsageLimitWindow {
                        label: format!("{session_window_hours}h Session"),
                        window_minutes: session_window_minutes,
                        used_pct: round1(used_pct),
                        remaining_pct: round1((100.0 - used_pct).clamp(0.0, 100.0)),
                        used_tokens: eff_sess_tokens,
                        limit_tokens: Some(session_limit_tokens),
                        used_requests: eff_sess_reqs,
                        resets_at: cfg
                            .reported_session_resets_at
                            .or_else(|| Some(now + Duration::hours(session_window_hours as i64))),
                        source: "manual".into(),
                    })
                } else if let Some(ref probe) = scanned.primary_rate_limit {
                    let used_pct = probe.used_pct.clamp(0.0, 100.0);
                    let win_min = probe.window_minutes.unwrap_or(session_window_minutes);
                    let label = if win_min >= 1440 {
                        format!("{}d", win_min / 1440)
                    } else {
                        format!("{}h", (win_min / 60).max(1))
                    };
                    Some(UsageLimitWindow {
                        label,
                        window_minutes: win_min,
                        used_pct: round1(used_pct),
                        remaining_pct: round1((100.0 - used_pct).clamp(0.0, 100.0)),
                        used_tokens: eff_sess_tokens,
                        limit_tokens: None,
                        used_requests: eff_sess_reqs,
                        resets_at: probe.resets_at,
                        source: probe.source.clone(),
                    })
                } else if live_authoritative || uses_live_quota_api {
                    None
                } else {
                    let used_pct = if session_limit_tokens > 0 {
                        ((eff_sess_tokens as f64 / session_limit_tokens as f64) * 100.0)
                            .clamp(0.0, 100.0)
                    } else {
                        0.0
                    };
                    let resets_at = eff_sess_oldest
                        .map(|oldest| oldest + Duration::minutes(session_window_minutes as i64));
                    Some(UsageLimitWindow {
                        label: format!("{session_window_hours}h Session"),
                        window_minutes: session_window_minutes,
                        used_pct: round1(used_pct),
                        remaining_pct: round1((100.0 - used_pct).clamp(0.0, 100.0)),
                        used_tokens: eff_sess_tokens,
                        limit_tokens: Some(session_limit_tokens),
                        used_requests: eff_sess_reqs,
                        resets_at,
                        source: if use_logs_sess && log_sess_tokens > 0 {
                            "session_logs".into()
                        } else {
                            "tracked_turns".into()
                        },
                    })
                };

                let ww = if manual_week_active {
                    let used_pct = cfg.reported_weekly_used_pct.unwrap_or(0.0).clamp(0.0, 100.0);
                    Some(UsageLimitWindow {
                        label: "7d Weekly".into(),
                        window_minutes: 7 * 24 * 60,
                        used_pct: round1(used_pct),
                        remaining_pct: round1((100.0 - used_pct).clamp(0.0, 100.0)),
                        used_tokens: eff_week_tokens,
                        limit_tokens: Some(weekly_limit_tokens),
                        used_requests: eff_week_reqs,
                        resets_at: cfg
                            .reported_weekly_resets_at
                            .or_else(|| Some(now + Duration::days(7))),
                        source: "manual".into(),
                    })
                } else if let Some(ref probe) = scanned.secondary_rate_limit {
                    let used_pct = probe.used_pct.clamp(0.0, 100.0);
                    let win_min = probe.window_minutes.unwrap_or(7 * 24 * 60);
                    Some(UsageLimitWindow {
                        label: "7d".into(),
                        window_minutes: win_min,
                        used_pct: round1(used_pct),
                        remaining_pct: round1((100.0 - used_pct).clamp(0.0, 100.0)),
                        used_tokens: eff_week_tokens,
                        limit_tokens: None,
                        used_requests: eff_week_reqs,
                        resets_at: probe.resets_at,
                        source: probe.source.clone(),
                    })
                } else if live_authoritative || uses_live_quota_api {
                    None
                } else {
                    let used_pct = if weekly_limit_tokens > 0 {
                        ((eff_week_tokens as f64 / weekly_limit_tokens as f64) * 100.0)
                            .clamp(0.0, 100.0)
                    } else {
                        0.0
                    };
                    let resets_at = eff_week_oldest.map(|o| o + Duration::days(7));
                    Some(UsageLimitWindow {
                        label: "7d Weekly".into(),
                        window_minutes: 7 * 24 * 60,
                        used_pct: round1(used_pct),
                        remaining_pct: round1((100.0 - used_pct).clamp(0.0, 100.0)),
                        used_tokens: eff_week_tokens,
                        limit_tokens: Some(weekly_limit_tokens),
                        used_requests: eff_week_reqs,
                        resets_at,
                        source: if use_logs_week && log_week_tokens > 0 {
                            "session_logs".into()
                        } else {
                            "tracked_turns".into()
                        },
                    })
                };

                // Build full dynamic window list (preserving scoped windows like Claude's `Fable 7d`
                // and Gemini's `5h` / `7d` / `3p` windows exactly as reported by the provider).
                let dyn_wins: Vec<UsageLimitWindow> = if !manual_sess_active
                    && !manual_week_active
                    && live_authoritative
                    && !live_windows.is_empty()
                {
                    live_windows
                        .iter()
                        .map(|w| {
                            let used_pct = w.used_pct.clamp(0.0, 100.0);
                            let is_short = w.window_minutes < 1440;
                            UsageLimitWindow {
                                label: w.label.clone(),
                                window_minutes: w.window_minutes,
                                used_pct: round1(used_pct),
                                remaining_pct: round1((100.0 - used_pct).clamp(0.0, 100.0)),
                                used_tokens: if is_short {
                                    eff_sess_tokens
                                } else {
                                    eff_week_tokens
                                },
                                limit_tokens: None,
                                used_requests: if is_short {
                                    eff_sess_reqs
                                } else {
                                    eff_week_reqs
                                },
                                resets_at: w.resets_at,
                                source: w.source.clone(),
                            }
                        })
                        .collect()
                } else {
                    let mut out = Vec::new();
                    if let Some(ref s) = sw {
                        out.push(s.clone());
                    }
                    if let Some(ref w) = ww {
                        out.push(w.clone());
                    }
                    out
                };

                (sw, ww, dyn_wins)
            } else {
                (None, None, Vec::new())
            };

        let summary = IntegrationUsageSummary {
            integration_id: intg.id.clone(),
            name: intg.name.clone(),
            provider: intg.provider.clone(),
            account_label: intg.account_label.clone(),
            status: intg.status,
            billing_mode,
            plan_label: Some(if billing_mode == BillingMode::Subscription {
                cfg.plan_label
                    .or(detected_plan_label)
                    .unwrap_or_else(|| default_plan.to_string())
            } else {
                cfg.plan_label.unwrap_or_else(|| "API Key".to_string())
            }),
            session_window,
            weekly_window,
            windows: dynamic_windows,
            period_spend_usd: round4(eff_cost),
            period_budget_usd: cfg.budget_usd,
            input_tokens: eff_in,
            output_tokens: eff_out,
            cache_read_tokens: eff_cr,
            cache_write_tokens: eff_cw,
            request_count: eff_reqs,
            last_updated_at: now,
        };

        if billing_mode == BillingMode::Subscription {
            subscriptions.push(summary);
        } else {
            // Merge into the unified segmented API cost bar by provider!
            let pkey = intg.provider.as_str().to_string();
            let entry = segment_map.entry(pkey).or_insert_with(|| SegmentAcc {
                provider: intg.provider.clone(),
                label: short_provider_label(&intg.provider),
                color: provider_brand_color(&intg.provider),
                spend_usd: 0.0,
                input_tokens: 0,
                output_tokens: 0,
                request_count: 0,
                integration_ids: Vec::new(),
            });
            entry.spend_usd += summary.period_spend_usd;
            entry.input_tokens = entry.input_tokens.saturating_add(summary.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(summary.output_tokens);
            entry.request_count = entry.request_count.saturating_add(summary.request_count);
            entry.integration_ids.push(summary.integration_id.clone());
            api_integrations.push(summary);
        }
    }

    let total_api_spend: f64 = segment_map.values().map(|s| s.spend_usd).sum();
    let mut segments: Vec<ApiSpendSegment> = segment_map
        .into_iter()
        .map(|(provider_key, acc)| {
            let share_of_spend_pct = if total_api_spend > 0.0 {
                round1((acc.spend_usd / total_api_spend) * 100.0)
            } else {
                0.0
            };
            let share_of_budget_pct = if global_api_budget > 0.0 {
                round1((acc.spend_usd / global_api_budget) * 100.0)
            } else {
                0.0
            };
            ApiSpendSegment {
                provider: acc.provider,
                provider_key,
                label: acc.label,
                color: acc.color,
                spend_usd: round4(acc.spend_usd),
                share_of_spend_pct,
                share_of_budget_pct,
                input_tokens: acc.input_tokens,
                output_tokens: acc.output_tokens,
                request_count: acc.request_count,
                integration_ids: acc.integration_ids,
            }
        })
        .collect();
    segments.sort_by(|a, b| {
        b.spend_usd
            .partial_cmp(&a.spend_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.provider_key.cmp(&b.provider_key))
    });

    let remaining_budget = (global_api_budget - total_api_spend).max(0.0);
    let budget_used_pct = if global_api_budget > 0.0 {
        round1(((total_api_spend / global_api_budget) * 100.0).clamp(0.0, 999.9))
    } else {
        0.0
    };

    let api_cost_bar = ApiCostBarSummary {
        period_label: now.format("%b %Y").to_string(),
        period_start: month_start,
        total_spend_usd: round4(total_api_spend),
        budget_usd: round4(global_api_budget),
        remaining_budget_usd: round4(remaining_budget),
        budget_used_pct,
        segments,
    };

    Ok(UsageSummaryResponse {
        generated_at: now,
        subscriptions,
        api_integrations,
        api_cost_bar,
    })
}

/// Estimate USD cost for a single turn using up-to-date per-1M-token provider pricing.
pub fn estimate_cost_usd(
    provider: &AiProviderKind,
    model: Option<&str>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
) -> f64 {
    let m = model.unwrap_or("").to_ascii_lowercase();
    // (input_per_1m, output_per_1m, cache_read_per_1m, cache_write_per_1m)
    let (in_rate, out_rate, cr_rate, cw_rate) = match provider {
        AiProviderKind::Anthropic => {
            if m.contains("opus") {
                (15.0, 75.0, 1.50, 18.75)
            } else if m.contains("haiku") {
                (0.80, 4.0, 0.08, 1.00)
            } else {
                // Claude Sonnet default
                (3.0, 15.0, 0.30, 3.75)
            }
        }
        AiProviderKind::Gemini => {
            if m.contains("flash-lite") || m.contains("flash_lite") {
                (0.075, 0.30, 0.02, 0.075)
            } else if m.contains("flash") {
                (0.15, 0.60, 0.0375, 0.15)
            } else {
                // Gemini Pro default
                (1.25, 10.0, 0.31, 1.25)
            }
        }
        AiProviderKind::OpenAi => {
            if m.contains("mini") {
                (0.15, 0.60, 0.075, 0.15)
            } else if m.contains("gpt-4o") {
                (2.50, 10.0, 1.25, 2.50)
            } else {
                // Codex / GPT-5 / o3 default
                (2.0, 8.0, 0.50, 2.0)
            }
        }
        _ => (2.0, 8.0, 0.50, 2.0),
    };

    let cost = (input_tokens as f64 * in_rate
        + output_tokens as f64 * out_rate
        + cache_read_tokens as f64 * cr_rate
        + cache_write_tokens as f64 * cw_rate)
        / 1_000_000.0;
    round4(cost.max(0.0))
}

/// Extract token usage & cost from a local CLI JSON response (`claude`, `agy`, `codex`),
/// falling back to a rough character-based estimate if the CLI did not emit usage metadata.
pub fn extract_usage_from_turn_output(
    parsed_json: Option<&Value>,
    prompt: &str,
    output_text: &str,
) -> (Option<String>, u64, u64, u64, u64, Option<f64>) {
    if let Some(v) = parsed_json {
        let explicit_cost = v
            .get("total_cost_usd")
            .or_else(|| v.get("cost_usd"))
            .or_else(|| v.get("costUSD"))
            .and_then(|c| c.as_f64());

        let usage = v
            .get("usage")
            .or_else(|| v.get("token_usage"))
            .or_else(|| v.get("stats").and_then(|s| s.get("tokens")));

        let model = v
            .get("model")
            .and_then(|m| m.as_str())
            .map(String::from)
            .or_else(|| {
                v.get("modelUsage")
                    .and_then(|mu| mu.as_object())
                    .and_then(|obj| obj.keys().next().cloned())
            });

        if let Some(u) = usage {
            let input = u
                .get("input_tokens")
                .or_else(|| u.get("prompt_tokens"))
                .or_else(|| u.get("promptTokenCount"))
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let output = u
                .get("output_tokens")
                .or_else(|| u.get("completion_tokens"))
                .or_else(|| u.get("candidatesTokenCount"))
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let cache_read = u
                .get("cache_read_input_tokens")
                .or_else(|| u.get("cached_input_tokens"))
                .or_else(|| u.get("cachedContentTokenCount"))
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let cache_write = u
                .get("cache_creation_input_tokens")
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            if input > 0 || output > 0 || cache_read > 0 || explicit_cost.is_some() {
                return (model, input, output, cache_read, cache_write, explicit_cost);
            }
        }
    }

    // Fallback char-based estimate (~4 chars/token) so turns always contribute to session meters.
    let est_in = ((prompt.len() as u64) / 4).max(16);
    let est_out = ((output_text.len() as u64) / 4).max(16);
    (None, est_in, est_out, 0, 0, None)
}

// -----------------------------------------------------------------------------
// Isolated Profile Log Scanner (Claude Code / Codex / Gemini)
// -----------------------------------------------------------------------------

#[derive(Default)]
struct ScannedProfileUsage {
    turns: Vec<ScannedTurn>,
    primary_rate_limit: Option<ProbedRateLimit>,
    secondary_rate_limit: Option<ProbedRateLimit>,
}

#[derive(Clone)]
struct ScannedTurn {
    timestamp: DateTime<Utc>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    cost_usd: f64,
}

#[derive(Clone)]
struct ProbedRateLimit {
    used_pct: f64,
    window_minutes: Option<u32>,
    resets_at: Option<DateTime<Utc>>,
    observed_at: DateTime<Utc>,
    source: String,
}

// -----------------------------------------------------------------------------
// Live Provider Quota API Probes (Strictly Isolated Credentials Only)
// -----------------------------------------------------------------------------

fn gemini_oauth_token_path(profile_root: &Path) -> Option<PathBuf> {
    let candidates = [
        profile_root
            .join("home")
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token"),
        profile_root.join("agy").join("antigravity-oauth-token"),
        profile_root.join("gemini").join("antigravity-oauth-token"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

fn read_gemini_oauth_token(profile_root: &Path) -> Option<(String, Option<DateTime<Utc>>)> {
    let path = gemini_oauth_token_path(profile_root)?;
    let raw = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let tok = v.get("token").unwrap_or(&v);
    let access_token = tok
        .get("access_token")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let expiry = tok
        .get("expiry")
        .and_then(|s| s.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    Some((access_token, expiry))
}

async fn refresh_gemini_oauth_token_isolated(profile_root: &Path) -> bool {
    let home = profile_root.join("home");
    let config = profile_root.join("config");
    let cache = profile_root.join("cache");
    let mut cmd = tokio::process::Command::new("agy");
    cmd.arg("models")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_CACHE_HOME", &cache)
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS");
    matches!(
        tokio::time::timeout(StdDuration::from_secs(6), cmd.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

fn parse_rfc3339_opt(v: Option<&Value>) -> Option<DateTime<Utc>> {
    v.and_then(|s| s.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn normalize_gemini_plan_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("Google ") {
        rest.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

async fn probe_agy_cli_usage_isolated(
    profile_root: &Path,
) -> Option<(Option<ProbedWindow>, Option<ProbedWindow>, Vec<ProbedWindow>)> {
    let home = profile_root.join("home");
    let config = profile_root.join("config");
    let cache = profile_root.join("cache");
    let mut cmd = tokio::process::Command::new("agy");
    cmd.args(["usage", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_CACHE_HOME", &cache)
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS");
    let output = tokio::time::timeout(StdDuration::from_secs(8), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&output.stdout).ok()?;
    let (gem_5h, gem_7d, extras) = parse_gemini_quota_summary(&v);
    if gem_5h.is_none() && gem_7d.is_none() && extras.is_empty() {
        return None;
    }
    Some((gem_5h, gem_7d, extras))
}

async fn probe_gemini_live_quota(
    http: &reqwest::Client,
    profile_root: &Path,
) -> Option<LiveQuotaProbe> {
    let now = Utc::now();
    let mut gem_5h: Option<ProbedWindow> = None;
    let mut gem_7d: Option<ProbedWindow> = None;
    let mut extra_windows: Vec<ProbedWindow> = Vec::new();

    // Primary source: isolated `agy usage --json` (returns authoritative Gemini 5h + 7d AND 3p
    // buckets using the CLI's own protocol/headers, and refreshes OAuth tokens automatically).
    if let Some((cli_5h, cli_7d, cli_extras)) = probe_agy_cli_usage_isolated(profile_root).await {
        gem_5h = cli_5h;
        gem_7d = cli_7d;
        extra_windows = cli_extras;
    }

    let base = "https://daily-cloudcode-pa.googleapis.com";
    let mut plan_label: Option<String> = None;
    let mut project = "aicode-consumers".to_string();
    let mut access_token_opt: Option<String> = None;

    if let Some((mut access_token, expiry)) = read_gemini_oauth_token(profile_root) {
        let mut refreshed = false;
        if let Some(exp) = expiry {
            if exp <= Utc::now() + Duration::seconds(45) {
                refreshed = true;
                if refresh_gemini_oauth_token_isolated(profile_root).await {
                    if let Some((fresh, _)) = read_gemini_oauth_token(profile_root) {
                        access_token = fresh;
                    }
                }
            }
        }

        if let Ok(mut lca_resp) = http
            .post(format!("{base}/v1internal:loadCodeAssist"))
            .header("Authorization", format!("Bearer {access_token}"))
            .header("User-Agent", ANTIGRAVITY_QUOTA_UA)
            .json(&json!({ "metadata": { "ideType": "ANTIGRAVITY" } }))
            .send()
            .await
        {
            if lca_resp.status() == reqwest::StatusCode::UNAUTHORIZED && !refreshed {
                if refresh_gemini_oauth_token_isolated(profile_root).await {
                    if let Some((fresh, _)) = read_gemini_oauth_token(profile_root) {
                        access_token = fresh;
                        if let Ok(retry_resp) = http
                            .post(format!("{base}/v1internal:loadCodeAssist"))
                            .header("Authorization", format!("Bearer {access_token}"))
                            .header("User-Agent", ANTIGRAVITY_QUOTA_UA)
                            .json(&json!({ "metadata": { "ideType": "ANTIGRAVITY" } }))
                            .send()
                            .await
                        {
                            lca_resp = retry_resp;
                        }
                    }
                }
            }

            if lca_resp.status().is_success() {
                let lca: Value = lca_resp.json().await.unwrap_or(Value::Null);
                if let Some(p) = lca
                    .get("cloudaicompanionProject")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    project = p.to_string();
                }
                plan_label = lca
                    .get("paidTier")
                    .and_then(|t| t.get("name"))
                    .and_then(|s| s.as_str())
                    .or_else(|| {
                        lca.get("currentTier")
                            .and_then(|t| t.get("name"))
                            .and_then(|s| s.as_str())
                    })
                    .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("Antigravity"))
                    .map(normalize_gemini_plan_label);
            }
        }
        access_token_opt = Some(access_token);
    }

    // Direct HTTP fallback when `agy usage --json` wasn't available or missed Gemini 5h/7d buckets.
    if (gem_5h.is_none() || gem_7d.is_none()) && access_token_opt.is_some() {
        let access_token = access_token_opt.as_deref().unwrap_or("");
        if let Ok(resp) = http
            .post(format!("{base}/v1internal:retrieveUserQuotaSummary"))
            .header("Authorization", format!("Bearer {access_token}"))
            .header("User-Agent", ANTIGRAVITY_QUOTA_UA)
            .json(&json!({ "project": project }))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    let (s5h, s7d, extras) = parse_gemini_quota_summary(&v);
                    if gem_5h.is_none() {
                        gem_5h = s5h;
                    }
                    if gem_7d.is_none() {
                        gem_7d = s7d;
                    }
                    if extra_windows.is_empty() {
                        extra_windows = extras;
                    }
                }
            }
        }
    }

    // Fallback to per-model `retrieveUserQuota` if summary did not return the Gemini 5h bucket.
    if gem_5h.is_none() {
        if let Some(access_token) = access_token_opt.as_deref() {
            if let Ok(resp) = http
                .post(format!("{base}/v1internal:retrieveUserQuota"))
                .header("Authorization", format!("Bearer {access_token}"))
                .header("User-Agent", ANTIGRAVITY_QUOTA_UA)
                .json(&json!({ "project": project }))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(buckets) = v.get("buckets").and_then(|b| b.as_array()) {
                            let mut worst: Option<(f64, Option<DateTime<Utc>>)> = None;
                            for b in buckets {
                                let model_id = b
                                    .get("modelId")
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("")
                                    .to_ascii_lowercase();
                                if !model_id.contains("gemini") {
                                    continue;
                                }
                                let Some(rem) = b.get("remainingFraction").and_then(|n| n.as_f64())
                                else {
                                    continue;
                                };
                                let used = ((1.0 - rem) * 100.0).clamp(0.0, 100.0);
                                let reset = parse_rfc3339_opt(b.get("resetTime"));
                                if worst.map(|(u, _)| used > u).unwrap_or(true) {
                                    worst = Some((used, reset));
                                }
                            }
                            if let Some((used_pct, resets_at)) = worst {
                                gem_5h = Some(ProbedWindow {
                                    label: "5h".into(),
                                    window_minutes: 300,
                                    used_pct,
                                    resets_at,
                                    source: "gemini_quota_api".into(),
                                    is_primary_session: true,
                                    is_primary_weekly: false,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    let windows = finalize_gemini_windows(gem_5h, gem_7d, extra_windows);

    if windows.is_empty() {
        return None;
    }

    Some(LiveQuotaProbe {
        windows,
        plan_label,
        authoritative: true,
        fetched_at_utc: Some(now),
    })
}

fn parse_gemini_quota_summary(
    v: &Value,
) -> (Option<ProbedWindow>, Option<ProbedWindow>, Vec<ProbedWindow>) {
    // Support both `agy usage --json` (`{ command: { data: { groups: [...] } } }`)
    // and direct HTTP `retrieveUserQuotaSummary` (`{ groups: [...] }`).
    let root = v
        .get("command")
        .and_then(|c| c.get("data"))
        .unwrap_or(v);

    let mut gem_5h: Option<ProbedWindow> = None;
    let mut gem_7d: Option<ProbedWindow> = None;
    let mut extra_windows: Vec<ProbedWindow> = Vec::new();

    let mut process_bucket = |b: &Value, is_gemini_group: bool| {
        let Some(rem_frac) = b
            .get("remainingFraction")
            .or_else(|| b.get("remaining_fraction"))
            .and_then(|n| n.as_f64())
        else {
            return;
        };
        let used_pct = ((1.0 - rem_frac) * 100.0).clamp(0.0, 100.0);
        let window = b
            .get("window")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let bucket_id = b
            .get("bucketId")
            .or_else(|| b.get("id"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let resets_at = parse_rfc3339_opt(b.get("resetTime").or_else(|| b.get("reset_time")));
        let is_gemini = is_gemini_group || bucket_id.contains("gemini");
        let is_5h = window == "5h" || bucket_id.ends_with("-5h");
        let is_weekly = window == "weekly"
            || window == "7d"
            || bucket_id.ends_with("-weekly")
            || bucket_id.ends_with("-7d");

        if is_gemini {
            if is_5h {
                gem_5h = Some(ProbedWindow {
                    label: "5h".into(),
                    window_minutes: 300,
                    used_pct,
                    resets_at,
                    source: "gemini_quota_api".into(),
                    is_primary_session: true,
                    is_primary_weekly: false,
                });
            } else if is_weekly {
                gem_7d = Some(ProbedWindow {
                    label: "7d".into(),
                    window_minutes: 7 * 24 * 60,
                    used_pct,
                    resets_at,
                    source: "gemini_quota_api".into(),
                    is_primary_session: false,
                    is_primary_weekly: true,
                });
            }
        } else if is_weekly {
            // Always surface weekly (7d) quota buckets even at 0% used (e.g. `3p-weekly` on AI Ultra).
            if let Some(existing) = extra_windows.iter_mut().find(|w| w.label == "3p 7d") {
                if used_pct > existing.used_pct {
                    existing.used_pct = used_pct;
                    existing.resets_at = resets_at;
                }
            } else {
                extra_windows.push(ProbedWindow {
                    label: "3p 7d".to_string(),
                    window_minutes: 7 * 24 * 60,
                    used_pct,
                    resets_at,
                    source: "gemini_quota_api".into(),
                    is_primary_session: false,
                    is_primary_weekly: false,
                });
            }
        } else if used_pct > 0.0 {
            let (lbl, mins) = if is_5h {
                ("3p 5h".to_string(), 300)
            } else {
                (bucket_id.clone(), 300)
            };
            if let Some(existing) = extra_windows.iter_mut().find(|w| w.label == lbl) {
                if used_pct > existing.used_pct {
                    existing.used_pct = used_pct;
                    existing.resets_at = resets_at;
                }
            } else {
                extra_windows.push(ProbedWindow {
                    label: lbl,
                    window_minutes: mins,
                    used_pct,
                    resets_at,
                    source: "gemini_quota_api".into(),
                    is_primary_session: false,
                    is_primary_weekly: false,
                });
            }
        }
    };

    if let Some(groups) = root.get("groups").and_then(|g| g.as_array()) {
        for group in groups {
            let is_gemini = group
                .get("displayName")
                .or_else(|| group.get("name"))
                .and_then(|s| s.as_str())
                .map(|s| s.to_ascii_lowercase().contains("gemini"))
                .unwrap_or(false)
                || group
                    .get("buckets")
                    .and_then(|b| b.as_array())
                    .map(|arr| {
                        arr.iter().any(|bk| {
                            bk.get("bucketId")
                                .or_else(|| bk.get("id"))
                                .and_then(|s| s.as_str())
                                .map(|id| id.to_ascii_lowercase().contains("gemini"))
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);

            if let Some(buckets) = group.get("buckets").and_then(|b| b.as_array()) {
                for b in buckets {
                    process_bucket(b, is_gemini);
                }
            }
        }
    }
    if let Some(top_buckets) = root.get("buckets").and_then(|b| b.as_array()) {
        for b in top_buckets {
            process_bucket(b, false);
        }
    }

    (gem_5h, gem_7d, extra_windows)
}

fn finalize_gemini_windows(
    gem_5h: Option<ProbedWindow>,
    gem_7d: Option<ProbedWindow>,
    mut extra_windows: Vec<ProbedWindow>,
) -> Vec<ProbedWindow> {
    // If no separate Gemini weekly bucket was returned, promote the 3p weekly bucket as primary weekly so `7d` is populated.
    if gem_7d.is_none() {
        if let Some(w) = extra_windows
            .iter_mut()
            .find(|w| w.window_minutes >= 7 * 24 * 60)
        {
            w.is_primary_weekly = true;
        }
    }

    let mut windows = Vec::new();
    if let Some(w) = gem_5h {
        windows.push(w);
    }
    if let Some(w) = gem_7d {
        windows.push(w);
    }
    windows.extend(extra_windows);
    windows
}

fn claude_window_tag_and_mins(group: &str, kind: &str) -> (String, u32) {
    let name = if group.is_empty() { kind } else { group }.to_ascii_lowercase();
    if name.contains("five_hour") || name.contains("session") || name.contains("5h") {
        ("5h".into(), 300)
    } else if name.contains("week") || name.contains("seven_day") {
        ("7d".into(), 7 * 24 * 60)
    } else if name.contains("dai") || name.contains("day") {
        ("1d".into(), 24 * 60)
    } else if name.contains("month") {
        ("30d".into(), 30 * 24 * 60)
    } else {
        let short: String = name.chars().take(6).collect();
        (if short.is_empty() { "?".into() } else { short }, 7 * 24 * 60)
    }
}

fn claude_scope_name(scope: Option<&Value>) -> Option<String> {
    let scope = scope?.as_object()?;
    let name_of = |v: &Value| -> Option<String> {
        let raw = match v {
            Value::String(s) => s.as_str(),
            Value::Object(o) => o
                .get("display_name")
                .or_else(|| o.get("id"))
                .and_then(|x| x.as_str())?,
            _ => return None,
        };
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.chars().take(12).collect())
    };
    scope
        .get("model")
        .and_then(name_of)
        .or_else(|| scope.get("surface").and_then(name_of))
}

/// Extract dynamic usage windows from Anthropic's `/api/oauth/usage` response,
/// matching Clawtree's `parse_global_usage` (prefers `limits[]`, falls back to legacy fields).
fn parse_claude_oauth_windows(body: &Value) -> Vec<ProbedWindow> {
    let mut windows = Vec::new();
    if let Some(limits) = body.get("limits").and_then(|v| v.as_array()) {
        for lim in limits {
            let Some(pct) = lim
                .get("percent")
                .or_else(|| lim.get("percent_precise"))
                .and_then(|n| n.as_f64())
            else {
                continue;
            };
            let is_active = lim
                .get("is_active")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if !is_active && pct <= 0.0 {
                continue;
            }
            let group = lim.get("group").and_then(|s| s.as_str()).unwrap_or("");
            let kind = lim.get("kind").and_then(|s| s.as_str()).unwrap_or("");
            let (tag, mins) = claude_window_tag_and_mins(group, kind);
            let scope = claude_scope_name(lim.get("scope"));
            let is_unscoped = scope.is_none();
            let label = match scope {
                Some(sc) => format!("{sc} {tag}"),
                None => tag.clone(),
            };
            windows.push(ProbedWindow {
                label,
                window_minutes: mins,
                used_pct: pct.clamp(0.0, 100.0),
                resets_at: parse_rfc3339_opt(lim.get("resets_at")),
                source: "claude_oauth_usage".into(),
                is_primary_session: is_unscoped && mins < 1440,
                is_primary_weekly: is_unscoped && mins >= 7 * 24 * 60,
            });
        }
    }
    if !windows.is_empty() {
        return windows;
    }

    // Legacy top-level fallback when `limits[]` is absent (only includes non-null windows).
    const LEGACY: &[(&str, &str, u32, bool, bool)] = &[
        ("five_hour", "5h", 300, true, false),
        ("seven_day", "7d", 7 * 24 * 60, false, true),
        ("seven_day_opus", "Opus 7d", 7 * 24 * 60, false, false),
        ("seven_day_sonnet", "Sonnet 7d", 7 * 24 * 60, false, false),
    ];
    for &(key, label, mins, is_sess, is_week) in LEGACY {
        if let Some(obj) = body.get(key).and_then(|v| v.as_object()) {
            if let Some(util) = obj.get("utilization").and_then(|n| n.as_f64()) {
                windows.push(ProbedWindow {
                    label: label.into(),
                    window_minutes: mins,
                    used_pct: util.clamp(0.0, 100.0),
                    resets_at: parse_rfc3339_opt(obj.get("resets_at")),
                    source: "claude_oauth_usage".into(),
                    is_primary_session: is_sess,
                    is_primary_weekly: is_week,
                });
            }
        }
    }
    windows
}

fn detect_local_plan_label(provider: &AiProviderKind, profile_root: &Path) -> Option<String> {
    if !matches!(provider, AiProviderKind::Anthropic) {
        return None;
    }
    let creds_path = profile_root.join("claude").join(".credentials.json");
    let raw = std::fs::read_to_string(creds_path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let oauth = v.get("claudeAiOauth")?;
    let tier = oauth
        .get("rateLimitTier")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let sub_type = oauth
        .get("subscriptionType")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if tier.contains("20x") {
        Some("Max 20x".into())
    } else if tier.contains("5x") {
        Some("Max 5x".into())
    } else if sub_type == "max" {
        Some("Max".into())
    } else if sub_type == "team" {
        Some("Team".into())
    } else if sub_type == "enterprise" {
        Some("Enterprise".into())
    } else if sub_type == "pro" {
        Some("Pro".into())
    } else {
        None
    }
}

const CLAUDE_OAUTH_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";

async fn refresh_claude_oauth_token_isolated(
    http: &reqwest::Client,
    creds_path: &Path,
) -> Option<String> {
    let raw = std::fs::read_to_string(creds_path).ok()?;
    let mut doc: Value = serde_json::from_str(&raw).ok()?;
    let refresh_token = doc
        .pointer("/claudeAiOauth/refreshToken")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let resp = http
        .post(CLAUDE_OAUTH_TOKEN_URL)
        .header("User-Agent", "claude-code/2.1.0")
        .json(&json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": CLAUDE_OAUTH_CLIENT_ID,
        }))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::debug!(status = %resp.status(), "claude oauth refresh_token exchange failed");
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let new_access = body
        .get("access_token")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let new_refresh = body
        .get("refresh_token")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let expires_in = body
        .get("expires_in")
        .and_then(|n| n.as_i64())
        .unwrap_or(28_800);
    let new_expires_at_ms = (Utc::now() + Duration::seconds(expires_in)).timestamp_millis();

    if let Some(oauth_obj) = doc.get_mut("claudeAiOauth").and_then(|v| v.as_object_mut()) {
        oauth_obj.insert("accessToken".into(), Value::String(new_access.clone()));
        oauth_obj.insert("expiresAt".into(), json!(new_expires_at_ms));
        if let Some(rt) = new_refresh {
            oauth_obj.insert("refreshToken".into(), Value::String(rt));
        }
        let tmp = creds_path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec_pretty(&doc) {
            if std::fs::write(&tmp, bytes).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
                }
                let _ = std::fs::rename(&tmp, creds_path);
            }
        }
    }

    Some(new_access)
}

async fn probe_claude_live_quota(
    http: &reqwest::Client,
    profile_root: &Path,
) -> LiveProbeOutcome {
    let creds_path = profile_root.join("claude").join(".credentials.json");
    let Ok(raw) = std::fs::read_to_string(&creds_path) else {
        return LiveProbeOutcome::Unavailable;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return LiveProbeOutcome::Unavailable;
    };
    let Some(oauth) = v.get("claudeAiOauth") else {
        return LiveProbeOutcome::Unavailable;
    };
    let mut access_token = oauth
        .get("accessToken")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let expires_at_ms = oauth.get("expiresAt").and_then(|n| n.as_i64());
    let plan_label = detect_local_plan_label(&AiProviderKind::Anthropic, profile_root);

    let mut refreshed = false;
    let needs_refresh = access_token.is_none()
        || expires_at_ms
            .map(|exp_ms| exp_ms <= Utc::now().timestamp_millis() + 60_000)
            .unwrap_or(false);
    if needs_refresh {
        refreshed = true;
        if let Some(fresh) = refresh_claude_oauth_token_isolated(http, &creds_path).await {
            access_token = Some(fresh);
        }
    }
    let Some(access_token) = access_token else {
        return LiveProbeOutcome::Unavailable;
    };

    let Ok(mut resp) = http
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.1.0")
        .send()
        .await
    else {
        return LiveProbeOutcome::Unavailable;
    };
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && !refreshed {
        if let Some(fresh) = refresh_claude_oauth_token_isolated(http, &creds_path).await {
            if let Ok(retried) = http
                .get("https://api.anthropic.com/api/oauth/usage")
                .header("Authorization", format!("Bearer {fresh}"))
                .header("anthropic-beta", "oauth-2025-04-20")
                .header("User-Agent", "claude-code/2.1.0")
                .send()
                .await
            {
                resp = retried;
            }
        }
    }
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_secs = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(CLAUDE_429_MIN_BACKOFF.as_secs())
            .clamp(CLAUDE_429_MIN_BACKOFF.as_secs(), 3600);
        tracing::debug!(
            retry_secs,
            "claude oauth usage returned 429; honoring extended backoff and retaining cached probe"
        );
        return LiveProbeOutcome::RateLimited(StdDuration::from_secs(retry_secs));
    }
    if !resp.status().is_success() {
        tracing::debug!(status = %resp.status(), "claude oauth usage probe failed; retaining cached probe");
        return LiveProbeOutcome::Unavailable;
    }
    let Ok(body) = resp.json::<Value>().await else {
        return LiveProbeOutcome::Unavailable;
    };
    if body.get("error").is_some() {
        return LiveProbeOutcome::Unavailable;
    }
    let windows = parse_claude_oauth_windows(&body);
    if windows.is_empty() {
        return LiveProbeOutcome::Unavailable;
    }

    LiveProbeOutcome::Ok(LiveQuotaProbe {
        windows,
        plan_label,
        authoritative: true,
        fetched_at_utc: Some(Utc::now()),
    })
}

fn scan_isolated_profile_usage(
    integration: &ProviderIntegration,
    profile_root: &Path,
    since: DateTime<Utc>,
) -> ScannedProfileUsage {
    if !profile_root.exists() {
        return ScannedProfileUsage::default();
    }
    match integration.provider {
        AiProviderKind::Anthropic => scan_claude_profile_logs(&profile_root.join("claude"), since),
        AiProviderKind::OpenAi => scan_codex_profile_logs(&profile_root.join("codex"), since),
        AiProviderKind::Gemini => {
            let mut out = ScannedProfileUsage::default();
            for sub in [
                profile_root.join("agy"),
                profile_root.join("gemini"),
                profile_root.join("home").join(".gemini"),
            ] {
                if sub.exists() {
                    scan_gemini_logs(&sub, since, &mut out);
                }
            }
            out
        }
        _ => ScannedProfileUsage::default(),
    }
}

#[derive(Clone)]
struct CachedUsageLogFile {
    len: u64,
    mtime: SystemTime,
    turns: Vec<(Option<String>, ScannedTurn)>,
    primary_rate_limit: Option<ProbedRateLimit>,
    secondary_rate_limit: Option<ProbedRateLimit>,
}

const USAGE_CACHE_CLAUDE: u8 = 1;
const USAGE_CACHE_CODEX: u8 = 2;
const USAGE_CACHE_GEMINI: u8 = 3;

static USAGE_LOG_FILE_DISK_READS: AtomicU64 = AtomicU64::new(0);

/// Total profile JSONL log file reads performed by usage scanning (for metrics & regression tests).
pub fn usage_log_disk_read_count() -> u64 {
    USAGE_LOG_FILE_DISK_READS.load(Ordering::Relaxed)
}

fn usage_log_file_cache() -> &'static Mutex<HashMap<(PathBuf, u8), std::sync::Arc<CachedUsageLogFile>>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, u8), std::sync::Arc<CachedUsageLogFile>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_or_scan_usage_file<F>(
    path: &Path,
    provider_tag: u8,
    since: DateTime<Utc>,
    parse_fn: F,
) -> Option<std::sync::Arc<CachedUsageLogFile>>
where
    F: FnOnce(&mut BufReader<std::fs::File>) -> (Vec<(Option<String>, ScannedTurn)>, Option<ProbedRateLimit>, Option<ProbedRateLimit>),
{
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let modified_dt: DateTime<Utc> = mtime.into();
    if modified_dt < since {
        return None;
    }
    let len = meta.len();
    let key = (path.to_path_buf(), provider_tag);

    if let Ok(guard) = usage_log_file_cache().lock() {
        if let Some(hit) = guard.get(&key) {
            if hit.len == len && hit.mtime == mtime {
                return Some(std::sync::Arc::clone(hit));
            }
        }
    }

    USAGE_LOG_FILE_DISK_READS.fetch_add(1, Ordering::Relaxed);
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let (turns, primary_rate_limit, secondary_rate_limit) = parse_fn(&mut reader);
    let entry = std::sync::Arc::new(CachedUsageLogFile {
        len,
        mtime,
        turns,
        primary_rate_limit,
        secondary_rate_limit,
    });
    if let Ok(mut guard) = usage_log_file_cache().lock() {
        if guard.len() >= 1024 && !guard.contains_key(&key) {
            // Evict oldest 25% of entries by mtime instead of wiping the entire cache at once.
            let mut by_age: Vec<((PathBuf, u8), SystemTime)> =
                guard.iter().map(|(k, v)| (k.clone(), v.mtime)).collect();
            by_age.sort_by_key(|(_, ts)| *ts);
            let evict_count = (by_age.len() / 4).max(1);
            for (old_key, _) in by_age.into_iter().take(evict_count) {
                guard.remove(&old_key);
            }
        }
        guard.insert(key, std::sync::Arc::clone(&entry));
    }
    Some(entry)
}

fn scan_claude_profile_logs(claude_dir: &Path, since: DateTime<Utc>) -> ScannedProfileUsage {
    let mut out = ScannedProfileUsage::default();
    let projects_dir = claude_dir.join("projects");
    if !projects_dir.exists() {
        return out;
    }

    let mut files = Vec::new();
    collect_files_by_ext(&projects_dir, "jsonl", 4, &mut files);
    let mut seen_ids = HashSet::new();

    for path in files {
        let Some(cached) = cached_or_scan_usage_file(&path, USAGE_CACHE_CLAUDE, since, |reader| {
            let mut turns = Vec::new();
            let mut file_seen_ids = HashSet::new();
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if !line.contains("\"usage\"") {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let ts = v
                    .get("timestamp")
                    .and_then(|t| t.as_str())
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);

                let req_id = v
                    .get("requestId")
                    .or_else(|| v.get("message").and_then(|m| m.get("id")))
                    .and_then(|s| s.as_str())
                    .map(String::from);
                if let Some(ref rid) = req_id {
                    if !file_seen_ids.insert(rid.clone()) {
                        continue;
                    }
                }

                let msg = v.get("message");
                let usage = msg.and_then(|m| m.get("usage")).or_else(|| v.get("usage"));
                let Some(u) = usage else {
                    continue;
                };

                let input_tokens = u.get("input_tokens").and_then(|n| n.as_u64()).unwrap_or(0);
                let output_tokens = u.get("output_tokens").and_then(|n| n.as_u64()).unwrap_or(0);
                let cache_read_tokens = u
                    .get("cache_read_input_tokens")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);
                let cache_write_tokens = u
                    .get("cache_creation_input_tokens")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);
                if input_tokens == 0 && output_tokens == 0 && cache_read_tokens == 0 {
                    continue;
                }

                let model = msg
                    .and_then(|m| m.get("model"))
                    .or_else(|| v.get("model"))
                    .and_then(|s| s.as_str());
                let cost_usd = v
                    .get("costUSD")
                    .or_else(|| v.get("cost_usd"))
                    .and_then(|c| c.as_f64())
                    .unwrap_or_else(|| {
                        estimate_cost_usd(
                            &AiProviderKind::Anthropic,
                            model,
                            input_tokens,
                            output_tokens,
                            cache_read_tokens,
                            cache_write_tokens,
                        )
                    });

                turns.push((
                    req_id,
                    ScannedTurn {
                        timestamp: ts,
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        cache_write_tokens,
                        cost_usd,
                    },
                ));
            }
            (turns, None, None)
        }) else {
            continue;
        };

        for (req_id, turn) in &cached.turns {
            if turn.timestamp < since {
                continue;
            }
            if let Some(rid) = req_id {
                if !seen_ids.insert(rid.clone()) {
                    continue;
                }
            }
            out.turns.push(turn.clone());
        }
    }

    out
}

fn scan_codex_profile_logs(codex_dir: &Path, since: DateTime<Utc>) -> ScannedProfileUsage {
    let mut out = ScannedProfileUsage::default();
    let sessions_dir = codex_dir.join("sessions");
    if !sessions_dir.exists() {
        return out;
    }

    let mut files = Vec::new();
    collect_files_by_ext(&sessions_dir, "jsonl", 5, &mut files);

    for path in files {
        let Some(cached) = cached_or_scan_usage_file(&path, USAGE_CACHE_CODEX, since, |reader| {
            let mut turns = Vec::new();
            let mut primary_rl: Option<ProbedRateLimit> = None;
            let mut secondary_rl: Option<ProbedRateLimit> = None;
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if !line.contains("token_count") && !line.contains("rate_limits") {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let ts = v
                    .get("timestamp")
                    .and_then(|t| t.as_str())
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);

                let payload = v.get("payload").unwrap_or(&v);

                // Parse Codex native `rate_limits` (`primary` 5h session & `secondary` 7d weekly).
                if let Some(rl) = payload.get("rate_limits") {
                    if let Some(p) = parse_codex_rate_limit(rl.get("primary"), ts) {
                        if primary_rl
                            .as_ref()
                            .map(|cur| p.observed_at >= cur.observed_at)
                            .unwrap_or(true)
                        {
                            primary_rl = Some(p);
                        }
                    }
                    if let Some(s) = parse_codex_rate_limit(rl.get("secondary"), ts) {
                        if secondary_rl
                            .as_ref()
                            .map(|cur| s.observed_at >= cur.observed_at)
                            .unwrap_or(true)
                        {
                            secondary_rl = Some(s);
                        }
                    }
                }

                // Parse per-turn delta `last_token_usage` from Codex `token_count` events.
                if let Some(tu) = payload
                    .get("info")
                    .and_then(|i| i.get("last_token_usage"))
                    .or_else(|| payload.get("last_token_usage"))
                {
                    let input_tokens = tu.get("input_tokens").and_then(|n| n.as_u64()).unwrap_or(0);
                    let output_tokens = tu
                        .get("output_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    let cache_read_tokens = tu
                        .get("cached_input_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    if input_tokens > 0 || output_tokens > 0 {
                        let cost_usd = estimate_cost_usd(
                            &AiProviderKind::OpenAi,
                            None,
                            input_tokens,
                            output_tokens,
                            cache_read_tokens,
                            0,
                        );
                        turns.push((
                            None,
                            ScannedTurn {
                                timestamp: ts,
                                input_tokens,
                                output_tokens,
                                cache_read_tokens,
                                cache_write_tokens: 0,
                                cost_usd,
                            },
                        ));
                    }
                }
            }
            (turns, primary_rl, secondary_rl)
        }) else {
            continue;
        };

        if let Some(p) = &cached.primary_rate_limit {
            if p.observed_at >= since
                && out
                    .primary_rate_limit
                    .as_ref()
                    .map(|cur| p.observed_at >= cur.observed_at)
                    .unwrap_or(true)
            {
                out.primary_rate_limit = Some(p.clone());
            }
        }
        if let Some(s) = &cached.secondary_rate_limit {
            if s.observed_at >= since
                && out
                    .secondary_rate_limit
                    .as_ref()
                    .map(|cur| s.observed_at >= cur.observed_at)
                    .unwrap_or(true)
            {
                out.secondary_rate_limit = Some(s.clone());
            }
        }
        for (_, turn) in &cached.turns {
            if turn.timestamp >= since {
                out.turns.push(turn.clone());
            }
        }
    }

    out
}

fn parse_codex_rate_limit(node: Option<&Value>, observed_at: DateTime<Utc>) -> Option<ProbedRateLimit> {
    let n = node?;
    let used_pct = n.get("used_percent")?.as_f64()?;
    let window_minutes = n
        .get("window_minutes")
        .and_then(|v| v.as_u64())
        .map(|m| m as u32);
    let resets_at = n.get("resets_at").and_then(|r| {
        if let Some(sec) = r.as_i64() {
            DateTime::<Utc>::from_timestamp(sec, 0)
        } else if let Some(s) = r.as_str() {
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|dt| dt.with_timezone(&Utc))
        } else {
            None
        }
    });
    Some(ProbedRateLimit {
        used_pct,
        window_minutes,
        resets_at,
        observed_at,
        source: "codex_rate_limits".into(),
    })
}

fn scan_gemini_logs(dir: &Path, since: DateTime<Utc>, out: &mut ScannedProfileUsage) {
    let mut files = Vec::new();
    collect_files_by_ext(dir, "jsonl", 4, &mut files);
    for path in files {
        let Some(cached) = cached_or_scan_usage_file(&path, USAGE_CACHE_GEMINI, since, |reader| {
            let mut turns = Vec::new();
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if !line.contains("TokenCount") && !line.contains("input_tokens") {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let ts = v
                    .get("timestamp")
                    .and_then(|t| t.as_str())
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);
                let u = v.get("usageMetadata").or_else(|| v.get("usage")).unwrap_or(&v);
                let input_tokens = u
                    .get("promptTokenCount")
                    .or_else(|| u.get("input_tokens"))
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);
                let output_tokens = u
                    .get("candidatesTokenCount")
                    .or_else(|| u.get("output_tokens"))
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);
                let cache_read_tokens = u
                    .get("cachedContentTokenCount")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);
                if input_tokens > 0 || output_tokens > 0 {
                    let cost_usd = estimate_cost_usd(
                        &AiProviderKind::Gemini,
                        v.get("model").and_then(|s| s.as_str()),
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        0,
                    );
                    turns.push((
                        None,
                        ScannedTurn {
                            timestamp: ts,
                            input_tokens,
                            output_tokens,
                            cache_read_tokens,
                            cache_write_tokens: 0,
                            cost_usd,
                        },
                    ));
                }
            }
            (turns, None, None)
        }) else {
            continue;
        };
        for (_, turn) in &cached.turns {
            if turn.timestamp >= since {
                out.turns.push(turn.clone());
            }
        }
    }
}

fn collect_files_by_ext(dir: &Path, ext: &str, depth: usize, out: &mut Vec<std::path::PathBuf>) {
    if depth == 0 || out.len() >= 250 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_files_by_ext(&p, ext, depth - 1, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(p);
        }
    }
}

// -----------------------------------------------------------------------------
// Helpers & Defaults
// -----------------------------------------------------------------------------

pub fn billing_mode_for(integration: &ProviderIntegration) -> BillingMode {
    match integration.auth_method {
        IntegrationAuthMethod::ApiKey => BillingMode::ApiKey,
        IntegrationAuthMethod::CliOAuth => BillingMode::Subscription,
    }
}

/// Effective quota-weighted tokens (output tokens weigh heavier than cached reads in rolling sub caps).
fn weighted_quota_tokens(input: u64, output: u64, cache_read: u64, cache_write: u64) -> u64 {
    input
        .saturating_add(output.saturating_mul(4))
        .saturating_add(cache_read / 10)
        .saturating_add(cache_write)
}

/// Default subscription plan label, session window hours, and baseline rolling token capacities.
fn default_subscription_limits(
    provider: &AiProviderKind,
    plan_override: Option<&str>,
) -> (&'static str, u32, u64, u64) {
    let plan_lc = plan_override.unwrap_or("").to_ascii_lowercase();
    match provider {
        AiProviderKind::Anthropic => {
            if plan_lc.contains("20x") {
                ("Max 20x", 5, 40_000_000, 280_000_000)
            } else if plan_lc.contains("max") || plan_lc.contains("5x") {
                ("Max 5x", 5, 10_000_000, 70_000_000)
            } else {
                ("Pro", 5, 2_000_000, 14_000_000)
            }
        }
        AiProviderKind::OpenAi => {
            if plan_lc.contains("pro") {
                ("Pro", 5, 15_000_000, 100_000_000)
            } else {
                ("Plus", 5, 2_500_000, 17_500_000)
            }
        }
        AiProviderKind::Gemini => {
            if plan_lc.contains("ultra") {
                ("AI Ultra", 5, 25_000_000, 175_000_000)
            } else {
                ("AI Pro", 5, 5_000_000, 35_000_000)
            }
        }
        _ => ("Subscription", 5, 2_000_000, 14_000_000),
    }
}

fn short_provider_label(provider: &AiProviderKind) -> String {
    match provider {
        AiProviderKind::Anthropic => "Claude".into(),
        AiProviderKind::Gemini => "Gemini".into(),
        AiProviderKind::OpenAi => "OpenAI".into(),
        AiProviderKind::Github => "GitHub".into(),
        AiProviderKind::Gitlab => "GitLab".into(),
        AiProviderKind::Custom(s) => s.clone(),
    }
}

fn provider_brand_color(provider: &AiProviderKind) -> String {
    match provider {
        AiProviderKind::Anthropic => "#E07A57".into(),
        AiProviderKind::Gemini => "#6E8EFF".into(),
        AiProviderKind::OpenAi => "#10A37F".into(),
        AiProviderKind::Custom(s) => {
            let palette = ["#A78BFA", "#38BDF8", "#F472B6", "#FB923C", "#34D399"];
            let hash = s
                .bytes()
                .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
            palette[hash % palette.len()].into()
        }
        _ => "#94A3B8".into(),
    }
}

fn round1(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

fn round4(v: f64) -> f64 {
    let r = (v * 10_000.0).round() / 10_000.0;
    if r == 0.0 { 0.0 } else { r }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_summary_surfaces_3p_weekly_even_at_zero_percent() {
        let payload = json!({
            "groups": [
                {
                    "displayName": "Claude and GPT models",
                    "buckets": [
                        {
                            "bucketId": "3p-weekly",
                            "window": "weekly",
                            "remainingFraction": 1.0
                        },
                        {
                            "bucketId": "3p-5h",
                            "window": "5h",
                            "remainingFraction": 1.0
                        }
                    ]
                }
            ]
        });

        let (gem_5h, gem_7d, extras) = parse_gemini_quota_summary(&payload);
        assert!(gem_5h.is_none());
        assert!(gem_7d.is_none());
        assert_eq!(extras.len(), 1);
        assert_eq!(extras[0].label, "3p 7d");
        assert_eq!(extras[0].used_pct, 0.0);
        assert_eq!(extras[0].window_minutes, 7 * 24 * 60);

        // When combined with a per-model 5h Gemini fallback, 3p 7d is promoted to primary weekly.
        let fallback_5h = ProbedWindow {
            label: "5h".into(),
            window_minutes: 300,
            used_pct: 12.8,
            resets_at: None,
            source: "gemini_quota_api".into(),
            is_primary_session: true,
            is_primary_weekly: false,
        };
        let windows = finalize_gemini_windows(Some(fallback_5h), gem_7d, extras);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert!(windows[0].is_primary_session);
        assert_eq!(windows[1].label, "3p 7d");
        assert!(windows[1].is_primary_weekly);
    }

    #[test]
    fn gemini_summary_preserves_gemini_7d_and_3p_7d_together() {
        let payload = json!({
            "groups": [
                {
                    "displayName": "Gemini models",
                    "buckets": [
                        { "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.8 },
                        { "bucketId": "gemini-weekly", "window": "weekly", "remainingFraction": 0.65 }
                    ]
                },
                {
                    "displayName": "Claude and GPT models",
                    "buckets": [
                        { "bucketId": "3p-weekly", "window": "weekly", "remainingFraction": 0.9 }
                    ]
                }
            ]
        });

        let (gem_5h, gem_7d, extras) = parse_gemini_quota_summary(&payload);
        let windows = finalize_gemini_windows(gem_5h, gem_7d, extras);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].label, "5h");
        assert!(windows[0].is_primary_session);
        assert_eq!(windows[1].label, "7d");
        assert!(windows[1].is_primary_weekly);
        assert_eq!(windows[2].label, "3p 7d");
        assert!(!windows[2].is_primary_weekly);
    }

    #[test]
    fn agy_cli_usage_json_parses_gemini_7d_and_5h_windows() {
        let payload = json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "id": "gemini-weekly",
                                    "name": "Weekly Limit Remaining",
                                    "window": "weekly",
                                    "remaining_fraction": 0.6928,
                                    "reset_time": "2026-12-12T21:51:20Z"
                                },
                                {
                                    "id": "gemini-5h",
                                    "name": "Five Hour Limit Remaining",
                                    "window": "5h",
                                    "remaining_fraction": 0.8434,
                                    "reset_time": "2026-12-11T22:05:09Z"
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {
                                    "id": "3p-weekly",
                                    "name": "Weekly Limit Remaining",
                                    "window": "weekly",
                                    "remaining_fraction": 1.0
                                }
                            ]
                        }
                    ]
                }
            }
        });

        let (gem_5h, gem_7d, extras) = parse_gemini_quota_summary(&payload);
        let windows = finalize_gemini_windows(gem_5h, gem_7d, extras);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].label, "5h");
        assert!(windows[0].is_primary_session);
        assert!((windows[0].used_pct - 15.66).abs() < 0.05);
        assert!(windows[0].resets_at.is_some());
        assert_eq!(windows[1].label, "7d");
        assert!(windows[1].is_primary_weekly);
        assert!((windows[1].used_pct - 30.72).abs() < 0.05);
        assert!(windows[1].resets_at.is_some());
        assert_eq!(windows[2].label, "3p 7d");
        assert!(!windows[2].is_primary_weekly);
    }

    #[test]
    fn claude_oauth_max_plan_without_5h_never_adds_fake_5h_window() {
        let payload = json!({
            "limits": [
                {
                    "group": "seven_day",
                    "kind": "usage",
                    "percent": 18.0,
                    "is_active": true,
                    "resets_at": "2026-12-10T00:00:00Z"
                },
                {
                    "group": "seven_day",
                    "kind": "usage",
                    "percent": 4.0,
                    "is_active": true,
                    "scope": { "model": { "display_name": "Fable" } },
                    "resets_at": "2026-12-10T00:00:00Z"
                }
            ]
        });

        let windows = parse_claude_oauth_windows(&payload);
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().all(|w| w.label != "5h"));
        assert!(windows.iter().all(|w| !w.is_primary_session));
        assert_eq!(windows[0].label, "7d");
        assert!(windows[0].is_primary_weekly);
        assert_eq!(windows[1].label, "Fable 7d");
        assert!(!windows[1].is_primary_weekly);
    }

    #[test]
    fn prune_expired_windows_drops_past_resets_and_keeps_active_or_rolling() {
        let now = Utc::now();
        let probe = LiveQuotaProbe {
            windows: vec![
                ProbedWindow {
                    label: "5h".into(),
                    window_minutes: 300,
                    used_pct: 99.0,
                    resets_at: Some(now - Duration::minutes(10)),
                    source: "gemini_quota_api".into(),
                    is_primary_session: true,
                    is_primary_weekly: false,
                },
                ProbedWindow {
                    label: "3p 7d".into(),
                    window_minutes: 7 * 24 * 60,
                    used_pct: 0.0,
                    resets_at: None,
                    source: "gemini_quota_api".into(),
                    is_primary_session: false,
                    is_primary_weekly: true,
                },
                ProbedWindow {
                    label: "7d".into(),
                    window_minutes: 7 * 24 * 60,
                    used_pct: 24.0,
                    resets_at: Some(now + Duration::hours(48)),
                    source: "claude_oauth_usage".into(),
                    is_primary_session: false,
                    is_primary_weekly: true,
                },
            ],
            plan_label: Some("AI Ultra".into()),
            authoritative: true,
            fetched_at_utc: Some(now),
        };

        let pruned = prune_expired_windows(probe, now).expect("active windows remain");
        assert_eq!(pruned.windows.len(), 2);
        assert_eq!(pruned.windows[0].label, "3p 7d");
        assert_eq!(pruned.windows[1].label, "7d");
    }

    #[test]
    fn should_skip_live_probe_does_not_skip_when_cached_windows_are_expired() {
        let now = Utc::now();
        let expired_id = format!("test_expired_probe_{}", Uuid::now_v7().simple());
        let active_id = format!("test_active_probe_{}", Uuid::now_v7().simple());
        {
            let mut m = live_quota_cache().lock().unwrap();
            m.insert(
                expired_id.clone(),
                CachedLiveProbe {
                    fetched_at: Instant::now(),
                    backoff_until: None,
                    probe: Some(LiveQuotaProbe {
                        windows: vec![ProbedWindow {
                            label: "5h".into(),
                            window_minutes: 300,
                            used_pct: 42.0,
                            resets_at: Some(now - Duration::seconds(30)),
                            source: "claude_oauth_usage".into(),
                            is_primary_session: true,
                            is_primary_weekly: false,
                        }],
                        plan_label: Some("Max 20x".into()),
                        authoritative: true,
                        fetched_at_utc: Some(now),
                    }),
                },
            );
            m.insert(
                active_id.clone(),
                CachedLiveProbe {
                    fetched_at: Instant::now(),
                    backoff_until: None,
                    probe: Some(LiveQuotaProbe {
                        windows: vec![ProbedWindow {
                            label: "5h".into(),
                            window_minutes: 300,
                            used_pct: 42.0,
                            resets_at: Some(now + Duration::hours(2)),
                            source: "claude_oauth_usage".into(),
                            is_primary_session: true,
                            is_primary_weekly: false,
                        }],
                        plan_label: Some("Max 20x".into()),
                        authoritative: true,
                        fetched_at_utc: Some(now),
                    }),
                },
            );
        }

        assert!(
            !should_skip_live_probe(&expired_id, &AiProviderKind::Anthropic, false),
            "expired cached windows must trigger an immediate re-probe instead of staying blank until TTL"
        );
        assert!(
            should_skip_live_probe(&active_id, &AiProviderKind::Anthropic, false),
            "fresh unexpired cached windows should still skip redundant live probes"
        );

        let mut m = live_quota_cache().lock().unwrap();
        m.remove(&expired_id);
        m.remove(&active_id);
    }

    #[tokio::test]
    async fn live_quota_in_flight_coalesces_concurrent_force_refresh_probes() {
        let key = format!("test-coalesce-{}", Uuid::now_v7().simple());
        let guard = acquire_live_quota_flight(&key).expect("first caller acquires flight");
        // Second concurrent caller must NOT start a duplicate probe; it gets a waiter rx
        let mut waiter = acquire_live_quota_flight(&key)
            .err()
            .expect("second caller must coalesce onto in-flight probe");
        assert!(!*waiter.borrow());

        // Dropping the guard wakes the waiter immediately and releases the slot
        drop(guard);
        tokio::time::timeout(StdDuration::from_secs(1), waiter.wait_for(|done| *done))
            .await
            .expect("waiter must wake when flight finishes")
            .expect("watch channel should report done");

        // Slot is now free for a subsequent refresh
        let guard2 = acquire_live_quota_flight(&key).expect("slot must be released after drop");
        drop(guard2);
    }
}

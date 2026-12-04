//! Session Limits (Subscriptions) & Unified API Spend Tracking Contracts.
//!
//! - For subscription (`cli_oauth`) integrations (Claude Pro/Max, Codex Plus/Pro, Gemini OAuth),
//!   tracks rolling session window remaining quota, weekly quota, and reset countdowns.
//! - For API key (`api_key`) integrations, tracks per-turn token counts & USD costs and builds
//!   a single unified segmented cost bar (Claude, Gemini, OpenAI, Custom) against a monthly budget.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{AiProviderKind, IntegrationStatus};

/// Whether an AI integration is billed via a rolling subscription quota or pay-as-you-go API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingMode {
    Subscription,
    ApiKey,
}

/// Rolling subscription usage window (e.g. 5-hour session window or 7-day weekly window).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageLimitWindow {
    /// Human-readable window label (e.g. `"5h Session"`, `"7d Weekly"`, `"24h Quota"`).
    pub label: String,
    pub window_minutes: u32,
    /// Percentage of the window quota already consumed (`0.0..=100.0`).
    pub used_pct: f64,
    /// Percentage of the window quota remaining (`0.0..=100.0`).
    pub remaining_pct: f64,
    pub used_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_tokens: Option<u64>,
    pub used_requests: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    /// Data source: `"codex_rate_limits"`, `"session_logs"`, `"tracked_turns"`, or `"manual"`.
    pub source: String,
}

/// Per-integration usage, subscription session limits, and/or API spend summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrationUsageSummary {
    pub integration_id: String,
    pub name: String,
    pub provider: AiProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    pub status: IntegrationStatus,
    pub billing_mode: BillingMode,
    /// Plan tier label (e.g. `"Pro"`, `"Max 5x"`, `"Max 20x"`, `"Plus"`, `"Pay-as-you-go"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_label: Option<String>,
    /// Primary rolling session limit window (populated for subscriptions when active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_window: Option<UsageLimitWindow>,
    /// Secondary weekly limit window (populated for subscriptions when applicable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_window: Option<UsageLimitWindow>,
    /// Full dynamic list of active provider limit windows in provider order
    /// (e.g. `["7d", "Fable 7d"]` for Claude Max 20x or `["5h", "7d"]` for Gemini AI Ultra).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<UsageLimitWindow>,
    /// Total USD spend recorded for this integration in the current billing month.
    pub period_spend_usd: f64,
    /// Optional per-integration monthly spend cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_budget_usd: Option<f64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub request_count: u64,
    pub last_updated_at: DateTime<Utc>,
}

/// One provider segment inside the unified API cost bar (e.g. Claude, Gemini, OpenAI).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiSpendSegment {
    pub provider: AiProviderKind,
    pub provider_key: String,
    pub label: String,
    pub color: String,
    pub spend_usd: f64,
    /// Percentage of total API spend (`0.0..=100.0`).
    pub share_of_spend_pct: f64,
    /// Percentage of the configured monthly API budget (`0.0..=100.0`).
    pub share_of_budget_pct: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub request_count: u64,
    #[serde(default)]
    pub integration_ids: Vec<String>,
}

/// Unified single-bar summary of pay-as-you-go API spend across all providers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiCostBarSummary {
    pub period_label: String,
    pub period_start: DateTime<Utc>,
    pub total_spend_usd: f64,
    pub budget_usd: f64,
    pub remaining_budget_usd: f64,
    pub budget_used_pct: f64,
    #[serde(default)]
    pub segments: Vec<ApiSpendSegment>,
}

/// Full usage & limits payload returned by `GET /api/v1/usage/summary` and `POST /api/v1/usage/refresh`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSummaryResponse {
    pub generated_at: DateTime<Utc>,
    #[serde(default)]
    pub subscriptions: Vec<IntegrationUsageSummary>,
    #[serde(default)]
    pub api_integrations: Vec<IntegrationUsageSummary>,
    pub api_cost_bar: ApiCostBarSummary,
}

/// Single persisted token/cost usage record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub integration_id: String,
    pub provider: AiProviderKind,
    pub billing_mode: BillingMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    pub cost_usd: f64,
    #[serde(default)]
    pub source: String,
    pub created_at: DateTime<Utc>,
}

/// Request to record token/cost usage for an integration (`POST /api/v1/usage/record`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordUsageRequest {
    pub integration_id: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// Optional explicit USD cost (computed from model pricing if omitted).
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub source: Option<String>,
}

/// Per-integration quota/budget configuration persisted in SQLite `usage_settings`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IntegrationUsageConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_window_hours: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_limit_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_limit_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    /// Optional manually synced or externally probed session percentage used (`0..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_session_used_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_session_resets_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_weekly_used_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_weekly_resets_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_at: Option<DateTime<Utc>>,
}

/// Request to update global API budget and/or per-integration subscription limits (`PUT /api/v1/usage/config`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateUsageConfigRequest {
    /// Update the overall monthly API budget displayed on the unified cost bar.
    #[serde(default)]
    pub monthly_api_budget_usd: Option<f64>,
    /// Target integration ID when configuring per-integration plan/limits/overrides.
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub plan_label: Option<String>,
    #[serde(default)]
    pub session_window_hours: Option<u32>,
    #[serde(default)]
    pub session_limit_tokens: Option<u64>,
    #[serde(default)]
    pub weekly_limit_tokens: Option<u64>,
    #[serde(default)]
    pub budget_usd: Option<f64>,
    #[serde(default)]
    pub reported_session_used_pct: Option<f64>,
    #[serde(default)]
    pub reported_session_resets_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reported_weekly_used_pct: Option<f64>,
    #[serde(default)]
    pub reported_weekly_resets_at: Option<DateTime<Utc>>,
    /// If true, clears any previously stored manual percentage overrides for `integration_id`.
    #[serde(default)]
    pub clear_reported_override: bool,
}

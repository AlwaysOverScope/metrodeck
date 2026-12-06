//! Extension & Tool Compatibility Contracts, Pre-Update Simulation, Auto-Upgrade /
//! Auto-Disable Reconciliation, and Isolated Breaking-Change Self-Test Harness.
//!
//! Every Extension and Tool declares what MetroDeck daemon versions, protocol version,
//! and daemon API surfaces it uses (`CompatibilityRequirements`). When MetroDeck updates
//! (or when simulating a breaking daemon update):
//! 1. Compatible tools & extensions stay enabled untouched.
//! 2. Incompatible extensions that have a newer **compatible** version (in the Core Catalog
//!    or at their remote `source_url` manifest) are **automatically upgraded** on update
//!    while preserving user configuration and Vault secrets.
//! 3. Incompatible extensions or standalone tools with **no compatible update** are
//!    **automatically disabled** (along with their synced policy/bridge tools) and marked
//!    with an explicit `auto_disabled_reason`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use metrodeck_protocol::{
    CompatibilityReport, CompatibilityRequirements, CompatibilityState, DeclaredToolPermissions,
    ExtensionActionSpec, ExtensionCatalogItem, ExtensionKind, ExtensionPackage,
    ExtensionPermissionMode, ExtensionRuntime, ExtensionScope, HealthState, PolicyEffect,
    ToolDefinition, ToolTransport,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::extensions::{
    core_catalog_definitions, is_compat_auto_disabled, is_extension_trust_pending,
    mark_extension_trust_pending, semver_is_newer, sync_extension_to_tools_and_policy,
    COMPAT_AUTO_DISABLED_PREFIX,
};
use crate::state::{AppConfig, AppState};
use crate::updater::{SemVer, DAEMON_VERSION, PROTOCOL_VERSION};

/// Canonical list of daemon APIs, runtime contracts, and host capabilities supported by
/// this running `metrodeck-daemon` build.
pub fn daemon_supported_apis() -> Vec<String> {
    vec![
        "daemon.protocol.v1",
        "api.agent_rules.v1",
        "api.approvals.two_phase.v1",
        "api.browser_preview.v1",
        "api.events.sse.v1",
        "api.git.remote_repos.v1",
        "api.git.workspace.v1",
        "api.infra.routing.v1",
        "api.integrations.github.v1",
        "api.integrations.gitlab.v1",
        "api.notes.v1",
        "api.orchestrator.v1",
        "api.policy.v1",
        "api.stt.transcribe.v1",
        "api.vault.extensions.v1",
        "host.udp_broadcast.v1",
        "runtime.builtin.v1",
        "runtime.http.invoke.v1",
        "runtime.mcp.http.v1",
        "runtime.mcp.stdio.v1",
        "runtime.script.json_stdin.v1",
        "tools.exec.json.v1",
        "tools.http.invoke.v1",
        "tools.lockai_spi.v1",
        "tools.unix.invoke.v1",
        "ui.voice_input.v1",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// Target daemon capabilities profile used to evaluate tool/extension compatibility.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonCompatProfile {
    pub daemon_version: String,
    pub protocol_version: u32,
    pub supported_apis: Vec<String>,
}

impl DaemonCompatProfile {
    pub fn current() -> Self {
        Self {
            daemon_version: DAEMON_VERSION.to_string(),
            protocol_version: PROTOCOL_VERSION,
            supported_apis: daemon_supported_apis(),
        }
    }
}

/// Baseline runtime APIs inferred when a legacy/custom extension did not explicitly declare
/// `compatibility.uses_apis` yet.
pub fn default_runtime_apis(runtime: ExtensionRuntime) -> Vec<String> {
    let rt_api = match runtime {
        ExtensionRuntime::Builtin => "runtime.builtin.v1",
        ExtensionRuntime::Script => "runtime.script.json_stdin.v1",
        ExtensionRuntime::Http => "runtime.http.invoke.v1",
        ExtensionRuntime::McpStdio => "runtime.mcp.stdio.v1",
        ExtensionRuntime::McpHttp => "runtime.mcp.http.v1",
    };
    vec!["daemon.protocol.v1".to_string(), rt_api.to_string()]
}

/// Baseline transport APIs inferred when a legacy external tool did not explicitly declare
/// `compatibility.uses_apis` yet.
pub fn default_tool_apis(tool: &ToolDefinition) -> Vec<String> {
    let mut apis = vec!["daemon.protocol.v1".to_string()];
    let transport_api = match tool.transport {
        ToolTransport::Http => "tools.http.invoke.v1",
        ToolTransport::Unix => "tools.unix.invoke.v1",
        ToolTransport::Exec => "tools.exec.json.v1",
        ToolTransport::Builtin => "runtime.builtin.v1",
    };
    apis.push(transport_api.to_string());
    if tool.expose_to_lockai {
        apis.push("tools.lockai_spi.v1".to_string());
    }
    if tool.review_workflow.is_some() {
        apis.push("api.approvals.two_phase.v1".to_string());
    }
    apis
}

/// Resolve effective `CompatibilityRequirements` for an extension (backfilling from catalog or
/// runtime defaults if a legacy persisted record has empty `uses_apis`).
pub fn effective_extension_compatibility(
    ext: &ExtensionPackage,
    catalog: &[ExtensionCatalogItem],
) -> CompatibilityRequirements {
    let mut req = ext.compatibility.clone();
    if req.uses_apis.is_empty() {
        if let Some(cat) = catalog.iter().find(|c| c.id == ext.id) {
            if !cat.compatibility.uses_apis.is_empty() {
                req.uses_apis = cat.compatibility.uses_apis.clone();
            }
            if req.min_daemon_version.is_none() {
                req.min_daemon_version = cat.compatibility.min_daemon_version.clone();
            }
            if req.max_daemon_version.is_none() {
                req.max_daemon_version = cat.compatibility.max_daemon_version.clone();
            }
            if req.protocol_version.is_none() {
                req.protocol_version = cat.compatibility.protocol_version;
            }
        }
    }
    if req.uses_apis.is_empty() {
        req.uses_apis = default_runtime_apis(ext.runtime);
    }
    if req.protocol_version.is_none() {
        req.protocol_version = Some(1);
    }
    req
}

/// Resolve effective `CompatibilityRequirements` for a standalone `ToolDefinition`.
pub fn effective_tool_compatibility(tool: &ToolDefinition) -> CompatibilityRequirements {
    let mut req = tool.compatibility.clone();
    if req.uses_apis.is_empty() {
        req.uses_apis = default_tool_apis(tool);
    }
    if req.protocol_version.is_none() {
        req.protocol_version = Some(1);
    }
    req
}

fn parse_lenient_semver(raw: &str) -> Option<SemVer> {
    let cleaned = raw
        .trim()
        .trim_start_matches(">=")
        .trim_start_matches("<=")
        .trim_start_matches('>')
        .trim_start_matches('<')
        .trim_start_matches('^')
        .trim_start_matches('~')
        .trim();
    if let Some(sv) = SemVer::parse(cleaned) {
        return Some(sv);
    }
    // Support short "0.2" -> "0.2.0"
    let no_v = cleaned.trim_start_matches(['v', 'V']);
    let parts: Vec<&str> = no_v.split('.').collect();
    if parts.len() == 2 {
        let padded = format!("{}.{}.0", parts[0], parts[1]);
        return SemVer::parse(&padded);
    }
    None
}

/// Pure evaluation of a `CompatibilityRequirements` spec against a target `DaemonCompatProfile`.
/// Returns `(is_compatible, reasons, missing_apis)`.
pub fn evaluate_requirements(
    req: &CompatibilityRequirements,
    target: &DaemonCompatProfile,
) -> (bool, Vec<String>, Vec<String>) {
    let mut reasons = Vec::new();
    let mut missing_apis = Vec::new();

    // 1. Protocol version check
    let required_proto = req.protocol_version.unwrap_or(1);
    if required_proto != target.protocol_version {
        reasons.push(format!(
            "Requires daemon protocol v{} (target daemon uses v{})",
            required_proto, target.protocol_version
        ));
    }

    // 2. SemVer min/max daemon version checks
    if let Some(target_ver) = parse_lenient_semver(&target.daemon_version) {
        if let Some(min_raw) = req
            .min_daemon_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(min_ver) = parse_lenient_semver(min_raw) {
                if target_ver < min_ver {
                    reasons.push(format!(
                        "Requires daemon >= v{} (target is v{})",
                        min_raw.trim_start_matches(['v', 'V']),
                        target.daemon_version
                    ));
                }
            }
        }
        if let Some(max_raw) = req
            .max_daemon_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(max_ver) = parse_lenient_semver(max_raw) {
                if target_ver > max_ver {
                    reasons.push(format!(
                        "Supports daemon up to v{} (breaking change in target v{})",
                        max_raw.trim_start_matches(['v', 'V']),
                        target.daemon_version
                    ));
                }
            }
        }
    }

    // 3. Daemon API surface check
    let supported_set: HashSet<&str> = target.supported_apis.iter().map(String::as_str).collect();
    for api in &req.uses_apis {
        let trimmed = api.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !supported_set.contains(trimmed) {
            missing_apis.push(trimmed.to_string());
        }
    }
    if !missing_apis.is_empty() {
        reasons.push(format!(
            "Uses unsupported/removed daemon API(s): {}",
            missing_apis.join(", ")
        ));
    }

    (reasons.is_empty(), reasons, missing_apis)
}

/// Evaluate a single extension against `target`, optionally checking Core dependencies and
/// catalog / remote manifest upgrade candidates.
pub fn evaluate_extension_compatibility(
    ext: &ExtensionPackage,
    target: &DaemonCompatProfile,
    catalog: &[ExtensionCatalogItem],
    core_status_map: &HashMap<String, bool>,
    remote_candidate: Option<&ExtensionPackage>,
) -> CompatibilityReport {
    let eff = effective_extension_compatibility(ext, catalog);
    let (mut compatible, mut reasons, missing_apis) = evaluate_requirements(&eff, target);

    // Check transitive `extends_core` dependencies
    for dep_id in &ext.extends_core {
        if let Some(&dep_ok) = core_status_map.get(dep_id) {
            if !dep_ok {
                compatible = false;
                reasons.push(format!(
                    "Extends core extension '{}' which is incompatible or disabled on v{}",
                    dep_id, target.daemon_version
                ));
            }
        }
    }

    if compatible {
        return CompatibilityReport {
            state: CompatibilityState::Compatible,
            compatible: true,
            target_daemon_version: target.daemon_version.clone(),
            target_protocol_version: target.protocol_version,
            reasons: Vec::new(),
            missing_apis: Vec::new(),
            auto_upgrade_version: None,
            auto_upgrade_source: None,
        };
    }

    // Extension is incompatible with target — check if a compatible newer version exists!
    // 1. Check Core Catalog
    if let Some(cat) = catalog.iter().find(|c| c.id == ext.id) {
        if semver_is_newer(&cat.version, &ext.version) {
            let cat_compat = if cat.compatibility.uses_apis.is_empty() {
                CompatibilityRequirements {
                    uses_apis: default_runtime_apis(cat.runtime),
                    protocol_version: Some(cat.compatibility.protocol_version.unwrap_or(1)),
                    ..cat.compatibility.clone()
                }
            } else {
                cat.compatibility.clone()
            };
            let (cand_ok, _, _) = evaluate_requirements(&cat_compat, target);
            if cand_ok {
                return CompatibilityReport {
                    state: CompatibilityState::AutoUpgradeAvailable,
                    compatible: false,
                    target_daemon_version: target.daemon_version.clone(),
                    target_protocol_version: target.protocol_version,
                    reasons,
                    missing_apis,
                    auto_upgrade_version: Some(cat.version.clone()),
                    auto_upgrade_source: Some("core_catalog".to_string()),
                };
            }
        }
    }

    // 2. Check fetched remote manifest candidate (if provided)
    if let Some(remote) = remote_candidate {
        if semver_is_newer(&remote.version, &ext.version) {
            let rem_compat = effective_extension_compatibility(remote, catalog);
            let (cand_ok, _, _) = evaluate_requirements(&rem_compat, target);
            let deps_ok = remote
                .extends_core
                .iter()
                .all(|dep| *core_status_map.get(dep).unwrap_or(&true));
            if cand_ok && deps_ok {
                return CompatibilityReport {
                    state: CompatibilityState::AutoUpgradeAvailable,
                    compatible: false,
                    target_daemon_version: target.daemon_version.clone(),
                    target_protocol_version: target.protocol_version,
                    reasons,
                    missing_apis,
                    auto_upgrade_version: Some(remote.version.clone()),
                    auto_upgrade_source: Some("remote_manifest".to_string()),
                };
            } else {
                reasons.push(format!(
                    "Available remote version v{} is also incompatible with daemon v{}",
                    remote.version, target.daemon_version
                ));
            }
        }
    }

    CompatibilityReport {
        state: CompatibilityState::Incompatible,
        compatible: false,
        target_daemon_version: target.daemon_version.clone(),
        target_protocol_version: target.protocol_version,
        reasons,
        missing_apis,
        auto_upgrade_version: None,
        auto_upgrade_source: None,
    }
}

/// Evaluate a standalone `ToolDefinition` against `target`.
pub fn evaluate_tool_compatibility(
    tool: &ToolDefinition,
    target: &DaemonCompatProfile,
) -> CompatibilityReport {
    let eff = effective_tool_compatibility(tool);
    let (compatible, reasons, missing_apis) = evaluate_requirements(&eff, target);
    CompatibilityReport {
        state: if compatible {
            CompatibilityState::Compatible
        } else {
            CompatibilityState::Incompatible
        },
        compatible,
        target_daemon_version: target.daemon_version.clone(),
        target_protocol_version: target.protocol_version,
        reasons,
        missing_apis,
        auto_upgrade_version: None,
        auto_upgrade_source: None,
    }
}

const MAX_REMOTE_MANIFEST_BYTES: usize = 1024 * 1024;

async fn fetch_remote_manifest(
    url: &str,
    allowed_selftest_addr: Option<std::net::SocketAddr>,
) -> Result<ExtensionPackage, String> {
    let trimmed = url.trim();
    let is_selftest_target = allowed_selftest_addr.is_some_and(|addr| {
        reqwest::Url::parse(trimmed)
            .ok()
            .is_some_and(|u| {
                u.scheme() == "http"
                    && u.host_str() == Some("127.0.0.1")
                    && u.port() == Some(addr.port())
            })
    });
    let (parsed, client) = if is_selftest_target {
        let parsed = crate::extensions::validate_outbound_http_url(trimmed, &[])?;
        let client = crate::net_security::build_lan_http_client(Duration::from_secs(8), false)?;
        (parsed, client)
    } else {
        let parsed = crate::extensions::validate_outbound_remote_http_url(trimmed, &[])?;
        let client = crate::net_security::build_remote_http_client(Duration::from_secs(8))?;
        (parsed, client)
    };
    let resp = client
        .get(parsed)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("fetch manifest failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("manifest returned HTTP {}", resp.status()));
    }
    let bytes =
        crate::net_security::read_bounded_response_bytes(resp, MAX_REMOTE_MANIFEST_BYTES).await?;
    serde_json::from_slice::<ExtensionPackage>(&bytes)
        .map_err(|e| format!("invalid manifest JSON: {e}"))
}

// ============================================================================
// Reconciliation & Simulation Results
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionCompatibilityAction {
    pub id: String,
    pub name: String,
    pub kind: ExtensionKind,
    pub current_version: String,
    pub uses_apis: Vec<String>,
    pub min_daemon_version: Option<String>,
    pub max_daemon_version: Option<String>,
    pub protocol_version: Option<u32>,
    pub extends_core: Vec<String>,
    pub enabled_before: bool,
    pub enabled_after: bool,
    /// `"kept"` | `"would_upgrade"` | `"upgraded"` | `"would_disable"` | `"disabled"` | `"already_disabled"` | `"re_enabled"`
    pub action_taken: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgraded_to: Option<String>,
    pub report: CompatibilityReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCompatibilityAction {
    pub name: String,
    pub provider_id: String,
    pub version: String,
    pub uses_apis: Vec<String>,
    pub min_daemon_version: Option<String>,
    pub max_daemon_version: Option<String>,
    pub protocol_version: Option<u32>,
    pub enabled_before: bool,
    pub enabled_after: bool,
    /// `"kept"` | `"would_disable"` | `"disabled"` | `"already_disabled"` | `"re_enabled"`
    pub action_taken: String,
    pub report: CompatibilityReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatibilitySummary {
    pub total_checked: usize,
    pub compatible_count: usize,
    pub auto_upgraded_count: usize,
    pub auto_disabled_count: usize,
    pub already_disabled_count: usize,
    pub re_enabled_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatibilityReconciliationResult {
    pub target: DaemonCompatProfile,
    pub applied: bool,
    pub extensions: Vec<ExtensionCompatibilityAction>,
    pub tools: Vec<ToolCompatibilityAction>,
    pub summary: CompatibilitySummary,
}

fn apply_catalog_upgrade_fields(ext: &mut ExtensionPackage, item: &ExtensionCatalogItem) {
    ext.name = item.name.clone();
    ext.version = item.version.clone();
    ext.description = item.description.clone();
    ext.extends_core = item.extends_core.clone();
    ext.actions = item.actions.clone();
    ext.config_schema = item.config_schema.clone();
    ext.secret_fields = item.secret_fields.clone();
    ext.compatibility = item.compatibility.clone();
    ext.tags = item.tags.clone();
    for field in &item.config_schema {
        if !ext.config_values.contains_key(&field.key) {
            if let Some(dv) = &field.default_value {
                ext.config_values.insert(field.key.clone(), dv.clone());
            }
        }
    }
    ext.updated_at = Utc::now();
}

fn apply_remote_upgrade_fields(ext: &mut ExtensionPackage, remote: &ExtensionPackage) {
    ext.name = remote.name.clone();
    ext.version = remote.version.clone();
    ext.description = remote.description.clone();
    ext.extends_core = remote.extends_core.clone();
    ext.actions = remote.actions.clone();
    ext.config_schema = remote.config_schema.clone();
    ext.secret_fields = remote.secret_fields.clone();
    ext.required_domains = remote.required_domains.clone();
    ext.compatibility = remote.compatibility.clone();
    ext.tags = remote.tags.clone();
    // Security (SRV-R3-C3): NEVER overwrite operator-approved `endpoint` or `args` during
    // automated remote compatibility reconciliation.
    for field in &remote.config_schema {
        if !ext.config_values.contains_key(&field.key) {
            if let Some(dv) = &field.default_value {
                ext.config_values.insert(field.key.clone(), dv.clone());
            }
        }
    }
    ext.updated_at = Utc::now();
}

/// Evaluate (and optionally enforce) compatibility for ALL installed extensions and standalone
/// tools against `target`.
///
/// - When `apply_changes == true`:
///   - Incompatible extensions with a compatible update in `catalog` or `source_url` are
///     **automatically upgraded** and kept/re-enabled.
///   - Incompatible extensions or standalone tools without a compatible update are
///     **automatically disabled** (`enabled = false`, `auto_disabled_reason = Some(...)`),
///     and synced extension tools are updated to disabled/`Deny`.
/// - When `apply_changes == false`: pure dry-run preview (mutates nothing).
pub async fn reconcile_compatibility(
    state: &AppState,
    target: &DaemonCompatProfile,
    catalog_override: Option<&[ExtensionCatalogItem]>,
    apply_changes: bool,
    fetch_remote_manifests: bool,
) -> CompatibilityReconciliationResult {
    reconcile_compatibility_inner(
        state,
        target,
        catalog_override,
        apply_changes,
        fetch_remote_manifests,
        None,
    )
    .await
}

async fn reconcile_compatibility_inner(
    state: &AppState,
    target: &DaemonCompatProfile,
    catalog_override: Option<&[ExtensionCatalogItem]>,
    apply_changes: bool,
    fetch_remote_manifests: bool,
    allowed_selftest_addr: Option<std::net::SocketAddr>,
) -> CompatibilityReconciliationResult {
    let owned_catalog;
    let catalog: &[ExtensionCatalogItem] = match catalog_override {
        Some(c) => c,
        None => {
            owned_catalog = core_catalog_definitions();
            &owned_catalog
        }
    };

    let mut installed = state.store.list_extensions().unwrap_or_default();
    // Evaluate Core extensions first so Custom extensions with `extends_core` see accurate status!
    installed.sort_by_key(|e| if e.kind == ExtensionKind::Core { 0 } else { 1 });

    let installed_ext_ids: HashSet<String> = installed.iter().map(|e| e.id.clone()).collect();
    let mut core_status_map: HashMap<String, bool> = HashMap::new();
    let mut ext_actions = Vec::new();

    for mut ext in installed {
        let enabled_before = ext.enabled;
        let current_version = ext.version.clone();
        let eff = effective_extension_compatibility(&ext, catalog);

        // First quick check without network; only fetch remote manifest if incompatible (or if
        // checking remote upgrades for an extension with `source_url`).
        let prelim = evaluate_extension_compatibility(&ext, target, catalog, &core_status_map, None);
        let remote_candidate = if fetch_remote_manifests
            && prelim.state == CompatibilityState::Incompatible
        {
            if let Some(url) = ext.source_url.as_deref().filter(|u| !u.trim().is_empty()) {
                fetch_remote_manifest(url, allowed_selftest_addr).await.ok()
            } else {
                None
            }
        } else {
            None
        };

        let report = evaluate_extension_compatibility(
            &ext,
            target,
            catalog,
            &core_status_map,
            remote_candidate.as_ref(),
        );

        let mut action_taken = "kept".to_string();
        let mut upgraded_to: Option<String> = None;
        let mut enabled_after = enabled_before;

        match report.state {
            CompatibilityState::Compatible => {
                // Only auto-re-enable when disabled solely for compatibility — NEVER clear
                // `trust_pending` or non-compatibility quarantine states!
                if !is_extension_trust_pending(&ext)
                    && is_compat_auto_disabled(ext.auto_disabled_reason.as_deref())
                {
                    if apply_changes {
                        ext.enabled = true;
                        ext.auto_disabled_reason = None;
                        ext.health = HealthState::Healthy;
                        ext.health_detail = Some(format!(
                            "Compatible with daemon v{} (auto-re-enabled)",
                            target.daemon_version
                        ));
                        if let Ok((saved, _)) = state.store.upsert_extension(ext.clone()) {
                            let _ = sync_extension_to_tools_and_policy(state, &saved);
                        }
                        action_taken = "re_enabled".to_string();
                        enabled_after = true;
                    } else {
                        action_taken = "kept".to_string();
                    }
                }
                if ext.kind == ExtensionKind::Core {
                    core_status_map.insert(ext.id.clone(), enabled_after);
                }
            }
            CompatibilityState::AutoUpgradeAvailable => {
                let target_ver = report.auto_upgrade_version.clone().unwrap_or_default();
                upgraded_to = Some(target_ver.clone());
                let was_trust_pending = is_extension_trust_pending(&ext);
                let was_compat_auto_disabled =
                    !was_trust_pending && is_compat_auto_disabled(ext.auto_disabled_reason.as_deref());
                let is_remote_local_exec = report.auto_upgrade_source.as_deref()
                    != Some("core_catalog")
                    && (matches!(
                        ext.runtime,
                        ExtensionRuntime::Script | ExtensionRuntime::McpStdio
                    ) || remote_candidate.as_ref().is_some_and(|r| {
                        matches!(
                            r.runtime,
                            ExtensionRuntime::Script | ExtensionRuntime::McpStdio
                        )
                    }));
                if apply_changes {
                    if report.auto_upgrade_source.as_deref() == Some("core_catalog") {
                        if let Some(item) = catalog.iter().find(|c| c.id == ext.id) {
                            apply_catalog_upgrade_fields(&mut ext, item);
                        }
                    } else if let Some(ref remote) = remote_candidate {
                        apply_remote_upgrade_fields(&mut ext, remote);
                    }
                    if is_remote_local_exec {
                        // Never auto-enable Script/McpStdio extensions during remote reconciliation.
                        mark_extension_trust_pending(
                            &mut ext,
                            "remote upgrade for local-exec extension requires explicit operator confirmation",
                        );
                        ext.health = HealthState::Warning;
                        ext.health_detail = Some(format!(
                            "Updated metadata v{} → v{} (quarantined pending operator confirmation)",
                            current_version, ext.version
                        ));
                    } else if was_trust_pending {
                        // Preserve quarantine state across upgrades!
                        ext.enabled = false;
                        ext.health = HealthState::Warning;
                    } else {
                        ext.auto_disabled_reason = None;
                        if enabled_before || was_compat_auto_disabled {
                            ext.enabled = true;
                        }
                        ext.health = HealthState::Healthy;
                        ext.health_detail = Some(format!(
                            "Auto-updated v{} → v{} for daemon v{} compatibility",
                            current_version, ext.version, target.daemon_version
                        ));
                    }
                    enabled_after = ext.enabled;
                    if let Ok((saved, _)) = state.store.upsert_extension(ext.clone()) {
                        let _ = sync_extension_to_tools_and_policy(state, &saved);
                    }
                    let _ = state.store.append_event(
                        "extension.compatibility_upgraded",
                        None,
                        None,
                        json!({
                            "extension_id": ext.id,
                            "name": ext.name,
                            "from_version": current_version,
                            "to_version": ext.version,
                            "target_daemon_version": target.daemon_version,
                            "source": report.auto_upgrade_source,
                        }),
                    );
                    action_taken = "upgraded".to_string();
                } else {
                    enabled_after = !is_remote_local_exec
                        && !was_trust_pending
                        && (enabled_before || was_compat_auto_disabled);
                    action_taken = "would_upgrade".to_string();
                }
                if ext.kind == ExtensionKind::Core {
                    core_status_map.insert(ext.id.clone(), enabled_after);
                }
            }
            CompatibilityState::Incompatible => {
                enabled_after = false;
                let reason_text = report.reasons.join("; ");
                if apply_changes {
                    let was_trust_pending = is_extension_trust_pending(&ext);
                    ext.enabled = false;
                    if !was_trust_pending {
                        ext.auto_disabled_reason =
                            Some(format!("{COMPAT_AUTO_DISABLED_PREFIX}{reason_text}"));
                    }
                    ext.health = HealthState::Warning;
                    ext.health_detail = Some(format!(
                        "Auto-disabled (incompatible with daemon v{}): {}",
                        target.daemon_version, reason_text
                    ));
                    if let Ok((saved, _)) = state.store.upsert_extension(ext.clone()) {
                        let _ = sync_extension_to_tools_and_policy(state, &saved);
                    }
                    if enabled_before {
                        let _ = state.store.append_event(
                            "extension.compatibility_disabled",
                            None,
                            None,
                            json!({
                                "extension_id": ext.id,
                                "name": ext.name,
                                "version": current_version,
                                "target_daemon_version": target.daemon_version,
                                "reasons": report.reasons,
                                "missing_apis": report.missing_apis,
                            }),
                        );
                    }
                    action_taken = if enabled_before {
                        "disabled".to_string()
                    } else {
                        "already_disabled".to_string()
                    };
                } else {
                    action_taken = if enabled_before {
                        "would_disable".to_string()
                    } else {
                        "already_disabled".to_string()
                    };
                }
                if ext.kind == ExtensionKind::Core {
                    core_status_map.insert(ext.id.clone(), false);
                }
            }
        }

        ext_actions.push(ExtensionCompatibilityAction {
            id: ext.id,
            name: ext.name,
            kind: ext.kind,
            current_version,
            uses_apis: eff.uses_apis,
            min_daemon_version: eff.min_daemon_version,
            max_daemon_version: eff.max_daemon_version,
            protocol_version: eff.protocol_version,
            extends_core: ext.extends_core,
            enabled_before,
            enabled_after,
            action_taken,
            upgraded_to,
            report,
        });
    }

    // Evaluate standalone external tools (tools not owned by an installed ExtensionPackage)
    let all_tools = state.store.list_tools().unwrap_or_default();
    let mut tool_actions = Vec::new();
    for mut tool in all_tools {
        if installed_ext_ids.contains(&tool.provider_id) {
            continue;
        }
        let enabled_before = tool.enabled;
        let eff = effective_tool_compatibility(&tool);
        let report = evaluate_tool_compatibility(&tool, target);

        let mut action_taken = "kept".to_string();
        let mut enabled_after = enabled_before;

        if report.compatible {
            if is_compat_auto_disabled(tool.auto_disabled_reason.as_deref()) && apply_changes {
                tool.enabled = true;
                tool.auto_disabled_reason = None;
                let _ = state.store.upsert_tool(tool.clone());
                action_taken = "re_enabled".to_string();
                enabled_after = true;
            }
        } else {
            enabled_after = false;
            if apply_changes {
                tool.enabled = false;
                tool.auto_disabled_reason =
                    Some(format!("{COMPAT_AUTO_DISABLED_PREFIX}{}", report.reasons.join("; ")));
                let _ = state.store.upsert_tool(tool.clone());
                if enabled_before {
                    let _ = state.store.append_event(
                        "tool.compatibility_disabled",
                        None,
                        None,
                        json!({
                            "tool_name": tool.name,
                            "provider_id": tool.provider_id,
                            "version": tool.version,
                            "target_daemon_version": target.daemon_version,
                            "reasons": report.reasons,
                            "missing_apis": report.missing_apis,
                        }),
                    );
                }
                action_taken = if enabled_before {
                    "disabled".to_string()
                } else {
                    "already_disabled".to_string()
                };
            } else {
                action_taken = if enabled_before {
                    "would_disable".to_string()
                } else {
                    "already_disabled".to_string()
                };
            }
        }

        tool_actions.push(ToolCompatibilityAction {
            name: tool.name,
            provider_id: tool.provider_id,
            version: tool.version,
            uses_apis: eff.uses_apis,
            min_daemon_version: eff.min_daemon_version,
            max_daemon_version: eff.max_daemon_version,
            protocol_version: eff.protocol_version,
            enabled_before,
            enabled_after,
            action_taken,
            report,
        });
    }

    let mut compatible_count = 0usize;
    let mut auto_upgraded_count = 0usize;
    let mut auto_disabled_count = 0usize;
    let mut already_disabled_count = 0usize;
    let mut re_enabled_count = 0usize;

    for a in &ext_actions {
        match a.action_taken.as_str() {
            "kept" => compatible_count += 1,
            "re_enabled" => {
                compatible_count += 1;
                re_enabled_count += 1;
            }
            "upgraded" | "would_upgrade" => auto_upgraded_count += 1,
            "disabled" | "would_disable" => auto_disabled_count += 1,
            "already_disabled" => already_disabled_count += 1,
            _ => {}
        }
    }
    for a in &tool_actions {
        match a.action_taken.as_str() {
            "kept" => compatible_count += 1,
            "re_enabled" => {
                compatible_count += 1;
                re_enabled_count += 1;
            }
            "disabled" | "would_disable" => auto_disabled_count += 1,
            "already_disabled" => already_disabled_count += 1,
            _ => {}
        }
    }

    let total_checked = ext_actions.len() + tool_actions.len();

    CompatibilityReconciliationResult {
        target: target.clone(),
        applied: apply_changes,
        extensions: ext_actions,
        tools: tool_actions,
        summary: CompatibilitySummary {
            total_checked,
            compatible_count,
            auto_upgraded_count,
            auto_disabled_count,
            already_disabled_count,
            re_enabled_count,
        },
    }
}

/// Synchronous boot-time reconciliation against the currently running daemon binary
/// (handles Core catalog auto-upgrades and local auto-disables immediately during startup).
pub fn reconcile_compatibility_sync_on_startup(state: &AppState) {
    let target = DaemonCompatProfile::current();
    let catalog = core_catalog_definitions();
    let mut installed = state.store.list_extensions().unwrap_or_default();
    installed.sort_by_key(|e| if e.kind == ExtensionKind::Core { 0 } else { 1 });
    let installed_ext_ids: HashSet<String> = installed.iter().map(|e| e.id.clone()).collect();
    let mut core_status_map: HashMap<String, bool> = HashMap::new();

    for mut ext in installed {
        let report =
            evaluate_extension_compatibility(&ext, &target, &catalog, &core_status_map, None);
        match report.state {
            CompatibilityState::Compatible => {
                if !is_extension_trust_pending(&ext)
                    && is_compat_auto_disabled(ext.auto_disabled_reason.as_deref())
                {
                    ext.enabled = true;
                    ext.auto_disabled_reason = None;
                    ext.health = HealthState::Healthy;
                    ext.health_detail = Some(format!(
                        "Compatible with daemon v{} (auto-re-enabled)",
                        target.daemon_version
                    ));
                    if let Ok((saved, _)) = state.store.upsert_extension(ext.clone()) {
                        let _ = sync_extension_to_tools_and_policy(state, &saved);
                    }
                }
                if ext.kind == ExtensionKind::Core {
                    core_status_map.insert(ext.id.clone(), ext.enabled);
                }
            }
            CompatibilityState::AutoUpgradeAvailable => {
                if report.auto_upgrade_source.as_deref() == Some("core_catalog") {
                    if let Some(item) = catalog.iter().find(|c| c.id == ext.id) {
                        let prev = ext.version.clone();
                        let was_trust_pending = is_extension_trust_pending(&ext);
                        let was_compat_auto_disabled = !was_trust_pending
                            && is_compat_auto_disabled(ext.auto_disabled_reason.as_deref());
                        apply_catalog_upgrade_fields(&mut ext, item);
                        if !was_trust_pending {
                            ext.auto_disabled_reason = None;
                            if ext.enabled || was_compat_auto_disabled {
                                ext.enabled = true;
                            }
                            ext.health = HealthState::Healthy;
                            ext.health_detail = Some(format!(
                                "Auto-updated v{} → v{} on startup for daemon v{}",
                                prev, ext.version, target.daemon_version
                            ));
                        } else {
                            ext.enabled = false;
                        }
                        if let Ok((saved, _)) = state.store.upsert_extension(ext.clone()) {
                            let _ = sync_extension_to_tools_and_policy(state, &saved);
                        }
                    }
                }
                if ext.kind == ExtensionKind::Core {
                    core_status_map.insert(ext.id.clone(), ext.enabled);
                }
            }
            CompatibilityState::Incompatible => {
                // If it has a `source_url`, still disable immediately on boot so broken actions
                // cannot fire before the async remote manifest check upgrades/re-enables it!
                if ext.enabled || ext.auto_disabled_reason.is_none() {
                    let was_trust_pending = is_extension_trust_pending(&ext);
                    let reason_text = report.reasons.join("; ");
                    ext.enabled = false;
                    if !was_trust_pending {
                        ext.auto_disabled_reason =
                            Some(format!("{COMPAT_AUTO_DISABLED_PREFIX}{reason_text}"));
                    }
                    ext.health = HealthState::Warning;
                    ext.health_detail = Some(format!(
                        "Auto-disabled (incompatible with daemon v{}): {}",
                        target.daemon_version, reason_text
                    ));
                    if let Ok((saved, _)) = state.store.upsert_extension(ext.clone()) {
                        let _ = sync_extension_to_tools_and_policy(state, &saved);
                    }
                }
                if ext.kind == ExtensionKind::Core {
                    core_status_map.insert(ext.id.clone(), false);
                }
            }
        }
    }

    for mut tool in state.store.list_tools().unwrap_or_default() {
        if installed_ext_ids.contains(&tool.provider_id) {
            continue;
        }
        let report = evaluate_tool_compatibility(&tool, &target);
        if !report.compatible && (tool.enabled || tool.auto_disabled_reason.is_none()) {
            tool.enabled = false;
            tool.auto_disabled_reason =
                Some(format!("{COMPAT_AUTO_DISABLED_PREFIX}{}", report.reasons.join("; ")));
            let _ = state.store.upsert_tool(tool);
        } else if report.compatible && is_compat_auto_disabled(tool.auto_disabled_reason.as_deref()) {
            tool.enabled = true;
            tool.auto_disabled_reason = None;
            let _ = state.store.upsert_tool(tool);
        }
    }
}

// ============================================================================
// Isolated End-to-End Breaking-Compatibility Self-Test Harness
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfTestScenarioResult {
    pub id: String,
    pub title: String,
    pub passed: bool,
    pub expected: String,
    pub actual: String,
    pub uses_apis: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatibilitySelfTestReport {
    pub ok: bool,
    pub duration_ms: u64,
    pub simulated_target: DaemonCompatProfile,
    pub scenarios: Vec<SelfTestScenarioResult>,
}

/// Runs a completely isolated, zero-mutation end-to-end test inside an in-memory SQLite store
/// and an ephemeral loopback mock manifest HTTP server (`127.0.0.1:0`) proving all breaking
/// compatibility behaviors:
/// 1. Compatible extension stays enabled untouched.
/// 2. Incompatible extension with a compatible remote manifest update auto-upgrades & stays enabled.
/// 3. Incompatible core extension with a compatible catalog update auto-upgrades & preserves config.
/// 4. Incompatible extension with NO compatible update is auto-disabled (along with its tools).
/// 5. Incompatible standalone external tool using a removed API is auto-disabled.
pub async fn run_compatibility_self_test() -> CompatibilitySelfTestReport {
    let started = Instant::now();
    let target = DaemonCompatProfile {
        daemon_version: "2.0.0".to_string(),
        protocol_version: 2,
        supported_apis: vec![
            "daemon.protocol.v2".to_string(),
            "api.policy.v2".to_string(),
            "api.stt.transcribe.v2".to_string(),
            "runtime.http.invoke.v2".to_string(),
            "runtime.builtin.v2".to_string(),
        ],
    };

    let tmp_dir =
        std::env::temp_dir().join(format!("mdt-compat-selftest-{}", Uuid::now_v7().simple()));
    let cfg = AppConfig {
        credentials_dir: tmp_dir.join("credentials"),
        workspaces_dir: tmp_dir.join("workspaces"),
        db_path: tmp_dir.join("selftest.db"),
        enable_local_agent_exec: false,
        ..AppConfig::default()
    };
    let store = match metrodeck_store::Store::open_in_memory() {
        Ok(s) => s,
        Err(e) => {
            return CompatibilitySelfTestReport {
                ok: false,
                duration_ms: started.elapsed().as_millis() as u64,
                simulated_target: target,
                scenarios: vec![SelfTestScenarioResult {
                    id: "setup".into(),
                    title: "Initialize isolated store".into(),
                    passed: false,
                    expected: "In-memory store opened".into(),
                    actual: format!("Failed: {e}"),
                    uses_apis: vec![],
                }],
            };
        }
    };
    let test_state = AppState::new(cfg, store);

    // Clear default seeded extensions so the sandbox only holds our deterministic fixtures.
    for existing in test_state.store.list_extensions().unwrap_or_default() {
        let _ = test_state.store.delete_extension(&existing.id);
        crate::extensions::cleanup_extension_tools_and_policy(&test_state, &existing.id);
    }

    // Spin up ephemeral local HTTP server serving two extension manifests:
    // - `/compatible-v2.json`: compatible v2.0.0 update for `ext.remote_upgradable`
    // - `/still-broken-v1_1.json`: v1.1.0 update that is STILL incompatible for `ext.remote_broken`
    let now = Utc::now();
    let remote_v2_manifest = ExtensionPackage {
        id: "ext.remote_upgradable".into(),
        name: "Remote Webhook Sync".into(),
        version: "2.0.0".into(),
        available_version: None,
        update_available: false,
        description: "Updated for MetroDeck v2 protocol & HTTP invoke v2.".into(),
        kind: ExtensionKind::Custom,
        runtime: ExtensionRuntime::Http,
        extends_core: vec![],
        source_url: None,
        endpoint: "http://127.0.0.1:9999/v2".into(),
        args: vec![],
        target_infra_id: None,
        enabled: true,
        permission_mode: ExtensionPermissionMode::AutoAllow,
        scope: ExtensionScope::AllProjects,
        project_ids: vec![],
        config_schema: vec![],
        config_values: BTreeMap::new(),
        secret_fields: vec![],
        actions: vec![ExtensionActionSpec {
            name: "webhook_sync.push_v2".into(),
            description: "Push event via v2 protocol".into(),
            args_hint: "{}".into(),
            default_effect: Some(PolicyEffect::Allow),
            expose_to_lockai: true,
            review_workflow: None,
        }],
        required_domains: vec![],
        compatibility: CompatibilityRequirements {
            min_daemon_version: Some("2.0.0".into()),
            max_daemon_version: None,
            protocol_version: Some(2),
            uses_apis: vec![
                "daemon.protocol.v2".into(),
                "runtime.http.invoke.v2".into(),
            ],
            min_sdk_version: None,
        },
        compatibility_report: None,
        auto_disabled_reason: None,
        health: HealthState::Healthy,
        health_detail: None,
        tags: vec!["selftest".into()],
        installed_at: now,
        updated_at: now,
    };

    let remote_still_broken = ExtensionPackage {
        id: "ext.remote_broken".into(),
        name: "Legacy Script Bridge".into(),
        version: "1.1.0".into(),
        available_version: None,
        update_available: false,
        description: "Minor bump still requiring removed v1 APIs.".into(),
        kind: ExtensionKind::Custom,
        runtime: ExtensionRuntime::Script,
        extends_core: vec![],
        source_url: None,
        endpoint: "sh".into(),
        args: vec![],
        target_infra_id: None,
        enabled: true,
        permission_mode: ExtensionPermissionMode::AskApproval,
        scope: ExtensionScope::AllProjects,
        project_ids: vec![],
        config_schema: vec![],
        config_values: BTreeMap::new(),
        secret_fields: vec![],
        actions: vec![ExtensionActionSpec {
            name: "legacy_bridge.run".into(),
            description: "Legacy action".into(),
            args_hint: "{}".into(),
            default_effect: Some(PolicyEffect::RequireApproval),
            expose_to_lockai: true,
            review_workflow: None,
        }],
        required_domains: vec![],
        compatibility: CompatibilityRequirements {
            min_daemon_version: Some("0.1.0".into()),
            max_daemon_version: Some("1.9.9".into()),
            protocol_version: Some(1),
            uses_apis: vec![
                "daemon.protocol.v1".into(),
                "runtime.script.json_stdin.v1".into(),
            ],
            min_sdk_version: None,
        },
        compatibility_report: None,
        auto_disabled_reason: None,
        health: HealthState::Healthy,
        health_detail: None,
        tags: vec!["selftest".into()],
        installed_at: now,
        updated_at: now,
    };

    let mock_v2_json = serde_json::to_value(&remote_v2_manifest).unwrap_or(Value::Null);
    let mock_broken_json = serde_json::to_value(&remote_still_broken).unwrap_or(Value::Null);

    let mock_router = Router::new()
        .route(
            "/compatible-v2.json",
            get(move || {
                let body = mock_v2_json.clone();
                async move { Json(body) }
            }),
        )
        .route(
            "/still-broken-v1_1.json",
            get(move || {
                let body = mock_broken_json.clone();
                async move { Json(body) }
            }),
        );

    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return CompatibilitySelfTestReport {
                ok: false,
                duration_ms: started.elapsed().as_millis() as u64,
                simulated_target: target,
                scenarios: vec![SelfTestScenarioResult {
                    id: "mock_server".into(),
                    title: "Bind ephemeral loopback manifest server".into(),
                    passed: false,
                    expected: "Loopback server bound".into(),
                    actual: format!("Failed: {e}"),
                    uses_apis: vec![],
                }],
            };
        }
    };
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    // Fixture 1: Already compatible extension
    let ext_compat = ExtensionPackage {
        id: "ext.already_compatible".into(),
        name: "Forward-Ready Extension".into(),
        version: "2.0.0".into(),
        available_version: None,
        update_available: false,
        description: "Already supports daemon v2.".into(),
        kind: ExtensionKind::Custom,
        runtime: ExtensionRuntime::Http,
        extends_core: vec![],
        source_url: None,
        endpoint: "http://127.0.0.1:9998".into(),
        args: vec![],
        target_infra_id: None,
        enabled: true,
        permission_mode: ExtensionPermissionMode::AutoAllow,
        scope: ExtensionScope::AllProjects,
        project_ids: vec![],
        config_schema: vec![],
        config_values: BTreeMap::new(),
        secret_fields: vec![],
        actions: vec![ExtensionActionSpec {
            name: "forward.ping".into(),
            description: "Ping".into(),
            args_hint: "{}".into(),
            default_effect: Some(PolicyEffect::Allow),
            expose_to_lockai: true,
            review_workflow: None,
        }],
        required_domains: vec![],
        compatibility: CompatibilityRequirements {
            min_daemon_version: Some("1.0.0".into()),
            max_daemon_version: None,
            protocol_version: Some(2),
            uses_apis: vec!["daemon.protocol.v2".into(), "runtime.http.invoke.v2".into()],
            min_sdk_version: None,
        },
        compatibility_report: None,
        auto_disabled_reason: None,
        health: HealthState::Healthy,
        health_detail: None,
        tags: vec!["selftest".into()],
        installed_at: now,
        updated_at: now,
    };

    // Fixture 2: Broken on v2.0.0, but remote manifest has compatible v2.0.0
    let mut ext_upgradable = remote_v2_manifest.clone();
    ext_upgradable.version = "1.0.0".into();
    ext_upgradable.source_url = Some(format!("http://{addr}/compatible-v2.json"));
    ext_upgradable
        .config_values
        .insert("custom_key".into(), json!("preserve-me"));
    ext_upgradable.compatibility = CompatibilityRequirements {
        min_daemon_version: Some("0.2.0".into()),
        max_daemon_version: Some("1.9.9".into()),
        protocol_version: Some(1),
        uses_apis: vec!["daemon.protocol.v1".into(), "runtime.http.invoke.v1".into()],
        min_sdk_version: None,
    };

    // Fixture 3: Core extension broken on v2.0.0, simulated Core Catalog has compatible v2.0.0
    let ext_core_stt_v1 = ExtensionPackage {
        id: "core.stt".into(),
        name: "Voice & Speech (Mic / STT)".into(),
        version: "1.1.0".into(),
        available_version: None,
        update_available: false,
        description: "Legacy STT v1".into(),
        kind: ExtensionKind::Core,
        runtime: ExtensionRuntime::Builtin,
        extends_core: vec![],
        source_url: None,
        endpoint: String::new(),
        args: vec![],
        target_infra_id: None,
        enabled: true,
        permission_mode: ExtensionPermissionMode::AutoAllow,
        scope: ExtensionScope::AllProjects,
        project_ids: vec![],
        config_schema: vec![],
        config_values: BTreeMap::from([("model".into(), json!("whisper-large-v3"))]),
        secret_fields: vec![],
        actions: vec![ExtensionActionSpec {
            name: "stt.transcribe".into(),
            description: "Transcribe".into(),
            args_hint: "{}".into(),
            default_effect: Some(PolicyEffect::Allow),
            expose_to_lockai: false,
            review_workflow: None,
        }],
        required_domains: vec![],
        compatibility: CompatibilityRequirements {
            min_daemon_version: Some("0.2.0".into()),
            max_daemon_version: Some("1.9.9".into()),
            protocol_version: Some(1),
            uses_apis: vec!["daemon.protocol.v1".into(), "api.stt.transcribe.v1".into()],
            min_sdk_version: None,
        },
        compatibility_report: None,
        auto_disabled_reason: None,
        health: HealthState::Healthy,
        health_detail: None,
        tags: vec!["core".into()],
        installed_at: now,
        updated_at: now,
    };

    let simulated_catalog = vec![ExtensionCatalogItem {
        id: "core.stt".into(),
        name: "Voice & Speech (Mic / STT)".into(),
        version: "2.0.0".into(),
        description: "Upgraded STT for daemon v2".into(),
        kind: ExtensionKind::Core,
        runtime: ExtensionRuntime::Builtin,
        extends_core: vec![],
        default_permission_mode: ExtensionPermissionMode::AutoAllow,
        actions: ext_core_stt_v1.actions.clone(),
        config_schema: vec![],
        secret_fields: vec![],
        compatibility: CompatibilityRequirements {
            min_daemon_version: Some("2.0.0".into()),
            max_daemon_version: None,
            protocol_version: Some(2),
            uses_apis: vec![
                "daemon.protocol.v2".into(),
                "api.stt.transcribe.v2".into(),
                "runtime.builtin.v2".into(),
            ],
            min_sdk_version: None,
        },
        tags: vec!["core".into()],
        installed: true,
        installed_version: Some("1.1.0".into()),
        update_available: true,
    }];

    // Fixture 4: Broken on v2.0.0 and remote update v1.1.0 is STILL incompatible -> must auto-disable
    let mut ext_broken = remote_still_broken.clone();
    ext_broken.version = "1.0.0".into();
    ext_broken.source_url = Some(format!("http://{addr}/still-broken-v1_1.json"));

    // Fixture 5: Standalone external tool using removed API -> must auto-disable
    let standalone_tool = ToolDefinition {
        name: "selftest.legacy_tool".into(),
        provider_id: "selftest-external-provider".into(),
        version: "0.9.0".into(),
        category: "selftest".into(),
        description: "Standalone tool using deprecated v1 transport".into(),
        args_hint: "{}".into(),
        transport: ToolTransport::Http,
        endpoint: "http://127.0.0.1:9997".into(),
        args: vec![],
        auth_token: None,
        timeout_ms: 5000,
        default_effect: PolicyEffect::RequireApproval,
        expose_to_lockai: false,
        declared_permissions: DeclaredToolPermissions::default(),
        review_workflow: None,
        compatibility: CompatibilityRequirements {
            min_daemon_version: Some("0.1.0".into()),
            max_daemon_version: Some("1.9.9".into()),
            protocol_version: Some(1),
            uses_apis: vec!["daemon.protocol.v1".into(), "tools.http.invoke.v1".into()],
            min_sdk_version: None,
        },
        compatibility_report: None,
        auto_disabled_reason: None,
        enabled: true,
        metadata: BTreeMap::new(),
        registered_at: now,
    };

    for ext in [&ext_compat, &ext_upgradable, &ext_core_stt_v1, &ext_broken] {
        let (saved, _) = test_state.store.upsert_extension(ext.clone()).unwrap();
        let _ = sync_extension_to_tools_and_policy(&test_state, &saved);
    }
    let _ = test_state.store.upsert_tool(standalone_tool);

    // Execute real reconciliation with apply_changes=true & fetch_remote_manifests=true!
    let result = reconcile_compatibility_inner(
        &test_state,
        &target,
        Some(&simulated_catalog),
        true,
        true,
        Some(addr),
    )
    .await;

    server_handle.abort();

    // Verify every single scenario against the persisted Store state!
    let mut scenarios = Vec::new();

    // Scenario 1: Compatible extension stays enabled
    let s1_ext = test_state.store.get_extension("ext.already_compatible").ok();
    let s1_pass = s1_ext
        .as_ref()
        .map(|e| e.enabled && e.version == "2.0.0" && e.auto_disabled_reason.is_none())
        .unwrap_or(false);
    scenarios.push(SelfTestScenarioResult {
        id: "compatible_stays_enabled".into(),
        title: "Compatible extension remains enabled".into(),
        passed: s1_pass,
        expected: "enabled=true, version=2.0.0, action=kept".into(),
        actual: s1_ext
            .map(|e| format!("enabled={}, version={}, reason={:?}", e.enabled, e.version, e.auto_disabled_reason))
            .unwrap_or_else(|| "missing".into()),
        uses_apis: ext_compat.compatibility.uses_apis.clone(),
    });

    // Scenario 2: Remote manifest auto-upgrade
    let s2_ext = test_state.store.get_extension("ext.remote_upgradable").ok();
    let s2_tool = test_state.store.get_tool("webhook_sync.push_v2").ok();
    let s2_pass = s2_ext
        .as_ref()
        .map(|e| {
            e.enabled
                && e.version == "2.0.0"
                && e.auto_disabled_reason.is_none()
                && e.config_values.get("custom_key") == Some(&json!("preserve-me"))
        })
        .unwrap_or(false)
        && s2_tool.as_ref().map(|t| t.enabled).unwrap_or(false);
    scenarios.push(SelfTestScenarioResult {
        id: "remote_manifest_auto_upgrade".into(),
        title: "Broken remote extension auto-updates to compatible v2.0.0".into(),
        passed: s2_pass,
        expected: "enabled=true, version=2.0.0, config preserved, synced tool enabled".into(),
        actual: s2_ext
            .map(|e| {
                format!(
                    "enabled={}, version={}, config_preserved={}, synced_tool_enabled={}",
                    e.enabled,
                    e.version,
                    e.config_values.get("custom_key") == Some(&json!("preserve-me")),
                    s2_tool.as_ref().map(|t| t.enabled).unwrap_or(false)
                )
            })
            .unwrap_or_else(|| "missing".into()),
        uses_apis: remote_v2_manifest.compatibility.uses_apis.clone(),
    });

    // Scenario 3: Core catalog auto-upgrade
    let s3_ext = test_state.store.get_extension("core.stt").ok();
    let s3_pass = s3_ext
        .as_ref()
        .map(|e| {
            e.enabled
                && e.version == "2.0.0"
                && e.auto_disabled_reason.is_none()
                && e.config_values.get("model") == Some(&json!("whisper-large-v3"))
        })
        .unwrap_or(false);
    scenarios.push(SelfTestScenarioResult {
        id: "core_catalog_auto_upgrade".into(),
        title: "Broken core extension auto-updates from catalog & keeps settings".into(),
        passed: s3_pass,
        expected: "enabled=true, version=2.0.0, model=whisper-large-v3 preserved".into(),
        actual: s3_ext
            .map(|e| {
                format!(
                    "enabled={}, version={}, model={:?}",
                    e.enabled,
                    e.version,
                    e.config_values.get("model")
                )
            })
            .unwrap_or_else(|| "missing".into()),
        uses_apis: simulated_catalog[0].compatibility.uses_apis.clone(),
    });

    // Scenario 4: Unfixable extension auto-disabled + synced tool disabled
    let s4_ext = test_state.store.get_extension("ext.remote_broken").ok();
    let s4_tool = test_state.store.get_tool("legacy_bridge.run").ok();
    let s4_pass = s4_ext
        .as_ref()
        .map(|e| !e.enabled && e.version == "1.0.0" && e.auto_disabled_reason.is_some())
        .unwrap_or(false)
        && s4_tool
            .as_ref()
            .map(|t| !t.enabled && t.default_effect == PolicyEffect::Deny)
            .unwrap_or(false);
    scenarios.push(SelfTestScenarioResult {
        id: "unfixable_extension_auto_disabled".into(),
        title: "Broken extension with no compatible update is auto-disabled".into(),
        passed: s4_pass,
        expected: "enabled=false, auto_disabled_reason set, synced tool disabled+Deny".into(),
        actual: s4_ext
            .map(|e| {
                format!(
                    "enabled={}, version={}, tool_enabled={}, reason={}",
                    e.enabled,
                    e.version,
                    s4_tool.as_ref().map(|t| t.enabled).unwrap_or(true),
                    e.auto_disabled_reason.as_deref().unwrap_or("none")
                )
            })
            .unwrap_or_else(|| "missing".into()),
        uses_apis: ext_broken.compatibility.uses_apis.clone(),
    });

    // Scenario 5: Standalone external tool auto-disabled
    let s5_tool = test_state.store.get_tool("selftest.legacy_tool").ok();
    let s5_pass = s5_tool
        .as_ref()
        .map(|t| !t.enabled && t.auto_disabled_reason.is_some())
        .unwrap_or(false);
    scenarios.push(SelfTestScenarioResult {
        id: "standalone_tool_auto_disabled".into(),
        title: "Incompatible standalone tool using removed API is auto-disabled".into(),
        passed: s5_pass,
        expected: "enabled=false, auto_disabled_reason set".into(),
        actual: s5_tool
            .map(|t| {
                format!(
                    "enabled={}, reason={}",
                    t.enabled,
                    t.auto_disabled_reason.as_deref().unwrap_or("none")
                )
            })
            .unwrap_or_else(|| "missing".into()),
        uses_apis: vec!["daemon.protocol.v1".into(), "tools.http.invoke.v1".into()],
    });

    // Sanity check summary counts
    let summary_ok = result.summary.auto_upgraded_count == 2
        && result.summary.auto_disabled_count >= 2
        && result.summary.compatible_count >= 1;

    let _ = std::fs::remove_dir_all(&tmp_dir);

    let all_passed = summary_ok && scenarios.iter().all(|s| s.passed);
    CompatibilitySelfTestReport {
        ok: all_passed,
        duration_ms: started.elapsed().as_millis() as u64,
        simulated_target: target,
        scenarios,
    }
}

// ============================================================================
// HTTP Endpoints
// ============================================================================

#[derive(Debug, Deserialize, Default)]
pub struct SimulateCompatibilityRequest {
    #[serde(default)]
    pub target_daemon_version: Option<String>,
    #[serde(default)]
    pub target_protocol_version: Option<u32>,
    /// Optional explicit list of supported APIs for the simulated daemon. If omitted,
    /// starts from `daemon_supported_apis()` and subtracts `removed_apis`.
    #[serde(default)]
    pub supported_apis: Option<Vec<String>>,
    /// APIs to remove from the current daemon's supported API list to simulate a breaking change.
    #[serde(default)]
    pub removed_apis: Vec<String>,
    /// If true, applies auto-upgrades and auto-disables to the live store. Defaults to `false` (dry-run).
    #[serde(default)]
    pub apply: bool,
    /// If true, fetches remote `source_url` manifests for incompatible extensions. Defaults to `true`.
    #[serde(default = "default_true_compat")]
    pub fetch_remote: bool,
}

fn default_true_compat() -> bool {
    true
}

/// `GET /api/v1/system/update/compatibility` — Dry-run compatibility check of all installed
/// extensions & tools against the running daemon (and incoming update version if checked).
pub async fn api_update_compatibility(State(state): State<AppState>) -> Json<Value> {
    let mut target = DaemonCompatProfile::current();
    if let Some(avail) = crate::updater::last_checked_available_version() {
        target.daemon_version = avail;
    }
    let result = reconcile_compatibility(&state, &target, None, false, false).await;
    Json(json!({
        "ok": true,
        "daemon_supported_apis": daemon_supported_apis(),
        "report": result,
    }))
}

/// `POST /api/v1/system/update/compatibility/simulate` — Simulate a breaking daemon update
/// (custom target version, protocol version, removed APIs) against installed extensions & tools.
/// Dry-run by default (`apply: false`); set `apply: true` to enforce.
pub async fn api_simulate_compatibility(
    State(state): State<AppState>,
    Json(req): Json<SimulateCompatibilityRequest>,
) -> Json<Value> {
    let base = DaemonCompatProfile::current();
    let mut supported_apis = req.supported_apis.unwrap_or_else(|| base.supported_apis.clone());
    if !req.removed_apis.is_empty() {
        let removed: HashSet<&str> = req.removed_apis.iter().map(String::as_str).collect();
        supported_apis.retain(|a| !removed.contains(a.as_str()));
    }
    let target = DaemonCompatProfile {
        daemon_version: req
            .target_daemon_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_start_matches(['v', 'V']).to_string())
            .unwrap_or(base.daemon_version),
        protocol_version: req.target_protocol_version.unwrap_or(base.protocol_version),
        supported_apis,
    };

    let result =
        reconcile_compatibility(&state, &target, None, req.apply, req.fetch_remote).await;

    Json(json!({
        "ok": true,
        "daemon_supported_apis": daemon_supported_apis(),
        "report": result,
    }))
}

/// `POST /api/v1/system/update/compatibility/self-test` — Run isolated, zero-mutation
/// end-to-end breaking-compatibility verification suite.
pub async fn api_compatibility_self_test() -> Json<Value> {
    let report = run_compatibility_self_test().await;
    Json(json!({
        "ok": report.ok,
        "self_test": report,
    }))
}

/// `POST /api/v1/extensions/reconcile` — Enforce compatibility against the currently running
/// daemon (auto-upgrade incompatible extensions with compatible updates; auto-disable the rest).
pub async fn api_reconcile_extensions(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let target = DaemonCompatProfile::current();
    let result = reconcile_compatibility(&state, &target, None, true, true).await;
    Ok(Json(json!({
        "ok": true,
        "report": result,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_version_bounds_protocol_and_missing_apis() {
        let target = DaemonCompatProfile {
            daemon_version: "0.3.0".into(),
            protocol_version: 2,
            supported_apis: vec!["daemon.protocol.v2".into(), "api.policy.v1".into()],
        };
        let req = CompatibilityRequirements {
            min_daemon_version: Some("0.4.0".into()),
            max_daemon_version: Some("0.2.5".into()),
            protocol_version: Some(1),
            uses_apis: vec!["daemon.protocol.v1".into(), "api.policy.v1".into()],
            min_sdk_version: None,
        };
        let (ok, reasons, missing) = evaluate_requirements(&req, &target);
        assert!(!ok);
        assert_eq!(missing, vec!["daemon.protocol.v1".to_string()]);
        assert!(reasons.iter().any(|r| r.contains("protocol v1")));
        assert!(reasons.iter().any(|r| r.contains(">= v0.4.0")));
        assert!(reasons.iter().any(|r| r.contains("up to v0.2.5")));
        assert!(reasons.iter().any(|r| r.contains("daemon.protocol.v1")));
    }

    #[tokio::test]
    async fn isolated_self_test_passes_all_five_breaking_scenarios() {
        let report = run_compatibility_self_test().await;
        assert!(
            report.ok,
            "self-test failed: {:?}",
            report.scenarios
        );
        assert_eq!(report.scenarios.len(), 5);
        assert!(report.scenarios.iter().all(|s| s.passed));
    }

    #[tokio::test]
    async fn previously_auto_disabled_extension_auto_upgrades_and_reenables_when_fix_arrives() {
        let tmp =
            std::env::temp_dir().join(format!("mdt-compat-reenable-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let now = Utc::now();
        let broken_v1 = ExtensionPackage {
            id: "core.stt".into(),
            name: "Voice & Speech (Mic / STT)".into(),
            version: "1.0.0".into(),
            available_version: None,
            update_available: false,
            description: "Old STT".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            source_url: None,
            endpoint: String::new(),
            args: vec![],
            target_infra_id: None,
            enabled: true,
            permission_mode: ExtensionPermissionMode::AutoAllow,
            scope: ExtensionScope::AllProjects,
            project_ids: vec![],
            config_schema: vec![],
            config_values: BTreeMap::new(),
            secret_fields: vec![],
            actions: vec![],
            required_domains: vec![],
            compatibility: CompatibilityRequirements {
                min_daemon_version: Some("0.1.0".into()),
                max_daemon_version: Some("1.9.9".into()),
                protocol_version: Some(1),
                uses_apis: vec!["daemon.protocol.v1".into()],
                min_sdk_version: None,
            },
            compatibility_report: None,
            auto_disabled_reason: None,
            health: HealthState::Healthy,
            health_detail: None,
            tags: vec![],
            installed_at: now,
            updated_at: now,
        };
        state.store.upsert_extension(broken_v1).unwrap();

        let target_v2 = DaemonCompatProfile {
            daemon_version: "2.0.0".into(),
            protocol_version: 2,
            supported_apis: vec!["daemon.protocol.v2".into(), "api.stt.transcribe.v2".into()],
        };

        // Step 1: No compatible update yet -> auto-disabled
        let r1 = reconcile_compatibility(&state, &target_v2, Some(&[]), true, false).await;
        let after_disable = state.store.get_extension("core.stt").unwrap();
        assert!(!after_disable.enabled);
        assert!(after_disable.auto_disabled_reason.is_some());
        assert_eq!(
            r1.extensions
                .iter()
                .find(|e| e.id == "core.stt")
                .unwrap()
                .action_taken,
            "disabled"
        );

        // Step 2: Compatible v2.0.0 published in catalog -> auto-upgraded & re-enabled!
        let catalog_v2 = vec![ExtensionCatalogItem {
            id: "core.stt".into(),
            name: "Voice & Speech (Mic / STT)".into(),
            version: "2.0.0".into(),
            description: "Updated STT".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![],
            config_schema: vec![],
            secret_fields: vec![],
            compatibility: CompatibilityRequirements {
                min_daemon_version: Some("2.0.0".into()),
                max_daemon_version: None,
                protocol_version: Some(2),
                uses_apis: vec!["daemon.protocol.v2".into(), "api.stt.transcribe.v2".into()],
                min_sdk_version: None,
            },
            tags: vec![],
            installed: true,
            installed_version: Some("1.0.0".into()),
            update_available: true,
        }];

        let r2 = reconcile_compatibility(&state, &target_v2, Some(&catalog_v2), true, false).await;
        let after_fix = state.store.get_extension("core.stt").unwrap();
        assert!(after_fix.enabled);
        assert_eq!(after_fix.version, "2.0.0");
        assert!(after_fix.auto_disabled_reason.is_none());
        assert_eq!(
            r2.extensions
                .iter()
                .find(|e| e.id == "core.stt")
                .unwrap()
                .action_taken,
            "upgraded"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn transitive_extends_core_breakage_disables_dependent_custom_extension() {
        let tmp =
            std::env::temp_dir().join(format!("mdt-compat-extends-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        for existing in state.store.list_extensions().unwrap_or_default() {
            let _ = state.store.delete_extension(&existing.id);
        }

        let now = Utc::now();
        let core_gh = ExtensionPackage {
            id: "core.github".into(),
            name: "GitHub Core".into(),
            version: "1.0.0".into(),
            available_version: None,
            update_available: false,
            description: "Core GH".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            source_url: None,
            endpoint: String::new(),
            args: vec![],
            target_infra_id: None,
            enabled: true,
            permission_mode: ExtensionPermissionMode::AutoAllow,
            scope: ExtensionScope::AllProjects,
            project_ids: vec![],
            config_schema: vec![],
            config_values: BTreeMap::new(),
            secret_fields: vec![],
            actions: vec![],
            required_domains: vec![],
            compatibility: CompatibilityRequirements {
                min_daemon_version: Some("0.1.0".into()),
                max_daemon_version: Some("1.9.9".into()),
                protocol_version: Some(1),
                uses_apis: vec!["api.integrations.github.v1".into()],
                min_sdk_version: None,
            },
            compatibility_report: None,
            auto_disabled_reason: None,
            health: HealthState::Healthy,
            health_detail: None,
            tags: vec![],
            installed_at: now,
            updated_at: now,
        };
        let dependent_custom = ExtensionPackage {
            id: "ext.pr_bot".into(),
            name: "PR Bot".into(),
            version: "1.0.0".into(),
            available_version: None,
            update_available: false,
            description: "Depends on core.github".into(),
            kind: ExtensionKind::Custom,
            runtime: ExtensionRuntime::Http,
            extends_core: vec!["core.github".into()],
            source_url: None,
            endpoint: "http://127.0.0.1:9990".into(),
            args: vec![],
            target_infra_id: None,
            enabled: true,
            permission_mode: ExtensionPermissionMode::AutoAllow,
            scope: ExtensionScope::AllProjects,
            project_ids: vec![],
            config_schema: vec![],
            config_values: BTreeMap::new(),
            secret_fields: vec![],
            actions: vec![],
            required_domains: vec![],
            compatibility: CompatibilityRequirements {
                min_daemon_version: Some("0.1.0".into()),
                max_daemon_version: None,
                protocol_version: Some(2),
                uses_apis: vec!["daemon.protocol.v2".into()],
                min_sdk_version: None,
            },
            compatibility_report: None,
            auto_disabled_reason: None,
            health: HealthState::Healthy,
            health_detail: None,
            tags: vec![],
            installed_at: now,
            updated_at: now,
        };
        state.store.upsert_extension(core_gh).unwrap();
        state.store.upsert_extension(dependent_custom).unwrap();

        let target_v2 = DaemonCompatProfile {
            daemon_version: "2.0.0".into(),
            protocol_version: 2,
            supported_apis: vec!["daemon.protocol.v2".into()],
        };
        let _ = reconcile_compatibility(&state, &target_v2, Some(&[]), true, false).await;

        let gh_after = state.store.get_extension("core.github").unwrap();
        let bot_after = state.store.get_extension("ext.pr_bot").unwrap();
        assert!(!gh_after.enabled);
        assert!(!bot_after.enabled);
        assert!(bot_after
            .auto_disabled_reason
            .as_deref()
            .unwrap_or("")
            .contains("core.github"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

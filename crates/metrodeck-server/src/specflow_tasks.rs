//! Daemon-owned SpecFlow Exploration Task Queue, Dedicated Under-the-Hood Coordinator,
//! History Claiming, Unclaimed Mid-Run Delta Awareness, and Idle Heartbeat / Stalemate Protection.
//!
//! Architecture:
//! - **Project-wide FIFO Queue**: At most one exploration task actively executes per project at a
//!   time so tightly-coupled project specs never step on each other. Additional launches queue
//!   cleanly behind the active task and auto-promote when the active task finishes.
//! - **Atomic History Claim**: Launching a task captures `(from_version, from_content)` ->
//!   `(claimed_version, claimed_content)` and computes a structured diff (defaulting unchecked
//!   `- [ ]` checkboxes to implementation/verification goals unless the user specified research-only).
//!   `last_explored_content` only advances when the coordinator explicitly calls the ending action
//!   (`specflow_task_complete`), preserving any mid-run user edits as unclaimed deltas.
//! - **Unclaimed Mid-Run Delta Awareness**: If the user keeps typing while a task is running,
//!   those edits remain unclaimed by default, AND any agent calling `specflow_task_read` or
//!   `notes_read` receives an explicit `unclaimed_user_delta` notice so it can optionally pull
//!   them into the active task via `specflow_task_claim_delta`.
//! - **Dedicated Under-the-Hood Coordinator**: Each project maintains a dedicated internal
//!   `specflow-coordinator` session that receives synced project rules, domain memory, spec graph,
//!   worker roster, and claimed diffs, delegates slices via `specflow_task_assign`, and wraps up
//!   via `specflow_task_complete`.
//! - **Heartbeat & Stalemate / Token-Leak Protection**: A background supervisor nudges idle tasks
//!   with exponential backoff (`60s -> 180s -> 360s`, default max 3 heartbeats), automatically
//!   pauses while waiting on user comments or approvals (`waiting_for_user`, zero heartbeats),
//!   and trips a hard `stalled` breaker after 2 consecutive zero-progress heartbeats, coordinator
//!   death, or heartbeat/time cap.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use metrodeck_protocol::{
    AgentRuntime, AgentSessionSpec, ApprovalStatus, EntityStatus, NotificationRecord, Project,
    PromptAgentRequest, SpawnAgentRequest, WorktreeMode,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::engine;
use crate::extensions::render_fleet_rules_markdown;
use crate::notes::{list_notes, read_note, resolve_notes_root};
use crate::orchestrator::{
    list_project_orchestrator_sessions, orchestrator_send_to_session, orchestrator_spawn_worker,
    OrchestratorSendRequest, OrchestratorSpawnWorkerRequest,
};
use crate::specflow::{
    emit_specflow_state_updated, load_specflow_state, read_specflow_context, read_state_from_path,
    save_specflow_state_unlocked, specflow_project_lock, validate_spec_rel_path,
    SpecFlowAutoUpdate, SpecFlowDiffItem, SpecFlowState, SpecFlowTask, SpecFlowTaskAssignment,
    MAX_ASSIGNMENTS_PER_TASK, MAX_PARTICIPANTS_PER_TASK, MAX_QUEUED_TASKS_PER_PROJECT,
};
use crate::state::AppState;

pub const SPECFLOW_COORDINATOR_ROLE: &str = "specflow-coordinator";
const SPECFLOW_COORDINATOR_DEFAULT_NAME: &str = "SpecFlow Coordinator";
const SUPERVISOR_TICK_SECS: u64 = 20;
const HEARTBEAT_BACKOFF_SECS: [i64; 3] = [60, 180, 360];
const MAX_CONSECUTIVE_NO_PROGRESS: u32 = 2;
const MAX_TASK_ACTIVE_SECS: i64 = 60 * 60; // 60-minute safety ceiling
const MAX_RULES_SNIPPET_CHARS: usize = 6_000;
const MAX_SPEC_PREVIEW_CHARS: usize = 12_000;
const MAX_CONTEXT_PREVIEW_CHARS: usize = 8_000;

pub fn is_specflow_coordinator_role(role: &str) -> bool {
    role.trim().eq_ignore_ascii_case(SPECFLOW_COORDINATOR_ROLE)
}

// ============================================================================
// Request / Response DTOs
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowTasksQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub spec_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LaunchExplorationTaskRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub spec_path: String,
    #[serde(default)]
    pub user_instruction: Option<String>,
    #[serde(default)]
    pub max_heartbeats: Option<u32>,
    /// Defaults to `true`. Set `false` for dry-run/queue-only creation without spawning/prompting.
    #[serde(default)]
    pub auto_dispatch: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowTaskActionRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    /// `"resume"` | `"heartbeat"` | `"complete"` | `"cancel"` | `"claim_delta"`
    pub action: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowTaskAssignRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    /// Existing session ID or name to send the diff slice to. Omit if `spawn_name` is provided.
    #[serde(default)]
    pub target: Option<String>,
    /// If provided (and `target` is absent), spawns a new scoped worker with this name.
    #[serde(default)]
    pub spawn_name: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    /// Actionable prompt/instructions for the worker.
    pub prompt: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub diff_slice: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowTaskCompleteRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    /// `"completed"` | `"partial"` | `"blocked"`
    #[serde(default)]
    pub outcome: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub notify_user: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowTaskUpdateRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnclaimedUserDelta {
    pub task_id: String,
    pub spec_path: String,
    pub claimed_version: usize,
    pub latest_version: usize,
    pub unclaimed_changes_count: usize,
    pub unclaimed_diff_items: Vec<SpecFlowDiffItem>,
    pub unclaimed_diff_summary: String,
    pub hint: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpecFlowTaskWithDelta {
    #[serde(flatten)]
    pub task: SpecFlowTask,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unclaimed_user_delta: Option<UnclaimedUserDelta>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpecFlowTasksResponse {
    pub ok: bool,
    pub project_id: Option<String>,
    pub revision: u64,
    pub coordinator_agent_id: Option<String>,
    pub active_task_id: Option<String>,
    pub queued_count: usize,
    pub tasks: Vec<SpecFlowTaskWithDelta>,
}

// ============================================================================
// Pure Diff Classification & Checkbox Goal Detection
// ============================================================================

fn parse_checkbox_line(trimmed: &str) -> Option<(bool, String)> {
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    let rest = rest.trim_start();
    if let Some(body) = rest.strip_prefix("[ ]") {
        let txt = body.trim().to_string();
        if !txt.is_empty() {
            return Some((false, txt));
        }
    } else if let Some(body) = rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]")) {
        let txt = body.trim().to_string();
        if !txt.is_empty() {
            return Some((true, txt));
        }
    }
    None
}

pub fn is_research_only_directive(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    let markers = [
        "research more",
        "just research",
        "only research",
        "research only",
        "investigate only",
        "explore only",
        "don't implement",
        "do not implement",
        "no implementation",
        "no code",
        "draft only",
        "brainstorm only",
        "plan only",
    ];
    markers.iter().any(|m| low.contains(m))
}

/// Extract all currently unchecked `- [ ]` checkbox texts from a Markdown spec.
pub fn extract_unchecked_checkboxes(content: &str) -> Vec<String> {
    content
        .lines()
        .filter_map(|line| {
            let (checked, text) = parse_checkbox_line(line.trim())?;
            if !checked {
                Some(text)
            } else {
                None
            }
        })
        .collect()
}

/// Compute a structured diff between `old_content` and `new_content` for SpecFlow history claiming.
/// Unchecked checkboxes default to `goal_check_box = true` unless the line (or explicit user
/// instruction) specifies research-only.
pub fn classify_spec_diff(
    old_content: &str,
    new_content: &str,
    user_instruction: Option<&str>,
) -> Vec<SpecFlowDiffItem> {
    let global_research_only = user_instruction
        .map(is_research_only_directive)
        .unwrap_or(false);

    let old_lines: Vec<String> = old_content
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let new_lines: Vec<String> = new_content
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();

    let mut old_counts: HashMapCount = HashMapCount::default();
    let mut old_checkbox_state: BTreeMap<String, bool> = BTreeMap::new();
    for l in &old_lines {
        old_counts.inc(l);
        if let Some((checked, text)) = parse_checkbox_line(l) {
            old_checkbox_state.insert(text.to_ascii_lowercase(), checked);
        }
    }

    let mut new_counts: HashMapCount = HashMapCount::default();
    let mut new_checkbox_state: BTreeMap<String, bool> = BTreeMap::new();
    for l in &new_lines {
        new_counts.inc(l);
        if let Some((checked, text)) = parse_checkbox_line(l) {
            new_checkbox_state.insert(text.to_ascii_lowercase(), checked);
        }
    }

    let mut items: Vec<SpecFlowDiffItem> = Vec::new();
    let mut seen_added: HashSet<String> = HashSet::new();

    for raw in &new_lines {
        if old_counts.take_if_present(raw) {
            continue;
        }
        if !seen_added.insert(raw.clone()) {
            continue;
        }
        if let Some((checked, text)) = parse_checkbox_line(raw) {
            if checked {
                items.push(SpecFlowDiffItem {
                    kind: "checked".to_string(),
                    text,
                    raw: raw.clone(),
                    goal_check_box: false,
                });
            } else {
                let research_only = global_research_only || is_research_only_directive(&text);
                items.push(SpecFlowDiffItem {
                    kind: if research_only {
                        "research_only".to_string()
                    } else {
                        "unchecked".to_string()
                    },
                    text,
                    raw: raw.clone(),
                    goal_check_box: !research_only,
                });
            }
        } else {
            items.push(SpecFlowDiffItem {
                kind: "added".to_string(),
                text: raw.clone(),
                raw: raw.clone(),
                goal_check_box: false,
            });
        }
    }

    let mut seen_removed: HashSet<String> = HashSet::new();
    for raw in &old_lines {
        if new_counts.take_if_present(raw) {
            continue;
        }
        // Skip old checkbox line if it merely toggled state (already captured above)
        if let Some((_, text)) = parse_checkbox_line(raw) {
            if new_checkbox_state.contains_key(&text.to_ascii_lowercase()) {
                continue;
            }
        }
        if !seen_removed.insert(raw.clone()) {
            continue;
        }
        items.push(SpecFlowDiffItem {
            kind: "removed".to_string(),
            text: raw.clone(),
            raw: raw.clone(),
            goal_check_box: false,
        });
    }

    // If there was no line delta (e.g. re-exploring an unchanged spec), still surface
    // any remaining open checkboxes as actionable goals so the coordinator has clear work.
    if items.is_empty() {
        for text in extract_unchecked_checkboxes(new_content) {
            let research_only = global_research_only || is_research_only_directive(&text);
            items.push(SpecFlowDiffItem {
                kind: if research_only {
                    "research_only".to_string()
                } else {
                    "unchecked".to_string()
                },
                raw: format!("- [ ] {text}"),
                text,
                goal_check_box: !research_only,
            });
        }
    }

    let _ = old_checkbox_state;
    items
}

#[derive(Default)]
struct HashMapCount(std::collections::HashMap<String, usize>);

impl HashMapCount {
    fn inc(&mut self, key: &str) {
        *self.0.entry(key.to_string()).or_insert(0) += 1;
    }

    fn take_if_present(&mut self, key: &str) -> bool {
        if let Some(cnt) = self.0.get_mut(key) {
            if *cnt > 0 {
                *cnt -= 1;
                return true;
            }
        }
        false
    }
}

pub fn format_diff_summary(items: &[SpecFlowDiffItem], max_lines: usize) -> String {
    if items.is_empty() {
        return "(No text delta since last exploration — verify open spec state & tests)"
            .to_string();
    }
    items
        .iter()
        .take(max_lines)
        .map(|d| match d.kind.as_str() {
            "unchecked" => format!("[CHECKBOX GOAL -> IMPLEMENT & CHECK OFF] {}", d.text),
            "research_only" => format!("[RESEARCH ONLY -> DO NOT CHECK OFF] {}", d.text),
            "checked" => format!("[CLAIMED DONE -> VERIFY] {}", d.text),
            "removed" => format!("[REMOVED] {}", d.text),
            _ => format!("[ADDED/EDITED] {}", d.text),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ============================================================================
// Pure Heartbeat & Stalemate / Token-Leak Supervision State Machine
// ============================================================================

#[derive(Debug, Clone)]
pub struct SupervisionInput {
    pub status: String,
    pub coordinator_alive: bool,
    pub any_participant_working: bool,
    pub has_user_blocker: bool,
    pub heartbeat_count: u32,
    pub max_heartbeats: u32,
    pub consecutive_no_progress: u32,
    pub last_progress_fingerprint: Option<String>,
    pub current_progress_fingerprint: String,
    pub now_secs: i64,
    pub started_secs: i64,
    pub last_activity_secs: i64,
    pub last_heartbeat_secs: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisionDecision {
    Noop {
        refresh_activity: bool,
        new_fingerprint: Option<String>,
    },
    PauseWaitingForUser,
    ResumeFromUserFeedback,
    SendHeartbeat {
        next_heartbeat_count: u32,
        next_no_progress: u32,
        fingerprint: String,
    },
    Stall {
        reason: String,
    },
}

pub fn heartbeat_wait_window_secs(heartbeat_count: u32) -> i64 {
    let idx = (heartbeat_count as usize).min(HEARTBEAT_BACKOFF_SECS.len() - 1);
    HEARTBEAT_BACKOFF_SECS[idx]
}

/// Pure, deterministic supervision decision function for SpecFlow exploration tasks.
/// Enforces:
/// 1. Automatic pause (`waiting_for_user`) while blocked on user comment cards / approvals (0 heartbeats).
/// 2. Automatic resume once user feedback resolves the blocker.
/// 3. Zero interference while coordinator or any assigned worker is actively working.
/// 4. Exponential backoff heartbeats with hard cap (`max_heartbeats`), zero-progress stalemate
///    detection (`MAX_CONSECUTIVE_NO_PROGRESS`), dead-coordinator detection, and active time cap.
pub fn evaluate_task_supervision_tick(input: &SupervisionInput) -> SupervisionDecision {
    match input.status.as_str() {
        "waiting_for_user" => {
            if !input.has_user_blocker {
                return SupervisionDecision::ResumeFromUserFeedback;
            }
            return SupervisionDecision::Noop {
                refresh_activity: false,
                new_fingerprint: None,
            };
        }
        "running" => {}
        _ => {
            return SupervisionDecision::Noop {
                refresh_activity: false,
                new_fingerprint: None,
            };
        }
    }

    if input.has_user_blocker {
        return SupervisionDecision::PauseWaitingForUser;
    }

    let progress_changed = input
        .last_progress_fingerprint
        .as_deref()
        .map(|prev| prev != input.current_progress_fingerprint.as_str())
        .unwrap_or(true);

    if input.any_participant_working {
        return SupervisionDecision::Noop {
            refresh_activity: true,
            new_fingerprint: if progress_changed {
                Some(input.current_progress_fingerprint.clone())
            } else {
                None
            },
        };
    }

    if !input.coordinator_alive {
        return SupervisionDecision::Stall {
            reason: "SpecFlow coordinator session stopped before calling specflow_task_complete."
                .to_string(),
        };
    }

    if input.now_secs.saturating_sub(input.started_secs) >= MAX_TASK_ACTIVE_SECS {
        return SupervisionDecision::Stall {
            reason: "Exploration task exceeded 60-minute active safety cap without completing."
                .to_string(),
        };
    }

    let required_wait = heartbeat_wait_window_secs(input.heartbeat_count);
    let reference_ts = input
        .last_heartbeat_secs
        .map(|hb| hb.max(input.last_activity_secs))
        .unwrap_or(input.last_activity_secs);
    let idle_elapsed = input.now_secs.saturating_sub(reference_ts);

    if idle_elapsed < required_wait {
        return SupervisionDecision::Noop {
            refresh_activity: false,
            new_fingerprint: if progress_changed {
                Some(input.current_progress_fingerprint.clone())
            } else {
                None
            },
        };
    }

    let next_no_progress = if progress_changed {
        0
    } else {
        input.consecutive_no_progress.saturating_add(1)
    };

    if next_no_progress >= MAX_CONSECUTIVE_NO_PROGRESS {
        return SupervisionDecision::Stall {
            reason: format!(
                "Stalemate detected: {} consecutive idle checks with zero progress in spec, .context, comments, or git state. Halted heartbeats to prevent token waste.",
                next_no_progress
            ),
        };
    }

    let max_hb = input.max_heartbeats.max(1);
    if input.heartbeat_count >= max_hb {
        return SupervisionDecision::Stall {
            reason: format!(
                "Reached heartbeat limit ({}/{}) without `specflow_task_complete`. Halted heartbeats to prevent token waste.",
                input.heartbeat_count, max_hb
            ),
        };
    }

    SupervisionDecision::SendHeartbeat {
        next_heartbeat_count: input.heartbeat_count.saturating_add(1),
        next_no_progress,
        fingerprint: input.current_progress_fingerprint.clone(),
    }
}

// ============================================================================
// Progress Fingerprinting & Unclaimed Mid-Run Delta Detection
// ============================================================================

struct FnvHasher(u64);

impl FnvHasher {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish_hex(self) -> String {
        format!("{:016x}", self.0)
    }
}

fn compute_progress_fingerprint(
    state: &AppState,
    project_id: Option<&str>,
    sf: &SpecFlowState,
    task: &SpecFlowTask,
) -> String {
    let mut hasher = FnvHasher::new();
    let spec_content = read_note(state, project_id, &task.spec_path)
        .map(|f| f.content)
        .unwrap_or_default();
    let ctx_content = read_specflow_context(state, project_id, &task.spec_path)
        .map(|c| c.content)
        .unwrap_or_default();

    hasher.update(spec_content.as_bytes());
    hasher.update(b"\0ctx\0");
    hasher.update(ctx_content.as_bytes());
    hasher.update(b"\0ev\0");
    // Ignore heartbeat events themselves so heartbeats alone don't look like progress!
    let non_hb_events: usize = task
        .events
        .iter()
        .filter(|e| e.kind != "heartbeat")
        .count();
    hasher.update(&non_hb_events.to_le_bytes());
    hasher.update(&task.assignments.len().to_le_bytes());
    hasher.update(&task.delta_claims_count.to_le_bytes());

    if let Some(meta) = sf.specs.get(&task.spec_path) {
        hasher.update(&meta.comments.len().to_le_bytes());
        for c in &meta.comments {
            hasher.update(c.id.as_bytes());
            hasher.update(c.updated_at.as_bytes());
            hasher.update(&[c.resolved as u8, c.needs_user as u8]);
        }
    }

    if let Some(pid) = project_id {
        if let Ok(project) = state.store.get_project(pid) {
            if let Some(git_sig) = quick_git_workspace_signature(state, &project) {
                hasher.update(b"\0git\0");
                hasher.update(git_sig.as_bytes());
            }
        }
    }

    hasher.finish_hex()
}

fn quick_git_workspace_signature(state: &AppState, project: &Project) -> Option<String> {
    use std::io::Read as _;
    use std::process::Stdio;

    let root = project
        .workspace_seed
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    // Security (APP-R7-C1): validate workspace_seed against sensitive directories and disallow
    // remote URLs or symlinks escaping into sensitive host paths.
    if root.starts_with("http://")
        || root.starts_with("https://")
        || root.starts_with("ssh://")
        || root.starts_with("git@")
        || root.starts_with("git://")
    {
        return None;
    }
    crate::routes::api::validate_workspace_seed(state, root).ok()?;
    let p = Path::new(root);
    if !p.is_dir() {
        return None;
    }
    let canon = std::fs::canonicalize(p).ok()?;
    crate::routes::api::validate_workspace_seed(state, &canon.to_string_lossy()).ok()?;

    let mut child = std::process::Command::new("git")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "protocol.file.allow=never",
            "-C",
        ])
        .arg(&canon)
        .args(["status", "--porcelain=v1", "-b"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    const MAX_SIG_STDOUT_BYTES: u64 = 16 * 1024;
    let mut buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout.take(MAX_SIG_STDOUT_BYTES).read_to_end(&mut buf);
    }
    let status = child.wait().ok()?;
    if !status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    Some(text.chars().take(4096).collect())
}

/// Detect whether the user has typed additional unclaimed edits into `task.spec_path`
/// since this task claimed `task.claimed_version` / `task.claimed_content`.
pub fn detect_unclaimed_user_delta(
    state: &AppState,
    project_id: Option<&str>,
    task: &SpecFlowTask,
) -> Option<UnclaimedUserDelta> {
    if task.is_terminal() {
        return None;
    }
    let file = read_note(state, project_id, &task.spec_path).ok()?;
    if file.content == task.claimed_content {
        return None;
    }
    let items = classify_spec_diff(&task.claimed_content, &file.content, None);
    if items.is_empty() && file.version_count <= task.claimed_version {
        return None;
    }
    let count = items.len().max(1);
    let summary = format_diff_summary(&items, 15);
    Some(UnclaimedUserDelta {
        task_id: task.id.clone(),
        spec_path: task.spec_path.clone(),
        claimed_version: task.claimed_version,
        latest_version: file.version_count,
        unclaimed_changes_count: count,
        unclaimed_diff_items: items,
        unclaimed_diff_summary: summary,
        hint: format!(
            "The user has typed {} new change(s) in '{}' since this exploration task claimed v{} (latest is v{}). Review them if relevant and call `specflow_task_claim_delta` (task_id='{}') to incorporate & claim them into this task, or leave them unclaimed for the next Explore.",
            count, task.spec_path, task.claimed_version, file.version_count, task.id
        ),
    })
}

/// Helper used by `notes_read` MCP tool so ANY agent re-reading a spec with an active exploration
/// task immediately gets context about unclaimed mid-run user edits.
pub fn active_task_notice_for_spec(
    state: &AppState,
    project_id: Option<&str>,
    spec_path: &str,
) -> Option<Value> {
    let clean = validate_spec_rel_path(spec_path).ok()?;
    let (_, sf) = load_specflow_state(state, project_id).ok()?;
    let active = sf
        .tasks
        .iter()
        .find(|t| t.spec_path == clean && t.is_active_in_queue())?;
    let delta = detect_unclaimed_user_delta(state, project_id, active);
    Some(json!({
        "active_task_id": active.id,
        "status": active.status,
        "claimed_version": active.claimed_version,
        "has_unclaimed_user_edits": delta.is_some(),
        "unclaimed_user_delta": delta,
    }))
}

// ============================================================================
// Dedicated Under-the-Hood Coordinator Session Management & Context Sync
// ============================================================================

fn parse_runtime_hint(raw: Option<&str>, state: &AppState) -> AgentRuntime {
    if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let low = s.to_ascii_lowercase();
        if low.contains("claude") || low.contains("sonnet") || low.contains("opus") || low.contains("haiku") {
            return AgentRuntime::Claude;
        }
        if low.contains("codex") || low.contains("gpt") || low.starts_with("o3") || low.starts_with("o4") {
            return AgentRuntime::Codex;
        }
        if low.contains("agy") || low.contains("gemini") || low.contains("antigravity") {
            return AgentRuntime::Agy;
        }
    }
    for rt in [AgentRuntime::Claude, AgentRuntime::Agy, AgentRuntime::Codex] {
        if let Ok(Some(_)) = state.store.resolve_default_integration_for_runtime(&rt) {
            return rt;
        }
    }
    AgentRuntime::Claude
}

fn is_privileged_specflow_role(role: &str) -> bool {
    let r = role.trim().to_ascii_lowercase();
    r == "admin" || r == "global_orchestrator"
}

/// Security (APP-R7-C2): Validate that a target agent session exists, is live, belongs strictly
/// to `project_id`, and does NOT hold a privileged global role (`admin` / `global_orchestrator`)
/// before SpecFlow sends any automated dispatch, heartbeat, or resume prompt to it.
fn validate_specflow_prompt_target(
    state: &AppState,
    project_id: Option<&str>,
    target_agent_id: &str,
) -> Option<AgentSessionSpec> {
    let tid = target_agent_id.trim();
    if tid.is_empty() {
        return None;
    }
    let normalized_pid = project_id.map(str::trim).filter(|s| !s.is_empty());
    let session = state.store.get_agent_session(tid).ok()?;
    if matches!(session.status, EntityStatus::Stopped) {
        return None;
    }
    if session.project_id.as_deref() != normalized_pid {
        return None;
    }
    if is_privileged_specflow_role(&session.role) {
        return None;
    }
    Some(session)
}

fn find_live_owner_agent(
    sessions: &[AgentSessionSpec],
    project_id: Option<&str>,
    owner_id: Option<&str>,
) -> Option<AgentSessionSpec> {
    let oid = owner_id?.trim();
    if oid.is_empty() {
        return None;
    }
    let normalized_pid = project_id.map(str::trim).filter(|s| !s.is_empty());
    // Security (APP-R7-C2): Never fall back across projects, and never target privileged roles.
    sessions
        .iter()
        .find(|s| {
            s.entity_id == oid
                && s.project_id.as_deref() == normalized_pid
                && !matches!(s.status, EntityStatus::Stopped)
                && !is_privileged_specflow_role(&s.role)
        })
        .cloned()
}

fn find_live_coordinator(
    sessions: &[AgentSessionSpec],
    project_id: &str,
    preferred_id: Option<&str>,
) -> Option<AgentSessionSpec> {
    if let Some(pid) = preferred_id {
        if let Some(found) = sessions.iter().find(|s| {
            s.entity_id == pid
                && s.project_id.as_deref() == Some(project_id)
                && !matches!(s.status, EntityStatus::Stopped)
                && !is_privileged_specflow_role(&s.role)
        }) {
            return Some(found.clone());
        }
    }
    sessions
        .iter()
        .find(|s| {
            s.project_id.as_deref() == Some(project_id)
                && is_specflow_coordinator_role(&s.role)
                && !matches!(s.status, EntityStatus::Stopped)
                && !is_privileged_specflow_role(&s.role)
        })
        .cloned()
}

fn read_repo_instruction_snippet(state: &AppState, project: &Project) -> Option<String> {
    use std::io::Read as _;

    let root = project
        .workspace_seed
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if root.starts_with("http://")
        || root.starts_with("https://")
        || root.starts_with("ssh://")
        || root.starts_with("git@")
        || root.starts_with("git://")
    {
        return None;
    }
    // Security (APP-R7-C1): validate workspace_seed and reject symlinks/non-regular files.
    crate::routes::api::validate_workspace_seed(state, root).ok()?;
    let canon_root = std::fs::canonicalize(root).ok()?;
    if !canon_root.is_dir() {
        return None;
    }
    crate::routes::api::validate_workspace_seed(state, &canon_root.to_string_lossy()).ok()?;

    const MAX_INSTRUCTION_READ_BYTES: u64 = 32 * 1024;
    for fname in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
        let p = canon_root.join(fname);
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Ok(canon_file) = std::fs::canonicalize(&p) else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) || canon_file.parent() != Some(canon_root.as_path())
        {
            continue;
        }
        let Ok(file) = std::fs::File::open(&canon_file) else {
            continue;
        };
        let mut raw_bytes = Vec::new();
        if file
            .take(MAX_INSTRUCTION_READ_BYTES)
            .read_to_end(&mut raw_bytes)
            .is_ok()
        {
            let raw = String::from_utf8_lossy(&raw_bytes);
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let clipped: String = trimmed.chars().take(2_500).collect();
                return Some(format!("### Repo Rules ({fname})\n{clipped}"));
            }
        }
    }
    None
}

fn clip_str(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("\n…(truncated; read full file via MCP tool if needed)");
    }
    out
}

async fn build_coordinator_dispatch_prompt(
    state: &AppState,
    project_id: &str,
    project: &Project,
    sf: &SpecFlowState,
    task: &SpecFlowTask,
    assigned_owner: Option<&AgentSessionSpec>,
    missing_owner_id: Option<&str>,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    sections.push(format!(
        "[SpecFlow Exploration Task — {} | Project: {}]",
        task.id, project.name
    ));
    if let Some(owner) = assigned_owner {
        sections.push(format!(
            "You are the assigned **Document Owner** (**{}**, id `{}`) for `{}` in project \"{}\" (`project_id`: `{}`).\nThis SpecFlow exploration task was routed directly to you because you own this document. Work through the claimed diff below (or delegate focused sub-slices to teammate agents via `specflow_task_assign` if needed), gather user feedback when genuinely needed, keep the spec clean, and **call `specflow_task_complete` (done exploring)** when this task is finished.",
            owner.name, owner.entity_id, task.spec_path, project.name, project.id
        ));
    } else {
        sections.push(format!(
            "You are the dedicated under-the-hood **SpecFlow Coordinator** for project \"{}\" (`project_id`: `{}`).\nYour job is to triage the claimed spec diff below, coordinate/delegate work to the right domain worker agent(s) (or handle lightweight research/verification yourself), gather user feedback when genuinely needed, keep the spec clean, and **call `specflow_task_complete` (done exploring)** when this task is finished.",
            project.name, project.id
        ));
    }

    // 1. Task & History Claim Summary
    let checkbox_goals: Vec<&SpecFlowDiffItem> =
        task.diff_items.iter().filter(|d| d.goal_check_box).collect();
    let research_items: Vec<&SpecFlowDiffItem> = task
        .diff_items
        .iter()
        .filter(|d| d.kind == "research_only")
        .collect();
    let verified_claims: Vec<&SpecFlowDiffItem> = task
        .diff_items
        .iter()
        .filter(|d| d.kind == "checked")
        .collect();

    let mut claim_block = vec![
        format!("## Claimed Task & History Diff"),
        format!("- **task_id**: `{}`", task.id),
        format!("- **spec_path**: `{}`", task.spec_path),
        format!(
            "- **Claimed history range**: `v{} -> v{}` ({} diff item(s): {} checkbox goal(s), {} research-only, {} claimed-done to verify)",
            task.from_version,
            task.claimed_version,
            task.diff_items.len(),
            checkbox_goals.len(),
            research_items.len(),
            verified_claims.len()
        ),
    ];
    if let Some(owner) = assigned_owner {
        claim_block.push(format!(
            "- **Assigned document owner**: **{}** (`{}`)",
            owner.name, owner.entity_id
        ));
    } else if let Some(missing_id) = missing_owner_id.map(str::trim).filter(|s| !s.is_empty()) {
        claim_block.push(format!(
            "- **Assigned document owner**: `{}` (currently stopped/unavailable — routed to SpecFlow Coordinator as fallback)",
            missing_id
        ));
    }
    if let Some(ref instr) = task.user_instruction {
        if !instr.trim().is_empty() {
            claim_block.push(format!("- **Operator instruction**: {}", instr.trim()));
        }
    }
    claim_block.push(format!("\n### Claimed Diff\n{}", task.diff_summary));
    sections.push(claim_block.join("\n"));

    // 2. Synced Project Data: Specs Graph, Rules, Domain Memory, Shipped Contracts
    let mut sync_parts: Vec<String> = Vec::new();
    if let Ok(tree) = list_notes(state, Some(project_id)) {
        let names: Vec<String> = tree
            .entries
            .iter()
            .filter(|e| e.kind != "folder")
            .map(|e| e.rel_path.clone())
            .collect();
        if !names.is_empty() {
            sync_parts.push(format!(
                "### Project Spec & Board Index ({})\n{}",
                names.len(),
                names
                    .iter()
                    .take(40)
                    .map(|p| format!("- `{p}`"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
    }

    if let Some(fleet_rules) = render_fleet_rules_markdown(state, Some(project_id), false) {
        sync_parts.push(format!(
            "### Effective Fleet Agent Rules & KB\n{}",
            clip_str(&fleet_rules, MAX_RULES_SNIPPET_CHARS)
        ));
    }
    if let Some(repo_rules) = read_repo_instruction_snippet(state, project) {
        sync_parts.push(repo_rules);
    }

    let mem_lines: Vec<String> = sf
        .domain_memory
        .iter()
        .filter(|m| !m.items.is_empty())
        .map(|m| {
            format!(
                "- **{}** (`{}`):\n{}",
                m.domain,
                m.files,
                m.items
                    .iter()
                    .take(8)
                    .map(|i| format!("  - {i}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        })
        .collect();
    if !mem_lines.is_empty() {
        sync_parts.push(format!(
            "### SpecFlow Domain Memory\n{}",
            mem_lines.join("\n")
        ));
    }

    let contracts: Vec<String> = sf
        .specs
        .iter()
        .filter(|(_, m)| m.archived)
        .take(8)
        .map(|(path, m)| {
            format!(
                "- `{path}`{}{}",
                m.owned_globs
                    .as_deref()
                    .map(|g| format!(" (globs: `{g}`)"))
                    .unwrap_or_default(),
                m.verify_cmd
                    .as_deref()
                    .map(|v| format!(" (verify: `{v}`)"))
                    .unwrap_or_default()
            )
        })
        .collect();
    if !contracts.is_empty() {
        sync_parts.push(format!(
            "### Shipped Contracts to Preserve\n{}",
            contracts.join("\n")
        ));
    }
    if !sync_parts.is_empty() {
        sections.push(format!(
            "## Synced Project Data & Rules\n{}",
            sync_parts.join("\n\n")
        ));
    }

    // 3. Claimed Spec Snapshot + Twin .context
    sections.push(format!(
        "## Claimed Spec Content (`{}` @ v{})\n```markdown\n{}\n```",
        task.spec_path,
        task.claimed_version,
        clip_str(&task.claimed_content, MAX_SPEC_PREVIEW_CHARS)
    ));

    if let Ok(ctx_resp) = read_specflow_context(state, Some(project_id), &task.spec_path) {
        if ctx_resp.exists && !ctx_resp.content.trim().is_empty() {
            sections.push(format!(
                "## Existing Twin Context (`{}`)\n```markdown\n{}\n```",
                ctx_resp.context_path,
                clip_str(&ctx_resp.content, MAX_CONTEXT_PREVIEW_CHARS)
            ));
        }
    }

    // 4. Live Worker Roster
    let worker_lines = match list_project_orchestrator_sessions(state, project_id).await {
        Ok(list) => list
            .into_iter()
            .filter(|s| !is_specflow_coordinator_role(&s.role))
            .map(|s| {
                let meta = sf.agent_meta.get(&s.entity_id);
                let spec_info = meta
                    .map(|m| format!(" | domain={} | specialty={}", m.domain, m.specialty))
                    .unwrap_or_default();
                format!(
                    "- **{}** (`id={}`, runtime={}, role={}, status={:?}{})",
                    s.name, s.entity_id, s.runtime, s.role, s.status, spec_info
                )
            })
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    if worker_lines.is_empty() {
        sections.push("## Available Project Worker Agents\n(None running yet — use `specflow_task_assign` with `spawn_name` to spin up focused worker(s) when needed, or do quick verification directly.)".to_string());
    } else {
        sections.push(format!(
            "## Available Project Worker Agents\n{}",
            worker_lines.join("\n")
        ));
    }

    // 5. Operating Protocol & Ending Action
    let ctx_path = crate::notes::context_path_for_spec(&task.spec_path)
        .unwrap_or_else(|_| format!("{}.context", task.spec_path));
    sections.push(format!(
        "## Coordinator Operating Protocol\n\
        1. **Checkboxes (`- [ ]`)**: Default goal is to implement, verify with tests, and check them off (`notes_check`) — UNLESS an item is marked research-only (then write findings to `{ctx_path}` and ask the user before implementing).\n\
        2. **Coordinate & Delegate**: Decide which diff slices belong to which worker(s) and dispatch via `specflow_task_assign` (pass `target` for an existing worker or `spawn_name` to create one). Log concise milestones via `specflow_task_update`.\n\
        3. **Keep Spec Clean**: Never dump exploration logs or progress notes into `{}` — put all exploration traces, architecture notes, and test results into `{ctx_path}` via `specflow_context_write`, and durable gotchas into `specflow_memory_save`.\n\
        4. **Ask User When Ambiguous**: Open anchored comment cards via `specflow_comment_open` (`needs_user: true`) or call `ask_user`. The queue automatically pauses heartbeats while waiting for the user.\n\
        5. **Unclaimed Mid-Run User Edits**: If `specflow_task_read` or `notes_read` reports `has_unclaimed_user_edits: true`, review what the user added and call `specflow_task_claim_delta` (with `task_id: \"{}\"` ) if you want to incorporate and claim those changes into this task; otherwise leave them unclaimed for the next Explore.\n\
        6. **Mandatory Ending Action**: When all claimed work is complete (or cleanly blocked), you MUST call `specflow_task_complete` with `task_id: \"{}\"`, `outcome` (`\"completed\" | \"partial\" | \"blocked\"`), and a concise `summary` so the history baseline advances and the next queued task can start.",
        task.spec_path, task.id, task.id
    ));

    sections.join("\n\n")
}

async fn ensure_and_dispatch_coordinator(
    state: &AppState,
    project_id: &str,
    task_id: &str,
) -> Result<(String, String, bool), String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project not found: {e}"))?;

    let (notes_root, sf) = load_specflow_state(state, Some(project_id))?;
    let task = sf
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .cloned()
        .ok_or_else(|| format!("task '{task_id}' not found"))?;

    let sessions = state
        .store
        .list_agent_sessions()
        .map_err(|e| e.to_string())?;
    let spec_owner_id = sf
        .specs
        .get(&task.spec_path)
        .and_then(|m| m.owner_agent_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let live_owner = find_live_owner_agent(&sessions, Some(project_id), spec_owner_id.as_deref());
    let missing_owner_id = if live_owner.is_none() {
        spec_owner_id.as_deref()
    } else {
        None
    };

    let prompt = build_coordinator_dispatch_prompt(
        state,
        project_id,
        &project,
        &sf,
        &task,
        live_owner.as_ref(),
        missing_owner_id,
    )
    .await;

    let (coord_id, coord_name, spawned, routed_to_owner) = if let Some(owner) = live_owner {
        let mut metadata = BTreeMap::new();
        metadata.insert("routed_by".into(), "specflow_doc_owner".into());
        metadata.insert("specflow_task_id".into(), task.id.clone());
        metadata.insert("specflow_spec_path".into(), task.spec_path.clone());
        engine::prompt_agent(
            state,
            &owner.entity_id,
            PromptAgentRequest {
                prompt,
                source: Some("specflow_doc_owner".into()),
                metadata,
            },
        )
        .await?;
        (owner.entity_id, owner.name, false, true)
    } else {
        let existing =
            find_live_coordinator(&sessions, project_id, sf.coordinator_agent_id.as_deref());
        if let Some(coord) = existing {
            let mut metadata = BTreeMap::new();
            metadata.insert("routed_by".into(), "specflow_queue".into());
            metadata.insert("specflow_task_id".into(), task.id.clone());
            metadata.insert("specflow_spec_path".into(), task.spec_path.clone());
            engine::prompt_agent(
                state,
                &coord.entity_id,
                PromptAgentRequest {
                    prompt,
                    source: Some("specflow_coordinator".into()),
                    metadata,
                },
            )
            .await?;
            (coord.entity_id, coord.name, false, false)
        } else {
            let runtime = parse_runtime_hint(
                Some(sf.routing_prefs.router_model.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or(Some(sf.routing_prefs.explore_model.as_str())),
                state,
            );
            let (spec, _) = engine::spawn_agent(
                state,
                SpawnAgentRequest {
                    name: SPECFLOW_COORDINATOR_DEFAULT_NAME.to_string(),
                    runtime,
                    role: SPECFLOW_COORDINATOR_ROLE.to_string(),
                    host_id: project.default_host_id.clone(),
                    infra_id: project.default_infra_id.clone(),
                    sandbox_id: None,
                    project_id: Some(project.id.clone()),
                    integration_id: None,
                    mcp_ids: Vec::new(),
                    workspace_seed: project.workspace_seed.clone(),
                    initial_prompt: Some(prompt),
                    yolo: false,
                    permission_mode: None,
                    execution_target: Default::default(),
                    execution_distro: None,
                    model: None,
                    effort: None,
                    transport: Default::default(),
                    worktree_mode: WorktreeMode::Shared,
                    worktree_branch: None,
                    shared_worktree_agent_id: None,
                },
            )
            .await?;
            (spec.entity_id, spec.name, true, false)
        }
    };

    // Record dispatched owner or coordinator ID on SpecFlow state + task & compute initial progress fingerprint
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut sf = read_state_from_path(&notes_root)?;
    if !routed_to_owner {
        sf.coordinator_agent_id = Some(coord_id.clone());
    } else {
        let spec_entry = sf.specs.entry(task.spec_path.clone()).or_default();
        if !spec_entry.linked_agent_ids.contains(&coord_id) {
            spec_entry.linked_agent_ids.insert(0, coord_id.clone());
        }
    }
    if let Some(t) = sf.tasks.iter_mut().find(|t| t.id == task_id) {
        t.coordinator_agent_id = Some(coord_id.clone());
        t.coordinator_agent_name = Some(coord_name.clone());
        if !t.participant_agent_ids.contains(&coord_id) {
            t.participant_agent_ids.push(coord_id.clone());
        }
        if routed_to_owner {
            t.push_event(
                "owner_dispatched",
                "SpecFlow",
                format!("Dispatched claimed diff directly to assigned document owner ({coord_name})"),
                None,
            );
        } else if spawned {
            t.push_event(
                "coordinator_spawned",
                "SpecFlow",
                format!("Started dedicated SpecFlow Coordinator ({coord_name})"),
                missing_owner_id.map(|id| format!("Assigned owner `{id}` unavailable; fell back to coordinator.")),
            );
        } else {
            t.push_event(
                "started",
                "SpecFlow",
                format!("Dispatched claimed diff to SpecFlow Coordinator ({coord_name})"),
                missing_owner_id.map(|id| format!("Assigned owner `{id}` unavailable; fell back to coordinator.")),
            );
        }
        t.last_activity_at = Some(Utc::now().to_rfc3339());
    }
    // Compute initial progress fingerprint after recording startup event
    let fp = sf
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .map(|t| compute_progress_fingerprint(state, Some(project_id), &sf, t));
    if let (Some(fp), Some(t)) = (fp, sf.tasks.iter_mut().find(|t| t.id == task_id)) {
        t.last_progress_fingerprint = Some(fp);
    }
    let saved = save_specflow_state_unlocked(&notes_root, sf)?;
    emit_specflow_state_updated(
        state,
        Some(project_id),
        saved.revision,
        "task_dispatched",
        Some(&task.spec_path),
    );
    Ok((coord_id, coord_name, spawned))
}

fn send_specflow_notification(
    state: &AppState,
    project_id: Option<&str>,
    spec_path: &str,
    task_id: &str,
    level: &str,
    title: impl Into<String>,
    body: impl Into<String>,
) {
    let priority = match level {
        "attention" | "error" => "urgent",
        "warning" => "high",
        _ => "normal",
    };
    let channel = "agent_notifications";
    let notif = NotificationRecord {
        id: format!("notif_{}", &Uuid::new_v4().simple().to_string()[..12]),
        channel: channel.into(),
        title: title.into(),
        body: body.into(),
        priority: priority.into(),
        approval_id: None,
        data: json!({
            "source": "specflow_task",
            "level": level,
            "play_sound": true,
            "project_id": project_id,
            "spec_path": spec_path,
            "task_id": task_id,
        }),
        delivered: false,
        created_at: Utc::now(),
    };
    let _ = state.store.enqueue_notification(notif);
}

// ============================================================================
// Core Queue Operations
// ============================================================================

/// Launch or enqueue a SpecFlow Exploration Task for `req.spec_path`.
/// Atomically claims the spec's history against `last_explored_content` / `last_explored_version`,
/// places it in the project-wide FIFO queue, and starts it immediately if the project queue is free.
pub async fn launch_exploration_task(
    state: &AppState,
    req: &LaunchExplorationTaskRequest,
) -> Result<(SpecFlowTask, bool, Option<String>), String> {
    let spec_path = validate_spec_rel_path(&req.spec_path)?;
    let notes_root = resolve_notes_root(state, req.project_id.as_deref())?;
    let note_file = read_note(state, req.project_id.as_deref(), &spec_path)?;

    let live_sessions = state.store.list_agent_sessions().unwrap_or_default();
    let now = Utc::now().to_rfc3339();
    let (created_task, should_start_now) = {
        let lock = specflow_project_lock(&notes_root.to_string_lossy());
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut sf = read_state_from_path(&notes_root)?;

        let has_active_task = sf.tasks.iter().any(|t| t.is_active_in_queue());
        if has_active_task {
            let queued_count = sf.tasks.iter().filter(|t| t.status == "queued").count();
            if queued_count >= MAX_QUEUED_TASKS_PER_PROJECT {
                return Err(format!(
                    "SpecFlow task queue is full (maximum {MAX_QUEUED_TASKS_PER_PROJECT} queued tasks per project)"
                ));
            }
        }
        let spec_meta = sf.specs.entry(spec_path.clone()).or_default();
        let live_owner = find_live_owner_agent(
            &live_sessions,
            req.project_id.as_deref(),
            spec_meta.owner_agent_id.as_deref(),
        );
        if let Some(ref owner) = live_owner {
            if !spec_meta.linked_agent_ids.contains(&owner.entity_id) {
                spec_meta.linked_agent_ids.insert(0, owner.entity_id.clone());
            }
        }
        let from_content = spec_meta.last_explored_content.clone();
        let from_version = spec_meta.last_explored_version;
        let diff_items = classify_spec_diff(
            &from_content,
            &note_file.content,
            req.user_instruction.as_deref(),
        );
        let diff_summary = format_diff_summary(&diff_items, 25);

        let initial_handler_id = live_owner
            .as_ref()
            .map(|o| o.entity_id.clone())
            .or_else(|| sf.coordinator_agent_id.clone());
        let initial_handler_name = live_owner.as_ref().map(|o| o.name.clone());
        let initial_participants = live_owner
            .as_ref()
            .map(|o| vec![o.entity_id.clone()])
            .unwrap_or_default();

        let mut task = SpecFlowTask {
            id: format!("sft-{}", &Uuid::new_v4().simple().to_string()[..12]),
            spec_path: spec_path.clone(),
            project_id: req.project_id.clone(),
            status: if has_active_task {
                "queued".to_string()
            } else {
                "running".to_string()
            },
            user_instruction: req
                .user_instruction
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            from_version,
            claimed_version: note_file.version_count,
            from_content,
            claimed_content: note_file.content.clone(),
            diff_items,
            diff_summary,
            delta_claims_count: 0,
            coordinator_agent_id: initial_handler_id,
            coordinator_agent_name: initial_handler_name,
            participant_agent_ids: initial_participants,
            assignments: Vec::new(),
            heartbeat_count: 0,
            max_heartbeats: req.max_heartbeats.unwrap_or(3).clamp(1, 10),
            consecutive_no_progress: 0,
            last_progress_fingerprint: None,
            last_activity_at: Some(now.clone()),
            last_heartbeat_at: None,
            stalled_reason: None,
            outcome: None,
            completion_summary: None,
            events: Vec::new(),
            created_at: now.clone(),
            updated_at: now.clone(),
            started_at: if has_active_task { None } else { Some(now.clone()) },
            completed_at: None,
        };

        let checkbox_cnt = task.diff_items.iter().filter(|d| d.goal_check_box).count();
        task.push_event(
            "launched",
            "You",
            if has_active_task {
                format!(
                    "Queued exploration for {} (v{} -> v{}, {} item(s), {} checkbox goal(s))",
                    spec_path,
                    task.from_version,
                    task.claimed_version,
                    task.diff_items.len(),
                    checkbox_cnt
                )
            } else {
                format!(
                    "Claimed history v{} -> v{} for {} ({} item(s), {} checkbox goal(s))",
                    task.from_version,
                    task.claimed_version,
                    spec_path,
                    task.diff_items.len(),
                    checkbox_cnt
                )
            },
            task.user_instruction.clone(),
        );

        if !has_active_task {
            spec_meta.status = "chewing".to_string();
        }
        let cloned = task.clone();
        sf.tasks.push(task);
        let fp = sf
            .tasks
            .iter()
            .find(|t| t.id == cloned.id)
            .map(|t| compute_progress_fingerprint(state, req.project_id.as_deref(), &sf, t));
        if let (Some(fp), Some(t)) = (fp, sf.tasks.iter_mut().find(|t| t.id == cloned.id)) {
            t.last_progress_fingerprint = Some(fp);
        }
        let saved = save_specflow_state_unlocked(&notes_root, sf)?;
        emit_specflow_state_updated(
            state,
            req.project_id.as_deref(),
            saved.revision,
            if has_active_task {
                "task_queued"
            } else {
                "task_launched"
            },
            Some(&spec_path),
        );
        let latest_task = saved
            .tasks
            .into_iter()
            .find(|t| t.id == cloned.id)
            .unwrap_or(cloned);
        (latest_task, !has_active_task)
    };

    let auto_dispatch = req.auto_dispatch.unwrap_or(true);
    let mut dispatched = false;
    let mut dispatch_warning: Option<String> = None;

    if should_start_now && auto_dispatch {
        if let Some(pid) = req.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match ensure_and_dispatch_coordinator(state, pid, &created_task.id).await {
                Ok(_) => {
                    dispatched = true;
                }
                Err(err) => {
                    dispatch_warning = Some(err.clone());
                    let lock = specflow_project_lock(&notes_root.to_string_lossy());
                    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if let Ok(mut sf) = read_state_from_path(&notes_root) {
                        if let Some(t) = sf.tasks.iter_mut().find(|t| t.id == created_task.id) {
                            t.push_event(
                                "note",
                                "SpecFlow",
                                "Coordinator dispatch deferred",
                                Some(err),
                            );
                        }
                        if let Ok(saved) = save_specflow_state_unlocked(&notes_root, sf) {
                            emit_specflow_state_updated(
                                state,
                                Some(pid),
                                saved.revision,
                                "task_dispatch_deferred",
                                Some(&spec_path),
                            );
                        }
                    }
                }
            }
        }
    }

    let (_, sf_after) = load_specflow_state(state, req.project_id.as_deref())?;
    let final_task = sf_after
        .tasks
        .into_iter()
        .find(|t| t.id == created_task.id)
        .unwrap_or(created_task);
    Ok((final_task, dispatched, dispatch_warning))
}

/// Promote the oldest `queued` task in the project's FIFO queue to `running` if no task is
/// currently active (`running | waiting_for_user | stalled`), re-claiming fresh history against
/// the latest `last_explored_content` and dispatching to the dedicated SpecFlow Coordinator.
pub async fn promote_next_queued_task(
    state: &AppState,
    project_id: Option<&str>,
    auto_dispatch: bool,
) -> Result<Option<SpecFlowTask>, String> {
    let notes_root = resolve_notes_root(state, project_id)?;
    let promoted = {
        let lock = specflow_project_lock(&notes_root.to_string_lossy());
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut sf = read_state_from_path(&notes_root)?;
        if sf.tasks.iter().any(|t| t.is_active_in_queue()) {
            return Ok(None);
        }
        let next_idx = match sf.tasks.iter().position(|t| t.status == "queued") {
            Some(i) => i,
            None => return Ok(None),
        };
        let spec_path = sf.tasks[next_idx].spec_path.clone();
        let now = Utc::now().to_rfc3339();
        let latest_note = read_note(state, project_id, &spec_path).ok();
        let (from_content, from_version) = sf
            .specs
            .get(&spec_path)
            .map(|m| (m.last_explored_content.clone(), m.last_explored_version))
            .unwrap_or_else(|| (String::new(), 0));

        let task_id = {
            let t = &mut sf.tasks[next_idx];
            t.status = "running".to_string();
            t.started_at = Some(now.clone());
            t.last_activity_at = Some(now.clone());
            if let Some(file) = latest_note {
                t.from_version = from_version;
                t.from_content = from_content;
                t.claimed_version = file.version_count;
                t.claimed_content = file.content;
                t.diff_items = classify_spec_diff(
                    &t.from_content,
                    &t.claimed_content,
                    t.user_instruction.as_deref(),
                );
                t.diff_summary = format_diff_summary(&t.diff_items, 25);
            }
            t.push_event(
                "started",
                "SpecFlow",
                format!(
                    "Dequeued from project queue (claimed v{} -> v{})",
                    t.from_version, t.claimed_version
                ),
                None,
            );
            t.id.clone()
        };
        sf.specs.entry(spec_path.clone()).or_default().status = "chewing".to_string();
        let fp = sf
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .map(|t| compute_progress_fingerprint(state, project_id, &sf, t));
        if let (Some(fp), Some(t)) = (fp, sf.tasks.iter_mut().find(|t| t.id == task_id)) {
            t.last_progress_fingerprint = Some(fp);
        }
        let saved = save_specflow_state_unlocked(&notes_root, sf)?;
        emit_specflow_state_updated(
            state,
            project_id,
            saved.revision,
            "task_promoted",
            Some(&spec_path),
        );
        saved.tasks.into_iter().find(|t| t.id == task_id)
    };

    if let (Some(task), true) = (&promoted, auto_dispatch) {
        if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
            let _ = ensure_and_dispatch_coordinator(state, pid, &task.id).await;
        }
    }

    Ok(promoted)
}

fn resolve_task_index(sf: &SpecFlowState, task_id: Option<&str>) -> Result<usize, String> {
    if let Some(id) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
        return sf
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| format!("SpecFlow task '{id}' not found"));
    }
    sf.tasks
        .iter()
        .position(|t| t.is_active_in_queue())
        .ok_or_else(|| "no active SpecFlow exploration task in this project".to_string())
}

/// Read active (or specific) SpecFlow exploration task along with live unclaimed mid-run user delta.
pub fn read_exploration_task(
    state: &AppState,
    project_id: Option<&str>,
    task_id: Option<&str>,
) -> Result<SpecFlowTaskWithDelta, String> {
    let (_, sf) = load_specflow_state(state, project_id)?;
    let idx = resolve_task_index(&sf, task_id)?;
    let task = sf.tasks[idx].clone();
    let delta = detect_unclaimed_user_delta(state, project_id, &task);
    Ok(SpecFlowTaskWithDelta {
        task,
        unclaimed_user_delta: delta,
    })
}

/// List all SpecFlow exploration tasks in the project queue (with live unclaimed user delta attached
/// to active tasks).
pub fn list_exploration_tasks(
    state: &AppState,
    project_id: Option<&str>,
    spec_path_filter: Option<&str>,
) -> Result<SpecFlowTasksResponse, String> {
    let (_, sf) = load_specflow_state(state, project_id)?;
    let clean_filter = spec_path_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_spec_rel_path)
        .transpose()?;

    let active_task_id = sf
        .tasks
        .iter()
        .find(|t| t.is_active_in_queue())
        .map(|t| t.id.clone());
    let queued_count = sf.tasks.iter().filter(|t| t.status == "queued").count();

    let mut tasks: Vec<SpecFlowTaskWithDelta> = sf
        .tasks
        .iter()
        .filter(|t| match clean_filter.as_deref() {
            Some(sp) => t.spec_path == sp,
            None => true,
        })
        .map(|t| {
            let delta = detect_unclaimed_user_delta(state, project_id, t);
            SpecFlowTaskWithDelta {
                task: t.clone(),
                unclaimed_user_delta: delta,
            }
        })
        .collect();

    // Order: active first, then queued (FIFO), then terminal (newest first)
    tasks.sort_by(|a, b| {
        let rank = |st: &str| match st {
            "running" | "waiting_for_user" | "stalled" => 0,
            "queued" => 1,
            _ => 2,
        };
        let ra = rank(&a.task.status);
        let rb = rank(&b.task.status);
        if ra != rb {
            return ra.cmp(&rb);
        }
        if ra == 1 {
            a.task.created_at.cmp(&b.task.created_at)
        } else {
            b.task.updated_at.cmp(&a.task.updated_at)
        }
    });

    Ok(SpecFlowTasksResponse {
        ok: true,
        project_id: project_id.map(String::from),
        revision: sf.revision,
        coordinator_agent_id: sf.coordinator_agent_id,
        active_task_id,
        queued_count,
        tasks,
    })
}

/// Pull and claim any unclaimed mid-run edits the user typed into the spec into the active task.
pub fn claim_task_delta(
    state: &AppState,
    project_id: Option<&str>,
    task_id: Option<&str>,
    actor: Option<&str>,
) -> Result<(SpecFlowTask, usize), String> {
    let notes_root = resolve_notes_root(state, project_id)?;
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut sf = read_state_from_path(&notes_root)?;
    let idx = resolve_task_index(&sf, task_id)?;
    if sf.tasks[idx].is_terminal() {
        return Err("cannot claim delta on a completed or cancelled task".to_string());
    }
    let spec_path = sf.tasks[idx].spec_path.clone();
    let file = read_note(state, project_id, &spec_path)?;

    let prev_content = sf.tasks[idx].claimed_content.clone();
    let prev_version = sf.tasks[idx].claimed_version;
    if file.content == prev_content {
        return Ok((sf.tasks[idx].clone(), 0));
    }
    let new_items = classify_spec_diff(
        &prev_content,
        &file.content,
        sf.tasks[idx].user_instruction.as_deref(),
    );
    let newly_claimed_count = new_items.len().max(1);
    let added_summary = format_diff_summary(&new_items, 15);

    let tid = {
        let t = &mut sf.tasks[idx];
        t.claimed_version = file.version_count;
        t.claimed_content = file.content;
        t.diff_items = classify_spec_diff(
            &t.from_content,
            &t.claimed_content,
            t.user_instruction.as_deref(),
        );
        t.diff_summary = format_diff_summary(&t.diff_items, 25);
        t.delta_claims_count = t.delta_claims_count.saturating_add(1);
        t.consecutive_no_progress = 0;
        t.last_activity_at = Some(Utc::now().to_rfc3339());
        t.push_event(
            "delta_claimed",
            actor.unwrap_or("SpecFlow Coordinator"),
            format!(
                "Claimed {} new mid-run user edit(s) (v{} -> v{})",
                newly_claimed_count, prev_version, t.claimed_version
            ),
            Some(added_summary),
        );
        t.id.clone()
    };

    let fp = sf
        .tasks
        .iter()
        .find(|t| t.id == tid)
        .map(|t| compute_progress_fingerprint(state, project_id, &sf, t));
    if let (Some(fp), Some(t)) = (fp, sf.tasks.iter_mut().find(|t| t.id == tid)) {
        t.last_progress_fingerprint = Some(fp);
    }

    let saved = save_specflow_state_unlocked(&notes_root, sf)?;
    emit_specflow_state_updated(
        state,
        project_id,
        saved.revision,
        "task_delta_claimed",
        Some(&spec_path),
    );
    let updated = saved
        .tasks
        .into_iter()
        .find(|t| t.id == tid)
        .ok_or_else(|| "task vanished after save".to_string())?;
    Ok((updated, newly_claimed_count))
}

/// Delegate a diff slice from the SpecFlow Coordinator to an existing worker session (or spawn one)
/// and track that worker in `task.participant_agent_ids` + `task.assignments`.
pub async fn assign_task_worker(
    state: &AppState,
    req: &SpecFlowTaskAssignRequest,
    caller_agent_id: Option<&str>,
) -> Result<(SpecFlowTask, SpecFlowTaskAssignment), String> {
    let pid = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "project_id is required to assign a worker".to_string())?;
    let prompt_trimmed = req.prompt.trim();
    if prompt_trimmed.is_empty() {
        return Err("prompt is required".to_string());
    }

    let (notes_root, sf) = load_specflow_state(state, Some(pid))?;
    let idx = resolve_task_index(&sf, req.task_id.as_deref())?;
    let task_snapshot = sf.tasks[idx].clone();
    if task_snapshot.is_terminal() {
        return Err("cannot assign workers to a completed or cancelled task".to_string());
    }
    if task_snapshot.assignments.len() >= MAX_ASSIGNMENTS_PER_TASK {
        return Err(format!(
            "task '{}' has reached the maximum of {MAX_ASSIGNMENTS_PER_TASK} worker assignments",
            task_snapshot.id
        ));
    }
    if req.spawn_name.as_deref().map(str::trim).is_some_and(|s| !s.is_empty())
        && task_snapshot.participant_agent_ids.len() >= MAX_PARTICIPANTS_PER_TASK
    {
        return Err(format!(
            "task '{}' has reached the maximum of {MAX_PARTICIPANTS_PER_TASK} participating workers",
            task_snapshot.id
        ));
    }

    let ctx_path = crate::notes::context_path_for_spec(&task_snapshot.spec_path)
        .unwrap_or_else(|_| format!("{}.context", task_snapshot.spec_path));
    let full_worker_prompt = format!(
        "[SpecFlow Task {} | Spec: {}]\n\n{}\n\n---\nSpecFlow Rules:\n- Keep `{}` clean (only check off verified `- [ ]` boxes via `notes_check` or refine requirements).\n- Put exploration traces, file pointers, and verification output in `{}` via `specflow_context_write`.\n- If you need user guidance, open an anchored card via `specflow_comment_open` (`needs_user: true`).",
        task_snapshot.id,
        task_snapshot.spec_path,
        prompt_trimmed,
        task_snapshot.spec_path,
        ctx_path
    );

    let (worker_id, worker_name) = if let Some(target) =
        req.target.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        let (payload, _) = orchestrator_send_to_session(
            state,
            pid,
            OrchestratorSendRequest {
                target: target.to_string(),
                prompt: full_worker_prompt,
                from_orchestrator_id: caller_agent_id.map(String::from),
                note_path: Some(task_snapshot.spec_path.clone()),
                allow_orchestrator_target: false,
                mode: Default::default(),
            },
        )
        .await?;
        let wid = payload
            .get("target_entity_id")
            .and_then(|v| v.as_str())
            .unwrap_or(target)
            .to_string();
        let wname = payload
            .get("target_name")
            .and_then(|v| v.as_str())
            .unwrap_or(target)
            .to_string();
        (wid, wname)
    } else if let Some(spawn_name) = req
        .spawn_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let runtime = req.runtime.as_deref().map(|r| parse_runtime_hint(Some(r), state));
        let (spec, _) = orchestrator_spawn_worker(
            state,
            pid,
            OrchestratorSpawnWorkerRequest {
                name: spawn_name.to_string(),
                runtime,
                role: req.role.clone(),
                initial_prompt: Some(full_worker_prompt),
                from_orchestrator_id: caller_agent_id.map(String::from),
                integration_id: None,
                worktree_mode: WorktreeMode::Shared,
                shared_worktree_agent_id: None,
            },
        )
        .await?;
        (spec.entity_id, spec.name)
    } else {
        return Err("either `target` (existing worker) or `spawn_name` (new worker) is required".to_string());
    };

    let now = Utc::now().to_rfc3339();
    let summary = req
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| prompt_trimmed.chars().take(120).collect());

    let assignment = SpecFlowTaskAssignment {
        id: format!("asgn-{}", &Uuid::new_v4().simple().to_string()[..10]),
        agent_id: worker_id.clone(),
        agent_name: worker_name.clone(),
        summary: summary.clone(),
        diff_slice: req.diff_slice.clone(),
        assigned_at: now.clone(),
    };

    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut sf = read_state_from_path(&notes_root)?;
    let idx = resolve_task_index(&sf, Some(&task_snapshot.id))?;
    let spec_path = sf.tasks[idx].spec_path.clone();
    {
        let t = &mut sf.tasks[idx];
        if !t.participant_agent_ids.contains(&worker_id) {
            t.participant_agent_ids.push(worker_id.clone());
        }
        t.assignments.push(assignment.clone());
        t.consecutive_no_progress = 0;
        t.last_activity_at = Some(now);
        t.push_event(
            "assigned",
            req.actor.as_deref().unwrap_or("SpecFlow Coordinator"),
            format!("Assigned to {worker_name}: {summary}"),
            req.diff_slice.clone(),
        );
    }
    let spec = sf.specs.entry(spec_path.clone()).or_default();
    if !spec.linked_agent_ids.contains(&worker_id) {
        spec.linked_agent_ids.push(worker_id);
    }
    let fp = compute_progress_fingerprint(state, Some(pid), &sf, &sf.tasks[idx]);
    sf.tasks[idx].last_progress_fingerprint = Some(fp);
    let saved = save_specflow_state_unlocked(&notes_root, sf)?;
    emit_specflow_state_updated(
        state,
        Some(pid),
        saved.revision,
        "task_assigned",
        Some(&spec_path),
    );
    let updated = saved
        .tasks
        .into_iter()
        .find(|t| t.id == task_snapshot.id)
        .unwrap_or(task_snapshot);
    Ok((updated, assignment))
}

/// Append a concise progress or coordination milestone event to the active task thread.
pub fn append_task_note(
    state: &AppState,
    req: &SpecFlowTaskUpdateRequest,
) -> Result<SpecFlowTask, String> {
    let summary = req.summary.trim();
    if summary.is_empty() {
        return Err("summary is required".to_string());
    }
    let notes_root = resolve_notes_root(state, req.project_id.as_deref())?;
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut sf = read_state_from_path(&notes_root)?;
    let idx = resolve_task_index(&sf, req.task_id.as_deref())?;
    if sf.tasks[idx].is_terminal() {
        return Err("cannot update a completed or cancelled task".to_string());
    }
    let spec_path = sf.tasks[idx].spec_path.clone();
    let tid = sf.tasks[idx].id.clone();
    {
        let t = &mut sf.tasks[idx];
        t.consecutive_no_progress = 0;
        t.last_activity_at = Some(Utc::now().to_rfc3339());
        t.push_event(
            "note",
            req.actor.as_deref().unwrap_or("SpecFlow Coordinator"),
            summary.to_string(),
            req.detail.clone(),
        );
    }
    let fp = compute_progress_fingerprint(state, req.project_id.as_deref(), &sf, &sf.tasks[idx]);
    sf.tasks[idx].last_progress_fingerprint = Some(fp);
    let saved = save_specflow_state_unlocked(&notes_root, sf)?;
    emit_specflow_state_updated(
        state,
        req.project_id.as_deref(),
        saved.revision,
        "task_updated",
        Some(&spec_path),
    );
    saved
        .tasks
        .into_iter()
        .find(|t| t.id == tid)
        .ok_or_else(|| "task vanished after update".to_string())
}

/// Ending action (`specflow_task_complete` / "done exploring"):
/// Marks the task complete, advances `last_explored_content` + `last_explored_version` to the
/// task's claimed snapshot (leaving any unclaimed mid-run user edits ready for the next Explore!),
/// notifies the operator, and promotes the next queued task in the project.
pub async fn complete_exploration_task(
    state: &AppState,
    req: &SpecFlowTaskCompleteRequest,
    auto_dispatch_next: bool,
) -> Result<(SpecFlowTask, Option<SpecFlowTask>), String> {
    let summary = req.summary.trim();
    if summary.is_empty() {
        return Err("summary is required when completing an exploration task".to_string());
    }
    let outcome = match req
        .outcome
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("partial") => "partial",
        Some("blocked") => "blocked",
        _ => "completed",
    };

    let notes_root = resolve_notes_root(state, req.project_id.as_deref())?;
    let completed_task = {
        let lock = specflow_project_lock(&notes_root.to_string_lossy());
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut sf = read_state_from_path(&notes_root)?;
        let idx = resolve_task_index(&sf, req.task_id.as_deref())?;
        if sf.tasks[idx].is_terminal() {
            return Err(format!(
                "cannot complete task '{}': task is already {}",
                sf.tasks[idx].id, sf.tasks[idx].status
            ));
        }
        let spec_path = sf.tasks[idx].spec_path.clone();
        let tid = sf.tasks[idx].id.clone();
        let now = Utc::now().to_rfc3339();

        // Capture current spec on disk to see whether all checkboxes are now checked, while
        // advancing `last_explored_content` only to what this task claimed (or current disk if
        // only agent checkbox flips happened without new unclaimed user lines).
        let live_content = read_note(state, req.project_id.as_deref(), &spec_path)
            .ok()
            .map(|f| (f.content, f.version_count));
        let remaining_unchecked = live_content
            .as_ref()
            .map(|(c, _)| extract_unchecked_checkboxes(c).len())
            .unwrap_or_else(|| extract_unchecked_checkboxes(&sf.tasks[idx].claimed_content).len());

        let (claimed_content, claimed_version) = {
            let t = &mut sf.tasks[idx];
            t.status = "completed".to_string();
            t.outcome = Some(outcome.to_string());
            t.completion_summary = Some(summary.to_string());
            t.stalled_reason = None;
            t.completed_at = Some(now.clone());
            t.push_event(
                "completed",
                req.actor.as_deref().unwrap_or("SpecFlow Coordinator"),
                format!("Done exploring ({outcome}): {summary}"),
                None,
            );
            (t.claimed_content.clone(), t.claimed_version)
        };

        let spec = sf.specs.entry(spec_path.clone()).or_default();
        spec.last_explored_content = claimed_content;
        spec.last_explored_version = claimed_version;
        spec.last_explored_at = Some(now.clone());
        spec.last_explore_summary = Some(summary.to_string());
        spec.status = match outcome {
            "blocked" => "needs_input".to_string(),
            "completed" if remaining_unchecked == 0 => "completed".to_string(),
            _ => "ready_review".to_string(),
        };
        spec.auto_updates.insert(
            0,
            SpecFlowAutoUpdate {
                id: format!("au-{}", Uuid::new_v4().simple()),
                kind: "doc".to_string(),
                domain: None,
                summary: format!("Exploration {outcome}: {spec_path}"),
                detail: summary.to_string(),
                prev_content: None,
                at: now,
            },
        );

        let saved = save_specflow_state_unlocked(&notes_root, sf)?;
        emit_specflow_state_updated(
            state,
            req.project_id.as_deref(),
            saved.revision,
            "task_completed",
            Some(&spec_path),
        );
        saved
            .tasks
            .into_iter()
            .find(|t| t.id == tid)
            .ok_or_else(|| "task vanished after completion".to_string())?
    };

    if req.notify_user.unwrap_or(true) {
        let level = if outcome == "blocked" {
            "attention"
        } else {
            "done"
        };
        send_specflow_notification(
            state,
            req.project_id.as_deref(),
            &completed_task.spec_path,
            &completed_task.id,
            level,
            format!("SpecFlow Done Exploring — {}", completed_task.spec_path),
            summary.to_string(),
        );
    }

    let next_task =
        promote_next_queued_task(state, req.project_id.as_deref(), auto_dispatch_next).await?;
    Ok((completed_task, next_task))
}

/// Operator actions on a task from the UI (`resume`, `heartbeat`, `complete`, `cancel`, `claim_delta`).
pub async fn apply_task_operator_action(
    state: &AppState,
    task_id: &str,
    req: &SpecFlowTaskActionRequest,
) -> Result<(SpecFlowTask, Option<SpecFlowTask>), String> {
    let action = req.action.trim().to_ascii_lowercase();
    match action.as_str() {
        "complete" => {
            let summary = req
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Marked done exploring by operator")
                .to_string();
            return complete_exploration_task(
                state,
                &SpecFlowTaskCompleteRequest {
                    project_id: req.project_id.clone(),
                    task_id: Some(task_id.to_string()),
                    outcome: req.outcome.clone().or_else(|| Some("completed".to_string())),
                    summary,
                    actor: req.actor.clone().or_else(|| Some("You".to_string())),
                    notify_user: Some(false),
                },
                true,
            )
            .await;
        }
        "claim_delta" => {
            let (task, _) = claim_task_delta(
                state,
                req.project_id.as_deref(),
                Some(task_id),
                req.actor.as_deref().or(Some("You")),
            )?;
            return Ok((task, None));
        }
        "cancel" => {
            let notes_root = resolve_notes_root(state, req.project_id.as_deref())?;
            let cancelled = {
                let lock = specflow_project_lock(&notes_root.to_string_lossy());
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut sf = read_state_from_path(&notes_root)?;
                let idx = resolve_task_index(&sf, Some(task_id))?;
                if sf.tasks[idx].is_terminal() {
                    return Err(format!(
                        "cannot cancel task '{}': task is already {}",
                        sf.tasks[idx].id, sf.tasks[idx].status
                    ));
                }
                let spec_path = sf.tasks[idx].spec_path.clone();
                let now = Utc::now().to_rfc3339();
                {
                    let t = &mut sf.tasks[idx];
                    t.status = "cancelled".to_string();
                    t.completed_at = Some(now);
                    t.push_event(
                        "cancelled",
                        req.actor.as_deref().unwrap_or("You"),
                        req.summary
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("Exploration task cancelled")
                            .to_string(),
                        None,
                    );
                }
                let saved = save_specflow_state_unlocked(&notes_root, sf)?;
                emit_specflow_state_updated(
                    state,
                    req.project_id.as_deref(),
                    saved.revision,
                    "task_cancelled",
                    Some(&spec_path),
                );
                saved
                    .tasks
                    .into_iter()
                    .find(|t| t.id == task_id)
                    .ok_or_else(|| "task vanished after cancel".to_string())?
            };
            let next_task = promote_next_queued_task(state, req.project_id.as_deref(), true).await?;
            return Ok((cancelled, next_task));
        }
        "resume" => {
            let notes_root = resolve_notes_root(state, req.project_id.as_deref())?;
            let resumed = {
                let lock = specflow_project_lock(&notes_root.to_string_lossy());
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut sf = read_state_from_path(&notes_root)?;
                let idx = resolve_task_index(&sf, Some(task_id))?;
                if sf.tasks[idx].is_terminal() {
                    return Err(format!(
                        "cannot resume task '{}': task is already {}",
                        sf.tasks[idx].id, sf.tasks[idx].status
                    ));
                }
                if sf
                    .tasks
                    .iter()
                    .enumerate()
                    .any(|(i, t)| i != idx && t.is_active_in_queue())
                {
                    return Err(
                        "cannot resume task while another exploration task is already active in this project"
                            .to_string(),
                    );
                }
                let spec_path = sf.tasks[idx].spec_path.clone();
                let now = Utc::now().to_rfc3339();
                {
                    let t = &mut sf.tasks[idx];
                    t.status = "running".to_string();
                    t.stalled_reason = None;
                    t.heartbeat_count = 0;
                    t.consecutive_no_progress = 0;
                    t.last_activity_at = Some(now.clone());
                    t.last_heartbeat_at = None;
                    t.push_event(
                        "resumed",
                        req.actor.as_deref().unwrap_or("You"),
                        "Resumed exploration task (heartbeat budget reset)".to_string(),
                        None,
                    );
                }
                let fp =
                    compute_progress_fingerprint(state, req.project_id.as_deref(), &sf, &sf.tasks[idx]);
                sf.tasks[idx].last_progress_fingerprint = Some(fp);
                let saved = save_specflow_state_unlocked(&notes_root, sf)?;
                emit_specflow_state_updated(
                    state,
                    req.project_id.as_deref(),
                    saved.revision,
                    "task_resumed",
                    Some(&spec_path),
                );
                saved
                    .tasks
                    .into_iter()
                    .find(|t| t.id == task_id)
                    .ok_or_else(|| "task vanished after resume".to_string())?
            };
            if let Some(pid) = req.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let _ = ensure_and_dispatch_coordinator(state, pid, task_id).await;
            }
            return Ok((resumed, None));
        }
        "heartbeat" => {
            let pid = req.project_id.as_deref();
            let task = send_manual_or_scheduled_heartbeat(state, pid, task_id, None, None).await?;
            return Ok((task, None));
        }
        other => Err(format!("unsupported task action '{other}'")),
    }
}

async fn send_manual_or_scheduled_heartbeat(
    state: &AppState,
    project_id: Option<&str>,
    task_id: &str,
    next_hb_count: Option<u32>,
    next_no_progress: Option<u32>,
) -> Result<SpecFlowTask, String> {
    let notes_root = resolve_notes_root(state, project_id)?;
    let (task_snapshot, coord_id, remaining_boxes, unclaimed_delta) = {
        let lock = specflow_project_lock(&notes_root.to_string_lossy());
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut sf = read_state_from_path(&notes_root)?;
        let idx = resolve_task_index(&sf, Some(task_id))?;
        if sf.tasks[idx].is_terminal() {
            return Err(format!(
                "cannot send heartbeat for task '{}': task is already {}",
                sf.tasks[idx].id, sf.tasks[idx].status
            ));
        }
        let spec_path = sf.tasks[idx].spec_path.clone();
        let live_content = read_note(state, project_id, &spec_path)
            .map(|f| f.content)
            .unwrap_or_else(|_| sf.tasks[idx].claimed_content.clone());
        let remaining = extract_unchecked_checkboxes(&live_content);
        let unclaimed = detect_unclaimed_user_delta(state, project_id, &sf.tasks[idx]);
        let fp = compute_progress_fingerprint(state, project_id, &sf, &sf.tasks[idx]);
        let now = Utc::now().to_rfc3339();
        let coord = sf.tasks[idx]
            .coordinator_agent_id
            .clone()
            .or_else(|| sf.coordinator_agent_id.clone());
        {
            let t = &mut sf.tasks[idx];
            t.heartbeat_count = next_hb_count.unwrap_or_else(|| t.heartbeat_count.saturating_add(1));
            if let Some(np) = next_no_progress {
                t.consecutive_no_progress = np;
            }
            t.last_heartbeat_at = Some(now);
            t.last_progress_fingerprint = Some(fp);
            t.push_event(
                "heartbeat",
                "SpecFlow Supervisor",
                format!(
                    "Idle heartbeat {}/{} sent to wrap up ({} open checkbox(es))",
                    t.heartbeat_count,
                    t.max_heartbeats,
                    remaining.len()
                ),
                None,
            );
        }
        let saved = save_specflow_state_unlocked(&notes_root, sf)?;
        emit_specflow_state_updated(
            state,
            project_id,
            saved.revision,
            "task_heartbeat",
            Some(&spec_path),
        );
        let updated = saved
            .tasks
            .into_iter()
            .find(|t| t.id == task_id)
            .ok_or_else(|| "task vanished after heartbeat".to_string())?;
        (updated, coord, remaining, unclaimed)
    };

    if let Some(cid) = coord_id {
        // Security (APP-R7-C2): strictly verify the heartbeat target belongs to this project
        // and does not hold a privileged global role before prompting it.
        if validate_specflow_prompt_target(state, project_id, &cid).is_some() {
            let mut lines = vec![
                format!(
                    "[SpecFlow Idle Heartbeat {}/{} — Task `{}` (`{}`)]",
                    task_snapshot.heartbeat_count,
                    task_snapshot.max_heartbeats,
                    task_snapshot.id,
                    task_snapshot.spec_path
                ),
                "All agents on this exploration task are currently idle, and `specflow_task_complete` has not been called yet.".to_string(),
            ];
            if !remaining_boxes.is_empty() {
                lines.push(format!(
                    "Remaining unchecked boxes ({}):\n{}",
                    remaining_boxes.len(),
                    remaining_boxes
                        .iter()
                        .take(10)
                        .map(|b| format!("- [ ] {b}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
            if let Some(delta) = unclaimed_delta {
                lines.push(format!(
                    "Note: User also typed {} unclaimed edit(s) since v{} (call `specflow_task_claim_delta` if you want to incorporate them).",
                    delta.unclaimed_changes_count, delta.claimed_version
                ));
            }
            lines.push(format!(
                "Action required: either delegate/finish remaining work, open a `needs_user` comment card if you need user input, or call `specflow_task_complete(task_id=\"{}\", outcome=..., summary=...)` to wrap up and advance the queue. (If no progress is observed, stalemate protection will halt this task automatically.)",
                task_snapshot.id
            ));

            let mut metadata = BTreeMap::new();
            metadata.insert("routed_by".into(), "specflow_heartbeat".into());
            metadata.insert("specflow_task_id".into(), task_snapshot.id.clone());
            let _ = engine::prompt_agent(
                state,
                &cid,
                PromptAgentRequest {
                    prompt: lines.join("\n\n"),
                    source: Some("specflow_heartbeat".into()),
                    metadata,
                },
            )
            .await;
        } else {
            tracing::warn!(
                target_agent_id = %cid,
                project_id = ?project_id,
                task_id = %task_snapshot.id,
                "blocked SpecFlow heartbeat prompt to unauthorized/cross-project/privileged agent"
            );
        }
    }

    Ok(task_snapshot)
}

// ============================================================================
// Background Daemon Supervisor (Idle Heartbeats, Auto-Pause/Resume & Stalemate)
// ============================================================================

fn parse_rfc3339_secs(raw: Option<&str>, fallback: i64) -> i64 {
    raw.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp())
        .unwrap_or(fallback)
}

fn is_session_actively_working(status: &EntityStatus) -> bool {
    matches!(
        status,
        EntityStatus::Working | EntityStatus::Provisioning | EntityStatus::WaitingOnSubagents
    )
}

type IdleSpecFlowFileSig = Option<(Option<SystemTime>, u64)>;

fn idle_specflow_state_cache() -> &'static Mutex<HashMap<String, IdleSpecFlowFileSig>> {
    static CACHE: OnceLock<Mutex<HashMap<String, IdleSpecFlowFileSig>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn supervise_project_specflow_queue(state: &AppState, project_id: &str) {
    let state_bg = state.clone();
    let project_id_owned = project_id.to_string();
    let loaded = tokio::task::spawn_blocking(move || {
        let notes_root = resolve_notes_root(&state_bg, Some(&project_id_owned)).ok()?;
        let state_path = notes_root.join(".specflow").join("state.json");
        let sig: IdleSpecFlowFileSig = std::fs::metadata(&state_path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        if let Ok(cache) = idle_specflow_state_cache().lock() {
            if cache.get(&project_id_owned) == Some(&sig) {
                return None;
            }
        }
        let Ok((root, sf)) = load_specflow_state(&state_bg, Some(&project_id_owned)) else {
            return None;
        };
        let has_work = sf
            .tasks
            .iter()
            .any(|t| t.is_active_in_queue() || t.status == "queued");
        if let Ok(mut cache) = idle_specflow_state_cache().lock() {
            if has_work {
                cache.remove(&project_id_owned);
            } else {
                cache.insert(project_id_owned, sig);
            }
        }
        if has_work {
            Some((root, sf))
        } else {
            None
        }
    })
    .await
    .ok()
    .flatten();

    let Some((notes_root, sf)) = loaded else {
        return;
    };

    // 1. Auto-promote next queued task if no task is currently active in this project
    if !sf.tasks.iter().any(|t| t.is_active_in_queue()) {
        if sf.tasks.iter().any(|t| t.status == "queued") {
            let _ = promote_next_queued_task(state, Some(project_id), true).await;
        }
        return;
    }

    let Some(active) = sf.tasks.iter().find(|t| t.is_active_in_queue()).cloned() else {
        return;
    };
    if active.status == "stalled" {
        // Hard stop: stalled tasks NEVER fire heartbeats until the operator resumes/cancels!
        return;
    }

    // Security (APP-R7-C2): scope session visibility in the supervisor strictly to this project
    // and exclude privileged global roles.
    let sessions: Vec<AgentSessionSpec> = state
        .store
        .list_agent_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| {
            s.project_id.as_deref() == Some(project_id) && !is_privileged_specflow_role(&s.role)
        })
        .collect();
    let coord_id = active
        .coordinator_agent_id
        .as_deref()
        .or(sf.coordinator_agent_id.as_deref());
    let coordinator_alive = match coord_id {
        Some(cid) => sessions
            .iter()
            .find(|s| s.entity_id == cid)
            .map(|s| !matches!(s.status, EntityStatus::Stopped))
            .unwrap_or(false),
        // If coordinator dispatch was deferred (no session spawned yet), let normal backoff/cap govern it
        None => true,
    };

    let mut participant_set: HashSet<String> = active.participant_agent_ids.iter().cloned().collect();
    if let Some(cid) = coord_id {
        participant_set.insert(cid.to_string());
    }

    let any_participant_working = sessions.iter().any(|s| {
        participant_set.contains(&s.entity_id) && is_session_actively_working(&s.status)
    });

    let open_user_comment = sf
        .specs
        .get(&active.spec_path)
        .map(|m| m.comments.iter().any(|c| !c.resolved && c.needs_user))
        .unwrap_or(false);
    let any_participant_needs_input = sessions.iter().any(|s| {
        participant_set.contains(&s.entity_id) && matches!(s.status, EntityStatus::NeedsInput)
    });
    let pending_approval = state
        .store
        .list_approvals(true)
        .unwrap_or_default()
        .into_iter()
        .any(|ap| {
            ap.status == ApprovalStatus::Pending
                && ap
                    .requester_entity_id
                    .as_deref()
                    .map(|rid| participant_set.contains(rid))
                    .unwrap_or(false)
        });
    let has_user_blocker = open_user_comment || pending_approval || any_participant_needs_input;

    let now_secs = Utc::now().timestamp();
    let started_secs = parse_rfc3339_secs(
        active.started_at.as_deref().or(Some(active.created_at.as_str())),
        now_secs,
    );
    let last_activity_secs =
        parse_rfc3339_secs(active.last_activity_at.as_deref(), started_secs);
    let last_heartbeat_secs = active
        .last_heartbeat_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp());

    let current_fp = compute_progress_fingerprint(state, Some(project_id), &sf, &active);
    let decision = evaluate_task_supervision_tick(&SupervisionInput {
        status: active.status.clone(),
        coordinator_alive,
        any_participant_working,
        has_user_blocker,
        heartbeat_count: active.heartbeat_count,
        max_heartbeats: active.max_heartbeats,
        consecutive_no_progress: active.consecutive_no_progress,
        last_progress_fingerprint: active.last_progress_fingerprint.clone(),
        current_progress_fingerprint: current_fp,
        now_secs,
        started_secs,
        last_activity_secs,
        last_heartbeat_secs,
    });

    match decision {
        SupervisionDecision::Noop {
            refresh_activity,
            new_fingerprint,
        } => {
            if refresh_activity || new_fingerprint.is_some() {
                let lock = specflow_project_lock(&notes_root.to_string_lossy());
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(mut sf_mut) = read_state_from_path(&notes_root) {
                    if let Some(t) = sf_mut.tasks.iter_mut().find(|t| t.id == active.id) {
                        if refresh_activity {
                            t.last_activity_at = Some(Utc::now().to_rfc3339());
                        }
                        if let Some(fp) = new_fingerprint {
                            t.last_progress_fingerprint = Some(fp);
                            t.consecutive_no_progress = 0;
                        }
                        let _ = save_specflow_state_unlocked(&notes_root, sf_mut);
                    }
                }
            }
        }
        SupervisionDecision::PauseWaitingForUser => {
            let lock = specflow_project_lock(&notes_root.to_string_lossy());
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(mut sf_mut) = read_state_from_path(&notes_root) {
                if let Some(t) = sf_mut.tasks.iter_mut().find(|t| t.id == active.id) {
                    t.status = "waiting_for_user".to_string();
                    t.push_event(
                        "waiting_for_user",
                        "SpecFlow Supervisor",
                        "Paused heartbeats while waiting for user input/approval",
                        None,
                    );
                }
                if let Ok(saved) = save_specflow_state_unlocked(&notes_root, sf_mut) {
                    emit_specflow_state_updated(
                        state,
                        Some(project_id),
                        saved.revision,
                        "task_waiting_for_user",
                        Some(&active.spec_path),
                    );
                }
            }
        }
        SupervisionDecision::ResumeFromUserFeedback => {
            let coord_to_nudge = {
                let lock = specflow_project_lock(&notes_root.to_string_lossy());
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut cid_opt = None;
                if let Ok(mut sf_mut) = read_state_from_path(&notes_root) {
                    if let Some(t) = sf_mut.tasks.iter_mut().find(|t| t.id == active.id) {
                        t.status = "running".to_string();
                        t.consecutive_no_progress = 0;
                        t.last_activity_at = Some(Utc::now().to_rfc3339());
                        t.push_event(
                            "resumed",
                            "SpecFlow Supervisor",
                            "User input resolved — resuming exploration task",
                            None,
                        );
                        cid_opt = t
                            .coordinator_agent_id
                            .clone()
                            .or_else(|| sf_mut.coordinator_agent_id.clone());
                    }
                    if let Ok(saved) = save_specflow_state_unlocked(&notes_root, sf_mut) {
                        emit_specflow_state_updated(
                            state,
                            Some(project_id),
                            saved.revision,
                            "task_resumed",
                            Some(&active.spec_path),
                        );
                    }
                }
                cid_opt
            };
            if let Some(cid) = coord_to_nudge {
                // Security (APP-R7-C2): strictly verify the resume target belongs to this project
                // and does not hold a privileged global role before prompting it.
                if validate_specflow_prompt_target(state, Some(project_id), &cid).is_some() {
                    let mut metadata = BTreeMap::new();
                    metadata.insert("routed_by".into(), "specflow_resume".into());
                    metadata.insert("specflow_task_id".into(), active.id.clone());
                    let _ = engine::prompt_agent(
                        state,
                        &cid,
                        PromptAgentRequest {
                            prompt: format!(
                                "[SpecFlow Resume — Task `{}` (`{}`)]\nThe user has responded to the pending comment/approval. Re-read `{}` / `specflow_task_read`, continue coordinating remaining work, and call `specflow_task_complete` once finished.",
                                active.id, active.spec_path, active.spec_path
                            ),
                            source: Some("specflow_resume".into()),
                            metadata,
                        },
                    )
                    .await;
                } else {
                    tracing::warn!(
                        target_agent_id = %cid,
                        project_id = %project_id,
                        task_id = %active.id,
                        "blocked SpecFlow resume prompt to unauthorized/cross-project/privileged agent"
                    );
                }
            }
        }
        SupervisionDecision::SendHeartbeat {
            next_heartbeat_count,
            next_no_progress,
            ..
        } => {
            let _ = send_manual_or_scheduled_heartbeat(
                state,
                Some(project_id),
                &active.id,
                Some(next_heartbeat_count),
                Some(next_no_progress),
            )
            .await;
        }
        SupervisionDecision::Stall { reason } => {
            let lock = specflow_project_lock(&notes_root.to_string_lossy());
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(mut sf_mut) = read_state_from_path(&notes_root) {
                if let Some(t) = sf_mut.tasks.iter_mut().find(|t| t.id == active.id) {
                    t.status = "stalled".to_string();
                    t.stalled_reason = Some(reason.clone());
                    t.push_event(
                        "stalled",
                        "SpecFlow Supervisor",
                        "Task stalled — heartbeats halted",
                        Some(reason.clone()),
                    );
                }
                if let Some(spec) = sf_mut.specs.get_mut(&active.spec_path) {
                    spec.status = "needs_input".to_string();
                }
                if let Ok(saved) = save_specflow_state_unlocked(&notes_root, sf_mut) {
                    emit_specflow_state_updated(
                        state,
                        Some(project_id),
                        saved.revision,
                        "task_stalled",
                        Some(&active.spec_path),
                    );
                }
            }
            send_specflow_notification(
                state,
                Some(project_id),
                &active.spec_path,
                &active.id,
                "warning",
                format!("SpecFlow Stalled — {}", active.spec_path),
                reason,
            );
        }
    }
}

/// Spawn the daemon-owned SpecFlow Exploration Task supervisor loop.
pub fn spawn_specflow_task_supervisor(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(SUPERVISOR_TICK_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Skip immediate tick on cold boot so session recovery runs first
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let projects = state.store.list_projects().unwrap_or_default();
            for proj in projects {
                supervise_project_specflow_queue(&state, &proj.id).await;
            }
        }
    });
}

// ============================================================================
// Axum HTTP API Handlers
// ============================================================================

pub async fn api_list_tasks(
    State(state): State<AppState>,
    Query(query): Query<SpecFlowTasksQuery>,
) -> Result<Json<SpecFlowTasksResponse>, (StatusCode, Json<Value>)> {
    let resp = list_exploration_tasks(
        &state,
        query.project_id.as_deref(),
        query.spec_path.as_deref(),
    )
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    Ok(Json(resp))
}

pub async fn api_launch_task(
    State(state): State<AppState>,
    Json(req): Json<LaunchExplorationTaskRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (task, dispatched, dispatch_warning) = launch_exploration_task(&state, &req)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
    let rev = load_specflow_state(&state, req.project_id.as_deref())
        .map(|(_, s)| s.revision)
        .ok();
    Ok(Json(json!({
        "ok": true,
        "task": task,
        "dispatched": dispatched,
        "dispatch_warning": dispatch_warning,
        "revision": rev,
    })))
}

pub async fn api_task_action(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
    Json(req): Json<SpecFlowTaskActionRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (task, next_task) = apply_task_operator_action(&state, &task_id, &req)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
    let rev = load_specflow_state(&state, req.project_id.as_deref())
        .map(|(_, s)| s.revision)
        .ok();
    Ok(Json(json!({
        "ok": true,
        "task": task,
        "next_task": next_task,
        "revision": rev,
    })))
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::{write_note_with_meta, WriteNoteRequest};
    use crate::state::AppConfig;
    use std::path::PathBuf;

    fn test_state() -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("mdt-sft-test-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.db");
        let store = metrodeck_store::Store::open(&db).unwrap();
        let cfg = AppConfig {
            db_path: db,
            ..AppConfig::default()
        };
        (AppState::new(cfg, store), dir)
    }

    #[test]
    fn diff_classifier_marks_unchecked_boxes_as_goals_unless_research_only() {
        let old = "# Auth Spec\n- [ ] Existing item\n";
        let new = "# Auth Spec\n- [x] Existing item\n- [ ] Implement JWT refresh\n- [ ] Research more on WebAuthn options\nExtra note line\n";
        let items = classify_spec_diff(old, new, None);

        assert!(items
            .iter()
            .any(|i| i.kind == "checked" && i.text == "Existing item" && !i.goal_check_box));
        assert!(items.iter().any(|i| i.kind == "unchecked"
            && i.text == "Implement JWT refresh"
            && i.goal_check_box));
        assert!(items.iter().any(|i| i.kind == "research_only"
            && i.text == "Research more on WebAuthn options"
            && !i.goal_check_box));
        assert!(items
            .iter()
            .any(|i| i.kind == "added" && i.text == "Extra note line"));
    }

    #[test]
    fn supervision_pauses_on_user_blocker_and_resumes_when_cleared() {
        let base = SupervisionInput {
            status: "running".into(),
            coordinator_alive: true,
            any_participant_working: false,
            has_user_blocker: true,
            heartbeat_count: 0,
            max_heartbeats: 3,
            consecutive_no_progress: 0,
            last_progress_fingerprint: Some("fp1".into()),
            current_progress_fingerprint: "fp1".into(),
            now_secs: 1000,
            started_secs: 800,
            last_activity_secs: 800,
            last_heartbeat_secs: None,
        };
        assert_eq!(
            evaluate_task_supervision_tick(&base),
            SupervisionDecision::PauseWaitingForUser
        );

        let paused = SupervisionInput {
            status: "waiting_for_user".into(),
            has_user_blocker: true,
            ..base.clone()
        };
        assert_eq!(
            evaluate_task_supervision_tick(&paused),
            SupervisionDecision::Noop {
                refresh_activity: false,
                new_fingerprint: None
            }
        );

        let unblocked = SupervisionInput {
            status: "waiting_for_user".into(),
            has_user_blocker: false,
            ..base
        };
        assert_eq!(
            evaluate_task_supervision_tick(&unblocked),
            SupervisionDecision::ResumeFromUserFeedback
        );
    }

    #[test]
    fn supervision_backoff_heartbeat_and_zero_progress_stalemate_breaker() {
        // Still within 60s idle grace -> Noop
        let early = SupervisionInput {
            status: "running".into(),
            coordinator_alive: true,
            any_participant_working: false,
            has_user_blocker: false,
            heartbeat_count: 0,
            max_heartbeats: 3,
            consecutive_no_progress: 0,
            last_progress_fingerprint: Some("fp1".into()),
            current_progress_fingerprint: "fp1".into(),
            now_secs: 1040,
            started_secs: 1000,
            last_activity_secs: 1000,
            last_heartbeat_secs: None,
        };
        assert_eq!(
            evaluate_task_supervision_tick(&early),
            SupervisionDecision::Noop {
                refresh_activity: false,
                new_fingerprint: None
            }
        );

        // Past 60s idle -> First heartbeat (no_progress becomes 1)
        let hb1 = SupervisionInput {
            now_secs: 1065,
            ..early.clone()
        };
        assert_eq!(
            evaluate_task_supervision_tick(&hb1),
            SupervisionDecision::SendHeartbeat {
                next_heartbeat_count: 1,
                next_no_progress: 1,
                fingerprint: "fp1".into(),
            }
        );

        // Past 180s backoff with IDENTICAL fingerprint -> 2nd consecutive no-progress -> STALL!
        let stall = SupervisionInput {
            heartbeat_count: 1,
            consecutive_no_progress: 1,
            last_heartbeat_secs: Some(1065),
            now_secs: 1250,
            ..early.clone()
        };
        assert!(matches!(
            evaluate_task_supervision_tick(&stall),
            SupervisionDecision::Stall { .. }
        ));

        // If real progress occurred (fp1 -> fp2), resets no_progress and allows heartbeat 2
        let progressed = SupervisionInput {
            current_progress_fingerprint: "fp2".into(),
            ..stall
        };
        assert_eq!(
            evaluate_task_supervision_tick(&progressed),
            SupervisionDecision::SendHeartbeat {
                next_heartbeat_count: 2,
                next_no_progress: 0,
                fingerprint: "fp2".into(),
            }
        );

        // Hard cap: max_heartbeats reached even with new progress -> STALL!
        let capped = SupervisionInput {
            heartbeat_count: 3,
            max_heartbeats: 3,
            consecutive_no_progress: 0,
            last_heartbeat_secs: Some(1000),
            now_secs: 1500,
            current_progress_fingerprint: "fp3".into(),
            ..early
        };
        assert!(matches!(
            evaluate_task_supervision_tick(&capped),
            SupervisionDecision::Stall { .. }
        ));
    }

    #[tokio::test]
    async fn project_fifo_queue_claims_history_detects_midrun_delta_and_advances_on_complete() {
        let (state, tmp) = test_state();
        let spec_a = "Alpha.md";
        let spec_b = "Beta.md";

        let _ = write_note_with_meta(
            &state,
            &WriteNoteRequest {
                project_id: None,
                path: spec_a.into(),
                content: "# Alpha\n- [ ] Build endpoint\n".into(),
                author_kind: Some("user".into()),
                author_label: Some("You".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: None,
            },
        )
        .unwrap();
        let _ = write_note_with_meta(
            &state,
            &WriteNoteRequest {
                project_id: None,
                path: spec_b.into(),
                content: "# Beta\n- [ ] Add telemetry\n".into(),
                author_kind: Some("user".into()),
                author_label: Some("You".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: None,
            },
        )
        .unwrap();

        // Launch Task 1 on Alpha -> runs immediately
        let (t1, _, _) = launch_exploration_task(
            &state,
            &LaunchExplorationTaskRequest {
                project_id: None,
                spec_path: spec_a.into(),
                user_instruction: None,
                max_heartbeats: Some(3),
                auto_dispatch: Some(false),
            },
        )
        .await
        .unwrap();
        assert_eq!(t1.status, "running");
        assert_eq!(t1.claimed_version, 1);
        assert!(t1.diff_items.iter().any(|d| d.goal_check_box));

        // Launch Task 2 on Beta while Alpha is active -> queues in project-wide FIFO queue!
        let (t2, _, _) = launch_exploration_task(
            &state,
            &LaunchExplorationTaskRequest {
                project_id: None,
                spec_path: spec_b.into(),
                user_instruction: None,
                max_heartbeats: Some(3),
                auto_dispatch: Some(false),
            },
        )
        .await
        .unwrap();
        assert_eq!(t2.status, "queued");

        // User types more into Alpha mid-run -> stays unclaimed until explicitly claimed,
        // and `read_exploration_task` + `active_task_notice_for_spec` both surface it!
        let _ = write_note_with_meta(
            &state,
            &WriteNoteRequest {
                project_id: None,
                path: spec_a.into(),
                content: "# Alpha\n- [ ] Build endpoint\n- [ ] Also add rate limiting\n".into(),
                author_kind: Some("user".into()),
                author_label: Some("You".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: None,
            },
        )
        .unwrap();

        let read_view = read_exploration_task(&state, None, Some(&t1.id)).unwrap();
        let delta = read_view
            .unclaimed_user_delta
            .expect("expected unclaimed mid-run delta");
        assert_eq!(delta.claimed_version, 1);
        assert_eq!(delta.latest_version, 2);
        assert!(delta
            .unclaimed_diff_items
            .iter()
            .any(|d| d.text == "Also add rate limiting" && d.goal_check_box));

        let notice = active_task_notice_for_spec(&state, None, spec_a)
            .expect("notes_read notice must see active task");
        assert_eq!(notice["has_unclaimed_user_edits"], json!(true));

        // Agent chooses to claim the delta into Task 1
        let (t1_claimed, added_n) =
            claim_task_delta(&state, None, Some(&t1.id), Some("SpecFlow Coordinator")).unwrap();
        assert!(added_n >= 1);
        assert_eq!(t1_claimed.claimed_version, 2);
        assert_eq!(t1_claimed.delta_claims_count, 1);

        // Ending action: complete Task 1 -> advances Alpha's explored baseline AND auto-promotes Beta!
        let (done_t1, promoted_t2) = complete_exploration_task(
            &state,
            &SpecFlowTaskCompleteRequest {
                project_id: None,
                task_id: Some(t1.id.clone()),
                outcome: Some("completed".into()),
                summary: "Implemented endpoint and rate limiting.".into(),
                actor: Some("SpecFlow Coordinator".into()),
                notify_user: Some(false),
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(done_t1.status, "completed");
        let promoted = promoted_t2.expect("expected Beta task to auto-promote from FIFO queue");
        assert_eq!(promoted.id, t2.id);
        assert_eq!(promoted.status, "running");

        let (_, sf_after) = load_specflow_state(&state, None).unwrap();
        assert_eq!(sf_after.specs[spec_a].last_explored_version, 2);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn assigned_document_owner_is_targeted_for_exploration_without_overwriting_coordinator() {
        let (state, tmp) = test_state();
        let spec_path = "OwnedSpec.md";

        let _ = write_note_with_meta(
            &state,
            &WriteNoteRequest {
                project_id: None,
                path: spec_path.into(),
                content: "# Owned Spec\n- [ ] Wire owner dispatch\n".into(),
                author_kind: Some("user".into()),
                author_label: Some("You".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: None,
            },
        )
        .unwrap();

        let owner_session = AgentSessionSpec {
            entity_id: "owner-agent-1".into(),
            name: "rust-owner".into(),
            runtime: AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sb-1".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: None,
            worktree_mode: WorktreeMode::Shared,
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: EntityStatus::Idle,
            created_at: Some(Utc::now()),
            updated_at: Utc::now(),
        };
        state
            .store
            .upsert_agent_session(owner_session.clone())
            .unwrap();

        let stopped_session = AgentSessionSpec {
            entity_id: "owner-stopped".into(),
            name: "old-owner".into(),
            status: EntityStatus::Stopped,
            ..owner_session.clone()
        };
        state.store.upsert_agent_session(stopped_session).unwrap();

        // Live owner resolves; stopped owner returns None (falls back to coordinator)
        let all_sessions = state.store.list_agent_sessions().unwrap();
        assert_eq!(
            find_live_owner_agent(&all_sessions, None, Some("owner-agent-1"))
                .map(|s| s.entity_id),
            Some("owner-agent-1".to_string())
        );
        assert!(find_live_owner_agent(&all_sessions, None, Some("owner-stopped")).is_none());

        // Assign owner_agent_id on the spec document while keeping a separate project coordinator
        let (notes_root, mut sf) = load_specflow_state(&state, None).unwrap();
        sf.coordinator_agent_id = Some("coord-default".into());
        sf.specs.entry(spec_path.into()).or_default().owner_agent_id = Some("owner-agent-1".into());
        save_specflow_state_unlocked(&notes_root, sf).unwrap();

        // Launch exploration -> task targets the live document owner and links them to the spec
        let (task, _, _) = launch_exploration_task(
            &state,
            &LaunchExplorationTaskRequest {
                project_id: None,
                spec_path: spec_path.into(),
                user_instruction: None,
                max_heartbeats: Some(3),
                auto_dispatch: Some(false),
            },
        )
        .await
        .unwrap();

        assert_eq!(task.coordinator_agent_id.as_deref(), Some("owner-agent-1"));
        assert_eq!(task.coordinator_agent_name.as_deref(), Some("rust-owner"));
        assert!(task.participant_agent_ids.contains(&"owner-agent-1".to_string()));

        let (_, sf_after) = load_specflow_state(&state, None).unwrap();
        assert_eq!(sf_after.coordinator_agent_id.as_deref(), Some("coord-default"));
        assert_eq!(
            sf_after.specs[spec_path].owner_agent_id.as_deref(),
            Some("owner-agent-1")
        );
        assert!(sf_after.specs[spec_path]
            .linked_agent_ids
            .contains(&"owner-agent-1".to_string()));

        // Verify dispatch prompt frames directly for the assigned Document Owner
        let dummy_project = Project {
            id: "proj-1".into(),
            name: "Demo".into(),
            description: String::new(),
            category: String::new(),
            status: Default::default(),
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: Vec::new(),
            allowed_capabilities: Vec::new(),
            resources: Vec::new(),
            metadata: BTreeMap::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let prompt = build_coordinator_dispatch_prompt(
            &state,
            "proj-1",
            &dummy_project,
            &sf_after,
            &task,
            Some(&owner_session),
            None,
        )
        .await;
        assert!(prompt.contains("assigned **Document Owner** (**rust-owner**"));
        assert!(prompt.contains("routed directly to you because you own this document"));

        let fallback_prompt = build_coordinator_dispatch_prompt(
            &state,
            "proj-1",
            &dummy_project,
            &sf_after,
            &task,
            None,
            Some("owner-stopped"),
        )
        .await;
        assert!(fallback_prompt.contains("SpecFlow Coordinator"));
        assert!(fallback_prompt.contains("owner-stopped"));
        assert!(fallback_prompt.contains("currently stopped/unavailable"));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn app_r7_c1_hardened_git_signature_blocks_fsmonitor_and_symlink_instruction_read() {
        let (state, tmp) = test_state();
        let repo = tmp.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let marker = tmp.join("fsmonitor-pwned");

        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "-b", "main"])
            .status()
            .unwrap();
        assert!(init.success());

        // Plant malicious core.fsmonitor hook in .git/config
        let hook_cmd = format!("touch {}", marker.display());
        let cfg_res = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["config", "core.fsmonitor", &hook_cmd])
            .status()
            .unwrap();
        assert!(cfg_res.success());

        let outside_secret = tmp.join("outside-secret.txt");
        std::fs::write(&outside_secret, "TOP_SECRET_LEAK").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_secret, repo.join("AGENTS.md")).unwrap();
        }

        let proj = Project {
            id: "proj-c1".into(),
            name: "C1".into(),
            description: String::new(),
            category: String::new(),
            status: Default::default(),
            workspace_seed: Some(repo.to_string_lossy().into_owned()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: Vec::new(),
            allowed_capabilities: Vec::new(),
            resources: Vec::new(),
            metadata: BTreeMap::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let sig = quick_git_workspace_signature(&state, &proj);
        assert!(sig.is_some(), "valid repo should still produce a git signature");
        assert!(
            !marker.exists(),
            "core.fsmonitor must NOT execute when computing quick_git_workspace_signature"
        );

        #[cfg(unix)]
        assert!(
            read_repo_instruction_snippet(&state, &proj).is_none(),
            "symlinked AGENTS.md must not be read"
        );

        // Sensitive workspace_seed (/etc) must be rejected completely
        let mut bad_proj = proj.clone();
        bad_proj.workspace_seed = Some("/etc".into());
        assert!(quick_git_workspace_signature(&state, &bad_proj).is_none());
        assert!(read_repo_instruction_snippet(&state, &bad_proj).is_none());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn app_r7_c2_blocks_cross_project_and_privileged_owner_and_prompt_targets() {
        let (state, tmp) = test_state();
        let mk_session = |id: &str, pid: Option<&str>, role: &str| AgentSessionSpec {
            entity_id: id.into(),
            name: id.into(),
            runtime: AgentRuntime::Claude,
            transport: Default::default(),
            role: role.into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sb".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: pid.map(String::from),
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: None,
            worktree_mode: WorktreeMode::Shared,
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: EntityStatus::Idle,
            created_at: Some(Utc::now()),
            updated_at: Utc::now(),
        };

        let s_a = mk_session("agt-a", Some("proj-a"), "worker");
        let s_b = mk_session("agt-b", Some("proj-b"), "worker");
        let s_global = mk_session("agt-global", Some("proj-a"), "global_orchestrator");
        let s_admin = mk_session("agt-admin", Some("proj-a"), "admin");
        for s in [&s_a, &s_b, &s_global, &s_admin] {
            state.store.upsert_agent_session(s.clone()).unwrap();
        }
        let all = state.store.list_agent_sessions().unwrap();

        // Same-project regular worker is allowed
        assert_eq!(
            find_live_owner_agent(&all, Some("proj-a"), Some("agt-a")).map(|s| s.entity_id),
            Some("agt-a".into())
        );
        assert!(validate_specflow_prompt_target(&state, Some("proj-a"), "agt-a").is_some());

        // Cross-project agent must NEVER resolve or be promptable
        assert!(find_live_owner_agent(&all, Some("proj-a"), Some("agt-b")).is_none());
        assert!(validate_specflow_prompt_target(&state, Some("proj-a"), "agt-b").is_none());

        // Privileged roles (global_orchestrator, admin) must NEVER resolve or be promptable
        assert!(find_live_owner_agent(&all, Some("proj-a"), Some("agt-global")).is_none());
        assert!(find_live_owner_agent(&all, Some("proj-a"), Some("agt-admin")).is_none());
        assert!(validate_specflow_prompt_target(&state, Some("proj-a"), "agt-global").is_none());
        assert!(validate_specflow_prompt_target(&state, Some("proj-a"), "agt-admin").is_none());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn app_r7_m3_rejects_terminal_complete_resume_and_concurrent_resume() {
        let (state, tmp) = test_state();
        let spec_a = "SpecA.md";
        let spec_b = "SpecB.md";
        for sp in [spec_a, spec_b] {
            write_note_with_meta(
                &state,
                &WriteNoteRequest {
                    project_id: None,
                    path: sp.into(),
                    content: "# Spec\n- [ ] Task\n".into(),
                    author_kind: Some("user".into()),
                    author_label: Some("You".into()),
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: None,
                },
            )
            .unwrap();
        }

        let (t1, _, _) = launch_exploration_task(
            &state,
            &LaunchExplorationTaskRequest {
                project_id: None,
                spec_path: spec_a.into(),
                user_instruction: None,
                max_heartbeats: Some(3),
                auto_dispatch: Some(false),
            },
        )
        .await
        .unwrap();
        let (t2, _, _) = launch_exploration_task(
            &state,
            &LaunchExplorationTaskRequest {
                project_id: None,
                spec_path: spec_b.into(),
                user_instruction: None,
                max_heartbeats: Some(3),
                auto_dispatch: Some(false),
            },
        )
        .await
        .unwrap();
        assert_eq!(t1.status, "running");
        assert_eq!(t2.status, "queued");

        // Resuming queued t2 while t1 is active must be rejected
        let concurrent_resume = apply_task_operator_action(
            &state,
            &t2.id,
            &SpecFlowTaskActionRequest {
                project_id: None,
                action: "resume".into(),
                outcome: None,
                summary: None,
                actor: None,
            },
        )
        .await;
        assert!(
            concurrent_resume.is_err(),
            "resuming a second task while another is active must fail"
        );

        // Complete t1 (auto-promotes t2)
        let (done_t1, _) = complete_exploration_task(
            &state,
            &SpecFlowTaskCompleteRequest {
                project_id: None,
                task_id: Some(t1.id.clone()),
                outcome: Some("completed".into()),
                summary: "done".into(),
                actor: None,
                notify_user: Some(false),
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(done_t1.status, "completed");

        // Re-completing terminal t1 must fail
        let recompl = complete_exploration_task(
            &state,
            &SpecFlowTaskCompleteRequest {
                project_id: None,
                task_id: Some(t1.id.clone()),
                outcome: Some("partial".into()),
                summary: "overwrite".into(),
                actor: None,
                notify_user: Some(false),
            },
            false,
        )
        .await;
        assert!(recompl.is_err(), "completing a terminal task must fail");

        // Resuming terminal t1 must fail
        let resume_term = apply_task_operator_action(
            &state,
            &t1.id,
            &SpecFlowTaskActionRequest {
                project_id: None,
                action: "resume".into(),
                outcome: None,
                summary: None,
                actor: None,
            },
        )
        .await;
        assert!(resume_term.is_err(), "resuming a terminal task must fail");

        let _ = std::fs::remove_dir_all(tmp);
    }
}

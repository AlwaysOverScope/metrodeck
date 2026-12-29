//! Disk-backed SpecFlow Mode state (`<notes_root>/.specflow/state.json`).
//!
//! Human-readable specs (`*.md`) and spatial canvas boards (`*.board.json`) live
//! natively in `.metrodeck/notes/` via [`crate::notes`]. This module stores the
//! structured SpecFlow metadata beside them inside a dot-prefixed `.specflow/`
//! directory (automatically hidden from the notes file tree, canonical/symlink-
//! verified via `resolve_notes_root`, and synced by `storage_sync`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::notes::resolve_notes_root;
use crate::state::AppState;

const SPECFLOW_DIR_NAME: &str = ".specflow";
#[cfg(test)]
const SPECFLOW_STATE_FILE: &str = "state.json";
pub const SPECFLOW_STATE_REL_PATH: &str = ".specflow/state.json";
pub const SPECFLOW_SCHEMA_VERSION: u32 = 1;
pub const SPECFLOW_MIN_READER_VERSION: u32 = 1;
const MAX_MEMORY_ITEMS_PER_DOMAIN: usize = 30;
const MAX_AUTO_UPDATES_PER_SPEC: usize = 40;
const MAX_DOMAIN_MEMORY_BUCKETS: usize = 500;
const MAX_SPECS: usize = 500;
const MAX_COMMENTS_PER_SPEC: usize = 500;
const MAX_MESSAGES_PER_COMMENT: usize = 500;
const MAX_PREV_CONTENT_BYTES: usize = 128 * 1024;
const MAX_TASKS_PER_PROJECT: usize = 80;
pub(crate) const MAX_QUEUED_TASKS_PER_PROJECT: usize = 32;
const MAX_EVENTS_PER_TASK: usize = 120;
const MAX_TASK_CONTENT_BYTES: usize = 128 * 1024;
const MAX_DIFF_ITEMS_PER_TASK: usize = 200;
pub(crate) const MAX_ASSIGNMENTS_PER_TASK: usize = 32;
pub(crate) const MAX_PARTICIPANTS_PER_TASK: usize = 32;
const MAX_TASK_STRING_BYTES: usize = 8 * 1024;
const MAX_DIFF_ITEM_TEXT_BYTES: usize = 2 * 1024;
const MAX_COMMENT_TEXT_BYTES: usize = 8 * 1024;
const MAX_MEMORY_ITEM_BYTES: usize = 4 * 1024;
const MAX_LINKED_AGENTS_PER_SPEC: usize = 64;

pub(crate) fn specflow_project_lock(key: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub(crate) fn validate_spec_rel_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.contains('\0') || trimmed.contains('\\') {
        return Err("invalid spec_path".to_string());
    }
    let mut parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty()
                    || s.starts_with('.')
                    || s == ".git"
                    || s == ".history"
                    || s == SPECFLOW_DIR_NAME
                {
                    return Err(format!("invalid spec_path segment '{s}'"));
                }
                parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("spec_path cannot escape notes vault".to_string());
            }
        }
    }
    if parts.is_empty() {
        return Err("spec_path is required".to_string());
    }
    Ok(parts.join("/"))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn default_schema_version() -> u32 {
    SPECFLOW_SCHEMA_VERSION
}

fn default_min_reader_version() -> u32 {
    SPECFLOW_MIN_READER_VERSION
}

fn default_updated_at() -> String {
    Utc::now().to_rfc3339()
}

/// Allowlist for files inside `<workspace>/.metrodeck/notes/` that participate in portable and
/// multi-device sync. Explicitly permits `.specflow/state.json` (never arbitrary dotfiles or
/// migration `.bak.json` files) alongside `.md` notes, `.context` twin brain-dump files, and
/// `.board.json` spatial canvases.
pub fn is_syncable_notes_rel_path(rel_path: &str) -> bool {
    let trimmed = rel_path.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return false;
    }
    if trimmed == SPECFLOW_STATE_REL_PATH {
        return true;
    }
    if trimmed.split('/').any(|seg| seg.is_empty() || seg.starts_with('.')) {
        return false;
    }
    let low = trimmed.to_lowercase();
    low.ends_with(".md")
        || low.ends_with(".txt")
        || low.ends_with(".context")
        || low.ends_with(".board.json")
        || low.ends_with(".deck.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowRoutingPrefs {
    pub router_model: String,
    /// `"auto_warm"` | `"reuse_only"` | `"spawn_fresh"` | `"pinned"`
    pub policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_agent_id: Option<String>,
    pub explore_model: String,
    pub build_model: String,
}

impl Default for SpecFlowRoutingPrefs {
    fn default() -> Self {
        Self {
            router_model: "Gemini 2.5 Flash (fast team-matcher)".to_string(),
            policy: "auto_warm".to_string(),
            pinned_agent_id: None,
            explore_model: "Gemini 2.5 Flash".to_string(),
            build_model: "Auto (Match Agent Specialty)".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowAgentMeta {
    pub domain: String,
    pub specialty: String,
    pub auto_route: bool,
}

impl Default for SpecFlowAgentMeta {
    fn default() -> Self {
        Self {
            domain: "General".to_string(),
            specialty: String::new(),
            auto_route: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowDomainMemory {
    pub id: String,
    pub domain: String,
    pub files: String,
    pub items: Vec<String>,
}

impl Default for SpecFlowDomainMemory {
    fn default() -> Self {
        Self {
            id: format!("mem-{}", Uuid::new_v4().simple()),
            domain: "General".to_string(),
            files: "**".to_string(),
            items: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowDeterministicTest {
    pub id: String,
    pub name: String,
    pub cmd: String,
    /// `"pass"` | `"fail"` | `"running"` | `"pending"`
    pub status: String,
    pub claim: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl Default for SpecFlowDeterministicTest {
    fn default() -> Self {
        Self {
            id: format!("dt-{}", Uuid::new_v4().simple()),
            name: String::new(),
            cmd: String::new(),
            status: "pending".to_string(),
            claim: String::new(),
            last_output: None,
            updated_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SpecFlowCommentAnchor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_exact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_hint: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowCommentMessage {
    /// `"agent"` | `"user"`
    pub role: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

impl Default for SpecFlowCommentMessage {
    fn default() -> Self {
        Self {
            role: "agent".to_string(),
            text: String::new(),
            author: None,
            created_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowCommentCard {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default)]
    pub anchor: SpecFlowCommentAnchor,
    pub anchor_label: String,
    pub needs_user: bool,
    pub resolved: bool,
    /// `"waiting"` | `"deciding"` | `"acting"` | `"resolved"`
    pub agent_state: String,
    pub messages: Vec<SpecFlowCommentMessage>,
    pub created_at: String,
    pub updated_at: String,
}

impl Default for SpecFlowCommentCard {
    fn default() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            id: format!("cm-{}", Uuid::new_v4().simple()),
            agent_id: None,
            agent_name: "agent".to_string(),
            model: None,
            machine: None,
            anchor: SpecFlowCommentAnchor::default(),
            anchor_label: "General note".to_string(),
            needs_user: true,
            resolved: false,
            agent_state: "waiting".to_string(),
            messages: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowAutoUpdate {
    pub id: String,
    /// `"doc"` | `"memory"` | `"context"`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub summary: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_content: Option<String>,
    pub at: String,
}

impl Default for SpecFlowAutoUpdate {
    fn default() -> Self {
        Self {
            id: format!("au-{}", Uuid::new_v4().simple()),
            kind: "doc".to_string(),
            domain: None,
            summary: String::new(),
            detail: String::new(),
            prev_content: None,
            at: Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowSpecMeta {
    /// `"draft"` | `"chewing"` | `"needs_input"` | `"ready_review"` | `"completed"`
    pub status: String,
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shipped_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_globs: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verify: Option<String>,
    #[serde(default)]
    pub last_explored_content: String,
    #[serde(default)]
    pub last_explored_version: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_explored_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_explore_summary: Option<String>,
    #[serde(default)]
    pub linked_agent_ids: Vec<String>,
    /// Optional assigned owner agent ID responsible for this spec document & its exploration tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_agent_id: Option<String>,
    #[serde(default)]
    pub deterministic_tests: Vec<SpecFlowDeterministicTest>,
    #[serde(default)]
    pub comments: Vec<SpecFlowCommentCard>,
    #[serde(default)]
    pub auto_updates: Vec<SpecFlowAutoUpdate>,
}

impl Default for SpecFlowSpecMeta {
    fn default() -> Self {
        Self {
            status: "draft".to_string(),
            archived: false,
            shipped_at: None,
            owned_globs: None,
            verify_cmd: None,
            last_verify: None,
            last_explored_content: String::new(),
            last_explored_version: 0,
            last_explored_at: None,
            last_explore_summary: None,
            linked_agent_ids: Vec::new(),
            owner_agent_id: None,
            deterministic_tests: Vec::new(),
            comments: Vec::new(),
            auto_updates: Vec::new(),
        }
    }
}

fn default_max_heartbeats() -> u32 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SpecFlowDiffItem {
    /// `"unchecked"` | `"checked"` | `"added"` | `"removed"` | `"research_only"`
    pub kind: String,
    pub text: String,
    pub raw: String,
    /// True when this item is an unchecked `- [ ]` checkbox whose default goal is
    /// to implement/verify and check the box off unless the user requested research-only.
    pub goal_check_box: bool,
}

impl Default for SpecFlowDiffItem {
    fn default() -> Self {
        Self {
            kind: "added".to_string(),
            text: String::new(),
            raw: String::new(),
            goal_check_box: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SpecFlowTaskEvent {
    pub id: String,
    /// `"launched"` | `"started"` | `"coordinator_spawned"` | `"assigned"` | `"delta_claimed"`
    /// | `"note"` | `"waiting_for_user"` | `"resumed"` | `"heartbeat"` | `"stalled"`
    /// | `"completed"` | `"cancelled"`
    pub kind: String,
    pub actor: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub at: String,
}

impl Default for SpecFlowTaskEvent {
    fn default() -> Self {
        Self {
            id: format!("ev-{}", Uuid::new_v4().simple()),
            kind: "note".to_string(),
            actor: "SpecFlow".to_string(),
            summary: String::new(),
            detail: None,
            at: Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SpecFlowTaskAssignment {
    pub id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_slice: Option<String>,
    pub assigned_at: String,
}

impl Default for SpecFlowTaskAssignment {
    fn default() -> Self {
        Self {
            id: format!("asgn-{}", Uuid::new_v4().simple()),
            agent_id: String::new(),
            agent_name: String::new(),
            summary: String::new(),
            diff_slice: None,
            assigned_at: Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowTask {
    pub id: String,
    pub spec_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// `"queued"` | `"running"` | `"waiting_for_user"` | `"completed"` | `"stalled"` | `"cancelled"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_instruction: Option<String>,

    // History claim snapshot
    #[serde(default)]
    pub from_version: usize,
    #[serde(default)]
    pub claimed_version: usize,
    #[serde(default)]
    pub from_content: String,
    #[serde(default)]
    pub claimed_content: String,
    #[serde(default)]
    pub diff_items: Vec<SpecFlowDiffItem>,
    #[serde(default)]
    pub diff_summary: String,
    #[serde(default)]
    pub delta_claims_count: u32,

    // Dedicated under-the-hood coordinator & participating worker sessions
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_agent_name: Option<String>,
    #[serde(default)]
    pub participant_agent_ids: Vec<String>,
    #[serde(default)]
    pub assignments: Vec<SpecFlowTaskAssignment>,

    // Idle heartbeat & stalemate / token-leak protection
    #[serde(default)]
    pub heartbeat_count: u32,
    #[serde(default = "default_max_heartbeats")]
    pub max_heartbeats: u32,
    #[serde(default)]
    pub consecutive_no_progress: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_progress_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_reason: Option<String>,

    // Ending action result (`specflow_task_complete`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_summary: Option<String>,

    // Task thread timeline & timestamps
    #[serde(default)]
    pub events: Vec<SpecFlowTaskEvent>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

impl Default for SpecFlowTask {
    fn default() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            id: format!("sft-{}", &Uuid::new_v4().simple().to_string()[..12]),
            spec_path: String::new(),
            project_id: None,
            status: "queued".to_string(),
            user_instruction: None,
            from_version: 0,
            claimed_version: 0,
            from_content: String::new(),
            claimed_content: String::new(),
            diff_items: Vec::new(),
            diff_summary: String::new(),
            delta_claims_count: 0,
            coordinator_agent_id: None,
            coordinator_agent_name: None,
            participant_agent_ids: Vec::new(),
            assignments: Vec::new(),
            heartbeat_count: 0,
            max_heartbeats: default_max_heartbeats(),
            consecutive_no_progress: 0,
            last_progress_fingerprint: None,
            last_activity_at: Some(now.clone()),
            last_heartbeat_at: None,
            stalled_reason: None,
            outcome: None,
            completion_summary: None,
            events: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
            started_at: None,
            completed_at: None,
        }
    }
}

impl SpecFlowTask {
    pub fn is_terminal(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "cancelled")
    }

    pub fn is_active_in_queue(&self) -> bool {
        matches!(self.status.as_str(), "running" | "waiting_for_user" | "stalled")
    }

    pub fn push_event(
        &mut self,
        kind: impl Into<String>,
        actor: impl Into<String>,
        summary: impl Into<String>,
        detail: Option<String>,
    ) {
        let now = Utc::now().to_rfc3339();
        self.events.push(SpecFlowTaskEvent {
            id: format!("ev-{}", &Uuid::new_v4().simple().to_string()[..10]),
            kind: kind.into(),
            actor: actor.into(),
            summary: summary.into(),
            detail,
            at: now.clone(),
        });
        if self.events.len() > MAX_EVENTS_PER_TASK {
            let excess = self.events.len() - MAX_EVENTS_PER_TASK;
            self.events.drain(0..excess);
        }
        self.updated_at = now;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpecFlowState {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_min_reader_version")]
    pub min_reader_version: u32,
    pub revision: u64,
    #[serde(default = "default_updated_at")]
    pub updated_at: String,
    pub routing_prefs: SpecFlowRoutingPrefs,
    pub agent_meta: BTreeMap<String, SpecFlowAgentMeta>,
    pub domain_memory: Vec<SpecFlowDomainMemory>,
    pub specs: BTreeMap<String, SpecFlowSpecMeta>,
    /// Project-scoped dedicated under-the-hood SpecFlow Coordinator session ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_agent_id: Option<String>,
    /// Project-wide FIFO exploration task queue & completed task history.
    #[serde(default)]
    pub tasks: Vec<SpecFlowTask>,
}

impl Default for SpecFlowState {
    fn default() -> Self {
        Self {
            version: SPECFLOW_SCHEMA_VERSION,
            schema_version: SPECFLOW_SCHEMA_VERSION,
            min_reader_version: SPECFLOW_MIN_READER_VERSION,
            revision: 0,
            updated_at: Utc::now().to_rfc3339(),
            routing_prefs: SpecFlowRoutingPrefs::default(),
            agent_meta: BTreeMap::new(),
            domain_memory: default_domain_memory(),
            specs: BTreeMap::new(),
            coordinator_agent_id: None,
            tasks: Vec::new(),
        }
    }
}

fn default_domain_memory() -> Vec<SpecFlowDomainMemory> {
    vec![
        SpecFlowDomainMemory {
            id: "mem-core".to_string(),
            domain: "Core & Backend".to_string(),
            files: "crates/**, src/**, server/**".to_string(),
            items: Vec::new(),
        },
        SpecFlowDomainMemory {
            id: "mem-ui".to_string(),
            domain: "UI & Client".to_string(),
            files: "ui/**, web/**, app/**".to_string(),
            items: Vec::new(),
        },
        SpecFlowDomainMemory {
            id: "mem-ops".to_string(),
            domain: "Infra & CI".to_string(),
            files: ".github/**, scripts/**, deploy/**".to_string(),
            items: Vec::new(),
        },
    ]
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowQuery {
    #[serde(default)]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PutSpecFlowStateRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub state: SpecFlowState,
    /// Optional optimistic concurrency guard: when supplied, rejected with `409 Conflict`
    /// if the disk revision has advanced past `base_revision`.
    #[serde(default)]
    pub base_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpecFlowStateResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub root_dir: String,
    pub revision: u64,
    pub state: SpecFlowState,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowCommentMutationRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub spec_path: String,
    /// `"open"` | `"reply"` | `"close"`
    pub action: String,
    #[serde(default)]
    pub comment_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub machine: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub quote_exact: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub suffix: Option<String>,
    #[serde(default)]
    pub line_hint: Option<usize>,
    #[serde(default)]
    pub needs_user: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowMemorySaveRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub domain: String,
    pub item: String,
    #[serde(default)]
    pub files: Option<String>,
    #[serde(default)]
    pub spec_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowContextQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    pub spec_path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpecFlowContextWriteRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub spec_path: String,
    pub content: String,
    /// `"replace"` (default) | `"append"`
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub author_kind: Option<String>,
    #[serde(default)]
    pub author_label: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub base_version: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpecFlowContextResponse {
    pub ok: bool,
    pub spec_path: String,
    pub context_path: String,
    pub exists: bool,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abs_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_count: Option<usize>,
}

#[cfg(test)]
fn specflow_state_path(notes_root: &Path) -> PathBuf {
    notes_root.join(SPECFLOW_DIR_NAME).join(SPECFLOW_STATE_FILE)
}

fn validated_specflow_state_path(notes_root: &Path) -> Result<PathBuf, String> {
    crate::notes::ensure_no_symlink_components(notes_root, Path::new(SPECFLOW_STATE_REL_PATH))
}

/// Parse a raw SpecFlow state JSON document, verify reader compatibility, and run sequential
/// schema migrations (`v0 -> v1`, extensible for future `v1 -> v2`, ...).
///
/// Fails closed if `min_reader_version > SPECFLOW_SCHEMA_VERSION` so an older MetroDeck daemon
/// never silently strips or corrupts a newer SpecFlow state file.
pub fn parse_and_migrate_specflow_state(raw: &str) -> Result<(SpecFlowState, bool, u32), String> {
    if raw.trim().is_empty() {
        return Ok((SpecFlowState::default(), false, SPECFLOW_SCHEMA_VERSION));
    }
    let mut val: Value = serde_json::from_str(raw)
        .map_err(|e| format!("failed to parse SpecFlow state JSON: {e}"))?;
    let Some(obj) = val.as_object_mut() else {
        return Err("SpecFlow state root must be a JSON object".to_string());
    };

    let min_reader = obj
        .get("min_reader_version")
        .and_then(|v| v.as_u64())
        .unwrap_or(1) as u32;
    if min_reader > SPECFLOW_SCHEMA_VERSION {
        return Err(format!(
            "SpecFlow state requires min_reader_version {min_reader}, but this daemon supports up to {SPECFLOW_SCHEMA_VERSION} — upgrade MetroDeck before modifying"
        ));
    }

    let source_version = obj
        .get("schema_version")
        .and_then(|v| v.as_u64())
        .or_else(|| obj.get("version").and_then(|v| v.as_u64()))
        .unwrap_or(0) as u32;

    let mut cur_version = source_version;
    let mut migrated = false;

    // Migration v0 -> v1: backfill version metadata & default memory buckets
    if cur_version < 1 {
        obj.insert("version".to_string(), json!(1));
        obj.insert("schema_version".to_string(), json!(1));
        obj.insert("min_reader_version".to_string(), json!(1));
        if !obj.contains_key("updated_at") {
            obj.insert("updated_at".to_string(), json!(Utc::now().to_rfc3339()));
        }
        cur_version = 1;
        migrated = true;
    }

    // Backfill `schema_version` / `min_reader_version` on pre-migration v1 files cleanly
    if !obj.contains_key("schema_version") || !obj.contains_key("min_reader_version") {
        obj.insert("schema_version".to_string(), json!(cur_version));
        obj.insert(
            "min_reader_version".to_string(),
            json!(SPECFLOW_MIN_READER_VERSION),
        );
        migrated = true;
    }

    let mut sf: SpecFlowState = serde_json::from_value(val)
        .map_err(|e| format!("failed to deserialize SpecFlow state: {e}"))?;
    sf.version = sf.schema_version.max(SPECFLOW_SCHEMA_VERSION);
    sf.schema_version = sf.version;
    sf.min_reader_version = sf.min_reader_version.max(SPECFLOW_MIN_READER_VERSION);
    if sf.domain_memory.is_empty() {
        sf.domain_memory = default_domain_memory();
    }
    clamp_state_limits(&mut sf);

    Ok((sf, migrated, source_version))
}

fn merge_comment_cards(
    primary: &[SpecFlowCommentCard],
    secondary: &[SpecFlowCommentCard],
) -> Vec<SpecFlowCommentCard> {
    let mut by_id: BTreeMap<String, SpecFlowCommentCard> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for card in primary {
        if !by_id.contains_key(&card.id) {
            order.push(card.id.clone());
        }
        by_id.insert(card.id.clone(), card.clone());
    }
    for card in secondary {
        if let Some(existing) = by_id.get_mut(&card.id) {
            // Append-merge messages from both sides deduped by (role, text, created_at)
            for msg in &card.messages {
                let dup = existing.messages.iter().any(|m| {
                    m.role == msg.role && m.text == msg.text && m.created_at == msg.created_at
                });
                if !dup {
                    existing.messages.push(msg.clone());
                }
            }
            if card.updated_at > existing.updated_at {
                existing.resolved = card.resolved;
                existing.needs_user = card.needs_user;
                existing.agent_state = card.agent_state.clone();
                existing.updated_at = card.updated_at.clone();
            }
        } else {
            order.push(card.id.clone());
            by_id.insert(card.id.clone(), card.clone());
        }
    }
    order.into_iter().filter_map(|id| by_id.remove(&id)).collect()
}

fn merge_domain_memory(
    primary: &[SpecFlowDomainMemory],
    secondary: &[SpecFlowDomainMemory],
) -> Vec<SpecFlowDomainMemory> {
    let mut out = primary.to_vec();
    for bucket in secondary {
        if let Some(existing) = out
            .iter_mut()
            .find(|b| b.id == bucket.id || b.domain.eq_ignore_ascii_case(&bucket.domain))
        {
            for item in &bucket.items {
                if !existing.items.iter().any(|i| i.eq_ignore_ascii_case(item)) {
                    existing.items.push(item.clone());
                }
            }
        } else {
            out.push(bucket.clone());
        }
    }
    out
}

fn merge_specflow_states(local: &SpecFlowState, remote: &SpecFlowState) -> SpecFlowState {
    let remote_is_primary = (remote.schema_version, remote.revision, remote.updated_at.as_str())
        >= (local.schema_version, local.revision, local.updated_at.as_str());
    let (primary, secondary) = if remote_is_primary {
        (remote, local)
    } else {
        (local, remote)
    };

    let mut merged = primary.clone();
    merged.domain_memory = merge_domain_memory(&primary.domain_memory, &secondary.domain_memory);

    for (path, sec_spec) in &secondary.specs {
        if let Some(pri_spec) = merged.specs.get_mut(path) {
            if pri_spec.owner_agent_id.is_none() {
                pri_spec.owner_agent_id = sec_spec.owner_agent_id.clone();
            }
            pri_spec.comments = merge_comment_cards(&pri_spec.comments, &sec_spec.comments);
            for au in &sec_spec.auto_updates {
                if !pri_spec.auto_updates.iter().any(|x| x.id == au.id) {
                    pri_spec.auto_updates.push(au.clone());
                }
            }
            pri_spec.auto_updates.sort_by(|a, b| b.at.cmp(&a.at));
            for dt in &sec_spec.deterministic_tests {
                if let Some(existing_dt) = pri_spec
                    .deterministic_tests
                    .iter_mut()
                    .find(|x| x.id == dt.id)
                {
                    if dt.updated_at > existing_dt.updated_at {
                        *existing_dt = dt.clone();
                    }
                } else {
                    pri_spec.deterministic_tests.push(dt.clone());
                }
            }
        } else {
            merged.specs.insert(path.clone(), sec_spec.clone());
        }
    }

    merged.revision = local.revision.max(remote.revision);
    if merged.updated_at < local.updated_at {
        merged.updated_at = local.updated_at.clone();
    }
    if merged.coordinator_agent_id.is_none() {
        merged.coordinator_agent_id = secondary.coordinator_agent_id.clone();
    }
    for sec_task in &secondary.tasks {
        if let Some(pri_task) = merged.tasks.iter_mut().find(|t| t.id == sec_task.id) {
            if sec_task.updated_at > pri_task.updated_at {
                let mut next = sec_task.clone();
                for ev in &pri_task.events {
                    if !next.events.iter().any(|x| x.id == ev.id) {
                        next.events.push(ev.clone());
                    }
                }
                next.events.sort_by(|a, b| a.at.cmp(&b.at));
                *pri_task = next;
            } else {
                for ev in &sec_task.events {
                    if !pri_task.events.iter().any(|x| x.id == ev.id) {
                        pri_task.events.push(ev.clone());
                    }
                }
                pri_task.events.sort_by(|a, b| a.at.cmp(&b.at));
            }
        } else {
            merged.tasks.push(sec_task.clone());
        }
    }
    clamp_state_limits(&mut merged);
    merged
}

/// Revision-, schema-, and set-union-safe merge used by multi-device sync (`storage_sync::merge_remote_bundle`).
/// Merges divergent comments, domain memory, auto-updates, and spec entries from both devices
/// instead of silently dropping the losing device's comment cards or memory items.
pub fn merge_specflow_state_json(
    local_raw: Option<&str>,
    remote_raw: &str,
) -> Result<Option<String>, String> {
    let (remote, _, _) = parse_and_migrate_specflow_state(remote_raw)?;
    if let Some(local_str) = local_raw {
        if !local_str.trim().is_empty() {
            let (local, _, _) = parse_and_migrate_specflow_state(local_str)?;
            let merged = merge_specflow_states(&local, &remote);
            let local_encoded = serde_json::to_string_pretty(&local)
                .map_err(|e| format!("failed to encode local SpecFlow state: {e}"))?;
            let merged_encoded = serde_json::to_string_pretty(&merged)
                .map_err(|e| format!("failed to encode merged SpecFlow state: {e}"))?;
            if merged_encoded == local_encoded {
                return Ok(None);
            }
            return Ok(Some(merged_encoded));
        }
    }
    let encoded = serde_json::to_string_pretty(&remote)
        .map_err(|e| format!("failed to encode merged SpecFlow state: {e}"))?;
    Ok(Some(encoded))
}

pub(crate) fn read_state_from_path(notes_root: &Path) -> Result<SpecFlowState, String> {
    let path = validated_specflow_state_path(notes_root)?;
    if !path.exists() {
        return Ok(SpecFlowState::default());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read SpecFlow state: {e}"))?;
    if raw.trim().is_empty() {
        return Ok(SpecFlowState::default());
    }
    let (sf, migrated, source_version) = parse_and_migrate_specflow_state(&raw)?;
    if migrated && source_version < SPECFLOW_SCHEMA_VERSION {
        // Preserve a one-time pre-migration backup beside state.json (like SQLite v0->v1 backup)
        let backup_rel = Path::new(SPECFLOW_DIR_NAME)
            .join(format!("state.v{source_version}.bak.json"));
        if let Ok(backup) = crate::notes::ensure_no_symlink_components(notes_root, &backup_rel) {
            if !backup.exists() {
                let _ = fs::write(&backup, &raw);
            }
        }
        let _ = write_state_atomic(notes_root, &sf);
    }
    Ok(sf)
}

fn write_state_atomic(notes_root: &Path, state: &SpecFlowState) -> Result<(), String> {
    let sf_dir =
        crate::notes::ensure_no_symlink_components(notes_root, Path::new(SPECFLOW_DIR_NAME))?;
    if !sf_dir.exists() {
        fs::create_dir_all(&sf_dir)
            .map_err(|e| format!("failed to create .specflow directory: {e}"))?;
    }
    let path = validated_specflow_state_path(notes_root)?;
    let encoded = serde_json::to_string_pretty(state)
        .map_err(|e| format!("failed to serialize SpecFlow state: {e}"))?;
    let tmp = path.with_extension(format!("json.tmp.{}", Uuid::new_v4().simple()));
    fs::write(&tmp, encoded)
        .map_err(|e| format!("failed to write temporary SpecFlow state: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to commit SpecFlow state atomically: {e}")
    })
}

fn clamp_state_limits(sf: &mut SpecFlowState) {
    if sf.domain_memory.len() > MAX_DOMAIN_MEMORY_BUCKETS {
        sf.domain_memory.truncate(MAX_DOMAIN_MEMORY_BUCKETS);
    }
    for mem in &mut sf.domain_memory {
        if mem.items.len() > MAX_MEMORY_ITEMS_PER_DOMAIN {
            mem.items.truncate(MAX_MEMORY_ITEMS_PER_DOMAIN);
        }
        for item in &mut mem.items {
            if item.len() > MAX_MEMORY_ITEM_BYTES {
                *item = truncate_utf8_bytes(item, MAX_MEMORY_ITEM_BYTES);
            }
        }
    }
    if sf.specs.len() > MAX_SPECS {
        let excess = sf.specs.len() - MAX_SPECS;
        let to_remove: Vec<String> = sf.specs.keys().rev().take(excess).cloned().collect();
        for key in to_remove {
            sf.specs.remove(&key);
        }
    }
    for spec in sf.specs.values_mut() {
        if spec.last_explored_content.len() > MAX_TASK_CONTENT_BYTES {
            spec.last_explored_content =
                truncate_utf8_bytes(&spec.last_explored_content, MAX_TASK_CONTENT_BYTES);
        }
        if spec.linked_agent_ids.len() > MAX_LINKED_AGENTS_PER_SPEC {
            spec.linked_agent_ids.truncate(MAX_LINKED_AGENTS_PER_SPEC);
        }
        if spec.auto_updates.len() > MAX_AUTO_UPDATES_PER_SPEC {
            spec.auto_updates.truncate(MAX_AUTO_UPDATES_PER_SPEC);
        }
        for au in &mut spec.auto_updates {
            if au.summary.len() > MAX_TASK_STRING_BYTES {
                au.summary = truncate_utf8_bytes(&au.summary, MAX_TASK_STRING_BYTES);
            }
            if au.detail.len() > MAX_TASK_STRING_BYTES {
                au.detail = truncate_utf8_bytes(&au.detail, MAX_TASK_STRING_BYTES);
            }
            if let Some(ref prev) = au.prev_content {
                if prev.len() > MAX_PREV_CONTENT_BYTES {
                    au.prev_content = Some(truncate_utf8_bytes(prev, MAX_PREV_CONTENT_BYTES));
                }
            }
        }
        if spec.comments.len() > MAX_COMMENTS_PER_SPEC {
            spec.comments.truncate(MAX_COMMENTS_PER_SPEC);
        }
        for comment in &mut spec.comments {
            if comment.messages.len() > MAX_MESSAGES_PER_COMMENT {
                let keep_from = comment.messages.len() - MAX_MESSAGES_PER_COMMENT;
                comment.messages.drain(0..keep_from);
            }
            for msg in &mut comment.messages {
                if msg.text.len() > MAX_COMMENT_TEXT_BYTES {
                    msg.text = truncate_utf8_bytes(&msg.text, MAX_COMMENT_TEXT_BYTES);
                }
            }
        }
    }
    for task in &mut sf.tasks {
        if task.from_content.len() > MAX_TASK_CONTENT_BYTES {
            task.from_content = truncate_utf8_bytes(&task.from_content, MAX_TASK_CONTENT_BYTES);
        }
        if task.claimed_content.len() > MAX_TASK_CONTENT_BYTES {
            task.claimed_content =
                truncate_utf8_bytes(&task.claimed_content, MAX_TASK_CONTENT_BYTES);
        }
        if task.diff_summary.len() > MAX_TASK_STRING_BYTES {
            task.diff_summary = truncate_utf8_bytes(&task.diff_summary, MAX_TASK_STRING_BYTES);
        }
        if let Some(ref instr) = task.user_instruction {
            if instr.len() > MAX_TASK_STRING_BYTES {
                task.user_instruction = Some(truncate_utf8_bytes(instr, MAX_TASK_STRING_BYTES));
            }
        }
        if let Some(ref cs) = task.completion_summary {
            if cs.len() > MAX_TASK_STRING_BYTES {
                task.completion_summary = Some(truncate_utf8_bytes(cs, MAX_TASK_STRING_BYTES));
            }
        }
        if let Some(ref sr) = task.stalled_reason {
            if sr.len() > MAX_TASK_STRING_BYTES {
                task.stalled_reason = Some(truncate_utf8_bytes(sr, MAX_TASK_STRING_BYTES));
            }
        }
        if task.diff_items.len() > MAX_DIFF_ITEMS_PER_TASK {
            task.diff_items.truncate(MAX_DIFF_ITEMS_PER_TASK);
        }
        for item in &mut task.diff_items {
            if item.text.len() > MAX_DIFF_ITEM_TEXT_BYTES {
                item.text = truncate_utf8_bytes(&item.text, MAX_DIFF_ITEM_TEXT_BYTES);
            }
            if item.raw.len() > MAX_DIFF_ITEM_TEXT_BYTES {
                item.raw = truncate_utf8_bytes(&item.raw, MAX_DIFF_ITEM_TEXT_BYTES);
            }
        }
        if task.participant_agent_ids.len() > MAX_PARTICIPANTS_PER_TASK {
            task.participant_agent_ids.truncate(MAX_PARTICIPANTS_PER_TASK);
        }
        if task.assignments.len() > MAX_ASSIGNMENTS_PER_TASK {
            let keep_from = task.assignments.len() - MAX_ASSIGNMENTS_PER_TASK;
            task.assignments.drain(0..keep_from);
        }
        for asgn in &mut task.assignments {
            if asgn.summary.len() > MAX_TASK_STRING_BYTES {
                asgn.summary = truncate_utf8_bytes(&asgn.summary, MAX_TASK_STRING_BYTES);
            }
            if let Some(ref ds) = asgn.diff_slice {
                if ds.len() > MAX_TASK_STRING_BYTES {
                    asgn.diff_slice = Some(truncate_utf8_bytes(ds, MAX_TASK_STRING_BYTES));
                }
            }
        }
        if task.events.len() > MAX_EVENTS_PER_TASK {
            let keep_from = task.events.len() - MAX_EVENTS_PER_TASK;
            task.events.drain(0..keep_from);
        }
        for ev in &mut task.events {
            if ev.summary.len() > MAX_TASK_STRING_BYTES {
                ev.summary = truncate_utf8_bytes(&ev.summary, MAX_TASK_STRING_BYTES);
            }
            if let Some(ref d) = ev.detail {
                if d.len() > MAX_TASK_STRING_BYTES {
                    ev.detail = Some(truncate_utf8_bytes(d, MAX_TASK_STRING_BYTES));
                }
            }
        }
    }
    // Always enforce strict bounds on queued tasks AND overall task count (APP-R7-M3).
    let mut active: Vec<SpecFlowTask> = Vec::new();
    let mut queued: Vec<SpecFlowTask> = Vec::new();
    let mut terminal: Vec<SpecFlowTask> = Vec::new();
    for t in sf.tasks.drain(..) {
        if t.is_terminal() {
            terminal.push(t);
        } else if t.is_active_in_queue() {
            active.push(t);
        } else {
            queued.push(t);
        }
    }
    if active.len() > MAX_TASKS_PER_PROJECT {
        active.truncate(MAX_TASKS_PER_PROJECT);
    }
    let max_queued = MAX_QUEUED_TASKS_PER_PROJECT.min(MAX_TASKS_PER_PROJECT.saturating_sub(active.len()));
    if queued.len() > max_queued {
        queued.truncate(max_queued);
    }
    terminal.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let keep_terminal = MAX_TASKS_PER_PROJECT.saturating_sub(active.len() + queued.len());
    terminal.truncate(keep_terminal);
    active.extend(queued);
    active.extend(terminal);
    sf.tasks = active;
}

pub(crate) fn save_specflow_state_unlocked(
    notes_root: &Path,
    mut sf: SpecFlowState,
) -> Result<SpecFlowState, String> {
    let current_rev = read_state_from_path(notes_root).map(|s| s.revision).unwrap_or(0);
    sf.version = SPECFLOW_SCHEMA_VERSION;
    sf.schema_version = SPECFLOW_SCHEMA_VERSION;
    sf.min_reader_version = SPECFLOW_MIN_READER_VERSION;
    sf.revision = current_rev.saturating_add(1);
    sf.updated_at = Utc::now().to_rfc3339();
    clamp_state_limits(&mut sf);
    write_state_atomic(notes_root, &sf)?;
    crate::storage_sync::mark_storage_dirty("specflow_write");
    Ok(sf)
}

pub fn load_specflow_state(
    state: &AppState,
    project_id: Option<&str>,
) -> Result<(PathBuf, SpecFlowState), String> {
    let notes_root = resolve_notes_root(state, project_id)?;
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let sf = read_state_from_path(&notes_root)?;
    Ok((notes_root, sf))
}

#[derive(Debug, Clone)]
pub enum SpecFlowSaveError {
    Conflict {
        current_revision: u64,
        base_revision: u64,
        current_state: SpecFlowState,
    },
    Other(String),
}

pub(crate) fn emit_specflow_state_updated(
    state: &AppState,
    project_id: Option<&str>,
    revision: u64,
    action: &str,
    spec_path: Option<&str>,
) {
    let _ = state.store.append_event(
        "specflow.state_updated",
        spec_path.map(str::to_string),
        project_id.map(str::to_string),
        json!({
            "project_id": project_id,
            "revision": revision,
            "action": action,
            "spec_path": spec_path,
        }),
    );
}

pub fn save_specflow_state(
    state: &AppState,
    project_id: Option<&str>,
    sf: SpecFlowState,
) -> Result<(PathBuf, SpecFlowState), String> {
    save_specflow_state_checked(state, project_id, sf, None).map_err(|e| match e {
        SpecFlowSaveError::Conflict {
            current_revision,
            base_revision,
            ..
        } => format!(
            "conflict: SpecFlow state is at revision {current_revision} (client base_revision={base_revision})"
        ),
        SpecFlowSaveError::Other(msg) => msg,
    })
}

pub fn save_specflow_state_checked(
    state: &AppState,
    project_id: Option<&str>,
    sf: SpecFlowState,
    base_revision: Option<u64>,
) -> Result<(PathBuf, SpecFlowState), SpecFlowSaveError> {
    let notes_root = resolve_notes_root(state, project_id).map_err(SpecFlowSaveError::Other)?;
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let current_state = read_state_from_path(&notes_root).map_err(SpecFlowSaveError::Other)?;
    if let Some(base_rev) = base_revision {
        if current_state.revision != base_rev {
            return Err(SpecFlowSaveError::Conflict {
                current_revision: current_state.revision,
                base_revision: base_rev,
                current_state,
            });
        }
    }
    let saved = save_specflow_state_unlocked(&notes_root, sf).map_err(SpecFlowSaveError::Other)?;
    emit_specflow_state_updated(state, project_id, saved.revision, "state_put", None);
    Ok((notes_root, saved))
}

/// Keep `.specflow/state.json` spec metadata & comment threads aligned when Notepad or SpecFlow
/// moves a file or folder inside `.metrodeck/notes/`.
pub fn sync_specflow_on_note_move(
    notes_root: &Path,
    from_rel: &str,
    to_rel: &str,
    is_dir: bool,
) -> Result<(), String> {
    if from_rel == to_rel {
        return Ok(());
    }
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let path = validated_specflow_state_path(notes_root)?;
    if !path.is_file() {
        return Ok(());
    }
    let mut sf = read_state_from_path(notes_root)?;
    let mut changed = false;
    if is_dir {
        let old_prefix = format!("{}/", from_rel.trim_end_matches('/'));
        let new_prefix = format!("{}/", to_rel.trim_end_matches('/'));
        let matching: Vec<String> = sf
            .specs
            .keys()
            .filter(|k| k.starts_with(&old_prefix))
            .cloned()
            .collect();
        for old_key in matching {
            if let Some(meta) = sf.specs.remove(&old_key) {
                let suffix = &old_key[old_prefix.len()..];
                sf.specs.insert(format!("{new_prefix}{suffix}"), meta);
                changed = true;
            }
        }
    } else if let Some(meta) = sf.specs.remove(from_rel) {
        sf.specs.insert(to_rel.to_string(), meta);
        changed = true;
    }
    if changed {
        let _ = save_specflow_state_unlocked(notes_root, sf)?;
    }
    Ok(())
}

/// Prune orphaned `.specflow/state.json` metadata & comment threads when a file or folder is deleted.
pub fn sync_specflow_on_note_delete(
    notes_root: &Path,
    rel: &str,
    is_dir: bool,
) -> Result<(), String> {
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let path = validated_specflow_state_path(notes_root)?;
    if !path.is_file() {
        return Ok(());
    }
    let mut sf = read_state_from_path(notes_root)?;
    let before = sf.specs.len();
    if is_dir {
        let prefix = format!("{}/", rel.trim_end_matches('/'));
        sf.specs.retain(|k, _| k != rel && !k.starts_with(&prefix));
    } else {
        sf.specs.remove(rel);
    }
    if sf.specs.len() != before {
        let _ = save_specflow_state_unlocked(notes_root, sf)?;
    }
    Ok(())
}

/// Pure in-memory SpecFlow comment mutation shared by disk-backed and cloud-vault backends.
pub(crate) fn apply_comment_mutation_in_memory(
    sf: &mut SpecFlowState,
    req: &SpecFlowCommentMutationRequest,
) -> Result<(String, SpecFlowCommentCard), String> {
    let spec_path = validate_spec_rel_path(&req.spec_path)?;
    let spec = sf.specs.entry(spec_path.clone()).or_default();
    let now = Utc::now().to_rfc3339();

    let result_card = match req.action.trim().to_lowercase().as_str() {
        "open" => {
            let text = req.text.as_deref().unwrap_or("").trim().to_string();
            if text.is_empty() {
                return Err("text is required to open a comment card".to_string());
            }
            let quote = req
                .quote_exact
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let anchor_label = quote
                .clone()
                .unwrap_or_else(|| "General note".to_string());
            let role = req.role.clone().unwrap_or_else(|| "agent".to_string());
            let author = req.agent_name.clone().unwrap_or_else(|| "agent".to_string());
            let card = SpecFlowCommentCard {
                id: req
                    .comment_id
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("cm-{}", Uuid::new_v4().simple())),
                agent_id: req.agent_id.clone(),
                agent_name: author.clone(),
                model: req.model.clone(),
                machine: req.machine.clone(),
                anchor: SpecFlowCommentAnchor {
                    quote_exact: quote,
                    prefix: req.prefix.clone(),
                    suffix: req.suffix.clone(),
                    line_hint: req.line_hint,
                },
                anchor_label,
                needs_user: req.needs_user.unwrap_or(role == "agent"),
                resolved: false,
                agent_state: if role == "agent" {
                    "waiting".to_string()
                } else {
                    "deciding".to_string()
                },
                messages: vec![SpecFlowCommentMessage {
                    role,
                    text,
                    author: Some(author),
                    created_at: Some(now.clone()),
                }],
                created_at: now.clone(),
                updated_at: now,
            };
            spec.comments.insert(0, card.clone());
            if card.needs_user {
                spec.status = "needs_input".to_string();
            }
            card
        }
        "reply" => {
            let cid = req
                .comment_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "comment_id is required to reply".to_string())?;
            let text = req.text.as_deref().unwrap_or("").trim().to_string();
            if text.is_empty() {
                return Err("text is required to reply".to_string());
            }
            let card = spec
                .comments
                .iter_mut()
                .find(|c| c.id == cid)
                .ok_or_else(|| format!("comment card '{cid}' not found"))?;
            let role = req.role.clone().unwrap_or_else(|| "agent".to_string());
            card.messages.push(SpecFlowCommentMessage {
                role: role.clone(),
                text,
                author: req.agent_name.clone(),
                created_at: Some(now.clone()),
            });
            card.updated_at = now;
            if let Some(nu) = req.needs_user {
                card.needs_user = nu;
            } else {
                card.needs_user = role == "agent";
            }
            card.agent_state = if card.needs_user {
                "waiting".to_string()
            } else {
                "deciding".to_string()
            };
            card.clone()
        }
        "close" | "resolve" => {
            let cid = req
                .comment_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "comment_id is required to close".to_string())?;
            let card = spec
                .comments
                .iter_mut()
                .find(|c| c.id == cid)
                .ok_or_else(|| format!("comment card '{cid}' not found"))?;
            if let Some(note_text) = req.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                card.messages.push(SpecFlowCommentMessage {
                    role: req.role.clone().unwrap_or_else(|| "agent".to_string()),
                    text: note_text.to_string(),
                    author: req.agent_name.clone(),
                    created_at: Some(now.clone()),
                });
            }
            card.resolved = true;
            card.needs_user = false;
            card.agent_state = "resolved".to_string();
            card.updated_at = now;
            let closed = card.clone();
            if !spec.comments.iter().any(|c| !c.resolved && c.needs_user)
                && spec.status == "needs_input"
            {
                spec.status = "ready_review".to_string();
            }
            closed
        }
        other => return Err(format!("unsupported comment action '{other}'")),
    };
    Ok((spec_path, result_card))
}

/// Pure in-memory SpecFlow domain memory mutation shared by disk-backed and cloud-vault backends.
pub(crate) fn apply_memory_save_in_memory(
    sf: &mut SpecFlowState,
    req: &SpecFlowMemorySaveRequest,
) -> Result<SpecFlowDomainMemory, String> {
    let domain = req.domain.trim();
    let item = req.item.trim();
    if domain.is_empty() || item.is_empty() {
        return Err("domain and item are required".to_string());
    }
    let validated_sp = match req.spec_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(sp) => Some(validate_spec_rel_path(sp)?),
        None => None,
    };
    let entry = if let Some(existing) = sf
        .domain_memory
        .iter_mut()
        .find(|m| m.domain.eq_ignore_ascii_case(domain))
    {
        if !existing
            .items
            .iter()
            .any(|i| i.eq_ignore_ascii_case(item))
        {
            existing.items.insert(0, item.to_string());
        }
        if let Some(files) = req.files.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            existing.files = files.to_string();
        }
        existing.clone()
    } else {
        let created = SpecFlowDomainMemory {
            id: format!("mem-{}", Uuid::new_v4().simple()),
            domain: domain.to_string(),
            files: req
                .files
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("**")
                .to_string(),
            items: vec![item.to_string()],
        };
        sf.domain_memory.push(created.clone());
        created
    };

    if let Some(sp) = validated_sp {
        let spec = sf.specs.entry(sp).or_default();
        spec.auto_updates.insert(
            0,
            SpecFlowAutoUpdate {
                id: format!("au-{}", Uuid::new_v4().simple()),
                kind: "memory".to_string(),
                domain: Some(entry.domain.clone()),
                summary: format!("Saved to Central ACP Memory [{}]", entry.domain),
                detail: item.to_string(),
                prev_content: None,
                at: Utc::now().to_rfc3339(),
            },
        );
    }
    Ok(entry)
}

pub(crate) fn finalize_specflow_state_for_save(
    current_rev: u64,
    mut sf: SpecFlowState,
) -> SpecFlowState {
    sf.version = SPECFLOW_SCHEMA_VERSION;
    sf.schema_version = SPECFLOW_SCHEMA_VERSION;
    sf.min_reader_version = SPECFLOW_MIN_READER_VERSION;
    sf.revision = current_rev.saturating_add(1);
    sf.updated_at = Utc::now().to_rfc3339();
    clamp_state_limits(&mut sf);
    sf
}

pub(crate) fn apply_specflow_move_in_memory(
    sf: &mut SpecFlowState,
    from_rel: &str,
    to_rel: &str,
    is_dir: bool,
) -> bool {
    if from_rel == to_rel {
        return false;
    }
    let mut changed = false;
    if is_dir {
        let old_prefix = format!("{}/", from_rel.trim_end_matches('/'));
        let new_prefix = format!("{}/", to_rel.trim_end_matches('/'));
        let matching: Vec<String> = sf
            .specs
            .keys()
            .filter(|k| k.starts_with(&old_prefix))
            .cloned()
            .collect();
        for old_key in matching {
            if let Some(meta) = sf.specs.remove(&old_key) {
                let suffix = &old_key[old_prefix.len()..];
                sf.specs.insert(format!("{new_prefix}{suffix}"), meta);
                changed = true;
            }
        }
        for task in &mut sf.tasks {
            if task.spec_path.starts_with(&old_prefix) {
                let suffix = &task.spec_path[old_prefix.len()..];
                task.spec_path = format!("{new_prefix}{suffix}");
                changed = true;
            }
        }
    } else if let Some(meta) = sf.specs.remove(from_rel) {
        sf.specs.insert(to_rel.to_string(), meta);
        for task in &mut sf.tasks {
            if task.spec_path == from_rel {
                task.spec_path = to_rel.to_string();
            }
        }
        changed = true;
    }
    changed
}

pub(crate) fn apply_specflow_delete_in_memory(
    sf: &mut SpecFlowState,
    rel: &str,
    is_dir: bool,
) -> bool {
    let before = sf.specs.len();
    if is_dir {
        let prefix = format!("{}/", rel.trim_end_matches('/'));
        sf.specs.retain(|k, _| k != rel && !k.starts_with(&prefix));
    } else {
        sf.specs.remove(rel);
    }
    sf.specs.len() != before
}

pub fn mutate_specflow_comment(
    state: &AppState,
    req: &SpecFlowCommentMutationRequest,
) -> Result<SpecFlowCommentCard, String> {
    let _ = validate_spec_rel_path(&req.spec_path)?;
    let notes_root = resolve_notes_root(state, req.project_id.as_deref())?;
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut sf = read_state_from_path(&notes_root)?;
    let (_, result_card) = apply_comment_mutation_in_memory(&mut sf, req)?;

    let saved = save_specflow_state_unlocked(&notes_root, sf)?;
    emit_specflow_state_updated(
        state,
        req.project_id.as_deref(),
        saved.revision,
        &format!("comment_{}", req.action.trim().to_lowercase()),
        Some(&req.spec_path),
    );
    Ok(result_card)
}

pub fn save_specflow_memory_item(
    state: &AppState,
    req: &SpecFlowMemorySaveRequest,
) -> Result<SpecFlowDomainMemory, String> {
    let domain = req.domain.trim();
    let item = req.item.trim();
    if domain.is_empty() || item.is_empty() {
        return Err("domain and item are required".to_string());
    }
    if let Some(sp) = req.spec_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = validate_spec_rel_path(sp)?;
    }
    let notes_root = resolve_notes_root(state, req.project_id.as_deref())?;
    let lock = specflow_project_lock(&notes_root.to_string_lossy());
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut sf = read_state_from_path(&notes_root)?;
    let entry = apply_memory_save_in_memory(&mut sf, req)?;

    let saved = save_specflow_state_unlocked(&notes_root, sf)?;
    emit_specflow_state_updated(
        state,
        req.project_id.as_deref(),
        saved.revision,
        "memory_save",
        req.spec_path.as_deref(),
    );
    Ok(entry)
}

pub fn read_specflow_context(
    state: &AppState,
    project_id: Option<&str>,
    spec_path: &str,
) -> Result<SpecFlowContextResponse, String> {
    let trimmed = spec_path.trim();
    if trimmed.is_empty() {
        return Err("spec_path is required".to_string());
    }
    let context_path = crate::notes::context_path_for_spec(trimmed)?;
    match crate::notes::read_note(state, project_id, &context_path) {
        Ok(file) => Ok(SpecFlowContextResponse {
            ok: true,
            spec_path: trimmed.to_string(),
            context_path: file.rel_path,
            exists: true,
            content: file.content,
            abs_path: Some(file.abs_path),
            updated_at: file.updated_at.map(|dt| dt.to_rfc3339()),
            version_count: Some(file.version_count),
        }),
        Err(e) if e.contains("not found in vault") => Ok(SpecFlowContextResponse {
            ok: true,
            spec_path: trimmed.to_string(),
            context_path,
            exists: false,
            content: String::new(),
            abs_path: None,
            updated_at: None,
            version_count: Some(0),
        }),
        Err(e) => Err(e),
    }
}

pub fn write_specflow_context(
    state: &AppState,
    req: &SpecFlowContextWriteRequest,
) -> Result<SpecFlowContextResponse, String> {
    write_specflow_context_checked(state, req).map_err(crate::notes::NoteWriteError::into_string)
}

pub fn write_specflow_context_checked(
    state: &AppState,
    req: &SpecFlowContextWriteRequest,
) -> Result<SpecFlowContextResponse, crate::notes::NoteWriteError> {
    let trimmed_spec = req.spec_path.trim();
    if trimmed_spec.is_empty() {
        return Err(crate::notes::NoteWriteError::Other(
            "spec_path is required".to_string(),
        ));
    }
    let context_path =
        crate::notes::context_path_for_spec(trimmed_spec).map_err(crate::notes::NoteWriteError::Other)?;
    let existing = crate::notes::read_note(state, req.project_id.as_deref(), &context_path)
        .ok()
        .map(|f| f.content);
    let prev_content = existing.clone().unwrap_or_default();

    let mode = req
        .mode
        .as_deref()
        .unwrap_or("replace")
        .trim()
        .to_ascii_lowercase();
    let final_content = match mode.as_str() {
        "append" => {
            let chunk = req.content.trim_start_matches('\n');
            if prev_content.trim().is_empty() {
                chunk.to_string()
            } else if chunk.trim().is_empty() {
                prev_content.clone()
            } else {
                format!("{}\n\n{}", prev_content.trim_end(), chunk)
            }
        }
        "replace" | "" => req.content.clone(),
        other => {
            return Err(crate::notes::NoteWriteError::Other(format!(
                "unsupported mode '{other}' (expected 'replace' or 'append')"
            )))
        }
    };

    let author_kind = req.author_kind.clone().unwrap_or_else(|| "session".into());
    let author_label = req
        .author_label
        .clone()
        .unwrap_or_else(|| {
            if author_kind == "session" {
                "Agent Session".into()
            } else {
                "You".into()
            }
        });
    let file = crate::notes::write_note_with_meta_checked(
        state,
        &crate::notes::WriteNoteRequest {
            project_id: req.project_id.clone(),
            path: context_path.clone(),
            content: final_content.clone(),
            author_kind: Some(author_kind.clone()),
            author_label: Some(author_label.clone()),
            session_id: req.session_id.clone(),
            runtime: None,
            summary: req.summary.clone(),
            base_version: req.base_version,
        },
    )?;

    // Record an undoable auto-update entry on the parent spec when an agent updates twin .context
    if author_kind == "session" && prev_content != final_content {
        if let Ok(notes_root) = resolve_notes_root(state, req.project_id.as_deref()) {
            let lock = specflow_project_lock(&notes_root.to_string_lossy());
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(mut sf) = read_state_from_path(&notes_root) {
                let spec_key = validate_spec_rel_path(trimmed_spec)
                    .unwrap_or_else(|_| trimmed_spec.to_string());
                let spec = sf.specs.entry(spec_key).or_default();
                let summary = req
                    .summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| {
                        if mode == "append" {
                            format!("Appended to {}", file.rel_path)
                        } else {
                            format!("Updated {}", file.rel_path)
                        }
                    });
                let detail = format!("{} · {}", author_label, file.rel_path);
                spec.auto_updates.insert(
                    0,
                    SpecFlowAutoUpdate {
                        id: format!("au-{}", Uuid::new_v4().simple()),
                        kind: "context".to_string(),
                        domain: None,
                        summary,
                        detail,
                        prev_content: Some(prev_content),
                        at: Utc::now().to_rfc3339(),
                    },
                );
                if let Ok(saved) = save_specflow_state_unlocked(&notes_root, sf) {
                    emit_specflow_state_updated(
                        state,
                        req.project_id.as_deref(),
                        saved.revision,
                        "context_write",
                        Some(trimmed_spec),
                    );
                }
            }
        }
    } else {
        crate::storage_sync::mark_storage_dirty("specflow_context_write");
    }

    Ok(SpecFlowContextResponse {
        ok: true,
        spec_path: trimmed_spec.to_string(),
        context_path: file.rel_path,
        exists: true,
        content: file.content,
        abs_path: Some(file.abs_path),
        updated_at: file.updated_at.map(|dt| dt.to_rfc3339()),
        version_count: Some(file.version_count),
    })
}

pub async fn api_get_state(
    State(state): State<AppState>,
    Query(query): Query<SpecFlowQuery>,
) -> Result<Json<SpecFlowStateResponse>, (StatusCode, Json<Value>)> {
    let (root_dir, sf) = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .specflow_get_state(&state, query.project_id.as_deref())
            .await
    } else {
        load_specflow_state(&state, query.project_id.as_deref())
            .map(|(r, s)| (r.to_string_lossy().to_string(), s))
    }
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    Ok(Json(SpecFlowStateResponse {
        ok: true,
        project_id: query.project_id,
        root_dir,
        revision: sf.revision,
        state: sf,
    }))
}

pub async fn api_put_state(
    State(state): State<AppState>,
    Json(req): Json<PutSpecFlowStateRequest>,
) -> Result<Json<SpecFlowStateResponse>, (StatusCode, Json<Value>)> {
    let put_res = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .specflow_put_state_checked(
                &state,
                req.project_id.as_deref(),
                req.state,
                req.base_revision,
            )
            .await
    } else {
        save_specflow_state_checked(
            &state,
            req.project_id.as_deref(),
            req.state,
            req.base_revision,
        )
        .map(|(r, s)| (r.to_string_lossy().to_string(), s))
    };
    let (root_dir, sf) = put_res.map_err(|e| match e {
        SpecFlowSaveError::Conflict {
            current_revision,
            base_revision,
            current_state,
        } => (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "conflict": true,
                "error": format!(
                    "SpecFlow state conflict: server revision is {current_revision}, client base_revision is {base_revision}"
                ),
                "current_revision": current_revision,
                "base_revision": base_revision,
                "state": current_state,
            })),
        ),
        SpecFlowSaveError::Other(msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": msg })),
        ),
    })?;
    Ok(Json(SpecFlowStateResponse {
        ok: true,
        project_id: req.project_id,
        root_dir,
        revision: sf.revision,
        state: sf,
    }))
}

pub async fn api_mutate_comment(
    State(state): State<AppState>,
    Json(req): Json<SpecFlowCommentMutationRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (card, revision) = if state.cloud_vault.is_cloud_notes_mode(&state) {
        let card = state
            .cloud_vault
            .specflow_mutate_comment(&state, &req)
            .await
            .map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
        let rev = state
            .cloud_vault
            .specflow_get_state(&state, req.project_id.as_deref())
            .await
            .map(|(_, s)| s.revision)
            .ok();
        (card, rev)
    } else {
        let card = mutate_specflow_comment(&state, &req).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
        let rev = load_specflow_state(&state, req.project_id.as_deref())
            .map(|(_, s)| s.revision)
            .ok();
        (card, rev)
    };
    Ok(Json(json!({ "ok": true, "comment": card, "revision": revision })))
}

pub async fn api_save_memory(
    State(state): State<AppState>,
    Json(req): Json<SpecFlowMemorySaveRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (entry, revision) = if state.cloud_vault.is_cloud_notes_mode(&state) {
        let entry = state
            .cloud_vault
            .specflow_save_memory(&state, &req)
            .await
            .map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
        let rev = state
            .cloud_vault
            .specflow_get_state(&state, req.project_id.as_deref())
            .await
            .map(|(_, s)| s.revision)
            .ok();
        (entry, rev)
    } else {
        let entry = save_specflow_memory_item(&state, &req).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
        let rev = load_specflow_state(&state, req.project_id.as_deref())
            .map(|(_, s)| s.revision)
            .ok();
        (entry, rev)
    };
    Ok(Json(json!({ "ok": true, "memory": entry, "revision": revision })))
}

pub async fn api_get_context(
    State(state): State<AppState>,
    Query(query): Query<SpecFlowContextQuery>,
) -> Result<Json<SpecFlowContextResponse>, (StatusCode, Json<Value>)> {
    let resp = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .specflow_read_context(&state, query.project_id.as_deref(), &query.spec_path)
            .await
    } else {
        read_specflow_context(&state, query.project_id.as_deref(), &query.spec_path)
    }
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    Ok(Json(resp))
}

pub async fn api_put_context(
    State(state): State<AppState>,
    Json(req): Json<SpecFlowContextWriteRequest>,
) -> Result<Json<SpecFlowContextResponse>, (StatusCode, Json<Value>)> {
    let put_res = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .specflow_write_context_checked(&state, &req)
            .await
    } else {
        write_specflow_context_checked(&state, &req)
    };
    let resp = put_res.map_err(|e| match e {
        crate::notes::NoteWriteError::Conflict {
            rel_path,
            current_version,
            base_version,
            current_content,
            latest_author_label,
            message,
        } => (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "conflict": true,
                "error": message,
                "rel_path": rel_path,
                "current_version": current_version,
                "base_version": base_version,
                "current_content": current_content,
                "latest_author_label": latest_author_label,
            })),
        ),
        crate::notes::NoteWriteError::Other(msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": msg })),
        ),
    })?;
    Ok(Json(resp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;

    fn test_state() -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("mdt-specflow-test-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.db");
        let store = metrodeck_store::Store::open(&db).expect("Store::open");
        let cfg = AppConfig {
            db_path: db,
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, store);
        (state, dir)
    }

    #[test]
    fn roundtrips_specflow_state_and_revisions() {
        let (state, dir) = test_state();
        let (_, initial) = load_specflow_state(&state, None).unwrap();
        assert_eq!(initial.version, 1);
        assert_eq!(initial.revision, 0);
        assert_eq!(initial.domain_memory.len(), 3);

        let mut next = initial;
        next.routing_prefs.policy = "reuse_only".to_string();
        let (_, saved) = save_specflow_state(&state, None, next).unwrap();
        assert_eq!(saved.revision, 1);

        let (_, reloaded) = load_specflow_state(&state, None).unwrap();
        assert_eq!(reloaded.revision, 1);
        assert_eq!(reloaded.routing_prefs.policy, "reuse_only");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn comment_card_open_reply_close_updates_spec_status() {
        let (state, dir) = test_state();
        let card = mutate_specflow_comment(
            &state,
            &SpecFlowCommentMutationRequest {
                project_id: None,
                spec_path: "VoiceNotes.md".to_string(),
                action: "open".to_string(),
                comment_id: None,
                agent_id: Some("ag-1".to_string()),
                agent_name: Some("homelab-ops".to_string()),
                model: Some("claude".to_string()),
                machine: Some("homelab".to_string()),
                role: Some("agent".to_string()),
                text: Some("Route through homelab mdt-stt?".to_string()),
                quote_exact: Some("should it route through mdt-stt".to_string()),
                prefix: None,
                suffix: None,
                line_hint: Some(5),
                needs_user: Some(true),
            },
        )
        .unwrap();
        assert!(card.needs_user);
        assert!(!card.resolved);

        let (_, mid) = load_specflow_state(&state, None).unwrap();
        assert_eq!(mid.specs["VoiceNotes.md"].status, "needs_input");

        let replied = mutate_specflow_comment(
            &state,
            &SpecFlowCommentMutationRequest {
                project_id: None,
                spec_path: "VoiceNotes.md".to_string(),
                action: "reply".to_string(),
                comment_id: Some(card.id.clone()),
                agent_id: None,
                agent_name: Some("user".to_string()),
                model: None,
                machine: None,
                role: Some("user".to_string()),
                text: Some("Yes, use homelab mdt-stt.".to_string()),
                quote_exact: None,
                prefix: None,
                suffix: None,
                line_hint: None,
                needs_user: Some(false),
            },
        )
        .unwrap();
        assert_eq!(replied.messages.len(), 2);

        let closed = mutate_specflow_comment(
            &state,
            &SpecFlowCommentMutationRequest {
                project_id: None,
                spec_path: "VoiceNotes.md".to_string(),
                action: "close".to_string(),
                comment_id: Some(card.id.clone()),
                agent_id: Some("ag-1".to_string()),
                agent_name: Some("homelab-ops".to_string()),
                model: None,
                machine: None,
                role: Some("agent".to_string()),
                text: Some("Locked in homelab mdt-stt and verified.".to_string()),
                quote_exact: None,
                prefix: None,
                suffix: None,
                line_hint: None,
                needs_user: None,
            },
        )
        .unwrap();
        assert!(closed.resolved);
        let (_, done) = load_specflow_state(&state, None).unwrap();
        assert_eq!(done.specs["VoiceNotes.md"].status, "ready_review");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_save_dedupes_and_caps_per_domain() {
        let (state, dir) = test_state();
        for i in 0..35 {
            save_specflow_memory_item(
                &state,
                &SpecFlowMemorySaveRequest {
                    project_id: None,
                    domain: "Core & Backend".to_string(),
                    item: format!("Rule #{i}"),
                    files: None,
                    spec_path: None,
                },
            )
            .unwrap();
        }
        // Duplicate should not be inserted twice
        save_specflow_memory_item(
            &state,
            &SpecFlowMemorySaveRequest {
                project_id: None,
                domain: "Core & Backend".to_string(),
                item: "rule #34".to_string(),
                files: None,
                spec_path: None,
            },
        )
        .unwrap();
        let (_, sf) = load_specflow_state(&state, None).unwrap();
        let core = sf
            .domain_memory
            .iter()
            .find(|m| m.domain == "Core & Backend")
            .unwrap();
        assert_eq!(core.items.len(), MAX_MEMORY_ITEMS_PER_DOMAIN);
        assert_eq!(core.items[0], "Rule #34");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_legacy_v0_state_with_backup_and_rejects_future_min_reader_version() {
        let (state, dir) = test_state();
        let notes_root = resolve_notes_root(&state, None).unwrap();
        let sf_path = specflow_state_path(&notes_root);
        fs::create_dir_all(sf_path.parent().unwrap()).unwrap();

        // Write a legacy v0 SpecFlow file (no schema_version / version = 0)
        let legacy_raw = r#"{
            "version": 0,
            "revision": 4,
            "specs": {
                "Legacy.md": { "status": "ready_review" }
            }
        }"#;
        fs::write(&sf_path, legacy_raw).unwrap();

        let (_, loaded) = load_specflow_state(&state, None).unwrap();
        assert_eq!(loaded.schema_version, SPECFLOW_SCHEMA_VERSION);
        assert_eq!(loaded.version, SPECFLOW_SCHEMA_VERSION);
        assert_eq!(loaded.min_reader_version, SPECFLOW_MIN_READER_VERSION);
        assert_eq!(loaded.revision, 4);
        assert_eq!(loaded.specs["Legacy.md"].status, "ready_review");
        assert!(sf_path.with_file_name("state.v0.bak.json").is_file());

        // Future incompatible min_reader_version must fail closed
        let future_raw = r#"{
            "schema_version": 99,
            "min_reader_version": 99,
            "revision": 10
        }"#;
        let err = parse_and_migrate_specflow_state(future_raw).unwrap_err();
        assert!(err.contains("min_reader_version 99"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_specflow_state_prefers_higher_revision_and_validates_sync_allowlist() {
        let local = r#"{
            "version": 1,
            "schema_version": 1,
            "min_reader_version": 1,
            "revision": 5,
            "updated_at": "2026-12-06T16:00:00Z",
            "specs": { "A.md": { "status": "ready_review" } }
        }"#;
        let older_remote = r#"{
            "version": 1,
            "schema_version": 1,
            "min_reader_version": 1,
            "revision": 3,
            "updated_at": "2026-12-06T15:00:00Z",
            "specs": { "A.md": { "status": "draft" } }
        }"#;
        let newer_remote = r#"{
            "version": 1,
            "schema_version": 1,
            "min_reader_version": 1,
            "revision": 7,
            "updated_at": "2026-12-06T16:30:00Z",
            "specs": { "A.md": { "status": "completed" } }
        }"#;

        assert!(merge_specflow_state_json(Some(local), older_remote)
            .unwrap()
            .is_none());
        let merged = merge_specflow_state_json(Some(local), newer_remote)
            .unwrap()
            .expect("newer remote revision should win");
        assert!(merged.contains("\"revision\": 7"));
        assert!(merged.contains("\"status\": \"completed\""));

        // Sync allowlist checks
        assert!(is_syncable_notes_rel_path("Spec.md"));
        assert!(is_syncable_notes_rel_path("Spec.context"));
        assert!(is_syncable_notes_rel_path("Arch/Flow.context"));
        assert!(is_syncable_notes_rel_path("Arch/Flow.board.json"));
        assert!(is_syncable_notes_rel_path(".specflow/state.json"));
        assert!(!is_syncable_notes_rel_path(".specflow/state.v0.bak.json"));
        assert!(!is_syncable_notes_rel_path(".env"));
        assert!(!is_syncable_notes_rel_path("../escape.md"));
    }

    #[test]
    fn twin_context_read_write_append_and_auto_update_history() {
        let (state, dir) = test_state();
        crate::notes::write_note(&state, None, "Feature.md", "# Feature\n- [ ] Ship it").unwrap();

        // Missing twin context returns exists=false cleanly
        let initial = read_specflow_context(&state, None, "Feature.md").unwrap();
        assert!(!initial.exists);
        assert_eq!(initial.context_path, "Feature.context");
        assert!(initial.content.is_empty());

        // Write initial exploration brain dump
        let first = write_specflow_context(
            &state,
            &SpecFlowContextWriteRequest {
                project_id: None,
                spec_path: "Feature.md".to_string(),
                content: "## Exploration\nInspected routes/mod.rs".to_string(),
                mode: Some("replace".to_string()),
                author_kind: Some("session".to_string()),
                author_label: Some("rust-core".to_string()),
                session_id: Some("ag-1".to_string()),
                summary: Some("Initial codebase scan".to_string()),
                base_version: None,
            },
        )
        .unwrap();
        assert!(first.exists);
        assert_eq!(first.context_path, "Feature.context");
        assert!(first.content.contains("routes/mod.rs"));

        // Append additional progress findings without touching Feature.md
        let appended = write_specflow_context(
            &state,
            &SpecFlowContextWriteRequest {
                project_id: None,
                spec_path: "Feature.md".to_string(),
                content: "## Test Run\nAll 12 tests passed".to_string(),
                mode: Some("append".to_string()),
                author_kind: Some("session".to_string()),
                author_label: Some("rust-core".to_string()),
                session_id: Some("ag-1".to_string()),
                summary: None,
                base_version: None,
            },
        )
        .unwrap();
        assert!(appended.content.contains("routes/mod.rs"));
        assert!(appended.content.contains("All 12 tests passed"));

        // Main spec file remains completely untouched and clean
        let spec_file = crate::notes::read_note(&state, None, "Feature.md").unwrap();
        assert_eq!(spec_file.content, "# Feature\n- [ ] Ship it");

        // Auto-updates recorded with kind = "context"
        let (_, sf) = load_specflow_state(&state, None).unwrap();
        let updates = &sf.specs["Feature.md"].auto_updates;
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].kind, "context");
        assert_eq!(
            updates[0].prev_content.as_deref(),
            Some("## Exploration\nInspected routes/mod.rs")
        );

        // Deleting Feature.md also deletes twin Feature.context
        crate::notes::delete_entry(&state, None, "Feature.md").unwrap();
        let after_del = read_specflow_context(&state, None, "Feature.md").unwrap();
        assert!(!after_del.exists);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn specflow_validates_spec_path_blocks_symlinks_and_clamps_limits() {
        assert!(validate_spec_rel_path("Backend/Auth.md").is_ok());
        assert!(validate_spec_rel_path("../escape.md").is_err());
        assert!(validate_spec_rel_path(".specflow/state.json").is_err());
        assert!(validate_spec_rel_path(".git/config").is_err());
        assert!(validate_spec_rel_path("bad\\path.md").is_err());

        let mut sf = SpecFlowState::default();
        let mut meta = SpecFlowSpecMeta::default();
        meta.auto_updates.push(SpecFlowAutoUpdate {
            prev_content: Some("a".repeat(MAX_PREV_CONTENT_BYTES + 1024)),
            ..SpecFlowAutoUpdate::default()
        });
        sf.specs.insert("Spec.md".to_string(), meta);
        clamp_state_limits(&mut sf);
        assert_eq!(
            sf.specs["Spec.md"].auto_updates[0]
                .prev_content
                .as_deref()
                .unwrap()
                .len(),
            MAX_PREV_CONTENT_BYTES
        );

        #[cfg(unix)]
        {
            let (state, dir) = test_state();
            let notes_root = resolve_notes_root(&state, None).unwrap();
            let outside = dir.join("outside_sf");
            fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, notes_root.join(".specflow")).unwrap();
            assert!(load_specflow_state(&state, None).is_err());
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn specflow_state_checked_conflicts_on_stale_revision_and_merges_divergent_devices() {
        let (state, dir) = test_state();

        let mut initial = SpecFlowState::default();
        let mut meta = SpecFlowSpecMeta::default();
        meta.status = "draft".into();
        initial.specs.insert("Plan.md".into(), meta);
        let (_, saved1) = save_specflow_state_checked(&state, None, initial, None).unwrap();
        assert_eq!(saved1.revision, 1);

        let mut updated = saved1.clone();
        updated.specs.get_mut("Plan.md").unwrap().status = "ready_review".into();
        let (_, saved2) = save_specflow_state_checked(&state, None, updated, Some(1)).unwrap();
        assert_eq!(saved2.revision, 2);

        // Stale base_revision=1 must fail with Conflict returning latest server state
        let mut stale = saved1.clone();
        stale.specs.get_mut("Plan.md").unwrap().status = "completed".into();
        let conflict = save_specflow_state_checked(&state, None, stale, Some(1)).unwrap_err();
        match conflict {
            SpecFlowSaveError::Conflict {
                current_revision,
                current_state,
                ..
            } => {
                assert_eq!(current_revision, 2);
                assert_eq!(current_state.specs["Plan.md"].status, "ready_review");
            }
            SpecFlowSaveError::Other(e) => panic!("expected Conflict, got Other({e})"),
        }

        // Divergent device merge unions comments and domain memory without losing either device's data
        let local_json = r#"{
            "version": 1,
            "schema_version": 1,
            "min_reader_version": 1,
            "revision": 4,
            "updated_at": "2026-12-10T10:00:00Z",
            "specs": {
                "Plan.md": {
                    "status": "draft",
                    "comments": [{
                        "id": "cm-local",
                        "anchor_label": "Intro",
                        "messages": [{"id": "m1", "role": "user", "author": "Phone", "text": "Local question", "at": "10:00"}]
                    }]
                }
            },
            "domain_memory": [{
                "id": "mem-1",
                "domain": "Auth",
                "files": "auth.rs",
                "items": ["Keep 30d device tokens"]
            }]
        }"#;
        let remote_json = r#"{
            "version": 1,
            "schema_version": 1,
            "min_reader_version": 1,
            "revision": 5,
            "updated_at": "2026-12-10T10:05:00Z",
            "specs": {
                "Plan.md": {
                    "status": "ready_review",
                    "comments": [{
                        "id": "cm-remote",
                        "anchor_label": "API",
                        "messages": [{"id": "m2", "role": "agent", "author": "Claude", "text": "Remote reply", "at": "10:05"}]
                    }]
                }
            },
            "domain_memory": [{
                "id": "mem-2",
                "domain": "Auth",
                "files": "auth.rs",
                "items": ["Use SHA256 history filenames"]
            }]
        }"#;
        let merged_str = merge_specflow_state_json(Some(local_json), remote_json)
            .unwrap()
            .expect("merged json expected");
        let merged: SpecFlowState = serde_json::from_str(&merged_str).unwrap();
        let comments = &merged.specs["Plan.md"].comments;
        assert!(comments.iter().any(|c| c.id == "cm-local"), "local comment must be preserved");
        assert!(comments.iter().any(|c| c.id == "cm-remote"), "remote comment must be preserved");
        let auth_mem = merged.domain_memory.iter().find(|m| m.domain == "Auth").unwrap();
        assert!(auth_mem.items.iter().any(|i| i == "Keep 30d device tokens"));
        assert!(auth_mem.items.iter().any(|i| i == "Use SHA256 history filenames"));
        assert!(is_syncable_notes_rel_path("Scratch.txt"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clamp_state_limits_caps_queued_tasks_and_nested_arrays_and_strings() {
        let mut sf = SpecFlowState::default();
        // Push 100 queued tasks — previously unbounded because non-terminal tasks were never capped!
        for i in 0..100 {
            let mut t = SpecFlowTask {
                id: format!("sft-q-{i}"),
                spec_path: "Plan.md".into(),
                status: "queued".into(),
                diff_summary: "x".repeat(MAX_TASK_STRING_BYTES + 500),
                user_instruction: Some("u".repeat(MAX_TASK_STRING_BYTES + 500)),
                ..SpecFlowTask::default()
            };
            for j in 0..(MAX_DIFF_ITEMS_PER_TASK + 25) {
                t.diff_items.push(SpecFlowDiffItem {
                    kind: "added".into(),
                    text: format!("item-{j}-{}", "a".repeat(MAX_DIFF_ITEM_TEXT_BYTES + 100)),
                    raw: "r".repeat(MAX_DIFF_ITEM_TEXT_BYTES + 100),
                    goal_check_box: false,
                });
            }
            for j in 0..(MAX_ASSIGNMENTS_PER_TASK + 10) {
                t.assignments.push(SpecFlowTaskAssignment {
                    id: format!("asgn-{j}"),
                    agent_id: format!("agt-{j}"),
                    agent_name: "w".into(),
                    summary: "s".repeat(MAX_TASK_STRING_BYTES + 200),
                    diff_slice: Some("d".repeat(MAX_TASK_STRING_BYTES + 200)),
                    assigned_at: Utc::now().to_rfc3339(),
                });
            }
            for j in 0..(MAX_PARTICIPANTS_PER_TASK + 10) {
                t.participant_agent_ids.push(format!("p-{j}"));
            }
            sf.tasks.push(t);
        }
        clamp_state_limits(&mut sf);
        assert!(sf.tasks.len() <= MAX_QUEUED_TASKS_PER_PROJECT);
        assert_eq!(sf.tasks.len(), MAX_QUEUED_TASKS_PER_PROJECT);
        let first = &sf.tasks[0];
        assert!(first.diff_summary.len() <= MAX_TASK_STRING_BYTES);
        assert!(first.user_instruction.as_ref().unwrap().len() <= MAX_TASK_STRING_BYTES);
        assert_eq!(first.diff_items.len(), MAX_DIFF_ITEMS_PER_TASK);
        assert!(first.diff_items[0].text.len() <= MAX_DIFF_ITEM_TEXT_BYTES);
        assert_eq!(first.assignments.len(), MAX_ASSIGNMENTS_PER_TASK);
        assert!(first.assignments[0].summary.len() <= MAX_TASK_STRING_BYTES);
        assert_eq!(first.participant_agent_ids.len(), MAX_PARTICIPANTS_PER_TASK);
    }
}

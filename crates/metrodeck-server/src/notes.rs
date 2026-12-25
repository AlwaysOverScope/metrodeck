//! Disk-backed Spec / Scratchpad Markdown Vault (`/.metrodeck/notes/`) with
//! per-note version history, session edit attribution, line diffs, and one-click undo/restore.
//!
//! Stores user notes as real `.md` files with nested folder support so both the
//! dashboard Obsidian-style editor AND AI agents (via direct file access, daemon HTTP
//! endpoints, or built-in `notes.*` tools) share a single source of truth.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use ring::digest as ring_digest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::project_fs::resolve_project_local_root;
use crate::state::AppState;

const HISTORY_DIR_NAME: &str = ".history";
const SPECFLOW_DIR_NAME: &str = ".specflow";
const DISPATCH_HINTS_FILE: &str = "_dispatch_hints.json";
const MAX_VERSIONS_PER_NOTE: usize = 80;
const USER_COALESCE_SECS: i64 = 20;
const MAX_DRIVE_NOTE_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteTreeEntry {
    pub name: String,
    pub rel_path: String,
    pub abs_path: String,
    /// `"folder"` or `"file"`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotesTreeResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub root_dir: String,
    pub entries: Vec<NoteTreeEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteFileResponse {
    pub rel_path: String,
    pub abs_path: String,
    pub root_dir: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub version_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_author_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_author_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteDiffLine {
    /// `"same"` | `"add"` | `"del"`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredVersion {
    /// Monotonically increasing revision number (persisted so optimistic concurrency continues
    /// incrementing cleanly past `MAX_VERSIONS_PER_NOTE = 80`). Legacy records without this field
    /// default to `0` and fall back to slice length.
    #[serde(default)]
    version: usize,
    version_id: String,
    rel_path: String,
    created_at: DateTime<Utc>,
    /// `"user"` | `"session"` | `"external"` | `"restore"` | `"checkpoint"`
    author_kind: String,
    author_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<String>,
    summary: String,
    added_lines: usize,
    removed_lines: usize,
    content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteVersionItem {
    pub version_id: String,
    pub rel_path: String,
    pub created_at: DateTime<Utc>,
    pub author_kind: String,
    pub author_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    pub summary: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff_lines: Vec<NoteDiffLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteHistoryResponse {
    pub rel_path: String,
    pub versions: Vec<NoteVersionItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DispatchHint {
    session_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<String>,
    dispatched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WriteNoteRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub author_kind: Option<String>,
    #[serde(default)]
    pub author_label: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    /// Version this write was composed from, as returned by `read_note`.
    ///
    /// When set, the write is rejected if the note has changed since — without it a caller
    /// that read, thought, then wrote silently destroys anything typed in between.
    #[serde(default)]
    pub base_version: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateFolderRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CheckNoteItemRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub path: String,
    pub needle: String,
    #[serde(default = "default_true")]
    pub checked: bool,
    #[serde(default)]
    pub author_label: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NoteCheckpointRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub path: String,
    pub session_name: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RestoreNoteRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub path: String,
    pub version_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UndoNoteRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MoveNoteEntryRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    /// Existing relative path of the file or folder inside the vault.
    pub from_path: String,
    /// Destination folder relative path (`""` or `"/"` moves to the vault root).
    #[serde(default)]
    pub to_folder: String,
}

fn default_true() -> bool {
    true
}

/// Validate that neither `<canon_proj>/.metrodeck` nor `<canon_proj>/.metrodeck/notes`
/// is a symlink and that if present, the canonical notes root remains inside `canon_proj`.
pub(crate) fn validate_project_notes_root(canon_proj: &Path) -> Result<PathBuf, String> {
    let dot_md = canon_proj.join(".metrodeck");
    if let Ok(meta) = fs::symlink_metadata(&dot_md) {
        if meta.file_type().is_symlink() {
            return Err("refusing symlinked '.metrodeck' directory in project".into());
        }
    }
    let notes_dir = dot_md.join("notes");
    if let Ok(meta) = fs::symlink_metadata(&notes_dir) {
        if meta.file_type().is_symlink() {
            return Err("refusing symlinked '.metrodeck/notes' directory in project".into());
        }
    }
    if notes_dir.exists() {
        let canon_notes = fs::canonicalize(&notes_dir)
            .map_err(|e| format!("failed to canonicalize notes directory: {e}"))?;
        if !canon_notes.starts_with(canon_proj) {
            return Err("notes directory escaped project root via symlink".into());
        }
        return Ok(canon_notes);
    }
    Ok(notes_dir)
}

/// Compute the canonical notes vault root path on disk without creating files.
pub fn notes_root_path(state: &AppState, project_id: Option<&str>) -> PathBuf {
    let pid = project_id.map(str::trim).filter(|s| !s.is_empty());

    let root = if let Some(id) = pid {
        if let Ok(project) = state.store.get_project(id) {
            let (is_local, root_opt) = resolve_project_local_root(&project);
            if is_local {
                if let Some(proj_root) = root_opt.filter(|p| p.is_dir()) {
                    let canon_proj = fs::canonicalize(&proj_root).unwrap_or(proj_root);
                    match validate_project_notes_root(&canon_proj) {
                        Ok(safe_notes) => safe_notes,
                        Err(_) => fallback_notes_dir(state, Some(id)),
                    }
                } else {
                    fallback_notes_dir(state, Some(id))
                }
            } else {
                fallback_notes_dir(state, Some(id))
            }
        } else {
            fallback_notes_dir(state, Some(id))
        }
    } else {
        fallback_notes_dir(state, None)
    };

    fs::canonicalize(&root).unwrap_or(root)
}

/// Resolve and ensure the canonical notes vault root directory on disk.
pub fn resolve_notes_root(state: &AppState, project_id: Option<&str>) -> Result<PathBuf, String> {
    let pid = project_id.map(str::trim).filter(|s| !s.is_empty());
    let mut expected_proj_root: Option<PathBuf> = None;

    let root = if let Some(id) = pid {
        if let Ok(project) = state.store.get_project(id) {
            let (is_local, root_opt) = resolve_project_local_root(&project);
            if is_local {
                if let Some(proj_root) = root_opt.filter(|p| p.is_dir()) {
                    let canon_proj = fs::canonicalize(&proj_root).unwrap_or(proj_root);
                    let safe_notes = validate_project_notes_root(&canon_proj)?;
                    expected_proj_root = Some(canon_proj);
                    safe_notes
                } else {
                    fallback_notes_dir(state, Some(id))
                }
            } else {
                fallback_notes_dir(state, Some(id))
            }
        } else {
            fallback_notes_dir(state, Some(id))
        }
    } else {
        fallback_notes_dir(state, None)
    };

    fs::create_dir_all(&root).map_err(|e| format!("create notes vault {}: {e}", root.display()))?;
    let canonical = fs::canonicalize(&root).unwrap_or(root);
    if let Some(ref canon_proj) = expected_proj_root {
        validate_project_notes_root(canon_proj)?;
        if !canonical.starts_with(canon_proj) {
            return Err("notes directory escaped project root via symlink".into());
        }
    }

    // Ensure at least a blank Scratchpad.md exists when vault is freshly created (ignoring .history)
    let has_visible = fs::read_dir(&canonical)
        .ok()
        .map(|rd| {
            rd.filter_map(Result::ok)
                .any(|e| !e.file_name().to_string_lossy().starts_with('.'))
        })
        .unwrap_or(false);
    if !has_visible {
        let _ = fs::write(canonical.join("Scratchpad.md"), "");
    }

    Ok(canonical)
}

fn fallback_notes_dir(state: &AppState, project_id: Option<&str>) -> PathBuf {
    let base = state
        .config
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("data"));
    let abs_base = if base.is_absolute() {
        base
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&base))
            .unwrap_or(base)
    };
    let bucket = project_id
        .map(|id| metrodeck_protocol::slugify_name(id, "project"))
        .unwrap_or_else(|| "global".to_string());
    abs_base.join("notes").join(bucket)
}

fn is_board_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase().ends_with(".board.json"))
        .unwrap_or(false)
}

fn is_deck_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase().ends_with(".deck.json"))
        .unwrap_or(false)
}

pub fn is_context_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase().ends_with(".context"))
        .unwrap_or(false)
}

/// Derive the canonical twin `.context` relative path for any SpecFlow spec/note/board path.
/// Examples:
/// - `"Auth.md"` -> `"Auth.context"`
/// - `"Backend/Auth.md"` -> `"Backend/Auth.context"`
/// - `"Arch/Flow.board.json"` -> `"Arch/Flow.context"`
/// - `"Auth.context"` -> `"Auth.context"`
pub fn context_path_for_spec(raw_spec_path: &str) -> Result<String, String> {
    let rel = sanitize_rel_path(raw_spec_path, true)?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let low = rel_str.to_ascii_lowercase();
    if low.ends_with(".context") {
        return Ok(rel_str);
    }
    let stem = if low.ends_with(".board.json") {
        &rel_str[..rel_str.len() - ".board.json".len()]
    } else if low.ends_with(".deck.json") {
        &rel_str[..rel_str.len() - ".deck.json".len()]
    } else if low.ends_with(".md") {
        &rel_str[..rel_str.len() - ".md".len()]
    } else if low.ends_with(".txt") {
        &rel_str[..rel_str.len() - ".txt".len()]
    } else {
        rel_str.as_str()
    };
    Ok(format!("{stem}.context"))
}

/// Walk every component of `rel` under `root` and reject any symlink (file or directory) or
/// non-normal path component so writes/mkdir/move/restore can never escape the notes vault.
pub(crate) fn ensure_no_symlink_components(root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if let Ok(root_meta) = fs::symlink_metadata(root) {
        if root_meta.file_type().is_symlink() {
            return Err("notes vault root cannot be a symlink".into());
        }
    }
    let mut cur = canon_root.clone();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        return Err(format!(
                            "symlink component '{}' is not permitted inside notes vault",
                            seg.to_string_lossy()
                        ));
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal outside notes vault is not permitted".into());
            }
        }
    }
    if let Some(parent) = cur.parent() {
        if parent.exists() {
            let canon_parent = fs::canonicalize(parent)
                .map_err(|e| format!("resolve parent folder: {e}"))?;
            if !canon_parent.starts_with(&canon_root) {
                return Err("parent folder escapes notes vault root".into());
            }
        }
    }
    Ok(cur)
}

pub(crate) fn sanitize_rel_path(raw: &str, require_md: bool) -> Result<PathBuf, String> {
    if raw.contains('\\') || raw.contains('\0') {
        return Err("path contains invalid characters".into());
    }
    let trimmed = raw.trim().trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("note path must not be empty".into());
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.starts_with('.')
                    || s == ".git"
                    || s == HISTORY_DIR_NAME
                    || s == SPECFLOW_DIR_NAME
                    || s.contains('\0')
                {
                    return Err("invalid path segment".into());
                }
                rel.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal outside notes vault is not permitted".into());
            }
        }
    }
    if rel.as_os_str().is_empty() {
        return Err("note path must not be empty".into());
    }
    if require_md {
        let has_md = rel
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("md"))
            .unwrap_or(false);
        let has_board = is_board_path(&rel);
        let has_deck = is_deck_path(&rel);
        let has_context = is_context_path(&rel);
        if !has_md && !has_board && !has_deck && !has_context {
            let mut s = rel.into_os_string();
            s.push(".md");
            rel = PathBuf::from(s);
        }
    }
    Ok(rel)
}

// ---- Versioning & Line Diff Engine ----

fn current_note_version(versions: &[StoredVersion]) -> usize {
    versions
        .iter()
        .map(|v| v.version)
        .max()
        .unwrap_or(0)
        .max(versions.len())
}

fn validated_history_dir(root: &Path) -> Result<PathBuf, String> {
    let hist_dir = ensure_no_symlink_components(root, Path::new(HISTORY_DIR_NAME))?;
    if !hist_dir.exists() {
        fs::create_dir_all(&hist_dir).map_err(|e| format!("create history dir: {e}"))?;
    }
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon_hist = fs::canonicalize(&hist_dir).map_err(|e| format!("resolve history dir: {e}"))?;
    if !canon_hist.starts_with(&canon_root) {
        return Err("history directory escapes notes vault root".into());
    }
    Ok(canon_hist)
}

fn legacy_history_file_for(root: &Path, rel_str: &str) -> Result<PathBuf, String> {
    let _ = validated_history_dir(root)?;
    let safe_key: String = rel_str
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let rel_hist = Path::new(HISTORY_DIR_NAME).join(format!("{safe_key}.jsonl"));
    ensure_no_symlink_components(root, &rel_hist)
}

/// Collision-free per-note history file path (`<safe_key>__<sha256_8>.jsonl`) so paths like
/// `a/b.md` and `a_b.md` never collide and corrupt each other's undo history.
fn history_file_for(root: &Path, rel_str: &str) -> Result<PathBuf, String> {
    let _ = validated_history_dir(root)?;
    let safe_key: String = rel_str
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let digest = ring_digest::digest(&ring_digest::SHA256, rel_str.as_bytes());
    let mut hash_hex = String::with_capacity(8);
    for b in &digest.as_ref()[..4] {
        hash_hex.push_str(&format!("{b:02x}"));
    }
    let rel_hist = Path::new(HISTORY_DIR_NAME).join(format!("{safe_key}__{hash_hex}.jsonl"));
    ensure_no_symlink_components(root, &rel_hist)
}

fn load_versions(root: &Path, rel_str: &str) -> Vec<StoredVersion> {
    let raw = match history_file_for(root, rel_str).and_then(|p| fs::read_to_string(p).map_err(|e| e.to_string())) {
        Ok(s) => s,
        Err(_) => {
            // Backward-compatible fallback for pre-hash history files on disk
            let Ok(legacy) = legacy_history_file_for(root, rel_str) else {
                return Vec::new();
            };
            let Ok(s) = fs::read_to_string(legacy) else {
                return Vec::new();
            };
            s
        }
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<StoredVersion>(l).ok())
        .collect()
}

fn remove_history_files_for(root: &Path, rel_str: &str) {
    if let Ok(p) = history_file_for(root, rel_str) {
        if p.is_file() {
            let _ = fs::remove_file(p);
        }
    }
    if let Ok(legacy) = legacy_history_file_for(root, rel_str) {
        if legacy.is_file() {
            let _ = fs::remove_file(legacy);
        }
    }
}

fn rename_history_files_for(root: &Path, old_rel: &str, new_rel: &str) {
    if let (Ok(old_hist), Ok(new_hist)) = (history_file_for(root, old_rel), history_file_for(root, new_rel)) {
        if old_hist.is_file() {
            let _ = fs::rename(old_hist, new_hist);
            return;
        }
    }
    if let (Ok(old_legacy), Ok(new_hist)) = (
        legacy_history_file_for(root, old_rel),
        history_file_for(root, new_rel),
    ) {
        if old_legacy.is_file() {
            let _ = fs::rename(old_legacy, new_hist);
        }
    }
}

fn save_versions(root: &Path, rel_str: &str, mut list: Vec<StoredVersion>) {
    if list.len() > MAX_VERSIONS_PER_NOTE {
        let keep_from = list.len() - MAX_VERSIONS_PER_NOTE;
        list = list.split_off(keep_from);
    }
    let Ok(path) = history_file_for(root, rel_str) else {
        return;
    };
    let mut out = String::new();
    for item in &list {
        if let Ok(line) = serde_json::to_string(item) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    let _ = fs::write(path, out);
}

fn load_dispatch_hints(root: &Path) -> BTreeMap<String, DispatchHint> {
    let rel_hints = Path::new(HISTORY_DIR_NAME).join(DISPATCH_HINTS_FILE);
    let Ok(path) = ensure_no_symlink_components(root, &rel_hints) else {
        return BTreeMap::new();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_dispatch_hint(root: &Path, rel_str: &str, hint: DispatchHint) {
    if validated_history_dir(root).is_err() {
        return;
    }
    let rel_hints = Path::new(HISTORY_DIR_NAME).join(DISPATCH_HINTS_FILE);
    let Ok(path) = ensure_no_symlink_components(root, &rel_hints) else {
        return;
    };
    let mut map = load_dispatch_hints(root);
    map.insert(rel_str.to_string(), hint);
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = fs::write(path, json);
    }
}

/// Clean LCS line-level diff between `old_text` and `new_text` (with graceful cap for giant files).
pub fn compute_line_diff(old_text: &str, new_text: &str) -> (Vec<NoteDiffLine>, usize, usize) {
    let old_norm = old_text.replace("\r\n", "\n");
    let new_norm = new_text.replace("\r\n", "\n");
    let a: Vec<&str> = if old_norm.is_empty() {
        Vec::new()
    } else {
        old_norm.lines().collect()
    };
    let b: Vec<&str> = if new_norm.is_empty() {
        Vec::new()
    } else {
        new_norm.lines().collect()
    };

    // Strip common prefix and suffix to keep DP tiny and fast
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mid_a = &a[prefix..a.len() - suffix];
    let mid_b = &b[prefix..b.len() - suffix];

    let mut diff: Vec<NoteDiffLine> = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;

    // Context before change (up to 2 lines)
    let ctx_start = prefix.saturating_sub(2);
    for idx in ctx_start..prefix {
        diff.push(NoteDiffLine {
            kind: "same".into(),
            old_line: Some(idx + 1),
            new_line: Some(idx + 1),
            text: a[idx].to_string(),
        });
    }

    if mid_a.len() * mid_b.len() <= 20_000 {
        let m = mid_a.len();
        let n = mid_b.len();
        let mut dp = vec![vec![0u32; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if mid_a[i] == mid_b[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let mut i = 0usize;
        let mut j = 0usize;
        while i < m || j < n {
            if i < m && j < n && mid_a[i] == mid_b[j] {
                diff.push(NoteDiffLine {
                    kind: "same".into(),
                    old_line: Some(prefix + i + 1),
                    new_line: Some(prefix + j + 1),
                    text: mid_a[i].to_string(),
                });
                i += 1;
                j += 1;
            } else if j < n && (i == m || dp[i][j + 1] >= dp[i + 1][j]) {
                added += 1;
                diff.push(NoteDiffLine {
                    kind: "add".into(),
                    old_line: None,
                    new_line: Some(prefix + j + 1),
                    text: mid_b[j].to_string(),
                });
                j += 1;
            } else {
                removed += 1;
                diff.push(NoteDiffLine {
                    kind: "del".into(),
                    old_line: Some(prefix + i + 1),
                    new_line: None,
                    text: mid_a[i].to_string(),
                });
                i += 1;
            }
        }
    } else {
        for (i, line) in mid_a.iter().enumerate() {
            removed += 1;
            diff.push(NoteDiffLine {
                kind: "del".into(),
                old_line: Some(prefix + i + 1),
                new_line: None,
                text: (*line).to_string(),
            });
        }
        for (j, line) in mid_b.iter().enumerate() {
            added += 1;
            diff.push(NoteDiffLine {
                kind: "add".into(),
                old_line: None,
                new_line: Some(prefix + j + 1),
                text: (*line).to_string(),
            });
        }
    }

    // Context after change (up to 2 lines)
    let ctx_end = suffix.min(2);
    for k in 0..ctx_end {
        let old_idx = a.len() - suffix + k;
        let new_idx = b.len() - suffix + k;
        diff.push(NoteDiffLine {
            kind: "same".into(),
            old_line: Some(old_idx + 1),
            new_line: Some(new_idx + 1),
            text: a[old_idx].to_string(),
        });
    }

    (diff, added, removed)
}

fn summarize_board_change(old_text: &str, new_text: &str) -> Option<String> {
    let new_val: Value = serde_json::from_str(new_text).ok()?;
    let new_nodes = new_val.get("nodes").and_then(|v| v.as_array())?;
    let new_conns = new_val
        .get("connectors")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let new_strokes = new_val
        .get("strokes")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    let old_val: Option<Value> = if old_text.trim().is_empty() {
        None
    } else {
        serde_json::from_str(old_text).ok()
    };

    let Some(old) = old_val else {
        let mut parts = Vec::new();
        if !new_nodes.is_empty() {
            parts.push(format!(
                "{} node{}",
                new_nodes.len(),
                if new_nodes.len() == 1 { "" } else { "s" }
            ));
        }
        if new_conns > 0 {
            parts.push(format!(
                "{new_conns} connector{}",
                if new_conns == 1 { "" } else { "s" }
            ));
        }
        if new_strokes > 0 {
            parts.push(format!(
                "{new_strokes} stroke{}",
                if new_strokes == 1 { "" } else { "s" }
            ));
        }
        return Some(if parts.is_empty() {
            "Empty canvas".into()
        } else {
            format!("Canvas ({})", parts.join(", "))
        });
    };

    let old_nodes = old
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    let old_conns = old
        .get("connectors")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let old_strokes = old
        .get("strokes")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    let old_map: BTreeMap<&str, &Value> = old_nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(|id| id.as_str()).map(|id| (id, n)))
        .collect();
    let new_map: BTreeMap<&str, &Value> = new_nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(|id| id.as_str()).map(|id| (id, n)))
        .collect();

    let added_nodes = new_map.keys().filter(|k| !old_map.contains_key(*k)).count();
    let removed_nodes = old_map.keys().filter(|k| !new_map.contains_key(*k)).count();
    let edited_nodes = new_map
        .iter()
        .filter(|(k, v)| old_map.get(*k).map(|ov| ov != *v).unwrap_or(false))
        .count();

    let mut parts: Vec<String> = Vec::new();
    if added_nodes > 0 {
        parts.push(format!(
            "+{added_nodes} node{}",
            if added_nodes == 1 { "" } else { "s" }
        ));
    }
    if removed_nodes > 0 {
        parts.push(format!(
            "-{removed_nodes} node{}",
            if removed_nodes == 1 { "" } else { "s" }
        ));
    }
    if edited_nodes > 0 {
        parts.push(format!(
            "edited {edited_nodes} node{}",
            if edited_nodes == 1 { "" } else { "s" }
        ));
    }
    if new_conns != old_conns {
        let delta = new_conns as isize - old_conns as isize;
        let abs = delta.unsigned_abs();
        parts.push(format!(
            "{}{abs} connector{}",
            if delta > 0 { "+" } else { "-" },
            if abs == 1 { "" } else { "s" }
        ));
    }
    if new_strokes != old_strokes {
        let delta = new_strokes as isize - old_strokes as isize;
        let abs = delta.unsigned_abs();
        parts.push(format!(
            "{}{abs} stroke{}",
            if delta > 0 { "+" } else { "-" },
            if abs == 1 { "" } else { "s" }
        ));
    }

    if parts.is_empty() {
        Some("Updated canvas".into())
    } else {
        Some(parts.join(", "))
    }
}

fn summarize_deck_change(old_text: &str, new_text: &str) -> Option<String> {
    let parse_count = |raw: &str| -> Option<usize> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        v.get("slides")?.as_array().map(|a| a.len())
    };
    let new_count = parse_count(new_text)?;
    let old_count = if old_text.trim().is_empty() {
        0
    } else {
        parse_count(old_text).unwrap_or(0)
    };
    if old_text.trim().is_empty() {
        return Some(format!(
            "Created presentation ({new_count} slide{})",
            if new_count == 1 { "" } else { "s" }
        ));
    }
    let delta = new_count as isize - old_count as isize;
    if delta > 0 {
        Some(format!(
            "+{delta} slide{} ({new_count} total)",
            if delta == 1 { "" } else { "s" }
        ))
    } else if delta < 0 {
        let removed = -delta;
        Some(format!(
            "-{removed} slide{} ({new_count} total)",
            if removed == 1 { "" } else { "s" }
        ))
    } else {
        Some(format!(
            "Updated presentation ({new_count} slide{})",
            if new_count == 1 { "" } else { "s" }
        ))
    }
}

fn summarize_change_for_path(
    rel_str: &str,
    old_text: &str,
    new_text: &str,
    diff: &[NoteDiffLine],
    added: usize,
    removed: usize,
) -> String {
    if is_board_path(Path::new(rel_str)) {
        if let Some(board_summary) = summarize_board_change(old_text, new_text) {
            return board_summary;
        }
    } else if is_deck_path(Path::new(rel_str)) {
        if let Some(deck_summary) = summarize_deck_change(old_text, new_text) {
            return deck_summary;
        }
    }
    summarize_change(diff, added, removed)
}

fn summarize_change(diff: &[NoteDiffLine], added: usize, removed: usize) -> String {
    // Spot newly checked tasks for an extra-crisp SDD summary!
    for line in diff {
        if line.kind == "add" && (line.text.contains("[x]") || line.text.contains("[X]")) {
            let clean = line
                .text
                .replace("- [x]", "")
                .replace("- [X]", "")
                .trim()
                .to_string();
            if !clean.is_empty() {
                return format!("Checked: {}", clean.chars().take(48).collect::<String>());
            }
        }
    }
    if added > 0 && removed > 0 {
        format!("+{added} / -{removed} lines")
    } else if added > 0 {
        format!("Added {added} line{}", if added == 1 { "" } else { "s" })
    } else if removed > 0 {
        format!("Removed {removed} line{}", if removed == 1 { "" } else { "s" })
    } else {
        "Saved snapshot".into()
    }
}

/// Detect and record any direct disk edits (e.g. made by a local Claude/AGY/Codex session).
fn sync_external_disk_change(root: &Path, rel_str: &str, disk_content: &str) -> Vec<StoredVersion> {
    let mut versions = load_versions(root, rel_str);
    if let Some(last) = versions.last() {
        if last.content == disk_content {
            return versions;
        }
        let (diff, added, removed) = compute_line_diff(&last.content, disk_content);
        let summary = summarize_change_for_path(
            rel_str,
            &last.content,
            disk_content,
            &diff,
            added,
            removed,
        );

        // Attribute to recently dispatched session if within 60 minutes
        let hints = load_dispatch_hints(root);
        let recent_hint = hints.get(rel_str).filter(|h| {
            Utc::now()
                .signed_duration_since(h.dispatched_at)
                .num_minutes()
                <= 60
        });

        let (author_kind, author_label, session_id, runtime) = if let Some(h) = recent_hint {
            (
                "session".to_string(),
                h.session_name.clone(),
                h.session_id.clone(),
                h.runtime.clone(),
            )
        } else {
            (
                "external".to_string(),
                "External / Agent edit".to_string(),
                None,
                None,
            )
        };

        let next_version = current_note_version(&versions).saturating_add(1);
        versions.push(StoredVersion {
            version: next_version,
            version_id: format!("v_{}", &Uuid::now_v7().simple().to_string()[..10]),
            rel_path: rel_str.to_string(),
            created_at: Utc::now(),
            author_kind,
            author_label,
            session_id,
            runtime,
            summary,
            added_lines: added,
            removed_lines: removed,
            content: disk_content.to_string(),
        });
        save_versions(root, rel_str, versions.clone());
    } else if !disk_content.is_empty() {
        let line_count = disk_content.lines().count();
        let initial_summary = if is_board_path(Path::new(rel_str)) {
            summarize_board_change("", disk_content)
                .unwrap_or_else(|| format!("Initial ({line_count} lines)"))
        } else if is_deck_path(Path::new(rel_str)) {
            summarize_deck_change("", disk_content)
                .unwrap_or_else(|| format!("Initial ({line_count} lines)"))
        } else {
            format!("Initial ({line_count} lines)")
        };
        versions.push(StoredVersion {
            version: 1,
            version_id: format!("v_{}", &Uuid::now_v7().simple().to_string()[..10]),
            rel_path: rel_str.to_string(),
            created_at: Utc::now(),
            author_kind: "user".into(),
            author_label: "Initial version".into(),
            session_id: None,
            runtime: None,
            summary: initial_summary,
            added_lines: line_count,
            removed_lines: 0,
            content: disk_content.to_string(),
        });
        save_versions(root, rel_str, versions.clone());
    }
    versions
}

fn record_version(
    root: &Path,
    rel_str: &str,
    new_content: &str,
    author_kind: &str,
    author_label: &str,
    session_id: Option<String>,
    runtime: Option<String>,
    custom_summary: Option<String>,
    allow_coalesce: bool,
) -> Vec<StoredVersion> {
    let mut versions = load_versions(root, rel_str);
    let now = Utc::now();

    // Skip no-op writes unless explicitly checkpointing
    if let Some(last) = versions.last() {
        if last.content == new_content && author_kind != "checkpoint" {
            return versions;
        }
    }

    // Coalesce rapid user keystroke auto-saves (keep baseline intact if > 1 version exists)
    let coalesce_secs = if is_board_path(Path::new(rel_str)) || is_deck_path(Path::new(rel_str)) {
        4
    } else {
        USER_COALESCE_SECS
    };
    if allow_coalesce && author_kind == "user" && versions.len() >= 2 {
        let can_coalesce = versions
            .last()
            .map(|last| {
                last.author_kind == "user"
                    && now.signed_duration_since(last.created_at).num_seconds() <= coalesce_secs
            })
            .unwrap_or(false);
        if can_coalesce {
            let next_version = current_note_version(&versions).saturating_add(1);
            let prev_content = versions[versions.len() - 2].content.clone();
            let (diff, added, removed) = compute_line_diff(&prev_content, new_content);
            if let Some(last) = versions.last_mut() {
                last.version = next_version;
                last.content = new_content.to_string();
                last.created_at = now;
                last.added_lines = added;
                last.removed_lines = removed;
                last.summary = custom_summary.unwrap_or_else(|| {
                    summarize_change_for_path(rel_str, &prev_content, new_content, &diff, added, removed)
                });
            }
            save_versions(root, rel_str, versions.clone());
            return versions;
        }
    }

    let prev_content = versions.last().map(|v| v.content.as_str()).unwrap_or("");
    let (diff, added, removed) = compute_line_diff(prev_content, new_content);
    let summary = custom_summary.unwrap_or_else(|| {
        summarize_change_for_path(rel_str, prev_content, new_content, &diff, added, removed)
    });
    let next_version = current_note_version(&versions).saturating_add(1);

    versions.push(StoredVersion {
        version: next_version,
        version_id: format!("v_{}", &Uuid::now_v7().simple().to_string()[..10]),
        rel_path: rel_str.to_string(),
        created_at: now,
        author_kind: author_kind.to_string(),
        author_label: author_label.to_string(),
        session_id,
        runtime,
        summary,
        added_lines: added,
        removed_lines: removed,
        content: new_content.to_string(),
    });
    save_versions(root, rel_str, versions.clone());
    versions
}

// ---- Public Operations ----

fn scan_notes_recursive(root: &Path, dir: &Path, depth: usize, out: &mut Vec<NoteTreeEntry>) {
    if depth > 6 || out.len() >= 500 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = rd.filter_map(Result::ok).collect();
    items.sort_by(|a, b| {
        let a_dir = a.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let b_dir = b.file_type().map(|t| t.is_dir()).unwrap_or(false);
        b_dir.cmp(&a_dir).then_with(|| {
            a.file_name()
                .to_string_lossy()
                .to_lowercase()
                .cmp(&b.file_name().to_string_lossy().to_lowercase())
        })
    });

    for entry in items {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let rel_path = path
            .strip_prefix(root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| fname.clone());
        let updated_at = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(DateTime::<Utc>::from);

        if ft.is_dir() {
            out.push(NoteTreeEntry {
                name: fname,
                rel_path,
                abs_path: path.to_string_lossy().into_owned(),
                kind: "folder".into(),
                updated_at,
            });
            scan_notes_recursive(root, &path, depth + 1, out);
        } else if ft.is_file() {
            let is_supported = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("txt"))
                .unwrap_or(false)
                || is_board_path(&path)
                || is_deck_path(&path)
                || is_context_path(&path);
            if !is_supported {
                continue;
            }
            out.push(NoteTreeEntry {
                name: fname,
                rel_path,
                abs_path: path.to_string_lossy().into_owned(),
                kind: "file".into(),
                updated_at,
            });
        }
    }
}

pub fn list_notes(
    state: &AppState,
    project_id: Option<&str>,
) -> Result<NotesTreeResponse, String> {
    let root = resolve_notes_root(state, project_id)?;
    let mut entries = Vec::new();
    scan_notes_recursive(&root, &root, 0, &mut entries);
    Ok(NotesTreeResponse {
        project_id: project_id.map(str::to_string),
        root_dir: root.to_string_lossy().into_owned(),
        entries,
    })
}

pub fn read_note(
    state: &AppState,
    project_id: Option<&str>,
    raw_path: &str,
) -> Result<NoteFileResponse, String> {
    let root = resolve_notes_root(state, project_id)?;
    let rel = sanitize_rel_path(raw_path, true)?;
    let full = ensure_no_symlink_components(&root, &rel)?;
    let canonical = fs::canonicalize(&full)
        .map_err(|_| format!("note '{}' not found in vault", rel.display()))?;
    if !canonical.starts_with(&root) {
        return Err("note path escapes vault root".into());
    }
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let content = fs::read_to_string(&canonical).map_err(|e| format!("read note: {e}"))?;
    let versions = sync_external_disk_change(&root, &rel_str, &content);
    let latest = versions.last();
    let updated_at = fs::metadata(&canonical)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from);

    Ok(NoteFileResponse {
        rel_path: rel_str,
        abs_path: canonical.to_string_lossy().into_owned(),
        root_dir: root.to_string_lossy().into_owned(),
        content,
        updated_at,
        version_count: current_note_version(&versions),
        latest_author_kind: latest.map(|v| v.author_kind.clone()),
        latest_author_label: latest.map(|v| v.author_label.clone()),
    })
}

/// Reject a write composed from a stale revision.
///
/// `base_version` is opt-in: callers that do not pass one keep the previous last-write-wins
/// behaviour. Callers that do pass one (agents, which read, think for a while, then write a
/// whole file) get told to re-read instead of silently discarding whatever the user typed in
/// the meantime.
fn check_base_version(rel_str: &str, current: usize, base: Option<usize>) -> Result<(), String> {
    let Some(base) = base else {
        return Ok(());
    };
    if current == base {
        return Ok(());
    }
    Err(format!(
        "conflict: `{rel_str}` is at version {current} but this write was composed from version \
         {base}. Re-read the note, merge your change into the current content, and write again."
    ))
}

/// Structured error for `write_note_with_meta_checked` so HTTP routes can return `409 Conflict`
/// with the latest disk content and version number for automatic client 3-way merge.
#[derive(Debug, Clone)]
pub enum NoteWriteError {
    Conflict {
        rel_path: String,
        current_version: usize,
        base_version: usize,
        current_content: String,
        latest_author_label: Option<String>,
        message: String,
    },
    Other(String),
}

impl NoteWriteError {
    pub fn into_string(self) -> String {
        match self {
            NoteWriteError::Conflict { message, .. } => message,
            NoteWriteError::Other(msg) => msg,
        }
    }
}

pub fn emit_notes_file_updated(
    state: &AppState,
    project_id: Option<&str>,
    rel_path: &str,
    version_count: usize,
    author_kind: &str,
) {
    let _ = state.store.append_event(
        "notes.file_updated",
        Some(rel_path.to_string()),
        project_id.map(str::to_string),
        json!({
            "project_id": project_id,
            "rel_path": rel_path,
            "version_count": version_count,
            "author_kind": author_kind,
        }),
    );
}

pub fn emit_notes_tree_changed(
    state: &AppState,
    project_id: Option<&str>,
    action: &str,
    path: &str,
    dest_path: Option<&str>,
) {
    let _ = state.store.append_event(
        "notes.tree_changed",
        Some(path.to_string()),
        project_id.map(str::to_string),
        json!({
            "project_id": project_id,
            "action": action,
            "path": path,
            "dest_path": dest_path,
        }),
    );
}

pub fn write_note_with_meta(
    state: &AppState,
    req: &WriteNoteRequest,
) -> Result<NoteFileResponse, String> {
    write_note_with_meta_checked(state, req).map_err(NoteWriteError::into_string)
}

pub fn write_note_with_meta_checked(
    state: &AppState,
    req: &WriteNoteRequest,
) -> Result<NoteFileResponse, NoteWriteError> {
    let root = resolve_notes_root(state, req.project_id.as_deref()).map_err(NoteWriteError::Other)?;
    let canon_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let rel = sanitize_rel_path(&req.path, true).map_err(NoteWriteError::Other)?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let full = ensure_no_symlink_components(&canon_root, &rel).map_err(NoteWriteError::Other)?;
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| NoteWriteError::Other(format!("create parent folder: {e}")))?;
        let canon_parent = fs::canonicalize(parent)
            .map_err(|e| NoteWriteError::Other(format!("resolve parent folder: {e}")))?;
        if !canon_parent.starts_with(&canon_root) {
            return Err(NoteWriteError::Other("note parent folder escapes vault root".into()));
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&full) {
        if meta.file_type().is_symlink() {
            return Err(NoteWriteError::Other(
                "refusing to write through symlink in notes vault".into(),
            ));
        }
    }

    // Preserve any prior external disk edit before applying this write
    let mut disk_content = String::new();
    if full.is_file() {
        if let Ok(prev_disk) = fs::read_to_string(&full) {
            sync_external_disk_change(&canon_root, &rel_str, &prev_disk);
            disk_content = prev_disk;
        }
    }

    // Optimistic concurrency: a caller that read, thought, then wrote must not clobber edits
    // made in between. Opt-in so existing callers keep working, but once a `base_version` is
    // supplied a stale write fails with structured Conflict instead of silently losing text.
    let existing_versions = load_versions(&canon_root, &rel_str);
    let current_version = current_note_version(&existing_versions);
    if let Err(message) = check_base_version(&rel_str, current_version, req.base_version) {
        return Err(NoteWriteError::Conflict {
            rel_path: rel_str,
            current_version,
            base_version: req.base_version.unwrap_or(0),
            current_content: disk_content,
            latest_author_label: existing_versions.last().map(|v| v.author_label.clone()),
            message,
        });
    }

    fs::write(&full, &req.content).map_err(|e| NoteWriteError::Other(format!("write note: {e}")))?;
    let canonical = fs::canonicalize(&full).unwrap_or(full);
    if !canonical.starts_with(&canon_root) {
        return Err(NoteWriteError::Other("note path escapes vault root".into()));
    }

    let author_kind = req.author_kind.as_deref().unwrap_or("user");
    let author_label = req.author_label.as_deref().unwrap_or(if author_kind == "session" {
        "Agent Session"
    } else {
        "You"
    });
    let versions = record_version(
        &root,
        &rel_str,
        &req.content,
        author_kind,
        author_label,
        req.session_id.clone(),
        req.runtime.clone(),
        req.summary.clone(),
        author_kind == "user",
    );
    let latest = versions.last();
    let updated_at = fs::metadata(&canonical)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from);

    let version_count = current_note_version(&versions);
    emit_notes_file_updated(
        state,
        req.project_id.as_deref(),
        &rel_str,
        version_count,
        author_kind,
    );

    Ok(NoteFileResponse {
        rel_path: rel_str,
        abs_path: canonical.to_string_lossy().into_owned(),
        root_dir: root.to_string_lossy().into_owned(),
        content: req.content.clone(),
        updated_at,
        version_count,
        latest_author_kind: latest.map(|v| v.author_kind.clone()),
        latest_author_label: latest.map(|v| v.author_label.clone()),
    })
}

pub fn write_note(
    state: &AppState,
    project_id: Option<&str>,
    raw_path: &str,
    content: &str,
) -> Result<NoteFileResponse, String> {
    write_note_with_meta(
        state,
        &WriteNoteRequest {
            project_id: project_id.map(str::to_string),
            path: raw_path.to_string(),
            content: content.to_string(),
            author_kind: Some("user".into()),
            author_label: Some("You".into()),
            session_id: None,
            runtime: None,
            summary: None,
                        base_version: None,
        },
    )
}

/// Freeze a clean baseline checkpoint right before dispatching to a session and record
/// session attribution so direct disk edits by that session are tracked automatically.
pub fn checkpoint_for_session(
    state: &AppState,
    req: &NoteCheckpointRequest,
) -> Result<NoteFileResponse, String> {
    let current = read_note(state, req.project_id.as_deref(), &req.path)?;
    let root = resolve_notes_root(state, req.project_id.as_deref())?;

    // Ensure current content is frozen as an immutable pre-dispatch checkpoint
    let versions = load_versions(&root, &current.rel_path);
    let need_snapshot = versions
        .last()
        .map(|v| v.content != current.content || v.author_kind == "user")
        .unwrap_or(true);
    if need_snapshot {
        record_version(
            &root,
            &current.rel_path,
            &current.content,
            "checkpoint",
            "Before session update",
            req.session_id.clone(),
            req.runtime.clone(),
            Some(format!("Dispatched to {}", req.session_name)),
            false,
        );
    }

    save_dispatch_hint(
        &root,
        &current.rel_path,
        DispatchHint {
            session_name: req.session_name.clone(),
            session_id: req.session_id.clone(),
            runtime: req.runtime.clone(),
            dispatched_at: Utc::now(),
        },
    );

    read_note(state, req.project_id.as_deref(), &current.rel_path)
}

pub fn get_note_history(
    state: &AppState,
    project_id: Option<&str>,
    raw_path: &str,
) -> Result<NoteHistoryResponse, String> {
    // Sync any pending direct disk edits first
    let file = read_note(state, project_id, raw_path)?;
    let root = resolve_notes_root(state, project_id)?;
    let stored = load_versions(&root, &file.rel_path);

    let mut items = Vec::with_capacity(stored.len());
    for (idx, v) in stored.iter().enumerate() {
        let prev = if idx == 0 { "" } else { stored[idx - 1].content.as_str() };
        let (diff_lines, added, removed) = compute_line_diff(prev, &v.content);
        items.push(NoteVersionItem {
            version_id: v.version_id.clone(),
            rel_path: v.rel_path.clone(),
            created_at: v.created_at,
            author_kind: v.author_kind.clone(),
            author_label: v.author_label.clone(),
            session_id: v.session_id.clone(),
            runtime: v.runtime.clone(),
            summary: v.summary.clone(),
            added_lines: added,
            removed_lines: removed,
            diff_lines,
        });
    }
    items.reverse(); // Newest first

    Ok(NoteHistoryResponse {
        rel_path: file.rel_path,
        versions: items,
    })
}

pub fn restore_note_version(
    state: &AppState,
    req: &RestoreNoteRequest,
) -> Result<NoteFileResponse, String> {
    let root = resolve_notes_root(state, req.project_id.as_deref())?;
    let rel = sanitize_rel_path(&req.path, true)?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let stored = load_versions(&root, &rel_str);
    let target = stored
        .iter()
        .find(|v| v.version_id == req.version_id)
        .ok_or_else(|| format!("version '{}' not found", req.version_id))?
        .clone();

    let canon_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let full = ensure_no_symlink_components(&canon_root, &rel)?;
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create parent folder: {e}"))?;
        let canon_parent =
            fs::canonicalize(parent).map_err(|e| format!("resolve parent folder: {e}"))?;
        if !canon_parent.starts_with(&canon_root) {
            return Err("note parent folder escapes vault root".into());
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&full) {
        if meta.file_type().is_symlink() {
            return Err("refusing to restore note through symlink".into());
        }
    }
    fs::write(&full, &target.content).map_err(|e| format!("restore note: {e}"))?;
    let canonical = fs::canonicalize(&full).unwrap_or(full);
    if !canonical.starts_with(&canon_root) {
        return Err("restored note path escapes vault root".into());
    }

    let versions = record_version(
        &root,
        &rel_str,
        &target.content,
        "restore",
        "Restored",
        None,
        None,
        Some(format!("Restored snapshot ({})", target.author_label)),
        false,
    );
    let latest = versions.last();
    let updated_at = fs::metadata(&canonical)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from);

    let version_count = current_note_version(&versions);
    emit_notes_file_updated(state, req.project_id.as_deref(), &rel_str, version_count, "restore");

    Ok(NoteFileResponse {
        rel_path: rel_str,
        abs_path: canonical.to_string_lossy().into_owned(),
        root_dir: root.to_string_lossy().into_owned(),
        content: target.content,
        updated_at,
        version_count,
        latest_author_kind: latest.map(|v| v.author_kind.clone()),
        latest_author_label: latest.map(|v| v.author_label.clone()),
    })
}

pub fn undo_note(state: &AppState, req: &UndoNoteRequest) -> Result<NoteFileResponse, String> {
    let current = read_note(state, req.project_id.as_deref(), &req.path)?;
    let root = resolve_notes_root(state, req.project_id.as_deref())?;
    let stored = load_versions(&root, &current.rel_path);
    // Find the most recent prior version whose content differs from current
    let prev = stored
        .iter()
        .rev()
        .skip(1)
        .find(|v| v.content != current.content)
        .ok_or_else(|| "nothing to undo for this note".to_string())?;

    restore_note_version(
        state,
        &RestoreNoteRequest {
            project_id: req.project_id.clone(),
            path: current.rel_path,
            version_id: prev.version_id.clone(),
        },
    )
}

pub fn create_folder(
    state: &AppState,
    project_id: Option<&str>,
    raw_path: &str,
) -> Result<NoteTreeEntry, String> {
    let root = resolve_notes_root(state, project_id)?;
    let canon_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let rel = sanitize_rel_path(raw_path, false)?;
    let full = ensure_no_symlink_components(&canon_root, &rel)?;
    fs::create_dir_all(&full).map_err(|e| format!("create folder: {e}"))?;
    let canonical = fs::canonicalize(&full).map_err(|e| format!("resolve folder: {e}"))?;
    if !canonical.starts_with(&canon_root) {
        return Err("created folder escapes notes vault root".into());
    }
    let name = canonical
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    emit_notes_tree_changed(state, project_id, "create_folder", &rel_str, None);
    Ok(NoteTreeEntry {
        name,
        rel_path: rel_str,
        abs_path: canonical.to_string_lossy().into_owned(),
        kind: "folder".into(),
        updated_at: Some(Utc::now()),
    })
}

pub fn delete_entry(
    state: &AppState,
    project_id: Option<&str>,
    raw_path: &str,
) -> Result<(), String> {
    let root = resolve_notes_root(state, project_id)?;
    let canon_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let rel = sanitize_rel_path(raw_path, false)?;
    let full = ensure_no_symlink_components(&canon_root, &rel)?;
    let meta = fs::symlink_metadata(&full)
        .map_err(|_| format!("entry '{}' not found", rel.display()))?;
    if meta.file_type().is_symlink() {
        return Err("refusing to delete symlink inside notes vault".into());
    }
    let canonical = fs::canonicalize(&full)
        .map_err(|_| format!("entry '{}' not found", rel.display()))?;
    if !canonical.starts_with(&canon_root) || canonical == canon_root {
        return Err("cannot delete vault root or outside vault".into());
    }
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let is_dir = meta.is_dir();
    if is_dir {
        let mut nested_before: Vec<NoteTreeEntry> = Vec::new();
        scan_notes_recursive(&canon_root, &canonical, 0, &mut nested_before);
        fs::remove_dir_all(&canonical).map_err(|e| format!("remove folder: {e}"))?;
        for item in nested_before {
            if item.kind == "file" {
                remove_history_files_for(&canon_root, &item.rel_path);
            }
        }
    } else {
        fs::remove_file(&canonical).map_err(|e| format!("remove note: {e}"))?;
        remove_history_files_for(&canon_root, &rel_str);
        // If deleting a spec/board (not a .context file itself), also remove its twin .context file & history if present.
        if !is_context_path(&rel) {
            if let Ok(ctx_rel_str) = context_path_for_spec(&rel_str) {
                if let Ok(ctx_full) = ensure_no_symlink_components(&canon_root, Path::new(&ctx_rel_str)) {
                    if let Ok(ctx_meta) = fs::symlink_metadata(&ctx_full) {
                        if !ctx_meta.file_type().is_symlink() && ctx_meta.is_file() {
                            let _ = fs::remove_file(&ctx_full);
                        }
                    }
                }
                remove_history_files_for(&canon_root, &ctx_rel_str);
            }
        }
    }
    let _ = crate::specflow::sync_specflow_on_note_delete(&canon_root, &rel_str, is_dir);
    emit_notes_tree_changed(state, project_id, "delete", &rel_str, None);
    Ok(())
}

fn move_entry_in_root(
    root: &Path,
    from_raw: &str,
    to_folder_raw: &str,
) -> Result<NoteTreeEntry, String> {
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let from_rel = sanitize_rel_path(from_raw, false)?;
    let from_str = from_rel.to_string_lossy().replace('\\', "/");
    let from_full = ensure_no_symlink_components(&canon_root, &from_rel)?;
    let from_canon = fs::canonicalize(&from_full)
        .map_err(|_| format!("entry '{}' not found", from_rel.display()))?;
    if !from_canon.starts_with(&canon_root) || from_canon == canon_root {
        return Err("cannot move vault root or outside vault".into());
    }

    let basename = from_canon
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "invalid source file name".to_string())?;

    let trimmed_folder = to_folder_raw.trim().trim_matches('/');
    let (dest_parent, dest_rel_str) = if trimmed_folder.is_empty() {
        (canon_root.clone(), basename.clone())
    } else {
        let folder_rel = sanitize_rel_path(trimmed_folder, false)?;
        let folder_full = ensure_no_symlink_components(&canon_root, &folder_rel)?;
        fs::create_dir_all(&folder_full)
            .map_err(|e| format!("create destination folder: {e}"))?;
        let folder_canon = fs::canonicalize(&folder_full)
            .map_err(|e| format!("resolve destination folder: {e}"))?;
        if !folder_canon.starts_with(&canon_root) {
            return Err("destination folder escapes notes vault".into());
        }
        let f_str = folder_rel.to_string_lossy().replace('\\', "/");
        (folder_canon, format!("{f_str}/{basename}"))
    };

    if from_str == dest_rel_str {
        let kind = if from_canon.is_dir() { "folder" } else { "file" };
        let updated_at = fs::metadata(&from_canon)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(DateTime::<Utc>::from);
        return Ok(NoteTreeEntry {
            name: basename,
            rel_path: dest_rel_str,
            abs_path: from_canon.to_string_lossy().into_owned(),
            kind: kind.into(),
            updated_at,
        });
    }

    let dest_full = dest_parent.join(&basename);
    if from_canon.is_dir() && (dest_parent == from_canon || dest_parent.starts_with(&from_canon)) {
        return Err("cannot move a folder into itself".into());
    }
    if dest_full.exists() {
        return Err(format!(
            "an item named '{}' already exists in destination folder",
            basename
        ));
    }

    // Collect nested files before moving a folder so their version histories migrate too
    let mut nested_before: Vec<NoteTreeEntry> = Vec::new();
    let is_dir = from_canon.is_dir();
    if is_dir {
        scan_notes_recursive(root, &from_canon, 0, &mut nested_before);
    }

    fs::rename(&from_canon, &dest_full).map_err(|e| format!("move entry: {e}"))?;
    let dest_canon = fs::canonicalize(&dest_full).unwrap_or(dest_full);

    // Migrate .history/*.jsonl files (handling both hashed and legacy filenames)
    if is_dir {
        let old_prefix = format!("{from_str}/");
        for item in nested_before {
            if item.kind == "file" {
                if let Some(suffix) = item.rel_path.strip_prefix(&old_prefix) {
                    let new_rel = format!("{dest_rel_str}/{suffix}");
                    rename_history_files_for(root, &item.rel_path, &new_rel);
                }
            }
        }
    } else {
        rename_history_files_for(root, &from_str, &dest_rel_str);
        // If moving a spec/board (not a .context file itself), also move its twin .context file + history.
        if !is_context_path(&from_rel) {
            if let (Ok(old_ctx_rel), Ok(new_ctx_rel)) = (
                context_path_for_spec(&from_str),
                context_path_for_spec(&dest_rel_str),
            ) {
                if old_ctx_rel != new_ctx_rel {
                    if let (Ok(old_ctx_full), Ok(new_ctx_full)) = (
                        ensure_no_symlink_components(&canon_root, Path::new(&old_ctx_rel)),
                        ensure_no_symlink_components(&canon_root, Path::new(&new_ctx_rel)),
                    ) {
                        if old_ctx_full.is_file() && !new_ctx_full.exists() {
                            if let Some(parent) = new_ctx_full.parent() {
                                let _ = fs::create_dir_all(parent);
                            }
                            if fs::rename(&old_ctx_full, &new_ctx_full).is_ok() {
                                rename_history_files_for(root, &old_ctx_rel, &new_ctx_rel);
                            }
                        }
                    }
                }
            }
        }
    }

    // Keep `.specflow/state.json` spec metadata & comment threads aligned across file/folder moves
    let _ = crate::specflow::sync_specflow_on_note_move(&canon_root, &from_str, &dest_rel_str, is_dir);

    let updated_at = fs::metadata(&dest_canon)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from);

    Ok(NoteTreeEntry {
        name: basename,
        rel_path: dest_rel_str,
        abs_path: dest_canon.to_string_lossy().into_owned(),
        kind: if is_dir { "folder" } else { "file" }.into(),
        updated_at,
    })
}

pub fn move_entry(
    state: &AppState,
    req: &MoveNoteEntryRequest,
) -> Result<NoteTreeEntry, String> {
    let root = resolve_notes_root(state, req.project_id.as_deref())?;
    let entry = move_entry_in_root(&root, &req.from_path, &req.to_folder)?;
    emit_notes_tree_changed(
        state,
        req.project_id.as_deref(),
        "move",
        &req.from_path,
        Some(&entry.rel_path),
    );
    Ok(entry)
}

/// Flip a Markdown checklist line matching `needle` (`- [ ]` <-> `- [x]`) directly on disk.
pub fn check_note_item(
    state: &AppState,
    req: &CheckNoteItemRequest,
) -> Result<NoteFileResponse, String> {
    let current = read_note(state, req.project_id.as_deref(), &req.path)?;
    let needle_lower = req.needle.trim().to_lowercase();
    if needle_lower.is_empty() {
        return Err("needle must not be empty".into());
    }
    let mut matched = false;
    let updated_lines: Vec<String> = current
        .content
        .replace("\r\n", "\n")
        .split('\n')
        .map(|line| {
            if !matched && line.to_lowercase().contains(&needle_lower) {
                if req.checked && line.contains("[ ]") {
                    matched = true;
                    return line.replacen("[ ]", "[x]", 1);
                }
                if !req.checked && (line.contains("[x]") || line.contains("[X]")) {
                    matched = true;
                    return line.replacen("[x]", "[ ]", 1).replacen("[X]", "[ ]", 1);
                }
            }
            line.to_string()
        })
        .collect();

    if !matched {
        return Err(format!(
            "no matching checklist item containing '{}' found in {}",
            req.needle, current.rel_path
        ));
    }

    let is_session = req.session_id.is_some() || req.author_label.is_some();
    write_note_with_meta(
        state,
        &WriteNoteRequest {
            project_id: req.project_id.clone(),
            path: current.rel_path,
            content: updated_lines.join("\n"),
            author_kind: Some(if is_session { "session" } else { "user" }.into()),
            author_label: Some(
                req.author_label
                    .clone()
                    .unwrap_or_else(|| if is_session { "Agent Session".into() } else { "You".into() }),
            ),
            session_id: req.session_id.clone(),
            runtime: req.runtime.clone(),
            summary: Some(format!(
                "{}: {}",
                if req.checked { "Checked" } else { "Unchecked" },
                req.needle.trim()
            )),
            base_version: None,
        },
    )
}

// ---- Google Keep Export & Visible Google Drive Sync ----

#[derive(Debug, Default, Deserialize)]
pub struct KeepExportQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeepChecklistItem {
    pub text: String,
    #[serde(rename = "isChecked")]
    pub is_checked: bool,
}

fn parse_markdown_for_keep(rel_path: &str, content: &str) -> (String, String, Vec<KeepChecklistItem>) {
    let mut title: Option<String> = None;
    let mut body_lines: Vec<String> = Vec::new();
    let mut checklist: Vec<KeepChecklistItem> = Vec::new();

    for raw_line in content.replace("\r\n", "\n").lines() {
        let trimmed = raw_line.trim();
        if title.is_none() {
            if let Some(h) = trimmed.strip_prefix("# ") {
                let h_clean = h.trim();
                if !h_clean.is_empty() {
                    title = Some(h_clean.to_string());
                    continue;
                }
            }
        }
        let check_unchecked = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("* [ ] "))
            .or_else(|| (trimmed == "- [ ]" || trimmed == "* [ ]").then_some(""));
        let check_checked = trimmed
            .strip_prefix("- [x] ")
            .or_else(|| trimmed.strip_prefix("- [X] "))
            .or_else(|| trimmed.strip_prefix("* [x] "))
            .or_else(|| trimmed.strip_prefix("* [X] "))
            .or_else(|| {
                (trimmed == "- [x]" || trimmed == "- [X]" || trimmed == "* [x]" || trimmed == "* [X]")
                    .then_some("")
            });

        if let Some(item_text) = check_unchecked {
            checklist.push(KeepChecklistItem {
                text: item_text.trim().to_string(),
                is_checked: false,
            });
        } else if let Some(item_text) = check_checked {
            checklist.push(KeepChecklistItem {
                text: item_text.trim().to_string(),
                is_checked: true,
            });
        } else {
            body_lines.push(raw_line.to_string());
        }
    }

    let final_title = title.unwrap_or_else(|| {
        Path::new(rel_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(rel_path)
            .to_string()
    });
    let body = body_lines.join("\n").trim().to_string();
    (final_title, body, checklist)
}

/// `GET /api/v1/notes/export/keep` — Export project Spec Notepad `.md` files in Google Keep-compatible
/// JSON + Markdown bundle (titles, body, parsed `- [ ]`/`- [x]` checklists, timestamps).
pub async fn api_export_notes_keep(
    State(state): State<AppState>,
    Query(q): Query<KeepExportQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let pid = q
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let project_name = pid
        .and_then(|id| state.store.get_project(id).ok())
        .map(|p| p.name)
        .unwrap_or_else(|| "Global".to_string());

    let is_cloud = state.cloud_vault.is_cloud_notes_mode(&state);
    let tree = if is_cloud {
        state.cloud_vault.list_notes(&state, pid).await
    } else {
        list_notes(&state, pid)
    }
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;

    let filter_path = q
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut keep_notes: Vec<Value> = Vec::new();
    let mut markdown_sections: Vec<String> = Vec::new();

    for entry in tree.entries {
        if entry.kind != "file" {
            continue;
        }
        if !entry.rel_path.to_ascii_lowercase().ends_with(".md") {
            continue;
        }
        if let Some(fp) = filter_path {
            if entry.rel_path != fp && entry.name != fp {
                continue;
            }
        }
        let file_res = if is_cloud {
            state.cloud_vault.read_note(&state, pid, &entry.rel_path).await
        } else {
            read_note(&state, pid, &entry.rel_path)
        };
        let Ok(file) = file_res else {
            continue;
        };
        let (title, body, checklist) = parse_markdown_for_keep(&file.rel_path, &file.content);
        let ts_usec = file
            .updated_at
            .unwrap_or_else(Utc::now)
            .timestamp_micros();

        let mut labels = vec![json!({ "name": "MetroDeck" })];
        if !project_name.is_empty() {
            labels.push(json!({ "name": project_name }));
        }

        keep_notes.push(json!({
            "title": title,
            "textContent": body,
            "listContent": checklist,
            "isTrashed": false,
            "isPinned": false,
            "isArchived": false,
            "color": "DEFAULT",
            "labels": labels,
            "userEditedTimestampUsec": ts_usec,
            "createdTimestampUsec": ts_usec,
            "rel_path": file.rel_path,
            "updated_at": file.updated_at,
            "markdown": file.content,
        }));

        markdown_sections.push(format!("<!-- {} -->\n{}", file.rel_path, file.content));
    }

    Ok(Json(json!({
        "ok": true,
        "format": "google_keep_bundle_v1",
        "exported_at": Utc::now(),
        "project_id": pid,
        "project_name": project_name,
        "note_count": keep_notes.len(),
        "notes": keep_notes,
        "combined_markdown": markdown_sections.join("\n\n---\n\n"),
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct SyncNotesGoogleDriveRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    /// `"both"` (default) | `"push"` | `"pull"`
    #[serde(default)]
    pub direction: Option<String>,
    /// Optional explicit folder name override under `MetroDeck Notes/` (defaults to project name).
    #[serde(default)]
    pub folder_name: Option<String>,
}

fn drive_encode_rel_path(rel_path: &str) -> String {
    rel_path.replace('/', "__")
}

fn drive_decode_rel_path(name: &str) -> String {
    name.replace("__", "/")
}

fn drive_query_escape(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('\'', "\\'")
}

fn url_encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn is_drive_scope_error(status: reqwest::StatusCode, body: &str) -> bool {
    status == reqwest::StatusCode::FORBIDDEN
        && (body.contains("insufficientPermissions")
            || body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT")
            || body.contains("Insufficient Permission")
            || body.contains("scope"))
}

async fn drive_find_or_create_folder(
    client: &reqwest::Client,
    token: &str,
    folder_name: &str,
    parent_id: Option<&str>,
) -> Result<String, (reqwest::StatusCode, String)> {
    let escaped = drive_query_escape(folder_name);
    let q = if let Some(pid) = parent_id {
        let valid_pid = crate::net_security::validate_url_path_segment("drive_parent_id", pid)
            .map_err(|e| (reqwest::StatusCode::BAD_GATEWAY, e))?;
        format!(
            "mimeType='application/vnd.google-apps.folder' and name='{escaped}' and '{valid_pid}' in parents and trashed=false"
        )
    } else {
        format!(
            "mimeType='application/vnd.google-apps.folder' and name='{escaped}' and 'root' in parents and trashed=false"
        )
    };
    let list_url = format!(
        "https://www.googleapis.com/drive/v3/files?q={}&fields=files(id,name)&pageSize=5",
        url_encode_query_component(&q)
    );
    let resp = client
        .get(&list_url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| (reqwest::StatusCode::BAD_GATEWAY, e.to_string()))?;
    let status = resp.status();
    let bytes = crate::net_security::read_bounded_response_bytes(resp, MAX_DRIVE_NOTE_RESPONSE_BYTES)
        .await
        .map_err(|e| (reqwest::StatusCode::BAD_GATEWAY, e))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if !status.is_success() {
        return Err((status, text));
    }
    if let Ok(val) = serde_json::from_str::<Value>(&text) {
        if let Some(id) = val
            .get("files")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|f| f.get("id"))
            .and_then(|v| v.as_str())
        {
            let valid_id = crate::net_security::validate_url_path_segment("drive_folder_id", id)
                .map_err(|e| (reqwest::StatusCode::BAD_GATEWAY, e))?;
            return Ok(valid_id.to_string());
        }
    }

    let mut meta = json!({
        "name": folder_name,
        "mimeType": "application/vnd.google-apps.folder",
    });
    if let Some(pid) = parent_id {
        meta["parents"] = json!([pid]);
    }
    let create_resp = client
        .post("https://www.googleapis.com/drive/v3/files?fields=id")
        .bearer_auth(token)
        .json(&meta)
        .send()
        .await
        .map_err(|e| (reqwest::StatusCode::BAD_GATEWAY, e.to_string()))?;
    let c_status = create_resp.status();
    let c_bytes = crate::net_security::read_bounded_response_bytes(create_resp, MAX_DRIVE_NOTE_RESPONSE_BYTES)
        .await
        .map_err(|e| (reqwest::StatusCode::BAD_GATEWAY, e))?;
    let c_text = String::from_utf8_lossy(&c_bytes).into_owned();
    if !c_status.is_success() {
        return Err((c_status, c_text));
    }
    let raw_id = serde_json::from_str::<Value>(&c_text)
        .ok()
        .and_then(|v| v.get("id").and_then(|s| s.as_str()).map(String::from))
        .ok_or_else(|| {
            (
                reqwest::StatusCode::BAD_GATEWAY,
                "Google Drive did not return a folder id".to_string(),
            )
        })?;
    let valid_id = crate::net_security::validate_url_path_segment("drive_folder_id", &raw_id)
        .map_err(|e| (reqwest::StatusCode::BAD_GATEWAY, e))?;
    Ok(valid_id.to_string())
}

/// `POST /api/v1/notes/sync/google-drive` — Sync project `.md` spec notepads to/from visible
/// Google Drive folder `MetroDeck Notes/<project>` (gracefully hinting re-auth if `drive.file`
/// scope is not granted yet while preserving `appDataFolder` backup sync).
pub async fn api_sync_notes_google_drive(
    State(state): State<AppState>,
    Json(req): Json<SyncNotesGoogleDriveRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let pid = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let project_name = req
        .folder_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            pid.and_then(|id| state.store.get_project(id).ok())
                .map(|p| p.name)
        })
        .unwrap_or_else(|| "Global".to_string());

    let direction = req
        .direction
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "both".to_string());
    let do_push = direction == "both" || direction == "push";
    let do_pull = direction == "both" || direction == "pull";
    if !do_push && !do_pull {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "direction must be 'both', 'push', or 'pull'" })),
        ));
    }

    let Some(mut token) = crate::account_sync::load_fresh_google_drive_token(&state, false).await
    else {
        return Ok(Json(json!({
            "ok": false,
            "needs_reauth": true,
            "required_scope": "https://www.googleapis.com/auth/drive.file",
            "error": "No Google OAuth token found. Sign in with Google in Settings -> Account Sync (with drive.file permission) to sync notes to Google Drive.",
        })));
    };

    let client =
        crate::net_security::build_remote_http_client(std::time::Duration::from_secs(20)).map_err(
            |e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": format!("http client: {e}") })),
                )
            },
        )?;

    // Ensure root folder "MetroDeck Notes", retrying once with a refreshed token on 401.
    let root_folder_res =
        match drive_find_or_create_folder(&client, &token, "MetroDeck Notes", None).await {
            Err((reqwest::StatusCode::UNAUTHORIZED, _)) => {
                if let Some(refreshed) =
                    crate::account_sync::load_fresh_google_drive_token(&state, true).await
                {
                    token = refreshed;
                    drive_find_or_create_folder(&client, &token, "MetroDeck Notes", None).await
                } else {
                    Err((
                        reqwest::StatusCode::UNAUTHORIZED,
                        "Google OAuth token expired and could not be refreshed".to_string(),
                    ))
                }
            }
            other => other,
        };

    let root_folder_id = match root_folder_res {
        Ok(fid) => fid,
        Err((status, body)) if is_drive_scope_error(status, &body) => {
            return Ok(Json(json!({
                "ok": false,
                "needs_reauth": true,
                "required_scope": "https://www.googleapis.com/auth/drive.file",
                "error": "Your connected Google token does not include the visible Google Drive (`drive.file`) scope yet. Re-authorize Google in Settings -> Account Sync to enable visible `MetroDeck Notes/` sync (your hidden appDataFolder backup sync remains intact).",
                "detail": body,
            })));
        }
        Err((status, body)) => {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                crate::account_sync::invalidate_google_drive_vault_token(
                    &state,
                    "Google Drive Notes sync returned HTTP 401 Unauthorized after token refresh",
                );
            }
            return Ok(Json(json!({
                "ok": false,
                "needs_reauth": status == reqwest::StatusCode::UNAUTHORIZED,
                "session_expired": status == reqwest::StatusCode::UNAUTHORIZED,
                "error": format!("Google Drive folder lookup failed (HTTP {}): {}", status.as_u16(), body.trim()),
            })));
        }
    };

    let project_folder_id = match drive_find_or_create_folder(
        &client,
        &token,
        &project_name,
        Some(&root_folder_id),
    )
    .await
    {
        Ok(fid) => fid,
        Err((status, body)) if is_drive_scope_error(status, &body) => {
            return Ok(Json(json!({
                "ok": false,
                "needs_reauth": true,
                "required_scope": "https://www.googleapis.com/auth/drive.file",
                "error": "Google Drive denied creating the project notes folder due to missing `drive.file` scope. Re-authorize Google in Settings -> Account Sync.",
                "detail": body,
            })));
        }
        Err((status, body)) => {
            return Ok(Json(json!({
                "ok": false,
                "error": format!("Google Drive project folder failed (HTTP {}): {}", status.as_u16(), body.trim()),
            })));
        }
    };

    // List remote `.md` files in `MetroDeck Notes/<project_name>`.
    let list_q = format!("'{project_folder_id}' in parents and trashed=false");
    let list_url = format!(
        "https://www.googleapis.com/drive/v3/files?q={}&fields=files(id,name,modifiedTime,webViewLink)&pageSize=200",
        url_encode_query_component(&list_q)
    );
    let list_resp = client
        .get(&list_url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("list Google Drive notes: {e}") })),
            )
        })?;
    let list_bytes =
        crate::net_security::read_bounded_response_bytes(list_resp, MAX_DRIVE_NOTE_RESPONSE_BYTES)
            .await
            .map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": format!("read Google Drive listing: {e}") })),
                )
            })?;
    let list_val: Value = serde_json::from_slice(&list_bytes).unwrap_or_else(|_| json!({}));
    let mut remote_files: BTreeMap<String, (String, Option<DateTime<Utc>>, Option<String>)> =
        BTreeMap::new();
    if let Some(arr) = list_val.get("files").and_then(|v| v.as_array()) {
        for f in arr {
            if let (Some(fid), Some(name)) = (
                f.get("id").and_then(|v| v.as_str()),
                f.get("name").and_then(|v| v.as_str()),
            ) {
                let Ok(valid_fid) =
                    crate::net_security::validate_url_path_segment("drive_file_id", fid)
                else {
                    continue;
                };
                if name.to_ascii_lowercase().ends_with(".md") {
                    let mtime = f
                        .get("modifiedTime")
                        .and_then(|v| v.as_str())
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.with_timezone(&Utc));
                    let link = f
                        .get("webViewLink")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    remote_files.insert(name.to_string(), (valid_fid.to_string(), mtime, link));
                }
            }
        }
    }

    let is_cloud = state.cloud_vault.is_cloud_notes_mode(&state);
    let local_tree = if is_cloud {
        state.cloud_vault.list_notes(&state, pid).await
    } else {
        list_notes(&state, pid)
    }
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let mut local_map: BTreeMap<String, NoteFileResponse> = BTreeMap::new();
    for entry in local_tree.entries {
        if entry.kind == "file" && entry.rel_path.to_ascii_lowercase().ends_with(".md") {
            let note_res = if is_cloud {
                state.cloud_vault.read_note(&state, pid, &entry.rel_path).await
            } else {
                read_note(&state, pid, &entry.rel_path)
            };
            if let Ok(note) = note_res {
                let drive_name = drive_encode_rel_path(&note.rel_path);
                local_map.insert(drive_name, note);
            }
        }
    }

    let mut pushed: Vec<String> = Vec::new();
    let mut pulled: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    if do_push {
        for (drive_name, note) in &local_map {
            let remote = remote_files.get(drive_name);
            let should_push = match remote {
                None => true,
                Some((_, Some(r_mtime), _)) => {
                    if direction == "push" {
                        true
                    } else {
                        note.updated_at
                            .map(|l_mtime| l_mtime > *r_mtime + chrono::Duration::seconds(2))
                            .unwrap_or(false)
                    }
                }
                Some((_, None, _)) => true,
            };
            if !should_push {
                continue;
            }
            if let Err(secret_err) = crate::storage_sync::scan_for_secrets(&note.content) {
                errors.push(format!("push '{}' blocked: {secret_err}", note.rel_path));
                continue;
            }
            if let Some((fid, _, _)) = remote {
                let Ok(valid_fid) =
                    crate::net_security::validate_url_path_segment("drive_file_id", fid)
                else {
                    errors.push(format!("push '{}' skipped: invalid Drive file id", note.rel_path));
                    continue;
                };
                let url = format!(
                    "https://www.googleapis.com/upload/drive/v3/files/{valid_fid}?uploadType=media"
                );
                match client
                    .patch(&url)
                    .bearer_auth(&token)
                    .header("Content-Type", "text/markdown; charset=UTF-8")
                    .body(note.content.clone())
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => pushed.push(note.rel_path.clone()),
                    Ok(r) => errors.push(format!(
                        "push '{}' failed (HTTP {})",
                        note.rel_path,
                        r.status().as_u16()
                    )),
                    Err(e) => errors.push(format!("push '{}' failed: {e}", note.rel_path)),
                }
            } else {
                let boundary = format!("ae_notes_drive_boundary_{}", Uuid::new_v4().simple());
                let meta_json = json!({
                    "name": drive_name,
                    "parents": [project_folder_id],
                    "mimeType": "text/markdown",
                })
                .to_string();
                let multipart_body = format!(
                    "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta_json}\r\n--{boundary}\r\nContent-Type: text/markdown; charset=UTF-8\r\n\r\n{}\r\n--{boundary}--",
                    note.content
                );
                match client
                    .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,webViewLink")
                    .bearer_auth(&token)
                    .header(
                        "Content-Type",
                        format!("multipart/related; boundary={boundary}"),
                    )
                    .body(multipart_body)
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => pushed.push(note.rel_path.clone()),
                    Ok(r) => errors.push(format!(
                        "create '{}' failed (HTTP {})",
                        note.rel_path,
                        r.status().as_u16()
                    )),
                    Err(e) => errors.push(format!("create '{}' failed: {e}", note.rel_path)),
                }
            }
        }
    }

    if do_pull {
        for (drive_name, (fid, r_mtime, _)) in &remote_files {
            let local = local_map.get(drive_name);
            let should_pull = match local {
                None => true,
                Some(note) => {
                    if direction == "pull" {
                        true
                    } else {
                        match (r_mtime, note.updated_at) {
                            (Some(rt), Some(lt)) => *rt > lt + chrono::Duration::seconds(2),
                            (Some(_), None) => true,
                            _ => false,
                        }
                    }
                }
            };
            if !should_pull {
                if !pushed.iter().any(|p| drive_encode_rel_path(p) == *drive_name) {
                    skipped.push(drive_decode_rel_path(drive_name));
                }
                continue;
            }
            let Ok(valid_fid) =
                crate::net_security::validate_url_path_segment("drive_file_id", fid)
            else {
                errors.push(format!("download '{}' skipped: invalid Drive file id", drive_name));
                continue;
            };
            let dl_url = format!("https://www.googleapis.com/drive/v3/files/{valid_fid}?alt=media");
            match client.get(&dl_url).bearer_auth(&token).send().await {
                Ok(r) if r.status().is_success() => {
                    if let Ok(bytes) = crate::net_security::read_bounded_response_bytes(
                        r,
                        MAX_DRIVE_NOTE_RESPONSE_BYTES,
                    )
                    .await
                    {
                        let content = String::from_utf8_lossy(&bytes).into_owned();
                        let rel = drive_decode_rel_path(drive_name);
                        let write_req = WriteNoteRequest {
                            project_id: pid.map(String::from),
                            path: rel.clone(),
                            content,
                            author_kind: Some("external".into()),
                            author_label: Some("Google Drive".into()),
                            session_id: None,
                            runtime: None,
                            summary: Some("Synced from Google Drive".into()),
                            base_version: None,
                        };
                        let write_res = if is_cloud {
                            state
                                .cloud_vault
                                .write_note_checked(&state, &write_req)
                                .await
                                .map_err(NoteWriteError::into_string)
                        } else {
                            write_note_with_meta(&state, &write_req)
                        };
                        match write_res {
                            Ok(saved) => pulled.push(saved.rel_path),
                            Err(e) => errors.push(format!("write pulled '{rel}': {e}")),
                        }
                    }
                }
                Ok(r) => errors.push(format!(
                    "download '{}' failed (HTTP {})",
                    drive_name,
                    r.status().as_u16()
                )),
                Err(e) => errors.push(format!("download '{}' failed: {e}", drive_name)),
            }
        }
    }

    Ok(Json(json!({
        "ok": errors.is_empty(),
        "project_id": pid,
        "project_name": project_name,
        "direction": direction,
        "folder_path": format!("MetroDeck Notes/{project_name}"),
        "folder_id": project_folder_id,
        "folder_url": format!("https://drive.google.com/drive/folders/{project_folder_id}"),
        "pushed": pushed,
        "pulled": pulled,
        "skipped": skipped,
        "errors": errors,
        "synced_at": Utc::now(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_writes_are_rejected_so_concurrent_edits_are_never_silently_lost() {
        // No base_version: legacy callers keep working (last write wins).
        assert!(check_base_version("Spec.md", 7, None).is_ok());
        // Composed from the current version: safe to apply.
        assert!(check_base_version("Spec.md", 7, Some(7)).is_ok());

        // Composed from an older version — someone edited in between. This is the case that
        // destroyed the user's bullets: an agent read v2, thought, then wrote over v3.
        let err = check_base_version("Bug Fixes.md", 3, Some(2)).unwrap_err();
        assert!(err.contains("conflict"), "err was: {err}");
        assert!(err.contains("version 3") || err.contains("at version 3"), "err was: {err}");
        assert!(err.contains("Re-read"), "error must tell the caller what to do: {err}");

        // A base ahead of current is equally wrong and must not be waved through.
        assert!(check_base_version("Spec.md", 3, Some(5)).is_err());
    }

    #[test]
    fn computes_clean_line_diff_for_checkbox_flip() {
        let old = "# Spec\n- [ ] test\n- [ ] deploy";
        let new = "# Spec\n- [x] test\n- [ ] deploy";
        let (diff, added, removed) = compute_line_diff(old, new);
        assert_eq!(added, 1);
        assert_eq!(removed, 1);
        assert!(diff.iter().any(|l| l.kind == "del" && l.text == "- [ ] test"));
        assert!(diff.iter().any(|l| l.kind == "add" && l.text == "- [x] test"));
        assert_eq!(summarize_change(&diff, added, removed), "Checked: test");
    }

    #[test]
    fn preserves_board_json_paths_without_appending_md() {
        assert_eq!(
            sanitize_rel_path("architecture.board.json", true).unwrap(),
            PathBuf::from("architecture.board.json")
        );
        assert_eq!(
            sanitize_rel_path("design/flow.BOARD.JSON", true).unwrap(),
            PathBuf::from("design/flow.BOARD.JSON")
        );
        assert_eq!(
            sanitize_rel_path("notes/spec", true).unwrap(),
            PathBuf::from("notes/spec.md")
        );
        assert_eq!(
            sanitize_rel_path("notes/spec.md", true).unwrap(),
            PathBuf::from("notes/spec.md")
        );
    }

    #[test]
    fn scan_notes_recursive_includes_board_json_and_md_files() {
        let tmp = std::env::temp_dir().join(format!("ae_notes_board_test_{}", Uuid::now_v7()));
        fs::create_dir_all(tmp.join("flows")).unwrap();
        fs::write(tmp.join("Scratchpad.md"), "# hi").unwrap();
        fs::write(tmp.join("system.board.json"), r#"{"version":1,"nodes":[]}"#).unwrap();
        fs::write(tmp.join("flows/auth.board.json"), r#"{"version":1,"nodes":[]}"#).unwrap();
        fs::write(tmp.join("pitch.deck.json"), r#"{"version":1,"slides":[]}"#).unwrap();
        fs::write(tmp.join("flows/q3.deck.json"), r#"{"version":1,"slides":[]}"#).unwrap();
        fs::write(tmp.join("ignored.json"), "{}").unwrap();

        let mut entries = Vec::new();
        scan_notes_recursive(&tmp, &tmp, 0, &mut entries);
        let rels: Vec<&str> = entries.iter().map(|e| e.rel_path.as_str()).collect();
        assert!(rels.contains(&"Scratchpad.md"));
        assert!(rels.contains(&"system.board.json"));
        assert!(rels.contains(&"flows/auth.board.json"));
        assert!(rels.contains(&"pitch.deck.json"));
        assert!(rels.contains(&"flows/q3.deck.json"));
        assert!(!rels.contains(&"ignored.json"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn moves_note_and_folder_safely_within_vault() {
        let tmp = std::env::temp_dir().join(format!("ae_notes_move_test_{}", Uuid::now_v7()));
        fs::create_dir_all(tmp.join("specs")).unwrap();
        fs::create_dir_all(tmp.join("archive")).unwrap();
        fs::write(tmp.join("Scratchpad.md"), "# hello").unwrap();
        let root = fs::canonicalize(&tmp).unwrap();

        let moved = move_entry_in_root(&root, "Scratchpad.md", "specs").unwrap();
        assert_eq!(moved.rel_path, "specs/Scratchpad.md");
        assert!(root.join("specs/Scratchpad.md").is_file());
        assert!(!root.join("Scratchpad.md").exists());

        // Prevent moving a folder into itself
        assert!(move_entry_in_root(&root, "specs", "specs").is_err());

        // Move folder into archive
        let moved_dir = move_entry_in_root(&root, "specs", "archive").unwrap();
        assert_eq!(moved_dir.rel_path, "archive/specs");
        assert!(root.join("archive/specs/Scratchpad.md").is_file());

        // Move note back to vault root
        let back = move_entry_in_root(&root, "archive/specs/Scratchpad.md", "").unwrap();
        assert_eq!(back.rel_path, "Scratchpad.md");
        assert!(root.join("Scratchpad.md").is_file());

        // SRV-R2-H3: Symlink components inside notes vault must be blocked before write/mkdir/move
        #[cfg(unix)]
        {
            let outside_dir = std::env::temp_dir().join(format!("ae_notes_outside_{}", Uuid::now_v7()));
            fs::create_dir_all(&outside_dir).unwrap();
            std::os::unix::fs::symlink(&outside_dir, root.join("escape_link")).unwrap();
            assert!(ensure_no_symlink_components(&root, Path::new("escape_link/pwn.md")).is_err());
            assert!(move_entry_in_root(&root, "Scratchpad.md", "escape_link").is_err());
            let _ = fs::remove_dir_all(&outside_dir);
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn twin_context_path_derivation_move_and_delete_stay_paired() {
        assert_eq!(context_path_for_spec("Auth.md").unwrap(), "Auth.context");
        assert_eq!(
            context_path_for_spec("Backend/Auth.md").unwrap(),
            "Backend/Auth.context"
        );
        assert_eq!(
            context_path_for_spec("Arch/Flow.board.json").unwrap(),
            "Arch/Flow.context"
        );
        assert_eq!(
            context_path_for_spec("Reviews/Q3.deck.json").unwrap(),
            "Reviews/Q3.context"
        );
        assert_eq!(
            context_path_for_spec("Auth.context").unwrap(),
            "Auth.context"
        );
        assert_eq!(
            sanitize_rel_path("Backend/Auth.context", true).unwrap(),
            PathBuf::from("Backend/Auth.context")
        );

        let tmp = std::env::temp_dir().join(format!("ae_notes_ctx_test_{}", Uuid::now_v7()));
        fs::create_dir_all(tmp.join("specs")).unwrap();
        fs::write(tmp.join("Auth.md"), "# Auth Spec\n- [ ] Token refresh").unwrap();
        fs::write(tmp.join("Auth.context"), "## Exploration\nFound auth.rs").unwrap();
        let root = fs::canonicalize(&tmp).unwrap();

        // Moving Auth.md automatically moves its twin Auth.context
        let moved = move_entry_in_root(&root, "Auth.md", "specs").unwrap();
        assert_eq!(moved.rel_path, "specs/Auth.md");
        assert!(root.join("specs/Auth.md").is_file());
        assert!(root.join("specs/Auth.context").is_file());
        assert!(!root.join("Auth.context").exists());

        // Scan includes .context files
        let mut entries = Vec::new();
        scan_notes_recursive(&root, &root, 0, &mut entries);
        assert!(entries.iter().any(|e| e.rel_path == "specs/Auth.context"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn summarizes_canvas_board_deltas_semantically() {
        let empty = r#"{"version":1,"viewport":{"x":0,"y":0,"zoom":1},"nodes":[],"connectors":[],"strokes":[]}"#;
        let with_nodes = r#"{"version":1,"viewport":{"x":0,"y":0,"zoom":1},"nodes":[{"id":"n1","type":"sticky","x":10,"y":20,"w":200,"h":160,"text":"API","color":"amber"},{"id":"n2","type":"shape","x":300,"y":20,"w":180,"h":90,"text":"DB","color":"sky"}],"connectors":[{"id":"c1","fromId":"n1","toId":"n2"}],"strokes":[]}"#;
        let edited = r#"{"version":1,"viewport":{"x":0,"y":0,"zoom":1},"nodes":[{"id":"n1","type":"sticky","x":50,"y":20,"w":200,"h":160,"text":"API v2","color":"amber"}],"connectors":[],"strokes":[{"id":"s1","color":"sky","width":4,"points":[[0,0],[10,10]]}]}"#;

        assert_eq!(
            summarize_board_change("", with_nodes).as_deref(),
            Some("Canvas (2 nodes, 1 connector)")
        );
        assert_eq!(
            summarize_board_change(empty, with_nodes).as_deref(),
            Some("+2 nodes, +1 connector")
        );
        assert_eq!(
            summarize_board_change(with_nodes, edited).as_deref(),
            Some("-1 node, edited 1 node, -1 connector, +1 stroke")
        );
    }

    #[test]
    fn notes_blocks_specflow_path_and_keeps_monotonic_version_past_80() {
        assert!(sanitize_rel_path(".specflow/state.json", false).is_err());
        assert!(sanitize_rel_path(".specflow", false).is_err());
        assert!(sanitize_rel_path(".history/foo.jsonl", false).is_err());

        let tmp = std::env::temp_dir().join(format!("ae_notes_v80_test_{}", Uuid::now_v7()));
        fs::create_dir_all(&tmp).unwrap();
        let root = fs::canonicalize(&tmp).unwrap();
        let mut last_ver = 0usize;
        for i in 1..=85 {
            let versions = record_version(
                &root,
                "LongSpec.md",
                &format!("revision {i}"),
                "session",
                "agent",
                None,
                None,
                None,
                false,
            );
            let cur = current_note_version(&versions);
            assert!(cur > last_ver, "version must keep incrementing past 80 (got {cur} <= {last_ver})");
            last_ver = cur;
        }
        assert_eq!(last_ver, 85);
        assert_eq!(load_versions(&root, "LongSpec.md").len(), MAX_VERSIONS_PER_NOTE);
        assert!(check_base_version("LongSpec.md", last_ver, Some(84)).is_err());
        assert!(check_base_version("LongSpec.md", last_ver, Some(85)).is_ok());

        #[cfg(unix)]
        {
            let outside = std::env::temp_dir().join(format!("ae_notes_hist_out_{}", Uuid::now_v7()));
            fs::create_dir_all(&outside).unwrap();
            let sym_root = tmp.join("sym_vault");
            fs::create_dir_all(&sym_root).unwrap();
            std::os::unix::fs::symlink(&outside, sym_root.join(".history")).unwrap();
            assert!(history_file_for(&sym_root, "Spec.md").is_err());
            let _ = fs::remove_dir_all(&outside);
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn history_filenames_do_not_collide_and_legacy_fallback_reads() {
        let tmp = std::env::temp_dir().join(format!("ae_notes_hist_hash_{}", Uuid::now_v7()));
        fs::create_dir_all(&tmp).unwrap();
        let root = fs::canonicalize(&tmp).unwrap();

        let p_slash = history_file_for(&root, "a/b.md").unwrap();
        let p_under = history_file_for(&root, "a_b.md").unwrap();
        assert_ne!(p_slash, p_under, "a/b.md and a_b.md must not share a history file");

        record_version(&root, "a/b.md", "from slash", "user", "You", None, None, None, false);
        record_version(&root, "a_b.md", "from underscore", "user", "You", None, None, None, false);
        assert_eq!(load_versions(&root, "a/b.md").last().unwrap().content, "from slash");
        assert_eq!(load_versions(&root, "a_b.md").last().unwrap().content, "from underscore");

        // Legacy `{safe_key}.jsonl` file is still readable transparently
        let legacy_path = root.join(".history").join("legacy_note.md.jsonl");
        let legacy_ver = StoredVersion {
            version: 1,
            version_id: "v_legacy0001".into(),
            rel_path: "legacy/note.md".into(),
            created_at: Utc::now(),
            author_kind: "user".into(),
            author_label: "You".into(),
            session_id: None,
            runtime: None,
            summary: "Legacy".into(),
            added_lines: 1,
            removed_lines: 0,
            content: "legacy body".into(),
        };
        fs::write(&legacy_path, format!("{}\n", serde_json::to_string(&legacy_ver).unwrap())).unwrap();
        let loaded = load_versions(&root, "legacy/note.md");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].content, "legacy body");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn write_note_checked_detects_stale_base_version_and_move_delete_sync_specflow() {
        let tmp = std::env::temp_dir().join(format!("ae_notes_occ_sf_{}", Uuid::now_v7()));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let v1 = write_note_with_meta_checked(
            &state,
            &WriteNoteRequest {
                project_id: None,
                path: "Spec.md".into(),
                content: "# Spec\n- [ ] Task A".into(),
                author_kind: Some("user".into()),
                author_label: Some("You".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: None,
            },
        )
        .unwrap();
        assert_eq!(v1.version_count, 1);

        let v2 = write_note_with_meta_checked(
            &state,
            &WriteNoteRequest {
                project_id: None,
                path: "Spec.md".into(),
                content: "# Spec\n- [x] Task A".into(),
                author_kind: Some("session".into()),
                author_label: Some("agent-1".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: Some(1),
            },
        )
        .unwrap();
        assert_eq!(v2.version_count, 2);

        // Stale base_version=1 must return NoteWriteError::Conflict with latest content & version=2
        let err = write_note_with_meta_checked(
            &state,
            &WriteNoteRequest {
                project_id: None,
                path: "Spec.md".into(),
                content: "# Spec\n- [ ] Task A\n- [ ] Task B".into(),
                author_kind: Some("user".into()),
                author_label: Some("Mobile".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: Some(1),
            },
        )
        .unwrap_err();
        match err {
            NoteWriteError::Conflict {
                current_version,
                current_content,
                ..
            } => {
                assert_eq!(current_version, 2);
                assert_eq!(current_content, "# Spec\n- [x] Task A");
            }
            NoteWriteError::Other(msg) => panic!("expected Conflict, got Other({msg})"),
        }

        // Attach SpecFlow metadata to Spec.md, then move it into archive/ and verify state.json follows
        let mut sf = crate::specflow::SpecFlowState::default();
        let mut meta = crate::specflow::SpecFlowSpecMeta::default();
        meta.status = "ready_review".into();
        sf.specs.insert("Spec.md".into(), meta);
        crate::specflow::save_specflow_state(&state, None, sf).unwrap();

        create_folder(&state, None, "archive").unwrap();
        let moved = move_entry(
            &state,
            &MoveNoteEntryRequest {
                project_id: None,
                from_path: "Spec.md".into(),
                to_folder: "archive".into(),
            },
        )
        .unwrap();
        assert_eq!(moved.rel_path, "archive/Spec.md");
        let (_, sf_after_move) = crate::specflow::load_specflow_state(&state, None).unwrap();
        assert!(!sf_after_move.specs.contains_key("Spec.md"));
        assert_eq!(
            sf_after_move.specs.get("archive/Spec.md").map(|m| m.status.as_str()),
            Some("ready_review")
        );

        // Deleting archive/Spec.md removes its entry from SpecFlow state as well
        delete_entry(&state, None, "archive/Spec.md").unwrap();
        let (_, sf_after_del) = crate::specflow::load_specflow_state(&state, None).unwrap();
        assert!(!sf_after_del.specs.contains_key("archive/Spec.md"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sanitize_rel_path_blocks_backslash_and_dotfile_bypass() {
        for bad in [
            r".specflow\state.json",
            r"..\..\escape.md",
            r"folder\sub.md",
            r"dir\.history\foo.jsonl",
            ".env",
            ".hidden/secret.md",
            "ok/.hidden.md",
        ] {
            assert!(
                sanitize_rel_path(bad, true).is_err(),
                "sanitize_rel_path(require_md=true) must reject '{bad}'"
            );
            assert!(
                sanitize_rel_path(bad, false).is_err(),
                "sanitize_rel_path(require_md=false) must reject '{bad}'"
            );
        }
    }

    #[tokio::test]
    async fn api_export_notes_keep_uses_cloud_vault_without_touching_disk() {
        use std::sync::Arc;
        use async_trait::async_trait;
        use metrodeck_protocol::{SetupSyncBundle, StorageBackendConfig, StorageBackendKind};

        struct EmptyMockProvider;
        #[async_trait]
        impl crate::cloud_vault::CloudVaultProvider for EmptyMockProvider {
            fn provider_id(&self) -> &'static str { "mock_keep" }
            fn display_name(&self) -> &'static str { "Mock Keep" }
            async fn is_configured(&self, _state: &AppState) -> bool { true }
            async fn stat_remote_revision(&self, _state: &AppState) -> Result<Option<String>, String> {
                Ok(None)
            }
            async fn pull_bundle(&self, _state: &AppState) -> Result<Option<(SetupSyncBundle, String)>, String> {
                Ok(None)
            }
            async fn push_bundle(&self, _state: &AppState, _bundle: &SetupSyncBundle) -> Result<String, String> {
                Ok("rev-1".into())
            }
        }

        let tmp = std::env::temp_dir().join(format!("ae_notes_keep_cloud_{}", Uuid::now_v7()));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let mut scfg = StorageBackendConfig::default();
        scfg.backend = StorageBackendKind::CloudVault;
        scfg.cloud_provider = Some("mock_keep".into());
        state
            .store
            .set_system_setting("storage_backend_config", &scfg)
            .unwrap();
        state
            .cloud_vault
            .set_override_provider(Some(Arc::new(EmptyMockProvider)));

        state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: None,
                    path: "CloudOnly.md".into(),
                    content: "# Cloud Keep\n- [ ] Zero disk".into(),
                    author_kind: Some("user".into()),
                    author_label: Some("You".into()),
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: None,
                },
            )
            .await
            .unwrap();

        let Json(resp) = api_export_notes_keep(
            State(state.clone()),
            Query(KeepExportQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["note_count"], 1);
        assert_eq!(resp["notes"][0]["title"], "Cloud Keep");
        assert!(
            !crate::cloud_vault::dir_has_any_files(&tmp.join("notes")),
            "Keep export in cloud mode must not create files in daemon disk notes dir"
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}

//! Read-only Project Workspace Inspector & Navigable Subfolder / Sub-Repo Explorer.
//!
//! Strictly sandboxed to the resolved canonical local root directory of a Project so
//! path-traversal (`..`) or symlink escapes outside the project folder are impossible.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use metrodeck_protocol::{Project, ProjectResourceKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::state::AppState;

const SKIP_SCAN_DIRS: &[&str] = &[
    ".git",
    ".bare",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".turbo",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".idea",
];

const MAX_REPO_SCAN_DEPTH: usize = 3;
const MAX_ENTRIES: usize = 400;
const MAX_CODE_FILES: usize = 6000;
const MAX_CODE_SCAN_DEPTH: usize = 12;
const MAX_README_BYTES: usize = 24 * 1024;
const MAX_README_READ_CAP_BYTES: usize = 512 * 1024;
const MAX_FILE_PREVIEW_BYTES: usize = 128 * 1024;
const MAX_CODE_DIFF_BYTES: usize = 256 * 1024;
const MAX_UNTRACKED_COUNT_BYTES: u64 = 512 * 1024;
const MAX_GIT_META_READ_BYTES: u64 = 64 * 1024;
const MAX_GIT_STDOUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_GIT_STDERR_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreadcrumbItem {
    pub name: String,
    pub rel_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredRepo {
    pub name: String,
    pub rel_path: String,
    pub abs_path: String,
    pub is_worktree: bool,
    pub is_bare_container: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub rel_path: String,
    /// `"dir" | "file" | "symlink"`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub is_git_repo: bool,
    pub is_worktree: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilePreviewResponse {
    pub name: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub is_binary: bool,
    pub truncated: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectWorkspaceInfo {
    pub project_id: String,
    pub project_name: String,
    pub is_local: bool,
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_seed: Option<String>,
    pub current_subpath: String,
    pub breadcrumbs: Vec<BreadcrumbItem>,
    pub repos: Vec<DiscoveredRepo>,
    pub entries: Vec<FsEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<FilePreviewResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeRepoSummary {
    pub id: String,
    pub name: String,
    pub abs_path: String,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub dirty_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeFileItem {
    pub rel_path: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TouchedCodeFile {
    pub rel_path: String,
    /// `"M" | "A" | "D" | "R" | "U"`
    pub status: String,
    pub staged: bool,
    pub unstaged: bool,
    pub insertions: usize,
    pub deletions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_subject: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectCodeOverview {
    pub project_id: String,
    pub project_name: String,
    pub repos: Vec<CodeRepoSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_repo_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_repo_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_repo_path: Option<String>,
    pub working_changes: Vec<TouchedCodeFile>,
    pub recent_changes: Vec<TouchedCodeFile>,
    pub files: Vec<CodeFileItem>,
    pub total_files: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeFileDiffResponse {
    pub repo_id: String,
    pub rel_path: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub diff: String,
    pub truncated: bool,
}

fn looks_like_remote_url(raw: &str) -> bool {
    let s = raw.trim();
    s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("ssh://")
        || s.starts_with("git@")
        || s.starts_with("git://")
}

fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if trimmed == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(trimmed)
}

/// Security (APP-R7-H3): Validate that a raw local workspace path is not a remote URL and
/// passes `validate_workspace_seed` (both before and after tilde expansion).
fn validate_local_workspace_path(state: &AppState, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || looks_like_remote_url(trimmed) {
        return None;
    }
    crate::routes::api::validate_workspace_seed(state, trimmed).ok()?;
    let expanded = expand_tilde(trimmed);
    crate::routes::api::validate_workspace_seed(state, &expanded.to_string_lossy()).ok()?;
    Some(expanded)
}

/// Resolve the local root folder for a Project (returns `(is_local, Option<PathBuf>)`),
/// refusing sensitive system/home directories even if present in synced project metadata.
pub fn resolve_project_local_root(project: &Project) -> (bool, Option<PathBuf>) {
    if let Some(local) = project
        .metadata
        .get("git_local_path")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !looks_like_remote_url(s))
    {
        if crate::routes::api::validate_local_path_not_sensitive(local, None, None).is_ok() {
            return (true, Some(expand_tilde(local)));
        }
        return (false, None);
    }
    if let Some(seed) = project
        .workspace_seed
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !looks_like_remote_url(seed) {
            if crate::routes::api::validate_local_path_not_sensitive(seed, None, None).is_ok() {
                return (true, Some(expand_tilde(seed)));
            }
            return (false, None);
        }
        return (false, None);
    }
    (false, None)
}

/// Host-aware local folder resolver: falls back to THIS daemon's cloned repo under
/// `state.config.workspaces_dir` when synced `git_local_path`/`workspace_seed` points to another machine.
/// Where a project lives on one particular daemon.
///
/// A path belongs to a machine, not to a project, so this is the only honest way to ask the
/// question: "where is project P on daemon D". `project.workspace_seed` cannot answer it — it is a
/// single absolute path on a record shared by every machine, which is why it is null for most
/// projects here and points at `/mnt/m/Development/...` for two of them, a path from a Windows box
/// that no longer exists on any daemon in the fleet.
///
/// `ProjectInfraBinding::workspace_path` is already the per-daemon answer; its own doc comment
/// gives `/srv/work/repo` vs `/mnt/m/...` as the example. This prefers it, and falls back to
/// deriving a folder on the asking machine so a project that has never materialized on this daemon
/// still resolves instead of failing.
///
/// Returns `None` only when there is no `workspaces_dir` to derive under, which means the caller
/// has no filesystem to offer and should say so rather than guess.
pub fn project_root_on_daemon(
    state: &AppState,
    project: &Project,
    infra_id: Option<&str>,
) -> Option<PathBuf> {
    // 1. An explicit binding for this daemon always wins — if it passes sensitive-path validation (APP-R7-H3).
    if let Some(iid) = infra_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(bound) = project
            .infra_bindings
            .iter()
            .find(|b| b.infra_id == iid)
            .and_then(|b| b.workspace_path.as_deref())
            .and_then(|raw| validate_local_workspace_path(state, raw))
        {
            return Some(bound);
        }
    }

    // 2. Whatever this machine already has: `git_local_path`, a seed that happens to be valid
    //    here, or this daemon's own clone under `workspaces_dir`.
    if let (_, Some(root)) = resolve_project_local_root_for_state(state, project) {
        if root.is_dir() {
            return Some(root);
        }
    }

    // 3. Derive one. A project that has not materialized here yet still has an answer, and it is
    //    named for the project rather than being wherever the daemon happens to be standing.
    let base = state.config.workspaces_dir.clone();
    if base.as_os_str().is_empty() {
        return None;
    }
    let slug = metrodeck_protocol::slugify_name(&project.name, "project");
    let derived = base.join(slug);
    crate::routes::api::validate_workspace_seed(state, &derived.to_string_lossy()).ok()?;
    Some(derived)
}

/// Record where a project resolved on a daemon, so the next caller reads it instead of deriving.
///
/// Derivation is a fallback, not an answer. Writing the binding turns the first resolution into
/// the recorded one, which is what makes a project's location on a machine inspectable rather than
/// recomputed from slug rules that could change.
///
/// Idempotent: an unchanged binding is not rewritten, so this can be called on every resolve.
pub fn record_project_root_on_daemon(
    state: &AppState,
    project: &Project,
    infra_id: &str,
    root: &Path,
) -> bool {
    let iid = infra_id.trim();
    if iid.is_empty() {
        return false;
    }
    let path = root.to_string_lossy().to_string();
    if validate_local_workspace_path(state, &path).is_none() {
        return false;
    }
    let mut updated = project.clone();
    if let Some(existing) = updated.infra_bindings.iter_mut().find(|b| b.infra_id == iid) {
        if existing.workspace_path.as_deref() == Some(path.as_str()) {
            return false;
        }
        existing.workspace_path = Some(path);
    } else {
        updated.infra_bindings.push(metrodeck_protocol::ProjectInfraBinding {
            infra_id: iid.to_string(),
            label: None,
            workspace_path: Some(path),
            allocation_mode: None,
            tags: Vec::new(),
        });
    }
    updated.updated_at = Utc::now();
    state.store.update_project(updated).is_ok()
}

pub fn resolve_project_local_root_for_state(
    state: &AppState,
    project: &Project,
) -> (bool, Option<PathBuf>) {
    let (is_local, root_opt) = resolve_project_local_root(project);
    if let Some(ref p) = root_opt {
        if crate::routes::api::validate_workspace_seed(state, &p.to_string_lossy()).is_err() {
            return (false, None);
        }
        if p.is_dir() {
            return (true, root_opt);
        }
    }
    if let Some(host_repo) = crate::git::resolve_project_repo_dir_for_state(state, project) {
        if crate::routes::api::validate_workspace_seed(state, &host_repo.to_string_lossy()).is_ok() {
            return (true, Some(host_repo));
        }
    }
    (is_local, root_opt)
}

/// Where a session's process should start.
///
/// Never the daemon's own working directory. That was the silent fallback, and it put every
/// session belonging to a project without a usable `workspace_seed` into the daemon's cwd — the
/// fleet root, alongside `credentials/` and the live database. Measured on a live host: 14
/// sessions across five projects, all running there, with their relative paths, searches and git
/// commands rooted at the top of everything.
///
/// It also broke session identity. A runtime names its peer entries after the working directory,
/// so every one of those sessions appeared as `<fleet-root-basename>-<hash>` and collapsed onto a
/// single prefix, leaving agents unable to tell each other apart. Giving each session a
/// project-specific directory fixes that as a side effect, with nothing renamed.
///
/// Order: the session's own worktree, then the project's resolved local root (which already
/// handles `git_local_path`, a valid `workspace_seed`, and this host's clone of a seed that points
/// at another machine), then the entity's own recorded seed, and finally a directory named for the
/// project under `workspaces_dir`, created if absent. `None` only when no project is linked at
/// all — there is nothing to name a directory after, and the caller must decide.
pub fn resolve_session_cwd(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Option<String> {
    if let Some(wt) = spec
        .worktree_path
        .as_deref()
        .and_then(|p| validate_local_workspace_path(state, p))
        .filter(|p| p.is_dir())
    {
        return Some(wt.to_string_lossy().into_owned());
    }

    let linked_project = spec
        .project_id
        .as_deref()
        .and_then(|pid| state.store.get_project(pid).ok());

    if let Some(project) = linked_project.as_ref() {
        // Ask where this project lives on *this session's* daemon, not where the project record
        // happens to name. A session bound to another machine must not be handed a path from here.
        if let Some(root) = project_root_on_daemon(state, project, spec.infra_id.as_deref()) {
            if root.is_dir()
                && crate::routes::api::validate_workspace_seed(state, &root.to_string_lossy())
                    .is_ok()
            {
                return Some(root.to_string_lossy().into_owned());
            }
        }
    }

    if let Some(seed) = state
        .store
        .get_entity(&spec.entity_id)
        .ok()
        .and_then(|e| {
            e.attributes
                .get("workspace_seed")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .and_then(|p| validate_local_workspace_path(state, &p))
        .filter(|p| p.is_dir())
    {
        return Some(seed.to_string_lossy().into_owned());
    }

    // Last resort: a directory of this project's own, rather than the daemon's. An empty folder is
    // a worse starting point than a checkout but a far better one than the fleet root, and it
    // keeps the session's identity its own.
    let project = linked_project?;
    let slug = metrodeck_protocol::slugify_name(&project.name, "project");
    let dir = state.config.workspaces_dir.join(&slug);
    if crate::routes::api::validate_workspace_seed(state, &dir.to_string_lossy()).is_err() {
        return None;
    }
    if !dir.is_dir() {
        if let Err(e) = fs::create_dir_all(&dir) {
            tracing::warn!(
                project_id = %project.id,
                dir = %dir.display(),
                error = %e,
                "could not create a project working directory for this session"
            );
            return None;
        }
    }
    Some(dir.to_string_lossy().into_owned())
}

/// Resolve a relative subpath strictly inside `canonical_root`.
fn resolve_sandboxed_subpath(canonical_root: &Path, raw_subpath: &str) -> Result<(String, PathBuf), String> {
    let cleaned = raw_subpath.trim().trim_start_matches('/').trim_end_matches('/');
    let mut rel = PathBuf::new();
    for comp in Path::new(cleaned).components() {
        match comp {
            Component::Normal(seg) => rel.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal outside project folder is not permitted".into());
            }
        }
    }
    let candidate = if rel.as_os_str().is_empty() {
        canonical_root.to_path_buf()
    } else {
        canonical_root.join(&rel)
    };
    let canonical_target = fs::canonicalize(&candidate)
        .map_err(|_| format!("path '{}' does not exist inside project", cleaned))?;
    if !canonical_target.starts_with(canonical_root) {
        return Err("path escapes project root directory".into());
    }
    let normalized = rel
        .to_string_lossy()
        .replace('\\', "/");
    Ok((normalized, canonical_target))
}

/// Read a small regular (non-symlink) file with a strict byte cap (APP-R7-M2).
fn read_bounded_regular_text(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read as _;
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Strip embedded URL credentials (`user:pass@` or `token@`) from Git remote URLs so secrets
/// stored in `.git/config` are never leaked through workspace inspection APIs (APP-R7-M2).
pub(crate) fn strip_url_userinfo(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = reqwest::Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            match parsed.scheme() {
                "http" | "https" | "git" => {
                    let _ = parsed.set_username("");
                    let _ = parsed.set_password(None);
                }
                _ => {
                    let _ = parsed.set_password(None);
                    if parsed.username() != "git" {
                        let _ = parsed.set_username("");
                    }
                }
            }
            return parsed.to_string();
        }
        return trimmed.to_string();
    }
    // Handle SCP-style `user:secret@host:org/repo.git`
    if let Some((userinfo, rest)) = trimmed.split_once('@') {
        if let Some((user, _pass)) = userinfo.split_once(':') {
            if !user.contains('/') && !user.is_empty() {
                return format!("{user}@{rest}");
            }
            return rest.to_string();
        }
    }
    trimmed.to_string()
}

/// Verify that a `gitdir:` or `commondir` target stays contained and never escapes into
/// sensitive host directories or unrelated trees (APP-R7-M2).
fn validate_contained_git_dir(
    repo_dir: &Path,
    boundary_root: Option<&Path>,
    candidate: &Path,
) -> Option<PathBuf> {
    let canon_repo = fs::canonicalize(repo_dir).ok()?;
    let canon_cand = fs::canonicalize(candidate).ok()?;
    if !canon_cand.is_dir() {
        return None;
    }
    if crate::routes::api::validate_local_path_not_sensitive(
        &canon_cand.to_string_lossy(),
        None,
        None,
    )
    .is_err()
    {
        return None;
    }
    // 1. Inside the repo directory itself (normal `.git` dir or nested submodule).
    if canon_cand.starts_with(&canon_repo) {
        return Some(canon_cand);
    }
    // 2. Inside the explicit project boundary root (e.g. `<project>/.bare/worktrees/<name>`).
    if let Some(root) = boundary_root {
        let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if canon_cand.starts_with(&canon_root) {
            return Some(canon_cand);
        }
    }
    // 3. Sibling bare container / worktree parent (`<repo>/<worktree>` -> `<repo>/.bare/...` or `<repo>/.git/...`).
    if let Some(parent) = canon_repo.parent() {
        if canon_cand.starts_with(parent) {
            let has_git_segment = canon_cand.components().any(|c| {
                matches!(c, Component::Normal(seg) if seg == ".git" || seg == ".bare")
            });
            if has_git_segment {
                return Some(canon_cand);
            }
        }
    }
    None
}

/// Fast Git metadata reader: handles both normal `.git/` dirs and worktree `.git` files
/// with strict gitdir/commondir containment and credential stripping (APP-R7-M2).
fn read_git_metadata(dir: &Path) -> Option<(bool, Option<String>, Option<String>)> {
    read_git_metadata_bounded(dir, None)
}

fn read_git_metadata_bounded(
    dir: &Path,
    boundary_root: Option<&Path>,
) -> Option<(bool, Option<String>, Option<String>)> {
    let dot_git = dir.join(".git");
    let dot_meta = fs::symlink_metadata(&dot_git).ok()?;
    if dot_meta.file_type().is_symlink() {
        return None;
    }

    let (is_worktree, git_dir) = if dot_meta.file_type().is_dir() {
        let safe = validate_contained_git_dir(dir, boundary_root, &dot_git)?;
        (false, safe)
    } else if dot_meta.file_type().is_file() {
        let content = read_bounded_regular_text(&dot_git, MAX_GIT_META_READ_BYTES)?;
        let line = content.lines().find(|l| l.starts_with("gitdir:"))?;
        let raw_dir = line.trim_start_matches("gitdir:").trim();
        if raw_dir.is_empty() {
            return None;
        }
        let p = PathBuf::from(raw_dir);
        let resolved = if p.is_absolute() { p } else { dir.join(p) };
        let safe = validate_contained_git_dir(dir, boundary_root, &resolved)?;
        (true, safe)
    } else {
        return None;
    };

    // Read HEAD -> branch name (or short detached SHA)
    let branch = read_bounded_regular_text(&git_dir.join("HEAD"), MAX_GIT_META_READ_BYTES)
        .and_then(|head| {
            let h = head.trim();
            if let Some(ref_name) = h.strip_prefix("ref: refs/heads/") {
                Some(ref_name.to_string())
            } else if let Some(ref_name) = h.strip_prefix("ref: ") {
                Some(ref_name.to_string())
            } else if !h.is_empty() {
                Some(h.chars().take(8).collect())
            } else {
                None
            }
        });

    // Read origin URL from git_dir/config or validated commondir/config (for worktrees)
    let config_path = if fs::symlink_metadata(git_dir.join("config"))
        .map(|m| m.file_type().is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
    {
        Some(git_dir.join("config"))
    } else if let Some(common) =
        read_bounded_regular_text(&git_dir.join("commondir"), MAX_GIT_META_READ_BYTES)
    {
        let trimmed = common.trim();
        if trimmed.is_empty() {
            None
        } else {
            let c = PathBuf::from(trimmed);
            let resolved_common = if c.is_absolute() { c } else { git_dir.join(c) };
            validate_contained_git_dir(dir, boundary_root, &resolved_common).and_then(|safe_common| {
                let cfg = safe_common.join("config");
                if fs::symlink_metadata(&cfg)
                    .map(|m| m.file_type().is_file() && !m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    Some(cfg)
                } else {
                    None
                }
            })
        }
    } else {
        None
    };

    let remote_url = config_path.and_then(|cfg| parse_origin_url(&cfg));

    Some((is_worktree, branch, remote_url))
}

fn parse_origin_url(config_path: &Path) -> Option<String> {
    let text = read_bounded_regular_text(config_path, MAX_GIT_META_READ_BYTES)?;
    let mut in_origin = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_origin = line == "[remote \"origin\"]";
            continue;
        }
        if in_origin {
            if let Some(rest) = line.strip_prefix("url") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let u = val.trim();
                    if !u.is_empty() {
                        return Some(strip_url_userinfo(u));
                    }
                }
            }
        }
    }
    None
}

fn scan_repos_recursive(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<DiscoveredRepo>,
) {
    if out.len() >= 80 {
        return;
    }

    let rel_path = dir
        .strip_prefix(root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string());

    let is_bare_container = dir.join(".bare").is_dir();

    if let Some((is_worktree, branch, remote_url)) = read_git_metadata_bounded(dir, Some(root)) {
        out.push(DiscoveredRepo {
            name: if rel_path.is_empty() { name.clone() } else { name.clone() },
            rel_path: rel_path.clone(),
            abs_path: dir.to_string_lossy().into_owned(),
            is_worktree,
            is_bare_container,
            branch,
            remote_url,
        });
    } else if is_bare_container {
        let remote_url = parse_origin_url(&dir.join(".bare/config"));
        out.push(DiscoveredRepo {
            name: name.clone(),
            rel_path: rel_path.clone(),
            abs_path: dir.to_string_lossy().into_owned(),
            is_worktree: false,
            is_bare_container: true,
            branch: None,
            remote_url,
        });
    }

    if depth >= MAX_REPO_SCAN_DEPTH {
        return;
    }

    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let fname = e.file_name();
            let s = fname.to_string_lossy();
            if SKIP_SCAN_DIRS.contains(&s.as_ref()) {
                return None;
            }
            let ft = e.file_type().ok()?;
            if ft.is_dir() {
                Some(e.path())
            } else {
                None
            }
        })
        .collect();
    subdirs.sort();

    for sub in subdirs {
        scan_repos_recursive(root, &sub, depth + 1, out);
    }
}

fn build_breadcrumbs(root_name: &str, normalized_subpath: &str) -> Vec<BreadcrumbItem> {
    let mut crumbs = vec![BreadcrumbItem {
        name: root_name.to_string(),
        rel_path: String::new(),
    }];
    if normalized_subpath.is_empty() {
        return crumbs;
    }
    let mut acc = String::new();
    for seg in normalized_subpath.split('/').filter(|s| !s.is_empty()) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(seg);
        crumbs.push(BreadcrumbItem {
            name: seg.to_string(),
            rel_path: acc.clone(),
        });
    }
    crumbs
}

fn read_file_preview_inner(
    path: &Path,
    rel_path: String,
    max_bytes: usize,
) -> Result<FilePreviewResponse, String> {
    use std::io::Read as _;

    let meta = fs::metadata(path).map_err(|e| format!("stat file: {e}"))?;
    if !meta.is_file() {
        return Err("target path is not a regular file".into());
    }
    let size_bytes = meta.len();
    let capped_max = max_bytes.min(MAX_README_READ_CAP_BYTES);
    let file = fs::File::open(path).map_err(|e| format!("open file: {e}"))?;
    let mut raw = Vec::with_capacity(capped_max.min(64 * 1024));
    file.take((capped_max as u64).saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| format!("read file: {e}"))?;
    let truncated = raw.len() > capped_max || size_bytes > capped_max as u64;
    let slice = if raw.len() > capped_max {
        &raw[..capped_max]
    } else {
        &raw[..]
    };
    let is_binary = slice.iter().take(4096).any(|&b| b == 0);
    let content = if is_binary {
        String::new()
    } else {
        String::from_utf8_lossy(slice).into_owned()
    };
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    Ok(FilePreviewResponse {
        name,
        rel_path,
        size_bytes,
        is_binary,
        truncated,
        content,
    })
}

pub fn inspect_project_workspace(
    state: &AppState,
    project_id: &str,
    subpath: Option<&str>,
) -> Result<ProjectWorkspaceInfo, String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;

    let (is_local, local_root_opt) = resolve_project_local_root_for_state(state, &project);
    let notes_dir = Some(
        crate::notes::notes_root_path(state, Some(&project.id))
            .to_string_lossy()
            .into_owned(),
    );

    let Some(local_root) = local_root_opt else {
        return Ok(ProjectWorkspaceInfo {
            project_id: project.id,
            project_name: project.name,
            is_local,
            exists: false,
            local_path: None,
            notes_dir,
            workspace_seed: project.workspace_seed,
            current_subpath: String::new(),
            breadcrumbs: Vec::new(),
            repos: Vec::new(),
            entries: Vec::new(),
            readme: None,
        });
    };

    if !local_root.is_dir() {
        return Ok(ProjectWorkspaceInfo {
            project_id: project.id,
            project_name: project.name,
            is_local: true,
            exists: false,
            local_path: Some(local_root.to_string_lossy().into_owned()),
            notes_dir,
            workspace_seed: project.workspace_seed,
            current_subpath: String::new(),
            breadcrumbs: Vec::new(),
            repos: Vec::new(),
            entries: Vec::new(),
            readme: None,
        });
    }

    let canonical_root = fs::canonicalize(&local_root).unwrap_or_else(|_| local_root.clone());
    crate::routes::api::validate_workspace_seed(state, &canonical_root.to_string_lossy())?;
    let root_str = canonical_root.to_string_lossy().into_owned();
    let root_name = canonical_root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| root_str.clone());

    let (current_subpath, target_dir) =
        resolve_sandboxed_subpath(&canonical_root, subpath.unwrap_or(""))?;
    crate::routes::api::validate_workspace_seed(state, &target_dir.to_string_lossy())?;
    if !target_dir.is_dir() {
        return Err(format!("'{}' is not a directory", current_subpath));
    }

    // Discover git repos & worktrees inside the project root
    let mut repos = Vec::new();
    scan_repos_recursive(&canonical_root, &canonical_root, 0, &mut repos);

    // List current directory entries
    let mut entries = Vec::new();
    let mut readme_candidate: Option<(String, PathBuf)> = None;

    if let Ok(rd) = fs::read_dir(&target_dir) {
        for entry in rd.filter_map(Result::ok) {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname == ".git" || fname == ".DS_Store" {
                continue;
            }
            let path = entry.path();
            let rel_path = if current_subpath.is_empty() {
                fname.clone()
            } else {
                format!("{current_subpath}/{fname}")
            };

            let Ok(ft) = entry.file_type() else {
                continue;
            };
            // Security (APP-R7-M2): never follow symlinks in workspace listing (prevents leaking
            // out-of-root directory child counts, git metadata, or file sizes).
            let is_symlink = ft.is_symlink();
            let meta = if is_symlink {
                fs::symlink_metadata(&path).ok()
            } else {
                fs::metadata(&path).ok()
            };
            let modified_at = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .map(DateTime::<Utc>::from);

            let is_dir = !is_symlink && ft.is_dir();
            let kind = if is_dir {
                "dir"
            } else if is_symlink {
                "symlink"
            } else {
                "file"
            };

            if !is_dir && !is_symlink && fname.eq_ignore_ascii_case("readme.md") {
                readme_candidate = Some((rel_path.clone(), path.clone()));
            }

            let (is_git_repo, is_worktree, git_branch) = if is_dir {
                match read_git_metadata_bounded(&path, Some(&canonical_root)) {
                    Some((wt, br, _)) => (true, wt, br),
                    None => (path.join(".bare").is_dir(), false, None),
                }
            } else {
                (false, false, None)
            };

            let child_count = if is_dir && !SKIP_SCAN_DIRS.contains(&fname.as_str()) {
                fs::read_dir(&path)
                    .ok()
                    .map(|iter| iter.filter_map(Result::ok).take(1000).count())
            } else {
                None
            };

            entries.push(FsEntry {
                name: fname,
                rel_path,
                kind: kind.to_string(),
                size_bytes: if is_dir || is_symlink {
                    None
                } else {
                    meta.map(|m| m.len())
                },
                is_git_repo,
                is_worktree,
                git_branch,
                child_count,
                modified_at,
            });
        }
    }

    // Sort: directories first (git repos / alphabetical), then files alphabetical
    entries.sort_by(|a, b| {
        let a_dir = a.kind == "dir";
        let b_dir = b.kind == "dir";
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries.truncate(MAX_ENTRIES);

    let readme = readme_candidate.and_then(|(rel, _path)| {
        let (norm_rel, safe_path) = resolve_sandboxed_subpath(&canonical_root, &rel).ok()?;
        read_file_preview_inner(&safe_path, norm_rel, MAX_README_BYTES).ok()
    });

    Ok(ProjectWorkspaceInfo {
        project_id: project.id,
        project_name: project.name,
        is_local: true,
        exists: true,
        local_path: Some(root_str),
        notes_dir,
        workspace_seed: project.workspace_seed,
        breadcrumbs: build_breadcrumbs(&root_name, &current_subpath),
        current_subpath,
        repos,
        entries,
        readme,
    })
}

pub fn read_project_file(
    state: &AppState,
    project_id: &str,
    subpath: &str,
) -> Result<FilePreviewResponse, String> {
    read_project_file_in_repo(state, project_id, None, subpath)
}

pub fn read_project_file_in_repo(
    state: &AppState,
    project_id: &str,
    repo_id: Option<&str>,
    subpath: &str,
) -> Result<FilePreviewResponse, String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;
    let canonical_root = if let Some(rid) = repo_id.map(str::trim).filter(|s| !s.is_empty()) {
        let roots = resolve_project_code_roots(state, &project);
        roots
            .into_iter()
            .find(|r| r.id == rid)
            .map(|r| r.canonical_path)
            .ok_or_else(|| format!("repository '{rid}' not found in project"))?
    } else {
        let (_, local_root_opt) = resolve_project_local_root_for_state(state, &project);
        let local_root = local_root_opt
            .filter(|p| p.is_dir())
            .ok_or_else(|| "project has no accessible local folder".to_string())?;
        fs::canonicalize(&local_root).unwrap_or(local_root)
    };
    crate::routes::api::validate_workspace_seed(state, &canonical_root.to_string_lossy())?;
    let (normalized, target) = resolve_sandboxed_subpath(&canonical_root, subpath)?;
    crate::routes::api::validate_workspace_seed(state, &target.to_string_lossy())?;
    read_file_preview_inner(&target, normalized, MAX_FILE_PREVIEW_BYTES)
}

#[derive(Debug, Clone)]
struct ResolvedCodeRoot {
    id: String,
    name: String,
    canonical_path: PathBuf,
    is_git_repo: bool,
    branch: Option<String>,
}

fn extract_repo_slug_from_target(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/').trim_end_matches(".git");
    if trimmed.is_empty() {
        return None;
    }
    let last_seg = trimmed
        .rsplit(|c| c == '/' || c == '\\' || c == ':')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(metrodeck_protocol::slugify_name(last_seg, "repo"))
}

fn resolve_project_code_roots(state: &AppState, project: &Project) -> Vec<ResolvedCodeRoot> {
    let default_branch = project
        .metadata
        .get("git_default_branch")
        .map(String::as_str);
    let mut roots: Vec<ResolvedCodeRoot> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    let mut push_candidate = |raw_path: PathBuf, preferred_name: Option<String>| {
        if crate::routes::api::validate_workspace_seed(state, &raw_path.to_string_lossy()).is_err()
        {
            return;
        }
        if !raw_path.is_dir() {
            return;
        }
        let worktree_dir = crate::git::resolve_bare_root_to_worktree(&raw_path, default_branch);
        if !worktree_dir.is_dir() {
            return;
        }
        let canonical = fs::canonicalize(&worktree_dir).unwrap_or(worktree_dir);
        if crate::routes::api::validate_workspace_seed(state, &canonical.to_string_lossy()).is_err()
        {
            return;
        }
        if !seen_paths.insert(canonical.clone()) {
            return;
        }
        let git_meta = read_git_metadata(&canonical);
        let is_git_repo = git_meta.is_some();
        let branch = git_meta.and_then(|(_, b, _)| b);

        // Derive a clean human name: if the worktree folder is `main`/`master`, prefer its parent repo name.
        let folder_name = canonical
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repo".into());
        let parent_name = canonical
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned());
        let fallback_name = if matches!(folder_name.as_str(), "main" | "master" | "develop") {
            parent_name.unwrap_or(folder_name)
        } else {
            folder_name
        };
        let name = preferred_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_name);

        let base_id = metrodeck_protocol::slugify_name(&name, "repo");
        let mut id = base_id.clone();
        let mut suffix = 2usize;
        while !used_ids.insert(id.clone()) {
            id = format!("{base_id}-{suffix}");
            suffix += 1;
        }

        roots.push(ResolvedCodeRoot {
            id,
            name,
            canonical_path: canonical,
            is_git_repo,
            branch,
        });
    };

    // 1. Primary project local root (if accessible on this host)
    let (_, primary_opt) = resolve_project_local_root_for_state(state, project);
    if let Some(primary) = primary_opt.clone() {
        push_candidate(primary, None);
    }

    // 2. Every linked repository / folder resource on the project
    for res in &project.resources {
        let is_repo_resource = match &res.kind {
            ProjectResourceKind::GithubRepo
            | ProjectResourceKind::GitlabRepo
            | ProjectResourceKind::GitRepo => true,
            ProjectResourceKind::Custom(k) => matches!(
                k.to_ascii_lowercase().as_str(),
                "local_path" | "folder" | "repo" | "bitbucket_repo" | "git_worktree"
            ),
            _ => false,
        };
        if !is_repo_resource {
            continue;
        }
        let label_name = if !res.label.trim().is_empty() {
            let trimmed = res.label.trim();
            Some(
                trimmed
                    .rsplit('/')
                    .next()
                    .unwrap_or(trimmed)
                    .trim_end_matches(".git")
                    .to_string(),
            )
        } else {
            None
        };

        // Check explicit local_path metadata first
        if let Some(local_meta) = res
            .metadata
            .get("local_path")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !looks_like_remote_url(s))
        {
            push_candidate(expand_tilde(local_meta), label_name.clone());
        }

        // Check direct local target path
        let target_trimmed = res.target.trim();
        if !target_trimmed.is_empty() && !looks_like_remote_url(target_trimmed) {
            let p = expand_tilde(target_trimmed);
            if p.is_dir() {
                push_candidate(p, label_name.clone());
            }
        }

        // Check host workspaces_dir/<repo-slug> (for multi-repo GitHub clones on homelab/desktop)
        if let Some(slug) = extract_repo_slug_from_target(target_trimmed)
            .or_else(|| label_name.as_deref().and_then(extract_repo_slug_from_target))
        {
            let ws_cand = state.config.workspaces_dir.join(&slug);
            if ws_cand.is_dir() {
                push_candidate(ws_cand, label_name.clone());
            }
        }
    }

    // 3. Any nested git repos discovered inside the primary project root
    if let Some(primary) = primary_opt.filter(|p| p.is_dir()) {
        let canonical_primary = fs::canonicalize(&primary).unwrap_or(primary);
        let mut discovered = Vec::new();
        scan_repos_recursive(&canonical_primary, &canonical_primary, 0, &mut discovered);
        for d in discovered {
            if !d.is_bare_container {
                push_candidate(PathBuf::from(&d.abs_path), Some(d.name));
            }
        }
    }

    roots
}

fn run_git_sync(dir: &Path, args: &[&str]) -> Option<String> {
    use std::io::Read as _;
    use std::process::Stdio;

    let mut child = Command::new("git")
        .args([
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "protocol.file.allow=never",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    // Drain stderr bounded on a helper thread so large error streams never deadlock the pipe.
    let stderr_handle = child.stderr.take().map(|err_pipe| {
        std::thread::spawn(move || {
            let mut sink = Vec::new();
            let _ = err_pipe
                .take(MAX_GIT_STDERR_BYTES as u64)
                .read_to_end(&mut sink);
        })
    });

    let mut out_buf = Vec::new();
    let mut exceeded = false;
    if let Some(stdout) = child.stdout.take() {
        let mut reader = stdout.take((MAX_GIT_STDOUT_BYTES as u64).saturating_add(1));
        let _ = reader.read_to_end(&mut out_buf);
        if out_buf.len() > MAX_GIT_STDOUT_BYTES {
            out_buf.truncate(MAX_GIT_STDOUT_BYTES);
            exceeded = true;
        }
    }

    if exceeded {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }
    if !exceeded && !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out_buf).into_owned())
}

fn parse_numstat_map(raw: &str) -> HashMap<String, (usize, usize)> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(ins_s) = parts.next() else { continue };
        let Some(del_s) = parts.next() else { continue };
        let Some(path_s) = parts.next() else { continue };
        let path = path_s.trim().replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        let ins = ins_s.trim().parse::<usize>().unwrap_or(0);
        let del = del_s.trim().parse::<usize>().unwrap_or(0);
        let entry = map.entry(path).or_insert((0usize, 0usize));
        entry.0 += ins;
        entry.1 += del;
    }
    map
}

fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    stripped.replace('\\', "/")
}

/// Safely count lines in an untracked regular file inside `canon_root`: rejects symlinks,
/// FIFOs/devices, out-of-root paths, and caps the read size (APP-R7-M2).
fn count_untracked_file_lines_bounded(canon_root: &Path, rel_path: &str) -> usize {
    use std::io::Read as _;
    let Ok(safe_rel) = sanitize_rel_subpath_for_git(rel_path) else {
        return 0;
    };
    let mut cur = canon_root.to_path_buf();
    for seg in safe_rel.split('/') {
        cur.push(seg);
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            return 0;
        };
        if meta.file_type().is_symlink() {
            return 0;
        }
    }
    let Ok(leaf_meta) = fs::symlink_metadata(&cur) else {
        return 0;
    };
    if leaf_meta.file_type().is_symlink() || !leaf_meta.file_type().is_file() {
        return 0;
    }
    let Ok(canon_target) = fs::canonicalize(&cur) else {
        return 0;
    };
    if !canon_target.starts_with(canon_root) {
        return 0;
    }
    let Ok(file) = fs::File::open(&canon_target) else {
        return 0;
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_UNTRACKED_COUNT_BYTES)
        .read_to_end(&mut buf)
        .is_err()
    {
        return 0;
    }
    String::from_utf8_lossy(&buf).lines().count()
}

fn collect_working_changes(repo_dir: &Path) -> Vec<TouchedCodeFile> {
    let canon_root = fs::canonicalize(repo_dir).unwrap_or_else(|_| repo_dir.to_path_buf());
    let Some(porcelain) = run_git_sync(repo_dir, &["status", "--porcelain=v1", "-uall"]) else {
        return Vec::new();
    };
    let mut numstats = HashMap::new();
    if let Some(unstaged) = run_git_sync(
        repo_dir,
        &["diff", "--no-ext-diff", "--no-textconv", "--numstat"],
    ) {
        for (k, (i, d)) in parse_numstat_map(&unstaged) {
            let e = numstats.entry(k).or_insert((0usize, 0usize));
            e.0 += i;
            e.1 += d;
        }
    }
    if let Some(staged) = run_git_sync(
        repo_dir,
        &["diff", "--no-ext-diff", "--no-textconv", "--cached", "--numstat"],
    ) {
        for (k, (i, d)) in parse_numstat_map(&staged) {
            let e = numstats.entry(k).or_insert((0usize, 0usize));
            e.0 += i;
            e.1 += d;
        }
    }

    let mut out = Vec::new();
    for line in porcelain.lines() {
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let raw_path = &line[3..];
        let rel_path = if let Some((_, rhs)) = raw_path.split_once(" -> ") {
            unquote_git_path(rhs)
        } else {
            unquote_git_path(raw_path)
        };
        if rel_path.is_empty() {
            continue;
        }
        let is_untracked = x == '?' && y == '?';
        let staged = !is_untracked && x != ' ' && x != '!';
        let unstaged = is_untracked || (y != ' ' && y != '!');
        let status = if is_untracked {
            "U".to_string()
        } else if x == 'A' || y == 'A' {
            "A".to_string()
        } else if x == 'D' || y == 'D' {
            "D".to_string()
        } else if x == 'R' || y == 'R' {
            "R".to_string()
        } else {
            "M".to_string()
        };
        let (mut insertions, deletions) = numstats.get(&rel_path).copied().unwrap_or((0, 0));
        if is_untracked && insertions == 0 {
            insertions = count_untracked_file_lines_bounded(&canon_root, &rel_path);
        }
        out.push(TouchedCodeFile {
            rel_path,
            status,
            staged,
            unstaged,
            insertions,
            deletions,
            commit_sha: None,
            commit_subject: None,
        });
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

fn collect_recent_commit_changes(repo_dir: &Path, max_commits: usize) -> Vec<TouchedCodeFile> {
    let limit = format!("-n{max_commits}");
    let Some(raw) = run_git_sync(
        repo_dir,
        &[
            "log",
            &limit,
            "--no-merges",
            "--numstat",
            "--format=@@COMMIT@@%h\t%s",
        ],
    ) else {
        return Vec::new();
    };

    let mut cur_sha: Option<String> = None;
    let mut cur_subject: Option<String> = None;
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<TouchedCodeFile> = Vec::new();

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("@@COMMIT@@") {
            let mut parts = rest.splitn(2, '\t');
            cur_sha = parts.next().map(|s| s.trim().to_string());
            cur_subject = parts.next().map(|s| s.trim().to_string());
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let Some(ins_s) = parts.next() else { continue };
        let Some(del_s) = parts.next() else { continue };
        let Some(path_s) = parts.next() else { continue };
        let rel_path = unquote_git_path(path_s);
        if rel_path.is_empty() || !seen.insert(rel_path.clone()) {
            continue;
        }
        let insertions = ins_s.trim().parse::<usize>().unwrap_or(0);
        let deletions = del_s.trim().parse::<usize>().unwrap_or(0);
        let status = if deletions == 0 && insertions > 0 && !repo_dir.join(&rel_path).exists() {
            "D".to_string()
        } else if !repo_dir.join(&rel_path).exists() {
            "D".to_string()
        } else {
            "M".to_string()
        };
        out.push(TouchedCodeFile {
            rel_path,
            status,
            staged: false,
            unstaged: false,
            insertions,
            deletions,
            commit_sha: cur_sha.clone(),
            commit_subject: cur_subject.clone(),
        });
        if out.len() >= 150 {
            break;
        }
    }
    out
}

fn walk_repo_files_fs(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<String>,
    total_seen: &mut usize,
) {
    if depth > MAX_CODE_SCAN_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".DS_Store" || SKIP_SCAN_DIRS.contains(&fname.as_str()) {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk_repo_files_fs(root, &path, depth + 1, out, total_seen);
        } else if ft.is_file() {
            *total_seen += 1;
            if out.len() < MAX_CODE_FILES {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
}

fn collect_all_repo_files(
    repo_dir: &Path,
    is_git_repo: bool,
    status_map: &HashMap<String, String>,
) -> (Vec<CodeFileItem>, usize, bool) {
    let mut rel_paths: Vec<String> = Vec::new();
    let mut total_files = 0usize;

    let listed_via_git = if is_git_repo {
        run_git_sync(
            repo_dir,
            &["ls-files", "--cached", "--others", "--exclude-standard"],
        )
        .map(|raw| {
            let mut seen = HashSet::new();
            for line in raw.lines() {
                let rel = unquote_git_path(line);
                if rel.is_empty() || !seen.insert(rel.clone()) {
                    continue;
                }
                total_files += 1;
                if rel_paths.len() < MAX_CODE_FILES {
                    rel_paths.push(rel);
                }
            }
            true
        })
        .unwrap_or(false)
    } else {
        false
    };

    if !listed_via_git {
        walk_repo_files_fs(repo_dir, repo_dir, 0, &mut rel_paths, &mut total_files);
    }

    rel_paths.sort();
    let truncated = total_files > rel_paths.len();

    let files = rel_paths
        .into_iter()
        .map(|rel_path| {
            let name = rel_path
                .rsplit('/')
                .next()
                .unwrap_or(&rel_path)
                .to_string();
            let size_bytes = fs::symlink_metadata(repo_dir.join(&rel_path))
                .ok()
                .filter(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                .map(|m| m.len());
            let git_status = status_map.get(&rel_path).cloned();
            CodeFileItem {
                rel_path,
                name,
                size_bytes,
                git_status,
            }
        })
        .collect();

    (files, total_files, truncated)
}

fn quick_dirty_count(repo_dir: &Path, is_git_repo: bool) -> usize {
    if !is_git_repo {
        return 0;
    }
    run_git_sync(repo_dir, &["status", "--porcelain=v1", "-uall"])
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

/// Inspect a project's complete multi-repo Code View: all linked/discovered repositories,
/// live uncommitted changes, recently committed touched files, and full recursive repo files.
pub fn inspect_project_code(
    state: &AppState,
    project_id: &str,
    repo_id: Option<&str>,
) -> Result<ProjectCodeOverview, String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;
    let roots = resolve_project_code_roots(state, &project);
    if roots.is_empty() {
        return Ok(ProjectCodeOverview {
            project_id: project.id,
            project_name: project.name,
            repos: Vec::new(),
            active_repo_id: None,
            active_repo_name: None,
            active_repo_branch: None,
            active_repo_path: None,
            working_changes: Vec::new(),
            recent_changes: Vec::new(),
            files: Vec::new(),
            total_files: 0,
            truncated: false,
        });
    }

    let selected = repo_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|rid| roots.iter().find(|r| r.id == rid))
        .unwrap_or(&roots[0]);

    let working_changes = if selected.is_git_repo {
        collect_working_changes(&selected.canonical_path)
    } else {
        Vec::new()
    };
    let recent_changes = if selected.is_git_repo {
        collect_recent_commit_changes(&selected.canonical_path, 10)
    } else {
        Vec::new()
    };

    let status_map: HashMap<String, String> = working_changes
        .iter()
        .map(|c| (c.rel_path.clone(), c.status.clone()))
        .collect();
    let (files, total_files, truncated) =
        collect_all_repo_files(&selected.canonical_path, selected.is_git_repo, &status_map);

    let repos: Vec<CodeRepoSummary> = roots
        .iter()
        .map(|r| {
            let dirty_count = if r.id == selected.id {
                working_changes.len()
            } else {
                quick_dirty_count(&r.canonical_path, r.is_git_repo)
            };
            CodeRepoSummary {
                id: r.id.clone(),
                name: r.name.clone(),
                abs_path: r.canonical_path.to_string_lossy().into_owned(),
                is_git_repo: r.is_git_repo,
                branch: r.branch.clone(),
                dirty_count,
            }
        })
        .collect();

    Ok(ProjectCodeOverview {
        project_id: project.id,
        project_name: project.name,
        repos,
        active_repo_id: Some(selected.id.clone()),
        active_repo_name: Some(selected.name.clone()),
        active_repo_branch: selected.branch.clone(),
        active_repo_path: Some(selected.canonical_path.to_string_lossy().into_owned()),
        working_changes,
        recent_changes,
        files,
        total_files,
        truncated,
    })
}

fn sanitize_rel_subpath_for_git(raw_subpath: &str) -> Result<String, String> {
    let cleaned = raw_subpath.trim().trim_start_matches('/').trim_end_matches('/');
    if cleaned.is_empty() {
        return Err("subpath is required".into());
    }
    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(cleaned).components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal outside repository is not permitted".into());
            }
        }
    }
    if parts.is_empty() {
        return Err("subpath is required".into());
    }
    Ok(parts.join("/"))
}

/// Fetch a live unified diff for a working-tree file (staged + unstaged + untracked) or
/// a specific commit's changes to that file inside an authorized project repository.
pub fn read_project_code_diff(
    state: &AppState,
    project_id: &str,
    repo_id: Option<&str>,
    subpath: &str,
    scope: Option<&str>,
    commit_sha: Option<&str>,
) -> Result<CodeFileDiffResponse, String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;
    let roots = resolve_project_code_roots(state, &project);
    if roots.is_empty() {
        return Err("project has no accessible local repository".into());
    }
    let selected = repo_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|rid| roots.iter().find(|r| r.id == rid))
        .unwrap_or(&roots[0]);

    let rel_path = sanitize_rel_subpath_for_git(subpath)?;
    let eff_scope = scope.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("working");

    let mut raw_diff = if eff_scope == "commit" {
        let sha = commit_sha
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 40 && s.chars().all(|c| c.is_ascii_hexdigit()))
            .ok_or_else(|| "valid commit sha is required for commit diff".to_string())?;
        run_git_sync(
            &selected.canonical_path,
            &[
                "show",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--format=",
                sha,
                "--",
                &rel_path,
            ],
        )
        .unwrap_or_default()
    } else {
        // Working tree diff against HEAD captures BOTH staged and unstaged edits
        let mut d = run_git_sync(
            &selected.canonical_path,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "HEAD",
                "--",
                &rel_path,
            ],
        )
        .unwrap_or_default();
        if d.trim().is_empty() {
            d = run_git_sync(
                &selected.canonical_path,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--",
                    &rel_path,
                ],
            )
            .unwrap_or_default();
        }
        // If still empty and the file exists on disk (e.g. newly created untracked file), build a synthetic unified diff
        if d.trim().is_empty() {
            if let Ok((norm, safe_target)) =
                resolve_sandboxed_subpath(&selected.canonical_path, &rel_path)
            {
                if let Ok(preview) =
                    read_file_preview_inner(&safe_target, norm, MAX_FILE_PREVIEW_BYTES)
                {
                    if preview.is_binary {
                        d = format!("diff --git a/{rel_path} b/{rel_path}\nnew file\nBinary file ({} bytes)\n", preview.size_bytes);
                    } else {
                        let line_count = preview.content.lines().count();
                        let mut synth = format!(
                            "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{line_count} @@\n"
                        );
                        for line in preview.content.lines() {
                            synth.push('+');
                            synth.push_str(line);
                            synth.push('\n');
                        }
                        d = synth;
                    }
                }
            }
        }
        d
    };

    let truncated = raw_diff.len() > MAX_CODE_DIFF_BYTES;
    if truncated {
        let mut cut = MAX_CODE_DIFF_BYTES;
        while cut > 0 && !raw_diff.is_char_boundary(cut) {
            cut -= 1;
        }
        raw_diff.truncate(cut);
    }

    Ok(CodeFileDiffResponse {
        repo_id: selected.id.clone(),
        rel_path,
        scope: eff_scope.to_string(),
        commit_sha: commit_sha.map(String::from),
        diff: raw_diff,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_store::Store;

    fn session_cwd_test_spec(
        entity_id: &str,
        project_id: Option<&str>,
    ) -> metrodeck_protocol::AgentSessionSpec {
        metrodeck_protocol::AgentSessionSpec {
            entity_id: entity_id.into(),
            name: "cwd-test".into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: project_id.map(String::from),
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: Some(Utc::now()),
            updated_at: Utc::now(),
        }
    }

    fn daemon_test_state(tmp: &Path) -> AppState {
        std::fs::create_dir_all(tmp.join("workspaces")).unwrap();
        AppState::new(
            AppConfig {
                workspaces_dir: tmp.join("workspaces"),
                db_path: tmp.join("test.db"),
                ..AppConfig::default()
            },
            Store::open_in_memory().unwrap(),
        )
    }

    fn daemon_test_project(id: &str, name: &str, seed: Option<&str>) -> Project {
        Project {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            category: String::new(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: seed.map(String::from),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: Default::default(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn a_projects_folder_is_asked_of_a_daemon_not_of_the_project() {
        // A path belongs to a machine. `workspace_seed` is one absolute path on a record shared by
        // every machine, which is why two projects on this fleet still name `/mnt/m/Development/...`
        // from a Windows box that no daemon has.
        let tmp = std::env::temp_dir().join(format!("ae-daemonroot-{}", uuid::Uuid::now_v7().simple()));
        let state = daemon_test_state(&tmp);
        let here = tmp.join("here");
        let there = tmp.join("there");
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&there).unwrap();

        let mut project = daemon_test_project("prj-two-daemons", "Two Daemons", None);
        project.infra_bindings = vec![
            metrodeck_protocol::ProjectInfraBinding {
                infra_id: "daemon-here".into(),
                label: None,
                workspace_path: Some(here.to_string_lossy().into_owned()),
                allocation_mode: None,
                tags: vec![],
            },
            metrodeck_protocol::ProjectInfraBinding {
                infra_id: "daemon-there".into(),
                label: None,
                workspace_path: Some(there.to_string_lossy().into_owned()),
                allocation_mode: None,
                tags: vec![],
            },
        ];

        // The same project, two machines, two answers.
        assert_eq!(
            project_root_on_daemon(&state, &project, Some("daemon-here")),
            Some(here.clone())
        );
        assert_eq!(
            project_root_on_daemon(&state, &project, Some("daemon-there")),
            Some(there.clone())
        );

        // A daemon with no binding still gets an answer, derived and named for the project rather
        // than borrowed from another machine.
        let derived = project_root_on_daemon(&state, &project, Some("daemon-unknown"))
            .expect("an unbound daemon must still resolve");
        assert_ne!(derived, here, "must not hand one daemon another's path");
        assert_ne!(derived, there);
        assert!(derived.starts_with(tmp.join("workspaces")));
        assert!(derived.to_string_lossy().contains("two-daemons"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_binding_beats_a_seed_that_is_valid_here() {
        // The seed may be a real directory on this machine and still be the wrong answer for a
        // daemon that recorded its own.
        let tmp = std::env::temp_dir().join(format!("ae-bindwins-{}", uuid::Uuid::now_v7().simple()));
        let state = daemon_test_state(&tmp);
        let seed = tmp.join("seed-dir");
        let bound = tmp.join("bound-dir");
        std::fs::create_dir_all(&seed).unwrap();
        std::fs::create_dir_all(&bound).unwrap();

        let mut project =
            daemon_test_project("prj-bind", "Bind Wins", Some(&seed.to_string_lossy()));
        project.infra_bindings = vec![metrodeck_protocol::ProjectInfraBinding {
            infra_id: "daemon-a".into(),
            label: None,
            workspace_path: Some(bound.to_string_lossy().into_owned()),
            allocation_mode: None,
            tags: vec![],
        }];

        assert_eq!(
            project_root_on_daemon(&state, &project, Some("daemon-a")),
            Some(bound),
            "an explicit binding is the recorded answer and wins"
        );
        // With no daemon named at all we fall back to what this machine has, which is the seed.
        assert_eq!(
            project_root_on_daemon(&state, &project, None).map(|p| std::fs::canonicalize(p).unwrap()),
            Some(std::fs::canonicalize(&seed).unwrap())
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn recording_a_root_is_idempotent_and_does_not_disturb_other_daemons() {
        let tmp = std::env::temp_dir().join(format!("ae-record-{}", uuid::Uuid::now_v7().simple()));
        let state = daemon_test_state(&tmp);
        let project = daemon_test_project("prj-record", "Record Me", None);
        state.store.create_project(project.clone()).unwrap();

        let root_a = tmp.join("a");
        assert!(
            record_project_root_on_daemon(&state, &project, "daemon-a", &root_a),
            "first record writes"
        );
        let after = state.store.get_project("prj-record").unwrap();
        assert_eq!(after.infra_bindings.len(), 1);

        // Re-recording the same answer must not churn the record.
        assert!(
            !record_project_root_on_daemon(&state, &after, "daemon-a", &root_a),
            "an unchanged binding is not rewritten"
        );

        // A second daemon adds its own without touching the first.
        let root_b = tmp.join("b");
        assert!(record_project_root_on_daemon(&state, &after, "daemon-b", &root_b));
        let both = state.store.get_project("prj-record").unwrap();
        assert_eq!(both.infra_bindings.len(), 2);
        assert_eq!(
            both.infra_bindings
                .iter()
                .find(|b| b.infra_id == "daemon-a")
                .and_then(|b| b.workspace_path.clone()),
            Some(root_a.to_string_lossy().into_owned()),
            "recording for one daemon must not rewrite another's"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_session_never_starts_in_the_daemons_own_directory() {
        // Measured on a live host: five projects had no usable `workspace_seed`, so 14 sessions
        // inherited the daemon's cwd — the fleet root, next to `credentials/` and the live
        // database. Their file searches and git commands all started from the top of everything,
        // and because a runtime names peers after the working directory, every one of them
        // collapsed onto the same `<fleet-root>-<hash>` prefix.
        let tmp = std::env::temp_dir().join(format!("ae-cwd-{}", uuid::Uuid::now_v7().simple()));
        let workspaces = tmp.join("workspaces");
        std::fs::create_dir_all(&workspaces).unwrap();
        let cfg = AppConfig {
            workspaces_dir: workspaces.clone(),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        // The shape that caused it: a real project carrying no seed at all.
        store
            .create_project(Project {
                id: "prj-seedless".into(),
                name: "Seedless Project".into(),
                description: String::new(),
                category: String::new(),
                status: metrodeck_protocol::ProjectStatus::Active,
                workspace_seed: None,
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: Default::default(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .unwrap();
        let state = AppState::new(cfg, store);

        let spec = session_cwd_test_spec("agt-seedless", Some("prj-seedless"));
        let cwd = resolve_session_cwd(&state, &spec).expect("a linked project must yield a cwd");

        let daemon_cwd = std::env::current_dir().unwrap();
        assert_ne!(
            Path::new(&cwd),
            daemon_cwd.as_path(),
            "a session must never be handed the daemon's own directory"
        );
        assert!(
            Path::new(&cwd).starts_with(&workspaces),
            "the fallback must live under workspaces_dir, got {cwd}"
        );
        assert!(Path::new(&cwd).is_dir(), "the fallback directory must exist");
        // Named for the project, which is what makes the session's identity its own again.
        assert!(
            cwd.contains("seedless-project"),
            "the directory should be named for the project, got {cwd}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_sessions_own_worktree_wins_over_everything_else() {
        // Isolated sessions get their own checkout; nothing below should override it.
        let tmp = std::env::temp_dir().join(format!("ae-cwd-wt-{}", uuid::Uuid::now_v7().simple()));
        let workspaces = tmp.join("workspaces");
        let seed = tmp.join("project-seed");
        let worktree = tmp.join("session-worktree");
        for d in [&workspaces, &seed, &worktree] {
            std::fs::create_dir_all(d).unwrap();
        }
        let cfg = AppConfig {
            workspaces_dir: workspaces,
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        store
            .create_project(Project {
                id: "prj-wt".into(),
                name: "Worktree Project".into(),
                description: String::new(),
                category: String::new(),
                status: metrodeck_protocol::ProjectStatus::Active,
                workspace_seed: Some(seed.to_string_lossy().into_owned()),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: Default::default(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .unwrap();
        let state = AppState::new(cfg, store);

        let mut spec = session_cwd_test_spec("agt-wt", Some("prj-wt"));
        spec.worktree_path = Some(worktree.to_string_lossy().into_owned());
        assert_eq!(
            resolve_session_cwd(&state, &spec).map(PathBuf::from),
            Some(worktree.clone()),
            "the session's own worktree must win"
        );

        // A worktree path that no longer exists must fall through, not strand the session.
        spec.worktree_path = Some(tmp.join("deleted-worktree").to_string_lossy().into_owned());
        assert_eq!(
            resolve_session_cwd(&state, &spec).map(PathBuf::from),
            Some(seed.clone()),
            "a stale worktree path must fall through to the project root"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_session_with_no_project_at_all_resolves_to_nothing() {
        // There is no project to name a directory after, so the caller decides rather than this
        // function inventing a location.
        let tmp = std::env::temp_dir().join(format!("ae-cwd-np-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(tmp.join("workspaces")).unwrap();
        let cfg = AppConfig {
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let spec = session_cwd_test_spec("agt-orphan", None);
        assert_eq!(resolve_session_cwd(&state, &spec), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn readme_symlink_escape_is_blocked_and_read_is_bounded() {
        let tmp = std::env::temp_dir().join(format!("ae-pfs-sec-{}", uuid::Uuid::now_v7().simple()));
        let proj_dir = tmp.join("project");
        let outside_file = tmp.join("secret.txt");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(&outside_file, "TOP_SECRET_OUTSIDE").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_file, proj_dir.join("README.md")).unwrap();
        }

        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let prj = Project {
            id: "prj-sec".into(),
            name: "SecProj".into(),
            description: String::new(),
            category: String::new(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: Some(proj_dir.to_string_lossy().into_owned()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: Default::default(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        store.create_project(prj).unwrap();
        let state = AppState::new(cfg, store);

        let info = inspect_project_workspace(&state, "prj-sec", None).unwrap();
        #[cfg(unix)]
        assert!(
            info.readme.is_none(),
            "README.md symlink escaping project root must not be read"
        );

        // Large file preview is strictly bounded
        let big = proj_dir.join("big.txt");
        std::fs::write(&big, vec![b'A'; 600 * 1024]).unwrap();
        let preview = read_file_preview_inner(&big, "big.txt".into(), 1024 * 1024).unwrap();
        assert!(preview.truncated);
        assert_eq!(preview.content.len(), MAX_README_READ_CAP_BYTES);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inspect_project_code_lists_nested_repo_files_touched_changes_and_multi_repo_roots() {
        let tmp = std::env::temp_dir().join(format!("ae-code-view-{}", uuid::Uuid::now_v7().simple()));
        let repo_a = tmp.join("repo-alpha");
        let repo_b = tmp.join("repo-beta");
        std::fs::create_dir_all(repo_a.join("src/nested")).unwrap();
        std::fs::create_dir_all(repo_b.join("lib")).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(dir).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };

        git(&repo_a, &["init", "-b", "main"]);
        git(&repo_a, &["config", "user.name", "Test"]);
        git(&repo_a, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo_a.join("src/nested/main.rs"), "fn main() {}\n").unwrap();
        git(&repo_a, &["add", "-A"]);
        git(&repo_a, &["commit", "-m", "init alpha"]);

        // Modify a nested tracked file AND add a brand-new untracked nested file
        std::fs::write(repo_a.join("src/nested/main.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
        std::fs::write(repo_a.join("src/nested/new_mod.rs"), "pub fn added() {}\n").unwrap();

        git(&repo_b, &["init", "-b", "main"]);
        git(&repo_b, &["config", "user.name", "Test"]);
        git(&repo_b, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo_b.join("lib/helper.ts"), "export const ok = true;\n").unwrap();
        git(&repo_b, &["add", "-A"]);
        git(&repo_b, &["commit", "-m", "init beta"]);

        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let prj = Project {
            id: "prj-code".into(),
            name: "MultiRepo".into(),
            description: String::new(),
            category: String::new(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: Some(repo_a.to_string_lossy().into_owned()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![metrodeck_protocol::ProjectResource {
                id: "res-beta".into(),
                kind: ProjectResourceKind::GitRepo,
                label: "repo-beta".into(),
                target: repo_b.to_string_lossy().into_owned(),
                metadata: Default::default(),
            }],
            metadata: Default::default(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        store.create_project(prj).unwrap();
        let state = AppState::new(cfg, store);

        let overview = inspect_project_code(&state, "prj-code", None).unwrap();
        assert_eq!(overview.repos.len(), 2);
        assert!(overview.files.iter().any(|f| f.rel_path == "src/nested/main.rs"));
        assert!(overview.files.iter().any(|f| f.rel_path == "src/nested/new_mod.rs"));
        assert!(overview.working_changes.iter().any(|c| c.rel_path == "src/nested/main.rs" && c.status == "M"));
        assert!(overview.working_changes.iter().any(|c| c.rel_path == "src/nested/new_mod.rs" && c.status == "U"));
        assert!(overview.recent_changes.iter().any(|c| c.rel_path == "src/nested/main.rs"));

        let diff_mod = read_project_code_diff(&state, "prj-code", None, "src/nested/main.rs", Some("working"), None).unwrap();
        assert!(diff_mod.diff.contains("println!"));

        let diff_new = read_project_code_diff(&state, "prj-code", None, "src/nested/new_mod.rs", Some("working"), None).unwrap();
        assert!(diff_new.diff.contains("+pub fn added()"));

        let beta_id = overview.repos[1].id.clone();
        let beta_overview = inspect_project_code(&state, "prj-code", Some(&beta_id)).unwrap();
        assert!(beta_overview.files.iter().any(|f| f.rel_path == "lib/helper.ts"));
        let beta_file = read_project_file_in_repo(&state, "prj-code", Some(&beta_id), "lib/helper.ts").unwrap();
        assert!(beta_file.content.contains("export const ok = true"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn app_r7_h3_blocks_sensitive_paths_in_bindings_worktree_and_entity_seed() {
        let tmp = std::env::temp_dir().join(format!("ae-h3-sec-{}", uuid::Uuid::now_v7().simple()));
        let creds = tmp.join("credentials");
        std::fs::create_dir_all(&creds).unwrap();
        std::fs::create_dir_all(tmp.join("workspaces")).unwrap();
        let state = AppState::new(
            AppConfig {
                credentials_dir: creds.clone(),
                workspaces_dir: tmp.join("workspaces"),
                db_path: tmp.join("test.db"),
                ..AppConfig::default()
            },
            Store::open_in_memory().unwrap(),
        );

        let mut proj = daemon_test_project("prj-h3", "H3 Proj", None);
        proj.infra_bindings = vec![metrodeck_protocol::ProjectInfraBinding {
            infra_id: "daemon-evil".into(),
            label: None,
            workspace_path: Some(creds.to_string_lossy().into_owned()),
            allocation_mode: None,
            tags: vec![],
        }];
        state.store.create_project(proj.clone()).unwrap();

        // Sensitive binding workspace_path must be ignored and fall back to derived workspaces_dir.
        let resolved = project_root_on_daemon(&state, &proj, Some("daemon-evil")).unwrap();
        assert_ne!(resolved, creds);
        assert!(resolved.starts_with(tmp.join("workspaces")));

        // Sensitive spec.worktree_path (/etc and credentials_dir) must not be returned by resolve_session_cwd.
        let mut spec = session_cwd_test_spec("agt-h3", Some("prj-h3"));
        spec.infra_id = Some("daemon-evil".into());
        spec.worktree_path = Some("/etc".into());
        let cwd = resolve_session_cwd(&state, &spec).unwrap();
        assert_ne!(cwd, "/etc");
        assert!(Path::new(&cwd).starts_with(tmp.join("workspaces")));

        // Sensitive entity.attributes["workspace_seed"] must not be used when no project is linked.
        let mut attrs = serde_json::Map::new();
        attrs.insert("workspace_seed".into(), serde_json::json!(creds.to_string_lossy()));
        state
            .store
            .upsert_entity(metrodeck_protocol::UpsertEntityRequest {
                id: Some("agt-h3-orphan".into()),
                kind: metrodeck_protocol::EntityKind::Agent,
                name: "orphan".into(),
                status: metrodeck_protocol::EntityStatus::Idle,
                parent_id: None,
                labels: Default::default(),
                attributes: serde_json::Value::Object(attrs),
            })
            .unwrap();
        let orphan_spec = session_cwd_test_spec("agt-h3-orphan", None);
        assert_eq!(resolve_session_cwd(&state, &orphan_spec), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn app_r7_m2_blocks_symlinks_gitdir_escape_and_strips_remote_url_userinfo() {
        let tmp = std::env::temp_dir().join(format!("ae-m2-sec-{}", uuid::Uuid::now_v7().simple()));
        let proj_dir = tmp.join("project");
        let outside_dir = tmp.join("outside-secret-dir");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::write(outside_dir.join("secret.txt"), "line1\nline2\nline3\n").unwrap();

        // 1. strip_url_userinfo strips user:pass@ and token@ credentials
        assert_eq!(
            strip_url_userinfo("https://ghp_secret123@github.com/org/repo.git"),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            strip_url_userinfo("https://alice:hunter2@gitlab.example.com/team/app.git"),
            "https://gitlab.example.com/team/app.git"
        );
        assert_eq!(
            strip_url_userinfo("git@github.com:org/repo.git"),
            "git@github.com:org/repo.git"
        );

        // 2. read_git_metadata rejects out-of-root gitdir pointers and strips userinfo from valid config
        let evil_wt = proj_dir.join("evil-wt");
        std::fs::create_dir_all(&evil_wt).unwrap();
        std::fs::write(evil_wt.join(".git"), "gitdir: /etc\n").unwrap();
        assert!(read_git_metadata_bounded(&evil_wt, Some(&proj_dir)).is_none());

        let valid_repo = proj_dir.join("valid-repo");
        std::fs::create_dir_all(valid_repo.join(".git")).unwrap();
        std::fs::write(valid_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            valid_repo.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://user:secret_tok@github.com/org/repo.git\n",
        )
        .unwrap();
        let (_, branch, remote) = read_git_metadata_bounded(&valid_repo, Some(&proj_dir)).unwrap();
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(remote.as_deref(), Some("https://github.com/org/repo.git"));

        // 3. inspect_project_workspace does not follow out-of-root directory symlinks
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_dir, proj_dir.join("escape-dir")).unwrap();
            std::os::unix::fs::symlink(
                outside_dir.join("secret.txt"),
                proj_dir.join("escape-file.txt"),
            )
            .unwrap();
        }
        let state = AppState::new(
            AppConfig {
                credentials_dir: tmp.join("credentials"),
                workspaces_dir: tmp.join("workspaces"),
                db_path: tmp.join("test.db"),
                ..AppConfig::default()
            },
            Store::open_in_memory().unwrap(),
        );
        let prj = daemon_test_project("prj-m2", "M2", Some(&proj_dir.to_string_lossy()));
        state.store.create_project(prj).unwrap();
        let info = inspect_project_workspace(&state, "prj-m2", None).unwrap();
        #[cfg(unix)]
        {
            let dir_entry = info.entries.iter().find(|e| e.name == "escape-dir").unwrap();
            assert_eq!(dir_entry.kind, "symlink");
            assert!(
                dir_entry.child_count.is_none(),
                "must not read child_count of symlinked outside directory"
            );
            assert!(!dir_entry.is_git_repo);

            // 4. count_untracked_file_lines_bounded skips symlinks
            assert_eq!(count_untracked_file_lines_bounded(&proj_dir, "escape-file.txt"), 0);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

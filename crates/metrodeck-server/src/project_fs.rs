//! Read-only Project Workspace Inspector & Navigable Subfolder / Sub-Repo Explorer.
//!
//! Strictly sandboxed to the resolved canonical local root directory of a Project so
//! path-traversal (`..`) or symlink escapes outside the project folder are impossible.

use std::fs;
use std::path::{Component, Path, PathBuf};

use metrodeck_protocol::Project;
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
const MAX_README_BYTES: usize = 24 * 1024;
const MAX_README_READ_CAP_BYTES: usize = 512 * 1024;
const MAX_FILE_PREVIEW_BYTES: usize = 128 * 1024;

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

/// Resolve the local root folder for a Project (returns `(is_local, Option<PathBuf>)`).
pub fn resolve_project_local_root(project: &Project) -> (bool, Option<PathBuf>) {
    if let Some(local) = project
        .metadata
        .get("git_local_path")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !looks_like_remote_url(s))
    {
        return (true, Some(expand_tilde(local)));
    }
    if let Some(seed) = project
        .workspace_seed
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !looks_like_remote_url(seed) {
            return (true, Some(expand_tilde(seed)));
        }
        return (false, None);
    }
    (false, None)
}

/// Host-aware local folder resolver: falls back to THIS daemon's cloned repo under
/// `state.config.workspaces_dir` when synced `git_local_path`/`workspace_seed` points to another machine.
pub fn resolve_project_local_root_for_state(
    state: &AppState,
    project: &Project,
) -> (bool, Option<PathBuf>) {
    let (is_local, root_opt) = resolve_project_local_root(project);
    if let Some(ref p) = root_opt {
        if p.is_dir() {
            return (true, root_opt);
        }
    }
    if let Some(host_repo) = crate::git::resolve_project_repo_dir_for_state(state, project) {
        return (true, Some(host_repo));
    }
    (is_local, root_opt)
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

/// Fast Git metadata reader: handles both normal `.git/` dirs and worktree `.git` files.
fn read_git_metadata(dir: &Path) -> Option<(bool, Option<String>, Option<String>)> {
    let dot_git = dir.join(".git");
    if !dot_git.exists() {
        return None;
    }

    let (is_worktree, git_dir) = if dot_git.is_dir() {
        (false, dot_git)
    } else if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let line = content.lines().find(|l| l.starts_with("gitdir:"))?;
        let raw_dir = line.trim_start_matches("gitdir:").trim();
        let p = PathBuf::from(raw_dir);
        let resolved = if p.is_absolute() { p } else { dir.join(p) };
        (true, resolved)
    } else {
        return None;
    };

    // Read HEAD -> branch name (or short detached SHA)
    let branch = fs::read_to_string(git_dir.join("HEAD")).ok().and_then(|head| {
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

    // Read origin URL from git_dir/config or commondir/config (for worktrees)
    let config_path = if git_dir.join("config").is_file() {
        Some(git_dir.join("config"))
    } else if let Ok(common) = fs::read_to_string(git_dir.join("commondir")) {
        let c = PathBuf::from(common.trim());
        let resolved_common = if c.is_absolute() { c } else { git_dir.join(c) };
        let cfg = resolved_common.join("config");
        if cfg.is_file() {
            Some(cfg)
        } else {
            None
        }
    } else {
        None
    };

    let remote_url = config_path.and_then(|cfg| parse_origin_url(&cfg));

    Some((is_worktree, branch, remote_url))
}

fn parse_origin_url(config_path: &Path) -> Option<String> {
    let text = fs::read_to_string(config_path).ok()?;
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
                        return Some(u.to_string());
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

    if let Some((is_worktree, branch, remote_url)) = read_git_metadata(dir) {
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
    let root_str = canonical_root.to_string_lossy().into_owned();
    let root_name = canonical_root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| root_str.clone());

    let (current_subpath, target_dir) =
        resolve_sandboxed_subpath(&canonical_root, subpath.unwrap_or(""))?;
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
            let meta = fs::metadata(&path).ok();
            let modified_at = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .map(DateTime::<Utc>::from);

            let is_dir = ft.is_dir() || (ft.is_symlink() && meta.as_ref().map(|m| m.is_dir()).unwrap_or(false));
            let kind = if is_dir {
                "dir"
            } else if ft.is_symlink() {
                "symlink"
            } else {
                "file"
            };

            if !is_dir && fname.eq_ignore_ascii_case("readme.md") {
                readme_candidate = Some((rel_path.clone(), path.clone()));
            }

            let (is_git_repo, is_worktree, git_branch) = if is_dir {
                match read_git_metadata(&path) {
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
                size_bytes: if is_dir { None } else { meta.map(|m| m.len()) },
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
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;
    let (_, local_root_opt) = resolve_project_local_root_for_state(state, &project);
    let local_root = local_root_opt
        .filter(|p| p.is_dir())
        .ok_or_else(|| "project has no accessible local folder".to_string())?;
    let canonical_root = fs::canonicalize(&local_root).unwrap_or(local_root);
    let (normalized, target) = resolve_sandboxed_subpath(&canonical_root, subpath)?;
    read_file_preview_inner(&target, normalized, MAX_FILE_PREVIEW_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_store::Store;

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
}

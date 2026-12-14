//! Branch-first Code Review & Approval Pipeline for Agent Sessions.
//!
//! When a project enables `git_pipeline_mode = "branch_approval"`:
//! 1. Agent tmux sessions run with an isolated `git` shim that blocks direct `git push` and
//!    instructs the agent to use the `submit_code_review` MCP tool instead.
//! 2. `submit_code_review` ensures edits live on a clean feature branch (`ae/<slug>-<hash>`),
//!    commits uncommitted changes, builds a structured diff + file stats summary, and creates a
//!    durable `ApprovalItem` (`ApprovalKind::CodeReview`) linked to both the session and project.
//! 3. The operator can review the diff in Inbox (`/approvals?id=...`), in the integrated Code &
//!    PR Review view (`/code?review=...`), inside VS Code, or directly from the session bar — and
//!    approve to run the trusted host continuation (`create_pr`, `merge_and_push`, `push_branch`,
//!    or `merge_local`) using isolated MetroDeck Git credentials, or request changes which feeds
//!    review feedback directly back into the agent's session.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use metrodeck_protocol::{
    AiProviderKind, ApprovalContinuation, ApprovalItem, ApprovalKind, ApprovalStatus, Project,
};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;
use uuid::Uuid;

use crate::integrations::{git_api_base_url, GitCredentialBundle};
use crate::project_fs::{resolve_project_local_root, resolve_project_local_root_for_state};
use crate::state::AppState;

const MAX_DIFF_PREVIEW_BYTES: usize = 96 * 1024;
const PROTECTED_BRANCHES: &[&str] = &["main", "master", "develop", "production", "release"];

pub const PIPELINE_MODE_DIRECT: &str = "direct";
pub const PIPELINE_MODE_BRANCH_APPROVAL: &str = "branch_approval";

/// Read the active git pipeline mode for a project (`"branch_approval"` by default, or `"direct"`).
pub fn project_git_pipeline_mode(project: &Project) -> &'static str {
    match project
        .metadata
        .get("git_pipeline_mode")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("direct") => PIPELINE_MODE_DIRECT,
        Some("branch_approval") | Some("pr_approval") | Some("pr") | Some("protected") | None
        | Some("") => PIPELINE_MODE_BRANCH_APPROVAL,
        _ => PIPELINE_MODE_BRANCH_APPROVAL,
    }
}

/// Find the real system `git` binary (skipping any `metrodeck` shim directory).
pub fn find_real_git_binary() -> String {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let dir_str = dir.to_string_lossy();
            if dir_str.contains("/credentials/") && dir_str.ends_with("/bin") {
                continue;
            }
            let cand = dir.join("git");
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    "/usr/bin/git".to_string()
}

/// Path to the live pipeline-mode state file for a project.
///
/// The `git` push-guard shim reads this file on every `git` invocation (when `AE_PIPELINE_MODE_FILE`
/// is set) so toggling Direct <-> Branch Approval in the UI takes effect immediately inside
/// already-running agent shells without restarting tmux.
pub fn pipeline_mode_file_path(credentials_dir: &Path, project_id: &str) -> PathBuf {
    let safe_id: String = project_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let _ = std::fs::create_dir_all(credentials_dir);
    let root = credentials_dir
        .canonicalize()
        .unwrap_or_else(|_| {
            std::env::current_dir()
                .map(|d| d.join(credentials_dir))
                .unwrap_or_else(|_| credentials_dir.to_path_buf())
        });
    root.join("_pipeline_modes").join(format!("{safe_id}.mode"))
}

pub fn write_pipeline_mode_file(
    credentials_dir: &Path,
    project_id: &str,
    mode: &str,
) -> Result<PathBuf, String> {
    let path = pipeline_mode_file_path(credentials_dir, project_id);
    if let Some(parent) = path.parent() {
        if let Ok(meta) = std::fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing symlinked pipeline mode directory {}",
                    parent.display()
                ));
            }
        }
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create pipeline mode dir {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    crate::net_security::write_secret_file_atomic(&path, format!("{mode}\n").as_bytes())?;
    Ok(path)
}

/// Install the lightweight `git` guard shim inside `<profile_root>/bin/git`.
///
/// When `AE_GIT_PIPELINE_MODE=branch_approval` is set in the session env (or updated live via
/// `AE_PIPELINE_MODE_FILE` / `tmux set-environment`):
/// - Any direct `git push` or `git send-pack` is cleanly blocked with actionable guidance pointing to `submit_code_review`.
/// - Any direct `git update-ref`, `git -c alias.*`, or `git --git-dir` bypass is cleanly blocked.
/// - Any direct `git commit`, `git merge`, `git rebase`, or `git cherry-pick` while HEAD is on a
///   protected branch (`main`, `master`, `develop`, `production`, `release`) is cleanly blocked so
///   PR mode genuinely isolates changes off the base branch.
/// When switched to `direct`, all git commands transparently `exec` the real system `git` binary.
pub fn ensure_git_pipeline_shim(profile_root: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(profile_root)
        .map_err(|e| format!("create shim profile dir {}: {e}", profile_root.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(profile_root, std::fs::Permissions::from_mode(0o700));
    }
    let bin_dir = profile_root.join("bin");
    std::fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("create shim bin dir {}: {e}", bin_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700));
    }
    let shim_path = bin_dir.join("git");
    let script = r#"#!/usr/bin/env sh
REAL_GIT="${AE_REAL_GIT:-/usr/bin/git}"
if [ ! -x "$REAL_GIT" ]; then
  REAL_GIT="/usr/bin/git"
fi

MODE="${AE_GIT_PIPELINE_MODE:-branch_approval}"
if [ -n "${AE_PIPELINE_MODE_FILE:-}" ] && [ -f "$AE_PIPELINE_MODE_FILE" ]; then
  FILE_MODE="$(tr -d ' \t\r\n' < "$AE_PIPELINE_MODE_FILE" 2>/dev/null || true)"
  if [ -n "$FILE_MODE" ]; then
    MODE="$FILE_MODE"
  fi
fi

if [ "$MODE" = "branch_approval" ]; then
  # Scan args past global git flags (-C dir, -c k=v, etc.) to find the subcommand,
  # block alias/--git-dir bypasses, and capture any -C <dir> target for protected-branch checks.
  SUBCMD=""
  GIT_C_DIR=""
  SKIP_NEXT=""
  for arg in "$@"; do
    if [ -n "$SKIP_NEXT" ]; then
      if [ "$SKIP_NEXT" = "-C" ]; then
        GIT_C_DIR="$arg"
      elif [ "$SKIP_NEXT" = "-c" ] || [ "$SKIP_NEXT" = "--config-env" ]; then
        LOWER_CFG="$(printf '%s' "$arg" | tr '[:upper:]' '[:lower:]')"
        case "$LOWER_CFG" in
          alias.*)
            echo "[metrodeck pipeline] 'git -c alias.*' is blocked in Branch Approval (PR) mode to prevent pipeline bypass." >&2
            exit 1
            ;;
        esac
      fi
      SKIP_NEXT=""
      continue
    fi
    case "$arg" in
      -C)
        SKIP_NEXT="-C"
        continue
        ;;
      -C*)
        GIT_C_DIR="${arg#-C}"
        continue
        ;;
      -c)
        SKIP_NEXT="-c"
        continue
        ;;
      -c*)
        LOWER_CFG="$(printf '%s' "${arg#-c}" | tr '[:upper:]' '[:lower:]')"
        case "$LOWER_CFG" in
          alias.*)
            echo "[metrodeck pipeline] 'git -c alias.*' is blocked in Branch Approval (PR) mode to prevent pipeline bypass." >&2
            exit 1
            ;;
        esac
        continue
        ;;
      --config-env)
        SKIP_NEXT="--config-env"
        continue
        ;;
      --config-env=*)
        LOWER_CFG="$(printf '%s' "${arg#--config-env=}" | tr '[:upper:]' '[:lower:]')"
        case "$LOWER_CFG" in
          alias.*)
            echo "[metrodeck pipeline] 'git --config-env alias.*' is blocked in Branch Approval (PR) mode to prevent pipeline bypass." >&2
            exit 1
            ;;
        esac
        continue
        ;;
      --git-dir|--git-dir=*)
        echo "[metrodeck pipeline] '--git-dir' override is blocked in Branch Approval (PR) mode. Use '-C <repo>' on a feature branch or call \`submit_code_review\`." >&2
        exit 1
        ;;
      --work-tree|--namespace)
        SKIP_NEXT="other"
        continue
        ;;
      -*)
        continue
        ;;
      *)
        SUBCMD="$arg"
        break
        ;;
    esac
  done

  if [ "$SUBCMD" = "push" ] || [ "$SUBCMD" = "send-pack" ]; then
    cat >&2 <<'EOF'
[metrodeck pipeline] Direct 'git push' / 'git send-pack' is blocked because this project is in Branch Approval (PR) mode.
Instead of pushing directly:
  1. Ensure your changes are saved/committed on a feature branch (or let MetroDeck create one).
  2. Call the MCP tool `submit_code_review` with a clear title and summary.
  3. The operator will review your diff in Inbox / Code View and approve the merge, push, or PR.
EOF
    exit 1
  fi

  if [ "$SUBCMD" = "update-ref" ]; then
    cat >&2 <<'EOF'
[metrodeck pipeline] Direct 'git update-ref' is blocked because this project is in Branch Approval (PR) mode.
Commit on an isolated feature branch and call the MCP tool `submit_code_review` instead.
EOF
    exit 1
  fi

  case "$SUBCMD" in
    commit|merge|rebase|cherry-pick)
      if [ -n "$GIT_C_DIR" ]; then
        CUR_BRANCH="$("$REAL_GIT" -C "$GIT_C_DIR" symbolic-ref --short HEAD 2>/dev/null || true)"
      else
        CUR_BRANCH="$("$REAL_GIT" symbolic-ref --short HEAD 2>/dev/null || true)"
      fi
      case "$CUR_BRANCH" in
        main|master|develop|production|release)
          cat >&2 <<EOF
[metrodeck pipeline] Direct 'git $SUBCMD' on protected branch '$CUR_BRANCH' is blocked because this project is in Branch Approval (PR) mode.
Instead of mutating '$CUR_BRANCH' directly:
  1. Create or switch to an isolated feature branch first: git checkout -b ae/<feature-slug>
  2. Commit your changes on that branch and call the MCP tool \`submit_code_review\`.
  (Or call \`submit_code_review\` directly with uncommitted edits — MetroDeck will isolate them onto a feature branch automatically.)
EOF
          exit 1
          ;;
      esac
      ;;
  esac
fi

exec "$REAL_GIT" "$@"
"#;
    // This path is on the PATH of every agent shell, so it may be mid-`exec` at any moment and
    // is rewritten on every agent spawn. Writing it in place would truncate a live binary:
    // a concurrent exec can fail with ETXTBSY, or read a PARTIAL script — and a partial script
    // may not contain the push guard below, letting a `git push` slip past branch approval.
    // Write a private temp file, make it executable, then rename it over the live path: rename
    // is atomic, so an exec sees either the old complete shim or the new one, never a torn one.
    if shim_is_current(&shim_path, script) {
        return Ok(bin_dir);
    }
    let tmp_path = bin_dir.join(format!(
        ".git.{}.{}.tmp",
        std::process::id(),
        SHIM_WRITE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&tmp_path)
            .map_err(|e| format!("create git shim {}: {e}", tmp_path.display()))?;
        if let Err(e) = f.write_all(script.as_bytes()) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("write git shim {}: {e}", tmp_path.display()));
        }
        drop(f);
        if let Err(e) = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o700))
        {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("chmod git shim {}: {e}", tmp_path.display()));
        }
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp_path, script)
            .map_err(|e| format!("write git shim {}: {e}", tmp_path.display()))?;
    }
    if let Err(e) = std::fs::rename(&tmp_path, &shim_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("install git shim {}: {e}", shim_path.display()));
    }
    Ok(bin_dir)
}

static SHIM_WRITE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// True when the installed shim already matches `script` and is owner-executable (`0700`), so the
/// common case (the shim is rewritten on every agent spawn) does no filesystem churn at all.
fn shim_is_current(shim_path: &Path, script: &str) -> bool {
    let Ok(existing) = std::fs::read_to_string(shim_path) else {
        return false;
    };
    if existing != script {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        return std::fs::metadata(shim_path)
            .map(|m| (m.permissions().mode() & 0o777) == 0o700)
            .unwrap_or(false);
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct SubmitCodeReviewRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub branch_name: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub commit_message: Option<String>,
    #[serde(default)]
    pub repo_subpath: Option<String>,
    /// Desired host action on approval: `"create_pr"` | `"merge_and_push"` | `"push_branch"` | `"merge_local"`.
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeReviewFileStat {
    pub path: String,
    pub status: String,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeReviewCommitSummary {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub author: String,
    pub date: String,
}

async fn run_git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let real_git = find_real_git_binary();
    let out = Command::new(&real_git)
        .args([
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "diff.external=",
            "-c",
            "core.sshCommand=false",
        ])
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .map_err(|e| format!("git {:?} failed to execute: {e}", args))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("git {} failed: {detail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

async fn run_git_with_creds(
    repo: &Path,
    args: &[&str],
    bundle: Option<&GitCredentialBundle>,
) -> Result<String, String> {
    let real_git = find_real_git_binary();
    let mut cmd = Command::new(&real_git);
    cmd.args([
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "diff.external=",
        "-c",
        "core.sshCommand=false",
    ])
    .arg("-C")
    .arg(repo)
    .args(args)
    .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(gb) = bundle {
        for (k, v) in &gb.env {
            cmd.env(k, v);
        }
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("git {:?} failed to execute: {e}", args))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("git {} failed: {detail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

async fn git_ref_exists(repo: &Path, rev: &str) -> bool {
    run_git(repo, &["rev-parse", "--verify", "--quiet", rev])
        .await
        .is_ok()
}

fn is_git_worktree_dir(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    if dot_git.is_dir() {
        return true;
    }
    if dot_git.is_file() {
        // Distinguish real worktree (.git pointing to a gitdir) from bare container (.bare)
        return !dir.join(".bare").is_dir();
    }
    false
}

/// Smartly resolve which Git worktree directory inside `project` should be reviewed:
/// 1. Explicit `repo_subpath` if provided.
/// 2. Project root itself if it's a normal git worktree.
/// 3. Immediate worktrees/sub-repos (including Clawtree `.bare` layouts): prefers the repo with
///    uncommitted changes, then one on a non-main branch, then `main`, then the first repo found.
pub async fn resolve_repo_for_project(
    state: &AppState,
    project: &Project,
    repo_subpath: Option<&str>,
) -> Result<PathBuf, String> {
    // Host-aware, matching `inspect_project_workspace` in `project_fs`. The plain
    // `resolve_project_local_root` reads only `git_local_path` and `workspace_seed`, so a project
    // with neither resolved to nothing and code delivery failed outright with "no accessible local
    // folder" — before it had even looked at a repo. Four projects on one host were in that state,
    // which made `submit_code_review` non-functional for all of them.
    //
    // The `_for_state` variant adds the step that was missing: this daemon's own clone under
    // `workspaces_dir`, found by project slug. A project whose seed names a path on another
    // machine resolves the same way, which is the case the fallback was written for.
    let (is_local, root_opt) = resolve_project_local_root_for_state(state, project);
    let root = root_opt
        .filter(|_| is_local)
        .filter(|p| p.is_dir())
        .ok_or_else(|| format!("project '{}' has no accessible local folder", project.name))?;
    let canon_root = std::fs::canonicalize(&root).unwrap_or(root);

    if let Some(sub) = repo_subpath.map(str::trim).filter(|s| !s.is_empty()) {
        if sub.contains('\0') || sub.contains('\\') {
            return Err(format!("invalid repo_subpath '{sub}'"));
        }
        let mut rel = PathBuf::new();
        for comp in Path::new(sub).components() {
            match comp {
                std::path::Component::Normal(seg) => rel.push(seg),
                _ => {
                    return Err(format!(
                        "repo_subpath '{sub}' must be a clean relative path without traversal"
                    ));
                }
            }
        }
        if rel.as_os_str().is_empty() {
            return Err(format!("invalid repo_subpath '{sub}'"));
        }
        let mut cur = canon_root.clone();
        for comp in rel.components() {
            cur.push(comp.as_os_str());
            let meta = std::fs::symlink_metadata(&cur).map_err(|_| {
                format!(
                    "subpath '{sub}' inside project '{}' does not exist",
                    project.name
                )
            })?;
            if meta.file_type().is_symlink() {
                let resolved_link = std::fs::canonicalize(&cur).map_err(|_| {
                    format!(
                        "subpath '{sub}' inside project '{}' contains an invalid symlink",
                        project.name
                    )
                })?;
                if !resolved_link.starts_with(&canon_root) {
                    return Err(format!(
                        "subpath '{sub}' escapes project root via symlink"
                    ));
                }
            }
        }
        let canon_cand = std::fs::canonicalize(&cur).map_err(|_| {
            format!(
                "subpath '{sub}' inside project '{}' cannot be resolved",
                project.name
            )
        })?;
        if !canon_cand.starts_with(&canon_root) {
            return Err(format!(
                "subpath '{sub}' escapes project '{}' root",
                project.name
            ));
        }
        if is_git_worktree_dir(&canon_cand) {
            return Ok(canon_cand);
        }
        return Err(format!(
            "subpath '{sub}' inside project '{}' is not a git worktree",
            project.name
        ));
    }

    if is_git_worktree_dir(&canon_root) {
        return Ok(canon_root);
    }

    // Collect candidate worktrees up to depth 2 (handles `.bare` worktrees & multi-repo folders)
    let mut candidates = Vec::new();
    collect_worktree_candidates(&canon_root, 2, &mut candidates);
    if candidates.is_empty() {
        return Err(format!(
            "no git repository worktree found inside '{}'",
            canon_root.display()
        ));
    }
    if candidates.len() == 1 {
        return Ok(candidates.remove(0));
    }

    // Score candidates: dirty working tree > non-protected branch > named "main" > first
    let mut best: Option<(i32, PathBuf)> = None;
    for cand in candidates {
        let mut score = 0;
        if let Ok(st) = run_git(&cand, &["status", "--porcelain"]).await {
            if !st.trim().is_empty() {
                score += 100;
            }
        }
        if let Ok(br) = run_git(&cand, &["rev-parse", "--abbrev-ref", "HEAD"]).await {
            let b = br.trim();
            if !b.is_empty() && !PROTECTED_BRANCHES.contains(&b) && b != "HEAD" {
                score += 40;
            }
        }
        if cand.file_name().and_then(|s| s.to_str()) == Some("main") {
            score += 10;
        }
        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, cand));
        }
    }

    Ok(best.unwrap().1)
}

fn collect_worktree_candidates(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() >= 32 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || matches!(name.as_str(), "node_modules" | "target" | "dist" | "build") {
            continue;
        }
        if is_git_worktree_dir(&p) {
            out.push(std::fs::canonicalize(&p).unwrap_or(p));
        } else {
            collect_worktree_candidates(&p, depth - 1, out);
        }
    }
}

async fn detect_base_branch(repo: &Path, explicit: Option<&str>, current: &str) -> String {
    if let Some(b) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return b.to_string();
    }
    if let Ok(sym) = run_git(repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await {
        if let Some(stripped) = sym.trim().strip_prefix("origin/") {
            if !stripped.is_empty() {
                return stripped.to_string();
            }
        }
    }
    for cand in ["main", "master"] {
        if git_ref_exists(repo, &format!("refs/heads/{cand}")).await
            || git_ref_exists(repo, &format!("refs/remotes/origin/{cand}")).await
        {
            return cand.to_string();
        }
    }
    if !current.is_empty() && current != "HEAD" {
        current.to_string()
    } else {
        "main".to_string()
    }
}

fn sanitize_branch_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '/') && !last_dash && !out.is_empty()
        {
            out.push(if ch == '/' { '/' } else { '-' });
            last_dash = true;
        }
    }
    out.trim_matches(|c| c == '-' || c == '/').chars().take(48).collect()
}

/// Locate the existing git worktree directory that currently has `target_branch` checked out,
/// if any (so merging from a linked feature worktree into `main` merges inside `main`'s worktree
/// instead of failing with `fatal: 'main' is already used by worktree`).
async fn find_worktree_for_branch(repo: &Path, target_branch: &str) -> Option<PathBuf> {
    let raw = run_git(repo, &["worktree", "list", "--porcelain"])
        .await
        .ok()?;
    let target_ref = format!("refs/heads/{target_branch}");
    let mut current_wt: Option<PathBuf> = None;
    for line in raw.lines() {
        if let Some(path_str) = line.strip_prefix("worktree ") {
            current_wt = Some(PathBuf::from(path_str.trim()));
        } else if let Some(branch_ref) = line.strip_prefix("branch ") {
            if branch_ref.trim() == target_ref {
                if let Some(ref wt) = current_wt {
                    if wt.is_dir() {
                        return Some(wt.clone());
                    }
                }
            }
        } else if line.trim().is_empty() {
            current_wt = None;
        }
    }
    None
}

/// Opinionated per-session git worktree provisioning:
/// When a project has a local Git repository (especially Clawtree `.bare` GitHub/GitLab clones),
/// automatically create a dedicated sibling worktree + branch (`ae/<slug>-<short>`) for each
/// newly spawned agent session so parallel agents never clobber `main` or each other's files.
///
/// Returns `Ok(None)` cleanly if the project has no local git repo or an unborn repo (0 commits).
pub async fn provision_session_worktree(
    state: &AppState,
    project: &Project,
    session_name: &str,
    explicit_branch: Option<&str>,
) -> Result<Option<(PathBuf, String)>, String> {
    let Ok(repo) = resolve_repo_for_project(state, project, None).await else {
        return Ok(None);
    };
    // Combine HEAD verification, current branch lookup, and ref snapshot in parallel so worktree
    // provisioning avoids 6 sequential `git` process forks on every agent start.
    let (head_check, refs_out, origin_head_out) = tokio::join!(
        run_git(&repo, &["rev-parse", "--verify", "--abbrev-ref", "HEAD"]),
        run_git(
            &repo,
            &["for-each-ref", "--format=%(refname)", "refs/heads", "refs/remotes/origin"],
        ),
        run_git(&repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]),
    );

    // Unborn repo (0 commits) cannot spawn linked worktrees off HEAD yet — fall back gracefully.
    let Ok(cur_branch_raw) = head_check else {
        return Ok(None);
    };
    let cur_branch = cur_branch_raw.trim().to_string();
    let refs: std::collections::HashSet<String> = refs_out
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();

    let base_branch = origin_head_out
        .ok()
        .and_then(|sym| sym.trim().strip_prefix("origin/").map(str::to_string))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ["main", "master"].into_iter().find_map(|cand| {
                if refs.contains(&format!("refs/heads/{cand}"))
                    || refs.contains(&format!("refs/remotes/origin/{cand}"))
                {
                    Some(cand.to_string())
                } else {
                    None
                }
            })
        })
        .unwrap_or_else(|| {
            if !cur_branch.is_empty() && cur_branch != "HEAD" {
                cur_branch.clone()
            } else {
                "main".to_string()
            }
        });

    let start_ref = if refs.contains(&format!("refs/heads/{base_branch}")) {
        base_branch.clone()
    } else if refs.contains(&format!("refs/remotes/origin/{base_branch}")) {
        format!("origin/{base_branch}")
    } else {
        "HEAD".to_string()
    };

    let short = &Uuid::new_v4().simple().to_string()[..6];
    let slug = {
        let s = sanitize_branch_slug(session_name).replace('/', "-");
        let trimmed = s.trim_matches('-');
        if trimmed.is_empty() {
            "session".to_string()
        } else {
            trimmed.chars().take(32).collect()
        }
    };

    let mut branch = if let Some(exp) = explicit_branch
        .map(sanitize_branch_slug)
        .filter(|s| !s.is_empty())
    {
        if PROTECTED_BRANCHES.contains(&exp.as_str()) {
            format!("ae/{slug}-{short}")
        } else {
            exp
        }
    } else {
        format!("ae/{slug}-{short}")
    };
    if refs.contains(&format!("refs/heads/{branch}")) {
        let extra = &Uuid::new_v4().simple().to_string()[..4];
        branch = format!("{branch}-{extra}");
    }
    crate::git::validate_git_ref_or_remote(&branch, "branch")?;

    let folder_name = format!("wt-{slug}-{short}");
    let wt_path = if let Some(parent) = repo.parent() {
        if parent.join(".bare").is_dir() && parent.join(".git").is_file() {
            // Clawtree `.bare` layout: sibling worktree right beside `main/`
            parent.join(&folder_name)
        } else {
            let repo_name = repo
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("repo");
            let wt_root = parent.join(".metrodeck-worktrees").join(repo_name);
            let _ = std::fs::create_dir_all(&wt_root);
            wt_root.join(&folder_name)
        }
    } else {
        return Ok(None);
    };

    let wt_str = wt_path.to_string_lossy().into_owned();
    run_git(
        &repo,
        &["worktree", "add", "-b", &branch, &wt_str, &start_ref],
    )
    .await?;

    let canon = std::fs::canonicalize(&wt_path).unwrap_or(wt_path);
    Ok(Some((canon, branch)))
}

/// Safely prune an isolated session worktree when the session is deleted, ONLY if:
/// 1. The session owned an isolated worktree (not `Shared`),
/// 2. No other active session shares that worktree path,
/// 3. The path is a linked git worktree (`.git` file, never a primary `.git/` repo), and
/// 4. The working tree is completely clean (never destroys uncommitted user/agent edits).
/// Branches with commits ahead of `base_branch` are preserved safely in git history.
pub async fn cleanup_session_worktree(
    spec: &metrodeck_protocol::AgentSessionSpec,
    all_sessions: &[metrodeck_protocol::AgentSessionSpec],
) {
    if spec.worktree_mode != metrodeck_protocol::WorktreeMode::Isolated {
        return;
    }
    let Some(ref wt_str) = spec.worktree_path else {
        return;
    };
    let wt_path = PathBuf::from(wt_str);
    if !wt_path.is_dir() || !wt_path.join(".git").is_file() {
        return;
    }
    // Never remove if another active session shares this worktree
    let shared_elsewhere = all_sessions.iter().any(|other| {
        other.entity_id != spec.entity_id
            && (other.worktree_path.as_deref() == Some(wt_str.as_str())
                || other.shared_worktree_agent_id.as_deref() == Some(spec.entity_id.as_str()))
    });
    if shared_elsewhere {
        return;
    }
    // Never remove dirty worktrees with uncommitted edits
    let dirty = !run_git(&wt_path, &["status", "--porcelain"])
        .await
        .unwrap_or_default()
        .trim()
        .is_empty();
    if dirty {
        return;
    }

    let common_dir = run_git(&wt_path, &["rev-parse", "--git-common-dir"])
        .await
        .ok()
        .map(|s| {
            let p = PathBuf::from(s.trim());
            if p.is_relative() { wt_path.join(p) } else { p }
        });
    let current_branch = run_git(&wt_path, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "HEAD");
    let base_branch = detect_base_branch(&wt_path, None, current_branch.as_deref().unwrap_or("main")).await;
    let ahead = run_git(
        &wt_path,
        &["rev-list", "--count", &format!("{base_branch}..HEAD")],
    )
    .await
    .ok()
    .and_then(|s| s.trim().parse::<u64>().ok())
    .unwrap_or(1);

    let Some(common_repo) = common_dir.filter(|p| p.exists()) else {
        return;
    };
    if run_git(&common_repo, &["worktree", "remove", wt_str])
        .await
        .is_ok()
    {
        if ahead == 0 {
            if let Some(br) = current_branch.filter(|b| b.starts_with("ae/")) {
                let _ = run_git(&common_repo, &["branch", "-d", &br]).await;
            }
        }
    }
}

/// Core branch → commit → diff → approval pipeline.
pub async fn submit_code_review(
    state: &AppState,
    req: SubmitCodeReviewRequest,
) -> Result<(ApprovalItem, i64), String> {
    // Resolve project (explicit project_id, or via agent_id, or first available project)
    let agent_spec = req
        .agent_id
        .as_deref()
        .and_then(|id| state.store.get_agent_session(id).ok());

    let project_id = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| agent_spec.as_ref().and_then(|a| a.project_id.clone()))
        .ok_or_else(|| "project_id is required to submit a code review".to_string())?;

    let project = state
        .store
        .get_project(&project_id)
        .map_err(|e| format!("project '{project_id}' not found: {e}"))?;

    let repo = if req
        .repo_subpath
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        if let Some(wt) = agent_spec
            .as_ref()
            .and_then(|a| a.worktree_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_dir() && is_git_worktree_dir(p))
        {
            std::fs::canonicalize(&wt).unwrap_or(wt)
        } else {
            resolve_repo_for_project(state, &project, None).await?
        }
    } else {
        resolve_repo_for_project(state, &project, req.repo_subpath.as_deref()).await?
    };
    let repo_str = repo.to_string_lossy().into_owned();
    let repo_name = repo
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| project.name.clone());

    let initial_branch = run_git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "HEAD".into());
    if initial_branch != "HEAD" {
        crate::git::validate_git_ref_or_remote(&initial_branch, "branch")?;
    }

    if let Some(explicit_base) = req.base_branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        crate::git::validate_git_ref_or_remote(explicit_base, "base_branch")?;
    }
    let base_branch =
        detect_base_branch(&repo, req.base_branch.as_deref(), &initial_branch).await;
    crate::git::validate_git_ref_or_remote(&base_branch, "base_branch")?;

    let dirty_before = !run_git(&repo, &["status", "--porcelain"])
        .await
        .unwrap_or_default()
        .trim()
        .is_empty();

    // Determine target feature branch: NEVER keep a review submission on a protected base branch!
    let mut target_branch = if let Some(explicit) = req
        .branch_name
        .as_deref()
        .map(sanitize_branch_slug)
        .filter(|s| !s.is_empty())
    {
        explicit
    } else if PROTECTED_BRANCHES.contains(&initial_branch.as_str())
        || initial_branch == base_branch
        || initial_branch == "HEAD"
    {
        let seed = req
            .title
            .as_deref()
            .or(req.agent_name.as_deref())
            .or_else(|| agent_spec.as_ref().map(|a| a.name.as_str()))
            .unwrap_or("review");
        let slug = sanitize_branch_slug(seed);
        let slug = if slug.is_empty() { "changes".into() } else { slug };
        let short = &Uuid::new_v4().simple().to_string()[..6];
        format!("ae/{slug}-{short}")
    } else {
        initial_branch.clone()
    };

    if PROTECTED_BRANCHES.contains(&target_branch.as_str()) {
        let short = &Uuid::new_v4().simple().to_string()[..6];
        target_branch = format!("ae/review-{short}");
    }
    crate::git::validate_git_ref_or_remote(&target_branch, "branch")?;

    // Switch to or create the feature branch (preserving dirty working tree changes)
    if target_branch != initial_branch {
        if git_ref_exists(&repo, &format!("refs/heads/{target_branch}")).await {
            run_git(&repo, &["checkout", &target_branch]).await?;
        } else {
            run_git(&repo, &["checkout", "-b", &target_branch]).await?;
        }
    }

    // Stage & commit any uncommitted working tree edits so the review snapshot is clean
    let commit_msg = req
        .commit_message
        .as_deref()
        .or(req.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MetroDeck session changes")
        .to_string();

    if dirty_before {
        run_git(&repo, &["add", "-A"]).await?;
        // Double-check something is staged
        let has_staged = run_git(
            &repo,
            &["diff", "--no-ext-diff", "--no-textconv", "--cached", "--quiet"],
        )
        .await
        .is_err();
        if has_staged {
            let has_name = run_git(&repo, &["config", "user.name"])
                .await
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let has_email = run_git(&repo, &["config", "user.email"])
                .await
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if has_name && has_email {
                run_git(&repo, &["commit", "-m", &commit_msg]).await?;
            } else {
                run_git(
                    &repo,
                    &[
                        "-c",
                        "user.name=MetroDeck Agent",
                        "-c",
                        "user.email=agent@metrodeck.local",
                        "commit",
                        "-m",
                        &commit_msg,
                    ],
                )
                .await?;
            }
        }
    }

    let head_sha = run_git(&repo, &["rev-parse", "HEAD"])
        .await
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    // Compute comparison base ref
    let base_ref = if git_ref_exists(&repo, &format!("refs/heads/{base_branch}")).await {
        base_branch.clone()
    } else if git_ref_exists(&repo, &format!("refs/remotes/origin/{base_branch}")).await {
        format!("origin/{base_branch}")
    } else {
        base_branch.clone()
    };

    let merge_base = run_git(&repo, &["merge-base", &base_ref, "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let diff_base = if let Some(ref mb) = merge_base {
        if mb != &head_sha {
            mb.clone()
        } else if git_ref_exists(&repo, "HEAD~1").await {
            "HEAD~1".to_string()
        } else {
            // Empty tree hash
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_string()
        }
    } else if git_ref_exists(&repo, "HEAD~1").await {
        "HEAD~1".to_string()
    } else {
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_string()
    };

    // Collect commits on the branch
    let range = format!("{diff_base}..HEAD");
    let commits_raw = run_git(
        &repo,
        &[
            "log",
            "--max-count=30",
            "--format=%H%x1f%h%x1f%s%x1f%an%x1f%cI",
            &range,
        ],
    )
    .await
    .unwrap_or_default();

    let mut commits = Vec::new();
    for line in commits_raw.lines() {
        let parts: Vec<&str> = line.split('\x1f').collect();
        if parts.len() >= 5 {
            commits.push(CodeReviewCommitSummary {
                sha: parts[0].to_string(),
                short_sha: parts[1].to_string(),
                subject: parts[2].to_string(),
                author: parts[3].to_string(),
                date: parts[4].to_string(),
            });
        }
    }

    // Collect changed file stats (`--name-status` + `--numstat`)
    let status_raw = run_git(
        &repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-status",
            &diff_base,
            "HEAD",
            "--",
        ],
    )
    .await
    .unwrap_or_default();
    let numstat_raw = run_git(
        &repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--numstat",
            &diff_base,
            "HEAD",
            "--",
        ],
    )
    .await
    .unwrap_or_default();

    let mut status_by_path: HashMap<String, String> = HashMap::new();
    for line in status_raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 2 {
            let st = cols[0].chars().next().unwrap_or('M').to_string();
            let path = cols.last().copied().unwrap_or(cols[1]).to_string();
            status_by_path.insert(path, st);
        }
    }

    let mut files_changed = Vec::new();
    let mut total_insertions = 0u64;
    let mut total_deletions = 0u64;
    for line in numstat_raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 3 {
            let ins = cols[0].parse::<u64>().unwrap_or(0);
            let del = cols[1].parse::<u64>().unwrap_or(0);
            let path = cols[2].to_string();
            let status = status_by_path
                .get(&path)
                .cloned()
                .unwrap_or_else(|| "M".into());
            total_insertions += ins;
            total_deletions += del;
            files_changed.push(CodeReviewFileStat {
                path,
                status,
                insertions: ins,
                deletions: del,
            });
        }
    }

    if files_changed.is_empty() && !dirty_before && merge_base.as_deref() == Some(head_sha.as_str())
    {
        return Err(format!(
            "No changes found on branch '{target_branch}' relative to '{base_branch}' to submit for review."
        ));
    }

    // Collect unified diff patch (safely truncated for preview payload; full file diff available via API)
    let full_diff = run_git(
        &repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &diff_base,
            "HEAD",
            "--",
        ],
    )
    .await
    .unwrap_or_default();
    let (diff_patch, diff_truncated) = if full_diff.len() > MAX_DIFF_PREVIEW_BYTES {
        let mut end = MAX_DIFF_PREVIEW_BYTES;
        while end > 0 && !full_diff.is_char_boundary(end) {
            end -= 1;
        }
        (full_diff[..end].to_string(), true)
    } else {
        (full_diff, false)
    };

    // Detect remote URL
    let remote_url = run_git(&repo, &["remote", "get-url", "origin"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let has_remote = remote_url.is_some();

    let default_action = req
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            if has_remote {
                "create_pr".to_string()
            } else {
                "merge_local".to_string()
            }
        });

    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("Review branch {target_branch}"));
    let summary = req
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            format!(
                "{} file(s) changed (+{} -{}) on {} → {}",
                files_changed.len(),
                total_insertions,
                total_deletions,
                target_branch,
                base_branch
            )
        });

    let approval_id = format!("apr_{}", Uuid::now_v7().simple());
    let approval_url = format!("/#/approvals?id={approval_id}");
    let review_url = format!("/#/code?review={approval_id}");
    let session_name = req
        .agent_name
        .clone()
        .or_else(|| agent_spec.as_ref().map(|a| a.name.clone()));

    let preview = json!({
        "kind": "code_review",
        "project_id": project.id,
        "repo_path": repo_str,
        "repo_name": repo_name,
        "branch": target_branch,
        "base_branch": base_branch,
        "diff_base": diff_base,
        "head_sha": head_sha,
        "has_remote": has_remote,
        "remote_url": remote_url,
        "action": default_action,
        "session_id": req.agent_id,
        "session_name": session_name,
        "commit_count": commits.len(),
        "commits": commits,
        "files_changed": files_changed,
        "total_insertions": total_insertions,
        "total_deletions": total_deletions,
        "diff_patch": diff_patch,
        "diff_truncated": diff_truncated,
        "approval_url": approval_url,
        "review_url": review_url,
    });

    let now = Utc::now();
    let item = ApprovalItem {
        id: approval_id,
        kind: ApprovalKind::CodeReview,
        title: title.clone(),
        summary: summary.clone(),
        status: ApprovalStatus::Pending,
        requester_entity_id: req.agent_id.clone(),
        project_id: Some(project.id.clone()),
        target: Some(format!("git.review:{target_branch}")),
        preview,
        on_approve_action: Some(ApprovalContinuation::CompleteCodeReview {
            project_id: project.id.clone(),
            repo_path: repo_str,
            branch: target_branch.clone(),
            base_branch: base_branch.clone(),
            action: default_action,
            title,
            summary,
        }),
        decision_note: None,
        decided_by: None,
        execution_result: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
    };

    let (item, seq) = state
        .store
        .create_approval(item)
        .map_err(|e| e.to_string())?;

    let _ = state.store.append_event(
        "agent.code_review_submitted",
        req.agent_id.clone(),
        Some(project.id.clone()),
        json!({
            "approval_id": item.id,
            "branch": target_branch,
            "base_branch": base_branch,
            "files_changed": files_changed.len(),
            "insertions": total_insertions,
            "deletions": total_deletions,
            "approval_url": approval_url,
            "review_url": review_url,
        }),
    );

    Ok((item, seq))
}

fn validate_remote_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 253
        || trimmed.contains("..")
        || trimmed.chars().any(|c| {
            !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        })
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn percent_encode_query_param(raw: &str) -> String {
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

/// Parse `https://github.com/owner/repo(.git)` or `git@github.com:owner/repo(.git)` into `(host, owner, repo)`.
/// Strictly validates `host`, `owner` subpath segments, and `repo` segment against path traversal,
/// query/fragment injection, percent-encoding, whitespace, and control characters.
fn parse_remote_owner_repo(url: &str) -> Option<(String, String, String)> {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (raw_host, raw_path) = if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let mut parts = rest.splitn(2, '/');
        let host = parts.next()?.split('@').last()?;
        let path = parts.next()?;
        (host, path)
    } else if let Some(rest) = trimmed.strip_prefix("git@") {
        let mut parts = rest.splitn(2, ':');
        let host = parts.next()?;
        let path = parts.next()?;
        (host, path)
    } else {
        return None;
    };

    let host = validate_remote_host(raw_host)?;
    let segs: Vec<&str> = raw_path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None;
    }
    let repo = crate::net_security::validate_url_path_segment("repo", segs[segs.len() - 1])
        .ok()?
        .to_string();
    let owner_joined = segs[..segs.len() - 1].join("/");
    let owner = crate::net_security::validate_url_subpath("owner", &owner_joined)
        .ok()?
        .to_string();
    Some((host, owner, repo))
}

fn allow_ambient_gh_fallback() -> bool {
    std::env::var("METRODECK_ALLOW_AMBIENT_GH")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// Build a `gh` invocation, authenticated from the matched integration's isolated CLI profile
/// when one is available.
///
/// Never falls back to ambient host `gh` credentials unless explicitly opted in via
/// `METRODECK_ALLOW_AMBIENT_GH=1`.
fn gh_cli_command(repo: &Path, cli_env: Option<&BTreeMap<String, String>>) -> Command {
    let mut cmd = Command::new("gh");
    cmd.current_dir(repo);
    if let Some(env) = cli_env {
        cmd.env_clear().envs(env);
    }
    cmd
}

async fn try_create_gh_cli_pr(
    repo: &Path,
    branch: &str,
    base_branch: &str,
    title: &str,
    body: &str,
    cli_env: Option<&BTreeMap<String, String>>,
) -> (Option<String>, Option<String>) {
    if cli_env.is_none() && !allow_ambient_gh_fallback() {
        return (
            None,
            Some(
                "[metrodeck] No connected GitHub integration matched this remote; refusing to fall back \
                 to ambient host `gh` credentials. Connect a GitHub integration (or set \
                 METRODECK_ALLOW_AMBIENT_GH=1 to explicitly allow host `gh` credentials)."
                    .to_string(),
            ),
        );
    }
    let Ok(out) = gh_cli_command(repo, cli_env)
        .args([
            "pr",
            "create",
            "--head",
            branch,
            "--base",
            base_branch,
            "--title",
            title,
            "--body",
            body,
        ])
        .output()
        .await
    else {
        return (None, None);
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        if let Some(url) = stdout.lines().rev().find(|l| l.starts_with("http")) {
            return (Some(url.trim().to_string()), None);
        }
    }
    // If a PR already exists for this branch, `gh pr create` fails with "already exists" — look it up.
    if stderr.to_ascii_lowercase().contains("already exists") {
        if let Ok(view) = gh_cli_command(repo, cli_env)
            .args(["pr", "view", branch, "--json", "url", "--jq", ".url"])
            .output()
            .await
        {
            let existing = String::from_utf8_lossy(&view.stdout).trim().to_string();
            if view.status.success() && existing.starts_with("http") {
                return (Some(existing), None);
            }
        }
    }
    (None, if stderr.is_empty() { None } else { Some(stderr) })
}

async fn try_create_github_pr_via_api(
    http: &reqwest::Client,
    api_base: &str,
    token: &str,
    owner: &str,
    repo_name: &str,
    branch: &str,
    base_branch: &str,
    title: &str,
    body: &str,
) -> (Option<String>, Option<String>) {
    let url = format!("{}/repos/{owner}/{repo_name}/pulls", api_base.trim_end_matches('/'));
    match http
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "metrodeck")
        .json(&json!({
            "title": title,
            "head": branch,
            "base": base_branch,
            "body": body,
        }))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(html_url) = v.get("html_url").and_then(|s| s.as_str()) {
                    return (Some(html_url.to_string()), None);
                }
            }
            (None, Some("GitHub returned success without html_url".into()))
        }
        Ok(resp) if resp.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY => {
            // Common when pushing follow-up review commits to an existing PR branch: look up open PR.
            let err_body = resp.text().await.unwrap_or_default();
            let list_url = format!(
                "{}/repos/{owner}/{repo_name}/pulls?head={}:{}&state=open",
                api_base.trim_end_matches('/'),
                percent_encode_query_param(owner),
                percent_encode_query_param(branch),
            );
            if let Ok(list_resp) = http
                .get(&list_url)
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/vnd.github+json")
                .header("User-Agent", "metrodeck")
                .send()
                .await
            {
                if list_resp.status().is_success() {
                    if let Ok(arr) = list_resp.json::<Vec<Value>>().await {
                        if let Some(existing_url) = arr
                            .first()
                            .and_then(|v| v.get("html_url"))
                            .and_then(|s| s.as_str())
                        {
                            return (Some(existing_url.to_string()), None);
                        }
                    }
                }
            }
            (
                None,
                Some(format!(
                    "GitHub PR creation returned HTTP 422: {}",
                    err_body.chars().take(200).collect::<String>()
                )),
            )
        }
        Ok(resp) => {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            (
                None,
                Some(format!(
                    "GitHub PR API returned HTTP {status}: {}",
                    err_body.chars().take(200).collect::<String>()
                )),
            )
        }
        Err(e) => (None, Some(format!("GitHub PR API request failed: {e}"))),
    }
}

async fn try_create_forge_pr(
    state: &AppState,
    project: &Project,
    repo: &Path,
    remote_url: &str,
    branch: &str,
    base_branch: &str,
    title: &str,
    body: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let Some((host, owner, repo_name)) = parse_remote_owner_repo(remote_url) else {
        return (None, None, None);
    };
    let is_gitlab = host.to_ascii_lowercase().contains("gitlab");
    let is_github = host.to_ascii_lowercase().contains("github");
    let compare_fallback = if is_gitlab {
        format!(
            "https://{host}/{owner}/{repo_name}/-/merge_requests/new?merge_request[source_branch]={branch}&merge_request[target_branch]={base_branch}"
        )
    } else {
        format!("https://{host}/{owner}/{repo_name}/compare/{base_branch}...{branch}?expand=1")
    };

    let preferred_git_int = project
        .metadata
        .get("git_integration_id")
        .map(|s| s.as_str());
    let integrations = state.integrations.list().unwrap_or_default();
    let matched = integrations.into_iter().find(|i| {
        if !i.provider.is_git_provider() || i.status != metrodeck_protocol::IntegrationStatus::Connected {
            return false;
        }
        if let Some(pref) = preferred_git_int {
            return i.id == pref;
        }
        match i.provider {
            AiProviderKind::Github => is_github,
            AiProviderKind::Gitlab => is_gitlab,
            _ => false,
        }
    });

    let matched_integration_id = matched.as_ref().map(|i| i.id.clone());
    let mut pr_error: Option<String> = None;

    if let Some(intg) = matched {
        if let (Ok(http), Some(token)) = (
            crate::net_security::build_lan_http_client(std::time::Duration::from_secs(12), false),
            state.integrations.read_secret(&intg.id),
        ) {
            let api_base = git_api_base_url(&intg);
            match intg.provider {
                AiProviderKind::Github => {
                    let (url_opt, err_opt) = try_create_github_pr_via_api(
                        &http,
                        &api_base,
                        &token,
                        &owner,
                        &repo_name,
                        branch,
                        base_branch,
                        title,
                        body,
                    )
                    .await;
                    if url_opt.is_some() {
                        return (url_opt, Some(compare_fallback), None);
                    }
                    pr_error = err_opt;
                }
                AiProviderKind::Gitlab => {
                    let encoded = format!("{owner}/{repo_name}").replace('/', "%2F");
                    let url = format!("{api_base}/projects/{encoded}/merge_requests");
                    match http
                        .post(&url)
                        .header("PRIVATE-TOKEN", &token)
                        .json(&json!({
                            "source_branch": branch,
                            "target_branch": base_branch,
                            "title": title,
                            "description": body,
                        }))
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => {
                            if let Ok(v) = resp.json::<Value>().await {
                                if let Some(web_url) = v.get("web_url").and_then(|s| s.as_str()) {
                                    return (Some(web_url.to_string()), Some(compare_fallback), None);
                                }
                            }
                        }
                        Ok(resp) if resp.status() == reqwest::StatusCode::CONFLICT => {
                            let list_url = format!(
                                "{api_base}/projects/{encoded}/merge_requests?source_branch={}&state=opened",
                                percent_encode_query_param(branch)
                            );
                            if let Ok(list_resp) = http
                                .get(&list_url)
                                .header("PRIVATE-TOKEN", &token)
                                .send()
                                .await
                            {
                                if let Ok(arr) = list_resp.json::<Vec<Value>>().await {
                                    if let Some(web_url) = arr
                                        .first()
                                        .and_then(|v| v.get("web_url"))
                                        .and_then(|s| s.as_str())
                                    {
                                        return (
                                            Some(web_url.to_string()),
                                            Some(compare_fallback),
                                            None,
                                        );
                                    }
                                }
                            }
                            pr_error = Some("GitLab MR already exists (HTTP 409)".into());
                        }
                        Ok(resp) => {
                            pr_error = Some(format!("GitLab MR API returned HTTP {}", resp.status()));
                        }
                        Err(e) => {
                            pr_error = Some(format!("GitLab MR API request failed: {e}"));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Host CLI fallback for GitHub remotes when no MetroDeck OAuth integration token is configured
    if is_github {
        let cli_env = matched_integration_id
            .as_deref()
            .and_then(|id| state.integrations.isolated_cli_env_for(id).ok());
        let (cli_url, cli_err) =
            try_create_gh_cli_pr(repo, branch, base_branch, title, body, cli_env.as_ref()).await;
        if cli_url.is_some() {
            return (cli_url, Some(compare_fallback), None);
        }
        if pr_error.is_none() {
            pr_error = cli_err.map(|e| {
                if cli_env.is_none() && e.to_ascii_lowercase().contains("gh auth login") {
                    format!(
                        "{e}\n[metrodeck] No connected GitHub integration matched this remote, so \
                         `gh` ran with the daemon's own environment and had no credentials. \
                         Connect a GitHub integration (or set its project `git_integration_id`) \
                         so the PR step can authenticate."
                    )
                } else {
                    e
                }
            });
        }
    }

    (None, Some(compare_fallback), pr_error)
}

/// Trusted host continuation executed by `engine::decide_approval` when the operator approves a
/// `CodeReview` item.
#[allow(clippy::too_many_arguments)]
pub async fn execute_approved_code_review(
    state: &AppState,
    project_id: &str,
    repo_path: &str,
    branch: &str,
    base_branch: &str,
    action: &str,
    title: &str,
    summary: &str,
    note: Option<&str>,
    expected_head_sha: Option<&str>,
    expected_remote_url: Option<&str>,
) -> Result<Value, String> {
    crate::routes::api::validate_workspace_seed(state, repo_path)?;
    let repo = Path::new(repo_path);
    if !repo.is_dir() {
        return Err(format!("repository directory '{}' no longer exists", repo_path));
    }
    let branch = crate::git::validate_git_ref_or_remote(branch, "branch")?;
    let base_branch = crate::git::validate_git_ref_or_remote(base_branch, "base_branch")?;

    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project '{project_id}' not found: {e}"))?;
    let preferred_git_int = project
        .metadata
        .get("git_integration_id")
        .map(|s| s.as_str());
    let git_bundle = state
        .integrations
        .resolve_git_credentials(preferred_git_int, false)
        .ok()
        .flatten();

    let remote_url = run_git(repo, &["remote", "get-url", "origin"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Security (SRV-R3-H5): Verify the repository's origin remote URL and reviewed commit SHA
    // have NOT been mutated between review submission and operator approval (defeats TOCTOU).
    if let Some(exp_remote) = expected_remote_url.map(str::trim).filter(|s| !s.is_empty()) {
        if remote_url.as_deref() != Some(exp_remote) {
            return Err(format!(
                "origin remote URL changed after code review submission (expected '{}', found '{}'); resubmit for review",
                exp_remote,
                remote_url.as_deref().unwrap_or("<none>")
            ));
        }
    }
    let pinned_sha: Option<String> = match expected_head_sha.map(str::trim).filter(|s| !s.is_empty())
    {
        Some(exp) => {
            if exp.len() < 7 || exp.len() > 40 || !exp.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("invalid expected_head_sha '{exp}' in approval record"));
            }
            let branch_ref = format!("refs/heads/{branch}");
            let actual_branch_sha = run_git(repo, &["rev-parse", "--verify", &branch_ref])
                .await
                .map(|s| s.trim().to_string())
                .map_err(|e| format!("failed to resolve branch '{branch}' for SHA verification: {e}"))?;
            if !actual_branch_sha.eq_ignore_ascii_case(exp) {
                return Err(format!(
                    "code review commit SHA mismatch on branch '{branch}': reviewed {exp}, current {actual_branch_sha}; resubmit for review"
                ));
            }
            // Also verify HEAD if the worktree currently has this branch checked out.
            if let Ok(cur_branch) = run_git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).await {
                if cur_branch.trim() == branch {
                    let cur_head = run_git(repo, &["rev-parse", "HEAD"])
                        .await
                        .map(|s| s.trim().to_string())
                        .unwrap_or_default();
                    if !cur_head.eq_ignore_ascii_case(exp) {
                        return Err(format!(
                            "code review HEAD SHA mismatch: reviewed {exp}, current HEAD {cur_head}; resubmit for review"
                        ));
                    }
                }
            }
            Some(actual_branch_sha)
        }
        None => None,
    };

    let effective_action = match action.trim().to_ascii_lowercase().as_str() {
        "create_pr" | "pr" => "create_pr",
        "merge_and_push" => "merge_and_push",
        "push_branch" | "push" => "push_branch",
        "merge_local" | "merge" => "merge_local",
        _ => {
            if remote_url.is_some() {
                "create_pr"
            } else {
                "merge_local"
            }
        }
    };

    let push_refspec = match pinned_sha.as_deref() {
        Some(sha) => format!("{sha}:refs/heads/{branch}"),
        None => branch.to_string(),
    };
    let merge_target = pinned_sha.as_deref().unwrap_or(branch);

    let mut merged = false;
    let mut pushed = false;
    let mut pr_url: Option<String> = None;
    let mut compare_url: Option<String> = None;
    let mut pr_error: Option<String> = None;

    match effective_action {
        "create_pr" => {
            if remote_url.is_none() {
                return Err("Cannot push / create PR: repository has no 'origin' remote configured. Choose 'Merge Locally' instead.".into());
            }
            run_git_with_creds(
                repo,
                &["push", "-u", "--", "origin", &push_refspec],
                git_bundle.as_ref(),
            )
            .await?;
            pushed = true;
            if let Some(ref rurl) = remote_url {
                let pr_body = match note.filter(|s| !s.trim().is_empty()) {
                    Some(n) => format!("{summary}\n\n---\nApproved note: {n}"),
                    None => summary.to_string(),
                };
                let (created_pr, cmp, err) = try_create_forge_pr(
                    state,
                    &project,
                    repo,
                    rurl,
                    branch,
                    base_branch,
                    title,
                    &pr_body,
                )
                .await;
                pr_url = created_pr;
                compare_url = cmp;
                pr_error = err;
            }
        }
        "push_branch" => {
            if remote_url.is_none() {
                return Err("Cannot push branch: repository has no 'origin' remote configured.".into());
            }
            run_git_with_creds(
                repo,
                &["push", "-u", "--", "origin", &push_refspec],
                git_bundle.as_ref(),
            )
            .await?;
            pushed = true;
        }
        "merge_and_push" => {
            let merge_msg = format!("Merge branch '{branch}' into {base_branch}: {title}");
            if let Some(base_wt) = find_worktree_for_branch(repo, base_branch).await {
                run_git(&base_wt, &["merge", "--no-ff", "-m", &merge_msg, merge_target]).await?;
                merged = true;
                if remote_url.is_some() {
                    run_git_with_creds(
                        &base_wt,
                        &["push", "--", "origin", base_branch],
                        git_bundle.as_ref(),
                    )
                    .await?;
                    pushed = true;
                }
            } else {
                run_git(repo, &["checkout", base_branch]).await?;
                run_git(repo, &["merge", "--no-ff", "-m", &merge_msg, merge_target]).await?;
                merged = true;
                if remote_url.is_some() {
                    run_git_with_creds(
                        repo,
                        &["push", "--", "origin", base_branch],
                        git_bundle.as_ref(),
                    )
                    .await?;
                    pushed = true;
                }
            }
        }
        "merge_local" => {
            let merge_msg = format!("Merge branch '{branch}' into {base_branch}: {title}");
            if let Some(base_wt) = find_worktree_for_branch(repo, base_branch).await {
                run_git(&base_wt, &["merge", "--no-ff", "-m", &merge_msg, merge_target]).await?;
            } else {
                run_git(repo, &["checkout", base_branch]).await?;
                run_git(repo, &["merge", "--no-ff", "-m", &merge_msg, merge_target]).await?;
            }
            merged = true;
        }
        _ => {}
    }

    let head_sha = run_git(repo, &["rev-parse", "HEAD"])
        .await
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    Ok(json!({
        "ok": true,
        "action": effective_action,
        "branch": branch,
        "base_branch": base_branch,
        "merged": merged,
        "pushed": pushed,
        "head_sha": head_sha,
        "pr_url": pr_url,
        "compare_url": compare_url,
        "pr_error": pr_error,
    }))
}

#[derive(Debug, Clone)]
pub struct ReviewNotificationResult {
    pub agent_id: String,
    pub agent_name: Option<String>,
    pub delivered: bool,
    pub queued: bool,
    pub mode: &'static str,
}

/// Forward operator code-review decision and feedback straight into the requester agent session
/// via `engine::deliver_approval_message_to_agent_with_outcome` (ACP + tmux + remote peer aware):
/// - If the agent is idle, starts working on it immediately (`delivery_mode = "sent"`).
/// - If the agent is currently busy on a turn, adds it to the agent's prompt queue (`delivery_mode = "queued"`).
pub async fn notify_session_review_feedback(
    state: &AppState,
    item: &ApprovalItem,
    approved: bool,
    execution_ok: bool,
    note: Option<&str>,
) -> Option<ReviewNotificationResult> {
    let agent_id = item
        .requester_entity_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            item.preview
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })?
        .to_string();

    let agent_name = state
        .store
        .get_agent_session(&agent_id)
        .ok()
        .map(|s| s.name)
        .or_else(|| {
            item.preview
                .get("session_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        });

    let branch = item
        .preview
        .get("branch")
        .and_then(|v| v.as_str())
        .unwrap_or("your branch");
    let base_branch = item
        .preview
        .get("base_branch")
        .and_then(|v| v.as_str())
        .unwrap_or("main");
    let trimmed_note = note.map(str::trim).filter(|s| !s.is_empty());

    let (source, msg) = if approved && execution_ok {
        let exec = item.execution_result.as_ref();
        let pr_url = exec
            .and_then(|r| r.get("pr_url"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let pr_error = exec
            .and_then(|r| r.get("pr_error"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let action_label = exec
            .and_then(|r| r.get("action"))
            .and_then(|v| v.as_str())
            .unwrap_or("approved");
        let merged = exec
            .and_then(|r| r.get("merged"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let pushed = exec
            .and_then(|r| r.get("pushed"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let mut outcome_parts: Vec<String> = Vec::new();
        if let Some(url) = pr_url {
            outcome_parts.push(format!("PR created: {url}"));
        } else if merged && pushed {
            outcome_parts.push(format!("merged into '{base_branch}' and pushed"));
        } else if merged {
            outcome_parts.push(format!("merged locally into '{base_branch}'"));
        } else if pushed {
            outcome_parts.push(format!("pushed branch '{branch}'"));
        } else {
            outcome_parts.push(format!("action '{action_label}' completed"));
        }
        if let Some(pe) = pr_error {
            outcome_parts.push(format!("PR API note: {pe}"));
        }
        let outcome = outcome_parts.join("; ");

        let body = if let Some(n) = trimmed_note {
            format!(
                "[MetroDeck Code Review APPROVED] \"{}\" on branch '{}' ({outcome}).\n\nOperator note:\n{n}\n\nPlease act on the operator's note right away.",
                item.title, branch
            )
        } else {
            format!(
                "[MetroDeck Code Review APPROVED] \"{}\" on branch '{}' ({outcome}). Review is complete — continue with any remaining tasks or summarize next steps.",
                item.title, branch
            )
        };
        ("code_review_approved", body)
    } else if approved && !execution_ok {
        let err_detail = item
            .execution_result
            .as_ref()
            .and_then(|r| r.get("error"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Host git execution failed.");
        let note_block = trimmed_note
            .map(|n| format!("\n\nOperator note:\n{n}"))
            .unwrap_or_default();
        let body = format!(
            "[MetroDeck Code Review — Approval Execution Failed] \"{}\" on branch '{}' -> '{}' was approved, but host execution failed:\n\n{err_detail}{note_block}\n\nPlease resolve this issue on branch '{}' and call submit_code_review again.",
            item.title, branch, base_branch, branch
        );
        ("code_review_failed", body)
    } else {
        let body = if let Some(feedback) = trimmed_note {
            format!(
                "[MetroDeck Code Review — Changes Requested] \"{}\" on branch '{}' -> '{}' needs changes:\n\n{feedback}\n\nPlease address this feedback on branch '{}' and call submit_code_review when ready.",
                item.title, branch, base_branch, branch
            )
        } else {
            format!(
                "[MetroDeck Code Review — Changes Requested] \"{}\" on branch '{}' -> '{}' was sent back for revisions without an inline note. Please inspect your changes, ask the user via ask_user if clarification is needed, and call submit_code_review when ready.",
                item.title, branch, base_branch
            )
        };
        ("code_review_changes_requested", body)
    };

    let outcome = crate::engine::deliver_approval_message_to_agent_with_outcome(
        state, &agent_id, &msg, source,
    )
    .await;

    Some(ReviewNotificationResult {
        agent_id,
        agent_name,
        delivered: outcome.delivered,
        queued: outcome.queued,
        mode: outcome.mode(),
    })
}

// -----------------------------------------------------------------------------
// HTTP Endpoints
// -----------------------------------------------------------------------------

/// `POST /api/v1/code-reviews` — submit current branch / working-tree edits for review & approval.
pub async fn api_submit_code_review(
    State(state): State<AppState>,
    Json(req): Json<SubmitCodeReviewRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match submit_code_review(&state, req).await {
        Ok((approval, seq)) => Ok(Json(json!({
            "ok": true,
            "approval": approval,
            "seq": seq,
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct DiffQuery {
    #[serde(default)]
    pub file: Option<String>,
}

/// `GET /api/v1/approvals/{id}/diff` — fetch live full diff (or single-file diff) for a CodeReview approval.
pub async fn api_approval_diff(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<DiffQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let item = state
        .store
        .get_approval(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;

    let repo_path = item
        .preview
        .get("repo_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "approval item has no repo_path" })),
            )
        })?;
    let diff_base = item
        .preview
        .get("diff_base")
        .or_else(|| item.preview.get("base_branch"))
        .and_then(|v| v.as_str())
        .unwrap_or("HEAD~1");
    let head_ref = item
        .preview
        .get("head_sha")
        .or_else(|| item.preview.get("branch"))
        .and_then(|v| v.as_str())
        .unwrap_or("HEAD");

    let repo = Path::new(repo_path);
    let diff = if let Some(file) = q.file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        run_git(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                diff_base,
                head_ref,
                "--",
                file,
            ],
        )
        .await
        .unwrap_or_default()
    } else {
        run_git(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                diff_base,
                head_ref,
            ],
        )
        .await
        .unwrap_or_default()
    };

    Ok(Json(json!({
        "ok": true,
        "approval_id": id,
        "file": q.file,
        "diff": diff,
    })))
}

#[derive(Debug, Deserialize)]
pub struct SetPipelineModeRequest {
    /// `"direct"` or `"branch_approval"`
    pub mode: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PipelineBranchTransition {
    pub action: String,
    pub previous_branch: Option<String>,
    pub current_branch: Option<String>,
    pub base_branch: Option<String>,
    pub deleted_empty_branch: bool,
    pub unmerged_commits_on_previous: Option<u64>,
    pub notice: Option<String>,
}

/// Reconcile the project repository's checked-out branch when flipping between
/// `branch_approval` (PR mode) and `direct` (Direct mode):
/// - Switching to `branch_approval` while on a protected base branch (`main`/`master`/etc.)
///   immediately isolates the working tree onto a fresh `ae/pr-<short>` branch (preserving any
///   uncommitted edits so the base branch stays untouched).
/// - Switching back to `direct` while on an `ae/...` isolation branch cleanly returns the repo
///   to `base_branch` (deleting the `ae/...` branch if it has 0 commits ahead, or preserving it
///   safely in git history when it has commits ahead and a clean working tree).
async fn reconcile_repo_branch_for_pipeline_mode(
    state: &AppState,
    project: &Project,
    normalized_mode: &str,
) -> PipelineBranchTransition {
    let Ok(repo) = resolve_repo_for_project(state, project, None).await else {
        return PipelineBranchTransition {
            action: "skipped".into(),
            previous_branch: None,
            current_branch: None,
            base_branch: None,
            deleted_empty_branch: false,
            unmerged_commits_on_previous: None,
            notice: None,
        };
    };

    let current_branch = run_git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if current_branch.is_empty() || current_branch == "HEAD" {
        return PipelineBranchTransition {
            action: "skipped".into(),
            previous_branch: None,
            current_branch: None,
            base_branch: None,
            deleted_empty_branch: false,
            unmerged_commits_on_previous: None,
            notice: None,
        };
    }

    let base_branch = detect_base_branch(&repo, None, &current_branch).await;

    if normalized_mode == PIPELINE_MODE_BRANCH_APPROVAL {
        if PROTECTED_BRANCHES.contains(&current_branch.as_str()) || current_branch == base_branch {
            let short = &Uuid::new_v4().simple().to_string()[..6];
            let isolated_branch = format!("ae/pr-{short}");
            if run_git(&repo, &["checkout", "-b", &isolated_branch])
                .await
                .is_ok()
            {
                return PipelineBranchTransition {
                    action: "isolated".into(),
                    previous_branch: Some(current_branch),
                    current_branch: Some(isolated_branch),
                    base_branch: Some(base_branch),
                    deleted_empty_branch: false,
                    unmerged_commits_on_previous: None,
                    notice: None,
                };
            }
        }
        return PipelineBranchTransition {
            action: "kept".into(),
            previous_branch: Some(current_branch.clone()),
            current_branch: Some(current_branch),
            base_branch: Some(base_branch),
            deleted_empty_branch: false,
            unmerged_commits_on_previous: None,
            notice: None,
        };
    }

    // Switching to DIRECT mode: return cleanly to base_branch when currently on an `ae/...` branch.
    if current_branch != base_branch
        && current_branch.starts_with("ae/")
        && git_ref_exists(&repo, &format!("refs/heads/{base_branch}")).await
    {
        let ahead = run_git(
            &repo,
            &["rev-list", "--count", &format!("{base_branch}..HEAD")],
        )
        .await
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
        let dirty = !run_git(&repo, &["status", "--porcelain"])
            .await
            .unwrap_or_default()
            .trim()
            .is_empty();

        if ahead == 0 {
            if run_git(&repo, &["checkout", &base_branch]).await.is_ok() {
                let deleted = run_git(&repo, &["branch", "-d", &current_branch])
                    .await
                    .is_ok();
                return PipelineBranchTransition {
                    action: "returned".into(),
                    previous_branch: Some(current_branch),
                    current_branch: Some(base_branch.clone()),
                    base_branch: Some(base_branch),
                    deleted_empty_branch: deleted,
                    unmerged_commits_on_previous: Some(0),
                    notice: None,
                };
            }
        } else if !dirty {
            if run_git(&repo, &["checkout", &base_branch]).await.is_ok() {
                return PipelineBranchTransition {
                    action: "returned".into(),
                    previous_branch: Some(current_branch.clone()),
                    current_branch: Some(base_branch.clone()),
                    base_branch: Some(base_branch.clone()),
                    deleted_empty_branch: false,
                    unmerged_commits_on_previous: Some(ahead),
                    notice: Some(format!(
                        "Returned to '{base_branch}'. Kept '{current_branch}' ({ahead} unmerged commit(s)) safely in git."
                    )),
                };
            }
        } else {
            return PipelineBranchTransition {
                action: "kept".into(),
                previous_branch: Some(current_branch.clone()),
                current_branch: Some(current_branch.clone()),
                base_branch: Some(base_branch.clone()),
                deleted_empty_branch: false,
                unmerged_commits_on_previous: Some(ahead),
                notice: Some(format!(
                    "Direct push enabled, but stayed on '{current_branch}' because it has {ahead} commit(s) and uncommitted edits. Commit or stash to switch back to '{base_branch}'."
                )),
            };
        }
    }

    PipelineBranchTransition {
        action: "kept".into(),
        previous_branch: Some(current_branch.clone()),
        current_branch: Some(current_branch),
        base_branch: Some(base_branch),
        deleted_empty_branch: false,
        unmerged_commits_on_previous: None,
        notice: None,
    }
}

/// `PUT /api/v1/projects/{id}/pipeline-mode` — toggle Direct Push vs Branch Approval (PR) pipeline
/// for a project, isolate or return the repo branch cleanly, update the live shim mode file,
/// refresh idle ACP sessions + tmux environments, and queue a context notice for active sessions.
pub async fn api_set_project_pipeline_mode(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SetPipelineModeRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let normalized = match req.mode.trim().to_ascii_lowercase().as_str() {
        "branch_approval" | "pr_approval" | "pr" | "protected" => PIPELINE_MODE_BRANCH_APPROVAL,
        "direct" => PIPELINE_MODE_DIRECT,
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": format!("unsupported pipeline mode '{other}' (expected 'direct' or 'branch_approval')")
                })),
            ));
        }
    };

    let mut project = state
        .store
        .get_project(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    project
        .metadata
        .insert("git_pipeline_mode".into(), normalized.to_string());
    project.updated_at = Utc::now();

    let (project, seq) = state
        .store
        .update_project(project)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?;

    // Persist live mode file atomically so already-running agent shells pick up the change immediately.
    let _ = write_pipeline_mode_file(&state.config.credentials_dir, &id, normalized);

    // Isolate onto a feature branch when switching to PR mode, or return cleanly to base_branch
    // when switching back to Direct mode from an `ae/...` isolation branch.
    let branch_transition = reconcile_repo_branch_for_pipeline_mode(&state, &project, normalized).await;

    // Live-propagate into all sessions belonging to this project (BOTH ACP and tmux!).
    let mut updated_sessions = 0usize;
    if let Ok(sessions) = state.store.list_agent_sessions() {
        for sess in sessions {
            if sess.project_id.as_deref() != Some(id.as_str()) {
                continue;
            }
            // Queue a 1-line context notice for the agent's next turn so resumed conversations
            // immediately know the mode & active branch changed.
            let session_branch = sess
                .worktree_branch
                .as_deref()
                .or(branch_transition.current_branch.as_deref());
            crate::engine::record_pending_pipeline_mode_notice(
                &sess.entity_id,
                normalized,
                session_branch,
                branch_transition.base_branch.as_deref(),
            );

            if sess.transport == metrodeck_protocol::AgentTransport::Acp {
                // ACP children bake AE_GIT_PIPELINE_MODE & MCP initialize instructions at spawn
                // time. Recycle idle ACP children now so the next turn respawns with fresh env
                // and dynamic MCP instructions while resuming `conversation_id`.
                if !crate::engine::is_agent_turn_active(&sess.entity_id) {
                    state.acp.close_session(&sess.entity_id).await;
                }
                updated_sessions += 1;
            } else {
                let tmux_name =
                    crate::tmux::tmux_session_name(&sess.entity_id, sess.clawtree_session.as_deref());
                let target = format!("={tmux_name}");
                let ok = crate::tmux::tmux_command()
                    .args(["set-environment", "-t", &target, "AE_GIT_PIPELINE_MODE", normalized])
                    .output()
                    .await
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if ok {
                    updated_sessions += 1;
                }
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "project": project,
        "mode": normalized,
        "updated_sessions": updated_sessions,
        "branch_transition": branch_transition,
        "seq": seq,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use crate::state::AppConfig;
    use metrodeck_protocol::{DecideApprovalRequest, ProjectStatus};
    use metrodeck_store::Store;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("ae-cr-test-{tag}-{}", Uuid::now_v7().simple()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Spawn the shim, retrying briefly on ETXTBSY.
    ///
    /// Tests write the shim and exec it concurrently. Installing it atomically (temp file +
    /// rename) stops a torn read, but it cannot close the fork/exec window: a process that
    /// forks while the temp file is open for writing inherits that descriptor, and the
    /// descriptor follows the inode through the rename, so an exec of the final path can still
    /// fail with "Text file busy". It is transient by nature, so retry rather than fail.
    async fn run_shim(cmd: &mut Command) -> std::process::Output {
        for attempt in 0..40 {
            match cmd.output().await {
                Ok(out) => return out,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    tokio::time::sleep(std::time::Duration::from_millis(10 * (attempt + 1).min(5)))
                        .await;
                }
                Err(e) => panic!("spawning git shim failed: {e}"),
            }
        }
        panic!("git shim stayed ETXTBSY for ~1s; that is no longer a transient race");
    }

    #[tokio::test]
    async fn gh_pr_fallback_runs_with_the_integration_cli_credentials() {
        // The daemon's own environment has no GitHub credentials, so an approved `create_pr`
        // used to stop at "pushed, no PR" with "run: gh auth login". The CLI fallback must run
        // under the matched integration's isolated profile instead.
        let dir = TestDir::new("gh-env");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let recorded = dir.path().join("gh-env.txt");

        // A stand-in `gh` that records the environment it was handed, then reports a created PR.
        let mock = bin_dir.join("gh");
        std::fs::write(
            &mock,
            format!(
                "#!/usr/bin/env sh\n                 {{ echo \"GH_CONFIG_DIR=$GH_CONFIG_DIR\"; echo \"GH_TOKEN=$GH_TOKEN\"; }} > {}\n                 echo https://github.com/acme/widgets/pull/7\n",
                recorded.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut cli_env = BTreeMap::new();
        cli_env.insert(
            "PATH".to_string(),
            format!("{}:/usr/local/bin:/usr/bin:/bin", bin_dir.display()),
        );
        cli_env.insert(
            "GH_CONFIG_DIR".to_string(),
            "/profiles/int_github_test/gh".to_string(),
        );
        cli_env.insert("GH_TOKEN".to_string(), "gho_testtoken".to_string());

        let (url, err) = try_create_gh_cli_pr(
            dir.path(),
            "feature/x",
            "main",
            "Title",
            "Body",
            Some(&cli_env),
        )
        .await;

        assert_eq!(
            url.as_deref(),
            Some("https://github.com/acme/widgets/pull/7"),
            "PR url should be parsed from gh stdout (err: {err:?})"
        );
        let seen = std::fs::read_to_string(&recorded).expect("mock gh should have run");
        assert!(
            seen.contains("GH_CONFIG_DIR=/profiles/int_github_test/gh"),
            "gh must receive the integration config dir, got: {seen}"
        );
        assert!(
            seen.contains("GH_TOKEN=gho_testtoken"),
            "gh must receive the integration token, got: {seen}"
        );
    }

    #[tokio::test]
    async fn gh_pr_fallback_without_an_integration_inherits_the_daemon_environment() {
        // With no matched integration there is nothing to inject; the call must still be made
        // (host-level `gh auth login` is a legitimate setup) rather than silently skipped.
        let dir = TestDir::new("gh-noenv");
        let (url, _err) =
            try_create_gh_cli_pr(dir.path(), "feature/x", "main", "T", "B", None).await;
        assert!(
            url.is_none(),
            "no PR url is expected from an unauthenticated host gh"
        );
    }

    #[tokio::test]
    async fn git_shim_survives_being_rewritten_while_it_is_executing() {
        // The shim sits on every agent shell's PATH and is rewritten on every agent spawn, so
        // rewrites race with execs. Writing it in place truncates a live binary: the exec fails
        // with ETXTBSY/EACCES, or reads a partial script that no longer contains the push guard.
        let dir = TestDir::new("shim-race");
        let bin_dir = ensure_git_pipeline_shim(dir.path()).unwrap();
        let shim_git = bin_dir.join("git");
        let mode_file =
            write_pipeline_mode_file(dir.path(), "proj_race", PIPELINE_MODE_BRANCH_APPROVAL)
                .unwrap();
        let real_git = find_real_git_binary();

        let rewriter_root = dir.path().to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_writer = Arc::clone(&stop);
        let rewriter = std::thread::spawn(move || {
            while !stop_writer.load(Ordering::Relaxed) {
                let _ = ensure_git_pipeline_shim(&rewriter_root);
            }
        });

        let mut failures = Vec::new();
        for _ in 0..60 {
            match Command::new(&shim_git)
                .args(["push", "origin", "main"])
                .env("AE_REAL_GIT", &real_git)
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
                .output()
                .await
            {
                Err(e) => failures.push(format!("spawn failed: {e}")),
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    if out.status.success() || !stderr.contains("submit_code_review") {
                        failures.push(format!(
                            "push guard missing (status {:?}): {}",
                            out.status.code(),
                            stderr.trim()
                        ));
                    }
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        let _ = rewriter.join();

        assert!(
            failures.is_empty(),
            "shim must stay executable and complete while being rewritten: {:?}",
            &failures[..failures.len().min(3)]
        );
        // The atomic install must not leave temp files on the PATH dir.
        let strays: Vec<_> = std::fs::read_dir(&bin_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "git")
            .collect();
        assert!(strays.is_empty(), "left temp files behind: {strays:?}");
    }

    #[tokio::test]
    async fn git_push_guard_shim_blocks_push_in_branch_approval_and_allows_live_flip() {
        let dir = TestDir::new("shim");
        let bin_dir = ensure_git_pipeline_shim(dir.path()).unwrap();
        let shim_git = bin_dir.join("git");
        let mode_file =
            write_pipeline_mode_file(dir.path(), "proj_test", PIPELINE_MODE_BRANCH_APPROVAL)
                .unwrap();
        let real_git = find_real_git_binary();

        // 1. In branch_approval mode, `git push` must be blocked with guidance.
        let blocked = run_shim(
            Command::new(&shim_git)
                .args(["push", "origin", "main"])
                .env("AE_REAL_GIT", &real_git)
                .env("AE_GIT_PIPELINE_MODE", "direct")
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
        )
        .await;
        assert!(!blocked.status.success());
        let stderr = String::from_utf8_lossy(&blocked.stderr);
        assert!(stderr.contains("submit_code_review"), "stderr was: {stderr}");

        // 2. Global flags before `push` (e.g. `git -C /tmp push`) are also caught.
        let blocked_flag = run_shim(
            Command::new(&shim_git)
                .args(["-C", dir.path().to_str().unwrap(), "push"])
                .env("AE_REAL_GIT", &real_git)
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
        )
        .await;
        assert!(!blocked_flag.status.success());
        assert!(String::from_utf8_lossy(&blocked_flag.stderr).contains("Branch Approval"));

        // 3. Non-push commands like `--version` pass through to real git.
        let version = run_shim(
            Command::new(&shim_git)
                .arg("--version")
                .env("AE_REAL_GIT", &real_git)
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
        )
        .await;
        assert!(version.status.success());
        assert!(String::from_utf8_lossy(&version.stdout).contains("git version"));

        // 4. Live-flipping mode file to `direct` immediately unblocks the shim without restart.
        write_pipeline_mode_file(dir.path(), "proj_test", PIPELINE_MODE_DIRECT).unwrap();
        let unblocked = run_shim(
            Command::new(&shim_git)
                .args(["push", "--help"])
                .env("AE_REAL_GIT", &real_git)
                .env("AE_GIT_PIPELINE_MODE", PIPELINE_MODE_BRANCH_APPROVAL)
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
        )
        .await;
        let unblocked_stderr = String::from_utf8_lossy(&unblocked.stderr);
        assert!(!unblocked_stderr.contains("[metrodeck pipeline]"));
    }

    #[tokio::test]
    async fn end_to_end_branch_approval_submit_and_local_merge() {
        let dir = TestDir::new("e2e");
        let repo_dir = dir.path().join("demo-repo");
        std::fs::create_dir_all(&repo_dir).unwrap();

        // Initialize a real local git repository with an initial commit on `main`.
        run_git(&repo_dir, &["init", "-b", "main"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.name", "Test User"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.email", "test@example.com"]).await.unwrap();
        std::fs::write(repo_dir.join("hello.txt"), "hello world\n").unwrap();
        run_git(&repo_dir, &["add", "-A"]).await.unwrap();
        run_git(&repo_dir, &["commit", "-m", "initial commit"]).await.unwrap();

        let cfg = AppConfig {
            db_path: dir.path().join("ae.db"),
            credentials_dir: dir.path().join("creds"),
            workspaces_dir: dir.path().join("ws"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let now = Utc::now();
        let (project, _) = state
            .store
            .create_project(Project {
                id: format!("proj_{}", Uuid::now_v7().simple()),
                name: "Demo Code Review".into(),
                description: String::new(),
                category: "dev".into(),
                status: ProjectStatus::Active,
                workspace_seed: Some(repo_dir.to_string_lossy().into_owned()),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // Simulate an agent editing code while on `main`.
        std::fs::write(repo_dir.join("hello.txt"), "hello world\nfrom feature branch\n").unwrap();
        std::fs::write(repo_dir.join("new_file.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();

        let (approval, _seq) = submit_code_review(
            &state,
            SubmitCodeReviewRequest {
                project_id: Some(project.id.clone()),
                agent_id: Some("agent_demo".into()),
                agent_name: Some("Claude Worker".into()),
                title: Some("Add answer helper".into()),
                summary: Some("Adds answer() and updates greeting".into()),
                ..Default::default()
            },
        )
        .await
        .expect("submit_code_review succeeds");

        assert_eq!(approval.kind, ApprovalKind::CodeReview);
        assert_eq!(approval.status, ApprovalStatus::Pending);
        let branch = approval.preview["branch"].as_str().unwrap().to_string();
        assert!(branch.starts_with("ae/add-answer-helper-"), "branch was {branch}");
        assert_eq!(approval.preview["base_branch"].as_str(), Some("main"));
        assert_eq!(approval.preview["files_changed"].as_array().unwrap().len(), 2);
        assert!(approval.preview["diff_patch"]
            .as_str()
            .unwrap()
            .contains("pub fn answer()"));
        assert!(approval.preview["approval_url"]
            .as_str()
            .unwrap()
            .contains(&approval.id));
        assert!(approval.preview["review_url"]
            .as_str()
            .unwrap()
            .contains(&approval.id));

        // Approve the review -> executes trusted host continuation (`merge_local`).
        let (decided, _) = crate::engine::decide_approval(
            &state,
            &approval.id,
            DecideApprovalRequest {
                approve: true,
                note: Some("Looks great!".into()),
                decided_by: Some("operator".into()),
                override_args: Some(json!({ "action": "merge_local" })),
            },
        )
        .await
        .expect("decide_approval succeeds");

        assert_eq!(decided.status, ApprovalStatus::Fulfilled);
        let exec = decided.execution_result.expect("execution_result present");
        assert_eq!(exec["merged"], json!(true));

        // Confirm repo is back on `main` and contains the merged changes.
        let cur_branch = run_git(&repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .unwrap();
        assert_eq!(cur_branch.trim(), "main");
        let content = std::fs::read_to_string(repo_dir.join("new_file.rs")).unwrap();
        assert!(content.contains("42"));
    }

    #[tokio::test]
    async fn default_pipeline_mode_is_branch_approval_and_shim_fails_closed() {
        let now = Utc::now();
        let mut project = Project {
            id: "proj_default_pr".into(),
            name: "Default PR Project".into(),
            description: String::new(),
            category: "dev".into(),
            status: ProjectStatus::Active,
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        // Unset metadata MUST default to PR / branch_approval (NOT direct push).
        assert_eq!(project_git_pipeline_mode(&project), PIPELINE_MODE_BRANCH_APPROVAL);

        project.metadata.insert("git_pipeline_mode".into(), "pr".into());
        assert_eq!(project_git_pipeline_mode(&project), PIPELINE_MODE_BRANCH_APPROVAL);

        project.metadata.insert("git_pipeline_mode".into(), "direct".into());
        assert_eq!(project_git_pipeline_mode(&project), PIPELINE_MODE_DIRECT);

        // Git shim with NO AE_GIT_PIPELINE_MODE env var must fail closed (block `git push`).
        let dir = TestDir::new("shim-default");
        let bin_dir = ensure_git_pipeline_shim(dir.path()).unwrap();
        let shim_git = bin_dir.join("git");
        let real_git = find_real_git_binary();
        let blocked = run_shim(
            Command::new(&shim_git)
                .args(["push", "origin", "main"])
                .env_remove("AE_GIT_PIPELINE_MODE")
                .env_remove("AE_PIPELINE_MODE_FILE")
                .env("AE_REAL_GIT", &real_git),
        )
        .await;
        assert!(!blocked.status.success(), "shim must block `git push` by default");
        assert!(
            String::from_utf8_lossy(&blocked.stderr).contains("Branch Approval"),
            "unexpected stderr: {}",
            String::from_utf8_lossy(&blocked.stderr)
        );
    }

    #[tokio::test]
    async fn end_to_end_branch_approval_push_and_create_pr_with_remote_and_github_api() {
        let dir = TestDir::new("e2e-pr");
        let bare_remote = dir.path().join("origin.git");
        let repo_dir = dir.path().join("work-repo");
        std::fs::create_dir_all(&bare_remote).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();

        // 1. Set up a real bare remote + working repo on `main`.
        run_git(&bare_remote, &["init", "--bare", "-b", "main"]).await.unwrap();
        run_git(&repo_dir, &["init", "-b", "main"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.name", "Test User"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.email", "test@example.com"]).await.unwrap();
        run_git(
            &repo_dir,
            &["remote", "add", "origin", bare_remote.to_str().unwrap()],
        )
        .await
        .unwrap();
        std::fs::write(repo_dir.join("README.md"), "# Demo\n").unwrap();
        run_git(&repo_dir, &["add", "-A"]).await.unwrap();
        run_git(&repo_dir, &["commit", "-m", "initial commit"]).await.unwrap();
        run_git(&repo_dir, &["push", "-u", "origin", "main"]).await.unwrap();
        let main_before = run_git(&bare_remote, &["rev-parse", "refs/heads/main"])
            .await
            .unwrap()
            .trim()
            .to_string();

        let cfg = AppConfig {
            db_path: dir.path().join("ae.db"),
            credentials_dir: dir.path().join("creds"),
            workspaces_dir: dir.path().join("ws"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let now = Utc::now();
        let (project, _) = state
            .store
            .create_project(Project {
                id: format!("proj_{}", Uuid::now_v7().simple()),
                name: "PR Pipeline Repo".into(),
                description: String::new(),
                category: "dev".into(),
                status: ProjectStatus::Active,
                workspace_seed: Some(repo_dir.to_string_lossy().into_owned()),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // 2. Edit a file on `main` and submit code review — default action MUST be `create_pr`.
        std::fs::write(repo_dir.join("feature.rs"), "pub fn pr_mode() -> bool { true }\n").unwrap();
        let (approval, _) = submit_code_review(
            &state,
            SubmitCodeReviewRequest {
                project_id: Some(project.id.clone()),
                title: Some("Add PR mode test".into()),
                summary: Some("Verifies branch push + PR creation".into()),
                ..Default::default()
            },
        )
        .await
        .expect("submit_code_review succeeds");

        let branch = approval.preview["branch"].as_str().unwrap().to_string();
        assert!(branch.starts_with("ae/add-pr-mode-test-"), "unexpected branch: {branch}");
        assert_eq!(approval.preview["has_remote"], json!(true));
        assert_eq!(approval.preview["action"], json!("create_pr"));

        // 3. Approve -> executes `create_pr`, pushes feature branch to `origin`, leaves `main` untouched.
        let (decided, _) = crate::engine::decide_approval(
            &state,
            &approval.id,
            DecideApprovalRequest {
                approve: true,
                note: Some("Ship PR".into()),
                decided_by: Some("operator".into()),
                override_args: None,
            },
        )
        .await
        .expect("decide_approval succeeds");

        assert_eq!(decided.status, ApprovalStatus::Fulfilled);
        let exec = decided.execution_result.expect("execution_result present");
        assert_eq!(exec["action"], json!("create_pr"));
        assert_eq!(exec["pushed"], json!(true));
        assert_eq!(exec["merged"], json!(false));

        // Bare remote MUST contain the feature branch, and `main` MUST remain at initial commit!
        let remote_branch_sha = run_git(&bare_remote, &["rev-parse", &format!("refs/heads/{branch}")])
            .await
            .expect("feature branch was pushed to origin");
        assert!(!remote_branch_sha.trim().is_empty());
        let main_after = run_git(&bare_remote, &["rev-parse", "refs/heads/main"])
            .await
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(main_before, main_after, "PR mode must NOT push directly to main");

        // 4. Verify GitHub API PR creation (201 Created) AND existing-PR fallback (422 -> GET open PR).
        use axum::routing::post;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let post_calls = Arc::new(AtomicUsize::new(0));
        let post_calls_clone = post_calls.clone();
        let mock_app = axum::Router::new().route(
            "/repos/acme/demo/pulls",
            post(move || {
                let calls = post_calls_clone.fetch_add(1, Ordering::SeqCst);
                async move {
                    if calls == 0 {
                        (
                            StatusCode::CREATED,
                            Json(json!({ "html_url": "https://github.com/acme/demo/pull/42" })),
                        )
                    } else {
                        (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({ "message": "Validation Failed: A pull request already exists" })),
                        )
                    }
                }
            })
            .get(|| async {
                (
                    StatusCode::OK,
                    Json(json!([{ "html_url": "https://github.com/acme/demo/pull/42" }])),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });
        let http = reqwest::Client::new();
        let api_base = format!("http://{mock_addr}");

        let (pr1, err1) = try_create_github_pr_via_api(
            &http,
            &api_base,
            "ghp_test",
            "acme",
            "demo",
            &branch,
            "main",
            "Add PR mode test",
            "Body",
        )
        .await;
        assert_eq!(pr1.as_deref(), Some("https://github.com/acme/demo/pull/42"));
        assert!(err1.is_none());

        // Second call hits 422 and must automatically resolve the existing open PR URL!
        let (pr2, err2) = try_create_github_pr_via_api(
            &http,
            &api_base,
            "ghp_test",
            "acme",
            "demo",
            &branch,
            "main",
            "Add PR mode test",
            "Follow-up push",
        )
        .await;
        assert_eq!(pr2.as_deref(), Some("https://github.com/acme/demo/pull/42"));
        assert!(err2.is_none());

        server_handle.abort();
    }

    #[tokio::test]
    async fn repo_subpath_blocks_dotdot_obfuscation_and_symlink_escape() {
        let dir = TestDir::new("subpath-sec");
        let proj_dir = dir.path().join("project");
        let outside_repo = dir.path().join("outside-repo");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::create_dir_all(&outside_repo).unwrap();
        run_git(&outside_repo, &["init", "-b", "main"]).await.unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_repo, proj_dir.join("escape_link")).unwrap();
        }

        let now = Utc::now();
        let project = Project {
            id: "proj_subpath_sec".into(),
            name: "Subpath Sec".into(),
            description: String::new(),
            category: "dev".into(),
            status: ProjectStatus::Active,
            workspace_seed: Some(proj_dir.to_string_lossy().into_owned()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };

        let state = AppState::new(
            crate::state::AppConfig {
                workspaces_dir: dir.path().join("workspaces"),
                db_path: dir.path().join("test.db"),
                ..crate::state::AppConfig::default()
            },
            metrodeck_store::Store::open_in_memory().unwrap(),
        );

        assert!(resolve_repo_for_project(&state, &project, Some("../outside-repo")).await.is_err());
        assert!(resolve_repo_for_project(&state, &project, Some("....//outside-repo")).await.is_err());
        assert!(resolve_repo_for_project(&state, &project, Some("/etc")).await.is_err());
        #[cfg(unix)]
        assert!(resolve_repo_for_project(&state, &project, Some("escape_link")).await.is_err());
    }

    #[tokio::test]
    async fn a_project_with_no_seed_resolves_to_this_hosts_own_clone() {
        // Reported from a live host: `submit_code_review` failed with "project 'aos' has no
        // accessible local folder" for every project whose `workspace_seed` was null — four of
        // them — even though each had a checkout sitting under `workspaces_dir`. Delivery was
        // impossible for those projects, and the error named no remedy.
        //
        // `inspect_project_workspace` already resolved them correctly, because it uses the
        // host-aware variant. This asserts code delivery uses the same one.
        let dir = TestDir::new("noseed");
        let workspaces = dir.path().join("workspaces");
        let clone = workspaces.join("seedless-project");
        std::fs::create_dir_all(&clone).unwrap();
        run_git(&clone, &["init", "-b", "main"]).await.unwrap();

        let now = Utc::now();
        let project = Project {
            id: "prj-noseed".into(),
            name: "Seedless Project".into(),
            description: String::new(),
            category: "dev".into(),
            status: ProjectStatus::Active,
            // The shape that broke: no seed, no `git_local_path`.
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        let state = AppState::new(
            crate::state::AppConfig {
                workspaces_dir: workspaces.clone(),
                db_path: dir.path().join("test.db"),
                ..crate::state::AppConfig::default()
            },
            metrodeck_store::Store::open_in_memory().unwrap(),
        );

        let resolved = resolve_repo_for_project(&state, &project, None)
            .await
            .expect("a project with a checkout under workspaces_dir must resolve");
        assert_eq!(
            std::fs::canonicalize(&resolved).unwrap(),
            std::fs::canonicalize(&clone).unwrap(),
            "should resolve to this host's clone, found by project slug"
        );

        // A project with neither a seed nor a checkout still fails — correctly, since there is
        // genuinely nowhere to deliver to.
        let mut absent = project.clone();
        absent.id = "prj-nothing".into();
        absent.name = "Nothing Here".into();
        assert!(
            resolve_repo_for_project(&state, &absent, None).await.is_err(),
            "no seed and no checkout must still be an error"
        );
    }

    #[tokio::test]
    async fn git_shim_blocks_commit_on_protected_branch_in_pr_mode_and_unblocks_in_direct() {
        let dir = TestDir::new("shim-protected-commit");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        run_git(&repo_dir, &["init", "-b", "main"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.name", "Test User"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.email", "test@example.com"]).await.unwrap();
        std::fs::write(repo_dir.join("a.txt"), "v1\n").unwrap();
        run_git(&repo_dir, &["add", "-A"]).await.unwrap();
        run_git(&repo_dir, &["commit", "-m", "init"]).await.unwrap();

        let bin_dir = ensure_git_pipeline_shim(dir.path()).unwrap();
        let shim_git = bin_dir.join("git");
        let mode_file =
            write_pipeline_mode_file(dir.path(), "proj_guard", PIPELINE_MODE_BRANCH_APPROVAL)
                .unwrap();
        let real_git = find_real_git_binary();

        // 1. In PR (branch_approval) mode, `git commit` directly on `main` MUST be blocked.
        std::fs::write(repo_dir.join("a.txt"), "v2\n").unwrap();
        run_git(&repo_dir, &["add", "-A"]).await.unwrap();
        let blocked = run_shim(
            Command::new(&shim_git)
                .args(["-C", repo_dir.to_str().unwrap(), "commit", "-m", "direct on main"])
                .env("AE_REAL_GIT", &real_git)
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
        )
        .await;
        assert!(!blocked.status.success(), "commit on main must be blocked in PR mode");
        let stderr = String::from_utf8_lossy(&blocked.stderr);
        assert!(
            stderr.contains("protected branch 'main'"),
            "expected protected branch message, got: {stderr}"
        );

        // 2. Switching to a feature branch allows `git commit` via the shim in PR mode.
        run_git(&repo_dir, &["checkout", "-b", "ae/feature-ok"]).await.unwrap();
        let feat_commit = run_shim(
            Command::new(&shim_git)
                .args(["-C", repo_dir.to_str().unwrap(), "commit", "-m", "on feature branch"])
                .env("AE_REAL_GIT", &real_git)
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
        )
        .await;
        assert!(
            feat_commit.status.success(),
            "commit on feature branch should succeed in PR mode: {}",
            String::from_utf8_lossy(&feat_commit.stderr)
        );

        // 3. Flipping live mode file to `direct` immediately unblocks `git commit` on `main`.
        run_git(&repo_dir, &["checkout", "main"]).await.unwrap();
        write_pipeline_mode_file(dir.path(), "proj_guard", PIPELINE_MODE_DIRECT).unwrap();
        std::fs::write(repo_dir.join("a.txt"), "v3 direct\n").unwrap();
        run_git(&repo_dir, &["add", "-A"]).await.unwrap();
        let direct_commit = run_shim(
            Command::new(&shim_git)
                .args(["-C", repo_dir.to_str().unwrap(), "commit", "-m", "direct allowed"])
                .env("AE_REAL_GIT", &real_git)
                .env("AE_GIT_PIPELINE_MODE", PIPELINE_MODE_BRANCH_APPROVAL)
                .env("AE_PIPELINE_MODE_FILE", &mode_file)
        )
        .await;
        assert!(
            direct_commit.status.success(),
            "commit on main must succeed after flipping to direct: {}",
            String::from_utf8_lossy(&direct_commit.stderr)
        );
    }

    #[tokio::test]
    async fn pipeline_mode_toggle_isolates_onto_branch_returns_to_main_and_updates_acp_sessions() {
        let dir = TestDir::new("toggle-roundtrip");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        run_git(&repo_dir, &["init", "-b", "main"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.name", "Test User"]).await.unwrap();
        run_git(&repo_dir, &["config", "user.email", "test@example.com"]).await.unwrap();
        std::fs::write(repo_dir.join("file.txt"), "base\n").unwrap();
        run_git(&repo_dir, &["add", "-A"]).await.unwrap();
        run_git(&repo_dir, &["commit", "-m", "initial"]).await.unwrap();

        let cfg = AppConfig {
            db_path: dir.path().join("ae.db"),
            credentials_dir: dir.path().join("creds"),
            workspaces_dir: dir.path().join("ws"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        let now = Utc::now();
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("git_pipeline_mode".into(), PIPELINE_MODE_DIRECT.into());
        let (project, _) = state
            .store
            .create_project(Project {
                id: format!("proj_{}", Uuid::now_v7().simple()),
                name: "Toggle Roundtrip".into(),
                description: String::new(),
                category: "dev".into(),
                status: ProjectStatus::Active,
                workspace_seed: Some(repo_dir.to_string_lossy().into_owned()),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: meta,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let agent_id = format!("acp-agent-{}", Uuid::now_v7().simple());
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "ACP Worker".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Acp,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some(project.id.clone()),
                integration_id: None,
                clawtree_session: None,
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: true,
                permission_mode: None,
                active_goal: None,
                mcp_ids: Vec::new(),
                status: metrodeck_protocol::EntityStatus::Idle,
                created_at: None,
                updated_at: now,
            })
            .unwrap();

        // Add an uncommitted edit while on `main` in Direct mode
        std::fs::write(repo_dir.join("file.txt"), "uncommitted wip\n").unwrap();

        // 1. Flip Direct -> PR: MUST isolate onto `ae/pr-*`, carry dirty edit, and count ACP session
        let Json(pr_res) = api_set_project_pipeline_mode(
            State(state.clone()),
            AxumPath(project.id.clone()),
            Json(SetPipelineModeRequest {
                mode: "branch_approval".into(),
            }),
        )
        .await
        .expect("switch to branch_approval succeeds");
        assert_eq!(pr_res["mode"], json!("branch_approval"));
        assert_eq!(pr_res["updated_sessions"], json!(1));
        assert_eq!(pr_res["branch_transition"]["action"], json!("isolated"));
        let isolated_br = pr_res["branch_transition"]["current_branch"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(isolated_br.starts_with("ae/pr-"), "got {isolated_br}");
        assert_eq!(
            run_git(&repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
                .await
                .unwrap()
                .trim(),
            isolated_br
        );
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("file.txt")).unwrap(),
            "uncommitted wip\n"
        );

        // 2. Flip PR -> Direct (0 commits ahead): MUST return cleanly to `main`, keep edit, and delete empty `ae/pr-*` branch!
        let Json(dir_res) = api_set_project_pipeline_mode(
            State(state.clone()),
            AxumPath(project.id.clone()),
            Json(SetPipelineModeRequest {
                mode: "direct".into(),
            }),
        )
        .await
        .expect("switch back to direct succeeds");
        assert_eq!(dir_res["mode"], json!("direct"));
        assert_eq!(dir_res["updated_sessions"], json!(1));
        assert_eq!(dir_res["branch_transition"]["action"], json!("returned"));
        assert_eq!(dir_res["branch_transition"]["current_branch"], json!("main"));
        assert_eq!(dir_res["branch_transition"]["deleted_empty_branch"], json!(true));
        assert_eq!(
            run_git(&repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
                .await
                .unwrap()
                .trim(),
            "main"
        );
        assert!(!git_ref_exists(&repo_dir, &format!("refs/heads/{isolated_br}")).await);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("file.txt")).unwrap(),
            "uncommitted wip\n"
        );

        // 3. Flip Direct -> PR again, make a commit on the isolated branch, then flip PR -> Direct:
        //    MUST return cleanly to `main` while preserving the committed `ae/pr-*` branch safely!
        let Json(pr2) = api_set_project_pipeline_mode(
            State(state.clone()),
            AxumPath(project.id.clone()),
            Json(SetPipelineModeRequest {
                mode: "branch_approval".into(),
            }),
        )
        .await
        .unwrap();
        let committed_br = pr2["branch_transition"]["current_branch"]
            .as_str()
            .unwrap()
            .to_string();
        run_git(&repo_dir, &["add", "-A"]).await.unwrap();
        run_git(&repo_dir, &["commit", "-m", "wip commit on isolated branch"])
            .await
            .unwrap();

        let Json(dir2) = api_set_project_pipeline_mode(
            State(state.clone()),
            AxumPath(project.id.clone()),
            Json(SetPipelineModeRequest {
                mode: "direct".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(dir2["branch_transition"]["action"], json!("returned"));
        assert_eq!(dir2["branch_transition"]["current_branch"], json!("main"));
        assert_eq!(dir2["branch_transition"]["deleted_empty_branch"], json!(false));
        assert_eq!(dir2["branch_transition"]["unmerged_commits_on_previous"], json!(1));
        assert_eq!(
            run_git(&repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
                .await
                .unwrap()
                .trim(),
            "main"
        );
        assert!(
            git_ref_exists(&repo_dir, &format!("refs/heads/{committed_br}")).await,
            "branch with unmerged commits must be preserved safely"
        );
    }

    #[tokio::test]
    async fn agents_default_to_separate_git_worktrees_support_opt_in_sharing_and_merge_cleanly() {
        let dir = TestDir::new("per-session-wt");
        let bare_root = dir.path().join("my-github-repo");
        let bare_dir = bare_root.join(".bare");
        let main_wt = bare_root.join("main");
        std::fs::create_dir_all(&bare_dir).unwrap();

        // Construct a real Clawtree `.bare` + `main/` worktree repository
        run_git(&bare_dir, &["init", "--bare", "-b", "main"]).await.unwrap();
        std::fs::write(bare_root.join(".git"), "gitdir: ./.bare\n").unwrap();
        // Seed initial commit via a temp clone or direct worktree
        let seed_dir = dir.path().join("seed");
        std::fs::create_dir_all(&seed_dir).unwrap();
        run_git(&seed_dir, &["init", "-b", "main"]).await.unwrap();
        run_git(&seed_dir, &["config", "user.name", "Test User"]).await.unwrap();
        run_git(&seed_dir, &["config", "user.email", "test@example.com"]).await.unwrap();
        std::fs::write(seed_dir.join("README.md"), "# Repo\n").unwrap();
        run_git(&seed_dir, &["add", "-A"]).await.unwrap();
        run_git(&seed_dir, &["commit", "-m", "initial commit"]).await.unwrap();
        run_git(&seed_dir, &["remote", "add", "origin", bare_dir.to_str().unwrap()])
            .await
            .unwrap();
        run_git(&seed_dir, &["push", "origin", "main"]).await.unwrap();
        run_git(
            &bare_root,
            &["worktree", "add", main_wt.to_str().unwrap(), "main"],
        )
        .await
        .unwrap();
        run_git(&main_wt, &["config", "user.name", "Test User"]).await.unwrap();
        run_git(&main_wt, &["config", "user.email", "test@example.com"]).await.unwrap();

        let cfg = AppConfig {
            db_path: dir.path().join("ae.db"),
            credentials_dir: dir.path().join("creds"),
            workspaces_dir: dir.path().join("ws"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        let now = Utc::now();
        let (project, _) = state
            .store
            .create_project(Project {
                id: format!("proj_{}", Uuid::now_v7().simple()),
                name: "GitHub Worktrees Demo".into(),
                description: String::new(),
                category: "dev".into(),
                status: ProjectStatus::Active,
                workspace_seed: Some(main_wt.to_string_lossy().into_owned()),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // 1. Spawn two default agents -> MUST each get their own sibling worktree & branch!
        let (a1, _) = crate::engine::spawn_agent(
            &state,
            metrodeck_protocol::SpawnAgentRequest {
                name: "Backend Worker".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                role: "worker".into(),
                host_id: None,
                infra_id: None,
                sandbox_id: None,
                project_id: Some(project.id.clone()),
                integration_id: None,
                mcp_ids: vec![],
                workspace_seed: None,
                initial_prompt: None,
                yolo: false,
                permission_mode: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                transport: Default::default(),
                worktree_mode: Default::default(),
                worktree_branch: None,
                shared_worktree_agent_id: None,
            },
        )
        .await
        .expect("spawn a1");

        let (a2, _) = crate::engine::spawn_agent(
            &state,
            metrodeck_protocol::SpawnAgentRequest {
                name: "UI Worker".into(),
                runtime: metrodeck_protocol::AgentRuntime::Agy,
                role: "worker".into(),
                host_id: None,
                infra_id: None,
                sandbox_id: None,
                project_id: Some(project.id.clone()),
                integration_id: None,
                mcp_ids: vec![],
                workspace_seed: None,
                initial_prompt: None,
                yolo: false,
                permission_mode: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                transport: Default::default(),
                worktree_mode: Default::default(),
                worktree_branch: None,
                shared_worktree_agent_id: None,
            },
        )
        .await
        .expect("spawn a2");

        assert_eq!(a1.worktree_mode, metrodeck_protocol::WorktreeMode::Isolated);
        assert_eq!(a2.worktree_mode, metrodeck_protocol::WorktreeMode::Isolated);
        let wt1 = PathBuf::from(a1.worktree_path.as_deref().expect("a1 has worktree"));
        let wt2 = PathBuf::from(a2.worktree_path.as_deref().expect("a2 has worktree"));
        assert!(wt1.is_dir() && wt2.is_dir());
        assert_ne!(wt1, wt2, "parallel agents must get separate worktrees by default");
        assert_ne!(a1.worktree_branch, a2.worktree_branch);
        // Sibling inside `.bare` root!
        assert_eq!(
            wt1.parent().unwrap(),
            std::fs::canonicalize(&bare_root).unwrap()
        );

        // 2. Explicit opt-in: spawn a3 sharing a1's worktree!
        let (a3, _) = crate::engine::spawn_agent(
            &state,
            metrodeck_protocol::SpawnAgentRequest {
                name: "Pair Partner".into(),
                runtime: metrodeck_protocol::AgentRuntime::Codex,
                role: "worker".into(),
                host_id: None,
                infra_id: None,
                sandbox_id: None,
                project_id: Some(project.id.clone()),
                integration_id: None,
                mcp_ids: vec![],
                workspace_seed: None,
                initial_prompt: None,
                yolo: false,
                permission_mode: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                transport: Default::default(),
                worktree_mode: metrodeck_protocol::WorktreeMode::Shared,
                worktree_branch: None,
                shared_worktree_agent_id: Some(a1.entity_id.clone()),
            },
        )
        .await
        .expect("spawn a3");
        assert_eq!(a3.worktree_mode, metrodeck_protocol::WorktreeMode::Shared);
        assert_eq!(a3.worktree_path, a1.worktree_path);
        assert_eq!(a3.worktree_branch, a1.worktree_branch);

        // 3. Agent 1 edits its own worktree and calls submit_code_review -> MUST review wt1 and merge into main_wt cleanly!
        std::fs::write(wt1.join("backend.rs"), "pub fn ok() -> bool { true }\n").unwrap();
        let (review, _) = submit_code_review(
            &state,
            SubmitCodeReviewRequest {
                project_id: Some(project.id.clone()),
                agent_id: Some(a1.entity_id.clone()),
                title: Some("Add backend helper".into()),
                summary: Some("From isolated worktree".into()),
                ..Default::default()
            },
        )
        .await
        .expect("submit_code_review from isolated worktree succeeds");
        assert_eq!(
            review.preview["branch"].as_str(),
            a1.worktree_branch.as_deref()
        );

        let (decided, _) = crate::engine::decide_approval(
            &state,
            &review.id,
            DecideApprovalRequest {
                approve: true,
                note: None,
                decided_by: Some("operator".into()),
                override_args: Some(json!({ "action": "merge_local" })),
            },
        )
        .await
        .expect("merge_local from linked worktree into main worktree succeeds");
        assert_eq!(decided.status, ApprovalStatus::Fulfilled);
        assert!(
            main_wt.join("backend.rs").is_file(),
            "merged file must appear in main worktree"
        );

        // 4. Deleting a2 (clean, unshared) cleans up wt2; deleting a1 (still shared with a3) MUST keep wt1!
        let all = state.store.list_agent_sessions().unwrap();
        cleanup_session_worktree(&a2, &all).await;
        assert!(!wt2.exists(), "clean unshared isolated worktree should be pruned");
        cleanup_session_worktree(&a1, &all).await;
        assert!(wt1.exists(), "worktree shared with active teammate must NOT be deleted");
    }

    #[tokio::test]
    async fn parse_remote_owner_repo_and_shim_block_traversal_and_bypass_tricks() {
        assert_eq!(
            parse_remote_owner_repo("https://github.com/AlwaysOverScope/metrodeck.git"),
            Some(("github.com".into(), "AlwaysOverScope".into(), "metrodeck".into()))
        );
        assert_eq!(
            parse_remote_owner_repo("git@gitlab.com:org/sub/repo.git"),
            Some(("gitlab.com".into(), "org/sub".into(), "repo".into()))
        );
        assert!(parse_remote_owner_repo("https://github.com/../admin/repo").is_none());
        assert!(parse_remote_owner_repo("https://github.com/org/repo?x=1").is_none());
        assert!(parse_remote_owner_repo("https://github.com/org/repo#frag").is_none());
        assert!(parse_remote_owner_repo("https://github.com/org/repo%2fother").is_none());

        let dir = TestDir::new("shim-r4-bypass");
        let bin_dir = ensure_git_pipeline_shim(dir.path()).unwrap();
        let shim_git = bin_dir.join("git");
        let mode_file =
            write_pipeline_mode_file(dir.path(), "proj_r4", PIPELINE_MODE_BRANCH_APPROVAL).unwrap();
        let real_git = find_real_git_binary();

        for bypass_args in [
            vec!["-c", "alias.p=push", "p", "origin", "main"],
            vec!["-calias.p=push", "p"],
            vec!["send-pack", "origin", "HEAD"],
            vec!["update-ref", "refs/heads/main", "HEAD"],
            vec!["--git-dir=/tmp/other.git", "commit", "-m", "x"],
        ] {
            let out = run_shim(
                Command::new(&shim_git)
                    .args(&bypass_args)
                    .env("AE_REAL_GIT", &real_git)
                    .env("AE_PIPELINE_MODE_FILE", &mode_file),
            )
            .await;
            assert!(
                !out.status.success(),
                "shim must block bypass args {bypass_args:?}"
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bin_mode = std::fs::metadata(&bin_dir).unwrap().permissions().mode() & 0o777;
            let file_mode = std::fs::metadata(&mode_file).unwrap().permissions().mode() & 0o777;
            let dir_mode = std::fs::metadata(mode_file.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(bin_mode, 0o700);
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
    }
}

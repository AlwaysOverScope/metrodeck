//! HTTP REST API handlers for `/api/v1/extensions*`.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use metrodeck_protocol::{
    CompatibilityRequirements, ExtensionCatalogItem, ExtensionKind, ExtensionPackage,
    ExtensionPermissionMode, ExtensionRuntime, ExtensionScope, HealthState,
    InstallExtensionRequest, PreviewExtensionSourceRequest, TestExtensionActionRequest,
    ToolInvokeRequest, UpdateExtensionRequest,
};
use serde_json::{json, Value};
use tokio::process::Command;
use uuid::Uuid;

use super::catalog::catalog_item_to_package;
use super::runtime::{mcp_http_call, mcp_stdio_call, parse_mcp_discovered_actions};
use super::{
    api_err, cleanup_extension_tools_and_policy, core_catalog_definitions,
    delete_extension_secrets, execute_extension_action, hydrate_secret_flags,
    load_extension_secrets, save_extension_secrets, semver_is_newer,
    sync_extension_to_tools_and_policy, validate_extension_id, validate_outbound_http_url,
    validate_outbound_remote_http_url, ApiResult,
};
use crate::state::AppState;

// ============================================================================
// HTTP REST API Handlers (`/api/v1/extensions*`)
// ============================================================================

/// `GET /api/v1/extensions` — List all installed extensions (with live Vault `is_set` flags)
/// plus the curated 1-click Core Extensions Catalog.
pub async fn api_list_extensions(State(state): State<AppState>) -> ApiResult<Value> {
    let mut installed_raw = state
        .store
        .list_extensions()
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if installed_raw.is_empty() {
        super::ensure_default_core_extensions(&state);
        installed_raw = state
            .store
            .list_extensions()
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    let installed_versions: std::collections::HashMap<String, String> = installed_raw
        .iter()
        .map(|e| (e.id.clone(), e.version.clone()))
        .collect();
    let installed: Vec<ExtensionPackage> = installed_raw
        .into_iter()
        .map(|e| hydrate_secret_flags(&state, e))
        .collect();
    let outdated_count = installed.iter().filter(|e| e.update_available).count();
    let incompatible_count = installed
        .iter()
        .filter(|e| {
            e.compatibility_report
                .as_ref()
                .map(|r| !r.compatible)
                .unwrap_or(false)
        })
        .count();
    let catalog: Vec<ExtensionCatalogItem> = core_catalog_definitions()
        .into_iter()
        .map(|mut item| {
            if let Some(iv) = installed_versions.get(&item.id) {
                item.installed = true;
                item.installed_version = Some(iv.clone());
                item.update_available = semver_is_newer(&item.version, iv);
            }
            item
        })
        .collect();
    Ok(Json(json!({
        "ok": true,
        "installed": installed,
        "catalog": catalog,
        "outdated_count": outdated_count,
        "incompatible_count": incompatible_count,
        "daemon_supported_apis": crate::compat::daemon_supported_apis(),
    })))
}

/// `GET /api/v1/extensions/{id}`
pub async fn api_get_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "extension": hydrate_secret_flags(&state, ext),
    })))
}

// ============================================================================
// External Git Repo & Local Manifest Helpers
// ============================================================================

const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
const DEFAULT_MANIFEST_FILENAME: &str = "metrodeck-extension.json";

fn extensions_repos_root(state: &AppState) -> PathBuf {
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
    abs_base.join("extensions")
}

fn extension_repo_dir(state: &AppState, ext_id: &str) -> Result<PathBuf, String> {
    validate_extension_id(ext_id)?;
    let root = extensions_repos_root(state);
    let dest = root.join(ext_id.trim());
    if dest.parent() != Some(root.as_path()) {
        return Err("extension repository path escaped root directory".into());
    }
    Ok(dest)
}

fn validate_git_repo_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("git_repo_url is required".into());
    }
    if trimmed.starts_with('-')
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`' | '$' | ';' | '|' | '&'))
    {
        return Err("git_repo_url contains invalid characters".into());
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        let _ = validate_outbound_remote_http_url(trimmed, &[])?;
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with("ssh://") || trimmed.starts_with("git@") {
        return Ok(trimmed.to_string());
    }
    Err("git_repo_url must start with https://, http://, ssh://, or git@".into())
}

fn validate_git_ref(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("git_ref is empty".into());
    }
    if trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid git_ref '{trimmed}'"));
    }
    Ok(trimmed.to_string())
}

fn sanitize_manifest_subpath(raw: Option<&str>) -> Result<PathBuf, String> {
    let cleaned = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_MANIFEST_FILENAME)
        .trim_start_matches('/');
    let mut rel = PathBuf::new();
    for comp in Path::new(cleaned).components() {
        match comp {
            Component::Normal(seg) => {
                if seg.to_string_lossy().contains('\0') {
                    return Err("manifest_subpath contains NUL byte".into());
                }
                rel.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("manifest_subpath cannot escape repository root".into());
            }
        }
    }
    if rel.as_os_str().is_empty() {
        return Ok(PathBuf::from(DEFAULT_MANIFEST_FILENAME));
    }
    Ok(rel)
}

fn expand_tilde_local_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn read_manifest_from_file(path: &Path) -> Result<ExtensionPackage, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot read manifest '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("'{}' is not a file", path.display()));
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "manifest '{}' exceeds maximum allowed size ({} KiB)",
            path.display(),
            MAX_MANIFEST_BYTES / 1024
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed reading manifest '{}': {e}", path.display()))?;
    let mut pkg: ExtensionPackage = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid extension manifest JSON in '{}': {e}", path.display()))?;
    validate_extension_id(&pkg.id)?;
    pkg.kind = ExtensionKind::Custom;
    Ok(pkg)
}

/// Resolve relative `endpoint` and relative `./...` script arguments strictly inside `base_dir`
/// so extensions cloned from external repositories run immediately without hardcoded absolute paths.
fn resolve_relative_extension_paths(pkg: &mut ExtensionPackage, base_dir: &Path) -> Result<(), String> {
    if !matches!(pkg.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio) {
        return Ok(());
    }
    let canon_base = std::fs::canonicalize(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());
    let resolve_candidate = |raw: &str| -> Result<Option<PathBuf>, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            return Ok(None);
        }
        let looks_relative = trimmed.starts_with("./")
            || trimmed.starts_with("../")
            || trimmed.contains('/')
            || trimmed.contains('\\');
        let joined = canon_base.join(p);
        if !looks_relative && !joined.exists() {
            return Ok(None);
        }
        let canon = std::fs::canonicalize(&joined).map_err(|_| {
            format!(
                "relative extension path '{trimmed}' does not exist inside '{}'",
                canon_base.display()
            )
        })?;
        if !canon.starts_with(&canon_base) {
            return Err(format!(
                "relative extension path '{trimmed}' escapes extension directory"
            ));
        }
        Ok(Some(canon))
    };

    if let Some(resolved_ep) = resolve_candidate(&pkg.endpoint)? {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&resolved_ep) {
                let mode = meta.permissions().mode();
                if mode & 0o111 == 0 {
                    let _ = std::fs::set_permissions(
                        &resolved_ep,
                        std::fs::Permissions::from_mode(mode | 0o755),
                    );
                }
            }
        }
        pkg.endpoint = resolved_ep.to_string_lossy().to_string();
    }

    for arg in &mut pkg.args {
        if arg.trim().starts_with("./") || arg.trim().starts_with("../") {
            if let Some(resolved_arg) = resolve_candidate(arg)? {
                *arg = resolved_arg.to_string_lossy().to_string();
            }
        }
    }
    Ok(())
}

fn parse_github_owner_repo(repo_url: &str) -> Option<(String, String)> {
    let parsed = reqwest::Url::parse(repo_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "github.com" && host != "www.github.com" {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None;
    }
    let owner = segs[0].to_string();
    let repo = segs[1].trim_end_matches(".git").to_string();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner, repo))
}

pub(crate) async fn read_bounded_manifest_bytes(
    mut resp: reqwest::Response,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > MAX_MANIFEST_BYTES {
            return Err(format!(
                "manifest response exceeds maximum allowed size ({MAX_MANIFEST_BYTES} bytes)"
            ));
        }
    }
    let max_bytes = MAX_MANIFEST_BYTES as usize;
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading manifest body: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "manifest response exceeds maximum allowed size ({MAX_MANIFEST_BYTES} bytes)"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub(crate) async fn read_bounded_manifest_json(
    resp: reqwest::Response,
) -> Result<ExtensionPackage, String> {
    let buf = read_bounded_manifest_bytes(resp).await?;
    serde_json::from_slice::<ExtensionPackage>(&buf)
        .map_err(|e| format!("invalid extension manifest JSON: {e}"))
}

fn copy_dir_recursive_safe(src: &Path, dst: &Path) -> Result<(), String> {
    let canon_src = std::fs::canonicalize(src)
        .map_err(|e| format!("canonicalize clone dir {}: {e}", src.display()))?;
    copy_dir_recursive_inner(&canon_src, &canon_src, dst)
}

fn copy_dir_recursive_inner(root_canon: &Path, src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("create destination dir {}: {e}", dst.display()))?;
    let rd = std::fs::read_dir(src)
        .map_err(|e| format!("read source dir {}: {e}", src.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("read dir entry: {e}"))?;
        let name = entry.file_name();
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let meta = std::fs::symlink_metadata(&src_path)
            .map_err(|e| format!("stat {}: {e}", src_path.display()))?;
        if meta.file_type().is_symlink() {
            // Never follow or copy symlinks that escape the cloned repository root.
            if let Ok(resolved) = std::fs::canonicalize(&src_path) {
                if !resolved.starts_with(root_canon) {
                    return Err(format!(
                        "cloned extension contains symlink escaping repository root: {}",
                        src_path.display()
                    ));
                }
            }
            continue;
        }
        if meta.is_dir() {
            copy_dir_recursive_inner(root_canon, &src_path, &dst_path)?;
        } else if meta.is_file() {
            std::fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("copy {} to {}: {e}", src_path.display(), dst_path.display()))?;
            #[cfg(unix)]
            {
                let _ = std::fs::set_permissions(&dst_path, meta.permissions());
            }
        }
    }
    Ok(())
}

async fn try_fetch_github_raw_manifest(
    repo_url: &str,
    git_ref: Option<&str>,
    subpath: &Path,
) -> Option<ExtensionPackage> {
    let (owner, repo) = parse_github_owner_repo(repo_url)?;
    let sub_str = subpath.to_string_lossy().replace('\\', "/");
    let refs: Vec<String> = match git_ref {
        Some(r) => vec![r.to_string()],
        None => vec!["main".into(), "master".into()],
    };
    let client = crate::net_security::build_remote_http_client(Duration::from_secs(8)).ok()?;
    for branch in refs {
        let raw_url = format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{sub_str}");
        let Ok(resp) = client.get(&raw_url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        if let Ok(mut pkg) = read_bounded_manifest_json(resp).await {
            if validate_extension_id(&pkg.id).is_ok() {
                pkg.kind = ExtensionKind::Custom;
                return Some(pkg);
            }
        }
    }
    None
}

/// Reject symlinks anywhere inside `root` (checked via `symlink_metadata`, never following
/// symlinks) so malicious Git repositories cannot sneak symlinks into manifest reads or installs.
fn reject_symlinks_recursive(root: &Path) -> Result<(), String> {
    let root_meta = std::fs::symlink_metadata(root)
        .map_err(|e| format!("failed to inspect extension directory {}: {e}", root.display()))?;
    if root_meta.file_type().is_symlink() {
        return Err(format!("symlink not permitted at extension root '{}'", root.display()));
    }
    if !root_meta.is_dir() {
        return Ok(());
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to scan directory {}: {e}", dir.display()))?;
        for entry_res in entries {
            let entry = entry_res.map_err(|e| format!("failed to read directory entry: {e}"))?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "extension archive/repository contains forbidden symlink '{}'",
                    path.display()
                ));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

async fn shallow_clone_git_repo(
    repo_url: &str,
    git_ref: Option<&str>,
    dest: &Path,
) -> Result<(), String> {
    if dest.exists() {
        let _ = std::fs::remove_dir_all(dest);
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create extension directory failed: {e}"))?;
    }
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "protocol.file.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .arg("clone")
        .arg("--depth")
        .arg("1");
    if let Some(r) = git_ref {
        cmd.arg("--branch").arg(r);
    }
    cmd.arg("--").arg(repo_url).arg(dest);
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| "git clone timed out after 60s".to_string())?
        .map_err(|e| format!("failed to run git clone: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let _ = std::fs::remove_dir_all(dest);
        return Err(format!("git clone failed: {}", stderr.trim()));
    }
    Ok(())
}

fn build_extension_security_warnings(pkg: &ExtensionPackage) -> (bool, Vec<String>) {
    let mut warnings = Vec::new();
    let requires_trust = matches!(pkg.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio);
    match pkg.runtime {
        ExtensionRuntime::Script => {
            warnings.push(format!(
                "Executes local command '{}' on the daemon host (runtime: script).",
                pkg.endpoint
            ));
        }
        ExtensionRuntime::McpStdio => {
            warnings.push(format!(
                "Spawns local MCP stdio process '{}' on the daemon host.",
                pkg.endpoint
            ));
        }
        ExtensionRuntime::Http | ExtensionRuntime::McpHttp => {
            if !pkg.endpoint.trim().is_empty() {
                warnings.push(format!("Sends HTTP requests to '{}'.", pkg.endpoint.trim()));
            }
        }
        ExtensionRuntime::Builtin => {}
    }
    if !pkg.secret_fields.is_empty() {
        let keys: Vec<&str> = pkg.secret_fields.iter().map(|s| s.key.as_str()).collect();
        warnings.push(format!(
            "Declares {} host Vault secret(s): {}.",
            keys.len(),
            keys.join(", ")
        ));
    }
    if !pkg.required_domains.is_empty() {
        warnings.push(format!(
            "Allowed outbound domains: {}.",
            pkg.required_domains.join(", ")
        ));
    }
    (requires_trust, warnings)
}

fn encode_git_source_url(repo_url: &str, git_ref: Option<&str>, subpath: &Path) -> String {
    let mut s = format!("git+{repo_url}");
    let sub = subpath.to_string_lossy().replace('\\', "/");
    let mut params = Vec::new();
    if let Some(r) = git_ref {
        params.push(format!("ref={r}"));
    }
    if sub != DEFAULT_MANIFEST_FILENAME {
        params.push(format!("manifest={sub}"));
    }
    if !params.is_empty() {
        s.push('#');
        s.push_str(&params.join("&"));
    }
    s
}

fn decode_git_source_url(source: &str) -> Option<(String, Option<String>, PathBuf)> {
    let rest = source.strip_prefix("git+")?;
    let (repo_url, frag) = match rest.split_once('#') {
        Some((u, f)) => (u.to_string(), Some(f)),
        None => (rest.to_string(), None),
    };
    let mut git_ref = None;
    let mut subpath = PathBuf::from(DEFAULT_MANIFEST_FILENAME);
    if let Some(f) = frag {
        for pair in f.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "ref" && !v.is_empty() {
                    git_ref = Some(v.to_string());
                } else if k == "manifest" && !v.is_empty() {
                    if let Ok(p) = sanitize_manifest_subpath(Some(v)) {
                        subpath = p;
                    }
                }
            }
        }
    }
    Some((repo_url, git_ref, subpath))
}

/// `POST /api/v1/extensions/preview` — Inspect an external Git repository, local manifest path,
/// or manifest URL without executing anything so the operator can review permissions and trust.
pub async fn api_preview_extension_source(
    State(state): State<AppState>,
    Json(req): Json<PreviewExtensionSourceRequest>,
) -> ApiResult<Value> {
    let subpath = sanitize_manifest_subpath(req.manifest_subpath.as_deref())
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;

    let (pkg, resolved_source) = if let Some(repo_raw) = req
        .git_repo_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let repo_url = validate_git_repo_url(repo_raw)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let git_ref = req
            .git_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_git_ref)
            .transpose()
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;

        let manifest = if let Some(fast) =
            try_fetch_github_raw_manifest(&repo_url, git_ref.as_deref(), &subpath).await
        {
            fast
        } else {
            let tmp = std::env::temp_dir()
                .join(format!("mdt-ext-preview-{}", Uuid::now_v7().simple()));
            let clone_res = shallow_clone_git_repo(&repo_url, git_ref.as_deref(), &tmp).await;
            if let Err(e) = clone_res {
                return Err(api_err(StatusCode::BAD_GATEWAY, e));
            }
            if let Err(e) = reject_symlinks_recursive(&tmp) {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(api_err(StatusCode::BAD_REQUEST, e));
            }
            let read_res = read_manifest_from_file(&tmp.join(&subpath));
            let _ = std::fs::remove_dir_all(&tmp);
            read_res.map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?
        };
        let src = encode_git_source_url(&repo_url, git_ref.as_deref(), &subpath);
        (manifest, src)
    } else if let Some(local_raw) = req
        .local_manifest_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if local_raw.contains('\0') {
            return Err(api_err(StatusCode::BAD_REQUEST, "local_manifest_path contains NUL"));
        }
        let expanded = expand_tilde_local_path(local_raw);
        let manifest_file = if expanded.is_dir() {
            expanded.join(&subpath)
        } else {
            expanded
        };
        let manifest = read_manifest_from_file(&manifest_file)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let abs = std::fs::canonicalize(&manifest_file).unwrap_or(manifest_file);
        (manifest, format!("file://{}", abs.display()))
    } else if let Some(url) = req
        .manifest_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let parsed_url = validate_outbound_remote_http_url(url, &[])
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid manifest_url: {e}")))?;
        let client = crate::net_security::build_remote_http_client(Duration::from_secs(12))
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let resp = client
            .get(parsed_url)
            .send()
            .await
            .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("fetch manifest failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(api_err(
                StatusCode::BAD_GATEWAY,
                format!("manifest URL returned HTTP {}", resp.status()),
            ));
        }
        let mut manifest: ExtensionPackage = read_bounded_manifest_json(resp)
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        validate_extension_id(&manifest.id)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        manifest.kind = ExtensionKind::Custom;
        (manifest, url.to_string())
    } else {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "Provide git_repo_url, local_manifest_path, or manifest_url to preview",
        ));
    };

    let (requires_trust_confirmation, security_warnings) = build_extension_security_warnings(&pkg);
    let catalog_now = core_catalog_definitions();
    let core_status_map: std::collections::HashMap<String, bool> = state
        .store
        .list_extensions()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == ExtensionKind::Core)
        .map(|e| (e.id, e.enabled))
        .collect();
    let compatibility_report = crate::compat::evaluate_extension_compatibility(
        &pkg,
        &crate::compat::DaemonCompatProfile::current(),
        &catalog_now,
        &core_status_map,
        None,
    );

    Ok(Json(json!({
        "ok": true,
        "manifest": pkg,
        "resolved_source": resolved_source,
        "requires_trust_confirmation": requires_trust_confirmation,
        "security_warnings": security_warnings,
        "compatibility_report": compatibility_report,
    })))
}

/// `POST /api/v1/extensions` — 1-click install from Core Catalog, Git Repository, Local Manifest,
/// remote Manifest URL, MCP server, or Guided Custom Extension Builder.
pub async fn api_install_extension(
    State(state): State<AppState>,
    Json(req): Json<InstallExtensionRequest>,
) -> ApiResult<Value> {
    let mut pkg = if let Some(catalog_id) = req.catalog_id.as_deref().filter(|s| !s.trim().is_empty())
    {
        let item = core_catalog_definitions()
            .into_iter()
            .find(|c| c.id == catalog_id)
            .ok_or_else(|| api_err(StatusCode::NOT_FOUND, format!("Unknown catalog_id '{catalog_id}'")))?;
        catalog_item_to_package(item)
    } else if let Some(repo_raw) = req
        .git_repo_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let repo_url = validate_git_repo_url(repo_raw)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let git_ref = req
            .git_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_git_ref)
            .transpose()
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let subpath = sanitize_manifest_subpath(req.manifest_subpath.as_deref())
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;

        let tmp = std::env::temp_dir().join(format!("mdt-ext-clone-{}", Uuid::now_v7().simple()));
        shallow_clone_git_repo(&repo_url, git_ref.as_deref(), &tmp)
            .await
            .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;

        if let Err(e) = reject_symlinks_recursive(&tmp) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(api_err(StatusCode::BAD_REQUEST, e));
        }

        let mut fetched = match read_manifest_from_file(&tmp.join(&subpath)) {
            Ok(m) => m,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(api_err(StatusCode::BAD_REQUEST, e));
            }
        };

        if matches!(fetched.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
            && !req.trust_local_exec
        {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "This Git repository executes a local command on the host. Preview the manifest and confirm trust (`trust_local_exec: true`) before installing.",
            ));
        }

        let dest = match extension_repo_dir(&state, &fetched.id) {
            Ok(d) => d,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(api_err(StatusCode::BAD_REQUEST, e));
            }
        };
        if dest.exists() {
            let _ = std::fs::remove_dir_all(&dest);
        }
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Move validated cloned repo into data/extensions/<id> (fallback to safe recursive copy
        // across filesystems — NEVER re-clone from remote to prevent TOCTOU swap attacks).
        if std::fs::rename(&tmp, &dest).is_err() {
            let copy_res = copy_dir_recursive_safe(&tmp, &dest);
            let _ = std::fs::remove_dir_all(&tmp);
            copy_res.map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        }

        if let Err(e) = resolve_relative_extension_paths(&mut fetched, &dest) {
            let _ = std::fs::remove_dir_all(&dest);
            return Err(api_err(StatusCode::BAD_REQUEST, e));
        }
        fetched.kind = ExtensionKind::Custom;
        fetched.source_url = Some(encode_git_source_url(&repo_url, git_ref.as_deref(), &subpath));
        fetched.permission_mode = ExtensionPermissionMode::AskApproval;
        fetched.installed_at = Utc::now();
        fetched.updated_at = Utc::now();
        fetched
    } else if let Some(local_raw) = req
        .local_manifest_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if local_raw.contains('\0') {
            return Err(api_err(StatusCode::BAD_REQUEST, "local_manifest_path contains NUL"));
        }
        let subpath = sanitize_manifest_subpath(req.manifest_subpath.as_deref())
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let expanded = expand_tilde_local_path(local_raw);
        let manifest_file = if expanded.is_dir() {
            expanded.join(&subpath)
        } else {
            expanded
        };
        let mut fetched = read_manifest_from_file(&manifest_file)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        if matches!(fetched.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
            && !req.trust_local_exec
        {
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "This local extension executes a host command. Confirm trust (`trust_local_exec: true`) before installing.",
            ));
        }
        let base_dir = manifest_file
            .parent()
            .unwrap_or_else(|| Path::new("."));
        resolve_relative_extension_paths(&mut fetched, base_dir)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let abs = std::fs::canonicalize(&manifest_file).unwrap_or(manifest_file);
        fetched.kind = ExtensionKind::Custom;
        fetched.source_url = Some(format!("file://{}", abs.display()));
        fetched.permission_mode = ExtensionPermissionMode::AskApproval;
        fetched.installed_at = Utc::now();
        fetched.updated_at = Utc::now();
        fetched
    } else if let Some(url) = req.manifest_url.as_deref().filter(|s| !s.trim().is_empty()) {
        let parsed_manifest_url = validate_outbound_remote_http_url(url, &[])
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid manifest_url: {e}")))?;
        let client = crate::net_security::build_remote_http_client(Duration::from_secs(12))
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let resp = client
            .get(parsed_manifest_url)
            .send()
            .await
            .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("fetch manifest failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(api_err(
                StatusCode::BAD_GATEWAY,
                format!("manifest URL returned HTTP {}", resp.status()),
            ));
        }
        let mut fetched = read_bounded_manifest_json(resp)
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        validate_extension_id(&fetched.id)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        // Never allow remote untrusted manifests to register local host commands without explicit trust.
        if matches!(fetched.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
            && !req.trust_local_exec
        {
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "Remote manifest URLs registering Script or MCP Stdio commands require explicit trust confirmation after preview.",
            ));
        }
        fetched.kind = ExtensionKind::Custom;
        fetched.source_url = Some(url.trim().to_string());
        // Always start remote manifests in AskApproval mode until explicitly changed by the operator.
        fetched.permission_mode = ExtensionPermissionMode::AskApproval;
        fetched.installed_at = Utc::now();
        fetched.updated_at = Utc::now();
        fetched
    } else {
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| api_err(StatusCode::BAD_REQUEST, "Extension name is required"))?
            .to_string();
        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| metrodeck_protocol::unique_id(&name, "ext"));
        validate_extension_id(&id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let runtime = req.runtime.unwrap_or(ExtensionRuntime::Script);
        if matches!(runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
            && !req.trust_local_exec
        {
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "Creating a Script or MCP Stdio extension requires explicit trust confirmation (`trust_local_exec: true`).",
            ));
        }
        let now = Utc::now();
        ExtensionPackage {
            id,
            name,
            version: req.version.unwrap_or_else(|| "0.1.0".into()),
            available_version: None,
            update_available: false,
            description: req.description.unwrap_or_default(),
            kind: ExtensionKind::Custom,
            runtime,
            extends_core: req.extends_core.clone(),
            source_url: None,
            endpoint: req.endpoint.clone().unwrap_or_default(),
            args: req.args.clone(),
            target_infra_id: req.target_infra_id.clone().filter(|s| !s.trim().is_empty()),
            enabled: req.enabled.unwrap_or(true),
            permission_mode: req.permission_mode.unwrap_or(ExtensionPermissionMode::AskApproval),
            scope: req.scope.unwrap_or(ExtensionScope::AllProjects),
            project_ids: req.project_ids.clone(),
            config_schema: req.config_schema.clone(),
            config_values: req.config_values.clone(),
            secret_fields: req.secret_fields.clone(),
            actions: req.actions.clone(),
            required_domains: req.required_domains.clone(),
            compatibility: req.compatibility.clone().unwrap_or_else(|| CompatibilityRequirements {
                min_daemon_version: Some(crate::updater::DAEMON_VERSION.to_string()),
                max_daemon_version: None,
                protocol_version: Some(crate::updater::PROTOCOL_VERSION),
                uses_apis: crate::compat::default_runtime_apis(runtime),
                min_sdk_version: None,
            }),
            compatibility_report: None,
            auto_disabled_reason: None,
            health: HealthState::Healthy,
            health_detail: Some("Installed".into()),
            tags: if req.tags.is_empty() {
                vec!["custom".into()]
            } else {
                req.tags.clone()
            },
            installed_at: now,
            updated_at: now,
        }
    };

    // Apply any explicit overrides provided alongside catalog_id / manifest_url
    if let Some(t) = req.target_infra_id.as_deref() {
        pkg.target_infra_id = if t.trim().is_empty() {
            None
        } else {
            Some(t.trim().to_string())
        };
    }
    if let Some(pm) = req.permission_mode {
        pkg.permission_mode = pm;
    }
    if let Some(en) = req.enabled {
        pkg.enabled = en;
    }
    if !req.config_values.is_empty() {
        for (k, v) in req.config_values {
            pkg.config_values.insert(k, v);
        }
    }
    if let Some(compat) = req.compatibility {
        pkg.compatibility = compat;
    }
    let catalog_now = core_catalog_definitions();
    pkg.compatibility = crate::compat::effective_extension_compatibility(&pkg, &catalog_now);
    let target_now = crate::compat::DaemonCompatProfile::current();
    let (compat_ok, compat_reasons, _) =
        crate::compat::evaluate_requirements(&pkg.compatibility, &target_now);
    if !compat_ok {
        let reason = compat_reasons.join("; ");
        pkg.enabled = false;
        pkg.auto_disabled_reason = Some(format!("{}{reason}", super::COMPAT_AUTO_DISABLED_PREFIX));
        pkg.health = HealthState::Warning;
        pkg.health_detail = Some(format!(
            "Auto-disabled on install (incompatible with daemon v{}): {reason}",
            target_now.daemon_version
        ));
    }

    if let Some(fp) = compute_local_exec_fingerprint(&state, &pkg) {
        let _ = state
            .store
            .set_system_setting(&format!("ext_exec_fp:{}", pkg.id), &fp);
    }

    // Store any initial secrets strictly in local Vault (NEVER in SQLite or portable/)
    if !req.secrets.is_empty() {
        save_extension_secrets(&state, &pkg.id, &req.secrets)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    // For MCP servers, automatically attempt live `tools/list` discovery on install
    // (skip when auto-disabled due to incompatibility so incompatible commands never execute!).
    if pkg.enabled
        && pkg.auto_disabled_reason.is_none()
        && matches!(pkg.runtime, ExtensionRuntime::McpStdio | ExtensionRuntime::McpHttp)
        && pkg.actions.is_empty()
    {
        let secrets = load_extension_secrets(&state, &pkg.id);
        let disc = match pkg.runtime {
            ExtensionRuntime::McpStdio => {
                mcp_stdio_call(&pkg.endpoint, &pkg.args, &secrets, "tools/list", json!({})).await
            }
            ExtensionRuntime::McpHttp => {
                mcp_http_call(
                    &pkg.endpoint,
                    &secrets,
                    &pkg.required_domains,
                    "tools/list",
                    json!({}),
                )
                .await
            }
            _ => Err("unreachable".into()),
        };
        match disc {
            Ok(list_val) => {
                pkg.actions = parse_mcp_discovered_actions(&pkg.id, &list_val);
                pkg.health = HealthState::Healthy;
                pkg.health_detail = Some(format!("Discovered {} MCP tool(s)", pkg.actions.len()));
            }
            Err(e) => {
                pkg.health = HealthState::Warning;
                pkg.health_detail = Some(format!("Installed (discovery pending: {e})"));
            }
        }
    }

    let (saved, seq) = state
        .store
        .upsert_extension(pkg)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sync_extension_to_tools_and_policy(&state, &saved)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if saved.id == "core.agent_rules" {
        crate::tmux::sync_tool_allow_rules_to_profiles(&state);
    }

    Ok(Json(json!({
        "ok": true,
        "extension": hydrate_secret_flags(&state, saved),
        "seq": seq,
    })))
}

/// `PATCH /api/v1/extensions/{id}` — Toggle enable, update permissions/scope, target Infra,
/// config values, and/or Vault secrets.
pub async fn api_update_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateExtensionRequest>,
) -> ApiResult<Value> {
    let mut ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;

    if let Some(name) = req.name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            ext.name = trimmed.to_string();
        }
    }
    if let Some(desc) = req.description {
        ext.description = desc;
    }
    if let Some(en) = req.enabled {
        ext.enabled = en;
    }
    if let Some(pm) = req.permission_mode {
        ext.permission_mode = pm;
    }
    if let Some(sc) = req.scope {
        ext.scope = sc;
    }
    if let Some(pids) = req.project_ids {
        ext.project_ids = pids;
    }
    if let Some(infra) = req.target_infra_id {
        let trimmed = infra.trim();
        ext.target_infra_id = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(core_deps) = req.extends_core {
        ext.extends_core = core_deps;
    }
    if let Some(ep) = req.endpoint {
        if matches!(ext.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
            && ep != ext.endpoint
        {
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "Modifying `endpoint` on a local-exec (Script/McpStdio) extension via PATCH is not permitted; reinstall with explicit trust_local_exec confirmation.",
            ));
        }
        ext.endpoint = ep;
    }
    if let Some(args) = req.args {
        if matches!(ext.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
            && args != ext.args
        {
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "Modifying `args` on a local-exec (Script/McpStdio) extension via PATCH is not permitted; reinstall with explicit trust_local_exec confirmation.",
            ));
        }
        ext.args = args;
    }
    if let Some(cfg) = req.config_values {
        for (k, v) in cfg {
            if k == super::TRUST_PENDING_CONFIG_KEY {
                continue;
            }
            ext.config_values.insert(k, v);
        }
    }
    if let Some(actions) = req.actions {
        ext.actions = actions;
    }
    if let Some(compat) = req.compatibility {
        ext.compatibility = compat;
    }
    if let Some(ref secrets) = req.secrets {
        save_extension_secrets(&state, &ext.id, secrets)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    // Enforce compatibility gate if caller is trying to enable an incompatible extension
    let catalog_now = core_catalog_definitions();
    let core_status_map: std::collections::HashMap<String, bool> = state
        .store
        .list_extensions()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == ExtensionKind::Core && e.id != ext.id)
        .map(|e| (e.id, e.enabled))
        .collect();
    let compat_report = crate::compat::evaluate_extension_compatibility(
        &ext,
        &crate::compat::DaemonCompatProfile::current(),
        &catalog_now,
        &core_status_map,
        None,
    );
    if ext.enabled && !compat_report.compatible {
        let detail = compat_report.reasons.join("; ");
        let hint = if let Some(ref ver) = compat_report.auto_upgrade_version {
            format!(" Update to compatible v{ver} first.")
        } else {
            String::new()
        };
        return Err(api_err(
            StatusCode::CONFLICT,
            format!(
                "Cannot enable '{}' because it is incompatible with daemon v{}: {detail}.{hint}",
                ext.name, compat_report.target_daemon_version
            ),
        ));
    }
    if compat_report.compatible {
        if req.enabled == Some(true) {
            super::clear_extension_trust_pending(&mut ext);
            ext.auto_disabled_reason = None;
        } else if !super::is_extension_trust_pending(&ext)
            && super::is_compat_auto_disabled(ext.auto_disabled_reason.as_deref())
        {
            ext.auto_disabled_reason = None;
        }
    }

    let (saved, seq) = state
        .store
        .upsert_extension(ext)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sync_extension_to_tools_and_policy(&state, &saved)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if saved.id == "core.agent_rules" {
        crate::tmux::sync_tool_allow_rules_to_profiles(&state);
    }

    Ok(Json(json!({
        "ok": true,
        "extension": hydrate_secret_flags(&state, saved),
        "seq": seq,
    })))
}

/// `DELETE /api/v1/extensions/{id}` — Uninstall an extension, remove its synced tools & rules,
/// and delete its local Vault secrets.
pub async fn api_delete_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let seq = state
        .store
        .delete_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    cleanup_extension_tools_and_policy(&state, &id);
    delete_extension_secrets(&state, &id);
    if let Ok(repo_dir) = extension_repo_dir(&state, &id) {
        let root = extensions_repos_root(&state);
        if repo_dir.exists() && repo_dir.starts_with(&root) && repo_dir != root {
            let _ = std::fs::remove_dir_all(&repo_dir);
        }
    }
    if id == "core.agent_rules" {
        crate::tmux::sync_tool_allow_rules_to_profiles(&state);
    }
    Ok(Json(json!({
        "ok": true,
        "deleted_id": id,
        "seq": seq,
    })))
}

/// `POST /api/v1/extensions/{id}/discover` — Probe health and (for MCP extensions) refresh
/// available actions via live `tools/list`.
pub async fn api_discover_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let mut ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let secrets = load_extension_secrets(&state, &ext.id);

    match ext.runtime {
        ExtensionRuntime::McpStdio => {
            match mcp_stdio_call(&ext.endpoint, &ext.args, &secrets, "tools/list", json!({})).await
            {
                Ok(list_val) => {
                    ext.actions = parse_mcp_discovered_actions(&ext.id, &list_val);
                    ext.health = HealthState::Healthy;
                    ext.health_detail =
                        Some(format!("Healthy • {} MCP tool(s) discovered", ext.actions.len()));
                }
                Err(e) => {
                    ext.health = HealthState::Critical;
                    ext.health_detail = Some(e);
                }
            }
        }
        ExtensionRuntime::McpHttp => {
            match mcp_http_call(
                &ext.endpoint,
                &secrets,
                &ext.required_domains,
                "tools/list",
                json!({}),
            )
            .await
            {
                Ok(list_val) => {
                    ext.actions = parse_mcp_discovered_actions(&ext.id, &list_val);
                    ext.health = HealthState::Healthy;
                    ext.health_detail =
                        Some(format!("Healthy • {} MCP tool(s) discovered", ext.actions.len()));
                }
                Err(e) => {
                    ext.health = HealthState::Critical;
                    ext.health_detail = Some(e);
                }
            }
        }
        ExtensionRuntime::Http => {
            let url = format!("{}/health", ext.endpoint.trim().trim_end_matches('/'));
            match validate_outbound_http_url(&url, &ext.required_domains) {
                Err(e) => {
                    ext.health = HealthState::Critical;
                    ext.health_detail = Some(format!("Blocked URL: {e}"));
                }
                Ok(parsed_url) => {
                    let client =
                        crate::net_security::build_lan_http_client(Duration::from_secs(6), false)
                            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                    match client.get(parsed_url).send().await {
                        Ok(r) if r.status().is_success() => {
                            ext.health = HealthState::Healthy;
                            ext.health_detail = Some(format!("HTTP {} OK", r.status().as_u16()));
                        }
                        Ok(r) => {
                            ext.health = HealthState::Warning;
                            ext.health_detail = Some(format!("Health endpoint returned HTTP {}", r.status()));
                        }
                        Err(e) => {
                            ext.health = HealthState::Warning;
                            ext.health_detail = Some(format!("Endpoint probe failed: {e}"));
                        }
                    }
                }
            }
        }
        ExtensionRuntime::Script => {
            let exists = std::path::Path::new(ext.endpoint.trim()).exists()
                || which_exists(ext.endpoint.trim());
            ext.health = if exists {
                HealthState::Healthy
            } else {
                HealthState::Warning
            };
            ext.health_detail = Some(if exists {
                format!("Executable '{}' found", ext.endpoint.trim())
            } else {
                format!("Command '{}' not found in PATH or filesystem", ext.endpoint.trim())
            });
        }
        ExtensionRuntime::Builtin => {
            ext.health = HealthState::Healthy;
            ext.health_detail = Some(format!("Built-in Core Extension ({} actions)", ext.actions.len()));
        }
    }

    let (saved, seq) = state
        .store
        .upsert_extension(ext)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = sync_extension_to_tools_and_policy(&state, &saved);

    Ok(Json(json!({
        "ok": saved.health == HealthState::Healthy,
        "extension": hydrate_secret_flags(&state, saved),
        "seq": seq,
    })))
}

fn which_exists(cmd: &str) -> bool {
    if cmd.is_empty() {
        return false;
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(cmd).exists() {
                return true;
            }
        }
    }
    false
}

/// `POST /api/v1/extensions/{id}/test` — Live operator Test Run for any Extension action!
pub async fn api_test_extension_action(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<TestExtensionActionRequest>,
) -> ApiResult<Value> {
    let ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;

    let invoke_req = ToolInvokeRequest {
        tool_name: req.action_name.clone(),
        requester_entity_id: None,
        project_id: req.project_id.clone(),
        args: if req.args.is_null() { json!({}) } else { req.args },
        metadata: BTreeMap::from([("source".into(), "operator_test".into())]),
    };

    if !req.direct_operator_test {
        let resp = state
            .tools
            .invoke(invoke_req)
            .await
            .map_err(|e| api_err(StatusCode::FORBIDDEN, e.to_string()))?;
        return Ok(Json(json!({
            "ok": resp.ok,
            "result": resp.result,
            "awaiting_review": resp.awaiting_review,
            "approval_id": resp.approval_id,
        })));
    }

    let result = execute_extension_action(&state, &ext, &invoke_req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;

    Ok(Json(json!({
        "ok": true,
        "action": req.action_name,
        "result": result,
    })))
}

fn hash_directory_tree_into(ctx: &mut ring::digest::Context, root: &Path) {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let rel = p
                    .strip_prefix(root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                ctx.update(b"SYMLINK:");
                ctx.update(rel.as_bytes());
                ctx.update(b"\0");
                continue;
            }
            if meta.is_dir() {
                if p.file_name().and_then(|n| n.to_str()) == Some(".git") {
                    continue;
                }
                stack.push(p);
            } else if meta.is_file() {
                let rel = p
                    .strip_prefix(root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((rel, p));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    for (rel, path) in files {
        ctx.update(b"TREEFILE:");
        ctx.update(rel.as_bytes());
        ctx.update(b"\0");
        if let Ok(bytes) = std::fs::read(&path) {
            ctx.update(&bytes);
        }
        ctx.update(b"\0");
    }
}

fn compute_local_exec_fingerprint(state: &AppState, ext: &ExtensionPackage) -> Option<String> {
    if !matches!(
        ext.runtime,
        ExtensionRuntime::Script | ExtensionRuntime::McpStdio
    ) {
        return None;
    }
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(format!("{:?}\0{}\0", ext.runtime, ext.endpoint).as_bytes());
    let ep_path = Path::new(ext.endpoint.trim());
    if ep_path.is_file() {
        if let Ok(bytes) = std::fs::read(ep_path) {
            ctx.update(b"EPFILE:");
            ctx.update(&bytes);
        }
    }
    for arg in &ext.args {
        ctx.update(b"ARG:");
        ctx.update(arg.as_bytes());
        ctx.update(b"\0");
        let ap = Path::new(arg.trim());
        if ap.is_file() {
            if let Ok(bytes) = std::fs::read(ap) {
                ctx.update(b"ARGFILE:");
                ctx.update(&bytes);
            }
        }
    }
    if let Ok(repo_dir) = extension_repo_dir(state, &ext.id) {
        if repo_dir.is_dir() {
            hash_directory_tree_into(&mut ctx, &repo_dir);
        }
    } else if let Some(file_src) = ext
        .source_url
        .as_deref()
        .and_then(|u| u.trim().strip_prefix("file://"))
    {
        if let Some(dir) = Path::new(file_src).parent() {
            if dir.is_dir() {
                hash_directory_tree_into(&mut ctx, dir);
            }
        }
    }
    let digest = ctx.finish();
    Some(
        digest
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

fn required_domains_widened(existing: &[String], incoming: &[String]) -> bool {
    let norm = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|d| d.trim().trim_start_matches("*.").to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect()
    };
    let old_doms = norm(existing);
    let new_doms = norm(incoming);
    if !old_doms.is_empty() && new_doms.is_empty() {
        return true;
    }
    for nd in &new_doms {
        let covered = old_doms
            .iter()
            .any(|od| nd == od || nd.ends_with(&format!(".{od}")));
        if !covered {
            return true;
        }
    }
    false
}

/// Upgrade a single installed extension from the latest Core Catalog definition or its `source_url`
/// manifest, preserving user settings (`enabled`, `permission_mode`, `scope`, `config_values`, Vault secrets).
async fn upgrade_extension_inner(
    state: &AppState,
    mut ext: ExtensionPackage,
) -> Result<(ExtensionPackage, bool, String), (StatusCode, Json<Value>)> {
    let previous_version = ext.version.clone();

    if let Some(item) = core_catalog_definitions().into_iter().find(|c| c.id == ext.id) {
        let newer = semver_is_newer(&item.version, &ext.version);
        ext.name = item.name;
        ext.version = item.version;
        ext.description = item.description;
        ext.extends_core = item.extends_core;
        ext.actions = item.actions;
        ext.config_schema = item.config_schema.clone();
        ext.secret_fields = item.secret_fields;
        ext.compatibility = item.compatibility;
        ext.tags = item.tags;
        // Backfill any newly added config_schema defaults without clobbering user values.
        for field in &item.config_schema {
            if !ext.config_values.contains_key(&field.key) {
                if let Some(dv) = &field.default_value {
                    ext.config_values.insert(field.key.clone(), dv.clone());
                }
            }
        }
        // Migrate legacy `core.stt` backend="mock" cleanly to `whisper_cli`.
        if ext.id == "core.stt"
            && ext
                .config_values
                .get("backend")
                .and_then(|v| v.as_str())
                == Some("mock")
        {
            ext.config_values
                .insert("backend".into(), json!("whisper_cli"));
        }
        let target_now = crate::compat::DaemonCompatProfile::current();
        let (compat_ok, compat_reasons, _) =
            crate::compat::evaluate_requirements(&ext.compatibility, &target_now);
        if compat_ok {
            if !super::is_extension_trust_pending(&ext)
                && super::is_compat_auto_disabled(ext.auto_disabled_reason.as_deref())
            {
                ext.enabled = true;
                ext.auto_disabled_reason = None;
            }
            ext.health = HealthState::Healthy;
            ext.health_detail = Some(format!("Updated to v{}", ext.version));
        } else {
            let reason = compat_reasons.join("; ");
            ext.enabled = false;
            if !super::is_extension_trust_pending(&ext) {
                ext.auto_disabled_reason =
                    Some(format!("{}{reason}", super::COMPAT_AUTO_DISABLED_PREFIX));
            }
            ext.health = HealthState::Warning;
            ext.health_detail = Some(format!("Auto-disabled (incompatible): {reason}"));
        }
        ext.updated_at = Utc::now();
        let (saved, _) = state
            .store
            .upsert_extension(ext)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = sync_extension_to_tools_and_policy(state, &saved);
        let hydrated = hydrate_secret_flags(state, saved);
        return Ok((hydrated, newer, previous_version));
    }

    if let Some(url) = ext.source_url.clone().filter(|u| !u.trim().is_empty()) {
        let prior_fp = state
            .store
            .get_system_setting::<String>(&format!("ext_exec_fp:{}", ext.id))
            .ok()
            .flatten()
            .or_else(|| compute_local_exec_fingerprint(state, &ext));

        let remote: ExtensionPackage = if let Some((repo_url, git_ref, subpath)) =
            decode_git_source_url(url.trim())
        {
            let dest = extension_repo_dir(state, &ext.id)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            let prev_head = if dest.join(".git").exists() {
                Command::new("git")
                    .args([
                        "-c",
                        "protocol.ext.allow=never",
                        "-c",
                        "protocol.file.allow=never",
                        "-c",
                        "core.hooksPath=/dev/null",
                        "-c",
                        "core.fsmonitor=false",
                    ])
                    .arg("-C")
                    .arg(&dest)
                    .args(["rev-parse", "HEAD"])
                    .output()
                    .await
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            if dest.join(".git").exists() {
                let out = tokio::time::timeout(
                    Duration::from_secs(60),
                    Command::new("git")
                        .env("GIT_TERMINAL_PROMPT", "0")
                        .args([
                            "-c",
                            "protocol.ext.allow=never",
                            "-c",
                            "protocol.file.allow=never",
                            "-c",
                            "core.hooksPath=/dev/null",
                            "-c",
                            "core.fsmonitor=false",
                        ])
                        .arg("-C")
                        .arg(&dest)
                        .args(["pull", "--ff-only"])
                        .output(),
                )
                .await
                .map_err(|_| api_err(StatusCode::GATEWAY_TIMEOUT, "git pull timed out after 60s"))?
                .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("git pull failed: {e}")))?;
                if !out.status.success() {
                    return Err(api_err(
                        StatusCode::BAD_GATEWAY,
                        format!("git pull --ff-only failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
                    ));
                }
            } else {
                shallow_clone_git_repo(&repo_url, git_ref.as_deref(), &dest)
                    .await
                    .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
            }
            if let Err(e) = reject_symlinks_recursive(&dest) {
                if let Some(ref old_sha) = prev_head {
                    let _ = Command::new("git")
                        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])
                        .arg("-C")
                        .arg(&dest)
                        .args(["reset", "--hard", old_sha])
                        .output()
                        .await;
                }
                return Err(api_err(StatusCode::BAD_REQUEST, e));
            }
            let mut m = read_manifest_from_file(&dest.join(&subpath))
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            resolve_relative_extension_paths(&mut m, &dest)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            let new_fp = compute_local_exec_fingerprint(state, &m);
            let exec_files_changed = matches!(
                ext.runtime,
                ExtensionRuntime::Script | ExtensionRuntime::McpStdio
            ) && prior_fp.is_some()
                && new_fp != prior_fp;
            if ((matches!(ext.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
                || matches!(m.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio))
                && (m.endpoint != ext.endpoint || m.args != ext.args || m.runtime != ext.runtime))
                || exec_files_changed
            {
                if let Some(ref old_sha) = prev_head {
                    let _ = Command::new("git")
                        .args([
                            "-c",
                            "core.hooksPath=/dev/null",
                            "-c",
                            "core.fsmonitor=false",
                        ])
                        .arg("-C")
                        .arg(&dest)
                        .args(["reset", "--hard", old_sha])
                        .output()
                        .await;
                }
                return Err(api_err(
                    StatusCode::FORBIDDEN,
                    "Upgraded extension changed its local execution command/args, runtime, or executable file contents; preview and reinstall with explicit `trust_local_exec: true` re-consent.",
                ));
            }
            m
        } else if let Some(file_path_str) = url.trim().strip_prefix("file://") {
            let manifest_file = PathBuf::from(file_path_str);
            let mut m = read_manifest_from_file(&manifest_file)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            if let Some(base_dir) = manifest_file.parent() {
                resolve_relative_extension_paths(&mut m, base_dir)
                    .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            }
            let new_fp = compute_local_exec_fingerprint(state, &m);
            let exec_files_changed = matches!(
                ext.runtime,
                ExtensionRuntime::Script | ExtensionRuntime::McpStdio
            ) && prior_fp.is_some()
                && new_fp != prior_fp;
            if ((matches!(ext.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
                || matches!(m.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio))
                && (m.endpoint != ext.endpoint || m.args != ext.args || m.runtime != ext.runtime))
                || exec_files_changed
            {
                return Err(api_err(
                    StatusCode::FORBIDDEN,
                    "Upgraded extension changed its local execution command/args, runtime, or executable file contents; preview and reinstall with explicit `trust_local_exec: true` re-consent.",
                ));
            }
            m
        } else {
            let parsed_source_url = validate_outbound_remote_http_url(&url, &[])
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid source_url: {e}")))?;
            let client = crate::net_security::build_remote_http_client(Duration::from_secs(12))
                .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let resp = client
                .get(parsed_source_url)
                .send()
                .await
                .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("fetch manifest failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(api_err(
                    StatusCode::BAD_GATEWAY,
                    format!("manifest returned HTTP {}", resp.status()),
                ));
            }
            let m = read_bounded_manifest_json(resp)
                .await
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            if (matches!(ext.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio)
                || matches!(m.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio))
                && (m.endpoint != ext.endpoint || m.args != ext.args || m.runtime != ext.runtime)
            {
                return Err(api_err(
                    StatusCode::FORBIDDEN,
                    "Upgraded extension changed its local execution command/args or runtime; preview and reinstall with explicit `trust_local_exec: true` re-consent.",
                ));
            }
            m
        };
        if required_domains_widened(&ext.required_domains, &remote.required_domains) {
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "Upgraded extension widened `required_domains`; preview and reinstall to explicitly approve new outbound network domains.",
            ));
        }
        let newer = semver_is_newer(&remote.version, &ext.version);
        ext.name = remote.name;
        ext.version = remote.version;
        ext.description = remote.description;
        ext.actions = remote.actions;
        ext.config_schema = remote.config_schema.clone();
        ext.secret_fields = remote.secret_fields;
        ext.required_domains = remote.required_domains;
        ext.compatibility = remote.compatibility;
        ext.tags = remote.tags;
        for field in &remote.config_schema {
            if !ext.config_values.contains_key(&field.key) {
                if let Some(dv) = &field.default_value {
                    ext.config_values.insert(field.key.clone(), dv.clone());
                }
            }
        }
        let target_now = crate::compat::DaemonCompatProfile::current();
        let catalog_now = core_catalog_definitions();
        let eff = crate::compat::effective_extension_compatibility(&ext, &catalog_now);
        ext.compatibility = eff.clone();
        let (compat_ok, compat_reasons, _) =
            crate::compat::evaluate_requirements(&eff, &target_now);
        if compat_ok {
            if !super::is_extension_trust_pending(&ext)
                && super::is_compat_auto_disabled(ext.auto_disabled_reason.as_deref())
            {
                ext.enabled = true;
                ext.auto_disabled_reason = None;
            }
            ext.health = HealthState::Healthy;
            ext.health_detail = Some(format!("Updated to v{}", ext.version));
        } else {
            let reason = compat_reasons.join("; ");
            ext.enabled = false;
            if !super::is_extension_trust_pending(&ext) {
                ext.auto_disabled_reason =
                    Some(format!("{}{reason}", super::COMPAT_AUTO_DISABLED_PREFIX));
            }
            ext.health = HealthState::Warning;
            ext.health_detail = Some(format!("Auto-disabled (incompatible): {reason}"));
        }
        ext.updated_at = Utc::now();
        let (saved, _) = state
            .store
            .upsert_extension(ext)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = sync_extension_to_tools_and_policy(state, &saved);
        let hydrated = hydrate_secret_flags(state, saved);
        return Ok((hydrated, newer, previous_version));
    }

    Ok((hydrate_secret_flags(state, ext), false, previous_version))
}

/// `POST /api/v1/extensions/{id}/upgrade` — Upgrade one extension to its latest catalog/manifest version.
pub async fn api_upgrade_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let (upgraded, changed, previous_version) = upgrade_extension_inner(&state, ext).await?;
    Ok(Json(json!({
        "ok": true,
        "upgraded": changed,
        "previous_version": previous_version,
        "version": upgraded.version,
        "extension": upgraded,
    })))
}

/// `POST /api/v1/extensions/upgrade-all` — Upgrade all outdated installed extensions in one shot.
pub async fn api_upgrade_all_extensions(State(state): State<AppState>) -> ApiResult<Value> {
    let installed = state
        .store
        .list_extensions()
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut upgraded_list: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    for raw in installed {
        let hydrated = hydrate_secret_flags(&state, raw.clone());
        if !hydrated.update_available && hydrated.source_url.is_none() {
            continue;
        }
        match upgrade_extension_inner(&state, raw).await {
            Ok((ext, changed, prev)) if changed => {
                upgraded_list.push(json!({
                    "id": ext.id,
                    "name": ext.name,
                    "from": prev,
                    "to": ext.version,
                }));
            }
            Ok(_) => {}
            Err((_, Json(err_body))) => {
                errors.push(json!({
                    "id": hydrated.id,
                    "error": err_body.get("error").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "upgraded_count": upgraded_list.len(),
        "upgraded": upgraded_list,
        "errors": errors,
    })))
}


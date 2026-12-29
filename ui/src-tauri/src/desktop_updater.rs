//! Native Desktop App self-updater for MetroDeck (`app-vX.Y.Z` GitHub Releases).
//!
//! Previously, clicking "Update" inside the Desktop app only updated the connected Core Daemon
//! (`metrodeck-daemon`) and relaunched the already-installed `MetroDeck.exe` / desktop binary.
//! This module checks `app-v*` releases, downloads the matching platform installer over HTTPS
//! (strict GitHub host allowlist across redirects), verifies its SHA-256 digest against the
//! release's `SHA256SUMS.txt`, and launches/replaces the Desktop app cleanly.

use serde::{Deserialize, Serialize};
#[cfg(not(mobile))]
use sha2::{Digest, Sha256};
#[cfg(not(mobile))]
use std::fs::{self, OpenOptions};
#[cfg(not(mobile))]
use std::io::Write;
#[cfg(not(mobile))]
use std::path::{Path, PathBuf};
#[cfg(not(mobile))]
use std::process::Command;
#[cfg(not(mobile))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(mobile))]
use std::time::Duration;

#[cfg_attr(mobile, allow(dead_code))]
const DEFAULT_RELEASE_REPO: &str = "AlwaysOverScope/metrodeck";
#[cfg(not(mobile))]
const MAX_META_BYTES: usize = 2 * 1024 * 1024;
#[cfg(not(mobile))]
const MAX_INSTALLER_BYTES: usize = 256 * 1024 * 1024;

#[cfg(not(mobile))]
static APPLY_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopAppUpdateStatus {
    pub supported: bool,
    pub current_version: String,
    pub available_version: Option<String>,
    pub update_available: bool,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub sha256: Option<String>,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub auto_install_supported: bool,
    pub status_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopAppApplyResult {
    pub ok: bool,
    /// `"installer_launched"` | `"appimage_replaced"` | `"installer_opened"` | `"up_to_date"`
    pub action: String,
    pub target_version: Option<String>,
    pub installer_path: Option<String>,
    pub will_exit: bool,
    pub message: String,
}

#[cfg_attr(mobile, allow(dead_code))]
#[derive(Debug, Clone, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

#[cfg_attr(mobile, allow(dead_code))]
#[derive(Debug, Clone, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[cfg_attr(mobile, allow(dead_code))]
fn normalize_release_repo(raw: Option<&str>) -> Result<String, String> {
    let repo = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_RELEASE_REPO);
    if !repo.eq_ignore_ascii_case(DEFAULT_RELEASE_REPO) {
        return Err(format!(
            "Refusing untrusted release repository '{repo}'; Desktop App updates are pinned to {DEFAULT_RELEASE_REPO}"
        ));
    }
    Ok(DEFAULT_RELEASE_REPO.to_string())
}

#[cfg_attr(mobile, allow(dead_code))]
fn normalize_version_str(raw: &str) -> Result<String, String> {
    let trimmed = raw
        .trim()
        .strip_prefix("app-v")
        .or_else(|| raw.trim().strip_prefix('v'))
        .unwrap_or(raw.trim());
    if trimmed.is_empty() || trimmed.len() > 48 {
        return Err(format!("Invalid version string '{raw}'"));
    }
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (trimmed, None),
    };
    let nums: Vec<&str> = core.split('.').collect();
    if nums.len() != 3 || nums.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit())) {
        return Err(format!("Invalid semver version '{raw}'"));
    }
    if let Some(p) = pre {
        if p.is_empty()
            || !p
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        {
            return Err(format!("Invalid semver prerelease '{raw}'"));
        }
    }
    Ok(trimmed.to_string())
}

#[cfg_attr(mobile, allow(dead_code))]
fn parse_semver(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let norm = normalize_version_str(raw).ok()?;
    let (core, pre) = match norm.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (norm.as_str(), None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch, pre))
}

#[cfg_attr(mobile, allow(dead_code))]
fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    match (parse_semver(a), parse_semver(b)) {
        (Some((ma, mia, pa, prea)), Some((mb, mib, pb, preb))) => {
            (ma, mia, pa)
                .cmp(&(mb, mib, pb))
                .then_with(|| match (prea, preb) {
                    (None, None) => std::cmp::Ordering::Equal,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (Some(pa), Some(pb)) => pa.cmp(&pb),
                })
        }
        _ => a.cmp(b),
    }
}

#[cfg_attr(mobile, allow(dead_code))]
fn has_unsafe_url_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("..")
        || lower.contains('\\')
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
}

#[cfg_attr(mobile, allow(dead_code))]
fn is_allowed_github_url(url: &reqwest::Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    if !matches!(url.port(), None | Some(443)) {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    let path_lower = url.path().to_ascii_lowercase();
    match host_lower.as_str() {
        "api.github.com" => {
            !has_unsafe_url_path(url.path())
                && (path_lower == "/repos/alwaysoverscope/metrodeck/releases"
                    || path_lower.starts_with("/repos/alwaysoverscope/metrodeck/releases/"))
        }
        "github.com" => {
            !has_unsafe_url_path(url.path())
                && path_lower.starts_with("/alwaysoverscope/metrodeck/releases/download/app-v")
        }
        "objects.githubusercontent.com"
        | "release-assets.githubusercontent.com"
        | "github-releases.githubusercontent.com" => true,
        _ => false,
    }
}

#[cfg_attr(mobile, allow(dead_code))]
fn is_pinned_release_asset_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || !matches!(url.port(), None | Some(443))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    host.eq_ignore_ascii_case("github.com")
        && !has_unsafe_url_path(url.path())
        && url
            .path()
            .to_ascii_lowercase()
            .starts_with("/alwaysoverscope/metrodeck/releases/download/app-v")
}

#[cfg_attr(mobile, allow(dead_code))]
fn is_pinned_release_html_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || !matches!(url.port(), None | Some(443))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    host.eq_ignore_ascii_case("github.com")
        && !has_unsafe_url_path(url.path())
        && url
            .path()
            .to_ascii_lowercase()
            .starts_with("/alwaysoverscope/metrodeck/releases/tag/app-v")
}

#[cfg_attr(mobile, allow(dead_code))]
fn parse_sha256sums(body: &str, asset_name: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        let name = raw_name.trim_start_matches('*').trim_start_matches("./");
        if name == asset_name
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[cfg_attr(mobile, allow(dead_code))]
fn candidate_asset_names(version: &str, os: &str, arch: &str, is_appimage: bool) -> Vec<String> {
    match os {
        "windows" => vec![format!("MetroDeck_{version}_x64-setup.exe")],
        "macos" => {
            if arch == "aarch64" {
                vec![
                    format!("MetroDeck_{version}_aarch64.dmg"),
                    format!("MetroDeck_{version}_x64.dmg"),
                ]
            } else {
                vec![
                    format!("MetroDeck_{version}_x64.dmg"),
                    format!("MetroDeck_{version}_aarch64.dmg"),
                ]
            }
        }
        "linux" => {
            if is_appimage {
                vec![format!("MetroDeck_{version}_amd64.AppImage")]
            } else {
                vec![
                    format!("MetroDeck_{version}_amd64.AppImage"),
                    format!("MetroDeck_{version}_amd64.deb"),
                ]
            }
        }
        _ => Vec::new(),
    }
}

#[cfg_attr(mobile, allow(dead_code))]
fn select_best_app_release<'a>(
    releases: &'a [GithubRelease],
    os: &str,
    arch: &str,
    is_appimage: bool,
    requested_version: Option<&str>,
) -> Option<(&'a GithubRelease, String, &'a GithubReleaseAsset, &'a GithubReleaseAsset)> {
    let mut best: Option<(&'a GithubRelease, String, &'a GithubReleaseAsset, &'a GithubReleaseAsset)> = None;
    for rel in releases {
        if rel.draft {
            continue;
        }
        let Some(ver_raw) = rel.tag_name.strip_prefix("app-v") else {
            continue;
        };
        let Ok(ver) = normalize_version_str(ver_raw) else {
            continue;
        };
        if let Some(req_ver) = requested_version {
            if ver != req_ver {
                continue;
            }
        }
        let Some(sums_asset) = rel.assets.iter().find(|a| a.name == "SHA256SUMS.txt") else {
            continue;
        };
        if !is_pinned_release_asset_url(&sums_asset.browser_download_url) {
            continue;
        }
        let candidates = candidate_asset_names(&ver, os, arch, is_appimage);
        let Some(installer_asset) = candidates
            .iter()
            .find_map(|cand| rel.assets.iter().find(|a| a.name == *cand))
        else {
            continue;
        };
        if !is_pinned_release_asset_url(&installer_asset.browser_download_url) {
            continue;
        }
        let is_better = match &best {
            None => true,
            Some((_, best_ver, _, _)) => compare_semver(&ver, best_ver) == std::cmp::Ordering::Greater,
        };
        if is_better {
            best = Some((rel, ver, installer_asset, sums_asset));
        }
    }
    best
}

#[cfg(not(mobile))]
fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(not(mobile))]
fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

#[cfg(not(mobile))]
fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

#[cfg(not(mobile))]
fn is_running_as_appimage() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("APPIMAGE")
            .map(|p| PathBuf::from(p).is_file())
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(not(mobile))]
fn auto_install_supported_here() -> bool {
    #[cfg(target_os = "macos")]
    if crate::macos_updater::installed_bundle_for_update().is_ok() {
        return true;
    }
    cfg!(target_os = "windows") || is_running_as_appimage()
}

#[cfg(not(mobile))]
fn updates_staging_dir() -> Result<PathBuf, String> {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("MetroDeck"))
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|v| !v.is_empty())
                    .map(|v| PathBuf::from(v).join("AppData").join("Local").join("MetroDeck"))
            })
            .ok_or_else(|| "Could not resolve LOCALAPPDATA for desktop updates".to_string())?
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| {
                PathBuf::from(h)
                    .join("Library")
                    .join("Application Support")
                    .join("dev.metrodeck.app")
            })
            .ok_or_else(|| "Could not resolve HOME for desktop updates".to_string())?
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("metrodeck"))
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local").join("share").join("metrodeck"))
            })
            .ok_or_else(|| "Could not resolve data dir for desktop updates".to_string())?
    };

    let dir = base.join("_updates");
    if is_reparse_or_symlink(&base) || is_reparse_or_symlink(&dir) {
        return Err(format!(
            "Refusing to stage desktop update inside a symlinked directory: {}",
            dir.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !base.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&base)
                .map_err(|e| {
                    format!(
                        "Could not create base updates directory {}: {e}",
                        base.display()
                    )
                })?;
        }
        if !dir.exists() {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|e| {
                    format!(
                        "Could not create updates staging directory {}: {e}",
                        dir.display()
                    )
                })?;
        }
        if is_reparse_or_symlink(&dir) {
            return Err(format!(
                "Refusing to stage desktop update inside a symlinked directory: {}",
                dir.display()
            ));
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            format!(
                "Could not restrict permissions on updates staging directory {}: {e}",
                dir.display()
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "Could not create updates staging directory {}: {e}",
                dir.display()
            )
        })?;
        if is_reparse_or_symlink(&dir) {
            return Err(format!(
                "Refusing to stage desktop update inside a symlinked directory: {}",
                dir.display()
            ));
        }
    }
    Ok(dir)
}

#[cfg(not(mobile))]
fn random_stage_nonce() -> Result<String, String> {
    let mut raw = [0u8; 16];
    getrandom::getrandom(&mut raw)
        .map_err(|e| format!("Failed generating secure staging filename nonce: {e}"))?;
    Ok(hex_lower(&raw))
}

/// Atomically creates a new private temporary file with `O_CREAT | O_EXCL` (`create_new(true)`),
/// eliminating check-then-write symlink TOCTOU races in staging directories.
#[cfg(not(mobile))]
fn write_staged_file_atomic(
    dir: &Path,
    prefix: &str,
    bytes: &[u8],
    executable: bool,
) -> Result<PathBuf, String> {
    let nonce = random_stage_nonce()?;
    let staged_path = dir.join(format!(".{prefix}-{nonce}.tmp"));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&staged_path)
        .map_err(|e| format!("Failed creating staged update file {}: {e}", staged_path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.flush()) {
        drop(file);
        let _ = fs::remove_file(&staged_path);
        return Err(format!(
            "Failed writing staged update file {}: {e}",
            staged_path.display()
        ));
    }
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = file.set_permissions(fs::Permissions::from_mode(0o755)) {
            drop(file);
            let _ = fs::remove_file(&staged_path);
            return Err(format!(
                "Failed setting executable bit on staged update {}: {e}",
                staged_path.display()
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(staged_path)
}

#[cfg(not(mobile))]
fn verify_staged_installer_signature(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let running_in_app_bundle = std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
            .unwrap_or(false);
        if running_in_app_bundle {
            let status = Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict", "--"])
                .arg(path)
                .status()
                .map_err(|e| format!("Failed running macOS codesign verification: {e}"))?;
            if !status.success() {
                let _ = fs::remove_file(path);
                return Err(format!(
                    "macOS codesign verification failed for {}; refusing to open unverified installer",
                    path.display()
                ));
            }
            #[cfg(not(debug_assertions))]
            {
                let info = Command::new("/usr/bin/codesign")
                    .args(["-dv", "--verbose=2", "--"])
                    .arg(path)
                    .output()
                    .map_err(|e| format!("Failed inspecting macOS codesign authority: {e}"))?;
                let stderr = String::from_utf8_lossy(&info.stderr);
                let has_dev_id = info.status.success()
                    && stderr
                        .lines()
                        .any(|line| line.trim().starts_with("Authority=Developer ID Application:"));
                if !has_dev_id {
                    let _ = fs::remove_file(path);
                    return Err(format!(
                        "macOS installer {} is not signed with an Apple Developer ID Application certificate; refusing to open unverified installer",
                        path.display()
                    ));
                }
            }
        }
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let ps = root
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if let Ok(output) = Command::new(ps)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-AuthenticodeSignature -LiteralPath $env:METRODECK_VERIFY_PATH).Status.ToString()",
            ])
            .env("METRODECK_VERIFY_PATH", path)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                let status_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                // CI Windows installers may currently be unsigned (`NotSigned`), which remain
                // protected by pinned `AlwaysOverScope/metrodeck` HTTPS + SHA-256 verification.
                // Any tampered/revoked/untrusted signature is rejected immediately.
                if !matches!(status_str.as_str(), "Valid" | "NotSigned" | "") {
                    let _ = fs::remove_file(path);
                    return Err(format!(
                        "Windows Authenticode signature check failed ({status_str}) for {}; refusing to launch installer",
                        path.display()
                    ));
                }
            }
        }
        return Ok(());
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(not(mobile))]
fn build_github_http_client() -> Result<reqwest::Client, String> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("Too many redirects while downloading update");
        }
        if !is_allowed_github_url(attempt.url()) {
            let blocked_url = attempt.url().to_string();
            return attempt.error(format!("Blocked redirect to untrusted host: {blocked_url}"));
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .user_agent(format!("MetroDeck-Desktop/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .redirect(policy)
        .build()
        .map_err(|e| format!("Failed to construct HTTP client: {e}"))
}

#[cfg(not(mobile))]
async fn fetch_bytes_checked(
    client: &reqwest::Client,
    url_str: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let parsed = reqwest::Url::parse(url_str)
        .map_err(|e| format!("Invalid download URL '{url_str}': {e}"))?;
    if !is_allowed_github_url(&parsed) {
        return Err(format!("Blocked download from untrusted URL '{url_str}'"));
    }
    let mut resp = client
        .get(parsed)
        .header("Accept", "application/vnd.github+json, application/octet-stream, text/plain")
        .send()
        .await
        .map_err(|e| format!("Download request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub returned HTTP {}", resp.status().as_u16()));
    }
    if !is_allowed_github_url(resp.url()) {
        return Err(format!(
            "Blocked download after redirect to untrusted URL '{}'",
            resp.url()
        ));
    }
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "Download exceeded safety limit ({len} bytes > {max_bytes} bytes)"
            ));
        }
    }
    let prealloc = resp
        .content_length()
        .and_then(|l| usize::try_from(l).ok())
        .unwrap_or(0)
        .min(max_bytes)
        .min(1024 * 1024);
    let mut out = Vec::with_capacity(prealloc);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed reading response body: {e}"))?
    {
        let next_len = out.len().saturating_add(chunk.len());
        if next_len > max_bytes {
            return Err(format!(
                "Download exceeded safety limit ({next_len} bytes > {max_bytes} bytes)"
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(not(mobile))]
async fn fetch_releases(client: &reqwest::Client, repo: &str) -> Result<Vec<GithubRelease>, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=20");
    let raw = fetch_bytes_checked(client, &url, MAX_META_BYTES).await?;
    serde_json::from_slice::<Vec<GithubRelease>>(&raw)
        .map_err(|e| format!("Failed to parse GitHub releases response: {e}"))
}

#[cfg(not(mobile))]
async fn check_desktop_update_inner(
    release_repo: Option<String>,
    requested_version: Option<String>,
) -> Result<DesktopAppUpdateStatus, String> {
    let repo = normalize_release_repo(release_repo.as_deref())?;
    let req_ver = match requested_version.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => Some(normalize_version_str(v)?),
        None => None,
    };
    let current = env!("CARGO_PKG_VERSION").to_string();
    let is_appimage = is_running_as_appimage();
    let auto_install = auto_install_supported_here();
    let client = build_github_http_client()?;
    let releases = fetch_releases(&client, &repo).await?;

    let Some((rel, ver, installer_asset, sums_asset)) = select_best_app_release(
        &releases,
        std::env::consts::OS,
        std::env::consts::ARCH,
        is_appimage,
        req_ver.as_deref(),
    ) else {
        return Ok(DesktopAppUpdateStatus {
            supported: true,
            current_version: current,
            available_version: None,
            update_available: false,
            asset_name: None,
            asset_url: None,
            sha256: None,
            release_url: None,
            release_notes: None,
            auto_install_supported: auto_install,
            status_message: "No matching Desktop App release package found yet.".to_string(),
        });
    };

    let is_newer = compare_semver(&ver, &current) == std::cmp::Ordering::Greater;
    let sha256 = if is_newer {
        let sums_raw = fetch_bytes_checked(&client, &sums_asset.browser_download_url, MAX_META_BYTES).await?;
        let sums_text = String::from_utf8(sums_raw)
            .map_err(|e| format!("SHA256SUMS.txt was not valid UTF-8: {e}"))?;
        parse_sha256sums(&sums_text, &installer_asset.name)
    } else {
        None
    };

    let status_message = if is_newer {
        format!("Desktop App v{ver} is ready to install (currently v{current}).")
    } else {
        format!("Desktop App v{current} is up to date.")
    };

    let safe_release_url = rel
        .html_url
        .as_deref()
        .filter(|u| is_pinned_release_html_url(u))
        .map(ToString::to_string);

    Ok(DesktopAppUpdateStatus {
        supported: true,
        current_version: current,
        available_version: Some(ver),
        update_available: is_newer,
        asset_name: Some(installer_asset.name.clone()),
        asset_url: Some(installer_asset.browser_download_url.clone()),
        sha256,
        release_url: safe_release_url,
        release_notes: rel.body.clone(),
        auto_install_supported: auto_install,
        status_message,
    })
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn schedule_clean_exit(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(160));
        app.exit(0);
    });
}

#[cfg(target_os = "windows")]
fn custom_windows_install_dir_arg() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if !dir.join(".metrodeck-install-manifest").is_file() {
        return None;
    }
    let default_dir = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("MetroDeck"));
    if default_dir.as_deref() == Some(dir) {
        return None;
    }
    let dir_str = dir.to_str()?.trim();
    if dir_str.is_empty()
        || dir_str.len() > 220
        || dir_str.contains('"')
        || dir_str.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(format!("/D={dir_str}"))
}

#[tauri::command]
pub async fn check_desktop_app_update(
    release_repo: Option<String>,
) -> Result<DesktopAppUpdateStatus, String> {
    #[cfg(mobile)]
    {
        let _ = release_repo;
        return Ok(DesktopAppUpdateStatus {
            supported: false,
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            available_version: None,
            update_available: false,
            asset_name: None,
            asset_url: None,
            sha256: None,
            release_url: None,
            release_notes: None,
            auto_install_supported: false,
            status_message: "Desktop self-updater is not used on mobile.".to_string(),
        });
    }

    #[cfg(not(mobile))]
    {
        check_desktop_update_inner(release_repo, None).await
    }
}

#[tauri::command]
pub async fn apply_desktop_app_update(
    app: tauri::AppHandle,
    release_repo: Option<String>,
    target_version: Option<String>,
) -> Result<DesktopAppApplyResult, String> {
    #[cfg(mobile)]
    {
        let _ = (app, release_repo, target_version);
        return Err("Desktop self-updater is not supported on mobile.".to_string());
    }

    #[cfg(not(mobile))]
    {
        if APPLY_IN_FLIGHT.swap(true, Ordering::SeqCst) {
            return Err("A Desktop App update is already in progress.".to_string());
        }
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                APPLY_IN_FLIGHT.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ResetGuard;

        let check = check_desktop_update_inner(release_repo, target_version).await?;
        if !check.update_available {
            return Ok(DesktopAppApplyResult {
                ok: true,
                action: "up_to_date".to_string(),
                target_version: Some(check.current_version.clone()),
                installer_path: None,
                will_exit: false,
                message: check.status_message,
            });
        }

        let ver = check
            .available_version
            .clone()
            .ok_or_else(|| "Missing target Desktop App version".to_string())?;
        let asset_name = check
            .asset_name
            .clone()
            .ok_or_else(|| "Missing Desktop App installer asset name".to_string())?;
        let asset_url = check
            .asset_url
            .clone()
            .ok_or_else(|| "Missing Desktop App installer download URL".to_string())?;
        if !is_pinned_release_asset_url(&asset_url) {
            return Err(format!(
                "Refusing unpinned Desktop App installer download URL '{asset_url}'"
            ));
        }
        let expected_sha = check
            .sha256
            .clone()
            .ok_or_else(|| format!("SHA256SUMS.txt missing checksum for {asset_name}; refusing unverified install"))?;

        let client = build_github_http_client()?;
        let bytes = fetch_bytes_checked(&client, &asset_url, MAX_INSTALLER_BYTES).await?;
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != expected_sha {
            return Err(format!(
                "SHA-256 checksum mismatch for {asset_name}: expected {expected_sha}, got {actual_sha}"
            ));
        }

        // Linux AppImage: atomic in-place replacement + relaunch
        #[cfg(target_os = "linux")]
        if let Some(appimage_os) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
            let appimage_path = PathBuf::from(appimage_os);
            if appimage_path.is_file() && !is_reparse_or_symlink(&appimage_path) {
                let parent = appimage_path
                    .parent()
                    .ok_or_else(|| "Invalid APPIMAGE parent directory".to_string())?;
                if is_reparse_or_symlink(parent) {
                    return Err("Refusing to update AppImage in symlinked directory".to_string());
                }
                let staged = write_staged_file_atomic(
                    parent,
                    &format!("metrodeck-appimage-{ver}"),
                    &bytes,
                    true,
                )?;
                if let Err(e) = fs::rename(&staged, &appimage_path) {
                    let _ = fs::remove_file(&staged);
                    return Err(format!("Failed replacing AppImage atomically: {e}"));
                }
                // Stop the old app-owned daemon synchronously before launching the updated
                // AppImage and skip exit-time shutdown so the exiting process cannot kill
                // the incoming AppImage's freshly started daemon.
                crate::daemon_supervisor::set_skip_daemon_shutdown_on_exit(true);
                crate::daemon_supervisor::shutdown_owned_daemon_before_relaunch();
                if let Err(e) = Command::new(&appimage_path).spawn() {
                    crate::daemon_supervisor::set_skip_daemon_shutdown_on_exit(false);
                    return Err(format!("Replaced AppImage but failed to relaunch: {e}"));
                }
                schedule_clean_exit(app);
                return Ok(DesktopAppApplyResult {
                    ok: true,
                    action: "appimage_replaced".to_string(),
                    target_version: Some(ver.clone()),
                    installer_path: Some(appimage_path.to_string_lossy().into_owned()),
                    will_exit: true,
                    message: format!("Installed Desktop App v{ver} and relaunching…"),
                });
            }
        }

        // Stage verified installer in MetroDeck's private _updates directory using O_CREAT | O_EXCL
        let staging_dir = updates_staging_dir()?;
        let staged_tmp = write_staged_file_atomic(&staging_dir, &asset_name, &bytes, false)?;
        let final_path = staging_dir.join(&asset_name);
        if is_reparse_or_symlink(&final_path) {
            let _ = fs::remove_file(&staged_tmp);
            return Err("Refusing to write desktop installer over a symlink".to_string());
        }
        #[cfg(windows)]
        if final_path.exists() {
            let _ = fs::remove_file(&final_path);
        }
        if let Err(e) = fs::rename(&staged_tmp, &final_path) {
            let _ = fs::remove_file(&staged_tmp);
            return Err(format!(
                "Failed finalizing installer {}: {e}",
                final_path.display()
            ));
        }
        verify_staged_installer_signature(&final_path)?;

        #[cfg(target_os = "windows")]
        {
            let mut cmd = Command::new(&final_path);
            cmd.arg("--silent").arg("--launch");
            if let Some(dir_arg) = custom_windows_install_dir_arg() {
                cmd.arg(dir_arg);
            }
            // Stop the old app-owned daemon synchronously before launching the silent
            // installer (`--launch`) and skip exit-time shutdown so exiting cannot kill
            // the incoming app's freshly started daemon.
            crate::daemon_supervisor::set_skip_daemon_shutdown_on_exit(true);
            crate::daemon_supervisor::shutdown_owned_daemon_before_relaunch();
            if let Err(e) = cmd.spawn() {
                crate::daemon_supervisor::set_skip_daemon_shutdown_on_exit(false);
                return Err(format!(
                    "Failed launching verified installer {}: {e}",
                    final_path.display()
                ));
            }
            schedule_clean_exit(app);
            Ok(DesktopAppApplyResult {
                ok: true,
                action: "installer_launched".to_string(),
                target_version: Some(ver.clone()),
                installer_path: Some(final_path.to_string_lossy().into_owned()),
                will_exit: true,
                message: format!("Installing Desktop App v{ver} and relaunching…"),
            })
        }

        #[cfg(target_os = "macos")]
        {
            // In place: swap the installed app after quitting, relaunch, roll back on failure.
            // Falls back to opening the DMG only where a swap is impossible (reason shown).
            let fallback_reason = match crate::macos_updater::installed_bundle_for_update() {
                Ok(target) => {
                    let nonce = random_stage_nonce()?;
                    let (dmg, ver_c, nonce_c) = (final_path.clone(), ver.clone(), nonce.clone());
                    let prepared = tauri::async_runtime::spawn_blocking(move || {
                        crate::macos_updater::prepare(&dmg, &target, &ver_c, &nonce_c)
                    })
                    .await
                    .map_err(|e| format!("Update preparation crashed: {e}"))??;
                    if let Err(e) =
                        crate::macos_updater::spawn_swap_helper(&prepared, &staging_dir, &nonce, None)
                    {
                        let _ = fs::remove_dir_all(&prepared.staged);
                        return Err(e);
                    }
                    let _ = fs::remove_file(&final_path);
                    schedule_clean_exit(app);
                    return Ok(DesktopAppApplyResult {
                        ok: true,
                        action: "installed_relaunching".to_string(),
                        target_version: Some(ver.clone()),
                        installer_path: Some(prepared.target.to_string_lossy().into_owned()),
                        will_exit: true,
                        message: format!("Installing MetroDeck v{ver} and relaunching…"),
                    });
                }
                Err(reason) => reason,
            };
            Command::new("/usr/bin/open")
                .arg("--")
                .arg(&final_path)
                .spawn()
                .map_err(|e| format!("Verified v{ver} DMG at {}, but failed to open it: {e}", final_path.display()))?;
            let _ = app;
            Ok(DesktopAppApplyResult {
                ok: true,
                action: "installer_opened".to_string(),
                target_version: Some(ver.clone()),
                installer_path: Some(final_path.to_string_lossy().into_owned()),
                will_exit: false,
                message: format!(
                    "Downloaded & verified MetroDeck v{ver}. It can't update itself here: {fallback_reason} Quit MetroDeck, then drag it from the opened window into Applications."
                ),
            })
        }

        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            let xdg_open = if Path::new("/usr/bin/xdg-open").is_file() {
                Path::new("/usr/bin/xdg-open")
            } else {
                Path::new("xdg-open")
            };
            let _ = Command::new(xdg_open).arg("--").arg(&staging_dir).spawn();
            let _ = app;
            Ok(DesktopAppApplyResult {
                ok: true,
                action: "installer_opened".to_string(),
                target_version: Some(ver.clone()),
                installer_path: Some(final_path.to_string_lossy().into_owned()),
                will_exit: false,
                message: format!(
                    "Downloaded & verified {asset_name} to {}. Install it to finish updating Desktop.",
                    final_path.display()
                ),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_release_repo_and_version_strings() {
        assert_eq!(normalize_release_repo(None).unwrap(), DEFAULT_RELEASE_REPO);
        assert_eq!(normalize_release_repo(Some("")).unwrap(), DEFAULT_RELEASE_REPO);
        assert_eq!(
            normalize_release_repo(Some("AlwaysOverScope/metrodeck")).unwrap(),
            "AlwaysOverScope/metrodeck"
        );
        assert_eq!(
            normalize_release_repo(Some("alwaysoverscope/metrodeck")).unwrap(),
            "AlwaysOverScope/metrodeck"
        );
        // Any non-AlwaysOverScope/metrodeck repo override must be rejected
        assert!(normalize_release_repo(Some("attacker/evil-metrodeck")).is_err());
        assert!(normalize_release_repo(Some("AlwaysOverScope/other-repo")).is_err());
        assert!(normalize_release_repo(Some("../evil/repo")).is_err());
        assert!(normalize_release_repo(Some("owner/repo/extra")).is_err());
        assert!(normalize_release_repo(Some("owner/repo;rm -rf /")).is_err());

        assert_eq!(normalize_version_str("app-v0.2.19").unwrap(), "0.2.19");
        assert_eq!(normalize_version_str("v0.2.19").unwrap(), "0.2.19");
        assert_eq!(normalize_version_str("0.2.20-alpha.1").unwrap(), "0.2.20-alpha.1");
        assert!(normalize_version_str("../../etc/passwd").is_err());
        assert!(normalize_version_str("0.2").is_err());
    }

    #[test]
    fn compares_semver_and_prereleases_accurately() {
        use std::cmp::Ordering;
        assert_eq!(compare_semver("0.2.19", "0.2.17"), Ordering::Greater);
        assert_eq!(compare_semver("0.2.19", "0.2.19"), Ordering::Equal);
        assert_eq!(compare_semver("0.2.17", "0.2.19"), Ordering::Less);
        assert_eq!(compare_semver("0.2.20", "0.2.20-rc.1"), Ordering::Greater);
        assert_eq!(compare_semver("0.10.0", "0.2.99"), Ordering::Greater);
    }

    #[test]
    fn enforces_strict_https_github_host_allowlist() {
        for ok in [
            "https://api.github.com/repos/AlwaysOverScope/metrodeck/releases",
            "https://api.github.com/repos/AlwaysOverScope/metrodeck/releases?per_page=20",
            "https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/SHA256SUMS.txt",
            "https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/MetroDeck_0.2.19_x64-setup.exe",
            "https://objects.githubusercontent.com/github-production-release-asset-123/foo",
            "https://release-assets.githubusercontent.com/foo",
        ] {
            let u = reqwest::Url::parse(ok).unwrap();
            assert!(is_allowed_github_url(&u), "should allow {ok}");
        }
        for bad in [
            "http://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/SHA256SUMS.txt",
            "https://github.com:8443/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/SHA256SUMS.txt",
            "https://api.github.com:8443/repos/AlwaysOverScope/metrodeck/releases",
            "https://api.github.com/repos/attacker/evil/releases",
            "https://github.com/attacker/evil/releases/download/app-v0.2.19/MetroDeck_0.2.19_x64-setup.exe",
            "https://github.com/AlwaysOverScope/metrodeck/releases/download/v0.2.19/not-app.exe",
            "https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/%2e%2e/%2e%2e/evil",
            "https://objects.githubusercontent.com:8443/foo",
            "https://evil.com/MetroDeck_0.2.19_x64-setup.exe",
            "https://github.com.evil.com/foo",
            "https://user:pass@github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/SHA256SUMS.txt",
            "file:///etc/passwd",
        ] {
            let u = reqwest::Url::parse(bad).unwrap();
            assert!(!is_allowed_github_url(&u), "should block {bad}");
        }

        assert!(is_pinned_release_asset_url(
            "https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/SHA256SUMS.txt"
        ));
        assert!(!is_pinned_release_asset_url(
            "https://objects.githubusercontent.com/github-production-release-asset-123/foo"
        ));
        assert!(!is_pinned_release_asset_url(
            "https://github.com/attacker/metrodeck/releases/download/app-v0.2.19/SHA256SUMS.txt"
        ));
    }

    #[test]
    fn parses_sha256sums_strictly() {
        let body = "\
# comment
0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  MetroDeck_0.2.19_x64-setup.exe
ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789 *./MetroDeck_0.2.19_amd64.AppImage
not-a-valid-sha  MetroDeck_0.2.19_aarch64.dmg
";
        assert_eq!(
            parse_sha256sums(body, "MetroDeck_0.2.19_x64-setup.exe").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            parse_sha256sums(body, "MetroDeck_0.2.19_amd64.AppImage").as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert_eq!(parse_sha256sums(body, "MetroDeck_0.2.19_aarch64.dmg"), None);
        assert_eq!(parse_sha256sums(body, "missing.exe"), None);
    }

    #[test]
    fn selects_highest_published_app_release_with_matching_asset_and_checksums() {
        let releases = vec![
            // Core-only tag must be ignored
            GithubRelease {
                tag_name: "v0.2.21".into(),
                draft: false,
                html_url: None,
                body: None,
                assets: vec![GithubReleaseAsset {
                    name: "SHA256SUMS.txt".into(),
                    browser_download_url: "https://github.com/a/b/SHA256SUMS.txt".into(),
                }],
            },
            // Newer app release missing SHA256SUMS must be skipped
            GithubRelease {
                tag_name: "app-v0.2.20".into(),
                draft: false,
                html_url: None,
                body: None,
                assets: vec![GithubReleaseAsset {
                    name: "MetroDeck_0.2.20_x64-setup.exe".into(),
                    browser_download_url: "https://github.com/a/b/MetroDeck_0.2.20_x64-setup.exe".into(),
                }],
            },
            // Draft release must be skipped
            GithubRelease {
                tag_name: "app-v0.2.22".into(),
                draft: true,
                html_url: None,
                body: None,
                assets: vec![
                    GithubReleaseAsset {
                        name: "MetroDeck_0.2.22_x64-setup.exe".into(),
                        browser_download_url: "https://github.com/a/b/MetroDeck_0.2.22_x64-setup.exe".into(),
                    },
                    GithubReleaseAsset {
                        name: "SHA256SUMS.txt".into(),
                        browser_download_url: "https://github.com/a/b/SHA256SUMS.txt".into(),
                    },
                ],
            },
            // Valid published app-v0.2.19 release
            GithubRelease {
                tag_name: "app-v0.2.19".into(),
                draft: false,
                html_url: Some("https://github.com/AlwaysOverScope/metrodeck/releases/tag/app-v0.2.19".into()),
                body: Some("Notes".into()),
                assets: vec![
                    GithubReleaseAsset {
                        name: "MetroDeck_0.2.19_x64-setup.exe".into(),
                        browser_download_url: "https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/MetroDeck_0.2.19_x64-setup.exe".into(),
                    },
                    GithubReleaseAsset {
                        name: "SHA256SUMS.txt".into(),
                        browser_download_url: "https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.19/SHA256SUMS.txt".into(),
                    },
                ],
            },
        ];

        let picked = select_best_app_release(&releases, "windows", "x86_64", false, None)
            .expect("should pick valid app-v0.2.19 release");
        assert_eq!(picked.1, "0.2.19");
        assert_eq!(picked.2.name, "MetroDeck_0.2.19_x64-setup.exe");
        assert_eq!(picked.3.name, "SHA256SUMS.txt");
    }

    #[test]
    fn skips_release_with_unpinned_download_urls() {
        let releases = vec![GithubRelease {
            tag_name: "app-v0.2.99".into(),
            draft: false,
            html_url: Some("https://github.com/attacker/metrodeck/releases/tag/app-v0.2.99".into()),
            body: None,
            assets: vec![
                GithubReleaseAsset {
                    name: "MetroDeck_0.2.99_x64-setup.exe".into(),
                    browser_download_url: "https://github.com/attacker/metrodeck/releases/download/app-v0.2.99/MetroDeck_0.2.99_x64-setup.exe".into(),
                },
                GithubReleaseAsset {
                    name: "SHA256SUMS.txt".into(),
                    browser_download_url: "https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.2.99/SHA256SUMS.txt".into(),
                },
            ],
        }];
        assert!(select_best_app_release(&releases, "windows", "x86_64", false, None).is_none());
    }

    #[cfg(all(unix, not(mobile)))]
    #[test]
    fn write_staged_file_atomic_creates_private_unique_files() {
        use std::os::unix::fs::PermissionsExt;
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-updater-stage-test-{}",
            random_stage_nonce().unwrap()
        ));
        fs::create_dir_all(&tmp_dir).unwrap();
        let staged = write_staged_file_atomic(&tmp_dir, "installer", b"hello-update", false).unwrap();
        let meta = fs::symlink_metadata(&staged).unwrap();
        assert!(!meta.file_type().is_symlink());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&staged).unwrap(), b"hello-update");

        let staged_exec = write_staged_file_atomic(&tmp_dir, "appimage", b"#!/bin/sh\n", true).unwrap();
        let exec_meta = fs::symlink_metadata(&staged_exec).unwrap();
        assert_eq!(exec_meta.permissions().mode() & 0o777, 0o755);
        assert_ne!(staged, staged_exec);

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}

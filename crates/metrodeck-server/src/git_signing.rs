//! Per-account SSH commit signing.
//!
//! The goal is human-verified signatures on work the agents push: the operator directs the work,
//! so the operator's identity signs it, and the verified badge keeps meaning what it says.
//!
//! The isolation this needs already exists. Every connected Git account gets its own profile root
//! and its own `GIT_CONFIG_GLOBAL` pointing inside it, with `GIT_CONFIG_NOSYSTEM=1`, plus a
//! credential helper that dispatches strictly by requested host (see `integrations.rs`). So
//! signing is not a new isolation problem — the key lives beside that account's gitconfig, is
//! named only by that account's config, and a session bound to a different account is pointed at
//! a different gitconfig entirely. Sandboxes see the account's profile root read-only or not at
//! all. Nothing is written to the operating system user's `~/.gitconfig`, ever.
//!
//! SSH signing rather than GPG, deliberately: the key is a plain file, which is exactly what the
//! existing per-account directory and read-only mount model already carry, and there is no agent
//! or keyring daemon to keep alive inside a tmux pane or a sandbox. `ssh-keygen` is already a
//! dependency of infra key provisioning.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use metrodeck_protocol::AiProviderKind;
use serde_json::{json, Value};
use tokio::process::Command;

/// Serialize signing key enable/rotate/disable operations per Git integration account (APP-R7-M1).
fn account_signing_lock(integration_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(integration_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Strictly validate `git_user_email` before saving integration metadata or writing
/// OpenSSH `allowed_signers` (APP-R7-M1): rejects whitespace, CR/LF, quotes, commas,
/// wildcards, comments, and control characters that could inject OpenSSH signer options
/// (e.g. `cert-authority`, `namespaces=`) or additional principal lines.
pub fn validate_git_user_email(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("git_user_email cannot be empty".into());
    }
    if raw.len() > 254 {
        return Err("git_user_email exceeds maximum length of 254 characters".into());
    }
    if raw.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | ',' | ';' | '#' | '*' | '?' | '\\' | '<' | '>' | '(' | ')' | '`'
            )
    }) {
        return Err(
            "git_user_email contains forbidden whitespace, quotes, commas, wildcards, or control characters"
                .into(),
        );
    }
    Ok(raw.to_string())
}

fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to operate on symlink: {}", path.display()));
        }
    }
    Ok(())
}

/// Atomically write a signing file with restrictive permissions (`0600`), refusing symlinks
/// on both the parent directory and the target file and propagating permission errors.
fn write_signing_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid signing file path: {}", path.display()))?;
    ensure_not_symlink(parent)?;
    ensure_not_symlink(path)?;

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("signing");
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp.{}",
        uuid::Uuid::new_v4().simple()
    ));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| format!("create temp signing file {}: {e}", tmp_path.display()))?;

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("write temp signing file: {e}"));
    }

    harden_key_permissions(&tmp_path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp_path);
    })?;

    // Re-check target right before rename to narrow any symlink race.
    ensure_not_symlink(path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp_path);
    })?;

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("atomically replace {}: {e}", path.display()));
    }
    Ok(())
}

/// Everything signing needs inside one account's profile root.
#[derive(Debug, Clone)]
pub struct SigningPaths {
    /// The private key. Never leaves the host, never crosses a tool boundary.
    pub key: PathBuf,
    pub public_key: PathBuf,
    /// Maps signer identities to keys so `git log --show-signature` verifies locally.
    pub allowed_signers: PathBuf,
    /// The account's own global config, which `GIT_CONFIG_GLOBAL` already points at.
    pub gitconfig: PathBuf,
}

pub fn signing_paths(profile_root: &Path) -> SigningPaths {
    let git_dir = profile_root.join("git");
    SigningPaths {
        key: git_dir.join("signing_ed25519"),
        public_key: git_dir.join("signing_ed25519.pub"),
        allowed_signers: git_dir.join("allowed_signers"),
        gitconfig: git_dir.join("gitconfig"),
    }
}

/// The config that turns signing on for one account.
///
/// Written into that account's own gitconfig, which is why this can be unconditional rather than
/// conditioned on a URL pattern: the file is only ever consulted by sessions bound to this
/// account.
pub fn signing_config_pairs(paths: &SigningPaths) -> Vec<(&'static str, String)> {
    vec![
        ("gpg.format", "ssh".to_string()),
        (
            "user.signingkey",
            paths.key.to_string_lossy().into_owned(),
        ),
        ("commit.gpgsign", "true".to_string()),
        ("tag.gpgsign", "true".to_string()),
        (
            "gpg.ssh.allowedSignersFile",
            paths.allowed_signers.to_string_lossy().into_owned(),
        ),
    ]
}

/// The config keys to remove when signing is turned off.
pub fn signing_config_keys() -> Vec<&'static str> {
    vec![
        "gpg.format",
        "user.signingkey",
        "commit.gpgsign",
        "tag.gpgsign",
        "gpg.ssh.allowedSignersFile",
    ]
}

/// Add a signer line, keeping every line already there.
///
/// Old keys are never dropped. A rotated-out key still has to verify the commits it signed, and
/// quietly pruning it would silently turn verified history unverified — the opposite of the point.
pub fn merge_allowed_signers(existing: &str, email: &str, public_key: &str) -> String {
    let email = email.trim();
    // `ssh-keygen` writes a trailing comment; the signer line only wants type and key material.
    let key_body = public_key
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let line = if email.is_empty() {
        key_body.clone()
    } else {
        format!("{email} {key_body}")
    };

    let mut lines: Vec<String> = existing
        .lines()
        .map(|l| l.trim_end().to_string())
        .filter(|l| !l.trim().is_empty())
        .collect();
    if !lines.iter().any(|l| l.trim() == line) {
        lines.push(line);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Validated variant of [`merge_allowed_signers`] that rejects any unsafe email or key
/// material before writing `allowed_signers` (APP-R7-M1).
pub fn merge_allowed_signers_checked(
    existing: &str,
    email: &str,
    public_key: &str,
) -> Result<String, String> {
    if !email.is_empty() {
        validate_git_user_email(email)?;
    }
    if public_key.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
        return Err("public key contains forbidden control characters".into());
    }
    let key_tokens: Vec<&str> = public_key.split_whitespace().take(2).collect();
    if key_tokens.len() < 2 {
        return Err("public key is malformed".into());
    }
    Ok(merge_allowed_signers(existing, email, public_key))
}

/// Build the forge DELETE URL for revoking a previously uploaded signing key during rotation.
pub fn delete_key_request(
    provider: &AiProviderKind,
    api_base: &str,
    remote_id: &str,
) -> Result<String, String> {
    let base = api_base.trim_end_matches('/');
    let clean_id = remote_id.trim().trim_matches('"');
    let valid_id = crate::net_security::validate_url_path_segment("remote_key_id", clean_id)?;
    match provider {
        AiProviderKind::Github => Ok(format!("{base}/user/ssh_signing_keys/{valid_id}")),
        AiProviderKind::Gitlab => Ok(format!("{base}/user/keys/{valid_id}")),
        other => Err(format!(
            "{} is not a Git forge that supports deleting signing keys",
            other.as_str()
        )),
    }
}

/// A public-key upload, aimed at whichever forge this account lives on.
#[derive(Debug, Clone)]
pub struct KeyUpload {
    pub url: String,
    pub body: Value,
}

/// Where a signing key goes, per provider.
///
/// GitHub keeps signing keys in their own collection, separate from authentication keys, so a key
/// uploaded here cannot be used to push. GitLab uses one collection with a usage marker, and
/// `signing` is the narrower of the two options.
pub fn upload_request(
    provider: &AiProviderKind,
    api_base: &str,
    title: &str,
    public_key: &str,
) -> Result<KeyUpload, String> {
    let base = api_base.trim_end_matches('/');
    let key = public_key.trim();
    if key.is_empty() {
        return Err("public key is empty".into());
    }
    match provider {
        AiProviderKind::Github => Ok(KeyUpload {
            url: format!("{base}/user/ssh_signing_keys"),
            body: json!({ "title": title, "key": key }),
        }),
        AiProviderKind::Gitlab => Ok(KeyUpload {
            url: format!("{base}/user/keys"),
            body: json!({ "title": title, "key": key, "usage_type": "signing" }),
        }),
        other => Err(format!(
            "{} is not a Git forge that accepts signing keys",
            other.as_str()
        )),
    }
}

/// What a forge's reply to an upload actually means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadOutcome {
    Created { remote_id: Option<String> },
    /// The same key is already registered. Idempotent success, not an error.
    AlreadyPresent,
    /// The token works but is not allowed to manage signing keys.
    MissingScope { needed: &'static str },
    Failed { detail: String },
}

/// Classify an upload response.
///
/// The case worth separating is `MissingScope`. A PAT without `write:ssh_signing_key` answers 403
/// or 404, and reporting that as a generic failure is how a feature appears to half-work: signing
/// gets switched on locally while the forge has no idea what the key is, so every commit shows up
/// unverified with nothing on screen explaining why.
pub fn classify_upload_response(
    provider: &AiProviderKind,
    status: u16,
    body: &str,
) -> UploadOutcome {
    let lower = body.to_ascii_lowercase();
    if (200..300).contains(&status) {
        let remote_id = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| {
                v.get("id").and_then(|id| {
                    id.as_u64()
                        .map(|n| n.to_string())
                        .or_else(|| id.as_i64().map(|n| n.to_string()))
                        .or_else(|| id.as_str().map(String::from))
                })
            });
        return UploadOutcome::Created { remote_id };
    }
    // Both forges answer 422 for a duplicate key, with wording that differs between them and
    // across versions, so match on the part that does not move.
    if status == 422 && (lower.contains("already in use") || lower.contains("has already been taken"))
    {
        return UploadOutcome::AlreadyPresent;
    }
    if status == 401 {
        return UploadOutcome::Failed {
            detail: "the stored token was rejected — reconnect this account".into(),
        };
    }
    if status == 403 || status == 404 {
        return UploadOutcome::MissingScope {
            needed: match provider {
                AiProviderKind::Github => "write:ssh_signing_key",
                _ => "api",
            },
        };
    }
    UploadOutcome::Failed {
        detail: format!("forge returned HTTP {status}"),
    }
}

/// Whether a commit email will actually earn a verified badge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmailVerification {
    Verified,
    /// Signed commits from this address show as unverified however good the key is.
    Unverified,
    /// We could not read the account's verified addresses, so no claim either way.
    Unknown,
}

/// A signature only earns the badge if the commit's author email is a verified account address.
///
/// Checked up front because the failure is otherwise invisible: the signature is perfectly valid,
/// the forge simply will not vouch for who made it, and nothing about the local setup looks wrong.
pub fn classify_commit_email(commit_email: &str, verified: Option<&[String]>) -> EmailVerification {
    let Some(verified) = verified else {
        return EmailVerification::Unknown;
    };
    let email = commit_email.trim();
    if email.is_empty() {
        return EmailVerification::Unverified;
    }
    if verified.iter().any(|v| v.trim().eq_ignore_ascii_case(email)) {
        EmailVerification::Verified
    } else {
        EmailVerification::Unverified
    }
}

/// A title that says which machine and account a key belongs to.
///
/// Forge key lists get long, and an operator revoking access months later needs to know what they
/// are looking at without guessing.
pub fn key_title(host_label: &str, account_label: &str) -> String {
    let host = host_label.trim();
    let account = account_label.trim();
    match (host.is_empty(), account.is_empty()) {
        (false, false) => format!("MetroDeck signing — {account} @ {host}"),
        (false, true) => format!("MetroDeck signing @ {host}"),
        (true, false) => format!("MetroDeck signing — {account}"),
        (true, true) => "MetroDeck signing".to_string(),
    }
}

/// Generate the account's signing key if it does not have one yet (or atomically replace it
/// when `replace_key` is true). Returns the public key.
///
/// The private half stays in the account's profile root at `0600` and is never returned to a
/// caller, logged, or put in an event — the public key and its fingerprint are the only things
/// anything outside this module needs.
pub async fn ensure_signing_key(paths: &SigningPaths) -> Result<String, String> {
    ensure_or_rotate_signing_key(paths, false).await
}

async fn ensure_or_rotate_signing_key(
    paths: &SigningPaths,
    replace_key: bool,
) -> Result<String, String> {
    let parent = paths
        .key
        .parent()
        .ok_or_else(|| format!("invalid signing key path: {}", paths.key.display()))?;
    ensure_not_symlink(parent)?;
    ensure_not_symlink(&paths.key)?;
    ensure_not_symlink(&paths.public_key)?;

    if !replace_key && paths.key.exists() && paths.public_key.exists() {
        harden_key_permissions(&paths.key)?;
        return std::fs::read_to_string(&paths.public_key)
            .map(|s| s.trim().to_string())
            .map_err(|e| format!("read signing public key: {e}"));
    }

    // Generate into a unique sibling temp path first so rotation never leaves a window with no
    // signing key on disk if `ssh-keygen` fails or another process reads concurrently (APP-R7-M1).
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let tmp_key = parent.join(format!(".signing_ed25519.tmp.{nonce}"));
    let tmp_pub = PathBuf::from(format!("{}.pub", tmp_key.display()));

    let out = Command::new("ssh-keygen")
        .args([
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "metrodeck-signing",
            "-f",
        ])
        .arg(&tmp_key)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("ssh-keygen unavailable: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp_key);
        let _ = std::fs::remove_file(&tmp_pub);
        return Err(format!(
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    if let Err(e) = harden_key_permissions(&tmp_key) {
        let _ = std::fs::remove_file(&tmp_key);
        let _ = std::fs::remove_file(&tmp_pub);
        return Err(e);
    }

    let pub_content = std::fs::read_to_string(&tmp_pub)
        .map(|s| s.trim().to_string())
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_key);
            let _ = std::fs::remove_file(&tmp_pub);
            format!("read generated public key: {e}")
        })?;

    ensure_not_symlink(&paths.key).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp_key);
        let _ = std::fs::remove_file(&tmp_pub);
    })?;
    ensure_not_symlink(&paths.public_key).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp_key);
        let _ = std::fs::remove_file(&tmp_pub);
    })?;

    if let Err(e) = std::fs::rename(&tmp_key, &paths.key) {
        let _ = std::fs::remove_file(&tmp_key);
        let _ = std::fs::remove_file(&tmp_pub);
        return Err(format!("atomically install signing private key: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp_pub, &paths.public_key) {
        let _ = std::fs::remove_file(&tmp_pub);
        return Err(format!("atomically install signing public key: {e}"));
    }
    Ok(pub_content)
}

#[cfg(unix)]
fn harden_key_permissions(key: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(key, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("failed to set 0600 permissions on {}: {e}", key.display()))
}

#[cfg(not(unix))]
fn harden_key_permissions(_key: &Path) -> Result<(), String> {
    Ok(())
}

/// `SHA256:…` fingerprint, for showing an operator which key is in play.
pub async fn key_fingerprint(public_key_path: &Path) -> Option<String> {
    let out = Command::new("ssh-keygen")
        .arg("-lf")
        .arg(public_key_path)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .find(|t| t.starts_with("SHA256:"))
        .map(|s| s.to_string())
}

/// Apply config with `git config --file` rather than writing the file ourselves.
///
/// The account's gitconfig may already hold settings an operator put there by hand, and git's own
/// writer is the only thing guaranteed to agree with git's reader about how to merge them.
pub async fn write_signing_config(
    gitconfig: &Path,
    pairs: &[(&'static str, String)],
) -> Result<(), String> {
    for (key, value) in pairs {
        let out = Command::new("git")
            .arg("config")
            .arg("--file")
            .arg(gitconfig)
            .arg(key)
            .arg(value)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| format!("git config unavailable: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git config {key} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// Remove the signing keys from an account's gitconfig.
///
/// The key file and `allowed_signers` are deliberately left alone: turning signing off is about
/// new commits, and deleting that material would strand the signatures already in history.
pub async fn clear_signing_config(gitconfig: &Path) -> Result<(), String> {
    if !gitconfig.exists() {
        return Ok(());
    }
    for key in signing_config_keys() {
        // `--unset` exits 5 for a key that is not set, which is a success for our purposes.
        let _ = Command::new("git")
            .arg("config")
            .arg("--file")
            .arg(gitconfig)
            .arg("--unset")
            .arg(key)
            .stdin(std::process::Stdio::null())
            .output()
            .await;
    }
    Ok(())
}

/// Metadata keys recording signing state on the integration itself, so status survives restarts.
const META_REMOTE_KEY_ID: &str = "git_signing_remote_key_id";
const META_ENABLED: &str = "git_signing_enabled";
const META_FINGERPRINT: &str = "git_signing_fingerprint";

/// What an operator needs to know about one account's signing setup.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SigningStatus {
    pub integration_id: String,
    pub provider: String,
    pub account_label: Option<String>,
    pub hostname: String,
    /// A key exists in this account's profile. The private half is never included anywhere.
    pub has_key: bool,
    pub public_key: Option<String>,
    pub fingerprint: Option<String>,
    /// The forge has the public key, as far as we know from the last upload.
    pub uploaded: bool,
    pub signing_enabled: bool,
    pub commit_email: Option<String>,
    pub email_verification: String,
    /// Present when something needs an operator's hands, e.g. a token missing a scope.
    pub action_required: Option<String>,
}

fn verification_label(v: &EmailVerification) -> &'static str {
    match v {
        EmailVerification::Verified => "verified",
        EmailVerification::Unverified => "unverified",
        EmailVerification::Unknown => "unknown",
    }
}

async fn git_integration(
    state: &crate::state::AppState,
    integration_id: &str,
) -> Result<metrodeck_protocol::ProviderIntegration, String> {
    let integration = state.integrations.get(integration_id)?;
    if !integration.provider.is_git_provider() {
        return Err(format!(
            "integration '{}' is not a GitHub or GitLab account",
            integration.name
        ));
    }
    Ok(integration)
}

/// The account's verified email addresses, when the forge will tell us.
///
/// Only used to explain whether a signature will earn a badge; a failure here is reported as
/// `Unknown` rather than guessed at.
async fn verified_emails(
    integration: &metrodeck_protocol::ProviderIntegration,
    token: &str,
) -> Option<Vec<String>> {
    if integration.provider != AiProviderKind::Github {
        return None;
    }
    let client =
        crate::net_security::build_remote_http_client(std::time::Duration::from_secs(10)).ok()?;
    let api_base = crate::integrations::git_api_base_url(integration);
    let resp = client
        .get(format!("{}/user/emails", api_base.trim_end_matches('/')))
        .bearer_auth(token)
        .header("Accept", "application/json")
        .header("User-Agent", "metrodeck-daemon")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = crate::net_security::read_bounded_response_bytes(resp, 256 * 1024)
        .await
        .ok()?;
    let parsed: Vec<Value> = serde_json::from_slice(&bytes).ok()?;
    Some(
        parsed
            .iter()
            .filter(|e| e.get("verified").and_then(|v| v.as_bool()).unwrap_or(false))
            .filter_map(|e| e.get("email").and_then(|v| v.as_str()).map(String::from))
            .collect(),
    )
}

/// This machine's short hostname, for labelling an uploaded key.
fn hostname_label() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_default()
}

/// Report one account's signing setup without changing anything.
pub async fn status(
    state: &crate::state::AppState,
    integration_id: &str,
) -> Result<SigningStatus, String> {
    let integration = git_integration(state, integration_id).await?;
    let paths = signing_paths(&state.integrations.profile_dir(&integration.id));
    let public_key = std::fs::read_to_string(&paths.public_key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let commit_email = integration.metadata.get("git_user_email").cloned();

    let token = state
        .integrations
        .read_secret_async(state, &integration.id)
        .await
        .ok()
        .flatten();
    let verified = match token.as_deref() {
        Some(tok) => verified_emails(&integration, tok).await,
        None => None,
    };
    let email_verification = classify_commit_email(
        commit_email.as_deref().unwrap_or_default(),
        verified.as_deref(),
    );

    Ok(SigningStatus {
        integration_id: integration.id.clone(),
        provider: integration.provider.as_str().to_string(),
        account_label: integration.account_label.clone(),
        hostname: crate::integrations::integration_hostname(&integration),
        has_key: public_key.is_some(),
        fingerprint: match public_key.is_some() {
            true => key_fingerprint(&paths.public_key).await,
            false => None,
        },
        public_key,
        uploaded: integration.metadata.contains_key(META_REMOTE_KEY_ID),
        signing_enabled: integration
            .metadata
            .get(META_ENABLED)
            .map(|v| v == "true")
            .unwrap_or(false),
        commit_email,
        email_verification: verification_label(&email_verification).to_string(),
        action_required: None,
    })
}

/// Turn on signing for one account: key, upload, config. Idempotent.
///
/// `replace_key` regenerates even when a key exists, which is what rotation needs. The previous
/// public key stays in `allowed_signers` either way, so commits it signed keep verifying.
pub async fn enable(
    state: &crate::state::AppState,
    integration_id: &str,
    replace_key: bool,
) -> Result<SigningStatus, String> {
    // Serialize concurrent enable/rotate/disable per account (APP-R7-M1).
    let lock = account_signing_lock(integration_id);
    let _guard = lock.lock().await;

    let integration = git_integration(state, integration_id).await?;
    // Creates the profile tree with the same hardening the credential bundle uses.
    let profile_root = state.integrations.ensure_profile_layout(&integration.id)?;
    let paths = signing_paths(&profile_root);

    let commit_email = integration
        .metadata
        .get("git_user_email")
        .cloned()
        .unwrap_or_default();
    if !commit_email.is_empty() {
        validate_git_user_email(&commit_email)?;
    }

    let previous_remote_id = integration.metadata.get(META_REMOTE_KEY_ID).cloned();
    let public_key = ensure_or_rotate_signing_key(&paths, replace_key).await?;

    ensure_not_symlink(&paths.allowed_signers)?;
    let existing_signers = std::fs::read_to_string(&paths.allowed_signers).unwrap_or_default();
    let merged_signers =
        merge_allowed_signers_checked(&existing_signers, &commit_email, &public_key)?;
    write_signing_file_atomic(&paths.allowed_signers, merged_signers.as_bytes())
        .map_err(|e| format!("write allowed_signers: {e}"))?;

    write_signing_config(&paths.gitconfig, &signing_config_pairs(&paths)).await?;

    // Upload last: the local setup is valid on its own, and if the token cannot register the key
    // the operator still has a working signer plus a clear note about what to paste where.
    let token = state
        .integrations
        .read_secret_async(state, &integration.id)
        .await
        .ok()
        .flatten();
    let mut action_required = None;
    let mut remote_id = None;

    match token.as_deref() {
        None => {
            action_required = Some(
                "no stored token for this account — add the public key to the forge by hand, or reconnect the account and run git_signing_enable again".into(),
            );
        }
        Some(tok) => {
            let api_base = crate::integrations::git_api_base_url(&integration);
            // The machine's own name, so a forge key list says which box a key came from.
            let host_label = hostname_label();
            let title = key_title(
                &host_label,
                integration.account_label.as_deref().unwrap_or_default(),
            );
            let req = upload_request(&integration.provider, &api_base, &title, &public_key)?;
            let client =
                crate::net_security::build_remote_http_client(std::time::Duration::from_secs(15))
                    .map_err(|e| format!("http client: {e}"))?;
            let resp = client
                .post(&req.url)
                .bearer_auth(tok)
                .header("Accept", "application/json")
                .header("User-Agent", "metrodeck-daemon")
                .json(&req.body)
                .send()
                .await;
            match resp {
                Err(e) => {
                    action_required = Some(format!("could not reach the forge to upload the key: {e}"));
                }
                Ok(r) => {
                    let code = r.status().as_u16();
                    let body = crate::net_security::read_bounded_response_bytes(r, 64 * 1024)
                        .await
                        .map(|b| String::from_utf8_lossy(&b).to_string())
                        .unwrap_or_default();
                    match classify_upload_response(&integration.provider, code, &body) {
                        UploadOutcome::Created { remote_id: id } => remote_id = id,
                        UploadOutcome::AlreadyPresent => {
                            remote_id = previous_remote_id.clone();
                        }
                        UploadOutcome::MissingScope { needed } => {
                            action_required = Some(format!(
                                "this account's token cannot manage signing keys (needs the '{needed}' scope). Signing is configured locally; add the public key to the forge by hand, or reconnect with that scope and run git_signing_enable again"
                            ));
                        }
                        UploadOutcome::Failed { detail } => {
                            action_required = Some(format!("key upload failed: {detail}"));
                        }
                    }
                }
            }

            // Security (APP-R7-M1): On rotation, best-effort DELETE the replaced remote signing
            // key on GitHub/GitLab once the new key has been uploaded so stale keys don't linger.
            if replace_key {
                if let (Some(prev_id), Some(new_id)) =
                    (previous_remote_id.as_deref(), remote_id.as_deref())
                {
                    if prev_id != new_id {
                        match delete_key_request(&integration.provider, &api_base, prev_id) {
                            Ok(del_url) => {
                                match client
                                    .delete(&del_url)
                                    .bearer_auth(tok)
                                    .header("Accept", "application/json")
                                    .header("User-Agent", "metrodeck-daemon")
                                    .send()
                                    .await
                                {
                                    Ok(del_resp)
                                        if del_resp.status().is_success()
                                            || del_resp.status().as_u16() == 404 => {}
                                    Ok(del_resp) => {
                                        tracing::warn!(
                                            integration_id = %integration.id,
                                            previous_remote_id = %prev_id,
                                            status = del_resp.status().as_u16(),
                                            "failed to revoke previous remote signing key after rotation"
                                        );
                                    }
                                    Err(e) => {
                                        tracing::warn!(
                                            integration_id = %integration.id,
                                            previous_remote_id = %prev_id,
                                            error = %e,
                                            "network error revoking previous remote signing key after rotation"
                                        );
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    integration_id = %integration.id,
                                    previous_remote_id = %prev_id,
                                    error = %e,
                                    "skipping remote key revocation due to invalid previous_remote_id"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    let fingerprint = key_fingerprint(&paths.public_key).await;
    let mut updated = integration.clone();
    updated.metadata.insert(META_ENABLED.into(), "true".into());
    if let Some(ref fp) = fingerprint {
        updated.metadata.insert(META_FINGERPRINT.into(), fp.clone());
    }
    match remote_id {
        Some(ref id) => {
            updated.metadata.insert(META_REMOTE_KEY_ID.into(), id.clone());
        }
        // A rotation whose upload did not land must not keep pointing at the revoked key.
        None if replace_key => {
            updated.metadata.remove(META_REMOTE_KEY_ID);
        }
        None => {}
    }
    let _ = state.store.upsert_provider_integration(updated);

    let mut out = status(state, &integration.id).await?;
    out.action_required = action_required;
    Ok(out)
}

/// Stop signing new commits for one account.
///
/// Leaves the key and `allowed_signers` in place: this is about what gets signed from now on, and
/// deleting that material would strand the signatures already in history.
pub async fn disable(
    state: &crate::state::AppState,
    integration_id: &str,
) -> Result<SigningStatus, String> {
    let lock = account_signing_lock(integration_id);
    let _guard = lock.lock().await;

    let integration = git_integration(state, integration_id).await?;
    let paths = signing_paths(&state.integrations.profile_dir(&integration.id));
    clear_signing_config(&paths.gitconfig).await?;

    let mut updated = integration.clone();
    updated.metadata.insert(META_ENABLED.into(), "false".into());
    let _ = state.store.upsert_provider_integration(updated);
    status(state, integration_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBKEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexamplekeymaterial metrodeck-signing";

    #[test]
    fn signing_lands_inside_the_accounts_own_profile_root() {
        // The whole isolation story: every path is under the account's directory, so a session
        // bound to another account is pointed at a different gitconfig and cannot name this key.
        let paths = signing_paths(Path::new("/creds/profiles/gh_work"));
        for p in [
            &paths.key,
            &paths.public_key,
            &paths.allowed_signers,
            &paths.gitconfig,
        ] {
            assert!(
                p.starts_with("/creds/profiles/gh_work"),
                "{} escaped the profile root",
                p.display()
            );
        }
        // And it is the same gitconfig `GIT_CONFIG_GLOBAL` already points at, not a new file.
        assert_eq!(paths.gitconfig, Path::new("/creds/profiles/gh_work/git/gitconfig"));
    }

    #[test]
    fn the_config_names_the_accounts_own_key_and_signers_file() {
        let paths = signing_paths(Path::new("/creds/profiles/gh_work"));
        let pairs = signing_config_pairs(&paths);
        let get = |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        assert_eq!(get("gpg.format"), "ssh", "SSH signing, not GPG");
        assert_eq!(get("commit.gpgsign"), "true");
        assert_eq!(get("tag.gpgsign"), "true");
        assert!(get("user.signingkey").starts_with("/creds/profiles/gh_work/"));
        assert!(get("gpg.ssh.allowedSignersFile").starts_with("/creds/profiles/gh_work/"));
    }

    #[test]
    fn every_config_key_written_can_also_be_removed() {
        // Otherwise disabling signing leaves a stray key behind and the next enable reads a mix
        // of old and new.
        let paths = signing_paths(Path::new("/p"));
        let written: Vec<&str> = signing_config_pairs(&paths)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        for key in written {
            assert!(
                signing_config_keys().contains(&key),
                "{key} is written but never unset"
            );
        }
    }

    #[test]
    fn a_signer_line_pairs_the_email_with_the_key_body_only() {
        // The comment `ssh-keygen` appends is not part of a signer line.
        let out = merge_allowed_signers("", "dev@example.com", PUBKEY);
        assert_eq!(
            out,
            "dev@example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIexamplekeymaterial\n"
        );
    }

    #[test]
    fn rotating_keeps_the_old_signer_so_history_still_verifies() {
        // The point of the file. Dropping a rotated-out key would turn already-verified commits
        // unverified, which is worse than never having signed them.
        let old = "dev@example.com ssh-ed25519 AAAAoldkey\n";
        let out = merge_allowed_signers(old, "dev@example.com", PUBKEY);
        assert!(out.contains("AAAAoldkey"), "old signer was dropped");
        assert!(out.contains("AAAAC3NzaC1lZDI1NTE5AAAAIexamplekeymaterial"));
        assert_eq!(out.lines().count(), 2);
    }

    #[test]
    fn enabling_twice_does_not_duplicate_a_signer() {
        let once = merge_allowed_signers("", "dev@example.com", PUBKEY);
        let twice = merge_allowed_signers(&once, "dev@example.com", PUBKEY);
        assert_eq!(once, twice);
    }

    #[test]
    fn a_signers_file_with_odd_whitespace_is_not_mangled() {
        // Hand-edited files pick up blank lines and trailing spaces; neither is a reason to
        // duplicate an entry or to lose one.
        let messy = "\n  dev@example.com ssh-ed25519 AAAAoldkey   \n\n";
        let out = merge_allowed_signers(messy, "dev@example.com", PUBKEY);
        assert_eq!(out.lines().count(), 2);
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn github_signing_keys_go_to_the_collection_that_cannot_push() {
        // Signing keys are a separate collection from authentication keys, so a key uploaded for
        // signing is not also a push credential.
        let up = upload_request(
            &AiProviderKind::Github,
            "https://api.github.com",
            "t",
            PUBKEY,
        )
        .expect("github");
        assert_eq!(up.url, "https://api.github.com/user/ssh_signing_keys");
        assert_eq!(up.body["key"], PUBKEY);
    }

    #[test]
    fn gitlab_marks_the_key_as_signing_only() {
        let up =
            upload_request(&AiProviderKind::Gitlab, "https://gitlab.com/api/v4", "t", PUBKEY)
                .expect("gitlab");
        assert_eq!(up.url, "https://gitlab.com/api/v4/user/keys");
        assert_eq!(up.body["usage_type"], "signing");
    }

    #[test]
    fn a_self_hosted_forge_keeps_its_own_api_base() {
        // GHES and self-hosted GitLab are the reason the base is passed in rather than assumed.
        let up = upload_request(
            &AiProviderKind::Github,
            "https://github.acme.internal/api/v3/",
            "t",
            PUBKEY,
        )
        .expect("ghes");
        assert_eq!(
            up.url,
            "https://github.acme.internal/api/v3/user/ssh_signing_keys",
            "trailing slash must not double up either"
        );
    }

    #[test]
    fn a_non_forge_provider_is_refused_rather_than_guessed_at() {
        assert!(upload_request(&AiProviderKind::Anthropic, "https://x", "t", PUBKEY).is_err());
        assert!(upload_request(&AiProviderKind::Github, "https://x", "t", "  ").is_err());
    }

    #[test]
    fn a_token_without_the_signing_scope_is_called_out_as_such() {
        // The case that would otherwise look like success: signing switched on locally while the
        // forge never got the key, so every commit reads unverified with no explanation.
        for status in [403, 404] {
            assert_eq!(
                classify_upload_response(&AiProviderKind::Github, status, "{}"),
                UploadOutcome::MissingScope {
                    needed: "write:ssh_signing_key"
                },
                "HTTP {status}"
            );
        }
    }

    #[test]
    fn a_key_already_on_the_account_is_success_not_failure() {
        // Re-enabling on a machine that was set up before must not look broken.
        for body in [
            r#"{"errors":[{"message":"key is already in use"}]}"#,
            r#"{"message":"Fingerprint has already been taken"}"#,
        ] {
            assert_eq!(
                classify_upload_response(&AiProviderKind::Github, 422, body),
                UploadOutcome::AlreadyPresent,
                "{body}"
            );
        }
    }

    #[test]
    fn a_created_key_reports_its_remote_id_for_later_revocation() {
        let outcome =
            classify_upload_response(&AiProviderKind::Github, 201, r#"{"id":4242,"key":"x"}"#);
        assert_eq!(
            outcome,
            UploadOutcome::Created {
                remote_id: Some("4242".into())
            }
        );
    }

    #[test]
    fn a_rejected_token_is_not_reported_as_a_scope_problem() {
        // Different remedy, so the message has to say which one: reconnect the account rather
        // than widen a scope. Asserting only the variant let a bare "HTTP 401" pass, which sends
        // the reader looking at token scopes for a token that is simply dead.
        let outcome = classify_upload_response(&AiProviderKind::Github, 401, "{}");
        match outcome {
            UploadOutcome::Failed { detail } => {
                assert!(
                    detail.to_lowercase().contains("reconnect"),
                    "a dead token must say to reconnect, got: {detail}"
                );
            }
            other => panic!("expected a plain failure, got {other:?}"),
        }
    }

    #[test]
    fn an_unrecognised_failure_keeps_its_status_rather_than_being_swallowed() {
        let outcome = classify_upload_response(&AiProviderKind::Github, 500, "boom");
        assert_eq!(
            outcome,
            UploadOutcome::Failed {
                detail: "forge returned HTTP 500".into()
            }
        );
    }

    #[test]
    fn the_badge_needs_a_verified_commit_email() {
        let verified = vec!["dev@example.com".to_string(), "alt@example.com".to_string()];
        assert_eq!(
            classify_commit_email("dev@example.com", Some(&verified)),
            EmailVerification::Verified
        );
        // Case is not significant in the local part in practice, and forges fold it.
        assert_eq!(
            classify_commit_email("Dev@Example.com", Some(&verified)),
            EmailVerification::Verified
        );
        assert_eq!(
            classify_commit_email("other@example.com", Some(&verified)),
            EmailVerification::Unverified
        );
    }

    #[test]
    fn an_unreadable_email_list_makes_no_claim_either_way() {
        // Saying "unverified" because an API call failed would send someone chasing the wrong
        // problem.
        assert_eq!(
            classify_commit_email("dev@example.com", None),
            EmailVerification::Unknown
        );
        assert_eq!(
            classify_commit_email("", Some(&[])),
            EmailVerification::Unverified,
            "no commit email at all cannot be verified"
        );
    }

    #[test]
    fn a_key_title_says_which_account_and_machine_it_belongs_to() {
        // Read months later in a forge's key list, by someone deciding what is safe to revoke.
        assert_eq!(
            key_title("thinkpad", "work-gh"),
            "MetroDeck signing — work-gh @ thinkpad"
        );
        assert_eq!(key_title("", ""), "MetroDeck signing");
        assert!(key_title("  ", " work-gh ").contains("work-gh"));
    }

    #[test]
    fn app_r7_m1_rejects_allowed_signers_injection_in_email_and_validates_delete_urls() {
        assert!(validate_git_user_email("dev+ci@example.com").is_ok());
        assert!(validate_git_user_email("").is_err());
        for bad in [
            "dev@example.com cert-authority",
            "dev@example.com\nevil@example.com",
            "dev@example.com\revil",
            "dev@example.com,evil@example.com",
            "dev@example.com namespaces=\"git\"",
            "dev@example.com'foo",
            "dev@example.com\tbar",
            "*@example.com",
        ] {
            assert!(
                validate_git_user_email(bad).is_err(),
                "expected validate_git_user_email to reject {bad:?}"
            );
            assert!(
                merge_allowed_signers_checked("", bad, PUBKEY).is_err(),
                "expected merge_allowed_signers_checked to reject {bad:?}"
            );
        }

        assert_eq!(
            delete_key_request(&AiProviderKind::Github, "https://api.github.com/", "4242").unwrap(),
            "https://api.github.com/user/ssh_signing_keys/4242"
        );
        assert_eq!(
            delete_key_request(&AiProviderKind::Gitlab, "https://gitlab.com/api/v4", "99").unwrap(),
            "https://gitlab.com/api/v4/user/keys/99"
        );
        assert!(
            delete_key_request(&AiProviderKind::Github, "https://api.github.com", "../other")
                .is_err()
        );
    }

    #[test]
    fn app_r7_m1_atomic_allowed_signers_write_refuses_symlinks_and_sets_0600() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-signing-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let git_dir = tmp.join("git");
        std::fs::create_dir_all(&git_dir).unwrap();
        let target = git_dir.join("allowed_signers");
        let outside = tmp.join("outside.txt");
        std::fs::write(&outside, "ORIG").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &target).unwrap();
            assert!(
                write_signing_file_atomic(&target, b"dev@example.com ssh-ed25519 AAAA\n").is_err(),
                "must refuse writing through symlinked allowed_signers"
            );
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "ORIG");
            std::fs::remove_file(&target).unwrap();
        }

        write_signing_file_atomic(&target, b"dev@example.com ssh-ed25519 AAAA\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "dev@example.com ssh-ed25519 AAAA\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

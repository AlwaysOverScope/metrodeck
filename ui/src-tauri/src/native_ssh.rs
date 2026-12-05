//! Pure-Rust native SSH PTY terminal client for MetroDeck (Android & Desktop).
//!
//! Enables zero-daemon interactive SSH terminals directly from the app to any
//! homelab / Proxmox / Tailscale / LAN host, resolving linked Bitwarden Secrets
//! Manager (`bws://...`) SSH keys strictly inside Rust memory.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use russh::client;
use russh::keys::{decode_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, Preferred};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;

const MAX_SCROLLBACK_BYTES: usize = 65_536;
const MAX_CONCURRENT_SESSIONS: usize = 16;
const SSH_OP_TIMEOUT: Duration = Duration::from_secs(10);

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static SESSIONS: OnceLock<Mutex<HashMap<String, ActiveSshSession>>> = OnceLock::new();

fn sessions_map() -> &'static Mutex<HashMap<String, ActiveSshSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

enum SshCmd {
    Input(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Close,
}

#[derive(Clone, Serialize)]
pub struct NativeSshSessionInfo {
    pub id: String,
    pub project_id: Option<String>,
    pub host_id: Option<String>,
    pub label: String,
    pub transport: String,
    pub target_summary: String,
    pub status: String,
    pub created_at: String,
}

struct ActiveSshSession {
    info: NativeSshSessionInfo,
    tx: mpsc::UnboundedSender<SshCmd>,
    scrollback: Arc<Mutex<Vec<u8>>>,
}

#[derive(Clone, Serialize)]
struct SshDataEvent {
    id: String,
    data_b64: String,
}

#[derive(Clone, Serialize)]
struct SshExitEvent {
    id: String,
    reason: String,
}

#[derive(Deserialize)]
pub struct NativeSshOpenArgs {
    pub ssh_target: String,
    #[serde(default)]
    pub bws_secret_ref: Option<String>,
    #[serde(default)]
    pub private_key_pem: Option<String>,
    #[serde(default)]
    pub key_passphrase: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub cols: Option<u32>,
    #[serde(default)]
    pub rows: Option<u32>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    /// When `true`, restrict SSH key exchange strictly to NIST FIPS 203 hybrid PQ (`mlkem768x25519-sha256`).
    #[serde(default)]
    pub require_pq_kex: Option<bool>,
}

fn known_hosts_path(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().app_data_dir().ok()?;
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join("ssh_known_hosts.json"))
}

static KNOWN_HOSTS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn canonical_host_key_id(host: &str, port: u16) -> String {
    let lower = host.trim().to_ascii_lowercase();
    if lower.contains(':') && !lower.starts_with('[') {
        format!("[{lower}]:{port}")
    } else {
        format!("{lower}:{port}")
    }
}

fn verify_or_pin_host_key_at_path(
    path: &std::path::Path,
    host_key_id: &str,
    fingerprint: &str,
) -> Result<(), String> {
    let mut map: HashMap<String, String> = if path.exists() {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            format!("Failed to read SSH known_hosts file ({}): {e} — connection blocked (fail-closed)", path.display())
        })?;
        serde_json::from_str(&raw).map_err(|e| {
            format!("Corrupted SSH known_hosts file ({}): {e} — connection blocked (fail-closed)", path.display())
        })?
    } else {
        HashMap::new()
    };
    if let Some(pinned) = map.get(host_key_id) {
        if pinned != fingerprint {
            return Err(format!(
                "SSH host key mismatch for {host_key_id} (expected {pinned}, got {fingerprint}) — connection blocked"
            ));
        }
        return Ok(());
    }
    // Trust-On-First-Use (TOFU): pin host fingerprint persistently before accepting
    map.insert(host_key_id.to_string(), fingerprint.to_string());
    let raw = serde_json::to_string_pretty(&map)
        .map_err(|e| format!("Failed to serialize SSH known_hosts: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create SSH known_hosts directory: {e}"))?;
    }
    let tmp_path = path.with_extension("json.tmp");
    std::fs::write(&tmp_path, &raw)
        .map_err(|e| format!("Failed to persist SSH known_hosts entry: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp_path, path)
        .map_err(|e| format!("Failed to commit SSH known_hosts entry: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn verify_or_pin_host_key(app: &AppHandle, host_key_id: &str, fingerprint: &str) -> Result<(), String> {
    let lock = KNOWN_HOSTS_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().map_err(|_| "known_hosts lock poisoned".to_string())?;
    let Some(path) = known_hosts_path(app) else {
        return Err(
            "Unable to resolve app data directory for SSH known_hosts verification — connection blocked (fail-closed)"
                .to_string(),
        );
    };
    verify_or_pin_host_key_at_path(&path, host_key_id, fingerprint)
}

struct ClientHandler {
    app: AppHandle,
    host_key_id: String,
    host_key_error: Arc<Mutex<Option<String>>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = server_public_key.public_key().fingerprint(HashAlg::Sha256).to_string();
        match verify_or_pin_host_key(&self.app, &self.host_key_id, &fp) {
            Ok(()) => Ok(true),
            Err(msg) => {
                if let Ok(mut guard) = self.host_key_error.lock() {
                    *guard = Some(msg);
                }
                Ok(false)
            }
        }
    }
}

/// Parses `user@host:port`, `user@host`, `host:port`, or `host` (default user `root`, port `22`).
fn parse_ssh_target(raw: &str) -> Result<(String, String, u16), String> {
    let trimmed = raw
        .trim()
        .strip_prefix("ssh://")
        .unwrap_or(raw.trim())
        .trim();
    if trimmed.is_empty() {
        return Err("SSH target is required (e.g. user@192.168.1.50)".to_string());
    }

    let (user, host_port) = match trimmed.split_once('@') {
        Some((u, hp)) if !u.trim().is_empty() => (u.trim().to_string(), hp.trim()),
        _ => ("root".to_string(), trimmed),
    };

    if host_port.is_empty() {
        return Err("Missing hostname in SSH target".to_string());
    }

    // Handle IPv6 `[::1]:2222` or standard `host:port`
    if let Some(rest) = host_port.strip_prefix('[') {
        if let Some((h, after)) = rest.split_once(']') {
            let port = after
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(22);
            return Ok((user, h.to_string(), port));
        }
    }

    if let Some((h, p)) = host_port.rsplit_once(':') {
        if !h.contains(':') {
            if let Ok(port) = p.parse::<u16>() {
                return Ok((user, h.to_string(), port));
            }
        }
    }

    Ok((user, host_port.to_string(), 22))
}

/// Normalize PEM keys that may have escaped `\n` or Windows `\r\n` when stored in secret managers.
fn normalize_pem(raw: &str) -> String {
    let trimmed = raw.trim();
    let unescaped = if !trimmed.contains('\n') && trimmed.contains("\\n") {
        trimmed.replace("\\n", "\n")
    } else {
        trimmed.replace("\r\n", "\n")
    };
    if unescaped.ends_with('\n') {
        unescaped
    } else {
        format!("{unescaped}\n")
    }
}

fn append_scrollback(buf: &Arc<Mutex<Vec<u8>>>, chunk: &[u8]) {
    if let Ok(mut guard) = buf.lock() {
        guard.extend_from_slice(chunk);
        if guard.len() > MAX_SCROLLBACK_BYTES {
            let drain = guard.len() - MAX_SCROLLBACK_BYTES;
            guard.drain(..drain);
        }
    }
}

#[tauri::command]
pub async fn ssh_native_open(
    app: AppHandle,
    args: NativeSshOpenArgs,
) -> Result<NativeSshSessionInfo, String> {
    let (user, host, port) = parse_ssh_target(&args.ssh_target)?;
    let cols = args.cols.unwrap_or(80).clamp(20, 400);
    let rows = args.rows.unwrap_or(24).clamp(6, 200);

    // Resolve private key from Bitwarden Secrets Manager (kept strictly in Rust memory)
    let resolved_key_pem: Option<String> = if let Some(ref pem) = args.private_key_pem {
        let p = pem.trim();
        if !p.is_empty() {
            Some(normalize_pem(p))
        } else {
            None
        }
    } else if let Some(ref bws_ref) = args.bws_secret_ref {
        let r = bws_ref.trim();
        if !r.is_empty() {
            let val = crate::bitwarden_sm::bws_native_resolve_secret(app.clone(), r.to_string())
                .await
                .map_err(|e| format!("Could not resolve Bitwarden SSH key ({r}): {e}"))?;
            Some(normalize_pem(&val))
        } else {
            None
        }
    } else {
        None
    };

    let has_password = args
        .password
        .as_deref()
        .map(|p| !p.is_empty())
        .unwrap_or(false);

    if resolved_key_pem.is_none() && !has_password {
        return Err(
            "SSH credentials required — connect Bitwarden Secrets Manager in Settings → Integrations or enter a password / private key."
                .to_string(),
        );
    }

    // Explicitly pin NIST FIPS 203 hybrid PQ SSH key exchange (`mlkem768x25519-sha256`) first,
    // dropping legacy SHA-1 DH groups; when `require_pq_kex` is true, refuse classical fallback.
    let mut preferred = Preferred::default();
    preferred.kex = if args.require_pq_kex.unwrap_or(false) {
        Cow::Borrowed(&[russh::kex::MLKEM768X25519_SHA256])
    } else {
        Cow::Borrowed(&[
            russh::kex::MLKEM768X25519_SHA256,
            russh::kex::CURVE25519,
            russh::kex::CURVE25519_PRE_RFC_8731,
            russh::kex::ECDH_SHA2_NISTP256,
            russh::kex::ECDH_SHA2_NISTP384,
            russh::kex::DH_G16_SHA512,
            russh::kex::DH_G14_SHA256,
        ])
    };

    let config = Arc::new(client::Config {
        preferred,
        inactivity_timeout: Some(Duration::from_secs(600)),
        keepalive_interval: Some(Duration::from_secs(60)),
        keepalive_max: 3,
        ..Default::default()
    });

    {
        let map = sessions_map()
            .lock()
            .map_err(|_| "SSH session registry lock poisoned".to_string())?;
        if map.len() >= MAX_CONCURRENT_SESSIONS {
            return Err(format!(
                "Maximum concurrent SSH sessions reached ({MAX_CONCURRENT_SESSIONS}). Close an existing shell first."
            ));
        }
    }

    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let host_key_id = canonical_host_key_id(&host, port);
    let host_key_error = Arc::new(Mutex::new(None::<String>));
    let handler = ClientHandler {
        app: app.clone(),
        host_key_id,
        host_key_error: host_key_error.clone(),
    };
    let mut handle = match tokio::time::timeout(
        SSH_OP_TIMEOUT,
        client::connect(config, addr.as_str(), handler),
    )
    .await
    {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            if let Ok(guard) = host_key_error.lock() {
                if let Some(ref msg) = *guard {
                    return Err(msg.clone());
                }
            }
            return Err(format!("SSH connection to {addr} failed: {e}"));
        }
        Err(_) => return Err(format!("Timed out connecting to SSH at {addr}")),
    };

    let mut authenticated = false;
    let mut last_auth_err: Option<String> = None;

    if let Some(pem) = resolved_key_pem {
        let passphrase = args
            .key_passphrase
            .as_deref()
            .filter(|p| !p.is_empty());
        match decode_secret_key(&pem, passphrase) {
            Ok(key_pair) => {
                let hash_alg = tokio::time::timeout(SSH_OP_TIMEOUT, handle.best_supported_rsa_hash())
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .flatten()
                    .flatten();
                let auth_res = tokio::time::timeout(
                    SSH_OP_TIMEOUT,
                    handle.authenticate_publickey(
                        user.clone(),
                        PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash_alg),
                    ),
                )
                .await
                .map_err(|_| format!("Timed out during SSH public-key auth to {addr}"))?
                .map_err(|e| format!("SSH public-key auth error: {e}"))?;
                if auth_res.success() {
                    authenticated = true;
                } else {
                    last_auth_err = Some(format!(
                        "SSH server rejected public key for {user}@{host}"
                    ));
                }
            }
            Err(e) => {
                last_auth_err = Some(format!("Invalid SSH private key: {e}"));
            }
        }
    }

    if !authenticated {
        if let Some(pwd) = args.password.as_deref().filter(|p| !p.is_empty()) {
            let auth_res = tokio::time::timeout(
                SSH_OP_TIMEOUT,
                handle.authenticate_password(user.clone(), pwd.to_string()),
            )
            .await
            .map_err(|_| format!("Timed out during SSH password auth to {addr}"))?
            .map_err(|e| format!("SSH password auth error: {e}"))?;
            if auth_res.success() {
                authenticated = true;
            } else {
                last_auth_err = Some(format!(
                    "SSH server rejected password for {user}@{host}"
                ));
            }
        }
    }

    if !authenticated {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            handle.disconnect(Disconnect::ByApplication, "", "en"),
        )
        .await;
        return Err(last_auth_err
            .unwrap_or_else(|| format!("SSH authentication failed for {user}@{host}")));
    }

    let mut channel = tokio::time::timeout(SSH_OP_TIMEOUT, handle.channel_open_session())
        .await
        .map_err(|_| format!("Timed out opening SSH channel on {addr}"))?
        .map_err(|e| format!("Failed to open SSH session channel: {e}"))?;

    tokio::time::timeout(
        SSH_OP_TIMEOUT,
        channel.request_pty(true, "xterm-256color", cols, rows, 0, 0, &[]),
    )
    .await
    .map_err(|_| format!("Timed out requesting PTY on {addr}"))?
    .map_err(|e| format!("Failed to allocate remote PTY: {e}"))?;

    tokio::time::timeout(SSH_OP_TIMEOUT, channel.request_shell(true))
        .await
        .map_err(|_| format!("Timed out starting remote shell on {addr}"))?
        .map_err(|e| format!("Failed to start remote shell: {e}"))?;

    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let id = format!("native-ssh-{seq}");
    let target_summary = if port == 22 {
        format!("{user}@{host}")
    } else {
        format!("{user}@{host}:{port}")
    };
    let label = args
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| target_summary.clone());

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let info = NativeSshSessionInfo {
        id: id.clone(),
        project_id: args.project_id,
        host_id: args.host_id,
        label,
        transport: "ssh".to_string(),
        target_summary,
        status: "running".to_string(),
        created_at: format!("{now_secs}"),
    };

    let (tx, mut rx) = mpsc::unbounded_channel::<SshCmd>();
    let scrollback = Arc::new(Mutex::new(Vec::<u8>::new()));

    {
        let mut map = sessions_map()
            .lock()
            .map_err(|_| "SSH session registry lock poisoned".to_string())?;
        map.insert(
            id.clone(),
            ActiveSshSession {
                info: info.clone(),
                tx,
                scrollback: Arc::clone(&scrollback),
            },
        );
    }

    let task_id = id.clone();
    let task_app = app.clone();
    let task_scrollback = Arc::clone(&scrollback);

    tauri::async_runtime::spawn(async move {
        let mut exit_reason = "closed".to_string();
        loop {
            tokio::select! {
                cmd = rx.recv() => {
                    match cmd {
                        Some(SshCmd::Input(bytes)) => {
                            if channel.data(&bytes[..]).await.is_err() {
                                exit_reason = "write_error".to_string();
                                break;
                            }
                        }
                        Some(SshCmd::Resize { cols, rows }) => {
                            let _ = channel.window_change(cols, rows, 0, 0).await;
                        }
                        Some(SshCmd::Close) | None => {
                            let _ = channel.eof().await;
                            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
                            exit_reason = "user_closed".to_string();
                            break;
                        }
                    }
                }
                msg = channel.wait() => {
                    match msg {
                        Some(ChannelMsg::Data { ref data }) => {
                            append_scrollback(&task_scrollback, data);
                            let _ = task_app.emit(
                                "native-ssh-data",
                                SshDataEvent {
                                    id: task_id.clone(),
                                    data_b64: B64.encode(data.as_ref()),
                                },
                            );
                        }
                        Some(ChannelMsg::ExtendedData { ref data, .. }) => {
                            append_scrollback(&task_scrollback, data);
                            let _ = task_app.emit(
                                "native-ssh-data",
                                SshDataEvent {
                                    id: task_id.clone(),
                                    data_b64: B64.encode(data.as_ref()),
                                },
                            );
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            exit_reason = format!("exit:{exit_status}");
                        }
                        Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        if let Ok(mut map) = sessions_map().lock() {
            map.remove(&task_id);
        }
        let _ = task_app.emit(
            "native-ssh-exit",
            SshExitEvent {
                id: task_id,
                reason: exit_reason,
            },
        );
    });

    Ok(info)
}

#[tauri::command]
pub fn ssh_native_write(id: String, data: String) -> Result<(), String> {
    let map = sessions_map()
        .lock()
        .map_err(|_| "SSH session registry lock poisoned".to_string())?;
    let sess = map
        .get(&id)
        .ok_or_else(|| format!("SSH session '{id}' is not active"))?;
    sess.tx
        .send(SshCmd::Input(data.into_bytes()))
        .map_err(|_| "SSH session input channel closed".to_string())
}

#[tauri::command]
pub fn ssh_native_resize(id: String, cols: u32, rows: u32) -> Result<(), String> {
    let map = sessions_map()
        .lock()
        .map_err(|_| "SSH session registry lock poisoned".to_string())?;
    let Some(sess) = map.get(&id) else {
        return Ok(());
    };
    let _ = sess.tx.send(SshCmd::Resize {
        cols: cols.clamp(20, 400),
        rows: rows.clamp(6, 200),
    });
    Ok(())
}

#[tauri::command]
pub fn ssh_native_close(id: String) -> Result<(), String> {
    let removed = {
        let mut map = sessions_map()
            .lock()
            .map_err(|_| "SSH session registry lock poisoned".to_string())?;
        map.remove(&id)
    };
    if let Some(sess) = removed {
        let _ = sess.tx.send(SshCmd::Close);
    }
    Ok(())
}

#[tauri::command]
pub fn ssh_native_list() -> Vec<NativeSshSessionInfo> {
    let Ok(map) = sessions_map().lock() else {
        return Vec::new();
    };
    map.values().map(|s| s.info.clone()).collect()
}

#[tauri::command]
pub fn ssh_native_scrollback(id: String) -> String {
    let Ok(map) = sessions_map().lock() else {
        return String::new();
    };
    let Some(sess) = map.get(&id) else {
        return String::new();
    };
    let Ok(buf) = sess.scrollback.lock() else {
        return String::new();
    };
    B64.encode(&*buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_known_hosts_tofu_pins_verifies_and_rejects_mismatch_and_corruption() {
        let dir = std::env::temp_dir().join(format!("mdt-ssh-kh-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let kh_path = dir.join("ssh_known_hosts.json");

        let host_id = canonical_host_key_id("Proxmox.Local", 22);
        assert_eq!(host_id, "proxmox.local:22");
        assert_eq!(canonical_host_key_id("::1", 2222), "[::1]:2222");

        // First connection pins via TOFU
        verify_or_pin_host_key_at_path(&kh_path, &host_id, "SHA256:fp-original")
            .expect("TOFU pin should succeed");
        assert!(kh_path.exists());

        // Matching fingerprint passes
        verify_or_pin_host_key_at_path(&kh_path, &host_id, "SHA256:fp-original")
            .expect("matching pinned key should succeed");

        // Changed fingerprint MUST be rejected
        let mismatch = verify_or_pin_host_key_at_path(&kh_path, &host_id, "SHA256:fp-mitm")
            .expect_err("changed host key must be rejected");
        assert!(mismatch.contains("mismatch"), "unexpected error: {mismatch}");

        // Corrupted known_hosts file MUST fail closed instead of silently resetting
        std::fs::write(&kh_path, "{not-valid-json").unwrap();
        let corrupt = verify_or_pin_host_key_at_path(&kh_path, &host_id, "SHA256:fp-mitm")
            .expect_err("corrupted known_hosts must fail closed");
        assert!(corrupt.contains("fail-closed"), "unexpected error: {corrupt}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

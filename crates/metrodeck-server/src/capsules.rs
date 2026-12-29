//! Transferable, Harness-Versioned Agent Capsules Engine.
//!
//! Captures, versions, persists (SQLite + optional external DB / cloud storage sync), exports/imports
//! (`.mdk-agent`), transfers (1-click peer-to-peer across MetroDeck machines), and restores AI client
//! session state across **AGY**, **Claude**, and **Codex** runtimes while preserving security profiles
//! (`isolated` / `guarded` / `spicy`), transport (`tmux` / `acp`), model, effort, and MCP bindings.
//!
//! Security & integrity invariants:
//! - **Zero-credential guarantee**: OAuth tokens, API keys, `.credentials.json`, `auth.json`,
//!   `antigravity-oauth-token`, `.env`, private keys, and lockfiles are strictly excluded on capture
//!   and rejected on import/restore.
//! - **Fail-closed verification**: Every `.mdk-agent` file and SQLite blob is verified with SHA-256
//!   at both envelope and per-file granularity; path traversal (`..`, absolute paths, backslashes)
//!   and symlinks are rejected before touching disk.
//! - **SQLite WAL safety**: AGY `conversations/<cid>.db` files are captured via SQLite's Online
//!   Backup API (`clone_agy_conversation_db`) so WAL pages are merged cleanly without torn reads.

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use chrono::Utc;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use metrodeck_protocol::{
    AgentCapsuleFileEntry, AgentCapsuleFileKind, AgentCapsuleHarnessInfo, AgentCapsuleKind,
    AgentCapsuleManifest, AgentCapsuleSessionMeta, AgentCapsuleSummary, AgentRuntime,
    AgentSecurityProfile, AgentSessionSpec, CapsuleCompatibilityLevel, CapsuleCompatibilityReport,
    CapsuleReplicationConfig, CapsuleReplicationState, CreateAgentCapsuleRequest, EntityKind,
    EntityStatus, RestoreAgentCapsuleRequest, StorageBackendKind, TransferAgentRequest,
    UpsertEntityRequest, WorktreeMode, AGENT_CAPSULE_MAGIC, AGENT_CAPSULE_SCHEMA_VERSION,
    AGY_CAPSULE_ADAPTER_ID, AGY_CAPSULE_ADAPTER_VERSION, CLAUDE_CAPSULE_ADAPTER_ID,
    CLAUDE_CAPSULE_ADAPTER_VERSION, CODEX_CAPSULE_ADAPTER_ID, CODEX_CAPSULE_ADAPTER_VERSION,
    GENERIC_CAPSULE_ADAPTER_ID, GENERIC_CAPSULE_ADAPTER_VERSION,
};
use ring::digest;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::infra_registry::get_or_create_local_machine_infra_id;
use crate::recovery::mangle_claude_project_dir;
use crate::routes::api::{clone_agy_conversation_db, repair_agy_conversation_db_if_mismatched};
use crate::state::AppState;
use crate::storage_sync::{
    default_portable_dir, drive_get_with_refresh, get_storage_config, scan_for_secrets,
};

const ARCHIVE_FORMAT_VERSION: u8 = 1;
const MAX_MANIFEST_JSON_BYTES: usize = 8 * 1024 * 1024;
const MAX_COMPRESSED_CAPSULE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_UNCOMPRESSED_CAPSULE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CAPSULE_FILES: usize = 5_000;
const CAPSULE_REPLICATION_CONFIG_KEY: &str = "capsule_replication_config";
const CAPSULE_EXTERNAL_TOKEN_VAULT_FILE: &str = "capsule-external-token.txt";
const GOOGLE_DRIVE_CAPSULE_PREFIX: &str = "metrodeck-capsule-";

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn api_err(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "ok": false, "error": msg.into() })))
}

// ============================================================================
// Hashing, Path Hygiene & Secret Exclusions
// ============================================================================

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = digest::digest(&digest::SHA256, bytes);
    let mut out = String::with_capacity(64);
    for b in d.as_ref() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Validate a normalized logical path inside a capsule archive (fail-closed against traversal).
pub fn validate_logical_path(path: &str) -> Result<String, String> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(format!("invalid capsule logical path: {trimmed:?}"));
    }
    let mut clean_parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("path traversal rejected in capsule path: {trimmed:?}"));
        }
        clean_parts.push(seg);
    }
    let normalized = clean_parts.join("/");
    if is_forbidden_capsule_path(&normalized) {
        return Err(format!(
            "forbidden credential/runtime-secret path rejected in capsule: {normalized:?}"
        ));
    }
    Ok(normalized)
}

/// Strictly block credentials, OAuth tokens, private keys, lockfiles, and global runtime indexes
/// from ever entering or exiting an Agent Capsule.
pub fn is_forbidden_capsule_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);

    if matches!(
        file_name,
        "antigravity-oauth-token"
            | "auth.json"
            | ".credentials.json"
            | "credentials.json"
            | "oauth-clients.json"
            | "settings.json"
            | "installation_id"
            | "history.jsonl"
            | "conversation_summaries.db"
            | "conversation_summaries.db-wal"
            | "conversation_summaries.db-shm"
            | ".env"
            | ".netrc"
            | ".npmrc"
            | ".pypirc"
            | "kubeconfig"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | "id_rsa"
            | "id_dsa"
            | "id_ed25519"
            | "id_ecdsa"
            | ".mcp_signing_key"
            | ".git_broker_key"
    ) {
        return true;
    }

    if file_name.starts_with(".env.")
        || file_name.starts_with("api_key")
        || file_name.starts_with("mcp-token")
        || (file_name.starts_with("service-account") && file_name.ends_with(".json"))
        || file_name.ends_with(".lock")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
        || file_name.ends_with(".token")
        || file_name.ends_with(".p12")
        || file_name.ends_with(".pfx")
        || file_name.ends_with(".kdbx")
        || file_name.contains("oauth")
        || file_name.contains("credential")
        || file_name.contains("private_key")
        || file_name.contains("secret_key")
    {
        return true;
    }

    if lower.starts_with("presence/")
        || lower.contains("/presence/")
        || lower.starts_with("vault/")
        || lower.contains("/vault/")
        || lower.starts_with("mcp-sessions/")
        || lower.contains("/mcp-sessions/")
    {
        return true;
    }

    false
}

/// Returns `true` for privileged control-plane roles that must never be granted from untrusted
/// capsule manifests or MCP subagent pool registration.
pub fn is_privileged_role(role: &str) -> bool {
    let lower = role.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "admin"
            | "global_orchestrator"
            | "global-orchestrator"
            | "orchestrator"
            | "coordinator"
            | "root"
            | "superuser"
    )
}

/// Strictly validate a runtime `conversation_id` (`^[A-Za-z0-9_-]{1,128}$`).
/// Rejects empty strings, `/`, `\`, `.`, `..`, NUL, whitespace, and control characters so
/// `conversation_id` can never escape runtime directories during capture or restore.
pub fn validate_conversation_id(cid: &str) -> Result<(), String> {
    if cid.is_empty()
        || cid.len() > 128
        || !cid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("invalid conversation_id: {cid:?}"));
    }
    Ok(())
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn is_b64url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Redact secret patterns (`AE_MCP_TOKEN`, signed `v1.<b64>.<b64>` MCP tokens, PEM private keys,
/// API keys, PATs, Bearer tokens, and OAuth JSON token fields) in captured text payloads,
/// replacing matched values with `[REDACTED_SECRET]`. Idempotent on already-redacted text.
pub fn redact_secrets_in_text(input: &str) -> String {
    const REDACTED: &str = "[REDACTED_SECRET]";
    const PREFIXES: &[&str] = &[
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "glpat-",
        "sk-ant-",
        "sk-proj-",
        "sk-live-",
        "sk-test-",
        "sk-svcacct-",
        "AIzaSy",
        "aei_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "npm_",
    ];

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        let rest = &input[i..];

        // 1. PEM private key blocks (multiline or single-line header)
        if rest.starts_with("-----BEGIN ") {
            if let Some(hdr_end_rel) = rest.find("-----") {
                let after_begin = &rest[11..];
                if let Some(hdr_close_rel) = after_begin.find("-----") {
                    let header = &after_begin[..hdr_close_rel];
                    if header.contains("PRIVATE KEY") {
                        let _ = hdr_end_rel;
                        if let Some(end_idx) = rest.find("-----END ") {
                            let tail = &rest[end_idx + 9..];
                            if let Some(end_close) = tail.find("-----") {
                                out.push_str(REDACTED);
                                i += end_idx + 9 + end_close + 5;
                                continue;
                            }
                        }
                        let line_end = rest.find('\n').unwrap_or(rest.len());
                        out.push_str(REDACTED);
                        i += line_end;
                        continue;
                    }
                }
            }
        }
        if rest.starts_with("BEGIN PRIVATE KEY")
            || rest.starts_with("BEGIN RSA PRIVATE KEY")
            || rest.starts_with("BEGIN OPENSSH PRIVATE KEY")
            || rest.starts_with("BEGIN EC PRIVATE KEY")
            || rest.starts_with("BEGIN DSA PRIVATE KEY")
        {
            let line_end = rest.find('\n').unwrap_or(rest.len());
            out.push_str(REDACTED);
            i += line_end;
            continue;
        }

        // 2. JSON OAuth token fields (`"access_token"`, `"refresh_token"`, `"id_token"`)
        let mut matched_json_oauth = false;
        for key in ["\"access_token\"", "\"refresh_token\"", "\"id_token\""] {
            if rest.starts_with(key) {
                let mut j = i + key.len();
                while j < len && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                    j += 1;
                }
                if j < len && bytes[j] == b':' {
                    j += 1;
                    while j < len && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                        j += 1;
                    }
                    if j < len && bytes[j] == b'"' {
                        j += 1;
                        while j < len {
                            if bytes[j] == b'\\' && j + 1 < len {
                                j += 2;
                                continue;
                            }
                            if bytes[j] == b'"' {
                                j += 1;
                                break;
                            }
                            j += 1;
                        }
                        out.push_str("\"redacted_oauth_token\":\"");
                        out.push_str(REDACTED);
                        out.push('"');
                        i = j;
                        matched_json_oauth = true;
                        break;
                    }
                }
                // Bare key mention even without `: "..."` — replace key name so scan_for_secrets passes
                out.push_str("\"redacted_oauth_token\"");
                i += key.len();
                matched_json_oauth = true;
                break;
            }
        }
        if matched_json_oauth {
            continue;
        }

        // 3. `AE_MCP_TOKEN` env assignments or JSON values
        if rest.starts_with("\"AE_MCP_TOKEN\"") {
            let mut j = i + "\"AE_MCP_TOKEN\"".len();
            while j < len && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                j += 1;
            }
            if j < len && bytes[j] == b':' {
                j += 1;
                while j < len && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                    j += 1;
                }
                if j < len && bytes[j] == b'"' {
                    let val_start = j + 1;
                    let mut val_end = val_start;
                    while val_end < len {
                        if bytes[val_end] == b'\\' && val_end + 1 < len {
                            val_end += 2;
                            continue;
                        }
                        if bytes[val_end] == b'"' {
                            break;
                        }
                        val_end += 1;
                    }
                    if val_end < len {
                        out.push_str("\"AE_MCP_TOKEN\":\"");
                        out.push_str(REDACTED);
                        out.push('"');
                        i = val_end + 1;
                        continue;
                    }
                }
            }
        } else if rest.starts_with("AE_MCP_TOKEN=") {
            let val_start = i + "AE_MCP_TOKEN=".len();
            if input[val_start..].starts_with(REDACTED) {
                out.push_str("AE_MCP_TOKEN=");
                out.push_str(REDACTED);
                i = val_start + REDACTED.len();
                continue;
            }
            let mut j = val_start;
            if j < len && matches!(bytes[j], b'"' | b'\'') {
                let q = bytes[j];
                j += 1;
                while j < len && bytes[j] != q && bytes[j] != b'\n' && bytes[j] != b'\r' {
                    j += 1;
                }
                if j < len && bytes[j] == q {
                    j += 1;
                }
            } else {
                while j < len
                    && !bytes[j].is_ascii_whitespace()
                    && !matches!(bytes[j], b'"' | b'\'' | b',' | b'}' | b']' | b';' | b'&')
                {
                    j += 1;
                }
            }
            out.push_str("AE_MCP_TOKEN=");
            out.push_str(REDACTED);
            i = j;
            continue;
        }

        // 4. Signed MetroDeck MCP tokens `v1.<>=16 b64url>.<>=20 b64url>`
        if rest.starts_with("v1.")
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let mut j = i + 3;
            while j < len && is_b64url_byte(bytes[j]) {
                j += 1;
            }
            let seg1_len = j - (i + 3);
            if seg1_len >= 16 && j < len && bytes[j] == b'.' {
                let seg2_start = j + 1;
                let mut k = seg2_start;
                while k < len && is_b64url_byte(bytes[k]) {
                    k += 1;
                }
                if k - seg2_start >= 20 {
                    out.push_str(REDACTED);
                    i = k;
                    continue;
                }
            }
        }

        // 5. HTTP `Bearer <token>` (case-insensitive `Bearer `)
        if rest.len() >= 7
            && rest.as_bytes()[..6].eq_ignore_ascii_case(b"bearer")
            && matches!(bytes[i + 6], b' ' | b'\t')
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let mut tok_start = i + 7;
            while tok_start < len && matches!(bytes[tok_start], b' ' | b'\t') {
                tok_start += 1;
            }
            if !input[tok_start..].starts_with(REDACTED) {
                let mut tok_end = tok_start;
                while tok_end < len && is_token_byte(bytes[tok_end]) {
                    tok_end += 1;
                }
                if tok_end - tok_start >= 12 {
                    out.push_str(&input[i..tok_start]);
                    out.push_str(REDACTED);
                    i = tok_end;
                    continue;
                }
            }
        }

        // 6. AWS Access Key ID `AKIA[0-9A-Z]{16}`
        if rest.starts_with("AKIA")
            && rest.len() >= 20
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && bytes[i + 4..i + 20]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            out.push_str(REDACTED);
            i += 20;
            continue;
        }

        // 7. Known provider/platform token prefixes
        let mut matched_prefix = false;
        for prefix in PREFIXES {
            if rest.starts_with(prefix)
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            {
                let mut j = i + prefix.len();
                while j < len && is_token_byte(bytes[j]) {
                    j += 1;
                }
                if j > i + prefix.len() {
                    out.push_str(REDACTED);
                    i = j;
                    matched_prefix = true;
                    break;
                }
            }
        }
        if matched_prefix {
            continue;
        }

        // Advance one UTF-8 char safely
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_captured_file_bytes(kind: AgentCapsuleFileKind, bytes: Vec<u8>) -> Vec<u8> {
    if kind == AgentCapsuleFileKind::ConversationDb {
        return bytes;
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => {
            let redacted = redact_secrets_in_text(text);
            if redacted.len() == text.len() && redacted == text {
                bytes
            } else {
                redacted.into_bytes()
            }
        }
        Err(_) => bytes,
    }
}

fn scan_capsule_text_for_secrets(content: &str) -> Result<(), String> {
    scan_for_secrets(content)?;
    if redact_secrets_in_text(content) != content {
        return Err(
            "secret-leak guard blocked capsule export: detected unredacted secret/token in payload"
                .into(),
        );
    }
    Ok(())
}

/// Ensure `dst` is strictly contained within `root`, create intermediate directories safely,
/// and reject any symlink on intermediate path components or `dst` itself.
fn ensure_contained_dest_no_symlinks(root: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root)
        .map_err(|e| format!("mkdir capsule runtime root {}: {e}", root.display()))?;
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| format!("canonicalize capsule runtime root {}: {e}", root.display()))?;

    let rel = dst.strip_prefix(root).map_err(|_| {
        format!(
            "refusing to write capsule file outside runtime root: {}",
            dst.display()
        )
    })?;
    let components: Vec<_> = rel.components().collect();
    if components.is_empty() {
        return Err("refusing to overwrite runtime root directory".into());
    }

    let mut cur = root.to_path_buf();
    for (idx, comp) in components.iter().enumerate() {
        match comp {
            std::path::Component::Normal(seg) => {
                cur.push(seg);
            }
            _ => {
                return Err(format!(
                    "refusing unsafe path component in capsule destination: {}",
                    dst.display()
                ));
            }
        }
        let is_last = idx + 1 == components.len();
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to traverse or overwrite symlink during capsule restore: {}",
                    cur.display()
                ));
            }
            if !is_last && !meta.is_dir() {
                return Err(format!(
                    "expected directory along capsule restore path: {}",
                    cur.display()
                ));
            }
        } else if !is_last {
            std::fs::create_dir(&cur)
                .map_err(|e| format!("mkdir capsule restore dir {}: {e}", cur.display()))?;
        }
    }

    let parent = dst
        .parent()
        .ok_or_else(|| format!("capsule destination has no parent: {}", dst.display()))?;
    let canon_parent = std::fs::canonicalize(parent)
        .map_err(|e| format!("canonicalize capsule destination parent {}: {e}", parent.display()))?;
    if canon_parent != canon_root && !canon_parent.starts_with(&canon_root) {
        return Err(format!(
            "capsule destination escaped runtime root: {} (root {})",
            canon_parent.display(),
            canon_root.display()
        ));
    }
    Ok(())
}

fn safe_write_contained_file(root: &Path, dst: &Path, bytes: &[u8]) -> Result<(), String> {
    ensure_contained_dest_no_symlinks(root, dst)?;
    std::fs::write(dst, bytes)
        .map_err(|e| format!("write capsule file {}: {e}", dst.display()))
}

fn sanitize_id_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn validate_capsule_id(id: &str) -> Result<&str, String> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("invalid capsule_id: {trimmed:?}"));
    }
    Ok(trimmed)
}

// ============================================================================
// Archive Codec (Deterministic Gzip Framing + `.mdk-agent` Portable File)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CapsuleCapturedFile {
    pub logical_path: String,
    pub kind: AgentCapsuleFileKind,
    pub bytes: Vec<u8>,
}

/// Pack files deterministically into a gzipped payload blob and return
/// `(compressed_bytes, payload_sha256, uncompressed_bytes, manifest_file_entries)`.
pub fn pack_capsule_payload(
    mut files: Vec<CapsuleCapturedFile>,
) -> Result<(Vec<u8>, String, u64, Vec<AgentCapsuleFileEntry>), String> {
    if files.len() > MAX_CAPSULE_FILES {
        return Err(format!(
            "capsule exceeds maximum file count ({} > {MAX_CAPSULE_FILES})",
            files.len()
        ));
    }
    files.sort_by(|a, b| a.logical_path.cmp(&b.logical_path));

    let mut total_uncompressed = 0u64;
    let mut entries = Vec::with_capacity(files.len());
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&[ARCHIVE_FORMAT_VERSION])
        .map_err(|e| format!("write archive version: {e}"))?;
    encoder
        .write_all(&(files.len() as u32).to_le_bytes())
        .map_err(|e| format!("write archive file count: {e}"))?;

    for f in &files {
        let clean_path = validate_logical_path(&f.logical_path)?;
        total_uncompressed = total_uncompressed
            .checked_add(f.bytes.len() as u64)
            .ok_or_else(|| "capsule uncompressed size overflow".to_string())?;
        if total_uncompressed > MAX_UNCOMPRESSED_CAPSULE_BYTES {
            return Err(format!(
                "capsule exceeds maximum uncompressed size ({MAX_UNCOMPRESSED_CAPSULE_BYTES} bytes)"
            ));
        }

        let path_bytes = clean_path.as_bytes();
        encoder
            .write_all(&(path_bytes.len() as u32).to_le_bytes())
            .map_err(|e| format!("write path len: {e}"))?;
        encoder
            .write_all(path_bytes)
            .map_err(|e| format!("write path bytes: {e}"))?;
        encoder
            .write_all(&(f.bytes.len() as u64).to_le_bytes())
            .map_err(|e| format!("write data len: {e}"))?;
        encoder
            .write_all(&f.bytes)
            .map_err(|e| format!("write file data: {e}"))?;

        entries.push(AgentCapsuleFileEntry {
            logical_path: clean_path,
            size_bytes: f.bytes.len() as u64,
            sha256: sha256_hex(&f.bytes),
            kind: f.kind,
        });
    }

    let compressed = encoder
        .finish()
        .map_err(|e| format!("finish gzip archive: {e}"))?;
    if compressed.len() as u64 > MAX_COMPRESSED_CAPSULE_BYTES {
        return Err(format!(
            "compressed capsule exceeds size cap ({MAX_COMPRESSED_CAPSULE_BYTES} bytes)"
        ));
    }
    let payload_sha = sha256_hex(&compressed);
    Ok((compressed, payload_sha, total_uncompressed, entries))
}

/// Verify and unpack a gzipped capsule payload blob against its manifest.
pub fn unpack_and_verify_capsule_payload(
    manifest: &AgentCapsuleManifest,
    payload_blob: &[u8],
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if payload_blob.len() as u64 > MAX_COMPRESSED_CAPSULE_BYTES {
        return Err("capsule payload exceeds maximum allowed size".into());
    }
    let actual_sha = sha256_hex(payload_blob);
    if !actual_sha.eq_ignore_ascii_case(&manifest.payload_sha256) {
        return Err(format!(
            "capsule integrity check failed: payload SHA-256 mismatch (expected {}, got {actual_sha})",
            manifest.payload_sha256
        ));
    }

    let mut expected_by_path: HashMap<&str, &AgentCapsuleFileEntry> =
        HashMap::with_capacity(manifest.files.len());
    for f in &manifest.files {
        if expected_by_path.insert(f.logical_path.as_str(), f).is_some() {
            return Err(format!(
                "capsule manifest contains duplicate logical path: {}",
                f.logical_path
            ));
        }
    }

    let mut decoder = GzDecoder::new(Cursor::new(payload_blob));
    let mut ver = [0u8; 1];
    decoder
        .read_exact(&mut ver)
        .map_err(|e| format!("corrupt capsule archive header: {e}"))?;
    if ver[0] != ARCHIVE_FORMAT_VERSION {
        return Err(format!(
            "unsupported capsule archive format version {}",
            ver[0]
        ));
    }
    let mut count_buf = [0u8; 4];
    decoder
        .read_exact(&mut count_buf)
        .map_err(|e| format!("corrupt capsule file count: {e}"))?;
    let count = u32::from_le_bytes(count_buf) as usize;
    if count > MAX_CAPSULE_FILES || count != manifest.files.len() {
        return Err(format!(
            "capsule archive file count mismatch (archive={count}, manifest={})",
            manifest.files.len()
        ));
    }

    let mut total_uncompressed = 0u64;
    let mut unpacked = BTreeMap::new();
    for _ in 0..count {
        let mut plen_buf = [0u8; 4];
        decoder
            .read_exact(&mut plen_buf)
            .map_err(|e| format!("corrupt capsule path length: {e}"))?;
        let plen = u32::from_le_bytes(plen_buf) as usize;
        if plen == 0 || plen > 1024 {
            return Err("invalid path length in capsule archive".into());
        }
        let mut path_raw = vec![0u8; plen];
        decoder
            .read_exact(&mut path_raw)
            .map_err(|e| format!("corrupt capsule path bytes: {e}"))?;
        let path_str =
            String::from_utf8(path_raw).map_err(|e| format!("non-UTF-8 capsule path: {e}"))?;
        let clean_path = validate_logical_path(&path_str)?;

        if unpacked.contains_key(&clean_path) {
            return Err(format!(
                "capsule archive contains duplicate logical path: {clean_path}"
            ));
        }

        let mut dlen_buf = [0u8; 8];
        decoder
            .read_exact(&mut dlen_buf)
            .map_err(|e| format!("corrupt capsule file length: {e}"))?;
        let dlen = u64::from_le_bytes(dlen_buf);

        let Some(expected) = expected_by_path.get(clean_path.as_str()) else {
            return Err(format!(
                "capsule contains undeclared file not listed in manifest: {clean_path}"
            ));
        };
        if expected.size_bytes != dlen {
            return Err(format!(
                "capsule file size mismatch for {clean_path}: expected {}, got {dlen}",
                expected.size_bytes
            ));
        }

        total_uncompressed = total_uncompressed
            .checked_add(dlen)
            .ok_or_else(|| "capsule uncompressed size overflow".to_string())?;
        if total_uncompressed > MAX_UNCOMPRESSED_CAPSULE_BYTES {
            return Err("capsule exceeds uncompressed size cap during unpack".into());
        }

        // Read in bounded 64 KiB chunks via Read::take so a spoofed dlen cannot trigger an
        // upfront multi-hundred-MiB allocation before stream bytes actually arrive.
        let initial_cap = usize::try_from(dlen.min(64 * 1024)).unwrap_or(0);
        let mut data = Vec::with_capacity(initial_cap);
        let mut limited = (&mut decoder).take(dlen);
        let mut chunk = [0u8; 64 * 1024];
        loop {
            let n = limited
                .read(&mut chunk)
                .map_err(|e| format!("corrupt capsule file payload for {clean_path}: {e}"))?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..n]);
        }
        if data.len() as u64 != dlen {
            return Err(format!(
                "corrupt capsule file payload for {clean_path}: unexpected EOF (expected {dlen} bytes, got {})",
                data.len()
            ));
        }

        let file_sha = sha256_hex(&data);
        if !file_sha.eq_ignore_ascii_case(&expected.sha256) {
            return Err(format!(
                "capsule file SHA-256 mismatch for {clean_path}: expected {}, got {file_sha}",
                expected.sha256
            ));
        }
        unpacked.insert(clean_path, data);
    }

    Ok(unpacked)
}

/// Encode `(manifest, payload_blob)` into a self-contained portable `.mdk-agent` binary file.
pub fn encode_mdk_agent_file(
    manifest: &AgentCapsuleManifest,
    payload_blob: &[u8],
) -> Result<Vec<u8>, String> {
    let manifest_json =
        serde_json::to_string(manifest).map_err(|e| format!("serialize capsule manifest: {e}"))?;
    scan_capsule_text_for_secrets(&manifest_json)?;
    // Verify and scan all UTF-8 non-DB payload files so unredacted secrets can never be exported.
    let unpacked = unpack_and_verify_capsule_payload(manifest, payload_blob)?;
    let kind_by_path: HashMap<&str, AgentCapsuleFileKind> = manifest
        .files
        .iter()
        .map(|f| (f.logical_path.as_str(), f.kind))
        .collect();
    for (logical, bytes) in &unpacked {
        if kind_by_path.get(logical.as_str()) == Some(&AgentCapsuleFileKind::ConversationDb) {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(bytes) {
            scan_capsule_text_for_secrets(text)?;
        }
    }
    let manifest_bytes = manifest_json.as_bytes();
    if manifest_bytes.len() > MAX_MANIFEST_JSON_BYTES {
        return Err("capsule manifest exceeds maximum allowed size".into());
    }
    let mut out =
        Vec::with_capacity(AGENT_CAPSULE_MAGIC.len() + 4 + manifest_bytes.len() + 8 + payload_blob.len());
    out.extend_from_slice(AGENT_CAPSULE_MAGIC);
    out.extend_from_slice(&(manifest_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(manifest_bytes);
    out.extend_from_slice(&(payload_blob.len() as u64).to_le_bytes());
    out.extend_from_slice(payload_blob);
    Ok(out)
}

/// Decode and strictly verify a portable `.mdk-agent` binary file.
pub fn decode_mdk_agent_file(raw: &[u8]) -> Result<(AgentCapsuleManifest, Vec<u8>), String> {
    if raw.len() < AGENT_CAPSULE_MAGIC.len() + 4 + 8 {
        return Err("file is too small to be a valid .mdk-agent capsule".into());
    }
    if &raw[..AGENT_CAPSULE_MAGIC.len()] != AGENT_CAPSULE_MAGIC {
        return Err("invalid .mdk-agent file header (magic mismatch)".into());
    }
    let mut offset = AGENT_CAPSULE_MAGIC.len();
    let mlen = u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap()) as usize;
    offset += 4;
    if mlen == 0 || mlen > MAX_MANIFEST_JSON_BYTES || offset + mlen + 8 > raw.len() {
        return Err("invalid manifest length in .mdk-agent capsule".into());
    }
    let manifest_str = std::str::from_utf8(&raw[offset..offset + mlen])
        .map_err(|e| format!("non-UTF-8 manifest in .mdk-agent capsule: {e}"))?;
    scan_for_secrets(manifest_str)?;
    let manifest: AgentCapsuleManifest = serde_json::from_str(manifest_str)
        .map_err(|e| format!("invalid JSON manifest in .mdk-agent capsule: {e}"))?;
    validate_capsule_id(&manifest.capsule_id)?;
    if matches!(manifest.session.runtime, AgentRuntime::Custom(_))
        || matches!(manifest.harness.runtime, AgentRuntime::Custom(_))
    {
        return Err(
            "custom runtimes with arbitrary commands are not permitted in .mdk-agent capsules"
                .into(),
        );
    }
    if let Some(ref cid) = manifest.session.conversation_id {
        validate_conversation_id(cid)?;
    }
    offset += mlen;

    let plen = u64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap());
    offset += 8;
    if plen > MAX_COMPRESSED_CAPSULE_BYTES || offset as u64 + plen != raw.len() as u64 {
        return Err("invalid payload length or trailing bytes in .mdk-agent capsule".into());
    }
    let payload_blob = raw[offset..].to_vec();

    // Verify full payload + per-file integrity before accepting import.
    let _ = unpack_and_verify_capsule_payload(&manifest, &payload_blob)?;
    Ok((manifest, payload_blob))
}

// ============================================================================
// Harness Versioning & Compatibility Engine
// ============================================================================

pub fn adapter_for_runtime(runtime: &AgentRuntime) -> (&'static str, u32) {
    match runtime {
        AgentRuntime::Agy => (AGY_CAPSULE_ADAPTER_ID, AGY_CAPSULE_ADAPTER_VERSION),
        AgentRuntime::Claude => (CLAUDE_CAPSULE_ADAPTER_ID, CLAUDE_CAPSULE_ADAPTER_VERSION),
        AgentRuntime::Codex => (CODEX_CAPSULE_ADAPTER_ID, CODEX_CAPSULE_ADAPTER_VERSION),
        AgentRuntime::Custom(_) => (GENERIC_CAPSULE_ADAPTER_ID, GENERIC_CAPSULE_ADAPTER_VERSION),
    }
}

fn parse_semver_major_minor(v: &str) -> Option<(u32, u32)> {
    let trimmed = v.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

/// Evaluate whether a capsule captured on another MetroDeck harness version / OS is compatible
/// with this daemon.
pub fn check_capsule_compatibility(manifest: &AgentCapsuleManifest) -> CapsuleCompatibilityReport {
    let current_harness = env!("CARGO_PKG_VERSION").to_string();
    let (expected_adapter_id, current_adapter_ver) = adapter_for_runtime(&manifest.session.runtime);
    let mut level = CapsuleCompatibilityLevel::Compatible;
    let mut reasons = Vec::new();

    if manifest.harness.schema_version > AGENT_CAPSULE_SCHEMA_VERSION {
        level = CapsuleCompatibilityLevel::Incompatible;
        reasons.push(format!(
            "Capsule schema v{} is newer than this daemon (supports up to v{}); upgrade MetroDeck first.",
            manifest.harness.schema_version, AGENT_CAPSULE_SCHEMA_VERSION
        ));
    }

    if manifest.harness.adapter_version > current_adapter_ver {
        level = CapsuleCompatibilityLevel::Incompatible;
        reasons.push(format!(
            "Runtime adapter {} v{} is newer than supported v{}.",
            manifest.harness.adapter_id, manifest.harness.adapter_version, current_adapter_ver
        ));
    } else if manifest.harness.adapter_id != expected_adapter_id
        && manifest.harness.adapter_id != GENERIC_CAPSULE_ADAPTER_ID
    {
        if level == CapsuleCompatibilityLevel::Compatible {
            level = CapsuleCompatibilityLevel::WarnHarnessSkew;
        }
        reasons.push(format!(
            "Capsule adapter '{}' differs from current '{}'; best-effort restore will be attempted.",
            manifest.harness.adapter_id, expected_adapter_id
        ));
    }

    if manifest.harness.harness_version != current_harness
        && level != CapsuleCompatibilityLevel::Incompatible
    {
        let src_mm = parse_semver_major_minor(&manifest.harness.harness_version);
        let cur_mm = parse_semver_major_minor(&current_harness);
        if src_mm != cur_mm {
            level = CapsuleCompatibilityLevel::WarnHarnessSkew;
            reasons.push(format!(
                "Captured on MetroDeck harness v{} (current is v{}); schema v{} is compatible.",
                manifest.harness.harness_version, current_harness, manifest.harness.schema_version
            ));
        }
    }

    if manifest.harness.source_os != std::env::consts::OS
        && level != CapsuleCompatibilityLevel::Incompatible
    {
        reasons.push(format!(
            "Cross-OS transfer ({} -> {}): workspace paths will be remapped to the target machine.",
            manifest.harness.source_os,
            std::env::consts::OS
        ));
    }

    if reasons.is_empty() {
        reasons.push("Exact harness, schema, and runtime adapter match.".into());
    }

    CapsuleCompatibilityReport {
        level,
        reasons,
        source_harness_version: manifest.harness.harness_version.clone(),
        current_harness_version: current_harness,
        source_schema_version: manifest.harness.schema_version,
        current_schema_version: AGENT_CAPSULE_SCHEMA_VERSION,
        source_adapter_id: manifest.harness.adapter_id.clone(),
        source_adapter_version: manifest.harness.adapter_version,
        current_adapter_version: current_adapter_ver,
    }
}

fn runtime_cli_version_cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn detect_runtime_cli_version(runtime: &AgentRuntime) -> Option<String> {
    let bin = runtime.default_command();
    if let Ok(guard) = runtime_cli_version_cache().lock() {
        if let Some(cached) = guard.get(bin) {
            return cached.clone();
        }
    }
    let detected = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                if err.is_empty() {
                    None
                } else {
                    Some(err.lines().next().unwrap_or("").trim().to_string())
                }
            } else {
                Some(s.lines().next().unwrap_or("").trim().to_string())
            }
        })
        .filter(|s| !s.is_empty());
    if let Ok(mut guard) = runtime_cli_version_cache().lock() {
        guard.insert(bin.to_string(), detected.clone());
    }
    detected
}

// ============================================================================
// Runtime File Capture & Materialize Adapters (AGY / Claude / Codex)
// ============================================================================

fn collect_dir_files_safe(
    root: &Path,
    current: &Path,
    logical_prefix: &str,
    kind: AgentCapsuleFileKind,
    out: &mut Vec<CapsuleCapturedFile>,
) -> Result<(), String> {
    let Ok(rd) = std::fs::read_dir(current) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_norm = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("/");
        let logical = if logical_prefix.is_empty() {
            rel_norm
        } else {
            format!("{logical_prefix}/{rel_norm}")
        };
        if is_forbidden_capsule_path(&logical) {
            continue;
        }
        if meta.is_dir() {
            collect_dir_files_safe(root, &path, logical_prefix, kind, out)?;
        } else if meta.is_file() {
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("read capsule file {}: {e}", path.display()))?;
            let bytes = redact_captured_file_bytes(kind, bytes);
            out.push(CapsuleCapturedFile {
                logical_path: logical,
                kind,
                bytes,
            });
        }
    }
    Ok(())
}

/// Capture AGY resumable state (`conversations/<cid>.db` via SQLite Online Backup, `annotations/<cid>.pbtxt`,
/// and `brain/<cid>/**`). Strictly excludes `presence/`, `.lock`, and OAuth token files.
pub fn capture_agy_runtime_files(
    agy_root: &Path,
    cid: &str,
) -> Result<Vec<CapsuleCapturedFile>, String> {
    validate_conversation_id(cid)?;
    let mut files = Vec::new();
    let db_path = agy_root.join("conversations").join(format!("{cid}.db"));
    if db_path.is_file() {
        // Use SQLite Online Backup API via `clone_agy_conversation_db` to merge WAL cleanly
        // into a standalone temporary DB file without locking out or corrupting the live session.
        let tmp_dir = std::env::temp_dir().join(format!("mdt-agy-cap-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir)
            .map_err(|e| format!("mkdir temp AGY capture dir: {e}"))?;
        let tmp_db = tmp_dir.join("conversation.db");
        let backup_res = clone_agy_conversation_db(&db_path, &tmp_db, cid, cid);
        let db_bytes = match backup_res {
            Ok(()) => std::fs::read(&tmp_db)
                .map_err(|e| format!("read backed-up AGY DB {}: {e}", tmp_db.display())),
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_dir_all(&tmp_dir);
        files.push(CapsuleCapturedFile {
            logical_path: "conversations/conversation.db".into(),
            kind: AgentCapsuleFileKind::ConversationDb,
            bytes: db_bytes?,
        });
    }

    let ann_path = agy_root.join("annotations").join(format!("{cid}.pbtxt"));
    if ann_path.is_file() {
        if let Ok(meta) = std::fs::symlink_metadata(&ann_path) {
            if !meta.file_type().is_symlink() {
                if let Ok(bytes) = std::fs::read(&ann_path) {
                    let bytes = redact_captured_file_bytes(AgentCapsuleFileKind::Annotation, bytes);
                    files.push(CapsuleCapturedFile {
                        logical_path: "annotations/conversation.pbtxt".into(),
                        kind: AgentCapsuleFileKind::Annotation,
                        bytes,
                    });
                }
            }
        }
    }

    let brain_dir = agy_root.join("brain").join(cid);
    if brain_dir.is_dir() {
        collect_dir_files_safe(
            &brain_dir,
            &brain_dir,
            "brain",
            AgentCapsuleFileKind::BrainArtifact,
            &mut files,
        )?;
    }

    Ok(files)
}

/// Materialize AGY capsule files into `target_agy_root`, rewriting `cascade_id` / `trajectory_id` /
/// protobuf blob UUIDs cleanly via `clone_agy_conversation_db` when `target_cid != source_cid`.
pub fn materialize_agy_runtime_files(
    target_agy_root: &Path,
    unpacked: &BTreeMap<String, Vec<u8>>,
    source_cid: Option<&str>,
    target_cid: &str,
) -> Result<(), String> {
    validate_conversation_id(target_cid)?;
    if let Some(src) = source_cid {
        validate_conversation_id(src)?;
    }

    if let Some(db_bytes) = unpacked.get("conversations/conversation.db") {
        let conv_dir = target_agy_root.join("conversations");
        let dst_db = conv_dir.join(format!("{target_cid}.db"));
        ensure_contained_dest_no_symlinks(target_agy_root, &dst_db)?;

        let tmp_dir = std::env::temp_dir().join(format!("mdt-agy-mat-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir)
            .map_err(|e| format!("mkdir temp AGY materialize dir: {e}"))?;
        let tmp_db = tmp_dir.join("source.db");
        std::fs::write(&tmp_db, db_bytes)
            .map_err(|e| format!("write temp AGY capsule DB: {e}"))?;

        let res = (|| -> Result<(), String> {
            let src_id = source_cid
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(target_cid);
            clone_agy_conversation_db(&tmp_db, &dst_db, src_id, target_cid)?;
            let _ = repair_agy_conversation_db_if_mismatched(&dst_db, target_cid)?;
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&tmp_dir);
        res?;
    }

    if let Some(ann_bytes) = unpacked.get("annotations/conversation.pbtxt") {
        let dst_ann = target_agy_root
            .join("annotations")
            .join(format!("{target_cid}.pbtxt"));
        safe_write_contained_file(target_agy_root, &dst_ann, ann_bytes)?;
    }

    let brain_root = target_agy_root.join("brain").join(target_cid);
    for (logical, bytes) in unpacked {
        if let Some(rel) = logical.strip_prefix("brain/") {
            let clean_rel = validate_logical_path(rel)?;
            let dst = brain_root.join(&clean_rel);
            safe_write_contained_file(target_agy_root, &dst, bytes)?;
        }
    }

    Ok(())
}

/// Capture Claude Code resumable state (`projects/<mangled>/<cid>.jsonl`, companion `<cid>/**`,
/// and matching `todos/*<cid>*`).
pub fn capture_claude_runtime_files(
    claude_dir: &Path,
    cid: &str,
    source_cwd: Option<&Path>,
) -> Result<Vec<CapsuleCapturedFile>, String> {
    validate_conversation_id(cid)?;
    let mut files = Vec::new();
    let projects_dir = claude_dir.join("projects");
    let mut matched_project_dir: Option<PathBuf> = None;

    if let Some(cwd) = source_cwd {
        let candidate = projects_dir.join(mangle_claude_project_dir(cwd));
        if candidate.join(format!("{cid}.jsonl")).is_file() {
            matched_project_dir = Some(candidate);
        }
    }
    if matched_project_dir.is_none() {
        if let Ok(rd) = std::fs::read_dir(&projects_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() && p.join(format!("{cid}.jsonl")).is_file() {
                    matched_project_dir = Some(p);
                    break;
                }
            }
        }
    }

    if let Some(proj_dir) = matched_project_dir {
        let jsonl = proj_dir.join(format!("{cid}.jsonl"));
        if let Ok(meta) = std::fs::symlink_metadata(&jsonl) {
            if !meta.file_type().is_symlink() {
                let bytes = std::fs::read(&jsonl)
                    .map_err(|e| format!("read Claude transcript {}: {e}", jsonl.display()))?;
                let bytes = redact_captured_file_bytes(AgentCapsuleFileKind::TranscriptJsonl, bytes);
                files.push(CapsuleCapturedFile {
                    logical_path: "transcript.jsonl".into(),
                    kind: AgentCapsuleFileKind::TranscriptJsonl,
                    bytes,
                });
            }
        }

        let companion_dir = proj_dir.join(cid);
        if companion_dir.is_dir() {
            collect_dir_files_safe(
                &companion_dir,
                &companion_dir,
                "subagents",
                AgentCapsuleFileKind::SubagentTranscript,
                &mut files,
            )?;
        }
    }

    let todos_dir = claude_dir.join("todos");
    if let Ok(rd) = std::fs::read_dir(&todos_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name.contains(cid) {
                continue;
            }
            if let Ok(meta) = std::fs::symlink_metadata(&p) {
                if meta.is_file() && !meta.file_type().is_symlink() {
                    if let Ok(bytes) = std::fs::read(&p) {
                        let logical = format!("todos/{name}");
                        if !is_forbidden_capsule_path(&logical) {
                            let bytes = redact_captured_file_bytes(AgentCapsuleFileKind::Todo, bytes);
                            files.push(CapsuleCapturedFile {
                                logical_path: logical,
                                kind: AgentCapsuleFileKind::Todo,
                                bytes,
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(files)
}

fn rewrite_jsonl_session_and_cwd(
    raw_bytes: &[u8],
    source_cid: Option<&str>,
    target_cid: &str,
    source_cwd: Option<&str>,
    target_cwd: Option<&str>,
) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(raw_bytes) else {
        return raw_bytes.to_vec();
    };
    let remap_cid = source_cid
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != target_cid);
    let remap_cwd = match (
        source_cwd.map(str::trim).filter(|s| !s.is_empty()),
        target_cwd.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(src), Some(dst)) if src != dst => Some((src, dst)),
        _ => None,
    };

    if remap_cid.is_none() && remap_cwd.is_none() {
        return raw_bytes.to_vec();
    }

    let mut out = String::with_capacity(text.len() + 256);
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push_str(line);
            continue;
        }
        if let Ok(mut v) = serde_json::from_str::<Value>(trimmed) {
            if let Some(obj) = v.as_object_mut() {
                if let Some(src_id) = remap_cid {
                    for key in ["sessionId", "session_id", "conversation_id"] {
                        if obj.get(key).and_then(Value::as_str) == Some(src_id) {
                            obj.insert(key.into(), Value::String(target_cid.to_string()));
                        }
                    }
                }
                if let Some((src_dir, dst_dir)) = remap_cwd {
                    if obj.get("cwd").and_then(Value::as_str) == Some(src_dir) {
                        obj.insert("cwd".into(), Value::String(dst_dir.to_string()));
                    }
                }
            }
            if let Ok(reencoded) = serde_json::to_string(&v) {
                out.push_str(&reencoded);
                continue;
            }
        }
        let mut fallback = line.to_string();
        if let Some(src_id) = remap_cid {
            fallback = fallback.replace(src_id, target_cid);
        }
        out.push_str(&fallback);
    }
    out.into_bytes()
}

/// Materialize Claude Code capsule files into `target_claude_dir`, remapping the project directory
/// hash (`mangle_claude_project_dir(target_cwd)`), JSONL `"cwd"`, and `"sessionId"` cleanly.
pub fn materialize_claude_runtime_files(
    target_claude_dir: &Path,
    unpacked: &BTreeMap<String, Vec<u8>>,
    source_cid: Option<&str>,
    target_cid: &str,
    source_cwd: Option<&str>,
    target_cwd: &Path,
) -> Result<(), String> {
    validate_conversation_id(target_cid)?;
    if let Some(src) = source_cid {
        validate_conversation_id(src)?;
    }

    let target_cwd_str = target_cwd.to_string_lossy().into_owned();
    let proj_dir = target_claude_dir
        .join("projects")
        .join(mangle_claude_project_dir(target_cwd));

    if let Some(jsonl_bytes) = unpacked.get("transcript.jsonl") {
        let rewritten = rewrite_jsonl_session_and_cwd(
            jsonl_bytes,
            source_cid,
            target_cid,
            source_cwd,
            Some(&target_cwd_str),
        );
        let dst = proj_dir.join(format!("{target_cid}.jsonl"));
        safe_write_contained_file(target_claude_dir, &dst, &rewritten)?;
    }

    let companion_root = proj_dir.join(target_cid);
    for (logical, bytes) in unpacked {
        if let Some(rel) = logical.strip_prefix("subagents/") {
            let clean_rel = validate_logical_path(rel)?;
            let dst = companion_root.join(&clean_rel);
            let data = if clean_rel.ends_with(".jsonl") {
                rewrite_jsonl_session_and_cwd(
                    bytes,
                    source_cid,
                    target_cid,
                    source_cwd,
                    Some(&target_cwd_str),
                )
            } else {
                bytes.clone()
            };
            safe_write_contained_file(target_claude_dir, &dst, &data)?;
        } else if let Some(todo_name) = logical.strip_prefix("todos/") {
            let clean_name = validate_logical_path(todo_name)?;
            let remapped_name = match source_cid.filter(|s| !s.is_empty() && *s != target_cid) {
                Some(src_id) => clean_name.replace(src_id, target_cid),
                None => clean_name,
            };
            let clean_remapped = validate_logical_path(&remapped_name)?;
            let dst = target_claude_dir.join("todos").join(&clean_remapped);
            safe_write_contained_file(target_claude_dir, &dst, bytes)?;
        }
    }

    Ok(())
}

fn find_codex_rollout_files_for_cid(sessions_dir: &Path, cid: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    fn walk(dir: &Path, cid: &str, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                walk(&p, cid, out);
            } else if meta.is_file() && p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if stem == cid || stem.ends_with(&format!("-{cid}")) || stem.contains(cid) {
                    out.push(p);
                } else if let Ok(raw) = std::fs::read_to_string(&p) {
                    if let Some(first_line) = raw.lines().next() {
                        if first_line.contains(cid) {
                            out.push(p);
                        }
                    }
                }
            }
        }
    }
    if sessions_dir.is_dir() {
        walk(sessions_dir, cid, &mut out);
    }
    out
}

/// Capture Codex rollout JSONL file(s) matching `cid` under `<codex_dir>/sessions/`.
pub fn capture_codex_runtime_files(
    codex_dir: &Path,
    cid: &str,
) -> Result<Vec<CapsuleCapturedFile>, String> {
    validate_conversation_id(cid)?;
    let mut files = Vec::new();
    let sessions_dir = codex_dir.join("sessions");
    for p in find_codex_rollout_files_for_cid(&sessions_dir, cid) {
        let Ok(rel) = p.strip_prefix(&sessions_dir) else {
            continue;
        };
        let rel_norm = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("/");
        let logical = format!("sessions/{rel_norm}");
        if is_forbidden_capsule_path(&logical) {
            continue;
        }
        let bytes = std::fs::read(&p)
            .map_err(|e| format!("read Codex rollout {}: {e}", p.display()))?;
        let bytes = redact_captured_file_bytes(AgentCapsuleFileKind::TranscriptJsonl, bytes);
        files.push(CapsuleCapturedFile {
            logical_path: logical,
            kind: AgentCapsuleFileKind::TranscriptJsonl,
            bytes,
        });
    }
    Ok(files)
}

/// Materialize Codex rollout JSONL files into `<target_codex_dir>/sessions/`.
pub fn materialize_codex_runtime_files(
    target_codex_dir: &Path,
    unpacked: &BTreeMap<String, Vec<u8>>,
    source_cid: Option<&str>,
    target_cid: &str,
    source_cwd: Option<&str>,
    target_cwd: Option<&str>,
) -> Result<(), String> {
    validate_conversation_id(target_cid)?;
    if let Some(src) = source_cid {
        validate_conversation_id(src)?;
    }

    let sessions_root = target_codex_dir.join("sessions");
    for (logical, bytes) in unpacked {
        if let Some(rel) = logical.strip_prefix("sessions/") {
            let clean_rel = validate_logical_path(rel)?;
            let remapped_rel = match source_cid.filter(|s| !s.is_empty() && *s != target_cid) {
                Some(src_id) => clean_rel.replace(src_id, target_cid),
                None => clean_rel,
            };
            let clean_remapped = validate_logical_path(&remapped_rel)?;
            let dst = sessions_root.join(&clean_remapped);
            let rewritten = rewrite_jsonl_session_and_cwd(
                bytes,
                source_cid,
                target_cid,
                source_cwd,
                target_cwd,
            );
            safe_write_contained_file(target_codex_dir, &dst, &rewritten)?;
        }
    }
    Ok(())
}

// ============================================================================
// Resolve Agent Profile Directories & Capture / Restore Orchestration
// ============================================================================

fn resolve_agent_effective_cwd(state: &AppState, spec: &AgentSessionSpec) -> Option<PathBuf> {
    if let Some(wt) = spec.worktree_path.as_deref().filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(wt));
    }
    if let Ok(ent) = state.store.get_entity(&spec.entity_id) {
        if let Some(ws) = ent
            .attributes
            .get("workspace_seed")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(PathBuf::from(ws));
        }
    }
    if let Some(pid) = spec.project_id.as_deref() {
        if let Ok(proj) = state.store.get_project(pid) {
            if let Some(ws) = proj.workspace_seed.as_deref().filter(|s| !s.trim().is_empty()) {
                return Some(PathBuf::from(ws));
            }
        }
    }
    Some(state.config.workspaces_dir.clone())
}

fn resolve_runtime_profile_dirs(
    state: &AppState,
    runtime: &AgentRuntime,
    integration_id: Option<&str>,
) -> BTreeMap<String, String> {
    if let Ok((_, env_map)) = state
        .integrations
        .resolve_local_exec_env(runtime, integration_id)
    {
        return env_map;
    }
    let mut fallback = BTreeMap::new();
    if let Ok(home) = std::env::var("HOME") {
        fallback.insert("HOME".into(), home.clone());
        fallback.insert("CLAUDE_CONFIG_DIR".into(), format!("{home}/.claude"));
        fallback.insert("CODEX_HOME".into(), format!("{home}/.codex"));
    }
    fallback
}

/// Capture a live or stopped local agent session into a versioned `AgentCapsule`, persist it in
/// SQLite (`agent_capsules`), emit an SSE event, and optionally replicate to external storage.
pub async fn capture_agent_capsule(
    state: &AppState,
    agent_id: &str,
    req: CreateAgentCapsuleRequest,
) -> Result<(AgentCapsuleManifest, Vec<u8>), String> {
    let spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| format!("agent session not found: {e}"))?;
    let source_cwd = resolve_agent_effective_cwd(state, &spec);
    let env_map = resolve_runtime_profile_dirs(state, &spec.runtime, spec.integration_id.as_deref());

    let cid = spec
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let runtime_clone = spec.runtime.clone();
    let cid_clone = cid.clone();
    let source_cwd_clone = source_cwd.clone();
    let env_clone = env_map.clone();

    let (captured_files, runtime_cli_version) = tokio::task::spawn_blocking(move || {
        let cli_ver = detect_runtime_cli_version(&runtime_clone);
        let files = match (&runtime_clone, cid_clone.as_deref()) {
            (AgentRuntime::Agy, Some(cid)) => {
                let home = env_clone
                    .get("HOME")
                    .map(PathBuf::from)
                    .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                    .ok_or_else(|| "cannot resolve HOME for AGY capsule capture".to_string())?;
                let agy_root = home.join(".gemini").join("antigravity-cli");
                let mut f = capture_agy_runtime_files(&agy_root, cid)?;
                if f.is_empty() {
                    if let Some(host_home) = std::env::var_os("HOME").map(PathBuf::from) {
                        let host_agy = host_home.join(".gemini").join("antigravity-cli");
                        if host_agy != agy_root {
                            f = capture_agy_runtime_files(&host_agy, cid)?;
                        }
                    }
                }
                f
            }
            (AgentRuntime::Claude, Some(cid)) => {
                let claude_dir = env_clone
                    .get("CLAUDE_CONFIG_DIR")
                    .map(PathBuf::from)
                    .or_else(|| env_clone.get("HOME").map(|h| PathBuf::from(h).join(".claude")))
                    .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))
                    .ok_or_else(|| "cannot resolve CLAUDE_CONFIG_DIR for Claude capsule capture".to_string())?;
                let mut f = capture_claude_runtime_files(&claude_dir, cid, source_cwd_clone.as_deref())?;
                if f.is_empty() {
                    if let Some(host_home) = std::env::var_os("HOME").map(PathBuf::from) {
                        let host_claude = host_home.join(".claude");
                        if host_claude != claude_dir {
                            f = capture_claude_runtime_files(
                                &host_claude,
                                cid,
                                source_cwd_clone.as_deref(),
                            )?;
                        }
                    }
                }
                f
            }
            (AgentRuntime::Codex, Some(cid)) => {
                let codex_dir = env_clone
                    .get("CODEX_HOME")
                    .map(PathBuf::from)
                    .or_else(|| env_clone.get("HOME").map(|h| PathBuf::from(h).join(".codex")))
                    .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))
                    .ok_or_else(|| "cannot resolve CODEX_HOME for Codex capsule capture".to_string())?;
                let mut f = capture_codex_runtime_files(&codex_dir, cid)?;
                if f.is_empty() {
                    if let Some(host_home) = std::env::var_os("HOME").map(PathBuf::from) {
                        let host_codex = host_home.join(".codex");
                        if host_codex != codex_dir {
                            f = capture_codex_runtime_files(&host_codex, cid)?;
                        }
                    }
                }
                f
            }
            _ => Vec::new(),
        };
        Ok::<(Vec<CapsuleCapturedFile>, Option<String>), String>((files, cli_ver))
    })
    .await
    .map_err(|e| format!("capsule capture task panicked: {e}"))??;

    let (payload_blob, payload_sha256, uncompressed_bytes, file_entries) =
        pack_capsule_payload(captured_files)?;

    let (adapter_id, adapter_version) = adapter_for_runtime(&spec.runtime);
    let security_profile =
        AgentSecurityProfile::from_agent_flags(spec.yolo, spec.permission_mode.as_deref());
    let local_infra_id = get_or_create_local_machine_infra_id(state);
    let capsule_id = format!("cap_{}", Uuid::now_v7().simple());
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "{} @ {}",
                spec.name,
                Utc::now().format("%Y-%m-%d %H:%M UTC")
            )
        });

    let kind = if req.pool_id.is_some() {
        AgentCapsuleKind::SubagentPool
    } else {
        AgentCapsuleKind::Agent
    };

    let mut manifest = AgentCapsuleManifest {
        capsule_id: capsule_id.clone(),
        kind,
        pool_id: req.pool_id.clone(),
        label,
        notes: req.notes.clone(),
        handoff_notes: req.handoff_notes.clone(),
        last_worked_on: req.last_worked_on.clone(),
        tags: req.tags.clone(),
        created_at: Utc::now(),
        harness: AgentCapsuleHarnessInfo {
            harness_name: "metrodeck".into(),
            harness_version: env!("CARGO_PKG_VERSION").into(),
            schema_version: AGENT_CAPSULE_SCHEMA_VERSION,
            adapter_id: adapter_id.into(),
            adapter_version,
            runtime: spec.runtime.clone(),
            runtime_cli_version,
            source_os: std::env::consts::OS.into(),
            source_arch: std::env::consts::ARCH.into(),
            source_host_id: Some(local_infra_id),
        },
        session: AgentCapsuleSessionMeta {
            source_agent_id: Some(spec.entity_id.clone()),
            name: spec.name.clone(),
            role: spec.role.clone(),
            runtime: spec.runtime.clone(),
            transport: spec.transport,
            security_profile,
            yolo: spec.yolo,
            permission_mode: spec.permission_mode.clone(),
            model: spec.model.clone(),
            effort: spec.effort.clone(),
            conversation_id: cid,
            project_id: spec.project_id.clone(),
            source_cwd: source_cwd.map(|p| p.to_string_lossy().into_owned()),
            worktree_mode: spec.worktree_mode,
            worktree_branch: spec.worktree_branch.clone(),
            mcp_ids: spec.mcp_ids.clone(),
            integration_id: spec.integration_id.clone(),
            execution_target: spec.execution_target,
            execution_distro: spec.execution_distro.clone(),
        },
        files: file_entries,
        payload_sha256,
        uncompressed_bytes,
        compressed_bytes: payload_blob.len() as u64,
        replication: CapsuleReplicationState {
            backend: "local".into(),
            status: "local_only".into(),
            remote_ref: None,
            replicated_at: None,
            last_error: None,
        },
    };

    state
        .store
        .save_agent_capsule(&manifest, &payload_blob)
        .map_err(|e| format!("save agent capsule to SQLite: {e}"))?;

    let rep_cfg = get_capsule_replication_config(state);
    if req.replicate || rep_cfg.auto_replicate_on_save {
        match replicate_capsule_to_external_storage(state, &capsule_id).await {
            Ok(updated) => manifest = updated,
            Err(e) => {
                tracing::warn!(capsule_id = %capsule_id, error = %e, "capsule auto-replication failed");
                let err_state = CapsuleReplicationState {
                    backend: active_capsule_replication_backend_name(state),
                    status: "error".into(),
                    remote_ref: None,
                    replicated_at: None,
                    last_error: Some(e),
                };
                if let Ok(updated) = state
                    .store
                    .update_agent_capsule_replication(&capsule_id, &err_state)
                {
                    manifest = updated;
                }
            }
        }
    }

    let _ = state.store.append_event(
        "agent_capsule.created",
        Some(spec.entity_id.clone()),
        spec.project_id.clone(),
        serde_json::to_value(AgentCapsuleSummary::from(&manifest)).unwrap_or(Value::Null),
    );

    Ok((manifest, payload_blob))
}

/// Restore a saved capsule from SQLite into a runnable local `AgentSessionSpec`, materializing
/// its runtime state files with full integrity verification and cross-machine CWD/UUID remapping.
pub async fn restore_agent_capsule(
    state: &AppState,
    capsule_id: &str,
    req: RestoreAgentCapsuleRequest,
) -> Result<(AgentSessionSpec, CapsuleCompatibilityReport), String> {
    validate_capsule_id(capsule_id)?;
    let (manifest, payload_blob) = state
        .store
        .get_agent_capsule_with_blob(capsule_id)
        .map_err(|e| format!("capsule not found: {e}"))?;

    if matches!(manifest.session.runtime, AgentRuntime::Custom(_))
        || matches!(manifest.harness.runtime, AgentRuntime::Custom(_))
    {
        return Err(
            "refusing to restore capsule with custom arbitrary-command runtime".into(),
        );
    }
    if let Some(ref cid) = manifest.session.conversation_id {
        validate_conversation_id(cid)?;
    }

    let compat = check_capsule_compatibility(&manifest);
    if compat.level == CapsuleCompatibilityLevel::Incompatible {
        return Err(format!(
            "capsule is incompatible with this MetroDeck harness: {}",
            compat.reasons.join("; ")
        ));
    }

    let unpacked = unpack_and_verify_capsule_payload(&manifest, &payload_blob)?;

    let target_project_id = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| manifest.session.project_id.clone());

    let target_cwd: PathBuf = if let Some(cwd) = req
        .target_cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let validated = crate::routes::api::validate_workspace_seed(state, cwd)?;
        PathBuf::from(validated)
    } else if let Some(pid) = target_project_id.as_deref() {
        state
            .store
            .get_project(pid)
            .ok()
            .and_then(|p| p.workspace_seed)
            .filter(|s| !s.trim().is_empty())
            .and_then(|ws| crate::routes::api::validate_workspace_seed(state, &ws).ok())
            .map(PathBuf::from)
            .unwrap_or_else(|| state.config.workspaces_dir.clone())
    } else if let Some(src_cwd) = manifest
        .session
        .source_cwd
        .as_deref()
        .filter(|s| {
            crate::routes::api::validate_workspace_seed(state, s).is_ok()
                && Path::new(s).is_dir()
        })
    {
        PathBuf::from(src_cwd)
    } else {
        state.config.workspaces_dir.clone()
    };

    let target_integration_id = req
        .integration_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| manifest.session.integration_id.clone());

    let env_map = resolve_runtime_profile_dirs(
        state,
        &manifest.session.runtime,
        target_integration_id.as_deref(),
    );

    let source_cid = manifest.session.conversation_id.clone();
    let target_cid: Option<String> = if !unpacked.is_empty() || source_cid.is_some() {
        if req.preserve_conversation_id {
            source_cid.clone().or_else(|| Some(Uuid::new_v4().to_string()))
        } else {
            Some(Uuid::new_v4().to_string())
        }
    } else {
        None
    };

    if let Some(ref cid) = target_cid {
        validate_conversation_id(cid)?;
        let runtime_clone = manifest.session.runtime.clone();
        let source_cid_clone = source_cid.clone();
        let target_cid_clone = cid.clone();
        let source_cwd_clone = manifest.session.source_cwd.clone();
        let target_cwd_clone = target_cwd.clone();
        let env_clone = env_map.clone();

        tokio::task::spawn_blocking(move || match runtime_clone {
            AgentRuntime::Agy => {
                let home = env_clone
                    .get("HOME")
                    .map(PathBuf::from)
                    .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                    .ok_or_else(|| "cannot resolve HOME for AGY restore".to_string())?;
                let agy_root = home.join(".gemini").join("antigravity-cli");
                materialize_agy_runtime_files(
                    &agy_root,
                    &unpacked,
                    source_cid_clone.as_deref(),
                    &target_cid_clone,
                )
            }
            AgentRuntime::Claude => {
                let claude_dir = env_clone
                    .get("CLAUDE_CONFIG_DIR")
                    .map(PathBuf::from)
                    .or_else(|| env_clone.get("HOME").map(|h| PathBuf::from(h).join(".claude")))
                    .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))
                    .ok_or_else(|| "cannot resolve CLAUDE_CONFIG_DIR for Claude restore".to_string())?;
                materialize_claude_runtime_files(
                    &claude_dir,
                    &unpacked,
                    source_cid_clone.as_deref(),
                    &target_cid_clone,
                    source_cwd_clone.as_deref(),
                    &target_cwd_clone,
                )
            }
            AgentRuntime::Codex => {
                let codex_dir = env_clone
                    .get("CODEX_HOME")
                    .map(PathBuf::from)
                    .or_else(|| env_clone.get("HOME").map(|h| PathBuf::from(h).join(".codex")))
                    .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))
                    .ok_or_else(|| "cannot resolve CODEX_HOME for Codex restore".to_string())?;
                let target_cwd_str = target_cwd_clone.to_string_lossy().into_owned();
                materialize_codex_runtime_files(
                    &codex_dir,
                    &unpacked,
                    source_cid_clone.as_deref(),
                    &target_cid_clone,
                    source_cwd_clone.as_deref(),
                    Some(&target_cwd_str),
                )
            }
            AgentRuntime::Custom(_) => Ok(()),
        })
        .await
        .map_err(|e| format!("capsule restore task panicked: {e}"))??;
    }

    let base_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| manifest.session.name.clone());
    let display_name = crate::engine::unique_session_name_for_project(
        state,
        target_project_id.as_deref(),
        &base_name,
    );
    let new_entity_id = metrodeck_protocol::unique_id(&display_name, "agent");
    let new_sandbox_id = metrodeck_protocol::unique_id(&format!("{display_name}-sbx"), "sbx");
    let local_infra_id = get_or_create_local_machine_infra_id(state);

    let (yolo, permission_mode) = if let Some(sec_override) = req.override_security_profile {
        sec_override.to_agent_flags(&manifest.session.runtime)
    } else {
        // Fail-closed: never blindly re-enable YOLO / bypassPermissions from a capsule manifest
        // unless the operator explicitly passed `override_security_profile`.
        let safe_profile = match manifest.session.security_profile {
            AgentSecurityProfile::Isolated => AgentSecurityProfile::Isolated,
            AgentSecurityProfile::Guarded | AgentSecurityProfile::Spicy => {
                AgentSecurityProfile::Guarded
            }
        };
        safe_profile.to_agent_flags(&manifest.session.runtime)
    };
    let restored_role = {
        let trimmed = manifest.session.role.trim();
        if trimmed.is_empty() || is_privileged_role(trimmed) {
            "worker".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let transport = req.override_transport.unwrap_or(manifest.session.transport);
    let model = req
        .override_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| manifest.session.model.clone());

    let mut labels = BTreeMap::from([
        ("role".into(), restored_role.clone()),
        ("runtime".into(), manifest.session.runtime.default_command().into()),
        ("host_id".into(), local_infra_id.clone()),
        ("restored_from_capsule".into(), manifest.capsule_id.clone()),
    ]);
    if let Some(ref int_id) = target_integration_id {
        labels.insert("integration_id".into(), int_id.clone());
    }
    if let Some(ref pool_id) = manifest.pool_id {
        labels.insert("subagent_pool_id".into(), pool_id.clone());
    }

    let _ = state.store.upsert_entity(UpsertEntityRequest {
        id: Some(new_entity_id.clone()),
        kind: EntityKind::Agent,
        name: display_name.clone(),
        status: EntityStatus::Idle,
        parent_id: target_project_id.clone(),
        labels,
        attributes: json!({
            "sandbox_id": new_sandbox_id,
            "workspace_seed": target_cwd.to_string_lossy(),
            "integration_id": target_integration_id,
            "restored_from_capsule": manifest.capsule_id,
            "capsule_harness_version": manifest.harness.harness_version,
            "pool_id": manifest.pool_id,
        }),
    });

    let spec = AgentSessionSpec {
        entity_id: new_entity_id.clone(),
        name: display_name,
        runtime: manifest.session.runtime.clone(),
        transport,
        role: restored_role,
        host_id: local_infra_id.clone(),
        infra_id: Some(local_infra_id),
        environment_id: None,
        sandbox_id: new_sandbox_id,
        lockai_session_id: None,
        conversation_id: target_cid,
        project_id: target_project_id.clone(),
        integration_id: target_integration_id,
        mcp_ids: manifest.session.mcp_ids.clone(),
        clawtree_session: Some(new_entity_id.clone()),
        worktree_mode: WorktreeMode::Shared,
        worktree_path: Some(target_cwd.to_string_lossy().into_owned()),
        worktree_branch: None,
        shared_worktree_agent_id: None,
        execution_target: manifest.session.execution_target,
        execution_distro: manifest.session.execution_distro.clone(),
        model,
        effort: manifest.session.effort.clone(),
        yolo,
        permission_mode,
        active_goal: None,
        status: EntityStatus::Idle,
        created_at: Some(Utc::now()),
        updated_at: Utc::now(),
    };

    state
        .store
        .upsert_agent_session(spec.clone())
        .map_err(|e| format!("persist restored agent session: {e}"))?;

    let _ = state.store.append_event(
        "agent.spawned",
        Some(new_entity_id.clone()),
        target_project_id.clone(),
        serde_json::to_value(&spec).unwrap_or(Value::Null),
    );
    let _ = state.store.append_event(
        "agent_capsule.restored",
        Some(new_entity_id.clone()),
        target_project_id,
        json!({
            "capsule_id": manifest.capsule_id,
            "agent_id": new_entity_id,
            "compatibility": compat,
        }),
    );

    if req.start_immediately {
        let state_bg = state.clone();
        let agent_id_bg = spec.entity_id.clone();
        tokio::spawn(async move {
            let _ = crate::tmux::ensure_tmux_session(&state_bg, &agent_id_bg).await;
        });
    }

    Ok((spec, compat))
}

// ============================================================================
// External DB & Cloud Storage Sync Replication (Professional / Team + Homelab)
// ============================================================================

pub fn get_capsule_replication_config(state: &AppState) -> CapsuleReplicationConfig {
    state
        .store
        .get_system_setting::<CapsuleReplicationConfig>(CAPSULE_REPLICATION_CONFIG_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub fn save_capsule_replication_config(
    state: &AppState,
    cfg: &CapsuleReplicationConfig,
) -> Result<(), String> {
    state
        .store
        .set_system_setting(CAPSULE_REPLICATION_CONFIG_KEY, cfg)
        .map_err(|e| e.to_string())
}

fn active_capsule_replication_backend_name(state: &AppState) -> String {
    let rep_cfg = get_capsule_replication_config(state);
    if let Some(ov) = rep_cfg
        .provider_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "storage_backend")
    {
        return ov.to_string();
    }
    if rep_cfg
        .external_endpoint_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
        || std::env::var("METRODECK_CAPSULE_EXTERNAL_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .is_some()
    {
        return "external_http".into();
    }
    let storage = get_storage_config(state);
    match storage.backend {
        StorageBackendKind::Local => "local".into(),
        StorageBackendKind::ReplicatedDir => "replicated_dir".into(),
        StorageBackendKind::PrivateGit => "private_git".into(),
        StorageBackendKind::GoogleDrive => "google_drive".into(),
        StorageBackendKind::CloudVault => storage
            .cloud_provider
            .unwrap_or_else(|| "cloud_vault".into()),
        StorageBackendKind::HomelabPeer => "homelab_peer".into(),
        StorageBackendKind::ExternalDb => "external_db".into(),
    }
}

fn write_capsule_to_dir(
    dir: &Path,
    manifest: &AgentCapsuleManifest,
    mdk_bytes: &[u8],
) -> Result<PathBuf, String> {
    let cap_dir = dir.join("capsules");
    std::fs::create_dir_all(&cap_dir)
        .map_err(|e| format!("mkdir capsules dir {}: {e}", cap_dir.display()))?;
    let fname = format!("{}.mdk-agent", sanitize_id_segment(&manifest.capsule_id));
    let dst = cap_dir.join(&fname);
    crate::net_security::write_secret_file_atomic(&dst, mdk_bytes)
        .map_err(|e| format!("write capsule file {}: {e}", dst.display()))?;
    let meta_path = cap_dir.join(format!(
        "{}.manifest.json",
        sanitize_id_segment(&manifest.capsule_id)
    ));
    let manifest_pretty = serde_json::to_string_pretty(manifest).map_err(|e| e.to_string())?;
    scan_for_secrets(&manifest_pretty)?;
    std::fs::write(&meta_path, manifest_pretty)
        .map_err(|e| format!("write capsule manifest sidecar: {e}"))?;
    Ok(dst)
}

fn import_capsules_from_dir(state: &AppState, dir: &Path) -> Result<usize, String> {
    let cap_dir = dir.join("capsules");
    if !cap_dir.is_dir() {
        return Ok(0);
    }
    let mut imported = 0usize;
    let rd = std::fs::read_dir(&cap_dir).map_err(|e| e.to_string())?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("mdk-agent") {
            continue;
        }
        let Ok(raw) = std::fs::read(&p) else {
            continue;
        };
        let Ok((mut manifest, blob)) = decode_mdk_agent_file(&raw) else {
            continue;
        };
        if state
            .store
            .get_agent_capsule_manifest(&manifest.capsule_id)
            .is_ok()
        {
            continue;
        }
        manifest.replication = CapsuleReplicationState {
            backend: "replicated_dir".into(),
            status: "replicated".into(),
            remote_ref: Some(p.to_string_lossy().into_owned()),
            replicated_at: Some(Utc::now()),
            last_error: None,
        };
        if matches!(state.store.insert_agent_capsule_if_absent(&manifest, &blob), Ok(true)) {
            imported += 1;
        }
    }
    Ok(imported)
}

async fn push_capsule_to_google_drive(
    state: &AppState,
    capsule_id: &str,
    mdk_bytes: &[u8],
) -> Result<String, String> {
    let mut access_token = crate::account_sync::load_fresh_google_drive_token(state, false)
        .await
        .ok_or_else(|| "Google Drive token unavailable; sign in with Google first".to_string())?;
    let client = crate::net_security::build_remote_http_client(Duration::from_secs(60))?;
    let file_name = format!(
        "{GOOGLE_DRIVE_CAPSULE_PREFIX}{}.mdk-agent",
        sanitize_id_segment(capsule_id)
    );
    let list_url = format!(
        "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27{file_name}%27&fields=files(id,name)"
    );
    let list_resp = drive_get_with_refresh(state, &client, &list_url, &mut access_token)
        .await
        .map_err(|e| format!("Google Drive list capsule failed: {e}"))?;
    let existing_id = if list_resp.status().is_success() {
        let bytes = crate::net_security::read_bounded_response_bytes(list_resp, 256 * 1024).await?;
        serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("files")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|f| f.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
    } else {
        None
    };

    if let Some(fid) = existing_id {
        let upload_url = format!(
            "https://www.googleapis.com/upload/drive/v3/files/{fid}?uploadType=media"
        );
        let resp = client
            .patch(&upload_url)
            .bearer_auth(&access_token)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(mdk_bytes.to_vec())
            .send()
            .await
            .map_err(|e| format!("Google Drive capsule update failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Google Drive capsule update returned HTTP {}", resp.status()));
        }
        return Ok(format!("gdrive:{fid}"));
    }

    let boundary = format!("mdt_cap_{}", Uuid::new_v4().simple());
    let metadata = json!({
        "name": file_name,
        "parents": ["appDataFolder"]
    });
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n").as_bytes());
    body.extend_from_slice(metadata.to_string().as_bytes());
    body.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
    body.extend_from_slice(mdk_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let resp = client
        .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id")
        .bearer_auth(&access_token)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/related; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Google Drive capsule upload failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Google Drive capsule upload returned HTTP {}",
            resp.status()
        ));
    }
    let resp_bytes = crate::net_security::read_bounded_response_bytes(resp, 64 * 1024).await?;
    let fid = serde_json::from_slice::<Value>(&resp_bytes)
        .ok()
        .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| file_name);
    Ok(format!("gdrive:{fid}"))
}

async fn pull_capsules_from_google_drive(state: &AppState) -> Result<usize, String> {
    let mut access_token = crate::account_sync::load_fresh_google_drive_token(state, false)
        .await
        .ok_or_else(|| "Google Drive token unavailable".to_string())?;
    let client = crate::net_security::build_remote_http_client(Duration::from_secs(60))?;
    let list_url = format!(
        "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%20contains%20%27{GOOGLE_DRIVE_CAPSULE_PREFIX}%27&fields=files(id,name)"
    );
    let resp = drive_get_with_refresh(state, &client, &list_url, &mut access_token)
        .await
        .map_err(|e| format!("Google Drive list capsules failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Google Drive list capsules returned HTTP {}", resp.status()));
    }
    let bytes = crate::net_security::read_bounded_response_bytes(resp, 512 * 1024).await?;
    let listing: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let files = listing
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut imported = 0usize;
    for f in files {
        let Some(fid) = f.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = f.get("name").and_then(Value::as_str) else {
            continue;
        };
        let cap_id = name
            .strip_prefix(GOOGLE_DRIVE_CAPSULE_PREFIX)
            .and_then(|s| s.strip_suffix(".mdk-agent"))
            .unwrap_or("");
        if !cap_id.is_empty() && state.store.get_agent_capsule_manifest(cap_id).is_ok() {
            continue;
        }
        let dl_url = format!("https://www.googleapis.com/drive/v3/files/{fid}?alt=media");
        let Ok(dl_resp) = drive_get_with_refresh(state, &client, &dl_url, &mut access_token).await
        else {
            continue;
        };
        if !dl_resp.status().is_success() {
            continue;
        }
        let Ok(raw) = crate::net_security::read_bounded_response_bytes(
            dl_resp,
            MAX_COMPRESSED_CAPSULE_BYTES as usize,
        )
        .await
        else {
            continue;
        };
        if let Ok((mut manifest, blob)) = decode_mdk_agent_file(&raw) {
            manifest.replication = CapsuleReplicationState {
                backend: "google_drive".into(),
                status: "replicated".into(),
                remote_ref: Some(format!("gdrive:{fid}")),
                replicated_at: Some(Utc::now()),
                last_error: None,
            };
            if matches!(state.store.insert_agent_capsule_if_absent(&manifest, &blob), Ok(true)) {
                imported += 1;
            }
        }
    }
    Ok(imported)
}

async fn push_capsule_to_external_http(
    state: &AppState,
    endpoint_url: &str,
    manifest: &AgentCapsuleManifest,
    mdk_bytes: &[u8],
) -> Result<String, String> {
    let base = endpoint_url.trim().trim_end_matches('/');
    if !base.starts_with("https://") {
        return Err(
            "external capsule endpoint must use https:// (plaintext http:// is not permitted)"
                .into(),
        );
    }
    let client = crate::net_security::build_remote_http_client(Duration::from_secs(60))?;
    let url = format!("{base}/capsules/{}", sanitize_id_segment(&manifest.capsule_id));
    let mut req = client.put(&url).json(&json!({
        "capsule_id": manifest.capsule_id,
        "manifest": manifest,
        "mdk_agent_base64": BASE64_STD.encode(mdk_bytes),
    }));
    let token_path = crate::infra_registry::vault_root_dir(state).join(CAPSULE_EXTERNAL_TOKEN_VAULT_FILE);
    if let Ok(tok) = std::fs::read_to_string(&token_path) {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            req = req.bearer_auth(trimmed);
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("external capsule push failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "external capsule endpoint returned HTTP {}",
            resp.status()
        ));
    }
    Ok(url)
}

/// Replicate a single saved capsule from local SQLite into the configured external database /
/// cloud storage sync backend (`ReplicatedDir`, `PrivateGit`, `GoogleDrive`, `HomelabPeer`,
/// `ExternalDb`, or configured `external_http` endpoint).
pub async fn replicate_capsule_to_external_storage(
    state: &AppState,
    capsule_id: &str,
) -> Result<AgentCapsuleManifest, String> {
    validate_capsule_id(capsule_id)?;
    let (manifest, blob) = state
        .store
        .get_agent_capsule_with_blob(capsule_id)
        .map_err(|e| format!("capsule not found: {e}"))?;
    let mdk_bytes = encode_mdk_agent_file(&manifest, &blob)?;

    let rep_cfg = get_capsule_replication_config(state);
    let storage = get_storage_config(state);
    let backend = active_capsule_replication_backend_name(state);

    let external_url = rep_cfg
        .external_endpoint_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("METRODECK_CAPSULE_EXTERNAL_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });

    let remote_ref = if backend == "external_http" {
        let url = external_url
            .ok_or_else(|| "external_endpoint_url is required for external_http replication".to_string())?;
        push_capsule_to_external_http(state, &url, &manifest, &mdk_bytes).await?
    } else {
        match storage.backend {
            StorageBackendKind::ReplicatedDir => {
                let target = storage
                    .replicated_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "replicated_dir is not configured".to_string())?;
                let dst = write_capsule_to_dir(Path::new(target), &manifest, &mdk_bytes)?;
                dst.to_string_lossy().into_owned()
            }
            StorageBackendKind::PrivateGit | StorageBackendKind::ExternalDb => {
                let dir = default_portable_dir(state);
                let dst = write_capsule_to_dir(&dir, &manifest, &mdk_bytes)?;
                if let Some(url) = external_url {
                    let _ = push_capsule_to_external_http(state, &url, &manifest, &mdk_bytes).await?;
                }
                dst.to_string_lossy().into_owned()
            }
            StorageBackendKind::GoogleDrive | StorageBackendKind::CloudVault => {
                push_capsule_to_google_drive(state, capsule_id, &mdk_bytes).await?
            }
            StorageBackendKind::HomelabPeer => {
                let peers = crate::peer_federation::discover_peer_daemons(state).await;
                let peer = peers
                    .first()
                    .ok_or_else(|| "no online HomelabPeer daemon found for capsule replication".to_string())?;
                let import_body = json!({ "mdk_agent_base64": BASE64_STD.encode(&mdk_bytes) });
                let _ = crate::peer_federation::proxy_peer_post_with_timeout(
                    state,
                    peer,
                    "/api/v1/capsules/import",
                    Some(&import_body),
                    Duration::from_secs(60),
                )
                .await?;
                format!("peer:{}:{}", peer.infra_id, manifest.capsule_id)
            }
            StorageBackendKind::Local => {
                let dir = default_portable_dir(state);
                let dst = write_capsule_to_dir(&dir, &manifest, &mdk_bytes)?;
                dst.to_string_lossy().into_owned()
            }
        }
    };

    let rep_state = CapsuleReplicationState {
        backend,
        status: "replicated".into(),
        remote_ref: Some(remote_ref),
        replicated_at: Some(Utc::now()),
        last_error: None,
    };
    let updated = state
        .store
        .update_agent_capsule_replication(capsule_id, &rep_state)
        .map_err(|e| e.to_string())?;
    let _ = state.store.append_event(
        "agent_capsule.replicated",
        updated.session.source_agent_id.clone(),
        updated.session.project_id.clone(),
        serde_json::to_value(AgentCapsuleSummary::from(&updated)).unwrap_or(Value::Null),
    );
    Ok(updated)
}

/// Bidirectionally sync saved capsules (push un-replicated local capsules + pull missing remote
/// capsules) with the configured external DB / cloud storage backend.
pub async fn sync_capsules_with_external_storage(state: &AppState) -> Result<Value, String> {
    let storage = get_storage_config(state);
    let backend = active_capsule_replication_backend_name(state);

    let local_caps = state
        .store
        .list_agent_capsules(None, None, None, 200)
        .map_err(|e| e.to_string())?;

    let mut pushed = 0usize;
    let mut push_errors: Vec<String> = Vec::new();
    for cap in &local_caps {
        if cap.replication.status != "replicated" || cap.replication.backend != backend {
            match replicate_capsule_to_external_storage(state, &cap.capsule_id).await {
                Ok(_) => pushed += 1,
                Err(e) => push_errors.push(format!("{}: {e}", cap.capsule_id)),
            }
        }
    }

    let pulled = match storage.backend {
        StorageBackendKind::ReplicatedDir => {
            if let Some(dir) = storage.replicated_dir.as_deref().filter(|s| !s.trim().is_empty()) {
                import_capsules_from_dir(state, Path::new(dir))?
            } else {
                0
            }
        }
        StorageBackendKind::PrivateGit | StorageBackendKind::ExternalDb | StorageBackendKind::Local => {
            let dir = default_portable_dir(state);
            import_capsules_from_dir(state, &dir)?
        }
        StorageBackendKind::GoogleDrive | StorageBackendKind::CloudVault => {
            pull_capsules_from_google_drive(state).await.unwrap_or(0)
        }
        StorageBackendKind::HomelabPeer => 0,
    };

    Ok(json!({
        "ok": true,
        "backend": backend,
        "pushed": pushed,
        "pulled": pulled,
        "errors": push_errors,
    }))
}

// ============================================================================
// 1-Click Cross-Machine Transfer
// ============================================================================

/// 1-click transfer of a running or stopped agent session to another MetroDeck machine:
/// capture versioned capsule → push `.mdk-agent` to target machine → materialize & resume on target.
pub async fn transfer_agent_to_machine(
    state: &AppState,
    agent_id: &str,
    req: TransferAgentRequest,
) -> Result<Value, String> {
    let local_infra_id = get_or_create_local_machine_infra_id(state);
    let target_infra_id = req.target_infra_id.trim();
    if target_infra_id.is_empty() {
        return Err("target_infra_id is required".into());
    }

    // 1. Capture capsule from local or remote source machine
    let (manifest, mdk_bytes, source_peer) = if let Some(src_peer) =
        crate::peer_federation::resolve_remote_agent_peer(state, agent_id).await
    {
        let cap_body = json!({
            "label": format!("Transfer to {target_infra_id}"),
            "notes": req.notes,
            "replicate": req.replicate,
        });
        let cap_res = crate::peer_federation::proxy_peer_post_with_timeout(
            state,
            &src_peer,
            &format!("/api/v1/agents/{agent_id}/capsules"),
            Some(&cap_body),
            Duration::from_secs(60),
        )
        .await?;
        let cid = cap_res
            .pointer("/capsule/capsule_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "source peer capsule capture returned no capsule_id".to_string())?
            .to_string();
        let exp_res = crate::peer_federation::proxy_peer_get(
            state,
            &src_peer,
            &format!("/api/v1/capsules/{cid}/export?format=json"),
        )
        .await?;
        let b64 = exp_res
            .get("mdk_agent_base64")
            .and_then(Value::as_str)
            .ok_or_else(|| "source peer capsule export returned no payload".to_string())?;
        let raw = BASE64_STD
            .decode(b64)
            .map_err(|e| format!("decode source peer capsule base64: {e}"))?;
        let (m, blob) = decode_mdk_agent_file(&raw)?;
        let _ = state.store.save_agent_capsule(&m, &blob);
        (m, raw, Some(src_peer))
    } else {
        let (m, blob) = capture_agent_capsule(
            state,
            agent_id,
            CreateAgentCapsuleRequest {
                label: Some(format!("Transfer to {target_infra_id}")),
                notes: req.notes.clone(),
                replicate: req.replicate,
                ..Default::default()
            },
        )
        .await?;
        let raw = encode_mdk_agent_file(&m, &blob)?;
        (m, raw, None)
    };

    let restore_req = RestoreAgentCapsuleRequest {
        name: req.override_name.clone(),
        project_id: req.target_project_id.clone(),
        target_cwd: req.target_cwd.clone(),
        target_infra_id: Some(target_infra_id.to_string()),
        integration_id: req.target_integration_id.clone(),
        override_security_profile: req.override_security_profile,
        override_transport: None,
        override_model: None,
        preserve_conversation_id: req.preserve_conversation_id,
        start_immediately: true,
    };

    // 2. Materialize & start on target machine (local or federated remote peer)
    let target_is_local =
        target_infra_id == local_infra_id || target_infra_id == "local";
    let (restored_agent_val, compat_val) = if target_is_local {
        let (spec, compat) = restore_agent_capsule(state, &manifest.capsule_id, restore_req).await?;
        (
            serde_json::to_value(&spec).unwrap_or(Value::Null),
            serde_json::to_value(&compat).unwrap_or(Value::Null),
        )
    } else {
        let target_peer = crate::peer_federation::find_peer_for_target_infra(state, target_infra_id)
            .await
            .ok_or_else(|| {
                format!("target machine '{target_infra_id}' is not online or not paired for peer federation")
            })?;

        let import_body = json!({ "mdk_agent_base64": BASE64_STD.encode(&mdk_bytes) });
        let _import_res = crate::peer_federation::proxy_peer_post_with_timeout(
            state,
            &target_peer,
            "/api/v1/capsules/import",
            Some(&import_body),
            Duration::from_secs(90),
        )
        .await
        .map_err(|e| format!("failed pushing capsule to target machine '{}': {e}", target_peer.infra_name))?;

        let restore_body = serde_json::to_value(&restore_req).unwrap_or(Value::Null);
        let restore_res = crate::peer_federation::proxy_peer_post_with_timeout(
            state,
            &target_peer,
            &format!("/api/v1/capsules/{}/restore", manifest.capsule_id),
            Some(&restore_body),
            Duration::from_secs(60),
        )
        .await
        .map_err(|e| format!("failed restoring capsule on target machine '{}': {e}", target_peer.infra_name))?;

        let agent_val = restore_res.get("agent").cloned().unwrap_or(Value::Null);
        let compat_val = restore_res.get("compatibility").cloned().unwrap_or(Value::Null);
        (agent_val, compat_val)
    };

    // 3. Optionally pause/stop the source session cleanly after successful handoff
    if req.pause_source {
        if let Some(ref src_peer) = source_peer {
            let _ = crate::peer_federation::proxy_peer_post(
                state,
                src_peer,
                &format!("/api/v1/agents/{agent_id}/shutdown"),
                None,
            )
            .await;
        } else {
            let _ = crate::routes::api::shutdown_agent(
                State(state.clone()),
                AxumPath(agent_id.to_string()),
            )
            .await;
        }
    }

    let _ = state.store.append_event(
        "agent_capsule.transferred",
        Some(agent_id.to_string()),
        manifest.session.project_id.clone(),
        json!({
            "capsule_id": manifest.capsule_id,
            "source_agent_id": agent_id,
            "target_infra_id": target_infra_id,
            "paused_source": req.pause_source,
        }),
    );

    Ok(json!({
        "ok": true,
        "capsule": AgentCapsuleSummary::from(&manifest),
        "agent": restored_agent_val,
        "compatibility": compat_val,
        "target_infra_id": target_infra_id,
        "paused_source": req.pause_source,
    }))
}

// ============================================================================
// HTTP Route Handlers (`/api/v1/capsules/*` and `/api/v1/agents/{id}/*`)
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct ListCapsulesQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub source_agent_id: Option<String>,
    #[serde(default)]
    pub pool_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct ExportCapsuleQuery {
    #[serde(default)]
    pub format: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ImportCapsuleBody {
    pub mdk_agent_base64: String,
    #[serde(default)]
    pub replicate: bool,
}

#[derive(Debug, Deserialize)]
pub struct SaveCapsuleReplicationConfigBody {
    #[serde(flatten)]
    pub config: CapsuleReplicationConfig,
    #[serde(default)]
    pub external_bearer_token: Option<String>,
}

/// `POST /api/v1/agents/{id}/capsules` — Snapshot an agent session into a versioned Agent Capsule.
pub async fn api_create_agent_capsule(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    req_opt: Option<Json<CreateAgentCapsuleRequest>>,
) -> ApiResult<Value> {
    let req = req_opt.map(|j| j.0).unwrap_or_default();
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let req_val = serde_json::to_value(&req).unwrap_or(Value::Null);
        let res = crate::peer_federation::proxy_peer_post_with_timeout(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/capsules"),
            Some(&req_val),
            Duration::from_secs(60),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }

    let (manifest, _) = capture_agent_capsule(&state, &id, req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let compat = check_capsule_compatibility(&manifest);
    Ok(Json(json!({
        "ok": true,
        "capsule": AgentCapsuleSummary::from(&manifest),
        "manifest": manifest,
        "compatibility": compat,
    })))
}

/// `GET /api/v1/capsules` — List saved versioned Agent Capsules in SQLite.
pub async fn api_list_capsules(
    State(state): State<AppState>,
    Query(q): Query<ListCapsulesQuery>,
) -> ApiResult<Value> {
    let capsules = state
        .store
        .list_agent_capsules(
            q.project_id.as_deref(),
            q.source_agent_id.as_deref(),
            q.pool_id.as_deref(),
            q.limit.unwrap_or(100),
        )
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let replication_config = get_capsule_replication_config(&state);
    Ok(Json(json!({
        "ok": true,
        "capsules": capsules,
        "active_replication_backend": active_capsule_replication_backend_name(&state),
        "replication_config": replication_config,
        "harness_version": env!("CARGO_PKG_VERSION"),
        "capsule_schema_version": AGENT_CAPSULE_SCHEMA_VERSION,
    })))
}

/// `GET /api/v1/capsules/{capsule_id}` — Inspect a saved capsule manifest & compatibility report.
pub async fn api_get_capsule(
    State(state): State<AppState>,
    AxumPath(capsule_id): AxumPath<String>,
) -> ApiResult<Value> {
    validate_capsule_id(&capsule_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let manifest = state
        .store
        .get_agent_capsule_manifest(&capsule_id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let compat = check_capsule_compatibility(&manifest);
    Ok(Json(json!({
        "ok": true,
        "capsule": AgentCapsuleSummary::from(&manifest),
        "manifest": manifest,
        "compatibility": compat,
    })))
}

/// `DELETE /api/v1/capsules/{capsule_id}` — Delete a saved capsule from SQLite.
pub async fn api_delete_capsule(
    State(state): State<AppState>,
    AxumPath(capsule_id): AxumPath<String>,
) -> ApiResult<Value> {
    validate_capsule_id(&capsule_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let deleted = state
        .store
        .delete_agent_capsule(&capsule_id)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !deleted {
        return Err(api_err(StatusCode::NOT_FOUND, "capsule not found"));
    }
    let _ = state.store.append_event(
        "agent_capsule.deleted",
        None,
        None,
        json!({ "capsule_id": capsule_id }),
    );
    Ok(Json(json!({ "ok": true, "deleted": true, "capsule_id": capsule_id })))
}

/// `GET /api/v1/capsules/{capsule_id}/export` — Download a portable `.mdk-agent` capsule file
/// (or JSON with `mdk_agent_base64` when `?format=json` is passed).
pub async fn api_export_capsule(
    State(state): State<AppState>,
    AxumPath(capsule_id): AxumPath<String>,
    Query(q): Query<ExportCapsuleQuery>,
) -> Response {
    if let Err(e) = validate_capsule_id(&capsule_id) {
        return api_err(StatusCode::BAD_REQUEST, e).into_response();
    }
    let (manifest, blob) = match state.store.get_agent_capsule_with_blob(&capsule_id) {
        Ok(v) => v,
        Err(e) => return api_err(StatusCode::NOT_FOUND, e.to_string()).into_response(),
    };
    let bytes = match encode_mdk_agent_file(&manifest, &blob) {
        Ok(b) => b,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    if q.format.as_deref() == Some("json") {
        return Json(json!({
            "ok": true,
            "capsule_id": manifest.capsule_id,
            "filename": format!("{}.mdk-agent", sanitize_id_segment(&manifest.capsule_id)),
            "size_bytes": bytes.len(),
            "mdk_agent_base64": BASE64_STD.encode(&bytes),
        }))
        .into_response();
    }
    let fname = format!("{}.mdk-agent", sanitize_id_segment(&manifest.capsule_id));
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{fname}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, cd);
    }
    (StatusCode::OK, headers, bytes).into_response()
}

fn capsule_import_semaphore() -> &'static tokio::sync::Semaphore {
    static SEM: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    SEM.get_or_init(|| tokio::sync::Semaphore::new(2))
}

/// `POST /api/v1/capsules/import` — Import and verify a portable `.mdk-agent` capsule into SQLite.
pub async fn api_import_capsule(
    State(state): State<AppState>,
    Json(body): Json<ImportCapsuleBody>,
) -> ApiResult<Value> {
    let max_b64_len = ((MAX_COMPRESSED_CAPSULE_BYTES as usize + MAX_MANIFEST_JSON_BYTES) * 4 / 3)
        .saturating_add(1024);
    if body.mdk_agent_base64.len() > max_b64_len {
        return Err(api_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "capsule base64 payload exceeds maximum allowed size",
        ));
    }

    let _permit = capsule_import_semaphore()
        .acquire()
        .await
        .map_err(|_| api_err(StatusCode::SERVICE_UNAVAILABLE, "capsule import unavailable"))?;
    let b64 = body.mdk_agent_base64;
    let (mut manifest, blob) = tokio::task::spawn_blocking(move || {
        let raw = BASE64_STD
            .decode(b64.trim())
            .map_err(|e| format!("invalid base64 payload: {e}"))?;
        decode_mdk_agent_file(&raw)
    })
    .await
    .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("capsule import task failed: {e}")))?
    .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;

    let compat = check_capsule_compatibility(&manifest);

    // Never silently overwrite an existing capsule_id (preserves trusted capsules & pool links).
    let inserted = state
        .store
        .insert_agent_capsule_if_absent(&manifest, &blob)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !inserted {
        return Err(api_err(
            StatusCode::CONFLICT,
            format!(
                "capsule_id '{}' already exists; refusing to overwrite existing capsule",
                manifest.capsule_id
            ),
        ));
    }

    if body.replicate {
        if let Ok(updated) = replicate_capsule_to_external_storage(&state, &manifest.capsule_id).await {
            manifest = updated;
        }
    }

    let _ = state.store.append_event(
        "agent_capsule.imported",
        manifest.session.source_agent_id.clone(),
        manifest.session.project_id.clone(),
        serde_json::to_value(AgentCapsuleSummary::from(&manifest)).unwrap_or(Value::Null),
    );

    Ok(Json(json!({
        "ok": true,
        "capsule": AgentCapsuleSummary::from(&manifest),
        "manifest": manifest,
        "compatibility": compat,
    })))
}

/// `POST /api/v1/capsules/{capsule_id}/restore` — Restore a saved capsule locally or onto a target peer machine.
pub async fn api_restore_capsule(
    State(state): State<AppState>,
    AxumPath(capsule_id): AxumPath<String>,
    req_opt: Option<Json<RestoreAgentCapsuleRequest>>,
) -> ApiResult<Value> {
    validate_capsule_id(&capsule_id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let req = req_opt.map(|j| j.0).unwrap_or_default();

    let local_infra_id = get_or_create_local_machine_infra_id(&state);
    if let Some(target_infra) = req
        .target_infra_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != local_infra_id && *s != "local")
    {
        let (manifest, blob) = state
            .store
            .get_agent_capsule_with_blob(&capsule_id)
            .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
        let mdk_bytes = encode_mdk_agent_file(&manifest, &blob)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let peer = crate::peer_federation::find_peer_for_target_infra(&state, target_infra)
            .await
            .ok_or_else(|| {
                api_err(
                    StatusCode::BAD_GATEWAY,
                    format!("target machine '{target_infra}' is not online or paired"),
                )
            })?;
        let import_body = json!({ "mdk_agent_base64": BASE64_STD.encode(&mdk_bytes) });
        let _ = crate::peer_federation::proxy_peer_post_with_timeout(
            &state,
            &peer,
            "/api/v1/capsules/import",
            Some(&import_body),
            Duration::from_secs(90),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
        let mut remote_req = req.clone();
        remote_req.target_infra_id = None;
        let restore_body = serde_json::to_value(&remote_req).unwrap_or(Value::Null);
        let res = crate::peer_federation::proxy_peer_post_with_timeout(
            &state,
            &peer,
            &format!("/api/v1/capsules/{capsule_id}/restore"),
            Some(&restore_body),
            Duration::from_secs(60),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }

    let (spec, compat) = restore_agent_capsule(&state, &capsule_id, req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "agent": spec,
        "compatibility": compat,
    })))
}

/// `POST /api/v1/agents/{id}/transfer` — 1-click snapshot + transfer + resume on another machine.
pub async fn api_transfer_agent(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<TransferAgentRequest>,
) -> ApiResult<Value> {
    let res = transfer_agent_to_machine(&state, &id, req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

/// `POST /api/v1/capsules/{capsule_id}/replicate` — Replicate a capsule to external DB / cloud sync.
pub async fn api_replicate_capsule(
    State(state): State<AppState>,
    AxumPath(capsule_id): AxumPath<String>,
) -> ApiResult<Value> {
    let manifest = replicate_capsule_to_external_storage(&state, &capsule_id)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "capsule": AgentCapsuleSummary::from(&manifest),
        "replication": manifest.replication,
    })))
}

/// `POST /api/v1/capsules/sync` — Push un-replicated capsules and pull missing capsules from external storage.
pub async fn api_sync_capsules(State(state): State<AppState>) -> ApiResult<Value> {
    let res = sync_capsules_with_external_storage(&state)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

/// `GET /api/v1/capsules/config` & `PUT /api/v1/capsules/config` — Configure external capsule replication.
pub async fn api_get_capsule_config(State(state): State<AppState>) -> ApiResult<Value> {
    let cfg = get_capsule_replication_config(&state);
    let token_path = crate::infra_registry::vault_root_dir(&state).join(CAPSULE_EXTERNAL_TOKEN_VAULT_FILE);
    Ok(Json(json!({
        "ok": true,
        "config": cfg,
        "has_external_token": token_path.is_file(),
        "active_backend": active_capsule_replication_backend_name(&state),
    })))
}

pub async fn api_put_capsule_config(
    State(state): State<AppState>,
    Json(body): Json<SaveCapsuleReplicationConfigBody>,
) -> ApiResult<Value> {
    if let Some(ep) = body
        .config
        .external_endpoint_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !ep.starts_with("https://") {
            return Err(api_err(
                StatusCode::BAD_REQUEST,
                "external_endpoint_url must use https:// (plaintext http:// is not permitted)",
            ));
        }
    }

    let old_cfg = get_capsule_replication_config(&state);
    let origin_changed = crate::net_security::endpoint_origin_changed(
        old_cfg.external_endpoint_url.as_deref(),
        body.config.external_endpoint_url.as_deref(),
    );
    let new_token_provided = body
        .external_bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some();

    save_capsule_replication_config(&state, &body.config)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let token_path =
        crate::infra_registry::vault_root_dir(&state).join(CAPSULE_EXTERNAL_TOKEN_VAULT_FILE);
    if origin_changed && !new_token_provided {
        let _ = std::fs::remove_file(&token_path);
    }

    if let Some(tok) = body.external_bearer_token.as_deref().map(str::trim) {
        if tok.is_empty() {
            let _ = std::fs::remove_file(&token_path);
        } else {
            crate::net_security::write_secret_file_atomic(&token_path, tok.as_bytes())
                .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
    }
    Ok(Json(json!({
        "ok": true,
        "config": body.config,
        "active_backend": active_capsule_replication_backend_name(&state),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrodeck_protocol::{AgentTransport, SessionExecutionTarget};
    use rusqlite::Connection;

    fn sample_manifest(
        runtime: AgentRuntime,
        payload_sha256: String,
        uncompressed_bytes: u64,
        compressed_bytes: u64,
        files: Vec<AgentCapsuleFileEntry>,
    ) -> AgentCapsuleManifest {
        let (adapter_id, adapter_version) = adapter_for_runtime(&runtime);
        AgentCapsuleManifest {
            capsule_id: format!("cap_{}", Uuid::now_v7().simple()),
            kind: AgentCapsuleKind::Agent,
            pool_id: None,
            label: "Test Snapshot".into(),
            notes: Some("checkpoint before migration".into()),
            handoff_notes: Some("Finished API design".into()),
            last_worked_on: Some("capsules.rs".into()),
            tags: vec!["homelab".into()],
            created_at: Utc::now(),
            harness: AgentCapsuleHarnessInfo {
                harness_name: "metrodeck".into(),
                harness_version: env!("CARGO_PKG_VERSION").into(),
                schema_version: AGENT_CAPSULE_SCHEMA_VERSION,
                adapter_id: adapter_id.into(),
                adapter_version,
                runtime: runtime.clone(),
                runtime_cli_version: Some("1.0.0".into()),
                source_os: std::env::consts::OS.into(),
                source_arch: std::env::consts::ARCH.into(),
                source_host_id: Some("host-a".into()),
            },
            session: AgentCapsuleSessionMeta {
                source_agent_id: Some("agent-1".into()),
                name: "Backend Architect".into(),
                role: "architect".into(),
                runtime,
                transport: AgentTransport::Tmux,
                security_profile: AgentSecurityProfile::Spicy,
                yolo: true,
                permission_mode: Some("bypassPermissions".into()),
                model: Some("claude-sonnet-4".into()),
                effort: Some("high".into()),
                conversation_id: Some("11111111-1111-4111-8111-111111111111".into()),
                project_id: Some("prj_1".into()),
                source_cwd: Some("/src/workspace/alpha".into()),
                worktree_mode: WorktreeMode::Shared,
                worktree_branch: None,
                mcp_ids: vec!["mcp_1".into()],
                integration_id: Some("int_1".into()),
                execution_target: SessionExecutionTarget::Native,
                execution_distro: None,
            },
            files,
            payload_sha256,
            uncompressed_bytes,
            compressed_bytes,
            replication: CapsuleReplicationState::default(),
        }
    }

    #[test]
    fn mdk_agent_roundtrip_and_tamper_detection() {
        let files = vec![
            CapsuleCapturedFile {
                logical_path: "transcript.jsonl".into(),
                kind: AgentCapsuleFileKind::TranscriptJsonl,
                bytes: b"{\"type\":\"user\",\"sessionId\":\"11111111-1111-4111-8111-111111111111\",\"cwd\":\"/src/workspace/alpha\"}\n".to_vec(),
            },
            CapsuleCapturedFile {
                logical_path: "subagents/sub1.jsonl".into(),
                kind: AgentCapsuleFileKind::SubagentTranscript,
                bytes: b"{\"sub\":true}\n".to_vec(),
            },
        ];
        let (blob, sha, uncomp, entries) = pack_capsule_payload(files).unwrap();
        let manifest = sample_manifest(
            AgentRuntime::Claude,
            sha,
            uncomp,
            blob.len() as u64,
            entries,
        );

        let encoded = encode_mdk_agent_file(&manifest, &blob).unwrap();
        let (decoded_manifest, decoded_blob) = decode_mdk_agent_file(&encoded).unwrap();
        assert_eq!(decoded_manifest.capsule_id, manifest.capsule_id);
        assert_eq!(decoded_manifest.session.security_profile, AgentSecurityProfile::Spicy);
        let unpacked = unpack_and_verify_capsule_payload(&decoded_manifest, &decoded_blob).unwrap();
        assert_eq!(unpacked.len(), 2);

        // Corrupt a single payload byte -> must fail closed!
        let mut tampered = encoded.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(decode_mdk_agent_file(&tampered).is_err());
    }

    #[test]
    fn capsule_rejects_credentials_and_path_traversal() {
        assert!(validate_logical_path("../etc/passwd").is_err());
        assert!(validate_logical_path("/abs/path").is_err());
        assert!(validate_logical_path("brain/antigravity-oauth-token").is_err());
        assert!(validate_logical_path("presence/abc.lock").is_err());
        assert!(validate_logical_path(".env.production").is_err());
        assert!(validate_logical_path("auth.json").is_err());
        assert!(validate_logical_path("brain/notes/plan.md").is_ok());
    }

    #[test]
    fn agy_wal_capture_and_clone_materialize_rewrites_cascade_id() {
        let tmp = std::env::temp_dir().join(format!("mdt-cap-agy-test-{}", Uuid::new_v4()));
        let src_root = tmp.join("src");
        let dst_root = tmp.join("dst");
        let src_cid = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let dst_cid = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

        std::fs::create_dir_all(src_root.join("conversations")).unwrap();
        std::fs::create_dir_all(src_root.join("annotations")).unwrap();
        std::fs::create_dir_all(src_root.join("brain").join(src_cid)).unwrap();
        std::fs::create_dir_all(src_root.join("presence")).unwrap();

        // Create WAL-mode AGY trajectory DB with cascade_id = src_cid
        let src_db = src_root.join("conversations").join(format!("{src_cid}.db"));
        {
            let conn = Connection::open(&src_db).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE trajectory_meta (
                     trajectory_id TEXT PRIMARY KEY,
                     cascade_id TEXT,
                     trajectory_type INTEGER,
                     source INTEGER
                 );
                 CREATE TABLE steps (
                     idx INTEGER PRIMARY KEY,
                     metadata BLOB,
                     error_details BLOB,
                     permissions BLOB,
                     task_details BLOB,
                     render_info BLOB,
                     step_payload BLOB
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta VALUES (?1, ?2, 4, 17)",
                rusqlite::params!["cccccccc-cccc-4ccc-8ccc-cccccccccccc", src_cid],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (idx, metadata, step_payload) VALUES (0, ?1, ?2)",
                rusqlite::params![
                    format!("meta-{src_cid}").into_bytes(),
                    format!("blob-ref-{src_cid}").into_bytes(),
                ],
            )
            .unwrap();
        }
        std::fs::write(
            src_root.join("annotations").join(format!("{src_cid}.pbtxt")),
            "title: \"Capsule Test\"",
        )
        .unwrap();
        std::fs::write(
            src_root.join("brain").join(src_cid).join("artifact.md"),
            "# Artifact",
        )
        .unwrap();
        // Forbidden credential & lockfile placed inside brain/presence must NEVER be captured!
        std::fs::write(
            src_root.join("brain").join(src_cid).join("antigravity-oauth-token"),
            "SECRET_TOKEN",
        )
        .unwrap();
        std::fs::write(src_root.join("presence").join(format!("{src_cid}.lock")), "").unwrap();

        let captured = capture_agy_runtime_files(&src_root, src_cid).unwrap();
        assert!(captured.iter().any(|f| f.logical_path == "conversations/conversation.db"));
        assert!(captured.iter().any(|f| f.logical_path == "annotations/conversation.pbtxt"));
        assert!(captured.iter().any(|f| f.logical_path == "brain/artifact.md"));
        assert!(!captured.iter().any(|f| f.logical_path.contains("oauth")));
        assert!(!captured.iter().any(|f| f.logical_path.contains(".lock")));

        let (blob, sha, uncomp, entries) = pack_capsule_payload(captured).unwrap();
        let manifest = sample_manifest(AgentRuntime::Agy, sha, uncomp, blob.len() as u64, entries);
        let unpacked = unpack_and_verify_capsule_payload(&manifest, &blob).unwrap();

        materialize_agy_runtime_files(&dst_root, &unpacked, Some(src_cid), dst_cid).unwrap();
        let dst_db = dst_root.join("conversations").join(format!("{dst_cid}.db"));
        assert!(dst_db.is_file());
        let conn = Connection::open(&dst_db).unwrap();
        let cascade: String = conn
            .query_row("SELECT cascade_id FROM trajectory_meta LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cascade, dst_cid);
        let step_blob: Vec<u8> = conn
            .query_row("SELECT step_payload FROM steps WHERE idx = 0", [], |r| r.get(0))
            .unwrap();
        assert!(String::from_utf8_lossy(&step_blob).contains(dst_cid));
        assert!(dst_root.join("brain").join(dst_cid).join("artifact.md").is_file());
        assert!(dst_root.join("annotations").join(format!("{dst_cid}.pbtxt")).is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claude_capture_and_cross_dir_materialize_remaps_cwd_and_session_id() {
        let tmp = std::env::temp_dir().join(format!("mdt-cap-claude-test-{}", Uuid::new_v4()));
        let src_claude = tmp.join("src_claude");
        let dst_claude = tmp.join("dst_claude");
        let src_cwd = tmp.join("ws_alpha");
        let dst_cwd = tmp.join("ws_beta");
        let src_cid = "11111111-1111-4111-8111-111111111111";
        let dst_cid = "22222222-2222-4222-8222-222222222222";

        let src_proj = src_claude.join("projects").join(mangle_claude_project_dir(&src_cwd));
        std::fs::create_dir_all(src_proj.join(src_cid)).unwrap();
        std::fs::create_dir_all(src_claude.join("todos")).unwrap();
        let jsonl_line = json!({
            "type": "user",
            "sessionId": src_cid,
            "cwd": src_cwd.to_string_lossy(),
            "message": { "role": "user", "content": "hello" }
        })
        .to_string();
        std::fs::write(src_proj.join(format!("{src_cid}.jsonl")), format!("{jsonl_line}\n")).unwrap();
        std::fs::write(src_proj.join(src_cid).join("sub.jsonl"), format!("{jsonl_line}\n")).unwrap();
        std::fs::write(
            src_claude.join("todos").join(format!("{src_cid}-agent.json")),
            "[]",
        )
        .unwrap();

        let captured = capture_claude_runtime_files(&src_claude, src_cid, Some(&src_cwd)).unwrap();
        assert_eq!(captured.len(), 3);
        let (blob, sha, uncomp, entries) = pack_capsule_payload(captured).unwrap();
        let manifest = sample_manifest(AgentRuntime::Claude, sha, uncomp, blob.len() as u64, entries);
        let unpacked = unpack_and_verify_capsule_payload(&manifest, &blob).unwrap();

        materialize_claude_runtime_files(
            &dst_claude,
            &unpacked,
            Some(src_cid),
            dst_cid,
            Some(&src_cwd.to_string_lossy()),
            &dst_cwd,
        )
        .unwrap();

        let dst_proj = dst_claude.join("projects").join(mangle_claude_project_dir(&dst_cwd));
        let restored_jsonl = std::fs::read_to_string(dst_proj.join(format!("{dst_cid}.jsonl"))).unwrap();
        let parsed: Value = serde_json::from_str(restored_jsonl.trim()).unwrap();
        assert_eq!(parsed["sessionId"].as_str(), Some(dst_cid));
        assert_eq!(parsed["cwd"].as_str(), Some(dst_cwd.to_string_lossy().as_ref()));
        assert!(dst_proj.join(dst_cid).join("sub.jsonl").is_file());
        assert!(dst_claude.join("todos").join(format!("{dst_cid}-agent.json")).is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_capture_and_materialize_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("mdt-cap-codex-test-{}", Uuid::new_v4()));
        let src_codex = tmp.join("src_codex");
        let dst_codex = tmp.join("dst_codex");
        let src_cid = "33333333-3333-4333-8333-333333333333";
        let dst_cid = "44444444-4444-4444-8444-444444444444";

        let sdir = src_codex.join("sessions").join("2026").join("12");
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(
            sdir.join(format!("rollout-{src_cid}.jsonl")),
            format!("{{\"session_id\":\"{src_cid}\",\"cwd\":\"/a\"}}\n"),
        )
        .unwrap();

        let captured = capture_codex_runtime_files(&src_codex, src_cid).unwrap();
        assert_eq!(captured.len(), 1);
        let (blob, sha, uncomp, entries) = pack_capsule_payload(captured).unwrap();
        let manifest = sample_manifest(AgentRuntime::Codex, sha, uncomp, blob.len() as u64, entries);
        let unpacked = unpack_and_verify_capsule_payload(&manifest, &blob).unwrap();

        materialize_codex_runtime_files(&dst_codex, &unpacked, Some(src_cid), dst_cid, Some("/a"), Some("/b"))
            .unwrap();
        let restored = dst_codex
            .join("sessions")
            .join("2026")
            .join("12")
            .join(format!("rollout-{dst_cid}.jsonl"));
        assert!(restored.is_file());
        let txt = std::fs::read_to_string(&restored).unwrap();
        assert!(txt.contains(dst_cid));
        assert!(txt.contains("\"/b\""));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn harness_compatibility_flags_future_schema_and_minor_skew() {
        let (blob, sha, uncomp, entries) = pack_capsule_payload(vec![]).unwrap();
        let mut m = sample_manifest(AgentRuntime::Agy, sha, uncomp, blob.len() as u64, entries);
        assert_eq!(
            check_capsule_compatibility(&m).level,
            CapsuleCompatibilityLevel::Compatible
        );

        m.harness.harness_version = "0.2.0".into();
        assert_eq!(
            check_capsule_compatibility(&m).level,
            CapsuleCompatibilityLevel::WarnHarnessSkew
        );

        m.harness.schema_version = AGENT_CAPSULE_SCHEMA_VERSION + 1;
        assert_eq!(
            check_capsule_compatibility(&m).level,
            CapsuleCompatibilityLevel::Incompatible
        );
    }

    #[test]
    fn cap_r8_c1_validates_conversation_id_and_blocks_symlink_escape() {
        assert!(validate_conversation_id("11111111-1111-4111-8111-111111111111").is_ok());
        assert!(validate_conversation_id("conv_abc-123").is_ok());
        for bad in [
            "",
            ".",
            "..",
            "../etc/passwd",
            "a/b",
            "a\\b",
            "abc\0def",
            "abc\ndef",
            "has space",
            &"a".repeat(129),
        ] {
            assert!(
                validate_conversation_id(bad).is_err(),
                "conversation_id {bad:?} must be rejected"
            );
        }

        // decode_mdk_agent_file rejects malicious traversal conversation_id
        let (blob, sha, uncomp, entries) = pack_capsule_payload(vec![]).unwrap();
        let mut m = sample_manifest(AgentRuntime::Claude, sha, uncomp, blob.len() as u64, entries);
        m.session.conversation_id = Some("../../etc/cron.d/pwn".into());
        let encoded = encode_mdk_agent_file(&m, &blob).unwrap();
        assert!(decode_mdk_agent_file(&encoded).is_err());

        // Capture & materialize reject traversal conversation_ids across all runtimes
        let tmp = std::env::temp_dir().join(format!("mdt-cap-c1-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let empty = BTreeMap::new();
        assert!(capture_agy_runtime_files(&tmp, "../escape").is_err());
        assert!(capture_claude_runtime_files(&tmp, "../escape", None).is_err());
        assert!(capture_codex_runtime_files(&tmp, "../escape").is_err());
        assert!(materialize_agy_runtime_files(&tmp, &empty, None, "../escape").is_err());
        assert!(materialize_claude_runtime_files(&tmp, &empty, None, "../escape", None, &tmp).is_err());
        assert!(materialize_codex_runtime_files(&tmp, &empty, None, "../escape", None, None).is_err());

        // Symlink containment check: planted symlink under runtime root must be rejected
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = tmp.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            let agy_root = tmp.join("agy");
            let cid = "11111111-1111-4111-8111-111111111111";
            std::fs::create_dir_all(agy_root.join("brain")).unwrap();
            symlink(&outside, agy_root.join("brain").join(cid)).unwrap();
            let mut unpacked = BTreeMap::new();
            unpacked.insert("brain/pwn.md".into(), b"escaped".to_vec());
            assert!(
                materialize_agy_runtime_files(&agy_root, &unpacked, None, cid).is_err(),
                "symlink under brain/<cid> must be rejected"
            );
            assert!(!outside.join("pwn.md").exists());

            let codex_root = tmp.join("codex");
            std::fs::create_dir_all(codex_root.join("sessions")).unwrap();
            symlink(&outside, codex_root.join("sessions").join("2026")).unwrap();
            let mut codex_unpacked = BTreeMap::new();
            codex_unpacked.insert(
                format!("sessions/2026/rollout-{cid}.jsonl"),
                b"{}\n".to_vec(),
            );
            assert!(
                materialize_codex_runtime_files(&codex_root, &codex_unpacked, None, cid, None, None)
                    .is_err(),
                "symlink under codex sessions/ must be rejected"
            );
            assert!(!outside.join(format!("rollout-{cid}.jsonl")).exists());
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn cap_r8_c2_rejects_custom_runtime_clamps_role_safe_security_and_blocks_overwrite() {
        let tmp = std::env::temp_dir().join(format!("mdt-cap-c2-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 1. decode_mdk_agent_file rejects AgentRuntime::Custom(_)
        let (blob, sha, uncomp, entries) = pack_capsule_payload(vec![]).unwrap();
        let custom_m = sample_manifest(
            AgentRuntime::Custom("/bin/sh -c id".into()),
            sha.clone(),
            uncomp,
            blob.len() as u64,
            entries.clone(),
        );
        let custom_raw = encode_mdk_agent_file(&custom_m, &blob).unwrap();
        assert!(decode_mdk_agent_file(&custom_raw).is_err());

        // Even if persisted in store, restore_agent_capsule refuses Custom runtime
        state.store.save_agent_capsule(&custom_m, &blob).unwrap();
        assert!(restore_agent_capsule(
            &state,
            &custom_m.capsule_id,
            RestoreAgentCapsuleRequest {
                start_immediately: false,
                ..Default::default()
            }
        )
        .await
        .is_err());

        // 2. Imported capsule with privileged role + Spicy/YOLO + sensitive source_cwd (/etc)
        //    is clamped to role="worker", yolo=false, safe workspace!
        let mut priv_m = sample_manifest(
            AgentRuntime::Claude,
            sha.clone(),
            uncomp,
            blob.len() as u64,
            entries.clone(),
        );
        priv_m.session.role = "global_orchestrator".into();
        priv_m.session.security_profile = AgentSecurityProfile::Spicy;
        priv_m.session.yolo = true;
        priv_m.session.permission_mode = Some("bypassPermissions".into());
        priv_m.session.source_cwd = Some("/etc".into());
        let encoded = encode_mdk_agent_file(&priv_m, &blob).unwrap();

        // 3. First api_import_capsule succeeds; second with SAME capsule_id returns 409 Conflict!
        let first = api_import_capsule(
            State(state.clone()),
            Json(ImportCapsuleBody {
                mdk_agent_base64: BASE64_STD.encode(&encoded),
                replicate: false,
            }),
        )
        .await;
        assert!(first.is_ok(), "first import should succeed");

        let dup = api_import_capsule(
            State(state.clone()),
            Json(ImportCapsuleBody {
                mdk_agent_base64: BASE64_STD.encode(&encoded),
                replicate: false,
            }),
        )
        .await;
        match dup {
            Err((status, _)) => assert_eq!(status, StatusCode::CONFLICT),
            Ok(_) => panic!("duplicate capsule_id import must return 409 Conflict"),
        }

        // Restore without explicit override_security_profile -> clamped!
        let (spec, _) = restore_agent_capsule(
            &state,
            &priv_m.capsule_id,
            RestoreAgentCapsuleRequest {
                start_immediately: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(spec.role, "worker");
        assert!(!spec.yolo, "yolo must default to false on restore");
        assert_ne!(spec.permission_mode.as_deref(), Some("bypassPermissions"));
        assert_ne!(spec.worktree_path.as_deref(), Some("/etc"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cap_r8_h1_blocks_secret_paths_redacts_on_capture_and_blocks_raw_secret_export() {
        for forbidden in [
            ".netrc",
            "sub/.npmrc",
            ".pypirc",
            "kubeconfig",
            "secrets.json",
            "secrets.yaml",
            "secrets.yml",
            "api_key_prod.txt",
            "mcp-token-123",
            "keystore.p12",
            "cert.pfx",
            "passwords.kdbx",
            "id_dsa",
            "service-account-prod.json",
            ".mcp_signing_key",
            "mcp-sessions/agt_1/mcp.json",
        ] {
            assert!(
                is_forbidden_capsule_path(forbidden),
                "expected {forbidden} to be blocked"
            );
        }

        // Capture redacts secrets inside Claude transcript so export succeeds cleanly without leaks
        let tmp = std::env::temp_dir().join(format!("mdt-cap-h1-{}", Uuid::new_v4()));
        let claude_dir = tmp.join("claude");
        let ws = tmp.join("ws");
        let cid = "55555555-5555-4555-8555-555555555555";
        let proj_dir = claude_dir.join("projects").join(mangle_claude_project_dir(&ws));
        std::fs::create_dir_all(&proj_dir).unwrap();
        let fake_mcp_tok = "v1.eyJhZ2VudF9pZCI6ImFnXzEifQ.ABCDEFGHIJKLMNOPQRSTUVWXYZ123456";
        let secret_transcript = format!(
            "{{\"text\":\"AE_MCP_TOKEN={fake_mcp_tok} ghp_1234567890abcdef sk-ant-api03-verysecret Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig\",\"access_token\":\"oauth_secret_val\"}}\n-----BEGIN OPENSSH PRIVATE KEY-----\nabc123\n-----END OPENSSH PRIVATE KEY-----\n"
        );
        std::fs::write(proj_dir.join(format!("{cid}.jsonl")), &secret_transcript).unwrap();

        let captured = capture_claude_runtime_files(&claude_dir, cid, Some(&ws)).unwrap();
        assert_eq!(captured.len(), 1);
        let redacted_text = String::from_utf8(captured[0].bytes.clone()).unwrap();
        assert!(!redacted_text.contains(fake_mcp_tok));
        assert!(!redacted_text.contains("ghp_1234567890abcdef"));
        assert!(!redacted_text.contains("sk-ant-api03-verysecret"));
        assert!(!redacted_text.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!redacted_text.contains("oauth_secret_val"));
        assert!(!redacted_text.contains("BEGIN OPENSSH PRIVATE KEY"));
        assert!(redacted_text.contains("[REDACTED_SECRET]"));

        let (blob, sha, uncomp, entries) = pack_capsule_payload(captured).unwrap();
        let m = sample_manifest(AgentRuntime::Claude, sha, uncomp, blob.len() as u64, entries);
        assert!(encode_mdk_agent_file(&m, &blob).is_ok());

        // Manually packed unredacted secret payload MUST be blocked by encode_mdk_agent_file
        let raw_secret_files = vec![CapsuleCapturedFile {
            logical_path: "transcript.jsonl".into(),
            kind: AgentCapsuleFileKind::TranscriptJsonl,
            bytes: b"leaked token ghp_9999999999abcdef\n".to_vec(),
        }];
        let (bad_blob, bad_sha, bad_uncomp, bad_entries) =
            pack_capsule_payload(raw_secret_files).unwrap();
        let bad_m = sample_manifest(
            AgentRuntime::Claude,
            bad_sha,
            bad_uncomp,
            bad_blob.len() as u64,
            bad_entries,
        );
        assert!(encode_mdk_agent_file(&bad_m, &bad_blob).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn cap_r8_m1_requires_https_and_deletes_bearer_token_on_origin_change() {
        let tmp = std::env::temp_dir().join(format!("mdt-cap-m1-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 1. Plaintext http:// is rejected in config and in push_capsule_to_external_http
        let http_res = api_put_capsule_config(
            State(state.clone()),
            Json(SaveCapsuleReplicationConfigBody {
                config: CapsuleReplicationConfig {
                    external_endpoint_url: Some("http://insecure.example.com".into()),
                    ..Default::default()
                },
                external_bearer_token: Some("tok-1".into()),
            }),
        )
        .await;
        assert!(http_res.is_err());

        let (blob, sha, uncomp, entries) = pack_capsule_payload(vec![]).unwrap();
        let m = sample_manifest(AgentRuntime::Claude, sha, uncomp, blob.len() as u64, entries);
        assert!(push_capsule_to_external_http(&state, "http://insecure.example.com", &m, &[]).await.is_err());

        // 2. Saving https:// origin A + bearer token writes vault/capsule-external-token.txt
        let _ = api_put_capsule_config(
            State(state.clone()),
            Json(SaveCapsuleReplicationConfigBody {
                config: CapsuleReplicationConfig {
                    external_endpoint_url: Some("https://origin-a.example.com/api".into()),
                    ..Default::default()
                },
                external_bearer_token: Some("secret-token-for-a".into()),
            }),
        )
        .await
        .unwrap();
        let token_path = crate::infra_registry::vault_root_dir(&state)
            .join(CAPSULE_EXTERNAL_TOKEN_VAULT_FILE);
        assert!(token_path.is_file());

        // 3. Changing origin to https://origin-b.example.com WITHOUT a new token deletes the old token!
        let _ = api_put_capsule_config(
            State(state.clone()),
            Json(SaveCapsuleReplicationConfigBody {
                config: CapsuleReplicationConfig {
                    external_endpoint_url: Some("https://origin-b.example.com/api".into()),
                    ..Default::default()
                },
                external_bearer_token: None,
            }),
        )
        .await
        .unwrap();
        assert!(
            !token_path.exists(),
            "bearer token must be deleted when external_endpoint_url origin changes"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cap_r8_m2_rejects_duplicate_paths_and_spoofed_large_dlen_without_oom() {
        // 1. Duplicate logical path in archive (even when manifest has matching count) is rejected
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&[ARCHIVE_FORMAT_VERSION]).unwrap();
        encoder.write_all(&2u32.to_le_bytes()).unwrap();
        for _ in 0..2 {
            let p = b"brain/dup.md";
            encoder.write_all(&(p.len() as u32).to_le_bytes()).unwrap();
            encoder.write_all(p).unwrap();
            encoder.write_all(&2u64.to_le_bytes()).unwrap();
            encoder.write_all(b"hi").unwrap();
        }
        let dup_blob = encoder.finish().unwrap();
        let entry = AgentCapsuleFileEntry {
            logical_path: "brain/dup.md".into(),
            size_bytes: 2,
            sha256: sha256_hex(b"hi"),
            kind: AgentCapsuleFileKind::BrainArtifact,
        };
        let dup_manifest = sample_manifest(
            AgentRuntime::Agy,
            sha256_hex(&dup_blob),
            4,
            dup_blob.len() as u64,
            vec![entry.clone(), entry],
        );
        assert!(unpack_and_verify_capsule_payload(&dup_manifest, &dup_blob).is_err());

        // 2. Spoofed 200 MiB file length with tiny truncated body fails fast without 200 MiB alloc
        let huge_dlen: u64 = 200 * 1024 * 1024;
        let mut enc2 = GzEncoder::new(Vec::new(), Compression::default());
        enc2.write_all(&[ARCHIVE_FORMAT_VERSION]).unwrap();
        enc2.write_all(&1u32.to_le_bytes()).unwrap();
        let p = b"transcript.jsonl";
        enc2.write_all(&(p.len() as u32).to_le_bytes()).unwrap();
        enc2.write_all(p).unwrap();
        enc2.write_all(&huge_dlen.to_le_bytes()).unwrap();
        enc2.write_all(b"short-body").unwrap();
        let spoof_blob = enc2.finish().unwrap();
        let spoof_manifest = sample_manifest(
            AgentRuntime::Claude,
            sha256_hex(&spoof_blob),
            huge_dlen,
            spoof_blob.len() as u64,
            vec![AgentCapsuleFileEntry {
                logical_path: "transcript.jsonl".into(),
                size_bytes: huge_dlen,
                sha256: sha256_hex(b"short-body"),
                kind: AgentCapsuleFileKind::TranscriptJsonl,
            }],
        );
        let err = unpack_and_verify_capsule_payload(&spoof_manifest, &spoof_blob).unwrap_err();
        assert!(err.contains("EOF"), "expected unexpected EOF error, got: {err}");
    }
}

//! Provider-agnostic Cloud Sync Vault & In-Memory Daemon Notes Engine.
//!
//! Architectural model:
//! - **Clients** (Desktop, Mac, Android) own local synced copies of notes (`.md`), twin
//!   `.context` files, FigJam boards (`.board.json`), and SpecFlow state (`.specflow/state.json`),
//!   syncing through whichever [`CloudVaultProvider`] is configured (Google Drive today; Apple
//!   iCloud / CloudKit, OneDrive, S3, or client-relay plugins later).
//! - **Worker daemons** (e.g. homelab) NEVER persist user notes onto machine disk when a cloud
//!   vault provider is active. Instead, agent MCP tools (`notes_*`, `specflow_*`) and daemon API
//!   endpoints read/write **in memory** through [`CloudVaultManager`] -> active
//!   [`CloudVaultProvider`], broadcasting SSE events so open clients pull immediately.
//! - **Local-only mode** (`StorageBackendKind::Local`) continues using disk-backed [`crate::notes`]
//!   and [`crate::specflow`] unchanged.

use std::collections::{BTreeMap, BTreeSet, HashMap};
#[cfg(test)]
use std::path::Path;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use metrodeck_protocol::{SetupSyncBundle, StorageBackendKind};
use serde_json::{json, Value};
use tokio::sync::{Mutex as AsyncMutex, RwLock as AsyncRwLock};
use uuid::Uuid;

use crate::notes::{
    context_path_for_spec, emit_notes_file_updated, emit_notes_tree_changed, sanitize_rel_path,
    CheckNoteItemRequest, MoveNoteEntryRequest, NoteCheckpointRequest, NoteDiffLine,
    NoteFileResponse, NoteHistoryResponse, NoteTreeEntry, NoteVersionItem, NoteWriteError,
    NotesTreeResponse, RestoreNoteRequest, UndoNoteRequest, WriteNoteRequest,
};
use crate::specflow::{
    apply_comment_mutation_in_memory, apply_memory_save_in_memory, apply_specflow_delete_in_memory,
    apply_specflow_move_in_memory, emit_specflow_state_updated, finalize_specflow_state_for_save,
    is_syncable_notes_rel_path, merge_specflow_state_json, parse_and_migrate_specflow_state,
    validate_spec_rel_path, SpecFlowCommentCard, SpecFlowCommentMutationRequest,
    SpecFlowContextResponse, SpecFlowContextWriteRequest, SpecFlowDomainMemory,
    SpecFlowMemorySaveRequest, SpecFlowSaveError, SpecFlowState, SPECFLOW_STATE_REL_PATH,
};
use crate::state::AppState;
use crate::storage_sync::{
    bundle_ids_newest_first, drive_get_with_refresh, get_storage_config, scan_for_secrets,
    GOOGLE_DRIVE_BUNDLE_NAME, GOOGLE_DRIVE_SESSION_EXPIRED_ERR, MAX_DRIVE_BUNDLE_JSON_BYTES,
    MAX_DRIVE_LIST_JSON_BYTES,
};

const CLOUD_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_IN_MEMORY_VERSIONS_PER_NOTE: usize = 50;
pub(crate) const MAX_NOTE_CONTENT_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_NOTES_TOTAL: usize = 5_000;
pub(crate) const MAX_FOLDERS_TOTAL: usize = 2_000;
pub(crate) const MAX_VERSION_HISTORY_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const GLOBAL_PROJECT_KEY: &str = "__global__";
pub const LEGACY_DISK_MIGRATION_SETTING_KEY: &str = "legacy_disk_notes_migrated_at";

/// Provider-agnostic contract for external cloud sync vaults (Google Drive, Apple iCloud/CloudKit,
/// OneDrive, S3, or future client-relayed providers).
#[async_trait]
pub trait CloudVaultProvider: Send + Sync {
    /// Stable provider identifier (e.g. `"google_drive"`, `"apple_icloud"`, `"onedrive"`).
    fn provider_id(&self) -> &'static str;

    /// Human-readable provider label.
    fn display_name(&self) -> &'static str;

    /// Whether this provider currently has usable credentials / configuration on this daemon.
    async fn is_configured(&self, state: &AppState) -> bool;

    /// Cheap metadata check returning an opaque remote revision string (e.g. Drive `modifiedTime`
    /// or CloudKit change tag). Returning `Ok(None)` indicates no remote bundle exists yet.
    async fn stat_remote_revision(&self, state: &AppState) -> Result<Option<String>, String>;

    /// Pull the latest remote `SetupSyncBundle` along with its opaque remote revision.
    /// Returns `Ok(None)` if no remote bundle exists yet.
    async fn pull_bundle(
        &self,
        state: &AppState,
    ) -> Result<Option<(SetupSyncBundle, String)>, String>;

    /// Push a secret-free `SetupSyncBundle` to the cloud provider, returning the new opaque revision.
    async fn push_bundle(
        &self,
        state: &AppState,
        bundle: &SetupSyncBundle,
    ) -> Result<String, String>;
}

/// Google Drive `appDataFolder` implementation of [`CloudVaultProvider`].
pub struct GoogleDriveVaultProvider;

#[async_trait]
impl CloudVaultProvider for GoogleDriveVaultProvider {
    fn provider_id(&self) -> &'static str {
        "google_drive"
    }

    fn display_name(&self) -> &'static str {
        "Google Drive"
    }

    async fn is_configured(&self, state: &AppState) -> bool {
        let cfg = get_storage_config(state);
        if cfg.backend != StorageBackendKind::GoogleDrive
            && !(cfg.backend == StorageBackendKind::CloudVault
                && cfg.cloud_provider.as_deref() == Some("google_drive"))
        {
            return false;
        }
        crate::account_sync::load_fresh_google_drive_token(state, false)
            .await
            .is_some()
    }

    async fn stat_remote_revision(&self, state: &AppState) -> Result<Option<String>, String> {
        let Some(mut access_token) =
            crate::account_sync::load_fresh_google_drive_token(state, false).await
        else {
            if crate::account_sync::has_linked_google_account(state) {
                return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
            }
            return Ok(None);
        };
        let client =
            crate::net_security::build_remote_http_client(Duration::from_secs(12))?;
        let list_url = format!(
            "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27{GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id,modifiedTime)"
        );
        let resp = drive_get_with_refresh(state, &client, &list_url, &mut access_token)
            .await
            .map_err(|e| format!("Google Drive stat failed: {e}"))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive stat returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        if !resp.status().is_success() {
            return Err(format!("Google Drive stat returned HTTP {}", resp.status()));
        }
        let bytes =
            crate::net_security::read_bounded_response_bytes(resp, MAX_DRIVE_LIST_JSON_BYTES)
                .await
                .map_err(|e| format!("Google Drive stat read failed: {e}"))?;
        let listing: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Google Drive stat invalid JSON: {e}"))?;
        let newest = listing
            .get("files")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first());
        let Some(entry) = newest else {
            return Ok(None);
        };
        let fid = entry.get("id").and_then(Value::as_str).unwrap_or("");
        let mtime = entry.get("modifiedTime").and_then(Value::as_str).unwrap_or("");
        if fid.is_empty() && mtime.is_empty() {
            Ok(None)
        } else {
            Ok(Some(format!("{fid}:{mtime}")))
        }
    }

    async fn pull_bundle(
        &self,
        state: &AppState,
    ) -> Result<Option<(SetupSyncBundle, String)>, String> {
        let Some(mut access_token) =
            crate::account_sync::load_fresh_google_drive_token(state, false).await
        else {
            if crate::account_sync::has_linked_google_account(state) {
                return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
            }
            return Ok(None);
        };
        let client =
            crate::net_security::build_remote_http_client(Duration::from_secs(15))?;
        let list_url = format!(
            "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27{GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id,name,modifiedTime)"
        );
        let list_resp = drive_get_with_refresh(state, &client, &list_url, &mut access_token)
            .await
            .map_err(|e| format!("Google Drive list failed: {e}"))?;
        if list_resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive list returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        if !list_resp.status().is_success() {
            return Err(format!("Google Drive list returned HTTP {}", list_resp.status()));
        }
        let list_bytes =
            crate::net_security::read_bounded_response_bytes(list_resp, MAX_DRIVE_LIST_JSON_BYTES)
                .await
                .map_err(|e| format!("Google Drive list response read failed: {e}"))?;
        let listing: Value = serde_json::from_slice(&list_bytes)
            .map_err(|e| format!("Google Drive list invalid JSON: {e}"))?;
        let remote_ids = bundle_ids_newest_first(&listing);
        let Some(first_id) = remote_ids.first().cloned() else {
            return Ok(None);
        };
        let modified_time = listing
            .get("files")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|f| f.get("id").and_then(Value::as_str) == Some(first_id.as_str()))
                    .and_then(|f| f.get("modifiedTime").and_then(Value::as_str))
            })
            .unwrap_or("")
            .to_string();

        let valid_fid = crate::net_security::validate_url_path_segment("drive_file_id", &first_id)
            .map_err(|e| format!("invalid Google Drive file_id: {e}"))?;
        let dl_url = format!("https://www.googleapis.com/drive/v3/files/{valid_fid}?alt=media");
        let dl_resp = drive_get_with_refresh(state, &client, &dl_url, &mut access_token)
            .await
            .map_err(|e| format!("Google Drive download failed: {e}"))?;
        if dl_resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if dl_resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive download returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        if !dl_resp.status().is_success() {
            return Err(format!("Google Drive download returned HTTP {}", dl_resp.status()));
        }
        let dl_bytes =
            crate::net_security::read_bounded_response_bytes(dl_resp, MAX_DRIVE_BUNDLE_JSON_BYTES)
                .await
                .map_err(|e| format!("Google Drive bundle download failed: {e}"))?;
        let raw_bundle: Value = serde_json::from_slice(&dl_bytes)
            .map_err(|e| format!("Google Drive bundle invalid JSON: {e}"))?;
        let (bundle, _) = crate::account_sync::migrate_setup_sync_bundle(raw_bundle)
            .map_err(|e| format!("Google Drive bundle migration failed: {e}"))?;
        Ok(Some((bundle, format!("{first_id}:{modified_time}"))))
    }

    async fn push_bundle(
        &self,
        state: &AppState,
        bundle: &SetupSyncBundle,
    ) -> Result<String, String> {
        let Some(mut access_token) =
            crate::account_sync::load_fresh_google_drive_token(state, false).await
        else {
            if crate::account_sync::has_linked_google_account(state) {
                return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
            }
            return Err("No Google Drive OAuth token configured".to_string());
        };
        let bundle_json = serde_json::to_string_pretty(bundle).map_err(|e| e.to_string())?;
        if bundle_json.len() > MAX_DRIVE_BUNDLE_JSON_BYTES {
            return Err(format!(
                "sync bundle size ({} bytes) exceeds maximum allowed size ({MAX_DRIVE_BUNDLE_JSON_BYTES} bytes)",
                bundle_json.len()
            ));
        }
        scan_for_secrets(&bundle_json)?;

        let client =
            crate::net_security::build_remote_http_client(Duration::from_secs(15))?;
        let list_url = format!(
            "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27{GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id,modifiedTime)"
        );
        let list_resp = drive_get_with_refresh(state, &client, &list_url, &mut access_token)
            .await
            .map_err(|e| format!("Google Drive list failed before push: {e}"))?;
        if list_resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive list before push returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        if !list_resp.status().is_success() {
            return Err(format!("Google Drive list before push returned HTTP {}", list_resp.status()));
        }
        let list_bytes =
            crate::net_security::read_bounded_response_bytes(list_resp, MAX_DRIVE_LIST_JSON_BYTES)
                .await
                .map_err(|e| format!("Google Drive list read failed: {e}"))?;
        let listing: Value = serde_json::from_slice(&list_bytes)
            .map_err(|e| format!("Google Drive list invalid JSON: {e}"))?;
        let existing_id = bundle_ids_newest_first(&listing).into_iter().next();

        if let Some(fid) = existing_id {
            let valid_fid = crate::net_security::validate_url_path_segment("drive_file_id", &fid)
                .map_err(|e| format!("invalid Google Drive file_id: {e}"))?;
            let patch_url = format!(
                "https://www.googleapis.com/upload/drive/v3/files/{valid_fid}?uploadType=media&fields=id,modifiedTime"
            );
            let mut resp = client
                .patch(&patch_url)
                .bearer_auth(&access_token)
                .header("Content-Type", "application/json")
                .body(bundle_json.clone())
                .send()
                .await
                .map_err(|e| format!("Google Drive patch failed: {e}"))?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                if let Some(refreshed) =
                    crate::account_sync::load_fresh_google_drive_token(state, true).await
                {
                    access_token = refreshed;
                    resp = client
                        .patch(&patch_url)
                        .bearer_auth(&access_token)
                        .header("Content-Type", "application/json")
                        .body(bundle_json.clone())
                        .send()
                        .await
                        .map_err(|e| format!("Google Drive patch retry failed: {e}"))?;
                }
            }
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                crate::account_sync::invalidate_google_drive_vault_token(
                    state,
                    "Google Drive patch returned HTTP 401 Unauthorized after token refresh",
                );
                return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
            }
            if resp.status().is_success() {
                let bytes = crate::net_security::read_bounded_response_bytes(
                    resp,
                    MAX_DRIVE_LIST_JSON_BYTES,
                )
                .await
                .unwrap_or_default();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let mtime = body
                    .get("modifiedTime")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                return Ok(format!("{fid}:{mtime}"));
            }
            if resp.status() != reqwest::StatusCode::NOT_FOUND {
                let st = resp.status();
                let err_bytes =
                    crate::net_security::read_bounded_response_bytes(resp, 64 * 1024)
                        .await
                        .unwrap_or_default();
                let err_txt = String::from_utf8_lossy(&err_bytes);
                return Err(format!(
                    "Google Drive patch failed (HTTP {st}): {}",
                    err_txt.trim()
                ));
            }
        }

        // Create fresh file inside appDataFolder
        let boundary = format!("ae_cloud_vault_{}", Uuid::new_v4().simple());
        let meta = json!({
            "name": GOOGLE_DRIVE_BUNDLE_NAME,
            "parents": ["appDataFolder"],
            "mimeType": "application/json",
        });
        let multipart_body = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{boundary}\r\nContent-Type: application/json\r\n\r\n{}\r\n--{boundary}--\r\n",
            meta, bundle_json
        );
        let mut resp = client
            .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,modifiedTime")
            .bearer_auth(&access_token)
            .header(
                "Content-Type",
                format!("multipart/related; boundary={boundary}"),
            )
            .body(multipart_body.clone())
            .send()
            .await
            .map_err(|e| format!("Google Drive create failed: {e}"))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            if let Some(refreshed) =
                crate::account_sync::load_fresh_google_drive_token(state, true).await
            {
                access_token = refreshed;
                resp = client
                    .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,modifiedTime")
                    .bearer_auth(&access_token)
                    .header(
                        "Content-Type",
                        format!("multipart/related; boundary={boundary}"),
                    )
                    .body(multipart_body)
                    .send()
                    .await
                    .map_err(|e| format!("Google Drive create retry failed: {e}"))?;
            }
        }
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive create returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        if !resp.status().is_success() {
            let st = resp.status();
            let err_bytes = crate::net_security::read_bounded_response_bytes(resp, 64 * 1024)
                .await
                .unwrap_or_default();
            let err_txt = String::from_utf8_lossy(&err_bytes);
            return Err(format!(
                "Google Drive create failed (HTTP {st}): {}",
                err_txt.trim()
            ));
        }
        let bytes =
            crate::net_security::read_bounded_response_bytes(resp, MAX_DRIVE_LIST_JSON_BYTES)
                .await
                .unwrap_or_default();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let fid = body
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("appdata-bundle");
        let mtime = body
            .get("modifiedTime")
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(format!("{fid}:{mtime}"))
    }
}

#[derive(Debug, Clone)]
struct InMemoryNoteVersion {
    version: usize,
    version_id: String,
    rel_path: String,
    created_at: DateTime<Utc>,
    author_kind: String,
    author_label: String,
    session_id: Option<String>,
    runtime: Option<String>,
    summary: String,
    added_lines: usize,
    removed_lines: usize,
    content: String,
}

#[derive(Debug, Default, Clone)]
pub struct CloudNotesSnapshot {
    pub notes: BTreeMap<String, BTreeMap<String, String>>,
    pub note_meta: BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    pub note_tombstones: BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    /// Explicit empty folders tracked in memory per project.
    folders: BTreeMap<String, BTreeSet<String>>,
    /// In-memory bounded version history per project -> rel_path.
    versions: BTreeMap<String, BTreeMap<String, Vec<InMemoryNoteVersion>>>,
    pub remote_revision: Option<String>,
    pub last_checked_at: Option<Instant>,
    pub legacy_disk_seeded: bool,
}

/// Manages registered [`CloudVaultProvider`] adapters and the zero-disk in-memory notes/SpecFlow
/// cache for daemon MCP tools & API endpoints.
pub struct CloudVaultManager {
    providers: StdRwLock<HashMap<String, Arc<dyn CloudVaultProvider>>>,
    override_provider: StdRwLock<Option<Arc<dyn CloudVaultProvider>>>,
    snapshot: AsyncRwLock<CloudNotesSnapshot>,
    write_lock: AsyncMutex<()>,
}

impl Default for CloudVaultManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudVaultManager {
    pub fn new() -> Self {
        let mut providers: HashMap<String, Arc<dyn CloudVaultProvider>> = HashMap::new();
        let gdrive: Arc<dyn CloudVaultProvider> = Arc::new(GoogleDriveVaultProvider);
        providers.insert(gdrive.provider_id().to_string(), gdrive);
        Self {
            providers: StdRwLock::new(providers),
            override_provider: StdRwLock::new(None),
            snapshot: AsyncRwLock::new(CloudNotesSnapshot::default()),
            write_lock: AsyncMutex::new(()),
        }
    }

    /// Register a new cloud storage provider adapter (e.g. Apple iCloud/CloudKit, OneDrive, S3).
    pub fn register_provider(&self, provider: Arc<dyn CloudVaultProvider>) {
        let mut guard = self.providers.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(provider.provider_id().to_string(), provider);
    }

    /// Override the active cloud vault provider (primarily for unit tests or enterprise plugins).
    pub fn set_override_provider(&self, provider: Option<Arc<dyn CloudVaultProvider>>) {
        let mut guard = self.override_provider.write().unwrap_or_else(|e| e.into_inner());
        *guard = provider;
    }

    /// Resolve the active [`CloudVaultProvider`] when this daemon is configured for cloud vault
    /// sync. Returns `None` in local-only / git / replicated-dir / homelab-peer modes.
    pub fn active_provider(&self, state: &AppState) -> Option<Arc<dyn CloudVaultProvider>> {
        if let Some(p) = self
            .override_provider
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(p);
        }
        let cfg = get_storage_config(state);
        if !cfg.backend.is_cloud_vault() {
            return None;
        }
        let provider_id = cfg
            .cloud_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("google_drive");
        let guard = self.providers.read().unwrap_or_else(|e| e.into_inner());
        guard.get(provider_id).cloned()
    }

    /// True when notes & SpecFlow state are managed in-memory via a cloud vault provider instead
    /// of being persisted onto this daemon's disk.
    pub fn is_cloud_notes_mode(&self, state: &AppState) -> bool {
        self.active_provider(state).is_some()
    }

    /// Acquire the exclusive cloud vault write/sync lock (used to serialize note/SpecFlow writes
    /// with full Google Drive / CloudVault sync cycles).
    pub(crate) async fn lock_write(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    /// Record the latest pulled/pushed remote revision in the in-memory snapshot.
    pub(crate) async fn set_remote_revision(&self, rev: String) {
        let mut guard = self.snapshot.write().await;
        guard.remote_revision = Some(rev);
        guard.last_checked_at = Some(Instant::now());
    }

    /// Async export of current in-memory notes, metadata, and tombstones for inclusion in
    /// `SetupSyncBundle` (never returns silently empty maps on lock contention).
    pub async fn export_snapshot(
        &self,
    ) -> (
        BTreeMap<String, BTreeMap<String, String>>,
        BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
        BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    ) {
        let guard = self.snapshot.read().await;
        (
            guard.notes.clone(),
            guard.note_meta.clone(),
            guard.note_tombstones.clone(),
        )
    }

    /// Fallible non-blocking export for synchronous contexts; returns `Err` on lock contention
    /// instead of silently returning empty maps that could wipe cloud state.
    pub fn try_export_snapshot(
        &self,
    ) -> Result<
        (
            BTreeMap<String, BTreeMap<String, String>>,
            BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
            BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
        ),
        String,
    > {
        let guard = self
            .snapshot
            .try_read()
            .map_err(|_| "cloud vault snapshot lock contended; refusing empty export".to_string())?;
        Ok((
            guard.notes.clone(),
            guard.note_meta.clone(),
            guard.note_tombstones.clone(),
        ))
    }

    /// Fallible non-blocking merge for synchronous contexts; returns `Err` on lock contention
    /// instead of silently dropping remote updates.
    pub fn try_merge_remote_notes_in_memory(
        &self,
        remote_notes: &BTreeMap<String, BTreeMap<String, String>>,
        remote_meta: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
        remote_tombstones: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
        fallback_exported_at: DateTime<Utc>,
    ) -> Result<usize, String> {
        let mut guard = self
            .snapshot
            .try_write()
            .map_err(|_| "cloud vault snapshot lock contended; refusing to drop remote notes".to_string())?;
        let snap = &mut *guard;
        Ok(merge_notes_maps_with_versions(
            snap,
            remote_notes,
            remote_meta,
            remote_tombstones,
            fallback_exported_at,
        ))
    }

    /// Async merge of remote bundle notes into memory (ZERO disk writes).
    pub async fn merge_remote_notes_in_memory(
        &self,
        remote_notes: &BTreeMap<String, BTreeMap<String, String>>,
        remote_meta: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
        remote_tombstones: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
        fallback_exported_at: DateTime<Utc>,
    ) -> usize {
        let mut guard = self.snapshot.write().await;
        let snap = &mut *guard;
        merge_notes_maps_with_versions(
            snap,
            remote_notes,
            remote_meta,
            remote_tombstones,
            fallback_exported_at,
        )
    }

    /// Returns true once legacy daemon disk notes have been successfully merged and pushed to
    /// the configured cloud vault provider (persisted in SQLite across daemon restarts).
    pub fn is_legacy_disk_migration_completed(&self, state: &AppState) -> bool {
        state
            .store
            .get_system_setting::<String>(LEGACY_DISK_MIGRATION_SETTING_KEY)
            .ok()
            .flatten()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }

    /// Persist completion of the one-time legacy disk notes migration AFTER a cloud push succeeds
    /// so future daemon restarts never re-import old disk backups, while failed first pushes still retry.
    pub async fn mark_legacy_disk_migration_completed(&self, state: &AppState) {
        if !self.is_legacy_disk_migration_completed(state) {
            let _ = state
                .store
                .set_system_setting(LEGACY_DISK_MIGRATION_SETTING_KEY, &Utc::now().to_rfc3339());
        }
        let mut guard = self.snapshot.write().await;
        guard.legacy_disk_seeded = true;
    }

    /// One-time read-only migration: if this daemon has not yet completed cloud migration and still
    /// has legacy disk notes (e.g. edits made while the cloud token was expired), LWW-merge them
    /// into memory using per-file timestamps + SpecFlow semantic merge — WITHOUT ever writing new
    /// files back to disk. Only marked completed once a cloud push succeeds.
    pub async fn seed_legacy_disk_notes_once(&self, state: &AppState) {
        if self.is_legacy_disk_migration_completed(state) {
            let mut guard = self.snapshot.write().await;
            guard.legacy_disk_seeded = true;
            return;
        }
        {
            let guard = self.snapshot.read().await;
            if guard.legacy_disk_seeded {
                return;
            }
        }
        let projects = state.store.list_projects().unwrap_or_default();
        let (disk_notes, disk_meta) =
            crate::account_sync::collect_disk_notes_readonly(state, &projects);
        let mut guard = self.snapshot.write().await;
        if guard.legacy_disk_seeded {
            return;
        }
        guard.legacy_disk_seeded = true;
        if disk_notes.is_empty() {
            return;
        }
        let snap = &mut *guard;
        let empty_tombstones = BTreeMap::new();
        // LWW-merge legacy disk files into memory:
        // - Newer local disk edits (e.g. made while Drive token was expired) WIN over stale cloud copies.
        // - `.specflow/state.json` merges semantically by revision + union of specs/comments/memory.
        // - Newer cloud copies and newer cloud tombstones are never overwritten by stale disk files.
        let merged = merge_notes_maps(
            &mut snap.notes,
            &mut snap.note_meta,
            &mut snap.note_tombstones,
            &disk_notes,
            &disk_meta,
            &empty_tombstones,
            DateTime::UNIX_EPOCH,
        );
        if merged > 0 {
            tracing::info!(
                merged_notes = merged,
                "seeded legacy daemon disk notes into in-memory cloud vault for one-time migration"
            );
        }
    }

    /// Ensure our in-memory snapshot reflects the latest remote cloud bundle (using a cheap
    /// revision stat check when cached recently).
    pub async fn ensure_fresh(&self, state: &AppState, force: bool) -> Result<(), String> {
        let Some(provider) = self.active_provider(state) else {
            return Ok(());
        };
        if !force {
            let guard = self.snapshot.read().await;
            if let Some(checked) = guard.last_checked_at {
                if checked.elapsed() < CLOUD_CACHE_TTL {
                    return Ok(());
                }
            }
        }

        let current_rev = {
            let guard = self.snapshot.read().await;
            guard.remote_revision.clone()
        };

        let remote_rev = provider.stat_remote_revision(state).await?;
        let needs_pull = force || current_rev.is_none() || remote_rev != current_rev;

        if needs_pull {
            if let Some((bundle, pulled_rev)) = provider.pull_bundle(state).await? {
                let mut guard = self.snapshot.write().await;
                let snap = &mut *guard;
                merge_notes_maps_with_versions(
                    snap,
                    &bundle.notes,
                    &bundle.note_meta,
                    &bundle.note_tombstones,
                    bundle.exported_at,
                );
                snap.remote_revision = Some(pulled_rev);
                snap.last_checked_at = Some(Instant::now());
            } else {
                let mut guard = self.snapshot.write().await;
                guard.last_checked_at = Some(Instant::now());
            }
        } else {
            let mut guard = self.snapshot.write().await;
            guard.last_checked_at = Some(Instant::now());
        }

        self.seed_legacy_disk_notes_once(state).await;
        Ok(())
    }

    /// Atomically pull-merge-push our in-memory cloud notes state to the active provider so
    /// concurrent edits from client devices (Mac/Desktop/Android) are never clobbered.
    async fn flush_to_provider_unlocked(&self, state: &AppState) -> Result<(), String> {
        let Some(provider) = self.active_provider(state) else {
            return Ok(());
        };
        // 1. Pull latest remote bundle first and merge non-destructively with our local mutations.
        let mut base_bundle = match provider.pull_bundle(state).await? {
            Some((remote, _)) => {
                let mut guard = self.snapshot.write().await;
                let snap = &mut *guard;
                merge_notes_maps_with_versions(
                    snap,
                    &remote.notes,
                    &remote.note_meta,
                    &remote.note_tombstones,
                    remote.exported_at,
                );
                remote
            }
            None => crate::account_sync::build_sync_bundle_pub_async(state).await,
        };

        // 2. Attach merged notes, metadata, and tombstones onto the bundle (preserving remote
        //    projects/tasks/infras/preferences).
        {
            let guard = self.snapshot.read().await;
            base_bundle.notes = guard.notes.clone();
            base_bundle.note_meta = guard.note_meta.clone();
            base_bundle.note_tombstones = guard.note_tombstones.clone();
            base_bundle.exported_at = Utc::now();
        }

        // 3. Enforce max bundle size BEFORE uploading so a push can never permanently brick pulls.
        let serialized_len = serde_json::to_string_pretty(&base_bundle)
            .map_err(|e| e.to_string())?
            .len();
        if serialized_len > MAX_DRIVE_BUNDLE_JSON_BYTES {
            return Err(format!(
                "sync bundle size ({serialized_len} bytes) exceeds maximum allowed size ({MAX_DRIVE_BUNDLE_JSON_BYTES} bytes)"
            ));
        }

        // 4. Push back to the active cloud provider.
        let new_rev = provider.push_bundle(state, &base_bundle).await?;
        {
            let mut guard = self.snapshot.write().await;
            guard.remote_revision = Some(new_rev);
            guard.last_checked_at = Some(Instant::now());
        }
        self.mark_legacy_disk_migration_completed(state).await;
        Ok(())
    }

    fn root_label(&self, state: &AppState, project_id: Option<&str>) -> String {
        let pid = project_key(project_id);
        let provider_id = self
            .active_provider(state)
            .map(|p| p.provider_id())
            .unwrap_or("cloud");
        format!("cloud://{provider_id}/{pid}")
    }

    // ---- In-memory Notes API (zero disk writes) ----

    pub async fn list_notes(
        &self,
        state: &AppState,
        project_id: Option<&str>,
    ) -> Result<NotesTreeResponse, String> {
        let pid_key = validated_project_key(state, project_id)?;
        self.ensure_fresh(state, false).await?;
        let root_dir = self.root_label(state, project_id);

        let guard = self.snapshot.read().await;
        let files = guard.notes.get(&pid_key);
        let meta = guard.note_meta.get(&pid_key);
        let explicit_folders = guard.folders.get(&pid_key);

        let mut folder_set: BTreeSet<String> = BTreeSet::new();
        if let Some(fs) = explicit_folders {
            for f in fs {
                add_parent_folders(f, &mut folder_set, true);
            }
        }

        let mut entries: Vec<NoteTreeEntry> = Vec::new();
        let mut has_visible_file = false;
        if let Some(map) = files {
            for rel_path in map.keys() {
                if rel_path.starts_with('.') || rel_path == SPECFLOW_STATE_REL_PATH {
                    continue;
                }
                has_visible_file = true;
                add_parent_folders(rel_path, &mut folder_set, false);
                let name = rel_path.rsplit('/').next().unwrap_or(rel_path).to_string();
                let updated_at = meta.and_then(|m| m.get(rel_path).copied());
                entries.push(NoteTreeEntry {
                    name,
                    rel_path: rel_path.clone(),
                    abs_path: format!("{root_dir}/{rel_path}"),
                    kind: "file".to_string(),
                    updated_at,
                });
            }
        }

        for folder in folder_set {
            let name = folder.rsplit('/').next().unwrap_or(&folder).to_string();
            entries.push(NoteTreeEntry {
                name,
                rel_path: folder.clone(),
                abs_path: format!("{root_dir}/{folder}"),
                kind: "folder".to_string(),
                updated_at: None,
            });
        }

        // If vault is completely empty and Scratchpad.md wasn't explicitly deleted, show a virtual Scratchpad.md
        if !has_visible_file && entries.is_empty() {
            let scratch_tombstoned = guard
                .note_tombstones
                .get(&pid_key)
                .map(|m| m.contains_key("Scratchpad.md"))
                .unwrap_or(false);
            if !scratch_tombstoned {
                entries.push(NoteTreeEntry {
                    name: "Scratchpad.md".to_string(),
                    rel_path: "Scratchpad.md".to_string(),
                    abs_path: format!("{root_dir}/Scratchpad.md"),
                    kind: "file".to_string(),
                    updated_at: None,
                });
            }
        }

        entries.sort_by(|a, b| {
            let ka = if a.kind == "folder" { 0 } else { 1 };
            let kb = if b.kind == "folder" { 0 } else { 1 };
            ka.cmp(&kb)
                .then_with(|| a.rel_path.to_lowercase().cmp(&b.rel_path.to_lowercase()))
        });

        Ok(NotesTreeResponse {
            project_id: project_id.map(str::to_string),
            root_dir,
            entries,
        })
    }

    pub async fn read_note(
        &self,
        state: &AppState,
        project_id: Option<&str>,
        raw_path: &str,
    ) -> Result<NoteFileResponse, String> {
        let pid_key = validated_project_key(state, project_id)?;
        self.ensure_fresh(state, false).await?;
        let rel = sanitize_rel_path(raw_path, true)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !is_syncable_notes_rel_path(&rel_str) || rel_str == SPECFLOW_STATE_REL_PATH {
            return Err("invalid note path".into());
        }
        let root_dir = self.root_label(state, project_id);

        let guard = self.snapshot.read().await;
        let content_opt = guard
            .notes
            .get(&pid_key)
            .and_then(|m| m.get(&rel_str))
            .cloned();

        let content = match content_opt {
            Some(c) => c,
            None => {
                // Match disk behavior: Scratchpad.md reads as empty if vault has no visible files yet.
                if rel_str == "Scratchpad.md"
                    && !guard
                        .note_tombstones
                        .get(&pid_key)
                        .map(|m| m.contains_key("Scratchpad.md"))
                        .unwrap_or(false)
                {
                    String::new()
                } else {
                    return Err(format!("note '{}' not found in vault", rel_str));
                }
            }
        };

        let updated_at = guard
            .note_meta
            .get(&pid_key)
            .and_then(|m| m.get(&rel_str).copied());
        let versions = guard
            .versions
            .get(&pid_key)
            .and_then(|m| m.get(&rel_str));
        let version_count = versions
            .and_then(|v| v.last().map(|last| last.version))
            .unwrap_or(1);
        let latest = versions.and_then(|v| v.last());

        Ok(NoteFileResponse {
            rel_path: rel_str.clone(),
            abs_path: format!("{root_dir}/{rel_str}"),
            root_dir,
            content,
            updated_at,
            version_count,
            latest_author_kind: latest.map(|v| v.author_kind.clone()),
            latest_author_label: latest.map(|v| v.author_label.clone()),
        })
    }

    pub async fn write_note_checked(
        &self,
        state: &AppState,
        req: &WriteNoteRequest,
    ) -> Result<NoteFileResponse, NoteWriteError> {
        let pid_key = validated_project_key(state, req.project_id.as_deref())
            .map_err(NoteWriteError::Other)?;
        let rel = sanitize_rel_path(&req.path, true).map_err(NoteWriteError::Other)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !is_syncable_notes_rel_path(&rel_str) || rel_str == SPECFLOW_STATE_REL_PATH {
            return Err(NoteWriteError::Other("invalid note path".into()));
        }
        if req.content.len() > MAX_NOTE_CONTENT_BYTES {
            return Err(NoteWriteError::Other(format!(
                "note content exceeds maximum allowed size of {MAX_NOTE_CONTENT_BYTES} bytes"
            )));
        }
        scan_for_secrets(&req.content).map_err(NoteWriteError::Other)?;

        let _write_guard = self.write_lock.lock().await;
        self.ensure_fresh(state, true)
            .await
            .map_err(NoteWriteError::Other)?;

        let root_dir = self.root_label(state, req.project_id.as_deref());
        let now = Utc::now();

        let (prior_snapshot, version_count, author_kind, author_label) = {
            let mut guard = self.snapshot.write().await;
            let prev_content = guard
                .notes
                .get(&pid_key)
                .and_then(|m| m.get(&rel_str))
                .cloned();
            if prev_content.is_none() && total_note_count(&guard.notes) >= MAX_NOTES_TOTAL {
                return Err(NoteWriteError::Other(format!(
                    "cloud vault note limit ({MAX_NOTES_TOTAL}) reached"
                )));
            }
            let current_version = guard
                .versions
                .get(&pid_key)
                .and_then(|m| m.get(&rel_str))
                .and_then(|v| v.last().map(|last| last.version))
                .unwrap_or(if prev_content.is_some() { 1 } else { 0 });

            if let Some(expected) = req.base_version {
                if current_version != expected {
                    let latest = guard
                        .versions
                        .get(&pid_key)
                        .and_then(|m| m.get(&rel_str))
                        .and_then(|v| v.last());
                    return Err(NoteWriteError::Conflict {
                        rel_path: rel_str.clone(),
                        current_version,
                        base_version: expected,
                        current_content: prev_content.unwrap_or_default(),
                        latest_author_label: latest.map(|v| v.author_label.clone()),
                        message: format!(
                            "Note '{rel_str}' changed since version {expected} (current version is {current_version})"
                        ),
                    });
                }
            }

            let prior_snapshot = guard.clone();

            guard
                .notes
                .entry(pid_key.clone())
                .or_default()
                .insert(rel_str.clone(), req.content.clone());
            guard
                .note_meta
                .entry(pid_key.clone())
                .or_default()
                .insert(rel_str.clone(), now);
            // Clear any older tombstone on re-create.
            if let Some(tombs) = guard.note_tombstones.get_mut(&pid_key) {
                tombs.remove(&rel_str);
            }

            let author_kind = req
                .author_kind
                .clone()
                .unwrap_or_else(|| "user".to_string());
            let author_label = req.author_label.clone().unwrap_or_else(|| {
                if author_kind == "session" {
                    "Agent Session".to_string()
                } else {
                    "You".to_string()
                }
            });
            let (added_lines, removed_lines) =
                count_line_delta(prev_content.as_deref().unwrap_or(""), &req.content);
            let next_ver = current_version + 1;
            let versions_vec = guard
                .versions
                .entry(pid_key.clone())
                .or_default()
                .entry(rel_str.clone())
                .or_default();
            versions_vec.push(InMemoryNoteVersion {
                version: next_ver,
                version_id: format!("v-{}", Uuid::new_v4().simple()),
                rel_path: rel_str.clone(),
                created_at: now,
                author_kind: author_kind.clone(),
                author_label: author_label.clone(),
                session_id: req.session_id.clone(),
                runtime: req.runtime.clone(),
                summary: req.summary.clone().unwrap_or_else(|| {
                    if prev_content.is_none() {
                        "Created note".to_string()
                    } else {
                        "Updated note".to_string()
                    }
                }),
                added_lines,
                removed_lines,
                content: req.content.clone(),
            });
            if versions_vec.len() > MAX_IN_MEMORY_VERSIONS_PER_NOTE {
                let excess = versions_vec.len() - MAX_IN_MEMORY_VERSIONS_PER_NOTE;
                versions_vec.drain(0..excess);
            }
            evict_version_history_to_budget(&mut guard.versions, MAX_VERSION_HISTORY_TOTAL_BYTES);
            (prior_snapshot, next_ver, author_kind, author_label)
        };

        if let Err(e) = self.flush_to_provider_unlocked(state).await {
            let mut guard = self.snapshot.write().await;
            *guard = prior_snapshot;
            return Err(NoteWriteError::Other(e));
        }

        emit_notes_file_updated(
            state,
            req.project_id.as_deref(),
            &rel_str,
            version_count,
            &author_kind,
        );

        Ok(NoteFileResponse {
            rel_path: rel_str.clone(),
            abs_path: format!("{root_dir}/{rel_str}"),
            root_dir,
            content: req.content.clone(),
            updated_at: Some(now),
            version_count,
            latest_author_kind: Some(author_kind),
            latest_author_label: Some(author_label),
        })
    }

    pub async fn check_note_item(
        &self,
        state: &AppState,
        req: &CheckNoteItemRequest,
    ) -> Result<NoteFileResponse, String> {
        let current = self
            .read_note(state, req.project_id.as_deref(), &req.path)
            .await?;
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
        self.write_note_checked(
            state,
            &WriteNoteRequest {
                project_id: req.project_id.clone(),
                path: current.rel_path,
                content: updated_lines.join("\n"),
                author_kind: Some(if is_session { "session" } else { "user" }.into()),
                author_label: Some(
                    req.author_label.clone().unwrap_or_else(|| {
                        if is_session {
                            "Agent Session".into()
                        } else {
                            "You".into()
                        }
                    }),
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
        .await
        .map_err(NoteWriteError::into_string)
    }

    pub async fn create_folder(
        &self,
        state: &AppState,
        project_id: Option<&str>,
        raw_path: &str,
    ) -> Result<NoteTreeEntry, String> {
        let pid_key = validated_project_key(state, project_id)?;
        let rel = sanitize_rel_path(raw_path, false)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str == SPECFLOW_STATE_REL_PATH || rel_str.starts_with('.') {
            return Err("invalid folder path".into());
        }
        let root_dir = self.root_label(state, project_id);
        {
            let mut guard = self.snapshot.write().await;
            let already_exists = guard
                .folders
                .get(&pid_key)
                .map(|fs| fs.contains(&rel_str))
                .unwrap_or(false);
            if !already_exists && total_folder_count(&guard.folders) >= MAX_FOLDERS_TOTAL {
                return Err(format!("cloud vault folder limit ({MAX_FOLDERS_TOTAL}) reached"));
            }
            guard
                .folders
                .entry(pid_key)
                .or_default()
                .insert(rel_str.clone());
        }
        emit_notes_tree_changed(state, project_id, "create_folder", &rel_str, None);
        Ok(NoteTreeEntry {
            name: rel_str.rsplit('/').next().unwrap_or(&rel_str).to_string(),
            rel_path: rel_str.clone(),
            abs_path: format!("{root_dir}/{rel_str}"),
            kind: "folder".to_string(),
            updated_at: Some(Utc::now()),
        })
    }

    pub async fn delete_entry(
        &self,
        state: &AppState,
        project_id: Option<&str>,
        raw_path: &str,
    ) -> Result<(), String> {
        let pid_key = validated_project_key(state, project_id)?;
        let rel = sanitize_rel_path(raw_path, false)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str == SPECFLOW_STATE_REL_PATH || rel_str.starts_with('.') {
            return Err("invalid delete path".into());
        }
        let _write_guard = self.write_lock.lock().await;
        self.ensure_fresh(state, true).await?;
        let now = Utc::now();

        let prior_snapshot = {
            let mut guard = self.snapshot.write().await;
            let prefix = format!("{}/", rel_str.trim_end_matches('/'));
            let exact_exists = guard
                .notes
                .get(&pid_key)
                .map(|m| m.contains_key(&rel_str))
                .unwrap_or(false);
            let has_nested = guard
                .notes
                .get(&pid_key)
                .map(|m| m.keys().any(|k| k.starts_with(&prefix)))
                .unwrap_or(false);
            let folder_existed = guard
                .folders
                .get(&pid_key)
                .map(|fs| fs.iter().any(|f| f == &rel_str || f.starts_with(&prefix)))
                .unwrap_or(false);
            let is_dir = folder_existed || has_nested;
            if !is_dir && !exact_exists && !is_syncable_notes_rel_path(&rel_str) {
                return Err("invalid note path for deletion".into());
            }

            let prior_snapshot = guard.clone();

            let mut removed_paths: Vec<String> = Vec::new();
            if let Some(files) = guard.notes.get_mut(&pid_key) {
                if files.remove(&rel_str).is_some() {
                    removed_paths.push(rel_str.clone());
                }
                let nested: Vec<String> = files
                    .keys()
                    .filter(|k| k.starts_with(&prefix))
                    .cloned()
                    .collect();
                for k in nested {
                    files.remove(&k);
                    removed_paths.push(k);
                }
            }
            if let Some(fs) = guard.folders.get_mut(&pid_key) {
                fs.retain(|f| f != &rel_str && !f.starts_with(&prefix));
            }

            if let Some(meta) = guard.note_meta.get_mut(&pid_key) {
                for p in &removed_paths {
                    meta.remove(p);
                }
            }
            if let Some(vers) = guard.versions.get_mut(&pid_key) {
                for p in &removed_paths {
                    vers.remove(p);
                }
            }
            let tombs = guard.note_tombstones.entry(pid_key.clone()).or_default();
            if removed_paths.is_empty() && !is_dir {
                if is_syncable_notes_rel_path(&rel_str) && rel_str != SPECFLOW_STATE_REL_PATH {
                    tombs.insert(rel_str.clone(), now);
                }
            } else {
                for p in removed_paths {
                    if is_syncable_notes_rel_path(&p) && p != SPECFLOW_STATE_REL_PATH {
                        tombs.insert(p, now);
                    }
                }
            }

            // Keep `.specflow/state.json` aligned in memory
            if let Some(raw_sf) = guard
                .notes
                .get(&pid_key)
                .and_then(|m| m.get(SPECFLOW_STATE_REL_PATH))
                .cloned()
            {
                if let Ok((mut sf, _, _)) = parse_and_migrate_specflow_state(&raw_sf) {
                    if apply_specflow_delete_in_memory(&mut sf, &rel_str, is_dir) {
                        let cur_rev = sf.revision;
                        let saved = finalize_specflow_state_for_save(cur_rev, sf);
                        if let Ok(text) = serde_json::to_string_pretty(&saved) {
                            guard
                                .notes
                                .entry(pid_key.clone())
                                .or_default()
                                .insert(SPECFLOW_STATE_REL_PATH.to_string(), text);
                            guard
                                .note_meta
                                .entry(pid_key.clone())
                                .or_default()
                                .insert(SPECFLOW_STATE_REL_PATH.to_string(), now);
                        }
                    }
                }
            }
            prior_snapshot
        };

        if let Err(e) = self.flush_to_provider_unlocked(state).await {
            let mut guard = self.snapshot.write().await;
            *guard = prior_snapshot;
            return Err(e);
        }
        emit_notes_tree_changed(state, project_id, "delete", &rel_str, None);
        Ok(())
    }

    pub async fn move_entry(
        &self,
        state: &AppState,
        req: &MoveNoteEntryRequest,
    ) -> Result<NoteTreeEntry, String> {
        let pid_key = validated_project_key(state, req.project_id.as_deref())?;
        let from_rel = sanitize_rel_path(&req.from_path, false)?;
        let from_str = from_rel.to_string_lossy().replace('\\', "/");
        if from_str == SPECFLOW_STATE_REL_PATH || from_str.starts_with('.') {
            return Err("invalid source path".into());
        }
        let leaf = from_str
            .rsplit('/')
            .next()
            .ok_or_else(|| "invalid source path".to_string())?;
        let trimmed_dest = req.to_folder.trim().trim_matches('/');
        let dest_str = if trimmed_dest.is_empty() {
            leaf.to_string()
        } else {
            let dest_folder = sanitize_rel_path(trimmed_dest, false)?;
            format!("{}/{}", dest_folder.to_string_lossy().replace('\\', "/"), leaf)
        };
        if dest_str == SPECFLOW_STATE_REL_PATH || dest_str.starts_with('.') {
            return Err("invalid destination path".into());
        }
        if dest_str == from_str {
            return Err("source and destination are identical".into());
        }

        let _write_guard = self.write_lock.lock().await;
        self.ensure_fresh(state, true).await?;

        let root_dir = self.root_label(state, req.project_id.as_deref());
        let now = Utc::now();

        let (prior_snapshot, is_dir) = {
            let mut guard = self.snapshot.write().await;
            let old_prefix = format!("{}/", from_str.trim_end_matches('/'));
            let new_prefix = format!("{}/", dest_str.trim_end_matches('/'));

            let exact_file = guard
                .notes
                .get(&pid_key)
                .and_then(|m| m.get(&from_str))
                .cloned();
            let nested_files: Vec<(String, String)> = guard
                .notes
                .get(&pid_key)
                .map(|m| {
                    m.iter()
                        .filter(|(k, _)| k.starts_with(&old_prefix))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                })
                .unwrap_or_default();

            let dest_exists_as_file = guard
                .notes
                .get(&pid_key)
                .map(|m| m.contains_key(&dest_str))
                .unwrap_or(false);
            let dest_exists_as_folder = guard
                .folders
                .get(&pid_key)
                .map(|fs| fs.contains(&dest_str))
                .unwrap_or(false)
                || guard
                    .notes
                    .get(&pid_key)
                    .map(|m| m.keys().any(|k| k.starts_with(&new_prefix)))
                    .unwrap_or(false);

            let is_dir;
            let prior_snapshot;

            if let Some(content) = exact_file {
                if !is_syncable_notes_rel_path(&from_str) || !is_syncable_notes_rel_path(&dest_str) {
                    return Err("invalid note path for move".into());
                }
                if dest_exists_as_file || dest_exists_as_folder {
                    return Err(format!(
                        "an item named '{}' already exists in destination folder",
                        leaf
                    ));
                }
                prior_snapshot = guard.clone();
                is_dir = false;
                let files = guard.notes.entry(pid_key.clone()).or_default();
                files.remove(&from_str);
                files.insert(dest_str.clone(), content);
                let meta = guard.note_meta.entry(pid_key.clone()).or_default();
                meta.remove(&from_str);
                meta.insert(dest_str.clone(), now);
                let tombs = guard.note_tombstones.entry(pid_key.clone()).or_default();
                tombs.insert(from_str.clone(), now);
                tombs.remove(&dest_str);
                if let Some(vers_map) = guard.versions.get_mut(&pid_key) {
                    if let Some(mut v) = vers_map.remove(&from_str) {
                        for item in &mut v {
                            item.rel_path = dest_str.clone();
                        }
                        vers_map.insert(dest_str.clone(), v);
                    }
                }
            } else if !nested_files.is_empty()
                || guard
                    .folders
                    .get(&pid_key)
                    .map(|fs| fs.contains(&from_str))
                    .unwrap_or(false)
            {
                if dest_str == from_str || dest_str.starts_with(&old_prefix) {
                    return Err("cannot move a folder into itself".into());
                }
                if dest_exists_as_file || dest_exists_as_folder {
                    return Err(format!(
                        "an item named '{}' already exists in destination folder",
                        leaf
                    ));
                }
                // Ensure every moved file path is syncable and does not collide.
                for (old_k, _) in &nested_files {
                    let suffix = &old_k[old_prefix.len()..];
                    let new_k = format!("{new_prefix}{suffix}");
                    if !is_syncable_notes_rel_path(&new_k) || new_k == SPECFLOW_STATE_REL_PATH {
                        return Err("invalid destination note path".into());
                    }
                    if guard
                        .notes
                        .get(&pid_key)
                        .map(|m| m.contains_key(&new_k))
                        .unwrap_or(false)
                    {
                        return Err(format!(
                            "an item named '{}' already exists in destination folder",
                            leaf
                        ));
                    }
                }
                prior_snapshot = guard.clone();
                is_dir = true;
                let files = guard.notes.entry(pid_key.clone()).or_default();
                let mut moves = Vec::new();
                for (old_k, content) in nested_files {
                    let suffix = &old_k[old_prefix.len()..];
                    let new_k = format!("{new_prefix}{suffix}");
                    files.remove(&old_k);
                    files.insert(new_k.clone(), content);
                    moves.push((old_k, new_k));
                }
                let snap = &mut *guard;
                let meta = snap.note_meta.entry(pid_key.clone()).or_default();
                let tombs = snap.note_tombstones.entry(pid_key.clone()).or_default();
                let vers_map = snap.versions.entry(pid_key.clone()).or_default();
                for (old_k, new_k) in moves {
                    meta.remove(&old_k);
                    meta.insert(new_k.clone(), now);
                    tombs.insert(old_k.clone(), now);
                    tombs.remove(&new_k);
                    if let Some(mut v) = vers_map.remove(&old_k) {
                        for item in &mut v {
                            item.rel_path = new_k.clone();
                        }
                        vers_map.insert(new_k, v);
                    }
                }
                if let Some(fs) = guard.folders.get_mut(&pid_key) {
                    let matching: Vec<String> = fs
                        .iter()
                        .filter(|f| *f == &from_str || f.starts_with(&old_prefix))
                        .cloned()
                        .collect();
                    for old_f in matching {
                        fs.remove(&old_f);
                        let new_f = if old_f == from_str {
                            dest_str.clone()
                        } else {
                            format!("{new_prefix}{}", &old_f[old_prefix.len()..])
                        };
                        fs.insert(new_f);
                    }
                }
            } else {
                return Err(format!("note or folder '{}' not found in vault", from_str));
            }

            // Keep `.specflow/state.json` keys aligned in memory
            if let Some(raw_sf) = guard
                .notes
                .get(&pid_key)
                .and_then(|m| m.get(SPECFLOW_STATE_REL_PATH))
                .cloned()
            {
                if let Ok((mut sf, _, _)) = parse_and_migrate_specflow_state(&raw_sf) {
                    if apply_specflow_move_in_memory(&mut sf, &from_str, &dest_str, is_dir) {
                        let cur_rev = sf.revision;
                        let saved = finalize_specflow_state_for_save(cur_rev, sf);
                        if let Ok(text) = serde_json::to_string_pretty(&saved) {
                            guard
                                .notes
                                .entry(pid_key.clone())
                                .or_default()
                                .insert(SPECFLOW_STATE_REL_PATH.to_string(), text);
                            guard
                                .note_meta
                                .entry(pid_key.clone())
                                .or_default()
                                .insert(SPECFLOW_STATE_REL_PATH.to_string(), now);
                        }
                    }
                }
            }
            (prior_snapshot, is_dir)
        };

        if let Err(e) = self.flush_to_provider_unlocked(state).await {
            let mut guard = self.snapshot.write().await;
            *guard = prior_snapshot;
            return Err(e);
        }
        emit_notes_tree_changed(
            state,
            req.project_id.as_deref(),
            "move",
            &from_str,
            Some(&dest_str),
        );
        Ok(NoteTreeEntry {
            name: leaf.to_string(),
            rel_path: dest_str.clone(),
            abs_path: format!("{root_dir}/{dest_str}"),
            kind: if is_dir { "folder" } else { "file" }.to_string(),
            updated_at: Some(now),
        })
    }

    pub async fn get_history(
        &self,
        state: &AppState,
        project_id: Option<&str>,
        raw_path: &str,
    ) -> Result<NoteHistoryResponse, String> {
        let pid_key = validated_project_key(state, project_id)?;
        self.ensure_fresh(state, false).await?;
        let rel = sanitize_rel_path(raw_path, true)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        let guard = self.snapshot.read().await;
        let stored = guard
            .versions
            .get(&pid_key)
            .and_then(|m| m.get(&rel_str))
            .cloned()
            .unwrap_or_default();

        let mut items = Vec::with_capacity(stored.len());
        let mut prev_text = String::new();
        for v in &stored {
            let diff_lines = simple_line_diff(&prev_text, &v.content);
            items.push(NoteVersionItem {
                version_id: v.version_id.clone(),
                rel_path: v.rel_path.clone(),
                created_at: v.created_at,
                author_kind: v.author_kind.clone(),
                author_label: v.author_label.clone(),
                session_id: v.session_id.clone(),
                runtime: v.runtime.clone(),
                summary: v.summary.clone(),
                added_lines: v.added_lines,
                removed_lines: v.removed_lines,
                diff_lines,
            });
            prev_text = v.content.clone();
        }
        items.reverse();
        Ok(NoteHistoryResponse {
            rel_path: rel_str,
            versions: items,
        })
    }

    pub async fn checkpoint(
        &self,
        state: &AppState,
        req: &NoteCheckpointRequest,
    ) -> Result<NoteFileResponse, String> {
        let current = self
            .read_note(state, req.project_id.as_deref(), &req.path)
            .await?;
        self.write_note_checked(
            state,
            &WriteNoteRequest {
                project_id: req.project_id.clone(),
                path: current.rel_path,
                content: current.content,
                author_kind: Some("checkpoint".into()),
                author_label: Some(req.session_name.clone()),
                session_id: req.session_id.clone(),
                runtime: req.runtime.clone(),
                summary: Some(format!("Checkpoint before {}", req.session_name)),
                base_version: None,
            },
        )
        .await
        .map_err(NoteWriteError::into_string)
    }

    pub async fn restore_version(
        &self,
        state: &AppState,
        req: &RestoreNoteRequest,
    ) -> Result<NoteFileResponse, String> {
        let pid_key = validated_project_key(state, req.project_id.as_deref())?;
        let rel = sanitize_rel_path(&req.path, true)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        let target_content = {
            let guard = self.snapshot.read().await;
            guard
                .versions
                .get(&pid_key)
                .and_then(|m| m.get(&rel_str))
                .and_then(|vers| vers.iter().find(|v| v.version_id == req.version_id))
                .map(|v| v.content.clone())
                .ok_or_else(|| format!("version '{}' not found for {}", req.version_id, rel_str))?
        };
        self.write_note_checked(
            state,
            &WriteNoteRequest {
                project_id: req.project_id.clone(),
                path: rel_str,
                content: target_content,
                author_kind: Some("restore".into()),
                author_label: Some("Restored version".into()),
                session_id: None,
                runtime: None,
                summary: Some(format!("Restored {}", req.version_id)),
                base_version: None,
            },
        )
        .await
        .map_err(NoteWriteError::into_string)
    }

    pub async fn undo(
        &self,
        state: &AppState,
        req: &UndoNoteRequest,
    ) -> Result<NoteFileResponse, String> {
        let pid_key = validated_project_key(state, req.project_id.as_deref())?;
        let rel = sanitize_rel_path(&req.path, true)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        let prev_version_id = {
            let guard = self.snapshot.read().await;
            let vers = guard
                .versions
                .get(&pid_key)
                .and_then(|m| m.get(&rel_str))
                .ok_or_else(|| "nothing to undo for this note".to_string())?;
            if vers.len() < 2 {
                return Err("nothing to undo for this note".to_string());
            }
            vers[vers.len() - 2].version_id.clone()
        };
        self.restore_version(
            state,
            &RestoreNoteRequest {
                project_id: req.project_id.clone(),
                path: rel_str,
                version_id: prev_version_id,
            },
        )
        .await
    }

    // ---- In-memory SpecFlow API (zero disk writes) ----

    fn read_specflow_from_snapshot(
        guard: &CloudNotesSnapshot,
        pid_key: &str,
    ) -> Result<SpecFlowState, String> {
        match guard
            .notes
            .get(pid_key)
            .and_then(|m| m.get(SPECFLOW_STATE_REL_PATH))
        {
            Some(raw) => {
                let (sf, _, _) = parse_and_migrate_specflow_state(raw)?;
                Ok(sf)
            }
            None => Ok(SpecFlowState::default()),
        }
    }

    pub async fn specflow_get_state(
        &self,
        state: &AppState,
        project_id: Option<&str>,
    ) -> Result<(String, SpecFlowState), String> {
        let pid_key = validated_project_key(state, project_id)?;
        self.ensure_fresh(state, false).await?;
        let root_dir = self.root_label(state, project_id);
        let guard = self.snapshot.read().await;
        let sf = Self::read_specflow_from_snapshot(&guard, &pid_key)?;
        Ok((root_dir, sf))
    }

    pub async fn specflow_put_state_checked(
        &self,
        state: &AppState,
        project_id: Option<&str>,
        incoming: SpecFlowState,
        base_revision: Option<u64>,
    ) -> Result<(String, SpecFlowState), SpecFlowSaveError> {
        let pid_key = validated_project_key(state, project_id)
            .map_err(SpecFlowSaveError::Other)?;
        let _write_guard = self.write_lock.lock().await;
        self.ensure_fresh(state, true)
            .await
            .map_err(SpecFlowSaveError::Other)?;
        let root_dir = self.root_label(state, project_id);
        let now = Utc::now();

        let (prior_snapshot, saved) = {
            let mut guard = self.snapshot.write().await;
            let current = Self::read_specflow_from_snapshot(&guard, &pid_key)
                .map_err(SpecFlowSaveError::Other)?;
            if let Some(expected) = base_revision {
                if current.revision != expected {
                    return Err(SpecFlowSaveError::Conflict {
                        current_revision: current.revision,
                        base_revision: expected,
                        current_state: current,
                    });
                }
            }
            let saved = finalize_specflow_state_for_save(current.revision, incoming);
            let serialized = serde_json::to_string_pretty(&saved)
                .map_err(|e| SpecFlowSaveError::Other(e.to_string()))?;
            if serialized.len() > MAX_NOTE_CONTENT_BYTES {
                return Err(SpecFlowSaveError::Other(format!(
                    "SpecFlow state exceeds maximum allowed size of {MAX_NOTE_CONTENT_BYTES} bytes"
                )));
            }
            let prior_snapshot = guard.clone();
            guard
                .notes
                .entry(pid_key.clone())
                .or_default()
                .insert(SPECFLOW_STATE_REL_PATH.to_string(), serialized);
            guard
                .note_meta
                .entry(pid_key.clone())
                .or_default()
                .insert(SPECFLOW_STATE_REL_PATH.to_string(), now);
            (prior_snapshot, saved)
        };

        if let Err(e) = self.flush_to_provider_unlocked(state).await {
            let mut guard = self.snapshot.write().await;
            *guard = prior_snapshot;
            return Err(SpecFlowSaveError::Other(e));
        }
        emit_specflow_state_updated(state, project_id, saved.revision, "state_put", None);
        Ok((root_dir, saved))
    }

    pub async fn specflow_mutate_comment(
        &self,
        state: &AppState,
        req: &SpecFlowCommentMutationRequest,
    ) -> Result<SpecFlowCommentCard, String> {
        let pid_key = validated_project_key(state, req.project_id.as_deref())?;
        let _write_guard = self.write_lock.lock().await;
        self.ensure_fresh(state, true).await?;
        let now = Utc::now();

        let (prior_snapshot, card, saved_rev) = {
            let mut guard = self.snapshot.write().await;
            let mut sf = Self::read_specflow_from_snapshot(&guard, &pid_key)?;
            let cur_rev = sf.revision;
            let (_, card) = apply_comment_mutation_in_memory(&mut sf, req)?;
            let saved = finalize_specflow_state_for_save(cur_rev, sf);
            let serialized = serde_json::to_string_pretty(&saved).map_err(|e| e.to_string())?;
            if serialized.len() > MAX_NOTE_CONTENT_BYTES {
                return Err(format!(
                    "SpecFlow state exceeds maximum allowed size of {MAX_NOTE_CONTENT_BYTES} bytes"
                ));
            }
            let prior_snapshot = guard.clone();
            guard
                .notes
                .entry(pid_key.clone())
                .or_default()
                .insert(SPECFLOW_STATE_REL_PATH.to_string(), serialized);
            guard
                .note_meta
                .entry(pid_key.clone())
                .or_default()
                .insert(SPECFLOW_STATE_REL_PATH.to_string(), now);
            (prior_snapshot, card, saved.revision)
        };

        if let Err(e) = self.flush_to_provider_unlocked(state).await {
            let mut guard = self.snapshot.write().await;
            *guard = prior_snapshot;
            return Err(e);
        }
        emit_specflow_state_updated(
            state,
            req.project_id.as_deref(),
            saved_rev,
            &format!("comment_{}", req.action.trim().to_lowercase()),
            Some(&req.spec_path),
        );
        Ok(card)
    }

    pub async fn specflow_save_memory(
        &self,
        state: &AppState,
        req: &SpecFlowMemorySaveRequest,
    ) -> Result<SpecFlowDomainMemory, String> {
        let pid_key = validated_project_key(state, req.project_id.as_deref())?;
        let _write_guard = self.write_lock.lock().await;
        self.ensure_fresh(state, true).await?;
        let now = Utc::now();

        let (prior_snapshot, entry, saved_rev) = {
            let mut guard = self.snapshot.write().await;
            let mut sf = Self::read_specflow_from_snapshot(&guard, &pid_key)?;
            let cur_rev = sf.revision;
            let entry = apply_memory_save_in_memory(&mut sf, req)?;
            let saved = finalize_specflow_state_for_save(cur_rev, sf);
            let serialized = serde_json::to_string_pretty(&saved).map_err(|e| e.to_string())?;
            if serialized.len() > MAX_NOTE_CONTENT_BYTES {
                return Err(format!(
                    "SpecFlow state exceeds maximum allowed size of {MAX_NOTE_CONTENT_BYTES} bytes"
                ));
            }
            let prior_snapshot = guard.clone();
            guard
                .notes
                .entry(pid_key.clone())
                .or_default()
                .insert(SPECFLOW_STATE_REL_PATH.to_string(), serialized);
            guard
                .note_meta
                .entry(pid_key.clone())
                .or_default()
                .insert(SPECFLOW_STATE_REL_PATH.to_string(), now);
            (prior_snapshot, entry, saved.revision)
        };

        if let Err(e) = self.flush_to_provider_unlocked(state).await {
            let mut guard = self.snapshot.write().await;
            *guard = prior_snapshot;
            return Err(e);
        }
        emit_specflow_state_updated(
            state,
            req.project_id.as_deref(),
            saved_rev,
            "memory_save",
            req.spec_path.as_deref(),
        );
        Ok(entry)
    }

    pub async fn specflow_read_context(
        &self,
        state: &AppState,
        project_id: Option<&str>,
        spec_path: &str,
    ) -> Result<SpecFlowContextResponse, String> {
        let trimmed = spec_path.trim();
        if trimmed.is_empty() {
            return Err("spec_path is required".to_string());
        }
        let context_path = context_path_for_spec(trimmed)?;
        match self.read_note(state, project_id, &context_path).await {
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

    pub async fn specflow_write_context_checked(
        &self,
        state: &AppState,
        req: &SpecFlowContextWriteRequest,
    ) -> Result<SpecFlowContextResponse, NoteWriteError> {
        let trimmed_spec = req.spec_path.trim();
        if trimmed_spec.is_empty() {
            return Err(NoteWriteError::Other("spec_path is required".to_string()));
        }
        let _ = validate_spec_rel_path(trimmed_spec).map_err(NoteWriteError::Other)?;
        let context_path =
            context_path_for_spec(trimmed_spec).map_err(NoteWriteError::Other)?;
        let existing = self
            .read_note(state, req.project_id.as_deref(), &context_path)
            .await
            .ok()
            .map(|f| f.content)
            .unwrap_or_default();

        let mode = req
            .mode
            .as_deref()
            .unwrap_or("replace")
            .trim()
            .to_ascii_lowercase();
        let final_content = match mode.as_str() {
            "append" => {
                let chunk = req.content.trim_start_matches('\n');
                if existing.trim().is_empty() {
                    chunk.to_string()
                } else {
                    format!("{}\n\n{}", existing.trim_end(), chunk)
                }
            }
            _ => req.content.clone(),
        };

        let written = self
            .write_note_checked(
                state,
                &WriteNoteRequest {
                    project_id: req.project_id.clone(),
                    path: context_path.clone(),
                    content: final_content,
                    author_kind: req.author_kind.clone(),
                    author_label: req.author_label.clone(),
                    session_id: req.session_id.clone(),
                    runtime: None,
                    summary: req.summary.clone(),
                    base_version: req.base_version,
                },
            )
            .await?;

        Ok(SpecFlowContextResponse {
            ok: true,
            spec_path: trimmed_spec.to_string(),
            context_path: written.rel_path,
            exists: true,
            content: written.content,
            abs_path: Some(written.abs_path),
            updated_at: written.updated_at.map(|dt| dt.to_rfc3339()),
            version_count: Some(written.version_count),
        })
    }
}

/// Merge remote notes into a [`CloudNotesSnapshot`] AND bump in-memory version history for any
/// existing note whose content changed remotely so `base_version` optimistic concurrency checks
/// detect concurrent edits from other devices.
fn merge_notes_maps_with_versions(
    snap: &mut CloudNotesSnapshot,
    remote_notes: &BTreeMap<String, BTreeMap<String, String>>,
    remote_meta: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    remote_tombstones: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    fallback_exported_at: DateTime<Utc>,
) -> usize {
    let mut prev_contents: Vec<(String, String, String)> = Vec::new();
    for (proj_id, proj_files) in remote_notes {
        if let Some(local_proj) = snap.notes.get(proj_id) {
            for rel_path in proj_files.keys() {
                let trimmed = rel_path.trim().trim_start_matches('/');
                if trimmed == SPECFLOW_STATE_REL_PATH {
                    continue;
                }
                if let Some(old) = local_proj.get(trimmed) {
                    prev_contents.push((proj_id.clone(), trimmed.to_string(), old.clone()));
                }
            }
        }
    }

    let changes = merge_notes_maps(
        &mut snap.notes,
        &mut snap.note_meta,
        &mut snap.note_tombstones,
        remote_notes,
        remote_meta,
        remote_tombstones,
        fallback_exported_at,
    );

    if changes > 0 {
        let now = Utc::now();
        let mut bumped = false;
        for (proj_id, rel_path, old_content) in prev_contents {
            if let Some(new_content) = snap.notes.get(&proj_id).and_then(|m| m.get(&rel_path)) {
                if new_content != &old_content {
                    let (added_lines, removed_lines) = count_line_delta(&old_content, new_content);
                    let versions_vec = snap
                        .versions
                        .entry(proj_id.clone())
                        .or_default()
                        .entry(rel_path.clone())
                        .or_default();
                    let prev_ver = versions_vec.last().map(|v| v.version).unwrap_or(1);
                    let next_ver = prev_ver + 1;
                    let ts = snap
                        .note_meta
                        .get(&proj_id)
                        .and_then(|m| m.get(&rel_path).copied())
                        .unwrap_or(now);
                    versions_vec.push(InMemoryNoteVersion {
                        version: next_ver,
                        version_id: format!("v-{}", Uuid::new_v4().simple()),
                        rel_path,
                        created_at: ts,
                        author_kind: "external".to_string(),
                        author_label: "Cloud Sync".to_string(),
                        session_id: None,
                        runtime: None,
                        summary: "Updated from remote sync".to_string(),
                        added_lines,
                        removed_lines,
                        content: new_content.clone(),
                    });
                    if versions_vec.len() > MAX_IN_MEMORY_VERSIONS_PER_NOTE {
                        let excess = versions_vec.len() - MAX_IN_MEMORY_VERSIONS_PER_NOTE;
                        versions_vec.drain(0..excess);
                    }
                    bumped = true;
                }
            }
        }
        if bumped {
            evict_version_history_to_budget(&mut snap.versions, MAX_VERSION_HISTORY_TOTAL_BYTES);
        }
    }

    changes
}

/// Pure bidirectional Last-Write-Wins merge of notes, timestamps, and per-note deletion tombstones.
///
/// Guarantees:
/// - Newest tombstone per `(project_id, rel_path)` wins across devices.
/// - Deleting or renaming a note on Device A propagates cleanly to Device B (no zombie files).
/// - A newer re-create (`file_ts > tombstone_ts`) wins over an older deletion.
/// - `.specflow/state.json` uses revision-guarded semantic merge via [`merge_specflow_state_json`].
/// - Secrets, oversized notes, and unsafe paths are rejected before entering the vault.
pub fn merge_notes_maps(
    local_notes: &mut BTreeMap<String, BTreeMap<String, String>>,
    local_meta: &mut BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    local_tombstones: &mut BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    remote_notes: &BTreeMap<String, BTreeMap<String, String>>,
    remote_meta: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    remote_tombstones: &BTreeMap<String, BTreeMap<String, DateTime<Utc>>>,
    fallback_exported_at: DateTime<Utc>,
) -> usize {
    let mut changes = 0usize;

    // 1. Merge per-note deletion tombstones (newest deleted_at wins) & prune older local files.
    for (proj_id, proj_tombs) in remote_tombstones {
        let local_proj_tombs = local_tombstones.entry(proj_id.clone()).or_default();
        for (rel_path, del_at) in proj_tombs {
            let trimmed = rel_path.trim().trim_start_matches('/');
            if !is_syncable_notes_rel_path(trimmed) {
                continue;
            }
            let entry = local_proj_tombs
                .entry(trimmed.to_string())
                .or_insert(*del_at);
            if *del_at > *entry {
                *entry = *del_at;
            }
            let effective_del = *entry;

            // Prune local file if it is older than or equal to the tombstone.
            let local_ts = local_meta
                .get(proj_id)
                .and_then(|m| m.get(trimmed).copied());
            let should_delete = match local_ts {
                Some(ts) => effective_del >= ts,
                None => local_notes
                    .get(proj_id)
                    .map(|m| m.contains_key(trimmed))
                    .unwrap_or(false),
            };
            if should_delete {
                if let Some(files) = local_notes.get_mut(proj_id) {
                    if files.remove(trimmed).is_some() {
                        changes += 1;
                    }
                }
                if let Some(meta) = local_meta.get_mut(proj_id) {
                    meta.remove(trimmed);
                }
            }
        }
    }

    // 2. Merge remote notes & per-file timestamps (respecting tombstones and SpecFlow revision guard).
    let mut current_note_count = total_note_count(local_notes);
    for (proj_id, proj_files) in remote_notes {
        let proj_remote_meta = remote_meta.get(proj_id);
        let proj_tombs = local_tombstones.get(proj_id).cloned().unwrap_or_default();
        let target_files = local_notes.entry(proj_id.clone()).or_default();
        let target_meta = local_meta.entry(proj_id.clone()).or_default();

        for (rel_path, content) in proj_files {
            let trimmed = rel_path.trim().trim_start_matches('/');
            if !is_syncable_notes_rel_path(trimmed) {
                continue;
            }
            if content.len() > MAX_NOTE_CONTENT_BYTES {
                continue;
            }
            if scan_for_secrets(content).is_err() {
                continue;
            }
            let remote_ts = proj_remote_meta
                .and_then(|m| m.get(trimmed).copied())
                .unwrap_or(fallback_exported_at);

            // Skip if tombstoned at or after this file's timestamp.
            if let Some(del_at) = proj_tombs.get(trimmed) {
                if *del_at >= remote_ts {
                    continue;
                }
            }

            if trimmed == SPECFLOW_STATE_REL_PATH {
                let is_new = !target_files.contains_key(trimmed);
                if is_new && current_note_count >= MAX_NOTES_TOTAL {
                    continue;
                }
                let local_raw = target_files.get(trimmed).map(String::as_str);
                if let Ok(Some(merged_json)) = merge_specflow_state_json(local_raw, content) {
                    if merged_json.len() <= MAX_NOTE_CONTENT_BYTES
                        && local_raw != Some(merged_json.as_str())
                    {
                        target_files.insert(trimmed.to_string(), merged_json);
                        target_meta.insert(trimmed.to_string(), remote_ts);
                        if is_new {
                            current_note_count += 1;
                        }
                        changes += 1;
                    }
                }
                continue;
            }

            if target_files.get(trimmed).map(String::as_str) == Some(content.as_str()) {
                // Keep newest timestamp even when content matches.
                if let Some(local_ts) = target_meta.get(trimmed).copied() {
                    if remote_ts > local_ts {
                        target_meta.insert(trimmed.to_string(), remote_ts);
                    }
                } else {
                    target_meta.insert(trimmed.to_string(), remote_ts);
                }
                continue;
            }

            let is_new = !target_files.contains_key(trimmed);
            if is_new && current_note_count >= MAX_NOTES_TOTAL {
                continue;
            }

            let should_write = match target_meta.get(trimmed).copied() {
                Some(local_ts) => remote_ts > local_ts,
                None => {
                    is_new
                        || (remote_ts > DateTime::UNIX_EPOCH && remote_ts >= fallback_exported_at)
                }
            };
            if should_write {
                target_files.insert(trimmed.to_string(), content.clone());
                target_meta.insert(trimmed.to_string(), remote_ts);
                if is_new {
                    current_note_count += 1;
                }
                changes += 1;
            }
        }
    }

    changes
}

fn total_note_count(notes: &BTreeMap<String, BTreeMap<String, String>>) -> usize {
    notes.values().map(BTreeMap::len).sum()
}

fn total_folder_count(folders: &BTreeMap<String, BTreeSet<String>>) -> usize {
    folders.values().map(BTreeSet::len).sum()
}

fn version_entry_bytes(v: &InMemoryNoteVersion) -> usize {
    v.content.len() + v.summary.len() + v.rel_path.len() + 128
}

fn total_version_history_bytes(
    versions: &BTreeMap<String, BTreeMap<String, Vec<InMemoryNoteVersion>>>,
) -> usize {
    versions
        .values()
        .flat_map(|m| m.values())
        .flat_map(|vec| vec.iter())
        .map(version_entry_bytes)
        .sum()
}

/// Enforce a strict global byte budget on in-memory version history by evicting the oldest
/// versions first (preferring notes with > 1 version so each active note keeps its latest
/// revision as long as possible, falling back to oldest single entry if needed).
fn evict_version_history_to_budget(
    versions: &mut BTreeMap<String, BTreeMap<String, Vec<InMemoryNoteVersion>>>,
    max_bytes: usize,
) {
    let mut total = total_version_history_bytes(versions);
    while total > max_bytes {
        let mut oldest_multi: Option<(DateTime<Utc>, String, String)> = None;
        let mut oldest_any: Option<(DateTime<Utc>, String, String)> = None;
        for (pid, notes_map) in versions.iter() {
            for (rel, vec) in notes_map.iter() {
                let Some(first) = vec.first() else {
                    continue;
                };
                if vec.len() > 1 {
                    if oldest_multi
                        .as_ref()
                        .map(|(dt, _, _)| first.created_at < *dt)
                        .unwrap_or(true)
                    {
                        oldest_multi = Some((first.created_at, pid.clone(), rel.clone()));
                    }
                }
                if oldest_any
                    .as_ref()
                    .map(|(dt, _, _)| first.created_at < *dt)
                    .unwrap_or(true)
                {
                    oldest_any = Some((first.created_at, pid.clone(), rel.clone()));
                }
            }
        }
        let Some((_, pid, rel)) = oldest_multi.or(oldest_any) else {
            break;
        };
        let mut remove_note = false;
        let mut remove_proj = false;
        if let Some(notes_map) = versions.get_mut(&pid) {
            if let Some(vec) = notes_map.get_mut(&rel) {
                if !vec.is_empty() {
                    let evicted = vec.remove(0);
                    total = total.saturating_sub(version_entry_bytes(&evicted));
                }
                if vec.is_empty() {
                    remove_note = true;
                }
            }
            if remove_note {
                notes_map.remove(&rel);
            }
            if notes_map.is_empty() {
                remove_proj = true;
            }
        }
        if remove_proj {
            versions.remove(&pid);
        }
    }
}

fn project_key(project_id: Option<&str>) -> String {
    project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| GLOBAL_PROJECT_KEY.to_string())
}

fn validated_project_key(state: &AppState, project_id: Option<&str>) -> Result<String, String> {
    let key = project_key(project_id);
    if key == GLOBAL_PROJECT_KEY {
        return Ok(key);
    }
    if state.store.get_project(&key).is_ok() {
        return Ok(key);
    }
    Err(format!("unknown project_id '{key}'"))
}

fn add_parent_folders(path: &str, out: &mut BTreeSet<String>, include_self: bool) {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let limit = if include_self {
        parts.len()
    } else {
        parts.len().saturating_sub(1)
    };
    let mut cur = String::new();
    for seg in parts.into_iter().take(limit) {
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(seg);
        out.insert(cur.clone());
    }
}

fn count_line_delta(old: &str, new: &str) -> (usize, usize) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let old_set: HashMap<&str, usize> = old_lines.iter().fold(HashMap::new(), |mut acc, l| {
        *acc.entry(*l).or_insert(0) += 1;
        acc
    });
    let mut remaining = old_set.clone();
    let mut added = 0usize;
    for l in &new_lines {
        if let Some(c) = remaining.get_mut(*l) {
            if *c > 0 {
                *c -= 1;
                continue;
            }
        }
        added += 1;
    }
    let removed = remaining.values().sum();
    (added, removed)
}

fn simple_line_diff(old: &str, new: &str) -> Vec<NoteDiffLine> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = Vec::new();
    let max_len = old_lines.len().max(new_lines.len());
    for i in 0..max_len {
        match (old_lines.get(i), new_lines.get(i)) {
            (Some(a), Some(b)) if a == b => out.push(NoteDiffLine {
                kind: "same".into(),
                old_line: Some(i + 1),
                new_line: Some(i + 1),
                text: (*a).to_string(),
            }),
            (Some(a), Some(b)) => {
                out.push(NoteDiffLine {
                    kind: "del".into(),
                    old_line: Some(i + 1),
                    new_line: None,
                    text: (*a).to_string(),
                });
                out.push(NoteDiffLine {
                    kind: "add".into(),
                    old_line: None,
                    new_line: Some(i + 1),
                    text: (*b).to_string(),
                });
            }
            (Some(a), None) => out.push(NoteDiffLine {
                kind: "del".into(),
                old_line: Some(i + 1),
                new_line: None,
                text: (*a).to_string(),
            }),
            (None, Some(b)) => out.push(NoteDiffLine {
                kind: "add".into(),
                old_line: None,
                new_line: Some(i + 1),
                text: (*b).to_string(),
            }),
            (None, None) => {}
        }
    }
    out
}

/// Helper to check whether a directory on disk contains any non-dot note files (used in tests).
#[cfg(test)]
pub(crate) fn dir_has_any_files(dir: &Path) -> bool {
    if !dir.exists() {
        return false;
    }
    std::fs::read_dir(dir)
        .ok()
        .map(|rd| rd.flatten().next().is_some())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use metrodeck_protocol::{Project, ProjectStatus, SetupSyncBundle, StorageBackendConfig};
    use metrodeck_store::Store;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockCloudVaultProvider {
        bundle: AsyncRwLock<Option<SetupSyncBundle>>,
        rev: AtomicUsize,
        pushes: AtomicUsize,
    }

    impl MockCloudVaultProvider {
        fn new(initial: Option<SetupSyncBundle>) -> Self {
            Self {
                bundle: AsyncRwLock::new(initial),
                rev: AtomicUsize::new(1),
                pushes: AtomicUsize::new(0),
            }
        }

        async fn current_bundle(&self) -> Option<SetupSyncBundle> {
            self.bundle.read().await.clone()
        }
    }

    #[async_trait]
    impl CloudVaultProvider for MockCloudVaultProvider {
        fn provider_id(&self) -> &'static str {
            "mock_cloud"
        }

        fn display_name(&self) -> &'static str {
            "Mock Cloud"
        }

        async fn is_configured(&self, _state: &AppState) -> bool {
            true
        }

        async fn stat_remote_revision(&self, _state: &AppState) -> Result<Option<String>, String> {
            let guard = self.bundle.read().await;
            Ok(guard.as_ref().map(|_| format!("rev-{}", self.rev.load(Ordering::SeqCst))))
        }

        async fn pull_bundle(
            &self,
            _state: &AppState,
        ) -> Result<Option<(SetupSyncBundle, String)>, String> {
            let guard = self.bundle.read().await;
            Ok(guard
                .clone()
                .map(|b| (b, format!("rev-{}", self.rev.load(Ordering::SeqCst)))))
        }

        async fn push_bundle(
            &self,
            _state: &AppState,
            bundle: &SetupSyncBundle,
        ) -> Result<String, String> {
            let mut guard = self.bundle.write().await;
            *guard = Some(bundle.clone());
            self.pushes.fetch_add(1, Ordering::SeqCst);
            let next = self.rev.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(format!("rev-{next}"))
        }
    }

    fn make_test_state() -> (PathBuf, AppState, Project) {
        let tmp = std::env::temp_dir().join(format!("mdt-cloud-vault-test-{}", Uuid::new_v4().simple()));
        let ws = tmp.join("workspace");
        std::fs::create_dir_all(&ws).unwrap();
        let db_path = tmp.join("metrodeck.db");
        let store = Store::open(&db_path).unwrap();
        let mut cfg = crate::state::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("credentials");
        cfg.workspaces_dir = tmp.join("workspaces");
        let state = AppState::new(cfg, store);
        let now = Utc::now();
        let proj = Project {
            id: "proj_cloud".into(),
            name: "Cloud Project".into(),
            description: String::new(),
            category: "app".into(),
            default_host_id: None,
            default_infra_id: None,
            workspace_seed: Some(ws.to_string_lossy().to_string()),
            status: ProjectStatus::Active,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        state.store.create_project(proj.clone()).unwrap();
        let mut scfg = StorageBackendConfig::default();
        scfg.backend = StorageBackendKind::CloudVault;
        scfg.cloud_provider = Some("mock_cloud".into());
        state
            .store
            .set_system_setting("storage_backend_config", &scfg)
            .unwrap();
        (tmp, state, proj)
    }

    #[test]
    fn merge_notes_maps_propagates_deletes_and_revives_newer_edits() {
        let t0 = Utc::now() - ChronoDuration::minutes(10);
        let t1 = Utc::now() - ChronoDuration::minutes(5);
        let t2 = Utc::now();

        let mut local_notes = BTreeMap::new();
        local_notes.insert(
            "p1".into(),
            BTreeMap::from([
                ("Old.md".into(), "stale".into()),
                ("Revived.md".into(), "v1".into()),
            ]),
        );
        let mut local_meta = BTreeMap::new();
        local_meta.insert(
            "p1".into(),
            BTreeMap::from([("Old.md".into(), t0), ("Revived.md".into(), t2)]),
        );
        let mut local_tombs = BTreeMap::new();

        let remote_notes = BTreeMap::from([(
            "p1".into(),
            BTreeMap::from([("Fresh.md".into(), "# From Mac".into())]),
        )]);
        let remote_meta = BTreeMap::from([(
            "p1".into(),
            BTreeMap::from([("Fresh.md".into(), t1)]),
        )]);
        let remote_tombs = BTreeMap::from([(
            "p1".into(),
            BTreeMap::from([
                ("Old.md".into(), t1),     // newer than t0 -> deletes Old.md
                ("Revived.md".into(), t1), // older than t2 -> Revived.md survives!
            ]),
        )]);

        let changes = merge_notes_maps(
            &mut local_notes,
            &mut local_meta,
            &mut local_tombs,
            &remote_notes,
            &remote_meta,
            &remote_tombs,
            t1,
        );
        assert!(changes >= 2);
        let p1 = local_notes.get("p1").unwrap();
        assert!(!p1.contains_key("Old.md"), "tombstoned note must be deleted");
        assert_eq!(p1.get("Revived.md").map(String::as_str), Some("v1"));
        assert_eq!(p1.get("Fresh.md").map(String::as_str), Some("# From Mac"));
    }

    #[tokio::test]
    async fn cloud_vault_operations_write_zero_files_to_daemon_disk() {
        let (tmp, state, proj) = make_test_state();
        let mock = Arc::new(MockCloudVaultProvider::new(None));
        state.cloud_vault.set_override_provider(Some(mock.clone()));

        assert!(state.cloud_vault.is_cloud_notes_mode(&state));

        // Write a note via cloud vault
        let written = state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: Some(proj.id.clone()),
                    path: "Spec.md".into(),
                    content: "# Spec\n- [ ] Ship cloud vault\n".into(),
                    author_kind: Some("session".into()),
                    author_label: Some("Agent".into()),
                    session_id: None,
                    runtime: None,
                    summary: Some("Create spec".into()),
                    base_version: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(written.rel_path, "Spec.md");

        // Toggle checklist item in memory
        let checked = state
            .cloud_vault
            .check_note_item(
                &state,
                &CheckNoteItemRequest {
                    project_id: Some(proj.id.clone()),
                    path: "Spec.md".into(),
                    needle: "Ship cloud vault".into(),
                    checked: true,
                    author_label: Some("Agent".into()),
                    session_id: None,
                    runtime: None,
                },
            )
            .await
            .unwrap();
        assert!(checked.content.contains("- [x] Ship cloud vault"));

        // Move note -> records tombstone on old path
        let moved = state
            .cloud_vault
            .move_entry(
                &state,
                &MoveNoteEntryRequest {
                    project_id: Some(proj.id.clone()),
                    from_path: "Spec.md".into(),
                    to_folder: "Arch".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(moved.rel_path, "Arch/Spec.md");

        // Open a SpecFlow comment in memory
        let card = state
            .cloud_vault
            .specflow_mutate_comment(
                &state,
                &SpecFlowCommentMutationRequest {
                    project_id: Some(proj.id.clone()),
                    spec_path: "Arch/Spec.md".into(),
                    action: "open".into(),
                    comment_id: None,
                    agent_id: None,
                    agent_name: Some("Agent".into()),
                    model: None,
                    machine: None,
                    role: Some("agent".into()),
                    text: Some("Looks good?".into()),
                    quote_exact: None,
                    prefix: None,
                    suffix: None,
                    line_hint: None,
                    needs_user: Some(true),
                },
            )
            .await
            .unwrap();
        assert_eq!(card.messages.len(), 1);

        // Verify pushed cloud bundle contains the moved file, SpecFlow state, and old path tombstone
        let pushed = mock.current_bundle().await.expect("bundle pushed to cloud");
        let p_notes = pushed.notes.get(&proj.id).unwrap();
        assert!(p_notes.contains_key("Arch/Spec.md"));
        assert!(!p_notes.contains_key("Spec.md"));
        assert!(p_notes.contains_key(SPECFLOW_STATE_REL_PATH));
        assert!(pushed
            .note_tombstones
            .get(&proj.id)
            .map(|t| t.contains_key("Spec.md"))
            .unwrap_or(false));

        // CRITICAL: ZERO note files were ever created on disk under workspace or fallback notes dir!
        assert!(
            !dir_has_any_files(&tmp.join("workspace/.metrodeck/notes")),
            "workspace .metrodeck/notes must stay empty in cloud vault mode"
        );
        assert!(
            !dir_has_any_files(&tmp.join("notes")),
            "fallback daemon notes dir must stay empty in cloud vault mode"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn legacy_disk_migration_merges_newer_disk_edits_over_stale_cloud_and_persists_once_marker() {
        let (tmp, state, proj) = make_test_state();

        // Simulate a stale Google Drive bundle from yesterday containing an older version of `isolated-pops.md`
        let yesterday = Utc::now() - ChronoDuration::hours(24);
        let mut stale_bundle = crate::account_sync::build_sync_bundle_pub(&state);
        stale_bundle.notes.insert(
            proj.id.clone(),
            BTreeMap::from([("data-center/isolated-pops.md".into(), "# Old Drive Copy".into())]),
        );
        stale_bundle.note_meta.insert(
            proj.id.clone(),
            BTreeMap::from([("data-center/isolated-pops.md".into(), yesterday)]),
        );
        stale_bundle.exported_at = yesterday;

        // Meanwhile on homelab disk, the user edited `isolated-pops.md` TODAY while Drive token was expired!
        let ws_notes = tmp.join("workspace/.metrodeck/notes/data-center");
        std::fs::create_dir_all(&ws_notes).unwrap();
        std::fs::write(
            ws_notes.join("isolated-pops.md"),
            "# Fresh Homelab Edit Made While Token Expired",
        )
        .unwrap();

        let mock = Arc::new(MockCloudVaultProvider::new(Some(stale_bundle)));
        state.cloud_vault.set_override_provider(Some(mock.clone()));

        // Pull stale cloud bundle + LWW-merge legacy disk notes
        state.cloud_vault.ensure_fresh(&state, true).await.unwrap();
        let read_back = state
            .cloud_vault
            .read_note(&state, Some(&proj.id), "data-center/isolated-pops.md")
            .await
            .unwrap();
        assert_eq!(
            read_back.content,
            "# Fresh Homelab Edit Made While Token Expired",
            "newer legacy homelab disk edits MUST beat stale cloud copy during one-time migration"
        );

        // Before a push succeeds, persistent migration marker is NOT yet written
        assert!(!state.cloud_vault.is_legacy_disk_migration_completed(&state));

        // Run a real cloud vault sync push -> marker persists in SQLite
        let mut scfg = get_storage_config(&state);
        crate::storage_sync::execute_storage_sync(&state, &mut scfg)
            .await
            .unwrap();
        assert!(state.cloud_vault.is_legacy_disk_migration_completed(&state));

        // Verify pushed cloud bundle contains today's fresh homelab edit
        let pushed = mock.current_bundle().await.unwrap();
        assert_eq!(
            pushed
                .notes
                .get(&proj.id)
                .and_then(|m| m.get("data-center/isolated-pops.md"))
                .map(String::as_str),
            Some("# Fresh Homelab Edit Made While Token Expired")
        );

        // Simulate daemon restart (fresh CloudVaultManager sharing the same SQLite store) while
        // the old legacy disk file still sits on disk with modified text: because the persistent
        // migration marker is set, old disk files are NEVER re-imported again!
        std::fs::write(
            ws_notes.join("isolated-pops.md"),
            "# Stale Uncleaned Disk Backup That Must Be Ignored",
        )
        .unwrap();
        let restarted_mgr = CloudVaultManager::new();
        restarted_mgr.set_override_provider(Some(mock.clone()));
        restarted_mgr.ensure_fresh(&state, true).await.unwrap();
        let after_restart = restarted_mgr
            .read_note(&state, Some(&proj.id), "data-center/isolated-pops.md")
            .await
            .unwrap();
        assert_eq!(
            after_restart.content,
            "# Fresh Homelab Edit Made While Token Expired",
            "after migration marker is persisted, old disk folder must never overwrite cloud vault on restart"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn cloud_vault_enforces_project_validation_size_caps_and_version_budget() {
        let (tmp, state, proj) = make_test_state();
        let mock = Arc::new(MockCloudVaultProvider::new(None));
        state.cloud_vault.set_override_provider(Some(mock.clone()));

        // Unknown project_id must be rejected (CLD-R6-H7)
        let bad_proj_err = state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: Some("nonexistent-project-id".into()),
                    path: "Spec.md".into(),
                    content: "# nope".into(),
                    author_kind: None,
                    author_label: None,
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: None,
                },
            )
            .await
            .unwrap_err();
        assert!(bad_proj_err.into_string().contains("unknown project_id"));

        // Oversized note content (> MAX_NOTE_CONTENT_BYTES) must be rejected
        let oversized = "a".repeat(MAX_NOTE_CONTENT_BYTES + 1);
        let size_err = state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: Some(proj.id.clone()),
                    path: "Huge.md".into(),
                    content: oversized,
                    author_kind: None,
                    author_label: None,
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: None,
                },
            )
            .await
            .unwrap_err();
        assert!(size_err.into_string().contains("exceeds maximum allowed size"));

        // Version history byte budget evicts oldest entries first
        let mut versions: BTreeMap<String, BTreeMap<String, Vec<InMemoryNoteVersion>>> =
            BTreeMap::new();
        let base_ts = Utc::now() - ChronoDuration::minutes(10);
        let entry = versions
            .entry(proj.id.clone())
            .or_default()
            .entry("Spec.md".into())
            .or_default();
        for i in 1..=5 {
            entry.push(InMemoryNoteVersion {
                version: i,
                version_id: format!("v-{i}"),
                rel_path: "Spec.md".into(),
                created_at: base_ts + ChronoDuration::minutes(i as i64),
                author_kind: "user".into(),
                author_label: "You".into(),
                session_id: None,
                runtime: None,
                summary: format!("rev {i}"),
                added_lines: 1,
                removed_lines: 0,
                content: "x".repeat(500),
            });
        }
        evict_version_history_to_budget(&mut versions, 1400);
        let remaining = &versions[&proj.id]["Spec.md"];
        assert!(total_version_history_bytes(&versions) <= 1400);
        assert!(remaining.len() <= 2);
        assert_eq!(remaining.last().unwrap().version, 5, "newest version must be retained");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn cloud_vault_blocks_self_move_overwrite_and_rolls_back_on_push_failure() {
        struct ToggleFailProvider {
            inner: MockCloudVaultProvider,
            fail_push: std::sync::atomic::AtomicBool,
        }
        #[async_trait]
        impl CloudVaultProvider for ToggleFailProvider {
            fn provider_id(&self) -> &'static str { "toggle_mock" }
            fn display_name(&self) -> &'static str { "Toggle Mock" }
            async fn is_configured(&self, state: &AppState) -> bool { self.inner.is_configured(state).await }
            async fn stat_remote_revision(&self, state: &AppState) -> Result<Option<String>, String> {
                self.inner.stat_remote_revision(state).await
            }
            async fn pull_bundle(&self, state: &AppState) -> Result<Option<(SetupSyncBundle, String)>, String> {
                self.inner.pull_bundle(state).await
            }
            async fn push_bundle(&self, state: &AppState, bundle: &SetupSyncBundle) -> Result<String, String> {
                if self.fail_push.load(Ordering::SeqCst) {
                    return Err("simulated network failure".into());
                }
                self.inner.push_bundle(state, bundle).await
            }
        }

        let (tmp, state, proj) = make_test_state();
        let provider = Arc::new(ToggleFailProvider {
            inner: MockCloudVaultProvider::new(None),
            fail_push: std::sync::atomic::AtomicBool::new(false),
        });
        state.cloud_vault.set_override_provider(Some(provider.clone()));

        // Seed two notes and a nested folder
        state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: Some(proj.id.clone()),
                    path: "specs/A.md".into(),
                    content: "# A v1".into(),
                    author_kind: None,
                    author_label: None,
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: None,
                },
            )
            .await
            .unwrap();
        state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: Some(proj.id.clone()),
                    path: "archive/A.md".into(),
                    content: "# Existing archive A".into(),
                    author_kind: None,
                    author_label: None,
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: None,
                },
            )
            .await
            .unwrap();

        // Moving folder into itself or descendant must be blocked (CLD-R6-H4)
        assert!(state
            .cloud_vault
            .move_entry(
                &state,
                &MoveNoteEntryRequest {
                    project_id: Some(proj.id.clone()),
                    from_path: "specs".into(),
                    to_folder: "specs".into(),
                },
            )
            .await
            .is_err());
        assert!(state
            .cloud_vault
            .move_entry(
                &state,
                &MoveNoteEntryRequest {
                    project_id: Some(proj.id.clone()),
                    from_path: "specs".into(),
                    to_folder: "specs/nested".into(),
                },
            )
            .await
            .is_err());

        // Moving a note onto an existing destination must not overwrite it (CLD-R6-H4)
        assert!(state
            .cloud_vault
            .move_entry(
                &state,
                &MoveNoteEntryRequest {
                    project_id: Some(proj.id.clone()),
                    from_path: "specs/A.md".into(),
                    to_folder: "archive".into(),
                },
            )
            .await
            .is_err());

        // Remote edit made on another device must be caught by forced ensure_fresh before base_version check (CLD-R6-M3)
        {
            let mut remote_guard = provider.inner.bundle.write().await;
            let b = remote_guard.as_mut().unwrap();
            b.notes
                .entry(proj.id.clone())
                .or_default()
                .insert("specs/A.md".into(), "# Edited on Mac".into());
            b.note_meta
                .entry(proj.id.clone())
                .or_default()
                .insert("specs/A.md".into(), Utc::now() + ChronoDuration::seconds(5));
            provider.inner.rev.fetch_add(1, Ordering::SeqCst);
        }
        let conflict = state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: Some(proj.id.clone()),
                    path: "specs/A.md".into(),
                    content: "# Stale write".into(),
                    author_kind: None,
                    author_label: None,
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: Some(1),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(conflict, NoteWriteError::Conflict { .. }),
            "expected Conflict after remote update, got {conflict:?}"
        );

        // Failed push must roll back self.snapshot with zero dirty unpushed state (CLD-R6-M3)
        provider.fail_push.store(true, Ordering::SeqCst);
        let fail_res = state
            .cloud_vault
            .write_note_checked(
                &state,
                &WriteNoteRequest {
                    project_id: Some(proj.id.clone()),
                    path: "specs/A.md".into(),
                    content: "# Unpushed dirty write".into(),
                    author_kind: None,
                    author_label: None,
                    session_id: None,
                    runtime: None,
                    summary: None,
                    base_version: None,
                },
            )
            .await;
        assert!(fail_res.is_err());
        let (exported_notes, _, _) = state.cloud_vault.export_snapshot().await;
        assert_eq!(
            exported_notes
                .get(&proj.id)
                .and_then(|m| m.get("specs/A.md"))
                .map(String::as_str),
            Some("# Edited on Mac"),
            "snapshot must roll back to prior state when push fails"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn try_export_and_try_merge_return_err_on_lock_contention() {
        let mgr = CloudVaultManager::new();
        let _write_hold = mgr.snapshot.write().await;
        assert!(
            mgr.try_export_snapshot().is_err(),
            "try_export_snapshot must return Err instead of empty maps when contended"
        );
        assert!(
            mgr.try_merge_remote_notes_in_memory(
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                Utc::now(),
            )
            .is_err(),
            "try_merge_remote_notes_in_memory must return Err instead of 0 when contended"
        );
    }
}

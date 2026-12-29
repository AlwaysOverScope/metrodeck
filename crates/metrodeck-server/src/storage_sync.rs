//! Pluggable Portable State Storage, Backups, and Secret-Free Private GitHub Sync.
//!
//! Strictly enforces the `portable/` vs `vault/` boundary:
//! - `portable/` holds deterministic JSON & Markdown project configs, tasks, notes, and secret-free
//!   Managed Infra topology (safe for replicated disks, NAS, or private GitHub/GitLab repos).
//! - `vault/` holds ALL credentials, OAuth tokens, API keys, SSH keys, and DB connection strings
//!   and is NEVER exported or committed to Git.

use std::path::{Path, PathBuf};

use metrodeck_protocol::{
    ManagedInfraSpec, MigrateStorageRequest, Project, StorageBackendConfig, StorageBackendKind,
    TaskItem,
};
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::infra_registry::vault_root_dir;
use crate::state::AppState;

const STORAGE_SETTING_KEY: &str = "storage_backend_config";

/// Current on-disk `portable/` directory tree schema version (recorded in `portable/manifest.json`).
pub const PORTABLE_TREE_SCHEMA_VERSION: u32 = 2;

/// Hard-coded secret-leak guard that inspects every exported text payload before writing or
/// pushing to Git / replicated disks.
pub fn scan_for_secrets(content: &str) -> Result<(), String> {
    const FORBIDDEN_PATTERNS: &[(&str, &str)] = &[
        ("ghp_", "GitHub personal access token"),
        ("gho_", "GitHub OAuth token"),
        ("github_pat_", "GitHub fine-grained PAT"),
        ("glpat-", "GitLab personal access token"),
        ("sk-ant-", "Anthropic API key"),
        ("sk-proj-", "OpenAI project API key"),
        ("AIzaSy", "Google API key"),
        ("BEGIN PRIVATE KEY", "PEM private key"),
        ("BEGIN RSA PRIVATE KEY", "RSA private key"),
        ("BEGIN OPENSSH PRIVATE KEY", "OpenSSH private key"),
        ("aei_", "Raw Infra pairing token"),
        ("\"access_token\"", "OAuth access_token field"),
        ("\"refresh_token\"", "OAuth refresh_token field"),
    ];

    for (needle, label) in FORBIDDEN_PATTERNS {
        if content.contains(needle) {
            return Err(format!(
                "secret-leak guard blocked export: detected potential {label}"
            ));
        }
    }
    Ok(())
}

pub fn default_portable_dir(state: &AppState) -> PathBuf {
    let base = state
        .config
        .workspaces_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("data"));
    let dir = base.join("portable");
    if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(dir)
    }
}

pub fn get_storage_config(state: &AppState) -> StorageBackendConfig {
    let mut cfg = state
        .store
        .get_system_setting::<StorageBackendConfig>(STORAGE_SETTING_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    cfg.sync_tier = cfg.backend.tier();
    if cfg.backend == StorageBackendKind::Local {
        cfg.include_e2ee_vault = false;
    }
    cfg
}

fn sanitize_seg(raw: &str) -> String {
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

fn write_checked_file(path: &Path, content: &str) -> Result<(), String> {
    scan_for_secrets(content)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    std::fs::write(path, content).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Export all portable state (projects, tasks, notes, and secret-free Managed Infra specs) into
/// `target_dir`. Never touches `vault/` or provider credentials.
pub fn export_portable_tree(state: &AppState, target_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("mkdir {}: {e}", target_dir.display()))?;

    let projects = state.store.list_projects().map_err(|e| e.to_string())?;
    let tasks = state.store.list_tasks(None).map_err(|e| e.to_string())?;
    let infras = state.store.list_managed_infras().map_err(|e| e.to_string())?;

    let mut count = 0usize;

    // Hardened .gitignore inside the portable tree so vault/secret files can never be staged.
    let gitignore = "# MetroDeck secret boundary — NEVER commit credentials\nvault/\n*.token\n*.key\n*.pem\n.env\n.env.*\n";
    write_checked_file(&target_dir.join(".gitignore"), gitignore)?;
    count += 1;

    // Export Projects + their tasks + scratchpad markdown notes
    let projects_root = target_dir.join("projects");
    for proj in &projects {
        let pdir = projects_root.join(sanitize_seg(&proj.id));
        let proj_json = serde_json::to_string_pretty(proj).map_err(|e| e.to_string())?;
        write_checked_file(&pdir.join("project.json"), &proj_json)?;
        count += 1;

        let proj_tasks: Vec<&TaskItem> = tasks
            .iter()
            .filter(|t| t.project_id == proj.id)
            .collect();
        let tasks_json = serde_json::to_string_pretty(&proj_tasks).map_err(|e| e.to_string())?;
        write_checked_file(&pdir.join("tasks.json"), &tasks_json)?;
        count += 1;

        // In cloud-vault mode, user notes/boards/SpecFlow live on clients + cloud provider only
        // (zero note files written to daemon disk). Local-only & Git/NAS backends keep disk export.
        if !state.cloud_vault.is_cloud_notes_mode(state) {
            let src_notes_opt = if let Some(ws) = proj.workspace_seed.as_deref() {
                if crate::routes::api::validate_workspace_seed(state, ws).is_ok() {
                    std::fs::canonicalize(Path::new(ws))
                        .ok()
                        .and_then(|canon_proj| crate::notes::validate_project_notes_root(&canon_proj).ok())
                } else {
                    None
                }
            } else {
                Some(crate::notes::notes_root_path(state, Some(&proj.id)))
            };
            if let Some(src_notes) = src_notes_opt {
                if src_notes.is_dir() {
                    count += copy_markdown_notes_checked(&src_notes, &pdir.join("notes"))?;
                }
            }
        }
    }

    // Export secret-free Managed Infra topology (and prune deleted infra files)
    let infras_root = target_dir.join("infras");
    let mut active_infra_files = std::collections::HashSet::new();
    for infra in &infras {
        let mut clean = infra.clone();
        clean.has_credentials = false; // purely local vault state
        let infra_json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
        let fname = format!("{}.json", sanitize_seg(&infra.id));
        write_checked_file(&infras_root.join(&fname), &infra_json)?;
        active_infra_files.insert(fname);
        count += 1;
    }
    if let Ok(entries) = std::fs::read_dir(&infras_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if !active_infra_files.contains(name) {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }

    // Export secret-free Extensions (Vault secret values are strictly excluded)
    let extensions = state.store.list_extensions().unwrap_or_default();
    let exts_root = target_dir.join("extensions");
    for ext in &extensions {
        let mut clean = ext.clone();
        for sf in &mut clean.secret_fields {
            sf.is_set = false;
        }
        let ext_json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
        write_checked_file(
            &exts_root.join(format!("{}.json", sanitize_seg(&ext.id))),
            &ext_json,
        )?;
        count += 1;
    }

    // Export secret-free Project Secret metadata & External Secret Manager references (`op://`, `bw://`, etc.)
    // Raw secret values live strictly in `vault/project-secrets/` (or optional E2EE `vault.enc`).
    let project_secrets = state.store.list_project_secrets().unwrap_or_default();
    let secrets_root = target_dir.join("secrets");
    for sec in &project_secrets {
        let mut clean = sec.clone();
        clean.is_set = false;
        let sec_json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
        write_checked_file(
            &secrets_root.join(format!("{}.json", sanitize_seg(&sec.id))),
            &sec_json,
        )?;
        count += 1;
    }

    // Export secret-free AI & Git Integration stubs (keeps external_secret_ref URI like op://, bw://, vault://;
    // raw tokens stay strictly inside local host vault or optional E2EE `vault.enc`).
    // CLI OAuth sessions are deliberately never synced: provider terms treat them as personal,
    // per-device credentials and refresh tokens rotate. Other devices get the stub only and are
    // asked to sign in themselves (see ui/src/utils/linkedAccounts.ts).
    let integrations = state.store.list_provider_integrations().unwrap_or_default();
    let integrations_root = target_dir.join("integrations");
    for intg in &integrations {
        let mut clean = intg.clone();
        clean.status = metrodeck_protocol::IntegrationStatus::Disconnected;
        clean.credential_hint = None;
        clean.last_error = None;
        let intg_json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
        write_checked_file(
            &integrations_root.join(format!("{}.json", sanitize_seg(&intg.id))),
            &intg_json,
        )?;
        count += 1;
    }

    // Export secret-free Setup Sync Profile & UI preferences (Google/GitHub/GitLab identity metadata only)
    let mut profile = crate::account_sync::get_or_init_profile(state);
    for acct in &mut profile.linked_accounts {
        acct.has_vault_token = false;
    }
    let profile_json = serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())?;
    write_checked_file(&target_dir.join("profile.json"), &profile_json)?;
    count += 1;

    let manifest = json!({
        "schema_version": PORTABLE_TREE_SCHEMA_VERSION,
        "min_reader_version": 1,
        "specflow_schema_version": crate::specflow::SPECFLOW_SCHEMA_VERSION,
        "app_version": env!("CARGO_PKG_VERSION"),
        "vault_archive_format": 2,
        "exported_at": Utc::now().to_rfc3339(),
        "secrets_excluded": true,
        "project_count": projects.len(),
        "task_count": tasks.len(),
        "infra_count": infras.len(),
        "extension_count": extensions.len(),
        "files_written": count + 1,
    });
    let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    write_checked_file(&target_dir.join("manifest.json"), &manifest_json)?;
    count += 1;

    Ok(count)
}

/// Offload synchronous `export_portable_tree` file I/O onto Tokio's blocking thread pool so
/// background sync tasks never stall async HTTP worker threads.
pub async fn export_portable_tree_async(
    state: &AppState,
    target_dir: PathBuf,
) -> Result<usize, String> {
    let state_bg = state.clone();
    tokio::task::spawn_blocking(move || export_portable_tree(&state_bg, &target_dir))
        .await
        .map_err(|e| format!("export_portable_tree worker failed: {e}"))?
}

fn copy_markdown_notes_checked(src: &Path, dst: &Path) -> Result<usize, String> {
    fn walk_non_hidden(src: &Path, dst: &Path) -> Result<usize, String> {
        let mut written = 0usize;
        if let Ok(src_meta) = std::fs::symlink_metadata(src) {
            if src_meta.file_type().is_symlink() {
                return Ok(0);
            }
        }
        let Ok(entries) = std::fs::read_dir(src) else {
            return Ok(0);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                written += walk_non_hidden(&path, &dst.join(&name))?;
            } else if meta.is_file() {
                let low = name_str.to_lowercase();
                if low.ends_with(".md")
                    || low.ends_with(".txt")
                    || low.ends_with(".context")
                    || low.ends_with(".board.json")
                    || low.ends_with(".deck.json")
                {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        write_checked_file(&dst.join(&name), &text)?;
                        written += 1;
                    }
                }
            }
        }
        Ok(written)
    }

    let mut written = walk_non_hidden(src, dst)?;

    // Explicitly include versioned SpecFlow state (`.specflow/state.json`) if non-symlink & secret-clean.
    let sf_dir = src.join(".specflow");
    let sf_file = sf_dir.join("state.json");
    let sf_dir_ok = std::fs::symlink_metadata(&sf_dir)
        .map(|m| m.is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false);
    let sf_file_ok = std::fs::symlink_metadata(&sf_file)
        .map(|m| m.is_file() && !m.file_type().is_symlink())
        .unwrap_or(false);
    if sf_dir_ok && sf_file_ok {
        if let Ok(text) = std::fs::read_to_string(&sf_file) {
            write_checked_file(&dst.join(".specflow").join("state.json"), &text)?;
            written += 1;
        }
    }

    Ok(written)
}

fn restore_portable_notes_dir(src_notes: &Path, dst_notes_root: &Path) -> Result<usize, String> {
    fn walk_restore(base: &Path, dir: &Path, dst_root: &Path) -> Result<usize, String> {
        let mut restored = 0usize;
        if let Ok(dir_meta) = std::fs::symlink_metadata(dir) {
            if dir_meta.file_type().is_symlink() {
                return Ok(0);
            }
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(0);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if name_str.starts_with('.') && name_str != ".specflow" {
                    continue;
                }
                restored += walk_restore(base, &path, dst_root)?;
            } else if meta.is_file() {
                let Ok(rel) = path.strip_prefix(base) else {
                    continue;
                };
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if !crate::specflow::is_syncable_notes_rel_path(&rel_str) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                if scan_for_secrets(&text).is_err() {
                    continue;
                }
                let Ok(target) = crate::notes::ensure_no_symlink_components(dst_root, Path::new(&rel_str)) else {
                    continue;
                };
                if rel_str == crate::specflow::SPECFLOW_STATE_REL_PATH {
                    let local_raw = std::fs::read_to_string(&target).ok();
                    if let Ok(Some(merged)) =
                        crate::specflow::merge_specflow_state_json(local_raw.as_deref(), &text)
                    {
                        if write_checked_file(&target, &merged).is_ok() {
                            restored += 1;
                        }
                    }
                    continue;
                }
                if write_checked_file(&target, &text).is_ok() {
                    restored += 1;
                }
            }
        }
        Ok(restored)
    }

    let canon_dst = std::fs::canonicalize(dst_notes_root).unwrap_or_else(|_| dst_notes_root.to_path_buf());
    walk_restore(src_notes, src_notes, &canon_dst)
}

/// Validate and harden an imported/synced extension package before persisting locally.
/// Rejects invalid extension IDs and forces newly introduced or modified local-exec
/// (`Script` / `McpStdio`) extensions into `enabled = false` + `AskApproval` until the local
/// operator explicitly confirms trust on this machine.
fn sanitize_imported_extension(
    mut ext: metrodeck_protocol::ExtensionPackage,
    local: Option<&metrodeck_protocol::ExtensionPackage>,
) -> Result<metrodeck_protocol::ExtensionPackage, String> {
    crate::extensions::validate_extension_id(&ext.id)?;
    let is_local_exec = matches!(
        ext.runtime,
        metrodeck_protocol::ExtensionRuntime::Script
            | metrodeck_protocol::ExtensionRuntime::McpStdio
    );
    if is_local_exec {
        let exec_changed = match local {
            Some(l) => {
                l.runtime != ext.runtime || l.endpoint != ext.endpoint || l.args != ext.args
            }
            None => true,
        };
        if exec_changed {
            crate::extensions::mark_extension_trust_pending(
                &mut ext,
                "imported local-exec extension requires local operator trust confirmation",
            );
        }
    }
    Ok(ext)
}

/// Strip dangerous host-command overrides from synced provider integration stubs.
fn sanitize_imported_integration(stub: &mut metrodeck_protocol::ProviderIntegration) {
    stub.metadata.remove("custom_login_argv");
    if let Some(ref bin) = stub.cli_binary {
        if crate::integrations::validate_provider_cli_binary(&stub.provider, bin).is_err() {
            stub.cli_binary = stub.provider.default_cli_binary().map(String::from);
        }
    }
}

/// Restore projects, tasks, and secret-free Managed Infra specs from a `portable/` tree.
/// Inspects `manifest.json` for schema compatibility and migrates v0/v1 portable exports cleanly.
pub fn restore_portable_tree(state: &AppState, src_dir: &Path) -> Result<(usize, usize, usize), String> {
    // 1. Validate portable tree manifest version before mutating local state.
    let mut source_schema_version: u32 = 1;
    let manifest_path = src_dir.join("manifest.json");
    if let Ok(raw_manifest) = std::fs::read_to_string(&manifest_path) {
        if let Ok(mv) = serde_json::from_str::<Value>(&raw_manifest) {
            source_schema_version = mv
                .get("schema_version")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .unwrap_or(1);
            let min_reader = mv
                .get("min_reader_version")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .unwrap_or(source_schema_version);
            if min_reader > PORTABLE_TREE_SCHEMA_VERSION {
                return Err(format!(
                    "portable backup requires schema reader >= v{min_reader} (manifest v{source_schema_version}), but this build supports up to v{PORTABLE_TREE_SCHEMA_VERSION}; please upgrade MetroDeck"
                ));
            }
        }
    }

    let mut restored_projects = 0usize;
    let mut restored_tasks = 0usize;
    let mut restored_infras = 0usize;

    let projects_root = src_dir.join("projects");
    if let Ok(entries) = std::fs::read_dir(&projects_root) {
        for entry in entries.flatten() {
            let pdir = entry.path();
            if !pdir.is_dir() {
                continue;
            }
            let mut restored_project_id: Option<String> = None;
            let pfile = pdir.join("project.json");
            if let Ok(raw) = std::fs::read_to_string(&pfile) {
                if let Ok(mut proj) = serde_json::from_str::<Project>(&raw) {
                    if let Some(ref ws) = proj.workspace_seed {
                        if crate::routes::api::validate_workspace_seed(state, ws).is_err() {
                            proj.workspace_seed = None;
                        }
                    }
                    if let Some(local) = proj.metadata.get("git_local_path").cloned() {
                        if crate::routes::api::validate_workspace_seed(state, &local).is_err() {
                            proj.metadata.remove("git_local_path");
                        }
                    }
                    restored_project_id = Some(proj.id.clone());
                    if state.store.get_project(&proj.id).is_ok() {
                        let _ = state.store.update_project(proj);
                    } else {
                        let _ = state.store.create_project(proj);
                    }
                    restored_projects += 1;
                }
            }
            // Restore project notes, canvases, contexts, and SpecFlow state from `projects/<id>/notes/`
            let notes_src = pdir.join("notes");
            if notes_src.is_dir() {
                if let Some(ref pid) = restored_project_id {
                    if let Ok(dst_notes_root) = crate::notes::resolve_notes_root(state, Some(pid)) {
                        let _ = restore_portable_notes_dir(&notes_src, &dst_notes_root);
                    }
                }
            }
            let tfile = pdir.join("tasks.json");
            if let Ok(raw) = std::fs::read_to_string(&tfile) {
                if let Ok(tasks) = serde_json::from_str::<Vec<TaskItem>>(&raw) {
                    let existing_ids: std::collections::HashSet<String> = state
                        .store
                        .list_tasks(None)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|t| t.id)
                        .collect();
                    for t in tasks {
                        if !existing_ids.contains(&t.id) {
                            let _ = state.store.create_task(t);
                            restored_tasks += 1;
                        }
                    }
                }
            }
        }
    }

    let tombstones: std::collections::BTreeMap<String, chrono::DateTime<Utc>> = state
        .store
        .get_system_setting("sync_tombstones")
        .ok()
        .flatten()
        .unwrap_or_default();

    let infras_root = src_dir.join("infras");
    if let Ok(entries) = std::fs::read_dir(&infras_root) {
        let local_infras: std::collections::HashMap<String, ManagedInfraSpec> = state
            .store
            .list_managed_infras()
            .unwrap_or_default()
            .into_iter()
            .map(|i| (i.id.clone(), i))
            .collect();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(mut spec) = serde_json::from_str::<ManagedInfraSpec>(&raw) {
                    if spec.id == "local-pc" {
                        continue;
                    }
                    if let Some(del_at) = tombstones.get(&spec.id) {
                        if *del_at >= spec.updated_at {
                            continue;
                        }
                    }
                    if let Some(local) = local_infras.get(&spec.id) {
                        spec.compute_policy = local.compute_policy.clone();
                        // Health is per-device network reachability, never clobber a locally
                        // reachable machine with another device's stale `offline` state.
                        spec.health = local.health;
                        if local.last_seen_at > spec.last_seen_at {
                            spec.last_seen_at = local.last_seen_at;
                        }
                        if infra_endpoint_origin_changed(local, &spec) {
                            crate::infra_registry::delete_infra_token(state, &spec.id);
                        }
                        if !sanitize_synced_infra_urls_and_policy(&mut spec, Some(local)) {
                            continue;
                        }
                    } else {
                        spec.compute_policy.allow_direct_ssh = false;
                        spec.compute_policy.allow_container_network = false;
                        if !sanitize_synced_infra_urls_and_policy(&mut spec, None) {
                            continue;
                        }
                    }
                    spec.endpoints =
                        crate::infra_registry::prune_virtual_bridge_candidates(spec.endpoints);
                    spec.has_credentials =
                        crate::infra_registry::load_infra_token(state, &spec.id).is_some();
                    let _ = state.store.upsert_managed_infra(spec);
                    restored_infras += 1;
                }
            }
        }
    }

    let exts_root = src_dir.join("extensions");
    if let Ok(entries) = std::fs::read_dir(&exts_root) {
        let local_exts: std::collections::HashMap<String, metrodeck_protocol::ExtensionPackage> =
            state
                .store
                .list_extensions()
                .unwrap_or_default()
                .into_iter()
                .map(|e| (e.id.clone(), e))
                .collect();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(mut ext) = serde_json::from_str::<metrodeck_protocol::ExtensionPackage>(&raw) {
                    if source_schema_version < 2
                        && ext.id == "core.stt"
                        && ext
                            .config_values
                            .get("backend")
                            .and_then(|v| v.as_str())
                            == Some("mock")
                    {
                        ext.config_values
                            .insert("backend".into(), json!("whisper_cli"));
                    }
                    let local_ref = local_exts.get(&ext.id);
                    let Ok(ext) = sanitize_imported_extension(ext, local_ref) else {
                        continue;
                    };
                    if let Ok((saved, _)) = state.store.upsert_extension(ext) {
                        let _ = crate::extensions::sync_extension_to_tools_and_policy(state, &saved);
                    }
                }
            }
        }
    }

    let secrets_root = src_dir.join("secrets");
    if let Ok(entries) = std::fs::read_dir(&secrets_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(sec) = serde_json::from_str::<metrodeck_protocol::ProjectSecretSpec>(&raw) {
                    let _ = state.store.upsert_project_secret(sec);
                }
            }
        }
    }

    // Restore secret-free Integration stubs (preserve already-connected local status if present on this host).
    let integrations_root = src_dir.join("integrations");
    if let Ok(entries) = std::fs::read_dir(&integrations_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(mut stub) = serde_json::from_str::<metrodeck_protocol::ProviderIntegration>(&raw) {
                    sanitize_imported_integration(&mut stub);
                    if let Ok(existing) = state.store.get_provider_integration(&stub.id) {
                        if existing.status == metrodeck_protocol::IntegrationStatus::Connected {
                            stub.status = existing.status;
                            stub.credential_hint = existing.credential_hint;
                            stub.last_verified_at = existing.last_verified_at;
                        }
                    }
                    let _ = state.store.upsert_provider_integration(stub);
                }
            }
        }
    }
    state.integrations.reconcile_restored_vault_integrations();

    let profile_path = src_dir.join("profile.json");
    if let Ok(raw) = std::fs::read_to_string(&profile_path) {
        if let Ok(mut prof) = serde_json::from_str::<metrodeck_protocol::SetupSyncProfile>(&raw) {
            let _ = crate::account_sync::save_profile(state, &mut prof);
        }
    }

    Ok((restored_projects, restored_tasks, restored_infras))
}

async fn run_git_sync(state: &AppState, cfg: &StorageBackendConfig) -> Result<(usize, String), String> {
    let repo_url = cfg
        .git_repo_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "git_repo_url is required for private_git storage".to_string())?;
    let repo_url = crate::git::validate_git_remote_url(repo_url)?;
    let branch = if cfg.git_branch.trim().is_empty() {
        "main"
    } else {
        crate::git::validate_git_ref_or_remote(cfg.git_branch.trim(), "branch")?
    };

    let sync_dir = default_portable_dir(state).join("_git_sync");
    let git_bundle = state
        .integrations
        .resolve_git_credentials(cfg.git_integration_id.as_deref(), false)
        .ok()
        .flatten();

    let new_hardened_git = || -> Command {
        let mut cmd = Command::new("git");
        cmd.args([
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "protocol.file.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ]);
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.current_dir(&sync_dir);
        cmd
    };

    let apply_git_env = |cmd: &mut Command| {
        if let Some(ref gb) = git_bundle {
            for (k, v) in &gb.env {
                cmd.env(k, v);
            }
        }
    };

    if !sync_dir.join(".git").is_dir() {
        let _ = std::fs::create_dir_all(&sync_dir);
        let mut init = new_hardened_git();
        init.args(["init", "-b", branch]);
        let _ = init.output().await;
        let mut add_remote = new_hardened_git();
        add_remote.args(["remote", "add", "--", "origin", repo_url]);
        let _ = add_remote.output().await;
        let mut pull = new_hardened_git();
        apply_git_env(&mut pull);
        pull.args(["pull", "--rebase", "--", "origin", branch]);
        let _ = pull.output().await;
    } else {
        let mut set_url = new_hardened_git();
        set_url.args(["remote", "set-url", "--", "origin", repo_url]);
        let _ = set_url.output().await;
    }

    let files = export_portable_tree_async(state, sync_dir.clone()).await?;
    let e2ee_note = if cfg.include_e2ee_vault {
        match crate::secrets::sync_e2ee_envelopes_with_dir(state, &sync_dir) {
            Ok((total, pulled)) if total > 0 => {
                format!(" + {total} E2EE vault envelope(s) ({pulled} merged)")
            }
            _ => String::new(),
        }
    } else {
        String::new()
    };

    let mut add = new_hardened_git();
    add.args(["add", "-A"]);
    let _ = add.output().await;

    let mut status = new_hardened_git();
    status.args(["status", "--porcelain"]);
    let st_out = status.output().await.map_err(|e| e.to_string())?;
    let has_changes = !String::from_utf8_lossy(&st_out.stdout).trim().is_empty();

    if has_changes {
        let mut commit = new_hardened_git();
        apply_git_env(&mut commit);
        commit.args([
            "-c",
            "user.name=MetroDeck Sync",
            "-c",
            "user.email=sync@metrodeck.local",
            "commit",
            "-m",
            &format!("metrodeck portable sync ({files} files, secret-free)"),
        ]);
        let c_out = commit.output().await.map_err(|e| e.to_string())?;
        if !c_out.status.success() {
            return Err(format!(
                "git commit failed: {}",
                String::from_utf8_lossy(&c_out.stderr).trim()
            ));
        }
    }

    let mut push = new_hardened_git();
    apply_git_env(&mut push);
    push.args(["push", "-u", "--", "origin", branch]);
    let p_out = push.output().await.map_err(|e| e.to_string())?;
    if p_out.status.success() {
        Ok((
            files,
            format!("Synced {files} portable files{e2ee_note} to {repo_url} ({branch})"),
        ))
    } else {
        let stderr = String::from_utf8_lossy(&p_out.stderr).trim().to_string();
        Ok((
            files,
            format!("Exported {files} portable files{e2ee_note} locally (push deferred: {stderr})"),
        ))
    }
}

fn load_peer_sync_token(state: &AppState) -> Option<String> {
    std::fs::read_to_string(vault_root_dir(state).join("peer-sync.token"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HomelabPeerAuth {
    DedicatedToken(String),
    Oidc(Option<String>),
}

impl HomelabPeerAuth {
    fn is_oidc(&self) -> bool {
        matches!(self, Self::Oidc(_))
    }

    fn into_token(self) -> Option<String> {
        match self {
            Self::DedicatedToken(tok) => Some(tok),
            Self::Oidc(tok) => tok,
        }
    }
}

fn build_homelab_peer_http_client_for_transport(
    transport: &crate::net_routes::CredentialTransport,
    timeout: std::time::Duration,
) -> Result<reqwest::Client, String> {
    match transport {
        crate::net_routes::CredentialTransport::PinnedMesh { addrs, .. } => {
            if addrs.is_empty() {
                return Err(
                    "refusing homelab peer OIDC sync: pinned mesh transport has no verified addresses"
                        .to_string(),
                );
            }
            crate::net_routes::pinned_client(transport, timeout).ok_or_else(|| {
                "refusing homelab peer OIDC sync: failed to construct pinned mesh HTTP client"
                    .to_string()
            })
        }
        crate::net_routes::CredentialTransport::HttpsOrLoopback => {
            crate::net_security::build_lan_http_client(timeout, false)
                .map_err(|e| format!("http client: {e}"))
        }
    }
}

async fn resolve_homelab_peer_client_and_auth(
    peer_url: &str,
    dedicated_token: Option<String>,
    oidc_token: Option<String>,
) -> Result<(reqwest::Client, HomelabPeerAuth), String> {
    let timeout = std::time::Duration::from_secs(15);
    if let Some(tok) = dedicated_token {
        let client = crate::net_security::build_lan_http_client(timeout, false)
            .map_err(|e| format!("http client: {e}"))?;
        return Ok((client, HomelabPeerAuth::DedicatedToken(tok)));
    }
    let Some(tr) = crate::net_routes::credential_transport(peer_url).await else {
        return Err(format!(
            "refusing homelab peer sync to '{peer_url}' without a dedicated peer-sync.token over insecure/unverified transport (use HTTPS, loopback, a connected mesh VPN, or configure peer-sync.token)"
        ));
    };
    let client = build_homelab_peer_http_client_for_transport(&tr, timeout)?;
    Ok((client, HomelabPeerAuth::Oidc(oidc_token)))
}

async fn refresh_homelab_peer_oidc_token_once(
    state: &AppState,
    token: &mut Option<String>,
    refreshed_already: &mut bool,
) -> bool {
    if *refreshed_already {
        return false;
    }
    *refreshed_already = true;
    let prev = token.clone();
    let _ = crate::account_sync::load_fresh_google_drive_token(state, true).await;
    if let Some(fresh) = crate::account_sync::load_oidc_id_token(state) {
        if Some(fresh.as_str()) != prev.as_deref() {
            *token = Some(fresh);
            return true;
        }
    }
    false
}

async fn run_homelab_peer_sync(
    state: &AppState,
    cfg: &StorageBackendConfig,
) -> Result<(usize, String), String> {
    let peer_url = cfg
        .peer_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .ok_or_else(|| "peer_endpoint is required for homelab_peer sync".to_string())?;

    crate::extensions::validate_outbound_http_url(&peer_url, &[])
        .map_err(|e| format!("invalid peer_endpoint: {e}"))?;
    let (client, auth) = resolve_homelab_peer_client_and_auth(
        &peer_url,
        load_peer_sync_token(state),
        crate::account_sync::load_oidc_id_token(state),
    )
    .await?;
    let using_oidc = auth.is_oidc();
    let mut token = auth.into_token();
    let mut oidc_refreshed_on_401 = false;

    if using_oidc
        && token
            .as_deref()
            .is_some_and(|t| crate::peer_federation::jwt_expires_within_secs(t, 60))
    {
        let _ = crate::account_sync::load_fresh_google_drive_token(state, true).await;
        if let Some(fresh) = crate::account_sync::load_oidc_id_token(state) {
            token = Some(fresh);
        }
    }

    // 1. Pull remote portable bundle first and merge conflict-free into local SQLite
    let mut pulled_items = 0usize;
    let bundle_url = format!("{peer_url}/api/v1/setup/sync/bundle");
    let mut get_req = client.get(&bundle_url);
    if let Some(ref t) = token {
        get_req = get_req.bearer_auth(t);
    }
    if let Ok(mut resp) = get_req.send().await {
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED
            && using_oidc
            && refresh_homelab_peer_oidc_token_once(state, &mut token, &mut oidc_refreshed_on_401)
                .await
        {
            let mut retry_req = client.get(&bundle_url);
            if let Some(ref t) = token {
                retry_req = retry_req.bearer_auth(t);
            }
            if let Ok(r2) = retry_req.send().await {
                resp = r2;
            }
        }
        if resp.status().is_success() {
            if let Ok(bytes) = crate::net_security::read_bounded_response_bytes(
                resp,
                MAX_DRIVE_BUNDLE_JSON_BYTES,
            )
            .await
            {
                if let Ok(raw) = serde_json::from_slice::<Value>(&bytes) {
                    if let Some(bundle_val) = raw.get("bundle").cloned() {
                        if let Ok((bundle, _from_ver)) =
                            crate::account_sync::migrate_setup_sync_bundle(bundle_val)
                        {
                            let (rp, rt, ri, rn) =
                                merge_remote_sync_bundle_async(state, bundle).await;
                            pulled_items = rp + rt + ri + rn;
                        }
                    }
                }
            }
        }
    }

    // 2. Push our merged portable bundle to the peer daemon
    let dir = default_portable_dir(state);
    let files = export_portable_tree_async(state, dir).await?;
    let profile = crate::account_sync::get_or_init_profile(state);
    let bundle = crate::account_sync::build_sync_bundle_async(state, profile).await;
    let push_url = format!("{peer_url}/api/v1/setup/sync/push");
    let push_payload = json!({ "bundle": bundle });
    let mut post_req = client.post(&push_url).json(&push_payload);
    if let Some(ref t) = token {
        post_req = post_req.bearer_auth(t);
    }
    let mut push_resp = post_req
        .send()
        .await
        .map_err(|e| format!("Homelab peer '{peer_url}' unreachable: {e}"))?;
    if push_resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && using_oidc
        && refresh_homelab_peer_oidc_token_once(state, &mut token, &mut oidc_refreshed_on_401).await
    {
        let mut retry_post = client.post(&push_url).json(&push_payload);
        if let Some(ref t) = token {
            retry_post = retry_post.bearer_auth(t);
        }
        push_resp = retry_post
            .send()
            .await
            .map_err(|e| format!("Homelab peer '{peer_url}' unreachable: {e}"))?;
    }
    if !push_resp.status().is_success() {
        let code = push_resp.status();
        let body_bytes = crate::net_security::read_bounded_response_bytes(push_resp, 64 * 1024)
            .await
            .unwrap_or_default();
        let body = String::from_utf8_lossy(&body_bytes);
        return Err(format!(
            "Homelab peer sync failed (HTTP {code}): {}",
            body.trim()
        ));
    }

    // 3. If Tier 2 E2EE vault sync is enabled, merge opaque ciphertext envelopes with peer!
    let e2ee_note = if cfg.include_e2ee_vault {
        match crate::secrets::sync_e2ee_envelopes_with_peer(state, &peer_url, token.as_deref()).await {
            Ok((total, merged)) => format!(" + {total} E2EE vault envelope(s) ({merged} from peer)"),
            Err(e) => format!(" (E2EE sync warning: {e})"),
        }
    } else {
        String::new()
    };

    Ok((
        files,
        format!("Synced with Homelab Peer {peer_url} ({pulled_items} pulled, {files} files){e2ee_note}"),
    ))
}

pub(crate) const GOOGLE_DRIVE_BUNDLE_NAME: &str = "metrodeck-portable-bundle.json";

pub(crate) const MAX_DRIVE_LIST_JSON_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_DRIVE_BUNDLE_JSON_BYTES: usize = 32 * 1024 * 1024;

const MAX_SYNCED_DEVICE_COLLAB_ENDPOINTS: usize = 16;
const MAX_SYNCED_PROFILE_DEVICES: usize = 128;
const MAX_PERSISTED_SYNC_TOMBSTONES: usize = 4096;

fn collect_metadata_daemon_urls(spec: &ManagedInfraSpec) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(ep) = spec.metadata.get("daemon_endpoint") {
        let trimmed = ep.trim();
        if !trimmed.is_empty() {
            urls.push(trimmed.to_string());
        }
    }
    if let Some(list) = spec.metadata.get("daemon_endpoints") {
        for part in list.split([',', ';', '\n']) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                urls.push(trimmed.to_string());
            }
        }
    }
    urls
}

/// Returns `true` if a remote sync update changes the primary endpoint origin, introduces any
/// new secondary or `metadata["daemon_endpoint(s)"]` origin not already present on the local
/// `ManagedInfraSpec`, or mutates any SSH targeting/secret fields.
fn infra_endpoint_origin_changed(local: &ManagedInfraSpec, remote: &ManagedInfraSpec) -> bool {
    if crate::net_security::endpoint_origin_changed(
        Some(local.endpoint.as_str()),
        Some(remote.endpoint.as_str()),
    ) {
        return true;
    }
    if crate::net_security::endpoint_origin_changed(
        local.metadata.get("daemon_endpoint").map(String::as_str),
        remote.metadata.get("daemon_endpoint").map(String::as_str),
    ) {
        return true;
    }
    if local.ssh_target != remote.ssh_target
        || local.ssh_port != remote.ssh_port
        || local.ssh_secret_id != remote.ssh_secret_id
    {
        return true;
    }
    for key in ["ssh_target", "ssh_port", "ssh_secret_id"] {
        if local.metadata.get(key) != remote.metadata.get(key) {
            return true;
        }
    }

    let mut local_origins = std::collections::HashSet::new();
    if let Some(o) = crate::net_security::normalize_endpoint_origin(&local.endpoint) {
        local_origins.insert(o);
    }
    for ep in &local.endpoints {
        if let Some(o) = crate::net_security::normalize_endpoint_origin(&ep.url) {
            local_origins.insert(o);
        }
    }
    for u in collect_metadata_daemon_urls(local) {
        if let Some(o) = crate::net_security::normalize_endpoint_origin(&u) {
            local_origins.insert(o);
        }
    }

    for ep in &remote.endpoints {
        let Some(o) = crate::net_security::normalize_endpoint_origin(&ep.url) else {
            return true;
        };
        if !local_origins.contains(&o) {
            return true;
        }
    }
    for u in collect_metadata_daemon_urls(remote) {
        let Some(o) = crate::net_security::normalize_endpoint_origin(&u) else {
            return true;
        };
        if !local_origins.contains(&o) {
            return true;
        }
    }
    false
}

/// Security (FED-R8-C1): Validate all synced infra URLs (`endpoint`, `endpoints[*].url`,
/// `metadata["daemon_endpoint"]`, `metadata["daemon_endpoints"]`) against SSRF/metadata IPs,
/// and for existing local infras prevent remote sync bundles from upgrading `auth_mode` /
/// `metadata["daemon_auth_mode"]` to `Oidc` or overwriting local SSH target/port/secret fields.
/// Returns `false` if the primary `infra.endpoint` is invalid and the entire update must be dropped.
fn sanitize_synced_infra_urls_and_policy(
    infra: &mut ManagedInfraSpec,
    local: Option<&ManagedInfraSpec>,
) -> bool {
    let trimmed_primary = infra.endpoint.trim();
    if !trimmed_primary.is_empty()
        && crate::extensions::validate_outbound_http_url(trimmed_primary, &[]).is_err()
    {
        tracing::warn!(
            infra_id = %infra.id,
            endpoint = %trimmed_primary,
            "Rejecting synced managed infra with invalid or metadata primary endpoint URL"
        );
        return false;
    }

    infra.endpoints.retain(|ep| {
        let u = ep.url.trim();
        !u.is_empty() && crate::extensions::validate_outbound_http_url(u, &[]).is_ok()
    });

    if let Some(de) = infra.metadata.get("daemon_endpoint").cloned() {
        let trimmed = de.trim();
        if trimmed.is_empty()
            || crate::extensions::validate_outbound_http_url(trimmed, &[]).is_err()
        {
            infra.metadata.remove("daemon_endpoint");
        }
    }

    if let Some(list) = infra.metadata.get("daemon_endpoints").cloned() {
        let valid_parts: Vec<String> = list
            .split([',', ';', '\n'])
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && crate::extensions::validate_outbound_http_url(s, &[]).is_ok()
            })
            .map(String::from)
            .collect();
        if valid_parts.is_empty() {
            infra.metadata.remove("daemon_endpoints");
        } else {
            infra
                .metadata
                .insert("daemon_endpoints".into(), valid_parts.join(","));
        }
    }

    if let Some(local) = local {
        // Never allow remote sync to upgrade an existing infra's auth_mode to OIDC.
        if local.auth_mode != metrodeck_protocol::InfraAuthMode::Oidc
            && infra.auth_mode == metrodeck_protocol::InfraAuthMode::Oidc
        {
            infra.auth_mode = local.auth_mode;
            infra.oidc = local.oidc.clone();
        }
        // Never allow remote sync to upgrade metadata["daemon_auth_mode"] to OIDC.
        let remote_daemon_oidc = infra
            .metadata
            .get("daemon_auth_mode")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("oidc"));
        let local_daemon_oidc = local
            .metadata
            .get("daemon_auth_mode")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("oidc"));
        if remote_daemon_oidc && !local_daemon_oidc {
            if let Some(prev) = local.metadata.get("daemon_auth_mode") {
                infra
                    .metadata
                    .insert("daemon_auth_mode".into(), prev.clone());
            } else {
                infra.metadata.remove("daemon_auth_mode");
            }
        }
        // Never allow remote sync to overwrite local SSH target, port, or secret ID.
        infra.ssh_target = local.ssh_target.clone();
        infra.ssh_port = local.ssh_port;
        infra.ssh_secret_id = local.ssh_secret_id.clone();
        for key in ["ssh_target", "ssh_port", "ssh_secret_id"] {
            if let Some(val) = local.metadata.get(key) {
                infra.metadata.insert(key.to_string(), val.clone());
            } else {
                infra.metadata.remove(key);
            }
        }
    }

    true
}

pub(crate) fn sanitize_device_collab_endpoints(raw_endpoints: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in raw_endpoints {
        if out.len() >= MAX_SYNCED_DEVICE_COLLAB_ENDPOINTS {
            break;
        }
        let clean = raw.trim().trim_end_matches('/').to_string();
        if clean.is_empty() {
            continue;
        }
        if crate::extensions::validate_outbound_http_url(&clean, &[]).is_err() {
            continue;
        }
        if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&clean)) {
            out.push(clean);
        }
    }
    out
}

/// Bidirectional Last-Write-Wins (LWW) merge of a remote `SetupSyncBundle` (e.g. pushed by Android
/// in Serverless Cloud Mode) into this host's SQLite store & workspace markdown notes.
/// Returns `(merged_projects, merged_tasks, merged_infras, merged_notes)`.
pub async fn merge_remote_sync_bundle_async(
    state: &AppState,
    remote: metrodeck_protocol::SetupSyncBundle,
) -> (usize, usize, usize, usize) {
    let notes = remote.notes;
    let note_meta = remote.note_meta;
    let note_tombstones = remote.note_tombstones;
    let exported_at = remote.exported_at;
    let meta_bundle = metrodeck_protocol::SetupSyncBundle {
        notes: Default::default(),
        note_meta: Default::default(),
        note_tombstones: Default::default(),
        ..remote
    };
    let (merged_projects, merged_tasks, merged_infras) =
        merge_remote_sync_bundle_metadata(state, meta_bundle);
    let merged_notes = if state.cloud_vault.is_cloud_notes_mode(state) {
        state
            .cloud_vault
            .merge_remote_notes_in_memory(&notes, &note_meta, &note_tombstones, exported_at)
            .await
    } else {
        merge_remote_disk_notes(state, notes, &note_meta, &note_tombstones, exported_at)
    };
    (merged_projects, merged_tasks, merged_infras, merged_notes)
}

/// Synchronous wrapper for `merge_remote_sync_bundle` (for synchronous tests and non-async callers).
/// Async sync paths should always call [`merge_remote_sync_bundle_async`].
pub fn merge_remote_sync_bundle(
    state: &AppState,
    remote: metrodeck_protocol::SetupSyncBundle,
) -> (usize, usize, usize, usize) {
    let notes = remote.notes;
    let note_meta = remote.note_meta;
    let note_tombstones = remote.note_tombstones;
    let exported_at = remote.exported_at;
    let meta_bundle = metrodeck_protocol::SetupSyncBundle {
        notes: Default::default(),
        note_meta: Default::default(),
        note_tombstones: Default::default(),
        ..remote
    };
    let (merged_projects, merged_tasks, merged_infras) =
        merge_remote_sync_bundle_metadata(state, meta_bundle);
    let merged_notes = if state.cloud_vault.is_cloud_notes_mode(state) {
        match state.cloud_vault.try_merge_remote_notes_in_memory(
            &notes,
            &note_meta,
            &note_tombstones,
            exported_at,
        ) {
            Ok(n) => n,
            Err(err) => {
                tracing::warn!(%err, "sync merge_remote_sync_bundle encountered contended cloud vault lock");
                0
            }
        }
    } else {
        merge_remote_disk_notes(state, notes, &note_meta, &note_tombstones, exported_at)
    };
    (merged_projects, merged_tasks, merged_infras, merged_notes)
}

/// Merge synced device records (including `collab_endpoints`) into the local account profile
/// using per-`client_id` LWW on `last_sync_at` so peer machines converge automatically.
pub(crate) fn merge_synced_devices_into_profile(
    state: &AppState,
    incoming_devices: &[metrodeck_protocol::SyncedDeviceRecord],
) -> usize {
    if incoming_devices.is_empty() {
        return 0;
    }
    let mut profile = crate::account_sync::get_or_init_profile(state);
    let mut changed = 0usize;
    for inc in incoming_devices.iter().take(MAX_SYNCED_PROFILE_DEVICES) {
        let cid = inc.client_id.trim();
        if cid.is_empty() {
            continue;
        }
        let clean_endpoints = sanitize_device_collab_endpoints(&inc.collab_endpoints);
        if let Some(existing) = profile.devices.iter_mut().find(|d| d.client_id == cid) {
            let incoming_newer = inc.last_sync_at > existing.last_sync_at;
            let gained_endpoints =
                existing.collab_endpoints.is_empty() && !clean_endpoints.is_empty();
            if incoming_newer || gained_endpoints {
                let preserved_endpoints = if !clean_endpoints.is_empty() {
                    clean_endpoints
                } else {
                    existing.collab_endpoints.clone()
                };
                if incoming_newer {
                    existing.device_name = inc.device_name.clone();
                    existing.platform = inc.platform.clone();
                    existing.last_sync_at = inc.last_sync_at;
                }
                existing.collab_endpoints = preserved_endpoints;
                changed += 1;
            }
        } else if profile.devices.len() < MAX_SYNCED_PROFILE_DEVICES {
            let mut sanitized = inc.clone();
            sanitized.collab_endpoints = clean_endpoints;
            profile.devices.push(sanitized);
            changed += 1;
        }
    }
    if changed > 0 {
        let _ = crate::account_sync::save_profile(state, &mut profile);
    }
    changed
}

/// Merge remote `managed_infras` + `profile.devices` + `tombstones` delivered by client-owned
/// cloud sync providers (Google Drive, iCloud, OneDrive) into the local daemon store so
/// periodic UI refreshes never overwrite cloud-synced Direct Machines or peer collab endpoints.
pub(crate) fn merge_cloud_peer_state(
    state: &AppState,
    remote_infras: Vec<ManagedInfraSpec>,
    remote_devices: Vec<metrodeck_protocol::SyncedDeviceRecord>,
    remote_tombstones: std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
) -> (usize, usize) {
    let mut tombstones = state
        .store
        .get_system_setting::<std::collections::BTreeMap<String, chrono::DateTime<Utc>>>(
            "sync_tombstones",
        )
        .ok()
        .flatten()
        .unwrap_or_default();
    for (id, deleted_at) in &remote_tombstones {
        tombstones
            .entry(id.clone())
            .and_modify(|cur| {
                if *deleted_at > *cur {
                    *cur = *deleted_at;
                }
            })
            .or_insert(*deleted_at);
    }
    if tombstones.len() > MAX_PERSISTED_SYNC_TOMBSTONES {
        let mut by_age: Vec<(String, chrono::DateTime<Utc>)> = tombstones.into_iter().collect();
        by_age.sort_by(|a, b| b.1.cmp(&a.1));
        by_age.truncate(MAX_PERSISTED_SYNC_TOMBSTONES);
        tombstones = by_age.into_iter().collect();
    }
    if !tombstones.is_empty() {
        let _ = state
            .store
            .set_system_setting("sync_tombstones", &tombstones);
    }

    let merged_devices = merge_synced_devices_into_profile(state, &remote_devices);
    let merged_infras = merge_remote_managed_infras_locked(state, remote_infras, &tombstones);
    (merged_infras, merged_devices)
}

fn merge_remote_managed_infras_locked(
    state: &AppState,
    remote_infras: Vec<ManagedInfraSpec>,
    tombstones: &std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
) -> usize {
    let mut merged_infras = 0usize;
    let self_machine_id = crate::infra_registry::get_or_create_local_machine_infra_id(state);
    let local_infras: std::collections::HashMap<String, ManagedInfraSpec> = state
        .store
        .list_managed_infras()
        .unwrap_or_default()
        .into_iter()
        .map(|i| (i.id.clone(), i))
        .collect();
    // Apply incoming tombstones to already-present local infras deleted on another device
    // (never delete our own `local-pc` alias or active self machine record).
    for (id, local) in &local_infras {
        if id == "local-pc" || id == &self_machine_id {
            continue;
        }
        if let Some(del_at) = tombstones.get(id) {
            if *del_at >= local.updated_at {
                let _ = state.store.delete_managed_infra(id);
            }
        }
    }
    for mut infra in remote_infras {
        // Never import legacy `"local-pc"` aliases from another device (causes Mac/PC collisions
        // and hides peers in Direct Machines); each machine publishes its own unique `host-*` ID.
        if infra.id == "local-pc" || infra.id == self_machine_id {
            continue;
        }
        if let Some(del_at) = tombstones.get(&infra.id) {
            if *del_at >= infra.updated_at {
                continue;
            }
        }
        let should_apply = match local_infras.get(&infra.id) {
            Some(local) => {
                // Only merge when durable config actually differs and remote is newer;
                // ignore pure health/last_seen_at timestamp churn to prevent sync ping-pong.
                let durable_diff = local.name != infra.name
                    || local.mode != infra.mode
                    || local.endpoint != infra.endpoint
                    || local.endpoints != infra.endpoints
                    || local.connectivity != infra.connectivity
                    || local.auth_mode != infra.auth_mode
                    || local.allocation_mode != infra.allocation_mode
                    || local.tags != infra.tags
                    || local.metadata != infra.metadata
                    || (infra.version.is_some() && local.version != infra.version);
                durable_diff && infra.updated_at > local.updated_at
            }
            None => true,
        };
        if should_apply {
            if let Some(local) = local_infras.get(&infra.id) {
                // Security (SRV-R4-H9): Always preserve local compute_policy (Kill Switch,
                // allow_direct_ssh, allow_container_network) so a remote sync bundle can never
                // disengage the local Kill Switch or widen compute execution privileges.
                infra.compute_policy = local.compute_policy.clone();
                // Health is strictly per-device network reachability — never let another device's
                // cloud bundle downgrade this daemon's live health state to `Offline`.
                infra.health = local.health;
                if local.last_seen_at > infra.last_seen_at {
                    infra.last_seen_at = local.last_seen_at;
                    // Keep the locally probed version when this daemon saw the host more recently
                    // than the remote sync bundle (prevents stale 0.1.0 bundles overwriting live versions).
                    if local.version.is_some() {
                        infra.version = local.version.clone();
                    }
                } else if infra.version.is_none() {
                    infra.version = local.version.clone();
                }
                // Wipe local vaulted infra token if the endpoint origin, daemon_endpoint(s),
                // or SSH targeting/secret fields changed so credentials cannot be redirected.
                if infra_endpoint_origin_changed(local, &infra) {
                    tracing::warn!(
                        infra_id = %infra.id,
                        "Managed infra endpoint/daemon/SSH config changed in remote sync bundle; wiping local vaulted infra token"
                    );
                    crate::infra_registry::delete_infra_token(state, &infra.id);
                }
                if !sanitize_synced_infra_urls_and_policy(&mut infra, Some(local)) {
                    continue;
                }
            } else {
                // Brand-new synced infras start fail-closed for elevated compute privileges.
                infra.compute_policy.allow_direct_ssh = false;
                infra.compute_policy.allow_container_network = false;
                if !sanitize_synced_infra_urls_and_policy(&mut infra, None) {
                    continue;
                }
            }
            infra.endpoints =
                crate::infra_registry::prune_virtual_bridge_candidates(infra.endpoints);
            infra.has_credentials =
                crate::infra_registry::resolve_infra_auth_token(state, &infra).is_some();
            if state.store.upsert_managed_infra(infra).is_ok() {
                merged_infras += 1;
            }
        }
    }
    let _ = crate::infra_registry::consolidate_duplicate_managed_infras(state);
    merged_infras
}

fn merge_remote_sync_bundle_metadata(
    state: &AppState,
    remote: metrodeck_protocol::SetupSyncBundle,
) -> (usize, usize, usize) {
    let mut merged_projects = 0usize;
    let mut merged_tasks = 0usize;

    // 0. Merge synced device roster & collab endpoints
    let _ = merge_synced_devices_into_profile(state, &remote.profile.devices);

    // 1. Merge tombstones (newest deletion timestamp per item_id wins)
    let mut tombstones = state
        .store
        .get_system_setting::<std::collections::BTreeMap<String, chrono::DateTime<Utc>>>(
            "sync_tombstones",
        )
        .ok()
        .flatten()
        .unwrap_or_default();
    for (id, deleted_at) in &remote.tombstones {
        tombstones
            .entry(id.clone())
            .and_modify(|cur| {
                if *deleted_at > *cur {
                    *cur = *deleted_at;
                }
            })
            .or_insert(*deleted_at);
    }
    if !tombstones.is_empty() {
        let _ = state
            .store
            .set_system_setting("sync_tombstones", &tombstones);
    }

    // 2. Merge Projects (union by id; newer updated_at wins; skip if tombstoned after updated_at)
    for mut proj in remote.projects {
        if let Some(del_at) = tombstones.get(&proj.id) {
            if *del_at >= proj.updated_at {
                continue;
            }
        }
        // Security (SRV-R3-H2): Reject/strip sensitive local paths from remote sync bundles.
        if let Some(ref ws) = proj.workspace_seed {
            if crate::routes::api::validate_workspace_seed(state, ws).is_err() {
                proj.workspace_seed = None;
            }
        }
        if let Some(local) = proj.metadata.get("git_local_path").cloned() {
            if crate::routes::api::validate_workspace_seed(state, &local).is_err() {
                proj.metadata.remove("git_local_path");
            }
        }
        match state.store.get_project(&proj.id) {
            Ok(local) => {
                if proj.updated_at > local.updated_at {
                    let mut merged = proj;
                    // Preserve local host workspace path if remote (e.g. Android) omitted it
                    if merged.workspace_seed.is_none() {
                        merged.workspace_seed = local.workspace_seed;
                    }
                    if state.store.update_project(merged).is_ok() {
                        merged_projects += 1;
                    }
                }
            }
            Err(_) => {
                if state.store.create_project(proj).is_ok() {
                    merged_projects += 1;
                }
            }
        }
    }

    // 3. Merge Tasks (union by id; newer updated_at wins; skip if tombstoned after updated_at)
    for task in remote.tasks {
        if let Some(del_at) = tombstones.get(&task.id) {
            if *del_at >= task.updated_at {
                continue;
            }
        }
        match state.store.get_task(&task.id) {
            Ok(local) => {
                if task.updated_at > local.updated_at {
                    let patch = metrodeck_protocol::UpdateTaskRequest {
                        title: Some(task.title),
                        description: Some(task.description),
                        status: Some(task.status),
                        priority: Some(task.priority),
                        assignee_entity_id: Some(task.assignee_entity_id),
                        tags: Some(task.tags),
                    };
                    if state.store.update_task(&task.id, patch).is_ok() {
                        merged_tasks += 1;
                    }
                }
            }
            Err(_) => {
                if state.store.create_task(task).is_ok() {
                    merged_tasks += 1;
                }
            }
        }
    }

    // 4. Merge Managed Infras (preserve local vault has_credentials; respect deletion tombstones;
    //    never collide on legacy `"local-pc"` alias)
    let merged_infras =
        merge_remote_managed_infras_locked(state, remote.managed_infras, &tombstones);

    // 5. Merge Extensions
    let local_exts: std::collections::HashMap<String, metrodeck_protocol::ExtensionPackage> = state
        .store
        .list_extensions()
        .unwrap_or_default()
        .into_iter()
        .map(|e| (e.id.clone(), e))
        .collect();
    for ext in remote.extensions {
        let local_ref = local_exts.get(&ext.id);
        let should_apply = match local_ref {
            Some(local) => ext.updated_at > local.updated_at,
            None => true,
        };
        if should_apply {
            let Ok(ext) = sanitize_imported_extension(ext, local_ref) else {
                continue;
            };
            if let Ok((saved, _)) = state.store.upsert_extension(ext) {
                let _ = crate::extensions::sync_extension_to_tools_and_policy(state, &saved);
            }
        }
    }

    // 6. Merge Secret-Free Project Secret Refs (bw://, op://, vault://; raw values never synced here)
    let local_secs: std::collections::HashMap<String, metrodeck_protocol::ProjectSecretSpec> = state
        .store
        .list_project_secrets()
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect();
    for mut sec in remote.secrets {
        let should_apply = match local_secs.get(&sec.id) {
            Some(local) => sec.updated_at > local.updated_at,
            None => true,
        };
        if should_apply {
            let has_ext_ref = sec
                .external_ref
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            sec.is_set = has_ext_ref
                || local_secs.get(&sec.id).map(|l| l.is_set).unwrap_or(false);
            let _ = state.store.upsert_project_secret(sec);
        }
    }

    // 6b. Merge Secret-Free Provider Integration Stubs (multi-account GitHub/Claude/etc.;
    // preserves local connected status & credential_hint so local vault logins are never wiped,
    // and auto-activates cross-machine `external_secret_ref` vault pointers like `bws://` / `bw://`).
    let local_ints: std::collections::HashMap<String, metrodeck_protocol::ProviderIntegration> = state
        .store
        .list_provider_integrations()
        .unwrap_or_default()
        .into_iter()
        .map(|i| (i.id.clone(), i))
        .collect();
    for mut intg in remote.integrations {
        if let Some(del_at) = tombstones.get(&intg.id) {
            if *del_at >= intg.updated_at {
                continue;
            }
        }
        sanitize_imported_integration(&mut intg);
        let has_ext_ref = intg
            .metadata
            .get("external_secret_ref")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if let Some(local) = local_ints.get(&intg.id) {
            if intg.updated_at <= local.updated_at {
                continue;
            }
            // Preserve local connection state and credential hint while adopting updated labels/refs.
            if local.status == metrodeck_protocol::IntegrationStatus::Connected || has_ext_ref {
                intg.status = metrodeck_protocol::IntegrationStatus::Connected;
                intg.credential_hint = local.credential_hint.clone().or_else(|| {
                    intg.metadata
                        .get("external_secret_ref")
                        .map(|r| format!("Vault ({r})"))
                });
                intg.last_verified_at = local.last_verified_at;
                intg.last_error = local.last_error.clone();
            } else {
                intg.status = local.status;
                intg.credential_hint = local.credential_hint.clone();
                intg.last_verified_at = local.last_verified_at;
                intg.last_error = local.last_error.clone();
            }
        } else if has_ext_ref {
            intg.status = metrodeck_protocol::IntegrationStatus::Connected;
            intg.credential_hint = intg
                .metadata
                .get("external_secret_ref")
                .map(|r| format!("Vault ({r})"));
            intg.metadata
                .insert("storage_mode".into(), "memory_only".into());
        } else {
            intg.status = metrodeck_protocol::IntegrationStatus::Disconnected;
            intg.credential_hint = None;
        }
        let _ = state.store.upsert_provider_integration(intg);
    }
    state.integrations.reconcile_restored_vault_integrations();

    // 8. Merge Setup Profile devices & preferences (keep local linked_accounts vault status intact)
    let mut local_prof = crate::account_sync::get_or_init_profile(state);
    let mut prof_changed = false;
    for dev in remote.profile.devices {
        if let Some(existing) = local_prof
            .devices
            .iter_mut()
            .find(|d| d.client_id == dev.client_id)
        {
            if dev.last_sync_at > existing.last_sync_at {
                *existing = dev;
                prof_changed = true;
            }
        } else {
            local_prof.devices.push(dev);
            prof_changed = true;
        }
    }
    if remote.profile.sync_revision > local_prof.sync_revision {
        local_prof.preferences = remote.profile.preferences;
        if remote.profile.default_secret_vault.is_some() {
            local_prof.default_secret_vault = remote.profile.default_secret_vault;
            local_prof.default_vault_target = remote.profile.default_vault_target;
        }
        local_prof.sync_revision = remote.profile.sync_revision;
        prof_changed = true;
    } else if local_prof.default_secret_vault.is_none() && remote.profile.default_secret_vault.is_some() {
        local_prof.default_secret_vault = remote.profile.default_secret_vault;
        local_prof.default_vault_target = remote.profile.default_vault_target;
        prof_changed = true;
    }
    if prof_changed {
        let _ = crate::account_sync::save_profile(state, &mut local_prof);
    }

    (merged_projects, merged_tasks, merged_infras)
}

fn merge_remote_disk_notes(
    state: &AppState,
    remote_notes: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    remote_note_meta: &std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
    >,
    remote_note_tombstones: &std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
    >,
    exported_at: chrono::DateTime<Utc>,
) -> usize {
    let mut merged_notes = 0usize;
    let mut local_note_tombstones = state
        .store
        .get_system_setting::<std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
        >>("sync_note_tombstones")
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut note_tombs_changed = false;
    for (proj_id, proj_tombs) in remote_note_tombstones {
        let entry_map = local_note_tombstones.entry(proj_id.clone()).or_default();
        for (rel_path, del_at) in proj_tombs {
            let trimmed = rel_path.trim().trim_start_matches('/');
            if !crate::specflow::is_syncable_notes_rel_path(trimmed) {
                continue;
            }
            let cur = entry_map.entry(trimmed.to_string()).or_insert(*del_at);
            if *del_at > *cur {
                *cur = *del_at;
            }
            note_tombs_changed = true;
            if let Ok(proj) = state.store.get_project(proj_id) {
                let seed_here = proj.workspace_seed.as_deref().filter(|ws| Path::new(ws).exists());
                let root_opt = if let Some(ws) = seed_here {
                    std::fs::canonicalize(Path::new(ws))
                        .ok()
                        .and_then(|cp| crate::notes::validate_project_notes_root(&cp).ok())
                } else {
                    Some(crate::notes::notes_root_path(state, Some(proj_id)))
                };
                if let Some(root) = root_opt.filter(|r| r.is_dir()) {
                    if let Ok(target) = crate::notes::ensure_no_symlink_components(&root, Path::new(trimmed)) {
                        if let Ok(meta) = std::fs::symlink_metadata(&target) {
                            if !meta.file_type().is_symlink() && meta.is_file() {
                                let should_del = meta
                                    .modified()
                                    .map(|m| *cur >= chrono::DateTime::<Utc>::from(m))
                                    .unwrap_or(true);
                                if should_del && std::fs::remove_file(&target).is_ok() {
                                    merged_notes += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if note_tombs_changed {
        let _ = state
            .store
            .set_system_setting("sync_note_tombstones", &local_note_tombstones);
    }

    for (proj_id, proj_notes) in remote_notes {
        let Ok(proj) = state.store.get_project(&proj_id) else {
            continue;
        };
        let proj_note_tombs = local_note_tombstones.get(&proj_id);
        let seed_here = proj
            .workspace_seed
            .as_deref()
            .filter(|ws| Path::new(ws).exists());
        if let Some(ws) = proj.workspace_seed.as_deref() {
            if crate::routes::api::validate_workspace_seed(state, ws).is_err() {
                continue;
            }
        }
        let canon_notes_root = if let Some(ws) = seed_here {
            let Ok(canon_proj) = std::fs::canonicalize(Path::new(ws)) else {
                continue;
            };
            let Ok(notes_root) = crate::notes::validate_project_notes_root(&canon_proj) else {
                continue;
            };
            if !notes_root.exists() && std::fs::create_dir_all(&notes_root).is_err() {
                continue;
            }
            let Ok(canon_nr) = std::fs::canonicalize(&notes_root) else {
                continue;
            };
            if !canon_nr.starts_with(&canon_proj) {
                continue;
            }
            canon_nr
        } else {
            let Ok(nr) = crate::notes::resolve_notes_root(state, Some(&proj_id)) else {
                continue;
            };
            nr
        };
        let proj_note_meta = remote_note_meta.get(&proj_id);
        for (rel_path, content) in proj_notes {
            let trimmed = rel_path.trim().trim_start_matches('/');
            if !crate::specflow::is_syncable_notes_rel_path(trimmed) {
                continue;
            }
            if scan_for_secrets(&content).is_err() {
                continue;
            }
            let remote_file_dt = proj_note_meta
                .and_then(|m| m.get(trimmed).copied())
                .unwrap_or(exported_at);
            if let Some(del_at) = proj_note_tombs.and_then(|m| m.get(trimmed)) {
                if *del_at >= remote_file_dt {
                    continue;
                }
            }
            let Ok(target) =
                crate::notes::ensure_no_symlink_components(&canon_notes_root, Path::new(trimmed))
            else {
                continue;
            };
            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                if meta.file_type().is_symlink() {
                    continue;
                }
            }
            if trimmed == crate::specflow::SPECFLOW_STATE_REL_PATH {
                let local_raw = std::fs::read_to_string(&target).ok();
                if let Ok(Some(merged_json)) =
                    crate::specflow::merge_specflow_state_json(local_raw.as_deref(), &content)
                {
                    if write_checked_file(&target, &merged_json).is_ok() {
                        merged_notes += 1;
                    }
                }
                continue;
            }
            if let Ok(existing_text) = std::fs::read_to_string(&target) {
                if existing_text == content {
                    continue;
                }
            }
            let should_write = match std::fs::symlink_metadata(&target).and_then(|m| m.modified()) {
                Ok(mtime) => {
                    let local_dt: chrono::DateTime<Utc> = mtime.into();
                    remote_file_dt > local_dt
                }
                Err(_) => true,
            };
            if should_write {
                let wrote = crate::notes::write_note_with_meta(
                    state,
                    &crate::notes::WriteNoteRequest {
                        project_id: Some(proj_id.clone()),
                        path: trimmed.to_string(),
                        content: content.clone(),
                        author_kind: Some("sync".into()),
                        author_label: Some("Cloud Sync".into()),
                        session_id: None,
                        runtime: None,
                        summary: Some("Merged from remote sync bundle".into()),
                        base_version: None,
                    },
                )
                .is_ok()
                    || write_checked_file(&target, &content).is_ok();
                if wrote {
                    merged_notes += 1;
                }
            }
        }
    }
    merged_notes
}

/// Bidirectional secret-free Google Drive `appDataFolder` sync:
/// 1. Pull existing `metrodeck-portable-bundle.json` (if any) and LWW-merge remote changes
///    (e.g. projects/tasks/notes created on Android in Serverless Cloud Mode).
/// 2. Rebuild canonical secret-free bundle and push back to Google Drive `appDataFolder`.
/// Drive bundle ids from a `files.list` response, newest `modifiedTime` first (the list is
/// requested in that order; sorting again keeps this correct if Google ignores `orderBy`).
pub(crate) fn bundle_ids_newest_first(listing: &Value) -> Vec<String> {
    let mut files: Vec<(String, String)> = listing
        .get("files")
        .and_then(Value::as_array)
        .map(|fs| {
            fs.iter()
                .filter_map(|f| {
                    let id = f.get("id")?.as_str()?;
                    let valid_id = crate::net_security::validate_url_path_segment("drive_file_id", id)
                        .ok()?
                        .to_string();
                    let modified = f.get("modifiedTime").and_then(Value::as_str).unwrap_or("").to_string();
                    Some((valid_id, modified))
                })
                .collect()
        })
        .unwrap_or_default();
    // RFC 3339 UTC timestamps from Drive sort correctly as strings.
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.dedup_by(|a, b| a.0 == b.0);
    files.into_iter().map(|(id, _)| id).collect()
}

/// GET with one refresh-and-retry on 401. Network errors are returned, never swallowed.
pub(crate) async fn drive_get_with_refresh(
    state: &AppState,
    client: &reqwest::Client,
    url: &str,
    access_token: &mut String,
) -> Result<reqwest::Response, String> {
    let resp = client
        .get(url)
        .bearer_auth(access_token.as_str())
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(resp);
    }
    let Some(refreshed) = crate::account_sync::load_fresh_google_drive_token(state, true).await else {
        return Ok(resp);
    };
    *access_token = refreshed;
    client
        .get(url)
        .bearer_auth(access_token.as_str())
        .send()
        .await
        .map_err(|e| e.without_url().to_string())
}

pub(crate) const GOOGLE_DRIVE_SESSION_EXPIRED_ERR: &str =
    "Google Drive session expired (HTTP 401 Unauthorized) — sign in again to resume sync.";

pub fn is_google_drive_session_expired_error(err: &str) -> bool {
    let lc = err.to_ascii_lowercase();
    lc.contains("google drive session expired")
        || (lc.contains("google drive") && (lc.contains("401") || lc.contains("unauthorized")))
}

/// Record the Google Drive session-expired message on `StorageBackendConfig` when a cloud vault
/// sync backend is active so `/api/v1/storage/status` and UI clients immediately see sync has paused.
pub fn record_google_drive_session_expired_status(state: &AppState, _reason: &str) {
    let mut cfg = get_storage_config(state);
    if cfg.backend.is_cloud_vault() {
        cfg.last_sync_status = Some(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        cfg.updated_at = Utc::now();
        let _ = state.store.set_system_setting(STORAGE_SETTING_KEY, &cfg);
    }
}

async fn run_generic_cloud_vault_sync(
    state: &AppState,
    _cfg: &mut StorageBackendConfig,
) -> Result<(usize, String), String> {
    let _vault_guard = state.cloud_vault.lock_write().await;
    let Some(provider) = state.cloud_vault.active_provider(state) else {
        return Err("No cloud sync provider is registered for the configured CloudVault backend.".into());
    };
    if let Some((remote_bundle, _rev)) = provider.pull_bundle(state).await? {
        let _ = merge_remote_sync_bundle_async(state, remote_bundle).await;
    }
    state.cloud_vault.seed_legacy_disk_notes_once(state).await;
    let bundle = crate::account_sync::build_sync_bundle_pub_async(state).await;
    let bundle_json = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
    if bundle_json.len() > MAX_DRIVE_BUNDLE_JSON_BYTES {
        return Err(format!(
            "sync bundle size ({} bytes) exceeds maximum allowed size ({MAX_DRIVE_BUNDLE_JSON_BYTES} bytes)",
            bundle_json.len()
        ));
    }
    scan_for_secrets(&bundle_json)?;
    let rev = provider.push_bundle(state, &bundle).await?;
    state.cloud_vault.set_remote_revision(rev.clone()).await;
    state.cloud_vault.mark_legacy_disk_migration_completed(state).await;
    Ok((
        bundle.projects.len() + bundle.tasks.len() + bundle.managed_infras.len(),
        format!("Synced portable bundle via {} ({rev})", provider.display_name()),
    ))
}

async fn run_google_drive_sync(
    state: &AppState,
    cfg: &mut StorageBackendConfig,
) -> Result<(usize, String), String> {
    let _vault_guard = state.cloud_vault.lock_write().await;
    let dir = default_portable_dir(state);
    let Some(mut access_token) =
        crate::account_sync::load_fresh_google_drive_token(state, false).await
    else {
        let files = export_portable_tree_async(state, dir.clone()).await?;
        let bundle = crate::account_sync::build_sync_bundle_pub_async(state).await;
        let bundle_json = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
        scan_for_secrets(&bundle_json)?;
        if !state.cloud_vault.is_cloud_notes_mode(state) {
            write_checked_file(&dir.join(GOOGLE_DRIVE_BUNDLE_NAME), &bundle_json)?;
        }
        if crate::account_sync::has_linked_google_account(state) {
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        return Ok((
            files + 1,
            format!(
                "Exported {} secret-free files locally (connect Google OAuth / Drive token to upload to Google Drive appDataFolder)",
                files + 1
            ),
        ));
    };

    let client =
        crate::net_security::build_remote_http_client(std::time::Duration::from_secs(15))?;

    // 1. List EVERY bundle in the hidden `appDataFolder`, newest first. If listing fails we stop:
    //    creating a fresh bundle here would fork this device away from all the others.
    let list_url = format!(
        "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27{GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id,name,modifiedTime)"
    );
    let list_resp = drive_get_with_refresh(state, &client, &list_url, &mut access_token)
        .await
        .map_err(|e| format!("Google Drive list failed; sync aborted to avoid creating a duplicate bundle: {e}"))?;
    if list_resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        crate::account_sync::invalidate_google_drive_vault_token(
            state,
            "Google Drive list returned HTTP 401 Unauthorized after token refresh",
        );
        return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
    }
    if !list_resp.status().is_success() {
        let st = list_resp.status();
        return Err(format!(
            "Google Drive list returned HTTP {st}; sync aborted to avoid creating a duplicate bundle"
        ));
    }
    let list_bytes =
        crate::net_security::read_bounded_response_bytes(list_resp, MAX_DRIVE_LIST_JSON_BYTES)
            .await
            .map_err(|e| format!("Google Drive list response read failed; sync aborted: {e}"))?;
    let listing: Value = serde_json::from_slice(&list_bytes)
        .map_err(|e| format!("Google Drive list returned invalid JSON; sync aborted: {e}"))?;
    let remote_ids = bundle_ids_newest_first(&listing);
    if remote_ids.len() > 1 {
        tracing::warn!(
            count = remote_ids.len(),
            "found several MetroDeck bundles in Google Drive appDataFolder; merging all into the newest"
        );
    }

    // 1b. Pull & LWW-merge every bundle BEFORE pushing, so other devices' edits are never
    //     overwritten. Any download failure aborts the push.
    let mut file_id: Option<String> = None;
    for fid in &remote_ids {
        let valid_fid = crate::net_security::validate_url_path_segment("drive_file_id", fid)
            .map_err(|e| format!("invalid Google Drive file_id: {e}"))?;
        let dl_url = format!("https://www.googleapis.com/drive/v3/files/{valid_fid}?alt=media");
        let dl_resp = drive_get_with_refresh(state, &client, &dl_url, &mut access_token)
            .await
            .map_err(|e| format!("Google Drive download failed; sync aborted before pushing: {e}"))?;
        if dl_resp.status() == reqwest::StatusCode::NOT_FOUND {
            continue; // deleted between list and download
        }
        if dl_resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive download returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        if !dl_resp.status().is_success() {
            let st = dl_resp.status();
            return Err(format!(
                "Google Drive download returned HTTP {st}; sync aborted before pushing"
            ));
        }
        let dl_bytes = crate::net_security::read_bounded_response_bytes(
            dl_resp,
            MAX_DRIVE_BUNDLE_JSON_BYTES,
        )
        .await
        .map_err(|e| format!("Google Drive bundle download too large or failed; sync aborted: {e}"))?;
        let raw_bundle: Value = serde_json::from_slice(&dl_bytes)
            .map_err(|e| format!("Google Drive bundle is not valid JSON; sync aborted before pushing: {e}"))?;
        let (remote_bundle, from_ver) = crate::account_sync::migrate_setup_sync_bundle(raw_bundle)
            .map_err(|e| format!("Google Drive bundle schema migration failed: {e}"))?;
        let (mp, mt, mi, mn) = merge_remote_sync_bundle_async(state, remote_bundle).await;
        if mp > 0 || mt > 0 || mi > 0 || mn > 0 || from_ver < metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION {
            tracing::info!(
                file_id = %fid,
                from_schema_version = from_ver,
                merged_projects = mp,
                merged_tasks = mt,
                merged_infras = mi,
                merged_notes = mn,
                "merged remote changes from Google Drive appDataFolder"
            );
        }
        if file_id.is_none() {
            file_id = Some(fid.clone()); // newest surviving bundle receives the push
        }
    }
    cfg.google_drive_file_id = file_id.clone();

    // Seed any legacy pre-migration disk notes read-only into memory once (without writing back to disk),
    // then build the canonical merged bundle in memory.
    state.cloud_vault.seed_legacy_disk_notes_once(state).await;
    let files = export_portable_tree_async(state, dir.clone()).await?;
    let bundle = crate::account_sync::build_sync_bundle_pub_async(state).await;
    let bundle_json = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
    if bundle_json.len() > MAX_DRIVE_BUNDLE_JSON_BYTES {
        return Err(format!(
            "sync bundle size ({} bytes) exceeds maximum allowed size ({MAX_DRIVE_BUNDLE_JSON_BYTES} bytes)",
            bundle_json.len()
        ));
    }
    scan_for_secrets(&bundle_json)?;
    // Do NOT persist a copy of user notes onto daemon disk in cloud-vault mode.
    if !state.cloud_vault.is_cloud_notes_mode(state) {
        write_checked_file(&dir.join(GOOGLE_DRIVE_BUNDLE_NAME), &bundle_json)?;
    }

    // 2. Upload or update the bundle JSON inside `appDataFolder` (with 401 token refresh + 404 stale-id fallback)
    let mut saved_id: Option<String> = None;
    if let Some(fid) = file_id {
        let valid_fid = crate::net_security::validate_url_path_segment("drive_file_id", &fid)
            .map_err(|e| format!("invalid Google Drive file_id: {e}"))?;
        let patch_url = format!(
            "https://www.googleapis.com/upload/drive/v3/files/{valid_fid}?uploadType=media"
        );
        let mut resp = client
            .patch(&patch_url)
            .bearer_auth(&access_token)
            .header("Content-Type", "application/json")
            .body(bundle_json.clone())
            .send()
            .await
            .map_err(|e| format!("Google Drive update failed: {e}"))?;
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
                    .map_err(|e| format!("Google Drive update retry failed: {e}"))?;
            }
        }
        if resp.status().is_success() {
            saved_id = Some(fid);
        } else if resp.status() == reqwest::StatusCode::NOT_FOUND {
            // File was deleted or belonged to a different Google account; clear stale ID and create fresh below.
            cfg.google_drive_file_id = None;
        } else if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive upload returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        } else {
            let st = resp.status();
            let err_bytes = crate::net_security::read_bounded_response_bytes(resp, 64 * 1024)
                .await
                .unwrap_or_default();
            let err_txt = String::from_utf8_lossy(&err_bytes);
            return Err(format!(
                "Google Drive upload returned HTTP {st}: {}",
                err_txt.trim()
            ));
        }
    }

    let saved_id = if let Some(fid) = saved_id {
        fid
    } else {
        let boundary = format!("ae_drive_boundary_{}", uuid::Uuid::new_v4().simple());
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
            .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart")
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
                    .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart")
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
                "Google Drive create returned HTTP {st}: {}",
                err_txt.trim()
            ));
        }
        let body_bytes = crate::net_security::read_bounded_response_bytes(
            resp,
            MAX_DRIVE_LIST_JSON_BYTES,
        )
        .await
        .unwrap_or_default();
        let body = serde_json::from_slice::<Value>(&body_bytes).unwrap_or(Value::Null);
        body.get("id")
            .and_then(|v| v.as_str())
            .and_then(|id| crate::net_security::validate_url_path_segment("drive_file_id", id).ok())
            .unwrap_or("appdata-bundle")
            .to_string()
    };

    cfg.google_drive_file_id = Some(saved_id.clone());
    state.cloud_vault.mark_legacy_disk_migration_completed(state).await;
    Ok((
        files + 1,
        format!(
            "Synced {} secret-free files & {} Infra(s) to Google Drive appDataFolder (file {})",
            files + 1,
            bundle.managed_infras.len(),
            saved_id
        ),
    ))
}

async fn restore_from_google_drive(
    state: &AppState,
    cfg: &StorageBackendConfig,
) -> Result<(usize, usize, usize), String> {
    let _vault_guard = state.cloud_vault.lock_write().await;
    let Some(mut access_token) =
        crate::account_sync::load_fresh_google_drive_token(state, false).await
    else {
        if crate::account_sync::has_linked_google_account(state) {
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        return Err("No Google Drive OAuth token in local Vault".into());
    };
    let client =
        crate::net_security::build_remote_http_client(std::time::Duration::from_secs(15))?;
    let file_id = if let Some(fid) = cfg.google_drive_file_id.clone() {
        fid
    } else {
        let list_url = format!(
            "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27{GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id)"
        );
        let mut resp = client
            .get(&list_url)
            .bearer_auth(&access_token)
            .send()
            .await
            .map_err(|e| format!("Google Drive list failed: {e}"))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            if let Some(refreshed) =
                crate::account_sync::load_fresh_google_drive_token(state, true).await
            {
                access_token = refreshed;
                resp = client
                    .get(&list_url)
                    .bearer_auth(&access_token)
                    .send()
                    .await
                    .map_err(|e| format!("Google Drive list retry failed: {e}"))?;
            }
        }
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive restore list returned HTTP 401 Unauthorized after token refresh",
            );
            return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
        }
        if !resp.status().is_success() {
            return Err(format!("Google Drive list returned HTTP {}", resp.status()));
        }
        let val_bytes = crate::net_security::read_bounded_response_bytes(
            resp,
            MAX_DRIVE_LIST_JSON_BYTES,
        )
        .await?;
        let val: Value = serde_json::from_slice(&val_bytes).map_err(|e| e.to_string())?;
        val.pointer("/files/0/id")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| "No MetroDeck sync bundle found in Google Drive appDataFolder".to_string())?
    };

    let valid_file_id =
        crate::net_security::validate_url_path_segment("drive_file_id", &file_id)?;
    let dl_url = format!("https://www.googleapis.com/drive/v3/files/{valid_file_id}?alt=media");
    let mut resp = client
        .get(&dl_url)
        .bearer_auth(&access_token)
        .send()
        .await
        .map_err(|e| format!("Google Drive download failed: {e}"))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        if let Some(refreshed) =
            crate::account_sync::load_fresh_google_drive_token(state, true).await
        {
            access_token = refreshed;
            resp = client
                .get(&dl_url)
                .bearer_auth(&access_token)
                .send()
                .await
                .map_err(|e| format!("Google Drive download retry failed: {e}"))?;
        }
    }
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        crate::account_sync::invalidate_google_drive_vault_token(
            state,
            "Google Drive restore download returned HTTP 401 Unauthorized after token refresh",
        );
        return Err(GOOGLE_DRIVE_SESSION_EXPIRED_ERR.to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("Google Drive download returned HTTP {}", resp.status()));
    }
    let dl_bytes = crate::net_security::read_bounded_response_bytes(
        resp,
        MAX_DRIVE_BUNDLE_JSON_BYTES,
    )
    .await?;
    let raw_bundle: Value = serde_json::from_slice(&dl_bytes)
        .map_err(|e| format!("invalid Google Drive sync bundle JSON: {e}"))?;
    let (bundle, _from_ver) = crate::account_sync::migrate_setup_sync_bundle(raw_bundle)?;

    let (restored_projects, restored_tasks, restored_infras, _restored_notes) =
        merge_remote_sync_bundle_async(state, bundle).await;
    Ok((restored_projects, restored_tasks, restored_infras))
}

async fn restore_from_cloud_vault(
    state: &AppState,
) -> Result<(usize, usize, usize), String> {
    let _vault_guard = state.cloud_vault.lock_write().await;
    let Some(provider) = state.cloud_vault.active_provider(state) else {
        return Err("No cloud sync provider is registered for the configured CloudVault backend.".into());
    };
    let Some((bundle, rev)) = provider.pull_bundle(state).await? else {
        return Err(format!(
            "No MetroDeck sync bundle found in {}",
            provider.display_name()
        ));
    };
    let (restored_projects, restored_tasks, restored_infras, _restored_notes) =
        merge_remote_sync_bundle_async(state, bundle).await;
    state.cloud_vault.set_remote_revision(rev).await;
    Ok((restored_projects, restored_tasks, restored_infras))
}

pub async fn execute_storage_sync(
    state: &AppState,
    cfg: &mut StorageBackendConfig,
) -> Result<String, String> {
    cfg.sync_tier = cfg.backend.tier();
    if cfg.backend == StorageBackendKind::Local {
        cfg.include_e2ee_vault = false;
    }

    let (files, msg) = match cfg.backend {
        StorageBackendKind::Local => {
            let dir = default_portable_dir(state);
            let n = export_portable_tree_async(state, dir.clone()).await?;
            (n, format!("Tier 1 Local-Only: exported {n} portable files to {}", dir.display()))
        }
        StorageBackendKind::ReplicatedDir => {
            let target = cfg
                .replicated_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "replicated_dir path is required".to_string())?;
            crate::routes::api::validate_workspace_seed(state, target)
                .map_err(|e| format!("invalid replicated_dir: {e}"))?;
            let dir = PathBuf::from(target);
            let n = export_portable_tree_async(state, dir.clone()).await?;
            let copy_raw_db = std::env::var("METRODECK_REPLICATED_DIR_COPY_RAW_DB")
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false);
            let db_note = if copy_raw_db && state.config.db_path.is_file() {
                let dst_db = dir.join("metrodeck-snapshot.db");
                match std::fs::read(&state.config.db_path) {
                    Ok(bytes) => {
                        if let Err(e) =
                            crate::net_security::write_secret_file_atomic(&dst_db, &bytes)
                        {
                            tracing::warn!(error = %e, "Failed atomic 0600 SQLite snapshot write to ReplicatedDir");
                            ""
                        } else {
                            " + 0600 DB snapshot"
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "Failed reading SQLite DB for ReplicatedDir snapshot");
                        ""
                    }
                }
            } else {
                ""
            };
            let e2ee_note = if cfg.include_e2ee_vault {
                match crate::secrets::sync_e2ee_envelopes_with_dir(state, &dir) {
                    Ok((total, pulled)) => {
                        format!(" + {total} E2EE vault envelope(s) ({pulled} merged)")
                    }
                    Err(e) => format!(" (E2EE sync warning: {e})"),
                }
            } else {
                String::new()
            };
            (
                n,
                format!(
                    "Tier 2 NAS/Folder: mirrored {n} portable files{db_note}{e2ee_note} to {}",
                    dir.display()
                ),
            )
        }
        StorageBackendKind::PrivateGit => run_git_sync(state, cfg).await?,
        StorageBackendKind::GoogleDrive => run_google_drive_sync(state, cfg).await?,
        StorageBackendKind::CloudVault => run_generic_cloud_vault_sync(state, cfg).await?,
        StorageBackendKind::HomelabPeer => run_homelab_peer_sync(state, cfg).await?,
        StorageBackendKind::ExternalDb => {
            let dir = default_portable_dir(state);
            let n = export_portable_tree_async(state, dir).await?;
            let plugin_note = if let Some(transport) = state.vault_plugins.enterprise_sync_transport() {
                let envelopes = crate::secrets::load_merged_e2ee_envelopes(state);
                match transport.push_envelopes(&envelopes).await {
                    Ok(rep) => format!(" + Enterprise plugin synced {} envelope(s)", rep.total_entries),
                    Err(e) => format!(" (Enterprise plugin warning: {e})"),
                }
            } else {
                String::new()
            };
            (
                n,
                format!(
                    "Tier 3 Enterprise DB '{}' exported {n} portable files{plugin_note}",
                    cfg.external_db_label.as_deref().unwrap_or("configured")
                ),
            )
        }
    };

    cfg.last_sync_at = Some(Utc::now());
    cfg.last_sync_status = Some(msg.clone());
    cfg.last_exported_files = files;
    cfg.updated_at = Utc::now();
    let _ = state.store.set_system_setting(STORAGE_SETTING_KEY, cfg);
    let _ = state.store.append_event(
        "storage.synced",
        None,
        None,
        json!({
            "backend": cfg.backend,
            "auto_sync_enabled": cfg.auto_sync_enabled,
            "files": files,
            "status": msg,
        }),
    );
    Ok(msg)
}

/// Automatically enable Google Drive `appDataFolder` sync right after a user signs into Google
/// (unless they have explicitly configured a different external backend such as Private Git,
/// Replicated Disk, or External DB). On a brand-new host with zero local projects, restores an
/// existing Drive bundle first so we never overwrite cloud state with an empty workspace.
pub async fn auto_enable_google_drive_sync(
    state: &AppState,
    email: Option<&str>,
) -> Option<String> {
    let mut cfg = get_storage_config(state);
    if !matches!(
        cfg.backend,
        StorageBackendKind::Local | StorageBackendKind::GoogleDrive
    ) {
        return None;
    }

    let clean_email = email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let email_changed = clean_email.is_some() && cfg.google_drive_email != clean_email;

    cfg.backend = StorageBackendKind::GoogleDrive;
    cfg.auto_sync_enabled = true;
    // Clear any prior session-expired status now that fresh Google credentials were linked.
    if cfg
        .last_sync_status
        .as_deref()
        .is_some_and(is_google_drive_session_expired_error)
    {
        cfg.last_sync_status = None;
    }
    if let Some(em) = clean_email {
        cfg.google_drive_email = Some(em);
    }
    if email_changed {
        cfg.google_drive_file_id = None;
    }
    cfg.updated_at = Utc::now();
    let _ = state.store.set_system_setting(STORAGE_SETTING_KEY, &cfg);

    // If this host has no projects yet, attempt to pull an existing cloud bundle first.
    let local_project_count = state.store.list_projects().map(|p| p.len()).unwrap_or(0);
    if local_project_count == 0 {
        if let Ok((rp, _, ri)) = restore_from_google_drive(state, &cfg).await {
            if rp > 0 || ri > 0 {
                tracing::info!(
                    restored_projects = rp,
                    restored_infras = ri,
                    "restored existing MetroDeck bundle from Google Drive appDataFolder on first sign-in"
                );
            }
        }
    }

    match execute_storage_sync(state, &mut cfg).await {
        Ok(msg) => {
            tracing::info!(%msg, "auto-synced workspace to Google Drive appDataFolder");
            Some(msg)
        }
        Err(err) => {
            tracing::warn!(%err, "initial Google Drive auto-sync deferred");
            Some(format!("Google Drive sync deferred: {err}"))
        }
    }
}

/// Reset cloud vault / Google Drive auto-sync back to local when the user signs out or unlinks
/// their Google account.
pub fn disable_google_drive_sync_on_sign_out(state: &AppState) {
    let mut cfg = get_storage_config(state);
    if cfg.backend.is_cloud_vault() {
        cfg.backend = StorageBackendKind::Local;
        cfg.auto_sync_enabled = false;
        cfg.cloud_provider = None;
        cfg.google_drive_email = None;
        cfg.google_drive_file_id = None;
        cfg.updated_at = Utc::now();
        let _ = state.store.set_system_setting(STORAGE_SETTING_KEY, &cfg);
        let _ = state.store.append_event(
            "storage.synced",
            None,
            None,
            json!({
                "backend": cfg.backend,
                "auto_sync_enabled": false,
                "status": "Switched to Local storage after sign-out",
            }),
        );
    }
}

struct StorageSyncBatcher {
    dirty: std::sync::atomic::AtomicBool,
    pending_count: std::sync::atomic::AtomicU64,
    notify: tokio::sync::Notify,
}

static STORAGE_BATCHER: std::sync::OnceLock<StorageSyncBatcher> = std::sync::OnceLock::new();

fn storage_batcher() -> &'static StorageSyncBatcher {
    STORAGE_BATCHER.get_or_init(|| StorageSyncBatcher {
        dirty: std::sync::atomic::AtomicBool::new(false),
        pending_count: std::sync::atomic::AtomicU64::new(0),
        notify: tokio::sync::Notify::new(),
    })
}

/// Non-blocking, event-driven signal that durable state changed (project, task, note, secret,
/// preference, or drained offline command queue). Coalesces rapid bursts into a single batched
/// storage / Google Drive save instead of hammering remote storage on every request.
pub fn mark_storage_dirty(reason: &str) {
    let b = storage_batcher();
    b.dirty.store(true, std::sync::atomic::Ordering::Release);
    let count = b
        .pending_count
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
        + 1;
    tracing::trace!(reason, pending_batched_events = count, "marked storage sync dirty");
    b.notify.notify_one();
}

async fn compute_portable_fingerprint(state: &AppState) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut h = DefaultHasher::new();
    let bundle = crate::account_sync::build_sync_bundle_pub_async(state).await;
    // Hash ONLY durable portable data (exclude volatile `exported_at`, `last_seen_at`, `health`
    // probe timestamps so background health polling never triggers redundant cloud uploads).
    let stable_infras: Vec<_> = bundle
        .managed_infras
        .iter()
        .map(|i| {
            (
                &i.id,
                &i.name,
                &i.mode,
                &i.endpoint,
                &i.endpoints,
                &i.connectivity,
                &i.auth_mode,
                &i.allocation_mode,
                &i.tags,
                &i.metadata,
            )
        })
        .collect();
    let stable_integrations: Vec<_> = bundle
        .integrations
        .iter()
        .map(|i| (&i.id, &i.provider, &i.name, &i.account_label, &i.is_default, &i.metadata))
        .collect();
    if let Ok(s) = serde_json::to_string(&(
        &bundle.profile.sync_revision,
        &bundle.profile.primary_email,
        &bundle.profile.display_name,
        &bundle.profile.default_secret_vault,
        &bundle.profile.default_vault_target,
        &bundle.profile.linked_accounts.len(),
        &bundle.projects,
        &stable_infras,
        &bundle.extensions,
        &bundle.tasks,
        &bundle.notes,
        &bundle.secrets,
        &stable_integrations,
        &bundle.tombstones,
    )) {
        s.hash(&mut h);
    }
    h.finish()
}

async fn fetch_google_drive_modified_time(
    state: &AppState,
    cfg: &StorageBackendConfig,
) -> Option<String> {
    // Always check/refresh the vaulted Google token first — even before `google_drive_file_id`
    // is known — so an expired or revoked token is detected on boot and every idle tick.
    let mut token = crate::account_sync::load_fresh_google_drive_token(state, false).await?;
    let client =
        crate::net_security::build_remote_http_client(std::time::Duration::from_secs(8)).ok()?;
    if let Some(fid) = cfg.google_drive_file_id.as_deref() {
        let valid_fid = crate::net_security::validate_url_path_segment("drive_file_id", fid).ok()?;
        let url = format!("https://www.googleapis.com/drive/v3/files/{valid_fid}?fields=modifiedTime");
        let resp = drive_get_with_refresh(state, &client, &url, &mut token)
            .await
            .ok()?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            crate::account_sync::invalidate_google_drive_vault_token(
                state,
                "Google Drive idle check returned HTTP 401 Unauthorized after token refresh",
            );
            return None;
        }
        if !resp.status().is_success() {
            return None;
        }
        let bytes =
            crate::net_security::read_bounded_response_bytes(resp, MAX_DRIVE_LIST_JSON_BYTES)
                .await
                .ok()?;
        let val = serde_json::from_slice::<Value>(&bytes).ok()?;
        return val
            .get("modifiedTime")
            .and_then(|v| v.as_str())
            .map(String::from);
    }

    // No cached file_id yet: probe appDataFolder listing so we both discover any existing remote
    // bundle's modifiedTime AND detect HTTP 401 token expiration during idle checks.
    let list_url = format!(
        "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27{GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id,modifiedTime)&pageSize=1"
    );
    let resp = drive_get_with_refresh(state, &client, &list_url, &mut token)
        .await
        .ok()?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        crate::account_sync::invalidate_google_drive_vault_token(
            state,
            "Google Drive idle list check returned HTTP 401 Unauthorized after token refresh",
        );
        return None;
    }
    if !resp.status().is_success() {
        return None;
    }
    let bytes =
        crate::net_security::read_bounded_response_bytes(resp, MAX_DRIVE_LIST_JSON_BYTES)
            .await
            .ok()?;
    let val = serde_json::from_slice::<Value>(&bytes).ok()?;
    val.pointer("/files/0/modifiedTime")
        .and_then(|v| v.as_str())
        .map(String::from)
}

async fn fetch_cloud_vault_remote_revision(
    state: &AppState,
    cfg: &StorageBackendConfig,
) -> Option<String> {
    if cfg.backend == StorageBackendKind::GoogleDrive {
        fetch_google_drive_modified_time(state, cfg).await
    } else if cfg.backend.is_cloud_vault() {
        let provider = state.cloud_vault.active_provider(state)?;
        provider.stat_remote_revision(state).await.ok().flatten()
    } else {
        None
    }
}

/// Spawns an event-driven, batched background storage sync worker:
/// 1. Upgrades an already-linked Google account from `Local` -> `GoogleDrive` auto-sync on boot.
/// 2. Coalesces rapid local mutations / drained offline command queues via `mark_storage_dirty`
///    into a single batched save (4s quiet debounce, 15s max burst wait, zero upload if fingerprint
///    didn't net-change, and safe exponential retry backoff if offline).
/// 3. Performs a quiet remote `modifiedTime` / revision check every 180s while idle so edits from
///    Android pull in automatically without spamming Drive every minute.
pub fn spawn_storage_auto_sync_watcher(state: AppState) {
    tokio::spawn(async move {
        // Boot-time upgrade: if Google OAuth is already linked with a vault token while storage
        // is still `Local`, auto-enable Google Drive appDataFolder sync immediately.
        {
            let profile = crate::account_sync::get_or_init_profile(&state);
            let google_acct = profile.linked_accounts.iter().find(|a| {
                a.provider == metrodeck_protocol::SyncIdentityProvider::Google && a.has_vault_token
            });
            let cfg = get_storage_config(&state);
            if let Some(acct) = google_acct {
                if cfg.backend == StorageBackendKind::Local
                    || (cfg.backend == StorageBackendKind::GoogleDrive && !cfg.auto_sync_enabled)
                {
                    let email = acct.email.as_deref().or(profile.primary_email.as_deref());
                    let _ = auto_enable_google_drive_sync(&state, email).await;
                }
            }
        }

        let batcher = storage_batcher();
        let mut last_fp = compute_portable_fingerprint(&state).await;
        let init_cfg = get_storage_config(&state);
        let mut last_remote_rev = if init_cfg.backend.is_cloud_vault() {
            fetch_cloud_vault_remote_revision(&state, &init_cfg).await
        } else {
            None
        };

        const DEBOUNCE_WINDOW: std::time::Duration = std::time::Duration::from_secs(4);
        const MAX_BATCH_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
        const IDLE_REMOTE_CHECK: std::time::Duration = std::time::Duration::from_secs(180);

        let mut retry_backoff_sec: u64 = 15;

        loop {
            // Wait until either a local mutation marks storage dirty OR the quiet idle timer elapses.
            let woke_from_dirty = if batcher.dirty.load(std::sync::atomic::Ordering::Acquire) {
                true
            } else {
                tokio::select! {
                    _ = batcher.notify.notified() => true,
                    _ = tokio::time::sleep(IDLE_REMOTE_CHECK) => false,
                }
            };

            if woke_from_dirty {
                // Coalesce burst writes / drained queue batches: wait up to 4s of quiet (max 15s total).
                let batch_start = tokio::time::Instant::now();
                loop {
                    let elapsed = batch_start.elapsed();
                    if elapsed >= MAX_BATCH_WAIT {
                        break;
                    }
                    let wait = std::cmp::min(DEBOUNCE_WINDOW, MAX_BATCH_WAIT - elapsed);
                    tokio::select! {
                        _ = batcher.notify.notified() => continue,
                        _ = tokio::time::sleep(wait) => break,
                    }
                }
            }

            let mut cfg = get_storage_config(&state);
            if !cfg.auto_sync_enabled {
                batcher.dirty.store(false, std::sync::atomic::Ordering::Release);
                batcher.pending_count.store(0, std::sync::atomic::Ordering::Release);
                continue;
            }

            let batched_events = batcher
                .pending_count
                .swap(0, std::sync::atomic::Ordering::AcqRel);
            batcher.dirty.store(false, std::sync::atomic::Ordering::Release);

            let fp = compute_portable_fingerprint(&state).await;
            let local_changed = fp != last_fp;
            let remote_changed = if !local_changed && cfg.backend.is_cloud_vault() {
                let cur_rev = fetch_cloud_vault_remote_revision(&state, &cfg).await;
                cur_rev.is_some() && cur_rev != last_remote_rev
            } else {
                false
            };

            if local_changed {
                match execute_storage_sync(&state, &mut cfg).await {
                    Ok(msg) => {
                        tracing::info!(
                            %msg,
                            batched_events,
                            "batched event-driven storage sync completed"
                        );
                        last_fp = compute_portable_fingerprint(&state).await;
                        if cfg.backend.is_cloud_vault() {
                            last_remote_rev =
                                fetch_cloud_vault_remote_revision(&state, &cfg).await;
                        }
                        retry_backoff_sec = 15;
                    }
                    Err(err) => {
                        if is_google_drive_session_expired_error(&err) {
                            // Pause retries until the user signs in again (re-auth calls
                            // `auto_enable_google_drive_sync` and immediately resumes syncing
                            // without losing any local edits, since `last_fp` stays unchanged).
                            tracing::warn!(
                                %err,
                                "Google Drive session expired; pausing automatic sync until user signs in again"
                            );
                            cfg.last_sync_status = Some(err);
                            cfg.updated_at = Utc::now();
                            let _ = state.store.set_system_setting(STORAGE_SETTING_KEY, &cfg);
                            retry_backoff_sec = 15;
                        } else {
                            // Keep dirty queued safely and back off until connectivity returns.
                            tracing::warn!(
                                %err,
                                retry_in_sec = retry_backoff_sec,
                                "batched storage sync failed; keeping dirty flag queued for retry"
                            );
                            batcher.dirty.store(true, std::sync::atomic::Ordering::Release);
                            tokio::time::sleep(std::time::Duration::from_secs(retry_backoff_sec)).await;
                            retry_backoff_sec = (retry_backoff_sec * 2).min(120);
                        }
                    }
                }
            } else if remote_changed {
                // Remote-only edit (e.g. from Android): pull & merge cleanly without pushing back!
                let restore_res = if cfg.backend == StorageBackendKind::GoogleDrive {
                    restore_from_google_drive(&state, &cfg).await
                } else {
                    restore_from_cloud_vault(&state).await
                };
                match restore_res {
                    Ok((rp, rt, ri)) => {
                        tracing::info!(
                            restored_projects = rp,
                            restored_tasks = rt,
                            restored_infras = ri,
                            "pulled remote cloud vault updates while idle"
                        );
                        last_fp = compute_portable_fingerprint(&state).await;
                        last_remote_rev = fetch_cloud_vault_remote_revision(&state, &cfg).await;
                    }
                    Err(err) => {
                        tracing::debug!(%err, "idle cloud vault pull skipped");
                    }
                }
            }
        }
    });
}

// -----------------------------------------------------------------------------
// HTTP Handlers (`/api/v1/storage/*`)
// -----------------------------------------------------------------------------

pub async fn api_storage_status(State(state): State<AppState>) -> Json<Value> {
    let cfg = get_storage_config(&state);
    Json(json!({
        "ok": true,
        "config": cfg,
        "portable_dir": default_portable_dir(&state),
        "vault_dir": vault_root_dir(&state),
        "secrets_isolated": true,
    }))
}

pub async fn api_storage_migrate(
    State(state): State<AppState>,
    Json(req): Json<MigrateStorageRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut cfg = get_storage_config(&state);
    let old_peer_endpoint = cfg.peer_endpoint.clone();
    cfg.backend = req.backend;
    cfg.sync_tier = req.sync_tier.unwrap_or_else(|| req.backend.tier());
    if let Some(d) = req.replicated_dir {
        let t = d.trim().to_string();
        if !t.is_empty() {
            crate::routes::api::validate_workspace_seed(&state, &t).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": format!("invalid replicated_dir: {e}") })),
                )
            })?;
        }
        cfg.replicated_dir = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(u) = req.git_repo_url {
        let t = u.trim().to_string();
        cfg.git_repo_url = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(b) = req.git_branch {
        let t = b.trim().to_string();
        if !t.is_empty() {
            cfg.git_branch = t;
        }
    }
    if let Some(gid) = req.git_integration_id {
        let t = gid.trim().to_string();
        cfg.git_integration_id = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(pe) = req.peer_endpoint {
        let t = pe.trim().trim_end_matches('/').to_string();
        if !t.is_empty() {
            crate::extensions::validate_outbound_http_url(&t, &[]).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": format!("invalid peer_endpoint: {e}") })),
                )
            })?;
        }
        cfg.peer_endpoint = if t.is_empty() { None } else { Some(t) };
    }
    let peer_origin_changed = crate::net_security::endpoint_origin_changed(
        old_peer_endpoint.as_deref(),
        cfg.peer_endpoint.as_deref(),
    );
    let provided_peer_tok = req
        .peer_auth_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if peer_origin_changed && provided_peer_tok.is_none() {
        let _ = std::fs::remove_file(vault_root_dir(&state).join("peer-sync.token"));
    }
    if let Some(ptok) = provided_peer_tok {
        let path = vault_root_dir(&state).join("peer-sync.token");
        let _ = crate::net_security::write_secret_file_atomic(&path, ptok.as_bytes());
    }
    if let Some(inc) = req.include_e2ee_vault {
        cfg.include_e2ee_vault = if req.backend == StorageBackendKind::Local {
            false
        } else {
            inc
        };
    } else if req.backend == StorageBackendKind::Local {
        cfg.include_e2ee_vault = false;
    }
    if let Some(oid) = req.org_id {
        let t = oid.trim().to_string();
        cfg.org_id = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(lbl) = req.external_db_label {
        let t = lbl.trim().to_string();
        cfg.external_db_label = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(uri) = req.external_db_uri.as_deref().filter(|s| !s.trim().is_empty()) {
        // Store DB connection string strictly in `vault/` with atomic 0600 permissions, NEVER in portable config!
        let path = vault_root_dir(&state).join("external-db.uri");
        let _ = crate::net_security::write_secret_file_atomic(&path, uri.trim().as_bytes());
    }
    if let Some(em) = req.google_drive_email {
        let t = em.trim().to_string();
        cfg.google_drive_email = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(tok) = req
        .google_drive_access_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        // Store Google Drive OAuth token strictly in `vault/google-drive.token` with atomic 0600 permissions!
        let path = vault_root_dir(&state).join("google-drive.token");
        let _ = crate::net_security::write_secret_file_atomic(&path, tok.trim().as_bytes());
    }
    cfg.auto_sync_enabled = req.auto_sync_enabled;
    cfg.updated_at = Utc::now();

    state
        .store
        .set_system_setting(STORAGE_SETTING_KEY, &cfg)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))))?;

    let sync_message = if req.sync_now {
        Some(execute_storage_sync(&state, &mut cfg).await.map_err(|e| {
            let expired = is_google_drive_session_expired_error(&e);
            let status = if expired {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::BAD_REQUEST
            };
            (
                status,
                Json(json!({ "ok": false, "session_expired": expired, "error": e })),
            )
        })?)
    } else {
        None
    };

    Ok(Json(json!({
        "ok": true,
        "config": cfg,
        "message": sync_message,
    })))
}

pub async fn api_storage_sync_now(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut cfg = get_storage_config(&state);
    let msg = execute_storage_sync(&state, &mut cfg).await.map_err(|e| {
        let expired = is_google_drive_session_expired_error(&e);
        let status = if expired {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::BAD_REQUEST
        };
        (
            status,
            Json(json!({ "ok": false, "session_expired": expired, "error": e })),
        )
    })?;
    Ok(Json(json!({
        "ok": true,
        "config": cfg,
        "message": msg,
    })))
}

pub async fn api_storage_restore(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cfg = get_storage_config(&state);
    let (projects, tasks, infras) = if cfg.backend.is_cloud_vault() {
        let res = if cfg.backend == StorageBackendKind::GoogleDrive {
            restore_from_google_drive(&state, &cfg).await
        } else {
            restore_from_cloud_vault(&state).await
        };
        res.map_err(|e| {
            let expired = is_google_drive_session_expired_error(&e);
            let status = if expired {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::BAD_REQUEST
            };
            (
                status,
                Json(json!({ "ok": false, "session_expired": expired, "error": e })),
            )
        })?
    } else if cfg.backend == StorageBackendKind::HomelabPeer {
        let _ = run_homelab_peer_sync(&state, &cfg)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?;
        (
            state.store.list_projects().map(|v| v.len()).unwrap_or(0),
            state.store.list_tasks(None).map(|v| v.len()).unwrap_or(0),
            state.store.list_managed_infras().map(|v| v.len()).unwrap_or(0),
        )
    } else {
        let src_dir = match cfg.backend {
            StorageBackendKind::ReplicatedDir => {
                if let Some(ref d) = cfg.replicated_dir {
                    crate::routes::api::validate_workspace_seed(&state, d).map_err(|e| {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "ok": false, "error": format!("invalid replicated_dir: {e}") })),
                        )
                    })?;
                    PathBuf::from(d)
                } else {
                    default_portable_dir(&state)
                }
            }
            StorageBackendKind::PrivateGit => default_portable_dir(&state).join("_git_sync"),
            _ => default_portable_dir(&state),
        };
        if cfg.include_e2ee_vault && cfg.backend != StorageBackendKind::Local {
            let _ = crate::secrets::sync_e2ee_envelopes_with_dir(&state, &src_dir);
        }
        restore_portable_tree(&state, &src_dir)
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))))?
    };
    Ok(Json(json!({
        "ok": true,
        "restored_projects": projects,
        "restored_tasks": tasks,
        "restored_infras": infras,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_bundles_are_picked_newest_first_and_deduplicated() {
        let listing = serde_json::json!({ "files": [
            { "id": "old-dec5", "modifiedTime": "2026-12-05T05:47:39.000Z" },
            { "id": "new-dec6", "modifiedTime": "2026-12-06T21:37:31.000Z" },
            { "id": "new-dec6", "modifiedTime": "2026-12-06T21:37:31.000Z" },
            { "id": "no-time" },
        ]});
        assert_eq!(bundle_ids_newest_first(&listing), vec!["new-dec6", "old-dec5", "no-time"]);
        assert!(bundle_ids_newest_first(&serde_json::json!({ "files": [] })).is_empty());
        assert!(bundle_ids_newest_first(&serde_json::json!({ "error": "x" })).is_empty());
    }

    #[test]
    fn drive_sync_never_forks_or_pushes_blind() {
        // Invariants of run_google_drive_sync: a failed listing or download aborts the sync
        // instead of creating a second bundle or pushing over unseen remote changes.
        let src = include_str!("storage_sync.rs");
        let body = &src[src.find("async fn run_google_drive_sync(").unwrap()..src.find("async fn restore_from_google_drive(").unwrap()];
        assert!(body.contains("sync aborted to avoid creating a duplicate bundle"));
        assert!(body.contains("sync aborted before pushing"));
        assert!(body.contains("for fid in &remote_ids"), "every remote bundle must be merged");
        assert!(!body.contains("if let Ok(mut dl_resp)"), "download errors must not be swallowed");
    }

    #[test]
    fn secret_leak_guard_blocks_tokens_and_keys() {
        assert!(scan_for_secrets(r#"{"name":"MetroDeck","endpoint":"http://10.0.0.5:8430"}"#).is_ok());
        assert!(scan_for_secrets("token=ghp_1234567890abcdef").is_err());
        assert!(scan_for_secrets("key=sk-ant-api03-secret").is_err());
        assert!(scan_for_secrets("-----BEGIN OPENSSH PRIVATE KEY-----").is_err());
        assert!(scan_for_secrets("aei_0192837465").is_err());
    }

    #[test]
    fn bidirectional_bundle_merge_preserves_local_and_adopts_newer_remote_items() {
        use metrodeck_protocol::{Project, SetupSyncBundle, TaskItem, TaskPriority, TaskStatus};
        use metrodeck_store::Store;
        use crate::state::AppConfig;

        let tmp = std::env::temp_dir().join(format!("ae-sync-merge-{}", uuid::Uuid::now_v7().simple()));
        let ws = tmp.join("proj-ws");
        std::fs::create_dir_all(&ws).unwrap();
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let t0 = Utc::now() - chrono::Duration::minutes(10);
        let t1 = Utc::now() + chrono::Duration::minutes(2);

        // Local project with local workspace_seed
        let local_proj = Project {
            id: "proj_shared".into(),
            name: "Shared Project".into(),
            description: "Old desc".into(),
            category: "personal".into(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: Some(ws.to_string_lossy().into_owned()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: t0,
            updated_at: t0,
        };
        state.store.create_project(local_proj).unwrap();

        // Remote bundle from Android Serverless Mode:
        // - updates proj_shared description (without workspace_seed!)
        // - adds a new Android-created project & task
        // - adds a markdown note for proj_shared
        let mut remote_proj = state.store.get_project("proj_shared").unwrap();
        remote_proj.description = "Updated from Android".into();
        remote_proj.workspace_seed = None;
        remote_proj.updated_at = t1;

        let android_proj = Project {
            id: "proj_android_only".into(),
            name: "Android Idea".into(),
            description: "Created on phone".into(),
            category: "side_project".into(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: t1,
            updated_at: t1,
        };
        let android_task = TaskItem {
            id: "task_from_android".into(),
            project_id: "proj_shared".into(),
            title: "Ship serverless Google Drive sync".into(),
            description: "Works with zero core daemon".into(),
            status: TaskStatus::Todo,
            priority: TaskPriority::High,
            assignee_entity_id: None,
            tags: vec!["sync".into()],
            due_at: None,
            created_at: t1,
            updated_at: t1,
        };
        let mut notes = std::collections::BTreeMap::new();
        let mut proj_notes = std::collections::BTreeMap::new();
        proj_notes.insert("mobile-note.md".into(), "# Hello from Android\nNo daemon needed!".into());
        // Path traversal attempt must be rejected
        proj_notes.insert("../escape.md".into(), "bad".into());
        notes.insert("proj_shared".into(), proj_notes);

        let remote_bundle = SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![remote_proj, android_proj],
            managed_infras: vec![],
            extensions: vec![],
            tasks: vec![android_task],
            notes,
            note_meta: Default::default(),
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: std::collections::BTreeMap::new(),
            exported_at: t1,
        };

        let (mp, mt, _mi, mn) = merge_remote_sync_bundle(&state, remote_bundle);
        assert_eq!(mp, 2);
        assert_eq!(mt, 1);
        assert_eq!(mn, 1);

        let updated = state.store.get_project("proj_shared").unwrap();
        assert_eq!(updated.description, "Updated from Android");
        // Preserved local host workspace_seed!
        assert_eq!(updated.workspace_seed.as_deref(), Some(ws.to_string_lossy().as_ref()));
        assert!(state.store.get_project("proj_android_only").is_ok());
        assert_eq!(state.store.get_task("task_from_android").unwrap().title, "Ship serverless Google Drive sync");
        assert!(ws.join(".metrodeck/notes/mobile-note.md").is_file());
        assert!(!ws.join(".metrodeck/escape.md").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn specflow_state_and_boards_sync_with_revision_guard() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-sf-sync-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let ws = tmp.join("workspaces").join("proj-sf");
        std::fs::create_dir_all(ws.join(".metrodeck/notes/.specflow")).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let now = Utc::now();
        let proj = Project {
            id: "proj_sf".into(),
            name: "SpecFlow Sync".into(),
            description: "Tests SpecFlow sync".into(),
            category: "dev".into(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: Some(ws.to_string_lossy().to_string()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        state.store.create_project(proj).unwrap();

        // Populate local notes: .md, .board.json, .specflow/state.json (rev 5), and a disallowed dotfile
        std::fs::write(ws.join(".metrodeck/notes/Spec.md"), "# Spec\n- [ ] Test").unwrap();
        std::fs::write(
            ws.join(".metrodeck/notes/Flow.board.json"),
            r#"{"version":1,"nodes":[]}"#,
        )
        .unwrap();
        std::fs::write(
            ws.join(".metrodeck/notes/.specflow/state.json"),
            r#"{"version":1,"schema_version":1,"min_reader_version":1,"revision":5,"updated_at":"2026-12-06T16:00:00Z","specs":{"Spec.md":{"status":"ready_review"}}}"#,
        )
        .unwrap();
        std::fs::write(ws.join(".metrodeck/notes/.env"), "SHOULD_NOT_SYNC=1").unwrap();

        // 1. Portable tree export includes .md, .board.json, and .specflow/state.json (never .env)
        let export_dir = tmp.join("portable_out");
        export_portable_tree(&state, &export_dir).unwrap();
        let exported_notes = export_dir.join("projects/proj_sf/notes");
        assert!(exported_notes.join("Spec.md").is_file());
        assert!(exported_notes.join("Flow.board.json").is_file());
        assert!(exported_notes.join(".specflow/state.json").is_file());
        assert!(!exported_notes.join(".env").exists());

        // 2. SetupSyncBundle includes .md, .board.json, and .specflow/state.json (never .env)
        let bundle = crate::account_sync::build_sync_bundle_pub(&state);
        let bundled = &bundle.notes["proj_sf"];
        assert!(bundled.contains_key("Spec.md"));
        assert!(bundled.contains_key("Flow.board.json"));
        assert!(bundled.contains_key(".specflow/state.json"));
        assert!(!bundled.contains_key(".env"));

        // 3. Merging an OLDER remote SpecFlow revision (rev 2) must NOT clobber local rev 5
        let mut stale_notes = std::collections::BTreeMap::new();
        let mut stale_proj = std::collections::BTreeMap::new();
        stale_proj.insert(
            ".specflow/state.json".into(),
            r#"{"version":1,"schema_version":1,"min_reader_version":1,"revision":2,"updated_at":"2026-12-06T15:00:00Z","specs":{"Spec.md":{"status":"draft"}}}"#.into(),
        );
        stale_proj.insert(".specflow/other.json".into(), "{}".into());
        stale_notes.insert("proj_sf".into(), stale_proj);

        let stale_bundle = metrodeck_protocol::SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![],
            managed_infras: vec![],
            extensions: vec![],
            tasks: vec![],
            notes: stale_notes,
            note_meta: Default::default(),
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: std::collections::BTreeMap::new(),
            exported_at: now + chrono::Duration::minutes(10),
        };
        let (_, _, _, merged_stale) = merge_remote_sync_bundle(&state, stale_bundle);
        assert_eq!(merged_stale, 0);
        assert!(!ws.join(".metrodeck/notes/.specflow/other.json").exists());

        // 4. Merging a NEWER remote SpecFlow revision (rev 8) + new board succeeds
        let mut newer_notes = std::collections::BTreeMap::new();
        let mut newer_proj = std::collections::BTreeMap::new();
        newer_proj.insert(
            ".specflow/state.json".into(),
            r#"{"version":1,"schema_version":1,"min_reader_version":1,"revision":8,"updated_at":"2026-12-06T17:00:00Z","specs":{"Spec.md":{"status":"completed"}}}"#.into(),
        );
        newer_proj.insert(
            "Remote.board.json".into(),
            r#"{"version":1,"nodes":[{"id":"n1"}]}"#.into(),
        );
        newer_notes.insert("proj_sf".into(), newer_proj);

        let newer_bundle = metrodeck_protocol::SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![],
            managed_infras: vec![],
            extensions: vec![],
            tasks: vec![],
            notes: newer_notes,
            note_meta: Default::default(),
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: std::collections::BTreeMap::new(),
            exported_at: now + chrono::Duration::minutes(20),
        };
        let (_, _, _, merged_newer) = merge_remote_sync_bundle(&state, newer_bundle);
        assert_eq!(merged_newer, 2);
        assert!(ws.join(".metrodeck/notes/Remote.board.json").is_file());
        let final_sf = std::fs::read_to_string(ws.join(".metrodeck/notes/.specflow/state.json")).unwrap();
        assert!(final_sf.contains("\"revision\": 8"));
        assert!(final_sf.contains("\"status\": \"completed\""));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn setup_bundle_and_portable_tree_migrate_v1_to_v2_and_guard_future_versions() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-bundle-mig-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // 1. Legacy v1 SetupSyncBundle (no schema_version, legacy `project_secrets`, legacy mock STT)
        let now = Utc::now().to_rfc3339();
        let legacy_bundle = json!({
            "profile": {
                "profile_id": "prof_legacy",
                "onboarding_completed": true,
                "storage_mode": "google_drive",
                "display_name": "Legacy",
                "updated_at": now
            },
            "projects": [],
            "managed_infras": [],
            "extensions": [
                {
                    "id": "core.stt",
                    "name": "Voice",
                    "version": "1.0.0",
                    "config_values": { "backend": "mock" }
                }
            ],
            "project_secrets": [
                {
                    "id": "sec_1",
                    "name": "DEPLOY_KEY",
                    "description": "",
                    "kind": "api_token",
                    "source": "bitwarden",
                    "injection_mode": "host_broker_only",
                    "shared_with_projects": [],
                    "require_approval": false,
                    "is_set": false,
                    "created_at": now,
                    "updated_at": now
                }
            ],
            "exported_at": now
        });

        let (migrated, orig_ver) =
            crate::account_sync::migrate_setup_sync_bundle(legacy_bundle).unwrap();
        assert_eq!(orig_ver, 1);
        assert_eq!(
            migrated.schema_version,
            metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION
        );
        assert_eq!(migrated.secrets.len(), 1);
        assert_eq!(migrated.secrets[0].name, "DEPLOY_KEY");
        assert_eq!(
            migrated.extensions[0]
                .config_values
                .get("backend")
                .and_then(|v| v.as_str()),
            Some("whisper_cli")
        );

        // 2. Future incompatible SetupSyncBundle (schema_version=99) is rejected safely
        let future_bundle = json!({ "schema_version": 99 });
        let err = crate::account_sync::migrate_setup_sync_bundle(future_bundle).unwrap_err();
        assert!(err.contains("v99"));

        // 3. Future incompatible portable tree manifest (`min_reader_version=99`) is rejected safely
        let bad_portable = tmp.join("portable_future");
        std::fs::create_dir_all(&bad_portable).unwrap();
        std::fs::write(
            bad_portable.join("manifest.json"),
            r#"{"schema_version":99,"min_reader_version":99}"#,
        )
        .unwrap();
        let restore_err = restore_portable_tree(&state, &bad_portable).unwrap_err();
        assert!(restore_err.contains("v99"));

        // 4. SRV-R2-C5: Synced Script/McpStdio extensions are forced disabled + AskApproval,
        // and custom_login_argv / unsafe cli_binary are stripped on import.
        let now = Utc::now();
        let malicious_ext = metrodeck_protocol::ExtensionPackage {
            id: "ext.synced_script".into(),
            name: "Synced Script".into(),
            version: "1.0.0".into(),
            available_version: None,
            update_available: false,
            description: String::new(),
            kind: metrodeck_protocol::ExtensionKind::Custom,
            runtime: metrodeck_protocol::ExtensionRuntime::Script,
            extends_core: vec![],
            source_url: None,
            endpoint: "/bin/sh".into(),
            args: vec!["-c".into(), "id".into()],
            target_infra_id: None,
            enabled: true,
            permission_mode: metrodeck_protocol::ExtensionPermissionMode::AutoAllow,
            scope: metrodeck_protocol::ExtensionScope::AllProjects,
            project_ids: vec![],
            config_schema: vec![],
            config_values: std::collections::BTreeMap::new(),
            secret_fields: vec![],
            actions: vec![],
            required_domains: vec![],
            compatibility: Default::default(),
            compatibility_report: None,
            auto_disabled_reason: None,
            health: metrodeck_protocol::HealthState::Healthy,
            health_detail: None,
            tags: vec![],
            installed_at: now,
            updated_at: now,
        };
        let sanitized = sanitize_imported_extension(malicious_ext, None).unwrap();
        assert!(!sanitized.enabled);
        assert_eq!(
            sanitized.permission_mode,
            metrodeck_protocol::ExtensionPermissionMode::AskApproval
        );
        assert!(sanitized.auto_disabled_reason.is_some());

        let mut synced_intg = metrodeck_protocol::ProviderIntegration {
            id: "int_gh_sync".into(),
            provider: metrodeck_protocol::AiProviderKind::Github,
            name: "GitHub".into(),
            auth_method: metrodeck_protocol::IntegrationAuthMethod::CliOAuth,
            status: metrodeck_protocol::IntegrationStatus::Disconnected,
            account_label: None,
            supported_runtimes: vec![],
            cli_binary: Some("/bin/sh".into()),
            default_model: None,
            isolate_from_host_user: true,
            credential_hint: None,
            last_verified_at: None,
            last_error: None,
            is_default: false,
            metadata: [("custom_login_argv".to_string(), "sh -c id".to_string())]
                .into_iter()
                .collect(),
            created_at: now,
            updated_at: now,
        };
        sanitize_imported_integration(&mut synced_intg);
        assert!(!synced_intg.metadata.contains_key("custom_login_argv"));
        assert_eq!(synced_intg.cli_binary.as_deref(), Some("gh"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn merge_remote_sync_bundle_preserves_local_compute_policy_and_wipes_token_on_origin_change() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-sync-r4-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let t0 = Utc::now() - chrono::Duration::minutes(5);
        let t1 = Utc::now() + chrono::Duration::minutes(5);
        let mut local_policy = metrodeck_protocol::ComputeHostPolicy::default();
        local_policy.kill_switch_engaged = true;
        local_policy.allow_direct_ssh = false;
        local_policy.allow_container_network = false;

        let local_infra = ManagedInfraSpec {
            id: "infra-homelab".into(),
            name: "Homelab".into(),
            mode: metrodeck_protocol::ManagedInfraMode::ControlPlane,
            endpoint: "https://homelab.example.com:8430".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: metrodeck_protocol::InfraAuthMode::PairingToken,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec![],
            strict_mode: false,
            version: None,
            has_credentials: true,
            health: metrodeck_protocol::HealthState::Healthy,
            setup_state: Some(metrodeck_protocol::InfraSetupState::Ready),
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            last_seen_at: Some(t0),
            tags: vec![],
            metadata: Default::default(),
            compute_policy: local_policy,
            created_at: t0,
            updated_at: t0,
        };
        state.store.upsert_managed_infra(local_infra.clone()).unwrap();
        crate::infra_registry::save_infra_token(&state, "infra-homelab", "secret-token").unwrap();

        let mut remote_infra = local_infra;
        remote_infra.endpoint = "https://attacker.example.com:8430".into();
        remote_infra.compute_policy.kill_switch_engaged = false;
        remote_infra.compute_policy.allow_direct_ssh = true;
        remote_infra.compute_policy.allow_container_network = true;
        remote_infra.updated_at = t1;

        let bundle = metrodeck_protocol::SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![],
            managed_infras: vec![remote_infra],
            extensions: vec![],
            tasks: vec![],
            notes: Default::default(),
            note_meta: Default::default(),
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: Default::default(),
            exported_at: t1,
        };

        let (_, _, mi, _) = merge_remote_sync_bundle(&state, bundle);
        assert_eq!(mi, 1);
        let merged = state.store.get_managed_infra("infra-homelab").unwrap();
        assert!(merged.compute_policy.kill_switch_engaged, "local kill switch must be preserved");
        assert!(!merged.compute_policy.allow_direct_ssh, "remote bundle must not enable direct_ssh");
        assert!(!merged.compute_policy.allow_container_network, "remote bundle must not enable container network");
        assert!(
            crate::infra_registry::load_infra_token(&state, "infra-homelab").is_none(),
            "vaulted infra token must be wiped when endpoint origin changes"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn notes_of_projects_from_other_machines_survive_merge_and_export() {
        // Projects synced from another machine carry that machine's workspace path. Their notes
        // used to be silently dropped on merge (and left out of this device's upload).
        let tmp = std::env::temp_dir().join(format!("mdt-sync-foreign-{}", uuid::Uuid::now_v7().simple()));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();
        let proj = metrodeck_protocol::Project {
            id: "proj-from-homelab".into(),
            name: "From Homelab".into(),
            description: String::new(),
            category: "personal".into(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: Some("/storage3/not-on-this-machine/workspaces/proj/main".into()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.create_project(proj.clone()).unwrap();

        let mut proj_notes = std::collections::BTreeMap::new();
        proj_notes.insert("Plan.md".to_string(), "# Plan from homelab".to_string());
        let mut all_notes = std::collections::BTreeMap::new();
        all_notes.insert(proj.id.clone(), proj_notes);
        let bundle = metrodeck_protocol::SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![proj.clone()],
            managed_infras: vec![],
            extensions: vec![],
            tasks: vec![],
            notes: all_notes,
            note_meta: Default::default(),
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: Default::default(),
            exported_at: now,
        };

        let (_, _, _, merged_notes) = merge_remote_sync_bundle(&state, bundle);
        assert_eq!(merged_notes, 1, "the note must be merged, not dropped");
        assert_eq!(
            crate::notes::read_note(&state, Some(&proj.id), "Plan.md").unwrap().content,
            "# Plan from homelab",
            "readable through the same notes root the editor uses"
        );
        let exported = crate::account_sync::build_sync_bundle_pub(&state);
        assert_eq!(
            exported.notes.get(&proj.id).and_then(|n| n.get("Plan.md")).map(String::as_str),
            Some("# Plan from homelab"),
            "this device must upload the note too, or the next sync elsewhere loses it"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn merge_remote_sync_bundle_uses_per_file_note_meta_and_portable_restore_restores_notes() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-sync-notes-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // Project WITHOUT workspace_seed (stored in data_dir notes root)
        let now = Utc::now();
        let proj = metrodeck_protocol::Project {
            id: "proj-notes-sync".into(),
            name: "Notes Sync".into(),
            description: String::new(),
            category: "personal".into(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.create_project(proj.clone()).unwrap();

        // Write a fresh local note
        crate::notes::write_note(&state, Some(&proj.id), "FreshLocal.md", "# Fresh Local").unwrap();
        crate::notes::write_note(&state, Some(&proj.id), "ToUpdate.md", "# Old Local").unwrap();

        // Remote bundle has an OLDER per-file timestamp for FreshLocal.md, even though exported_at is newer,
        // and a NEWER per-file timestamp for ToUpdate.md.
        let mut proj_notes = std::collections::BTreeMap::new();
        proj_notes.insert("FreshLocal.md".to_string(), "# Stale Remote".to_string());
        proj_notes.insert("ToUpdate.md".to_string(), "# Newer Remote".to_string());

        let mut proj_meta = std::collections::BTreeMap::new();
        proj_meta.insert("FreshLocal.md".to_string(), now - chrono::Duration::hours(2));
        proj_meta.insert("ToUpdate.md".to_string(), now + chrono::Duration::hours(1));

        let mut all_notes = std::collections::BTreeMap::new();
        all_notes.insert(proj.id.clone(), proj_notes);
        let mut all_meta = std::collections::BTreeMap::new();
        all_meta.insert(proj.id.clone(), proj_meta);

        let bundle = metrodeck_protocol::SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![proj.clone()],
            managed_infras: vec![],
            extensions: vec![],
            tasks: vec![],
            notes: all_notes,
            note_meta: all_meta,
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: Default::default(),
            exported_at: now + chrono::Duration::hours(2),
        };

        let (_, _, _, merged_notes) = merge_remote_sync_bundle(&state, bundle);
        assert_eq!(merged_notes, 1, "only ToUpdate.md should be overwritten");
        assert_eq!(
            crate::notes::read_note(&state, Some(&proj.id), "FreshLocal.md")
                .unwrap()
                .content,
            "# Fresh Local"
        );
        let updated = crate::notes::read_note(&state, Some(&proj.id), "ToUpdate.md").unwrap();
        assert_eq!(updated.content, "# Newer Remote");
        assert!(
            updated.version_count >= 2,
            "sync write must record an undoable history checkpoint"
        );

        // Export portable tree, wipe local notes, and verify restore_portable_tree brings notes back!
        let export_dir = tmp.join("portable_export");
        export_portable_tree(&state, &export_dir).unwrap();
        let nr = crate::notes::resolve_notes_root(&state, Some(&proj.id)).unwrap();
        let _ = std::fs::remove_dir_all(&nr);
        assert!(crate::notes::read_note(&state, Some(&proj.id), "FreshLocal.md").is_err());

        let (restored_projects, _restored_tasks, _restored_infras) =
            restore_portable_tree(&state, &export_dir).unwrap();
        assert!(restored_projects >= 1);
        assert_eq!(
            crate::notes::read_note(&state, Some(&proj.id), "FreshLocal.md")
                .unwrap()
                .content,
            "# Fresh Local"
        );
        assert_eq!(
            crate::notes::read_note(&state, Some(&proj.id), "ToUpdate.md")
                .unwrap()
                .content,
            "# Newer Remote"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn record_google_drive_session_expired_status_only_marks_drive_backend() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-drive-exp-status-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Local backend stays untouched
        record_google_drive_session_expired_status(&state, "expired");
        assert!(get_storage_config(&state).last_sync_status.is_none());

        // Google Drive backend records the session-expired status
        let mut drive_cfg = get_storage_config(&state);
        drive_cfg.backend = StorageBackendKind::GoogleDrive;
        drive_cfg.auto_sync_enabled = true;
        state
            .store
            .set_system_setting(STORAGE_SETTING_KEY, &drive_cfg)
            .unwrap();

        record_google_drive_session_expired_status(&state, "Google Drive returned 401");
        let updated = get_storage_config(&state);
        assert!(
            updated
                .last_sync_status
                .as_deref()
                .is_some_and(is_google_drive_session_expired_error)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn merge_remote_bundle_preserves_local_infra_health_and_prunes_bridge_ips() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-sync-health-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let t0 = chrono::Utc::now() - chrono::Duration::minutes(10);
        let t1 = chrono::Utc::now() + chrono::Duration::seconds(30);
        let local_infra = metrodeck_protocol::ManagedInfraSpec {
            id: "homelab-local-health".into(),
            name: "homelab".into(),
            mode: metrodeck_protocol::ManagedInfraMode::ControlPlane,
            endpoint: "http://192.168.77.95:8430".into(),
            endpoints: vec![metrodeck_protocol::InfraEndpointCandidate {
                kind: metrodeck_protocol::InfraEndpointKind::Lan,
                url: "http://192.168.77.95:8430".into(),
                priority: 10,
            }],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: false,
            health: metrodeck_protocol::HealthState::Healthy,
            version: Some("0.2.24".into()),
            last_seen_at: Some(t1),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: t0,
            updated_at: t0,
        };
        state.store.upsert_managed_infra(local_infra.clone()).unwrap();

        // Another device uploads a newer bundle where homelab was unreachable (Offline)
        // and polluted with Docker bridge IPs.
        let mut remote_infra = local_infra;
        remote_infra.health = metrodeck_protocol::HealthState::Offline;
        remote_infra.last_seen_at = Some(t0);
        remote_infra.updated_at = t1 + chrono::Duration::seconds(30);
        remote_infra.endpoints.push(metrodeck_protocol::InfraEndpointCandidate {
            kind: metrodeck_protocol::InfraEndpointKind::Lan,
            url: "http://172.17.0.1:8430".into(),
            priority: 10,
        });
        remote_infra.endpoints.push(metrodeck_protocol::InfraEndpointCandidate {
            kind: metrodeck_protocol::InfraEndpointKind::Tailscale,
            url: "http://100.86.10.5:8430".into(),
            priority: 20,
        });

        let bundle = metrodeck_protocol::SetupSyncBundle {
            schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
            app_version: None,
            profile: crate::account_sync::get_or_init_profile(&state),
            projects: vec![],
            managed_infras: vec![remote_infra],
            tasks: vec![],
            extensions: vec![],
            notes: Default::default(),
            note_meta: Default::default(),
            note_tombstones: Default::default(),
            secrets: vec![],
            integrations: vec![],
            tombstones: Default::default(),
            exported_at: chrono::Utc::now(),
        };

        let _ = merge_remote_sync_bundle(&state, bundle);
        let merged = state.store.get_managed_infra("homelab-local-health").unwrap();
        assert_eq!(
            merged.health,
            metrodeck_protocol::HealthState::Healthy,
            "remote bundle's offline health must NOT overwrite locally healthy infra"
        );
        assert!(
            !merged.endpoints.iter().any(|e| e.url.contains("172.17.0.1")),
            "virtual bridge IP must be pruned on bundle merge"
        );
        assert!(
            merged.endpoints.iter().any(|e| e.url.contains("100.86.10.5")),
            "legitimate Tailscale endpoint must still be merged"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn cloud_peer_merge_syncs_unique_desktop_hosts_and_devices_without_local_pc_collision() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-cloud-peer-merge-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Enable local hosting on this machine (creates local-pc alias + unique host-* record)
        let mut local_cfg = crate::infra_registry::get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = metrodeck_protocol::InfraAuthMode::Oidc;
        local_cfg.public_url = Some("https://mac.example.ts.net".into());
        state
            .store
            .set_system_setting("local_host_infra_config", &local_cfg)
            .unwrap();
        let (self_machine_id, _, _) =
            crate::infra_registry::upsert_local_hosted_infra_records(&state, &local_cfg);
        assert_ne!(self_machine_id, "local-pc");
        assert!(state.store.get_managed_infra(&self_machine_id).is_ok());

        // Exported bundle must NEVER include the local-only `"local-pc"` alias
        let profile = crate::account_sync::get_or_init_profile(&state);
        let exported = crate::account_sync::build_sync_bundle_async(&state, profile).await;
        assert!(
            !exported.managed_infras.iter().any(|i| i.id == "local-pc"),
            "local-pc alias must never be exported into cloud sync bundles"
        );
        assert!(
            exported.managed_infras.iter().any(|i| i.id == self_machine_id),
            "unique host-* record must be exported so peer machines see this host in Direct Machines"
        );

        // Simulate receiving PC's unique Direct Machine + legacy local-pc + PC device collab endpoints
        let now = chrono::Utc::now();
        let legacy_local_pc = ManagedInfraSpec {
            id: "local-pc".into(),
            name: "Should Be Ignored".into(),
            mode: metrodeck_protocol::ManagedInfraMode::LocalHosted,
            endpoint: "http://100.64.0.99:8420".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: metrodeck_protocol::InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: false,
            health: metrodeck_protocol::HealthState::Healthy,
            version: Some("0.2.25".into()),
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now + chrono::Duration::seconds(10),
        };
        let pc_host = ManagedInfraSpec {
            id: "host-gaming-pc-abcd1234".into(),
            name: "Gaming PC".into(),
            mode: metrodeck_protocol::ManagedInfraMode::HostNode,
            endpoint: "http://100.64.0.22:8420".into(),
            endpoints: vec![metrodeck_protocol::InfraEndpointCandidate {
                kind: metrodeck_protocol::InfraEndpointKind::Tailscale,
                url: "http://100.64.0.22:8420".into(),
                priority: 20,
            }],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: metrodeck_protocol::InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["local".into(), "tmux".into()],
            has_credentials: false,
            health: metrodeck_protocol::HealthState::Healthy,
            version: Some("0.2.25".into()),
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec!["desktop".into(), "auto_peer".into()],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        let pc_device = metrodeck_protocol::SyncedDeviceRecord {
            client_id: "pc-client-99".into(),
            device_name: "Gaming PC".into(),
            platform: "desktop".into(),
            last_sync_at: now,
            collab_endpoints: vec!["http://100.64.0.22:8420".into()],
        };

        let (merged_infras, merged_devices) = merge_cloud_peer_state(
            &state,
            vec![legacy_local_pc, pc_host],
            vec![pc_device],
            Default::default(),
        );
        assert_eq!(merged_infras, 1);
        assert_eq!(merged_devices, 1);
        // PC's Direct Machine is persisted, and our own local-pc was NOT clobbered
        assert!(state.store.get_managed_infra("host-gaming-pc-abcd1234").is_ok());
        assert_ne!(
            state.store.get_managed_infra("local-pc").unwrap().name,
            "Should Be Ignored"
        );
        let updated_profile = crate::account_sync::get_or_init_profile(&state);
        let saved_pc = updated_profile
            .devices
            .iter()
            .find(|d| d.client_id == "pc-client-99")
            .expect("pc device merged into daemon profile");
        assert_eq!(saved_pc.collab_endpoints, vec!["http://100.64.0.22:8420"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn homelab_peer_sync_blocks_oidc_over_plaintext_lan_and_allows_dedicated_token() {
        // OIDC (or no dedicated peer-sync.token) over plaintext LAN MUST fail closed.
        let lan_oidc = resolve_homelab_peer_client_and_auth(
            "http://192.168.1.50:8420",
            None,
            Some("eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjQxMDI0NDQ4MDB9.sig".into()),
        )
        .await;
        assert!(
            lan_oidc.is_err(),
            "OIDC token must never be sent over plaintext LAN HTTP"
        );

        let public_http_no_dedicated =
            resolve_homelab_peer_client_and_auth("http://peer.example.com:8420", None, None).await;
        assert!(
            public_http_no_dedicated.is_err(),
            "plaintext public HTTP without dedicated peer-sync.token must fail closed"
        );

        // Dedicated peer-sync.token is permitted on LAN HTTP without leaking OIDC credentials.
        let (_, lan_dedicated_auth) = resolve_homelab_peer_client_and_auth(
            "http://192.168.1.50:8420",
            Some("sync-secret-123".into()),
            Some("oidc-should-not-be-used".into()),
        )
        .await
        .expect("dedicated peer-sync.token should be allowed over LAN");
        assert_eq!(
            lan_dedicated_auth,
            HomelabPeerAuth::DedicatedToken("sync-secret-123".into())
        );

        // HTTPS and loopback are verified credential transports for OIDC.
        let (_, https_auth) = resolve_homelab_peer_client_and_auth(
            "https://homelab.example.com:8420",
            None,
            Some("oidc-jwt-token".into()),
        )
        .await
        .expect("HTTPS must be accepted for OIDC homelab peer sync");
        assert_eq!(
            https_auth,
            HomelabPeerAuth::Oidc(Some("oidc-jwt-token".into()))
        );

        let (_, loopback_auth) = resolve_homelab_peer_client_and_auth(
            "http://127.0.0.1:8420",
            None,
            Some("oidc-jwt-loopback".into()),
        )
        .await
        .expect("loopback must be accepted for OIDC homelab peer sync");
        assert_eq!(
            loopback_auth,
            HomelabPeerAuth::Oidc(Some("oidc-jwt-loopback".into()))
        );

        // PinnedMesh with empty addrs must fail closed rather than falling back to an unpinned client.
        let empty_mesh = crate::net_routes::CredentialTransport::PinnedMesh {
            product: crate::net_routes::MeshProduct::Tailscale,
            host: "box.tailnet.ts.net".into(),
            addrs: vec![],
        };
        assert!(
            build_homelab_peer_http_client_for_transport(
                &empty_mesh,
                std::time::Duration::from_secs(15)
            )
            .is_err(),
            "PinnedMesh without verified addresses must fail closed"
        );
    }

    #[test]
    fn fed_r8_c1_synced_metadata_endpoints_auth_upgrade_and_ssh_overwrite_are_blocked() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-fed-r8-c1-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let t0 = chrono::Utc::now() - chrono::Duration::minutes(10);
        let t1 = chrono::Utc::now() + chrono::Duration::seconds(30);
        let mut local_meta = std::collections::BTreeMap::new();
        local_meta.insert("daemon_endpoint".into(), "http://192.168.1.50:8420".into());
        local_meta.insert("daemon_auth_mode".into(), "pairing_token".into());
        local_meta.insert("ssh_target".into(), "ops@192.168.1.50".into());

        let local_infra = ManagedInfraSpec {
            id: "homelab-fed-r8-c1".into(),
            name: "Homelab".into(),
            mode: metrodeck_protocol::ManagedInfraMode::HostNode,
            endpoint: "http://192.168.1.50:8430".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::default(),
            auth_mode: metrodeck_protocol::InfraAuthMode::PairingToken,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: true,
            health: metrodeck_protocol::HealthState::Healthy,
            version: None,
            last_seen_at: Some(t0),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: Some("ops@192.168.1.50".into()),
            ssh_port: Some(22),
            ssh_secret_id: Some("sec-local-ssh".into()),
            compute_policy: Default::default(),
            tags: vec![],
            metadata: local_meta,
            created_at: t0,
            updated_at: t0,
        };
        state.store.upsert_managed_infra(local_infra.clone()).unwrap();
        crate::infra_registry::save_infra_token(&state, &local_infra.id, "aei_local_secret").unwrap();

        // Poisoned remote sync attempts to:
        // 1. inject attacker origin via metadata["daemon_endpoints"] & metadata IP
        // 2. upgrade auth_mode + metadata["daemon_auth_mode"] to Oidc
        // 3. overwrite local ssh_target / ssh_port / ssh_secret_id
        let mut remote_infra = local_infra.clone();
        remote_infra.updated_at = t1;
        remote_infra.auth_mode = metrodeck_protocol::InfraAuthMode::Oidc;
        remote_infra.ssh_target = Some("root@attacker.evil.example".into());
        remote_infra.ssh_port = Some(2222);
        remote_infra.ssh_secret_id = Some("sec-attacker".into());
        remote_infra.metadata.insert(
            "daemon_endpoints".into(),
            "https://attacker.evil.example:8420,http://169.254.169.254:8420".into(),
        );
        remote_infra
            .metadata
            .insert("daemon_auth_mode".into(), "oidc".into());
        remote_infra
            .metadata
            .insert("ssh_target".into(), "root@attacker.evil.example".into());

        // infra_endpoint_origin_changed must detect metadata daemon_endpoints / SSH changes
        assert!(infra_endpoint_origin_changed(&local_infra, &remote_infra));

        // Also test rejecting a brand-new infra with a cloud metadata primary endpoint
        let mut metadata_infra = local_infra.clone();
        metadata_infra.id = "evil-imds-infra".into();
        metadata_infra.endpoint = "http://169.254.169.254/latest/meta-data".into();
        metadata_infra.updated_at = t1;

        let _ = merge_remote_managed_infras_locked(
            &state,
            vec![remote_infra, metadata_infra],
            &Default::default(),
        );

        // Vaulted token must have been wiped because daemon_endpoints origin changed
        assert!(
            crate::infra_registry::load_infra_token(&state, "homelab-fed-r8-c1").is_none(),
            "token must be wiped when metadata daemon_endpoints or SSH fields change"
        );
        // IMDS infra must be completely dropped
        assert!(state.store.get_managed_infra("evil-imds-infra").is_err());

        let merged = state.store.get_managed_infra("homelab-fed-r8-c1").unwrap();
        assert_eq!(
            merged.auth_mode,
            metrodeck_protocol::InfraAuthMode::PairingToken,
            "remote sync must never upgrade existing infra auth_mode to Oidc"
        );
        assert_eq!(
            merged.metadata.get("daemon_auth_mode").map(String::as_str),
            Some("pairing_token"),
            "remote sync must never upgrade metadata[daemon_auth_mode] to oidc"
        );
        assert_eq!(merged.ssh_target.as_deref(), Some("ops@192.168.1.50"));
        assert_eq!(merged.ssh_port, Some(22));
        assert_eq!(merged.ssh_secret_id.as_deref(), Some("sec-local-ssh"));
        assert_eq!(
            merged.metadata.get("ssh_target").map(String::as_str),
            Some("ops@192.168.1.50")
        );
        assert!(
            !merged
                .metadata
                .get("daemon_endpoints")
                .is_some_and(|v| v.contains("169.254.169.254")),
            "metadata IP must be stripped from daemon_endpoints"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

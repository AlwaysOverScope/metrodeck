pub mod api;
pub mod lockai_spi;
pub mod sync;

use axum::{
    extract::DefaultBodyLimit,
    routing::{delete, get, patch, post, put},
    Router,
};

use crate::state::AppState;

pub fn router(state: AppState) -> Router {
    Router::new()
        // Health & Dashboard Overview
        .route("/health", get(api::health))
        .route("/healthz", get(api::health))
        .route(
            "/api/v1/system/environments",
            get(crate::interop::api_system_environments),
        )
        .route(
            "/api/v1/system/terminal/status",
            get(crate::pty_migration::api_terminal_status),
        )
        .route(
            "/api/v1/system/terminal/migrate",
            post(crate::pty_migration::api_terminal_migrate),
        )
        .route(
            "/api/v1/internal/git-credential",
            post(crate::integrations::api_internal_git_credential),
        )
        .route("/api/v1/dashboard/overview", get(api::dashboard_overview))
        // Versioning, Update Checker, Self-Update & Restart
        .route("/api/v1/system/version", get(crate::updater::api_system_version))
        .route(
            "/api/v1/system/update/status",
            get(crate::updater::api_update_status),
        )
        .route(
            "/api/v1/system/update/check",
            post(crate::updater::api_update_check),
        )
        .route(
            "/api/v1/system/update/config",
            put(crate::updater::api_update_config),
        )
        .route(
            "/api/v1/system/update/apply",
            post(crate::updater::api_update_apply),
        )
        .route(
            "/api/v1/system/update/rollback",
            post(crate::updater::api_update_rollback),
        )
        .route(
            "/api/v1/system/update/compatibility",
            get(crate::compat::api_update_compatibility),
        )
        .route(
            "/api/v1/system/update/compatibility/simulate",
            post(crate::compat::api_simulate_compatibility),
        )
        .route(
            "/api/v1/system/update/compatibility/self-test",
            post(crate::compat::api_compatibility_self_test),
        )
        .route(
            "/api/v1/system/restart",
            post(crate::updater::api_system_restart),
        )
        // Isolated Git Branch Runner & Preview Server (Alpha vs Branch dev mode)
        .route(
            "/api/v1/system/branches",
            get(crate::branch_runner::api_list_branches),
        )
        .route(
            "/api/v1/system/branches/status",
            get(crate::branch_runner::api_branch_status),
        )
        .route(
            "/api/v1/system/branches/activate",
            post(crate::branch_runner::api_activate_branch),
        )
        .route(
            "/api/v1/system/branches/stop",
            post(crate::branch_runner::api_stop_branch),
        )
        .route(
            "/branch-ui/{slug}",
            get(crate::branch_runner::api_serve_branch_ui_root),
        )
        .route(
            "/branch-ui/{slug}/",
            get(crate::branch_runner::api_serve_branch_ui_root),
        )
        .route(
            "/branch-ui/{slug}/{*path}",
            get(crate::branch_runner::api_serve_branch_ui_asset),
        )
        // Durable Offline-First Sync & Resumable SSE Event Stream (NYC Subway Proof)
        .route("/api/v1/sync", post(sync::batch_sync))
        .route("/api/v1/events/stream", get(sync::event_stream))
        // Optional Realtime Collaboration WebSocket Overlay (Presence, Live Drafts, Live Notes, Org Foundation)
        .route("/api/v1/collab/ws", get(crate::collab::api_collab_ws))
        .route(
            "/api/v1/collab/ws-ticket",
            post(crate::collab::api_collab_ws_ticket),
        )
        .route(
            "/api/v1/collab/peer-ws-ticket",
            post(crate::collab::api_collab_peer_ws_ticket),
        )
        .route("/api/v1/collab/status", get(crate::collab::api_collab_status))
        .route(
            "/api/v1/collab/config",
            put(crate::collab::api_update_collab_config),
        )
        .route("/api/v1/notifications", get(api::list_notifications))
        // Generic Entities
        .route("/api/v1/entities", get(api::list_entities).post(api::upsert_entity))
        .route("/api/v1/entities/{id}", get(api::get_entity))
        // Projects, Git Operations & Todo / Task Lists
        .route("/api/v1/projects", get(api::list_projects).post(api::create_project))
        .route(
            "/api/v1/projects/{id}",
            patch(api::update_project).delete(api::delete_project),
        )
        .route(
            "/api/v1/projects/{id}/close-resources",
            post(api::close_project_resources),
        )
        .route("/api/v1/projects/{id}/infras", put(api::update_project_infras))
        .route("/api/v1/projects/{id}/info", get(api::project_workspace_info))
        .route("/api/v1/projects/{id}/code", get(api::project_code_overview))
        .route("/api/v1/projects/{id}/code/diff", get(api::project_code_diff))
        .route("/api/v1/projects/{id}/fs/file", get(api::project_read_file))
        // SDD Disk-Backed Notes / Scratchpad Vault (shared by Obsidian UI & AI Agents)
        .route("/api/v1/notes", get(api::notes_list))
        .route(
            "/api/v1/notes/file",
            get(api::notes_read_file).put(api::notes_write_file),
        )
        .route("/api/v1/notes/history", get(api::notes_history))
        .route("/api/v1/notes/checkpoint", post(api::notes_checkpoint))
        .route("/api/v1/notes/restore", post(api::notes_restore))
        .route("/api/v1/notes/undo", post(api::notes_undo))
        .route("/api/v1/notes/folder", post(api::notes_create_folder))
        .route("/api/v1/notes/check", post(api::notes_check_item))
        .route("/api/v1/notes/move", post(api::notes_move_entry))
        .route("/api/v1/notes/entry", delete(api::notes_delete_entry))
        .route(
            "/api/v1/notes/export/keep",
            get(crate::notes::api_export_notes_keep),
        )
        .route(
            "/api/v1/notes/sync/google-drive",
            post(crate::notes::api_sync_notes_google_drive),
        )
        // SpecFlow Mode disk-backed metadata, agent-owned comment cards & central ACP memory
        .route(
            "/api/v1/specflow/state",
            get(crate::specflow::api_get_state).put(crate::specflow::api_put_state),
        )
        .route(
            "/api/v1/specflow/comments",
            post(crate::specflow::api_mutate_comment),
        )
        .route(
            "/api/v1/specflow/memory",
            post(crate::specflow::api_save_memory),
        )
        .route(
            "/api/v1/specflow/context",
            get(crate::specflow::api_get_context).put(crate::specflow::api_put_context),
        )
        .route(
            "/api/v1/specflow/tasks",
            get(crate::specflow_tasks::api_list_tasks).post(crate::specflow_tasks::api_launch_task),
        )
        .route(
            "/api/v1/specflow/tasks/{task_id}/action",
            post(crate::specflow_tasks::api_task_action),
        )
        // Project Orchestrator & Inter-Session Routing (Clawtree-style direct typing)
        .route(
            "/api/v1/projects/{id}/orchestrator/spawn",
            post(api::project_spawn_orchestrator),
        )
        .route(
            "/api/v1/projects/{id}/orchestrator/sessions",
            get(api::project_orchestrator_sessions),
        )
        .route(
            "/api/v1/projects/{id}/orchestrator/send",
            post(api::project_orchestrator_send),
        )
        .route(
            "/api/v1/projects/{id}/orchestrator/peek",
            get(api::project_orchestrator_peek),
        )
        .route(
            "/api/v1/projects/{id}/orchestrator/spawn-worker",
            post(api::project_orchestrator_spawn_worker),
        )
        // Streamable HTTP MCP Endpoint (also backed by `ae-daemon --mcp` stdio bridge).
        // Match the 80 MiB compute exec body limit so workspace archives up to 50 MiB (base64 ~67 MiB)
        // never fail at Axum's 2 MiB default body cap.
        .route(
            "/mcp",
            post(crate::mcp::api_mcp_http_with_headers)
                .layer(DefaultBodyLimit::max(80 * 1024 * 1024)),
        )
        .route(
            "/api/v1/mcp/tokens/revoke",
            post(crate::mcp::api_revoke_mcp_tokens),
        )
        // Rotating Device-Bound Mobile/Client Sessions (24h access + 30d single-use rotating refresh)
        .route(
            "/api/v1/auth/device-session",
            post(crate::auth::api_create_device_session),
        )
        .route(
            "/api/v1/auth/device-session/refresh",
            post(crate::auth::api_refresh_device_session),
        )
        .route(
            "/api/v1/auth/device-session/revoke",
            post(crate::auth::api_revoke_device_session),
        )
        .route(
            "/api/v1/projects/{id}/git/status",
            get(api::project_git_status),
        )
        .route("/api/v1/projects/{id}/git/init", post(api::project_git_init))
        .route(
            "/api/v1/projects/{id}/git/fetch",
            post(api::project_git_fetch),
        )
        .route("/api/v1/projects/{id}/git/pull", post(api::project_git_pull))
        .route(
            "/api/v1/projects/{id}/git/push",
            post(api::project_git_push),
        )
        .route(
            "/api/v1/projects/{id}/git/account",
            post(api::project_git_switch_account),
        )
        .route(
            "/api/v1/projects/{id}/pipeline-mode",
            put(crate::code_review::api_set_project_pipeline_mode),
        )
        // Integrated VS Code Workspace & Code Review Pipeline
        .route("/api/v1/vscode/status", get(crate::vscode::api_vscode_status))
        .route(
            "/api/v1/vscode/web/start",
            post(crate::vscode::api_vscode_web_start),
        )
        .route("/api/v1/vscode/open", post(crate::vscode::api_vscode_open))
        // Built-In Desktop Browser Preview Tabs (core.browser extension + MCP)
        .route(
            "/api/v1/browser/tabs",
            get(crate::extensions::api_list_browser_tabs)
                .post(crate::extensions::api_open_browser_tab),
        )
        .route(
            "/api/v1/browser/tabs/{id}",
            delete(crate::extensions::api_close_browser_tab),
        )
        .route(
            "/api/v1/code-reviews",
            post(crate::code_review::api_submit_code_review),
        )
        .route(
            "/api/v1/projects/{id}/resources",
            post(api::link_project_resource),
        )
        .route(
            "/api/v1/projects/{id}/resources/{resource_id}",
            delete(api::unlink_project_resource),
        )
        // Project VM & Host Interactive Terminals (SSH, Proxmox, Docker, Cloud VMs, Local Shell)
        .route(
            "/api/v1/projects/{id}/vms",
            get(crate::vm_terminal::api_list_project_vms),
        )
        .route(
            "/api/v1/terminals",
            get(crate::vm_terminal::api_list_terminals)
                .post(crate::vm_terminal::api_create_terminal),
        )
        .route(
            "/api/v1/terminals/{id}",
            delete(crate::vm_terminal::api_close_terminal),
        )
        .route(
            "/api/v1/terminals/{id}/ws",
            get(crate::vm_terminal::api_terminal_ws),
        )
        .route("/api/v1/tasks", get(api::list_tasks).post(api::create_task))
        .route("/api/v1/tasks/{id}", patch(api::update_task))
        // Managed lock-ai Hosting Providers (Local, Docker, Proxmox, SSH)
        .route("/api/v1/hosts", get(api::list_hosts).post(api::upsert_host))
        .route("/api/v1/hosts/{id}/up", post(api::host_spin_up))
        .route("/api/v1/hosts/{id}/down", post(api::host_spin_down))
        .route("/api/v1/hosts/{id}/status", get(api::host_status))
        .route(
            "/api/v1/hosts/{id}/register-plugin",
            post(api::register_lockai_plugin),
        )
        // Agent Shells (agy, claude, codex, custom) & Persistent Tmux Mode
        .route("/api/v1/agents", get(api::list_agents).post(api::spawn_agent))
        .route(
            "/api/v1/agents/{id}",
            patch(api::update_agent).delete(api::shutdown_agent),
        )
        .route("/api/v1/agents/{id}/shutdown", post(api::shutdown_agent))
        .route("/api/v1/agents/{id}/fork", post(api::fork_agent))
        .route(
            "/api/v1/agents/{id}/capsules",
            post(crate::capsules::api_create_agent_capsule),
        )
        .route(
            "/api/v1/agents/{id}/transfer",
            post(crate::capsules::api_transfer_agent),
        )
        // Transferable Agent Capsules (SQLite + Portable .mdk-agent + External DB/Cloud Sync)
        .route(
            "/api/v1/capsules",
            get(crate::capsules::api_list_capsules),
        )
        .route(
            "/api/v1/capsules/config",
            get(crate::capsules::api_get_capsule_config)
                .put(crate::capsules::api_put_capsule_config),
        )
        .route(
            "/api/v1/capsules/sync",
            post(crate::capsules::api_sync_capsules),
        )
        .route(
            "/api/v1/capsules/import",
            post(crate::capsules::api_import_capsule)
                .layer(DefaultBodyLimit::max(180 * 1024 * 1024)),
        )
        .route(
            "/api/v1/capsules/{capsule_id}",
            get(crate::capsules::api_get_capsule)
                .delete(crate::capsules::api_delete_capsule),
        )
        .route(
            "/api/v1/capsules/{capsule_id}/export",
            get(crate::capsules::api_export_capsule),
        )
        .route(
            "/api/v1/capsules/{capsule_id}/restore",
            post(crate::capsules::api_restore_capsule),
        )
        .route(
            "/api/v1/capsules/{capsule_id}/replicate",
            post(crate::capsules::api_replicate_capsule),
        )
        // Long-Lived Subagent Pool (Capsule-backed specialist catalog with warm/dormant residency)
        .route(
            "/api/v1/subagent-pool",
            get(crate::subagent_pool::api_list_subagent_pool)
                .post(crate::subagent_pool::api_register_subagent_pool),
        )
        .route(
            "/api/v1/subagent-pool/{pool_id}",
            get(crate::subagent_pool::api_get_subagent_pool_member)
                .patch(crate::subagent_pool::api_update_subagent_pool_member)
                .delete(crate::subagent_pool::api_delete_subagent_pool_member),
        )
        .route(
            "/api/v1/subagent-pool/{pool_id}/dispatch",
            post(crate::subagent_pool::api_dispatch_subagent_pool),
        )
        .route(
            "/api/v1/subagent-pool/{pool_id}/notes",
            post(crate::subagent_pool::api_save_subagent_pool_notes),
        )
        .route(
            "/api/v1/subagent-pool/{pool_id}/hibernate",
            post(crate::subagent_pool::api_hibernate_subagent_pool),
        )
        .route(
            "/api/v1/subagent-pool/{pool_id}/clear-scratch",
            post(crate::subagent_pool::api_clear_subagent_pool_scratch),
        )
        .route("/api/v1/agents/{id}/interrupt", post(api::interrupt_agent))
        .route("/api/v1/agents/{id}/prompt", post(api::prompt_agent))
        .route("/api/v1/agents/{id}/queue", get(api::list_agent_queue))
        .route(
            "/api/v1/agents/{id}/queue/{queue_id}",
            patch(api::update_queued_prompt).delete(api::delete_queued_prompt),
        )
        .route(
            "/api/v1/agents/{id}/queue/{queue_id}/hold",
            post(api::hold_queued_prompt),
        )
        .route(
            "/api/v1/agents/{id}/queue/{queue_id}/send_now",
            post(api::send_queued_prompt_now),
        )
        .route(
            "/api/v1/agents/{id}/goal",
            get(api::get_agent_goal)
                .post(api::set_agent_goal)
                .delete(api::delete_agent_goal),
        )
        .route(
            "/api/v1/agents/{id}/background",
            get(api::get_agent_background),
        )
        .route(
            "/api/v1/agents/{id}/approval-response",
            post(api::send_agent_approval_response),
        )
        .route(
            "/api/v1/agents/{id}/attachments",
            post(api::upload_agent_attachment).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/api/v1/agents/{id}/media",
            get(api::get_agent_media),
        )
        .route(
            "/api/v1/attachments/{agent_id}/{filename}",
            get(api::get_agent_attachment),
        )
        .route(
            "/api/v1/agents/{id}/transcript",
            get(crate::transcript::api_agent_transcript),
        )
        .route(
            "/api/v1/agents/{id}/integration",
            patch(api::set_agent_integration).post(api::set_agent_integration),
        )
        .route(
            "/api/v1/agents/{id}/transport",
            post(api::set_agent_transport).patch(api::set_agent_transport),
        )
        .route(
            "/api/v1/agents/{id}/tmux/ensure",
            post(crate::tmux::api_tmux_ensure),
        )
        .route(
            "/api/v1/agents/{id}/tmux/recover",
            post(crate::recovery::api_tmux_recover_one),
        )
        .route(
            "/api/v1/agents/{id}/mcp/reconnect",
            post(crate::recovery::api_reconnect_agent_mcp),
        )
        .route(
            "/api/v1/agents/{id}/tmux/capture",
            get(crate::tmux::api_tmux_capture),
        )
        .route(
            "/api/v1/agents/{id}/tmux/send",
            post(crate::tmux::api_tmux_send),
        )
        .route(
            "/api/v1/agents/{id}/tmux/ws",
            get(crate::tmux::api_tmux_ws),
        )
        .route(
            "/api/v1/tmux/recovery",
            get(crate::recovery::api_tmux_recovery_status),
        )
        .route(
            "/api/v1/tmux/recover-all",
            post(crate::recovery::api_tmux_recover_all),
        )
        // Human-in-the-Loop Approvals & Reviews (Android Phone Inbox)
        .route("/api/v1/approvals", get(api::list_approvals))
        .route("/api/v1/approvals/{id}/decide", post(api::decide_approval))
        .route(
            "/api/v1/approvals/{id}/diff",
            get(crate::code_review::api_approval_diff),
        )
        // Infrastructure & UPS Monitoring
        .route("/api/v1/infra", get(api::list_infra))
        .route("/api/v1/infra/telemetry", post(api::ingest_infra))
        // Managed Infras (metrodeck-infra Registry, 1-Click Installers, Embedded Local Infra Mode)
        .route(
            "/api/v1/local-infra",
            get(crate::infra_registry::api_get_local_infra)
                .post(crate::infra_registry::api_update_local_infra),
        )
        .route(
            "/api/v1/local-infra/tailscale/setup",
            post(crate::infra_registry::api_setup_local_tailscale),
        )
        .route(
            "/api/v1/local-infra/netbird/setup",
            post(crate::infra_registry::api_setup_local_netbird),
        )
        // Compute Infrastructure Catalog, Host Yield Mode, Offloaded Jobs & Emergency Kill Switch
        .route(
            "/api/v1/compute/catalog",
            get(crate::compute::api_compute_catalog),
        )
        .route(
            "/api/v1/compute/jobs",
            get(crate::compute::api_list_compute_jobs)
                .post(crate::compute::api_start_compute_job)
                .layer(DefaultBodyLimit::max(80 * 1024 * 1024)),
        )
        .route(
            "/api/v1/compute/jobs/{id}",
            get(crate::compute::api_get_compute_job).delete(crate::compute::api_cancel_compute_job),
        )
        .route(
            "/api/v1/compute/caches",
            get(crate::compute::api_list_compute_caches),
        )
        .route(
            "/api/v1/compute/caches/clear",
            post(crate::compute::api_clear_compute_caches),
        )
        .route(
            "/api/v1/compute/audit",
            get(crate::compute::api_compute_audit),
        )
        .route(
            "/api/v1/compute/container-engine",
            post(crate::compute::api_manage_container_engine),
        )
        .route(
            "/api/v1/local-infra/compute-policy",
            get(crate::compute::api_get_local_compute_policy)
                .put(crate::compute::api_update_local_compute_policy),
        )
        .route(
            "/api/v1/local-infra/kill-switch",
            post(crate::compute::api_local_kill_switch),
        )
        .route(
            "/api/v1/local-infra/owner-activity",
            post(crate::compute::api_local_owner_activity),
        )
        .route(
            "/api/v1/infras/{id}/compute-policy",
            put(crate::compute::api_update_infra_compute_policy),
        )
        .route(
            "/api/v1/infras/{id}/kill-switch",
            post(crate::compute::api_infra_kill_switch),
        )
        .route(
            "/api/v1/stack/topology",
            get(crate::infra_registry::api_stack_topology),
        )
        .route("/api/v1/network/status", get(crate::net_routes::api_network_status))
        .route("/api/v1/network/rank", post(crate::net_routes::api_network_rank))
        .route("/api/v1/infras", get(crate::infra_registry::api_list_infras))
        .route(
            "/api/v1/infras/connect",
            post(crate::infra_registry::api_connect_infra),
        )
        .route(
            "/api/v1/infras/install/ssh",
            post(crate::infra_registry::api_install_infra_ssh),
        )
        .route(
            "/api/v1/infras/install/provider",
            post(crate::infra_registry::api_install_infra_provider),
        )
        .route(
            "/api/v1/infras/{id}",
            patch(crate::infra_registry::api_patch_infra)
                .delete(crate::infra_registry::api_delete_infra),
        )
        .route(
            "/api/v1/infras/{id}/retry-install",
            post(crate::infra_registry::api_retry_infra_install),
        )
        .route(
            "/api/v1/infras/{id}/audit",
            get(crate::infra_registry::api_infra_audit),
        )
        .route(
            "/api/v1/infras/{id}/probe",
            post(crate::infra_registry::api_probe_infra),
        )
        .route(
            "/api/v1/infras/{id}/tailscale/setup",
            post(crate::infra_registry::api_setup_infra_tailscale),
        )
        .route(
            "/api/v1/infras/{id}/netbird/setup",
            post(crate::infra_registry::api_setup_infra_netbird),
        )
        .route(
            "/api/v1/infras/{id}/environments",
            get(crate::infra_registry::api_list_infra_environments),
        )
        .route(
            "/api/v1/infras/{id}/power/{action}",
            post(crate::infra_registry::api_infra_power_action),
        )
        .route(
            "/api/v1/infras/{id}/remote-config",
            get(crate::infra_registry::api_get_infra_remote_config)
                .put(crate::infra_registry::api_put_infra_remote_config),
        )
        .route(
            "/api/v1/infras/{id}/update",
            post(crate::infra_registry::api_trigger_infra_update),
        )
        // Embedded `/infra/v1/*` Protocol (same wire contract as standalone `ae-infra`)
        .route("/infra/v1/info", get(crate::infra_registry::infra_v1_info))
        .route(
            "/infra/v1/telemetry",
            get(crate::infra_registry::infra_v1_telemetry),
        )
        .route(
            "/infra/v1/environments",
            get(crate::infra_registry::infra_v1_environments),
        )
        .route(
            "/infra/v1/update",
            post(crate::infra_registry::infra_v1_update),
        )
        .route(
            "/infra/v1/compute/capabilities",
            get(crate::compute::infra_v1_compute_capabilities),
        )
        .route(
            "/infra/v1/compute/exec",
            post(crate::compute::infra_v1_compute_exec)
                .layer(DefaultBodyLimit::max(80 * 1024 * 1024)),
        )
        .route(
            "/infra/v1/compute/policy",
            put(crate::compute::infra_v1_compute_update_policy),
        )
        .route(
            "/infra/v1/compute/caches",
            get(crate::compute::infra_v1_compute_caches),
        )
        .route(
            "/infra/v1/compute/caches/clear",
            post(crate::compute::infra_v1_compute_clear_caches),
        )
        .route(
            "/infra/v1/compute/kill-switch",
            post(crate::compute::infra_v1_compute_kill_switch),
        )
        .route(
            "/infra/v1/compute/grants/revoke",
            post(crate::compute::infra_v1_compute_revoke_grant),
        )
        .route(
            "/infra/v1/compute/container-engine",
            post(crate::compute::infra_v1_compute_container_engine),
        )
        // Pluggable Secret-Free Portable Storage & Private GitHub Sync
        .route(
            "/api/v1/storage/status",
            get(crate::storage_sync::api_storage_status),
        )
        .route(
            "/api/v1/storage/migrate",
            post(crate::storage_sync::api_storage_migrate),
        )
        .route(
            "/api/v1/storage/sync",
            post(crate::storage_sync::api_storage_sync_now),
        )
        .route(
            "/api/v1/storage/restore",
            post(crate::storage_sync::api_storage_restore),
        )
        // Project & Cross-Project Secrets Vault, External Secret Managers & Optional E2EE Backup
        .route(
            "/api/v1/secrets",
            get(crate::secrets::api_list_secrets).post(crate::secrets::api_create_secret),
        )
        .route(
            "/api/v1/secrets/push-external",
            post(crate::secrets::api_push_external_secret),
        )
        .route(
            "/api/v1/secrets/{id}",
            axum::routing::patch(crate::secrets::api_update_secret)
                .delete(crate::secrets::api_delete_secret),
        )
        .route(
            "/api/v1/secrets/session-sync-policy",
            get(crate::secrets::api_get_cli_session_sync_policy)
                .put(crate::secrets::api_set_cli_session_sync_policy),
        )
        .route(
            "/api/v1/secrets/verify-all",
            post(crate::secrets::api_verify_all_secrets),
        )
        .route(
            "/api/v1/secrets/{id}/verify",
            post(crate::secrets::api_verify_secret),
        )
        .route(
            "/api/v1/secrets/vault/export-e2ee",
            post(crate::secrets::api_export_e2ee_vault),
        )
        .route(
            "/api/v1/secrets/vault/import-e2ee",
            post(crate::secrets::api_import_e2ee_vault),
        )
        .route(
            "/api/v1/secrets/vault/e2ee/envelopes",
            get(crate::secrets::api_list_e2ee_envelopes)
                .post(crate::secrets::api_push_e2ee_envelopes),
        )
        .route(
            "/api/v1/tiers/capabilities",
            get(crate::secrets::api_tiers_capabilities),
        )
        // Per-Infra Rotating Auth & Multi-Vault Secret Broker
        .route(
            "/api/v1/infras/{id}/leases",
            get(crate::infra_leases::api_list_infra_leases)
                .post(crate::infra_leases::api_issue_infra_lease),
        )
        .route(
            "/api/v1/infras/{id}/leases/revoke",
            post(crate::infra_leases::api_revoke_infra_leases),
        )
        .route(
            "/api/v1/infra-leases/audit",
            get(crate::infra_leases::api_list_global_lease_audit),
        )
        .route(
            "/api/v1/infra-leases/rotate",
            post(crate::infra_leases::api_rotate_infra_lease),
        )
        .route(
            "/api/v1/infra-leases/whoami",
            get(crate::infra_leases::api_infra_lease_whoami),
        )
        .route(
            "/api/v1/infra-leases/secrets",
            get(crate::infra_leases::api_infra_lease_list_secrets),
        )
        .route(
            "/api/v1/infra-leases/secrets/resolve",
            post(crate::infra_leases::api_infra_lease_resolve_secret),
        )
        .route(
            "/api/v1/hub-lease/status",
            get(crate::infra_leases::api_hub_lease_status),
        )
        .route(
            "/api/v1/hub-lease/enroll",
            post(crate::infra_leases::api_hub_lease_enroll),
        )
        .route(
            "/api/v1/secrets/bitwarden/status",
            get(crate::secrets::api_bitwarden_status),
        )
        .route(
            "/api/v1/secrets/bitwarden/configure",
            post(crate::secrets::api_bitwarden_configure),
        )
        .route(
            "/api/v1/secrets/bitwarden/unlock",
            post(crate::secrets::api_bitwarden_unlock),
        )
        .route(
            "/api/v1/secrets/bitwarden/disconnect",
            post(crate::secrets::api_bitwarden_disconnect),
        )
        .route(
            "/api/v1/secrets/bitwarden/test",
            post(crate::secrets::api_bitwarden_test),
        )
        .route(
            "/api/v1/secrets/default-vault",
            get(crate::secrets::api_get_default_vault).put(crate::secrets::api_set_default_vault),
        )
        .route(
            "/api/v1/secrets/migrate-integrations",
            post(crate::secrets::api_migrate_integrations_to_vault),
        )
        .route(
            "/api/v1/secrets/bitwarden/install-cli",
            post(crate::secrets::api_bitwarden_install_cli),
        )
        .route(
            "/api/v1/secrets/bitwarden/install-bws",
            post(crate::secrets::api_bitwarden_install_bws),
        )
        .route(
            "/api/v1/secrets/bitwarden/projects",
            get(crate::secrets::api_bitwarden_list_bws_projects),
        )
        .route(
            "/api/v1/secrets/bitwarden/secrets",
            get(crate::secrets::api_bitwarden_list_bws_secrets)
                .post(crate::secrets::api_bitwarden_create_bws_secret),
        )
        .route(
            "/api/v1/secrets/bitwarden/secrets/{id}",
            delete(crate::secrets::api_bitwarden_delete_bws_secret),
        )
        // 1Password (Connect Server HTTP API + Service Account / Desktop `op` CLI)
        .route(
            "/api/v1/secrets/onepassword/status",
            get(crate::secrets_providers::api_onepassword_status),
        )
        .route(
            "/api/v1/secrets/onepassword/configure",
            post(crate::secrets_providers::api_onepassword_configure),
        )
        .route(
            "/api/v1/secrets/onepassword/test",
            post(crate::secrets_providers::api_onepassword_test),
        )
        .route(
            "/api/v1/secrets/onepassword/disconnect",
            post(crate::secrets_providers::api_onepassword_disconnect),
        )
        .route(
            "/api/v1/secrets/onepassword/vaults",
            get(crate::secrets_providers::api_onepassword_list_vaults),
        )
        // HashiCorp Vault / OpenBao (Pure-Rust KV v2/v1 HTTP API + CLI fallback)
        .route(
            "/api/v1/secrets/hashicorp-vault/status",
            get(crate::secrets_providers::api_hashicorp_vault_status),
        )
        .route(
            "/api/v1/secrets/hashicorp-vault/configure",
            post(crate::secrets_providers::api_hashicorp_vault_configure),
        )
        .route(
            "/api/v1/secrets/hashicorp-vault/test",
            post(crate::secrets_providers::api_hashicorp_vault_test),
        )
        .route(
            "/api/v1/secrets/hashicorp-vault/disconnect",
            post(crate::secrets_providers::api_hashicorp_vault_disconnect),
        )
        .route(
            "/api/v1/secrets/hashicorp-vault/secrets",
            get(crate::secrets_providers::api_hashicorp_vault_list_secrets),
        )
        // Setup Sync Account, Linked Identities (Google/GitHub/GitLab/OIDC) & Desktop<->Android Settings Sync
        .route(
            "/api/v1/account/profile",
            get(crate::account_sync::api_get_profile),
        )
        .route(
            "/api/v1/account/onboarding",
            post(crate::account_sync::api_complete_onboarding),
        )
        .route(
            "/api/v1/account/link",
            post(crate::account_sync::api_link_account),
        )
        .route(
            "/api/v1/account/link/{id}",
            delete(crate::account_sync::api_unlink_account),
        )
        .route(
            "/api/v1/account/primary/{id}",
            post(crate::account_sync::api_set_primary_account),
        )
        .route(
            "/api/v1/account/sign-out",
            post(crate::account_sync::api_sign_out),
        )
        .route(
            "/api/v1/account/oauth/config",
            put(crate::account_sync::api_save_oauth_client_config),
        )
        .route(
            "/api/v1/account/oauth/start",
            post(crate::account_sync::api_start_oauth_link),
        )
        .route(
            "/api/v1/account/oauth/callback",
            get(crate::account_sync::api_oauth_callback),
        )
        .route(
            "/api/v1/account/sync-bundle",
            get(crate::account_sync::api_get_sync_bundle)
                .post(crate::account_sync::api_push_sync_bundle),
        )
        .route(
            "/api/v1/account/merge-cloud-bundle",
            post(crate::account_sync::api_merge_cloud_bundle),
        )
        // Extensions v2 (Core & Custom Extensions, MCP, Vault Secrets, Per-Extension Permissions)
        .route(
            "/api/v1/extensions",
            get(crate::extensions::api_list_extensions)
                .post(crate::extensions::api_install_extension),
        )
        .route(
            "/api/v1/extensions/preview",
            post(crate::extensions::api_preview_extension_source),
        )
        .route(
            "/api/v1/extensions/upgrade-all",
            post(crate::extensions::api_upgrade_all_extensions),
        )
        .route(
            "/api/v1/extensions/reconcile",
            post(crate::compat::api_reconcile_extensions),
        )
        .route(
            "/api/v1/extensions/{id}",
            get(crate::extensions::api_get_extension)
                .patch(crate::extensions::api_update_extension)
                .delete(crate::extensions::api_delete_extension),
        )
        .route(
            "/api/v1/extensions/{id}/upgrade",
            post(crate::extensions::api_upgrade_extension),
        )
        .route(
            "/api/v1/extensions/{id}/discover",
            post(crate::extensions::api_discover_extension),
        )
        .route(
            "/api/v1/extensions/{id}/test",
            post(crate::extensions::api_test_extension_action),
        )
        // External Tools (-tools) & Least-Privilege Permissions
        .route("/api/v1/tools", get(api::list_tools).post(api::register_tool))
        .route("/api/v1/tools/{name}", delete(api::delete_tool))
        .route("/api/v1/tools/{name}/invoke", post(api::invoke_tool))
        .route(
            "/api/v1/permissions",
            get(api::list_permissions).post(api::upsert_permission),
        )
        .route("/api/v1/permissions/{id}", delete(api::delete_permission))
        .route(
            "/api/v1/permissions/{id}/extend",
            post(api::extend_permission),
        )
        .route(
            "/api/v1/tool-permissions",
            get(api::list_tool_permissions).post(api::create_tool_permission),
        )
        .route(
            "/api/v1/tool-permissions/{id}",
            delete(api::delete_tool_permission),
        )
        // AI Provider Integrations (Isolated Credentials & Interactive Login: Anthropic, Gemini/AGY, OpenAI, Custom)
        .route(
            "/api/v1/integrations",
            get(api::list_integrations).post(api::upsert_integration),
        )
        .route(
            "/api/v1/integrations/{id}",
            get(api::get_integration).delete(api::delete_integration),
        )
        .route(
            "/api/v1/integrations/{id}/login",
            get(api::get_integration_login).post(api::start_integration_login),
        )
        .route(
            "/api/v1/integrations/{id}/login/input",
            post(api::send_integration_login_input),
        )
        .route(
            "/api/v1/integrations/{id}/login/cancel",
            post(api::cancel_integration_login),
        )
        .route(
            "/api/v1/integrations/{id}/login/open-browser",
            post(api::open_integration_login_browser),
        )
        .route(
            "/api/v1/integrations/{id}/credentials",
            post(api::set_integration_credentials),
        )
        .route(
            "/api/v1/integrations/{id}/verify",
            post(api::verify_integration),
        )
        .route(
            "/api/v1/integrations/{id}/logout",
            post(api::logout_integration),
        )
        .route(
            "/api/v1/integrations/{id}/repos",
            get(api::list_integration_repos).post(api::create_integration_repo),
        )
        // External MCP Server Integrations (Stdio & Streamable HTTP with per-agent access policies)
        .route(
            "/api/v1/mcps",
            get(api::list_mcp_integrations).post(api::upsert_mcp_integration),
        )
        .route(
            "/api/v1/mcps/{id}",
            get(api::get_mcp_integration)
                .patch(api::patch_mcp_integration)
                .delete(api::delete_mcp_integration),
        )
        // Session Limits (Subscriptions) & Unified Segmented API Cost Bar
        .route("/api/v1/usage/summary", get(api::get_usage_summary))
        .route("/api/v1/usage/refresh", post(api::refresh_usage_summary))
        .route("/api/v1/usage/record", post(api::record_usage_event))
        .route("/api/v1/usage/config", put(api::update_usage_config))
        .route(
            "/api/v1/integrations/{id}/apply-sessions",
            post(api::apply_integration_to_sessions),
        )
        // Clawtree Alternative View
        .route("/api/v1/clawtree/sessions", get(api::clawtree_sessions))
        .route("/api/v1/clawtree/send", post(api::clawtree_send))
        // lock-ai External Plugin SPI Endpoints
        .route("/spi/lockai/invoke", post(lockai_spi::spi_invoke))
        .route("/spi/lockai/request", post(lockai_spi::spi_request))
        .route("/spi/lockai/manifest", get(lockai_spi::spi_manifest))
        .with_state(state)
}

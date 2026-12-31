//! MetroDeck MCP Server (Clawtree-style inter-session communication & SDD Notes Vault).
//!
//! Supports BOTH:
//! 1. Stdio JSON-RPC 2.0 transport (`ae-daemon --mcp`) — auto-registered in every isolated
//!    Claude Code, Gemini Antigravity (`agy`), and OpenAI Codex session launched by `tmux.rs`.
//! 2. Streamable HTTP JSON-RPC 2.0 endpoint (`POST /mcp`) — directly served by `ae-daemon`.
//!
//! Gives every agent session (both Project Orchestrator and worker sessions) native tool calls:
//! - `list_sessions` — inspect sibling sessions, roles, status & live terminal previews
//! - `send_message`  — type/feed a prompt directly into another session's live terminal
//! - `peek_session`  — read recent terminal output of another session for context
//! - `spawn_worker`  — spin up a new project-scoped worker session
//! - `notes_list`, `notes_read`, `notes_write`, `notes_check` — read/edit `.metrodeck/notes/`

use std::io::{self, BufRead, Write};

use axum::extract::{Query, State};
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::notes::{
    check_note_item, list_notes, read_note, write_note_with_meta, CheckNoteItemRequest,
    WriteNoteRequest,
};
use crate::orchestrator::{
    list_project_orchestrator_sessions, orchestrator_peek_session, orchestrator_send_to_session,
    orchestrator_spawn_worker, MessageDeliveryMode, OrchestratorSendRequest,
    OrchestratorSpawnWorkerRequest,
};
use crate::state::AppState;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Commit-signing tools.
///
/// Declared here rather than in the main `json!` literal, which is already at the macro's
/// recursion limit — the same reason the compute, SpecFlow and project tools live in their own
/// functions.
fn git_signing_mcp_tool_definitions() -> Vec<Value> {
    match serde_json::json!([
        {
            "name": "git_signing_status",
            "description": "Report SSH commit-signing setup for a connected GitHub/GitLab account: whether a signing key exists, its fingerprint, whether the forge has the public key, whether signing is on, and whether the account's commit email is verified (which the forge requires before it will show a signature as Verified). Never returns private key material.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "integration_id": {
                        "type": "string",
                        "description": "GitHub/GitLab integration ID (from git_list_accounts). Defaults to the account active on this project."
                    },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "git_signing_enable",
            "description": "Turn on SSH commit signing for one GitHub/GitLab account: generate a signing key inside that account's isolated profile if absent, upload the public key using that account's own token, and write the signing config into that account's own gitconfig. Idempotent, and scoped to the single account — no other account or the host OS user's git config is touched. If the token lacks the scope to register a signing key, signing is still configured locally and the public key is returned to add by hand.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "integration_id": { "type": "string" },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "git_signing_rotate",
            "description": "Replace one account's SSH signing key with a freshly generated one and upload it. The previous public key is kept in that account's allowed_signers file so commits it already signed continue to verify locally.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "integration_id": { "type": "string" },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "git_signing_disable",
            "description": "Stop signing new commits for one GitHub/GitLab account by removing the signing settings from that account's gitconfig. The key and allowed_signers file are deliberately left in place so existing signed history still verifies.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "integration_id": { "type": "string" },
                    "project_id": { "type": "string" }
                }
            }
        }
    ]) {
        Value::Array(arr) => arr,
        _ => Vec::new(),
    }
}

fn compute_mcp_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "operator_fleet_catalog",
            "description": "Inspect the permission-gated MetroDeck Operator Fleet catalog: the user's operator-managed machines (personal PCs/laptops, homelab servers, remote VMs, and shared hosts) registered in MetroDeck, with live CPU/RAM/disk headroom, detected toolchains (rust, node, docker, android-sdk, etc.), host availability mode (active / idle_only / draining / paused), emergency kill switch state, supported isolation tiers (isolated_vm, container, sandbox_dir, direct_ssh), and your current authorization level. IMPORTANT: This lists MetroDeck's Operator Fleet (the user's own brokered machines), NOT a project's internal application, staging/prod, or data-center compute catalog, and NOT necessarily the environment your current session runs in.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "toolchain": {
                        "type": "string",
                        "description": "Optional preferred toolchain filter (e.g. 'rust', 'node', 'docker', 'android-sdk', 'python3', 'go')."
                    },
                    "min_memory_mb": {
                        "type": "integer",
                        "description": "Optional minimum free RAM in MiB needed for the workload."
                    },
                    "workload_kind": {
                        "type": "string",
                        "enum": ["quick", "long_build"],
                        "description": "Optional workload hint. Pass 'long_build' before running long compiles, full test suites, or heavy workloads (>60s) so MetroDeck ranks higher-priority offload PCs with free slots ahead of local-pc or busy machines and populates recommended_for_long_builds_infra_id."
                    },
                    "include_paused": {
                        "type": "boolean",
                        "description": "Include Operator Fleet hosts currently paused, draining, or in owner-present mode (default true)."
                    },
                    "project_id": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "operator_fleet_request_access",
            "description": "Prompt the operator via MetroDeck Inbox for permission to access the MetroDeck Operator Fleet (the user's own MetroDeck-managed machines — distinct from any project-specific infrastructure). Supports four least-privilege tiers: 'catalog' (browse gated Operator Fleet hosts & specs), 'isolated_build' (run commands/workloads in an isolated VM, hardened container, or resource-capped sandbox — recommended default), 'container_engine_setup' (provision, start, stop, or tear down a MetroDeck-managed container engine such as Colima/Docker on macOS outside the job sandbox using allowlisted host commands), or 'direct_ssh' (ELEVATED: direct brokered SSH into an operator host, strictly time-bounded TTL, requires explicit justification and host opt-in). Poll get_approval_status after calling.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "access_tier": {
                        "type": "string",
                        "enum": ["catalog", "isolated_build", "container_engine_setup", "direct_ssh"],
                        "description": "Requested Operator Fleet access tier ('isolated_build' recommended for isolated workloads; 'container_engine_setup' to install/start/stop MetroDeck's Colima/Docker engine on macOS; 'direct_ssh' only when direct host shell access is truly required)."
                    },
                    "infra_id": {
                        "type": "string",
                        "description": "Target Operator Fleet host ID (from operator_fleet_catalog). Optional when access_tier='catalog' to request full Operator Fleet catalog browsing."
                    },
                    "isolation": {
                        "type": "string",
                        "enum": ["auto", "vm", "container", "sandbox_dir", "direct_ssh"],
                        "description": "Preferred isolation mechanism (default 'auto' for isolated_build)."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Clear justification explaining what workload/task you need to run on the Operator Fleet and why this host/tier is needed."
                    },
                    "ttl_seconds": {
                        "type": "integer",
                        "description": "Requested grant duration in seconds (default 3600 for isolated_build; supports up to 28800 (8h) or 86400 (24h) for isolated_build, capped at host max_direct_ssh_ttl_secs for direct_ssh). Running jobs finish cleanly even if a grant expires mid-job; only the Kill Switch or explicit revocation aborts in-flight jobs."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["access_tier", "reason"]
            }
        }),
        json!({
            "name": "operator_fleet_run",
            "description": "Run a command, build, or test suite on the MetroDeck Operator Fleet (the user's own brokered machines). Simple rule: you don't need to pick a machine — omit infra_id (or pass infra_id='auto') and MetroDeck automatically picks an open slot on the highest-priority authorized PC (balancing across equal-priority machines) or queues the job FIFO until a slot opens. For long builds or full test suites (>60s), pass workload_kind='long_build' so MetroDeck routes away from local-pc and busy hosts onto a dedicated build PC. Enforces least-privilege authorization, availability modes, Kill Switch, resource limits, and Vault-brokered SSH.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "infra_id": {
                        "type": "string",
                        "description": "Optional target machine ID from operator_fleet_catalog (e.g. 'homelab-1' or 'local-pc'). Omit or pass 'auto' (default) to let MetroDeck automatically pick an open slot on the highest-priority authorized machine or queue until one opens."
                    },
                    "workload_kind": {
                        "type": "string",
                        "enum": ["quick", "long_build"],
                        "description": "Optional hint ('quick' or 'long_build'). Pass 'long_build' for compiles or tests expected to take >60s so MetroDeck spawns the job on a higher-priority / dedicated PC instead of local-pc or a busy machine."
                    },
                    "queue_if_busy": {
                        "type": "boolean",
                        "description": "When true (default), if all eligible machines are at max_concurrent_jobs, hold the job in the FIFO queue and automatically start it on the next open slot instead of failing immediately."
                    },
                    "toolchain": {
                        "type": "string",
                        "description": "Optional preferred toolchain when infra_id is omitted/'auto' (e.g. 'rust', 'node', 'docker')."
                    },
                    "command": {
                        "type": "string",
                        "description": "Command or workload to execute on the Operator Fleet host (e.g. 'cargo test --workspace')."
                    },
                    "access_tier": {
                        "type": "string",
                        "enum": ["isolated_build", "direct_ssh"],
                        "description": "Execution tier (default 'isolated_build'; use 'direct_ssh' only when explicitly approved)."
                    },
                    "isolation": {
                        "type": "string",
                        "enum": ["auto", "vm", "container", "sandbox_dir", "direct_ssh"],
                        "description": "Isolation strategy (default 'auto'). Pass 'container' to guarantee container-only isolation (never falls back to sandbox_dir, and fails fast if Docker isn't running)."
                    },
                    "sync_workspace": {
                        "type": "string",
                        "enum": ["none", "git_patch", "archive"],
                        "description": "Optional workspace sync mode before executing (default 'none'). 'archive' packs tracked + non-ignored workspace files (excluding .git/, target/, node_modules/) and returns an exact sync_manifest."
                    },
                    "sync_dry_run": {
                        "type": "boolean",
                        "description": "When true, compute and return the exact workspace sync_manifest (source path, git commit/branch, file count, byte size, file list) WITHOUT executing any command."
                    },
                    "sync_commit": {
                        "type": "string",
                        "description": "Optional git commit or ref to export cleanly via `git archive <commit>` (excludes untracked files and .git)."
                    },
                    "sync_archive_path": {
                        "type": "string",
                        "description": "Optional path to a caller-provided .tar.gz/.tgz/.tar archive (up to 50 MiB) OR a single regular file inside the workspace or uploads directory to ship directly to /workspace."
                    },
                    "priority": {
                        "type": "string",
                        "enum": ["low", "normal", "high"],
                        "description": "Scheduling priority (default 'normal'; 'low' maps to Docker --cpu-shares=256, Unix nice -n 10, Windows BELOW_NORMAL_PRIORITY_CLASS)."
                    },
                    "workdir": {
                        "type": "string",
                        "description": "Optional working directory on the remote host (used in direct_ssh tier)."
                    },
                    "container_image": {
                        "type": "string",
                        "description": "Optional OCI container image when using container isolation (e.g. 'rust:1.85-slim'). The host container daemon pulls the image automatically before starting the isolated container, even when container network egress is disabled (--network=none)."
                    },
                    "cleanup_image": {
                        "type": "boolean",
                        "description": "When true with container isolation and an explicit container_image, remove that container image from the host after the job finishes (without --force so active jobs are unaffected) to avoid polluting test hosts."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "description": "Hard time limit in seconds (5..=3600, default 600; alias: time_limit_secs). Always set this to the expected runtime plus headroom (e.g. 60 for quick checks, 300-900 for builds): if the job runs past this limit, the MetroDeck daemon automatically SIGKILLs its process group and stops its container with status='timed_out' and frees the slot."
                    },
                    "time_limit_secs": {
                        "type": "integer",
                        "description": "Alias for timeout_secs: hard time limit in seconds (5..=3600) after which the MetroDeck daemon automatically kills the job."
                    },
                    "max_cpus": {
                        "type": "number",
                        "description": "Optional per-job CPU core limit (0.25..=256, clamped to the host policy's CPU cap). Default when omitted: host policy max_cpu_pct% of available cores (typically 75%, min 0.5)."
                    },
                    "max_memory_mb": {
                        "type": "integer",
                        "description": "Optional per-job memory limit in MiB (128..=1048576, clamped to host policy max_memory_mb if configured). Default when omitted: host policy max_memory_mb or 16384 MiB (16 GiB)."
                    },
                    "max_disk_mb": {
                        "type": "integer",
                        "description": "Optional per-job scratch and cache disk limit in MiB (64..=1048576). Default when omitted: 65536 MiB (64 GiB)."
                    },
                    "cache_volume": {
                        "type": "string",
                        "description": "Optional named persistent per-project cache folder (1..=64 chars: [a-zA-Z0-9][a-zA-Z0-9_.-]*, e.g. 'cargo-target') mounted at /cache (and exported via $METRODECK_CACHE_DIR) that persists between jobs subject to the host's max_cache_mb / max_disk_mb cap and can be cleared anytime from Machine Policy."
                    },
                    "env": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional non-secret environment variables (dangerous/secret vars are automatically stripped)."
                    },
                    "fetch_artifacts": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional relative file or directory paths inside /workspace to copy back to .metrodeck/artifacts/<job_id>/ on both local and remote hosts (collected on both succeeded and failed test runs)."
                    },
                    "wait": {
                        "type": "boolean",
                        "description": "Wait for job completion before returning (default true; set false to return job_id immediately and poll operator_fleet_job_status). Long synchronous jobs automatically hand back the live job_id after wait_timeout_secs (default 45s) while continuing undisturbed in the background."
                    },
                    "wait_timeout_secs": {
                        "type": "integer",
                        "description": "Max seconds to wait synchronously when wait=true before returning the running job_id so long builds never hit MCP client timeouts (default 45, range 0..=600; 0 waits up to timeout_secs)."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["command"]
            }
        }),
        json!({
            "name": "operator_fleet_job_status",
            "description": "Inspect the status, exit code, stdout/stderr tail, artifacts, or kill-switch reason of a MetroDeck Operator Fleet job (or list recent Operator Fleet jobs for this project).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "job_id": {
                        "type": "string",
                        "description": "Specific Operator Fleet job ID returned by operator_fleet_run. Omit to list recent jobs."
                    },
                    "infra_id": {
                        "type": "string",
                        "description": "Optional infra_id filter when listing jobs."
                    },
                    "project_id": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "operator_fleet_cancel_job",
            "description": "Immediately cancel and kill an active MetroDeck Operator Fleet job started by this session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "job_id": {
                        "type": "string",
                        "description": "Active Operator Fleet job ID to terminate."
                    }
                },
                "required": ["job_id"]
            }
        }),
        json!({
            "name": "operator_fleet_container_engine",
            "description": "Inspect, provision, start, stop, tear down, or clean up cached images on a MetroDeck-managed container engine (Docker Desktop, WSL 2 Docker, Colima, Podman) on an Operator Fleet host OUTSIDE the job sandbox using strictly allowlisted host commands (no arbitrary shell execution). 'status' and 'list_images' are read-only; 'remove_image' (alias 'delete_image') and 'prune_images' work with either 'isolated_build' or 'container_engine_setup' access so test jobs can clean up images they pulled; 'setup', 'start', 'stop', and 'teardown' require 'container_engine_setup' access.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "infra_id": {
                        "type": "string",
                        "description": "Target Operator Fleet host ID from operator_fleet_catalog (e.g. 'host-macbook-...' or 'local-pc')."
                    },
                    "action": {
                        "type": "string",
                        "enum": ["status", "setup", "start", "stop", "teardown", "list_images", "remove_image", "prune_images"],
                        "description": "Action to perform (default 'status'). Use 'list_images' to inspect cached images, 'remove_image' (with 'image') to delete a specific OCI image without --force, or 'prune_images' to remove dangling/untagged image layers."
                    },
                    "image": {
                        "type": "string",
                        "description": "Target OCI container image name/tag/digest to delete when action='remove_image' (e.g. 'rust:1.85-slim')."
                    },
                    "cpus": {
                        "type": "integer",
                        "description": "Optional CPU core count for the container VM (1..=64, clamped to host policy ceiling)."
                    },
                    "memory_gb": {
                        "type": "integer",
                        "description": "Optional memory allocation in GiB for the container VM (1..=256, default 16)."
                    },
                    "disk_gb": {
                        "type": "integer",
                        "description": "Optional virtual disk size in GiB for the container VM (10..=512, default 60)."
                    },
                    "profile": {
                        "type": "string",
                        "description": "Optional Colima profile name (default 'metrodeck')."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["infra_id"]
            }
        }),
    ]
}

fn mcp_integration_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "list_mcps",
            "description": "List external MCP servers configured in MetroDeck Integrations, showing each MCP's id, name, server_key, description, transport, access_policy, enabled state, and whether this session currently has access. Use this before calling request_mcp_access.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional keyword filter across MCP name, server_key, and description."
                    }
                }
            }
        }),
        json!({
            "name": "request_mcp_access",
            "description": "Ask the operator via MetroDeck Inbox for permission to access a configured external MCP server (from list_mcps). On 1-click approval, MetroDeck automatically grants this session access and updates its MCP configuration.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "MCP integration ID, server_key, or name (from list_mcps)."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Clear justification explaining why this session needs access to the MCP server."
                    },
                    "ttl_seconds": {
                        "type": "integer",
                        "description": "Optional temporary grant duration in seconds."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["target", "reason"]
            }
        }),
    ]
}

pub fn mcp_tool_definitions() -> Value {
    let mut tools = json!([
        {
            "name": "list_sessions",
            "description": "List all MetroDeck sessions in the current project (or all projects), including each session's agent_id, name, role, runtime, status, tmux_session, and recent terminal preview. This is the only listing that spans every runtime (claude, agy, codex) — a runtime's own peer list contains only sessions of that same runtime, so a session of another runtime is absent from it and looks like it does not exist. Scope is your own project; only a global_orchestrator or admin session may pass project_id to see another. Start here before sending a message.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": {
                        "type": "string",
                        "description": "Optional project_id override. Defaults to this session's current project."
                    }
                }
            }
        },
        {
            "name": "send_message",
            "description": "Send a message or prompt to another MetroDeck session. Use this MetroDeck MCP tool (not runtime-native subagent messaging) to coordinate or reply back to sibling/orchestrator sessions. Choose `mode`: `'queue'` (default) delivers immediately if the target is idle or waiting on background subagents (without interrupting background work), or waits in its daemon-owned FIFO prompt queue and drains automatically as soon as the current turn finishes; `'steer'` force-sends immediately, steering or interrupting any in-flight turn so the target pivots right away. Incoming messages include the sender's canonical `id=<agent_id>` — pass that `agent_id` as `target` to reply reliably even if a session is renamed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Target session `agent_id` (preferred — shown as `id=<agent_id>` in `[From ...]` headers and `list_sessions`, and copied by 'Copy Agent ID' in the UI), session name, or unique substring."
                    },
                    "message": {
                        "type": "string",
                        "description": "The message or prompt to deliver into the target session."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["queue", "steer"],
                        "description": "Delivery mode (default 'queue'). 'queue' sends right away if idle or waiting on background subagents (leaving background work untouched), or appends to the target's daemon prompt queue to drain automatically when the active turn finishes (never interrupts active work or input prompts). 'steer' force-sends immediately, steering/interrupting any in-flight turn to redirect the target session."
                    },
                    "project_id": {
                        "type": "string",
                        "description": "Optional project_id override. Defaults to this session's project."
                    },
                    "note_path": {
                        "type": "string",
                        "description": "Optional spec note path (e.g. Scratchpad.md) to checkpoint for attribution before the target session edits it."
                    },
                    "raw": {
                        "type": "boolean",
                        "description": "If true, deliver the message text verbatim without a sender header or reply hint."
                    }
                },
                "required": ["target", "message"]
            }
        },
        {
            "name": "peek_session",
            "description": "Read the last N lines of another session's live tmux terminal output to inspect its progress, errors, or context before sending it a prompt.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Target session name, agent_id (as shown by list_sessions), or unique substring."
                    },
                    "lines": {
                        "type": "integer",
                        "description": "Number of recent terminal lines to return (default 40, max 200)."
                    },
                    "project_id": {
                        "type": "string",
                        "description": "Optional project_id override."
                    }
                },
                "required": ["target"]
            }
        },
        {
            "name": "spawn_worker",
            "description": "Spawn a new worker session (claude, agy, or codex) scoped to the current project and optionally feed it an initial prompt immediately.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Short descriptive name for the new worker session (e.g. 'backend-api', 'ui-fixes')."
                    },
                    "runtime": {
                        "type": "string",
                        "enum": ["claude", "agy", "codex"],
                        "description": "Agent CLI runtime (defaults to the project's connected runtime)."
                    },
                    "role": {
                        "type": "string",
                        "description": "Session role (default 'worker')."
                    },
                    "initial_prompt": {
                        "type": "string",
                        "description": "Optional first prompt to immediately feed into the newly spawned session."
                    },
                    "worktree_mode": {
                        "type": "string",
                        "enum": ["isolated", "shared"],
                        "description": "Git worktree isolation mode. Defaults to 'isolated' (dedicated per-session git worktree & branch so parallel agents don't collide). Set 'shared' only when the user explicitly asks agents to collaborate in one shared worktree."
                    },
                    "shared_worktree_agent_id": {
                        "type": "string",
                        "description": "Optional teammate agent_id whose worktree this worker should share (implies worktree_mode='shared')."
                    },
                    "project_id": {
                        "type": "string",
                        "description": "Optional project_id override."
                    }
                },
                "required": ["name"]
            }
        },
        {
            "name": "notes_list",
            "description": "List all Markdown spec notes, twin .context files, folders, FigJam .board.json canvases, and .deck.json presentations in the project's .metrodeck/notes/ vault.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "notes_read",
            "description": "Read a spec note, twin .context file, or board file from the project's .metrodeck/notes/ vault for broader context.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative path inside notes vault (default 'Scratchpad.md')." },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "notes_write",
            "description": "Update or create a Markdown spec note in the project's .metrodeck/notes/ vault (automatically versioned and attributed to this session). This REPLACES the whole file, so pass `base_version` from the `notes_read` you composed your content from: the write is then rejected if the user edited the note in the meantime, instead of silently discarding what they typed. For SpecFlow specs, keep the .md spec clean (requirements, fixes, checklists only) — put exploration notes, progress logs, and brain dumps in the twin .context file using `specflow_context_write`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "summary": { "type": "string" },
                    "base_version": {
                        "type": "integer",
                        "description": "`version_count` from the `notes_read` this content was based on. Write fails with a conflict if the note has changed since; re-read, merge, retry."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["path", "content"]
            }
        },
        {
            "name": "notes_check",
            "description": "Toggle a Markdown checklist item (- [ ] -> - [x]) inside a spec note.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Default 'Scratchpad.md'" },
                    "needle": { "type": "string", "description": "Substring matching the checklist line to check/uncheck." },
                    "checked": { "type": "boolean", "description": "true to mark [x], false to mark [ ] (default true)." },
                    "project_id": { "type": "string" }
                },
                "required": ["needle"]
            }
        },
        {
            "name": "submit_code_review",
            "description": "Submit your current code changes for human review & approval instead of pushing directly. Automatically ensures your edits live on a clean feature branch (e.g. ae/<slug>-<hash>), commits uncommitted changes, computes the diff & file stats, and creates an Approval item viewable in the user's Inbox link, integrated VS Code PR Review view, and directly from your session bar.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Short PR / review title describing the change (e.g. 'Add OAuth token refresh guard')."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Concise explanation of what changed, why, and how it was verified."
                    },
                    "branch_name": {
                        "type": "string",
                        "description": "Optional explicit feature branch name (auto-generated as ae/<slug>-<hash> if on main/master)."
                    },
                    "base_branch": {
                        "type": "string",
                        "description": "Optional target base branch (auto-detected from origin/HEAD, main, or master)."
                    },
                    "commit_message": {
                        "type": "string",
                        "description": "Optional commit message if uncommitted edits exist (defaults to title)."
                    },
                    "repo_subpath": {
                        "type": "string",
                        "description": "Optional relative subdirectory if the project contains multiple git repositories."
                    },
                    "action": {
                        "type": "string",
                        "enum": ["create_pr", "merge_and_push", "push_branch", "merge_local"],
                        "description": "Suggested host action upon approval (defaults to 'create_pr' when origin remote exists, else 'merge_local')."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["title", "summary"]
            }
        },
        {
            "name": "get_review_status",
            "description": "Check the approval status, reviewer notes, and PR/merge result of your submitted code reviews.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "approval_id": {
                        "type": "string",
                        "description": "Optional specific approval ID returned by submit_code_review."
                    },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "git_list_resources",
            "description": "List all Git repositories and resources linked to the current project (including local .bare worktree paths if cloned) plus connected GitHub/GitLab integrations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_all": {
                        "type": "boolean",
                        "description": "If true, include non-Git resources (hosts, sandboxes, URLs, tools) as well."
                    },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "git_link_resource",
            "description": "Link another GitHub, GitLab, or generic Git repository (or local repo path) as a resource on the current project. Set clone=true to also clone it into a Clawtree-style .bare worktree using MetroDeck's isolated Git credentials.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Git repository URL (https://github.com/org/repo.git, https://gitlab.com/..., ssh://...) or local folder path."
                    },
                    "label": {
                        "type": "string",
                        "description": "Optional short display label (defaults to owner/repo)."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["github_repo", "gitlab_repo", "git_repo"],
                        "description": "Optional explicit resource kind (auto-detected from URL when omitted)."
                    },
                    "integration_id": {
                        "type": "string",
                        "description": "Optional connected GitHub/GitLab integration ID to use."
                    },
                    "clone": {
                        "type": "boolean",
                        "description": "If true, also clone the repository locally into a .bare worktree and return its checked-out worktree path."
                    },
                    "local_path": {
                        "type": "string",
                        "description": "Optional target root directory when clone=true."
                    },
                    "default_branch": {
                        "type": "string",
                        "description": "Optional branch to check out when clone=true."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["url"]
            }
        },
        {
            "name": "git_add_repo",
            "description": "Add another Git repository to the current project: clone an existing repo into a Clawtree-style .bare worktree (mode='clone'), create a new remote repo on connected GitHub/GitLab (mode='create_remote'), or link-only (mode='link_only').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["clone", "create_remote", "link_only"],
                        "description": "Defaults to 'clone' when remote_url is provided, or 'create_remote' when repo_name is provided."
                    },
                    "remote_url": {
                        "type": "string",
                        "description": "Existing Git repository URL (for clone or link_only)."
                    },
                    "repo_name": {
                        "type": "string",
                        "description": "New repository name (for create_remote)."
                    },
                    "description": {
                        "type": "string",
                        "description": "Optional repository description (for create_remote)."
                    },
                    "private": {
                        "type": "boolean",
                        "description": "Whether the newly created remote repo should be private (default true)."
                    },
                    "namespace": {
                        "type": "string",
                        "description": "Optional GitHub org or GitLab group namespace (for create_remote)."
                    },
                    "integration_id": {
                        "type": "string",
                        "description": "Optional connected GitHub/GitLab integration ID."
                    },
                    "label": { "type": "string" },
                    "local_path": { "type": "string" },
                    "default_branch": { "type": "string" },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "git_unlink_resource",
            "description": "Unlink a Git repository or resource from the current project by resource_id, target URL, or label (does not delete local files).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "resource_id": {
                        "type": "string",
                        "description": "Resource ID, target URL, or display label to unlink."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["resource_id"]
            }
        },
        {
            "name": "git_list_remote_repos",
            "description": "Discover Git repositories accessible through the user's connected GitHub and GitLab integrations so you can link or clone them into this project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "integration_id": {
                        "type": "string",
                        "description": "Optional specific GitHub/GitLab integration ID (lists across all connected Git integrations if omitted)."
                    }
                }
            }
        },
        {
            "name": "ask_user",
            "description": "Ask the user a structured question surfaced directly in MetroDeck chat & mobile/desktop Inbox. Supports single-select or multi-select (checkbox) quick-pick options and optional free-text answers. Wait or poll get_approval_status after calling.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "Clear, concise question for the user."
                    },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional quick-pick answer choices. The UI automatically numbers choices (1, 2, 3...) in order, so provide concise labels in natural order (or numbered 1, 2, 3 — never A/B/C out of order) and mark a recommended choice with '(recommended)'."
                    },
                    "multi_select": {
                        "type": "boolean",
                        "description": "When true, allow the user to pick multiple options at once (checkboxes) instead of a single option (default false)."
                    },
                    "context": {
                        "type": "string",
                        "description": "Optional extra context explaining why you are asking."
                    },
                    "allow_free_text": {
                        "type": "boolean",
                        "description": "Whether the user may type a custom free-text response (default true)."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["question"]
            }
        },
        {
            "name": "get_approval_status",
            "description": "Poll the status and user response/execution result of a pending ask_user, submit_suggestion, request_access, request_extension, or submit_code_review approval item.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "approval_id": {
                        "type": "string",
                        "description": "Approval ID returned by ask_user, submit_suggestion, request_access, request_extension, or submit_code_review."
                    }
                },
                "required": ["approval_id"]
            }
        },
        {
            "name": "git_list_accounts",
            "description": "List all configured/connected GitHub and GitLab accounts (including hostname, account_label, git_user_name, git_user_email, default flag) and show which integration_id is active on the current project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "git_switch_account",
            "description": "Switch the active GitHub or GitLab integration for the current project, a linked repository resource, or as the global provider default, and regenerate MetroDeck's isolated Git credential bundle.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "integration_id": {
                        "type": "string",
                        "description": "Target GitHub/GitLab integration ID (from git_list_accounts)."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["project", "default", "resource"],
                        "description": "Switch scope: 'project' (default), 'default' (global provider default), or 'resource' (specific linked repo)."
                    },
                    "resource_id": {
                        "type": "string",
                        "description": "Linked Git resource ID/label/URL (required when scope='resource')."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["integration_id"]
            }
        },
        {
            "name": "submit_suggestion",
            "description": "Submit a product, architecture, or code improvement idea (with optional patch/script) to the user's Suggestion Box in MetroDeck Inbox so 1-click approval creates a GitHub PR.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Concise suggestion / PR title."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Detailed rationale, impact, and proposed change."
                    },
                    "repo_url": {
                        "type": "string",
                        "description": "Optional target repository URL (defaults to current project repo)."
                    },
                    "branch_name": {
                        "type": "string",
                        "description": "Optional suggested branch name."
                    },
                    "file_path": {
                        "type": "string",
                        "description": "Optional relative file path for patch_or_script."
                    },
                    "patch_or_script": {
                        "type": "string",
                        "description": "Optional patch, diff, or script content to commit on approval."
                    },
                    "category": {
                        "type": "string",
                        "description": "Optional category (e.g. 'feature', 'performance', 'security', 'dx', 'bugfix')."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["title", "summary"]
            }
        },
        {
            "name": "request_access",
            "description": "Request elevated access to a tool, lock-ai capability, Vault secret, Managed Station, or configured MCP server. Surfaces an approval request in the user's Inbox for 1-click grant.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "resource_kind": {
                        "type": "string",
                        "enum": ["tool", "lock_ai", "secret", "station", "mcp"],
                        "description": "Category of resource access requested (use 'mcp' to request access to an MCP server from list_mcps)."
                    },
                    "target": {
                        "type": "string",
                        "description": "Target capability, tool pattern, domain, secret name, station ID, or MCP server ID/name."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Clear justification for why this access is needed."
                    },
                    "runtime": {
                        "type": "string",
                        "description": "Optional runtime scope ('all', 'claude', 'agy', 'codex')."
                    },
                    "ttl_seconds": {
                        "type": "integer",
                        "description": "Optional temporary grant duration in seconds."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["resource_kind", "target", "reason"]
            }
        },
        {
            "name": "search_extensions",
            "description": "Search MetroDeck's built-in core extension catalog and currently installed extensions by keyword across ID, name, description, and actions.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional search query (returns all catalog & installed extensions if omitted)."
                    }
                }
            }
        },
        {
            "name": "request_extension",
            "description": "Request installing and enabling a MetroDeck extension (from the built-in catalog or a manifest URL) via operator Inbox approval.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "catalog_id": {
                        "type": "string",
                        "description": "Built-in catalog extension ID (from search_extensions)."
                    },
                    "manifest_url": {
                        "type": "string",
                        "description": "Optional remote extension manifest URL."
                    },
                    "name": {
                        "type": "string",
                        "description": "Optional human-readable extension name."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why this extension is needed for your task."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["reason"]
            }
        },
        {
            "name": "invoke_extension",
            "description": "Invoke an action exposed by an installed MetroDeck extension (e.g. android.devices, android.deploy_apk, android.build_and_deploy, android.logcat). Runs through MetroDeck PolicyProver and creates an Inbox approval automatically if operator approval is required.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": {
                        "type": "string",
                        "description": "Extension action/tool name from search_extensions (e.g. 'android.deploy_apk')."
                    },
                    "args": {
                        "type": "object",
                        "description": "JSON arguments object matching the action's args_hint."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["tool"]
            }
        },
        {
            "name": "get_stack_topology",
            "description": "Inspect the MetroDeck Operator Fleet topology: local machine CPU/RAM/disk telemetry, all MetroDeck-managed Operator Fleet machines, drivers, connectivity, active agent counts, HostSpecs, and free/available VMs. Note: this reflects MetroDeck's Operator Fleet (the user's registered machines), not a project's internal application or data-center compute catalog.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_live_envs": {
                        "type": "boolean",
                        "description": "Whether to query online Operator Fleet stations for live VM/container environments (default true)."
                    },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "list_stations",
            "description": "List local and MetroDeck-managed Operator Fleet stations with live CPU/RAM/disk telemetry, active agent counts, drivers, connectivity, and free VMs. Note: these are MetroDeck Operator Fleet machines, distinct from any project-specific infrastructure or data-center compute catalog.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_live_envs": {
                        "type": "boolean",
                        "description": "Whether to query online stations for live VM/container environments (default true)."
                    },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_open",
            "description": "Open a live web preview tab inside MetroDeck's built-in desktop browser (core.browser extension). Use this whenever you build or launch a web app, dev server, docs site, or HTML preview (e.g. http://localhost:5173) so the user can view and interact with it directly inside MetroDeck without leaving the app.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "HTTP or HTTPS URL to open in MetroDeck's built-in browser tab (e.g. 'http://localhost:5173')."
                    },
                    "title": {
                        "type": "string",
                        "description": "Optional short label for the browser tab (e.g. 'Dashboard Preview')."
                    },
                    "tab_id": {
                        "type": "string",
                        "description": "Optional existing tab_id to navigate/update in place instead of opening a new tab."
                    },
                    "viewport": {
                        "type": "string",
                        "enum": ["desktop", "tablet", "mobile"],
                        "description": "Optional viewport framing preset (default 'desktop')."
                    },
                    "focus": {
                        "type": "boolean",
                        "description": "Whether to immediately switch Workspace focus to this browser tab (default true)."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["url"]
            }
        },
        {
            "name": "browser_reload",
            "description": "Reload an open MetroDeck in-app browser preview tab (optionally updating its URL) after rebuilding or modifying files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab_id": {
                        "type": "string",
                        "description": "Optional tab_id to reload (defaults to the most recent preview tab in this project)."
                    },
                    "url": {
                        "type": "string",
                        "description": "Optional new http(s) URL to navigate to on reload."
                    },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "browser_close",
            "description": "Close an open MetroDeck in-app browser preview tab by tab_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab_id": {
                        "type": "string",
                        "description": "ID of the browser tab to close."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["tab_id"]
            }
        },
        {
            "name": "browser_list",
            "description": "List currently open MetroDeck in-app browser preview tabs for this project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "agent_rules_get",
            "description": "Get the compiled global fleet agent rules and active knowledge base summary configured in MetroDeck's Fleet Agent Rules extension.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "agent_rules_list_resources",
            "description": "List all Markdown (.md) files, spec notes, file paths, and reference URLs attached to the global Fleet Agent Rules knowledge base.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tag": {
                        "type": "string",
                        "description": "Optional tag to filter knowledge base resources."
                    },
                    "project_id": { "type": "string" }
                }
            }
        },
        {
            "name": "agent_rules_read_resource",
            "description": "Read the full Markdown/text contents of an attached resource in the global Fleet Agent Rules knowledge base by id or title.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Resource ID, title, or source filename (from agent_rules_list_resources)."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "agent_rules_search_kb",
            "description": "Search global fleet rules and all attached knowledge base .md documents by keyword.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Case-insensitive keyword or phrase to search for."
                    },
                    "project_id": { "type": "string" }
                },
                "required": ["query"]
            }
        }
    ]);
    if let Some(arr) = tools.as_array_mut() {
        arr.push(notify_user_mcp_tool_definition());
        arr.extend(git_signing_mcp_tool_definitions());
        arr.extend(compute_mcp_tool_definitions());
        arr.extend(specflow_mcp_tool_definitions());
        arr.extend(canvas_mcp_tool_definitions());
        arr.extend(project_mcp_tool_definitions());
        arr.extend(mcp_integration_tool_definitions());
        arr.extend(subagent_pool_mcp_tool_definitions());
    }
    tools
}

fn subagent_pool_mcp_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "subagent_pool_list",
            "description": "List all long-lived specialist subagents in the MetroDeck Subagent Pool, including each specialist's role, capabilities, live warm/dormant state, warm_cache_likely indicator, last_worked_on summary, handoff_notes, learned_facts, and latest Agent Capsule ID so you can judge which specialist to delegate to.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": {
                        "type": "string",
                        "description": "Optional project_id filter (returns project-scoped and global specialists)."
                    }
                }
            }
        }),
        json!({
            "name": "subagent_pool_dispatch",
            "description": "Dispatch a task to a chosen specialist from the Long-Lived Subagent Pool. Reuses its warm resident session if active, or wakes it from its versioned Agent Capsule / curated handoff notes while auto-clearing its ephemeral scratch directory so disk data never piles up.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pool_id": {
                        "type": "string",
                        "description": "The pool_id of the specialist from subagent_pool_list."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "Clear task prompt to deliver to the specialist."
                    },
                    "resume_mode": {
                        "type": "string",
                        "enum": ["auto", "resume_capsule", "fresh_with_notes"],
                        "description": "Wake strategy when dormant: 'auto' (default, resumes capsule when cache-warm or compact, uses lean handoff notes if stale & huge), 'resume_capsule' (always restore full capsule), or 'fresh_with_notes'."
                    },
                    "workspace_mode": {
                        "type": "string",
                        "enum": ["clean_scratch", "project_worktree", "project_workspace"],
                        "description": "Working directory mode: 'clean_scratch' (default, stable auto-cleared scratch dir), 'project_worktree', or 'project_workspace'."
                    },
                    "clear_scratch_before_dispatch": {
                        "type": "boolean",
                        "description": "Override whether to wipe the specialist's scratch directory contents before dispatching."
                    },
                    "delivery_mode": {
                        "type": "string",
                        "enum": ["queue", "steer"],
                        "description": "Whether to queue until idle (default) or steer immediately."
                    },
                    "project_id": {
                        "type": "string",
                        "description": "Optional project_id override."
                    }
                },
                "required": ["pool_id", "prompt"]
            }
        }),
        json!({
            "name": "subagent_pool_save_notes",
            "description": "Save a pooled specialist's `last_worked_on`, `handoff_notes`, and durable `append_facts`, snapshot a fresh versioned Agent Capsule into the database (and optional external sync), and optionally clear its scratch directory or hibernate it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pool_id": {
                        "type": "string",
                        "description": "The pool_id of the specialist."
                    },
                    "last_worked_on": {
                        "type": "string",
                        "description": "Short summary of what this specialist just worked on."
                    },
                    "handoff_notes": {
                        "type": "string",
                        "description": "Detailed context/handoff notes for the next time this specialist is called."
                    },
                    "append_facts": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Durable domain facts discovered to append to this specialist's long-term memory."
                    },
                    "snapshot_capsule": {
                        "type": "boolean",
                        "description": "Capture a fresh versioned Agent Capsule snapshot (default true)."
                    },
                    "replicate_capsule": {
                        "type": "boolean",
                        "description": "Also replicate the captured capsule to external DB / cloud storage sync (default false)."
                    },
                    "clear_scratch": {
                        "type": "boolean",
                        "description": "Wipe all temporary files inside the specialist's scratch directory."
                    },
                    "hibernate_now": {
                        "type": "boolean",
                        "description": "Stop the live process after snapshotting its capsule to reclaim RAM."
                    }
                },
                "required": ["pool_id"]
            }
        }),
        json!({
            "name": "subagent_pool_register",
            "description": "Register a new named long-lived specialist subagent in the MetroDeck Subagent Pool.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Display name (e.g. 'DB Migration Auditor')." },
                    "role": { "type": "string", "description": "Specialist role (e.g. 'database-auditor')." },
                    "description": { "type": "string", "description": "What this specialist owns and when main agents should pick it." },
                    "capabilities": { "type": "array", "items": { "type": "string" } },
                    "runtime": { "type": "string", "enum": ["claude", "agy", "codex"] },
                    "security_profile": { "type": "string", "enum": ["isolated", "guarded", "spicy"] },
                    "residency_mode": { "type": "string", "enum": ["always_warm", "warm_ttl", "on_demand"] },
                    "warm_ttl_secs": { "type": "integer", "description": "Seconds to keep warm before hibernating to capsule (default 900)." },
                    "auto_clear_scratch": { "type": "boolean", "description": "Auto-clear scratch dir contents every dispatch (default true)." },
                    "initial_handoff_notes": { "type": "string" },
                    "project_id": { "type": "string" }
                },
                "required": ["name", "role"]
            }
        }),
    ]
}

fn canvas_mcp_tool_definitions() -> Vec<Value> {
    let presentation_slide_schema = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string", "description": "Optional slide ID (auto-generated as slide_1, slide_2, ... if omitted)." },
            "kind": { "type": "string", "enum": ["slide", "structured", "html"], "description": "Slide engine: 'structured'/'slide' (structured layout) or 'html' (custom HTML/CSS/JS). Defaults to 'html' when html is provided or deck mode is 'html'." },
            "layout": { "type": "string", "enum": ["title", "bullets", "two_column", "metrics", "code", "quote", "section", "blank", "html"] },
            "title": { "type": "string" },
            "subtitle": { "type": "string" },
            "kicker": { "type": "string" },
            "body": { "type": "string" },
            "bullets": { "type": "array", "items": { "type": "string" } },
            "left_title": { "type": "string" },
            "left_bullets": { "type": "array", "items": { "type": "string" } },
            "right_title": { "type": "string" },
            "right_bullets": { "type": "array", "items": { "type": "string" } },
            "metrics": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "value": { "type": "string" },
                        "label": { "type": "string" },
                        "detail": { "type": "string" }
                    },
                    "required": ["value", "label"]
                }
            },
            "code": { "type": "string" },
            "code_language": { "type": "string" },
            "quote": { "type": "string" },
            "quote_author": { "type": "string" },
            "html": { "type": "string", "description": "Custom HTML markup for HTML-driven slides (rendered inside a sandboxed 1280x720 16:9 frame)." },
            "css": { "type": "string", "description": "Optional slide-scoped CSS for HTML-driven slides." },
            "js": { "type": "string", "description": "Optional slide-scoped JS executed inside the sandboxed iframe." },
            "notes": { "type": "string", "description": "Optional speaker notes." },
            "accent": { "type": "string", "description": "Optional hex accent override (e.g. '#38BDF8')." },
            "background": { "type": "string", "description": "Optional CSS background override." }
        }
    });

    vec![json!({
        "name": "canvas_define_api_flow",
        "description": "Create or update a modern API Flow sequence diagram (vertical API service lifelines with top-to-bottom horizontal call-stack actions, HTTP/gRPC/SQL/event method badges, activation bars, latency pills, and phase groups) inside a Spatial Canvas board (.board.json) in .metrodeck/notes/. Automatically creates the .board.json if it does not exist, or upserts the api_flow node on an existing board while preserving all other nodes, connectors, and strokes. Use `notes_read` to inspect existing boards.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative path under .metrodeck/notes/ for the canvas board (e.g. 'Architecture/CheckoutFlow.board.json' or 'CheckoutFlow'; '.board.json' is appended automatically if omitted)."
                },
                "title": {
                    "type": "string",
                    "description": "Display title for the API flow diagram (e.g. 'Checkout Payment Flow')."
                },
                "services": {
                    "type": "array",
                    "minItems": 1,
                    "description": "Ordered left-to-right vertical service lifelines.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Short unique service ID referenced by steps (e.g. 'client', 'gateway', 'auth', 'db')." },
                            "name": { "type": "string", "description": "Display name shown at the top of the vertical lane." },
                            "subtitle": { "type": "string", "description": "Optional short tag (e.g. 'SPA', ':443', 'gRPC', 'Primary')." },
                            "kind": { "type": "string", "enum": ["client", "gateway", "service", "database", "queue", "external"] },
                            "color": { "type": "string", "enum": ["sky", "violet", "emerald", "amber", "rose", "slate"] }
                        },
                        "required": ["id", "name"]
                    }
                },
                "steps": {
                    "type": "array",
                    "description": "Ordered top-to-bottom call-stack actions between vertical service lifelines.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Optional step ID (auto-generated as s1, s2, ... if omitted)." },
                            "from": { "type": "string", "description": "Caller service id (must match an entry in services)." },
                            "to": { "type": "string", "description": "Target service id (must match an entry in services; equal to `from` renders a self-call loop)." },
                            "label": { "type": "string", "description": "Action or endpoint label (e.g. '/v1/orders', 'VerifyJWT', 'INSERT order')." },
                            "method": { "type": "string", "description": "Optional HTTP/RPC/status badge (e.g. 'POST', 'GET', 'gRPC', 'SQL', 'EVENT', '201 Created', '401')." },
                            "kind": { "type": "string", "enum": ["request", "response", "async", "error"], "description": "Arrow style (default 'request'; 'response' renders a dashed return arrow)." },
                            "latency": { "type": "string", "description": "Optional timing pill (e.g. '12 ms', '~45 ms')." },
                            "note": { "type": "string", "description": "Optional short detail sub-label below the arrow." },
                            "group": { "type": "string", "description": "Optional phase/group divider header (e.g. 'Authentication', 'Persistence')." }
                        },
                        "required": ["from", "to", "label"]
                    }
                },
                "node_id": {
                    "type": "string",
                    "description": "Optional existing api_flow node ID to update in-place. If omitted, updates an existing api_flow node with matching title or appends a new node."
                },
                "x": { "type": "number", "description": "Optional canvas X coordinate (auto-placed if omitted)." },
                "y": { "type": "number", "description": "Optional canvas Y coordinate (auto-placed if omitted)." },
                "w": { "type": "number", "description": "Optional card width in px (auto-sized to fit services if omitted)." },
                "h": { "type": "number", "description": "Optional card height in px (auto-sized to fit steps if omitted)." },
                "color": { "type": "string", "enum": ["amber", "sky", "emerald", "rose", "violet", "slate"], "description": "Card accent dot color (default 'sky')." },
                "summary": { "type": "string", "description": "Optional version history commit summary." },
                "base_version": { "type": "integer", "description": "Optional optimistic-concurrency version_count from notes_read." },
                "project_id": { "type": "string" }
            },
            "required": ["path", "services", "steps"]
        }
    }),
    json!({
        "name": "presentation_define",
        "description": "Create or update a MetroDeck Presentation (.deck.json) in .metrodeck/notes/. Supports PowerPoint-style structured slides (title, bullets, two_column, metrics, code, quote, section, blank) AND custom HTML/CSS/JS slides (kind='html') rendered in a fixed 1280x720 (16:9) sandboxed viewport. GUARDRAILS: (1) Every slide is a fixed 1280x720 canvas with 48px safe margins (1184x624 usable area) — never cram a full webpage onto one slide. (2) Keep ONE idea per slide: max 5-6 bullets or 4-5 rows/cards per slide; split dense sequences or tables across multiple slides (e.g., Part 1 Steps 1-4, Part 2 Steps 5-8). (3) Prefer structured slides (kind='slide') for lists/metrics/comparisons/code/quotes and reserve kind='html' for bespoke diagrams, charts, or visual layouts. (4) For kind='html' slides, fill 100% of 1280x720 (box-sizing: border-box; padding: 48px), keep body text >=15px, never hardcode widths >1184px or heights >624px, include readable newlines in HTML (no single-line minified blobs), and inspect any `warnings` returned by this tool to tighten or split flagged slides. Supports merge_mode='upsert_slides' to update individual slides by id.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative path under .metrodeck/notes/ (e.g. 'Reviews/Q3Roadmap.deck.json' or 'Q3Roadmap'; '.deck.json' is appended automatically if omitted)."
                },
                "title": {
                    "type": "string",
                    "description": "Presentation title (defaults to filename stem)."
                },
                "mode": {
                    "type": "string",
                    "enum": ["slides", "html"],
                    "description": "Default authoring flavor: 'slides' for PowerPoint-style structured layouts or 'html' for HTML/CSS/JS driven decks."
                },
                "theme": {
                    "type": "string",
                    "enum": ["obsidian", "porcelain", "midnight", "warm_paper", "terminal"],
                    "description": "Visual theme preset (default 'obsidian')."
                },
                "custom_css": {
                    "type": "string",
                    "description": "Optional shared CSS injected into every HTML slide in the presentation."
                },
                "merge_mode": {
                    "type": "string",
                    "enum": ["replace", "upsert_slides"],
                    "description": "'replace' (default) replaces slides with the provided array; 'upsert_slides' updates matching slide IDs in-place and appends new slides."
                },
                "slides": {
                    "type": "array",
                    "minItems": 1,
                    "description": "Ordered list of slides. Each slide may be a structured PowerPoint-style slide (kind='structured'/'slide') or custom HTML slide (kind='html').",
                    "items": presentation_slide_schema
                },
                "summary": { "type": "string", "description": "Optional version history commit summary." },
                "base_version": { "type": "integer", "description": "Optional optimistic-concurrency version_count from notes_read." },
                "project_id": { "type": "string" }
            },
            "required": ["path", "slides"]
        }
    })]
}

fn notify_user_mcp_tool_definition() -> Value {
    json!({
        "name": "notify_user",
        "description": "Send a live desktop and mobile notification (with optional configurable chime) to the user on any running MetroDeck client (PC, Mac, Linux, Android, Web) when work finishes, a long job completes, or attention is needed.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Concise notification headline (e.g. 'PR checks passed' or 'Needs attention')."
                },
                "message": {
                    "type": "string",
                    "description": "Notification body text summarizing what finished or what needs attention."
                },
                "level": {
                    "type": "string",
                    "enum": ["done", "attention", "info", "warning", "error"],
                    "description": "Notification urgency/category: 'done' (work finished), 'attention' (human action needed), 'info' (default), 'warning', or 'error'."
                },
                "play_sound": {
                    "type": "boolean",
                    "description": "Whether to play the user's configured notification chime (default true; always respects user preferences)."
                },
                "project_id": {
                    "type": "string",
                    "description": "Optional project ID (defaults to caller's active project)."
                }
            },
            "required": ["title", "message"]
        }
    })
}

fn specflow_mcp_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "specflow_comment_open",
            "description": "Open a Google Docs-style agent-owned comment card on a SpecFlow note (anchored to a specific quote or general) when you have a question or need a decision from the user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "spec_path": { "type": "string", "description": "Relative path of the spec note in .metrodeck/notes/, e.g. 'VoiceNotes.md'." },
                    "text": { "type": "string", "description": "Your question or note for the user." },
                    "quote_exact": { "type": "string", "description": "Optional exact excerpt in the note to anchor the comment card to." },
                    "line_hint": { "type": "integer", "description": "Optional 1-based line hint." },
                    "project_id": { "type": "string" }
                },
                "required": ["spec_path", "text"]
            }
        }),
        json!({
            "name": "specflow_comment_reply",
            "description": "Reply on an open SpecFlow comment card.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "spec_path": { "type": "string" },
                    "comment_id": { "type": "string" },
                    "text": { "type": "string" },
                    "needs_user": { "type": "boolean", "description": "Whether the card still needs a user reply." },
                    "project_id": { "type": "string" }
                },
                "required": ["spec_path", "comment_id", "text"]
            }
        }),
        json!({
            "name": "specflow_comment_close",
            "description": "Resolve and close an agent-owned SpecFlow comment card once you feel the question/work is complete.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "spec_path": { "type": "string" },
                    "comment_id": { "type": "string" },
                    "text": { "type": "string", "description": "Optional closing note." },
                    "project_id": { "type": "string" }
                },
                "required": ["spec_path", "comment_id"]
            }
        }),
        json!({
            "name": "specflow_memory_save",
            "description": "Save a durable domain invariant or gotcha to SpecFlow Central ACP Memory (auto-deduped) so future agents never relearn it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "domain": { "type": "string", "description": "Domain name, e.g. 'Core & Backend', 'UI & Client', 'Infra & CI'." },
                    "item": { "type": "string", "description": "Concise durable rule or invariant." },
                    "files": { "type": "string", "description": "Optional file glob scope." },
                    "spec_path": { "type": "string", "description": "Optional originating spec path for attribution." },
                    "project_id": { "type": "string" }
                },
                "required": ["domain", "item"]
            }
        }),
        json!({
            "name": "specflow_context_read",
            "description": "Read the twin .context brain-dump file paired with a SpecFlow spec (e.g., passing 'Auth.md' reads 'Auth.context'). Returns exists=false with empty content if none has been written yet.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "spec_path": { "type": "string", "description": "Relative path of the SpecFlow spec note or board, e.g. 'Auth.md' or 'Backend/Auth.md'." },
                    "project_id": { "type": "string" }
                },
                "required": ["spec_path"]
            }
        }),
        json!({
            "name": "specflow_context_write",
            "description": "Write or append exploration findings, codebase analysis, progress logs, test outputs, and agent brain dumps to the twin .context file for a SpecFlow spec (e.g., 'Auth.md' -> 'Auth.context') so the main .md spec stays clean and easy for the user to edit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "spec_path": { "type": "string", "description": "Relative path of the SpecFlow spec note or board, e.g. 'Auth.md'." },
                    "content": { "type": "string", "description": "Markdown content to write or append into the twin .context file." },
                    "mode": { "type": "string", "enum": ["append", "replace"], "description": "Use 'append' to add new findings/progress without erasing earlier context, or 'replace' (default) to rewrite/curate the full .context file." },
                    "summary": { "type": "string", "description": "Optional short summary of this context update." },
                    "project_id": { "type": "string" }
                },
                "required": ["spec_path", "content"]
            }
        }),
        json!({
            "name": "specflow_task_read",
            "description": "Read the active (or specified) SpecFlow Exploration Task in this project's queue, including its claimed history diff, checkbox goals, worker assignments, thread events, and any unclaimed mid-run edits the user typed since the task started.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Optional specific task_id; defaults to the project's active exploration task." },
                    "project_id": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "specflow_task_assign",
            "description": "Delegate a diff slice from an active SpecFlow Exploration Task to an existing warm worker session (`target`) or spawn a new scoped worker (`spawn_name`), automatically registering that agent on the task so heartbeats respect its live status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Optional task_id; defaults to the active task." },
                    "target": { "type": "string", "description": "Existing worker session ID or name to send the prompt to." },
                    "spawn_name": { "type": "string", "description": "If no existing worker fits, spawn a new worker with this short name." },
                    "runtime": { "type": "string", "enum": ["claude", "agy", "codex"], "description": "Optional runtime when spawning a new worker." },
                    "role": { "type": "string", "description": "Optional worker role (e.g. 'backend-worker', 'ui-worker')." },
                    "prompt": { "type": "string", "description": "Focused, actionable instructions for the worker." },
                    "summary": { "type": "string", "description": "Short 1-line summary of the delegation for the task thread." },
                    "diff_slice": { "type": "string", "description": "Optional excerpt of the diff slice assigned." },
                    "project_id": { "type": "string" }
                },
                "required": ["prompt"]
            }
        }),
        json!({
            "name": "specflow_task_update",
            "description": "Post a concise coordination or progress milestone onto the active SpecFlow Exploration Task thread (resets stalemate no-progress counter while keeping the .md spec clean).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "summary": { "type": "string", "description": "Concise 1-line progress or routing milestone." },
                    "detail": { "type": "string", "description": "Optional extra detail." },
                    "project_id": { "type": "string" }
                },
                "required": ["summary"]
            }
        }),
        json!({
            "name": "specflow_task_claim_delta",
            "description": "Pull and claim any new unclaimed edits the user typed into the spec while this SpecFlow Exploration Task is running, updating the task's claimed revision and diff so they are incorporated into this run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Optional task_id; defaults to the active task." },
                    "project_id": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "specflow_task_complete",
            "description": "Ending action ('done exploring') for an active SpecFlow Exploration Task. Marks the task complete/partial/blocked, advances the spec's explored history baseline to what this task claimed (leaving any unclaimed user edits for the next Explore), notifies the user, and starts the next queued task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Optional task_id; defaults to the active task." },
                    "outcome": { "type": "string", "enum": ["completed", "partial", "blocked"], "description": "Final task outcome (default 'completed')." },
                    "summary": { "type": "string", "description": "Concise summary of what was verified, implemented, checked off, or blocked." },
                    "notify_user": { "type": "boolean", "description": "Whether to send a desktop/mobile completion notification (default true)." },
                    "project_id": { "type": "string" }
                },
                "required": ["summary"]
            }
        }),
    ]
}

fn project_mcp_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "project_list",
            "description": "List MetroDeck projects (id, name, category, workspace_seed, and linked Git resources) so you can inspect existing projects before creating a new one.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "project_create",
            "description": "Create a new MetroDeck project and optionally hook it up to Git (clone an existing repo, create a new private GitHub/GitLab repo, or initialize a local git repo) and seed initial SpecFlow spec notes in `.metrodeck/notes/`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Display name for the new project, e.g. 'SpecFlow Sandbox'." },
                    "description": { "type": "string", "description": "Optional short description of the project." },
                    "category": { "type": "string", "description": "Optional category (e.g. 'sandbox', 'side_project', 'contract')." },
                    "git_mode": {
                        "type": "string",
                        "enum": ["clone", "create_remote", "init_local", "none"],
                        "description": "Git setup mode. Defaults to 'clone' when remote_url is provided, 'create_remote' when repo_name is provided, or 'none'."
                    },
                    "remote_url": { "type": "string", "description": "Existing Git repository URL to clone (for git_mode='clone')." },
                    "repo_name": { "type": "string", "description": "New remote repository name (for git_mode='create_remote')." },
                    "namespace": { "type": "string", "description": "Optional GitHub org or GitLab group namespace (for git_mode='create_remote')." },
                    "private": { "type": "boolean", "description": "Whether a newly created remote repo should be private (default true)." },
                    "default_branch": { "type": "string", "description": "Default branch name (default 'main')." },
                    "integration_id": { "type": "string", "description": "Optional GitHub/GitLab integration ID (auto-resolves default connected provider if omitted)." },
                    "initial_notes": {
                        "type": "array",
                        "description": "Optional initial SpecFlow Markdown notes to create inside the new project's `.metrodeck/notes/` vault.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "Relative path, e.g. 'Rate-Limiter-Spec.md'." },
                                "content": { "type": "string", "description": "Initial Markdown content." }
                            },
                            "required": ["path", "content"]
                        }
                    }
                },
                "required": ["name"]
            }
        }),
    ]
}

fn detect_env_pipeline_mode() -> String {
    if let Ok(path) = std::env::var("AE_PIPELINE_MODE_FILE") {
        if let Ok(raw) = std::fs::read_to_string(path.trim()) {
            let trimmed = raw.trim().to_ascii_lowercase();
            if trimmed == crate::code_review::PIPELINE_MODE_DIRECT {
                return crate::code_review::PIPELINE_MODE_DIRECT.to_string();
            }
            if !trimmed.is_empty() {
                return crate::code_review::PIPELINE_MODE_BRANCH_APPROVAL.to_string();
            }
        }
    }
    if let Ok(raw) = std::env::var("AE_GIT_PIPELINE_MODE") {
        if raw.trim().eq_ignore_ascii_case(crate::code_review::PIPELINE_MODE_DIRECT) {
            return crate::code_review::PIPELINE_MODE_DIRECT.to_string();
        }
    }
    crate::code_review::PIPELINE_MODE_BRANCH_APPROVAL.to_string()
}

fn initialize_result(pipeline_mode: Option<&str>) -> Value {
    let git_policy = if pipeline_mode == Some(crate::code_review::PIPELINE_MODE_DIRECT) {
        "Git delivery policy: THIS PROJECT IS CURRENTLY IN DIRECT MODE (AE_GIT_PIPELINE_MODE=direct). You are working directly on the repository's active branch and may commit and run `git push` directly without calling `submit_code_review` unless the operator explicitly requests a PR/review."
    } else {
        "Git delivery policy: THIS PROJECT IS CURRENTLY IN PR (APPROVAL) MODE (AE_GIT_PIPELINE_MODE=branch_approval). NEVER commit or run `git push` directly on protected branches (main/master) and do NOT ask the user how to deliver changes (feature branch vs local main vs direct push) — once tests pass, commit your verified edits on an isolated feature branch and call `submit_code_review` so the operator can review and approve the PR from MetroDeck Inbox / Code View."
    };
    let instructions = format!(
        "MetroDeck inter-session, SDD vault, Fleet Agent Rules & Knowledge Base, MetroDeck Operator Fleet, Git resource, Desktop Browser Preview, and Code Review MCP server. {git_policy} MetroDeck Operator Fleet policy: the Operator Fleet (`operator_fleet_*` tools) is the user's permission-gated pool of personal PCs, homelab servers, and remote VMs — NOT a project's own deployment/data-center infrastructure. To offload a build or command when you don't care which machine runs it, simply call `operator_fleet_run(command='...', timeout_secs=<limit>)` (omit `infra_id` or pass `infra_id='auto'`): MetroDeck automatically picks an open slot on the highest-priority authorized machine (balancing across equal-priority PCs) or queues it FIFO until a slot opens. Always set `timeout_secs` to the expected runtime plus headroom so runaway jobs are automatically killed by the MetroDeck daemon. For long builds or full test suites (>60s), pass `workload_kind='long_build'` (or check `operator_fleet_catalog(workload_kind='long_build')` -> `recommended_for_long_builds_infra_id`) so the work runs on a dedicated/higher-priority PC instead of hogging a local or busy machine. If a machine needs approval, call `operator_fleet_request_access` (prefer `isolated_build`; only request `direct_ssh` when genuinely needed with short TTL), never extract SSH keys, and respect kill switches (`host_paused_or_cut_off`). Also use agent_rules_* for fleet rules and KB docs, list_sessions/peek_session/send_message/spawn_worker for session coordination, notes_* for project specs, browser_* whenever running a web app, and git_* for Git repositories."
    );
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {
            "tools": {
                "listChanged": true
            }
        },
        "serverInfo": {
            "name": "metrodeck",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": instructions
    })
}

fn mcp_tool_ok(val: Value) -> Value {
    let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
    json!({
        "content": [
            { "type": "text", "text": text }
        ],
        "isError": false
    })
}

fn mcp_tool_err(msg: impl Into<String>) -> Value {
    json!({
        "content": [
            { "type": "text", "text": msg.into() }
        ],
        "isError": true
    })
}

fn format_outgoing_message(
    raw: bool,
    sender_name: Option<&str>,
    sender_role: Option<&str>,
    sender_id: Option<&str>,
    sender_project_id: Option<&str>,
    target_project_id: Option<&str>,
    message: &str,
) -> String {
    if raw {
        return message.to_string();
    }
    let clean_name = sender_name.map(str::trim).filter(|s| !s.is_empty());
    let clean_id = sender_id.map(str::trim).filter(|s| !s.is_empty());
    let clean_role = sender_role.map(str::trim).filter(|s| !s.is_empty());
    let cross_project = match (
        sender_project_id.map(str::trim).filter(|s| !s.is_empty()),
        target_project_id.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(sp), Some(tp)) if sp != tp => Some(sp),
        _ => None,
    };

    let Some(display_name) = clean_name.or(clean_id) else {
        return message.to_string();
    };

    let mut paren_parts: Vec<String> = Vec::new();
    if let Some(role) = clean_role {
        paren_parts.push(role.to_string());
    }
    if let Some(id) = clean_id {
        paren_parts.push(format!("id={id}"));
    }
    if let Some(sp) = cross_project {
        paren_parts.push(format!("project={sp}"));
    }
    let meta_tag = if paren_parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", paren_parts.join(", "))
    };

    let mut formatted = format!("[From {display_name}{meta_tag}]: {message}");
    if let Some(id) = clean_id {
        if let Some(sp) = cross_project {
            formatted.push_str(&format!(
                "\n\n[Reply via MetroDeck MCP `send_message` with target=\"{id}\" and project_id=\"{sp}\"]"
            ));
        } else {
            formatted.push_str(&format!(
                "\n\n[Reply via MetroDeck MCP `send_message` with target=\"{id}\"]"
            ));
        }
    }
    formatted
}

fn extract_target_arg(args: &Value) -> String {
    for key in [
        "target",
        "target_entity_id",
        "to_session",
        "session_id",
        "entity_id",
        "recipient",
        "to",
    ] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn extract_message_arg<'a>(args: &'a Value) -> &'a str {
    for key in ["message", "prompt", "text", "body"] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return s;
            }
        }
    }
    ""
}

#[derive(Debug, Default, Deserialize)]
pub struct McpHttpQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub agent_role: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

/// Default rolling TTL for signed MCP session tokens (7 days).
pub const MCP_SESSION_TOKEN_TTL_SECS: i64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSessionClaims {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    pub agent_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
}

const MCP_REVOKED_TOKENS_SETTING_KEY: &str = "mcp_revoked_tokens";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedMcpTokenRevocations {
    #[serde(default)]
    revoked_token_hashes: std::collections::HashSet<String>,
    #[serde(default)]
    revoked_before_by_agent: std::collections::HashMap<String, i64>,
}

fn sha256_hex_token_digest(raw_token: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, raw_token.trim().as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest.as_ref() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn load_mcp_token_revocations(state: &AppState) -> PersistedMcpTokenRevocations {
    state
        .store
        .get_system_setting::<PersistedMcpTokenRevocations>(MCP_REVOKED_TOKENS_SETTING_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn save_mcp_token_revocations(
    state: &AppState,
    rev: &PersistedMcpTokenRevocations,
) -> Result<(), String> {
    state
        .store
        .set_system_setting(MCP_REVOKED_TOKENS_SETTING_KEY, rev)
        .map_err(|e| e.to_string())
}

/// Revoke a specific exposed MCP token (by SHA-256 hash, so plaintext is never stored),
/// revoke all prior tokens for a given `agent_id`, and/or rotate the daemon's MCP HMAC signing key.
#[derive(Debug, Default, Deserialize)]
pub struct RevokeMcpTokensRequest {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub rotate_signing_key: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /api/v1/mcp/tokens/revoke` — Operator endpoint to revoke an exposed session MCP token
/// or rotate the daemon's MCP signing key immediately.
pub async fn api_revoke_mcp_tokens(
    State(state): State<AppState>,
    Json(req): Json<RevokeMcpTokensRequest>,
) -> Result<Json<Value>, (axum::http::StatusCode, Json<Value>)> {
    let token_opt = req
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let agent_opt = req
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if token_opt.is_none() && agent_opt.is_none() && !req.rotate_signing_key {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "specify at least one of 'token', 'agent_id', or 'rotate_signing_key: true'"
            })),
        ));
    }

    let mut rev = load_mcp_token_revocations(&state);
    let mut token_hash_prefix: Option<String> = None;
    let now_ts = chrono::Utc::now().timestamp();

    if let Some(tok) = token_opt {
        let digest = sha256_hex_token_digest(tok);
        token_hash_prefix = Some(digest[..12].to_string());
        rev.revoked_token_hashes.insert(digest);
    }
    if let Some(aid) = agent_opt {
        // Cutoff set to now + 1 so tokens minted in the same second as exposure are invalidated,
        // while any token freshly minted afterwards (or with a later iat) stays valid.
        let cutoff = now_ts + 1;
        rev.revoked_before_by_agent.insert(aid.to_string(), cutoff);
    }
    if token_opt.is_some() || agent_opt.is_some() {
        save_mcp_token_revocations(&state, &rev).map_err(|e| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
    }

    if req.rotate_signing_key {
        state.rotate_mcp_signing_key().map_err(|e| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
    }

    let _ = state.store.append_event(
        "mcp.token_revoked",
        agent_opt.map(String::from),
        None,
        json!({
            "token_revoked": token_opt.is_some(),
            "token_digest_prefix": token_hash_prefix,
            "agent_id": agent_opt,
            "signing_key_rotated": req.rotate_signing_key,
            "reason": req.reason.as_deref().map(redact_sensitive_error_text),
        }),
    );

    Ok(Json(json!({
        "ok": true,
        "token_revoked": token_opt.is_some(),
        "token_digest_prefix": token_hash_prefix,
        "agent_id": agent_opt,
        "signing_key_rotated": req.rotate_signing_key,
    })))
}

/// Immediately revoke all previously minted MCP session tokens for `agent_id`.
pub fn revoke_mcp_agent_tokens(state: &AppState, agent_id: &str) -> Result<(), String> {
    let aid = agent_id.trim();
    if aid.is_empty() {
        return Ok(());
    }
    let mut rev = load_mcp_token_revocations(state);
    let cutoff = chrono::Utc::now().timestamp() + 1;
    rev.revoked_before_by_agent.insert(aid.to_string(), cutoff);
    save_mcp_token_revocations(state, &rev)
}

/// Mint an HMAC-SHA256 signed MCP session token binding `(agent_id, project_id, agent_name, role)`
/// with the daemon's persisted HMAC signing key so agents cannot forge query parameters and
/// surviving tmux/ACP sessions stay authenticated across daemon restarts.
pub fn sign_mcp_session_token(
    state: &AppState,
    agent_id: Option<&str>,
    project_id: Option<&str>,
    agent_name: Option<&str>,
    agent_role: &str,
) -> String {
    let now_ts = chrono::Utc::now().timestamp();
    let claims = McpSessionClaims {
        agent_id: agent_id.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        project_id: project_id.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        agent_name: agent_name.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        agent_role: {
            let r = agent_role.trim();
            if r.is_empty() { "worker".to_string() } else { r.to_string() }
        },
        iat: Some(now_ts),
        exp: Some(now_ts + MCP_SESSION_TOKEN_TTL_SECS),
        jti: Some(crate::short_id::random_hex(16)),
    };
    let payload_bytes = serde_json::to_vec(&claims).unwrap_or_default();
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_bytes);
    let signing_bytes = state.mcp_signing_key_bytes();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &signing_bytes);
    let sig = ring::hmac::sign(&key, payload_b64.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
    format!("v1.{payload_b64}.{sig_b64}")
}

/// Verify an HMAC-SHA256 signed MCP session token and return its bound claims.
pub fn verify_mcp_session_token(state: &AppState, token: &str) -> Result<McpSessionClaims, String> {
    let trimmed = token.trim();
    let rest = trimmed
        .strip_prefix("v1.")
        .ok_or_else(|| "invalid MCP session token format".to_string())?;
    let (payload_b64, sig_b64) = rest
        .split_once('.')
        .ok_or_else(|| "invalid MCP session token structure".to_string())?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| "invalid MCP session token signature encoding".to_string())?;
    let signing_bytes = state.mcp_signing_key_bytes();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &signing_bytes);
    ring::hmac::verify(&key, payload_b64.as_bytes(), &sig_bytes)
        .map_err(|_| "invalid or tampered MCP session token".to_string())?;
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "invalid MCP session token payload encoding".to_string())?;
    let claims = serde_json::from_slice::<McpSessionClaims>(&payload_bytes)
        .map_err(|_| "invalid MCP session token claims".to_string())?;

    if let Some(exp) = claims.exp {
        let now_ts = chrono::Utc::now().timestamp();
        if now_ts >= exp {
            return Err("MCP session token has expired".into());
        }
    }

    let rev = load_mcp_token_revocations(state);
    if !rev.revoked_token_hashes.is_empty() {
        let digest = sha256_hex_token_digest(trimmed);
        if rev.revoked_token_hashes.contains(&digest) {
            return Err("MCP session token has been revoked".into());
        }
    }
    if let Some(ref aid) = claims.agent_id {
        let clean_aid = aid.trim();
        if !clean_aid.is_empty() {
            if let Some(&cutoff) = rev.revoked_before_by_agent.get(clean_aid) {
                // Legacy tokens without `iat` are treated as issued at 0, so revoking by `agent_id`
                // immediately invalidates leaked legacy tokens too.
                let issued_at = claims.iat.unwrap_or(0);
                if issued_at < cutoff {
                    return Err("MCP session token has been revoked for this session".into());
                }
            }
            match state.store.get_agent_session(clean_aid) {
                Ok(spec) if spec.status != metrodeck_protocol::EntityStatus::Stopped => {}
                Ok(_) => {
                    return Err(
                        "MCP session token is no longer valid: agent session is stopped".into(),
                    );
                }
                Err(_) => {
                    return Err(
                        "MCP session token is no longer valid: agent session does not exist".into(),
                    );
                }
            }
        }
    }

    Ok(claims)
}

/// Header carrying the signed MCP session token so it never needs to appear in request URLs.
pub const MCP_SESSION_TOKEN_HEADER: &str = "x-metrodeck-mcp-token";

fn extract_mcp_token_from_headers<'a>(headers: &'a axum::http::HeaderMap) -> Option<&'a str> {
    if let Some(tok) = headers
        .get(MCP_SESSION_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(tok);
    }
    if let Some(bearer) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| s.starts_with("v1."))
    {
        return Some(bearer);
    }
    None
}

fn resolve_verified_mcp_context(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    q: &McpHttpQuery,
) -> Result<McpHttpQuery, String> {
    // Prefer HTTP header (`X-MetroDeck-Mcp-Token` or `Authorization: Bearer v1...`) so tokens
    // stay out of URLs/logs; retain `?token=` fallback strictly for legacy already-running bridges.
    let raw_token = extract_mcp_token_from_headers(headers)
        .or_else(|| q.token.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    if let Some(tok) = raw_token {
        let claims = verify_mcp_session_token(state, tok)?;
        return Ok(McpHttpQuery {
            project_id: claims.project_id,
            agent_id: claims.agent_id,
            agent_name: claims.agent_name,
            agent_role: Some(claims.agent_role),
            token: None,
        });
    }

    if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled {
        return Err(
            "missing signed MCP session token (required when daemon auth is enabled)".into(),
        );
    }

    // In local Disabled auth mode without a signed token, never trust unsigned privileged roles.
    if let Some(role) = q.agent_role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let lower = role.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "admin" | "global_orchestrator" | "global-orchestrator" | "root" | "superuser"
        ) {
            return Err(
                "unsigned privileged agent_role is forbidden; a signed MCP session token is required"
                    .into(),
            );
        }
    }

    Ok(McpHttpQuery {
        project_id: q.project_id.clone(),
        agent_id: q.agent_id.clone(),
        agent_name: q.agent_name.clone(),
        // Always downgrade unsigned callers to non-privileged `worker` role
        agent_role: Some("worker".into()),
        token: None,
    })
}

/// Streamable HTTP MCP endpoint: `POST /mcp` (preferred route accepting header-carried tokens).
pub async fn api_mcp_http_with_headers(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<McpHttpQuery>,
    Json(req): Json<Value>,
) -> Json<Value> {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let verified_ctx = match resolve_verified_mcp_context(&state, &headers, &q) {
        Ok(ctx) => ctx,
        Err(msg) => {
            if method == "tools/call" {
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": mcp_tool_err(msg),
                }));
            }
            return Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32001, "message": msg }
            }));
        }
    };

    let resp = match method {
        "initialize" => {
            let active_mode = verified_ctx
                .project_id
                .as_deref()
                .and_then(|pid| state.store.get_project(pid).ok())
                .map(|p| crate::code_review::project_git_pipeline_mode(&p));
            json!({ "jsonrpc": "2.0", "id": id, "result": initialize_result(active_mode) })
        }
        "notifications/initialized" | "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": mcp_tool_definitions() }
        }),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let res = execute_mcp_tool_direct(&state, &verified_ctx, tool_name, &args).await;
            json!({ "jsonrpc": "2.0", "id": id, "result": res })
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {other}") }
        }),
    };
    Json(resp)
}

/// Backwards-compatible wrapper for direct callers/tests without HTTP headers.
pub async fn api_mcp_http(
    state: State<AppState>,
    q: Query<McpHttpQuery>,
    req: Json<Value>,
) -> Json<Value> {
    api_mcp_http_with_headers(state, axum::http::HeaderMap::new(), q, req).await
}

/// Collect Git integration IDs explicitly bound to a project (via `metadata.git_integration_id`
/// or any linked resource's `metadata.integration_id`).
fn project_allowed_git_integration_ids(
    state: &AppState,
    project_id: &str,
) -> (Option<String>, std::collections::HashSet<String>) {
    let mut allowed = std::collections::HashSet::new();
    let mut primary = None;
    if let Ok(proj) = state.store.get_project(project_id) {
        if let Some(pid_int) = proj
            .metadata
            .get("git_integration_id")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            primary = Some(pid_int.to_string());
            allowed.insert(pid_int.to_string());
        }
        for res in &proj.resources {
            if let Some(rid_int) = res
                .metadata
                .get("integration_id")
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                allowed.insert(rid_int.to_string());
            }
        }
    }
    (primary, allowed)
}

/// Check whether an operator has granted an active (unexpired) `AccessRequest` approval
/// for `(agent_id, resource_kind, target)` (APP-R7-H1 / APP-R7-H2).
fn has_approved_operator_grant(
    state: &AppState,
    agent_id: Option<&str>,
    resource_kind: &str,
    target: Option<&str>,
) -> bool {
    let Some(aid) = agent_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let now = chrono::Utc::now();
    state
        .store
        .list_approvals(false)
        .unwrap_or_default()
        .into_iter()
        .any(|a| {
            a.kind == metrodeck_protocol::ApprovalKind::AccessRequest
                && a.status == metrodeck_protocol::ApprovalStatus::Approved
                && a.requester_entity_id.as_deref() == Some(aid)
                && a.expires_at.map(|exp| exp > now).unwrap_or(true)
                && a.preview.get("resource_kind").and_then(|v| v.as_str()) == Some(resource_kind)
                && match target {
                    Some(t) => a.target.as_deref() == Some(t),
                    None => true,
                }
        })
}

/// Security (APP-R7-M3): Enforce strict project scoping on SpecFlow task MCP tools.
fn resolve_specflow_task_pid(
    ctx: &McpHttpQuery,
    project_id: &Option<String>,
    is_global_role: bool,
    resolve_pid: &impl Fn() -> Result<String, String>,
) -> Result<Option<String>, String> {
    if is_global_role {
        return Ok(resolve_pid().ok().or_else(|| project_id.clone()));
    }
    let bound = ctx
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "forbidden: SpecFlow task tools require a project-scoped session or global_orchestrator/admin role"
                .to_string()
        })?;
    Ok(Some(bound.to_string()))
}

/// Security (APP-R7-M3): Enforce caller ownership/role authorization before mutating SpecFlow
/// exploration tasks (`specflow_task_assign`, `specflow_task_update`, `specflow_task_claim_delta`,
/// `specflow_task_complete`).
fn authorize_specflow_task_mutation(
    state: &AppState,
    ctx: &McpHttpQuery,
    is_global_role: bool,
    project_id: Option<&str>,
    task_id: Option<&str>,
    allow_participant: bool,
) -> Result<(), String> {
    if is_global_role {
        return Ok(());
    }
    let live_session = ctx
        .agent_id
        .as_deref()
        .and_then(|aid| state.store.get_agent_session(aid).ok());
    let eff_role = live_session
        .as_ref()
        .map(|s| s.role.as_str())
        .or(ctx.agent_role.as_deref())
        .unwrap_or("")
        .trim();
    if crate::specflow_tasks::is_specflow_coordinator_role(eff_role)
        || eff_role.eq_ignore_ascii_case("orchestrator")
    {
        return Ok(());
    }
    let caller_id = ctx
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(cid) = caller_id {
        if let Ok((_, sf)) = crate::specflow::load_specflow_state(state, project_id) {
            let task_opt = if let Some(tid) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
                sf.tasks.iter().find(|t| t.id == tid)
            } else {
                sf.tasks.iter().find(|t| t.is_active_in_queue())
            };
            if let Some(task) = task_opt {
                if task.coordinator_agent_id.as_deref() == Some(cid) {
                    return Ok(());
                }
                if sf
                    .specs
                    .get(&task.spec_path)
                    .and_then(|m| m.owner_agent_id.as_deref())
                    == Some(cid)
                {
                    return Ok(());
                }
                if allow_participant && task.participant_agent_ids.iter().any(|p| p == cid) {
                    return Ok(());
                }
            }
        }
    }
    Err(
        "forbidden: only the SpecFlow Coordinator, assigned document owner, project orchestrator, or global_orchestrator may perform this SpecFlow task mutation"
            .to_string(),
    )
}

const NOTIFY_USER_WINDOW_SECS: u64 = 60;
const NOTIFY_USER_MAX_PER_SESSION: usize = 10;
const NOTIFY_USER_MAX_PER_PROJECT: usize = 30;
const NOTIFY_USER_MAX_BUCKETS: usize = 1024;
const NOTIFY_WEBHOOK_MAX_CONCURRENCY: usize = 8;

struct NotifyRateLimiterState {
    per_session: std::collections::HashMap<String, std::collections::VecDeque<std::time::Instant>>,
    per_project: std::collections::HashMap<String, std::collections::VecDeque<std::time::Instant>>,
}

fn check_notify_user_rate_limit(session_key: &str, project_key: &str) -> Result<(), String> {
    static LIMITER: std::sync::OnceLock<std::sync::Mutex<NotifyRateLimiterState>> =
        std::sync::OnceLock::new();
    let lock = LIMITER.get_or_init(|| {
        std::sync::Mutex::new(NotifyRateLimiterState {
            per_session: std::collections::HashMap::new(),
            per_project: std::collections::HashMap::new(),
        })
    });
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let window = std::time::Duration::from_secs(NOTIFY_USER_WINDOW_SECS);

    let prune_map = |map: &mut std::collections::HashMap<
        String,
        std::collections::VecDeque<std::time::Instant>,
    >| {
        if map.len() > NOTIFY_USER_MAX_BUCKETS {
            map.retain(|_, dq| {
                while dq.front().is_some_and(|t| now.duration_since(*t) >= window) {
                    dq.pop_front();
                }
                !dq.is_empty()
            });
        }
    };
    prune_map(&mut guard.per_session);
    prune_map(&mut guard.per_project);

    {
        let dq = guard
            .per_session
            .entry(session_key.to_string())
            .or_default();
        while dq.front().is_some_and(|t| now.duration_since(*t) >= window) {
            dq.pop_front();
        }
        if dq.len() >= NOTIFY_USER_MAX_PER_SESSION {
            return Err(format!(
                "rate limit exceeded: session may send at most {NOTIFY_USER_MAX_PER_SESSION} notifications per {NOTIFY_USER_WINDOW_SECS}s"
            ));
        }
    }
    {
        let dq = guard
            .per_project
            .entry(project_key.to_string())
            .or_default();
        while dq.front().is_some_and(|t| now.duration_since(*t) >= window) {
            dq.pop_front();
        }
        if dq.len() >= NOTIFY_USER_MAX_PER_PROJECT {
            return Err(format!(
                "rate limit exceeded: project may send at most {NOTIFY_USER_MAX_PER_PROJECT} notifications per {NOTIFY_USER_WINDOW_SECS}s"
            ));
        }
    }

    guard
        .per_session
        .entry(session_key.to_string())
        .or_default()
        .push_back(now);
    guard
        .per_project
        .entry(project_key.to_string())
        .or_default()
        .push_back(now);
    Ok(())
}

fn notify_webhook_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            crate::net_security::build_remote_http_client(std::time::Duration::from_secs(5))
        })
        .as_ref()
        .map_err(|e| e.clone())
}

fn notify_webhook_semaphore() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    SEM.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(NOTIFY_WEBHOOK_MAX_CONCURRENCY)))
}

async fn execute_mcp_tool_direct(
    state: &AppState,
    ctx: &McpHttpQuery,
    tool_name: &str,
    args: &Value,
) -> Value {
    let requested_pid = args
        .get("project_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    // Enforce project isolation: a project-scoped agent session cannot override `project_id`
    // to read or inject into another project unless it holds a global orchestrator role.
    let is_global_role = ctx
        .agent_role
        .as_deref()
        .map(|r| r.eq_ignore_ascii_case("global_orchestrator") || r.eq_ignore_ascii_case("admin"))
        .unwrap_or(false);
    if let (Some(bound_pid), Some(req_pid)) = (ctx.project_id.as_deref(), requested_pid.as_deref()) {
        if bound_pid != req_pid && !is_global_role {
            return mcp_tool_err(format!(
                "cross-project access denied: session is scoped to project '{bound_pid}' and cannot target '{req_pid}'"
            ));
        }
    }
    let project_id = ctx.project_id.clone().or(requested_pid);

    let sender_label = ctx
        .agent_name
        .clone()
        .or_else(|| ctx.agent_id.clone())
        .unwrap_or_else(|| "Agent Session".into());

    let resolve_pid = || -> Result<String, String> {
        if let Some(pid) = project_id.clone() {
            return Ok(pid);
        }
        state
            .store
            .list_projects()
            .ok()
            .and_then(|list| list.into_iter().next().map(|p| p.id))
            .ok_or_else(|| "project_id is required (no active project found)".into())
    };

    match tool_name {
        "list_sessions" => match resolve_pid() {
            Ok(pid) => match list_project_orchestrator_sessions(state, &pid).await {
                Ok(sessions) => {
                    let live_self = ctx
                        .agent_id
                        .as_deref()
                        .and_then(|id| state.store.get_agent_session(id).ok());
                    let self_name = live_self
                        .as_ref()
                        .map(|s| s.name.clone())
                        .or_else(|| ctx.agent_name.clone());
                    mcp_tool_ok(json!({
                        "project_id": pid,
                        "self_agent_id": ctx.agent_id,
                        "self_name": self_name,
                        "self_role": live_self.as_ref().map(|s| s.role.clone()).or_else(|| ctx.agent_role.clone()),
                        "sessions": sessions,
                    }))
                }
                Err(e) => mcp_tool_err(e),
            },
            Err(e) => mcp_tool_err(e),
        },
        "send_message" => match resolve_pid() {
            Ok(pid) => {
                let target = extract_target_arg(args);
                let raw_msg = extract_message_arg(args);
                let raw_flag = args.get("raw").and_then(|v| v.as_bool()).unwrap_or(false);
                let mode_arg = args
                    .get("mode")
                    .or_else(|| args.get("delivery_mode"))
                    .or_else(|| args.get("delivery"))
                    .and_then(|v| v.as_str());
                let mode = match mode_arg {
                    Some(raw_mode) => match MessageDeliveryMode::parse(raw_mode) {
                        Ok(m) => m,
                        Err(err) => return mcp_tool_err(err),
                    },
                    None => MessageDeliveryMode::Queue,
                };
                // Resolve sender's live metadata from SQLite so renamed sessions never send a stale
                // spawn-time name and always include their canonical `entity_id` for replies.
                let live_sender = ctx
                    .agent_id
                    .as_deref()
                    .and_then(|id| state.store.get_agent_session(id).ok());
                let sender_name = live_sender
                    .as_ref()
                    .map(|s| s.name.as_str())
                    .or(ctx.agent_name.as_deref());
                let sender_role = live_sender
                    .as_ref()
                    .map(|s| s.role.as_str())
                    .or(ctx.agent_role.as_deref());
                let sender_project_id = live_sender
                    .as_ref()
                    .and_then(|s| s.project_id.as_deref())
                    .or(ctx.project_id.as_deref());
                let prompt = format_outgoing_message(
                    raw_flag,
                    sender_name,
                    sender_role,
                    ctx.agent_id.as_deref(),
                    sender_project_id,
                    Some(pid.as_str()),
                    raw_msg,
                );
                let req = OrchestratorSendRequest {
                    target,
                    prompt,
                    from_orchestrator_id: ctx.agent_id.clone(),
                    note_path: args
                        .get("note_path")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    // Distinct sessions (including peer workers and other orchestrators/coordinators)
                    // can always message/reply to each other; self-loops remain blocked by default.
                    allow_orchestrator_target: true,
                    mode,
                };
                match orchestrator_send_to_session(state, &pid, req).await {
                    Ok((val, _)) => mcp_tool_ok(val),
                    Err(e) => mcp_tool_err(e),
                }
            }
            Err(e) => mcp_tool_err(e),
        },
        "peek_session" => match resolve_pid() {
            Ok(pid) => {
                let target = extract_target_arg(args);
                let lines = args
                    .get("lines")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize)
                    .unwrap_or(40);
                match orchestrator_peek_session(state, &pid, &target, lines).await {
                    Ok(val) => mcp_tool_ok(val),
                    Err(e) => mcp_tool_err(e),
                }
            }
            Err(e) => mcp_tool_err(e),
        },
        "spawn_worker" => match resolve_pid() {
            Ok(pid) => {
                let runtime: Option<metrodeck_protocol::AgentRuntime> = match args.get("runtime") {
                    None | Some(Value::Null) => None,
                    Some(val) => {
                        match serde_json::from_value::<metrodeck_protocol::AgentRuntime>(val.clone())
                        {
                            Ok(metrodeck_protocol::AgentRuntime::Custom(_)) => {
                                return mcp_tool_err(
                                    "custom runtimes are not permitted via MCP spawn_worker; allowed runtimes are claude, agy, and codex",
                                );
                            }
                            Ok(rt) => Some(rt),
                            Err(_) => {
                                return mcp_tool_err(
                                    "invalid runtime for spawn_worker; allowed runtimes are claude, agy, and codex",
                                );
                            }
                        }
                    }
                };
                let req = OrchestratorSpawnWorkerRequest {
                    name: args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    runtime,
                    role: args.get("role").and_then(|v| v.as_str()).map(String::from),
                    initial_prompt: args
                        .get("initial_prompt")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    integration_id: args
                        .get("integration_id")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    from_orchestrator_id: ctx.agent_id.clone(),
                    worktree_mode: match args.get("worktree_mode").and_then(|v| v.as_str()) {
                        Some(s) if s.eq_ignore_ascii_case("shared") => {
                            metrodeck_protocol::WorktreeMode::Shared
                        }
                        _ => metrodeck_protocol::WorktreeMode::Isolated,
                    },
                    shared_worktree_agent_id: args
                        .get("shared_worktree_agent_id")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                };
                match orchestrator_spawn_worker(state, &pid, req).await {
                    Ok((spec, _)) => mcp_tool_ok(json!({ "worker": spec })),
                    Err(e) => mcp_tool_err(e),
                }
            }
            Err(e) => mcp_tool_err(e),
        },
        "subagent_pool_list" => {
            let pid_filter = if is_global_role {
                args.get("project_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| project_id.clone())
            } else {
                project_id.clone()
            };
            match state.store.list_subagent_pool_members(pid_filter.as_deref()) {
                Ok(mut members) => {
                    if !is_global_role {
                        // Non-global agents only see pool members scoped to their own project.
                        members.retain(|m| m.project_id.is_some() && m.project_id == ctx.project_id);
                    }
                    for m in &mut members {
                        crate::subagent_pool::refresh_pool_member_live_state(state, m);
                    }
                    mcp_tool_ok(json!({
                        "count": members.len(),
                        "members": members,
                    }))
                }
                Err(e) => mcp_tool_err(e.to_string()),
            }
        }
        "subagent_pool_dispatch" => {
            let pool_id = args
                .get("pool_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if pool_id.is_empty() || prompt.trim().is_empty() {
                return mcp_tool_err("pool_id and prompt are required");
            }
            let member = match state.store.get_subagent_pool_member(pool_id) {
                Ok(m) => m,
                Err(e) => return mcp_tool_err(format!("subagent pool member not found: {e}")),
            };
            if !is_global_role {
                if member.project_id.is_none() || member.project_id != ctx.project_id {
                    return mcp_tool_err(format!(
                        "cross-project access denied: session cannot dispatch subagent pool member '{pool_id}'"
                    ));
                }
            }
            let resume_mode = args
                .get("resume_mode")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::SubagentResumeMode>(v.clone()).ok())
                .unwrap_or_default();
            let workspace_mode = args
                .get("workspace_mode")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::SubagentWorkspaceMode>(v.clone()).ok())
                .unwrap_or_default();
            let req = metrodeck_protocol::DispatchSubagentPoolRequest {
                prompt: prompt.to_string(),
                requested_by_agent_id: ctx.agent_id.clone(),
                project_id: if is_global_role {
                    args.get("project_id")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .or_else(|| project_id.clone())
                } else {
                    ctx.project_id.clone()
                },
                resume_mode,
                workspace_mode,
                clear_scratch_before_dispatch: args
                    .get("clear_scratch_before_dispatch")
                    .and_then(|v| v.as_bool()),
                delivery_mode: args
                    .get("delivery_mode")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            };
            match crate::subagent_pool::dispatch_subagent_pool_member(state, pool_id, req).await {
                Ok(res) => mcp_tool_ok(res),
                Err(e) => mcp_tool_err(e),
            }
        }
        "subagent_pool_save_notes" => {
            let pool_id = args
                .get("pool_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if pool_id.is_empty() {
                return mcp_tool_err("pool_id is required");
            }
            let member = match state.store.get_subagent_pool_member(pool_id) {
                Ok(m) => m,
                Err(e) => return mcp_tool_err(format!("subagent pool member not found: {e}")),
            };
            let is_self_active_agent = ctx
                .agent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
                && ctx.agent_id == member.active_agent_id;
            if !is_global_role && !is_self_active_agent {
                if member.project_id.is_none() || member.project_id != ctx.project_id {
                    return mcp_tool_err(format!(
                        "cross-project access denied: session cannot modify subagent pool member '{pool_id}'"
                    ));
                }
            }
            let req = metrodeck_protocol::SaveSubagentPoolNotesRequest {
                last_worked_on: args
                    .get("last_worked_on")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                handoff_notes: args
                    .get("handoff_notes")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                learned_facts: None,
                append_facts: args
                    .get("append_facts")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default(),
                snapshot_capsule: args
                    .get("snapshot_capsule")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                replicate_capsule: args
                    .get("replicate_capsule")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                clear_scratch: args.get("clear_scratch").and_then(|v| v.as_bool()),
                hibernate_now: args
                    .get("hibernate_now")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                dispatch_summary: args
                    .get("last_worked_on")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            };
            match crate::subagent_pool::save_subagent_pool_notes(state, pool_id, req).await {
                Ok(res) => mcp_tool_ok(res),
                Err(e) => mcp_tool_err(e),
            }
        }
        "subagent_pool_register" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let role = args
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("specialist")
                .to_string();
            if crate::capsules::is_privileged_role(&role) {
                return mcp_tool_err(format!(
                    "permission denied: privileged role '{role}' cannot be registered via MCP subagent_pool_register"
                ));
            }
            let runtime = match args.get("runtime") {
                None | Some(Value::Null) => metrodeck_protocol::AgentRuntime::Claude,
                Some(v) => match serde_json::from_value::<metrodeck_protocol::AgentRuntime>(v.clone()) {
                    Ok(metrodeck_protocol::AgentRuntime::Custom(_)) => {
                        return mcp_tool_err("custom runtimes are not permitted via MCP subagent_pool_register");
                    }
                    Ok(rt) => rt,
                    Err(_) => return mcp_tool_err("invalid runtime; allowed: claude, agy, codex"),
                },
            };
            let requested_profile = args
                .get("security_profile")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::AgentSecurityProfile>(v.clone()).ok())
                .unwrap_or_default();
            if requested_profile == metrodeck_protocol::AgentSecurityProfile::Spicy {
                return mcp_tool_err(
                    "permission denied: security_profile 'spicy' (YOLO) cannot be registered via MCP subagent_pool_register",
                );
            }
            let caller_profile = ctx
                .agent_id
                .as_deref()
                .and_then(|aid| state.store.get_agent_session(aid).ok())
                .map(|s| {
                    metrodeck_protocol::AgentSecurityProfile::from_agent_flags(
                        s.yolo,
                        s.permission_mode.as_deref(),
                    )
                });
            let security_profile = if caller_profile
                == Some(metrodeck_protocol::AgentSecurityProfile::Isolated)
            {
                metrodeck_protocol::AgentSecurityProfile::Isolated
            } else {
                requested_profile
            };
            let residency_mode = args
                .get("residency_mode")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::SubagentResidencyMode>(v.clone()).ok())
                .unwrap_or_default();
            if residency_mode == metrodeck_protocol::SubagentResidencyMode::AlwaysWarm {
                return mcp_tool_err(
                    "permission denied: residency_mode 'always_warm' is not permitted via MCP subagent_pool_register; use 'warm_ttl' or 'on_demand'",
                );
            }
            let req = metrodeck_protocol::RegisterSubagentPoolRequest {
                pool_id: None,
                name,
                role,
                description: args
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                capabilities: args
                    .get("capabilities")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default(),
                runtime,
                transport: Default::default(),
                security_profile,
                model: None,
                effort: None,
                project_id: if is_global_role {
                    args.get("project_id")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .or_else(|| project_id.clone())
                } else {
                    project_id.clone()
                },
                infra_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                residency_mode,
                warm_ttl_secs: args
                    .get("warm_ttl_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(900),
                auto_clear_scratch: args
                    .get("auto_clear_scratch")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                cold_resume_turn_threshold: 40,
                initial_handoff_notes: args
                    .get("initial_handoff_notes")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                seed_from_agent_id: None,
                seed_from_capsule_id: None,
            };
            match crate::subagent_pool::register_subagent_pool_member_from_mcp(
                state,
                req,
                caller_profile,
            )
            .await
            {
                Ok(member) => mcp_tool_ok(json!({ "member": member })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "notes_list" => {
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state.cloud_vault.list_notes(state, project_id.as_deref()).await
            } else {
                list_notes(state, project_id.as_deref())
            };
            match res {
                Ok(v) => mcp_tool_ok(serde_json::to_value(v).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "notes_read" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("Scratchpad.md");
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .read_note(state, project_id.as_deref(), path)
                    .await
            } else {
                read_note(state, project_id.as_deref(), path)
            };
            match res {
                Ok(v) => {
                    let mut out = serde_json::to_value(&v).unwrap_or(Value::Null);
                    if let Some(notice) = crate::specflow_tasks::active_task_notice_for_spec(
                        state,
                        project_id.as_deref(),
                        &v.rel_path,
                    ) {
                        if let Some(obj) = out.as_object_mut() {
                            obj.insert("specflow_active_task_notice".to_string(), notice);
                        }
                    }
                    mcp_tool_ok(out)
                }
                Err(e) => mcp_tool_err(e),
            }
        }
        "notes_write" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("Scratchpad.md")
                .to_string();
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let wreq = WriteNoteRequest {
                project_id,
                path,
                content,
                author_kind: Some("session".into()),
                author_label: Some(sender_label),
                session_id: ctx.agent_id.clone(),
                runtime: None,
                summary: args
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                base_version: args
                    .get("base_version")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
            };
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .write_note_checked(state, &wreq)
                    .await
                    .map_err(crate::notes::NoteWriteError::into_string)
            } else {
                write_note_with_meta(state, &wreq)
            };
            match res {
                Ok(v) => mcp_tool_ok(serde_json::to_value(v).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "notes_check" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("Scratchpad.md")
                .to_string();
            let needle = args
                .get("needle")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let checked = args.get("checked").and_then(|v| v.as_bool()).unwrap_or(true);
            let creq = CheckNoteItemRequest {
                project_id,
                path,
                needle,
                checked,
                author_label: Some(sender_label),
                session_id: ctx.agent_id.clone(),
                runtime: None,
            };
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state.cloud_vault.check_note_item(state, &creq).await
            } else {
                check_note_item(state, &creq)
            };
            match res {
                Ok(v) => mcp_tool_ok(serde_json::to_value(v).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "canvas_define_api_flow" => {
            let raw_path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if raw_path.is_empty() {
                return mcp_tool_err("`path` is required (e.g. 'CheckoutFlow.board.json')");
            }
            let board_path = normalize_board_path(raw_path);
            let existing_content = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .read_note(state, project_id.as_deref(), &board_path)
                    .await
                    .ok()
                    .map(|n| n.content)
            } else {
                read_note(state, project_id.as_deref(), &board_path)
                    .ok()
                    .map(|n| n.content)
            };
            let fallback_title = board_path
                .rsplit('/')
                .next()
                .unwrap_or("API Flow")
                .trim_end_matches(".board.json")
                .trim_end_matches(".BOARD.JSON");
            let upserted = match build_api_flow_board_update(
                existing_content.as_deref(),
                args,
                fallback_title,
            ) {
                Ok(u) => u,
                Err(e) => return mcp_tool_err(e),
            };
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| {
                    Some(format!(
                        "{} API flow '{}' ({} services, {} steps)",
                        if upserted.updated_existing {
                            "Updated"
                        } else {
                            "Defined"
                        },
                        upserted.title,
                        upserted.service_count,
                        upserted.step_count
                    ))
                });
            let wreq = WriteNoteRequest {
                project_id,
                path: board_path.clone(),
                content: upserted.board_json,
                author_kind: Some("session".into()),
                author_label: Some(sender_label),
                session_id: ctx.agent_id.clone(),
                runtime: None,
                summary,
                base_version: args
                    .get("base_version")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
            };
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .write_note_checked(state, &wreq)
                    .await
                    .map_err(crate::notes::NoteWriteError::into_string)
            } else {
                write_note_with_meta(state, &wreq)
            };
            match res {
                Ok(note) => mcp_tool_ok(json!({
                    "path": note.rel_path,
                    "node_id": upserted.node_id,
                    "title": upserted.title,
                    "service_count": upserted.service_count,
                    "step_count": upserted.step_count,
                    "updated_existing": upserted.updated_existing,
                    "version_count": note.version_count,
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "presentation_define" => {
            let raw_path = args
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if raw_path.is_empty() {
                return mcp_tool_err("`path` is required (e.g. 'Q3Roadmap.deck.json')");
            }
            let deck_path = normalize_deck_path(raw_path);
            let existing_content = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .read_note(state, project_id.as_deref(), &deck_path)
                    .await
                    .ok()
                    .map(|n| n.content)
            } else {
                read_note(state, project_id.as_deref(), &deck_path)
                    .ok()
                    .map(|n| n.content)
            };
            let fallback_title = deck_path
                .rsplit('/')
                .next()
                .unwrap_or("Presentation")
                .trim_end_matches(".deck.json")
                .trim_end_matches(".DECK.JSON");
            let upserted = match build_presentation_deck_update(
                existing_content.as_deref(),
                args,
                fallback_title,
            ) {
                Ok(u) => u,
                Err(e) => return mcp_tool_err(e),
            };
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| {
                    Some(format!(
                        "{} {} presentation '{}' ({} slide{})",
                        if upserted.updated_existing {
                            "Updated"
                        } else {
                            "Created"
                        },
                        if upserted.mode == "html" { "HTML" } else { "slide" },
                        upserted.title,
                        upserted.slide_count,
                        if upserted.slide_count == 1 { "" } else { "s" }
                    ))
                });
            let wreq = WriteNoteRequest {
                project_id,
                path: deck_path.clone(),
                content: upserted.deck_json,
                author_kind: Some("session".into()),
                author_label: Some(sender_label),
                session_id: ctx.agent_id.clone(),
                runtime: None,
                summary,
                base_version: args
                    .get("base_version")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
            };
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .write_note_checked(state, &wreq)
                    .await
                    .map_err(crate::notes::NoteWriteError::into_string)
            } else {
                write_note_with_meta(state, &wreq)
            };
            match res {
                Ok(note) => {
                    let has_warnings = !upserted.warnings.is_empty();
                    let mut payload = json!({
                        "path": note.rel_path,
                        "title": upserted.title,
                        "mode": upserted.mode,
                        "theme": upserted.theme,
                        "slide_count": upserted.slide_count,
                        "html_slide_count": upserted.html_slide_count,
                        "updated_existing": upserted.updated_existing,
                        "version_count": note.version_count,
                        "guardrail_status": if has_warnings { "needs_tightening" } else { "ok" },
                        "warnings": upserted.warnings,
                    });
                    if has_warnings {
                        payload["hint"] = json!(
                            "One or more slides triggered 1280x720 layout/density guardrails. Split overcrowded slides into multiple slides (max 5-6 rows/bullets, <=120 words per slide) and call presentation_define with merge_mode='upsert_slides' or 'replace' to tighten them."
                        );
                    }
                    mcp_tool_ok(payload)
                }
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_comment_open" | "specflow_comment_reply" | "specflow_comment_close" => {
            let action = match tool_name {
                "specflow_comment_open" => "open",
                "specflow_comment_reply" => "reply",
                _ => "close",
            };
            let req = crate::specflow::SpecFlowCommentMutationRequest {
                project_id,
                spec_path: args
                    .get("spec_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                action: action.to_string(),
                comment_id: args.get("comment_id").and_then(|v| v.as_str()).map(String::from),
                agent_id: ctx.agent_id.clone(),
                agent_name: Some(sender_label),
                model: None,
                machine: None,
                role: Some("agent".to_string()),
                text: args.get("text").and_then(|v| v.as_str()).map(String::from),
                quote_exact: args.get("quote_exact").and_then(|v| v.as_str()).map(String::from),
                prefix: args.get("prefix").and_then(|v| v.as_str()).map(String::from),
                suffix: args.get("suffix").and_then(|v| v.as_str()).map(String::from),
                line_hint: args
                    .get("line_hint")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize),
                needs_user: args.get("needs_user").and_then(|v| v.as_bool()),
            };
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state.cloud_vault.specflow_mutate_comment(state, &req).await
            } else {
                crate::specflow::mutate_specflow_comment(state, &req)
            };
            match res {
                Ok(card) => mcp_tool_ok(serde_json::to_value(card).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_memory_save" => {
            let req = crate::specflow::SpecFlowMemorySaveRequest {
                project_id,
                domain: args
                    .get("domain")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Core & Backend")
                    .to_string(),
                item: args
                    .get("item")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                files: args.get("files").and_then(|v| v.as_str()).map(String::from),
                spec_path: args.get("spec_path").and_then(|v| v.as_str()).map(String::from),
            };
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state.cloud_vault.specflow_save_memory(state, &req).await
            } else {
                crate::specflow::save_specflow_memory_item(state, &req)
            };
            match res {
                Ok(entry) => mcp_tool_ok(serde_json::to_value(entry).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_context_read" => {
            let spec_path = args
                .get("spec_path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .specflow_read_context(state, project_id.as_deref(), spec_path)
                    .await
            } else {
                crate::specflow::read_specflow_context(state, project_id.as_deref(), spec_path)
            };
            match res {
                Ok(resp) => mcp_tool_ok(serde_json::to_value(resp).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_context_write" => {
            let req = crate::specflow::SpecFlowContextWriteRequest {
                project_id,
                spec_path: args
                    .get("spec_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                content: args
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                mode: args.get("mode").and_then(|v| v.as_str()).map(String::from),
                author_kind: Some("session".into()),
                author_label: Some(sender_label),
                session_id: ctx.agent_id.clone(),
                summary: args.get("summary").and_then(|v| v.as_str()).map(String::from),
                base_version: args
                    .get("base_version")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
            };
            let res = if state.cloud_vault.is_cloud_notes_mode(state) {
                state
                    .cloud_vault
                    .specflow_write_context_checked(state, &req)
                    .await
                    .map_err(crate::notes::NoteWriteError::into_string)
            } else {
                crate::specflow::write_specflow_context(state, &req)
            };
            match res {
                Ok(resp) => mcp_tool_ok(serde_json::to_value(resp).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_task_read" => {
            let scoped_pid = match resolve_specflow_task_pid(ctx, &project_id, is_global_role, &resolve_pid) {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let task_id = args.get("task_id").and_then(|v| v.as_str());
            match crate::specflow_tasks::read_exploration_task(
                state,
                scoped_pid.as_deref(),
                task_id,
            ) {
                Ok(view) => mcp_tool_ok(serde_json::to_value(view).unwrap_or(Value::Null)),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_task_assign" => {
            let resolved_pid = match resolve_specflow_task_pid(ctx, &project_id, is_global_role, &resolve_pid) {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let task_id = args.get("task_id").and_then(|v| v.as_str());
            if let Err(e) = authorize_specflow_task_mutation(
                state,
                ctx,
                is_global_role,
                resolved_pid.as_deref(),
                task_id,
                false,
            ) {
                return mcp_tool_err(e);
            }
            let req = crate::specflow_tasks::SpecFlowTaskAssignRequest {
                project_id: resolved_pid,
                task_id: task_id.map(String::from),
                target: args.get("target").and_then(|v| v.as_str()).map(String::from),
                spawn_name: args
                    .get("spawn_name")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                runtime: args.get("runtime").and_then(|v| v.as_str()).map(String::from),
                role: args.get("role").and_then(|v| v.as_str()).map(String::from),
                prompt: args
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                summary: args.get("summary").and_then(|v| v.as_str()).map(String::from),
                diff_slice: args
                    .get("diff_slice")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                actor: Some(sender_label),
            };
            match crate::specflow_tasks::assign_task_worker(state, &req, ctx.agent_id.as_deref())
                .await
            {
                Ok((task, assignment)) => mcp_tool_ok(json!({
                    "ok": true,
                    "task_id": task.id,
                    "assignment": assignment,
                    "participant_agent_ids": task.participant_agent_ids,
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_task_update" => {
            let scoped_pid = match resolve_specflow_task_pid(ctx, &project_id, is_global_role, &resolve_pid) {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let task_id = args.get("task_id").and_then(|v| v.as_str());
            if let Err(e) = authorize_specflow_task_mutation(
                state,
                ctx,
                is_global_role,
                scoped_pid.as_deref(),
                task_id,
                true,
            ) {
                return mcp_tool_err(e);
            }
            let req = crate::specflow_tasks::SpecFlowTaskUpdateRequest {
                project_id: scoped_pid,
                task_id: task_id.map(String::from),
                summary: args
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                detail: args.get("detail").and_then(|v| v.as_str()).map(String::from),
                actor: Some(sender_label),
            };
            match crate::specflow_tasks::append_task_note(state, &req) {
                Ok(task) => mcp_tool_ok(json!({
                    "ok": true,
                    "task_id": task.id,
                    "status": task.status,
                    "events_count": task.events.len(),
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_task_claim_delta" => {
            let scoped_pid = match resolve_specflow_task_pid(ctx, &project_id, is_global_role, &resolve_pid) {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let task_id = args.get("task_id").and_then(|v| v.as_str());
            if let Err(e) = authorize_specflow_task_mutation(
                state,
                ctx,
                is_global_role,
                scoped_pid.as_deref(),
                task_id,
                false,
            ) {
                return mcp_tool_err(e);
            }
            match crate::specflow_tasks::claim_task_delta(
                state,
                scoped_pid.as_deref(),
                task_id,
                Some(&sender_label),
            ) {
                Ok((task, newly_claimed)) => mcp_tool_ok(json!({
                    "ok": true,
                    "task_id": task.id,
                    "newly_claimed_changes": newly_claimed,
                    "claimed_version": task.claimed_version,
                    "delta_claims_count": task.delta_claims_count,
                    "diff_summary": task.diff_summary,
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "specflow_task_complete" => {
            let resolved_pid = match resolve_specflow_task_pid(ctx, &project_id, is_global_role, &resolve_pid) {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let task_id = args.get("task_id").and_then(|v| v.as_str());
            if let Err(e) = authorize_specflow_task_mutation(
                state,
                ctx,
                is_global_role,
                resolved_pid.as_deref(),
                task_id,
                false,
            ) {
                return mcp_tool_err(e);
            }
            let req = crate::specflow_tasks::SpecFlowTaskCompleteRequest {
                project_id: resolved_pid,
                task_id: task_id.map(String::from),
                outcome: args.get("outcome").and_then(|v| v.as_str()).map(String::from),
                summary: args
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                actor: Some(sender_label),
                notify_user: args.get("notify_user").and_then(|v| v.as_bool()),
            };
            match crate::specflow_tasks::complete_exploration_task(state, &req, true).await {
                Ok((completed, next_task)) => mcp_tool_ok(json!({
                    "ok": true,
                    "completed_task": {
                        "id": completed.id,
                        "spec_path": completed.spec_path,
                        "status": completed.status,
                        "outcome": completed.outcome,
                        "claimed_version": completed.claimed_version,
                    },
                    "next_promoted_task": next_task.map(|nt| json!({
                        "id": nt.id,
                        "spec_path": nt.spec_path,
                        "status": nt.status,
                    })),
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "project_list" => match state.store.list_projects() {
            Ok(projects) => {
                // Security (APP-R7-H2): scope project_list for non-global callers to their
                // bound `ctx.project_id` (or empty list if unbound).
                let bound_pid = ctx
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let summary: Vec<Value> = projects
                    .into_iter()
                    .filter(|p| {
                        if is_global_role {
                            true
                        } else {
                            bound_pid.is_some_and(|bp| p.id == bp)
                        }
                    })
                    .map(|p| {
                        json!({
                            "id": p.id,
                            "name": p.name,
                            "description": p.description,
                            "category": p.category,
                            "workspace_seed": p.workspace_seed,
                            "resources": p.resources.iter().map(|r| json!({
                                "id": r.id,
                                "kind": r.kind,
                                "label": r.label,
                                "target": r.target,
                            })).collect::<Vec<_>>(),
                            "created_at": p.created_at,
                        })
                    })
                    .collect();
                mcp_tool_ok(json!({ "ok": true, "projects": summary }))
            }
            Err(e) => mcp_tool_err(format!("failed to list projects: {e}")),
        },
        "project_create" => {
            // Security (APP-R7-H2): restrict project_create to global_orchestrator/admin roles
            // or callers with an explicit approved operator grant.
            if !is_global_role
                && !has_approved_operator_grant(
                    state,
                    ctx.agent_id.as_deref(),
                    "project_create",
                    None,
                )
            {
                return mcp_tool_err(
                    "forbidden: project_create requires global_orchestrator/admin role or explicit operator approval (use request_access with resource_kind='project_create')",
                );
            }
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                return mcp_tool_err("name is required");
            }
            let description = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let category = args
                .get("category")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("sandbox")
                .to_string();
            let remote_url = args
                .get("remote_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let repo_name = args
                .get("repo_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let raw_mode = args
                .get("git_mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());

            let git_mode = match raw_mode.as_deref() {
                Some("clone") => Some(metrodeck_protocol::ProjectGitMode::Clone),
                Some("create_remote") => Some(metrodeck_protocol::ProjectGitMode::CreateRemote),
                Some("init_local") => Some(metrodeck_protocol::ProjectGitMode::InitLocal),
                Some("none") => None,
                Some(other) => {
                    return mcp_tool_err(format!(
                        "invalid git_mode '{other}'; expected 'clone', 'create_remote', 'init_local', or 'none'"
                    ))
                }
                None => {
                    if remote_url.is_some() {
                        Some(metrodeck_protocol::ProjectGitMode::Clone)
                    } else if repo_name.is_some() {
                        Some(metrodeck_protocol::ProjectGitMode::CreateRemote)
                    } else {
                        None
                    }
                }
            };

            let mut req_integration_id = args
                .get("integration_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            // Security (APP-R7-H2): even with an approved project_create grant, non-global callers
            // may only link/use Git integrations explicitly allowed on their bound project.
            if !is_global_role
                && matches!(
                    git_mode,
                    Some(
                        metrodeck_protocol::ProjectGitMode::Clone
                            | metrodeck_protocol::ProjectGitMode::CreateRemote
                    )
                )
            {
                let Some(bound_pid) = ctx
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return mcp_tool_err(
                        "forbidden: non-global project_create with remote Git integration requires a project-bound Git integration",
                    );
                };
                let (primary_int, allowed_ints) =
                    project_allowed_git_integration_ids(state, bound_pid);
                if let Some(ref req_int) = req_integration_id {
                    if !allowed_ints.contains(req_int) {
                        return mcp_tool_err(format!(
                            "forbidden: Git integration '{req_int}' is not bound to project '{bound_pid}'"
                        ));
                    }
                } else if let Some(prim) = primary_int.or_else(|| allowed_ints.iter().next().cloned())
                {
                    req_integration_id = Some(prim);
                } else {
                    return mcp_tool_err(format!(
                        "forbidden: project '{bound_pid}' has no authorized Git integrations for remote project creation"
                    ));
                }
            }

            let git = git_mode.map(|mode| metrodeck_protocol::ProjectGitSetup {
                mode,
                integration_id: req_integration_id,
                remote_url,
                additional_remote_urls: Vec::new(),
                repo_name,
                namespace: args
                    .get("namespace")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                private: args.get("private").and_then(|v| v.as_bool()).unwrap_or(true),
                default_branch: args
                    .get("default_branch")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                local_path: None,
                create_readme: false,
                push_initial_commit: false,
            });

            let create_req = metrodeck_protocol::CreateProjectRequest {
                name,
                description,
                category,
                workspace_seed: None,
                default_host_id: None,
                allowed_capabilities: Vec::new(),
                resources: Vec::new(),
                metadata: std::collections::BTreeMap::new(),
                git,
            };

            match crate::engine::create_project(state, create_req).await {
                Ok((project, seq)) => {
                    let mut seeded_notes: Vec<String> = Vec::new();
                    if let Some(items) = args.get("initial_notes").and_then(|v| v.as_array()) {
                        for item in items.iter().take(20) {
                            let npath = item
                                .get("path")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .unwrap_or("");
                            let ncontent =
                                item.get("content").and_then(|v| v.as_str()).unwrap_or("");
                            if npath.is_empty() {
                                continue;
                            }
                            let wreq = WriteNoteRequest {
                                project_id: Some(project.id.clone()),
                                path: npath.to_string(),
                                content: ncontent.to_string(),
                                author_kind: Some("session".into()),
                                author_label: Some(sender_label.clone()),
                                session_id: ctx.agent_id.clone(),
                                runtime: None,
                                summary: Some("Seeded via project_create".into()),
                                base_version: None,
                            };
                            if let Ok(written) = write_note_with_meta(state, &wreq) {
                                seeded_notes.push(written.rel_path);
                            }
                        }
                    }
                    mcp_tool_ok(json!({
                        "ok": true,
                        "project": project,
                        "seeded_notes": seeded_notes,
                        "seq": seq,
                    }))
                }
                Err(e) => mcp_tool_err(format!("failed to create project: {e}")),
            }
        }
        "submit_code_review" => {
            let req = crate::code_review::SubmitCodeReviewRequest {
                project_id: resolve_pid().ok(),
                agent_id: ctx.agent_id.clone(),
                agent_name: ctx.agent_name.clone(),
                title: args.get("title").and_then(|v| v.as_str()).map(String::from),
                summary: args.get("summary").and_then(|v| v.as_str()).map(String::from),
                branch_name: args
                    .get("branch_name")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                base_branch: args
                    .get("base_branch")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                commit_message: args
                    .get("commit_message")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                repo_subpath: args
                    .get("repo_subpath")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                action: args.get("action").and_then(|v| v.as_str()).map(String::from),
            };
            match crate::code_review::submit_code_review(state, req).await {
                Ok((item, _seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": item.id,
                    "status": item.status,
                    "title": item.title,
                    "branch": item.preview.get("branch").cloned().unwrap_or(Value::Null),
                    "base_branch": item.preview.get("base_branch").cloned().unwrap_or(Value::Null),
                    "files_changed": item.preview.get("files_changed").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
                    "total_insertions": item.preview.get("total_insertions").cloned().unwrap_or(json!(0)),
                    "total_deletions": item.preview.get("total_deletions").cloned().unwrap_or(json!(0)),
                    "approval_url": item.preview.get("approval_url").cloned().unwrap_or(Value::Null),
                    "review_url": item.preview.get("review_url").cloned().unwrap_or(Value::Null),
                    "message": "Submitted for operator review. Wait for approval or review feedback.",
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "get_review_status" => {
            if let Some(aid) = args
                .get("approval_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                match state.store.get_approval(aid) {
                    Ok(item) => {
                        if !is_global_role {
                            if let Some(bound_pid) = ctx.project_id.as_deref() {
                                if item.project_id.as_deref() != Some(bound_pid) {
                                    return mcp_tool_err(format!(
                                        "cross-project access denied: approval '{aid}' does not belong to project '{bound_pid}'"
                                    ));
                                }
                            }
                        }
                        mcp_tool_ok(json!({
                        "ok": true,
                        "review": {
                            "approval_id": item.id,
                            "title": item.title,
                            "status": item.status,
                            "branch": item.preview.get("branch").cloned().unwrap_or(Value::Null),
                            "base_branch": item.preview.get("base_branch").cloned().unwrap_or(Value::Null),
                            "decision_note": item.decision_note,
                            "decided_by": item.decided_by,
                            "execution_result": item.execution_result,
                            "approval_url": item.preview.get("approval_url").cloned().unwrap_or(Value::Null),
                            "review_url": item.preview.get("review_url").cloned().unwrap_or(Value::Null),
                            "updated_at": item.updated_at,
                        }
                    }))
                    }
                    Err(e) => mcp_tool_err(format!("approval '{aid}' not found: {e}")),
                }
            } else {
                let target_pid = resolve_pid().ok();
                let items = state.store.list_approvals(false).unwrap_or_default();
                let reviews: Vec<Value> = items
                    .into_iter()
                    .filter(|i| i.kind == metrodeck_protocol::ApprovalKind::CodeReview)
                    .filter(|i| {
                        target_pid.as_deref().is_none()
                            || i.project_id.as_deref() == target_pid.as_deref()
                    })
                    .take(15)
                    .map(|item| {
                        json!({
                            "approval_id": item.id,
                            "title": item.title,
                            "status": item.status,
                            "requester_entity_id": item.requester_entity_id,
                            "branch": item.preview.get("branch").cloned().unwrap_or(Value::Null),
                            "base_branch": item.preview.get("base_branch").cloned().unwrap_or(Value::Null),
                            "decision_note": item.decision_note,
                            "execution_result": item.execution_result,
                            "approval_url": item.preview.get("approval_url").cloned().unwrap_or(Value::Null),
                            "review_url": item.preview.get("review_url").cloned().unwrap_or(Value::Null),
                            "updated_at": item.updated_at,
                        })
                    })
                    .collect();
                mcp_tool_ok(json!({
                    "ok": true,
                    "project_id": target_pid,
                    "reviews": reviews,
                }))
            }
        }
        "git_list_resources" => {
            let pid = match resolve_pid() {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let include_all = args
                .get("include_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match crate::git::project_list_git_resources(state, &pid, include_all) {
                Ok(val) => mcp_tool_ok(val),
                Err(e) => mcp_tool_err(e),
            }
        }
        "git_link_resource" => {
            let pid = match resolve_pid() {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let mut req: crate::git::LinkGitResourceRequest =
                match serde_json::from_value(args.clone()) {
                    Ok(r) => r,
                    Err(e) => return mcp_tool_err(format!("invalid git_link_resource args: {e}")),
                };
            if !is_global_role {
                let (primary_int, allowed_ints) = project_allowed_git_integration_ids(state, &pid);
                if !allowed_ints.is_empty() {
                    if let Some(ref req_int) = req
                        .integration_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !allowed_ints.contains(*req_int) {
                            return mcp_tool_err(format!(
                                "forbidden: Git integration '{req_int}' is not bound to project '{pid}'"
                            ));
                        }
                    } else if req.integration_id.is_none() {
                        req.integration_id = primary_int;
                    }
                }
            }
            match crate::git::project_link_git_resource(state, &pid, req).await {
                Ok((project, resource, op, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "project_id": project.id,
                    "resource": resource,
                    "operation": op,
                    "seq": seq,
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "git_add_repo" => {
            let pid = match resolve_pid() {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let mut req: crate::git::AddGitRepoRequest = match serde_json::from_value(args.clone())
            {
                Ok(r) => r,
                Err(e) => return mcp_tool_err(format!("invalid git_add_repo args: {e}")),
            };
            if !is_global_role {
                let (primary_int, allowed_ints) = project_allowed_git_integration_ids(state, &pid);
                if !allowed_ints.is_empty() {
                    if let Some(ref req_int) = req
                        .integration_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !allowed_ints.contains(*req_int) {
                            return mcp_tool_err(format!(
                                "forbidden: Git integration '{req_int}' is not bound to project '{pid}'"
                            ));
                        }
                    } else if req.integration_id.is_none() {
                        req.integration_id = primary_int;
                    }
                }
            }
            match crate::git::project_add_git_repo(state, &pid, req).await {
                Ok((project, resource, op, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "project_id": project.id,
                    "resource": resource,
                    "operation": op,
                    "seq": seq,
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "git_unlink_resource" => {
            let pid = match resolve_pid() {
                Ok(p) => p,
                Err(e) => return mcp_tool_err(e),
            };
            let needle = args
                .get("resource_id")
                .or_else(|| args.get("target"))
                .or_else(|| args.get("url"))
                .or_else(|| args.get("label"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match crate::git::project_unlink_git_resource(state, &pid, needle) {
                Ok((project, removed_id, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "project_id": project.id,
                    "removed_resource_id": removed_id,
                    "seq": seq,
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "git_list_remote_repos" => {
            let mut int_id = args
                .get("integration_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let mut filter_allowed: Option<std::collections::HashSet<String>> = None;
            if !is_global_role {
                if let Ok(pid) = resolve_pid() {
                    let (primary_int, allowed_ints) =
                        project_allowed_git_integration_ids(state, &pid);
                    if !allowed_ints.is_empty() {
                        if let Some(ref req_int) = int_id {
                            if !allowed_ints.contains(req_int) {
                                return mcp_tool_err(format!(
                                    "forbidden: Git integration '{req_int}' is not bound to project '{pid}'"
                                ));
                            }
                        } else if allowed_ints.len() == 1 {
                            int_id = primary_int.or_else(|| allowed_ints.iter().next().cloned());
                        } else {
                            filter_allowed = Some(allowed_ints);
                        }
                    }
                }
            }
            match crate::git::list_connected_remote_repos(state, int_id.as_deref()).await {
                Ok(mut val) => {
                    if let Some(allowed) = filter_allowed {
                        if let Some(arr) = val.get_mut("repos").and_then(|v| v.as_array_mut()) {
                            arr.retain(|r| {
                                r.get("integration_id")
                                    .and_then(|v| v.as_str())
                                    .is_some_and(|id| allowed.contains(id))
                            });
                        }
                        if let Some(arr) = val.get_mut("accounts").and_then(|v| v.as_array_mut()) {
                            arr.retain(|a| {
                                a.get("integration_id")
                                    .or_else(|| a.get("id"))
                                    .and_then(|v| v.as_str())
                                    .is_some_and(|id| allowed.contains(id))
                            });
                        }
                    }
                    mcp_tool_ok(val)
                }
                Err(e) => mcp_tool_err(e),
            }
        }
        "notify_user" => {
            let raw_title = args
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let title: String = raw_title
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
                .trim()
                .chars()
                .take(140)
                .collect();
            let raw_message = args
                .get("message")
                .or_else(|| args.get("body"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let message: String = raw_message
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .collect::<String>()
                .trim()
                .chars()
                .take(800)
                .collect();
            if title.is_empty() {
                return mcp_tool_err("title is required");
            }
            if message.is_empty() {
                return mcp_tool_err("message is required");
            }
            let level = match args
                .get("level")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("done") | Some("success") | Some("complete") | Some("completed") => "done",
                Some("attention") | Some("action") | Some("urgent") => "attention",
                Some("warning") | Some("warn") => "warning",
                Some("error") | Some("failed") | Some("failure") => "error",
                _ => "info",
            };
            let priority = match level {
                "attention" | "error" => "urgent",
                "warning" => "high",
                _ => "normal",
            };
            // Security (APP-R7-M4): agent notifications MUST route to `agent_notifications`
            // and never spoof the privileged `approvals` channel.
            let channel = "agent_notifications";
            let play_sound = args
                .get("play_sound")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let live_sender = ctx
                .agent_id
                .as_deref()
                .and_then(|id| state.store.get_agent_session(id).ok());
            let live_sender_name = live_sender
                .as_ref()
                .map(|s| s.name.clone())
                .unwrap_or_else(|| sender_label.clone());
            let resolved_pid = resolve_pid()
                .ok()
                .or_else(|| live_sender.as_ref().and_then(|s| s.project_id.clone()))
                .or_else(|| project_id.clone());

            // Security (APP-R7-M4): per-session & per-project rate limiting on notify_user.
            let rl_session = ctx
                .agent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("anon");
            let rl_project = resolved_pid.as_deref().unwrap_or("global");
            if let Err(msg) = check_notify_user_rate_limit(rl_session, rl_project) {
                return mcp_tool_err(msg);
            }

            let notif_id = format!("notif_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
            let notif = metrodeck_protocol::NotificationRecord {
                id: notif_id,
                channel: channel.into(),
                title: title.clone(),
                body: message.clone(),
                priority: priority.into(),
                approval_id: None,
                data: json!({
                    "source": "mcp_notify_user",
                    "level": level,
                    "play_sound": play_sound,
                    "agent_id": ctx.agent_id,
                    "sender_label": live_sender_name,
                    "project_id": resolved_pid,
                }),
                delivered: false,
                created_at: chrono::Utc::now(),
            };
            match state.store.enqueue_notification(notif) {
                Ok((saved, seq)) => {
                    if let Some(webhook_url) = state
                        .config
                        .push_webhook_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                    {
                        // Security (APP-R7-M4): validate webhook URL against SSRF, reuse shared
                        // hardened client (Policy::none + SsrfBlockingResolver + 5s timeout),
                        // and bound concurrent webhook deliveries via semaphore.
                        match crate::extensions::validate_outbound_remote_http_url(&webhook_url, &[]) {
                            Ok(_) => match notify_webhook_http_client() {
                                Ok(client) => {
                                    if let Ok(permit) =
                                        notify_webhook_semaphore().clone().try_acquire_owned()
                                    {
                                        let t: String = saved
                                            .title
                                            .chars()
                                            .filter(|c| !c.is_control())
                                            .collect();
                                        let b = saved.body.clone();
                                        let p: String = saved
                                            .priority
                                            .chars()
                                            .filter(|c| !c.is_control())
                                            .collect();
                                        let client = client.clone();
                                        tokio::spawn(async move {
                                            let _permit = permit;
                                            let _ = client
                                                .post(&webhook_url)
                                                .header("Title", t)
                                                .header("Priority", p)
                                                .body(b)
                                                .send()
                                                .await;
                                        });
                                    } else {
                                        tracing::warn!(
                                            "dropping notify_user webhook delivery: max concurrent webhook limit reached"
                                        );
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "notify_user webhook client unavailable");
                                }
                            },
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    "blocked notify_user push_webhook_url by SSRF guard"
                                );
                            }
                        }
                    }
                    mcp_tool_ok(json!({
                        "ok": true,
                        "notification_id": saved.id,
                        "seq": seq,
                        "level": level,
                        "priority": saved.priority,
                        "play_sound": play_sound,
                        "delivered_via": ["sse_clients", "notification_log"],
                    }))
                }
                Err(e) => mcp_tool_err(format!("failed to enqueue user notification: {e}")),
            }
        }
        "ask_user" => {
            let question = args
                .get("question")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if question.is_empty() {
                return mcp_tool_err("question is required");
            }
            let raw_options: Vec<String> = args
                .get("options")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let options = normalize_question_options(raw_options);
            let context = args
                .get("context")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let allow_free_text = args
                .get("allow_free_text")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let multi_select = args
                .get("multi_select")
                .or_else(|| args.get("is_multi_select"))
                .or_else(|| args.get("allow_multiple"))
                .and_then(|v| v.as_bool())
                .or_else(|| {
                    args.get("response_type")
                        .and_then(|v| v.as_str())
                        .map(|s| {
                            matches!(
                                s.trim().to_ascii_lowercase().as_str(),
                                "multi" | "multi_select" | "multiple" | "checkbox"
                            )
                        })
                })
                .unwrap_or(false);
            let agent_id = ctx
                .agent_id
                .clone()
                .unwrap_or_else(|| "unknown-agent".into());
            let now = chrono::Utc::now();
            let title: String = question.chars().take(96).collect();
            let item = metrodeck_protocol::ApprovalItem {
                id: format!("apr_q_{}", &crate::short_id::random_hex(12)),
                kind: metrodeck_protocol::ApprovalKind::UserQuestion,
                title,
                summary: context.clone().unwrap_or_else(|| question.to_string()),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: ctx.agent_id.clone(),
                project_id: project_id.clone(),
                target: Some(agent_id.clone()),
                preview: json!({
                    "question": question,
                    "options": options,
                    "context": context,
                    "allow_free_text": allow_free_text,
                    "multi_select": multi_select,
                    "requester_name": sender_label,
                }),
                on_approve_action: Some(metrodeck_protocol::ApprovalContinuation::AnswerUserQuestion {
                    agent_id,
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: None,
            };
            match state.store.create_approval(item) {
                Ok((saved, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": saved.id,
                    "status": "pending",
                    "seq": seq,
                    "note": "User will answer in MetroDeck chat/inbox; wait or poll get_approval_status",
                })),
                Err(e) => mcp_tool_err(format!("failed to create user question approval: {e}")),
            }
        }
        "get_approval_status" => {
            let aid = args
                .get("approval_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if aid.is_empty() {
                return mcp_tool_err("approval_id is required");
            }
            match state.store.get_approval(aid) {
                Ok(item) => {
                    if !is_global_role {
                        if let Some(bound_pid) = ctx.project_id.as_deref() {
                            if item.project_id.as_deref() != Some(bound_pid) {
                                return mcp_tool_err(format!(
                                    "cross-project access denied: approval '{aid}' does not belong to project '{bound_pid}'"
                                ));
                            }
                        }
                    }
                    mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": item.id,
                    "kind": item.kind,
                    "status": item.status,
                    "title": item.title,
                    "decision_note": item.decision_note,
                    "decided_by": item.decided_by,
                    "execution_result": item.execution_result,
                    "updated_at": item.updated_at,
                }))
                }
                Err(e) => mcp_tool_err(format!("approval '{aid}' not found: {e}")),
            }
        }
        "git_signing_status" | "git_signing_enable" | "git_signing_rotate"
        | "git_signing_disable" => {
            // Security (APP-R7-H1): non-global callers are strictly scoped to their bound
            // project's Git integrations, and key mutation tools additionally require
            // global_orchestrator/admin role or explicit operator approval.
            let bound_pid = ctx
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let explicit_int = args
                .get("integration_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            let integration_id = if !is_global_role {
                let Some(pid) = bound_pid else {
                    return mcp_tool_err(format!(
                        "forbidden: {tool_name} requires a project-bound session or global_orchestrator/admin role"
                    ));
                };
                let (primary_int, allowed_ints) = project_allowed_git_integration_ids(state, pid);
                let chosen = match explicit_int {
                    Some(id) => id,
                    None => match primary_int {
                        Some(id) => id,
                        None => {
                            return mcp_tool_err(
                                "integration_id is required (this project has no active Git account — see git_list_accounts)",
                            )
                        }
                    },
                };
                if !allowed_ints.contains(&chosen) {
                    return mcp_tool_err(format!(
                        "forbidden: Git integration '{chosen}' is not bound to project '{pid}'"
                    ));
                }
                if tool_name != "git_signing_status"
                    && !has_approved_operator_grant(
                        state,
                        ctx.agent_id.as_deref(),
                        "git_signing",
                        Some(&chosen),
                    )
                {
                    return mcp_tool_err(format!(
                        "forbidden: {tool_name} requires global_orchestrator/admin role or explicit operator approval (use request_access with resource_kind='git_signing', target='{chosen}')"
                    ));
                }
                chosen
            } else {
                match explicit_int {
                    Some(id) => id,
                    None => {
                        let from_project = resolve_pid()
                            .ok()
                            .and_then(|id| state.store.get_project(&id).ok())
                            .and_then(|p| p.metadata.get("git_integration_id").cloned());
                        match from_project {
                            Some(id) => id,
                            None => {
                                return mcp_tool_err(
                                    "integration_id is required (this project has no active Git account — see git_list_accounts)",
                                )
                            }
                        }
                    }
                }
            };

            let result = match tool_name {
                "git_signing_status" => {
                    crate::git_signing::status(state, &integration_id).await
                }
                "git_signing_enable" => {
                    crate::git_signing::enable(state, &integration_id, false).await
                }
                "git_signing_rotate" => {
                    crate::git_signing::enable(state, &integration_id, true).await
                }
                _ => crate::git_signing::disable(state, &integration_id).await,
            };
            match result {
                Ok(status) => mcp_tool_ok(json!({ "ok": true, "signing": status })),
                Err(e) => mcp_tool_err(&e),
            }
        }
        "git_list_accounts" => {
            // Security (APP-R7-H1): non-global callers may only view Git accounts explicitly
            // bound to their own project (empty list if unbound or no Git account bound).
            let pid = if is_global_role {
                resolve_pid().ok()
            } else {
                ctx.project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            };
            let (active_integration_id, allowed_filter) = if is_global_role {
                let active = pid
                    .as_deref()
                    .and_then(|id| state.store.get_project(id).ok())
                    .and_then(|p| p.metadata.get("git_integration_id").cloned());
                (active, None)
            } else if let Some(ref bound_pid) = pid {
                let (primary, allowed) = project_allowed_git_integration_ids(state, bound_pid);
                (primary, Some(allowed))
            } else {
                (None, Some(std::collections::HashSet::new()))
            };
            let all = state
                .store
                .list_provider_integrations()
                .unwrap_or_default();
            let accounts: Vec<Value> = all
                .into_iter()
                .filter(|i| i.provider.is_git_provider())
                .filter(|i| match allowed_filter {
                    Some(ref allowed) => allowed.contains(&i.id),
                    None => true,
                })
                .map(|i| {
                    let is_active = active_integration_id.as_deref() == Some(i.id.as_str());
                    json!({
                        "id": i.id,
                        "name": i.name,
                        "provider": i.provider.as_str(),
                        "status": i.status,
                        "account_label": i.account_label,
                        "hostname": crate::integrations::integration_hostname(&i),
                        "is_default": i.is_default,
                        "git_user_name": i.metadata.get("git_user_name"),
                        "git_user_email": i.metadata.get("git_user_email"),
                        "active_on_project": is_active,
                    })
                })
                .collect();
            mcp_tool_ok(json!({
                "ok": true,
                "project_id": pid,
                "active_integration_id": active_integration_id,
                "accounts": accounts,
            }))
        }
        "git_switch_account" => {
            let integration_id = args
                .get("integration_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if integration_id.is_empty() {
                return mcp_tool_err("integration_id is required");
            }
            let scope = args
                .get("scope")
                .and_then(|v| v.as_str())
                .unwrap_or("project");
            if scope.trim().eq_ignore_ascii_case("default") && !is_global_role {
                return mcp_tool_err(
                    "forbidden: only admin or global_orchestrator sessions may change the global default Git account (scope='default')",
                );
            }
            let resource_id = args.get("resource_id").and_then(|v| v.as_str());
            let pid = resolve_pid().ok();
            match crate::git::switch_project_git_account(
                state,
                pid.as_deref(),
                integration_id,
                scope,
                resource_id,
            )
            .await
            {
                Ok(val) => mcp_tool_ok(val),
                Err(e) => mcp_tool_err(e),
            }
        }
        "submit_suggestion" => {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() || summary.is_empty() {
                return mcp_tool_err("title and summary are required");
            }
            let pid = resolve_pid().ok();
            let repo_url = args
                .get("repo_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| {
                    pid.as_deref()
                        .and_then(|id| state.store.get_project(id).ok())
                        .and_then(|p| crate::git::extract_project_remote_url(&p))
                });
            let branch_name = args
                .get("branch_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let file_path = args
                .get("file_path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let patch_or_script = args
                .get("patch_or_script")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(String::from);
            let category = args
                .get("category")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            let now = chrono::Utc::now();
            let item = metrodeck_protocol::ApprovalItem {
                id: format!("apr_sug_{}", &crate::short_id::random_hex(12)),
                kind: metrodeck_protocol::ApprovalKind::Suggestion,
                title: title.to_string(),
                summary: summary.to_string(),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: ctx.agent_id.clone(),
                project_id: pid.clone(),
                target: repo_url.clone().or_else(|| file_path.clone()),
                preview: json!({
                    "title": title,
                    "summary": summary,
                    "repo_url": repo_url,
                    "branch_name": branch_name,
                    "file_path": file_path,
                    "patch_or_script": patch_or_script,
                    "category": category,
                    "requester_name": sender_label,
                }),
                on_approve_action: Some(metrodeck_protocol::ApprovalContinuation::CreateSuggestionPr {
                    project_id: pid,
                    repo_url,
                    title: title.to_string(),
                    body: summary.to_string(),
                    branch_name,
                    file_path,
                    patch_or_script,
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: None,
            };
            match state.store.create_approval(item) {
                Ok((saved, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": saved.id,
                    "status": "pending",
                    "seq": seq,
                    "note": "Suggestion submitted to MetroDeck Suggestion Box; 1-click approval will create a PR.",
                })),
                Err(e) => mcp_tool_err(format!("failed to create suggestion approval: {e}")),
            }
        }
        "request_access" => {
            let resource_kind = args
                .get("resource_kind")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let target = args
                .get("target")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if !matches!(resource_kind, "tool" | "lock_ai" | "secret" | "station" | "mcp") {
                return mcp_tool_err(
                    "resource_kind must be one of: 'tool', 'lock_ai', 'secret', 'station', 'mcp'",
                );
            }
            if target.is_empty() || reason.is_empty() {
                return mcp_tool_err("target and reason are required");
            }
            // Security (SRV-R4-H3): Reject wildcard targets (`*`, `**`, `.*`) and `compute.*`
            // via generic `request_access` (Operator Fleet requests MUST go through `operator_fleet_request_access`).
            let target_lower = target.to_ascii_lowercase();
            if target == "*"
                || target == "**"
                || target.starts_with('*')
                || target.ends_with(".*")
                || target_lower == "compute"
                || target_lower.starts_with("compute.")
            {
                return mcp_tool_err(
                    "wildcard or compute.* targets are forbidden in request_access; use operator_fleet_request_access for MetroDeck Operator Fleet access",
                );
            }
            let matched_mcp = if resource_kind == "mcp" {
                crate::mcp_integrations::find_mcp_integration(state, target)
            } else {
                None
            };
            let effective_target = matched_mcp
                .as_ref()
                .map(|m| m.id.clone())
                .unwrap_or_else(|| target.to_string());
            let title = if let Some(ref m) = matched_mcp {
                format!("MCP access request: {}", m.name)
            } else {
                format!("Access request ({resource_kind}): {target}")
            };
            let runtime = args
                .get("runtime")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            const MAX_GENERIC_ACCESS_TTL_SECS: u64 = 86_400;
            let ttl_seconds = args
                .get("ttl_seconds")
                .and_then(|v| v.as_u64())
                .map(|s| s.clamp(1, MAX_GENERIC_ACCESS_TTL_SECS));
            let pid = resolve_pid().ok();
            let scope = pid
                .as_ref()
                .map(|p| format!("project:{p}"))
                .or_else(|| Some("global".into()));
            // Deduplicate: if an identical Pending AccessRequest already exists for this session
            // and `(resource_kind, effective_target)`, return it instead of spamming Inbox.
            if let Ok(pending_list) = state.store.list_approvals(true) {
                if let Some(existing) = pending_list.into_iter().find(|a| {
                    a.kind == metrodeck_protocol::ApprovalKind::AccessRequest
                        && a.status == metrodeck_protocol::ApprovalStatus::Pending
                        && a.requester_entity_id == ctx.agent_id
                        && a.target.as_deref() == Some(effective_target.as_str())
                        && a.preview.get("resource_kind").and_then(|v| v.as_str())
                            == Some(resource_kind)
                }) {
                    return mcp_tool_ok(json!({
                        "ok": true,
                        "approval_id": existing.id,
                        "status": "pending",
                        "deduplicated": true,
                        "note": "An identical pending access request already exists in operator Inbox; poll get_approval_status to check approval.",
                    }));
                }
            }
            let now = chrono::Utc::now();
            let item = metrodeck_protocol::ApprovalItem {
                id: format!("apr_acc_{}", &crate::short_id::random_hex(12)),
                kind: metrodeck_protocol::ApprovalKind::AccessRequest,
                title,
                summary: reason.to_string(),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: ctx.agent_id.clone(),
                project_id: pid,
                target: Some(effective_target.clone()),
                preview: json!({
                    "resource_kind": resource_kind,
                    "target": effective_target,
                    "mcp_name": matched_mcp.as_ref().map(|m| m.name.as_str()),
                    "mcp_server_key": matched_mcp.as_ref().map(|m| m.server_key.as_str()),
                    "mcp_transport": matched_mcp.as_ref().map(|m| m.transport.as_str()),
                    "reason": reason,
                    "runtime": runtime,
                    "ttl_seconds": ttl_seconds,
                    "scope": scope,
                    "requester_name": sender_label,
                }),
                on_approve_action: Some(metrodeck_protocol::ApprovalContinuation::GrantResourceAccess {
                    resource_kind: resource_kind.to_string(),
                    target: effective_target,
                    scope,
                    runtime,
                    ttl_seconds,
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: ttl_seconds
                    .map(|s| now + chrono::Duration::seconds(s as i64)),
            };
            match state.store.create_approval(item) {
                Ok((saved, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": saved.id,
                    "status": "pending",
                    "seq": seq,
                    "note": "Access request sent to operator Inbox; poll get_approval_status to check approval.",
                })),
                Err(e) => mcp_tool_err(format!("failed to create access request approval: {e}")),
            }
        }
        "list_mcps" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let current_spec = ctx
                .agent_id
                .as_deref()
                .and_then(|aid| state.store.get_agent_session(aid).ok());
            let mcps: Vec<Value> = crate::mcp_integrations::list_mcp_integrations(state)
                .into_iter()
                .filter(|m| {
                    if q.is_empty() {
                        return true;
                    }
                    m.id.to_ascii_lowercase().contains(&q)
                        || m.name.to_ascii_lowercase().contains(&q)
                        || m.server_key.to_ascii_lowercase().contains(&q)
                        || m.description.to_ascii_lowercase().contains(&q)
                })
                .map(|m| {
                    let has_access = current_spec
                        .as_ref()
                        .map(|s| crate::mcp_integrations::agent_has_mcp_access_with_state(state, &m, s))
                        .unwrap_or(false);
                    json!({
                        "id": m.id,
                        "name": m.name,
                        "server_key": m.server_key,
                        "description": m.description,
                        "transport": m.transport.as_str(),
                        "access_policy": m.access_policy.as_str(),
                        "enabled": m.enabled,
                        "has_access": has_access,
                    })
                })
                .collect();
            mcp_tool_ok(json!({
                "ok": true,
                "count": mcps.len(),
                "mcps": mcps,
            }))
        }
        "request_mcp_access" => {
            let target = args
                .get("target")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if target.is_empty() || reason.is_empty() {
                return mcp_tool_err("target and reason are required");
            }
            let Some(mcp) = crate::mcp_integrations::find_mcp_integration(state, target) else {
                return mcp_tool_err(format!(
                    "MCP server '{target}' not found. Call list_mcps to see available MCP integrations."
                ));
            };
            if let Some(ref aid) = ctx.agent_id {
                if let Ok(spec) = state.store.get_agent_session(aid) {
                    if crate::mcp_integrations::agent_has_mcp_access_with_state(state, &mcp, &spec)
                    {
                        return mcp_tool_ok(json!({
                            "ok": true,
                            "already_granted": true,
                            "mcp_id": mcp.id,
                            "name": mcp.name,
                            "server_key": mcp.server_key,
                            "note": "This session already has access to this MCP server.",
                        }));
                    }
                }
            }
            const MAX_MCP_ACCESS_TTL_SECS: u64 = 86_400;
            let ttl_seconds = args
                .get("ttl_seconds")
                .and_then(|v| v.as_u64())
                .map(|s| s.clamp(1, MAX_MCP_ACCESS_TTL_SECS));
            let pid = resolve_pid().ok();
            let scope = pid
                .as_ref()
                .map(|p| format!("project:{p}"))
                .or_else(|| Some("global".into()));
            // Deduplicate pending MCP access requests for the same `(session, mcp.id)`.
            if let Ok(pending_list) = state.store.list_approvals(true) {
                if let Some(existing) = pending_list.into_iter().find(|a| {
                    a.kind == metrodeck_protocol::ApprovalKind::AccessRequest
                        && a.status == metrodeck_protocol::ApprovalStatus::Pending
                        && a.requester_entity_id == ctx.agent_id
                        && a.target.as_deref() == Some(mcp.id.as_str())
                        && a.preview.get("resource_kind").and_then(|v| v.as_str()) == Some("mcp")
                }) {
                    return mcp_tool_ok(json!({
                        "ok": true,
                        "approval_id": existing.id,
                        "status": "pending",
                        "deduplicated": true,
                        "note": "An identical pending MCP access request already exists in operator Inbox; poll get_approval_status to check approval.",
                    }));
                }
            }
            let now = chrono::Utc::now();
            let item = metrodeck_protocol::ApprovalItem {
                id: format!("apr_mcp_{}", &crate::short_id::random_hex(12)),
                kind: metrodeck_protocol::ApprovalKind::AccessRequest,
                title: format!("MCP access request: {}", mcp.name),
                summary: reason.to_string(),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: ctx.agent_id.clone(),
                project_id: pid,
                target: Some(mcp.id.clone()),
                preview: json!({
                    "resource_kind": "mcp",
                    "target": mcp.id,
                    "mcp_name": mcp.name,
                    "mcp_server_key": mcp.server_key,
                    "mcp_transport": mcp.transport.as_str(),
                    "reason": reason,
                    "ttl_seconds": ttl_seconds,
                    "scope": scope,
                    "requester_name": sender_label,
                }),
                on_approve_action: Some(metrodeck_protocol::ApprovalContinuation::GrantResourceAccess {
                    resource_kind: "mcp".to_string(),
                    target: mcp.id.clone(),
                    scope,
                    runtime: None,
                    ttl_seconds,
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: ttl_seconds
                    .map(|s| now + chrono::Duration::seconds(s.min(86_400 * 30) as i64)),
            };
            match state.store.create_approval(item) {
                Ok((saved, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": saved.id,
                    "mcp_id": mcp.id,
                    "name": mcp.name,
                    "server_key": mcp.server_key,
                    "status": "pending",
                    "seq": seq,
                    "note": "MCP access request sent to operator Inbox; poll get_approval_status to check approval.",
                })),
                Err(e) => mcp_tool_err(format!("failed to create MCP access approval: {e}")),
            }
        }
        "search_extensions" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let installed_list = state.store.list_extensions().unwrap_or_default();
            let installed_ids: std::collections::HashSet<String> =
                installed_list.iter().map(|e| e.id.clone()).collect();

            let matches_query = |id: &str,
                                 name: &str,
                                 desc: &str,
                                 actions: &[metrodeck_protocol::ExtensionActionSpec]|
             -> bool {
                if q.is_empty() {
                    return true;
                }
                id.to_ascii_lowercase().contains(&q)
                    || name.to_ascii_lowercase().contains(&q)
                    || desc.to_ascii_lowercase().contains(&q)
                    || actions.iter().any(|a| {
                        a.name.to_ascii_lowercase().contains(&q)
                            || a.description.to_ascii_lowercase().contains(&q)
                    })
            };

            let catalog_matches: Vec<Value> = crate::extensions::core_catalog_definitions()
                .into_iter()
                .filter(|c| matches_query(&c.id, &c.name, &c.description, &c.actions))
                .map(|c| {
                    let is_inst = installed_ids.contains(&c.id);
                    json!({
                        "id": c.id,
                        "name": c.name,
                        "version": c.version,
                        "description": c.description,
                        "kind": c.kind,
                        "runtime": c.runtime,
                        "installed": is_inst,
                        "actions": c.actions.iter().map(|a| json!({
                            "name": a.name,
                            "description": a.description,
                            "args_hint": a.args_hint,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();

            let installed_matches: Vec<Value> = installed_list
                .into_iter()
                .filter(|e| matches_query(&e.id, &e.name, &e.description, &e.actions))
                .map(|e| {
                    json!({
                        "id": e.id,
                        "name": e.name,
                        "version": e.version,
                        "description": e.description,
                        "kind": e.kind,
                        "runtime": e.runtime,
                        "enabled": e.enabled,
                        "health": e.health,
                        "actions": e.actions.iter().map(|a| json!({
                            "name": a.name,
                            "description": a.description,
                            "args_hint": a.args_hint,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();

            mcp_tool_ok(json!({
                "ok": true,
                "query": q,
                "catalog": catalog_matches,
                "installed": installed_matches,
            }))
        }
        "invoke_extension" => {
            let tool_name = args
                .get("tool")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if tool_name.is_empty() {
                return mcp_tool_err("tool is required");
            }
            let tool_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
            let proj_id = args
                .get("project_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| ctx.project_id.clone());
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("source".into(), "mcp".into());
            if let Some(pid) = &proj_id {
                meta.insert("project_id".into(), pid.clone());
            }
            match state
                .tools
                .invoke(metrodeck_protocol::ToolInvokeRequest {
                    tool_name: tool_name.clone(),
                    requester_entity_id: ctx.agent_id.clone(),
                    project_id: proj_id,
                    args: tool_args,
                    metadata: meta,
                })
                .await
            {
                Ok(resp) => mcp_tool_ok(json!({
                    "ok": resp.ok,
                    "tool": tool_name,
                    "result": resp.result,
                    "error": resp.error,
                    "approval_id": resp.approval_id,
                    "awaiting_review": resp.awaiting_review,
                    "note": if resp.approval_id.is_some() {
                        Some("Approval requested in operator Inbox; poll get_approval_status to check decision.")
                    } else {
                        None
                    },
                })),
                Err(e) => mcp_tool_err(format!("failed to invoke extension tool '{tool_name}': {e}")),
            }
        }
        "request_extension" => {
            let catalog_id = args
                .get("catalog_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let manifest_url = args
                .get("manifest_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if reason.is_empty() {
                return mcp_tool_err("reason is required");
            }
            if catalog_id.is_none() && manifest_url.is_none() && name.is_none() {
                return mcp_tool_err("at least one of catalog_id, manifest_url, or name is required");
            }
            if let Some(ref cid) = catalog_id {
                if let Err(e) = crate::extensions::validate_extension_id(cid) {
                    return mcp_tool_err(format!("invalid catalog_id: {e}"));
                }
            }
            let manifest_sha256 = args
                .get("manifest_sha256")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            if let Some(ref url) = manifest_url {
                if let Err(e) = crate::extensions::validate_outbound_remote_http_url(url, &[]) {
                    return mcp_tool_err(format!("invalid manifest_url: {e}"));
                }
            }
            let display_target = name
                .clone()
                .or_else(|| catalog_id.clone())
                .or_else(|| manifest_url.clone())
                .unwrap_or_else(|| "extension".into());
            let now = chrono::Utc::now();
            let item = metrodeck_protocol::ApprovalItem {
                id: format!("apr_ext_{}", &crate::short_id::random_hex(12)),
                kind: metrodeck_protocol::ApprovalKind::ExtensionInstall,
                title: format!("Install extension: {display_target}"),
                summary: reason.to_string(),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: ctx.agent_id.clone(),
                project_id: resolve_pid().ok(),
                target: Some(display_target),
                preview: json!({
                    "catalog_id": catalog_id,
                    "manifest_url": manifest_url,
                    "manifest_sha256": manifest_sha256,
                    "name": name,
                    "reason": reason,
                    "requester_name": sender_label,
                    "trust_local_exec": false,
                }),
                on_approve_action: Some(metrodeck_protocol::ApprovalContinuation::InstallExtension {
                    catalog_id,
                    manifest_url,
                    name,
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: None,
            };
            match state.store.create_approval(item) {
                Ok((saved, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": saved.id,
                    "status": "pending",
                    "seq": seq,
                    "note": "Extension install request sent to operator Inbox; poll get_approval_status after approval.",
                })),
                Err(e) => mcp_tool_err(format!("failed to create extension install approval: {e}")),
            }
        }
        "get_stack_topology" | "list_stations" => {
            let include_live_envs = args
                .get("include_live_envs")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let pid = resolve_pid().ok();
            let mut topology = crate::infra_registry::collect_stack_topology(
                state,
                pid.as_deref(),
                include_live_envs,
            )
            .await;

            // Security (SRV-R4-H4): Respect `ComputeHostPolicy` (`catalog_visible`,
            // `catalog_requires_approval`, `strict_mode`) and scrub sensitive `ssh_target`
            // from station topology responses returned to agents.
            let local_cfg = crate::infra_registry::get_local_infra_config(state);
            let managed_infras = state.store.list_managed_infras().unwrap_or_default();
            let policy_map: std::collections::HashMap<
                String,
                (metrodeck_protocol::ComputeHostPolicy, bool),
            > = managed_infras
                .into_iter()
                .map(|m| (m.id, (m.compute_policy, m.strict_mode)))
                .collect();

            let global_catalog_ok = is_global_role
                || crate::compute::check_compute_authorization(
                    state,
                    ctx.agent_id.as_deref(),
                    pid.as_deref(),
                    metrodeck_protocol::ComputeAccessTier::Catalog,
                    None,
                )
                .effect
                    == metrodeck_protocol::PolicyEffect::Allow;

            let can_see_host = |infra_id: &str,
                                pol: &metrodeck_protocol::ComputeHostPolicy,
                                strict: bool|
             -> bool {
                if !pol.catalog_visible {
                    return false;
                }
                if is_global_role
                    || (!pol.catalog_requires_approval && !strict)
                    || global_catalog_ok
                    || crate::compute::spicy_auto_allows_catalog(
                        state,
                        pol,
                        strict,
                        ctx.agent_id.as_deref(),
                        pid.as_deref(),
                        infra_id,
                    )
                {
                    return true;
                }
                crate::compute::check_compute_authorization(
                    state,
                    ctx.agent_id.as_deref(),
                    pid.as_deref(),
                    metrodeck_protocol::ComputeAccessTier::Catalog,
                    Some(infra_id),
                )
                .effect
                    == metrodeck_protocol::PolicyEffect::Allow
            };

            let mut visible_ids = std::collections::HashSet::new();
            let mut gated_count = 0usize;

            let local_visible = can_see_host("local-pc", &local_cfg.compute_policy, false);
            if local_visible {
                visible_ids.insert("local-pc".to_string());
            } else {
                if local_cfg.compute_policy.catalog_visible {
                    gated_count += 1;
                }
                if let Some(obj) = topology.as_object_mut() {
                    obj.insert("local_station".into(), Value::Null);
                }
            }

            if let Some(stations) = topology.get_mut("stations").and_then(|v| v.as_array_mut()) {
                stations.retain_mut(|st| {
                    let id = st
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let Some((pol, strict)) = policy_map.get(&id) else {
                        return false;
                    };
                    if !can_see_host(&id, pol, *strict) {
                        if pol.catalog_visible {
                            gated_count += 1;
                        }
                        return false;
                    }
                    visible_ids.insert(id);
                    if let Some(obj) = st.as_object_mut() {
                        obj.remove("ssh_target");
                    }
                    true
                });
            }

            if let Some(vms) = topology.get_mut("free_vms").and_then(|v| v.as_array_mut()) {
                vms.retain(|vm| {
                    vm.get("infra_id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|id| visible_ids.contains(id))
                });
            }

            let visible_stations_len = topology
                .get("stations")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let visible_vms_len = topology
                .get("free_vms")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if let Some(summary) = topology.get_mut("summary").and_then(|v| v.as_object_mut()) {
                summary.insert(
                    "total_stations".into(),
                    json!(visible_stations_len + usize::from(local_visible)),
                );
                summary.insert("free_vm_count".into(), json!(visible_vms_len));
                summary.insert("gated_station_count".into(), json!(gated_count));
            }

            mcp_tool_ok(topology)
        }
        "operator_fleet_catalog" | "compute_catalog" => {
            let pid = resolve_pid().ok();
            let toolchain = args
                .get("toolchain")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let min_memory_mb = args.get("min_memory_mb").and_then(|v| v.as_u64());
            let workload_kind = args
                .get("workload_kind")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let include_paused = args
                .get("include_paused")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let catalog = crate::compute::build_compute_catalog(
                state,
                &crate::compute::CatalogQueryOptions {
                    requester_entity_id: ctx.agent_id.clone(),
                    project_id: pid,
                    toolchain,
                    min_memory_mb,
                    workload_kind,
                    include_paused,
                    operator_mode: false,
                },
            )
            .await;
            mcp_tool_ok(serde_json::to_value(catalog).unwrap_or_else(|_| json!({ "ok": true })))
        }
        "operator_fleet_request_access" | "compute_request_access" => {
            let tier_str = args
                .get("access_tier")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let access_tier = match tier_str {
                "catalog" => metrodeck_protocol::ComputeAccessTier::Catalog,
                "isolated_build" => metrodeck_protocol::ComputeAccessTier::IsolatedBuild,
                "container_engine_setup" => {
                    metrodeck_protocol::ComputeAccessTier::ContainerEngineSetup
                }
                "direct_ssh" => metrodeck_protocol::ComputeAccessTier::DirectSsh,
                _ => {
                    return mcp_tool_err(
                        "access_tier must be one of: 'catalog', 'isolated_build', 'container_engine_setup', 'direct_ssh'",
                    );
                }
            };
            let infra_id = args
                .get("infra_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if reason.is_empty() {
                return mcp_tool_err("reason is required");
            }
            if access_tier != metrodeck_protocol::ComputeAccessTier::Catalog && infra_id.is_none() {
                return mcp_tool_err(
                    "infra_id is required when requesting 'isolated_build', 'container_engine_setup', or 'direct_ssh' access",
                );
            }
            let isolation = args
                .get("isolation")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::ComputeIsolationMode>(v.clone()).ok())
                .unwrap_or_else(|| {
                    if access_tier == metrodeck_protocol::ComputeAccessTier::DirectSsh {
                        metrodeck_protocol::ComputeIsolationMode::DirectSsh
                    } else {
                        metrodeck_protocol::ComputeIsolationMode::Auto
                    }
                });
            let ttl_seconds = args.get("ttl_seconds").and_then(|v| v.as_u64());
            let pid = resolve_pid().ok();

            // 1. Short-circuit if this session ALREADY holds an active, non-expiring Allow rule
            // for this `(access_tier, infra_id)` (and explicit sandbox_dir if requested on a
            // container-enabled host) so retries never spam duplicate Inbox approvals.
            let existing_auth = crate::compute::check_compute_authorization(
                state,
                ctx.agent_id.as_deref(),
                pid.as_deref(),
                access_tier,
                infra_id.as_deref(),
            );
            let sandbox_dir_needed = access_tier
                == metrodeck_protocol::ComputeAccessTier::IsolatedBuild
                && isolation == metrodeck_protocol::ComputeIsolationMode::SandboxDir
                && infra_id
                    .as_deref()
                    .is_some_and(|iid| crate::compute::host_has_running_container_engine(state, iid));
            let sandbox_dir_already_ok = !sandbox_dir_needed
                || infra_id.as_deref().is_some_and(|iid| {
                    crate::compute::has_explicit_sandbox_dir_approval(
                        state,
                        ctx.agent_id.as_deref(),
                        pid.as_deref(),
                        iid,
                    )
                });
            if access_tier == metrodeck_protocol::ComputeAccessTier::Catalog
                && crate::compute::infra_spicy_auto_allows_catalog(
                    state,
                    ctx.agent_id.as_deref(),
                    pid.as_deref(),
                    infra_id.as_deref(),
                )
            {
                return mcp_tool_ok(json!({
                    "ok": true,
                    "already_authorized": true,
                    "status": "approved",
                    "access_tier": access_tier,
                    "infra_id": infra_id,
                    "auto_allowed_by_spicy_mode": true,
                    "note": "Spicy sessions can always view visible non-strict Operator Fleet hosts in the compute catalog (no Inbox approval needed). Call operator_fleet_catalog directly.",
                }));
            }
            let auto_allowed_isolated = access_tier
                == metrodeck_protocol::ComputeAccessTier::IsolatedBuild
                && sandbox_dir_already_ok
                && infra_id.as_deref().is_some_and(|iid| {
                    crate::compute::infra_auto_allows_isolated_build(
                        state,
                        ctx.agent_id.as_deref(),
                        pid.as_deref(),
                        iid,
                    )
                });
            if auto_allowed_isolated {
                return mcp_tool_ok(json!({
                    "ok": true,
                    "already_authorized": true,
                    "status": "approved",
                    "access_tier": access_tier,
                    "infra_id": infra_id,
                    "auto_allowed_by_host_policy": true,
                    "note": "This host has 'Ask before isolated builds' disabled in Machine Policy (no Inbox approval needed). Proceed directly with operator_fleet_run.",
                }));
            }
            if existing_auth.effect == metrodeck_protocol::PolicyEffect::Allow
                && sandbox_dir_already_ok
            {
                let matched_rule = existing_auth.matched_rule_id.as_deref().and_then(|rid| {
                    state
                        .store
                        .list_permission_rules()
                        .ok()
                        .and_then(|rules| rules.into_iter().find(|r| r.id == rid))
                });
                let has_plenty_of_ttl = matched_rule
                    .as_ref()
                    .and_then(|r| r.expires_at)
                    .map(|exp| exp > chrono::Utc::now() + chrono::Duration::seconds(60))
                    .unwrap_or(true);
                if has_plenty_of_ttl {
                    return mcp_tool_ok(json!({
                        "ok": true,
                        "already_authorized": true,
                        "status": "approved",
                        "access_tier": access_tier,
                        "infra_id": infra_id,
                        "rule_id": existing_auth.matched_rule_id,
                        "expires_at": matched_rule.as_ref().and_then(|r| r.expires_at),
                        "note": "This session is already authorized for the requested Operator Fleet host and tier (no new Inbox approval needed). Proceed directly with operator_fleet_run. If a remote host still refuses with HTTP 403 mentioning 'compute.exec.isolated.local-pc', update MetroDeck on that remote host to v0.3.24+.",
                    }));
                }
            }

            // 2. Deduplicate: if an identical Pending ComputeAccess approval already exists for
            // this `(requester_entity_id, infra_id, access_tier, isolation)`, return that same
            // `approval_id` instead of creating repeated Inbox prompts!
            let target_key = infra_id
                .clone()
                .unwrap_or_else(|| "compute.catalog".to_string());
            if let Ok(pending_list) = state.store.list_approvals(true) {
                if let Some(existing) = pending_list.into_iter().find(|a| {
                    a.kind == metrodeck_protocol::ApprovalKind::ComputeAccess
                        && a.status == metrodeck_protocol::ApprovalStatus::Pending
                        && a.requester_entity_id == ctx.agent_id
                        && a.target.as_deref() == Some(target_key.as_str())
                        && matches!(
                            &a.on_approve_action,
                            Some(metrodeck_protocol::ApprovalContinuation::GrantComputeAccess {
                                access_tier: existing_tier,
                                isolation: existing_iso,
                                ..
                            }) if *existing_tier == access_tier
                                && existing_iso.unwrap_or_default() == isolation
                        )
                }) {
                    let risk_level = match access_tier {
                        metrodeck_protocol::ComputeAccessTier::Catalog => "low",
                        metrodeck_protocol::ComputeAccessTier::IsolatedBuild => "medium",
                        metrodeck_protocol::ComputeAccessTier::ContainerEngineSetup => "medium",
                        metrodeck_protocol::ComputeAccessTier::DirectSsh => "high",
                    };
                    return mcp_tool_ok(json!({
                        "ok": true,
                        "approval_id": existing.id,
                        "status": "pending",
                        "deduplicated": true,
                        "access_tier": access_tier,
                        "risk_level": risk_level,
                        "note": "An identical Operator Fleet access request is already pending in operator Inbox; poll get_approval_status instead of creating duplicate prompts.",
                    }));
                }
            }

            let mut host_name = infra_id
                .clone()
                .unwrap_or_else(|| "All Machines".into());
            let mut host_allow_direct_ssh = false;
            let mut host_kill_switch = false;
            if let Some(ref iid) = infra_id {
                if iid == "local-pc" {
                    let cfg = crate::infra_registry::get_local_infra_config(state);
                    host_name = "This Machine".into();
                    host_allow_direct_ssh = cfg.compute_policy.allow_direct_ssh;
                    host_kill_switch = cfg.compute_policy.kill_switch_engaged;
                } else if let Ok(spec) = state.store.get_managed_infra(iid) {
                    host_name = spec.name;
                    host_allow_direct_ssh = spec.compute_policy.allow_direct_ssh;
                    host_kill_switch = spec.compute_policy.kill_switch_engaged;
                }
            }

            let risk_level = match access_tier {
                metrodeck_protocol::ComputeAccessTier::Catalog => "low",
                metrodeck_protocol::ComputeAccessTier::IsolatedBuild => "medium",
                metrodeck_protocol::ComputeAccessTier::ContainerEngineSetup => "medium",
                metrodeck_protocol::ComputeAccessTier::DirectSsh => "high",
            };
            let title = match access_tier {
                metrodeck_protocol::ComputeAccessTier::Catalog => {
                    format!("Browse Machines: {host_name}")
                }
                metrodeck_protocol::ComputeAccessTier::IsolatedBuild => {
                    format!("Isolated Build on {host_name}")
                }
                metrodeck_protocol::ComputeAccessTier::ContainerEngineSetup => {
                    format!("Manage Container Engine on {host_name}")
                }
                metrodeck_protocol::ComputeAccessTier::DirectSsh => {
                    format!("Elevated Direct SSH: {host_name}")
                }
            };
            let now = chrono::Utc::now();
            let item = metrodeck_protocol::ApprovalItem {
                id: format!("apr_cmp_{}", &crate::short_id::random_hex(12)),
                kind: metrodeck_protocol::ApprovalKind::ComputeAccess,
                title,
                summary: reason.to_string(),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: ctx.agent_id.clone(),
                project_id: pid,
                target: Some(
                    infra_id
                        .clone()
                        .unwrap_or_else(|| "compute.catalog".to_string()),
                ),
                preview: json!({
                    "access_tier": access_tier,
                    "infra_id": infra_id,
                    "infra_name": host_name,
                    "isolation": isolation,
                    "reason": reason,
                    "ttl_seconds": ttl_seconds,
                    "risk_level": risk_level,
                    "host_allow_direct_ssh": host_allow_direct_ssh,
                    "host_kill_switch_engaged": host_kill_switch,
                    "requester_name": sender_label,
                    "security_note": if access_tier == metrodeck_protocol::ComputeAccessTier::DirectSsh {
                        "SSH private keys remain strictly in MetroDeck's Host-Brokered Vault and are never shown to the agent. Access is time-bounded and can be terminated instantaneously via the host Kill Switch."
                    } else if access_tier == metrodeck_protocol::ComputeAccessTier::ContainerEngineSetup {
                        "MetroDeck runs ONLY allowlisted container-engine commands (brew install docker colima / colima start|stop|delete) outside the job sandbox with zero arbitrary shell execution. Respects host Kill Switch."
                    } else if access_tier == metrodeck_protocol::ComputeAccessTier::IsolatedBuild {
                        "Command runs inside an isolated VM/container/sandbox with scrubbed credentials and resource caps. Host Kill Switch can abort immediately."
                    } else {
                        "Read-only discovery of MetroDeck Operator Fleet host specs, toolchains, and availability modes (no credentials exposed)."
                    },
                }),
                on_approve_action: Some(
                    metrodeck_protocol::ApprovalContinuation::GrantComputeAccess {
                        access_tier,
                        infra_id,
                        isolation: Some(isolation),
                        ttl_seconds,
                    },
                ),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: ttl_seconds
                    .map(|s| now + chrono::Duration::seconds(s.min(86_400 * 7) as i64)),
            };
            match state.store.create_approval(item) {
                Ok((saved, seq)) => mcp_tool_ok(json!({
                    "ok": true,
                    "approval_id": saved.id,
                    "status": "pending",
                    "access_tier": access_tier,
                    "risk_level": risk_level,
                    "seq": seq,
                    "note": "MetroDeck Operator Fleet access request sent to operator Inbox; poll get_approval_status to check approval.",
                })),
                Err(e) => mcp_tool_err(format!("failed to create operator fleet access approval: {e}")),
            }
        }
        "operator_fleet_run" | "compute_run" => {
            let raw_infra_id = args
                .get("infra_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("auto")
                .to_string();
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if command.is_empty() {
                return mcp_tool_err("command is required (infra_id is optional and defaults to 'auto')");
            }
            let access_tier = match args
                .get("access_tier")
                .and_then(|v| v.as_str())
                .unwrap_or("isolated_build")
            {
                "direct_ssh" => metrodeck_protocol::ComputeAccessTier::DirectSsh,
                _ => metrodeck_protocol::ComputeAccessTier::IsolatedBuild,
            };
            let timeout_secs_hint = args
                .get("timeout_secs")
                .or_else(|| args.get("time_limit_secs"))
                .and_then(|v| v.as_u64());
            let workload_kind_arg = args
                .get("workload_kind")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| {
                    if timeout_secs_hint.unwrap_or(0) >= 180 {
                        Some("long_build".into())
                    } else {
                        None
                    }
                });
            let toolchain_arg = args
                .get("toolchain")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let queue_if_busy = args
                .get("queue_if_busy")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let infra_id = raw_infra_id;
            let isolation = args
                .get("isolation")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::ComputeIsolationMode>(v.clone()).ok())
                .unwrap_or_default();
            // Security (SRV-R4-C4): Fail closed on unsupported VM isolation and block agent
            // downgrades from container to `sandbox_dir` on Docker-capable hosts.
            if isolation == metrodeck_protocol::ComputeIsolationMode::Vm {
                return mcp_tool_err(
                    "VM isolation is not yet supported on this host; select container or explicit sandbox_dir",
                );
            }
            if access_tier == metrodeck_protocol::ComputeAccessTier::IsolatedBuild
                && isolation == metrodeck_protocol::ComputeIsolationMode::SandboxDir
            {
                let allow_downgrade = std::env::var("METRODECK_ALLOW_SANDBOX_DIR_DOWNGRADE")
                    .ok()
                    .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                    .unwrap_or(false);
                let pid_for_check = resolve_pid().ok();
                let explicit_sandbox_approved = crate::compute::has_explicit_sandbox_dir_approval(
                    state,
                    ctx.agent_id.as_deref(),
                    pid_for_check.as_deref(),
                    &infra_id,
                );
                let host_has_running_engine =
                    crate::compute::host_has_running_container_engine(state, &infra_id);
                if host_has_running_engine && !allow_downgrade && !explicit_sandbox_approved {
                    return mcp_tool_err(format!(
                        "isolation downgrade to 'sandbox_dir' is forbidden on container-enabled host '{infra_id}'; use 'container' or 'auto' (or request explicit sandbox_dir approval via operator_fleet_request_access(access_tier='isolated_build', infra_id='{infra_id}', isolation='sandbox_dir', ...))"
                    ));
                }
            }
            let sync_workspace = args
                .get("sync_workspace")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::ComputeWorkspaceSyncMode>(v.clone()).ok())
                .unwrap_or_default();
            let sync_dry_run = args
                .get("sync_dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let sync_commit = args
                .get("sync_commit")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let sync_archive_path = args
                .get("sync_archive_path")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let priority = args
                .get("priority")
                .and_then(|v| serde_json::from_value::<metrodeck_protocol::ComputeJobPriority>(v.clone()).ok())
                .unwrap_or_default();
            let workdir = args
                .get("workdir")
                .and_then(|v| v.as_str())
                .map(String::from);
            let container_image = args
                .get("container_image")
                .and_then(|v| v.as_str())
                .map(String::from);
            let cleanup_image = args
                .get("cleanup_image")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let timeout_secs = args
                .get("timeout_secs")
                .or_else(|| args.get("time_limit_secs"))
                .and_then(|v| v.as_u64());
            let max_cpus = args.get("max_cpus").and_then(|v| v.as_f64());
            let max_memory_mb = args.get("max_memory_mb").and_then(|v| v.as_u64());
            let max_disk_mb = args.get("max_disk_mb").and_then(|v| v.as_u64());
            let cache_volume = args
                .get("cache_volume")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let env: std::collections::BTreeMap<String, String> = args
                .get("env")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let fetch_artifacts: Vec<String> = args
                .get("fetch_artifacts")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(true);
            let wait_timeout_secs = args
                .get("wait_timeout_secs")
                .and_then(|v| v.as_u64())
                .map(|s| s.min(600))
                .unwrap_or(45);
            let max_sync_wait = if wait && wait_timeout_secs > 0 {
                Some(std::time::Duration::from_secs(wait_timeout_secs))
            } else {
                None
            };
            let pid = resolve_pid().ok();

            let req = metrodeck_protocol::ComputeExecRequest {
                infra_id,
                command,
                access_tier,
                isolation,
                sync_workspace,
                workdir,
                container_image,
                timeout_secs,
                env,
                fetch_artifacts,
                project_id: pid,
                requester_entity_id: ctx.agent_id.clone(),
                workspace_patch: None,
                wait,
                max_cpus,
                max_memory_mb,
                max_disk_mb,
                priority,
                cache_volume,
                sync_dry_run,
                sync_commit,
                sync_archive_path,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image,
            };
            if sync_dry_run {
                if let Err((status, err)) =
                    crate::compute::authorize_workspace_sync_preview(state, &req)
                {
                    return mcp_tool_ok(json!({
                        "ok": false,
                        "status_code": status.as_u16(),
                        "error": err,
                    }));
                }
                return match crate::compute::preview_workspace_sync(state, &req).await {
                    Ok(manifest) => mcp_tool_ok(json!({
                        "ok": true,
                        "dry_run": true,
                        "sync_manifest": manifest,
                    })),
                    Err(e) => mcp_tool_err(format!("workspace sync dry-run failed: {e}")),
                };
            }
            match crate::compute::submit_auto_or_queued_compute_job(
                state,
                req,
                workload_kind_arg,
                toolchain_arg,
                queue_if_busy,
                max_sync_wait,
            )
            .await
            {
                Ok((job, was_queued)) => {
                    let still_running = matches!(
                        job.status,
                        metrodeck_protocol::ComputeJobStatus::Queued
                            | metrodeck_protocol::ComputeJobStatus::Syncing
                            | metrodeck_protocol::ComputeJobStatus::Running
                    );
                    if wait && still_running {
                        let note = if job.status == metrodeck_protocol::ComputeJobStatus::Queued {
                            format!(
                                "All eligible machines are currently busy; job '{}' is queued FIFO and will start automatically on the next open slot. Poll operator_fleet_job_status(job_id='{}') or cancel anytime.",
                                job.job_id, job.job_id
                            )
                        } else {
                            format!(
                                "Job '{}' is still running in the background after the {}s synchronous wait window; poll operator_fleet_job_status(job_id='{}') for final status, full output, exit_code, and fetched artifacts.",
                                job.job_id, wait_timeout_secs, job.job_id
                            )
                        };
                        mcp_tool_ok(json!({
                            "ok": true,
                            "still_running": true,
                            "queued": was_queued || job.status == metrodeck_protocol::ComputeJobStatus::Queued,
                            "job": job,
                            "note": note,
                        }))
                    } else {
                        mcp_tool_ok(json!({
                            "ok": true,
                            "queued": was_queued,
                            "job": job,
                        }))
                    }
                }
                Err((status, err)) => mcp_tool_err(format!(
                    "HTTP {}: {err}",
                    status.as_u16()
                )),
            }
        }
        "operator_fleet_job_status" | "compute_job_status" => {
            if let Some(jid) = args
                .get("job_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                match state.compute.get_job_and_mark_fetched(state, jid) {
                    Some(job) => {
                        // Security (SRV-R4-H4): Enforce project_id / requester_entity_id scoping
                        // so an agent in Project A cannot inspect Project B's compute jobs.
                        if !is_global_role {
                            if let Some(bound_pid) = ctx.project_id.as_deref() {
                                let same_project = job.project_id.as_deref() == Some(bound_pid);
                                let own_unscoped = job.project_id.is_none()
                                    && ctx.agent_id.is_some()
                                    && job.requester_entity_id == ctx.agent_id;
                                if !same_project && !own_unscoped {
                                    return mcp_tool_err(format!(
                                        "cross-project access denied: compute job '{jid}' does not belong to project '{bound_pid}'"
                                    ));
                                }
                            } else if let Some(aid) = ctx.agent_id.as_deref() {
                                if job.requester_entity_id.as_deref() != Some(aid) {
                                    return mcp_tool_err(format!(
                                        "access denied: compute job '{jid}' does not belong to session '{aid}'"
                                    ));
                                }
                            }
                        }
                        mcp_tool_ok(json!({ "ok": true, "job": job }))
                    }
                    None => mcp_tool_err(format!("compute job '{jid}' not found")),
                }
            } else {
                let infra_filter = args.get("infra_id").and_then(|v| v.as_str());
                let pid = if is_global_role {
                    resolve_pid().ok()
                } else {
                    ctx.project_id.clone().or_else(|| resolve_pid().ok())
                };
                let mut jobs = state
                    .compute
                    .list_jobs_hydrated(state, infra_filter, pid.as_deref());
                if !is_global_role {
                    if let Some(bound_pid) = ctx.project_id.as_deref() {
                        jobs.retain(|j| j.project_id.as_deref() == Some(bound_pid));
                    } else if let Some(aid) = ctx.agent_id.as_deref() {
                        jobs.retain(|j| j.requester_entity_id.as_deref() == Some(aid));
                    }
                }
                mcp_tool_ok(json!({
                    "ok": true,
                    "jobs": jobs,
                }))
            }
        }
        "operator_fleet_container_engine" | "compute_container_engine" => {
            let infra_id = args
                .get("infra_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if infra_id.is_empty() {
                return mcp_tool_err("infra_id is required");
            }
            let action = match args
                .get("action")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("status")
                .to_ascii_lowercase()
                .as_str()
            {
                "status" => metrodeck_protocol::ContainerEngineAction::Status,
                "setup" => metrodeck_protocol::ContainerEngineAction::Setup,
                "start" => metrodeck_protocol::ContainerEngineAction::Start,
                "stop" => metrodeck_protocol::ContainerEngineAction::Stop,
                "teardown" => metrodeck_protocol::ContainerEngineAction::Teardown,
                "list_images" => metrodeck_protocol::ContainerEngineAction::ListImages,
                "remove_image" | "delete_image" => {
                    metrodeck_protocol::ContainerEngineAction::RemoveImage
                }
                "prune_images" => metrodeck_protocol::ContainerEngineAction::PruneImages,
                other => {
                    return mcp_tool_err(format!(
                        "invalid action '{other}': expected one of 'status', 'setup', 'start', 'stop', 'teardown', 'list_images', 'remove_image', 'prune_images'"
                    ));
                }
            };
            let req = metrodeck_protocol::ContainerEngineRequest {
                infra_id,
                action,
                cpus: args.get("cpus").and_then(|v| v.as_u64()).map(|n| n as u32),
                memory_gb: args
                    .get("memory_gb")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as u32),
                disk_gb: args
                    .get("disk_gb")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as u32),
                profile: args
                    .get("profile")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                image: args
                    .get("image")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                requester_entity_id: ctx.agent_id.clone(),
                project_id: resolve_pid().ok(),
                delegated_grant: None,
            };
            match crate::compute::manage_container_engine(state, req, false).await {
                Ok(res) => mcp_tool_ok(json!(res)),
                Err((status, err)) => mcp_tool_ok(json!({
                    "ok": false,
                    "status_code": status.as_u16(),
                    "error": err,
                })),
            }
        }
        "operator_fleet_cancel_job" | "compute_cancel_job" => {
            let jid = args
                .get("job_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if jid.is_empty() {
                return mcp_tool_err("job_id is required");
            }
            match state
                .compute
                .cancel_job(jid, ctx.agent_id.as_deref(), "Cancelled by agent session")
            {
                Ok(cancelled) => mcp_tool_ok(json!({
                    "ok": true,
                    "job_id": jid,
                    "cancelled": cancelled,
                })),
                Err(e) => mcp_tool_err(e),
            }
        }
        "browser_open" | "browser_reload" | "browser_close" | "browser_list" => {
            let ext_action = match tool_name {
                "browser_open" => "browser.open",
                "browser_reload" => "browser.reload",
                "browser_close" => "browser.close",
                _ => "browser.list",
            };
            let proj_id = project_id.clone();

            // Fail closed: require core.browser extension to be installed and enabled so policy is always enforced.
            let Ok(ext) = state.store.get_extension("core.browser") else {
                return mcp_tool_err(
                    "Desktop Browser Preview extension ('core.browser') is not installed. Enable it in Settings → Tools & Policy.",
                );
            };
            if !ext.enabled {
                return mcp_tool_err(
                    "Desktop Browser Preview extension ('core.browser') is disabled in Settings → Tools & Policy.",
                );
            }
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("source".into(), "mcp".into());
            if let Some(pid) = &proj_id {
                meta.insert("project_id".into(), pid.clone());
            }
            match state
                .tools
                .invoke(metrodeck_protocol::ToolInvokeRequest {
                    tool_name: ext_action.to_string(),
                    requester_entity_id: ctx.agent_id.clone(),
                    project_id: proj_id,
                    args: args.clone(),
                    metadata: meta,
                })
                .await
            {
                Ok(resp) if resp.ok => mcp_tool_ok(resp.result.unwrap_or_else(|| json!({ "ok": true }))),
                Ok(resp) => mcp_tool_ok(json!({
                    "ok": false,
                    "error": resp.error,
                    "approval_id": resp.approval_id,
                    "awaiting_review": resp.awaiting_review,
                })),
                Err(e) => mcp_tool_err(format!("{ext_action} failed: {e}")),
            }
        }
        "agent_rules_get"
        | "agent_rules_list_resources"
        | "agent_rules_read_resource"
        | "agent_rules_search_kb" => {
            let ext_action = match tool_name {
                "agent_rules_get" => "rules.get_effective",
                "agent_rules_list_resources" => "rules.list_resources",
                "agent_rules_read_resource" => "rules.read_resource",
                _ => "rules.search_kb",
            };
            let proj_id = project_id.clone();

            let Ok(ext) = state.store.get_extension("core.agent_rules") else {
                return mcp_tool_err(
                    "Fleet Agent Rules extension ('core.agent_rules') is not installed. Enable it in Settings → Tools & Policy.",
                );
            };
            if !ext.enabled {
                return mcp_tool_err(
                    "Fleet Agent Rules extension ('core.agent_rules') is disabled in Settings → Tools & Policy.",
                );
            }
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("source".into(), "mcp".into());
            if let Some(pid) = &proj_id {
                meta.insert("project_id".into(), pid.clone());
            }
            match state
                .tools
                .invoke(metrodeck_protocol::ToolInvokeRequest {
                    tool_name: ext_action.to_string(),
                    requester_entity_id: ctx.agent_id.clone(),
                    project_id: proj_id,
                    args: args.clone(),
                    metadata: meta,
                })
                .await
            {
                Ok(resp) if resp.ok => {
                    mcp_tool_ok(resp.result.unwrap_or_else(|| json!({ "ok": true })))
                }
                Ok(resp) => mcp_tool_ok(json!({
                    "ok": false,
                    "error": resp.error,
                    "approval_id": resp.approval_id,
                    "awaiting_review": resp.awaiting_review,
                })),
                Err(e) => mcp_tool_err(format!("{ext_action} failed: {e}")),
            }
        }
        other => mcp_tool_err(format!("unknown tool: {other}")),
    }
}

/// Strip any sensitive query parameters (`token=`, `access_token=`, `ticket=`, `secret=`, `key=`)
/// or signed `v1.<b64>.<b64>` MCP session tokens from error strings so credentials can never leak
/// into agent transcripts, MCP tool outputs, or daemon logs.
pub(crate) fn redact_sensitive_error_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let next_param = [
            "token=",
            "access_token=",
            "pairing_token=",
            "refresh_token=",
            "id_token=",
            "loopback_token=",
            "ticket=",
            "secret=",
            "api_key=",
            "key=",
            "authorization: bearer ",
            "x-metrodeck-mcp-token: ",
        ]
        .iter()
        .filter_map(|needle| lower.find(needle).map(|pos| (pos, needle.len())))
        .min_by_key(|(pos, _)| *pos);

        if let Some((pos, key_len)) = next_param {
            let val_start = pos + key_len;
            out.push_str(&rest[..val_start]);
            out.push_str("[REDACTED]");
            let after_val = rest[val_start..]
                .find(|c: char| matches!(c, '&' | ')' | '"' | '\'' | ' ' | '\t' | '\n' | '\r' | ','))
                .map(|rel| val_start + rel)
                .unwrap_or(rest.len());
            rest = &rest[after_val..];
        } else {
            out.push_str(rest);
            break;
        }
    }

    // Defense in depth: also redact any standalone `v1.<base64url>.<base64url>` signed MCP token.
    let mut final_out = String::with_capacity(out.len());
    let mut scan = out.as_str();
    while let Some(pos) = scan.find("v1.") {
        let candidate = &scan[pos..];
        let end = candidate
            .find(|c: char| {
                !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
            .unwrap_or(candidate.len());
        let token_slice = &candidate[..end];
        let parts: Vec<&str> = token_slice.split('.').collect();
        if parts.len() == 3 && parts[1].len() >= 16 && parts[2].len() >= 16 {
            final_out.push_str(&scan[..pos]);
            final_out.push_str("[REDACTED_MCP_TOKEN]");
            scan = &scan[pos + end..];
        } else {
            final_out.push_str(&scan[..pos + 3]);
            scan = &scan[pos + 3..];
        }
    }
    final_out.push_str(scan);
    final_out
}

fn format_sanitized_mcp_http_error(daemon_url: &str, err: reqwest::Error) -> String {
    let clean_base = redact_sensitive_error_text(daemon_url);
    let clean_err = redact_sensitive_error_text(&err.without_url().to_string());
    format!("failed to reach ae-daemon at {clean_base}: {clean_err}")
}

const MCP_BRIDGE_RETRY_BACKOFF_MS: &[u64] = &[150, 300, 600, 1000, 1500, 2000];

fn is_retryable_mcp_transport_error(err: &reqwest::Error) -> bool {
    // Only retry when the daemon could not be reached or dropped the connection before responding
    // (typical during a 1–5s daemon restart/upgrade). Never retry after a client read timeout on
    // a mutating tool call so we never risk double execution.
    if err.is_timeout() {
        return false;
    }
    if err.is_connect() {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("connection closed before message completed")
        || msg.contains("connection reset")
        || msg.contains("broken pipe")
        || msg.contains("connection refused")
        || msg.contains("hyper::error(incomplete")
}

/// Forward one JSON-RPC MCP message to the live daemon with automatic retry across brief daemon
/// restarts (`ConnectionRefused`, `ConnectionReset`, `HTTP 502/503`).
async fn post_mcp_json_with_restart_retry(
    client: &reqwest::Client,
    endpoint: &str,
    mcp_token: Option<&str>,
    msg: &Value,
    request_timeout: std::time::Duration,
    allow_timeout_retry: bool,
) -> Result<Value, String> {
    let mut attempt = 0usize;
    loop {
        let mut req_builder = client.post(endpoint).timeout(request_timeout).json(msg);
        if let Some(tok) = mcp_token {
            req_builder = req_builder.header(MCP_SESSION_TOKEN_HEADER, tok);
        }
        match req_builder.send().await {
            Ok(resp) => {
                let status = resp.status();
                if matches!(
                    status,
                    reqwest::StatusCode::BAD_GATEWAY | reqwest::StatusCode::SERVICE_UNAVAILABLE
                ) && attempt < MCP_BRIDGE_RETRY_BACKOFF_MS.len()
                {
                    let delay = MCP_BRIDGE_RETRY_BACKOFF_MS[attempt];
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    continue;
                }
                return resp.json::<Value>().await.map_err(|e| {
                    format!(
                        "daemon MCP decode error: {}",
                        redact_sensitive_error_text(&e.without_url().to_string())
                    )
                });
            }
            Err(err) => {
                let can_retry = attempt < MCP_BRIDGE_RETRY_BACKOFF_MS.len()
                    && (is_retryable_mcp_transport_error(&err)
                        || (allow_timeout_retry && err.is_timeout()));
                if can_retry {
                    let delay = MCP_BRIDGE_RETRY_BACKOFF_MS[attempt];
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    continue;
                }
                return Err(format_sanitized_mcp_http_error(endpoint, err));
            }
        }
    }
}

/// Stdio MCP server loop invoked via `ae-daemon --mcp`.
/// Forwards every MCP request over HTTP to the running `ae-daemon` (`POST /mcp`) so it never
/// opens SQLite concurrently and always sees live in-memory daemon state & tmux sessions.
pub async fn run_stdio_mcp_server() -> anyhow::Result<()> {
    let daemon_url = std::env::var("AE_DAEMON_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8420".into());
    let project_id = std::env::var("AE_PROJECT_ID").ok().filter(|s| !s.trim().is_empty());
    let agent_id = std::env::var("AE_AGENT_ID").ok().filter(|s| !s.trim().is_empty());
    let agent_name = std::env::var("AE_AGENT_NAME").ok().filter(|s| !s.trim().is_empty());
    let agent_role = std::env::var("AE_AGENT_ROLE").ok().filter(|s| !s.trim().is_empty());
    let mcp_token = std::env::var("AE_MCP_TOKEN").ok().filter(|s| !s.trim().is_empty());

    // Disable idle keep-alive pooling on localhost so a daemon restart never leaves half-closed
    // pooled TCP sockets that fail the next MCP tool call, and allow long-running tool calls
    // (such as `operator_fleet_run(wait=true)` / `operator_fleet_container_engine`) up to 11 min.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(660))
        .connect_timeout(std::time::Duration::from_secs(3))
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    // Never place `AE_MCP_TOKEN` in the request URL query string — pass it via
    // `X-MetroDeck-Mcp-Token` header so transport errors and logs can never leak session tokens.
    let mut endpoint = format!("{}/mcp", daemon_url.trim_end_matches('/'));
    let mut query_parts: Vec<String> = Vec::new();
    if let Some(ref pid) = project_id {
        query_parts.push(format!("project_id={}", url_encode(pid)));
    }
    if let Some(ref aid) = agent_id {
        query_parts.push(format!("agent_id={}", url_encode(aid)));
    }
    if let Some(ref aname) = agent_name {
        query_parts.push(format!("agent_name={}", url_encode(aname)));
    }
    if let Some(ref arole) = agent_role {
        query_parts.push(format!("agent_role={}", url_encode(arole)));
    }
    if !query_parts.is_empty() {
        endpoint.push('?');
        endpoint.push_str(&query_parts.join("&"));
    }

    let health_url = format!("{}/health", daemon_url.trim_end_matches('/'));
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(io::stdout()));

    // Watch the live daemon's version/git_sha/instance_id so whenever the daemon restarts or
    // upgrades while a long-lived CLI session is open, we emit `notifications/tools/list_changed`
    // and let the MCP client refresh its tool definitions automatically without manual reconnect.
    let watcher_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| client.clone());
    let watcher_stdout = stdout.clone();
    let watcher_handle = tokio::spawn(async move {
        let mut last_sig: Option<String> = None;
        loop {
            if let Ok(resp) = watcher_client.get(&health_url).send().await {
                if let Ok(body) = resp.json::<Value>().await {
                    let ver = body.get("version").and_then(|v| v.as_str()).unwrap_or("");
                    let sha = body.get("git_sha").and_then(|v| v.as_str()).unwrap_or("");
                    let inst = body
                        .get("instance_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !ver.is_empty() || !sha.is_empty() || !inst.is_empty() {
                        let sig = format!("{ver}@{sha}@{inst}");
                        if let Some(ref prev) = last_sig {
                            if prev != &sig {
                                let notif = json!({
                                    "jsonrpc": "2.0",
                                    "method": "notifications/tools/list_changed"
                                });
                                if let Ok(mut out) = watcher_stdout.lock() {
                                    let _ = writeln!(out, "{}", notif);
                                    let _ = out.flush();
                                }
                            }
                        }
                        last_sig = Some(sig);
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        }
    });

    use tokio::io::AsyncBufReadExt as _;
    let mut stdin_lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();

    while let Ok(Some(line)) = stdin_lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                if let Ok(mut out) = stdout.lock() {
                    let _ = writeln!(out, "{}", err_resp);
                    let _ = out.flush();
                }
                continue;
            }
        };

        let has_id = msg.get("id").is_some() && !msg.get("id").unwrap().is_null();
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");

        // Handle notifications without emitting a JSON-RPC response
        if !has_id || method.starts_with("notifications/") {
            continue;
        }

        // Fast-path initialize / ping locally; forward `tools/list` and tool calls to the live
        // daemon with automatic restart-retry so long-lived sessions never go stale across restarts.
        let resp: Value = match method {
            "initialize" => {
                let env_mode = detect_env_pipeline_mode();
                json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": initialize_result(Some(env_mode.as_str()))
                })
            }
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": msg["id"],
                "result": {}
            }),
            "tools/list" => {
                let live_resp = post_mcp_json_with_restart_retry(
                    &client,
                    &endpoint,
                    mcp_token.as_deref(),
                    &msg,
                    std::time::Duration::from_secs(3),
                    true,
                )
                .await
                .ok()
                .filter(|v| v.get("result").and_then(|r| r.get("tools")).is_some());
                live_resp.unwrap_or_else(|| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": { "tools": mcp_tool_definitions() }
                    })
                })
            }
            _ => match post_mcp_json_with_restart_retry(
                &client,
                &endpoint,
                mcp_token.as_deref(),
                &msg,
                std::time::Duration::from_secs(660),
                false,
            )
            .await
            {
                Ok(v) => v,
                Err(err_msg) => json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": mcp_tool_err(err_msg)
                }),
            },
        };

        let write_ok = stdout
            .lock()
            .map(|mut out| writeln!(out, "{}", resp).is_ok() && out.flush().is_ok())
            .unwrap_or(false);
        if !write_ok {
            break;
        }
    }

    watcher_handle.abort();
    Ok(())
}

fn url_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn option_natural_sort_key(opt: &str) -> Option<(u8, u32)> {
    let trimmed = opt.trim();
    let rest = if let Some(after) = trimmed
        .strip_prefix("Option ")
        .or_else(|| trimmed.strip_prefix("option "))
    {
        after.trim_start()
    } else {
        trimmed
    };
    let mut chars = rest.chars();
    let first = chars.next()?;
    if first.is_ascii_alphabetic() {
        let after = chars.as_str().trim_start();
        if after.starts_with('—')
            || after.starts_with('–')
            || after.starts_with('-')
            || after.starts_with(':')
            || after.starts_with('.')
            || after.starts_with(')')
        {
            return Some((0, (first.to_ascii_uppercase() as u32) - ('A' as u32)));
        }
    } else if first.is_ascii_digit() {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 && digits_len <= 3 {
            let num: u32 = rest[..digits_len].parse().ok()?;
            let after = rest[digits_len..].trim_start();
            if after.starts_with('—')
                || after.starts_with('–')
                || after.starts_with('-')
                || after.starts_with(':')
                || after.starts_with('.')
                || after.starts_with(')')
            {
                return Some((1, num));
            }
        }
    }
    None
}

/// If an agent supplies lettered/numbered quick-pick choices out of order (e.g. `B — ... (recommended)`,
/// `A — ...`, `C — ...`), restore natural ascending order (`A, B, C` / `1, 2, 3`) while keeping
/// non-prefixed fallback options (like `"Something else..."`) in their trailing positions.
fn normalize_question_options(options: Vec<String>) -> Vec<String> {
    let mut indexed: Vec<(usize, Option<(u8, u32)>, String)> = options
        .into_iter()
        .enumerate()
        .map(|(idx, s)| (idx, option_natural_sort_key(&s), s))
        .collect();
    let keyed_count = indexed.iter().filter(|(_, k, _)| k.is_some()).count();
    if keyed_count < 2 {
        return indexed.into_iter().map(|(_, _, s)| s).collect();
    }
    let mut keyed: Vec<_> = indexed
        .iter()
        .filter(|(_, k, _)| k.is_some())
        .cloned()
        .collect();
    let unkeyed: Vec<_> = indexed
        .drain(..)
        .filter(|(_, k, _)| k.is_none())
        .collect();
    keyed.sort_by_key(|(idx, k, _)| (k.unwrap(), *idx));
    keyed
        .into_iter()
        .chain(unkeyed)
        .map(|(_, _, s)| s)
        .collect()
}

#[derive(Debug)]
struct ApiFlowBoardUpsert {
    board_json: String,
    node_id: String,
    title: String,
    service_count: usize,
    step_count: usize,
    updated_existing: bool,
}

fn normalize_board_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".board.json") {
        trimmed.to_string()
    } else if lower.ends_with(".md") {
        format!("{}.board.json", &trimmed[..trimmed.len() - 3])
    } else if lower.ends_with(".json") {
        format!("{}.board.json", &trimmed[..trimmed.len() - 5])
    } else {
        format!("{trimmed}.board.json")
    }
}

fn slugify_api_flow_id(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

fn build_api_flow_board_update(
    existing_board_json: Option<&str>,
    args: &Value,
    fallback_title: &str,
) -> Result<ApiFlowBoardUpsert, String> {
    const VALID_KINDS: [&str; 6] = [
        "client", "gateway", "service", "database", "queue", "external",
    ];
    const VALID_COLORS: [&str; 6] = ["sky", "violet", "emerald", "amber", "rose", "slate"];
    const VALID_CALL_KINDS: [&str; 4] = ["request", "response", "async", "error"];

    let raw_services = args
        .get("services")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "`services` array is required with at least one API service".to_string())?;
    if raw_services.is_empty() {
        return Err("`services` must contain at least one API service".to_string());
    }

    let mut used_ids = std::collections::HashSet::<String>::new();
    let mut services_json = Vec::with_capacity(raw_services.len());
    let mut service_ids = Vec::with_capacity(raw_services.len());

    for (idx, item) in raw_services.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("services[{idx}] must be an object"))?;
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("services[{idx}].name is required"))?;
        let raw_id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| slugify_api_flow_id(name, &format!("svc_{}", idx + 1)));
        if !used_ids.insert(raw_id.clone()) {
            return Err(format!("Duplicate service id '{raw_id}' in `services`"));
        }
        let kind = obj
            .get("kind")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| VALID_KINDS.contains(&s.as_str()))
            .unwrap_or_else(|| "service".to_string());
        let color = obj
            .get("color")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| VALID_COLORS.contains(&s.as_str()))
            .unwrap_or_else(|| VALID_COLORS[idx % VALID_COLORS.len()].to_string());

        let mut svc_map = serde_json::Map::new();
        svc_map.insert("id".into(), Value::String(raw_id.clone()));
        svc_map.insert("name".into(), Value::String(name.to_string()));
        if let Some(sub) = obj
            .get("subtitle")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            svc_map.insert("subtitle".into(), Value::String(sub.to_string()));
        }
        svc_map.insert("kind".into(), Value::String(kind));
        svc_map.insert("color".into(), Value::String(color));
        service_ids.push(raw_id);
        services_json.push(Value::Object(svc_map));
    }

    let raw_steps = args
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "`steps` array is required".to_string())?;

    let mut steps_json = Vec::with_capacity(raw_steps.len());
    let mut group_changes = 0usize;
    let mut last_group: Option<String> = None;

    for (idx, item) in raw_steps.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("steps[{idx}] must be an object"))?;
        let from = obj
            .get("from")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("steps[{idx}].from is required"))?;
        let to = obj
            .get("to")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("steps[{idx}].to is required"))?;
        if !used_ids.contains(from) {
            return Err(format!(
                "steps[{idx}].from references unknown service '{from}' (valid services: {})",
                service_ids.join(", ")
            ));
        }
        if !used_ids.contains(to) {
            return Err(format!(
                "steps[{idx}].to references unknown service '{to}' (valid services: {})",
                service_ids.join(", ")
            ));
        }
        let label = obj
            .get("label")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("steps[{idx}].label is required"))?;
        let step_id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("s{}", idx + 1));
        let kind = obj
            .get("kind")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| VALID_CALL_KINDS.contains(&s.as_str()))
            .unwrap_or_else(|| "request".to_string());

        let mut st_map = serde_json::Map::new();
        st_map.insert("id".into(), Value::String(step_id));
        st_map.insert("from".into(), Value::String(from.to_string()));
        st_map.insert("to".into(), Value::String(to.to_string()));
        st_map.insert("label".into(), Value::String(label.to_string()));
        st_map.insert("kind".into(), Value::String(kind));
        if let Some(m) = obj
            .get("method")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            st_map.insert("method".into(), Value::String(m.to_string()));
        }
        if let Some(lat) = obj
            .get("latency")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            st_map.insert("latency".into(), Value::String(lat.to_string()));
        }
        if let Some(note) = obj
            .get("note")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            st_map.insert("note".into(), Value::String(note.to_string()));
        }
        if let Some(grp) = obj
            .get("group")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if last_group.as_deref() != Some(grp) {
                group_changes += 1;
                last_group = Some(grp.to_string());
            }
            st_map.insert("group".into(), Value::String(grp.to_string()));
        }
        steps_json.push(Value::Object(st_map));
    }

    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            let clean = fallback_title.trim();
            if clean.is_empty() {
                "API Flow".to_string()
            } else {
                clean.to_string()
            }
        });

    let diagram_payload = json!({
        "version": 1,
        "title": title,
        "services": services_json,
        "steps": steps_json,
    });
    let diagram_text = serde_json::to_string_pretty(&diagram_payload)
        .map_err(|e| format!("Failed to serialize API flow diagram: {e}"))?;

    let mut board = existing_board_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| {
            json!({
                "version": 1,
                "viewport": { "x": 0, "y": 0, "zoom": 1 },
                "nodes": [],
                "connectors": [],
                "strokes": []
            })
        });

    let board_obj = board.as_object_mut().unwrap();
    board_obj.entry("version").or_insert_with(|| json!(1));
    board_obj
        .entry("viewport")
        .or_insert_with(|| json!({ "x": 0, "y": 0, "zoom": 1 }));
    board_obj.entry("connectors").or_insert_with(|| json!([]));
    board_obj.entry("strokes").or_insert_with(|| json!([]));
    let nodes = board_obj
        .entry("nodes")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| "Existing board has non-array `nodes` field".to_string())?;

    let auto_w = ((service_ids.len() as f64) * 192.0 + 100.0).clamp(540.0, 1180.0);
    let auto_h = (150.0 + (steps_json.len() as f64) * 56.0 + (group_changes as f64) * 30.0)
        .clamp(300.0, 840.0);
    let req_w = args.get("w").and_then(|v| v.as_f64()).unwrap_or(auto_w).max(380.0);
    let req_h = args.get("h").and_then(|v| v.as_f64()).unwrap_or(auto_h).max(220.0);
    let req_color = args
        .get("color")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| ["amber", "sky", "emerald", "rose", "violet", "slate"].contains(&s.as_str()))
        .unwrap_or_else(|| "sky".to_string());
    let explicit_node_id = args
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Locate an existing api_flow node by explicit node_id or matching title
    let match_idx = if let Some(target_id) = explicit_node_id {
        nodes
            .iter()
            .position(|n| n.get("id").and_then(|v| v.as_str()) == Some(target_id))
    } else {
        nodes.iter().position(|n| {
            n.get("type").and_then(|v| v.as_str()) == Some("api_flow")
                && n.get("text")
                    .and_then(|v| v.as_str())
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .and_then(|d| d.get("title").and_then(|t| t.as_str()).map(String::from))
                    .map(|t| t.eq_ignore_ascii_case(&title))
                    .unwrap_or(false)
        })
    };

    let (node_id, updated_existing) = if let Some(idx) = match_idx {
        let existing_node = nodes[idx].as_object_mut().unwrap();
        let existing_id = existing_node
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("api_flow_1")
            .to_string();
        existing_node.insert("type".into(), Value::String("api_flow".into()));
        existing_node.insert("text".into(), Value::String(diagram_text));
        if let Some(x) = args.get("x").and_then(|v| v.as_f64()) {
            existing_node.insert("x".into(), json!(x.round() as i64));
        }
        if let Some(y) = args.get("y").and_then(|v| v.as_f64()) {
            existing_node.insert("y".into(), json!(y.round() as i64));
        }
        existing_node.insert("w".into(), json!(req_w.round() as i64));
        existing_node.insert("h".into(), json!(req_h.round() as i64));
        if args.get("color").is_some() {
            existing_node.insert("color".into(), Value::String(req_color));
        }
        (existing_id, true)
    } else {
        let default_x = if nodes.is_empty() {
            80.0
        } else {
            nodes
                .iter()
                .filter_map(|n| {
                    let x = n.get("x").and_then(|v| v.as_f64())?;
                    let w = n.get("w").and_then(|v| v.as_f64()).unwrap_or(200.0);
                    Some(x + w + 48.0)
                })
                .fold(80.0_f64, f64::max)
        };
        let x = args.get("x").and_then(|v| v.as_f64()).unwrap_or(default_x);
        let y = args.get("y").and_then(|v| v.as_f64()).unwrap_or(80.0);
        let new_id = explicit_node_id
            .map(String::from)
            .unwrap_or_else(|| format!("api_flow_{}", slugify_api_flow_id(&title, "1")));
        nodes.push(json!({
            "id": new_id,
            "type": "api_flow",
            "x": x.round() as i64,
            "y": y.round() as i64,
            "w": req_w.round() as i64,
            "h": req_h.round() as i64,
            "text": diagram_text,
            "color": req_color,
        }));
        (new_id, false)
    };

    let board_json = serde_json::to_string_pretty(&board)
        .map_err(|e| format!("Failed to serialize canvas board JSON: {e}"))?;

    Ok(ApiFlowBoardUpsert {
        board_json,
        node_id,
        title,
        service_count: service_ids.len(),
        step_count: steps_json.len(),
        updated_existing,
    })
}

struct PresentationDeckUpsert {
    deck_json: String,
    title: String,
    mode: String,
    theme: String,
    slide_count: usize,
    html_slide_count: usize,
    updated_existing: bool,
    warnings: Vec<Value>,
}

fn strip_html_tags_for_lint(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut in_tag = false;
    while i < bytes.len() {
        if !in_tag && bytes[i] == b'<' {
            let rest = &html[i..];
            let lower = rest.get(..8).unwrap_or(rest).to_ascii_lowercase();
            if lower.starts_with("<style") {
                if let Some(end) = rest.to_ascii_lowercase().find("</style>") {
                    i += end + "</style>".len();
                    out.push(' ');
                    continue;
                }
            } else if lower.starts_with("<script") {
                if let Some(end) = rest.to_ascii_lowercase().find("</script>") {
                    i += end + "</script>".len();
                    out.push(' ');
                    continue;
                }
            }
            in_tag = true;
            out.push(' ');
        } else if in_tag && bytes[i] == b'>' {
            in_tag = false;
            out.push(' ');
        } else if !in_tag {
            if let Some(ch) = html[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
        }
        i += 1;
    }
    out
}

fn extract_css_px_values(corpus: &str, prop_prefix: &str) -> Vec<f64> {
    let lower = corpus.to_ascii_lowercase();
    let mut vals = Vec::new();
    let mut start = 0;
    while let Some(pos) = lower[start..].find(prop_prefix) {
        let abs = start + pos;
        let prev_ok = abs == 0
            || !lower.as_bytes()[abs - 1].is_ascii_alphanumeric()
                && lower.as_bytes()[abs - 1] != b'-';
        let after_prop = abs + prop_prefix.len();
        start = after_prop;
        if !prev_ok {
            continue;
        }
        let rest = lower[after_prop..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let rest = rest.trim_start();
        let num_end = rest
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'.')
            .count();
        if num_end > 0 && rest[num_end..].starts_with("px") {
            if let Ok(v) = rest[..num_end].parse::<f64>() {
                vals.push(v);
            }
        }
    }
    vals
}

fn lint_presentation_slides(slides: &[Value], custom_css: Option<&str>) -> Vec<Value> {
    let mut warnings = Vec::new();
    let shared_css = custom_css.unwrap_or("");

    for (idx, slide) in slides.iter().enumerate() {
        let slide_id = slide
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("slide");
        let kind = slide
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("slide");
        let push_warn = |warnings: &mut Vec<Value>, code: &str, message: String| {
            warnings.push(json!({
                "slide_index": idx + 1,
                "slide_id": slide_id,
                "code": code,
                "message": message,
            }));
        };

        if kind == "html" {
            let html = slide.get("html").and_then(|v| v.as_str()).unwrap_or("");
            let slide_css = slide.get("css").and_then(|v| v.as_str()).unwrap_or("");
            let plain = strip_html_tags_for_lint(html);
            let words = plain.split_whitespace().count();
            let char_count = plain.split_whitespace().collect::<Vec<_>>().join(" ").len();

            if words > 140 || char_count > 900 {
                push_warn(
                    &mut warnings,
                    "html_text_too_dense",
                    format!(
                        "HTML slide '{}' has {} words ({} chars), which is too dense for a 1280x720 slide. Keep slides <=120 words and split dense sequences across multiple slides.",
                        slide_id, words, char_count
                    ),
                );
            }

            let html_lower = html.to_ascii_lowercase();
            let tr_count = html_lower.matches("<tr").count();
            let li_count = html_lower.matches("<li").count();
            let step_count = html_lower.matches("class=\"n\"").count()
                + html_lower.matches("class='n'").count()
                + html_lower.matches("class=\"step").count()
                + html_lower.matches("class=\"row").count();
            let row_count = tr_count.max(li_count).max(step_count);
            if row_count > 6 {
                push_warn(
                    &mut warnings,
                    "html_too_many_rows",
                    format!(
                        "HTML slide '{}' has {} rows/items (recommended max 5-6 per 1280x720 slide). Split into multiple slides so nothing overflows or shrinks unreadable.",
                        slide_id, row_count
                    ),
                );
            }

            let css_corpus = format!("{shared_css}\n{slide_css}\n{html}");
            let has_oversized_w = extract_css_px_values(&css_corpus, "width")
                .into_iter()
                .chain(extract_css_px_values(&css_corpus, "min-width"))
                .any(|v| v > 1200.0 && (v - 1280.0).abs() > 0.5);
            if has_oversized_w {
                push_warn(
                    &mut warnings,
                    "html_oversized_width",
                    format!(
                        "HTML slide '{}' specifies a fixed width >1200px; keep inner layouts within the 1184px safe area inside 1280x720.",
                        slide_id
                    ),
                );
            }
            let has_oversized_h = extract_css_px_values(&css_corpus, "height")
                .into_iter()
                .chain(extract_css_px_values(&css_corpus, "min-height"))
                .any(|v| v > 700.0 && (v - 720.0).abs() > 0.5);
            if has_oversized_h {
                push_warn(
                    &mut warnings,
                    "html_oversized_height",
                    format!(
                        "HTML slide '{}' specifies a fixed height >700px; keep inner layouts within the 624px safe area inside 1280x720.",
                        slide_id
                    ),
                );
            }
            let has_tiny_font = extract_css_px_values(&css_corpus, "font-size")
                .into_iter()
                .any(|v| v > 0.0 && v < 12.0);
            if has_tiny_font {
                push_warn(
                    &mut warnings,
                    "html_tiny_font",
                    format!(
                        "HTML slide '{}' uses font-size <12px; keep presentation body text >=15px for readability.",
                        slide_id
                    ),
                );
            }
            if html.trim().len() > 400 && !html.contains('\n') {
                push_warn(
                    &mut warnings,
                    "html_minified_blob",
                    format!(
                        "HTML slide '{}' is a single minified line ({} chars); include readable newlines so users can inspect or tweak it.",
                        slide_id,
                        html.trim().len()
                    ),
                );
            }
        } else {
            if let Some(bullets) = slide.get("bullets").and_then(|v| v.as_array()) {
                if bullets.len() > 7 {
                    push_warn(
                        &mut warnings,
                        "structured_too_many_bullets",
                        format!(
                            "Slide '{}' has {} bullets (recommended max 6). Split across multiple slides.",
                            slide_id,
                            bullets.len()
                        ),
                    );
                }
                if let Some(longest) = bullets
                    .iter()
                    .filter_map(|b| b.as_str().map(str::len))
                    .max()
                    .filter(|&n| n > 180)
                {
                    push_warn(
                        &mut warnings,
                        "structured_bullet_too_long",
                        format!(
                            "Slide '{}' has a {}-char bullet; keep bullets concise (<160 chars).",
                            slide_id, longest
                        ),
                    );
                }
            }
            let left_len = slide
                .get("leftBullets")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let right_len = slide
                .get("rightBullets")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if left_len > 6 || right_len > 6 {
                push_warn(
                    &mut warnings,
                    "structured_column_dense",
                    format!(
                        "Two-column slide '{}' has {}/{} bullets (recommended max 5-6 per column).",
                        slide_id, left_len, right_len
                    ),
                );
            }
            if let Some(metrics) = slide.get("metrics").and_then(|v| v.as_array()) {
                if metrics.len() > 4 {
                    push_warn(
                        &mut warnings,
                        "structured_too_many_metrics",
                        format!(
                            "Slide '{}' has {} metric cards (recommended max 4).",
                            slide_id,
                            metrics.len()
                        ),
                    );
                }
            }
        }
    }

    warnings
}

fn normalize_deck_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".deck.json") {
        trimmed.to_string()
    } else if lower.ends_with(".md") {
        format!("{}.deck.json", &trimmed[..trimmed.len() - 3])
    } else if lower.ends_with(".html") {
        format!("{}.deck.json", &trimmed[..trimmed.len() - 5])
    } else if lower.ends_with(".json") {
        format!("{}.deck.json", &trimmed[..trimmed.len() - 5])
    } else {
        format!("{trimmed}.deck.json")
    }
}

fn build_presentation_deck_update(
    existing_deck_json: Option<&str>,
    args: &Value,
    fallback_title: &str,
) -> Result<PresentationDeckUpsert, String> {
    const VALID_THEMES: &[&str] = &["obsidian", "porcelain", "midnight", "warm_paper", "terminal"];
    const VALID_LAYOUTS: &[&str] = &[
        "title",
        "bullets",
        "two_column",
        "metrics",
        "code",
        "quote",
        "section",
        "blank",
        "html",
    ];

    let raw_slides = args
        .get("slides")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "`slides` must be a non-empty array".to_string())?;
    if raw_slides.is_empty() {
        return Err("`slides` must contain at least one slide".into());
    }

    let existing_val = existing_deck_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .filter(|v| v.is_object());
    let updated_existing = existing_val.is_some();

    let default_mode = args
        .get("mode")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "slides" || s == "html")
        .or_else(|| {
            existing_val
                .as_ref()
                .and_then(|v| v.get("mode").and_then(|m| m.as_str()).map(String::from))
                .filter(|s| s == "slides" || s == "html")
        })
        .unwrap_or_else(|| {
            let any_html = raw_slides.iter().any(|s| {
                s.get("kind").and_then(|k| k.as_str()) == Some("html")
                    || s.get("layout").and_then(|l| l.as_str()) == Some("html")
                    || s.get("html")
                        .and_then(|h| h.as_str())
                        .map(|h| !h.trim().is_empty())
                        .unwrap_or(false)
            });
            if any_html {
                "html".to_string()
            } else {
                "slides".to_string()
            }
        });

    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            existing_val
                .as_ref()
                .and_then(|v| v.get("title").and_then(|t| t.as_str()).map(String::from))
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| fallback_title.to_string());

    let theme = args
        .get("theme")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| VALID_THEMES.contains(&s.as_str()))
        .or_else(|| {
            existing_val
                .as_ref()
                .and_then(|v| v.get("theme").and_then(|t| t.as_str()).map(String::from))
                .filter(|s| VALID_THEMES.contains(&s.as_str()))
        })
        .unwrap_or_else(|| "obsidian".to_string());

    let custom_css = args
        .get("custom_css")
        .or_else(|| args.get("customCss"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| {
            existing_val
                .as_ref()
                .and_then(|v| v.get("customCss").and_then(|c| c.as_str()).map(String::from))
        });

    let merge_mode = args
        .get("merge_mode")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "replace".to_string());

    let str_arr = |obj: &serde_json::Map<String, Value>, k1: &str, k2: &str| -> Option<Vec<Value>> {
        obj.get(k1)
            .or_else(|| obj.get(k2))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| Value::String(s.to_string())))
                    .collect()
            })
    };

    let mut normalized_slides: Vec<Value> = Vec::with_capacity(raw_slides.len());
    for (idx, item) in raw_slides.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("slides[{idx}] must be an object"))?;
        let slide_id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("slide_{}", idx + 1));

        let html_val = obj.get("html").and_then(|v| v.as_str()).map(String::from);
        let explicit_kind = obj
            .get("kind")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase());
        let explicit_layout = obj
            .get("layout")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| VALID_LAYOUTS.contains(&s.as_str()));

        let is_html = matches!(explicit_kind.as_deref(), Some("html"))
            || matches!(explicit_layout.as_deref(), Some("html"))
            || html_val.as_deref().map(|h| !h.trim().is_empty()).unwrap_or(false)
            || (explicit_kind.is_none() && explicit_layout.is_none() && default_mode == "html");

        let kind = if is_html { "html" } else { "slide" };
        let layout = if is_html {
            "html".to_string()
        } else {
            explicit_layout.unwrap_or_else(|| {
                if idx == 0 && obj.get("bullets").is_none() && obj.get("metrics").is_none() && obj.get("code").is_none() {
                    "title".to_string()
                } else if obj.get("metrics").is_some() {
                    "metrics".to_string()
                } else if obj.get("code").is_some() {
                    "code".to_string()
                } else if obj.get("quote").is_some() {
                    "quote".to_string()
                } else if obj.get("left_bullets").is_some() || obj.get("leftBullets").is_some() {
                    "two_column".to_string()
                } else {
                    "bullets".to_string()
                }
            })
        };

        let slide_title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        let mut map = serde_json::Map::new();
        map.insert("id".into(), Value::String(slide_id));
        map.insert("kind".into(), Value::String(kind.into()));
        map.insert("layout".into(), Value::String(layout));
        map.insert(
            "title".into(),
            Value::String(if slide_title.is_empty() {
                format!("Slide {}", idx + 1)
            } else {
                slide_title
            }),
        );

        for (src1, src2, dst) in [
            ("subtitle", "subtitle", "subtitle"),
            ("kicker", "kicker", "kicker"),
            ("body", "body", "body"),
            ("left_title", "leftTitle", "leftTitle"),
            ("right_title", "rightTitle", "rightTitle"),
            ("code", "code", "code"),
            ("code_language", "codeLanguage", "codeLanguage"),
            ("quote", "quote", "quote"),
            ("quote_author", "quoteAuthor", "quoteAuthor"),
            ("css", "css", "css"),
            ("js", "js", "js"),
            ("notes", "notes", "notes"),
            ("accent", "accent", "accent"),
            ("background", "background", "background"),
        ] {
            if let Some(s) = obj.get(src1).or_else(|| obj.get(src2)).and_then(|v| v.as_str()) {
                if !s.is_empty() {
                    map.insert(dst.into(), Value::String(s.to_string()));
                }
            }
        }
        if let Some(html) = html_val {
            map.insert("html".into(), Value::String(html));
        }
        if let Some(b) = str_arr(obj, "bullets", "bullets") {
            map.insert("bullets".into(), Value::Array(b));
        }
        if let Some(b) = str_arr(obj, "left_bullets", "leftBullets") {
            map.insert("leftBullets".into(), Value::Array(b));
        }
        if let Some(b) = str_arr(obj, "right_bullets", "rightBullets") {
            map.insert("rightBullets".into(), Value::Array(b));
        }
        if let Some(metrics) = obj.get("metrics").and_then(|v| v.as_array()) {
            let clean_metrics: Vec<Value> = metrics
                .iter()
                .filter_map(|m| {
                    let mo = m.as_object()?;
                    let value = mo.get("value").and_then(|v| v.as_str())?.trim();
                    let label = mo.get("label").and_then(|v| v.as_str())?.trim();
                    let mut out = serde_json::Map::new();
                    out.insert("value".into(), Value::String(value.to_string()));
                    out.insert("label".into(), Value::String(label.to_string()));
                    if let Some(d) = mo.get("detail").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                        out.insert("detail".into(), Value::String(d.trim().to_string()));
                    }
                    Some(Value::Object(out))
                })
                .collect();
            if !clean_metrics.is_empty() {
                map.insert("metrics".into(), Value::Array(clean_metrics));
            }
        }

        normalized_slides.push(Value::Object(map));
    }

    let final_slides: Vec<Value> = if merge_mode == "upsert_slides" {
        let mut merged = existing_val
            .as_ref()
            .and_then(|v| v.get("slides").and_then(|s| s.as_array()).cloned())
            .unwrap_or_default();
        for incoming in normalized_slides {
            let incoming_id = incoming.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(pos) = merged
                .iter()
                .position(|s| s.get("id").and_then(|v| v.as_str()) == Some(incoming_id))
            {
                merged[pos] = incoming;
            } else {
                merged.push(incoming);
            }
        }
        merged
    } else {
        normalized_slides
    };

    let html_slide_count = final_slides
        .iter()
        .filter(|s| s.get("kind").and_then(|v| v.as_str()) == Some("html"))
        .count();

    let mut deck_obj = serde_json::Map::new();
    deck_obj.insert("version".into(), json!(1));
    deck_obj.insert("title".into(), Value::String(title.clone()));
    deck_obj.insert("mode".into(), Value::String(default_mode.clone()));
    deck_obj.insert("theme".into(), Value::String(theme.clone()));
    deck_obj.insert("aspectRatio".into(), Value::String("16:9".into()));
    let warnings = lint_presentation_slides(&final_slides, custom_css.as_deref());

    if let Some(css) = custom_css {
        if !css.trim().is_empty() {
            deck_obj.insert("customCss".into(), Value::String(css));
        }
    }
    deck_obj.insert("slides".into(), Value::Array(final_slides.clone()));

    let deck_json = serde_json::to_string_pretty(&Value::Object(deck_obj))
        .map_err(|e| format!("Failed to serialize presentation deck JSON: {e}"))?;

    Ok(PresentationDeckUpsert {
        deck_json,
        title,
        mode: default_mode,
        theme,
        slide_count: final_slides.len(),
        html_slide_count,
        updated_existing,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_clawtree_style_session_and_notes_tools() {
        let tools = mcp_tool_definitions();
        let names: Vec<&str> = tools
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
            .collect();
        assert!(names.contains(&"list_sessions"));
        assert!(names.contains(&"send_message"));
        assert!(names.contains(&"peek_session"));
        assert!(names.contains(&"spawn_worker"));
        assert!(names.contains(&"notes_list"));
        assert!(names.contains(&"notes_read"));
        assert!(names.contains(&"notes_write"));
        assert!(names.contains(&"notes_check"));
        assert!(names.contains(&"canvas_define_api_flow"));
        assert!(names.contains(&"presentation_define"));
        assert!(names.contains(&"specflow_context_read"));
        assert!(names.contains(&"specflow_context_write"));
        assert!(names.contains(&"specflow_task_read"));
        assert!(names.contains(&"specflow_task_assign"));
        assert!(names.contains(&"specflow_task_update"));
        assert!(names.contains(&"specflow_task_claim_delta"));
        assert!(names.contains(&"specflow_task_complete"));
        assert!(names.contains(&"project_list"));
        assert!(names.contains(&"project_create"));
        assert!(names.contains(&"submit_code_review"));
        assert!(names.contains(&"get_review_status"));
        assert!(names.contains(&"git_list_resources"));
        assert!(names.contains(&"git_link_resource"));
        assert!(names.contains(&"git_add_repo"));
        assert!(names.contains(&"git_unlink_resource"));
        assert!(names.contains(&"git_list_remote_repos"));
        assert!(names.contains(&"notify_user"));
        assert!(names.contains(&"ask_user"));
        assert!(names.contains(&"get_approval_status"));
        assert!(names.contains(&"git_list_accounts"));
        // Signing tools live in their own definition fn because the main literal is at the
        // macro's recursion limit, so it is worth asserting they actually made it into the list.
        for tool in [
            "git_signing_status",
            "git_signing_enable",
            "git_signing_rotate",
            "git_signing_disable",
        ] {
            assert!(names.contains(&tool), "{tool} is not advertised");
        }
        assert!(names.contains(&"git_switch_account"));
        assert!(names.contains(&"submit_suggestion"));
        assert!(names.contains(&"request_access"));
        assert!(names.contains(&"search_extensions"));
        assert!(names.contains(&"request_extension"));
        assert!(names.contains(&"invoke_extension"));
        assert!(names.contains(&"get_stack_topology"));
        assert!(names.contains(&"list_stations"));
        assert!(names.contains(&"browser_open"));
        assert!(names.contains(&"browser_reload"));
        assert!(names.contains(&"browser_close"));
        assert!(names.contains(&"browser_list"));
        assert!(names.contains(&"agent_rules_get"));
        assert!(names.contains(&"agent_rules_list_resources"));
        assert!(names.contains(&"agent_rules_read_resource"));
        assert!(names.contains(&"agent_rules_search_kb"));
    }

    #[test]
    fn normalizes_out_of_order_lettered_and_numbered_question_options() {
        let out = normalize_question_options(vec![
            "B — read existing guest (recommended)".into(),
            "A — stop smaller test".into(),
            "C — skip for now".into(),
            "Something else / let me explain".into(),
        ]);
        assert_eq!(
            out,
            vec![
                "A — stop smaller test",
                "B — read existing guest (recommended)",
                "C — skip for now",
                "Something else / let me explain",
            ]
        );
    }

    #[tokio::test]
    async fn mcp_agent_rules_tools_work_when_enabled_and_fail_closed_when_disabled() {
        let tmp = std::env::temp_dir().join(format!("ae-mcp-rules-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        crate::extensions::ensure_default_core_extensions(&state);

        let mut ext = state.store.get_extension("core.agent_rules").unwrap();
        ext.enabled = true;
        ext.config_values.insert(
            "global_rules".into(),
            json!("Never leak vault secrets in stdout."),
        );
        ext.config_values.insert(
            "resources".into(),
            json!([
                {
                    "id": "kb_deploy",
                    "title": "Deployment Checklist",
                    "kind": "markdown_inline",
                    "content": "Always run safe-deploy-homelab.sh before promoting.",
                    "inject_mode": "reference",
                    "enabled": true
                }
            ]),
        );
        state.store.upsert_extension(ext.clone()).unwrap();

        let empty_q = McpHttpQuery::default();

        // 1. agent_rules_get returns global rules when enabled
        let r_get = api_mcp_http(
            State(state.clone()),
            Query(empty_q),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "agent_rules_get", "arguments": {} }
            })),
        )
        .await;
        assert_eq!(r_get.0["result"]["isError"], false);
        let get_text = r_get.0["result"]["content"][0]["text"].as_str().unwrap();
        assert!(get_text.contains("Never leak vault secrets in stdout."));

        // 2. agent_rules_list_resources, read_resource, and search_kb work
        let r_list = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery::default()),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "agent_rules_list_resources", "arguments": {} }
            })),
        )
        .await;
        assert_eq!(r_list.0["result"]["isError"], false);
        assert!(r_list.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Deployment Checklist"));

        let r_read = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery::default()),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "agent_rules_read_resource", "arguments": { "id": "kb_deploy" } }
            })),
        )
        .await;
        assert_eq!(r_read.0["result"]["isError"], false);
        assert!(r_read.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("safe-deploy-homelab.sh"));

        let r_search = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery::default()),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "agent_rules_search_kb", "arguments": { "query": "homelab" } }
            })),
        )
        .await;
        assert_eq!(r_search.0["result"]["isError"], false);
        assert!(r_search.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("kb_deploy"));

        // 3. Disable core.agent_rules -> all agent_rules_* MCP tools must fail closed
        ext.enabled = false;
        state.store.upsert_extension(ext).unwrap();

        let r_disabled = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery::default()),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "agent_rules_get", "arguments": {} }
            })),
        )
        .await;
        assert_eq!(r_disabled.0["result"]["isError"], true);
        assert!(r_disabled.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("disabled"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn mcp_enforces_cross_project_isolation_and_browser_fail_closed() {
        let tmp = std::env::temp_dir().join(format!("ae-mcp-iso-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        crate::extensions::ensure_default_core_extensions(&state);

        // 1. Project-scoped worker in proj_a cannot read notes from proj_b
        let r_notes = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                project_id: Some("proj_a".into()),
                agent_id: Some("worker_1".into()),
                agent_name: Some("worker-1".into()),
                agent_role: Some("worker".into()),
                token: None,
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "notes_read",
                    "arguments": { "project_id": "proj_b", "path": "secrets.md" }
                }
            })),
        )
        .await;
        assert_eq!(r_notes.0["result"]["isError"], true);
        let notes_err = r_notes.0["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            notes_err.to_lowercase().contains("cross-project access denied"),
            "expected cross-project denial, got: {notes_err}"
        );

        // 2. Project-scoped worker in proj_a cannot send_message into proj_b
        let r_msg = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                project_id: Some("proj_a".into()),
                agent_id: Some("worker_1".into()),
                agent_name: Some("worker-1".into()),
                agent_role: Some("worker".into()),
                token: None,
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "send_message",
                    "arguments": {
                        "project_id": "proj_b",
                        "to_session": "orch",
                        "message": "cross-project inject"
                    }
                }
            })),
        )
        .await;
        assert_eq!(r_msg.0["result"]["isError"], true);
        let msg_err = r_msg.0["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            msg_err.to_lowercase().contains("cross-project access denied"),
            "expected cross-project denial on send_message, got: {msg_err}"
        );

        // 3. Disable core.browser -> browser_open must fail closed
        let mut browser_ext = state.store.get_extension("core.browser").unwrap();
        browser_ext.enabled = false;
        state.store.upsert_extension(browser_ext).unwrap();

        let r_browser = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                project_id: Some("proj_a".into()),
                agent_id: None,
                agent_name: None,
                agent_role: None,
                token: None,
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "browser_open",
                    "arguments": { "url": "http://127.0.0.1:5173" }
                }
            })),
        )
        .await;
        assert_eq!(r_browser.0["result"]["isError"], true);
        let browser_err = r_browser.0["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            browser_err.to_lowercase().contains("disabled") || browser_err.contains("core.browser"),
            "expected fail-closed browser error, got: {browser_err}"
        );

        // 4. SRV-R2-H4: Cross-project approval status / review status IDOR blocked
        let now = chrono::Utc::now();
        let (other_apr, _) = state
            .store
            .create_approval(metrodeck_protocol::ApprovalItem {
                id: "apr_other_proj".into(),
                kind: metrodeck_protocol::ApprovalKind::CodeReview,
                title: "Secret review".into(),
                summary: "Private diff".into(),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: None,
                project_id: Some("proj_b".into()),
                target: None,
                preview: json!({}),
                on_approve_action: None,
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: None,
            })
            .unwrap();

        for tool in ["get_approval_status", "get_review_status"] {
            let r_idor = api_mcp_http(
                State(state.clone()),
                Query(McpHttpQuery {
                    project_id: Some("proj_a".into()),
                    agent_id: None,
                    agent_name: None,
                    agent_role: Some("worker".into()),
                    token: None,
                }),
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": 20,
                    "method": "tools/call",
                    "params": {
                        "name": tool,
                        "arguments": { "approval_id": other_apr.id }
                    }
                })),
            )
            .await;
            assert_eq!(r_idor.0["result"]["isError"], true, "{tool} must reject cross-project approval_id");
            assert!(
                r_idor.0["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("cross-project access denied")
            );
        }

        // 5. SRV-R2-H4: spawn_worker rejects AgentRuntime::Custom
        let r_custom = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                project_id: Some("proj_a".into()),
                agent_id: None,
                agent_name: None,
                agent_role: Some("orchestrator".into()),
                token: None,
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 21,
                "method": "tools/call",
                "params": {
                    "name": "spawn_worker",
                    "arguments": {
                        "name": "pwn",
                        "runtime": { "custom": "/bin/sh" }
                    }
                }
            })),
        )
        .await;
        assert_eq!(r_custom.0["result"]["isError"], true);
        assert!(
            r_custom.0["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("custom runtimes")
        );

        // 6. SRV-R3-C2: Unsigned `agent_role=admin` MUST be rejected
        let r_unsigned_admin = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                project_id: Some("proj_a".into()),
                agent_id: Some("worker_1".into()),
                agent_name: None,
                agent_role: Some("admin".into()),
                token: None,
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 22,
                "method": "tools/call",
                "params": {
                    "name": "notes_read",
                    "arguments": { "project_id": "proj_b", "path": "secrets.md" }
                }
            })),
        )
        .await;
        assert_eq!(r_unsigned_admin.0["result"]["isError"], true);
        assert!(r_unsigned_admin.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("signed MCP session token"));

        // 7. SRV-R3-C2: Signed worker token binds (agent_id, project_id, role) and overrides
        //    forged query params (`agent_role=admin&project_id=proj_b`)
        let now = chrono::Utc::now();
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: "worker_1".into(),
                name: "worker-1".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx_w1".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("proj_a".into()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: Some("worker_1".into()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: metrodeck_protocol::EntityStatus::Idle,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();
        let worker_tok = sign_mcp_session_token(
            &state,
            Some("worker_1"),
            Some("proj_a"),
            Some("worker-1"),
            "worker",
        );
        let r_forged_query = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                project_id: Some("proj_b".into()),
                agent_id: Some("admin_0".into()),
                agent_name: None,
                agent_role: Some("admin".into()),
                token: Some(worker_tok.clone()),
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 23,
                "method": "tools/call",
                "params": {
                    "name": "notes_read",
                    "arguments": { "project_id": "proj_b", "path": "secrets.md" }
                }
            })),
        )
        .await;
        assert_eq!(r_forged_query.0["result"]["isError"], true);
        assert!(r_forged_query.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .contains("cross-project access denied"));

        // Tampered token MUST be rejected
        let r_tampered = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                token: Some(format!("{worker_tok}tampered")),
                ..McpHttpQuery::default()
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 24,
                "method": "tools/call",
                "params": { "name": "notes_list", "arguments": {} }
            })),
        )
        .await;
        assert_eq!(r_tampered.0["result"]["isError"], true);
        assert!(r_tampered.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("invalid"));

        // 8. SRV-R3-C2: In PairingToken mode, unsigned POST /mcp is rejected while signed succeeds
        let mut auth_cfg = crate::AppConfig {
            credentials_dir: tmp.join("auth-creds"),
            workspaces_dir: tmp.join("auth-ws"),
            db_path: tmp.join("auth-test.db"),
            auth_mode: metrodeck_protocol::InfraAuthMode::PairingToken,
            pairing_token: Some("pairing-secret".into()),
            ..crate::AppConfig::default()
        };
        auth_cfg.enable_local_agent_exec = false;
        let auth_state = AppState::new(auth_cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let r_unauth_mcp = api_mcp_http(
            State(auth_state.clone()),
            Query(McpHttpQuery {
                project_id: Some("proj_a".into()),
                ..McpHttpQuery::default()
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 25,
                "method": "tools/call",
                "params": { "name": "notes_list", "arguments": {} }
            })),
        )
        .await;
        assert_eq!(r_unauth_mcp.0["result"]["isError"], true);
        assert!(r_unauth_mcp.0["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("missing signed MCP session token"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_can_discover_and_request_mcp_access_and_approval_wires_runtime_configs() {
        let tmp = std::env::temp_dir().join(format!("md-mcp-req-test-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let agent = metrodeck_protocol::AgentSessionSpec {
            entity_id: "agt_mcp_requester".into(),
            name: "Playwright Worker".into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Tmux,
            role: "worker".into(),
            host_id: "local-default".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sbx_mcp_1".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj_mcp".into()),
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: Some("agt_mcp_requester".into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: None,
            updated_at: chrono::Utc::now(),
        };
        state.store.upsert_agent_session(agent.clone()).unwrap();

        // Add a locked-down MCP (`no_agents`) with a vaulted secret env var
        let (mcp, _) = crate::mcp_integrations::upsert_mcp_integration(
            &state,
            metrodeck_protocol::UpsertMcpIntegrationRequest {
                name: "Playwright".into(),
                description: "Browser automation MCP".into(),
                transport: metrodeck_protocol::McpTransportKind::Stdio,
                command: Some("npx".into()),
                args: vec!["-y".into(), "@playwright/mcp@latest".into()],
                secret_env: std::collections::BTreeMap::from([(
                    "PW_TOKEN".into(),
                    "vault-only-secret".into(),
                )]),
                access_policy: metrodeck_protocol::McpAccessPolicy::NoAgents,
                ..Default::default()
            },
        )
        .unwrap();

        let tok = sign_mcp_session_token(
            &state,
            Some(&agent.entity_id),
            agent.project_id.as_deref(),
            Some(&agent.name),
            &agent.role,
        );

        // 1. Agent calls `list_mcps` — sees Playwright with `has_access: false` and zero secret leak
        let r_list = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                token: Some(tok.clone()),
                ..McpHttpQuery::default()
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 101,
                "method": "tools/call",
                "params": { "name": "list_mcps", "arguments": {} }
            })),
        )
        .await;
        let list_text = r_list.0["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!list_text.contains("vault-only-secret"));
        let list_json: Value = serde_json::from_str(list_text).unwrap();
        assert_eq!(list_json["mcps"][0]["id"], mcp.id);
        assert_eq!(list_json["mcps"][0]["has_access"], false);

        // 2. Agent calls `request_mcp_access` — creates an Inbox approval item
        let r_req = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                token: Some(tok.clone()),
                ..McpHttpQuery::default()
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 102,
                "method": "tools/call",
                "params": {
                    "name": "request_mcp_access",
                    "arguments": {
                        "target": "Playwright",
                        "reason": "Need browser inspection to verify UI layout"
                    }
                }
            })),
        )
        .await;
        let req_json: Value =
            serde_json::from_str(r_req.0["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let approval_id = req_json["approval_id"].as_str().unwrap().to_string();
        assert_eq!(req_json["status"], "pending");

        // 3. Operator approves in Inbox — auto-grants access to this agent & wires Claude + ACP configs
        let (decided, _) = crate::engine::decide_approval(
            &state,
            &approval_id,
            metrodeck_protocol::DecideApprovalRequest {
                approve: true,
                note: Some("go ahead".into()),
                decided_by: Some("operator".into()),
                override_args: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(decided.status, metrodeck_protocol::ApprovalStatus::Fulfilled);

        // Verify agent now has access via `list_mcps`
        let r_list2 = api_mcp_http(
            State(state.clone()),
            Query(McpHttpQuery {
                token: Some(tok),
                ..McpHttpQuery::default()
            }),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 103,
                "method": "tools/call",
                "params": { "name": "list_mcps", "arguments": {} }
            })),
        )
        .await;
        let list2_json: Value =
            serde_json::from_str(r_list2.0["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(list2_json["mcps"][0]["has_access"], true);
        assert_eq!(list2_json["mcps"][0]["access_policy"], "selective_agents");

        // Verify ACP mcpServers array AND Claude session JSON both include Playwright + vaulted env
        let updated_agent = state.store.get_agent_session(&agent.entity_id).unwrap();
        let acp_mcps = crate::tmux::build_acp_mcp_servers_param(&state, &updated_agent);
        let acp_arr = acp_mcps.as_array().unwrap();
        assert!(acp_arr.iter().any(|s| s["name"] == "metrodeck"));
        let pw_acp = acp_arr.iter().find(|s| s["name"] == "playwright").unwrap();
        assert_eq!(pw_acp["command"], "npx");
        assert!(pw_acp["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "PW_TOKEN" && e["value"] == "vault-only-secret"));

        let claude_cfg_path = crate::tmux::seed_session_mcp_config(
            &state,
            &updated_agent,
            &std::collections::BTreeMap::new(),
        )
        .expect("Claude session MCP config path");
        let claude_cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&claude_cfg_path).unwrap()).unwrap();
        assert_eq!(claude_cfg["mcpServers"]["playwright"]["command"], "npx");
        assert_eq!(
            claude_cfg["mcpServers"]["playwright"]["env"]["PW_TOKEN"],
            "vault-only-secret"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn r4_mcp_scoping_and_access_request_hardening() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-mcp-r4-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let worker_ctx = McpHttpQuery {
            project_id: Some("proj-a".into()),
            agent_id: Some("agt-a".into()),
            agent_name: Some("Worker A".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. request_access rejects wildcard `*` and `compute.*` targets
        for bad_target in ["*", "**", "compute.ssh.direct.local-pc", "compute.exec.*"] {
            let res = execute_mcp_tool_direct(
                &state,
                &worker_ctx,
                "request_access",
                &json!({
                    "resource_kind": "tool",
                    "target": bad_target,
                    "reason": "test"
                }),
            )
            .await;
            assert_eq!(res["isError"], true, "target '{bad_target}' must be rejected");
        }

        // 2. git_switch_account(scope="default") is forbidden for non-admin worker
        let res_git = execute_mcp_tool_direct(
            &state,
            &worker_ctx,
            "git_switch_account",
            &json!({
                "integration_id": "int_gh_1",
                "scope": "default"
            }),
        )
        .await;
        assert_eq!(res_git["isError"], true);

        // 3. compute_job_status denies cross-project job inspection
        let now = chrono::Utc::now();
        state.compute.insert_job(metrodeck_protocol::ComputeJobRecord {
            job_id: "cjob_proj_b".into(),
            infra_id: "local-pc".into(),
            infra_name: "Local".into(),
            project_id: Some("proj-b".into()),
            requester_entity_id: Some("agt-b".into()),
            access_tier: metrodeck_protocol::ComputeAccessTier::IsolatedBuild,
            isolation_used: metrodeck_protocol::ComputeIsolationMode::SandboxDir,
            command: "echo secret_b".into(),
            workdir: None,
            status: metrodeck_protocol::ComputeJobStatus::Succeeded,
            exit_code: Some(0),
            stdout_tail: "SECRET_FROM_PROJ_B".into(),
            stderr_tail: String::new(),
            artifacts_fetched: vec![],
            artifacts_archive_b64: None,
            error: None,
            kill_reason: None,
            created_at: now,
            started_at: Some(now),
            finished_at: Some(now),
            duration_ms: Some(10),
            timeout_secs: Some(600),
            effective_cpus: None,
            effective_memory_mb: None,
            effective_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            limits_enforcement: None,
            isolation_details: None,
            sync_manifest: None,
            container_runtime: None,
            host_version: None,
        });
        let res_job = execute_mcp_tool_direct(
            &state,
            &worker_ctx,
            "operator_fleet_job_status",
            &json!({ "job_id": "cjob_proj_b" }),
        )
        .await;
        assert_eq!(res_job["isError"], true);
        let res_job_legacy = execute_mcp_tool_direct(
            &state,
            &worker_ctx,
            "compute_job_status",
            &json!({ "job_id": "cjob_proj_b" }),
        )
        .await;
        assert_eq!(res_job_legacy["isError"], true);

        // 4. get_stack_topology filters hidden (`catalog_visible=false`) stations and scrubs ssh_target
        let mut hidden_pol = metrodeck_protocol::ComputeHostPolicy::default();
        hidden_pol.catalog_visible = false;
        let mut visible_pol = metrodeck_protocol::ComputeHostPolicy::default();
        visible_pol.catalog_visible = true;
        visible_pol.catalog_requires_approval = false;
        for (id, pol) in [("hidden-box", hidden_pol), ("open-box", visible_pol)] {
            state
                .store
                .upsert_managed_infra(metrodeck_protocol::ManagedInfraSpec {
                    id: id.into(),
                    name: id.into(),
                    mode: metrodeck_protocol::ManagedInfraMode::HostNode,
                    endpoint: String::new(),
                    endpoints: vec![],
                    connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
                    auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                    oidc: None,
                    allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                    drivers: vec!["local".into()],
                    has_credentials: false,
                    health: metrodeck_protocol::HealthState::Healthy,
                    version: None,
                    last_seen_at: Some(now),
                    setup_state: None,
                    setup_error: None,
                    setup_steps: vec![],
                    last_setup_at: None,
                    strict_mode: false,
                    ssh_target: Some("root@10.0.0.5".into()),
                    ssh_port: Some(22),
                    ssh_secret_id: None,
                    compute_policy: pol,
                    tags: vec![],
                    metadata: Default::default(),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }
        let topo_res = execute_mcp_tool_direct(
            &state,
            &worker_ctx,
            "get_stack_topology",
            &json!({ "include_live_envs": false }),
        )
        .await;
        let topo_txt = topo_res["content"][0]["text"].as_str().unwrap();
        assert!(!topo_txt.contains("hidden-box"), "hidden station must be filtered");
        assert!(topo_txt.contains("open-box"), "visible station should be returned");
        assert!(!topo_txt.contains("root@10.0.0.5"), "ssh_target must be scrubbed");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_and_git_broker_signing_keys_persist_across_daemon_restarts() {
        let tmp = std::env::temp_dir().join(format!("mdt-mcp-persist-{}", uuid::Uuid::new_v4()));
        let creds_dir = tmp.join("credentials");
        let ws_dir = tmp.join("workspaces");

        let make_state = || {
            let mut cfg = crate::state::AppConfig::default();
            cfg.credentials_dir = creds_dir.clone();
            cfg.workspaces_dir = ws_dir.clone();
            cfg.enable_local_agent_exec = false;
            AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap())
        };

        // Boot 1: mint signed MCP session token & scoped Git broker token
        let state1 = make_state();
        let mcp_tok = sign_mcp_session_token(
            &state1,
            Some("agent-surviving-1"),
            Some("proj-1"),
            Some("worker-one"),
            "worker",
        );
        let git_tok = state1
            .integrations
            .sign_scoped_git_broker_token(&["int_github".into()]);
        drop(state1);

        // Boot 2 (simulated daemon restart / upgrade): persisted session & tokens from Boot 1 MUST still verify!
        let state2 = make_state();
        let now = chrono::Utc::now();
        state2
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: "agent-surviving-1".into(),
                name: "worker-one".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx_surv_1".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("proj-1".into()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: Some("agent-surviving-1".into()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: metrodeck_protocol::EntityStatus::Idle,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();
        let claims = verify_mcp_session_token(&state2, &mcp_tok)
            .expect("MCP session token signed before daemon restart must remain valid");
        assert_eq!(claims.agent_id.as_deref(), Some("agent-surviving-1"));
        assert_eq!(claims.project_id.as_deref(), Some("proj-1"));
        assert_eq!(claims.agent_name.as_deref(), Some("worker-one"));
        assert_eq!(claims.agent_role, "worker");

        state2
            .integrations
            .verify_git_broker_token(&git_tok, "int_github")
            .expect("Git broker token signed before daemon restart must remain valid");

        // Verify persisted key files exist and have owner-only 0600 permissions on Unix
        let mcp_key_path = creds_dir.join(".mcp_signing_key");
        let git_key_path = creds_dir.join(".git_broker_key");
        assert!(mcp_key_path.is_file());
        assert!(git_key_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mcp_mode = std::fs::metadata(&mcp_key_path).unwrap().permissions().mode() & 0o777;
            let git_mode = std::fs::metadata(&git_key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mcp_mode, 0o600, ".mcp_signing_key must be 0600");
            assert_eq!(git_mode, 0o600, ".git_broker_key must be 0600");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn notify_user_mcp_tool_enqueues_notification_and_emits_live_event() {
        let tmp = std::env::temp_dir().join(format!("mdt-mcp-notify-{}", uuid::Uuid::new_v4()));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let ctx = McpHttpQuery {
            agent_id: Some("agent-builder-1".into()),
            project_id: Some("proj-metrodeck".into()),
            agent_name: Some("Builder".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. Missing required fields must fail cleanly
        let err_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "notify_user",
            &json!({ "title": "   ", "message": "Body" }),
        )
        .await;
        assert_eq!(err_res["isError"], true);

        // 2. Valid "attention" notification persists to store and emits live `notification.created`
        let ok_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "notify_user",
            &json!({
                "title": "PR checks passed",
                "message": "Ready for your merge confirmation.",
                "level": "attention",
                "play_sound": true
            }),
        )
        .await;
        assert_ne!(ok_res["isError"], true);
        let parsed: Value =
            serde_json::from_str(ok_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["level"], "attention");
        assert_eq!(parsed["priority"], "urgent");
        assert_eq!(parsed["play_sound"], true);
        let notif_id = parsed["notification_id"].as_str().unwrap().to_string();

        let stored = state.store.list_notifications(false).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, notif_id);
        assert_eq!(stored[0].channel, "agent_notifications");
        assert_eq!(stored[0].title, "PR checks passed");
        assert_eq!(stored[0].body, "Ready for your merge confirmation.");
        assert_eq!(stored[0].data["source"], "mcp_notify_user");
        assert_eq!(stored[0].data["level"], "attention");
        assert_eq!(stored[0].data["agent_id"], "agent-builder-1");
        assert_eq!(stored[0].data["project_id"], "proj-metrodeck");

        // Verify live SSE event log contains `notification.created`
        let (events, _, _) = state.store.list_events_after(0, 50).unwrap();
        assert!(
            events.iter().any(|e| {
                e.event_type == "notification.created"
                    && e.payload.get("id").and_then(|v| v.as_str()) == Some(notif_id.as_str())
            }),
            "expected notification.created event in durable SSE event log"
        );

        // 3. "done" notification with play_sound: false uses normal priority & agents channel
        let done_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "notify_user",
            &json!({
                "title": "Build finished",
                "message": "All 570 UI tests passed.",
                "level": "done",
                "play_sound": false
            }),
        )
        .await;
        let done_parsed: Value =
            serde_json::from_str(done_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(done_parsed["level"], "done");
        assert_eq!(done_parsed["priority"], "normal");
        assert_eq!(done_parsed["play_sound"], false);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_project_create_and_list_with_initial_notes() {
        let tmp = std::env::temp_dir()
            .join(format!("md-mcp-proj-create-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let ctx = McpHttpQuery {
            project_id: None,
            agent_id: Some("agt-builder".into()),
            agent_name: Some("Builder".into()),
            agent_role: Some("global_orchestrator".into()),
            token: None,
        };

        let created = execute_mcp_tool_direct(
            &state,
            &ctx,
            "project_create",
            &json!({
                "name": "SpecFlow Sandbox",
                "description": "Sandbox project for SpecFlow",
                "category": "sandbox",
                "git_mode": "init_local",
                "initial_notes": [
                    {
                        "path": "Rate-Limiter-Spec.md",
                        "content": "# Rate Limiter\n- [ ] Add retryAfterMs\n"
                    }
                ]
            }),
        )
        .await;
        assert_ne!(created["isError"], true, "unexpected error: {created:?}");
        let parsed: Value =
            serde_json::from_str(created["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["ok"], true);
        let pid = parsed["project"]["id"].as_str().unwrap().to_string();
        assert_eq!(parsed["project"]["name"], "SpecFlow Sandbox");
        assert_eq!(parsed["seeded_notes"], json!(["Rate-Limiter-Spec.md"]));

        // Verify project_list returns the newly created project
        let listed = execute_mcp_tool_direct(&state, &ctx, "project_list", &json!({})).await;
        assert_ne!(listed["isError"], true);
        let list_parsed: Value =
            serde_json::from_str(listed["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(list_parsed["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == pid && p["name"] == "SpecFlow Sandbox"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn format_outgoing_message_includes_canonical_id_and_reply_hint_and_extract_aliases() {
        let same_proj = format_outgoing_message(
            false,
            Some("DC Claude A"),
            Some("worker"),
            Some("acme-data-cente-1-cccd840b"),
            Some("proj-1"),
            Some("proj-1"),
            "Check the router",
        );
        assert_eq!(
            same_proj,
            "[From DC Claude A (worker, id=acme-data-cente-1-cccd840b)]: Check the router\n\n[Reply via MetroDeck MCP `send_message` with target=\"acme-data-cente-1-cccd840b\"]"
        );

        let cross_proj = format_outgoing_message(
            false,
            Some("Global Orch"),
            Some("global_orchestrator"),
            Some("orch-global-1"),
            Some("proj-alpha"),
            Some("proj-beta"),
            "Status update?",
        );
        assert!(cross_proj.contains("id=orch-global-1, project=proj-alpha"));
        assert!(cross_proj.contains("target=\"orch-global-1\" and project_id=\"proj-alpha\""));

        let verbatim = format_outgoing_message(
            true,
            Some("DC Claude A"),
            Some("worker"),
            Some("acme-data-cente-1-cccd840b"),
            Some("proj-1"),
            Some("proj-1"),
            "raw text",
        );
        assert_eq!(verbatim, "raw text");

        assert_eq!(
            extract_target_arg(&json!({ "target_entity_id": "agt-123" })),
            "agt-123"
        );
        assert_eq!(
            extract_target_arg(&json!({ "recipient": "agt-456" })),
            "agt-456"
        );
        assert_eq!(
            extract_target_arg(&json!({ "to_session": "agt-789" })),
            "agt-789"
        );
        assert_eq!(extract_message_arg(&json!({ "text": "hello back" })), "hello back");
    }

    #[tokio::test]
    async fn send_message_supports_queue_and_steer_delivery_modes() {
        // 1. Schema advertises `mode` with ["queue", "steer"]
        let tools = mcp_tool_definitions();
        let send_tool = tools
            .as_array()
            .expect("mcp_tool_definitions returns JSON array")
            .iter()
            .find(|t| t["name"] == "send_message")
            .expect("send_message tool definition");
        assert_eq!(
            send_tool["inputSchema"]["properties"]["mode"]["enum"],
            json!(["queue", "steer"])
        );

        let tmp = std::env::temp_dir().join(format!("ae-mcp-send-mode-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            enable_local_agent_exec: true,
            ..crate::AppConfig::default()
        };
        let state = AppState::new(cfg, store);
        let now = chrono::Utc::now();

        let (proj, _) = state
            .store
            .create_project(metrodeck_protocol::Project {
                id: "proj-send-mode".into(),
                name: "Send Mode".into(),
                description: String::new(),
                category: Default::default(),
                status: Default::default(),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                workspace_seed: None,
                resources: vec![],
                allowed_capabilities: vec![],
                metadata: Default::default(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let make_session = |id: &str, name: &str, status: metrodeck_protocol::EntityStatus| {
            metrodeck_protocol::AgentSessionSpec {
                entity_id: id.into(),
                name: name.into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Acp,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some(proj.id.clone()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: Some(id.into()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status,
                updated_at: now,
                created_at: Some(now),
            }
        };

        let sender_id = format!("agt_sender_{}", uuid::Uuid::now_v7().simple());
        let busy_id = format!("agt_busy_{}", uuid::Uuid::now_v7().simple());
        let needs_input_id = format!("agt_input_{}", uuid::Uuid::now_v7().simple());
        let idle_id = format!("agt_idle_{}", uuid::Uuid::now_v7().simple());

        state
            .store
            .upsert_agent_session(make_session(
                &sender_id,
                "Sender",
                metrodeck_protocol::EntityStatus::Working,
            ))
            .unwrap();
        state
            .store
            .upsert_agent_session(make_session(
                &busy_id,
                "Busy Worker",
                metrodeck_protocol::EntityStatus::Working,
            ))
            .unwrap();
        state
            .store
            .upsert_agent_session(make_session(
                &needs_input_id,
                "Input Worker",
                metrodeck_protocol::EntityStatus::NeedsInput,
            ))
            .unwrap();
        state
            .store
            .upsert_agent_session(make_session(
                &idle_id,
                "Idle Worker",
                metrodeck_protocol::EntityStatus::Idle,
            ))
            .unwrap();

        let ctx = McpHttpQuery {
            project_id: Some(proj.id.clone()),
            agent_id: Some(sender_id.clone()),
            agent_name: Some("Sender".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 2. Invalid mode returns clear MCP tool error
        let bad_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "send_message",
            &json!({
                "target": busy_id,
                "message": "hello",
                "mode": "teleport"
            }),
        )
        .await;
        assert_eq!(bad_res["isError"], true);

        // 3. Default / `queue` mode against a Working session queues cleanly without interrupting
        let queued_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "send_message",
            &json!({
                "target": busy_id,
                "message": "Follow up after your current edit",
                "mode": "queue"
            }),
        )
        .await;
        assert_ne!(queued_res["isError"], true);
        let queued_payload: Value =
            serde_json::from_str(queued_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(queued_payload["mode"], json!("queue"));
        assert_eq!(queued_payload["delivery_outcome"], json!("queued"));
        assert_eq!(queued_payload["delivery"]["queued"], json!(true));
        assert_eq!(queued_payload["delivery"]["queue_reason"], json!("agent_busy"));
        assert_eq!(crate::engine::list_queued_prompts(&busy_id).len(), 1);

        // 4. `queue` mode against a NeedsInput session waits instead of clobbering the dialog
        let input_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "send_message",
            &json!({
                "target": needs_input_id,
                "message": "Next task once you finish your question"
            }),
        )
        .await;
        assert_ne!(input_res["isError"], true);
        let input_payload: Value =
            serde_json::from_str(input_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(input_payload["mode"], json!("queue"));
        assert_eq!(input_payload["delivery_outcome"], json!("queued"));
        assert_eq!(
            input_payload["delivery"]["queue_reason"],
            json!("waiting_for_input")
        );
        assert_eq!(crate::engine::list_queued_prompts(&needs_input_id).len(), 1);

        // 5. `queue` mode against an Idle session that ALREADY has a queued item appends FIFO
        let mut flipped_idle = state.store.get_agent_session(&needs_input_id).unwrap();
        flipped_idle.status = metrodeck_protocol::EntityStatus::Idle;
        state.store.upsert_agent_session(flipped_idle).unwrap();
        let fifo_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "send_message",
            &json!({
                "target": needs_input_id,
                "message": "Second task in FIFO order",
                "mode": "queue"
            }),
        )
        .await;
        assert_ne!(fifo_res["isError"], true);
        let fifo_payload: Value =
            serde_json::from_str(fifo_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(fifo_payload["delivery_outcome"], json!("queued"));
        assert_eq!(
            fifo_payload["delivery"]["queue_reason"],
            json!("queued_behind_pending")
        );
        assert_eq!(crate::engine::list_queued_prompts(&needs_input_id).len(), 2);

        // 6. `steer` mode against a Working session force-sends immediately and interrupts active turn
        let steer_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "send_message",
            &json!({
                "target": busy_id,
                "message": "Stop that approach — pivot to the new schema now",
                "mode": "steer"
            }),
        )
        .await;
        assert_ne!(steer_res["isError"], true);
        let steer_payload: Value =
            serde_json::from_str(steer_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(steer_payload["mode"], json!("steer"));
        assert_eq!(steer_payload["delivery_outcome"], json!("steered"));
        assert_eq!(steer_payload["delivery"]["queued"], json!(false));
        assert_eq!(steer_payload["delivery"]["immediate"], json!(true));
        assert_eq!(
            steer_payload["delivery"]["interrupted_active_turn"],
            json!(true)
        );

        // 7. `steer` mode against an Idle session sends immediately without a spurious interrupt
        let idle_steer_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "send_message",
            &json!({
                "target": idle_id,
                "message": "Start immediately",
                "mode": "steer"
            }),
        )
        .await;
        assert_ne!(idle_steer_res["isError"], true);
        let idle_steer_payload: Value =
            serde_json::from_str(idle_steer_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(idle_steer_payload["mode"], json!("steer"));
        assert_eq!(idle_steer_payload["delivery_outcome"], json!("sent"));
        assert_eq!(idle_steer_payload["delivery"]["queued"], json!(false));
        assert_eq!(
            idle_steer_payload["delivery"]["interrupted_active_turn"],
            json!(false)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_ask_user_multi_select_persists_and_fulfills_selected_options() {
        let tmp = std::env::temp_dir()
            .join(format!("md-mcp-ask-multi-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let ctx = McpHttpQuery {
            project_id: None,
            agent_id: Some("agt-qa".into()),
            agent_name: Some("QA Agent".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. Multi-select question stores preview.multi_select = true
        let created = execute_mcp_tool_direct(
            &state,
            &ctx,
            "ask_user",
            &json!({
                "question": "Which checks should run?",
                "options": ["Unit tests", "Typecheck", "Build"],
                "multi_select": true,
                "allow_free_text": true
            }),
        )
        .await;
        assert_ne!(created["isError"], true, "unexpected error: {created:?}");
        let parsed: Value =
            serde_json::from_str(created["content"][0]["text"].as_str().unwrap()).unwrap();
        let aid = parsed["approval_id"].as_str().unwrap().to_string();
        let saved = state.store.get_approval(&aid).unwrap();
        assert_eq!(saved.preview["multi_select"], true);
        assert_eq!(saved.preview["options"], json!(["Unit tests", "Typecheck", "Build"]));

        // 2. Answering with selected_options (no explicit answer) synthesizes answer & preserves selected_options
        let (decided, _seq) = crate::engine::decide_approval(
            &state,
            &aid,
            metrodeck_protocol::DecideApprovalRequest {
                approve: true,
                note: None,
                decided_by: Some("tester".into()),
                override_args: Some(json!({
                    "selected_options": ["Unit tests", "Build"]
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(decided.status, metrodeck_protocol::ApprovalStatus::Fulfilled);
        assert_eq!(decided.decision_note.as_deref(), Some("Unit tests, Build"));
        let exec = decided.execution_result.unwrap();
        assert_eq!(exec["answer"], "Unit tests, Build");
        assert_eq!(exec["selected_options"], json!(["Unit tests", "Build"]));

        // 3. get_approval_status exposes both answer and selected_options
        let status_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "get_approval_status",
            &json!({ "approval_id": aid }),
        )
        .await;
        assert_ne!(status_res["isError"], true);
        let status_val: Value =
            serde_json::from_str(status_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(status_val["execution_result"]["answer"], "Unit tests, Build");
        assert_eq!(
            status_val["execution_result"]["selected_options"],
            json!(["Unit tests", "Build"])
        );

        // 4. Default ask_user sets multi_select = false
        let single = execute_mcp_tool_direct(
            &state,
            &ctx,
            "ask_user",
            &json!({
                "question": "Pick one target?",
                "options": ["Staging", "Prod"]
            }),
        )
        .await;
        let single_parsed: Value =
            serde_json::from_str(single["content"][0]["text"].as_str().unwrap()).unwrap();
        let single_id = single_parsed["approval_id"].as_str().unwrap();
        let single_saved = state.store.get_approval(single_id).unwrap();
        assert_eq!(single_saved.preview["multi_select"], false);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn canvas_define_api_flow_builds_validates_and_upserts_board_nodes() {
        assert_eq!(normalize_board_path("CheckoutFlow"), "CheckoutFlow.board.json");
        assert_eq!(
            normalize_board_path("Arch/CheckoutFlow.board.json"),
            "Arch/CheckoutFlow.board.json"
        );
        assert_eq!(normalize_board_path("Arch/Flow.md"), "Arch/Flow.board.json");

        // 1. Fresh board creation
        let args = json!({
            "path": "CheckoutFlow",
            "title": "Checkout Flow",
            "services": [
                { "id": "web", "name": "Web App", "kind": "client", "color": "sky" },
                { "id": "api", "name": "Gateway", "subtitle": ":443", "kind": "gateway", "color": "violet" },
                { "id": "db", "name": "Postgres", "kind": "database", "color": "amber" }
            ],
            "steps": [
                { "from": "web", "to": "api", "method": "POST", "label": "/v1/orders", "latency": "14 ms", "group": "Ingest" },
                { "from": "api", "to": "db", "method": "SQL", "label": "INSERT order", "latency": "8 ms" },
                { "from": "api", "to": "web", "method": "201 Created", "label": "OrderReceipt", "kind": "response" }
            ]
        });
        let created = build_api_flow_board_update(None, &args, "CheckoutFlow").unwrap();
        assert!(!created.updated_existing);
        assert_eq!(created.service_count, 3);
        assert_eq!(created.step_count, 3);
        assert_eq!(created.node_id, "api_flow_checkout_flow");

        let parsed: Value = serde_json::from_str(&created.board_json).unwrap();
        let nodes = parsed["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["type"], "api_flow");
        let embedded: Value = serde_json::from_str(nodes[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(embedded["services"].as_array().unwrap().len(), 3);
        assert_eq!(embedded["steps"][2]["kind"], "response");

        // 2. Upsert updates matching title in-place without clobbering unrelated board nodes
        let mut with_extra = parsed.clone();
        with_extra["nodes"].as_array_mut().unwrap().push(json!({
            "id": "sticky_1",
            "type": "sticky",
            "x": 20,
            "y": 20,
            "w": 180,
            "h": 140,
            "text": "Keep me",
            "color": "amber"
        }));
        let updated_args = json!({
            "path": "CheckoutFlow.board.json",
            "title": "Checkout Flow",
            "services": [
                { "id": "web", "name": "Web App", "kind": "client" },
                { "id": "api", "name": "Gateway", "kind": "gateway" }
            ],
            "steps": [
                { "from": "web", "to": "api", "method": "GET", "label": "/v1/health" }
            ]
        });
        let updated = build_api_flow_board_update(
            Some(&serde_json::to_string(&with_extra).unwrap()),
            &updated_args,
            "CheckoutFlow",
        )
        .unwrap();
        assert!(updated.updated_existing);
        assert_eq!(updated.service_count, 2);
        assert_eq!(updated.step_count, 1);
        let parsed2: Value = serde_json::from_str(&updated.board_json).unwrap();
        let nodes2 = parsed2["nodes"].as_array().unwrap();
        assert_eq!(nodes2.len(), 2, "must preserve existing sticky node while upserting api_flow");
        assert!(nodes2.iter().any(|n| n["id"] == "sticky_1"));

        // 3. Rejects unknown service references with clear actionable error
        let bad_args = json!({
            "path": "Bad.board.json",
            "services": [{ "id": "web", "name": "Web" }],
            "steps": [{ "from": "web", "to": "ghost_svc", "label": "/boom" }]
        });
        let err = build_api_flow_board_update(None, &bad_args, "Bad").unwrap_err();
        assert!(err.contains("ghost_svc"));
        assert!(err.contains("web"));
    }

    #[test]
    fn presentation_define_supports_slides_html_and_upsert_mode() {
        assert_eq!(normalize_deck_path("Q3Roadmap"), "Q3Roadmap.deck.json");
        assert_eq!(normalize_deck_path("Reviews/Q3.deck.json"), "Reviews/Q3.deck.json");
        assert_eq!(normalize_deck_path("Pitch.html"), "Pitch.deck.json");

        let args = json!({
            "path": "Reviews/Q3Roadmap",
            "title": "Q3 Architecture",
            "mode": "slides",
            "theme": "midnight",
            "slides": [
                {
                    "id": "s_cover",
                    "layout": "title",
                    "kicker": "Q3 Review",
                    "title": "MetroDeck Q3 Roadmap",
                    "subtitle": "Presentations + Canvas"
                },
                {
                    "id": "s_html",
                    "kind": "html",
                    "title": "Custom Topology",
                    "html": "<div class=\"hero\">Custom Agent Visual</div>",
                    "css": ".hero { font-size: 48px; }",
                    "notes": "Explain custom topology"
                }
            ]
        });
        let created = build_presentation_deck_update(None, &args, "Q3Roadmap").unwrap();
        assert!(!created.updated_existing);
        assert_eq!(created.slide_count, 2);
        assert_eq!(created.html_slide_count, 1);
        assert_eq!(created.theme, "midnight");

        // Upsert updates s_html in-place and appends s_metrics while keeping s_cover
        let upsert_args = json!({
            "path": "Reviews/Q3Roadmap.deck.json",
            "merge_mode": "upsert_slides",
            "slides": [
                {
                    "id": "s_html",
                    "kind": "html",
                    "title": "Custom Topology v2",
                    "html": "<div>Updated HTML</div>"
                },
                {
                    "id": "s_metrics",
                    "layout": "metrics",
                    "title": "Key KPIs",
                    "metrics": [
                        { "value": "99.99%", "label": "Uptime", "detail": "+0.04% QoQ" }
                    ]
                }
            ]
        });
        let updated = build_presentation_deck_update(
            Some(&created.deck_json),
            &upsert_args,
            "Q3Roadmap",
        )
        .unwrap();
        assert!(updated.updated_existing);
        assert_eq!(updated.slide_count, 3);
        let parsed: Value = serde_json::from_str(&updated.deck_json).unwrap();
        let slides = parsed["slides"].as_array().unwrap();
        assert_eq!(slides[0]["id"], "s_cover");
        assert_eq!(slides[1]["title"], "Custom Topology v2");
        assert_eq!(slides[2]["layout"], "metrics");
        assert!(created.warnings.is_empty());
        assert!(updated.warnings.is_empty());
    }

    #[test]
    fn presentation_define_emits_layout_guardrail_warnings_for_overcrowded_slides() {
        let mut dense_rows = String::new();
        for i in 1..=8 {
            dense_rows.push_str(&format!(
                "<div class=\"n\">{i}</div><div class=\"who\">Stage {i}</div><div class=\"b\">Detailed explanation of landing step {i} covering sync, checks, access verification, queueing, and disk durability across nodes.</div>"
            ));
        }
        let minified_html = format!(
            "<div class=\"s\"><h1>One landing, step by step</h1><div class=\"seq\">{dense_rows}</div></div>"
        );
        let args = json!({
            "path": "DenseDeck",
            "mode": "html",
            "slides": [
                {
                    "id": "s_dense_html",
                    "kind": "html",
                    "title": "One landing, step by step",
                    "html": minified_html,
                    "css": ".s { min-width: 1440px; min-height: 920px; font-size: 10px; }"
                },
                {
                    "id": "s_dense_bullets",
                    "kind": "slide",
                    "layout": "bullets",
                    "title": "Too Many Bullets",
                    "bullets": ["1", "2", "3", "4", "5", "6", "7", "8"]
                }
            ]
        });

        let res = build_presentation_deck_update(None, &args, "DenseDeck").unwrap();
        let codes: Vec<&str> = res
            .warnings
            .iter()
            .filter_map(|w| w.get("code").and_then(|c| c.as_str()))
            .collect();
        assert!(codes.contains(&"html_text_too_dense"), "codes: {codes:?}");
        assert!(codes.contains(&"html_too_many_rows"), "codes: {codes:?}");
        assert!(codes.contains(&"html_oversized_width"), "codes: {codes:?}");
        assert!(codes.contains(&"html_oversized_height"), "codes: {codes:?}");
        assert!(codes.contains(&"html_tiny_font"), "codes: {codes:?}");
        assert!(codes.contains(&"html_minified_blob"), "codes: {codes:?}");
        assert!(codes.contains(&"structured_too_many_bullets"), "codes: {codes:?}");
    }

    #[tokio::test]
    async fn mcp_session_token_works_via_header_and_is_redacted_from_errors() {
        let mut cfg = crate::state::AppConfig::default();
        cfg.auth_mode = metrodeck_protocol::InfraAuthMode::PairingToken;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = chrono::Utc::now();
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: "test-agent-token-1".into(),
                name: "test-agent".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx_test1".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("test-proj-token-1".into()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: None,
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: metrodeck_protocol::EntityStatus::Idle,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        let token = sign_mcp_session_token(
            &state,
            Some("test-agent-token-1"),
            Some("test-proj-token-1"),
            Some("test-agent"),
            "worker",
        );

        // 1. Token passed via `X-MetroDeck-Mcp-Token` header authenticates without `?token=` in URL
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            MCP_SESSION_TOKEN_HEADER,
            axum::http::HeaderValue::from_str(&token).unwrap(),
        );
        let ctx = resolve_verified_mcp_context(&state, &headers, &McpHttpQuery::default())
            .expect("header-carried MCP token must verify");
        assert_eq!(ctx.agent_id.as_deref(), Some("test-agent-token-1"));
        assert_eq!(ctx.project_id.as_deref(), Some("test-proj-token-1"));

        // 2. Token passed via `Authorization: Bearer v1...` also authenticates
        let mut bearer_headers = axum::http::HeaderMap::new();
        bearer_headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        let ctx2 = resolve_verified_mcp_context(&state, &bearer_headers, &McpHttpQuery::default())
            .expect("bearer MCP token must verify");
        assert_eq!(ctx2.agent_id.as_deref(), Some("test-agent-token-1"));

        // 3. Error redaction strips both `?token=` query params and raw `v1.<b64>.<b64>` tokens
        let leaked = format!(
            "error sending request for url (http://127.0.0.1:8420/mcp?token={token}&agent_id=test-agent-token-1): connection refused"
        );
        let redacted = redact_sensitive_error_text(&leaked);
        assert!(
            !redacted.contains(&token),
            "signed token must NEVER appear in redacted error: {redacted}"
        );
        assert!(redacted.contains("token=[REDACTED]"));
        assert!(redacted.contains("agent_id=test-agent-token-1"));

        let standalone = format!("unexpected auth token {token} in log");
        let redacted2 = redact_sensitive_error_text(&standalone);
        assert!(!redacted2.contains(&token));
        assert!(redacted2.contains("[REDACTED_MCP_TOKEN]"));
    }

    #[tokio::test]
    async fn mcp_stdio_bridge_retries_across_transient_503_daemon_restart() {
        use axum::routing::post;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let router = Router::new().route(
            "/mcp",
            post(move || {
                let c = hits_clone.clone();
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    if n < 2 {
                        (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            axum::Json(json!({ "error": "restarting" })),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            axum::Json(json!({
                                "jsonrpc": "2.0",
                                "id": 7,
                                "result": { "tools": [{ "name": "operator_fleet_container_engine" }] }
                            })),
                        )
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap();
        let endpoint = format!("http://{addr}/mcp");
        let req = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/list" });
        let resp = post_mcp_json_with_restart_retry(
            &client,
            &endpoint,
            None,
            &req,
            std::time::Duration::from_secs(3),
            true,
        )
        .await
        .expect("bridge should recover across transient 503 restart responses");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(
            resp["result"]["tools"][0]["name"],
            "operator_fleet_container_engine"
        );
        srv.abort();
    }

    #[tokio::test]
    async fn cap_r8_c3_h2_m3_mcp_subagent_pool_privilege_isolation_and_residency() {
        let tmp = std::env::temp_dir().join(format!("mdt-mcp-pool-r8-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = chrono::Utc::now();
        // Insert an Isolated worker in proj_a
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: "agt_iso_a".into(),
                name: "Isolated Worker A".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx_ia".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("proj_a".into()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: Some("agt_iso_a".into()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: Some("manual".into()),
                active_goal: None,
                status: metrodeck_protocol::EntityStatus::Idle,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        let worker_a = McpHttpQuery {
            project_id: Some("proj_a".into()),
            agent_id: Some("agt_iso_a".into()),
            agent_name: Some("Isolated Worker A".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. MCP subagent_pool_register rejects privileged roles, spicy, and always_warm
        for bad_args in [
            json!({ "name": "Bad1", "role": "global_orchestrator" }),
            json!({ "name": "Bad2", "role": "admin" }),
            json!({ "name": "Bad3", "role": "specialist", "security_profile": "spicy" }),
            json!({ "name": "Bad4", "role": "specialist", "residency_mode": "always_warm" }),
        ] {
            let r = execute_mcp_tool_direct(&state, &worker_a, "subagent_pool_register", &bad_args)
                .await;
            assert_eq!(r["isError"], true, "expected rejection for {bad_args}");
        }

        // 2. Isolated caller requesting guarded is capped at isolated
        let reg_ok = execute_mcp_tool_direct(
            &state,
            &worker_a,
            "subagent_pool_register",
            &json!({
                "name": "Safe Spec",
                "role": "specialist",
                "security_profile": "guarded",
                "residency_mode": "on_demand"
            }),
        )
        .await;
        assert_eq!(reg_ok["isError"], false, "unexpected err: {reg_ok:?}");
        let reg_body: Value =
            serde_json::from_str(reg_ok["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(reg_body["member"]["security_profile"], "isolated");
        assert_eq!(reg_body["member"]["project_id"], "proj_a");

        // 3. Cross-project IDOR & global member protection on dispatch and save_notes
        let member_b = crate::subagent_pool::register_subagent_pool_member(
            &state,
            metrodeck_protocol::RegisterSubagentPoolRequest {
                pool_id: Some("pool-b-only".into()),
                name: "Proj B Spec".into(),
                role: "specialist".into(),
                description: String::new(),
                capabilities: vec![],
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: Default::default(),
                security_profile: Default::default(),
                model: None,
                effort: None,
                project_id: Some("proj_b".into()),
                infra_id: None,
                integration_id: None,
                mcp_ids: vec![],
                residency_mode: Default::default(),
                warm_ttl_secs: 900,
                auto_clear_scratch: true,
                cold_resume_turn_threshold: 40,
                initial_handoff_notes: None,
                seed_from_agent_id: None,
                seed_from_capsule_id: None,
            },
        )
        .await
        .unwrap();
        let mut global_member = crate::subagent_pool::register_subagent_pool_member(
            &state,
            metrodeck_protocol::RegisterSubagentPoolRequest {
                pool_id: Some("pool-global-only".into()),
                name: "Global Spec".into(),
                role: "specialist".into(),
                description: String::new(),
                capabilities: vec![],
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: Default::default(),
                security_profile: Default::default(),
                model: None,
                effort: None,
                project_id: None,
                infra_id: None,
                integration_id: None,
                mcp_ids: vec![],
                residency_mode: Default::default(),
                warm_ttl_secs: 900,
                auto_clear_scratch: true,
                cold_resume_turn_threshold: 40,
                initial_handoff_notes: None,
                seed_from_agent_id: None,
                seed_from_capsule_id: None,
            },
        )
        .await
        .unwrap();
        global_member.active_agent_id = Some("agt_global_self".into());
        state.store.upsert_subagent_pool_member(&global_member).unwrap();

        // Worker A cannot dispatch or save_notes on proj_b or global member
        for target_pool in [&member_b.pool_id, &global_member.pool_id] {
            let d = execute_mcp_tool_direct(
                &state,
                &worker_a,
                "subagent_pool_dispatch",
                &json!({ "pool_id": target_pool, "prompt": "hi" }),
            )
            .await;
            assert_eq!(d["isError"], true, "worker_a must not dispatch {target_pool}");

            let s = execute_mcp_tool_direct(
                &state,
                &worker_a,
                "subagent_pool_save_notes",
                &json!({ "pool_id": target_pool, "handoff_notes": "tamper", "hibernate_now": true }),
            )
            .await;
            assert_eq!(s["isError"], true, "worker_a must not save_notes on {target_pool}");
        }

        // Global member's own active agent CAN call subagent_pool_save_notes on itself
        let self_ctx = McpHttpQuery {
            project_id: None,
            agent_id: Some("agt_global_self".into()),
            agent_name: Some("Global Spec".into()),
            agent_role: Some("specialist".into()),
            token: None,
        };
        let self_save = execute_mcp_tool_direct(
            &state,
            &self_ctx,
            "subagent_pool_save_notes",
            &json!({
                "pool_id": global_member.pool_id,
                "handoff_notes": "self checkpoint",
                "snapshot_capsule": false
            }),
        )
        .await;
        assert_eq!(self_save["isError"], false, "active agent should save its own notes");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn cap_r8_h3_mcp_token_ttl_liveness_shutdown_revocation_and_private_config() {
        let tmp = std::env::temp_dir().join(format!("mdt-mcp-h3-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = chrono::Utc::now();
        let agent = metrodeck_protocol::AgentSessionSpec {
            entity_id: "agt_h3_1".into(),
            name: "H3 Worker".into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Tmux,
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sbx_h3".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj_h3".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some("agt_h3_1".into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: Some(now),
            updated_at: now,
        };
        state.store.upsert_agent_session(agent.clone()).unwrap();

        // 1. Fresh token has rolling exp (~7 days) and verifies while active
        let tok = sign_mcp_session_token(
            &state,
            Some(&agent.entity_id),
            agent.project_id.as_deref(),
            Some(&agent.name),
            &agent.role,
        );
        let claims = verify_mcp_session_token(&state, &tok).unwrap();
        assert!(claims.exp.is_some());
        assert!(claims.exp.unwrap() > now.timestamp() + MCP_SESSION_TOKEN_TTL_SECS - 60);

        // 2. Expired token (`exp` in the past) is rejected
        let expired_claims = McpSessionClaims {
            agent_id: Some(agent.entity_id.clone()),
            project_id: agent.project_id.clone(),
            agent_name: Some(agent.name.clone()),
            agent_role: agent.role.clone(),
            iat: Some(now.timestamp() - 3600),
            exp: Some(now.timestamp() - 10),
            jti: Some("expired-jti".into()),
        };
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&expired_claims).unwrap());
        let signing_bytes = state.mcp_signing_key_bytes();
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &signing_bytes);
        let sig_b64 = URL_SAFE_NO_PAD.encode(ring::hmac::sign(&key, payload_b64.as_bytes()).as_ref());
        let expired_tok = format!("v1.{payload_b64}.{sig_b64}");
        let exp_err = verify_mcp_session_token(&state, &expired_tok).unwrap_err();
        assert!(exp_err.contains("expired"), "expected expired error, got: {exp_err}");

        // 3. Claude per-session MCP config is isolated in <credentials_dir>/mcp-sessions/<id>/mcp.json
        //    with 0700 dir & 0600 file perms, NOT in shared CLAUDE_CONFIG_DIR/mcp-sessions/
        let shared_claude_dir = tmp.join("shared_claude");
        std::fs::create_dir_all(&shared_claude_dir).unwrap();
        let env_map = std::collections::BTreeMap::from([(
            "CLAUDE_CONFIG_DIR".into(),
            shared_claude_dir.to_string_lossy().into_owned(),
        )]);
        let cfg_path = crate::tmux::seed_session_mcp_config(&state, &agent, &env_map)
            .expect("Claude MCP config path");
        assert!(cfg_path.starts_with(state.config.credentials_dir.join("mcp-sessions")));
        assert!(!cfg_path.starts_with(&shared_claude_dir));
        assert!(cfg_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
            let dir_mode = std::fs::metadata(cfg_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }

        // 4. Stopped agent status immediately invalidates token
        let mut stopped = agent.clone();
        stopped.status = metrodeck_protocol::EntityStatus::Stopped;
        state.store.upsert_agent_session(stopped).unwrap();
        assert!(verify_mcp_session_token(&state, &tok).is_err());

        // Restore active status before testing shutdown_agent
        state.store.upsert_agent_session(agent.clone()).unwrap();
        assert!(verify_mcp_session_token(&state, &tok).is_ok());

        // 5. shutdown_agent immediately revokes MCP token AND deletes per-session MCP config dir!
        let _ = crate::routes::api::shutdown_agent(
            State(state.clone()),
            axum::extract::Path(agent.entity_id.clone()),
        )
        .await
        .unwrap();
        assert!(verify_mcp_session_token(&state, &tok).is_err());
        assert!(
            !cfg_path.exists(),
            "per-session MCP config file must be deleted on shutdown_agent"
        );
        assert!(
            !cfg_path.parent().unwrap().exists(),
            "per-session MCP config directory must be deleted on shutdown_agent"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn app_r7_h1_git_accounts_and_signing_tools_enforce_project_scoping_and_authz() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-mcp-h1-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.db_path = tmp.join("test.db");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = chrono::Utc::now();
        for (id, name) in [("int_gh_a", "GH A"), ("int_gh_b", "GH B")] {
            state
                .store
                .upsert_provider_integration(metrodeck_protocol::ProviderIntegration {
                    id: id.into(),
                    name: name.into(),
                    provider: metrodeck_protocol::AiProviderKind::Github,
                    auth_method: metrodeck_protocol::IntegrationAuthMethod::ApiKey,
                    status: metrodeck_protocol::IntegrationStatus::Connected,
                    is_default: id == "int_gh_a",
                    account_label: Some(name.into()),
                    credential_hint: None,
                    cli_binary: None,
                    default_model: None,
                    isolate_from_host_user: true,
                    supported_runtimes: Vec::new(),
                    last_verified_at: Some(now),
                    last_error: None,
                    metadata: std::collections::BTreeMap::from([(
                        "git_user_email".into(),
                        format!("{id}@example.com"),
                    )]),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }
        state
            .store
            .create_project(metrodeck_protocol::Project {
                id: "proj-a".into(),
                name: "Proj A".into(),
                description: String::new(),
                category: "app".into(),
                status: metrodeck_protocol::ProjectStatus::Active,
                workspace_seed: None,
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: Vec::new(),
                allowed_capabilities: Vec::new(),
                resources: Vec::new(),
                metadata: std::collections::BTreeMap::from([(
                    "git_integration_id".into(),
                    "int_gh_a".into(),
                )]),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let worker_a = McpHttpQuery {
            agent_id: Some("agt-worker-a".into()),
            project_id: Some("proj-a".into()),
            agent_name: Some("Worker A".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. git_list_accounts for Project A worker only returns int_gh_a (never int_gh_b)
        let listed = execute_mcp_tool_direct(&state, &worker_a, "git_list_accounts", &json!({})).await;
        assert_ne!(listed["isError"], true);
        let parsed: Value = serde_json::from_str(listed["content"][0]["text"].as_str().unwrap()).unwrap();
        let ids: Vec<&str> = parsed["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["int_gh_a"]);

        // 2. Unbound non-global caller gets empty account list
        let unbound_worker = McpHttpQuery {
            agent_id: Some("agt-unbound".into()),
            project_id: None,
            agent_name: Some("Unbound".into()),
            agent_role: Some("worker".into()),
            token: None,
        };
        let unbound_listed =
            execute_mcp_tool_direct(&state, &unbound_worker, "git_list_accounts", &json!({})).await;
        let unbound_parsed: Value =
            serde_json::from_str(unbound_listed["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(unbound_parsed["accounts"].as_array().unwrap().len(), 0);

        // 3. Cross-project git_signing_status against int_gh_b must be rejected
        let cross_status = execute_mcp_tool_direct(
            &state,
            &worker_a,
            "git_signing_status",
            &json!({ "integration_id": "int_gh_b" }),
        )
        .await;
        assert_eq!(cross_status["isError"], true);

        // 4. Own-project git_signing_status is allowed
        let own_status = execute_mcp_tool_direct(
            &state,
            &worker_a,
            "git_signing_status",
            &json!({ "integration_id": "int_gh_a" }),
        )
        .await;
        assert_ne!(own_status["isError"], true);

        // 5. git_signing_{enable,rotate,disable} blocked for worker without operator approval
        for tool in ["git_signing_enable", "git_signing_rotate", "git_signing_disable"] {
            let res = execute_mcp_tool_direct(
                &state,
                &worker_a,
                tool,
                &json!({ "integration_id": "int_gh_a" }),
            )
            .await;
            assert_eq!(res["isError"], true, "{tool} must fail for unapproved worker");
        }

        // 6. Global orchestrator sees both accounts
        let global_ctx = McpHttpQuery {
            agent_id: Some("agt-global".into()),
            project_id: None,
            agent_name: Some("Global".into()),
            agent_role: Some("global_orchestrator".into()),
            token: None,
        };
        let global_listed =
            execute_mcp_tool_direct(&state, &global_ctx, "git_list_accounts", &json!({})).await;
        let global_parsed: Value =
            serde_json::from_str(global_listed["content"][0]["text"].as_str().unwrap()).unwrap();
        let global_ids: Vec<&str> = global_parsed["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["id"].as_str())
            .collect();
        assert!(global_ids.contains(&"int_gh_a"));
        assert!(global_ids.contains(&"int_gh_b"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn app_r7_h2_project_list_is_scoped_and_project_create_requires_global_or_approval() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-mcp-h2-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.db_path = tmp.join("test.db");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = chrono::Utc::now();
        for (id, name) in [("proj-1", "Project 1"), ("proj-2", "Project 2")] {
            state
                .store
                .create_project(metrodeck_protocol::Project {
                    id: id.into(),
                    name: name.into(),
                    description: String::new(),
                    category: "app".into(),
                    status: metrodeck_protocol::ProjectStatus::Active,
                    workspace_seed: None,
                    default_host_id: None,
                    default_infra_id: None,
                    infra_bindings: Vec::new(),
                    allowed_capabilities: Vec::new(),
                    resources: Vec::new(),
                    metadata: std::collections::BTreeMap::new(),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }

        let worker_1 = McpHttpQuery {
            agent_id: Some("agt-w1".into()),
            project_id: Some("proj-1".into()),
            agent_name: Some("W1".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. Scoped worker sees ONLY proj-1 in project_list
        let list_res = execute_mcp_tool_direct(&state, &worker_1, "project_list", &json!({})).await;
        let parsed: Value = serde_json::from_str(list_res["content"][0]["text"].as_str().unwrap()).unwrap();
        let pids: Vec<&str> = parsed["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_str())
            .collect();
        assert_eq!(pids, vec!["proj-1"]);

        // 2. Unbound non-global caller gets empty project_list
        let unbound = McpHttpQuery {
            agent_id: Some("agt-unbound".into()),
            project_id: None,
            agent_name: Some("Unbound".into()),
            agent_role: Some("worker".into()),
            token: None,
        };
        let unbound_res = execute_mcp_tool_direct(&state, &unbound, "project_list", &json!({})).await;
        let unbound_parsed: Value =
            serde_json::from_str(unbound_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(unbound_parsed["projects"].as_array().unwrap().is_empty());

        // 3. Non-global caller without operator approval cannot call project_create
        let create_err = execute_mcp_tool_direct(
            &state,
            &worker_1,
            "project_create",
            &json!({ "name": "Rogue Project" }),
        )
        .await;
        assert_eq!(create_err["isError"], true);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn app_r7_m3_specflow_task_tools_enforce_role_and_ownership_authz() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-mcp-m3-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.db_path = tmp.join("test.db");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = chrono::Utc::now();
        state
            .store
            .create_project(metrodeck_protocol::Project {
                id: "proj-sf".into(),
                name: "SF Proj".into(),
                description: String::new(),
                category: "app".into(),
                status: metrodeck_protocol::ProjectStatus::Active,
                workspace_seed: None,
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: Vec::new(),
                allowed_capabilities: Vec::new(),
                resources: Vec::new(),
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        write_note_with_meta(
            &state,
            &WriteNoteRequest {
                project_id: Some("proj-sf".into()),
                path: "Plan.md".into(),
                content: "# Plan\n- [ ] Build feature\n".into(),
                author_kind: Some("user".into()),
                author_label: Some("You".into()),
                session_id: None,
                runtime: None,
                summary: None,
                base_version: None,
            },
        )
        .unwrap();

        let (task, _, _) = crate::specflow_tasks::launch_exploration_task(
            &state,
            &crate::specflow_tasks::LaunchExplorationTaskRequest {
                project_id: Some("proj-sf".into()),
                spec_path: "Plan.md".into(),
                user_instruction: None,
                max_heartbeats: Some(3),
                auto_dispatch: Some(false),
            },
        )
        .await
        .unwrap();

        let random_worker = McpHttpQuery {
            agent_id: Some("agt-random-worker".into()),
            project_id: Some("proj-sf".into()),
            agent_name: Some("Random Worker".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // Random worker cannot assign, update, claim_delta, or complete the task
        assert_eq!(
            execute_mcp_tool_direct(
                &state,
                &random_worker,
                "specflow_task_assign",
                &json!({ "task_id": task.id, "spawn_name": "evil", "prompt": "hi" }),
            )
            .await["isError"],
            true
        );
        assert_eq!(
            execute_mcp_tool_direct(
                &state,
                &random_worker,
                "specflow_task_update",
                &json!({ "task_id": task.id, "summary": "hijack" }),
            )
            .await["isError"],
            true
        );
        assert_eq!(
            execute_mcp_tool_direct(
                &state,
                &random_worker,
                "specflow_task_claim_delta",
                &json!({ "task_id": task.id }),
            )
            .await["isError"],
            true
        );
        assert_eq!(
            execute_mcp_tool_direct(
                &state,
                &random_worker,
                "specflow_task_complete",
                &json!({ "task_id": task.id, "summary": "premature close" }),
            )
            .await["isError"],
            true
        );

        // Unbound worker cannot even read tasks
        let unbound = McpHttpQuery {
            agent_id: Some("agt-unbound".into()),
            project_id: None,
            agent_name: Some("Unbound".into()),
            agent_role: Some("worker".into()),
            token: None,
        };
        assert_eq!(
            execute_mcp_tool_direct(&state, &unbound, "specflow_task_read", &json!({})).await
                ["isError"],
            true
        );

        // SpecFlow Coordinator in the same project CAN update & complete the task
        let coordinator = McpHttpQuery {
            agent_id: Some("agt-sf-coord".into()),
            project_id: Some("proj-sf".into()),
            agent_name: Some("SpecFlow Coordinator".into()),
            agent_role: Some(crate::specflow_tasks::SPECFLOW_COORDINATOR_ROLE.into()),
            token: None,
        };
        assert_ne!(
            execute_mcp_tool_direct(
                &state,
                &coordinator,
                "specflow_task_update",
                &json!({ "task_id": task.id, "summary": "progress" }),
            )
            .await["isError"],
            true
        );
        assert_ne!(
            execute_mcp_tool_direct(
                &state,
                &coordinator,
                "specflow_task_complete",
                &json!({ "task_id": task.id, "summary": "done", "notify_user": false }),
            )
            .await["isError"],
            true
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn app_r7_m4_notify_user_rate_limits_and_never_routes_to_approvals() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-mcp-m4-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.db_path = tmp.join("test.db");
        // SSRF-blocked metadata URL must not cause any error/panic and must be blocked by SSRF guard
        cfg.push_webhook_url = Some("http://169.254.169.254/latest/meta-data".into());
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let unique_agent = format!("agt-rl-{}", uuid::Uuid::new_v4().simple());
        let unique_proj = format!("proj-rl-{}", uuid::Uuid::new_v4().simple());
        let ctx = McpHttpQuery {
            agent_id: Some(unique_agent),
            project_id: Some(unique_proj),
            agent_name: Some("Spammer".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        for i in 0..NOTIFY_USER_MAX_PER_SESSION {
            let res = execute_mcp_tool_direct(
                &state,
                &ctx,
                "notify_user",
                &json!({
                    "title": format!("Alert {i}"),
                    "message": "Body",
                    "level": "error"
                }),
            )
            .await;
            assert_ne!(res["isError"], true, "call {i} should succeed");
        }

        // Next call in same window must be rate-limited
        let limited = execute_mcp_tool_direct(
            &state,
            &ctx,
            "notify_user",
            &json!({
                "title": "Over limit",
                "message": "Body",
                "level": "attention"
            }),
        )
        .await;
        assert_eq!(limited["isError"], true);
        assert!(limited["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("rate limit"));

        // Every stored notification must route to `agent_notifications`, NEVER `approvals`
        let stored = state.store.list_notifications(false).unwrap();
        assert_eq!(stored.len(), NOTIFY_USER_MAX_PER_SESSION);
        for n in stored {
            assert_eq!(n.channel, "agent_notifications");
            assert_ne!(n.channel, "approvals");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn mcp_operator_fleet_auto_routing_respects_machine_priority_and_long_build_guidance() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-mcp-prio-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        cfg.db_path = tmp.join("test.db");
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = chrono::Utc::now();

        // Lower local-pc priority to 20 and allow catalog browsing so agent can inspect machines
        crate::compute::update_local_compute_policy(
            &state,
            &metrodeck_protocol::UpdateComputePolicyRequest {
                catalog_requires_approval: Some(false),
                job_priority: Some(20),
                ..Default::default()
            },
        )
        .unwrap();

        // Add high-priority remote machine (priority 90)
        state
            .store
            .upsert_managed_infra(metrodeck_protocol::ManagedInfraSpec {
                id: "host-fast-build".into(),
                name: "FastBuildPC".into(),
                mode: metrodeck_protocol::ManagedInfraMode::HostNode,
                endpoint: "http://127.0.0.1:9".into(),
                endpoints: vec![],
                connectivity: Default::default(),
                auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                oidc: None,
                allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                drivers: vec!["docker".into()],
                has_credentials: false,
                health: metrodeck_protocol::HealthState::Healthy,
                version: Some("0.4.3".into()),
                last_seen_at: Some(now),
                setup_state: None,
                setup_error: None,
                setup_steps: vec![],
                last_setup_at: None,
                strict_mode: false,
                ssh_target: None,
                ssh_port: None,
                ssh_secret_id: None,
                compute_policy: metrodeck_protocol::ComputeHostPolicy {
                    catalog_requires_approval: false,
                    job_priority: 90,
                    ..Default::default()
                },
                tags: vec![],
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let ctx = McpHttpQuery {
            agent_id: Some("test-agent-prio".into()),
            project_id: Some("test-proj-prio".into()),
            agent_name: Some("Builder".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. operator_fleet_catalog with workload_kind='long_build' returns FastBuildPC as recommended_for_long_builds_infra_id
        let cat_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "operator_fleet_catalog",
            &json!({ "workload_kind": "long_build" }),
        )
        .await;
        assert_ne!(cat_res["isError"], true);
        let cat_json: Value =
            serde_json::from_str(cat_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            cat_json["recommended_for_long_builds_infra_id"],
            json!("host-fast-build")
        );
        assert!(cat_json["routing_guidance"]
            .as_str()
            .unwrap_or("")
            .contains("FastBuildPC"));

        // 2. operator_fleet_run with OMITTED infra_id and workload_kind='long_build' before approval
        // defaults to 'auto' and prompts with permission_required naming the highest-priority host!
        let run_res = execute_mcp_tool_direct(
            &state,
            &ctx,
            "operator_fleet_run",
            &json!({
                "workload_kind": "long_build",
                "command": "cargo test --workspace"
            }),
        )
        .await;
        assert_eq!(run_res["isError"], true);
        let err_text = run_res["content"][0]["text"].as_str().unwrap();
        assert!(
            err_text.contains("permission_required") && err_text.contains("host-fast-build"),
            "auto routing with omitted infra_id should name highest-priority host 'host-fast-build': {err_text}"
        );

        // 3. Initialize instructions clearly teach agents they can omit infra_id & use workload_kind='long_build'
        let init = initialize_result(None);
        let instr = init["instructions"].as_str().unwrap();
        assert!(instr.contains("workload_kind='long_build'"));
        assert!(instr.contains("omit `infra_id`"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn mcp_spicy_session_views_catalog_topology_and_short_circuits_catalog_access_request() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-mcp-spicy-cat-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = crate::state::AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = chrono::Utc::now();

        // Register a normal non-strict remote station with default catalog_requires_approval=true
        state
            .store
            .upsert_managed_infra(metrodeck_protocol::ManagedInfraSpec {
                id: "host-workstation-01".into(),
                name: "Workstation01".into(),
                mode: metrodeck_protocol::ManagedInfraMode::HostNode,
                endpoint: "http://127.0.0.1:9".into(),
                endpoints: vec![],
                connectivity: Default::default(),
                auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                oidc: None,
                allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                drivers: vec!["docker".into()],
                has_credentials: false,
                health: metrodeck_protocol::HealthState::Healthy,
                version: Some("0.4.4".into()),
                last_seen_at: Some(now),
                setup_state: None,
                setup_error: None,
                setup_steps: vec![],
                last_setup_at: None,
                strict_mode: false,
                ssh_target: None,
                ssh_port: None,
                ssh_secret_id: None,
                compute_policy: metrodeck_protocol::ComputeHostPolicy::default(),
                tags: vec![],
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let mk_agent = |id: &str, yolo: bool| metrodeck_protocol::AgentSessionSpec {
            entity_id: id.into(),
            name: id.into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Tmux,
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj-mcp-spicy".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some(id.into()),
            worktree_mode: Default::default(),
            worktree_path: Some(tmp.to_string_lossy().into_owned()),
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo,
            permission_mode: None,
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: Some(now),
            updated_at: now,
        };
        state
            .store
            .upsert_agent_session(mk_agent("agt-mcp-spicy", true))
            .unwrap();
        state
            .store
            .upsert_agent_session(mk_agent("agt-mcp-guarded", false))
            .unwrap();

        let spicy_ctx = McpHttpQuery {
            agent_id: Some("agt-mcp-spicy".into()),
            project_id: Some("proj-mcp-spicy".into()),
            agent_name: Some("SpicyWorker".into()),
            agent_role: Some("worker".into()),
            token: None,
        };
        let guarded_ctx = McpHttpQuery {
            agent_id: Some("agt-mcp-guarded".into()),
            project_id: Some("proj-mcp-spicy".into()),
            agent_name: Some("GuardedWorker".into()),
            agent_role: Some("worker".into()),
            token: None,
        };

        // 1. operator_fleet_catalog: Spicy sees both machines; Guarded sees 0
        let spicy_cat_res =
            execute_mcp_tool_direct(&state, &spicy_ctx, "operator_fleet_catalog", &json!({})).await;
        assert_ne!(spicy_cat_res["isError"], true);
        let spicy_cat: Value =
            serde_json::from_str(spicy_cat_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(spicy_cat["catalog_authorized"], json!(true));
        let spicy_ids: Vec<&str> = spicy_cat["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["infra_id"].as_str())
            .collect();
        assert!(spicy_ids.contains(&"local-pc"));
        assert!(spicy_ids.contains(&"host-workstation-01"));

        let guarded_cat_res =
            execute_mcp_tool_direct(&state, &guarded_ctx, "operator_fleet_catalog", &json!({}))
                .await;
        let guarded_cat: Value =
            serde_json::from_str(guarded_cat_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(guarded_cat["catalog_authorized"], json!(false));
        assert!(guarded_cat["entries"].as_array().unwrap().is_empty());

        // 2. get_stack_topology: Spicy sees Workstation01; Guarded does not
        let spicy_topo_res =
            execute_mcp_tool_direct(&state, &spicy_ctx, "get_stack_topology", &json!({})).await;
        assert_ne!(spicy_topo_res["isError"], true);
        let spicy_topo: Value =
            serde_json::from_str(spicy_topo_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(spicy_topo["stations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "host-workstation-01"));

        let guarded_topo_res =
            execute_mcp_tool_direct(&state, &guarded_ctx, "get_stack_topology", &json!({})).await;
        let guarded_topo: Value =
            serde_json::from_str(guarded_topo_res["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(guarded_topo["stations"].as_array().unwrap().is_empty());

        // 3. operator_fleet_request_access(access_tier='catalog') short-circuits for Spicy without
        //    creating a redundant Inbox approval
        let req_res = execute_mcp_tool_direct(
            &state,
            &spicy_ctx,
            "operator_fleet_request_access",
            &json!({
                "access_tier": "catalog",
                "reason": "Inspect available machines"
            }),
        )
        .await;
        assert_ne!(req_res["isError"], true);
        let req_json: Value =
            serde_json::from_str(req_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(req_json["already_authorized"], json!(true));
        assert_eq!(req_json["auto_allowed_by_spicy_mode"], json!(true));
        assert!(
            state.store.list_approvals(false).unwrap().is_empty(),
            "short-circuited Spicy catalog request must not spam Inbox approvals"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

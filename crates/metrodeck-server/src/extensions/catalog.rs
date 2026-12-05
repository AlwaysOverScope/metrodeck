//! Curated Core Extensions Catalog (`core.*`) and startup auto-seeding.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::Utc;
use metrodeck_protocol::{
    ExtensionActionSpec, ExtensionCatalogItem, ExtensionConfigField, ExtensionKind,
    ExtensionPackage, ExtensionPermissionMode, ExtensionRuntime, ExtensionScope,
    ExtensionSecretField, HealthState, PolicyEffect, ReviewWorkflowSpec,
};
use serde_json::json;

use super::{core_compat, sync_extension_to_tools_and_policy};
use crate::state::AppState;

// ============================================================================
// MetroDeck Core Extensions Catalog
// ============================================================================

pub fn core_catalog_definitions() -> Vec<ExtensionCatalogItem> {
    vec![
        ExtensionCatalogItem {
            id: "core.github".into(),
            name: "GitHub Core".into(),
            version: "1.0.0".into(),
            description: "MetroDeck GitHub integration for listing & creating repos and providing authenticated GitHub context to custom extensions.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "github.list_repos".into(),
                    description: "List repositories accessible to a connected GitHub integration account.".into(),
                    args_hint: r#"{"integration_id": "optional", "query": "optional"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "github.create_repo".into(),
                    description: "Create a new GitHub repository under a connected GitHub account.".into(),
                    args_hint: r#"{"name": "my-repo", "private": true, "description": ""}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![ExtensionConfigField {
                key: "default_owner".into(),
                label: "Default Org / Username".into(),
                field_type: "text".into(),
                required: false,
                description: "Optional default GitHub owner or organization for custom extensions.".into(),
                default_value: None,
                options: vec![],
            }],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.git.remote_repos.v1",
                "api.integrations.github.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "git".into(), "github".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.gitlab".into(),
            name: "GitLab Core".into(),
            version: "1.0.0".into(),
            description: "MetroDeck GitLab integration for listing & creating projects and providing GitLab context to custom extensions.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "gitlab.list_repos".into(),
                    description: "List GitLab projects accessible to a connected GitLab account.".into(),
                    args_hint: r#"{"integration_id": "optional", "query": "optional"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "gitlab.create_repo".into(),
                    description: "Create a new GitLab repository under a connected GitLab account.".into(),
                    args_hint: r#"{"name": "my-project", "private": true}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![ExtensionConfigField {
                key: "default_namespace".into(),
                label: "Default Group / Namespace".into(),
                field_type: "text".into(),
                required: false,
                description: "Optional default GitLab namespace for custom extensions.".into(),
                default_value: None,
                options: vec![],
            }],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.git.remote_repos.v1",
                "api.integrations.gitlab.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "git".into(), "gitlab".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.git".into(),
            name: "Local Git Core".into(),
            version: "1.0.0".into(),
            description: "Authenticated Git status, fetch, pull, and push across project workspaces using isolated forge credentials.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "git.status".into(),
                    description: "Inspect repository branch, ahead/behind, and working tree status.".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "git.fetch".into(),
                    description: "Fetch remote refs using isolated credentials.".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "git.pull".into(),
                    description: "Pull latest upstream commits into the project workspace.".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "git.push".into(),
                    description: "Push branch commits to remote (gated in branch-approval mode).".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.git.workspace.v1",
                "api.policy.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "git".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.invoicing".into(),
            name: "2-Phase Client Invoicing".into(),
            version: "1.0.0".into(),
            description: "Agents draft invoices safely; you review & approve on Desktop or Android before the host sends with Vault secrets.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "invoice.create_draft".into(),
                    description: "Create an invoice draft and push a review card to Desktop/Android before sending.".into(),
                    args_hint: r#"{"client": "Acme Corp", "amount": 1500, "currency": "USD", "memo": "Sprint work"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: Some(ReviewWorkflowSpec {
                        follow_up_tool: "invoice.send".into(),
                        review_title: "Review & Send Invoice".into(),
                        notify_priority: "high".into(),
                    }),
                },
                ExtensionActionSpec {
                    name: "invoice.send".into(),
                    description: "Host-only commit action executed after human approval to dispatch the invoice.".into(),
                    args_hint: r#"{"draft_id": "INV-...", "client": "Acme Corp"}"#.into(),
                    default_effect: Some(PolicyEffect::Deny),
                    expose_to_lockai: false,
                    review_workflow: None,
                },
            ],
            config_schema: vec![ExtensionConfigField {
                key: "webhook_url".into(),
                label: "External Billing Webhook URL (Optional)".into(),
                field_type: "url".into(),
                required: false,
                description: "When set, approved invoices are POSTed to this endpoint with your Vault API key.".into(),
                default_value: None,
                options: vec![],
            }],
            secret_fields: vec![ExtensionSecretField {
                key: "INVOICE_API_KEY".into(),
                label: "Billing Webhook API Key".into(),
                required: false,
                description: "Host-only bearer token sent to your billing webhook on approved invoice.send.".into(),
                is_set: false,
            }],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.approvals.two_phase.v1",
                "api.vault.extensions.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "finance".into(), "2-phase".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.stt".into(),
            name: "Voice & Speech (Mic / STT)".into(),
            version: "1.1.0".into(),
            description: "Push-to-talk and toggle microphone input in Chat and Tmux, plus speech-to-text transcription (stt.transcribe). Disable to hide mic controls and voice hotkeys.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![ExtensionActionSpec {
                name: "stt.transcribe".into(),
                description: "Transcribe audio bytes/path into clean prompt text.".into(),
                args_hint: r#"{"text_hint": "optional test phrase", "language": "en"}"#.into(),
                default_effect: Some(PolicyEffect::Allow),
                expose_to_lockai: false,
                review_workflow: None,
            }],
            config_schema: vec![
                ExtensionConfigField {
                    key: "backend".into(),
                    label: "STT Backend".into(),
                    field_type: "select".into(),
                    required: true,
                    description: "whisper_cli = 100% offline local whisper-cli binary; openai_compat = OpenAI Whisper, Groq, or self-hosted faster-whisper HTTP endpoint.".into(),
                    default_value: Some(json!("whisper_cli")),
                    options: vec!["whisper_cli".into(), "openai_compat".into()],
                },
                ExtensionConfigField {
                    key: "openai_url".into(),
                    label: "OpenAI-Compatible Endpoint".into(),
                    field_type: "url".into(),
                    required: false,
                    description: "e.g. http://127.0.0.1:8000/v1/audio/transcriptions".into(),
                    default_value: None,
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "model".into(),
                    label: "Model Name".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "e.g. whisper-1 or Systran/faster-whisper-small".into(),
                    default_value: Some(json!("whisper-1")),
                    options: vec![],
                },
            ],
            secret_fields: vec![ExtensionSecretField {
                key: "STT_API_KEY".into(),
                label: "STT API Key (Optional)".into(),
                required: false,
                description: "Host-only API key for remote OpenAI-compatible transcription endpoints.".into(),
                is_set: false,
            }],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.stt.transcribe.v1",
                "api.vault.extensions.v1",
                "ui.voice_input.v1",
            ]),
            tags: vec!["core".into(), "voice".into(), "mobile".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.wol".into(),
            name: "Homelab Wake-on-LAN".into(),
            version: "1.0.0".into(),
            description: "Send UDP Wake-on-LAN magic packets to wake NAS/homelab servers (routable to any LAN Infra node).".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AskApproval,
            actions: vec![ExtensionActionSpec {
                name: "homelab.wake_nas".into(),
                description: "Send a Wake-on-LAN magic packet to a configured or specified MAC address.".into(),
                args_hint: r#"{"mac": "AA:BB:CC:DD:EE:FF", "broadcast": "255.255.255.255"}"#.into(),
                default_effect: Some(PolicyEffect::RequireApproval),
                expose_to_lockai: true,
                review_workflow: None,
            }],
            config_schema: vec![
                ExtensionConfigField {
                    key: "default_mac".into(),
                    label: "Default Target MAC Address".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "e.g. AA:BB:CC:DD:EE:FF".into(),
                    default_value: None,
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "broadcast_addr".into(),
                    label: "Broadcast Address".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Default 255.255.255.255:9".into(),
                    default_value: Some(json!("255.255.255.255:9")),
                    options: vec![],
                },
            ],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.infra.routing.v1",
                "host.udp_broadcast.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "infra".into(), "homelab".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "ext.android_deploy".into(),
            name: "Android Dev Deploy".into(),
            version: "1.0.0".into(),
            description: "Build, push, launch, and inspect logcat for Android dev APKs over USB, Wi-Fi Wireless Debugging, or Tailscale/NetBird VPN.".into(),
            kind: ExtensionKind::Custom,
            runtime: ExtensionRuntime::Script,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AskApproval,
            actions: vec![
                ExtensionActionSpec {
                    name: "android.devices".into(),
                    description: "List connected USB, Wi-Fi mDNS, and VPN/TCP Android devices.".into(),
                    args_hint: r#"{}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.connect".into(),
                    description: "Connect ADB to a Wi-Fi or VPN IP:port endpoint (or auto-discover mDNS).".into(),
                    args_hint: r#"{"target": "100.x.y.z:5555"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.pair_wifi".into(),
                    description: "Pair Android Wireless Debugging using IP:port and 6-digit code.".into(),
                    args_hint: r#"{"address": "192.0.2.10:42813", "code": "123456"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.enable_tcpip".into(),
                    description: "Enable fixed ADB TCP/IP port (5555) for remote VPN pushes.".into(),
                    args_hint: r#"{"port": 5555}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.deploy_apk".into(),
                    description: "Install an APK onto your phone, launch the activity, and check logcat.".into(),
                    args_hint: r#"{"apk_path": ".../app-debug.apk", "package_name": "dev.metrodeck.app"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.build_and_deploy".into(),
                    description: "Build an Android project (Tauri/Gradle/custom), deploy to phone, and verify logcat.".into(),
                    args_hint: r#"{"project_dir": "/path/to/repo/ui", "package_name": "dev.metrodeck.app"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.logcat".into(),
                    description: "Read filtered recent error/console logcat lines for a running app package.".into(),
                    args_hint: r#"{"package_name": "dev.metrodeck.app", "lines": 40}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![
                ExtensionConfigField {
                    key: "adb_path".into(),
                    label: "ADB Binary Path (Optional)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Leave blank to auto-detect adb / adb.exe from ANDROID_HOME or PATH.".into(),
                    default_value: Some(json!("")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "default_serial".into(),
                    label: "Default Device Serial / mDNS ID".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Optional preferred serial (blank auto-picks USB → Wi-Fi mDNS → VPN).".into(),
                    default_value: Some(json!("")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "vpn_adb_target".into(),
                    label: "VPN ADB Target (IP:5555)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Optional Tailscale or NetBird IP:port fallback (e.g. 100.x.y.z:5555).".into(),
                    default_value: Some(json!("")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "default_package".into(),
                    label: "Default Android Package ID".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Package to auto-launch & inspect in logcat after install.".into(),
                    default_value: Some(json!("dev.metrodeck.app")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "default_activity".into(),
                    label: "Default Launch Activity".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Activity to launch after install.".into(),
                    default_value: Some(json!(".MainActivity")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "cargo_target_dir".into(),
                    label: "Fast Cargo Target Dir (WSL/Linux)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Optional native ext4 cache directory for fast Tauri Android builds.".into(),
                    default_value: Some(json!("~/.cache/metrodeck-android-target")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "timeout_secs".into(),
                    label: "Build/Deploy Timeout (Seconds)".into(),
                    field_type: "number".into(),
                    required: false,
                    description: "Max seconds for Gradle/Tauri builds & Wi-Fi installs (up to 600).".into(),
                    default_value: Some(json!(300)),
                    options: vec![],
                },
            ],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.script.json_stdin.v1",
                "api.policy.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["android".into(), "mobile".into(), "deploy".into(), "adb".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.browser".into(),
            name: "Desktop Browser Preview".into(),
            version: "1.0.0".into(),
            description: "Built-in desktop browser rendering for live web previews. Lets agent sessions open, reload, and manage interactive browser tabs directly inside MetroDeck.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "browser.open".into(),
                    description: "Open or navigate an in-app desktop browser preview tab to an http(s) URL (e.g. a local dev server or web app built by the session).".into(),
                    args_hint: r#"{"url": "http://localhost:5173", "title": "App Preview", "viewport": "desktop", "focus": true}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "browser.reload".into(),
                    description: "Reload an open in-app desktop browser preview tab after rebuilding or updating files.".into(),
                    args_hint: r#"{"tab_id": "optional-tab-id"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "browser.close".into(),
                    description: "Close an open in-app desktop browser preview tab.".into(),
                    args_hint: r#"{"tab_id": "tab-id"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "browser.list".into(),
                    description: "List currently open in-app desktop browser preview tabs for this project.".into(),
                    args_hint: r#"{}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![
                ExtensionConfigField {
                    key: "auto_focus".into(),
                    label: "Auto-Focus Opened Tabs".into(),
                    field_type: "boolean".into(),
                    required: false,
                    description: "Automatically focus newly opened browser preview tabs in Workspace.".into(),
                    default_value: Some(json!(true)),
                    options: vec![],
                },
            ],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.browser_preview.v1",
                "api.events.sse.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["browser".into(), "preview".into(), "mcp".into(), "desktop".into(), "web".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.agent_rules".into(),
            name: "Fleet Agent Rules & Knowledge Base".into(),
            version: "1.0.0".into(),
            description: "Define global rules for your entire agent fleet and attach multiple Markdown (.md) files, spec notes, file paths, or reference URLs as a shared knowledge base synced into Claude, Antigravity, Codex, and MCP.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "rules.get_effective".into(),
                    description: "Return the compiled global fleet rules and knowledge base context active for this session.".into(),
                    args_hint: r#"{}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "rules.list_resources".into(),
                    description: "List all attached knowledge base resources and Markdown (.md) files in the fleet ruleset.".into(),
                    args_hint: r#"{"tag": "optional-tag-filter"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "rules.read_resource".into(),
                    description: "Read the full contents of an attached knowledge base .md document or resource by id or title.".into(),
                    args_hint: r#"{"id": "res_id_or_title"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "rules.search_kb".into(),
                    description: "Search global fleet rules and all attached Markdown knowledge base files by keyword.".into(),
                    args_hint: r#"{"query": "deployment"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![
                ExtensionConfigField {
                    key: "global_rules".into(),
                    label: "Global Fleet Rules (Markdown)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Fleet-wide instructions applied to every agent session across Claude Code, Antigravity, and Codex.".into(),
                    default_value: Some(json!("")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "resources".into(),
                    label: "Attached Knowledge Base Resources (JSON)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Attached .md files, inline knowledge base docs, local file paths, notes, and reference URLs.".into(),
                    default_value: Some(json!([])),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "auto_sync_profiles".into(),
                    label: "Auto-Sync to Agent Profiles".into(),
                    field_type: "boolean".into(),
                    required: false,
                    description: "Automatically write compiled fleet rules into isolated CLAUDE.md, GEMINI.md, and Codex AGENTS.md files.".into(),
                    default_value: Some(json!(true)),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "max_inline_chars".into(),
                    label: "Inline Knowledge Base Budget (Chars)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Maximum total characters of attached inline .md files embedded directly into profile rules (overflow stays accessible via MCP).".into(),
                    default_value: Some(json!(16000)),
                    options: vec![],
                },
            ],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.agent_rules.v1",
                "api.notes.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec![
                "core".into(),
                "rules".into(),
                "knowledge-base".into(),
                "markdown".into(),
                "fleet".into(),
                "mcp".into(),
            ],
            installed: false,
            installed_version: None,
            update_available: false,
        },
    ]
}

/// Seed baseline Core Extensions (`core.git`, `core.github`, `core.gitlab`, `core.browser`, `core.stt`, `core.agent_rules`)
/// on fresh startup and upgrade existing installs with new built-in core capabilities.
pub fn ensure_default_core_extensions(state: &AppState) {
    let existing = state.store.list_extensions().unwrap_or_default();
    let catalog = core_catalog_definitions();
    if existing.is_empty() {
        let defaults = [
            "core.git",
            "core.github",
            "core.gitlab",
            "core.browser",
            "core.stt",
            "core.agent_rules",
        ];
        for item in catalog {
            if defaults.contains(&item.id.as_str()) {
                let pkg = catalog_item_to_package(item);
                if let Ok((saved, _)) = state.store.upsert_extension(pkg) {
                    let _ = sync_extension_to_tools_and_policy(state, &saved);
                }
            }
        }
    } else {
        for auto_id in ["core.browser", "core.stt", "core.agent_rules"] {
            if !existing.iter().any(|e| e.id == auto_id) {
                if let Some(item) = catalog.iter().find(|c| c.id == auto_id).cloned() {
                    let pkg = catalog_item_to_package(item);
                    if let Ok((saved, _)) = state.store.upsert_extension(pkg) {
                        let _ = sync_extension_to_tools_and_policy(state, &saved);
                    }
                }
            }
        }
    }
}

fn resolve_bundled_script_path(rel_under_custom_tools: &str) -> String {
    let rel = PathBuf::from("custom-tools").join(rel_under_custom_tools);
    if rel.is_file() {
        return rel.canonicalize().unwrap_or(rel).display().to_string();
    }
    if let Ok(cwd) = std::env::current_dir() {
        let p = cwd.join(&rel);
        if p.is_file() {
            return p.display().to_string();
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(4) {
            let p = ancestor.join(&rel);
            if p.is_file() {
                return p.display().to_string();
            }
        }
    }
    rel.display().to_string()
}

pub(super) fn catalog_item_to_package(item: ExtensionCatalogItem) -> ExtensionPackage {
    let mut config_values = BTreeMap::new();
    for f in &item.config_schema {
        if let Some(dv) = &f.default_value {
            config_values.insert(f.key.clone(), dv.clone());
        }
    }
    let (endpoint, args) = if item.id == "ext.android_deploy" {
        (
            "python3".to_string(),
            vec![resolve_bundled_script_path("android-deploy/android-deploy.py")],
        )
    } else {
        (String::new(), Vec::new())
    };
    let now = Utc::now();
    ExtensionPackage {
        id: item.id,
        name: item.name,
        version: item.version,
        available_version: None,
        update_available: false,
        description: item.description,
        kind: item.kind,
        runtime: item.runtime,
        extends_core: item.extends_core,
        source_url: None,
        endpoint,
        args,
        target_infra_id: None,
        enabled: true,
        permission_mode: item.default_permission_mode,
        scope: ExtensionScope::AllProjects,
        project_ids: Vec::new(),
        config_schema: item.config_schema,
        config_values,
        secret_fields: item.secret_fields,
        actions: item.actions,
        required_domains: Vec::new(),
        compatibility: item.compatibility,
        compatibility_report: None,
        auto_disabled_reason: None,
        health: HealthState::Healthy,
        health_detail: Some("Ready".into()),
        tags: item.tags,
        installed_at: now,
        updated_at: now,
    }
}


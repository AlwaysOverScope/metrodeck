use std::path::PathBuf;

use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use clap::Parser;
use tracing_subscriber::EnvFilter;

const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("AE_GIT_SHA"),
    " ",
    env!("AE_GIT_BRANCH"),
    " ",
    env!("AE_BUILD_PROFILE"),
    " ",
    env!("AE_TARGET_TRIPLE"),
    " built ",
    env!("AE_BUILD_TIME"),
    ")"
);

#[derive(Debug, Parser)]
#[command(
    name = "metrodeck-daemon",
    about = "MetroDeck Core Control Plane Daemon",
    version = env!("CARGO_PKG_VERSION"),
    long_version = LONG_VERSION
)]
struct Args {
    /// Optional TOML configuration file path.
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Override HTTP bind address (default: 127.0.0.1:8420).
    #[arg(long, env = "AE_BIND_ADDR")]
    bind: Option<String>,
    /// Override SQLite database path (default: data/metrodeck.db).
    #[arg(long, env = "AE_DB_PATH")]
    db: Option<PathBuf>,
    /// Override isolated AI/Git provider credentials directory (default: data/credentials).
    #[arg(long, env = "AE_CREDENTIALS_DIR")]
    credentials_dir: Option<PathBuf>,
    /// Override managed Git project workspaces directory (default: data/workspaces).
    #[arg(long, env = "AE_WORKSPACES_DIR")]
    workspaces_dir: Option<PathBuf>,
    /// Optional push notification webhook URL for Android/mobile alerts.
    #[arg(long, env = "AE_PUSH_WEBHOOK")]
    push_webhook: Option<String>,
    /// Authentication mode for remote (non-loopback) clients: disabled, pairing_token, oidc.
    #[arg(long, env = "AE_AUTH_MODE")]
    auth_mode: Option<String>,
    /// OIDC issuer URL (default: https://accounts.google.com when auth_mode=oidc).
    #[arg(long, env = "AE_OIDC_ISSUER")]
    oidc_issuer: Option<String>,
    /// Allowed OIDC user email(s) (repeatable or comma-separated).
    #[arg(long = "oidc-allowed-email", env = "AE_OIDC_ALLOWED_EMAIL", value_delimiter = ',')]
    oidc_allowed_emails: Vec<String>,
    /// Allowed OIDC subject(s) (`sub`, repeatable or comma-separated).
    #[arg(long = "oidc-allowed-sub", env = "AE_OIDC_ALLOWED_SUB", value_delimiter = ',')]
    oidc_allowed_subs: Vec<String>,
    /// Shared pairing bearer token (used in pairing_token mode, or as machine override in oidc mode).
    #[arg(long, env = "AE_PAIRING_TOKEN")]
    pairing_token: Option<String>,
    /// Control Plane Hub URL for remote Stations running on per-infra auto-rotating leases.
    #[arg(long, env = "MDT_HUB_URL")]
    hub_url: Option<String>,
    /// Initial single-use bootstrap refresh token (`mdk_irt_...`) for enrolling with the Control Plane Hub.
    #[arg(long, env = "MDT_HUB_REFRESH_TOKEN")]
    hub_refresh_token: Option<String>,
    /// Run as a stdio MCP server (used automatically by managed Claude/AGY/Codex sessions).
    #[arg(long)]
    mcp: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if args.mcp {
        return metrodeck_server::mcp::run_stdio_mcp_server().await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let mut config = if let Some(path) = args.config {
        let raw = std::fs::read_to_string(&path)?;
        toml::from_str::<AppConfig>(&raw)?
    } else {
        AppConfig::default()
    };

    if let Some(bind) = args.bind {
        config.bind_addr = bind;
    }
    if let Some(db) = args.db {
        config.db_path = db;
    }
    if let Some(creds_dir) = args.credentials_dir {
        config.credentials_dir = creds_dir;
    }
    if let Some(ws_dir) = args.workspaces_dir {
        config.workspaces_dir = ws_dir;
    }
    if let Some(push) = args.push_webhook {
        config.push_webhook_url = Some(push);
    }
    if let Some(mode_raw) = args.auth_mode {
        config.auth_mode = match mode_raw.trim().to_ascii_lowercase().as_str() {
            "disabled" | "none" | "off" | "" => metrodeck_protocol::InfraAuthMode::Disabled,
            "pairing_token" | "pairing" | "token" => metrodeck_protocol::InfraAuthMode::PairingToken,
            "oidc" | "google" | "jwt" => metrodeck_protocol::InfraAuthMode::Oidc,
            other => anyhow::bail!(
                "invalid --auth-mode '{other}'; expected one of: disabled, pairing_token, oidc"
            ),
        };
    }
    if let Some(issuer) = args.oidc_issuer {
        let trimmed = issuer.trim().to_string();
        if !trimmed.is_empty() {
            config.oidc_issuer = Some(trimmed);
        }
    }
    if !args.oidc_allowed_emails.is_empty() {
        config.oidc_allowed_emails = args
            .oidc_allowed_emails
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if !args.oidc_allowed_subs.is_empty() {
        config.oidc_allowed_subs = args
            .oidc_allowed_subs
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(tok) = args.pairing_token {
        let trimmed = tok.trim().to_string();
        if !trimmed.is_empty() {
            config.pairing_token = Some(trimmed);
        }
    }
    if let Some(hub) = args.hub_url {
        let trimmed = hub.trim().to_string();
        if !trimmed.is_empty() {
            config.hub_url = Some(trimmed);
        }
    }
    if let Some(hub_tok) = args.hub_refresh_token {
        let trimmed = hub_tok.trim().to_string();
        if !trimmed.is_empty() {
            config.hub_refresh_token = Some(trimmed);
        }
    }

    let store = Store::open(&config.db_path)?;
    metrodeck_server::updater::mark_process_started();
    // Reset any stale 'working' / 'waiting_on_subagents' agent sessions from a prior daemon exit back to 'idle'.
    if let Ok(sessions) = store.list_agent_sessions() {
        for mut sess in sessions {
            if matches!(
                sess.status,
                metrodeck_protocol::EntityStatus::Working
                    | metrodeck_protocol::EntityStatus::WaitingOnSubagents
            ) {
                sess.status = metrodeck_protocol::EntityStatus::Idle;
                sess.updated_at = chrono::Utc::now();
                let _ = store.upsert_agent_session(sess.clone());
                let _ = store.update_entity_status(&sess.entity_id, metrodeck_protocol::EntityStatus::Idle);
            }
        }
    }
    let bind_addr = config.bind_addr.clone();
    let auth_mode = config.auth_mode;
    let state = AppState::new(config, store);
    metrodeck_server::engine::rehydrate_prompt_queues_from_store(&state);
    metrodeck_server::recovery::spawn_tmux_recovery_supervisor(state.clone());
    metrodeck_server::infra_registry::spawn_infra_health_watcher(state.clone());
    metrodeck_server::storage_sync::spawn_storage_auto_sync_watcher(state.clone());
    metrodeck_server::infra_leases::spawn_hub_lease_refresher(state.clone());
    {
        let compat_state = state.clone();
        tokio::spawn(async move {
            let has_remote_disabled = compat_state
                .store
                .list_extensions()
                .unwrap_or_default()
                .iter()
                .any(|e| {
                    e.auto_disabled_reason.is_some()
                        && e.source_url
                            .as_deref()
                            .map(|s| !s.trim().is_empty())
                            .unwrap_or(false)
                });
            if has_remote_disabled {
                let target = metrodeck_server::compat::DaemonCompatProfile::current();
                let _ = metrodeck_server::compat::reconcile_compatibility(
                    &compat_state,
                    &target,
                    None,
                    true,
                    true,
                )
                .await;
            }
        });
    }
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    tracing::info!(
        addr = %bind_addr,
        auth_mode = ?auth_mode,
        "metrodeck daemon listening (least-permissible mode)"
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

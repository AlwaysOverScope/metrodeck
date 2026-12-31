//! `metrodeck-daemon` binary entrypoint.
//!
//! Runs the MetroDeck Rust control plane (HTTP, WebSocket, SSE, and `/mcp`), or operates as
//! a stdio JSON-RPC 2.0 MCP proxy when invoked with `--mcp`.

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
    /// OIDC issuer URL (default: <https://accounts.google.com> when auth_mode=oidc).
    #[arg(long, env = "AE_OIDC_ISSUER")]
    oidc_issuer: Option<String>,
    /// Allowed OIDC user email(s) (repeatable or comma-separated).
    #[arg(long = "oidc-allowed-email", env = "AE_OIDC_ALLOWED_EMAIL", value_delimiter = ',')]
    oidc_allowed_emails: Vec<String>,
    /// Allowed OIDC subject(s) (`sub`, repeatable or comma-separated).
    #[arg(long = "oidc-allowed-sub", env = "AE_OIDC_ALLOWED_SUB", value_delimiter = ',')]
    oidc_allowed_subs: Vec<String>,
    /// Expected OIDC audience (`aud` / OAuth client ID, repeatable or comma-separated).
    #[arg(long = "oidc-audience", env = "METRODECK_OIDC_AUDIENCE", value_delimiter = ',')]
    oidc_audiences: Vec<String>,
    /// Shared pairing bearer token (used in pairing_token mode, or as machine override in oidc mode).
    #[arg(long, env = "AE_PAIRING_TOKEN")]
    pairing_token: Option<String>,
    /// Control Plane Hub URL for remote Stations running on per-infra auto-rotating leases.
    #[arg(long, env = "MDT_HUB_URL")]
    hub_url: Option<String>,
    /// Initial single-use bootstrap refresh token (`mdk_irt_...`) for enrolling with the Control Plane Hub.
    #[arg(long, env = "MDT_HUB_REFRESH_TOKEN")]
    hub_refresh_token: Option<String>,
    /// Optional PEM certificate chain path to enable native PQ TLS 1.3 (`X25519MLKEM768`) HTTPS/WSS.
    #[arg(long, env = "METRODECK_TLS_CERT")]
    tls_cert: Option<PathBuf>,
    /// Optional PEM private key path paired with `--tls-cert` for native PQ TLS 1.3 HTTPS/WSS.
    #[arg(long, env = "METRODECK_TLS_KEY")]
    tls_key: Option<PathBuf>,
    /// Run as a stdio MCP server (used automatically by managed Claude/AGY/Codex sessions).
    #[arg(long)]
    mcp: bool,
    /// Run as a detached persistent `metrodeck-pty` (`mdpty/v1`) sidecar server hosting PTY
    /// sessions across daemon restarts and self-updates.
    #[arg(long)]
    pty_server: bool,
    /// Socket / endpoint descriptor path when running with `--pty-server`.
    #[arg(long, env = "METRODECK_PTY_SOCKET")]
    socket: Option<PathBuf>,
    /// Allow the agent CLIs to send their usual telemetry and crash reports.
    ///
    /// MetroDeck opts them out by default; pass this to restore each CLI's own behaviour. It does
    /// not affect whether a provider may train on your prompts, which is an account setting on
    /// their side.
    #[arg(long, env = "METRODECK_ALLOW_PROVIDER_TELEMETRY")]
    allow_provider_telemetry: bool,
    /// Run in client-only mode: owns local account state, cloud sync, durable outbox, and peer
    /// federation, but refuses local agent spawning and skips local tmux/ACP recovery loops.
    #[arg(long, env = "METRODECK_CLIENT_ONLY")]
    client_only: bool,
    /// Run as a headless Standalone Machine (Homelab / VPS / Linux server) hosting remote agents,
    /// projects, telemetry, and self-updates under your account without requiring a Desktop UI.
    #[arg(long, env = "METRODECK_HEADLESS")]
    headless: bool,
}

/// Non-blocking `axum::serve::Listener` terminating TLS 1.3 with hybrid PQ (`X25519MLKEM768`)
/// key exchange while bounding per-connection handshakes so slow clients never stall `accept()`.
struct PqcTlsListener {
    local_addr: std::net::SocketAddr,
    rx: tokio::sync::mpsc::Receiver<(
        tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
        std::net::SocketAddr,
    )>,
}

impl PqcTlsListener {
    fn spawn(
        tcp: tokio::net::TcpListener,
        acceptor: tokio_rustls::TlsAcceptor,
    ) -> std::io::Result<Self> {
        let local_addr = tcp.local_addr()?;
        let (tx, rx) = tokio::sync::mpsc::channel(256);
        tokio::spawn(async move {
            loop {
                match tcp.accept().await {
                    Ok((stream, peer_addr)) => {
                        let acceptor = acceptor.clone();
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let _ = stream.set_nodelay(true);
                            match tokio::time::timeout(
                                std::time::Duration::from_secs(10),
                                acceptor.accept(stream),
                            )
                            .await
                            {
                                Ok(Ok(tls_stream)) => {
                                    let _ = tx.send((tls_stream, peer_addr)).await;
                                }
                                Ok(Err(err)) => {
                                    tracing::debug!(peer = %peer_addr, error = %err, "TLS handshake failed");
                                }
                                Err(_) => {
                                    tracing::debug!(peer = %peer_addr, "TLS handshake timed out");
                                }
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "TCP accept error on TLS listener");
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                }
            }
        });
        Ok(Self { local_addr, rx })
    }
}

impl axum::serve::Listener for PqcTlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(pair) => pair,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local_addr)
    }
}

fn is_loopback_bind_addr(bind_addr: &str) -> bool {
    let trimmed = bind_addr.trim();
    if let Ok(sock) = trimmed.parse::<std::net::SocketAddr>() {
        return sock.ip().is_loopback();
    }
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Install MetroDeck's pure-Rust hybrid PQ TLS 1.3 provider (`X25519MLKEM768` first)
    // before any outbound HTTPS client or TLS server initializes.
    let pqc_tls_active = metrodeck_vault::install_pqc_rustls_provider();

    let args = Args::parse();
    if args.mcp {
        return metrodeck_server::mcp::run_stdio_mcp_server().await;
    }
    if args.pty_server {
        let sock = args
            .socket
            .unwrap_or_else(metrodeck_pty::default_socket_path);
        return metrodeck_pty::run_pty_sidecar_server(&sock).await;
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
    if !args.oidc_audiences.is_empty() {
        config.oidc_audiences = args
            .oidc_audiences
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
    if let Some(cert) = args.tls_cert {
        config.tls_cert_path = Some(cert);
    }
    if let Some(key) = args.tls_key {
        config.tls_key_path = Some(key);
    }
    if args.client_only {
        config.client_only = true;
    }
    if args.headless {
        config.headless = true;
    }
    if config.client_only {
        config.enable_local_agent_exec = false;
    }
    if config.tls_cert_path.is_some() != config.tls_key_path.is_some() {
        anyhow::bail!("Both --tls-cert and --tls-key must be provided together to enable native PQ TLS 1.3");
    }

    let allow_insecure_bind = std::env::var("METRODECK_ALLOW_INSECURE_BIND")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    if config.auth_mode == metrodeck_protocol::InfraAuthMode::Disabled
        && !is_loopback_bind_addr(&config.bind_addr)
        && !allow_insecure_bind
    {
        anyhow::bail!(
            "Refusing to bind non-loopback address '{}' with auth_mode=disabled. Configure --auth-mode pairing_token or --auth-mode oidc, bind to 127.0.0.1, or set METRODECK_ALLOW_INSECURE_BIND=1 to override.",
            config.bind_addr
        );
    }

    // Bind the primary TCP listener FIRST — strictly BEFORE opening SQLite, resetting session
    // statuses, reaping ACP children, resuming interrupted ACP turns, or cleaning up compute jobs!
    // If another daemon instance already owns `bind_addr`, exiting on `AddrInUse` here guarantees
    // zero side effects on live sessions and prevents duplicate-daemon restart loops from tripping
    // ACP crash-recovery circuit breakers. Retry briefly on `AddrInUse` so an overlapping clean
    // restart hands off the port smoothly.
    let bind_addr = config.bind_addr.clone();
    let mut bind_attempt = 0u32;
    let listener = loop {
        match tokio::net::TcpListener::bind(&bind_addr).await {
            Ok(l) => break l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && bind_attempt < 25 => {
                bind_attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            }
            Err(e) => return Err(e.into()),
        }
    };

    let store = Store::open(&config.db_path)?;
    metrodeck_server::updater::mark_process_started();
    // Reset any stale 'working' / 'waiting_on_subagents' agent sessions from a prior daemon exit back to 'idle'.
    if let Ok(sessions) = store.list_agent_sessions() {
        for mut sess in sessions {
            if sess.status.is_mid_turn() {
                sess.status = metrodeck_protocol::EntityStatus::Idle;
                sess.updated_at = chrono::Utc::now();
                let _ = store.upsert_agent_session(sess.clone());
                let _ = store.update_entity_status(&sess.entity_id, metrodeck_protocol::EntityStatus::Idle);
            }
        }
    }
    let auth_mode = config.auth_mode;
    let tls_pair = match (&config.tls_cert_path, &config.tls_key_path) {
        (Some(cert), Some(key)) => Some((cert.clone(), key.clone())),
        _ => None,
    };
    // The CLI flag only ever turns the opt-out off; config decides otherwise. Resolved before any
    // agent can be launched, since this is read when their environment is built.
    let disable_provider_telemetry = config.disable_provider_telemetry && !args.allow_provider_telemetry;
    metrodeck_server::privacy::set_provider_telemetry_disabled(disable_provider_telemetry);
    if disable_provider_telemetry {
        tracing::info!(
            not_covered = ?metrodeck_server::privacy::runtimes_without_telemetry_opt_out(),
            "agent CLI telemetry opt-out enabled (provider training policy is an account setting and unaffected)"
        );
    }

    let state = AppState::new(config, store);
    if auth_mode == metrodeck_protocol::InfraAuthMode::Oidc
        && !metrodeck_server::auth::daemon_oidc_audience_configured(&state)
    {
        tracing::warn!(
            oidc_issuer = ?state.config.oidc_issuer,
            "OIDC auth mode is active for a custom issuer without an expected audience ('aud') — remote clients will receive HTTP 401 until --oidc-audience or METRODECK_OIDC_AUDIENCE is configured"
        );
    }
    metrodeck_server::engine::rehydrate_prompt_queues_from_store(&state);
    // Restore persisted regular terminal sessions across daemon restarts/updates (reattaching to
    // surviving detached `ae-term-*` tmux sessions on Unix or cleanly respawning with the same ID).
    let _ = state.vm_terminals.restore_persisted_terminals(&state).await;
    // Repair sessions recorded against the `local-default` placeholder before it was possible to
    // resolve which Infra this machine is. Idempotent, and a no-op when that cannot be
    // determined unambiguously.
    metrodeck_server::self_host::backfill_local_default_sessions(&state);
    if !state.config.client_only {
        // Strictly reap any orphaned ACP child processes left behind by a prior daemon instance
        // BEFORE resuming interrupted ACP turns so two copies of the same session can never run
        // concurrently on the same workspace.
        let reaped = metrodeck_server::acp::reap_orphaned_acp_processes(&state).await;
        if reaped > 0 {
            tracing::warn!(
                reaped,
                "reaped orphaned ACP session process(es) from previous daemon before resuming turns"
            );
        }
        metrodeck_server::engine::resume_interrupted_acp_turns(state.clone());
        metrodeck_server::recovery::spawn_tmux_recovery_supervisor(state.clone());
        metrodeck_server::pty_migration::spawn_pty_migration_supervisor(state.clone());
        metrodeck_server::subagent_pool::spawn_subagent_pool_supervisor(state.clone());
    }
    // Before taking requests: stop and clean up compute jobs a previous daemon left running
    // (it restarted mid-job), and report them as interrupted.
    metrodeck_server::compute_cleanup::recover_local_jobs_after_restart(&state);
    metrodeck_server::peer_federation::spawn_peer_event_relay(state.clone());
    metrodeck_server::queue_supervisor::spawn_prompt_queue_supervisor(state.clone());
    metrodeck_server::infra_registry::register_runtime_db_path(state.config.db_path.clone());
    metrodeck_server::infra_registry::spawn_event_loop_stall_watchdog();
    metrodeck_server::infra_registry::spawn_infra_health_watcher(state.clone());
    {
        // Background SQLite WAL passive checkpointer & bounded `events` retention pruner:
        // keeps WAL small off the hot HTTP write path, drains legacy ephemeral rows in small
        // non-blocking batches, and records SQLite probe latency for machine disk-stall telemetry.
        let maint_store = state.store.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            let mut tick_count: u64 = 0;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(20));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                tick_count = tick_count.wrapping_add(1);
                let store_bg = maint_store.clone();
                let do_prune = tick_count == 1 || tick_count % 3 == 0;
                let _ = tokio::task::spawn_blocking(move || {
                    if do_prune {
                        let _ = store_bg.prune_events_batch(
                            &["agent.transcript_updated"],
                            50_000,
                            2_000,
                        );
                    }
                    let probe_start = std::time::Instant::now();
                    let _ = store_bg.wal_checkpoint_passive();
                    let probe_ms = probe_start.elapsed().as_millis().min(u64::MAX as u128) as u64;
                    metrodeck_server::infra_registry::record_db_probe_latency_ms(probe_ms);
                })
                .await;
            }
        });
    }
    metrodeck_server::cli_auto_update::spawn_agent_cli_auto_updater(state.clone());
    metrodeck_server::storage_sync::spawn_storage_auto_sync_watcher(state.clone());
    metrodeck_server::infra_leases::spawn_hub_lease_refresher(state.clone());
    metrodeck_server::specflow_tasks::spawn_specflow_task_supervisor(state.clone());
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
    // Pre-warm the parsed transcript cache for the most recently active sessions in the background
    // so the very first session open after a daemon restart is instant.
    metrodeck_server::transcript::spawn_startup_transcript_prewarmer(state.clone());

    let app = build_router(state.clone());
    state
        .peer_listener
        .attach_router(app.clone(), tls_pair.is_some());

    metrodeck_server::resource_guard::spawn_daemon_headroom_setup(state.clone());
    {
        let boot_state = state.clone();
        tokio::spawn(async move {
            let st = boot_state.clone();
            let _ = tokio::task::spawn_blocking(move || {
                // If the user already signed into an OIDC account on this desktop machine (and never
                // explicitly disabled Local Hosting), ensure secure OIDC-authenticated peer hosting +
                // unique machine Infra record are ready before reconciling the hot peer listener.
                metrodeck_server::infra_registry::ensure_auto_local_hosting_for_account(&st);
            })
            .await;
            boot_state.peer_listener.reconcile(&boot_state);
        });
    }

    // Bounded graceful shutdown: when SIGTERM, Ctrl-C, or an in-process self-restart fires, give
    // active HTTP requests up to 3s to drain cleanly, then forcibly drop the server future so
    // long-lived SSE (`/api/v1/events/stream`) or WebSocket (`/tmux/ws`) streams can NEVER hang
    // `ae-daemon` past systemd's `TimeoutStopSec` and leave a zombie holding `:8420`.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let signal_task = tokio::spawn(async move {
        daemon_shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });
    let mut drain_rx = shutdown_rx.clone();
    let graceful_signal = async move {
        let _ = drain_rx.wait_for(|&v| v).await;
    };
    let mut deadline_rx = shutdown_rx.clone();
    let hard_drain_deadline = async move {
        let _ = deadline_rx.wait_for(|&v| v).await;
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    };

    if let Some((cert_path, key_path)) = tls_pair {
        let tls_cfg = metrodeck_vault::load_pqc_tls_server_config(&cert_path, &key_path)?;
        let tls_listener =
            PqcTlsListener::spawn(listener, tokio_rustls::TlsAcceptor::from(tls_cfg))?;
        tracing::info!(
            addr = %bind_addr,
            auth_mode = ?auth_mode,
            pqc_tls_active,
            tls = "tls13-x25519-mlkem768",
            "metrodeck daemon listening over native hybrid PQ TLS 1.3 (least-permissible mode)"
        );
        let make_svc = tower::service_fn(
            move |incoming: axum::serve::IncomingStream<'_, PqcTlsListener>| {
                let addr = *incoming.remote_addr();
                let svc = app
                    .clone()
                    .layer(axum::Extension(axum::extract::ConnectInfo(addr)));
                async move { Ok::<_, std::convert::Infallible>(svc) }
            },
        );
        let server_fut = std::future::IntoFuture::into_future(
            axum::serve(tls_listener, make_svc).with_graceful_shutdown(graceful_signal),
        );
        tokio::pin!(server_fut);
        tokio::select! {
            res = &mut server_fut => { res?; }
            _ = hard_drain_deadline => {
                tracing::warn!(
                    "graceful TLS HTTP drain timed out after 3s with active streaming connections; forcing server shutdown"
                );
            }
        }
    } else {
        tracing::info!(
            addr = %bind_addr,
            auth_mode = ?auth_mode,
            pqc_tls_active,
            "metrodeck daemon listening (least-permissible mode)"
        );
        let server_fut = std::future::IntoFuture::into_future(
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(graceful_signal),
        );
        tokio::pin!(server_fut);
        tokio::select! {
            res = &mut server_fut => { res?; }
            _ = hard_drain_deadline => {
                tracing::warn!(
                    "graceful HTTP drain timed out after 3s with active streaming connections; forcing server shutdown"
                );
            }
        }
    }
    signal_task.abort();

    // Signal graceful shutdown to regular terminals BEFORE exit so detaching tmux clients never
    // wipe persisted terminals from SQLite; detached `ae-term-*` tmux sessions stay alive.
    state.vm_terminals.begin_shutdown();

    // Cleanly terminate all live ACP child process groups before exiting so a restarting daemon
    // never leaves an old ACP agent editing files concurrently with a resumed copy. Detached tmux
    // sessions are intentionally left untouched so they survive daemon restarts.
    let closed_acp = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        state.acp.close_all_sessions(),
    )
    .await
    .unwrap_or(0);
    if closed_acp > 0 {
        tracing::info!(
            closed_acp,
            "terminated live ACP session child processes during graceful daemon shutdown"
        );
    }

    let exit_code = metrodeck_server::updater::requested_shutdown_exit_code();
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

async fn daemon_shutdown_signal() {
    let self_restart = metrodeck_server::updater::wait_for_self_restart_shutdown();
    #[cfg(unix)]
    {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        let sigterm = async {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                sig.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = ctrl_c => {}
            _ = sigterm => {}
            _ = self_restart => {}
        }
    }
    #[cfg(not(unix))]
    {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        tokio::select! {
            _ = ctrl_c => {}
            _ = self_restart => {}
        }
    }
}

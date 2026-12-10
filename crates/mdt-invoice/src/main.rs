use mdt_invoice::{
    DEFAULT_BIND, InvoiceAppState, InvoiceLedger, InvoiceServiceConfig, build_router,
    default_manifests,
};
use mdt_sdk::{
    DEFAULT_CORE_URL, register_tools, require_auth_for_bind, resolve_service_auth_token,
};
use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "mdt-invoice",
    version,
    about = "SQLite WAL invoice drafting & trusted host-side sending tool provider for MetroDeck"
)]
struct Cli {
    /// Address to bind the HTTP tool server on.
    #[arg(long, env = "AET_INVOICE_BIND", default_value = DEFAULT_BIND)]
    bind: String,

    /// Path to the SQLite WAL ledger file.
    #[arg(long, env = "AET_INVOICE_DB", default_value = "./data/invoices.db")]
    db: PathBuf,

    /// Base URL of the core `metrodeck` daemon for `--register`.
    #[arg(long, env = "METRODECK_URL", default_value = DEFAULT_CORE_URL)]
    core: String,

    /// Public/local endpoint URL advertised to `metrodeck` (defaults to `http://<bind>`).
    #[arg(long, env = "AET_INVOICE_ENDPOINT")]
    endpoint: Option<String>,

    /// Optional bearer token required on incoming `POST /invoke` calls (also falls back to `MDT_AUTH_TOKEN`).
    #[arg(long, env = "AET_INVOICE_AUTH_TOKEN")]
    auth_token: Option<String>,

    /// Path to a file containing the bearer auth token (preferred over `--auth-token` CLI argv).
    #[arg(long, env = "AET_INVOICE_AUTH_TOKEN_FILE")]
    auth_token_file: Option<PathBuf>,

    /// Auto-generate a random bearer token on startup if none is explicitly configured.
    #[arg(long, env = "MDT_STRICT_AUTH")]
    strict_auth: bool,

    /// Allow unauthenticated loopback `invoice.send` calls when no bearer token is configured (insecure; local dev only).
    #[arg(long)]
    insecure_no_auth: bool,

    /// Hot-register invoice tool manifests (`invoice.create_draft`, `invoice.send`, etc.) with `metrodeck`.
    #[arg(long)]
    register: bool,

    /// Register manifests with `metrodeck` and exit without starting the HTTP server.
    #[arg(long)]
    register_only: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let endpoint = cli
        .endpoint
        .unwrap_or_else(|| format!("http://{}", cli.bind));

    let (auth_token, auth_token_generated) = resolve_service_auth_token(
        cli.auth_token,
        cli.auth_token_file.as_deref(),
        "MDT_AUTH_TOKEN",
        &cli.bind,
        cli.strict_auth,
        cli.insecure_no_auth,
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    if auth_token_generated {
        info!(
            bind = %cli.bind,
            "auto-generated ephemeral bearer auth token (configure --auth-token-file or MDT_AUTH_TOKEN for a persistent token)"
        );
    }

    if cli.register || cli.register_only {
        let mut manifests = default_manifests(&endpoint);
        if let Some(tok) = &auth_token {
            for m in &mut manifests {
                m.auth_token = Some(tok.clone());
            }
        }
        info!(core = %cli.core, count = manifests.len(), "registering invoice tools with metrodeck");
        register_tools(&cli.core, &manifests).await?;
        info!("invoice tool manifests registered (least-privilege default_effect=deny)");
        if cli.register_only {
            return Ok(());
        }
    }

    require_auth_for_bind(&cli.bind, auth_token.as_deref())
        .map_err(|e| anyhow::anyhow!(e))?;

    let ledger = InvoiceLedger::open(&cli.db)?;
    let mut config = InvoiceServiceConfig::from_env(auth_token);
    config.allow_insecure_no_auth = cli.insecure_no_auth;
    let webhook_configured = config.webhook_url.is_some();
    let app = build_router(InvoiceAppState::new(ledger, config));

    let listener = tokio::net::TcpListener::bind(&cli.bind)
        .await
        .with_context(|| format!("bind mdt-invoice on {}", cli.bind))?;

    info!(
        bind = %cli.bind,
        db = %cli.db.display(),
        webhook_configured = webhook_configured,
        "mdt-invoice tool server listening"
    );

    axum::serve(listener, app)
        .await
        .context("mdt-invoice server exited unexpectedly")?;
    Ok(())
}

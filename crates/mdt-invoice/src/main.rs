use mdt_invoice::{
    DEFAULT_BIND, InvoiceAppState, InvoiceLedger, InvoiceServiceConfig, build_router,
    default_manifests,
};
use mdt_sdk::{DEFAULT_CORE_URL, register_tools, require_auth_for_bind};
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

    /// Optional bearer token required on incoming `POST /invoke` calls.
    #[arg(long, env = "AET_INVOICE_AUTH_TOKEN")]
    auth_token: Option<String>,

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

    if cli.register || cli.register_only {
        let mut manifests = default_manifests(&endpoint);
        if let Some(tok) = &cli.auth_token {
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

    require_auth_for_bind(&cli.bind, cli.auth_token.as_deref())
        .map_err(|e| anyhow::anyhow!(e))?;

    let ledger = InvoiceLedger::open(&cli.db)?;
    let config = InvoiceServiceConfig::from_env(cli.auth_token);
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

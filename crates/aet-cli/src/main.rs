use aet_cli::{builtin_manifests, load_manifests_from_dir, probe_services};
use aet_sdk::{DEFAULT_CORE_URL, register_tools};
use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "aet",
    version,
    about = "Unified CLI for auto-entity-tools: register built-in/custom tools and check service health"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Register all built-in tool manifests (aet-invoice + aet-stt) with `auto-entity`.
    Register {
        /// Base URL of the core `auto-entity` daemon.
        #[arg(long, env = "AUTO_ENTITY_URL", default_value = DEFAULT_CORE_URL)]
        core: String,

        /// Endpoint URL for the `aet-invoice` provider.
        #[arg(
            long,
            env = "AET_INVOICE_ENDPOINT",
            default_value = aet_invoice::DEFAULT_ENDPOINT
        )]
        invoice_url: String,

        /// Endpoint URL for the `aet-stt` provider.
        #[arg(
            long,
            env = "AET_STT_ENDPOINT",
            default_value = aet_stt::DEFAULT_ENDPOINT
        )]
        stt_url: String,
    },

    /// Load custom user-defined tool manifests (.json/.toml) from a directory and register them.
    RegisterDir {
        /// Directory containing custom tool manifest files.
        dir: PathBuf,

        /// Base URL of the core `auto-entity` daemon.
        #[arg(long, env = "AUTO_ENTITY_URL", default_value = DEFAULT_CORE_URL)]
        core: String,

        /// Validate and print loaded manifests without POSTing to `auto-entity`.
        #[arg(long)]
        dry_run: bool,
    },

    /// Check `/health` status of `auto-entity` core and local tool providers.
    Status {
        /// Base URL of the core `auto-entity` daemon.
        #[arg(long, env = "AUTO_ENTITY_URL", default_value = DEFAULT_CORE_URL)]
        core: String,

        /// Endpoint URL for `aet-invoice`.
        #[arg(
            long,
            env = "AET_INVOICE_ENDPOINT",
            default_value = aet_invoice::DEFAULT_ENDPOINT
        )]
        invoice_url: String,

        /// Endpoint URL for `aet-stt`.
        #[arg(
            long,
            env = "AET_STT_ENDPOINT",
            default_value = aet_stt::DEFAULT_ENDPOINT
        )]
        stt_url: String,

        /// Output health check results as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Print all built-in tool manifests as JSON (useful for auditing least-privilege defaults).
    ListManifests {
        #[arg(
            long,
            env = "AET_INVOICE_ENDPOINT",
            default_value = aet_invoice::DEFAULT_ENDPOINT
        )]
        invoice_url: String,

        #[arg(
            long,
            env = "AET_STT_ENDPOINT",
            default_value = aet_stt::DEFAULT_ENDPOINT
        )]
        stt_url: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Command::Register {
            core,
            invoice_url,
            stt_url,
        } => {
            let manifests = builtin_manifests(&invoice_url, &stt_url);
            register_tools(&core, &manifests).await?;
            println!(
                "Registered {} built-in tool manifest(s) with {core}:",
                manifests.len()
            );
            for m in &manifests {
                println!(
                    "  - {:24} [effect={:?}, lockai={}, endpoint={}]",
                    m.name, m.default_effect, m.expose_to_lockai, m.endpoint
                );
            }
        }

        Command::RegisterDir { dir, core, dry_run } => {
            let loaded = load_manifests_from_dir(&dir)?;
            if loaded.is_empty() {
                bail!("no .json or .toml tool manifests found in {}", dir.display());
            }

            let manifests: Vec<_> = loaded.iter().map(|(_, m)| m.clone()).collect();
            if dry_run {
                println!(
                    "Validated {} custom tool manifest(s) from {} (dry-run):",
                    manifests.len(),
                    dir.display()
                );
                for (path, m) in &loaded {
                    println!(
                        "  - {:24} ({:?}) from {}",
                        m.name,
                        m.transport,
                        path.display()
                    );
                }
                return Ok(());
            }

            register_tools(&core, &manifests).await?;
            println!(
                "Registered {} custom tool manifest(s) from {} with {core}:",
                manifests.len(),
                dir.display()
            );
            for (path, m) in &loaded {
                println!(
                    "  - {:24} [effect={:?}, lockai={}] ({})",
                    m.name,
                    m.default_effect,
                    m.expose_to_lockai,
                    path.display()
                );
            }
        }

        Command::Status {
            core,
            invoice_url,
            stt_url,
            json,
        } => {
            let checks = probe_services(&core, &invoice_url, &stt_url).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&checks)?);
                return Ok(());
            }

            println!("{:<18} {:<10} {:<28} DETAIL", "SERVICE", "STATUS", "ENDPOINT");
            println!("{}", "-".repeat(78));
            for chk in &checks {
                let status = if chk.reachable { "UP" } else { "DOWN" };
                let detail = if let Some(err) = &chk.error {
                    err.clone()
                } else if let Some(d) = &chk.detail {
                    let ver = d
                        .get("version")
                        .and_then(|v| v.as_str())
                        .unwrap_or("ok");
                    format!("v{ver}")
                } else {
                    "ok".to_string()
                };
                println!(
                    "{:<18} {:<10} {:<28} {}",
                    chk.name, status, chk.endpoint, detail
                );
            }
        }

        Command::ListManifests {
            invoice_url,
            stt_url,
        } => {
            let manifests = builtin_manifests(&invoice_url, &stt_url);
            println!("{}", serde_json::to_string_pretty(&manifests)?);
        }
    }

    Ok(())
}

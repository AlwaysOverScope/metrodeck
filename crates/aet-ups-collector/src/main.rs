use aet_sdk::{DEFAULT_CORE_URL, InfraKind};
use aet_ups_collector::{CollectorConfig, collect_payloads, push_once};
use anyhow::{Result, bail};
use clap::Parser;
use std::collections::BTreeMap;
use std::time::Duration;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "aet-ups-collector",
    version,
    about = "Linux homelab & NUT UPS telemetry collector for auto-entity"
)]
struct Cli {
    /// Base URL of the core `auto-entity` daemon (`POST /api/v1/infra/telemetry`).
    #[arg(long, env = "AUTO_ENTITY_URL", default_value = DEFAULT_CORE_URL)]
    core: String,

    /// Stable node identifier (defaults to system hostname).
    #[arg(long, env = "AET_NODE_ID")]
    node_id: Option<String>,

    /// Human-readable display name for this host.
    #[arg(long, env = "AET_NODE_NAME")]
    node_name: Option<String>,

    /// Infrastructure kind (`homelab_host`, `proxmox_node`, `docker_host`, `nas`, `custom:<name>`).
    #[arg(long, env = "AET_HOST_KIND", default_value = "homelab_host")]
    kind: String,

    /// Optional NUT UPS target passed to `upsc`, e.g. `cyberpower@localhost`.
    #[arg(long, env = "AET_NUT_UPS")]
    ups: Option<String>,

    /// Optional explicit node ID for the UPS telemetry record (defaults to `<node_id>-ups`).
    #[arg(long, env = "AET_UPS_NODE_ID")]
    ups_node_id: Option<String>,

    /// Optional display name for the UPS node.
    #[arg(long, env = "AET_UPS_NAME")]
    ups_name: Option<String>,

    /// Path or binary name for the NUT `upsc` client.
    #[arg(long, env = "AET_UPSC_BIN", default_value = "upsc")]
    upsc_bin: String,

    /// Collection & push interval in seconds when running continuously.
    #[arg(long, env = "AET_COLLECT_INTERVAL_SECS", default_value_t = 30)]
    interval_secs: u64,

    /// Collect and push once, then exit.
    #[arg(long)]
    once: bool,

    /// Collect and print JSON payloads to stdout without pushing to `auto-entity`.
    #[arg(long)]
    dry_run: bool,

    /// Extra key=value labels to attach to telemetry payloads (repeatable).
    #[arg(long = "label", value_name = "KEY=VALUE")]
    labels: Vec<String>,
}

fn detect_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "homelab-host".to_string())
}

fn parse_kind(raw: &str) -> Result<InfraKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "homelab_host" => Ok(InfraKind::HomelabHost),
        "proxmox_node" => Ok(InfraKind::ProxmoxNode),
        "proxmox_vm" => Ok(InfraKind::ProxmoxVm),
        "docker_host" => Ok(InfraKind::DockerHost),
        "ups" => Ok(InfraKind::Ups),
        "nas" => Ok(InfraKind::Nas),
        "network_device" => Ok(InfraKind::NetworkDevice),
        "sensor" => Ok(InfraKind::Sensor),
        other => {
            if let Some(custom) = other.strip_prefix("custom:") {
                Ok(InfraKind::Custom(custom.to_string()))
            } else {
                bail!(
                    "unknown --kind '{raw}' (expected homelab_host, proxmox_node, docker_host, nas, ups, or custom:<name>)"
                )
            }
        }
    }
}

fn parse_labels(raw: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for entry in raw {
        let Some((k, v)) = entry.split_once('=') else {
            bail!("invalid --label '{entry}': expected KEY=VALUE");
        };
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    Ok(map)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let hostname = detect_hostname();
    let node_id = cli.node_id.unwrap_or_else(|| hostname.clone());
    let node_name = cli.node_name.unwrap_or_else(|| hostname.clone());
    let host_kind = parse_kind(&cli.kind)?;
    let labels = parse_labels(&cli.labels)?;

    let cfg = CollectorConfig {
        core_url: cli.core,
        node_id,
        node_name,
        host_kind,
        ups_target: cli.ups,
        ups_node_id: cli.ups_node_id,
        ups_display_name: cli.ups_name,
        upsc_bin: cli.upsc_bin,
        labels,
    };

    if cli.dry_run {
        let payloads = collect_payloads(&cfg).await;
        println!("{}", serde_json::to_string_pretty(&payloads)?);
        return Ok(());
    }

    if cli.once {
        let resps = push_once(&cfg).await?;
        info!(
            core = %cfg.core_url,
            pushed = resps.len(),
            "pushed telemetry snapshot to auto-entity"
        );
        return Ok(());
    }

    let interval = Duration::from_secs(cli.interval_secs.max(1));
    info!(
        core = %cfg.core_url,
        node_id = %cfg.node_id,
        ups = ?cfg.ups_target,
        interval_secs = interval.as_secs(),
        "starting continuous homelab & UPS telemetry collector"
    );

    let mut ticker = tokio::time::interval(interval);
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                match push_once(&cfg).await {
                    Ok(resps) => info!(pushed = resps.len(), "pushed telemetry snapshot"),
                    Err(e) => error!(error = %e, "failed to push telemetry snapshot"),
                }
            }
            _ = tokio::signal::ctrl_c() => {
                info!("received Ctrl-C, shutting down telemetry collector");
                break;
            }
        }
    }

    Ok(())
}

use mdt_sdk::{
    DEFAULT_CORE_URL, register_tools, require_auth_for_bind, resolve_service_auth_token,
};
use mdt_stt::{
    DEFAULT_BIND, SttAppState, SttBackend, SttConfig, build_router, default_manifests,
};
use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "mdt-stt",
    version,
    about = "Speech-to-Text (STT) tool provider for MetroDeck"
)]
struct Cli {
    /// Address to bind the HTTP tool server on.
    #[arg(long, env = "AET_STT_BIND", default_value = DEFAULT_BIND)]
    bind: String,

    /// STT engine backend (`mock`, `whisper_cli`, `openai_compat`).
    #[arg(long, env = "AET_STT_BACKEND", value_enum, default_value_t = SttBackend::Mock)]
    backend: SttBackend,

    /// Binary name or path when `--backend whisper_cli` is selected.
    #[arg(long, env = "WHISPER_BIN", default_value = "whisper-cli")]
    whisper_bin: String,

    /// Optional GGML/Whisper model path passed via `-m` when `--backend whisper_cli` is selected.
    #[arg(long, env = "WHISPER_MODEL_PATH")]
    whisper_model: Option<PathBuf>,

    /// Target `/v1/audio/transcriptions` URL when `--backend openai_compat` is selected.
    #[arg(
        long,
        env = "STT_OPENAI_URL",
        default_value = "http://127.0.0.1:8000/v1/audio/transcriptions"
    )]
    openai_url: String,

    /// Model name sent to `openai_compat` endpoints.
    #[arg(long, env = "STT_OPENAI_MODEL", default_value = "whisper-1")]
    openai_model: String,

    /// Host-only API key for `openai_compat` endpoints (never exposed to sandboxes).
    #[arg(long, env = "STT_API_KEY")]
    openai_api_key: Option<String>,

    /// Base URL of the core `metrodeck` daemon for `--register`.
    #[arg(long, env = "METRODECK_URL", default_value = DEFAULT_CORE_URL)]
    core: String,

    /// Public/local endpoint URL advertised to `metrodeck` (defaults to `http://<bind>`).
    #[arg(long, env = "AET_STT_ENDPOINT")]
    endpoint: Option<String>,

    /// Optional bearer token required on incoming `POST /invoke` calls (also falls back to `MDT_AUTH_TOKEN`).
    #[arg(long, env = "AET_STT_AUTH_TOKEN")]
    auth_token: Option<String>,

    /// Path to a file containing the bearer auth token (preferred over `--auth-token` CLI argv).
    #[arg(long, env = "AET_STT_AUTH_TOKEN_FILE")]
    auth_token_file: Option<PathBuf>,

    /// Auto-generate a random bearer token on startup if none is explicitly configured.
    #[arg(long, env = "MDT_STRICT_AUTH")]
    strict_auth: bool,

    /// Opt out of strict-auth auto-generation on loopback binds (local dev only).
    #[arg(long)]
    insecure_no_auth: bool,

    /// Optional explicit directory confining `file_path` reads (disabled when omitted).
    #[arg(long, env = "AET_STT_ALLOWED_AUDIO_DIR")]
    allowed_audio_dir: Option<PathBuf>,

    /// Hot-register `stt.transcribe` with `metrodeck` (least-privilege `default_effect=deny`).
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
        info!(core = %cli.core, "registering stt.transcribe with metrodeck");
        register_tools(&cli.core, &manifests).await?;
        info!("stt.transcribe registered (expose_to_lockai=false, default_effect=deny)");
        if cli.register_only {
            return Ok(());
        }
    }

    require_auth_for_bind(&cli.bind, auth_token.as_deref())
        .map_err(|e| anyhow::anyhow!(e))?;

    let config = SttConfig {
        backend: cli.backend,
        whisper_bin: cli.whisper_bin,
        whisper_model: cli.whisper_model,
        openai_url: cli.openai_url,
        openai_model: cli.openai_model,
        openai_api_key: cli.openai_api_key,
        auth_token,
        allowed_audio_dir: cli.allowed_audio_dir,
    };

    let backend_name = config.backend.as_str();
    let app = build_router(SttAppState::new(config));

    let listener = tokio::net::TcpListener::bind(&cli.bind)
        .await
        .with_context(|| format!("bind mdt-stt on {}", cli.bind))?;

    info!(
        bind = %cli.bind,
        backend = backend_name,
        "mdt-stt tool server listening"
    );

    axum::serve(listener, app)
        .await
        .context("mdt-stt server exited unexpectedly")?;
    Ok(())
}

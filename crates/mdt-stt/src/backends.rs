use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use mdt_sdk::{build_safe_http_client, read_response_text_capped, validate_outbound_url};
use reqwest::Client;
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use uuid::Uuid;

const SAFE_WHISPER_ENV_VARS: &[&str] = &["PATH", "HOME", "TMPDIR", "USER", "LANG", "LC_ALL"];
const WHISPER_CLI_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_STT_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

async fn read_stream_capped<R: AsyncRead + Unpin>(reader: R, max_bytes: usize) -> Result<Vec<u8>> {
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    let mut buf = Vec::new();
    limited.read_to_end(&mut buf).await?;
    if buf.len() > max_bytes {
        bail!("whisper CLI output exceeded maximum allowed size of {max_bytes} bytes");
    }
    Ok(buf)
}

/// RAII guard that removes a private temporary audio file even if the async future is
/// cancelled or times out.
struct TempFileGuard {
    path: PathBuf,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Hard upper bound on decoded audio payload size (25 MiB) to prevent memory exhaustion.
pub const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

/// Maximum base64 input length corresponding to `MAX_AUDIO_BYTES` (with padding & minor whitespace slack).
pub const MAX_AUDIO_BASE64_LEN: usize = (MAX_AUDIO_BYTES / 3 + 1) * 4 + 16;

/// Configurable STT backend engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SttBackend {
    /// Local development/testing fallback: extracts readable UTF-8 hints or returns a structured mock transcript.
    #[default]
    Mock,
    /// Executes a local `whisper-cli` (whisper.cpp) or `whisper` binary on an audio file.
    #[value(name = "whisper_cli")]
    WhisperCli,
    /// Forwards multipart audio to `faster-whisper-server`, `speaches`, or OpenAI `/v1/audio/transcriptions`.
    #[value(name = "openai_compat")]
    OpenAiCompat,
}

impl SttBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::WhisperCli => "whisper_cli",
            Self::OpenAiCompat => "openai_compat",
        }
    }
}

/// Runtime backend configuration for `mdt-stt`.
#[derive(Debug, Clone)]
pub struct SttConfig {
    pub backend: SttBackend,
    /// Executable name or path for `whisper_cli` backend (e.g. `whisper-cli` or `whisper`).
    pub whisper_bin: String,
    /// Optional model path for `whisper-cli -m <model>` (e.g. `ggml-base.en.bin`).
    pub whisper_model: Option<PathBuf>,
    /// Target URL for `openai_compat` backend (e.g. `http://127.0.0.1:8000/v1/audio/transcriptions`).
    pub openai_url: String,
    /// Model identifier sent to `openai_compat` endpoints.
    pub openai_model: String,
    /// Optional API key sent as `Authorization: Bearer <key>` to `openai_compat` endpoints (host-only).
    pub openai_api_key: Option<String>,
    /// Optional bearer token required on incoming `POST /invoke` calls from `metrodeck`.
    pub auth_token: Option<String>,
    /// Optional explicit directory confining `file_path` reads. When `None` (default),
    /// arbitrary host `file_path` reading is disabled (only `audio_base64` is accepted).
    pub allowed_audio_dir: Option<PathBuf>,
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            backend: SttBackend::Mock,
            whisper_bin: "whisper-cli".to_string(),
            whisper_model: None,
            openai_url: "http://127.0.0.1:8000/v1/audio/transcriptions".to_string(),
            openai_model: "whisper-1".to_string(),
            openai_api_key: None,
            auth_token: None,
            allowed_audio_dir: None,
        }
    }
}

/// Validate a BCP-47 / ISO-639 language argument before passing to a CLI backend.
/// Rejects leading `-`, whitespace, control chars, and shell metacharacters.
pub fn validate_language_arg(lang: &str) -> Result<&str> {
    let trimmed = lang.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        bail!("invalid language code: empty or too long");
    }
    if trimmed.starts_with('-') {
        bail!("invalid language code: must not start with '-'");
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.is_empty()
        || parts[0].len() < 2
        || parts[0].len() > 8
        || !parts[0].bytes().all(|b| b.is_ascii_alphabetic())
    {
        bail!("invalid language code '{trimmed}'");
    }
    for sub in &parts[1..] {
        if sub.is_empty() || sub.len() > 8 || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            bail!("invalid language code '{trimmed}'");
        }
    }
    Ok(trimmed)
}

/// Validate a configured whisper CLI binary or model path against option/argument injection.
pub fn validate_cli_path_arg(label: &str, raw: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        bail!("invalid {label}: must be non-empty and not start with '-'");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("invalid {label}: must not contain control characters");
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!("invalid {label}: must not contain '..' path traversal");
    }
    Ok(())
}

/// Validate a prompt hint before forwarding to `whisper-cli --prompt`.
pub fn validate_cli_prompt(prompt: &str) -> Result<&str> {
    let trimmed = prompt.trim();
    if trimmed.len() > 1024 {
        bail!("prompt_hint exceeds maximum length (1024 bytes)");
    }
    if trimmed.starts_with('-') {
        bail!("invalid prompt_hint: must not start with '-'");
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, ' ' | '\t'))
    {
        bail!("invalid prompt_hint: must not contain control characters");
    }
    Ok(trimmed)
}

/// Sanitize a user-provided filename to a safe basename (no path separators or control chars).
pub fn sanitize_audio_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("audio.wav");
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(128)
        .collect();
    if cleaned.is_empty() || cleaned.starts_with('.') || cleaned.starts_with('-') {
        "audio.wav".to_string()
    } else {
        cleaned
    }
}

async fn write_private_temp_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = tokio::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .await
        .with_context(|| format!("create private temp audio file {}", path.display()))?;
    file.write_all(bytes)
        .await
        .with_context(|| format!("write temp audio file {}", path.display()))?;
    file.flush().await?;
    Ok(())
}

/// Normalized input to any STT backend.
#[derive(Debug, Clone)]
pub struct TranscribeInput {
    pub audio_bytes: Vec<u8>,
    pub source_path: Option<PathBuf>,
    pub filename: String,
    pub language: Option<String>,
    pub prompt_hint: Option<String>,
}

/// Structured transcription output returned in `InvokeResponse.result`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptResult {
    pub text: String,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub bytes_processed: usize,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

/// Run transcription using the configured backend.
pub async fn transcribe(
    config: &SttConfig,
    http: &Client,
    input: TranscribeInput,
) -> Result<TranscriptResult> {
    let started = Instant::now();
    match config.backend {
        SttBackend::Mock => transcribe_mock(input, started),
        SttBackend::WhisperCli => transcribe_whisper_cli(config, input, started).await,
        SttBackend::OpenAiCompat => transcribe_openai_compat(config, http, input, started).await,
    }
}

fn transcribe_mock(input: TranscribeInput, started: Instant) -> Result<TranscriptResult> {
    let bytes_processed = input.audio_bytes.len();
    let utf8_hint = std::str::from_utf8(&input.audio_bytes)
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| !c.is_control() || c.is_whitespace()));

    let text = if let Some(decoded) = utf8_hint {
        decoded.to_string()
    } else if let Some(hint) = input.prompt_hint.as_deref().filter(|s| !s.trim().is_empty()) {
        format!("[mock transcript ({bytes_processed} bytes)] {}", hint.trim())
    } else {
        format!(
            "[mock transcript] decoded {} bytes from {}",
            bytes_processed, input.filename
        )
    };

    Ok(TranscriptResult {
        text,
        backend: SttBackend::Mock.as_str().to_string(),
        language: input.language.or_else(|| Some("en".to_string())),
        bytes_processed,
        duration_ms: started.elapsed().as_millis() as u64,
        model: Some("mock-stt-v1".to_string()),
        raw: None,
    })
}

async fn transcribe_whisper_cli(
    config: &SttConfig,
    input: TranscribeInput,
    started: Instant,
) -> Result<TranscriptResult> {
    let bytes_processed = input.audio_bytes.len();
    if bytes_processed > MAX_AUDIO_BYTES {
        bail!("audio payload exceeds maximum size of {MAX_AUDIO_BYTES} bytes");
    }

    validate_cli_path_arg("whisper_bin", &config.whisper_bin)?;
    if let Some(model) = &config.whisper_model {
        let model_str = model
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("whisper_model path is not valid UTF-8"))?;
        validate_cli_path_arg("whisper_model", model_str)?;
    }

    let validated_lang = match input.language.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(lang) => Some(validate_language_arg(lang)?.to_string()),
        None => None,
    };
    let validated_prompt = match input
        .prompt_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(p) => Some(validate_cli_prompt(p)?.to_string()),
        None => None,
    };

    // Always write validated in-memory bytes to a private (0600) temp file guarded by a RAII
    // Drop cleaner so whisper-cli never re-opens an untrusted host path and cancellation never leaks audio.
    let ext = Path::new(&input.filename)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("wav");
    let temp_path =
        std::env::temp_dir().join(format!("mdt-stt-{}.{ext}", Uuid::now_v7().simple()));
    write_private_temp_file(&temp_path, &input.audio_bytes).await?;
    let _temp_guard = TempFileGuard {
        path: temp_path.clone(),
    };

    let mut cmd = Command::new(&config.whisper_bin);
    cmd.env_clear().kill_on_drop(true);
    for key in SAFE_WHISPER_ENV_VARS {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    if let Some(model) = &config.whisper_model {
        cmd.arg("-m").arg(model);
    }
    if let Some(lang) = &validated_lang {
        cmd.arg("-l").arg(lang);
    }
    if let Some(prompt) = &validated_prompt {
        cmd.arg("--prompt").arg(prompt);
    }
    cmd.arg("-nt") // suppress timestamps for whisper.cpp CLI if supported
        .arg("-f")
        .arg(&temp_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "failed to spawn whisper CLI binary '{}' (install whisper-cli or set --whisper-bin)",
            config.whisper_bin
        )
    })?;
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing whisper CLI stdout pipe"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing whisper CLI stderr pipe"))?;

    let (status, stdout_bytes, stderr_bytes) = tokio::time::timeout(WHISPER_CLI_TIMEOUT, async {
        let (out_res, err_res) = tokio::join!(
            read_stream_capped(stdout_pipe, MAX_STT_RESPONSE_BYTES),
            read_stream_capped(stderr_pipe, MAX_STT_RESPONSE_BYTES),
        );
        let status = child.wait().await?;
        Ok::<_, anyhow::Error>((status, out_res?, err_res?))
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "whisper CLI '{}' timed out after {}s",
            config.whisper_bin,
            WHISPER_CLI_TIMEOUT.as_secs()
        )
    })??;

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        bail!(
            "whisper CLI '{}' exited {}: {}",
            config.whisper_bin,
            status,
            stderr.trim()
        );
    }

    let text = String::from_utf8_lossy(&stdout_bytes).trim().to_string();
    Ok(TranscriptResult {
        text,
        backend: SttBackend::WhisperCli.as_str().to_string(),
        language: input.language,
        bytes_processed,
        duration_ms: started.elapsed().as_millis() as u64,
        model: config
            .whisper_model
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(String::from),
        raw: None,
    })
}

async fn transcribe_openai_compat(
    config: &SttConfig,
    http: &Client,
    input: TranscribeInput,
    started: Instant,
) -> Result<TranscriptResult> {
    let has_api_key = config
        .openai_api_key
        .as_deref()
        .map(str::trim)
        .is_some_and(|k| !k.is_empty());
    let validated_url = validate_outbound_url(&config.openai_url, has_api_key, false)
        .with_context(|| format!("invalid or blocked STT_OPENAI_URL '{}'", config.openai_url))?;

    let bytes_processed = input.audio_bytes.len();
    let file_part = Part::bytes(input.audio_bytes).file_name(input.filename.clone());

    let mut form = Form::new()
        .part("file", file_part)
        .text("model", config.openai_model.clone());

    if let Some(lang) = input.language.as_deref().filter(|s| !s.trim().is_empty()) {
        form = form.text("language", lang.trim().to_string());
    }
    if let Some(prompt) = input.prompt_hint.as_deref().filter(|s| !s.trim().is_empty()) {
        form = form.text("prompt", prompt.trim().to_string());
    }

    let loopback_client;
    let effective_client = if has_api_key && validated_url.starts_with("http://") {
        loopback_client = build_safe_http_client(Duration::from_secs(120), true)?;
        &loopback_client
    } else {
        http
    };
    let mut builder = effective_client.post(&validated_url).multipart(form);
    if let Some(key) = config.openai_api_key.as_deref().filter(|k| !k.is_empty()) {
        builder = builder.bearer_auth(key);
    }

    let resp = builder
        .send()
        .await
        .with_context(|| format!("POST multipart audio to {validated_url}"))?;
    let status = resp.status();
    let body_text = read_response_text_capped(resp, MAX_STT_RESPONSE_BYTES)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        bail!(
            "openai_compat STT endpoint '{}' returned HTTP {status}: {body_text}",
            config.openai_url
        );
    }

    let parsed: Value = serde_json::from_str(&body_text)
        .unwrap_or_else(|_| serde_json::json!({ "text": body_text.trim() }));
    let text = parsed
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let detected_lang = parsed
        .get("language")
        .and_then(|v| v.as_str())
        .map(String::from)
        .or(input.language);

    Ok(TranscriptResult {
        text,
        backend: SttBackend::OpenAiCompat.as_str().to_string(),
        language: detected_lang,
        bytes_processed,
        duration_ms: started.elapsed().as_millis() as u64,
        model: Some(config.openai_model.clone()),
        raw: Some(parsed),
    })
}

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use reqwest::Client;
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio::process::Command;
use uuid::Uuid;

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

/// Runtime backend configuration for `aet-stt`.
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
    /// Optional bearer token required on incoming `POST /invoke` calls from `auto-entity`.
    pub auth_token: Option<String>,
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
        }
    }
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

    // Use the existing file if provided directly; otherwise write bytes to a temporary wav file.
    let (audio_path, temp_file_to_remove): (PathBuf, Option<PathBuf>) =
        if let Some(existing) = &input.source_path {
            (existing.clone(), None)
        } else {
            let ext = Path::new(&input.filename)
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or("wav");
            let temp_path =
                std::env::temp_dir().join(format!("aet-stt-{}.{ext}", Uuid::now_v7().simple()));
            tokio::fs::write(&temp_path, &input.audio_bytes)
                .await
                .with_context(|| format!("write temp audio file {}", temp_path.display()))?;
            (temp_path.clone(), Some(temp_path))
        };

    let mut cmd = Command::new(&config.whisper_bin);
    if let Some(model) = &config.whisper_model {
        cmd.arg("-m").arg(model);
    }
    if let Some(lang) = input.language.as_deref().filter(|s| !s.trim().is_empty()) {
        cmd.arg("-l").arg(lang.trim());
    }
    if let Some(prompt) = input.prompt_hint.as_deref().filter(|s| !s.trim().is_empty()) {
        cmd.arg("--prompt").arg(prompt.trim());
    }
    cmd.arg("-nt") // suppress timestamps for whisper.cpp CLI if supported
        .arg("-f")
        .arg(&audio_path);

    let run_result = cmd.output().await;

    if let Some(temp) = temp_file_to_remove {
        let _ = tokio::fs::remove_file(temp).await;
    }

    let output = run_result.with_context(|| {
        format!(
            "failed to spawn whisper CLI binary '{}' (install whisper-cli or set --whisper-bin)",
            config.whisper_bin
        )
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "whisper CLI '{}' exited {}: {}",
            config.whisper_bin,
            output.status,
            stderr.trim()
        );
    }

    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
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

    let mut builder = http.post(&config.openai_url).multipart(form);
    if let Some(key) = config.openai_api_key.as_deref().filter(|k| !k.is_empty()) {
        builder = builder.bearer_auth(key);
    }

    let resp = builder
        .send()
        .await
        .with_context(|| format!("POST multipart audio to {}", config.openai_url))?;
    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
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

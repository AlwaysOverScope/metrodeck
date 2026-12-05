use mdt_sdk::{
    CompatibilityRequirements, DeclaredPermissions, InvokeRequest, InvokeResponse, PolicyEffect,
    ToolManifest, ToolTransport, health_router, verify_bearer_token,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use base64::Engine as _;
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::AsyncReadExt as _;
use tower_http::trace::TraceLayer;
use tracing::info;

use crate::backends::{
    MAX_AUDIO_BASE64_LEN, MAX_AUDIO_BYTES, SttConfig, TranscribeInput, sanitize_audio_filename,
    transcribe, validate_language_arg,
};

pub const DEFAULT_BIND: &str = "127.0.0.1:7840";
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:7840";
pub const PROVIDER_ID: &str = "metrodeck-tools-stt";

/// Shared Axum state for `mdt-stt`.
#[derive(Clone)]
pub struct SttAppState {
    pub config: SttConfig,
    pub http: Client,
}

impl SttAppState {
    pub fn new(config: SttConfig) -> Self {
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .build()
            .expect("build STT HTTP client");
        Self { config, http }
    }
}

/// Build the Axum router exposing `GET /health` and `POST /invoke`.
pub fn build_router(state: SttAppState) -> Router {
    Router::new()
        .route("/invoke", post(handle_invoke))
        .layer(DefaultBodyLimit::max(MAX_AUDIO_BASE64_LEN + 64 * 1024))
        .with_state(state)
        .merge(health_router("mdt-stt", env!("CARGO_PKG_VERSION")))
        .layer(TraceLayer::new_for_http())
}

/// Canonical `ToolManifest`s registered with `metrodeck` for the STT provider.
///
/// Follows strict least-privilege: `expose_to_lockai: false`, `default_effect: Deny`,
/// and `declared_permissions.requires_operator_opt_in: true`.
pub fn default_manifests(endpoint: &str) -> Vec<ToolManifest> {
    let endpoint = endpoint.trim_end_matches('/').to_string();
    vec![ToolManifest {
        name: "stt.transcribe".into(),
        provider_id: PROVIDER_ID.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        category: "audio".into(),
        description: "Transcribe base64-encoded audio or a host audio file path to text via mock, local whisper-cli, or OpenAI-compatible STT backend.".into(),
        args_hint: "{ audio_base64?: string, file_path?: string, filename?: string, language?: string, prompt_hint?: string }".into(),
        transport: ToolTransport::Http,
        endpoint,
        args: Vec::new(),
        auth_token: None,
        timeout_ms: 60_000,
        default_effect: PolicyEffect::Deny,
        expose_to_lockai: false,
        declared_permissions: DeclaredPermissions {
            lockai_capabilities: Vec::new(),
            required_domains: Vec::new(),
            required_secrets: vec!["STT_API_KEY".into()],
            requires_operator_opt_in: true,
        },
        review_workflow: None,
        compatibility: CompatibilityRequirements {
            min_daemon_version: Some("0.2.0".into()),
            max_daemon_version: None,
            protocol_version: Some(1),
            uses_apis: vec![
                "daemon.protocol.v1".into(),
                "tools.http.invoke.v1".into(),
                "api.stt.transcribe.v1".into(),
            ],
            min_sdk_version: Some(env!("CARGO_PKG_VERSION").into()),
        },
        enabled: true,
        metadata: BTreeMap::from([("capability_class".into(), "audio_transcription".into())]),
        registered_at: Utc::now(),
    }]
}

#[derive(Debug, Deserialize)]
struct TranscribeArgs {
    #[serde(default)]
    audio_base64: Option<String>,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    prompt_hint: Option<String>,
}

async fn handle_invoke(
    State(state): State<SttAppState>,
    headers: HeaderMap,
    Json(req): Json<InvokeRequest>,
) -> (StatusCode, Json<InvokeResponse>) {
    if let Err((status, _)) = verify_bearer_token(&headers, state.config.auth_token.as_deref()) {
        return (
            status,
            Json(InvokeResponse::err("missing or invalid bearer token")),
        );
    }

    if req.tool != "stt.transcribe" {
        return (
            StatusCode::NOT_FOUND,
            Json(InvokeResponse::err(format!(
                "unsupported STT tool '{}'",
                req.tool
            ))),
        );
    }

    let args: TranscribeArgs = match serde_json::from_value(req.args) {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(format!(
                    "invalid stt.transcribe args: {e}"
                ))),
            );
        }
    };

    let validated_language = match args
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(lang) => match validate_language_arg(lang) {
            Ok(valid) => Some(valid.to_string()),
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(InvokeResponse::err(format!("invalid 'language': {e}"))),
                );
            }
        },
        None => None,
    };

    let (audio_bytes, source_path, default_filename) = match (
        args.audio_base64
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        args.file_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(b64), _) => {
            if b64.len() > MAX_AUDIO_BASE64_LEN {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(InvokeResponse::err(format!(
                        "audio_base64 exceeds maximum allowed audio size ({MAX_AUDIO_BYTES} bytes)"
                    ))),
                );
            }
            match base64::engine::general_purpose::STANDARD.decode(b64) {
                Ok(bytes) => {
                    if bytes.len() > MAX_AUDIO_BYTES {
                        return (
                            StatusCode::PAYLOAD_TOO_LARGE,
                            Json(InvokeResponse::err(format!(
                                "decoded audio exceeds maximum allowed size ({MAX_AUDIO_BYTES} bytes)"
                            ))),
                        );
                    }
                    (bytes, None, "audio.wav".to_string())
                }
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(InvokeResponse::err(format!("invalid 'audio_base64': {e}"))),
                    );
                }
            }
        }
        (None, Some(path_str)) => {
            let Some(allowed_dir) = &state.config.allowed_audio_dir else {
                return (
                    StatusCode::FORBIDDEN,
                    Json(InvokeResponse::err(
                        "reading host file_path is disabled (no allowed_audio_dir configured)",
                    )),
                );
            };
            let canon_allowed = match tokio::fs::canonicalize(allowed_dir).await {
                Ok(p) => p,
                Err(_) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(InvokeResponse::err(
                            "configured allowed_audio_dir is unavailable",
                        )),
                    );
                }
            };
            let raw_path = PathBuf::from(path_str);
            let canon_target = match tokio::fs::canonicalize(&raw_path).await {
                Ok(p) => p,
                Err(_) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(InvokeResponse::err("audio file_path is inaccessible or disallowed")),
                    );
                }
            };
            if !canon_target.starts_with(&canon_allowed) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(InvokeResponse::err(
                        "audio file_path escapes configured allowed_audio_dir",
                    )),
                );
            }
            // Open once with O_NOFOLLOW to close TOCTOU symlink-swap windows between
            // canonicalization, metadata check, and file read.
            let mut open_opts = tokio::fs::OpenOptions::new();
            open_opts.read(true);
            #[cfg(unix)]
            {
                open_opts.custom_flags(libc::O_NOFOLLOW);
            }
            let file = match open_opts.open(&canon_target).await {
                Ok(f) => f,
                Err(_) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(InvokeResponse::err("audio file_path is inaccessible or disallowed")),
                    );
                }
            };
            let meta = match file.metadata().await {
                Ok(m) => m,
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(InvokeResponse::err("failed to inspect audio file metadata")),
                    );
                }
            };
            if !meta.is_file() {
                return (
                    StatusCode::FORBIDDEN,
                    Json(InvokeResponse::err("audio file_path must be a regular file")),
                );
            }
            if meta.len() > MAX_AUDIO_BYTES as u64 {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(InvokeResponse::err(format!(
                        "audio file exceeds maximum allowed size ({MAX_AUDIO_BYTES} bytes)"
                    ))),
                );
            }
            let mut bytes = Vec::with_capacity(meta.len().min(MAX_AUDIO_BYTES as u64) as usize);
            match file
                .take(MAX_AUDIO_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await
            {
                Ok(_) => {
                    if bytes.len() > MAX_AUDIO_BYTES {
                        return (
                            StatusCode::PAYLOAD_TOO_LARGE,
                            Json(InvokeResponse::err(format!(
                                "audio file exceeds maximum allowed size ({MAX_AUDIO_BYTES} bytes)"
                            ))),
                        );
                    }
                    let fname = canon_target
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(sanitize_audio_filename)
                        .unwrap_or_else(|| "audio.wav".to_string());
                    // Never pass the original host path downstream (backends use validated bytes).
                    (bytes, None, fname)
                }
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(InvokeResponse::err(format!("failed to read audio file: {e}"))),
                    );
                }
            }
        }
        (None, None) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(
                    "provide either 'audio_base64' or 'file_path'",
                )),
            );
        }
    };

    let filename = args
        .filename
        .filter(|s| !s.trim().is_empty())
        .map(|s| sanitize_audio_filename(&s))
        .unwrap_or(default_filename);

    let input = TranscribeInput {
        audio_bytes,
        source_path,
        filename,
        language: validated_language,
        prompt_hint: args.prompt_hint,
    };

    match transcribe(&state.config, &state.http, input).await {
        Ok(transcript) => {
            info!(
                backend = %transcript.backend,
                bytes = transcript.bytes_processed,
                duration_ms = transcript.duration_ms,
                "transcribed audio"
            );
            let value = serde_json::to_value(transcript).unwrap_or_default();
            (StatusCode::OK, Json(InvokeResponse::ok(value)))
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(InvokeResponse::err(format!("transcription failed: {e}"))),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::SttBackend;
    use axum::{body::Body, http::Request};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn invoke(app: &Router, payload: Value) -> (StatusCode, InvokeResponse) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/invoke")
                    .header("host", "127.0.0.1:7840")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let parsed: InvokeResponse = serde_json::from_slice(&bytes).unwrap();
        (status, parsed)
    }

    #[tokio::test]
    async fn mock_backend_decodes_utf8_hint_and_rejects_bad_input() {
        let app = build_router(SttAppState::new(SttConfig::default()));

        let b64 = base64::engine::general_purpose::STANDARD
            .encode("Draft an invoice for Acme Corp for 500 dollars");
        let (status, resp) = invoke(
            &app,
            json!({
                "tool": "stt.transcribe",
                "args": {
                    "audio_base64": b64,
                    "language": "en"
                },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(resp.ok);
        let result = resp.result.unwrap();
        assert_eq!(
            result["text"],
            "Draft an invoice for Acme Corp for 500 dollars"
        );
        assert_eq!(result["backend"], "mock");
        assert_eq!(result["language"], "en");

        // Missing both audio_base64 and file_path returns 400
        let (bad_status, bad_resp) = invoke(
            &app,
            json!({
                "tool": "stt.transcribe",
                "args": {},
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(bad_status, StatusCode::BAD_REQUEST);
        assert!(!bad_resp.ok);
    }

    #[tokio::test]
    async fn openai_compat_backend_forwards_multipart_audio() {
        let mock_openai = Router::new().route(
            "/v1/audio/transcriptions",
            post(|headers: HeaderMap, body: axum::body::Bytes| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert_eq!(auth, "Bearer test-stt-key");
                let ct = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert!(ct.starts_with("multipart/form-data"));
                assert!(!body.is_empty());
                Json(json!({
                    "text": "Hello from faster-whisper-server",
                    "language": "en"
                }))
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            axum::serve(listener, mock_openai).await.unwrap();
        });

        let cfg = SttConfig {
            backend: SttBackend::OpenAiCompat,
            openai_url: format!("http://{addr}/v1/audio/transcriptions"),
            openai_model: "Systran/faster-whisper-small".into(),
            openai_api_key: Some("test-stt-key".into()),
            ..SttConfig::default()
        };
        let app = build_router(SttAppState::new(cfg));

        let b64 = base64::engine::general_purpose::STANDARD.encode(b"RIFF....WAVEfmt ");
        let (status, resp) = invoke(
            &app,
            json!({
                "tool": "stt.transcribe",
                "args": {
                    "audio_base64": b64,
                    "filename": "note.wav",
                    "language": "en",
                    "prompt_hint": "homelab"
                },
                "metadata": {}
            }),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert!(resp.ok);
        let result = resp.result.unwrap();
        assert_eq!(result["text"], "Hello from faster-whisper-server");
        assert_eq!(result["backend"], "openai_compat");

        server_task.abort();
    }

    #[test]
    fn stt_manifest_is_strictly_least_privilege() {
        let manifests = default_manifests("http://127.0.0.1:7840");
        assert_eq!(manifests.len(), 1);
        let m = &manifests[0];
        assert_eq!(m.name, "stt.transcribe");
        assert_eq!(m.default_effect, PolicyEffect::Deny);
        assert!(!m.expose_to_lockai);
        assert!(m.declared_permissions.requires_operator_opt_in);
    }

    #[tokio::test]
    async fn file_path_rejected_without_allowed_dir_and_confined_when_configured() {
        // 1. Default config (allowed_audio_dir = None) MUST reject file_path with 403
        let app_no_dir = build_router(SttAppState::new(SttConfig::default()));
        let (st, resp) = invoke(
            &app_no_dir,
            json!({
                "tool": "stt.transcribe",
                "args": { "file_path": "/etc/passwd" },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert!(!resp.ok);

        // 2. Configured allowed_audio_dir allows confined file and rejects escapes
        let tmp = std::env::temp_dir().join(format!("mdt-stt-dir-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let allowed_file = tmp.join("note.wav");
        std::fs::write(&allowed_file, b"hello allowed audio").unwrap();

        let cfg = SttConfig {
            allowed_audio_dir: Some(tmp.clone()),
            ..SttConfig::default()
        };
        let app = build_router(SttAppState::new(cfg));

        let (ok_st, ok_resp) = invoke(
            &app,
            json!({
                "tool": "stt.transcribe",
                "args": { "file_path": allowed_file.to_str().unwrap() },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(ok_st, StatusCode::OK);
        assert_eq!(ok_resp.result.unwrap()["text"], "hello allowed audio");

        let (esc_st, esc_resp) = invoke(
            &app,
            json!({
                "tool": "stt.transcribe",
                "args": { "file_path": "/etc/passwd" },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(esc_st, StatusCode::FORBIDDEN);
        assert!(!esc_resp.ok);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn rejects_oversized_audio_and_invalid_language_args() {
        let app = build_router(SttAppState::new(SttConfig::default()));

        // Flag-injected language argument rejected with 400
        let (bad_lang_st, _) = invoke(
            &app,
            json!({
                "tool": "stt.transcribe",
                "args": {
                    "audio_base64": base64::engine::general_purpose::STANDARD.encode("hi"),
                    "language": "--output-file=/tmp/pwn"
                },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(bad_lang_st, StatusCode::BAD_REQUEST);

        // Oversized base64 rejected with 413 before decoding
        let huge_b64 = "A".repeat(MAX_AUDIO_BASE64_LEN + 64);
        let (big_st, _) = invoke(
            &app,
            json!({
                "tool": "stt.transcribe",
                "args": { "audio_base64": huge_b64 },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(big_st, StatusCode::PAYLOAD_TOO_LARGE);
    }
}

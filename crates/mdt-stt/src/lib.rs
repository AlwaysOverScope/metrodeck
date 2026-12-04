//! `aet-stt`: Speech-to-Text tool provider for `auto-entity`.
//!
//! Exposes `stt.transcribe` over `POST /invoke` with pluggable backends:
//! - `mock` (dev/test fallback)
//! - `whisper_cli` (local `whisper-cli` / `whisper` binary)
//! - `openai_compat` (local `faster-whisper-server`, `speaches`, or OpenAI `/v1/audio/transcriptions`)

pub mod backends;
pub mod handlers;

pub use backends::{SttBackend, SttConfig, TranscribeInput, TranscriptResult};
pub use handlers::{
    DEFAULT_BIND, DEFAULT_ENDPOINT, SttAppState, build_router, default_manifests,
};

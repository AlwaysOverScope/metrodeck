//! CloudKit Web Services client for MetroDeck's Apple iCloud sync.
//!
//! Users sign in with their Apple ID; their data lives in the app container's **private
//! database**, inside their own iCloud storage. Private-database access over the web API
//! needs an API token (from the CloudKit Console) plus a per-user *web auth token*.
//!
//! The web auth token is the hard part. Apple's reference says it is **single use**: every
//! response carries a new one and the previous token dies. So this client:
//! - sends **one request at a time** ([`CloudKitClient`] holds an async gate);
//! - persists each rotated token **before** returning ([`TokenStore`]), so a crash can at
//!   worst lose the response, never the session;
//! - clears the stored token when Apple says it is no longer valid, and surfaces
//!   [`CloudKitError::AuthRequired`] with Apple's sign-in URL.
//!
//! Where Apple puts the rotated token is not documented; the Phase 0 spike confirmed
//! [`client::ROTATED_TOKEN_HEADER`] against the live service.
//!
//! Known limit: if the connection drops after CloudKit processed a request but before the
//! response arrived, the rotated token is lost with it and the user must sign in again.
//! Typed operations retry transient errors ([`CloudKitClient::request_retrying`]); the next
//! call after such a loss reports [`CloudKitError::AuthRequired`].

pub mod client;
pub mod error;
pub mod token;
pub mod types;

pub use client::{CloudKitClient, CloudKitConfig, Database, Environment};
pub use error::{CloudKitError, CloudKitResult};
pub use token::{FileTokenStore, MemoryTokenStore, TokenStore};
pub use types::{ChangesPage, OperationType, Record, RecordOperation, RecordResult};

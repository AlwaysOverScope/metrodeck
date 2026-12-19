use std::time::Duration;

pub type CloudKitResult<T> = Result<T, CloudKitError>;

#[derive(Debug, thiserror::Error)]
pub enum CloudKitError {
    /// No valid Apple ID session. Open `redirect_url` (Apple's sign-in page) to get one.
    #[error("Apple ID sign-in required")]
    AuthRequired { redirect_url: Option<String> },
    /// The API token itself was rejected (wrong container/environment or revoked token).
    #[error("CloudKit rejected the request: {0}")]
    AuthFailed(String),
    #[error("CloudKit is throttling requests (retry after {retry_after:?})")]
    Throttled { retry_after: Option<Duration> },
    #[error("CloudKit record conflict: {0}")]
    Conflict(String),
    /// The user's iCloud storage is full (private database usage counts against it).
    #[error("iCloud storage is full")]
    QuotaExceeded,
    #[error("CloudKit error {status} {code}: {reason}")]
    Server { status: u16, code: String, reason: String },
    #[error("network error talking to CloudKit: {0}")]
    Network(String),
    #[error("could not persist the iCloud session token: {0}")]
    TokenStore(String),
    #[error("unexpected CloudKit response: {0}")]
    InvalidResponse(String),
}

impl CloudKitError {
    /// Errors that a later retry can fix without user action.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Throttled { .. } | Self::Network(_))
            || matches!(self, Self::Server { status, .. } if *status >= 500)
    }
}

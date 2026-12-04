//! Wire types for the `clawtree` alternative view and session messaging bridge.

use serde::{Deserialize, Serialize};

/// Mirrors clawtree's session states (`idle`, `working`, `needs_input`, `waiting_on_subagents`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClawtreeStatus {
    Idle,
    Working,
    NeedsInput,
    WaitingOnSubagents,
}

impl Default for ClawtreeStatus {
    fn default() -> Self {
        Self::Idle
    }
}

/// Representation of a coding-agent session compatible with Clawtree's `list_sessions` view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClawtreeSession {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    /// e.g. `"agy"`, `"claude"`, `"codex"`
    pub agent: String,
    pub folder: String,
    pub status: ClawtreeStatus,
    /// Linked `auto-entity` Agent Entity ID, if mirrored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// Request to deliver a prompt/message to a Clawtree session (`send_message`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClawtreeSendRequest {
    pub to: String,
    pub message: String,
    #[serde(default)]
    pub from: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClawtreeSendResponse {
    pub delivered: bool,
    pub target: String,
    pub note: String,
}

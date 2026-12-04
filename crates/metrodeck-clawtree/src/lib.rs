//! Clawtree alternative view and bidirectional session bridge.
//!
//! Lets operators view and message coding-agent sessions (`agy`, `claude`, `codex`)
//! both through `auto-entity`'s primary app/dashboard AND via Clawtree as an alternative view.

use std::time::Duration;

use metrodeck_protocol::{
    ClawtreeSendRequest, ClawtreeSendResponse, ClawtreeSession, ClawtreeStatus, EntityStatus,
};
use metrodeck_store::Store;
use serde_json::json;

#[derive(Clone)]
pub struct ClawtreeBridge {
    store: Store,
    /// Optional external Clawtree HTTP/bridge endpoint if Clawtree daemon is running alongside.
    external_endpoint: Option<String>,
    http: reqwest::Client,
}

impl ClawtreeBridge {
    pub fn new(store: Store, external_endpoint: Option<String>) -> Self {
        Self {
            store,
            external_endpoint,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    /// Map an `auto-entity` `EntityStatus` to Clawtree's canonical status enum.
    pub fn map_status(status: EntityStatus) -> ClawtreeStatus {
        match status {
            EntityStatus::Working | EntityStatus::Provisioning => ClawtreeStatus::Working,
            EntityStatus::WaitingOnSubagents => ClawtreeStatus::WaitingOnSubagents,
            EntityStatus::NeedsInput => ClawtreeStatus::NeedsInput,
            EntityStatus::Idle | EntityStatus::Active | EntityStatus::Unknown => ClawtreeStatus::Idle,
            EntityStatus::Degraded | EntityStatus::Stopped | EntityStatus::Error => {
                ClawtreeStatus::NeedsInput
            }
        }
    }

    /// List all agent sessions in Clawtree-compatible view format, merging `auto-entity`
    /// managed agent shells with any live sessions reported by an external Clawtree bridge.
    pub async fn list_sessions(&self) -> Vec<ClawtreeSession> {
        let mut sessions = Vec::new();

        if let Ok(managed) = self.store.list_agent_sessions() {
            for spec in managed {
                let unique_session_key = spec.entity_id.clone();
                let display_name = if !spec.name.trim().is_empty() {
                    Some(spec.name.clone())
                } else {
                    self.store
                        .get_entity(&spec.entity_id)
                        .ok()
                        .map(|e| e.name)
                };
                let folder = spec
                    .project_id
                    .as_deref()
                    .and_then(|pid| self.store.get_project(pid).ok())
                    .and_then(|p| p.workspace_seed)
                    .unwrap_or_else(|| "/workspace".into());

                sessions.push(ClawtreeSession {
                    name: unique_session_key,
                    nickname: display_name,
                    agent: spec.runtime.default_command().to_string(),
                    folder,
                    status: Self::map_status(spec.status),
                    entity_id: Some(spec.entity_id),
                    project_id: spec.project_id,
                });
            }
        }

        // Optionally merge live sessions from an external Clawtree bridge if configured.
        if let Some(ep) = &self.external_endpoint {
            let url = format!("{}/sessions", ep.trim_end_matches('/'));
            if let Ok(resp) = self.http.get(&url).send().await {
                if let Ok(external) = resp.json::<Vec<ClawtreeSession>>().await {
                    for ext in external {
                        if !sessions.iter().any(|s| s.name == ext.name) {
                            sessions.push(ext);
                        }
                    }
                }
            }
        }

        sessions
    }

    /// Deliver a message to a session in Clawtree format and append it to the durable event log.
    pub async fn send_message(&self, req: ClawtreeSendRequest) -> ClawtreeSendResponse {
        let from = req.from.unwrap_or_else(|| "auto-entity".into());
        let formatted = format!("[clawtree message from {from}] {}", req.message);

        // Record in durable event log so mobile/dashboard clients see Clawtree messages in sync.
        let _ = self.store.append_event(
            "clawtree.message_sent",
            Some(req.to.clone()),
            None,
            json!({
                "to": req.to,
                "from": from,
                "message": req.message,
                "formatted": formatted,
            }),
        );

        // If external Clawtree bridge is configured, forward the message there as well.
        if let Some(ep) = &self.external_endpoint {
            let url = format!("{}/send_message", ep.trim_end_matches('/'));
            let forward = self
                .http
                .post(&url)
                .json(&json!({ "to": req.to, "message": req.message }))
                .send()
                .await;
            match forward {
                Ok(r) if r.status().is_success() => {
                    return ClawtreeSendResponse {
                        delivered: true,
                        target: req.to,
                        note: "delivered via external clawtree bridge and logged durably".into(),
                    };
                }
                Ok(r) => {
                    return ClawtreeSendResponse {
                        delivered: false,
                        target: req.to,
                        note: format!(
                            "external clawtree bridge returned HTTP {}; logged durably in auto-entity",
                            r.status()
                        ),
                    };
                }
                Err(e) => {
                    return ClawtreeSendResponse {
                        delivered: false,
                        target: req.to,
                        note: format!(
                            "external clawtree bridge unreachable ({e}); queued durably in auto-entity"
                        ),
                    };
                }
            }
        }

        ClawtreeSendResponse {
            delivered: true,
            target: req.to,
            note: "queued for session via auto-entity clawtree view".into(),
        }
    }
}

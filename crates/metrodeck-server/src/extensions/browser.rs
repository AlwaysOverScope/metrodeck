//! Built-In Desktop Browser Preview Tab Registry & REST Handlers (`core.browser`).

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{api_err, validate_outbound_http_url, ApiResult};
use crate::state::AppState;

// ============================================================================
// Built-In Desktop Browser Preview Tab Registry & REST Handlers
// ============================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserPreviewTab {
    pub id: String,
    pub url: String,
    pub title: String,
    pub project_id: Option<String>,
    pub requester_entity_id: Option<String>,
    pub viewport: String,
    pub reload_seq: u64,
    pub created_at: String,
    pub updated_at: String,
}

fn browser_tabs_store() -> &'static std::sync::Mutex<Vec<BrowserPreviewTab>> {
    static TABS: std::sync::OnceLock<std::sync::Mutex<Vec<BrowserPreviewTab>>> =
        std::sync::OnceLock::new();
    TABS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn validate_browser_url(state: &AppState, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("url is required".into());
    }
    let parsed = validate_outbound_http_url(trimmed, &[])?;
    // Prevent preview iframe from targeting the MetroDeck daemon control plane itself.
    let daemon_port: u16 = state
        .config
        .bind_addr
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8420);
    if let Some(host) = parsed.host_str() {
        let bare = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let is_loopback_or_unspec = bare == "localhost"
            || bare.ends_with(".localhost")
            || bare
                .parse::<std::net::IpAddr>()
                .map(|ip| match ip {
                    std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
                    std::net::IpAddr::V6(v6) => {
                        v6.is_loopback()
                            || v6.is_unspecified()
                            || v6
                                .to_ipv4_mapped()
                                .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
                    }
                })
                .unwrap_or(false);
        let target_port = parsed.port_or_known_default().unwrap_or(80);
        if is_loopback_or_unspec && target_port == daemon_port {
            return Err(format!(
                "Browser Preview cannot open the MetroDeck control-plane daemon port ({daemon_port})"
            ));
        }
    }
    Ok(parsed.as_str().to_string())
}

fn derive_browser_title(url: &str) -> String {
    let stripped = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    if stripped.chars().count() > 36 {
        let prefix: String = stripped.chars().take(35).collect();
        format!("{prefix}…")
    } else if stripped.is_empty() {
        "Browser Preview".into()
    } else {
        stripped.to_string()
    }
}

pub fn execute_browser_action(
    state: &AppState,
    action: &str,
    args: &Value,
    project_id: Option<String>,
    requester_entity_id: Option<String>,
    default_auto_focus: bool,
) -> Result<Value, String> {
    match action {
        "browser.open" => {
            let raw_url = args
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "url is required".to_string())?;
            let url = validate_browser_url(state, raw_url)?;
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| derive_browser_title(&url));
            let viewport = match args
                .get("viewport")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("mobile") => "mobile".to_string(),
                Some("tablet") => "tablet".to_string(),
                _ => "desktop".to_string(),
            };
            let focus = args
                .get("focus")
                .and_then(|v| v.as_bool())
                .unwrap_or(default_auto_focus);
            let requested_tab_id = args
                .get("tab_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            let now = Utc::now().to_rfc3339();
            let saved_tab = {
                let mut tabs = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                // Reuse existing tab if tab_id matches (within caller's project scope) OR same project_id + exact url matches
                let existing_idx = if let Some(ref tid) = requested_tab_id {
                    tabs.iter()
                        .position(|t| t.id == *tid && (project_id.is_none() || t.project_id == project_id))
                } else {
                    tabs.iter()
                        .position(|t| t.project_id == project_id && t.url == url)
                };
                if let Some(idx) = existing_idx {
                    let tab = &mut tabs[idx];
                    tab.url = url.clone();
                    tab.title = title.clone();
                    tab.viewport = viewport.clone();
                    tab.reload_seq += 1;
                    tab.updated_at = now.clone();
                    if requester_entity_id.is_some() {
                        tab.requester_entity_id = requester_entity_id.clone();
                    }
                    tab.clone()
                } else {
                    let id = requested_tab_id.unwrap_or_else(|| {
                        format!("btab-{}", &Uuid::now_v7().simple().to_string()[..10])
                    });
                    let tab = BrowserPreviewTab {
                        id,
                        url,
                        title,
                        project_id: project_id.clone(),
                        requester_entity_id: requester_entity_id.clone(),
                        viewport,
                        reload_seq: 1,
                        created_at: now.clone(),
                        updated_at: now,
                    };
                    tabs.push(tab.clone());
                    // Cap stored preview tabs to 32 most recent
                    if tabs.len() > 32 {
                        let excess = tabs.len() - 32;
                        tabs.drain(0..excess);
                    }
                    tab
                }
            };

            let _ = state.store.append_event(
                "browser.tab_opened",
                requester_entity_id.clone(),
                project_id.clone(),
                json!({
                    "tab": saved_tab,
                    "focus": focus,
                }),
            );

            Ok(json!({
                "ok": true,
                "tab": saved_tab,
                "focus": focus,
                "message": format!("Opened '{}' in MetroDeck desktop browser preview", saved_tab.url),
            }))
        }
        "browser.reload" => {
            let requested_tab_id = args
                .get("tab_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let updated_tab = {
                let mut tabs = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                let idx = if let Some(ref tid) = requested_tab_id {
                    tabs.iter().position(|t| {
                        t.id == *tid && (project_id.is_none() || t.project_id == project_id)
                    })
                } else {
                    tabs.iter()
                        .rposition(|t| project_id.is_none() || t.project_id == project_id)
                };
                let Some(idx) = idx else {
                    return Err("No matching open browser preview tab found".into());
                };
                let tab = &mut tabs[idx];
                if let Some(new_url) = args.get("url").and_then(|v| v.as_str()) {
                    tab.url = validate_browser_url(state, new_url)?;
                }
                tab.reload_seq += 1;
                tab.updated_at = Utc::now().to_rfc3339();
                tab.clone()
            };

            let _ = state.store.append_event(
                "browser.tab_reloaded",
                requester_entity_id,
                updated_tab.project_id.clone().or(project_id),
                json!({
                    "tab": updated_tab,
                }),
            );

            Ok(json!({
                "ok": true,
                "tab": updated_tab,
            }))
        }
        "browser.close" => {
            let tid = args
                .get("tab_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "tab_id is required".to_string())?
                .to_string();
            let removed = {
                let mut tabs = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                if let Some(idx) = tabs.iter().position(|t| {
                    t.id == tid && (project_id.is_none() || t.project_id == project_id)
                }) {
                    Some(tabs.remove(idx))
                } else {
                    if project_id.is_some() && tabs.iter().any(|t| t.id == tid) {
                        return Err("cross-project access denied: tab belongs to another project".into());
                    }
                    None
                }
            };
            let _ = state.store.append_event(
                "browser.tab_closed",
                requester_entity_id,
                removed.as_ref().and_then(|t| t.project_id.clone()).or(project_id),
                json!({ "tab_id": tid }),
            );
            Ok(json!({
                "ok": true,
                "closed": removed.is_some(),
                "tab_id": tid,
            }))
        }
        "browser.list" => {
            let tabs: Vec<BrowserPreviewTab> = {
                let guard = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                guard
                    .iter()
                    .filter(|t| {
                        project_id.is_none()
                            || t.project_id.is_none()
                            || t.project_id == project_id
                    })
                    .cloned()
                    .collect()
            };
            Ok(json!({
                "ok": true,
                "count": tabs.len(),
                "tabs": tabs,
            }))
        }
        other => Err(format!("unknown browser action '{other}'")),
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct ListBrowserTabsQuery {
    pub project_id: Option<String>,
}

/// `GET /api/v1/browser/tabs`
pub async fn api_list_browser_tabs(
    axum::extract::Query(q): axum::extract::Query<ListBrowserTabsQuery>,
) -> ApiResult<Value> {
    let tabs: Vec<BrowserPreviewTab> = browser_tabs_store()
        .lock()
        .map(|g| {
            g.iter()
                .filter(|t| {
                    q.project_id.is_none()
                        || t.project_id.is_none()
                        || t.project_id == q.project_id
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(json!({
        "ok": true,
        "tabs": tabs,
    })))
}

/// `POST /api/v1/browser/tabs`
pub async fn api_open_browser_tab(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let pid = body
        .get("project_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let res = execute_browser_action(&state, "browser.open", &body, pid, None, true)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

/// Close all open Browser Preview tabs belonging to `project_id` and emit SSE events.
pub fn close_tabs_for_project(state: &AppState, project_id: &str) -> usize {
    let removed_ids: Vec<String> = {
        let Ok(mut tabs) = browser_tabs_store().lock() else {
            return 0;
        };
        let mut ids = Vec::new();
        tabs.retain(|t| {
            if t.project_id.as_deref() == Some(project_id) {
                ids.push(t.id.clone());
                false
            } else {
                true
            }
        });
        ids
    };
    for tid in &removed_ids {
        let _ = state.store.append_event(
            "browser.tab_closed",
            None,
            Some(project_id.to_string()),
            json!({ "tab_id": tid }),
        );
    }
    removed_ids.len()
}

/// `DELETE /api/v1/browser/tabs/{id}`
pub async fn api_close_browser_tab(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let res = execute_browser_action(&state, "browser.close", &json!({ "tab_id": id }), None, None, false)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}


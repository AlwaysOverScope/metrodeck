//! Integrated VS Code host bridge (`code` desktop launcher + managed VS Code Web sidecar).
//!
//! Auto-discovers available VS Code binaries on Linux, macOS, and WSL (`code-server`,
//! `openvscode-server`, official `code serve-web` / `code-tunnel.exe serve-web`, and desktop
//! `code` CLI) so operators can inspect project code and review PR diffs seamlessly inside the
//! dashboard OR jump directly into desktop VS Code at a specific file & line.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::process::Command;

use crate::project_fs::resolve_project_local_root;
use crate::state::AppState;

const DEFAULT_VSCODE_WEB_PORT: u16 = 18432;

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct ManagedWebServer {
    port: u16,
    backend: String,
    is_windows_binary: bool,
    pid: Option<u32>,
    connection_token: String,
}

fn generate_vscode_connection_token() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 24];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        bytes[..16].copy_from_slice(u1.as_bytes());
        bytes[16..].copy_from_slice(&u2.as_bytes()[..8]);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn web_server_state() -> &'static Mutex<Option<ManagedWebServer>> {
    static STATE: OnceLock<Mutex<Option<ManagedWebServer>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(None))
}

fn vscode_web_port() -> u16 {
    std::env::var("AE_VSCODE_WEB_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p >= 1024)
        .unwrap_or(DEFAULT_VSCODE_WEB_PORT)
}

fn which_sync(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Find the best desktop VS Code CLI (`code` or `codium`).
pub fn find_desktop_vscode_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("AE_VSCODE_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    which_sync("code").or_else(|| which_sync("codium"))
}

/// Find the best VS Code Web server binary:
/// 1. `code-server` (native Linux/macOS)
/// 2. `openvscode-server` (native Linux/macOS)
/// 3. `code-tunnel.exe` alongside Windows VS Code (on WSL) — supports `serve-web`
/// 4. `code-tunnel` / `code` CLI with `serve-web`
#[derive(Debug, Clone)]
pub struct WebBackendBinary {
    pub kind: &'static str, // "code-server" | "openvscode-server" | "code-serve-web"
    pub path: PathBuf,
    pub is_windows_binary: bool,
}

pub fn find_web_vscode_binary() -> Option<WebBackendBinary> {
    if let Some(p) = which_sync("code-server") {
        return Some(WebBackendBinary {
            kind: "code-server",
            path: p,
            is_windows_binary: false,
        });
    }
    if let Some(p) = which_sync("openvscode-server") {
        return Some(WebBackendBinary {
            kind: "openvscode-server",
            path: p,
            is_windows_binary: false,
        });
    }
    if let Some(desktop) = find_desktop_vscode_binary() {
        if let Some(dir) = desktop.parent() {
            for name in ["code-tunnel.exe", "code-tunnel"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(WebBackendBinary {
                        kind: "code-serve-web",
                        path: candidate,
                        is_windows_binary: name.ends_with(".exe"),
                    });
                }
            }
        }
    }
    None
}

fn wsl_distro_name() -> Option<String> {
    std::env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Convert a POSIX path into a Windows-compatible forward-slash path (e.g. `M:/Dev/repo`) when
/// passing `?folder=` to a Windows `code-tunnel.exe serve-web` process from WSL.
async fn to_windows_mixed_path(path: &str) -> String {
    if let Ok(out) = Command::new("wslpath").args(["-m", path]).output().await {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    path.to_string()
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

async fn is_port_listening(port: u16) -> bool {
    tokio::time::timeout(
        Duration::from_millis(250),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

/// Probe `http://127.0.0.1:{port}/` to distinguish `code serve-web`'s initial
/// plain-white `"The latest version of the Visual Studio Code Server is downloading..."`
/// placeholder page from the ready VS Code workbench HTML.
async fn probe_web_readiness(port: u16) -> (bool, Option<String>) {
    let client = match crate::net_security::build_lan_http_client(
        Duration::from_millis(1500),
        false,
    ) {
        Ok(c) => c,
        Err(_) => return (true, None),
    };

    let url = format!("http://127.0.0.1:{port}/");
    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(_) => {
            return (
                false,
                Some("Starting Visual Studio Code Server…".to_string()),
            );
        }
    };

    let status = resp.status();
    if status == reqwest::StatusCode::SERVICE_UNAVAILABLE || status == reqwest::StatusCode::ACCEPTED
    {
        return (
            false,
            Some("Initializing Visual Studio Code Server…".to_string()),
        );
    }

    let body = match resp.text().await {
        Ok(t) => t,
        Err(_) => return (true, None),
    };
    let lower = body.to_ascii_lowercase();

    let is_downloading_placeholder = lower.contains("is downloading, please wait")
        || (lower.contains("visual studio code server") && lower.contains("downloading"))
        || (lower.contains("please wait a moment") && !lower.contains("workbench"));

    if is_downloading_placeholder {
        (
            false,
            Some("Downloading the latest Visual Studio Code Server…".to_string()),
        )
    } else {
        (true, None)
    }
}

fn build_vscode_uri(local_path: &str) -> String {
    if let Some(distro) = wsl_distro_name() {
        format!(
            "vscode://vscode-remote/wsl+{}{}",
            distro,
            if local_path.starts_with('/') {
                local_path.to_string()
            } else {
                format!("/{local_path}")
            }
        )
    } else {
        format!("vscode://file{local_path}")
    }
}

async fn build_folder_url(
    base_url: &str,
    local_path: Option<&str>,
    is_windows_binary: bool,
    connection_token: Option<&str>,
    backend_kind: Option<&str>,
) -> Option<String> {
    let p = local_path?.trim();
    if p.is_empty() {
        return None;
    }
    let effective = if is_windows_binary {
        to_windows_mixed_path(p).await
    } else {
        p.to_string()
    };
    let mut url = format!("{base_url}/?folder={}", percent_encode_query(&effective));
    if let Some(tok) = connection_token.filter(|s| !s.is_empty()) {
        if backend_kind != Some("code-server") {
            url.push_str("&tkn=");
            url.push_str(&percent_encode_query(tok));
        }
    }
    Some(url)
}

fn resolve_project_path(state: &AppState, project_id: Option<&str>, explicit_path: Option<&str>) -> Option<String> {
    if let Some(ep) = explicit_path.map(str::trim).filter(|s| !s.is_empty()) {
        if crate::routes::api::validate_workspace_seed(state, ep).is_err() {
            return None;
        }
        if Path::new(ep).exists() {
            return Some(
                std::fs::canonicalize(ep)
                    .unwrap_or_else(|_| PathBuf::from(ep))
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    let pid = project_id.map(str::trim).filter(|s| !s.is_empty())?;
    let project = state.store.get_project(pid).ok()?;
    let (is_local, root_opt) = resolve_project_local_root(&project);
    if !is_local {
        return None;
    }
    let root = root_opt?;
    if !root.exists() {
        return None;
    }
    Some(
        std::fs::canonicalize(&root)
            .unwrap_or(root)
            .to_string_lossy()
            .into_owned(),
    )
}

#[derive(Debug, Serialize)]
pub struct VsCodeStatusPayload {
    pub ok: bool,
    pub desktop_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_binary: Option<String>,
    pub web_available: bool,
    pub web_running: bool,
    /// `true` once the VS Code web workbench is actually ready (not serving the initial download placeholder).
    pub web_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_status_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wsl_distro: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vscode_uri: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct VsCodeStatusQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub theme: Option<String>,
}

fn vscode_web_data_dir(state: &AppState) -> PathBuf {
    let base = state
        .config
        .credentials_dir
        .parent()
        .unwrap_or_else(|| Path::new("data"));
    let dir = base.join("vscode-web");
    if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&dir))
            .unwrap_or(dir)
    }
}

/// Write MetroDeck's Obsidian Glass (dark) or Porcelain Crisp (light) color tokens into the
/// managed VS Code Web server's `Machine/settings.json` & `User/settings.json` so the embedded
/// VS Code workbench seamlessly matches the dashboard UI theme.
fn sync_vscode_web_theme(state: &AppState, theme: Option<&str>) -> PathBuf {
    let data_dir = vscode_web_data_dir(state);
    let is_light = matches!(
        theme.map(|t| t.trim().to_ascii_lowercase()).as_deref(),
        Some("light")
    );

    let color_theme = if is_light {
        "Default Light Modern"
    } else {
        "Default Dark Modern"
    };

    let customizations = if is_light {
        json!({
            "editor.background": "#FFFFFF",
            "editorGutter.background": "#FFFFFF",
            "sideBar.background": "#FAFBFD",
            "sideBarSectionHeader.background": "#F5F6F9",
            "activityBar.background": "#F5F6F9",
            "titleBar.activeBackground": "#F5F6F9",
            "titleBar.inactiveBackground": "#F5F6F9",
            "statusBar.background": "#FAFBFD",
            "statusBar.noFolderBackground": "#FAFBFD",
            "statusBar.foreground": "#475569",
            "editorGroupHeader.tabsBackground": "#F5F6F9",
            "tab.activeBackground": "#FFFFFF",
            "tab.inactiveBackground": "#F5F6F9",
            "tab.activeBorderTop": "#0066FF",
            "panel.background": "#F5F6F9",
            "focusBorder": "#0066FF",
            "list.activeSelectionBackground": "#0066FF1F",
            "sideBar.border": "#0F172A14",
            "panel.border": "#0F172A14",
            "editorGroupHeader.tabsBorder": "#0F172A14",
            "statusBar.border": "#0F172A14"
        })
    } else {
        json!({
            "editor.background": "#090B10",
            "editorGutter.background": "#090B10",
            "sideBar.background": "#0C0F16",
            "sideBarSectionHeader.background": "#11151E",
            "activityBar.background": "#0B0E14",
            "titleBar.activeBackground": "#0C0F16",
            "titleBar.inactiveBackground": "#0C0F16",
            "statusBar.background": "#0C0F16",
            "statusBar.noFolderBackground": "#0C0F16",
            "statusBar.foreground": "#9BA5B7",
            "editorGroupHeader.tabsBackground": "#0C0F16",
            "tab.activeBackground": "#11151E",
            "tab.inactiveBackground": "#0C0F16",
            "tab.activeBorderTop": "#2E8BFF",
            "panel.background": "#0B0E14",
            "terminal.background": "#07090E",
            "focusBorder": "#2E8BFF",
            "list.activeSelectionBackground": "#2E8BFF24",
            "sideBar.border": "#FFFFFF12",
            "panel.border": "#FFFFFF12",
            "editorGroupHeader.tabsBorder": "#FFFFFF12",
            "statusBar.border": "#FFFFFF12"
        })
    };

    // Write to both `data/Machine/settings.json` (`code serve-web` / `openvscode-server`)
    // and `User/settings.json` (`code-server`).
    for rel in ["data/Machine/settings.json", "User/settings.json"] {
        let settings_path = data_dir.join(rel);
        if let Some(parent) = settings_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut doc: Value = std::fs::read_to_string(&settings_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .filter(|v: &Value| v.is_object())
            .unwrap_or_else(|| json!({}));

        if let Some(obj) = doc.as_object_mut() {
            obj.insert("workbench.colorTheme".into(), json!(color_theme));
            obj.insert("workbench.colorCustomizations".into(), customizations.clone());
            obj.entry("editor.fontFamily").or_insert_with(|| {
                json!("'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace")
            });
            obj.entry("window.commandCenter").or_insert_with(|| json!(false));
            if let Ok(text) = serde_json::to_string_pretty(&doc) {
                let _ = std::fs::write(&settings_path, text);
            }
        }
    }

    data_dir
}

async fn build_status_payload(
    state: &AppState,
    project_id: Option<&str>,
    explicit_path: Option<&str>,
) -> VsCodeStatusPayload {
    let desktop = find_desktop_vscode_binary();
    let web_bin = find_web_vscode_binary();
    let port = vscode_web_port();
    let web_running = is_port_listening(port).await;
    let (web_ready, web_status_message) = if web_running {
        probe_web_readiness(port).await
    } else {
        (false, None)
    };
    let managed = web_server_state().lock().ok().and_then(|g| g.clone());

    let is_windows_binary = managed
        .as_ref()
        .map(|m| m.is_windows_binary)
        .or_else(|| web_bin.as_ref().map(|b| b.is_windows_binary))
        .unwrap_or(false);
    let backend_name = managed
        .as_ref()
        .map(|m| m.backend.clone())
        .or_else(|| web_bin.as_ref().map(|b| b.kind.to_string()));

    let project_path = resolve_project_path(state, project_id, explicit_path);
    let conn_token = managed.as_ref().map(|m| m.connection_token.as_str());
    let web_url = web_running.then(|| format!("http://127.0.0.1:{port}"));
    let folder_url = match &web_url {
        Some(base) => {
            build_folder_url(
                base,
                project_path.as_deref(),
                is_windows_binary,
                conn_token,
                backend_name.as_deref(),
            )
            .await
        }
        None => None,
    };
    let vscode_uri = project_path.as_deref().map(build_vscode_uri);

    VsCodeStatusPayload {
        ok: true,
        desktop_available: desktop.is_some(),
        desktop_binary: desktop.map(|p| p.to_string_lossy().into_owned()),
        web_available: web_bin.is_some() || web_running,
        web_running,
        web_ready,
        web_status_message,
        web_backend: backend_name,
        web_url,
        folder_url,
        project_path,
        wsl_distro: wsl_distro_name(),
        vscode_uri,
    }
}

/// `GET /api/v1/vscode/status`
pub async fn api_vscode_status(
    State(state): State<AppState>,
    Query(q): Query<VsCodeStatusQuery>,
) -> Json<VsCodeStatusPayload> {
    if q.theme.is_some() {
        let _ = sync_vscode_web_theme(&state, q.theme.as_deref());
    }
    Json(build_status_payload(&state, q.project_id.as_deref(), q.path.as_deref()).await)
}

#[derive(Debug, Deserialize, Default)]
pub struct StartVsCodeWebRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub theme: Option<String>,
}

/// `POST /api/v1/vscode/web/start` — starts (or reuses) the managed localhost VS Code Web server.
pub async fn api_vscode_web_start(
    State(state): State<AppState>,
    body: Option<Json<StartVsCodeWebRequest>>,
) -> Result<Json<VsCodeStatusPayload>, (StatusCode, Json<Value>)> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let port = vscode_web_port();
    let data_dir = sync_vscode_web_theme(&state, req.theme.as_deref());

    if !is_port_listening(port).await {
        let Some(web_bin) = find_web_vscode_binary() else {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": "No VS Code Web server binary found (code-server, openvscode-server, or VS Code code-tunnel)."
                })),
            ));
        };

        let effective_data_dir = if web_bin.is_windows_binary {
            to_windows_mixed_path(&data_dir.to_string_lossy()).await
        } else {
            data_dir.to_string_lossy().into_owned()
        };

        let connection_token = generate_vscode_connection_token();
        let token_file_path = data_dir.join(".connection-token");
        let effective_token_file = if web_bin.kind != "code-server" {
            crate::net_security::write_secret_file_atomic(
                &token_file_path,
                connection_token.as_bytes(),
            )
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "ok": false,
                        "error": format!("failed to write VS Code connection token file: {e}")
                    })),
                )
            })?;
            if web_bin.is_windows_binary {
                to_windows_mixed_path(&token_file_path.to_string_lossy()).await
            } else {
                token_file_path.to_string_lossy().into_owned()
            }
        } else {
            String::new()
        };

        let mut cmd = Command::new(&web_bin.path);
        match web_bin.kind {
            "code-server" => {
                cmd.env("PASSWORD", &connection_token);
                cmd.args([
                    "--bind-addr",
                    &format!("127.0.0.1:{port}"),
                    "--auth",
                    "password",
                    "--user-data-dir",
                    &effective_data_dir,
                    "--disable-telemetry",
                ]);
            }
            "openvscode-server" => {
                cmd.args([
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &port.to_string(),
                    "--connection-token-file",
                    &effective_token_file,
                    "--server-data-dir",
                    &effective_data_dir,
                    "--telemetry-level",
                    "off",
                ]);
            }
            _ => {
                // Microsoft VS Code `code-tunnel(.exe) serve-web`
                cmd.args([
                    "serve-web",
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &port.to_string(),
                    "--connection-token-file",
                    &effective_token_file,
                    "--accept-server-license-terms",
                    "--server-data-dir",
                    &effective_data_dir,
                    "--disable-telemetry",
                ]);
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = cmd.spawn().map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "ok": false,
                    "error": format!("failed to launch {}: {e}", web_bin.path.display())
                })),
            )
        })?;

        let pid = child.id();
        if let Ok(mut guard) = web_server_state().lock() {
            *guard = Some(ManagedWebServer {
                port,
                backend: web_bin.kind.to_string(),
                is_windows_binary: web_bin.is_windows_binary,
                pid,
                connection_token,
            });
        }
        // Detach child handle so VS Code Web stays running across requests
        drop(child);

        // Wait up to 8s for VS Code Web HTTP server to come online
        let mut ready = false;
        for _ in 0..32 {
            if is_port_listening(port).await {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if !ready {
            return Err((
                StatusCode::GATEWAY_TIMEOUT,
                Json(json!({
                    "ok": false,
                    "error": format!("VS Code Web ({}) did not start listening on 127.0.0.1:{port} in time", web_bin.kind)
                })),
            ));
        }
    }

    Ok(Json(
        build_status_payload(&state, req.project_id.as_deref(), req.path.as_deref()).await,
    ))
}

#[derive(Debug, Deserialize, Default)]
pub struct OpenVsCodeRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    /// Optional explicit folder or repo path.
    #[serde(default)]
    pub path: Option<String>,
    /// Optional relative file path inside the project/repo to jump straight to.
    #[serde(default)]
    pub file: Option<String>,
    /// Optional 1-based line number when opening a file.
    #[serde(default)]
    pub line: Option<u32>,
    /// Reuse existing VS Code window instead of opening a new one.
    #[serde(default)]
    pub reuse_window: bool,
}

/// `POST /api/v1/vscode/open` — launches Desktop VS Code directly to a project folder or file:line.
pub async fn api_vscode_open(
    State(state): State<AppState>,
    Json(req): Json<OpenVsCodeRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let Some(bin) = find_desktop_vscode_binary() else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "Desktop VS Code CLI ('code' or 'codium') not found in PATH."
            })),
        ));
    };

    let Some(base_path) = resolve_project_path(&state, req.project_id.as_deref(), req.path.as_deref())
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "No accessible local project folder found to open in VS Code."
            })),
        ));
    };

    let canon_base = std::fs::canonicalize(&base_path).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("invalid base path: {e}") })),
        )
    })?;

    let mut cmd = Command::new(&bin);
    if req.reuse_window {
        cmd.arg("--reuse-window");
    }

    let mut opened_target = canon_base.to_string_lossy().into_owned();
    let mut goto_arg: Option<String> = None;
    if let Some(rel) = req.file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if rel.contains('\0') {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "invalid file path" })),
            ));
        }
        // Validate relative file path strictly via Path::components() + canonical containment
        let mut clean_rel = PathBuf::new();
        for comp in Path::new(rel).components() {
            match comp {
                std::path::Component::Normal(seg) => clean_rel.push(seg),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_) => {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "ok": false,
                            "error": "file path traversal outside project root is not permitted"
                        })),
                    ));
                }
            }
        }
        if !clean_rel.as_os_str().is_empty() {
            let full_file = canon_base.join(&clean_rel);
            let canon_file = std::fs::canonicalize(&full_file).map_err(|_| {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "ok": false, "error": "requested file does not exist" })),
                )
            })?;
            if !canon_file.starts_with(&canon_base) {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "ok": false,
                        "error": "file path escaped project directory via symlink"
                    })),
                ));
            }
            let file_str = canon_file.to_string_lossy().into_owned();
            if file_str.starts_with('-') {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "invalid file path" })),
                ));
            }
            let goto = if let Some(ln) = req.line.filter(|&n| n > 0) {
                format!("{file_str}:{ln}")
            } else {
                file_str
            };
            goto_arg = Some(goto.clone());
            opened_target = goto;
        }
    }

    if let Some(ref goto) = goto_arg {
        cmd.args(["--goto", goto]);
    }
    // Always terminate options with `--` before positional path arguments.
    cmd.arg("--").arg(&canon_base);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    cmd.spawn().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "ok": false,
                "error": format!("failed to launch VS Code: {e}")
            })),
        )
    })?;

    Ok(Json(json!({
        "ok": true,
        "opened": opened_target,
        "folder": base_path,
        "vscode_uri": build_vscode_uri(&base_path),
    })))
}

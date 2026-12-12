//! Real live `tmux` crash-recovery integration tests running on an isolated private socket
//! (`AE_TMUX_SOCKET=ae-live-test-...`), modeled after Clawtree's `CLAWTREE_TMUX_SOCKET` tests.
//! Never touches any user tmux sessions and tears down the private tmux server on Drop.

use std::process::Command as StdCommand;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use metrodeck_protocol::{AgentRuntime, AgentSessionSpec, EntityStatus, SessionExecutionTarget};
use metrodeck_server::recovery::{
    classify_pane_health, has_live_agent_descendant, list_live_tmux_sessions, load_manifest,
    record_session_state, reset_crash_tracker, run_supervisor_pass, PaneHealth,
};
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use serde_json::Value;
use tower::ServiceExt;

struct IsolatedTmuxSocket {
    socket: String,
    temp_dir: std::path::PathBuf,
}

impl IsolatedTmuxSocket {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let socket = format!("ae-live-test-{}", &id[..12]);
        let temp_dir = std::env::temp_dir().join(format!("ae-live-tmux-{}", &id[..12]));
        std::fs::create_dir_all(&temp_dir).unwrap();
        // SAFETY: integration test runs sequentially in its own binary and cleans up on Drop.
        unsafe {
            std::env::set_var("AE_TMUX_SOCKET", &socket);
            std::env::set_var("AE_TMUX_AUTO_RECOVER", "1");
            std::env::set_var("AE_TMUX_IDLE_REAP_SECS", "0");
        }
        Self { socket, temp_dir }
    }

    fn tmux(&self) -> StdCommand {
        let mut c = StdCommand::new("tmux");
        c.args(["-L", &self.socket]);
        c
    }
}

impl Drop for IsolatedTmuxSocket {
    fn drop(&mut self) {
        let _ = StdCommand::new("tmux")
            .args(["-L", &self.socket, "kill-server"])
            .output();
        unsafe {
            std::env::remove_var("AE_TMUX_SOCKET");
            std::env::remove_var("AE_TMUX_AUTO_RECOVER");
            std::env::remove_var("AE_TMUX_IDLE_REAP_SECS");
        }
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

fn tmux_available() -> bool {
    StdCommand::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn make_spec(id: &str, runtime: AgentRuntime) -> AgentSessionSpec {
    AgentSessionSpec {
        entity_id: id.to_string(),
        name: id.to_string(),
        runtime,
        transport: Default::default(),
        role: "coder".to_string(),
        host_id: "local".to_string(),
        infra_id: None,
        environment_id: None,
        sandbox_id: format!("sbx-{id}"),
        lockai_session_id: None,
        conversation_id: Some(format!("conv-{id}")),
        project_id: None,
        integration_id: None,
        mcp_ids: Vec::new(),
        clawtree_session: None,
        worktree_mode: Default::default(),
        worktree_path: None,
        worktree_branch: None,
        shared_worktree_agent_id: None,
        execution_target: SessionExecutionTarget::Native,
        execution_distro: None,
        model: None,
        effort: None,
        yolo: false,
        permission_mode: None,
        active_goal: None,
        status: EntityStatus::Idle,
        created_at: None,
        updated_at: Utc::now(),
    }
}

async fn wait_for_pane_dead(sess_name: &str) -> bool {
    for _ in 0..30 {
        let live = list_live_tmux_sessions().await;
        if let Some(snap) = live.get(sess_name) {
            if snap.pane_dead {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn real_tmux_crash_recovery_handles_dead_pane_missing_session_dormant_and_exited_cli() {
    if !tmux_available() {
        eprintln!("skipping real tmux test: `tmux` binary not found in PATH");
        return;
    }

    let iso = IsolatedTmuxSocket::new();
    let db_path = iso.temp_dir.join("live-recovery.db");
    let store = Store::open(&db_path).unwrap();
    let mut cfg = AppConfig::default();
    cfg.db_path = db_path;
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let router = build_router(state.clone());

    // Keep an unrelated bystander session alive on the same tmux server throughout the test
    // (mirrors real hosts with other tmux sessions like `hvctl-ci` so missing-session probes
    // cannot rely on `no server running` — catches tmux 3.2a `display-message` exit-0 bugs!).
    let bystander = iso
        .tmux()
        .args(["new-session", "-d", "-s", "bystander-ci", "sleep 600"])
        .output()
        .expect("spawn bystander tmux session");
    assert!(
        bystander.status.success(),
        "spawn bystander session failed: {}",
        String::from_utf8_lossy(&bystander.stderr)
    );

    // -------------------------------------------------------------------------
    // 0. Brand-new session creation with bystander session already running
    // -------------------------------------------------------------------------
    let spec_fresh = make_spec("worker-fresh", AgentRuntime::Custom("bash".into()));
    let sess_fresh = metrodeck_server::tmux::tmux_session_name(&spec_fresh.entity_id, None);
    state.store.upsert_agent_session(spec_fresh.clone()).unwrap();
    let ensured_fresh =
        metrodeck_server::tmux::ensure_tmux_session_detailed(&state, &spec_fresh.entity_id)
            .await
            .expect("ensure_tmux_session_detailed must create fresh session");
    assert!(
        ensured_fresh.created,
        "expected fresh session to be created even while bystander-ci is running"
    );
    assert!(
        list_live_tmux_sessions().await.contains_key(&sess_fresh),
        "fresh tmux session {sess_fresh} must actually exist in tmux ls"
    );
    let _ = iso
        .tmux()
        .args(["kill-session", "-t", &format!("={sess_fresh}")])
        .output();

    // -------------------------------------------------------------------------
    // 1. Real `PaneDead` crash (`remain-on-exit on` + exiting process)
    // -------------------------------------------------------------------------
    let spec_live = make_spec("worker-live", AgentRuntime::Custom("bash".into()));
    let sess_live = metrodeck_server::tmux::tmux_session_name(&spec_live.entity_id, None);
    state.store.upsert_agent_session(spec_live.clone()).unwrap();
    record_session_state(
        &state,
        &spec_live,
        &sess_live,
        None,
        spec_live.conversation_id.as_deref(),
        None,
        None,
        None,
    );

    // Spawn a real tmux session that exits shortly after `remain-on-exit on` is applied.
    let created = iso
        .tmux()
        .args(["new-session", "-d", "-s", &sess_live, "sleep 0.7; exit 1"])
        .output()
        .expect("spawn dead-pane test session");
    assert!(
        created.status.success(),
        "tmux new-session failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let set_opt = iso
        .tmux()
        .args(["set-option", "-w", "-t", &format!("={sess_live}:0"), "remain-on-exit", "on"])
        .output()
        .expect("set remain-on-exit on");
    assert!(
        set_opt.status.success(),
        "set-option remain-on-exit failed: {}",
        String::from_utf8_lossy(&set_opt.stderr)
    );

    assert!(
        wait_for_pane_dead(&sess_live).await,
        "expected pane to transition to pane_dead=1"
    );
    let before = list_live_tmux_sessions().await;
    assert_eq!(
        classify_pane_health(&spec_live.runtime, before.get(&sess_live), false),
        PaneHealth::PaneDead
    );

    // Run a single supervisor pass -> must kill dead pane and rebuild live healthy session!
    run_supervisor_pass(&state).await;

    let after_dead = list_live_tmux_sessions().await;
    let rebuilt_snap = after_dead
        .get(&sess_live)
        .expect("rebuilt tmux session must exist after PaneDead recovery");
    assert!(
        !rebuilt_snap.pane_dead,
        "rebuilt pane must be alive (pane_dead == false)"
    );
    let manifest_after_dead = load_manifest(&state);
    let entry_after_dead = manifest_after_dead
        .entries
        .iter()
        .find(|e| e.agent_id == spec_live.entity_id)
        .expect("manifest entry present");
    assert_eq!(entry_after_dead.crash_count, 1);
    assert_eq!(
        entry_after_dead.last_crash_reason.as_deref(),
        Some("pane_dead")
    );

    let (events, _, _) = state.store.list_events_after(0, 100).unwrap();
    assert!(
        events
            .iter()
            .any(|ev| ev.event_type == "agent.auto_recovered"
                && ev.entity_id.as_deref() == Some("worker-live")
                && ev.payload["reason"] == "pane_dead"),
        "expected agent.auto_recovered event for pane_dead"
    );

    // -------------------------------------------------------------------------
    // 2. Real `SessionMissing` crash + intentionally dormant sibling MUST stay dormant
    // -------------------------------------------------------------------------
    let spec_dormant = make_spec("worker-dormant", AgentRuntime::Custom("bash".into()));
    let sess_dormant = metrodeck_server::tmux::tmux_session_name(&spec_dormant.entity_id, None);
    state.store.upsert_agent_session(spec_dormant.clone()).unwrap();
    record_session_state(
        &state,
        &spec_dormant,
        &sess_dormant,
        None,
        spec_dormant.conversation_id.as_deref(),
        None,
        None,
        Some(1_700_000_000), // intentionally reaped -> dormant!
    );

    // Kill the live session completely to simulate `tmux kill-server` / OOM kill
    let killed = iso
        .tmux()
        .args(["kill-session", "-t", &format!("={sess_live}")])
        .output()
        .unwrap();
    assert!(killed.status.success());
    assert!(!list_live_tmux_sessions().await.contains_key(&sess_live));

    // Clear backoff tracker so immediate recovery runs in test without sleeping 10s
    reset_crash_tracker(&spec_live.entity_id);
    run_supervisor_pass(&state).await;

    let after_missing = list_live_tmux_sessions().await;
    assert!(
        after_missing
            .get(&sess_live)
            .map(|s| !s.pane_dead)
            .unwrap_or(false),
        "crashed SessionMissing agent must be auto-rebuilt"
    );
    assert!(
        !after_missing.contains_key(&sess_dormant),
        "intentionally dormant (reaped) agent must NOT be spuriously restarted"
    );
    let manifest_after_missing = load_manifest(&state);
    let entry_after_missing = manifest_after_missing
        .entries
        .iter()
        .find(|e| e.agent_id == spec_live.entity_id)
        .unwrap();
    assert_eq!(entry_after_missing.crash_count, 2);
    assert_eq!(
        entry_after_missing.last_crash_reason.as_deref(),
        Some("session_missing")
    );

    // -------------------------------------------------------------------------
    // 3. Real `AgentProcessExitedToShell` detection + `AE_TMUX_UNAUTH=1` guard
    // -------------------------------------------------------------------------
    let spec_claude = make_spec("claude-crashed", AgentRuntime::Claude);
    let sess_claude = metrodeck_server::tmux::tmux_session_name(&spec_claude.entity_id, None);
    state.store.upsert_agent_session(spec_claude.clone()).unwrap();

    // Start a bare `bash` pane with NO claude child process -> simulates internal CLI exit to shell!
    let shell_ok = iso
        .tmux()
        .args(["new-session", "-d", "-s", &sess_claude, "bash --norc --noprofile"])
        .output()
        .unwrap();
    assert!(shell_ok.status.success());
    tokio::time::sleep(Duration::from_millis(200)).await;

    let snap_map = list_live_tmux_sessions().await;
    let claude_snap = snap_map
        .get(&sess_claude)
        .expect("bare bash test pane must exist");
    let has_child = has_live_agent_descendant(claude_snap.pane_pid, &AgentRuntime::Claude);
    assert!(!has_child, "bare bash must not have a claude descendant");
    assert_eq!(
        classify_pane_health(&AgentRuntime::Claude, Some(claude_snap), has_child),
        PaneHealth::AgentProcessExitedToShell
    );

    // Now mark the same pane as an intentional unauthenticated login shell (`AE_TMUX_UNAUTH=1`)
    let _ = iso
        .tmux()
        .args(["set-environment", "-t", &format!("={sess_claude}"), "AE_TMUX_UNAUTH", "1"])
        .output();
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/tmux/recovery")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let claude_row = body["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == "claude-crashed")
        .expect("claude-crashed row present");
    assert_eq!(
        claude_row["pane_health"], "healthy",
        "AE_TMUX_UNAUTH=1 login shell must be treated as healthy, not crashed: {claude_row}"
    );
    assert_eq!(claude_row["recoverable"], false);
}

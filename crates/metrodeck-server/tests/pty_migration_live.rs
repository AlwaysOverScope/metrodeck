//! Real end-to-end integration test verifying idle-safe atomic migration from an isolated
//! legacy `tmux -L <unique>` server into a live `metrodeck-pty` sidecar.
//!
//! Never touches the user's real `tmux` server, real `metrodeck-pty` socket, or production DB.

#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use chrono::Utc;
use metrodeck_protocol::{
    AgentRuntime, AgentSessionSpec, AgentTransport, EntityStatus, SessionExecutionTarget,
};
use metrodeck_server::pty_backend::PtyPool;
use metrodeck_server::pty_migration::{
    migrate_legacy_tmux_sessions, MigrateOptions, MigrationOutcome,
};
use metrodeck_server::{AppConfig, AppState};
use metrodeck_store::Store;

struct TestTmuxGuard {
    socket: String,
    temp_dir: PathBuf,
}

impl Drop for TestTmuxGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("tmux")
            .args(["-L", &self.socket, "kill-server"])
            .output();
        unsafe {
            std::env::remove_var("AE_TMUX_SOCKET");
            std::env::remove_var("METRODECK_PTY_SOCKET");
            std::env::remove_var("METRODECK_TERMINAL_BACKEND");
        }
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

fn tmux_installed() -> bool {
    std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn idle_safe_legacy_tmux_to_metrodeck_pty_migration_end_to_end() {
    if !tmux_installed() {
        eprintln!("skipping pty_migration_live: tmux not installed");
        return;
    }

    let uniq = format!(
        "mdt-mig-{}-{}",
        std::process::id(),
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    );
    let temp_dir = std::env::temp_dir().join(&uniq);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let _guard = TestTmuxGuard {
        socket: uniq.clone(),
        temp_dir: temp_dir.clone(),
    };

    let pty_sock = temp_dir.join("pty.sock");
    // SAFETY: dedicated single-test integration binary; set before PtyPool::global() initializes.
    unsafe {
        std::env::set_var("AE_TMUX_SOCKET", &uniq);
        std::env::set_var("METRODECK_PTY_SOCKET", &pty_sock);
        std::env::set_var("METRODECK_TERMINAL_BACKEND", "pty");
    }

    // Start an isolated in-process metrodeck-pty Unix server on `pty_sock`.
    let server = metrodeck_pty::PtyServer::new();
    let srv_clone = server.clone();
    let sock_clone = pty_sock.clone();
    let srv_handle = tokio::spawn(async move {
        let _ = srv_clone.serve_unix(&sock_clone).await;
    });

    for _ in 0..40 {
        if pty_sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(pty_sock.exists(), "metrodeck-pty socket failed to bind");

    let mut cfg = AppConfig::default();
    cfg.db_path = temp_dir.join("test.db");
    cfg.credentials_dir = temp_dir.join("creds");
    cfg.workspaces_dir = temp_dir.join("ws");
    std::fs::create_dir_all(&cfg.credentials_dir).unwrap();
    std::fs::create_dir_all(&cfg.workspaces_dir).unwrap();
    let store = Store::open(&cfg.db_path).unwrap();
    let state = AppState::new(cfg, store);

    let now = Utc::now();
    for (id, status) in [
        ("agent_busy", EntityStatus::Working),
        ("agent_idle", EntityStatus::Idle),
    ] {
        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: id.into(),
                name: id.into(),
                runtime: AgentRuntime::Custom("sh".into()),
                transport: AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: format!("sbx-{id}"),
                lockai_session_id: None,
                conversation_id: None,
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
                status,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        let sess_name = metrodeck_server::tmux::tmux_session_name(id, None);
        let out = std::process::Command::new("tmux")
            .args([
                "-L",
                &uniq,
                "new-session",
                "-d",
                "-s",
                &sess_name,
                "--",
                "sh",
                "-c",
                "sleep 300",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "failed to seed legacy tmux session {sess_name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let busy_sess = metrodeck_server::tmux::tmux_session_name("agent_busy", None);
    let idle_sess = metrodeck_server::tmux::tmux_session_name("agent_idle", None);

    // 1. Default idle-safe migration pass:
    //    - agent_busy must be SkippedBusy
    //    - agent_idle (plain Custom shell) must be SkippedNonResumable
    //    - Both legacy tmux sessions remain untouched!
    let safe_report = migrate_legacy_tmux_sessions(&state, MigrateOptions::default()).await;
    assert_eq!(safe_report.migrated, 0);
    assert_eq!(safe_report.skipped_busy, 1);
    assert_eq!(safe_report.skipped_non_resumable, 1);
    assert!(
        metrodeck_server::tmux::has_legacy_tmux_session_for(
            &busy_sess,
            SessionExecutionTarget::Native,
            None
        )
        .await
    );
    assert!(
        metrodeck_server::tmux::has_legacy_tmux_session_for(
            &idle_sess,
            SessionExecutionTarget::Native,
            None
        )
        .await
    );
    assert!(!PtyPool::global().has_session(&idle_sess).await);

    // 2. Dry-run with force=true reports WouldMigrate without mutating anything.
    let dry_report = migrate_legacy_tmux_sessions(
        &state,
        MigrateOptions {
            agent_id: Some("agent_idle".into()),
            force: true,
            dry_run: true,
        },
    )
    .await;
    assert_eq!(dry_report.would_migrate, 1);
    assert_eq!(dry_report.migrated, 0);
    assert!(!PtyPool::global().has_session(&idle_sess).await);

    // 3. Real atomic cutover for agent_idle with force=true:
    //    Spawns in metrodeck-pty, verifies alive, THEN kills old legacy tmux session!
    let mig_report = migrate_legacy_tmux_sessions(
        &state,
        MigrateOptions {
            agent_id: Some("agent_idle".into()),
            force: true,
            dry_run: false,
        },
    )
    .await;
    assert_eq!(mig_report.migrated, 1, "report={mig_report:?}");
    assert_eq!(mig_report.entries[0].outcome, MigrationOutcome::Migrated);

    // Verified: live in metrodeck-pty AND retired from legacy tmux!
    assert!(PtyPool::global().has_session(&idle_sess).await);
    assert!(
        !metrodeck_server::tmux::has_legacy_tmux_session_for(
            &idle_sess,
            SessionExecutionTarget::Native,
            None
        )
        .await
    );
    // Busy session is STILL untouched in legacy tmux!
    assert!(
        metrodeck_server::tmux::has_legacy_tmux_session_for(
            &busy_sess,
            SessionExecutionTarget::Native,
            None
        )
        .await
    );

    // Recovery's `list_live_tmux_sessions()` sees BOTH the migrated metrodeck-pty session AND
    // the remaining legacy tmux session seamlessly!
    let live_map = metrodeck_server::recovery::list_live_tmux_sessions().await;
    assert!(
        live_map.contains_key(&idle_sess),
        "missing migrated pty session in live_map"
    );
    assert!(
        live_map.contains_key(&busy_sess),
        "missing legacy tmux session in live_map"
    );
    assert!(!live_map[&idle_sess].pane_dead);

    // `kill_session_for` cleanly terminates the metrodeck-pty session.
    assert!(
        metrodeck_server::tmux::kill_session_for(
            &idle_sess,
            SessionExecutionTarget::Native,
            None
        )
        .await
    );
    assert!(!PtyPool::global().has_session(&idle_sess).await);

    srv_handle.abort();
}

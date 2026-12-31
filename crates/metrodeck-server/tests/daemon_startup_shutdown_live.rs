//! Integration tests locking down two production daemon lifecycle invariants:
//!
//! 1. **Bind-before-recovery**: When another process already holds `--bind`, a duplicate
//!    `metrodeck-daemon` must exit with `AddrInUse` WITHOUT opening/mutating SQLite or resetting
//!    live `Working` agent sessions (preventing restart loops from reaping live ACP children or
//!    tripping crash-recovery circuit breakers).
//! 2. **Bounded `SIGTERM` shutdown**: Even while a long-lived `/api/v1/events/stream` SSE client
//!    stays connected, `metrodeck-daemon` must honor its 3s graceful HTTP drain deadline, exit
//!    cleanly within a few seconds of `SIGTERM`, and immediately release its listening port.

#![cfg(unix)]

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::Utc;
use metrodeck_protocol::{
    AgentRuntime, AgentSessionSpec, AgentTransport, EntityStatus, SessionExecutionTarget,
    WorktreeMode,
};
use metrodeck_store::Store;

fn make_temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn duplicate_daemon_exits_on_addr_in_use_without_mutating_db_sessions() {
    let temp = make_temp_dir("mdt-bind-first");
    let db_path = temp.join("live.db");
    let creds_dir = temp.join("creds");
    let ws_dir = temp.join("ws");
    let home_dir = temp.join("home");
    for d in [&creds_dir, &ws_dir, &home_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    // Seed a live `Working` ACP session in SQLite (simulating the primary daemon running a turn).
    let seeded_id = "demo-worker-12345678";
    {
        let store = Store::open(&db_path).expect("open seeded db");
        store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: seeded_id.into(),
                name: "demo-worker".into(),
                runtime: AgentRuntime::Claude,
                transport: AgentTransport::Acp,
                role: "worker".into(),
                host_id: "homelab".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx-demo".into(),
                lockai_session_id: None,
                conversation_id: Some("conv-1234".into()),
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: Some(seeded_id.into()),
                worktree_mode: WorktreeMode::Shared,
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: true,
                permission_mode: Some("yolo".into()),
                active_goal: None,
                status: EntityStatus::Working,
                created_at: Some(Utc::now()),
                updated_at: Utc::now(),
            })
            .expect("seed working session");
    }

    // Occupy the bind port as if the real daemon already owns it.
    let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker port");
    let port = blocker.local_addr().unwrap().port();

    let daemon_bin = env!("CARGO_BIN_EXE_metrodeck-daemon");
    let mut cmd = Command::new(daemon_bin);
    cmd.env_clear();
    cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    cmd.env("HOME", &home_dir);
    cmd.env("METRODECK_PTY_SOCKET", temp.join("pty.sock"));
    cmd.env("METRODECK_PTY_AUTO_MIGRATE", "0");
    cmd.args([
        "--bind",
        &format!("127.0.0.1:{port}"),
        "--db",
        &db_path.to_string_lossy(),
        "--credentials-dir",
        &creds_dir.to_string_lossy(),
        "--workspaces-dir",
        &ws_dir.to_string_lossy(),
        "--auth-mode",
        "disabled",
    ]);
    let out = cmd.output().expect("run duplicate metrodeck-daemon");
    assert!(
        !out.status.success(),
        "duplicate daemon must fail when port is already bound"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.to_ascii_lowercase().contains("address already in use")
            || stderr.contains("os error 98"),
        "expected AddrInUse error, got stderr: {stderr}"
    );

    // Verify the seeded `Working` session was NOT reset to `Idle` by the duplicate daemon!
    let store = Store::open(&db_path).expect("reopen seeded db");
    let sess = store
        .get_agent_session(seeded_id)
        .expect("seeded session present");
    assert_eq!(
        sess.status,
        EntityStatus::Working,
        "duplicate daemon failing on AddrInUse must NEVER reset live Working sessions to Idle"
    );

    drop(blocker);
    let _ = std::fs::remove_dir_all(&temp);
}

#[tokio::test]
async fn daemon_exits_promptly_on_sigterm_even_with_open_sse_stream() {
    let temp = make_temp_dir("mdt-sigterm-sse");
    let db_path = temp.join("test.db");
    let creds_dir = temp.join("creds");
    let ws_dir = temp.join("ws");
    let home_dir = temp.join("home");
    for d in [&creds_dir, &ws_dir, &home_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let daemon_bin = env!("CARGO_BIN_EXE_metrodeck-daemon");
    let mut cmd = Command::new(daemon_bin);
    cmd.env_clear();
    cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    cmd.env("HOME", &home_dir);
    cmd.env("METRODECK_PTY_SOCKET", temp.join("pty.sock"));
    cmd.env("METRODECK_PTY_AUTO_MIGRATE", "0");
    cmd.args([
        "--bind",
        &format!("127.0.0.1:{port}"),
        "--db",
        &db_path.to_string_lossy(),
        "--credentials-dir",
        &creds_dir.to_string_lossy(),
        "--workspaces-dir",
        &ws_dir.to_string_lossy(),
        "--auth-mode",
        "disabled",
    ]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().expect("spawn metrodeck-daemon");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");

    // Wait for /healthz
    let mut ready = false;
    for _ in 0..80 {
        if let Ok(r) = http.get(format!("{base}/healthz")).send().await {
            if r.status().is_success() {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ready, "daemon did not reach /healthz");

    // Hold a live SSE connection open so a naive unbounded `with_graceful_shutdown` would hang.
    let sse_resp = http
        .get(format!("{base}/api/v1/events/stream"))
        .send()
        .await
        .expect("open SSE stream");
    assert!(sse_resp.status().is_success());

    // Send SIGTERM and assert the daemon exits cleanly within 7s (3s HTTP drain + cleanup).
    let sig_started = Instant::now();
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }

    let mut exited = None;
    for _ in 0..75 {
        if let Ok(Some(st)) = child.try_wait() {
            exited = Some(st);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(sse_resp);

    if exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "metrodeck-daemon hung past 7.5s on SIGTERM while an SSE stream was open!"
        );
    }
    let elapsed = sig_started.elapsed();
    assert!(
        elapsed < Duration::from_secs(8),
        "expected prompt SIGTERM exit, took {elapsed:?}"
    );

    // Port must be immediately re-bindable once the daemon exits.
    TcpListener::bind(format!("127.0.0.1:{port}"))
        .expect("port must be released promptly after SIGTERM exit");

    let _ = std::fs::remove_dir_all(&temp);
}

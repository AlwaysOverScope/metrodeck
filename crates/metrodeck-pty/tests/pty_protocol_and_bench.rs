//! Integration tests & live head-to-head benchmark (`metrodeck-pty` vs `tmux`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use metrodeck_pty::{
    AttachedEvent, PtyClient, PtyServer, PtySignal, SessionEvent, SpawnRequest,
};

fn unique_sock(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "mdpty-test-{label}-{}-{}.sock",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_send_capture_osc_title_and_exit_code() {
    let sock = unique_sock("basic");
    let srv = PtyServer::new();
    let srv_run = srv.clone();
    let sock_srv = sock.clone();
    let handle = tokio::spawn(async move {
        let _ = srv_run.serve_unix(&sock_srv).await;
    });
    tokio::time::sleep(Duration::from_millis(60)).await;

    let mut client = PtyClient::connect_unix(&sock).await.expect("connect");
    let (pid, _, count) = client.hello("test-basic").await.expect("hello");
    assert!(pid > 0);
    assert_eq!(count, 0);

    let info = client
        .spawn(SpawnRequest {
            id: "ae-basic".into(),
            argv: vec!["/bin/sh".into()],
            cwd: Some("/tmp".into()),
            env: BTreeMap::new(),
            cols: 100,
            rows: 30,
            scrollback_lines: 1000,
            replace: false,
        })
        .await
        .expect("spawn");
    assert!(info.alive);
    assert!(info.pid.is_some());

    // Set OSC title + print a marker via direct input (no shell-escaping hazards).
    client
        .send_input(
            "ae-basic",
            b"printf '\\033]0;MetroDeck-Working\\007'; echo MARKER_42_OK",
            false,
            true,
        )
        .await
        .expect("send_input");

    let mut seen_marker = false;
    let mut seen_title = false;
    for _ in 0..40 {
        let cap = client.capture("ae-basic", true, 0).await.expect("capture");
        if cap.plain.contains("MARKER_42_OK") {
            seen_marker = true;
        }
        if cap.osc_title == "MetroDeck-Working" {
            seen_title = true;
        }
        if seen_marker && seen_title {
            assert!(cap.ansi_b64.is_some());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(seen_marker, "expected MARKER_42_OK in plain capture");
    assert!(seen_title, "expected OSC title 'MetroDeck-Working'");

    // Exit cleanly with code 7 and verify exit_code is recorded.
    client
        .send_input("ae-basic", b"exit 7", false, true)
        .await
        .expect("send exit");
    let mut final_info = None;
    for _ in 0..40 {
        let st = client.info("ae-basic").await.unwrap().unwrap();
        if !st.alive {
            final_info = Some(st);
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let final_info = final_info.expect("session should have exited");
    assert_eq!(final_info.exit_code, Some(7));

    client.shutdown().await.expect("shutdown");
    let _ = handle.await;
    let _ = std::fs::remove_file(&sock);
}

#[cfg(unix)]
#[tokio::test]
async fn session_survives_client_disconnect_across_detached_sidecar_and_reconnects_with_snapshot() {
    // Uses the real compiled `metrodeck-pty` sidecar binary in detached `setsid` mode!
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_metrodeck-pty"));
    let sock = unique_sock("survive");

    // Client #1 (simulates metrodeck-daemon v0.3.29 before self-update restart).
    {
        let mut c1 = PtyClient::connect_or_spawn(&sock, &bin)
            .await
            .expect("connect_or_spawn");
        let sess = c1
            .spawn(SpawnRequest {
                id: "ae-survive-1".into(),
                argv: vec!["/bin/sh".into()],
                cwd: Some("/tmp".into()),
                env: BTreeMap::new(),
                cols: 120,
                rows: 36,
                scrollback_lines: 2000,
                replace: false,
            })
            .await
            .expect("spawn");
        assert!(sess.alive);

        c1.send_input("ae-survive-1", b"echo BEFORE_DAEMON_RESTART", false, true)
            .await
            .expect("send");
        for _ in 0..30 {
            let cap = c1.capture("ae-survive-1", false, 0).await.unwrap();
            if cap.plain.contains("BEFORE_DAEMON_RESTART") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // Drop c1 completely (simulates daemon shutting down & restarting!).
    }

    tokio::time::sleep(Duration::from_millis(80)).await;

    // Client #2 (simulates freshly restarted metrodeck-daemon v0.3.30 reconnecting!).
    let mut c2 = PtyClient::connect_unix(&sock)
        .await
        .expect("reconnect after daemon restart");
    let list = c2.list().await.expect("list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "ae-survive-1");
    assert!(list[0].alive, "session must still be alive after client disconnect");

    // Live Attach receives instant VT snapshot containing output from before the disconnect!
    let attach_client = PtyClient::connect_unix(&sock).await.unwrap();
    let mut attached = attach_client.attach("ae-survive-1", true).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), attached.next_event())
        .await
        .expect("snapshot timeout")
        .expect("snapshot err")
        .expect("snapshot some");
    match first {
        AttachedEvent::Snapshot { plain, ansi, session } => {
            assert!(session.alive);
            assert!(plain.contains("BEFORE_DAEMON_RESTART"));
            assert!(!ansi.is_empty());
        }
        other => panic!("expected Snapshot first, got {other:?}"),
    }

    // Send another command live through raw PtyInput frame and observe live PtyOutput!
    attached
        .send_bytes(b"echo AFTER_DAEMON_RESTART\r")
        .await
        .unwrap();
    let mut stream_buf = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(AttachedEvent::Output(chunk)))) =
            tokio::time::timeout(Duration::from_millis(150), attached.next_event()).await
        {
            stream_buf.extend_from_slice(&chunk);
            if String::from_utf8_lossy(&stream_buf).contains("AFTER_DAEMON_RESTART") {
                break;
            }
        }
    }
    assert!(
        String::from_utf8_lossy(&stream_buf).contains("AFTER_DAEMON_RESTART"),
        "expected live PtyOutput after reconnect"
    );

    attached.detach().await.unwrap();
    c2.kill("ae-survive-1").await.unwrap();
    c2.shutdown().await.unwrap();
    let _ = std::fs::remove_file(&sock);
}

#[cfg(unix)]
#[tokio::test]
async fn multi_client_attach_and_signal_interrupt() {
    let sock = unique_sock("multi");
    let srv = PtyServer::new();
    let srv_run = srv.clone();
    let sock_srv = sock.clone();
    let handle = tokio::spawn(async move {
        let _ = srv_run.serve_unix(&sock_srv).await;
    });
    tokio::time::sleep(Duration::from_millis(60)).await;

    let mut ctrl = PtyClient::connect_unix(&sock).await.unwrap();
    ctrl.spawn(SpawnRequest {
        id: "ae-multi".into(),
        argv: vec!["/bin/sh".into()],
        cwd: Some("/tmp".into()),
        env: BTreeMap::new(),
        cols: 100,
        rows: 30,
        scrollback_lines: 1000,
        replace: false,
    })
    .await
    .unwrap();

    let mut a1 = PtyClient::connect_unix(&sock)
        .await
        .unwrap()
        .attach("ae-multi", true)
        .await
        .unwrap();
    let mut a2 = PtyClient::connect_unix(&sock)
        .await
        .unwrap()
        .attach("ae-multi", true)
        .await
        .unwrap();
    // Drain initial snapshots.
    let _ = a1.next_event().await.unwrap();
    let _ = a2.next_event().await.unwrap();

    let info = ctrl.info("ae-multi").await.unwrap().unwrap();
    assert_eq!(info.attached_clients, 2);

    // Send input from ctrl; both viewers receive live output.
    ctrl.send_input("ae-multi", b"echo BROADCAST_OK", false, true)
        .await
        .unwrap();

    let collect = |mut att: metrodeck_pty::AttachedSession| async move {
        let mut buf = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(Some(AttachedEvent::Output(d)))) =
                tokio::time::timeout(Duration::from_millis(120), att.next_event()).await
            {
                buf.extend_from_slice(&d);
                if String::from_utf8_lossy(&buf).contains("BROADCAST_OK") {
                    return true;
                }
            }
        }
        false
    };
    let (ok1, ok2) = tokio::join!(collect(a1), collect(a2));
    assert!(ok1 && ok2, "both attached clients must receive live PtyOutput");

    // Verify SIGINT interrupts a running `sleep 30` cleanly without killing the shell.
    ctrl.send_input("ae-multi", b"sleep 30", false, true)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    ctrl.signal("ae-multi", PtySignal::Int).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    ctrl.send_input("ae-multi", b"echo STILL_ALIVE_AFTER_SIGINT", false, true)
        .await
        .unwrap();
    let mut alive_ok = false;
    for _ in 0..30 {
        if ctrl
            .capture("ae-multi", false, 0)
            .await
            .unwrap()
            .plain
            .contains("STILL_ALIVE_AFTER_SIGINT")
        {
            alive_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(alive_ok, "shell should remain responsive after SIGINT");

    // Verify resize emits Resized event cleanly.
    let mut a3 = PtyClient::connect_unix(&sock)
        .await
        .unwrap()
        .attach("ae-multi", false)
        .await
        .unwrap();
    ctrl.resize("ae-multi", 140, 44).await.unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(2), a3.next_event())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match ev {
        AttachedEvent::SessionEvent(SessionEvent::Resized { cols, rows, .. }) => {
            assert_eq!((cols, rows), (140, 44));
        }
        other => panic!("expected Resized event, got {other:?}"),
    }

    ctrl.kill("ae-multi").await.unwrap();
    ctrl.shutdown().await.unwrap();
    let _ = handle.await;
    let _ = std::fs::remove_file(&sock);
}

/// Real side-by-side benchmark: `metrodeck-pty` vs stock `tmux` CLI (the current MetroDeck path).
/// Run with `cargo test -p metrodeck-pty benchmark_metrodeck_pty_vs_tmux -- --nocapture`.
#[cfg(unix)]
#[tokio::test]
async fn benchmark_metrodeck_pty_vs_tmux() {
    let has_tmux = std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    // 1. Benchmark metrodeck-pty
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_metrodeck-pty"));
    let sock = unique_sock("bench");
    let mut pty = PtyClient::connect_or_spawn(&sock, &bin)
        .await
        .expect("spawn sidecar");

    let t0 = Instant::now();
    pty.spawn(SpawnRequest {
        id: "ae-bench".into(),
        argv: vec!["/bin/sh".into()],
        cwd: Some("/tmp".into()),
        env: BTreeMap::new(),
        cols: 120,
        rows: 36,
        scrollback_lines: 4000,
        replace: true,
    })
    .await
    .unwrap();
    let pty_spawn_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    for i in 0..50 {
        pty.send_input("ae-bench", format!("echo pty_{i}").as_bytes(), false, true)
            .await
            .unwrap();
    }
    let pty_send50_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    for _ in 0..100 {
        let cap = pty.capture("ae-bench", false, 0).await.unwrap();
        assert!(cap.cols == 120);
    }
    let pty_cap100_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    for _ in 0..100 {
        let list = pty.list().await.unwrap();
        assert!(!list.is_empty());
    }
    let pty_list100_ms = t3.elapsed().as_secs_f64() * 1000.0;

    pty.kill("ae-bench").await.unwrap();
    pty.shutdown().await.unwrap();
    let _ = std::fs::remove_file(&sock);

    println!("\n=== BENCHMARK: metrodeck-pty vs tmux ===");
    println!(
        "metrodeck-pty: spawn={:.2}ms | 50x send={:.2}ms ({:.2}ms/op) | 100x capture={:.2}ms ({:.2}ms/op) | 100x list={:.2}ms ({:.2}ms/op)",
        pty_spawn_ms,
        pty_send50_ms,
        pty_send50_ms / 50.0,
        pty_cap100_ms,
        pty_cap100_ms / 100.0,
        pty_list100_ms,
        pty_list100_ms / 100.0
    );

    if !has_tmux {
        println!("tmux not installed; skipping tmux comparison half");
        return;
    }

    // 2. Benchmark isolated tmux server (-L separate socket so we never touch user's tmux!)
    let tmux_sock = format!("mdpty-bench-{}", std::process::id());
    let run_tmux = |args: &[&str]| {
        let out = std::process::Command::new("tmux")
            .arg("-L")
            .arg(&tmux_sock)
            .args(args)
            .output()
            .expect("tmux exec");
        assert!(
            out.status.success(),
            "tmux {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    let t0 = Instant::now();
    run_tmux(&[
        "new-session",
        "-d",
        "-s",
        "ae-bench",
        "-x",
        "120",
        "-y",
        "36",
        "-c",
        "/tmp",
        "/bin/sh",
    ]);
    let tmux_spawn_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    for i in 0..50 {
        let cmd = format!("echo tmux_{i}");
        run_tmux(&["send-keys", "-t", "ae-bench", "-l", &cmd]);
        run_tmux(&["send-keys", "-t", "ae-bench", "Enter"]);
    }
    let tmux_send50_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    for _ in 0..100 {
        let out = run_tmux(&["capture-pane", "-t", "ae-bench", "-p"]);
        assert!(!out.stdout.is_empty());
    }
    let tmux_cap100_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    for _ in 0..100 {
        let out = run_tmux(&["list-sessions", "-F", "#{session_name}"]);
        assert!(!out.stdout.is_empty());
    }
    let tmux_list100_ms = t3.elapsed().as_secs_f64() * 1000.0;

    let _ = std::process::Command::new("tmux")
        .arg("-L")
        .arg(&tmux_sock)
        .arg("kill-server")
        .output();

    println!(
        "tmux CLI:      spawn={:.2}ms | 50x send={:.2}ms ({:.2}ms/op) | 100x capture={:.2}ms ({:.2}ms/op) | 100x list={:.2}ms ({:.2}ms/op)",
        tmux_spawn_ms,
        tmux_send50_ms,
        tmux_send50_ms / 50.0,
        tmux_cap100_ms,
        tmux_cap100_ms / 100.0,
        tmux_list100_ms,
        tmux_list100_ms / 100.0
    );
    println!(
        "SPEEDUP:       spawn={:.1}x | send={:.1}x | capture={:.1}x | list={:.1}x",
        tmux_spawn_ms / pty_spawn_ms.max(0.001),
        tmux_send50_ms / pty_send50_ms.max(0.001),
        tmux_cap100_ms / pty_cap100_ms.max(0.001),
        tmux_list100_ms / pty_list100_ms.max(0.001),
    );
}

#[tokio::test]
async fn tcp_loopback_enforces_auth_token_and_runs_session() {
    let ep_file = unique_sock("tcp-auth");
    let token = "tok-super-secret-0123456789abcdef";
    let srv = PtyServer::with_auth_token(Some(token.to_string()));
    let srv_run = srv.clone();
    let ep_srv = ep_file.clone();
    let handle = tokio::spawn(async move {
        let _ = srv_run.serve_tcp("127.0.0.1:0", Some(&ep_srv)).await;
    });

    for _ in 0..40 {
        if ep_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ep_file.exists(), "TCP endpoint descriptor not written");

    let raw = std::fs::read_to_string(&ep_file).unwrap();
    let mut lines = raw.lines();
    let addr = lines.next().unwrap().trim().to_string();
    let stored_token = lines.next().unwrap().trim().to_string();
    assert_eq!(stored_token, token);

    // 1. Wrong token must be rejected.
    let bad_ep = metrodeck_pty::client::Endpoint::Tcp {
        addr: addr.clone(),
        auth_token: Some("wrong-token".into()),
    };
    assert!(PtyClient::connect(&bad_ep).await.is_err());

    // 2. Missing token must be rejected on non-Hello requests (e.g. Ping).
    let no_tok_ep = metrodeck_pty::client::Endpoint::Tcp {
        addr: addr.clone(),
        auth_token: None,
    };
    let mut unauth = PtyClient::connect(&no_tok_ep).await.unwrap();
    assert!(unauth.ping().await.is_err());

    // 3. Valid endpoint file (read by Endpoint::from_socket_path or explicit Tcp) succeeds!
    let good_ep = metrodeck_pty::client::Endpoint::Tcp {
        addr,
        auth_token: Some(stored_token),
    };
    let mut client = PtyClient::connect(&good_ep).await.unwrap();
    client.ping().await.unwrap();
    let list = client.list().await.unwrap();
    assert!(list.is_empty());

    client.shutdown().await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    let _ = std::fs::remove_file(&ep_file);
}

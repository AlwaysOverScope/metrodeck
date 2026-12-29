//! End-to-end integration test verifying that `metrodeck-daemon` (`ae-daemon`) works with
//! `metrodeck-pty` 100% out-of-the-box via its built-in `--pty-server` sidecar mode — with
//! ZERO standalone `metrodeck-pty` binary installed anywhere on disk or `PATH`.
//!
//! Verifies:
//! 1. Isolated `ae-daemon` binary auto-spawns itself detached as `ae-daemon --pty-server`.
//! 2. Both agent sessions (`/api/v1/agents`) and regular project terminals (`/api/v1/terminals`)
//!    run in the same detached persistent PTY sidecar.
//! 3. Both survive a full `ae-daemon` restart with the exact same sidecar PID and shell state.
//! 4. Deleting the agent and closing the terminal cleanly terminate both PTY sessions.

#![cfg(unix)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

struct IsolatedDaemonEnv {
    temp_dir: PathBuf,
    pty_sock: PathBuf,
    daemon_bin: PathBuf,
    db_path: PathBuf,
    creds_dir: PathBuf,
    ws_dir: PathBuf,
    port: u16,
    child: Option<Child>,
}

impl IsolatedDaemonEnv {
    fn new() -> Self {
        let uniq = format!(
            "mdt-builtin-pty-{}-{}",
            std::process::id(),
            &uuid::Uuid::new_v4().simple().to_string()[..10]
        );
        let temp_dir = std::env::temp_dir().join(&uniq);
        let bin_dir = temp_dir.join("bin");
        let creds_dir = temp_dir.join("creds");
        let ws_dir = temp_dir.join("ws");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&creds_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        // Copy ONLY the daemon binary as `ae-daemon` into an isolated empty bin dir so no
        // standalone `metrodeck-pty` binary exists next to it.
        let src_bin = Path::new(env!("CARGO_BIN_EXE_metrodeck-daemon"));
        let daemon_bin = bin_dir.join("ae-daemon");
        std::fs::copy(src_bin, &daemon_bin).expect("copy metrodeck-daemon binary");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let pty_sock = temp_dir.join("pty.sock");
        let db_path = temp_dir.join("test.db");

        Self {
            temp_dir,
            pty_sock,
            daemon_bin,
            db_path,
            creds_dir,
            ws_dir,
            port,
            child: None,
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    async fn start(&mut self, http: &reqwest::Client) {
        let mut cmd = Command::new(&self.daemon_bin);
        cmd.env_clear();
        // Minimal safe PATH (standard Unix utilities, never Cargo target/debug)
        cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
        cmd.env("SHELL", "/bin/sh");
        if let Ok(home) = std::env::var("HOME") {
            cmd.env("HOME", home);
        }
        cmd.env("METRODECK_PTY_SOCKET", &self.pty_sock);
        cmd.env("METRODECK_TERMINAL_BACKEND", "auto");
        cmd.env("METRODECK_PTY_AUTO_MIGRATE", "0");
        cmd.args([
            "--bind",
            &format!("127.0.0.1:{}", self.port),
            "--db",
            &self.db_path.to_string_lossy(),
            "--credentials-dir",
            &self.creds_dir.to_string_lossy(),
            "--workspaces-dir",
            &self.ws_dir.to_string_lossy(),
            "--auth-mode",
            "disabled",
        ]);
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.temp_dir.join("daemon.log"))
            .unwrap();
        let log_file_err = log_file.try_clone().unwrap();
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_file_err));

        let child = cmd.spawn().expect("spawn isolated ae-daemon");
        self.child = Some(child);

        let health_url = format!("{}/healthz", self.base_url());
        for _ in 0..100 {
            if let Some(c) = self.child.as_mut() {
                if let Ok(Some(st)) = c.try_wait() {
                    let logs = std::fs::read_to_string(self.temp_dir.join("daemon.log"))
                        .unwrap_or_default();
                    panic!("isolated ae-daemon exited early: {st}\n--- daemon.log ---\n{logs}");
                }
            }
            if let Ok(resp) = http.get(&health_url).send().await {
                if resp.status().is_success() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        let logs =
            std::fs::read_to_string(self.temp_dir.join("daemon.log")).unwrap_or_default();
        panic!("timed out waiting for isolated ae-daemon /healthz\n--- daemon.log ---\n{logs}");
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            unsafe {
                libc::kill(c.id() as libc::pid_t, libc::SIGTERM);
            }
            for _ in 0..40 {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for IsolatedDaemonEnv {
    fn drop(&mut self) {
        self.stop();
        // Best-effort clean shutdown of the detached test sidecar.
        if self.pty_sock.exists() {
            let sock = self.pty_sock.clone();
            let _ = std::thread::spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(async move {
                        let ep = metrodeck_pty::client::Endpoint::from_socket_path(&sock);
                        if let Ok(mut c) = metrodeck_pty::PtyClient::connect(&ep).await {
                            let _ = c.shutdown().await;
                        }
                    });
                }
            })
            .join();
        }
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

#[tokio::test]
async fn builtin_daemon_pty_server_hosts_agents_and_regular_terminals_across_restart() {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();

    let mut env = IsolatedDaemonEnv::new();
    env.start(&http).await;
    let base = env.base_url();

    // 1. Verify built-in `--pty-server` mode is active even with ZERO standalone metrodeck-pty binary!
    let status1: Value = http
        .get(format!("{base}/api/v1/system/terminal/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status1["ok"], true);
    assert_eq!(status1["backend"]["pty_preferred"], true);
    assert_eq!(status1["backend"]["sidecar_running"], false);
    let bin_cmd = status1["backend"]["binary_path"].as_str().unwrap_or("");
    assert!(
        bin_cmd.ends_with("--pty-server"),
        "expected built-in `--pty-server` launch command, got: {bin_cmd}"
    );

    // 2. Spawn an agent shell and ensure its persistent PTY session -> auto-spawns `ae-daemon --pty-server`.
    let agent_resp: Value = http
        .post(format!("{base}/api/v1/agents"))
        .json(&json!({
            "name": "builtin-pty-agent",
            "runtime": { "custom": "sh" },
            "role": "worker",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_id = agent_resp["agent"]["entity_id"].as_str().unwrap().to_string();

    let ensure_resp: Value = http
        .post(format!("{base}/api/v1/agents/{agent_id}/tmux/ensure"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ensure_resp["ok"], true);

    // 3. Create a regular local shell terminal via `/api/v1/terminals` -> also hosted in `metrodeck-pty`!
    let term_resp: Value = http
        .post(format!("{base}/api/v1/terminals"))
        .json(&json!({
            "host_id": "local-workspace",
            "label": "builtin-regular-shell",
            "cwd": env.ws_dir.to_string_lossy(),
            "cols": 100,
            "rows": 30,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let term_id = term_resp["terminal"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("create terminal failed: {term_resp}"))
        .to_string();

    let status2: Value = http
        .get(format!("{base}/api/v1/system/terminal/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status2["backend"]["sidecar_running"], true);
    assert_eq!(
        status2["backend"]["pty_session_count"], 2,
        "expected both agent + regular terminal in metrodeck-pty: {status2}"
    );
    let sidecar_pid = status2["backend"]["sidecar_pid"].as_u64().unwrap();

    // 4. Write state into the agent shell before restarting the daemon.
    let send1: Value = http
        .post(format!("{base}/api/v1/agents/{agent_id}/tmux/send"))
        .json(&json!({
            "keys": "export MDT_BUILTIN=ALIVE_777; echo PRE_$MDT_BUILTIN",
            "enter": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(send1["ok"], true);

    let mut saw_pre = false;
    for _ in 0..40 {
        let cap: Value = http
            .get(format!("{base}/api/v1/agents/{agent_id}/tmux/capture"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if cap["content"]
            .as_str()
            .unwrap_or("")
            .contains("PRE_ALIVE_777")
        {
            saw_pre = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    assert!(saw_pre, "did not observe PRE_ALIVE_777 before restart");

    // 5. Full `ae-daemon` kill & restart!
    env.stop();
    env.start(&http).await;

    // Verify exact same sidecar PID & both sessions still alive!
    let status3: Value = http
        .get(format!("{base}/api/v1/system/terminal/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status3["backend"]["sidecar_running"], true);
    assert_eq!(
        status3["backend"]["sidecar_pid"].as_u64(),
        Some(sidecar_pid),
        "built-in --pty-server PID must survive daemon restart"
    );
    assert_eq!(status3["backend"]["pty_session_count"], 2);

    // Verify regular terminal was restored on daemon startup!
    let terms_list: Value = http
        .get(format!("{base}/api/v1/terminals"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let restored_ids: Vec<&str> = terms_list["terminals"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(
        restored_ids.contains(&term_id.as_str()),
        "persisted regular terminal must restore after daemon restart: {restored_ids:?}"
    );

    // Verify agent shell process & env var survived intact!
    let send2: Value = http
        .post(format!("{base}/api/v1/agents/{agent_id}/tmux/send"))
        .json(&json!({
            "keys": "echo POST_$MDT_BUILTIN",
            "enter": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(send2["ok"], true);

    let mut saw_post = false;
    for _ in 0..40 {
        let cap: Value = http
            .get(format!("{base}/api/v1/agents/{agent_id}/tmux/capture"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if cap["content"]
            .as_str()
            .unwrap_or("")
            .contains("POST_ALIVE_777")
        {
            saw_post = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    assert!(saw_post, "shell env MDT_BUILTIN did not survive daemon restart");

    // 6. Clean up both sessions via HTTP DELETE and verify 0 sessions remain in sidecar.
    http.delete(format!("{base}/api/v1/terminals/{term_id}"))
        .send()
        .await
        .unwrap();
    http.delete(format!("{base}/api/v1/agents/{agent_id}"))
        .send()
        .await
        .unwrap();

    let mut cleaned = false;
    for _ in 0..30 {
        let status4: Value = http
            .get(format!("{base}/api/v1/system/terminal/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if status4["backend"]["pty_session_count"] == 0 {
            cleaned = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(cleaned, "expected 0 PTY sessions after deleting agent & terminal");
}

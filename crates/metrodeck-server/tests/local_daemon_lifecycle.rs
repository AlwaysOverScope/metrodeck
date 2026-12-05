//! End-to-end local daemon lifecycle tests (`metrodeck-daemon` binary).
//!
//! Guards against regressions in local daemon boot, `/health` JSON contract,
//! clean restart on the same SQLite DB + WAL + port, and fast non-zero exit
//! when the requested port is already occupied.

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

async fn wait_health(client: &reqwest::Client, port: u16) -> serde_json::Value {
    let url = format!("http://127.0.0.1:{port}/health");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    if json.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        return json;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    panic!("metrodeck-daemon failed to become healthy on 127.0.0.1:{port}");
}

#[tokio::test]
async fn local_daemon_boots_serves_health_restarts_cleanly_and_fails_fast_on_port_conflict() {
    let bin = env!("CARGO_BIN_EXE_metrodeck-daemon");
    let tmp = std::env::temp_dir().join(format!(
        "mdt-local-daemon-lifecycle-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let db_path = tmp.join("metrodeck.db");
    let creds_dir = tmp.join("credentials");
    let ws_dir = tmp.join("workspaces");
    let port = free_loopback_port();
    let bind = format!("127.0.0.1:{port}");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();

    // 1. First boot on fresh DB
    {
        let child = Command::new(bin)
            .args([
                "--bind",
                &bind,
                "--db",
                db_path.to_str().unwrap(),
                "--credentials-dir",
                creds_dir.to_str().unwrap(),
                "--workspaces-dir",
                ws_dir.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn metrodeck-daemon");
        let _guard = ChildGuard(child);

        let health = wait_health(&client, port).await;
        assert_eq!(health.get("service").and_then(|v| v.as_str()), Some("metrodeck"));
        assert_eq!(health.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert!(
            health.get("version").and_then(|v| v.as_str()).is_some(),
            "health must report version string"
        );

        let profile_resp = client
            .get(format!("http://127.0.0.1:{port}/api/v1/account/profile"))
            .send()
            .await
            .expect("fetch account profile");
        assert!(profile_resp.status().is_success());

        // 2. While first daemon holds the port, a second daemon on the same port MUST fail fast non-zero
        let start = Instant::now();
        let conflict = Command::new(bin)
            .args([
                "--bind",
                &bind,
                "--db",
                tmp.join("conflict.db").to_str().unwrap(),
                "--credentials-dir",
                creds_dir.to_str().unwrap(),
                "--workspaces-dir",
                ws_dir.to_str().unwrap(),
            ])
            .output()
            .expect("run conflicting metrodeck-daemon");
        assert!(
            !conflict.status.success(),
            "second daemon on occupied port must exit non-zero"
        );
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "port conflict must fail fast, took {:?}",
            start.elapsed()
        );
    }

    // 3. After clean stop, restarting on the SAME SQLite DB + port must succeed without WAL lock issues
    tokio::time::sleep(Duration::from_millis(200)).await;
    {
        let child = Command::new(bin)
            .args([
                "--bind",
                &bind,
                "--db",
                db_path.to_str().unwrap(),
                "--credentials-dir",
                creds_dir.to_str().unwrap(),
                "--workspaces-dir",
                ws_dir.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("respawn metrodeck-daemon on same db and port");
        let _guard = ChildGuard(child);

        let health = wait_health(&client, port).await;
        assert_eq!(health.get("ok").and_then(|v| v.as_bool()), Some(true));
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

//! Phase 0 spike: checks CloudKit Web Services against the real service before we build on it.
//!
//! Needs a container and an API token from the CloudKit Console (development environment).
//!
//! ```text
//! MD_CK_CONTAINER=iCloud.dev.metrodeck.app \
//! MD_CK_API_TOKEN=<from CloudKit Console> \
//! MD_CK_BROKER=https://<auth broker>          # optional; without it, paste the token by hand
//! cargo run -p metrodeck-cloudkit --example cloudkit_spike            # full run
//! cargo run -p metrodeck-cloudkit --example cloudkit_spike -- --check # session still alive?
//! ```
//!
//! The session token is kept in `MD_CK_TOKEN_FILE` (default
//! `~/.local/share/metrodeck-spike/ck-web-auth-token`, mode 0600) so `--check` can test the
//! documented 2-week "Keep me signed in" lifetime later. Only the development environment is
//! used; it auto-creates the spike's record types.

use std::io::BufRead;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Query;
use axum::routing::get;
use axum::Router;
use metrodeck_cloudkit::{
    CloudKitClient, CloudKitConfig, CloudKitError, Environment, FileTokenStore, OperationType, Record,
    RecordOperation, RecordResult,
};
use serde_json::{json, Value};

const ZONE: &str = "MetroDeckSpike";

#[tokio::main]
async fn main() {
    let check_only = std::env::args().any(|a| a == "--check");
    let container = env_or_exit("MD_CK_CONTAINER");
    let api_token = env_or_exit("MD_CK_API_TOKEN");
    let token_file = std::env::var("MD_CK_TOKEN_FILE").unwrap_or_else(|_| {
        format!("{}/.local/share/metrodeck-spike/ck-web-auth-token", std::env::var("HOME").unwrap_or_default())
    });
    let store = Arc::new(FileTokenStore::new(&token_file));
    let ck = CloudKitClient::new(CloudKitConfig::new(&container, Environment::Development, &api_token), store);

    let mut report: Vec<(String, Result<String, String>)> = Vec::new();

    // 1. Session (sign in if needed)
    let user = match ck.current_user().await {
        Ok(u) => {
            report.push(("Stored session still valid".into(), Ok(age_of(&token_file))));
            u
        }
        Err(CloudKitError::AuthRequired { redirect_url }) => {
            if check_only {
                report.push(("Stored session still valid".into(), Err(format!("expired ({})", age_of(&token_file)))));
                print_report(&report);
                std::process::exit(1);
            }
            let Some(apple_url) = redirect_url else {
                fail("421 without redirectURL: the documented sign-in flow has changed");
            };
            report.push(("421 AUTHENTICATION_REQUIRED carries redirectURL".into(), Ok(host_of(&apple_url))));
            let token = sign_in(&apple_url).await;
            ck.set_web_auth_token(&token).expect("save token");
            match ck.current_user().await {
                Ok(u) => u,
                Err(e) => fail(&format!("token from sign-in rejected: {e}")),
            }
        }
        Err(e) => fail(&format!("users/current failed: {e}")),
    };
    report.push((
        "Private user identity".into(),
        Ok(user.get("userRecordName").and_then(Value::as_str).unwrap_or("?").to_string()),
    ));

    // 2. Rotation: where does the new token come from, and does it keep working?
    let (headers, source) = ck.last_response_diagnostics();
    report.push((
        "Rotated token returned".into(),
        source.clone().ok_or_else(|| format!("not found; response headers were: {}", headers.join(", "))),
    ));
    for i in 0..3 {
        if let Err(e) = ck.current_user().await {
            report.push(("Session survives repeated rotation".into(), Err(format!("call {}: {e}", i + 2))));
            print_report(&report);
            std::process::exit(1);
        }
    }
    report.push(("Session survives repeated rotation".into(), Ok(format!("{} rotations", ck.rotations_seen()))));
    if check_only {
        print_report(&report);
        return;
    }

    // 3. Private database: zone, records, change tracking
    report.push(("Create private zone".into(), ck.ensure_zone(ZONE).await.map(|_| ZONE.into()).map_err(|e| e.to_string())));
    // Uses the real schema's VaultEnvelope type (see schema/README.md); it must exist in the
    // Development schema: the web API never creates record types on the fly.
    let note = |text: &str| RecordOperation {
        operation_type: OperationType::ForceUpdate,
        record: Record::new("VaultEnvelope", "spike-envelope")
            .with_field("envelope", json!(text))
            .with_field("deleted", json!(0)),
    };
    report.push(("Write record".into(), first_ok(ck.modify_records(ZONE, &[note("spike ciphertext v1")]).await)));
    let changes = ck.record_changes(ZONE, None).await;
    let sync_token = changes.as_ref().ok().and_then(|c| c.sync_token.clone());
    report.push((
        "Fetch zone changes (full)".into(),
        changes.map(|c| format!("{} records, syncToken {}", c.records.len(), if c.sync_token.is_some() { "yes" } else { "no" })).map_err(|e| e.to_string()),
    ));
    report.push(("Update record".into(), first_ok(ck.modify_records(ZONE, &[note("spike ciphertext v2")]).await)));
    report.push((
        "Fetch zone changes (incremental)".into(),
        ck.record_changes(ZONE, sync_token.as_deref())
            .await
            .map_err(|e| e.to_string())
            .and_then(|c| match c.records.len() {
                1 => Ok("only the changed record".into()),
                n => Err(format!("{n} records")),
            }),
    ));

    // 4. Assets: 2 MiB round trip
    let blob: Vec<u8> = (0..2 * 1024 * 1024u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let digest = sha256(&blob);
    let asset_check = async {
        let value = ck.upload_asset(ZONE, "SyncBundle", "spike-bundle", "bundle", blob.clone()).await?;
        let rec = Record::new("SyncBundle", "spike-bundle")
            .with_field("bundle", value)
            .with_field("formatVersion", json!(1))
            .with_field("deviceId", json!("spike"));
        let written = ck.modify_records(ZONE, &[RecordOperation { operation_type: OperationType::ForceUpdate, record: rec }]).await?;
        if let Some(RecordResult::Err { server_error_code, reason, .. }) = written.first() {
            return Err(CloudKitError::Server { status: 200, code: server_error_code.clone(), reason: reason.clone() });
        }
        let found = ck.lookup_records(ZONE, &["spike-bundle"]).await?;
        let RecordResult::Ok(r) = &found[0] else {
            return Err(CloudKitError::InvalidResponse(format!("{:?}", found[0])));
        };
        let bytes = ck.download_asset(r.field("bundle").unwrap_or(&Value::Null), "spike.bin").await?;
        Ok::<_, CloudKitError>(bytes)
    };
    report.push((
        "2 MiB asset upload + download".into(),
        match asset_check.await {
            Ok(b) if sha256(&b) == digest => Ok("byte-identical".into()),
            Ok(b) => Err(format!("content differs ({} bytes back)", b.len())),
            Err(e) => Err(e.to_string()),
        },
    ));

    print_report(&report);
    println!(
        "\nSession kept at {token_file}.\nRun again with --check in 2 weeks to test the 'Keep me signed in' lifetime."
    );
}

/// Real flow: broker /v1/oauth/icloud/start -> Apple sign-in -> broker callback -> this listener.
/// Without MD_CK_BROKER, falls back to pasting the token from the callback URL.
async fn sign_in(apple_url: &str) -> String {
    let Ok(broker) = std::env::var("MD_CK_BROKER") else {
        println!("Open this URL, sign in with your Apple ID, then paste the ckWebAuthToken value from the page you land on:\n\n{apple_url}\n");
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).expect("stdin");
        return line.trim().to_string();
    };
    let state = format!("spike-{}", std::process::id());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let redirect_to = format!("http://127.0.0.1:{port}/api/v1/account/oauth/callback");
    let (tx, rx) = tokio::sync::oneshot::channel::<(String, String)>();
    let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
    let app = Router::new().route(
        "/api/v1/account/oauth/callback",
        get(move |Query(q): Query<std::collections::HashMap<String, String>>| {
            let tx = tx.clone();
            async move {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send((q.get("ckWebAuthToken").cloned().unwrap_or_default(), q.get("state").cloned().unwrap_or_default()));
                }
                "Signed in. You can close this tab and return to the terminal."
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let start = format!(
        "{}/v1/oauth/icloud/start?redirect_to={}&state={}&auth_url={}",
        broker.trim_end_matches('/'),
        enc(&redirect_to),
        enc(&state),
        enc(apple_url)
    );
    println!("Opening your browser for Apple ID sign-in (tick 'Keep me signed in')...\n{start}\n");
    open_browser(&start);
    match tokio::time::timeout(Duration::from_secs(600), rx).await {
        Ok(Ok((token, got_state))) if got_state == state && !token.is_empty() => token,
        Ok(Ok((_, got_state))) => fail(&format!("callback state mismatch ({got_state})")),
        _ => fail("timed out waiting for the sign-in callback"),
    }
}

fn open_browser(url: &str) {
    let _ = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).status()
    } else if cfg!(target_os = "windows") {
        std::process::Command::new("cmd").args(["/C", "start", "", url]).status()
    } else {
        std::process::Command::new("xdg-open").arg(url).status()
    };
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn first_ok(r: Result<Vec<RecordResult>, CloudKitError>) -> Result<String, String> {
    match r {
        Ok(v) => match v.first() {
            Some(RecordResult::Ok(rec)) => Ok(format!("changeTag {}", rec.record_change_tag.clone().unwrap_or_default())),
            Some(RecordResult::Err { server_error_code, reason, .. }) => Err(format!("{server_error_code}: {reason}")),
            None => Err("no record returned".into()),
        },
        Err(e) => Err(e.to_string()),
    }
}

fn sha256(b: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, b).as_ref().to_vec()
}

fn host_of(url: &str) -> String {
    url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or("?").to_string()
}

fn age_of(path: &str) -> String {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|d| format!("token last rotated {:.1} days ago", d.as_secs_f64() / 86400.0))
        .unwrap_or_else(|| "no stored token".into())
}

fn print_report(report: &[(String, Result<String, String>)]) {
    println!("\nCloudKit Web Services spike");
    for (name, r) in report {
        match r {
            Ok(detail) => println!("  PASS  {name}: {detail}"),
            Err(detail) => println!("  FAIL  {name}: {detail}"),
        }
    }
}

fn env_or_exit(key: &str) -> String {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| fail(&format!("set {key}")))
}

fn fail(msg: &str) -> ! {
    eprintln!("spike: {msg}");
    std::process::exit(2)
}

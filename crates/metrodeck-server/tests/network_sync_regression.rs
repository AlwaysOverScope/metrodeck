//! Network, Sync, and Daemon-Responsiveness Regression Suite.
//!
//! Guards against the exact live-daemon stall & disconnect regressions observed under high
//! session counts and choppy LAN/Tailscale networks:
//! 1. `/healthz` stalling behind SQLite mutex / WAL checkpoint disk I/O.
//! 2. `recovery.rs` supervisor issuing O(N) `tmux-recovery.json` `fsync()`s per 20s tick.
//! 3. `tmux.rs` subagent JSONL scanner re-reading hundreds of unchanged files on every poll.
//! 4. `usage.rs` profile JSONL scanner re-reading multi-MB transcripts on every reconnect hydrate.
//! 5. SSE disconnects, burst concurrent `POST /api/v1/sync` idempotent replays, and `/healthz`
//!    probes degrading under load.
//! 6. `/api/v1/agents/{id}/tmux/ws` dropping idle connections due to missing WebSocket Ping frames.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::time::{Duration, Instant};

use chrono::Utc;
use metrodeck_protocol::{
    AgentRuntime, AgentSessionSpec, AiProviderKind, ClientCommand, CommandAction,
    CreateProjectRequest, EntityStatus, IntegrationAuthMethod, IntegrationStatus,
    ProviderIntegration, SessionExecutionTarget, SyncRequest, SyncResponse,
};
use metrodeck_server::recovery::{
    apply_session_state_to_manifest, load_manifest, manifest_disk_write_count,
    read_claude_last_permission_mode, update_manifest_if_dirty_async,
};
use metrodeck_server::tmux::{
    inspect_claude_subagent_jsonl, subagent_jsonl_disk_read_count, tmux_ws_ping_interval,
};
use metrodeck_server::usage::{build_usage_summary_live, usage_log_disk_read_count};
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct TempWorkspace {
    dir: PathBuf,
}

impl TempWorkspace {
    fn new(prefix: &str) -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("mdt-net-reg-{prefix}-{}", &id[..12]));
        std::fs::create_dir_all(&dir).expect("create temp workspace");
        Self { dir }
    }

    fn state(&self) -> AppState {
        let mut cfg = AppConfig::default();
        cfg.db_path = self.dir.join("test.db");
        cfg.credentials_dir = self.dir.join("credentials");
        cfg.workspaces_dir = self.dir.join("workspaces");
        cfg.enable_local_agent_exec = false;
        let store = Store::open(&cfg.db_path).expect("open temp sqlite store");
        AppState::new(cfg, store)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn spawn_http_server(state: AppState) -> (String, tokio::task::JoinHandle<()>) {
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn make_agent_spec(id: &str, runtime: AgentRuntime, conv_id: Option<&str>) -> AgentSessionSpec {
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
        conversation_id: conv_id.map(String::from),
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

/// Regression 1: `/healthz` must stay completely lock-free even when SQLite is stalled in a
/// long write / WAL checkpoint holding the single connection mutex.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn healthz_is_lock_free_under_held_sqlite_connection_lock() {
    let ws = TempWorkspace::new("healthz-lockfree");
    let state = ws.state();
    let ev1 = state
        .store
        .append_event("system.test", None, None, json!({"step": 1}))
        .unwrap();
    let ev2 = state
        .store
        .append_event("system.test", None, None, json!({"step": 2}))
        .unwrap();
    assert!(ev2.seq > ev1.seq);

    let (base_url, srv) = spawn_http_server(state.clone()).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    // Hold the SQLite connection mutex for 450ms on a dedicated OS thread to simulate a slow
    // ext4 journal / WAL checkpoint commit.
    let store_blocker = state.store.clone();
    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel::<()>();
    let blocker = std::thread::spawn(move || {
        store_blocker
            .with_connection_lock_for_test(|| {
                let _ = locked_tx.send(());
                std::thread::sleep(Duration::from_millis(450));
            })
            .unwrap();
    });
    locked_rx.await.expect("sqlite lock acquired");

    // While the SQLite mutex is held, fire 5 sequential /healthz probes over real TCP.
    // Every probe must complete immediately without waiting for the 450ms SQLite lock!
    let t0 = Instant::now();
    for _ in 0..5 {
        let resp = client
            .get(format!("{base_url}/healthz"))
            .send()
            .await
            .expect("healthz request");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: Value = resp.json().await.expect("healthz json");
        assert_eq!(body["ok"], json!(true));
        assert_eq!(body["latest_seq"], json!(ev2.seq));
    }
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(250),
        "5 lock-free /healthz probes took {elapsed:?} while SQLite lock was held (should be <250ms, not blocked for 450ms)"
    );

    blocker.join().expect("blocker thread");
    srv.abort();
}

/// Regression 2: Batching recovery manifest updates across N healthy sessions performs at most
/// 1 atomic disk write when changed and 0 disk writes on steady-state passes, and
/// `read_claude_last_permission_mode` caches results by `(len, mtime)`.
#[tokio::test]
async fn recovery_supervisor_batches_manifest_writes_and_skips_unchanged_fsyncs() {
    let ws = TempWorkspace::new("recovery-batch");
    let state = ws.state();
    let specs: Vec<AgentSessionSpec> = (0..40)
        .map(|i| {
            make_agent_spec(
                &format!("agent-batch-{i}"),
                AgentRuntime::Claude,
                Some(&format!("conv-{i:04}")),
            )
        })
        .collect();

    // Pass 1: 40 brand-new sessions batched into ONE single atomic disk write (not 40 fsyncs!).
    let writes_before = manifest_disk_write_count();
    let now = 1_800_000_000u64;
    let specs_p1 = specs.clone();
    let dirty1 = update_manifest_if_dirty_async(&state, move |m| {
        let mut changed = false;
        for s in &specs_p1 {
            changed |= apply_session_state_to_manifest(
                m,
                s,
                &format!("ae-{}", s.entity_id),
                Some("/tmp/repo"),
                s.conversation_id.as_deref(),
                Some("acceptEdits"),
                None,
                None,
                now,
            );
        }
        changed
    })
    .await;
    assert!(dirty1);
    assert_eq!(
        manifest_disk_write_count() - writes_before,
        1,
        "40 new sessions in one supervisor pass must perform exactly 1 manifest disk write"
    );
    assert_eq!(load_manifest(&state).entries.len(), 40);

    // Pass 2: 20 seconds later with identical metadata -> 0 disk writes / 0 fsyncs!
    let writes_before_p2 = manifest_disk_write_count();
    let specs_p2 = specs.clone();
    let dirty2 = update_manifest_if_dirty_async(&state, move |m| {
        let mut changed = false;
        for s in &specs_p2 {
            changed |= apply_session_state_to_manifest(
                m,
                s,
                &format!("ae-{}", s.entity_id),
                Some("/tmp/repo"),
                s.conversation_id.as_deref(),
                Some("acceptEdits"),
                None,
                None,
                now + 20,
            );
        }
        changed
    })
    .await;
    assert!(!dirty2, "steady-state pass must not mark manifest dirty");
    assert_eq!(
        manifest_disk_write_count() - writes_before_p2,
        0,
        "unchanged supervisor pass must perform 0 fsyncs"
    );

    // Pass 3: 1 of 40 sessions changes permissionMode -> exactly 1 disk write & persisted.
    let writes_before_p3 = manifest_disk_write_count();
    let specs_p3 = specs.clone();
    let dirty3 = update_manifest_if_dirty_async(&state, move |m| {
        let mut changed = false;
        for (idx, s) in specs_p3.iter().enumerate() {
            let pm = if idx == 17 {
                Some("bypassPermissions")
            } else {
                Some("acceptEdits")
            };
            changed |= apply_session_state_to_manifest(
                m,
                s,
                &format!("ae-{}", s.entity_id),
                Some("/tmp/repo"),
                s.conversation_id.as_deref(),
                pm,
                None,
                None,
                now + 40,
            );
        }
        changed
    })
    .await;
    assert!(dirty3);
    assert_eq!(manifest_disk_write_count() - writes_before_p3, 1);
    let saved = load_manifest(&state);
    let entry17 = saved
        .entries
        .iter()
        .find(|e| e.agent_id == "agent-batch-17")
        .unwrap();
    assert_eq!(entry17.permission_mode.as_deref(), Some("bypassPermissions"));
    assert!(entry17.skip_permissions);

    // Also verify `read_claude_last_permission_mode` updates cleanly when a transcript grows.
    let transcript = ws.dir.join("perm-cache-test.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"user\",\"permissionMode\":\"acceptEdits\"}\n",
    )
    .unwrap();
    assert_eq!(
        read_claude_last_permission_mode(&transcript).as_deref(),
        Some("acceptEdits")
    );
    assert_eq!(
        read_claude_last_permission_mode(&transcript).as_deref(),
        Some("acceptEdits")
    );
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(f, "{{\"type\":\"user\",\"permissionMode\":\"plan\"}}").unwrap();
    }
    assert_eq!(
        read_claude_last_permission_mode(&transcript).as_deref(),
        Some("plan")
    );
}

/// Regression 3: Scanning 250 Claude subagent JSONLs caches parsed facts by `(len, mtime)`,
/// yielding 0 disk reads on repeat polls and re-reading only the 1 file that actually grew.
#[test]
fn subagent_jsonl_scanner_caches_by_len_and_mtime_across_250_files() {
    let ws = TempWorkspace::new("subagent-cache");
    let sub_dir = ws.dir.join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();

    let mut paths = Vec::with_capacity(250);
    for i in 0..250 {
        let p = sub_dir.join(format!("agent-{i:04}.jsonl"));
        let line1 = format!(
            "{{\"type\":\"user\",\"agentName\":\"worker-{i}\",\"message\":{{\"content\":\"Inspect module {i}\"}}}}\n"
        );
        let line2 = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"stop_reason\":\"tool_use\",\"content\":[{{\"type\":\"text\",\"text\":\"Working on {i}\"}}]}}}}\n"
        );
        std::fs::write(&p, format!("{line1}{line2}")).unwrap();
        paths.push(p);
    }

    // Cold scan: reads all 250 files once.
    let r0 = subagent_jsonl_disk_read_count();
    for p in &paths {
        let info = inspect_claude_subagent_jsonl(p).expect("parsed subagent");
        assert_eq!(info.last_stop_reason.as_deref(), Some("tool_use"));
    }
    assert_eq!(
        subagent_jsonl_disk_read_count() - r0,
        250,
        "cold scan should read each of the 250 files once"
    );

    // Warm scan: 0 disk reads across all 250 unchanged files.
    let r1 = subagent_jsonl_disk_read_count();
    for p in &paths {
        let info = inspect_claude_subagent_jsonl(p).expect("cached subagent");
        assert_eq!(info.last_stop_reason.as_deref(), Some("tool_use"));
    }
    assert_eq!(
        subagent_jsonl_disk_read_count() - r1,
        0,
        "warm scan of 250 unchanged subagent JSONLs must perform 0 disk reads"
    );

    // Mutate exactly 1 file -> next full scan must read ONLY that 1 file.
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&paths[42])
            .unwrap();
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"message\":{{\"stop_reason\":\"end_turn\",\"content\":[{{\"type\":\"text\",\"text\":\"Finished 42\"}}]}}}}"
        )
        .unwrap();
    }
    let r2 = subagent_jsonl_disk_read_count();
    let mut updated_42 = None;
    for (idx, p) in paths.iter().enumerate() {
        let info = inspect_claude_subagent_jsonl(p).expect("rescanned subagent");
        if idx == 42 {
            updated_42 = Some(info);
        }
    }
    assert_eq!(
        subagent_jsonl_disk_read_count() - r2,
        1,
        "only the 1 modified subagent JSONL should be re-read"
    );
    let info42 = updated_42.unwrap();
    assert_eq!(info42.last_stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(info42.summary.as_deref(), Some("Finished 42"));
}

/// Regression 4: `build_usage_summary_live` streams profile JSONL files with `(len, mtime)`
/// caching on `spawn_blocking`, so reconnect hydrates perform 0 redundant file reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usage_summary_caches_profile_jsonls_and_detects_appends() {
    let ws = TempWorkspace::new("usage-cache");
    let state = ws.state();

    // Register a connected Anthropic integration (using API key billing so live OAuth HTTP probe
    // is skipped and the test stays 100% offline & deterministic).
    let intg_id = "int_anthropic_test".to_string();
    let now = Utc::now();
    state
        .store
        .upsert_provider_integration(ProviderIntegration {
            id: intg_id.clone(),
            provider: AiProviderKind::Anthropic,
            name: "Claude Test".into(),
            auth_method: IntegrationAuthMethod::ApiKey,
            status: IntegrationStatus::Connected,
            is_default: false,
            account_label: Some("test@example.com".into()),
            credential_hint: None,
            cli_binary: None,
            default_model: None,
            isolate_from_host_user: true,
            supported_runtimes: vec![AgentRuntime::Claude],
            last_verified_at: None,
            last_error: None,
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    let proj_dir = state
        .integrations
        .profile_dir(&intg_id)
        .join("claude")
        .join("projects")
        .join("demo-proj");
    let sub_dir = proj_dir.join("conv-1").join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();

    let ts = now.to_rfc3339();
    let main_log = proj_dir.join("conv-1.jsonl");
    let sub_log = sub_dir.join("agent-sub1.jsonl");
    std::fs::write(
        &main_log,
        format!(
            "{{\"timestamp\":\"{ts}\",\"requestId\":\"req-1\",\"message\":{{\"model\":\"claude-sonnet-4-5\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":250,\"cache_read_input_tokens\":500,\"cache_creation_input_tokens\":0}}}}}}\n\
             {{\"timestamp\":\"{ts}\",\"requestId\":\"req-1\",\"message\":{{\"model\":\"claude-sonnet-4-5\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":250,\"cache_read_input_tokens\":500,\"cache_creation_input_tokens\":0}}}}}}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        &sub_log,
        format!(
            "{{\"timestamp\":\"{ts}\",\"requestId\":\"req-2\",\"message\":{{\"model\":\"claude-sonnet-4-5\",\"usage\":{{\"input_tokens\":400,\"output_tokens\":100,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}}}}}\n"
        ),
    )
    .unwrap();

    // Cold call: reads both JSONL files once and deduplicates `req-1`.
    let r0 = usage_log_disk_read_count();
    let sum1 = build_usage_summary_live(&state, false).await.unwrap();
    assert_eq!(usage_log_disk_read_count() - r0, 2);
    let api1 = sum1
        .api_integrations
        .iter()
        .find(|i| i.integration_id == intg_id)
        .expect("anthropic api summary");
    assert_eq!(api1.input_tokens, 1400);
    assert_eq!(api1.output_tokens, 350);

    // Warm call (simulating SSE reconnect hydrate): 0 disk reads, identical totals!
    let r1 = usage_log_disk_read_count();
    let sum2 = build_usage_summary_live(&state, false).await.unwrap();
    assert_eq!(
        usage_log_disk_read_count() - r1,
        0,
        "repeat usage summary call must reuse cached JSONL scans with 0 file reads"
    );
    let api2 = sum2
        .api_integrations
        .iter()
        .find(|i| i.integration_id == intg_id)
        .unwrap();
    assert_eq!(api2.input_tokens, 1400);
    assert_eq!(api2.output_tokens, 350);

    // Append a third turn to main_log -> only 1 file re-read, totals advance cleanly!
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&main_log)
            .unwrap();
        writeln!(
            f,
            "{{\"timestamp\":\"{ts}\",\"requestId\":\"req-3\",\"message\":{{\"model\":\"claude-sonnet-4-5\",\"usage\":{{\"input_tokens\":600,\"output_tokens\":150,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}}}}}"
        )
        .unwrap();
    }
    let r2 = usage_log_disk_read_count();
    let sum3 = build_usage_summary_live(&state, false).await.unwrap();
    assert_eq!(
        usage_log_disk_read_count() - r2,
        1,
        "only the 1 appended JSONL file should be re-read"
    );
    let api3 = sum3
        .api_integrations
        .iter()
        .find(|i| i.integration_id == intg_id)
        .unwrap();
    assert_eq!(api3.input_tokens, 2000);
    assert_eq!(api3.output_tokens, 500);
}

/// Regression 5: End-to-end network sync stress test over real TCP —
/// SSE connect -> live event -> forced SSE drop -> concurrent burst of `POST /api/v1/sync`
/// commands with duplicate `command_id` retries (mid-flight ACK drop simulation) + concurrent
/// `GET /api/v1/usage/summary` + 20 concurrent `GET /healthz` probes -> SSE resume with
/// `after_seq` verifying zero dropped events and zero duplicate side effects.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_sync_sse_reconnect_idempotency_and_concurrent_healthz_storm() {
    let ws = TempWorkspace::new("sse-sync-storm");
    let state = ws.state();
    let (base_url, srv) = spawn_http_server(state.clone()).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Open initial SSE stream and receive an initial live event.
    let mut sse_resp = client
        .get(format!("{base_url}/api/v1/events/stream?after_seq=0"))
        .send()
        .await
        .expect("open sse");
    assert_eq!(sse_resp.status(), reqwest::StatusCode::OK);

    let ev_live = state
        .store
        .append_event("system.ping", None, None, json!({"phase": "connected"}))
        .unwrap();

    let mut sse_buf = String::new();
    let mut saw_live = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse_resp.chunk()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("\"phase\":\"connected\"") {
                saw_live = true;
                break;
            }
        }
    }
    assert!(saw_live, "expected initial live SSE event, got: {sse_buf}");

    // 2. Simulate sudden network drop by dropping the SSE client mid-session.
    drop(sse_resp);
    let cursor_before_drop = ev_live.seq;

    // 3. While SSE is dropped, blast concurrent /api/v1/sync commands (including duplicate
    //    command_ids simulating mid-flight ACK drops), /api/v1/usage/summary, and /healthz probes.
    let mut sync_handles = Vec::new();
    for i in 0..8 {
        let c = client.clone();
        let url = format!("{base_url}/api/v1/sync");
        // Intentionally reuse the same command_id for pairs (0&1, 2&3, 4&5, 6&7) to prove
        // concurrent + sequential idempotent replay never double-creates projects!
        let logical_idx = i / 2;
        let cmd_id = format!("cmd-net-reg-{logical_idx}");
        let proj_name = format!("NetRegProject-{logical_idx}");
        sync_handles.push(tokio::spawn(async move {
            let req = SyncRequest {
                client_id: "net-reg-client".into(),
                after_seq: cursor_before_drop,
                limit: 100,
                commands: vec![ClientCommand {
                    command_id: cmd_id,
                    client_id: "net-reg-client".into(),
                    queued_at: Utc::now(),
                    action: CommandAction::CreateProject(CreateProjectRequest {
                        name: proj_name,
                        description: "network regression test".into(),
                        category: String::new(),
                        workspace_seed: None,
                        default_host_id: None,
                        allowed_capabilities: vec![],
                        resources: vec![],
                        metadata: Default::default(),
                        git: None,
                    }),
                }],
            };
            let resp = c.post(url).json(&req).send().await.expect("post sync");
            assert_eq!(resp.status(), reqwest::StatusCode::OK);
            resp.json::<SyncResponse>().await.expect("sync json")
        }));
    }

    let mut aux_handles = Vec::new();
    for _ in 0..20 {
        let c = client.clone();
        let url = format!("{base_url}/healthz");
        aux_handles.push(tokio::spawn(async move {
            let t0 = Instant::now();
            let resp = c.get(url).send().await.expect("healthz during storm");
            assert_eq!(resp.status(), reqwest::StatusCode::OK);
            t0.elapsed()
        }));
    }
    for _ in 0..4 {
        let c = client.clone();
        let url = format!("{base_url}/api/v1/usage/summary");
        aux_handles.push(tokio::spawn(async move {
            let t0 = Instant::now();
            let resp = c.get(url).send().await.expect("usage during storm");
            assert_eq!(resp.status(), reqwest::StatusCode::OK);
            t0.elapsed()
        }));
    }

    for h in sync_handles {
        let sync_res = h.await.unwrap();
        assert_eq!(sync_res.acks.len(), 1);
        assert!(sync_res.acks[0].ok, "sync ack failed: {:?}", sync_res.acks[0]);
    }
    for h in aux_handles {
        let dt = h.await.unwrap();
        assert!(
            dt < Duration::from_secs(2),
            "aux probe/usage stalled for {dt:?} during sync storm"
        );
    }

    // Exactly 4 unique projects must exist (8 sync requests = 4 logical IDs × 2 replays).
    let projects = state.store.list_projects().unwrap();
    assert_eq!(
        projects.len(),
        4,
        "idempotent replay under concurrent sync storm must create exactly 4 projects, got {}",
        projects.len()
    );

    // 4. Reconnect SSE from `cursor_before_drop` and verify strict monotonic catch-up of all
    //    missed events with zero gaps!
    let expected_latest = state.store.latest_seq().unwrap();
    assert!(expected_latest > cursor_before_drop);

    let catchup_resp = client
        .post(format!("{base_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "net-reg-client".into(),
            after_seq: cursor_before_drop,
            limit: 500,
            commands: vec![],
        })
        .send()
        .await
        .unwrap();
    let catchup: SyncResponse = catchup_resp.json().await.unwrap();
    assert_eq!(catchup.latest_seq, expected_latest);
    let seqs: Vec<i64> = catchup.events.iter().map(|e| e.seq).collect();
    assert!(!seqs.is_empty());
    assert_eq!(*seqs.last().unwrap(), expected_latest);
    for pair in seqs.windows(2) {
        assert!(pair[1] > pair[0], "non-monotonic seqs in catch-up: {seqs:?}");
    }

    // Reopen SSE with `after_seq=cursor_before_drop` and confirm backlog replay reaches `expected_latest`.
    let mut sse_reconnect = client
        .get(format!(
            "{base_url}/api/v1/events/stream?after_seq={cursor_before_drop}"
        ))
        .send()
        .await
        .expect("reconnect sse");
    assert_eq!(sse_reconnect.status(), reqwest::StatusCode::OK);
    let mut replay_buf = String::new();
    let target_needle = format!("\"seq\":{expected_latest}");
    let deadline2 = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline2 {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse_reconnect.chunk()).await
        {
            replay_buf.push_str(&String::from_utf8_lossy(&chunk));
            if replay_buf.contains(&target_needle) {
                break;
            }
        }
    }
    assert!(
        replay_buf.contains(&target_needle),
        "reconnected SSE did not replay up to seq {expected_latest}; got:\n{replay_buf}"
    );

    srv.abort();
}

/// Regression 6: `/api/v1/agents/{id}/tmux/ws` must emit periodic RFC 6455 WebSocket `Ping`
/// (opcode 0x09) keepalive frames over a real TCP connection so idle LAN/Tailscale sockets
/// don't silently drop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tmux_ws_emits_periodic_ping_keepalive_frames_over_real_tcp() {
    // Always verify default & env clamping of `tmux_ws_ping_interval`.
    unsafe {
        std::env::remove_var("AE_TMUX_WS_PING_MS");
    }
    assert_eq!(tmux_ws_ping_interval(), Duration::from_secs(15));

    if !StdCommand::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return;
    }

    let id = uuid::Uuid::new_v4().simple().to_string();
    let socket_name = format!("ae-ws-ping-{}", &id[..10]);
    struct TmuxGuard(String);
    impl Drop for TmuxGuard {
        fn drop(&mut self) {
            let _ = StdCommand::new("tmux")
                .args(["-L", &self.0, "kill-server"])
                .output();
            unsafe {
                std::env::remove_var("AE_TMUX_SOCKET");
                std::env::remove_var("AE_TMUX_WS_PING_MS");
            }
        }
    }
    unsafe {
        std::env::set_var("AE_TMUX_SOCKET", &socket_name);
        std::env::set_var("AE_TMUX_WS_PING_MS", "80");
    }
    let _guard = TmuxGuard(socket_name);
    assert_eq!(tmux_ws_ping_interval(), Duration::from_millis(80));

    let ws = TempWorkspace::new("tmux-ws-ping");
    let state = ws.state();
    let agent_id = "ws-ping-agent";
    state
        .store
        .upsert_agent_session(make_agent_spec(
            agent_id,
            AgentRuntime::Custom("sh".into()),
            None,
        ))
        .unwrap();

    let (base_url, srv) = spawn_http_server(state).await;
    let host_port = base_url.trim_start_matches("http://");

    // Raw RFC 6455 WebSocket upgrade over TCP so we can inspect control frame opcodes directly
    // (0x09 = Ping) without adding any extra test dependency.
    let mut tcp = TcpStream::connect(host_port).await.expect("tcp connect");
    let upgrade = format!(
        "GET /api/v1/agents/{agent_id}/tmux/ws?cols=80&rows=24 HTTP/1.1\r\n\
         Host: {host_port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    tcp.write_all(upgrade.as_bytes()).await.unwrap();

    // Read HTTP 101 response headers.
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
        tokio::time::timeout(Duration::from_secs(5), tcp.read_exact(&mut byte))
            .await
            .expect("ws handshake timeout")
            .expect("ws handshake read");
        raw.push(byte[0]);
    }
    let header_str = String::from_utf8_lossy(&raw);
    assert!(
        header_str.starts_with("HTTP/1.1 101"),
        "expected 101 Switching Protocols, got: {header_str}"
    );

    // Read WebSocket frames until we observe at least 2 Ping frames (opcode 0x09).
    let mut ping_count = 0usize;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && ping_count < 2 {
        let mut hdr = [0u8; 2];
        match tokio::time::timeout(Duration::from_millis(500), tcp.read_exact(&mut hdr)).await {
            Ok(Ok(_)) => {
                let opcode = hdr[0] & 0x0F;
                let masked = (hdr[1] & 0x80) != 0;
                let mut payload_len = (hdr[1] & 0x7F) as u64;
                if payload_len == 126 {
                    let mut ext = [0u8; 2];
                    tcp.read_exact(&mut ext).await.unwrap();
                    payload_len = u16::from_be_bytes(ext) as u64;
                } else if payload_len == 127 {
                    let mut ext = [0u8; 8];
                    tcp.read_exact(&mut ext).await.unwrap();
                    payload_len = u64::from_be_bytes(ext);
                }
                if masked {
                    let mut mask = [0u8; 4];
                    tcp.read_exact(&mut mask).await.unwrap();
                }
                let mut payload = vec![0u8; payload_len as usize];
                if payload_len > 0 {
                    tcp.read_exact(&mut payload).await.unwrap();
                }
                if opcode == 0x09 {
                    ping_count += 1;
                    // Reply with a valid masked RFC 6455 Pong (opcode 0x0A) like a real browser.
                    let mask = [0x12u8, 0x34, 0x56, 0x78];
                    let mut pong = vec![0x8Au8, 0x80 | (payload.len() as u8)];
                    pong.extend_from_slice(&mask);
                    for (idx, b) in payload.iter().enumerate() {
                        pong.push(b ^ mask[idx % 4]);
                    }
                    let _ = tcp.write_all(&pong).await;
                } else if opcode == 0x08 {
                    break;
                }
            }
            _ => break,
        }
    }

    assert!(
        ping_count >= 2,
        "expected at least 2 WebSocket Ping keepalive frames within 3s (AE_TMUX_WS_PING_MS=80), saw {ping_count}"
    );
    srv.abort();
}

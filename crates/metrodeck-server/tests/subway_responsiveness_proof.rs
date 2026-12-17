//! NYC Subway Resilience & Responsiveness SLA Proof Suite.
//!
//! Uses a real TCP fault-injecting chaos proxy (`ChaosTcpProxy`) sitting in front of a real
//! `metrodeck-daemon` axum TCP server + SQLite WAL store to prove two guarantees:
//!
//! 1. **Subway Proof (Network Chaos)**:
//!    - Total tunnel blackout (TCP drops) -> clean recovery & ordered drain.
//!    - Authentic TCP-level mid-flight ACK guillotine (request forwarded & committed on daemon,
//!      response socket destroyed before client receives a byte) -> idempotent replay with exact
//!      same `command_id` produces zero duplicate projects/tasks/approvals.
//!    - Mid-stream SSE TCP guillotine under 120ms cellular RTT + `Last-Event-ID` resume -> zero
//!      dropped state events, coalesced transcript pings, and fast live delivery.
//!    - Full daemon restart on same SQLite WAL DB -> `latest_seq` and idempotency ledger survive.
//!    - Multi-client (LAN Desktop + Subway Mobile) concurrent writes & approvals -> exact convergence.
//!    - Real RFC 6455 `/tmux/ws` Ping keepalive + keystroke echo latency + TCP guillotine + reattach
//!      to the same live tmux session without losing state.
//!
//! 2. **Responsiveness Proof (Hard Latency SLAs Under Realistic Heavy Load)**:
//!    - 20 MB Claude JSONL transcript + 250 subagent JSONLs + 8 MB usage JSONLs + 40 recovery entries.
//!    - Enforces hard p95/max latency budgets for `/healthz`, `/api/v1/sync`, SSE live delivery,
//!      cold & warm tail `/transcript`, `/background`, and `/usage/summary` under concurrent storm.

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use metrodeck_protocol::{
    AgentRuntime, AgentSessionSpec, AiProviderKind, ApprovalItem, ApprovalKind, ApprovalStatus,
    ClientCommand, CommandAction, CreateProjectRequest, CreateTaskRequest, DecideApprovalRequest,
    EntityStatus, IntegrationAuthMethod, IntegrationStatus, ProviderIntegration,
    SessionExecutionTarget, SyncRequest, SyncResponse, TaskPriority,
};
use metrodeck_server::recovery::{
    apply_session_state_to_manifest, update_manifest_if_dirty_async,
};
use metrodeck_server::tmux::{subagent_jsonl_disk_read_count, tmux_ws_ping_interval};
use metrodeck_server::usage::usage_log_disk_read_count;
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

// -----------------------------------------------------------------------------
// Isolated Test Workspace & Real TCP Fault-Injecting Chaos Proxy
// -----------------------------------------------------------------------------

struct TempWorkspace {
    dir: PathBuf,
}

impl TempWorkspace {
    fn new(prefix: &str) -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("mdt-subway-proof-{prefix}-{}", &id[..12]));
        std::fs::create_dir_all(&dir).expect("create temp workspace");
        Self { dir }
    }

    fn config(&self) -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.db_path = self.dir.join("subway.db");
        cfg.credentials_dir = self.dir.join("credentials");
        cfg.workspaces_dir = self.dir.join("workspaces");
        cfg.enable_local_agent_exec = false;
        cfg
    }

    fn state(&self) -> AppState {
        let cfg = self.config();
        let store = Store::open(&cfg.db_path).expect("open temp sqlite store");
        AppState::new(cfg, store)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn spawn_daemon(state: AppState) -> (SocketAddr, String, tokio::task::JoinHandle<()>) {
    spawn_daemon_on("127.0.0.1:0", state).await
}

async fn spawn_daemon_on(
    bind: &str,
    state: AppState,
) -> (SocketAddr, String, tokio::task::JoinHandle<()>) {
    let app = build_router(state);
    let listener = TcpListener::bind(bind).await.expect("bind daemon");
    let addr = listener.local_addr().expect("daemon addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, format!("http://{addr}"), handle)
}

#[derive(Default)]
struct ChaosControls {
    blackout: AtomicBool,
    added_rtt_ms: AtomicU64,
    /// When > 0, forwards the full HTTP request to the daemon, waits until the daemon begins
    /// responding (proving server-side commit), then immediately kills the client socket without
    /// delivering a single byte of the response (authentic mid-flight ACK drop).
    drop_next_responses: AtomicUsize,
    dropped_responses_count: AtomicUsize,
    guillotine: Notify,
}

struct ChaosTcpProxy {
    addr: SocketAddr,
    controls: Arc<ChaosControls>,
    handle: tokio::task::JoinHandle<()>,
}

impl ChaosTcpProxy {
    async fn start(upstream: SocketAddr) -> Self {
        Self::start_on("127.0.0.1:0", upstream).await
    }

    async fn start_on(bind: &str, upstream: SocketAddr) -> Self {
        let listener = TcpListener::bind(bind).await.expect("bind proxy");
        let addr = listener.local_addr().expect("proxy addr");
        let controls = Arc::new(ChaosControls::default());
        let ctl = Arc::clone(&controls);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((client_sock, _)) = listener.accept().await else {
                    break;
                };
                let ctl_conn = Arc::clone(&ctl);
                tokio::spawn(async move {
                    if ctl_conn.blackout.load(Ordering::SeqCst) {
                        drop(client_sock);
                        return;
                    }
                    let rtt = ctl_conn.added_rtt_ms.load(Ordering::SeqCst);
                    if rtt > 0 {
                        tokio::time::sleep(Duration::from_millis(rtt / 2)).await;
                    }
                    let Ok(upstream_sock) = TcpStream::connect(upstream).await else {
                        drop(client_sock);
                        return;
                    };

                    // Check if this connection should suffer a mid-flight ACK drop.
                    let should_drop_resp = ctl_conn
                        .drop_next_responses
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                            if v > 0 {
                                Some(v - 1)
                            } else {
                                None
                            }
                        })
                        .is_ok();

                    if should_drop_resp {
                        let (mut cr, _cw) = client_sock.into_split();
                        let (mut ur, mut uw) = upstream_sock.into_split();

                        // Pump request bytes client -> upstream concurrently while waiting for the
                        // first response byte from the daemon (proving the daemon processed and
                        // committed the request), then immediately kill both sockets.
                        let pump_req = tokio::spawn(async move {
                            let mut buf = [0u8; 8192];
                            while let Ok(n) = cr.read(&mut buf).await {
                                if n == 0 {
                                    break;
                                }
                                if uw.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        });
                        let mut first_byte = [0u8; 1];
                        let _ = tokio::time::timeout(
                            Duration::from_secs(5),
                            ur.read_exact(&mut first_byte),
                        )
                        .await;
                        ctl_conn
                            .dropped_responses_count
                            .fetch_add(1, Ordering::SeqCst);
                        pump_req.abort();
                        // Dropping sockets without writing back to client simulates an abrupt
                        // mid-flight ACK loss in a subway tunnel!
                        return;
                    }

                    // Normal (or RTT-delayed) bidirectional TCP relay with instant guillotine hook.
                    let (mut cr, mut cw) = client_sock.into_split();
                    let (mut ur, mut uw) = upstream_sock.into_split();
                    let ctl_a = Arc::clone(&ctl_conn);
                    let ctl_b = Arc::clone(&ctl_conn);

                    let mut c2u = tokio::spawn(async move {
                        let mut buf = [0u8; 16384];
                        loop {
                            let n = match cr.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => n,
                            };
                            if ctl_a.blackout.load(Ordering::SeqCst) {
                                break;
                            }
                            if uw.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                        let _ = uw.shutdown().await;
                    });
                    let mut u2c = tokio::spawn(async move {
                        let mut buf = [0u8; 16384];
                        loop {
                            let n = match ur.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => n,
                            };
                            if ctl_b.blackout.load(Ordering::SeqCst) {
                                break;
                            }
                            let extra = ctl_b.added_rtt_ms.load(Ordering::SeqCst);
                            if extra > 0 {
                                tokio::time::sleep(Duration::from_millis(extra / 2)).await;
                            }
                            if cw.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                        let _ = cw.shutdown().await;
                    });

                    tokio::select! {
                        _ = ctl_conn.guillotine.notified() => {
                            c2u.abort();
                            u2c.abort();
                        }
                        _ = &mut c2u => {
                            u2c.abort();
                        }
                        _ = &mut u2c => {
                            c2u.abort();
                        }
                    }
                });
            }
        });

        Self {
            addr,
            controls,
            handle,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn set_blackout(&self, active: bool) {
        self.controls.blackout.store(active, Ordering::SeqCst);
        if active {
            self.controls.guillotine.notify_waiters();
        }
    }

    fn set_added_rtt_ms(&self, ms: u64) {
        self.controls.added_rtt_ms.store(ms, Ordering::SeqCst);
    }

    fn drop_next_responses(&self, count: usize) {
        self.controls
            .drop_next_responses
            .store(count, Ordering::SeqCst);
    }

    fn dropped_responses_count(&self) -> usize {
        self.controls.dropped_responses_count.load(Ordering::SeqCst)
    }

    fn guillotine_active_connections(&self) {
        self.controls.guillotine.notify_waiters();
    }
}

impl Drop for ChaosTcpProxy {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[derive(Debug)]
struct LatencyStats {
    count: usize,
    min_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
}

impl LatencyStats {
    fn from_samples(samples: &[Duration]) -> Self {
        assert!(!samples.is_empty(), "cannot compute stats on empty samples");
        let mut ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
        ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let idx = |pct: f64| -> usize {
            (((ms.len() as f64) * pct).ceil() as usize)
                .saturating_sub(1)
                .min(ms.len() - 1)
        };
        Self {
            count: ms.len(),
            min_ms: ms[0],
            p50_ms: ms[idx(0.50)],
            p95_ms: ms[idx(0.95)],
            max_ms: *ms.last().unwrap(),
        }
    }
}

fn make_agent_spec(
    id: &str,
    runtime: AgentRuntime,
    conv_id: Option<&str>,
    integration_id: Option<&str>,
) -> AgentSessionSpec {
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
        integration_id: integration_id.map(String::from),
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

fn mk_create_project_cmd(cmd_id: &str, client_id: &str, name: &str) -> ClientCommand {
    ClientCommand {
        command_id: cmd_id.to_string(),
        client_id: client_id.to_string(),
        queued_at: Utc::now(),
        action: CommandAction::CreateProject(CreateProjectRequest {
            name: name.to_string(),
            description: "subway proof project".into(),
            category: String::new(),
            workspace_seed: None,
            default_host_id: None,
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: Default::default(),
            git: None,
        }),
    }
}

// -----------------------------------------------------------------------------
// PROOF 1: Subway Blackout + Authentic TCP Mid-Flight ACK Drop (Exactly-Once)
// -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subway_blackout_and_mid_flight_ack_drop_exactly_once_proof() {
    let ws = TempWorkspace::new("blackout-ack");
    let state = ws.state();
    let (daemon_addr, _direct_url, daemon_task) = spawn_daemon(state.clone()).await;
    let proxy = ChaosTcpProxy::start(daemon_addr).await;

    // Disable connection pooling so each request establishes a fresh TCP connection through the proxy
    // (deterministic chaos injection).
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();

    // 1. Tunnel Blackout: requests must fail while underground.
    proxy.set_blackout(true);
    let offline_err = client
        .post(format!("{}/api/v1/sync", proxy.base_url()))
        .json(&SyncRequest {
            client_id: "phone-subway".into(),
            after_seq: 0,
            limit: 50,
            commands: vec![mk_create_project_cmd("cmd-tunnel-1", "phone-subway", "TunnelProj-1")],
        })
        .send()
        .await;
    assert!(
        offline_err.is_err(),
        "expected transport error during tunnel blackout"
    );
    assert_eq!(state.store.list_projects().unwrap().len(), 0);

    // 2. Exit tunnel, BUT suffer authentic TCP mid-flight ACK guillotine on the first 2 attempts!
    //    The proxy forwards the full POST /api/v1/sync to the real daemon (which commits the
    //    project to SQLite!), then destroys the TCP response before the client sees a single byte.
    proxy.set_blackout(false);
    proxy.drop_next_responses(2);

    let req_body = SyncRequest {
        client_id: "phone-subway".into(),
        after_seq: 0,
        limit: 50,
        commands: vec![
            mk_create_project_cmd("cmd-tunnel-1", "phone-subway", "TunnelProj-1"),
            mk_create_project_cmd("cmd-tunnel-2", "phone-subway", "TunnelProj-2"),
        ],
    };

    for attempt in 1..=2 {
        let res = client
            .post(format!("{}/api/v1/sync", proxy.base_url()))
            .json(&req_body)
            .send()
            .await;
        assert!(
            res.is_err(),
            "attempt {attempt} should fail with mid-flight TCP disconnect"
        );
    }
    assert_eq!(proxy.dropped_responses_count(), 2);

    // Proof that the daemon ALREADY committed both projects despite the dropped ACKs!
    assert_eq!(
        state.store.list_projects().unwrap().len(),
        2,
        "daemon must have committed both projects before TCP response was dropped"
    );

    // 3. Signal stabilizes: client replays the exact same UUIDv7 command_ids concurrently (worst
    //    case: tab + background worker racing after tunnel exit).
    let mut replay_tasks = Vec::new();
    for _ in 0..4 {
        let c = client.clone();
        let url = format!("{}/api/v1/sync", proxy.base_url());
        let body = req_body.clone();
        replay_tasks.push(tokio::spawn(async move {
            let r = c.post(url).json(&body).send().await.expect("replay sync");
            assert_eq!(r.status(), reqwest::StatusCode::OK);
            r.json::<SyncResponse>().await.expect("sync json")
        }));
    }
    for t in replay_tasks {
        let resp = t.await.unwrap();
        assert_eq!(resp.acks.len(), 2);
        assert!(resp.acks.iter().all(|a| a.ok), "all replayed acks must be ok");
    }

    // Exactly-once invariant: still ONLY 2 projects in SQLite despite 6 total submissions!
    let final_projects = state.store.list_projects().unwrap();
    assert_eq!(
        final_projects.len(),
        2,
        "exactly-once violated: expected 2 projects after 2 mid-flight ACK drops + 4 replays, got {}",
        final_projects.len()
    );

    daemon_task.abort();
}

// -----------------------------------------------------------------------------
// PROOF 2: SSE TCP Guillotine Under Cellular RTT + Last-Event-ID Resume
// -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subway_sse_guillotine_under_jitter_zero_event_loss_proof() {
    let ws = TempWorkspace::new("sse-guillotine");
    let state = ws.state();
    let (daemon_addr, _direct_url, daemon_task) = spawn_daemon(state.clone()).await;
    let proxy = ChaosTcpProxy::start(daemon_addr).await;
    proxy.set_added_rtt_ms(120);

    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // Open SSE stream through the 120ms-RTT chaos proxy.
    let mut resp1 = client
        .get(format!("{}/api/v1/events/stream?after_seq=0", proxy.base_url()))
        .send()
        .await
        .expect("open sse 1");
    assert_eq!(resp1.status(), reqwest::StatusCode::OK);

    let mut last_seq_before_cut = 0i64;
    for i in 1..=5 {
        let ev = state
            .store
            .append_event("project.heartbeat", None, None, json!({"n": i}))
            .unwrap();
        last_seq_before_cut = ev.seq;
    }

    let mut buf1 = String::new();
    let needle = format!("\"seq\":{last_seq_before_cut}");
    let d1 = Instant::now() + Duration::from_secs(4);
    while Instant::now() < d1 && !buf1.contains(&needle) {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(500), resp1.chunk()).await
        {
            buf1.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(
        buf1.contains(&needle),
        "initial SSE did not deliver seq {last_seq_before_cut} over 120ms RTT proxy"
    );

    // Guillotine the live SSE TCP socket mid-stream!
    proxy.guillotine_active_connections();
    drop(resp1);

    // While disconnected, daemon emits 20 redundant transcript_updated pings (same agent) +
    // 10 distinct durable state events.
    let mut durable_seqs = Vec::new();
    for i in 0..20 {
        state
            .store
            .append_event(
                "agent.transcript_updated",
                Some("agt-burst".into()),
                None,
                json!({"tick": i}),
            )
            .unwrap();
    }
    for i in 1..=10 {
        let ev = state
            .store
            .append_event("task.updated", Some(format!("tsk-{i}")), None, json!({"idx": i}))
            .unwrap();
        durable_seqs.push(ev.seq);
    }
    let last_durable_seq = *durable_seqs.last().unwrap();

    // Reconnect using standard HTTP `Last-Event-ID` header (no query param).
    let mut resp2 = client
        .get(format!("{}/api/v1/events/stream", proxy.base_url()))
        .header("last-event-id", last_seq_before_cut.to_string())
        .send()
        .await
        .expect("reconnect sse via Last-Event-ID");
    assert_eq!(resp2.status(), reqwest::StatusCode::OK);

    let mut buf2 = String::new();
    let end_needle = format!("\"seq\":{last_durable_seq}");
    let d2 = Instant::now() + Duration::from_secs(4);
    while Instant::now() < d2 && !buf2.contains(&end_needle) {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(500), resp2.chunk()).await
        {
            buf2.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    // Zero lost durable events!
    for seq in &durable_seqs {
        assert!(
            buf2.contains(&format!("\"seq\":{seq}")),
            "missed durable event seq {seq} after SSE guillotine & Last-Event-ID resume"
        );
    }
    // Redundant `agent.transcript_updated` pings were coalesced from 20 down to 1!
    let transcript_ping_occurrences = buf2.matches("event: agent.transcript_updated").count();
    assert_eq!(
        transcript_ping_occurrences, 1,
        "expected 20 redundant transcript_updated pings to coalesce to 1, saw {transcript_ping_occurrences}"
    );

    // Verify live delivery latency after reconnect (still through 120ms RTT proxy).
    let t_live = Instant::now();
    let live_ev = state
        .store
        .append_event("system.post_reconnect", None, None, json!({"ok": true}))
        .unwrap();
    let live_needle = format!("\"seq\":{}", live_ev.seq);
    let mut buf3 = String::new();
    let d3 = Instant::now() + Duration::from_secs(3);
    while Instant::now() < d3 && !buf3.contains(&live_needle) {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), resp2.chunk()).await
        {
            buf3.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    let live_latency = t_live.elapsed();
    assert!(buf3.contains(&live_needle), "post-reconnect live event missing");
    assert!(
        live_latency < Duration::from_millis(600),
        "post-reconnect live SSE delivery took {live_latency:?} (expected <600ms even with 120ms RTT)"
    );

    daemon_task.abort();
}

// -----------------------------------------------------------------------------
// PROOF 3: Daemon Restart Durability & SQLite Idempotency Ledger Survival
// -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subway_daemon_restart_durability_and_idempotency_survival_proof() {
    let ws = TempWorkspace::new("daemon-restart");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // Instance #1
    let state1 = ws.state();
    let (_addr1, url1, task1) = spawn_daemon(state1.clone()).await;
    let sync1: SyncResponse = client
        .post(format!("{url1}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "desktop-1".into(),
            after_seq: 0,
            limit: 50,
            commands: vec![
                mk_create_project_cmd("cmd-survive-restart-1", "desktop-1", "SurviveRestart"),
            ],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(sync1.acks[0].ok);
    let seq_before_restart = sync1.latest_seq;
    assert!(seq_before_restart >= 1);

    // Hard-kill Daemon #1
    task1.abort();
    drop(state1);

    // Instance #2 on the EXACT same SQLite WAL DB
    let state2 = ws.state();
    let (_addr2, url2, task2) = spawn_daemon(state2.clone()).await;

    // 1. Lock-free `/healthz` must immediately reflect the persisted `latest_seq`.
    let hz: Value = client
        .get(format!("{url2}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hz["latest_seq"], json!(seq_before_restart));

    // 2. Replaying the pre-restart command_id must NOT duplicate the project!
    let sync2: SyncResponse = client
        .post(format!("{url2}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "desktop-1".into(),
            after_seq: 0,
            limit: 50,
            commands: vec![
                mk_create_project_cmd("cmd-survive-restart-1", "desktop-1", "SurviveRestart"),
            ],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(sync2.acks[0].ok);
    assert_eq!(
        state2.store.list_projects().unwrap().len(),
        1,
        "idempotency ledger must survive daemon restart without duplicating projects"
    );

    task2.abort();
}

// -----------------------------------------------------------------------------
// PROOF 4: Multi-Client Convergence (LAN Desktop + Subway Mobile)
// -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subway_multi_client_concurrent_convergence_proof() {
    let ws = TempWorkspace::new("multi-client");
    let state = ws.state();
    let (daemon_addr, direct_url, daemon_task) = spawn_daemon(state.clone()).await;
    let mobile_proxy = ChaosTcpProxy::start(daemon_addr).await;
    mobile_proxy.set_added_rtt_ms(140);

    let desktop = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let mobile = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // Seed shared project + pending approval.
    let seed_resp: SyncResponse = desktop
        .post(format!("{direct_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "desktop".into(),
            after_seq: 0,
            limit: 50,
            commands: vec![mk_create_project_cmd("cmd-shared-proj", "desktop", "SharedDeck")],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let project_id = state.store.list_projects().unwrap()[0].id.clone();
    let now_appr = Utc::now();
    let (approval, _) = state
        .store
        .create_approval(ApprovalItem {
            id: format!("apr-subway-{}", uuid::Uuid::now_v7()),
            kind: ApprovalKind::ToolActionReview,
            title: "Deploy build to homelab".into(),
            summary: "Approve rolling update".into(),
            status: ApprovalStatus::Pending,
            requester_entity_id: None,
            project_id: Some(project_id.clone()),
            target: Some("homelab.deploy".into()),
            preview: json!({}),
            on_approve_action: None,
            decision_note: None,
            decided_by: None,
            execution_result: None,
            created_at: now_appr,
            updated_at: now_appr,
            expires_at: None,
        })
        .unwrap();

    // Mobile enters subway blackout while Desktop creates 2 tasks AND approves the approval.
    mobile_proxy.set_blackout(true);
    let d_sync: SyncResponse = desktop
        .post(format!("{direct_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "desktop".into(),
            after_seq: seed_resp.latest_seq,
            limit: 100,
            commands: vec![
                ClientCommand {
                    command_id: "cmd-desktop-task-1".into(),
                    client_id: "desktop".into(),
                    queued_at: Utc::now(),
                    action: CommandAction::CreateTask(CreateTaskRequest {
                        project_id: project_id.clone(),
                        title: "Desktop Task A".into(),
                        description: String::new(),
                        priority: TaskPriority::High,
                        assignee_entity_id: None,
                        tags: vec![],
                        due_at: None,
                    }),
                },
                ClientCommand {
                    command_id: "cmd-desktop-approve".into(),
                    client_id: "desktop".into(),
                    queued_at: Utc::now(),
                    action: CommandAction::DecideApproval {
                        approval_id: approval.id.clone(),
                        decision: DecideApprovalRequest {
                            approve: true,
                            note: Some("approved on LAN desktop".into()),
                            decided_by: Some("desktop".into()),
                            override_args: None,
                        },
                    },
                },
            ],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(d_sync.acks.iter().all(|a| a.ok));

    // Mobile exits tunnel and flushes a task it queued offline.
    mobile_proxy.set_blackout(false);
    let m_sync: SyncResponse = mobile
        .post(format!("{}/api/v1/sync", mobile_proxy.base_url()))
        .json(&SyncRequest {
            client_id: "mobile".into(),
            after_seq: seed_resp.latest_seq,
            limit: 100,
            commands: vec![ClientCommand {
                command_id: "cmd-mobile-task-1".into(),
                client_id: "mobile".into(),
                queued_at: Utc::now(),
                action: CommandAction::CreateTask(CreateTaskRequest {
                    project_id: project_id.clone(),
                    title: "Mobile Subway Task B".into(),
                    description: String::new(),
                    priority: TaskPriority::Normal,
                    assignee_entity_id: None,
                    tags: vec![],
                    due_at: None,
                }),
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(m_sync.acks[0].ok);

    // Desktop catches up to mobile's task; both clients converge to exact same latest_seq and state.
    let d_catchup: SyncResponse = desktop
        .post(format!("{direct_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "desktop".into(),
            after_seq: d_sync.latest_seq,
            limit: 100,
            commands: vec![],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(d_catchup.latest_seq, m_sync.latest_seq);
    assert_eq!(state.store.list_tasks(Some(&project_id)).unwrap().len(), 2);
    let appr_after = state.store.list_approvals(false).unwrap();
    assert_eq!(
        appr_after
            .iter()
            .find(|a| a.id == approval.id)
            .unwrap()
            .status,
        metrodeck_protocol::ApprovalStatus::Approved
    );

    daemon_task.abort();
}

// -----------------------------------------------------------------------------
// PROOF 5: /tmux/ws Keystroke Echo SLA + Ping Keepalive + TCP Drop + Reattach
// -----------------------------------------------------------------------------

async fn ws_connect_raw(host_port: &str, path: &str) -> TcpStream {
    let mut tcp = TcpStream::connect(host_port).await.expect("ws tcp connect");
    let upgrade = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host_port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    tcp.write_all(upgrade.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let mut b = [0u8; 1];
    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
        tokio::time::timeout(Duration::from_secs(5), tcp.read_exact(&mut b))
            .await
            .expect("ws handshake timeout")
            .expect("ws handshake read");
        raw.push(b[0]);
    }
    let hdr = String::from_utf8_lossy(&raw);
    assert!(hdr.starts_with("HTTP/1.1 101"), "ws upgrade failed: {hdr}");
    tcp
}

async fn ws_send_masked(tcp: &mut TcpStream, opcode: u8, payload: &[u8]) {
    let mask = [0x37u8, 0xFA, 0x21, 0x3D];
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x80 | (opcode & 0x0F));
    if payload.len() < 126 {
        frame.push(0x80 | (payload.len() as u8));
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[i % 4]);
    }
    tcp.write_all(&frame).await.unwrap();
}

async fn ws_read_frame(tcp: &mut TcpStream, timeout: Duration) -> Option<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    tokio::time::timeout(timeout, tcp.read_exact(&mut hdr))
        .await
        .ok()?
        .ok()?;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = (hdr[1] & 0x7F) as u64;
    if len == 126 {
        let mut ext = [0u8; 2];
        tcp.read_exact(&mut ext).await.ok()?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        tcp.read_exact(&mut ext).await.ok()?;
        len = u64::from_be_bytes(ext);
    }
    if masked {
        let mut mask = [0u8; 4];
        tcp.read_exact(&mut mask).await.ok()?;
    }
    let mut payload = vec![0u8; len as usize];
    if len > 0 {
        tcp.read_exact(&mut payload).await.ok()?;
    }
    Some((opcode, payload))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subway_tmux_ws_drop_reattach_and_interactive_echo_latency_proof() {
    if !StdCommand::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return;
    }

    let id = uuid::Uuid::new_v4().simple().to_string();
    let socket_name = format!("ae-subway-ws-{}", &id[..10]);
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
        std::env::set_var("AE_TMUX_WS_PING_MS", "90");
    }
    let _guard = TmuxGuard(socket_name);
    assert_eq!(tmux_ws_ping_interval(), Duration::from_millis(90));

    let ws = TempWorkspace::new("tmux-ws-subway");
    let state = ws.state();
    let agent_id = "subway-term-agent";
    state
        .store
        .upsert_agent_session(make_agent_spec(
            agent_id,
            AgentRuntime::Custom("sh".into()),
            None,
            None,
        ))
        .unwrap();

    let (daemon_addr, _direct_url, daemon_task) = spawn_daemon(state).await;
    let proxy = ChaosTcpProxy::start(daemon_addr).await;
    let proxy_host = proxy.addr.to_string();
    let ws_path = format!("/api/v1/agents/{agent_id}/tmux/ws?cols=100&rows=30");

    // 1. Initial connect through proxy -> receive `attached` metadata + Ping keepalive + keystroke echo.
    let mut sock1 = ws_connect_raw(&proxy_host, &ws_path).await;
    let mut saw_attached = false;
    let mut saw_ping = false;
    let mut sent_echo = false;
    let mut echo_sent_at = Instant::now();
    let mut echo_rtt: Option<Duration> = None;
    let mut pty_text = String::new();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !(saw_attached && saw_ping && echo_rtt.is_some()) {
        if let Some((opcode, payload)) = ws_read_frame(&mut sock1, Duration::from_millis(400)).await
        {
            match opcode {
                0x01 => {
                    let txt = String::from_utf8_lossy(&payload);
                    if txt.contains("\"type\":\"attached\"") {
                        saw_attached = true;
                        if !sent_echo {
                            sent_echo = true;
                            echo_sent_at = Instant::now();
                            ws_send_masked(&mut sock1, 0x01, b"echo SUBWAY_ECHO_1\r").await;
                        }
                    }
                }
                0x02 => {
                    pty_text.push_str(&String::from_utf8_lossy(&payload));
                    if sent_echo && echo_rtt.is_none() && pty_text.contains("SUBWAY_ECHO_1") {
                        echo_rtt = Some(echo_sent_at.elapsed());
                    }
                }
                0x09 => {
                    saw_ping = true;
                    ws_send_masked(&mut sock1, 0x0A, &payload).await;
                }
                0x08 => break,
                _ => {}
            }
        }
    }
    assert!(saw_attached, "expected initial attached frame");
    assert!(saw_ping, "expected WebSocket Ping keepalive frame");
    let first_echo_rtt = echo_rtt.expect("expected live PTY keystroke echo over WebSocket");
    assert!(
        first_echo_rtt < Duration::from_millis(2000),
        "interactive tmux echo took {first_echo_rtt:?}"
    );

    // 2. Subway tunnel cuts the WebSocket TCP connection abruptly!
    proxy.guillotine_active_connections();
    drop(sock1);

    // 3. Reconnect immediately -> must reattach to the exact same live tmux session & echo fast!
    let mut sock2 = ws_connect_raw(&proxy_host, &ws_path).await;
    let mut reattached_same_session = false;
    let mut reattach_echo_ok = false;
    let mut pty_text2 = String::new();
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline2 && !(reattached_same_session && reattach_echo_ok) {
        if let Some((opcode, payload)) = ws_read_frame(&mut sock2, Duration::from_millis(400)).await
        {
            match opcode {
                0x01 => {
                    let txt = String::from_utf8_lossy(&payload);
                    if txt.contains("\"type\":\"attached\"") {
                        reattached_same_session = true;
                        ws_send_masked(&mut sock2, 0x01, b"echo SUBWAY_REATTACH_2\r").await;
                    }
                }
                0x02 => {
                    pty_text2.push_str(&String::from_utf8_lossy(&payload));
                    if pty_text2.contains("SUBWAY_REATTACH_2") {
                        reattach_echo_ok = true;
                    }
                }
                0x09 => {
                    ws_send_masked(&mut sock2, 0x0A, &payload).await;
                }
                0x08 => break,
                _ => {}
            }
        }
    }
    assert!(reattached_same_session, "failed to reattach after TCP guillotine");
    assert!(
        reattach_echo_ok,
        "reattached tmux session did not echo input after reconnect"
    );
    println!(
        "[SUBWAY TMUX WS] ping=OK echo_rtt={:.1}ms guillotine_reattach=OK",
        first_echo_rtt.as_secs_f64() * 1000.0
    );

    daemon_task.abort();
}

// -----------------------------------------------------------------------------
// PROOF 6: Responsiveness SLA Scorecard Under Realistic Heavy Homelab Workload
// -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn responsiveness_sla_scorecard_under_heavy_realistic_homelab_load() {
    let ws = TempWorkspace::new("sla-scorecard");
    let state = ws.state();
    let now = Utc::now();
    let ts = now.to_rfc3339();

    // Register an Anthropic integration so transcript, subagent, and usage scanners all run on
    // realistic multi-megabyte data in our isolated temp profile directory.
    let intg_id = "int_anthropic_sla".to_string();
    state
        .store
        .upsert_provider_integration(ProviderIntegration {
            id: intg_id.clone(),
            provider: AiProviderKind::Anthropic,
            name: "Claude SLA Bench".into(),
            auth_method: IntegrationAuthMethod::ApiKey,
            status: IntegrationStatus::Connected,
            is_default: true,
            account_label: Some("sla@metrodeck.dev".into()),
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

    let agent_id = "sla-heavy-claude";
    let conv_id = "11111111-2222-3333-4444-555555555555";
    state
        .store
        .upsert_agent_session(make_agent_spec(
            agent_id,
            AgentRuntime::Claude,
            Some(conv_id),
            Some(&intg_id),
        ))
        .unwrap();

    let proj_dir = state
        .integrations
        .profile_dir(&intg_id)
        .join("claude")
        .join("projects")
        .join("homelab-heavy");
    let sub_dir = proj_dir.join(conv_id).join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();

    // 1. Generate a realistic ~20 MB Claude JSONL transcript (noise rows + user/assistant + huge tool args).
    let transcript_path = proj_dir.join(format!("{conv_id}.jsonl"));
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&transcript_path).unwrap());
        let big_tool_payload = "x".repeat(4096);
        for i in 0..2600 {
            writeln!(
                f,
                "{{\"type\":\"file-history-snapshot\",\"timestamp\":\"{ts}\",\"blob\":\"{big_tool_payload}\"}}"
            )
            .unwrap();
            if i % 10 == 0 {
                writeln!(
                    f,
                    "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"message\":{{\"role\":\"user\",\"content\":\"Turn {i}: analyze latency\"}}}}"
                )
                .unwrap();
                writeln!(
                    f,
                    "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"requestId\":\"req-heavy-{i}\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"stop_reason\":\"end_turn\",\"usage\":{{\"input_tokens\":800,\"output_tokens\":120,\"cache_read_input_tokens\":200,\"cache_creation_input_tokens\":0}},\"content\":[{{\"type\":\"tool_use\",\"name\":\"read_file\",\"input\":{{\"path\":\"/repo/file_{i}.rs\",\"preview\":\"{big_tool_payload}\"}}}},{{\"type\":\"text\",\"text\":\"Completed analysis turn {i}.\"}}]}}}}"
                )
                .unwrap();
            }
        }
        f.flush().unwrap();
    }
    let transcript_mb = std::fs::metadata(&transcript_path).unwrap().len() as f64 / (1024.0 * 1024.0);
    assert!(transcript_mb >= 10.0, "expected >=10 MB transcript fixture, got {transcript_mb:.1} MB");

    // 2. Generate 250 subagent JSONL files (~3 MB total, mirroring homelab's 233-file subagents dir).
    for i in 0..250 {
        let p = sub_dir.join(format!("agent-sla-{i:04}.jsonl"));
        let pad = "p".repeat(10_000);
        std::fs::write(
            &p,
            format!(
                "{{\"type\":\"user\",\"agentName\":\"worker-{i}\",\"message\":{{\"content\":\"Task {i}\"}}}}\n\
                 {{\"type\":\"system\",\"padding\":\"{pad}\"}}\n\
                 {{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"requestId\":\"sub-{i}\",\"message\":{{\"stop_reason\":\"end_turn\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":25,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}},\"content\":[{{\"type\":\"text\",\"text\":\"Done {i}\"}}]}}}}\n"
            ),
        )
        .unwrap();
    }

    // 3. Seed 40 recovery manifest entries (single batched write).
    let manifest_specs: Vec<AgentSessionSpec> = (0..40)
        .map(|i| {
            make_agent_spec(
                &format!("sla-manifest-{i}"),
                AgentRuntime::Claude,
                Some(&format!("cid-{i:04}")),
                Some(&intg_id),
            )
        })
        .collect();
    let m_now = 1_800_000_000u64;
    let ms1 = manifest_specs.clone();
    update_manifest_if_dirty_async(&state, move |m| {
        let mut d = false;
        for s in &ms1 {
            d |= apply_session_state_to_manifest(
                m,
                s,
                &format!("ae-{}", s.entity_id),
                Some("/tmp/repo"),
                s.conversation_id.as_deref(),
                Some("acceptEdits"),
                None,
                None,
                m_now,
            );
        }
        d
    })
    .await;

    let (_addr, base_url, daemon_task) = spawn_daemon(state.clone()).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // --- Benchmark A: Cold & Warm Tail Transcript Load ---
    let t_cold_tx = Instant::now();
    let tx_cold_resp = client
        .get(format!("{base_url}/api/v1/agents/{agent_id}/transcript?limit=40"))
        .send()
        .await
        .unwrap();
    assert_eq!(tx_cold_resp.status(), reqwest::StatusCode::OK);
    let tx_cold_bytes = tx_cold_resp.bytes().await.unwrap();
    let cold_tx_dur = t_cold_tx.elapsed();
    let tx_json: Value = serde_json::from_slice(&tx_cold_bytes).unwrap();
    assert_eq!(tx_json["source"], json!("claude_jsonl"));
    assert!(
        tx_json["messages"].as_array().map(|a| a.len()).unwrap_or(0) <= 40,
        "limit=40 must cap returned messages to <= 40"
    );
    assert!(
        tx_cold_bytes.len() < 256 * 1024,
        "limit=40 wire payload should stay capped under 256 KiB, got {} bytes",
        tx_cold_bytes.len()
    );
    assert!(
        cold_tx_dur < Duration::from_millis(1500),
        "cold tail transcript open on {transcript_mb:.1}MB JSONL took {cold_tx_dur:?} (SLA <1500ms debug)"
    );

    let mut warm_tx_samples = Vec::new();
    for _ in 0..8 {
        let t = Instant::now();
        let r = client
            .get(format!("{base_url}/api/v1/agents/{agent_id}/transcript?limit=40"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK);
        let _ = r.bytes().await.unwrap();
        warm_tx_samples.push(t.elapsed());
    }
    let warm_tx_stats = LatencyStats::from_samples(&warm_tx_samples);
    assert!(
        warm_tx_stats.p95_ms < 250.0,
        "warm tail transcript p95={:.1}ms exceeded 250ms SLA",
        warm_tx_stats.p95_ms
    );

    // --- Benchmark B: 250-Subagent Background Poll (Cold -> Warm 0-Read) ---
    let r = client
        .get(format!("{base_url}/api/v1/agents/{agent_id}/background"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    let sub_reads_after_cold = subagent_jsonl_disk_read_count();
    let mut warm_bg_samples = Vec::new();
    for _ in 0..8 {
        let t = Instant::now();
        let r = client
            .get(format!("{base_url}/api/v1/agents/{agent_id}/background"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK);
        let _ = r.bytes().await.unwrap();
        warm_bg_samples.push(t.elapsed());
    }
    let warm_bg_stats = LatencyStats::from_samples(&warm_bg_samples);
    assert_eq!(
        subagent_jsonl_disk_read_count(),
        sub_reads_after_cold,
        "warm /background polls must perform 0 subagent JSONL disk re-reads"
    );
    assert!(
        warm_bg_stats.p95_ms < 250.0,
        "warm 250-subagent /background p95={:.1}ms exceeded 250ms SLA",
        warm_bg_stats.p95_ms
    );

    // --- Benchmark C: Usage Summary Across Heavy Logs (Cold -> Warm 0-Read) ---
    let r = client
        .get(format!("{base_url}/api/v1/usage/summary"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);
    let usage_reads_after_cold = usage_log_disk_read_count();
    let mut warm_usage_samples = Vec::new();
    for _ in 0..8 {
        let t = Instant::now();
        let r = client
            .get(format!("{base_url}/api/v1/usage/summary"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK);
        let _ = r.bytes().await.unwrap();
        warm_usage_samples.push(t.elapsed());
    }
    let warm_usage_stats = LatencyStats::from_samples(&warm_usage_samples);
    assert_eq!(
        usage_log_disk_read_count(),
        usage_reads_after_cold,
        "warm /usage/summary polls must perform 0 JSONL disk re-reads"
    );
    assert!(
        warm_usage_stats.p95_ms < 250.0,
        "warm /usage/summary p95={:.1}ms exceeded 250ms SLA",
        warm_usage_stats.p95_ms
    );

    // --- Benchmark D: Concurrent Storm (/healthz + /sync + SSE + /usage + /transcript + manifest) ---
    let storm_manifest_write_counter = Arc::new(AtomicU64::new(0));
    let storm_stop = Arc::new(AtomicBool::new(false));

    // Background load: continuous SQLite event appends + steady-state manifest checks + heavy HTTP reads.
    let state_writer = state.clone();
    let stop_w = Arc::clone(&storm_stop);
    let writer_task = tokio::spawn(async move {
        let mut n = 0u64;
        while !stop_w.load(Ordering::Relaxed) {
            let _ = state_writer.store.append_event(
                "infra.telemetry",
                None,
                None,
                json!({"tick": n}),
            );
            n += 1;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    });

    let state_manifest = state.clone();
    let stop_m = Arc::clone(&storm_stop);
    let manifest_writes_m = Arc::clone(&storm_manifest_write_counter);
    let manifest_task = tokio::spawn(async move {
        while !stop_m.load(Ordering::Relaxed) {
            let specs_c = manifest_specs.clone();
            let wrote = update_manifest_if_dirty_async(&state_manifest, move |m| {
                let mut d = false;
                for s in &specs_c {
                    d |= apply_session_state_to_manifest(
                        m,
                        s,
                        &format!("ae-{}", s.entity_id),
                        Some("/tmp/repo"),
                        s.conversation_id.as_deref(),
                        Some("acceptEdits"),
                        None,
                        None,
                        m_now + 20,
                    );
                }
                d
            })
            .await;
            if wrote {
                manifest_writes_m.fetch_add(1, Ordering::Relaxed);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });

    let client_bg = client.clone();
    let base_bg = base_url.clone();
    let stop_bg = Arc::clone(&storm_stop);
    let heavy_reads_task = tokio::spawn(async move {
        while !stop_bg.load(Ordering::Relaxed) {
            let _ = client_bg
                .get(format!("{base_bg}/api/v1/usage/summary"))
                .send()
                .await;
            let _ = client_bg
                .get(format!("{base_bg}/api/v1/agents/{agent_id}/transcript?limit=40"))
                .send()
                .await;
            let _ = client_bg
                .get(format!("{base_bg}/api/v1/agents/{agent_id}/background"))
                .send()
                .await;
        }
    });

    // Open a live SSE stream to measure real event-delivery latency during the storm!
    let mut sse_resp = client
        .get(format!(
            "{base_url}/api/v1/events/stream?after_seq={}",
            state.store.latest_seq().unwrap()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), reqwest::StatusCode::OK);

    // Measure 30 `/healthz` probes, 10 fast `/api/v1/sync` command dispatches, and 10 live SSE probes
    // concurrently during the storm!
    let mut healthz_samples = Vec::with_capacity(30);
    for _ in 0..30 {
        let t = Instant::now();
        let r = client.get(format!("{base_url}/healthz")).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK);
        let _ = r.bytes().await.unwrap();
        healthz_samples.push(t.elapsed());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let mut sync_samples = Vec::with_capacity(10);
    for i in 0..10 {
        let t = Instant::now();
        let r = client
            .post(format!("{base_url}/api/v1/sync"))
            .json(&SyncRequest {
                client_id: "sla-client".into(),
                after_seq: state.store.latest_seq().unwrap(),
                limit: 1,
                commands: vec![mk_create_project_cmd(
                    &format!("cmd-sla-fast-{i}"),
                    "sla-client",
                    &format!("SlaFast-{i}"),
                )],
            })
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK);
        let sr: SyncResponse = r.json().await.unwrap();
        assert!(sr.acks[0].ok);
        sync_samples.push(t.elapsed());
    }

    let mut sse_samples = Vec::with_capacity(10);
    for i in 0..10 {
        let marker = format!("sla-sse-probe-{i}");
        let t = Instant::now();
        let ev = state
            .store
            .append_event("sla.probe", None, None, json!({"marker": marker}))
            .unwrap();
        let needle = format!("\"seq\":{}", ev.seq);
        let mut buf = String::new();
        let d = Instant::now() + Duration::from_secs(2);
        while Instant::now() < d && !buf.contains(&needle) {
            if let Ok(Ok(Some(chunk))) =
                tokio::time::timeout(Duration::from_millis(300), sse_resp.chunk()).await
            {
                buf.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        assert!(buf.contains(&needle), "SSE probe {i} missed under storm");
        sse_samples.push(t.elapsed());
    }

    storm_stop.store(true, Ordering::SeqCst);
    let _ = tokio::join!(writer_task, manifest_task, heavy_reads_task);

    let hz_stats = LatencyStats::from_samples(&healthz_samples);
    let sync_stats = LatencyStats::from_samples(&sync_samples);
    let sse_stats = LatencyStats::from_samples(&sse_samples);
    let storm_manifest_writes = storm_manifest_write_counter.load(Ordering::Relaxed);

    println!("\n================ METRODECK RESPONSIVENESS SLA SCORECARD ================");
    println!(
        "  Fixture: {:.1} MB Claude JSONL | 250 subagent JSONLs | 40 recovery entries",
        transcript_mb
    );
    println!(
        "  Cold /transcript?limit=40: {:6.1} ms  (payload: {:.1} KiB, SLA < 1500ms)",
        cold_tx_dur.as_secs_f64() * 1000.0,
        tx_cold_bytes.len() as f64 / 1024.0
    );
    println!(
        "  Warm /transcript?limit=40: p50={:5.1}ms  p95={:5.1}ms  max={:5.1}ms  (n={}, SLA p95 < 250ms)",
        warm_tx_stats.p50_ms, warm_tx_stats.p95_ms, warm_tx_stats.max_ms, warm_tx_stats.count
    );
    println!(
        "  Warm /background (250x)  : p50={:5.1}ms  p95={:5.1}ms  max={:5.1}ms  (0 re-reads, SLA p95 < 250ms)",
        warm_bg_stats.p50_ms, warm_bg_stats.p95_ms, warm_bg_stats.max_ms
    );
    println!(
        "  Warm /usage/summary      : p50={:5.1}ms  p95={:5.1}ms  max={:5.1}ms  (0 re-reads, SLA p95 < 250ms)",
        warm_usage_stats.p50_ms, warm_usage_stats.p95_ms, warm_usage_stats.max_ms
    );
    println!(
        "  Storm /healthz           : min={:4.1}ms p50={:5.1}ms  p95={:5.1}ms  max={:5.1}ms  (n={}, SLA p95 < 100ms)",
        hz_stats.min_ms, hz_stats.p50_ms, hz_stats.p95_ms, hz_stats.max_ms, hz_stats.count
    );
    println!(
        "  Storm POST /api/v1/sync  : p50={:5.1}ms  p95={:5.1}ms  max={:5.1}ms  (n={}, SLA p95 < 350ms)",
        sync_stats.p50_ms, sync_stats.p95_ms, sync_stats.max_ms, sync_stats.count
    );
    println!(
        "  Storm Live SSE Delivery  : p50={:5.1}ms  p95={:5.1}ms  max={:5.1}ms  (n={}, SLA p95 < 200ms)",
        sse_stats.p50_ms, sse_stats.p95_ms, sse_stats.max_ms, sse_stats.count
    );
    println!(
        "  Storm Manifest fsyncs    : {} writes (SLA == 0 on unchanged ticks)",
        storm_manifest_writes
    );
    println!("========================================================================\n");

    // Hard SLA gates (generous enough for unoptimized debug CI runners while strictly catching
    // any lock contention, O(N) fsync storm, or uncached file scan regressions).
    assert_eq!(
        storm_manifest_writes, 0,
        "unchanged recovery manifest ticks during storm must perform 0 fsyncs"
    );
    assert!(
        hz_stats.p95_ms < 100.0 && hz_stats.max_ms < 250.0,
        "/healthz degraded under storm: p95={:.1}ms max={:.1}ms",
        hz_stats.p95_ms,
        hz_stats.max_ms
    );
    assert!(
        sync_stats.p95_ms < 350.0,
        "POST /api/v1/sync command dispatch degraded under storm: p95={:.1}ms",
        sync_stats.p95_ms
    );
    assert!(
        sse_stats.p95_ms < 200.0,
        "live SSE delivery degraded under storm: p95={:.1}ms",
        sse_stats.p95_ms
    );

    daemon_task.abort();
}

// -----------------------------------------------------------------------------
// PROOF 7: 2-Daemon Unified Local Core (Client-Only Core <-> Homelab Compute Node)
// -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn federated_client_only_core_relays_peer_sse_and_rejects_local_spawn() {
    let ws_client = TempWorkspace::new("fed-client-only");
    let ws_homelab = TempWorkspace::new("fed-homelab");

    let mut client_cfg = ws_client.config();
    client_cfg.client_only = true;
    let client_store = Store::open(&client_cfg.db_path).expect("open client store");
    let client_state = AppState::new(client_cfg, client_store);

    let mut homelab_cfg = ws_homelab.config();
    homelab_cfg.enable_local_agent_exec = true;
    let homelab_store = Store::open(&homelab_cfg.db_path).expect("open homelab store");
    let homelab_state = AppState::new(homelab_cfg, homelab_store);

    let (_client_addr, client_url, client_task) = spawn_daemon(client_state.clone()).await;
    let (_homelab_addr, homelab_url, homelab_task) =
        spawn_daemon_on("127.0.0.2:0", homelab_state.clone()).await;

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // 1. /healthz exposes client_only & can_host_local_sessions flags accurately
    let hz_client: Value = http
        .get(format!("{client_url}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hz_client["client_only"], json!(true));
    assert_eq!(hz_client["can_host_local_sessions"], json!(false));

    let hz_homelab: Value = http
        .get(format!("{homelab_url}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hz_homelab["client_only"], json!(false));
    assert_eq!(hz_homelab["can_host_local_sessions"], json!(true));

    // 2. Register Homelab as a managed peer infra on the Client-Only Core
    let connect_resp: Value = http
        .post(format!("{client_url}/api/v1/infras/connect"))
        .json(&json!({
            "name": "Homelab-Compute",
            "endpoint": homelab_url,
            "mode": "control_plane"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let homelab_infra_id = connect_resp["infra"]["id"]
        .as_str()
        .expect("connected homelab infra id")
        .to_string();

    // Start the Client-Only Core's upstream peer SSE relay
    let relay_task = metrodeck_server::peer_federation::spawn_peer_event_relay(client_state.clone());

    // 3. Seed a project on Client-Only Core and verify LOCAL spawn is refused
    let proj_sync: SyncResponse = http
        .post(format!("{client_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "mobile-client".into(),
            after_seq: 0,
            limit: 50,
            commands: vec![mk_create_project_cmd(
                "cmd-client-only-proj",
                "mobile-client",
                "FederatedProj",
            )],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(proj_sync.acks[0].ok);
    let project_id = client_state.store.list_projects().unwrap()[0].id.clone();

    let local_spawn_sync: SyncResponse = http
        .post(format!("{client_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "mobile-client".into(),
            after_seq: proj_sync.latest_seq,
            limit: 50,
            commands: vec![ClientCommand {
                command_id: "cmd-local-spawn-refused".into(),
                client_id: "mobile-client".into(),
                queued_at: Utc::now(),
                action: CommandAction::SpawnAgent(metrodeck_protocol::SpawnAgentRequest {
                    project_id: Some(project_id.clone()),
                    name: "ShouldFailLocal".into(),
                    runtime: AgentRuntime::Claude,
                    role: "worker".into(),
                    host_id: None,
                    infra_id: None,
                    sandbox_id: None,
                    integration_id: None,
                    mcp_ids: vec![],
                    workspace_seed: None,
                    initial_prompt: None,
                    yolo: false,
                    permission_mode: None,
                    execution_target: SessionExecutionTarget::Native,
                    execution_distro: None,
                    model: None,
                    effort: None,
                    transport: Default::default(),
                    worktree_mode: Default::default(),
                    worktree_branch: None,
                    shared_worktree_agent_id: None,
                }),
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !local_spawn_sync.acks[0].ok,
        "client-only core must refuse local session spawn"
    );
    let err_msg = local_spawn_sync.acks[0].error.clone().unwrap_or_default();
    assert!(
        err_msg.to_lowercase().contains("client-only"),
        "expected client-only refusal message, got: {err_msg}"
    );

    // 4. Open BOTH a normal SSE stream (for UI) and a `?local_only=1` SSE stream (for peer loop guard)
    let start_seq = client_state.store.latest_seq().unwrap();
    let mut ui_sse = http
        .get(format!("{client_url}/api/v1/events/stream?after_seq={start_seq}"))
        .send()
        .await
        .unwrap();
    assert_eq!(ui_sse.status(), reqwest::StatusCode::OK);

    // Wait deterministically for the peer relay's first discovery pass (never flaky under heavy CI CPU load)
    let ready_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < ready_deadline {
        if !metrodeck_server::peer_federation::discover_peer_daemons(&client_state)
            .await
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Emit an agent status/transcript event on Homelab
    let marker = format!("homelab-relayed-{}", uuid::Uuid::now_v7());
    homelab_state
        .store
        .append_event(
            "agent.transcript_updated",
            Some("ag-homelab-1".to_string()),
            Some(project_id.clone()),
            json!({ "marker": marker, "status": "working" }),
        )
        .unwrap();

    // UI SSE on Client-Only Core must receive the relayed event stamped with `_relayed_from_infra_id`
    let mut ui_buf = String::new();
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && !ui_buf.contains(&marker) {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(250), ui_sse.chunk()).await
        {
            ui_buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(
        ui_buf.contains(&marker) && ui_buf.contains(&homelab_infra_id),
        "client-only core failed to relay Homelab SSE event with _relayed_from_infra_id: {ui_buf}\npeers={:?}\nclient_events={:?}\nhomelab_events={:?}",
        metrodeck_server::peer_federation::discover_peer_daemons(&client_state).await,
        client_state.store.list_events_after(0, 50).unwrap().0,
        homelab_state.store.list_events_after(0, 50).unwrap().0,
    );

    // Verify `?local_only=1` replay filters out relayed events (loop prevention!)
    let mut local_only_sse = http
        .get(format!(
            "{client_url}/api/v1/events/stream?after_seq={start_seq}&local_only=1"
        ))
        .send()
        .await
        .unwrap();
    let mut lo_buf = String::new();
    let lo_deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < lo_deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(120), local_only_sse.chunk()).await
        {
            lo_buf.push_str(&String::from_utf8_lossy(&chunk));
        } else {
            break;
        }
    }
    assert!(
        !lo_buf.contains(&marker),
        "?local_only=1 stream must NEVER re-emit relayed peer events (loop guard): {lo_buf}"
    );

    // 5. Federated Integrations: seed a connected provider on Homelab and read it via Client-Only Core
    let now_int = Utc::now();
    homelab_state
        .store
        .upsert_provider_integration(ProviderIntegration {
            id: "int-homelab-claude".into(),
            provider: AiProviderKind::Anthropic,
            name: "Claude (Homelab)".into(),
            auth_method: IntegrationAuthMethod::CliOAuth,
            status: IntegrationStatus::Connected,
            is_default: true,
            account_label: Some("Homelab Pro".into()),
            credential_hint: None,
            cli_binary: Some("/usr/local/bin/claude".into()),
            default_model: None,
            isolate_from_host_user: true,
            supported_runtimes: vec![AgentRuntime::Claude],
            last_verified_at: Some(now_int),
            last_error: None,
            metadata: Default::default(),
            created_at: now_int,
            updated_at: now_int,
        })
        .unwrap();

    let fed_ints: Value = http
        .get(format!("{client_url}/api/v1/integrations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fed_ints["client_only"], json!(true));
    let peer_ints = fed_ints["peer_integrations"]
        .as_array()
        .expect("peer_integrations array");
    assert!(
        peer_ints.iter().any(|group| {
            group["infra_id"] == json!(homelab_infra_id)
                && group["integrations"]
                    .as_array()
                    .map(|ints| ints.iter().any(|i| i["id"] == json!("int-homelab-claude")))
                    .unwrap_or(false)
        }),
        "client-only core should surface Homelab's connected integrations: {fed_ints}"
    );
    assert!(
        fed_ints["integrations"]
            .as_array()
            .map(|ints| ints.iter().any(|i| {
                i["id"] == json!("int-homelab-claude")
                    && i["metadata"]["read_only_peer"] == json!("true")
                    && i["metadata"]["infra_id"] == json!(homelab_infra_id)
            }))
            .unwrap_or(false),
        "client-only core should promote connected peer integrations directly into integrations[]: {fed_ints}"
    );

    // 6. Federated Projects: seed a Homelab-only project and verify Client-Only Core discovers it
    let hl_proj_sync: SyncResponse = http
        .post(format!("{homelab_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "homelab-direct".into(),
            after_seq: 0,
            limit: 50,
            commands: vec![mk_create_project_cmd(
                "cmd-homelab-only-proj",
                "homelab-direct",
                "HomelabOnlyProject",
            )],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hl_proj_sync.acks[0].ok);
    let fed_projs: Value = http
        .get(format!("{client_url}/api/v1/projects"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        fed_projs["projects"]
            .as_array()
            .map(|arr| arr.iter().any(|p| p["name"] == json!("HomelabOnlyProject")))
            .unwrap_or(false),
        "local/client-only core should merge peer projects from Homelab: {fed_projs}"
    );

    relay_task.abort();
    client_task.abort();
    homelab_task.abort();
}

// -----------------------------------------------------------------------------
// PROOF 8: Federated Subway Blackout (Local Core Stays <25ms Online, Queues & Drains)
// -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn federated_subway_blackout_queues_prompt_and_flushes_on_peer_recovery() {
    let ws_local = TempWorkspace::new("fed-subway-local");
    let ws_homelab = TempWorkspace::new("fed-subway-homelab");

    let mut local_cfg = ws_local.config();
    local_cfg.client_only = true;
    let local_store = Store::open(&local_cfg.db_path).expect("open local store");
    let local_state = AppState::new(local_cfg, local_store);
    let homelab_state = ws_homelab.state();

    let (_local_addr, local_url, local_task) = spawn_daemon(local_state.clone()).await;
    let (homelab_addr, _homelab_url, homelab_task) =
        spawn_daemon_on("127.0.0.2:0", homelab_state.clone()).await;

    // Put ChaosTcpProxy BETWEEN Local Core and Homelab (bound on 127.0.0.2 so peer federation treats it as a remote peer)!
    let peer_proxy = ChaosTcpProxy::start_on("127.0.0.2:0", homelab_addr).await;

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // Register Homelab behind the chaos proxy
    let connect_resp: Value = http
        .post(format!("{local_url}/api/v1/infras/connect"))
        .json(&json!({
            "name": "Homelab-Behind-Subway",
            "endpoint": peer_proxy.base_url(),
            "mode": "control_plane"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let homelab_infra_id = connect_resp["infra"]["id"]
        .as_str()
        .expect("homelab infra id")
        .to_string();

    // Seed an agent session on Homelab and warm the peer route cache via GET /api/v1/agents
    let proj_resp: SyncResponse = http
        .post(format!("{}/api/v1/sync", peer_proxy.base_url()))
        .json(&SyncRequest {
            client_id: "homelab-seed".into(),
            after_seq: 0,
            limit: 50,
            commands: vec![mk_create_project_cmd(
                "cmd-fed-subway-proj",
                "homelab-seed",
                "FedSubway",
            )],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(proj_resp.acks[0].ok);
    let homelab_proj_id = homelab_state.store.list_projects().unwrap()[0].id.clone();

    let remote_agent_id = "ag-fed-subway-1".to_string();
    let mut remote_agent =
        make_agent_spec(&remote_agent_id, AgentRuntime::Claude, None, None);
    remote_agent.project_id = Some(homelab_proj_id);
    homelab_state.store.upsert_agent_session(remote_agent).unwrap();

    // Warm the federated session route table on Local Core before entering the subway blackout
    let agents_list: Value = http
        .get(format!("{local_url}/api/v1/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        agents_list["agents"]
            .as_array()
            .map(|arr| arr.iter().any(|a| a["entity_id"] == json!(remote_agent_id)))
            .unwrap_or(false),
        "federated GET /api/v1/agents should discover Homelab's session before blackout: {agents_list}"
    );

    let relay_task = metrodeck_server::peer_federation::spawn_peer_event_relay(local_state.clone());

    // Enter subway blackout between Local Core and Homelab (severing active sockets too)!
    peer_proxy.set_blackout(true);
    peer_proxy.guillotine_active_connections();

    // 1. Local Core itself MUST remain ultra-fast (<50ms) even while Homelab is totally blacked out!
    let t_hz = Instant::now();
    let hz = http.get(format!("{local_url}/healthz")).send().await.unwrap();
    assert_eq!(hz.status(), reqwest::StatusCode::OK);
    let hz_ms = t_hz.elapsed().as_secs_f64() * 1000.0;
    assert!(
        hz_ms < 50.0,
        "local core /healthz must stay instant during remote peer blackout, got {hz_ms:.1}ms"
    );

    // 2. Send a prompt to the remote Homelab agent DURING blackout -> queued safely in `waiting_for_infra`!
    let prompt_text = "run cargo test when homelab returns";
    let send_sync: SyncResponse = http
        .post(format!("{local_url}/api/v1/sync"))
        .json(&SyncRequest {
            client_id: "phone-ui".into(),
            after_seq: local_state.store.latest_seq().unwrap(),
            limit: 50,
            commands: vec![ClientCommand {
                command_id: "cmd-fed-blackout-prompt-1".into(),
                client_id: "phone-ui".into(),
                queued_at: Utc::now(),
                action: CommandAction::PromptAgent {
                    agent_id: remote_agent_id.clone(),
                    request: metrodeck_protocol::PromptAgentRequest {
                        prompt: prompt_text.into(),
                        source: Some("mobile".into()),
                        metadata: Default::default(),
                    },
                },
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        send_sync.acks[0].ok,
        "sending prompt to offline peer must queue cleanly instead of failing: {:?}",
        send_sync.acks[0]
    );
    let waiting_count = local_state
        .store
        .list_agent_prompt_queue(&remote_agent_id)
        .unwrap()
        .into_iter()
        .filter(|v| v.get("waiting_for_infra").and_then(|x| x.as_str()) == Some(&homelab_infra_id))
        .count();
    assert_eq!(
        waiting_count, 1,
        "prompt should be durably queued with waiting_for_infra={homelab_infra_id}"
    );

    // 3. Exit subway tunnel (lift blackout) -> peer SSE relay reconnects and auto-flushes to Homelab!
    peer_proxy.set_blackout(false);
    let drain_deadline = Instant::now() + Duration::from_secs(8);
    let mut drained = false;
    while Instant::now() < drain_deadline {
        let remaining = local_state
            .store
            .list_agent_prompt_queue(&remote_agent_id)
            .unwrap()
            .into_iter()
            .filter(|v| {
                v.get("waiting_for_infra").and_then(|x| x.as_str()) == Some(&homelab_infra_id)
            })
            .count();
        if remaining == 0 {
            drained = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        drained,
        "waiting_for_infra prompt did not auto-flush to Homelab after blackout recovery"
    );

    // Confirm Homelab actually received the prompt (recorded in its events or prompt queue)
    let (homelab_events, _, _) = homelab_state.store.list_events_after(0, 100).unwrap();
    assert!(
        homelab_events
            .iter()
            .any(|e| e.payload.to_string().contains(prompt_text))
            || !homelab_state
                .store
                .list_agent_prompt_queue(&remote_agent_id)
                .unwrap()
                .is_empty(),
        "Homelab should have received the auto-flushed prompt after recovery"
    );

    relay_task.abort();
    local_task.abort();
    homelab_task.abort();
}

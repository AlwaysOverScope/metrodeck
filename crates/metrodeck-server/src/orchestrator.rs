//! Project Orchestrator — dedicated per-project coordinator session that inspects
//! project sessions and feeds prompts directly into the right target session's
//! live tmux terminal (Clawtree-style direct typing).

use metrodeck_protocol::{AgentRuntime, AgentSessionSpec, AgentTransport, EntityStatus, Project, PromptAgentRequest, SpawnAgentRequest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine;
use crate::notes::{checkpoint_for_session, NoteCheckpointRequest};
use crate::project_fs::resolve_project_local_root;
use crate::state::AppState;
use crate::tmux::{capture_pane_plain, tmux_session_name};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnOrchestratorRequest {
    #[serde(default)]
    pub runtime: Option<AgentRuntime>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub force_new: bool,
    #[serde(default)]
    pub extra_instructions: Option<String>,
}


/// The tmux session an agent can actually attach to, if there is one.
///
/// An ACP session is a child of the daemon speaking JSON-RPC over its stdio. It has no pane, and
/// `reap_acp_tmux_pane` kills one if it ever appears, because a second CLI on the same
/// conversation corrupts the transcript. Deriving the name it *would* have had and publishing it
/// anyway pointed agents and operators at a session that does not exist.
pub(crate) fn attachable_tmux_session(
    transport: AgentTransport,
    agent_id: &str,
) -> Option<String> {
    match transport {
        AgentTransport::Acp => None,
        _ => Some(tmux_session_name(agent_id, None)),
    }
}

/// How a session is driven, as a word an agent can read.
pub(crate) fn transport_label(transport: AgentTransport) -> String {
    match transport {
        AgentTransport::Acp => "acp".into(),
        _ => "tmux".into(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorSessionSummary {
    /// Serialised as `agent_id`: the one name for a session, matching `AE_AGENT_ID`, the
    /// `agent_id` on every event, the `/agents/{id}` routes, and "Copy Agent ID" in the UI.
    /// Only agents read this struct, so the key could be renamed without breaking a consumer.
    #[serde(rename = "agent_id")]
    pub entity_id: String,
    pub name: String,
    pub role: String,
    pub runtime: String,
    pub status: EntityStatus,
    pub is_orchestrator: bool,
    /// How this session is driven: `"acp"` or `"tmux"`.
    pub transport: String,
    /// The tmux session an agent can attach to — absent when there is nothing to attach to.
    ///
    /// This used to be the derived name, always, for every session. An ACP session is a child of
    /// the daemon speaking JSON-RPC over stdio: it has no pane, and one is reaped if it appears.
    /// Publishing the name it *would* have had sent agents and operators to a session that does
    /// not exist, and made "my messages never reach the tmux chat" a true statement about a
    /// session whose conversation was never in tmux to begin with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clawtree_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_preview: Option<String>,
}

/// Controls how `send_message` / `orchestrator_send_to_session` delivers a message when the
/// target session is busy or waiting on user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDeliveryMode {
    /// Polite delivery (default): deliver immediately if the target session is idle with no
    /// pending queue, or append to its daemon-owned FIFO prompt queue to wait until idle
    /// without interrupting in-flight work or active input dialogs.
    #[default]
    Queue,
    /// Force-send immediately: interrupt/cancel any in-flight turn if the target session is busy
    /// and deliver this message right away to steer/redirect the session.
    Steer,
}

impl MessageDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Steer => "steer",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "queue" | "queued" | "wait" | "wait_until_idle" | "wait-until-idle" => {
                Ok(Self::Queue)
            }
            "steer" | "force" | "force_send" | "force-send" | "immediate" | "interrupt" => {
                Ok(Self::Steer)
            }
            other => Err(format!(
                "invalid mode '{other}': expected 'queue' (wait until idle if busy) or 'steer' (force-send immediately)"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorSendRequest {
    /// Target session `entity_id`, `name`, or `clawtree_session` (case-insensitive substring match supported).
    pub target: String,
    /// Prompt text to type directly into the target session.
    pub prompt: String,
    /// Optional orchestrator entity_id for audit/event attribution.
    #[serde(default)]
    pub from_orchestrator_id: Option<String>,
    /// Optional spec note path (e.g. `Scratchpad.md`) to checkpoint before worker edits.
    #[serde(default)]
    pub note_path: Option<String>,
    /// Allow routing to an orchestrator session (default false to prevent self-loops).
    #[serde(default)]
    pub allow_orchestrator_target: bool,
    /// Delivery mode: `"queue"` (default — send immediately if idle, otherwise queue until idle)
    /// or `"steer"` (force-send immediately, interrupting any active turn).
    #[serde(default)]
    pub mode: MessageDeliveryMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorSpawnWorkerRequest {
    pub name: String,
    #[serde(default)]
    pub runtime: Option<AgentRuntime>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub initial_prompt: Option<String>,
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub from_orchestrator_id: Option<String>,
    #[serde(default)]
    pub worktree_mode: metrodeck_protocol::WorktreeMode,
    #[serde(default)]
    pub shared_worktree_agent_id: Option<String>,
}

pub fn is_orchestrator_role(role: &str) -> bool {
    let r = role.trim().to_ascii_lowercase();
    r == "orchestrator" || r == "project-orchestrator" || r == "coordinator"
}

fn runtime_label(rt: &AgentRuntime) -> String {
    match rt {
        AgentRuntime::Agy => "agy".into(),
        AgentRuntime::Claude => "claude".into(),
        AgentRuntime::Codex => "codex".into(),
        AgentRuntime::Custom(s) => s.clone(),
    }
}

fn daemon_http_base(state: &AppState) -> String {
    let bind = state.config.bind_addr.trim();
    if bind.starts_with("http://") || bind.starts_with("https://") {
        bind.trim_end_matches('/').to_string()
    } else if bind.starts_with("0.0.0.0:") {
        format!("http://127.0.0.1:{}", bind.trim_start_matches("0.0.0.0:"))
    } else if bind.starts_with(":::") || bind.starts_with("[::]:") {
        let port = bind.rsplit(':').next().unwrap_or("8420");
        format!("http://127.0.0.1:{port}")
    } else {
        format!("http://{bind}")
    }
}

/// Normalize copy-pasted sender labels (e.g. `"[From worker-1 (worker, id=worker-1-abc)]"`,
/// `"worker-1 (worker)"`, `"worker-1 (worker-1-abc, claude, idle)"`, `"id=worker-1-abc"`) into
/// candidate lookup keys without guessing across ambiguous sessions.
fn extract_target_lookup_candidates(raw: &str) -> (Option<String>, Option<String>, Option<String>) {
    let mut s = raw
        .trim()
        .trim_end_matches(':')
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim();
    if s.starts_with('[') && s.ends_with(']') && s.len() >= 2 {
        s = s[1..s.len() - 1].trim();
    }
    if let Some(rest) = s
        .strip_prefix("From ")
        .or_else(|| s.strip_prefix("from "))
    {
        s = rest.trim();
    }

    // 1. Explicit `id=<entity_id>` anywhere in the string (e.g. from `[From Name (role, id=...)]`)
    let mut explicit_id: Option<String> = None;
    let lower = s.to_ascii_lowercase();
    if let Some(pos) = lower.find("id=") {
        let after = &s[pos + 3..];
        let tok: String = after
            .chars()
            .take_while(|c| !matches!(c, ',' | ')' | ']' | '"' | '\'' | ' ' | '\t'))
            .collect();
        let tok = tok.trim();
        if !tok.is_empty() {
            explicit_id = Some(tok.to_string());
        }
    }

    // 2. Trailing parenthetical: `"Name (worker)"` or `"Name (entity-id, claude, idle)"`
    let mut base_name: Option<String> = None;
    let mut paren_first_token: Option<String> = None;
    if let Some(open) = s.rfind('(') {
        if s.ends_with(')') && open > 0 {
            let prefix = s[..open].trim();
            if !prefix.is_empty() {
                base_name = Some(prefix.to_string());
            }
            let inside = s[open + 1..s.len() - 1].trim();
            if let Some(first) = inside.split(',').next().map(str::trim).filter(|t| !t.is_empty()) {
                if !first.contains('=') {
                    paren_first_token = Some(first.to_string());
                }
            }
        }
    }

    (explicit_id, paren_first_token, base_name)
}

/// Resolve a target session within `sessions` by exact `entity_id`, exact `clawtree_session`,
/// exact case-insensitive `name`, copy-pasted `[From ...]` header metadata, or unique
/// case-insensitive substring match.
pub fn resolve_target_session<'a>(
    sessions: &'a [AgentSessionSpec],
    raw_target: &str,
) -> Result<&'a AgentSessionSpec, String> {
    let q = raw_target
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim();
    if q.is_empty() {
        return Err("target session identifier cannot be empty".into());
    }
    let ql = q.to_ascii_lowercase();

    let match_exact_id = |candidate: &str| -> Option<&'a AgentSessionSpec> {
        sessions.iter().find(|s| {
            s.entity_id.eq_ignore_ascii_case(candidate)
                || s.clawtree_session
                    .as_deref()
                    .map(|c| c.eq_ignore_ascii_case(candidate))
                    .unwrap_or(false)
        })
    };

    // 1. Exact entity_id or clawtree_session match
    if let Some(hit) = match_exact_id(q) {
        return Ok(hit);
    }

    // 1b. Extracted `id=<entity_id>` or parenthetical ID from copy-pasted `[From ...]` / list text
    let (explicit_id, paren_first, base_name) = extract_target_lookup_candidates(q);
    if let Some(ref eid) = explicit_id {
        if let Some(hit) = match_exact_id(eid) {
            return Ok(hit);
        }
    }
    if let Some(ref pid_tok) = paren_first {
        if let Some(hit) = match_exact_id(pid_tok) {
            return Ok(hit);
        }
    }

    // 2. Exact display name match (raw or with trailing `(role)` stripped)
    let exact_name_hits: Vec<&AgentSessionSpec> = sessions
        .iter()
        .filter(|s| s.name.trim().eq_ignore_ascii_case(q))
        .collect();
    if exact_name_hits.len() == 1 {
        return Ok(exact_name_hits[0]);
    }
    if exact_name_hits.len() > 1 {
        let names: Vec<String> = exact_name_hits
            .iter()
            .map(|s| format!("{} ({})", s.name, s.entity_id))
            .collect();
        return Err(format!(
            "ambiguous session target '{}' matched multiple sessions: {}",
            q,
            names.join(", ")
        ));
    }
    if let Some(ref stripped) = base_name {
        let stripped_hits: Vec<&AgentSessionSpec> = sessions
            .iter()
            .filter(|s| s.name.trim().eq_ignore_ascii_case(stripped))
            .collect();
        if stripped_hits.len() == 1 {
            return Ok(stripped_hits[0]);
        }
        if stripped_hits.len() > 1 {
            let names: Vec<String> = stripped_hits
                .iter()
                .map(|s| format!("{} ({})", s.name, s.entity_id))
                .collect();
            return Err(format!(
                "ambiguous session target '{}' matched multiple sessions: {}",
                q,
                names.join(", ")
            ));
        }
    }

    // 3. Unique substring match on name / entity_id / clawtree_session
    let matches: Vec<&AgentSessionSpec> = sessions
        .iter()
        .filter(|s| {
            s.name.to_ascii_lowercase().contains(&ql)
                || s.entity_id.to_ascii_lowercase().contains(&ql)
                || s.clawtree_session
                    .as_deref()
                    .map(|c| c.to_ascii_lowercase().contains(&ql))
                    .unwrap_or(false)
        })
        .collect();

    match matches.len() {
        1 => Ok(matches[0]),
        0 => {
            // A bare "not found" is a dead end, and a dead end is what makes an agent guess —
            // which is how a message meant for one session gets typed into another's terminal.
            // The ambiguous branch below already lists what it matched; this one must too.
            //
            // `runtime` is included on purpose. A runtime's own peer list (Claude's `ListAgents`,
            // AGY's equivalent) shows only sessions of that same runtime, so an `agy` target is
            // invisible from a Claude session and reads as "this session does not exist" even
            // while it is alive and working. This list is the whole project, every runtime.
            const MAX_LISTED: usize = 20;
            let mut known: Vec<String> = sessions
                .iter()
                .map(|s| {
                    let status = serde_json::to_value(s.status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_else(|| "unknown".to_string());
                    format!(
                        "{} ({}, {}, {})",
                        s.name.trim(),
                        s.entity_id,
                        runtime_label(&s.runtime),
                        status
                    )
                })
                .collect();
            known.sort();
            if known.is_empty() {
                return Err(format!(
                    "no session matching '{q}' found in this project, which has no other sessions"
                ));
            }
            let total = known.len();
            let shown = known.len().min(MAX_LISTED);
            let mut listed = known[..shown].join(", ");
            if total > shown {
                listed.push_str(&format!(", and {} more", total - shown));
            }
            Err(format!(
                "no session matching '{q}' found in this project. Addressable sessions \
                 (name, entity_id, runtime, status): {listed}"
            ))
        }
        _ => {
            let names: Vec<String> = matches
                .iter()
                .map(|s| format!("{} ({})", s.name, s.entity_id))
                .collect();
            Err(format!(
                "ambiguous session target '{}' matched multiple sessions: {}",
                q,
                names.join(", ")
            ))
        }
    }
}

fn default_orchestrator_runtime(state: &AppState) -> AgentRuntime {
    // Prefer an already-connected provider integration (Claude -> AGY -> Codex)
    for rt in [AgentRuntime::Claude, AgentRuntime::Agy, AgentRuntime::Codex] {
        if let Ok(Some(_)) = state.store.resolve_default_integration_for_runtime(&rt) {
            return rt;
        }
    }
    AgentRuntime::Claude
}

pub fn build_orchestrator_bootstrap_prompt(
    state: &AppState,
    project: &Project,
    sessions: &[AgentSessionSpec],
    extra_instructions: Option<&str>,
) -> String {
    let base = daemon_http_base(state);
    let local_root = resolve_project_local_root(project)
        .1
        .map(|p| p.to_string_lossy().into_owned());
    let notes_dir = local_root
        .as_deref()
        .map(|r| format!("{}/.metrodeck/notes", r.trim_end_matches('/')));

    let mut lines: Vec<String> = vec![
        format!("[MetroDeck Project Orchestrator — {}]", project.name),
        format!("You are the dedicated Project Orchestrator for project \"{}\" (project_id: {}).", project.name, project.id),
        "Your job is to receive incoming tasks, quick-sent notes, or spec items from the operator, inspect the project's active sessions, and feed focused, actionable prompts directly into the right worker session(s) — typing straight into their live Clawtree/tmux terminals (or spawning a new specialized worker session if none fits).".into(),
    ];

    if let Some(root) = local_root {
        lines.push(format!("- Project local root: {root}"));
    }
    if let Some(notes) = notes_dir {
        lines.push(format!("- Project SDD notes vault: {notes}"));
    }

    let workers: Vec<&AgentSessionSpec> = sessions
        .iter()
        .filter(|s| !is_orchestrator_role(&s.role))
        .collect();

    if workers.is_empty() {
        lines.push("- Current worker sessions in project: (none yet — spawn one with orchestrator.spawn_worker when needed)".into());
    } else {
        lines.push("- Current worker sessions in project:".into());
        for w in workers {
            lines.push(format!(
                "  * {} | id={} | runtime={} | role={} | status={:?} | tmux={}",
                w.name,
                w.entity_id,
                runtime_label(&w.runtime),
                w.role,
                w.status,
                tmux_session_name(&w.entity_id, None)
            ));
        }
    }

    lines.push(String::new());
    lines.push("MCP Tools (`metrodeck` server) & Live Daemon API to control sessions in this project:".into());
    lines.push(format!(
        "1. List all sessions & live previews: MCP tool `list_sessions` (or `curl -s {base}/api/v1/projects/{}/orchestrator/sessions`)",
        project.id
    ));
    lines.push(format!(
        "2. Peek a session's recent terminal output: MCP tool `peek_session` (or `curl -s \"{base}/api/v1/projects/{}/orchestrator/peek?target=<name_or_id>&lines=40\"`)",
        project.id
    ));
    lines.push(format!(
        "3. Feed/type a prompt into a session: MCP tool `send_message` (supports `mode: \"queue\"` [default — waits until idle if busy] or `mode: \"steer\"` [force-send immediately, interrupting any in-flight turn]; REST: `curl -s -X POST {base}/api/v1/projects/{}/orchestrator/send -H 'Content-Type: application/json' -d '{{\"target\":\"<name_or_id>\",\"prompt\":\"<actionable prompt>\",\"mode\":\"queue\"}}'`)",
        project.id
    ));
    lines.push(format!(
        "4. Spawn a new worker session in this project: MCP tool `spawn_worker` (or `curl -s -X POST {base}/api/v1/projects/{}/orchestrator/spawn-worker -H 'Content-Type: application/json' -d '{{\"name\":\"<slug>\",\"runtime\":\"claude\",\"role\":\"worker\",\"initial_prompt\":\"...\"}}'`)",
        project.id
    ));
    lines.push("5. Notes vault MCP tools: `notes_list`, `notes_read`, `notes_write`, `notes_check`.".into());
    lines.push(String::new());
    lines.push("Operating protocol:".into());
    lines.push("- Always call `list_sessions` (and `peek_session` if helpful) before routing so you send each task to the session that already owns that area of the codebase.".into());
    lines.push("- Feed concise, self-contained prompts (include relevant file/note paths) directly into the target session(s) via `send_message`.".into());
    lines.push("- Do not do heavy implementation edits yourself unless the operator explicitly asks you to; coordinate, route, and report back cleanly which session(s) you fed.".into());

    if let Some(extra) = extra_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(String::new());
        lines.push(format!("Operator instructions: {extra}"));
    }

    lines.push(String::new());
    lines.push("Acknowledge briefly that you are online as the Project Orchestrator and ready to route prompts.".into());

    lines.join("\n")
}

/// Spawn (or return existing) Project Orchestrator session for `project_id`.
pub async fn spawn_project_orchestrator(
    state: &AppState,
    project_id: &str,
    req: SpawnOrchestratorRequest,
) -> Result<(AgentSessionSpec, bool, i64), String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project not found: {e}"))?;

    let project_sessions: Vec<AgentSessionSpec> = state
        .store
        .list_agent_sessions()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|a| a.project_id.as_deref() == Some(project_id))
        .collect();

    if !req.force_new {
        if let Some(existing) = project_sessions
            .iter()
            .find(|a| is_orchestrator_role(&a.role) && !matches!(a.status, EntityStatus::Stopped))
        {
            let seq = state.store.latest_seq().unwrap_or(0);
            return Ok((existing.clone(), true, seq));
        }
    }

    let runtime = req
        .runtime
        .unwrap_or_else(|| default_orchestrator_runtime(state));
    let orch_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("{} Orchestrator", project.name));

    let bootstrap_prompt = build_orchestrator_bootstrap_prompt(
        state,
        &project,
        &project_sessions,
        req.extra_instructions.as_deref(),
    );

    let (spec, seq) = engine::spawn_agent(
        state,
        SpawnAgentRequest {
            name: orch_name,
            runtime,
            role: "orchestrator".into(),
            host_id: project.default_host_id.clone(),
            infra_id: project.default_infra_id.clone(),
            sandbox_id: None,
            project_id: Some(project.id.clone()),
            integration_id: req.integration_id,
            mcp_ids: Vec::new(),
            workspace_seed: project.workspace_seed.clone(),
            initial_prompt: Some(bootstrap_prompt),
            yolo: false,
            permission_mode: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            transport: Default::default(),
            worktree_mode: metrodeck_protocol::WorktreeMode::Shared,
            worktree_branch: None,
            shared_worktree_agent_id: None,
        },
    )
    .await?;

    Ok((spec, false, seq))
}

/// List all sessions belonging to `project_id` with live tmux preview snippets for routing.
pub async fn list_project_orchestrator_sessions(
    state: &AppState,
    project_id: &str,
) -> Result<Vec<OrchestratorSessionSummary>, String> {
    let _ = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project not found: {e}"))?;

    let sessions: Vec<AgentSessionSpec> = state
        .store
        .list_agent_sessions()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|a| a.project_id.as_deref() == Some(project_id))
        .collect();

    let mut out = Vec::with_capacity(sessions.len());
    for s in sessions {
        let tmux_name = attachable_tmux_session(s.transport, &s.entity_id);
        // No pane means nothing to capture; skipping also spares a subprocess per ACP session on
        // every listing, which is the common case on a fleet of them.
        let preview = match &tmux_name {
            None => None,
            Some(name) => match capture_pane_plain(name).await {
            Ok(raw) => {
                let tail: Vec<&str> = raw
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                if tail.is_empty() {
                    None
                } else {
                    let joined = tail.join(" | ");
                    Some(joined.chars().take(240).collect())
                }
            }
                Err(_) => None,
            },
        };

        out.push(OrchestratorSessionSummary {
            is_orchestrator: is_orchestrator_role(&s.role),
            entity_id: s.entity_id,
            name: s.name,
            role: s.role,
            runtime: runtime_label(&s.runtime),
            status: s.status,
            transport: transport_label(s.transport),
            tmux_session: tmux_name,
            clawtree_session: s.clawtree_session,
            recent_preview: preview,
        });
    }

    // Orchestrator first, then working/needs_input, then idle
    out.sort_by_key(|s| (!s.is_orchestrator, s.name.to_ascii_lowercase()));
    Ok(out)
}

/// Peek the last `lines` lines of a target session's live tmux terminal output.
pub async fn orchestrator_peek_session(
    state: &AppState,
    project_id: &str,
    target: &str,
    lines: usize,
) -> Result<Value, String> {
    let sessions: Vec<AgentSessionSpec> = state
        .store
        .list_agent_sessions()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|a| a.project_id.as_deref() == Some(project_id) || a.project_id.is_none())
        .collect();

    let resolved = resolve_target_session(&sessions, target)?;
    let tmux_name = attachable_tmux_session(resolved.transport, &resolved.entity_id);
    let max_lines = lines.clamp(5, 200);
    // An ACP session has no pane, and an empty `output` reads as "it is sitting there quietly"
    // rather than "you are looking at the wrong place".
    let output = match &tmux_name {
        None => String::new(),
        Some(name) => match capture_pane_plain(name).await {
            Ok(raw) => {
                let all: Vec<&str> = raw.lines().collect();
                let start = all.len().saturating_sub(max_lines);
                all[start..].join("\n")
            }
            Err(_) => String::new(),
        },
    };

    Ok(json!({
        "entity_id": resolved.entity_id,
        "name": resolved.name,
        "role": resolved.role,
        "runtime": runtime_label(&resolved.runtime),
        "status": resolved.status,
        "transport": transport_label(resolved.transport),
        "tmux_session": tmux_name,
        "output": output,
        "note": tmux_name.is_none().then(|| {
            "This session runs over ACP and has no terminal. Its conversation is not in tmux; \
             read it with the transcript API instead."
        }),
    }))
}

/// Feed a prompt directly into a target session's live terminal (Clawtree-style direct typing).
pub async fn orchestrator_send_to_session(
    state: &AppState,
    project_id: &str,
    req: OrchestratorSendRequest,
) -> Result<(Value, i64), String> {
    let prompt_trimmed = req.prompt.trim();
    if prompt_trimmed.is_empty() {
        return Err("prompt cannot be empty".into());
    }

    let sessions: Vec<AgentSessionSpec> = state
        .store
        .list_agent_sessions()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|a| a.project_id.as_deref() == Some(project_id) || a.project_id.is_none())
        .collect();

    let target = resolve_target_session(&sessions, &req.target)?;

    if matches!(target.status, EntityStatus::Stopped) {
        return Err(format!(
            "target session '{}' ({}) is stopped and cannot receive messages",
            target.name, target.entity_id
        ));
    }

    let is_self_loop = req
        .from_orchestrator_id
        .as_deref()
        .is_some_and(|from_id| from_id.eq_ignore_ascii_case(&target.entity_id));
    if is_self_loop || (is_orchestrator_role(&target.role) && !req.allow_orchestrator_target) {
        return Err(format!(
            "refusing to route to orchestrator session '{}' ({}); set allow_orchestrator_target=true to override",
            target.name, target.entity_id
        ));
    }

    // Optional note checkpoint so worker session edits are attributed & undoable
    if let Some(note_path) = req.note_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = checkpoint_for_session(
            state,
            &NoteCheckpointRequest {
                project_id: Some(project_id.to_string()),
                path: note_path.to_string(),
                session_name: target.name.clone(),
                session_id: Some(target.entity_id.clone()),
                runtime: Some(runtime_label(&target.runtime)),
            },
        );
    }

    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("routed_by".into(), "project_orchestrator".into());
    metadata.insert("delivery_mode".into(), req.mode.as_str().into());
    if req.mode == MessageDeliveryMode::Steer {
        metadata.insert("immediate".into(), "true".into());
    }
    if let Some(ref orch_id) = req.from_orchestrator_id {
        metadata.insert("orchestrator_entity_id".into(), orch_id.clone());
    }

    // Deliver into target's live tmux / ACP / lock-ai session via unified prompt engine
    let (delivery, seq) = engine::prompt_agent(
        state,
        &target.entity_id,
        PromptAgentRequest {
            prompt: req.prompt.clone(),
            source: Some("orchestrator".into()),
            metadata,
        },
    )
    .await?;

    let delivery_outcome = if delivery.get("queued").and_then(|v| v.as_bool()) == Some(true) {
        "queued"
    } else if delivery.get("deduplicated").and_then(|v| v.as_bool()) == Some(true) {
        "deduplicated"
    } else if delivery
        .get("steered_active_turn")
        .and_then(|v| v.as_bool())
        == Some(true)
        || delivery
            .get("interrupted_active_turn")
            .and_then(|v| v.as_bool())
            == Some(true)
    {
        "steered"
    } else {
        "sent"
    };

    let tmux_name = tmux_session_name(&target.entity_id, None);
    let routed_payload = json!({
        "project_id": project_id,
        "from_orchestrator_id": req.from_orchestrator_id,
        "from_entity_id": req.from_orchestrator_id,
        "target_entity_id": target.entity_id,
        "target_name": target.name,
        "target_runtime": runtime_label(&target.runtime),
        "tmux_session": tmux_name,
        "mode": req.mode.as_str(),
        "delivery_outcome": delivery_outcome,
        "prompt": req.prompt,
        "delivery": delivery,
    });

    let _ = state.store.append_event(
        "orchestrator.routed",
        Some(target.entity_id.clone()),
        Some(project_id.to_string()),
        routed_payload.clone(),
    );

    Ok((routed_payload, seq))
}

/// Spawn a new worker session scoped to `project_id` on behalf of the Project Orchestrator.
pub async fn orchestrator_spawn_worker(
    state: &AppState,
    project_id: &str,
    req: OrchestratorSpawnWorkerRequest,
) -> Result<(AgentSessionSpec, i64), String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project not found: {e}"))?;

    let name = req.name.trim();
    if name.is_empty() {
        return Err("worker session name cannot be empty".into());
    }

    let runtime = req
        .runtime
        .unwrap_or_else(|| default_orchestrator_runtime(state));
    if matches!(runtime, AgentRuntime::Custom(_)) {
        return Err(
            "custom runtimes are not permitted in orchestrator_spawn_worker; allowed runtimes are claude, agy, and codex"
                .into(),
        );
    }
    let role = req
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("worker")
        .to_string();
    let role_lower = role.to_ascii_lowercase();
    if is_orchestrator_role(&role_lower)
        || matches!(
            role_lower.as_str(),
            "admin" | "global_orchestrator" | "global-orchestrator" | "root" | "superuser"
        )
        || role_lower.contains("admin")
        || role_lower.contains("orchestrator")
        || role_lower.contains("coordinator")
    {
        return Err(format!(
            "privileged role '{}' is not permitted in orchestrator_spawn_worker; only worker roles are allowed",
            role
        ));
    }

    let (spec, seq) = engine::spawn_agent(
        state,
        SpawnAgentRequest {
            name: name.to_string(),
            runtime,
            role,
            host_id: project.default_host_id.clone(),
            infra_id: project.default_infra_id.clone(),
            sandbox_id: None,
            project_id: Some(project.id.clone()),
            integration_id: req.integration_id,
            mcp_ids: Vec::new(),
            workspace_seed: project.workspace_seed.clone(),
            initial_prompt: req.initial_prompt,
            yolo: false,
            permission_mode: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            transport: Default::default(),
            worktree_mode: req.worktree_mode,
            worktree_branch: None,
            shared_worktree_agent_id: req.shared_worktree_agent_id,
        },
    )
    .await?;

    let _ = state.store.append_event(
        "orchestrator.spawned_worker",
        Some(spec.entity_id.clone()),
        Some(project.id),
        json!({
            "from_orchestrator_id": req.from_orchestrator_id,
            "worker": spec,
        }),
    );

    Ok((spec, seq))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn sample_session(id: &str, name: &str, role: &str) -> AgentSessionSpec {
        AgentSessionSpec {
            entity_id: id.into(),
            name: name.into(),
            runtime: AgentRuntime::Claude,
            transport: Default::default(),
            role: role.into(),
            host_id: "local-default".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj-1".into()),
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: Some(id.into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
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

    #[test]
    fn an_unresolvable_target_names_the_sessions_that_do_exist() {
        // From a real incident: an agent was handed the id `acme-data-cente-1-70bd666b` and
        // could not resolve it, because the only peer list it had showed its own runtime's
        // sessions and that target is an AGY one. It got a bare "not found", correctly refused to
        // guess (the message was a clearance to touch hardware, and guessing would have started
        // an unrelated agent on it), and the operator had to relay by hand.
        //
        // A dead end is what forces that choice, so the error has to carry the alternatives.
        let mut agy = sample_session("acme-data-cente-1-70bd666b", "DC Worker", "worker");
        agy.runtime = AgentRuntime::Agy;
        agy.status = EntityStatus::Working;
        let list = vec![
            sample_session("acme-data-cente-1-cccd840b", "DC Claude A", "worker"),
            agy,
        ];

        let err = resolve_target_session(&list, "isolated-pops").unwrap_err();
        assert!(
            err.contains("isolated-pops"),
            "the error must repeat what was asked for: {err}"
        );
        // Every session, whatever its runtime — that is the fact the caller was missing.
        assert!(
            err.contains("acme-data-cente-1-70bd666b"),
            "an unresolvable target must list the AGY session too: {err}"
        );
        assert!(
            err.contains("acme-data-cente-1-cccd840b"),
            "and the Claude one: {err}"
        );
        assert!(
            err.contains("agy"),
            "runtime is the detail that explains the invisibility: {err}"
        );
        assert!(err.contains("working"), "status helps pick the live one: {err}");

        // The exact id still resolves — the point is discoverability, not a looser match.
        assert_eq!(
            resolve_target_session(&list, "acme-data-cente-1-70bd666b")
                .unwrap()
                .entity_id,
            "acme-data-cente-1-70bd666b"
        );
    }

    #[test]
    fn an_unresolvable_target_in_an_empty_project_says_so_plainly() {
        // Listing nothing would read as a truncated sentence; say why the list is empty.
        let err = resolve_target_session(&[], "anyone").unwrap_err();
        assert!(err.contains("anyone"), "{err}");
        assert!(
            err.contains("no other sessions"),
            "an empty project needs its own wording: {err}"
        );
    }

    #[test]
    fn a_long_session_list_is_capped_rather_than_dumped() {
        // A busy project should not turn one failed send into a wall of text.
        let list: Vec<_> = (0..40)
            .map(|i| sample_session(&format!("agent-{i:02}"), &format!("Worker {i:02}"), "worker"))
            .collect();
        let err = resolve_target_session(&list, "zzz-nope").unwrap_err();
        assert!(err.contains("and 20 more"), "expected a cap marker: {err}");
        assert!(
            err.matches("agent-").count() <= 21,
            "the list must stay bounded: {err}"
        );
    }

    #[test]
    fn resolves_target_session_by_id_name_and_substring() {
        let list = vec![
            sample_session("orch-1", "Main Orchestrator", "orchestrator"),
            sample_session("agent-fe-1", "Frontend UI", "worker"),
            sample_session("agent-be-2", "Backend API", "worker"),
        ];

        assert_eq!(
            resolve_target_session(&list, "agent-fe-1").unwrap().entity_id,
            "agent-fe-1"
        );
        assert_eq!(
            resolve_target_session(&list, "backend api").unwrap().entity_id,
            "agent-be-2"
        );
        assert_eq!(
            resolve_target_session(&list, "frontend").unwrap().entity_id,
            "agent-fe-1"
        );
        assert!(resolve_target_session(&list, "agent-").is_err()); // ambiguous
        assert!(resolve_target_session(&list, "nonexistent").is_err());
    }

    #[test]
    fn resolve_target_session_handles_copy_pasted_from_headers_and_role_suffixes() {
        let list = vec![
            sample_session("acme-data-cente-1-cccd840b", "DC Claude A", "worker"),
            sample_session("acme-data-cente-1-70bd666b", "DC Worker", "worker"),
            sample_session("dup-1", "Shared Name", "worker"),
            sample_session("dup-2", "Shared Name", "worker"),
        ];

        for copy_pasted in [
            "[From DC Claude A (worker, id=acme-data-cente-1-cccd840b)]",
            "DC Claude A (worker, id=acme-data-cente-1-cccd840b)",
            "id=acme-data-cente-1-cccd840b",
            "\"acme-data-cente-1-cccd840b\"",
            "DC Claude A (worker)",
            "DC Claude A (acme-data-cente-1-cccd840b, claude, idle)",
        ] {
            assert_eq!(
                resolve_target_session(&list, copy_pasted)
                    .unwrap_or_else(|e| panic!("failed to resolve '{copy_pasted}': {e}"))
                    .entity_id,
                "acme-data-cente-1-cccd840b"
            );
        }

        // Duplicate display names must remain ambiguous unless disambiguated by id=
        assert!(resolve_target_session(&list, "Shared Name (worker)").is_err());
        assert_eq!(
            resolve_target_session(&list, "Shared Name (worker, id=dup-2)")
                .unwrap()
                .entity_id,
            "dup-2"
        );
    }

    #[test]
    fn detects_orchestrator_roles() {
        assert!(is_orchestrator_role("orchestrator"));
        assert!(is_orchestrator_role("Orchestrator"));
        assert!(is_orchestrator_role("project-orchestrator"));
        assert!(!is_orchestrator_role("worker"));
    }

    #[test]
    fn message_delivery_mode_parses_steer_and_queue_aliases_and_rejects_unknown() {
        assert_eq!(MessageDeliveryMode::default(), MessageDeliveryMode::Queue);
        for raw in ["", "queue", "Queue", "queued", "wait", "wait_until_idle"] {
            assert_eq!(
                MessageDeliveryMode::parse(raw).unwrap(),
                MessageDeliveryMode::Queue,
                "failed for {raw}"
            );
        }
        for raw in ["steer", "STEER", "force", "force_send", "force-send", "immediate", "interrupt"] {
            assert_eq!(
                MessageDeliveryMode::parse(raw).unwrap(),
                MessageDeliveryMode::Steer,
                "failed for {raw}"
            );
        }
        assert!(MessageDeliveryMode::parse("invalid_mode").is_err());
    }

    #[tokio::test]
    async fn spawn_worker_rejects_privileged_roles_and_custom_runtime() {
        let tmp = std::env::temp_dir().join(format!("ae-orch-sec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: false,
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        let (proj, _) = state
            .store
            .create_project(Project {
                id: "proj-orch-sec".into(),
                name: "Sec".into(),
                description: String::new(),
                category: Default::default(),
                status: Default::default(),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                workspace_seed: None,
                resources: vec![],
                allowed_capabilities: vec![],
                metadata: Default::default(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .unwrap();

        // Custom runtime is rejected
        let err = orchestrator_spawn_worker(
            &state,
            &proj.id,
            OrchestratorSpawnWorkerRequest {
                name: "pwn".into(),
                runtime: Some(AgentRuntime::Custom("/bin/sh".into())),
                role: Some("worker".into()),
                initial_prompt: None,
                integration_id: None,
                from_orchestrator_id: None,
                worktree_mode: Default::default(),
                shared_worktree_agent_id: None,
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("custom runtimes"), "got: {err}");

        // Privileged roles are rejected
        for bad_role in ["admin", "orchestrator", "global_orchestrator", "coordinator"] {
            let err = orchestrator_spawn_worker(
                &state,
                &proj.id,
                OrchestratorSpawnWorkerRequest {
                    name: "esc".into(),
                    runtime: Some(AgentRuntime::Claude),
                    role: Some(bad_role.into()),
                    initial_prompt: None,
                    integration_id: None,
                    from_orchestrator_id: None,
                    worktree_mode: Default::default(),
                    shared_worktree_agent_id: None,
                },
            )
            .await
            .unwrap_err();
            assert!(
                err.contains("privileged role"),
                "expected privileged role rejection for {bad_role}, got: {err}"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod attachable_tmux_tests {
    use super::{attachable_tmux_session, transport_label};
    use metrodeck_protocol::AgentTransport;

    /// Every session advertised a tmux session, including the ones that have none.
    ///
    /// An ACP session is a child of the daemon speaking JSON-RPC over stdio. Checked on a live
    /// fleet: three such sessions each published a `tmux_session` name, and `tmux has-session`
    /// said MISSING for all three. The name was derived, never verified. Agents and operators sent
    /// to look there found nothing, which made "my messages never reach the tmux chat" a true
    /// statement about a conversation that was never in tmux.
    #[test]
    fn an_acp_session_advertises_no_tmux_session() {
        assert_eq!(
            attachable_tmux_session(AgentTransport::Acp, "metrodeck-7-ec209cd4"),
            None
        );
    }

    #[test]
    fn a_tmux_session_still_advertises_its_pane() {
        // The fix must not hide real panes; this is how an agent attaches to a sibling.
        let name = attachable_tmux_session(AgentTransport::default(), "metrodeck-lockai-7406fa3b");
        assert!(name.is_some());
        assert!(
            name.as_deref().unwrap().contains("metrodeck-lockai-7406fa3b"),
            "{name:?}"
        );
    }

    #[test]
    fn the_transport_is_named_so_the_absence_is_explainable() {
        // Without this an agent sees a missing field and cannot tell "no pane" from "old daemon".
        assert_eq!(transport_label(AgentTransport::Acp), "acp");
        assert_eq!(transport_label(AgentTransport::default()), "tmux");
    }

    #[test]
    fn transport_and_tmux_session_always_agree() {
        // The two fields answer the same question twice; disagreeing would be worse than either.
        for transport in [AgentTransport::Acp, AgentTransport::default()] {
            let has_pane = attachable_tmux_session(transport, "agent-1").is_some();
            assert_eq!(
                has_pane,
                transport_label(transport) != "acp",
                "{transport:?} disagrees with itself"
            );
        }
    }
}

/**
 * A fixed, plausible MetroDeck workspace.
 *
 * The point of the mock build is to look at the real UI without a daemon, so the data has to be
 * the shape the real one serves — a handful of projects, sessions across every runtime and
 * status, a transcript with the message kinds that actually render differently, a queue, and
 * enough hosts for the rail to have more than one folder.
 *
 * Deliberately deterministic: no random ids, no `Date.now()` in the body. A preview that looks
 * different on every reload is useless for judging a layout change, and impossible to screenshot
 * against.
 */

/** Fixed clock, so relative timestamps stay put across reloads. */
export const MOCK_NOW = new Date('2026-12-16T14:30:00.000Z');

function at(minutesAgo: number): string {
  return new Date(MOCK_NOW.getTime() - minutesAgo * 60_000).toISOString();
}

export const MOCK_PROJECTS = [
  {
    id: 'proj-metrodeck',
    name: 'MetroDeck',
    description: 'The control plane itself',
    category: 'product',
    created_at: at(60 * 24 * 30),
    updated_at: at(12),
    resources: [],
    metadata: {},
  },
  {
    id: 'proj-homelab',
    name: 'Homelab',
    description: 'Infrastructure and operations',
    category: 'infrastructure',
    created_at: at(60 * 24 * 90),
    updated_at: at(240),
    resources: [],
    metadata: {},
  },
];

/** One session per status worth looking at, spread across runtimes and two hosts. */
export const MOCK_AGENTS = [
  {
    entity_id: 'agent-ui-ux',
    name: 'ui-ux',
    project_id: 'proj-metrodeck',
    host_id: 'local-pc',
    sandbox_id: 'local',
    runtime: 'claude',
    transport: 'acp',
    role: 'worker',
    status: 'working',
    clawtree_session: 'metrodeck-ui-ux',
    mcp_ids: [],
    execution_target: 'native',
    yolo: false,
    created_at: at(400),
    updated_at: at(1),
  },
  {
    entity_id: 'agent-orchestrator',
    name: 'orchestrator',
    project_id: 'proj-metrodeck',
    host_id: 'local-pc',
    sandbox_id: 'local',
    runtime: 'agy',
    transport: 'tmux',
    role: 'orchestrator',
    status: 'idle',
    clawtree_session: 'metrodeck-main',
    mcp_ids: [],
    execution_target: 'native',
    yolo: false,
    created_at: at(900),
    updated_at: at(30),
  },
  {
    entity_id: 'agent-security',
    name: 'security-review',
    project_id: 'proj-metrodeck',
    host_id: 'local-pc',
    sandbox_id: 'local',
    runtime: 'claude',
    transport: 'tmux',
    role: 'worker',
    status: 'needs_input',
    clawtree_session: 'metrodeck-security',
    mcp_ids: [],
    execution_target: 'native',
    yolo: false,
    created_at: at(300),
    updated_at: at(4),
  },
  {
    entity_id: 'agent-builder',
    name: 'nightly-build',
    project_id: 'proj-homelab',
    host_id: 'nuc-01',
    sandbox_id: 'remote',
    runtime: 'codex',
    transport: 'tmux',
    role: 'worker',
    status: 'waiting_on_subagents',
    clawtree_session: 'homelab-build',
    mcp_ids: [],
    execution_target: 'native',
    yolo: false,
    created_at: at(120),
    updated_at: at(2),
  },
  {
    entity_id: 'agent-stale',
    name: 'archive-sweep',
    project_id: 'proj-homelab',
    host_id: 'nuc-01',
    sandbox_id: 'remote',
    runtime: 'agy',
    transport: 'tmux',
    role: 'worker',
    status: 'error',
    clawtree_session: 'homelab-archive',
    mcp_ids: [],
    execution_target: 'native',
    yolo: false,
    created_at: at(1500),
    updated_at: at(180),
  },
];

/** Every message kind that renders differently, so a style change can be judged on all of them. */
export const MOCK_TRANSCRIPT = [
  {
    id: 'm-1',
    role: 'user',
    text: 'Have a look at the queue supervisor and tell me whether the drain guard is right.',
    created_at: at(40),
    queued: false,
    images: [],
  },
  {
    id: 'm-2',
    role: 'assistant',
    text: "Reading it now. The guard requires two consecutive idle observations before dispatching, which is there to avoid the status flap at the end of a turn.\n\nThe part worth questioning is `NeedsInput`: it is deliberately excluded, because a queued prompt is not an answer to a trust dialog.",
    thinking: 'Checking whether the settle window is load-bearing or incidental.',
    created_at: at(39),
    queued: false,
    images: [],
    tool_calls: [
      { id: 't-1', name: 'Read', input_preview: 'crates/metrodeck-server/src/queue_supervisor.rs', status: 'ok' },
      { id: 't-2', name: 'Grep', input_preview: 'should_drain_queue_now', status: 'ok' },
    ],
  },
  {
    id: 'm-3',
    role: 'user',
    text: 'Good. Now show me the test that covers the settle window.',
    created_at: at(20),
    queued: false,
    images: [],
  },
  {
    id: 'm-4',
    role: 'assistant',
    text: 'Here it is:\n\n```rust\n#[test]\nfn idle_must_settle_before_anything_is_dispatched() {\n    for passes in 0..QUEUE_DRAIN_IDLE_PASSES {\n        assert!(!should_drain_queue_now(&input));\n    }\n}\n```\n\nIt walks every value below the threshold rather than checking one, so an off-by-one cannot slip through.',
    created_at: at(19),
    queued: false,
    images: [],
  },
  {
    id: 'm-5',
    role: 'error',
    text: 'Failed to deliver prompt to live tmux session: no agent CLI is running',
    created_at: at(8),
    queued: false,
    images: [],
  },
];

/** A couple of prompts parked behind the running turn, so the queue tray has something in it. */
export const MOCK_QUEUE = [
  {
    id: 'q-1',
    agent_id: 'agent-ui-ux',
    prompt: 'After this, run the full workspace tests and report only the failures.',
    source: 'workspace',
    created_at: at(6),
  },
  {
    id: 'q-2',
    agent_id: 'agent-ui-ux',
    prompt: 'Then open a PR with the changelog entry.',
    source: 'workspace',
    created_at: at(5),
  },
];

export const MOCK_HOSTS = [
  {
    id: 'local-pc',
    name: 'workstation',
    mode: 'local',
    endpoint: 'http://127.0.0.1:8420',
    status: 'online',
    created_at: at(60 * 24 * 200),
    updated_at: at(1),
  },
  {
    id: 'nuc-01',
    name: 'nuc-01',
    mode: 'remote',
    endpoint: 'http://10.0.0.21:8420',
    status: 'online',
    created_at: at(60 * 24 * 120),
    updated_at: at(3),
  },
];

export const MOCK_VERSION_INFO = {
  version: '0.2.41',
  git_sha: 'mockbuild',
  git_branch: 'main',
  build_profile: 'release',
  build_time: MOCK_NOW.toISOString(),
};

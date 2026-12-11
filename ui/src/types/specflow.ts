export type SpecFlowStatus =
  | 'needs_input'
  | 'ready_review'
  | 'chewing'
  | 'draft'
  | 'completed';

export type SpecFlowRoutingPolicy = 'auto_warm' | 'reuse_only' | 'spawn_fresh' | 'pinned';

export interface SpecFlowRoutingPrefs {
  router_model: string;
  policy: SpecFlowRoutingPolicy;
  pinned_agent_id?: string | null;
  explore_model: string;
  build_model: string;
}

export interface SpecFlowAgentMeta {
  domain: string;
  specialty: string;
  auto_route: boolean;
}

export interface SpecFlowDomainMemory {
  id: string;
  domain: string;
  files: string;
  items: string[];
}

export interface SpecFlowDeterministicTest {
  id: string;
  name: string;
  cmd: string;
  status: 'pass' | 'fail' | 'running' | 'pending';
  claim: string;
  last_output?: string | null;
  updated_at?: string | null;
}

export interface SpecFlowCommentAnchor {
  quote_exact?: string | null;
  prefix?: string | null;
  suffix?: string | null;
  line_hint?: number | null;
}

export interface SpecFlowCommentMessage {
  role: 'agent' | 'user';
  text: string;
  author?: string | null;
  created_at?: string | null;
}

export interface SpecFlowCommentCard {
  id: string;
  agent_id?: string | null;
  agent_name: string;
  model?: string | null;
  machine?: string | null;
  anchor: SpecFlowCommentAnchor;
  anchor_label: string;
  needs_user: boolean;
  resolved: boolean;
  agent_state: 'waiting' | 'deciding' | 'acting' | 'resolved';
  messages: SpecFlowCommentMessage[];
  created_at: string;
  updated_at: string;
}

export interface SpecFlowAutoUpdate {
  id: string;
  kind: 'doc' | 'memory' | 'context';
  domain?: string | null;
  summary: string;
  detail: string;
  prev_content?: string | null;
  at: string;
}

export interface SpecFlowSpecMeta {
  status: SpecFlowStatus;
  archived: boolean;
  shipped_at?: string | null;
  owned_globs?: string | null;
  verify_cmd?: string | null;
  last_verify?: string | null;
  last_explored_content: string;
  last_explored_at?: string | null;
  last_explore_summary?: string | null;
  linked_agent_ids: string[];
  deterministic_tests: SpecFlowDeterministicTest[];
  comments: SpecFlowCommentCard[];
  auto_updates: SpecFlowAutoUpdate[];
}

export interface SpecFlowState {
  version: number;
  schema_version?: number;
  min_reader_version?: number;
  revision: number;
  updated_at?: string;
  routing_prefs: SpecFlowRoutingPrefs;
  agent_meta: Record<string, SpecFlowAgentMeta>;
  domain_memory: SpecFlowDomainMemory[];
  specs: Record<string, SpecFlowSpecMeta>;
}

export interface SpecFlowStateResponse {
  ok: boolean;
  project_id?: string | null;
  root_dir: string;
  revision: number;
  state: SpecFlowState;
}

export interface SpecFlowCommentMutationRequest {
  project_id?: string | null;
  spec_path: string;
  action: 'open' | 'reply' | 'close';
  comment_id?: string | null;
  agent_id?: string | null;
  agent_name?: string | null;
  model?: string | null;
  machine?: string | null;
  role?: 'agent' | 'user';
  text?: string | null;
  quote_exact?: string | null;
  prefix?: string | null;
  suffix?: string | null;
  line_hint?: number | null;
  needs_user?: boolean;
}

export interface SpecFlowMemorySaveRequest {
  project_id?: string | null;
  domain: string;
  item: string;
  files?: string | null;
  spec_path?: string | null;
}

export interface SpecFlowContextResponse {
  ok: boolean;
  spec_path: string;
  context_path: string;
  exists: boolean;
  content: string;
  abs_path?: string | null;
  updated_at?: string | null;
  version_count?: number;
}

export interface SpecFlowContextWriteRequest {
  project_id?: string | null;
  spec_path: string;
  content: string;
  mode?: 'replace' | 'append';
  author_kind?: string | null;
  author_label?: string | null;
  summary?: string | null;
  base_version?: number | null;
}

export interface SpecDiffEntry {
  kind: 'checked' | 'checked_new' | 'unchecked' | 'added' | 'removed';
  raw: string;
  text: string;
}

export interface SpecChecklistGroup {
  heading: string;
  items: Array<{
    lineIndex: number;
    text: string;
    checked: boolean;
    raw: string;
  }>;
}

export interface SpecRouteReceipt {
  agentId: string;
  agentName: string;
  runtime: string;
  model: string;
  machineLabel: string;
  reason: string;
  spawned: boolean;
  promptPreview: string;
  at: string;
}

export interface QuickAskItem {
  id: string;
  q: string;
  domains: string[];
  a: string;
  agentId?: string | null;
  agentName?: string | null;
  at: string;
}

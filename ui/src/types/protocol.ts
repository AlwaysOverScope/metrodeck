// ============================================================================
// 1:1 TypeScript wire mirrors of Rust `crates/ae-protocol/src/*.rs`
// ============================================================================

export type JsonValue =
  | string
  | number
  | boolean
  | null
  | unknown[]
  | Record<string, unknown>;

// ----------------------------------------------------------------------------
// entity.rs
// ----------------------------------------------------------------------------

export type EntityKind =
  | 'host'
  | 'infra'
  | 'ups'
  | 'sandbox'
  | 'agent'
  | 'project'
  | 'task'
  | 'tool'
  | 'person'
  | 'device'
  | { custom: string };

export type EntityStatus =
  | 'unknown'
  | 'provisioning'
  | 'active'
  | 'idle'
  | 'working'
  | 'waiting_on_subagents'
  | 'needs_input'
  | 'degraded'
  | 'stopped'
  | 'error';

export interface Entity {
  id: string;
  kind: EntityKind;
  name: string;
  status: EntityStatus;
  parent_id?: string | null;
  labels: Record<string, string>;
  attributes: JsonValue;
  granted_capabilities: string[];
  created_at: string;
  updated_at: string;
}

export interface UpsertEntityRequest {
  id?: string | null;
  kind: EntityKind;
  name: string;
  status?: EntityStatus;
  parent_id?: string | null;
  labels?: Record<string, string>;
  attributes?: JsonValue;
}

export type AgentRuntime = 'agy' | 'claude' | 'codex' | { custom: string };

export type SessionExecutionTarget = 'native' | 'windows' | 'wsl';

export interface HostEnvironmentCapabilities {
  daemon_os: string;
  current_wsl_distro?: string | null;
  windows_interop_available: boolean;
  windows_shell?: string | null;
  windows_clis: Record<string, string | null>;
  wsl_clis?: Record<string, string | null>;
  windows_cli_auth?: Record<string, boolean>;
  wsl_cli_auth?: Record<string, boolean>;
  local_cli_auth?: Record<string, boolean>;
  wsl_available: boolean;
  wsl_distros: string[];
  supported_targets: SessionExecutionTarget[];
}

export type AgentGoalStatus = 'active' | 'paused' | 'completed' | 'failed' | 'cancelled';

export interface AgentGoalState {
  id: string;
  objective: string;
  criteria?: string | null;
  status: AgentGoalStatus;
  iteration: number;
  max_iterations: number;
  delay_secs: number;
  started_at: string;
  updated_at: string;
  last_summary?: string | null;
}

export interface AgentBackgroundShell {
  id: string;
  pid: number;
  command: string;
  status: string;
  tmux_window?: string | null;
  output_preview?: string | null;
}

export interface AgentSubagentInfo {
  id: string;
  name: string;
  kind: string;
  status: string;
  summary?: string | null;
  updated_at?: string | null;
  /**
   * Whether the session is still waiting on this subagent.
   *
   * `status` cannot answer that: for a transcript-derived subagent it means "written to
   * recently", so one that finished a second ago still reads `running`. The daemon applies the
   * `end_turn` marker and a silence bound and reports the verdict here. Absent on older daemons,
   * where callers fall back to `status`.
   */
  outstanding?: boolean;
}

export interface AgentBackgroundActivity {
  agent_id: string;
  shells: AgentBackgroundShell[];
  subagents: AgentSubagentInfo[];
  active_count: number;
}

export interface InteractivePromptInfo {
  kind: string;
  prompt_text: string;
  options: string[];
  tool_name?: string | null;
}

export interface AgentActivityInfo {
  kind: string;
  label: string;
  detail?: string | null;
}

export type AgentTransport = 'tmux' | 'acp';

export type WorktreeMode = 'isolated' | 'shared';

export interface AgentSessionSpec {
  entity_id: string;
  name?: string;
  runtime: AgentRuntime;
  transport?: AgentTransport;
  role: string;
  host_id: string;
  sandbox_id: string;
  lockai_session_id?: string | null;
  conversation_id?: string | null;
  project_id?: string | null;
  integration_id?: string | null;
  mcp_ids?: string[];
  clawtree_session?: string | null;
  worktree_mode?: WorktreeMode;
  worktree_path?: string | null;
  worktree_branch?: string | null;
  shared_worktree_agent_id?: string | null;
  infra_id?: string | null;
  environment_id?: string | null;
  execution_target?: SessionExecutionTarget;
  execution_distro?: string | null;
  model?: string | null;
  effort?: string | null;
  yolo?: boolean;
  permission_mode?: string | null;
  active_goal?: AgentGoalState | null;
  status: EntityStatus;
  /**
   * When the session was first created. Absent for sessions stored before the daemon recorded it,
   * which the rail treats as older than any known timestamp rather than as unknown.
   */
  created_at?: string | null;
  updated_at: string;
}

export interface SpawnAgentRequest {
  name: string;
  runtime: AgentRuntime;
  role?: string;
  host_id?: string | null;
  sandbox_id?: string | null;
  project_id?: string | null;
  integration_id?: string | null;
  mcp_ids?: string[];
  infra_id?: string | null;
  workspace_seed?: string | null;
  initial_prompt?: string | null;
  yolo?: boolean;
  permission_mode?: string | null;
  execution_target?: SessionExecutionTarget;
  execution_distro?: string | null;
  model?: string | null;
  effort?: string | null;
  transport?: AgentTransport;
  worktree_mode?: WorktreeMode;
  worktree_branch?: string | null;
  shared_worktree_agent_id?: string | null;
}

export interface PromptAgentRequest {
  prompt: string;
  source?: string | null;
  metadata?: Record<string, string>;
}

// ----------------------------------------------------------------------------
// project.rs
// ----------------------------------------------------------------------------

export type ProjectStatus = 'active' | 'paused' | 'completed' | 'archived';

export type ProjectResourceKind =
  | 'github_repo'
  | 'gitlab_repo'
  | 'git_repo'
  | 'lock_ai_host'
  | 'lock_ai_sandbox'
  | 'tool'
  | 'url'
  | { custom: string };

export interface ProjectResource {
  id: string;
  kind: ProjectResourceKind;
  label: string;
  target: string;
  metadata?: Record<string, string>;
}

export interface LinkProjectResourceRequest {
  kind: ProjectResourceKind;
  label: string;
  target: string;
  metadata?: Record<string, string>;
}

export interface Project {
  id: string;
  name: string;
  description: string;
  category: string;
  status: ProjectStatus;
  workspace_seed?: string | null;
  default_host_id?: string | null;
  default_infra_id?: string | null;
  infra_bindings?: ProjectInfraBinding[];
  allowed_capabilities: string[];
  resources?: ProjectResource[];
  metadata: Record<string, string>;
  created_at: string;
  updated_at: string;
}

export interface CreateProjectRequest {
  name: string;
  description?: string;
  category?: string;
  workspace_seed?: string | null;
  default_host_id?: string | null;
  allowed_capabilities?: string[];
  resources?: ProjectResource[];
  metadata?: Record<string, string>;
  git?: ProjectGitSetup | null;
}

export interface ProjectTeardownSummary {
  agents_stopped: number;
  agents_deleted: number;
  tmux_sessions_killed: number;
  remote_environments_destroyed: number;
  goals_cancelled: number;
  queues_cleared: number;
  vm_terminals_closed: number;
  browser_tabs_closed: number;
  approvals_closed: number;
  secrets_deleted: number;
  secrets_unshared: number;
}

export interface CloseProjectResourcesResponse {
  ok: boolean;
  project_id: string;
  teardown: ProjectTeardownSummary;
  seq: number;
}

export interface DeleteProjectResponse {
  ok: boolean;
  deleted_project_id: string;
  name: string;
  teardown: ProjectTeardownSummary;
  seq: number;
}

export interface BreadcrumbItem {
  name: string;
  rel_path: string;
}

export interface DiscoveredRepo {
  name: string;
  rel_path: string;
  abs_path: string;
  is_worktree: boolean;
  is_bare_container: boolean;
  branch?: string | null;
  remote_url?: string | null;
}

export interface FsEntry {
  name: string;
  rel_path: string;
  kind: 'dir' | 'file' | 'symlink';
  size_bytes?: number | null;
  is_git_repo: boolean;
  is_worktree: boolean;
  git_branch?: string | null;
  child_count?: number | null;
  modified_at?: string | null;
}

export interface FilePreviewResponse {
  name: string;
  rel_path: string;
  size_bytes: number;
  is_binary: boolean;
  truncated: boolean;
  content: string;
}

export interface ProjectWorkspaceInfo {
  project_id: string;
  project_name: string;
  is_local: boolean;
  exists: boolean;
  local_path?: string | null;
  notes_dir?: string | null;
  workspace_seed?: string | null;
  current_subpath: string;
  breadcrumbs: BreadcrumbItem[];
  repos: DiscoveredRepo[];
  entries: FsEntry[];
  readme?: FilePreviewResponse | null;
}

export interface CodeRepoSummary {
  id: string;
  name: string;
  abs_path: string;
  is_git_repo: boolean;
  branch?: string | null;
  dirty_count: number;
}

export interface CodeFileItem {
  rel_path: string;
  name: string;
  size_bytes?: number | null;
  git_status?: string | null;
}

export interface TouchedCodeFile {
  rel_path: string;
  status: string;
  staged: boolean;
  unstaged: boolean;
  insertions: number;
  deletions: number;
  commit_sha?: string | null;
  commit_subject?: string | null;
}

export interface ProjectCodeOverview {
  project_id: string;
  project_name: string;
  repos: CodeRepoSummary[];
  active_repo_id?: string | null;
  active_repo_name?: string | null;
  active_repo_branch?: string | null;
  active_repo_path?: string | null;
  working_changes: TouchedCodeFile[];
  recent_changes: TouchedCodeFile[];
  files: CodeFileItem[];
  total_files: number;
  truncated: boolean;
}

export interface CodeFileDiffResponse {
  repo_id: string;
  rel_path: string;
  scope: string;
  commit_sha?: string | null;
  diff: string;
  truncated: boolean;
}

export interface NoteTreeEntry {
  name: string;
  rel_path: string;
  abs_path: string;
  kind: 'folder' | 'file';
  updated_at?: string | null;
}

export interface NotesTreeResponse {
  project_id?: string | null;
  root_dir: string;
  entries: NoteTreeEntry[];
}

export interface NoteFileResponse {
  rel_path: string;
  abs_path: string;
  root_dir: string;
  content: string;
  updated_at?: string | null;
  version_count?: number;
  latest_author_kind?: string | null;
  latest_author_label?: string | null;
}

export interface NoteDiffLine {
  kind: 'same' | 'add' | 'del';
  old_line?: number | null;
  new_line?: number | null;
  text: string;
}

export interface NoteVersionItem {
  version_id: string;
  rel_path: string;
  created_at: string;
  author_kind: 'user' | 'session' | 'external' | 'restore' | 'checkpoint' | string;
  author_label: string;
  session_id?: string | null;
  runtime?: string | null;
  summary: string;
  added_lines: number;
  removed_lines: number;
  diff_lines: NoteDiffLine[];
}

export interface NoteHistoryResponse {
  rel_path: string;
  versions: NoteVersionItem[];
}

export type TaskStatus =
  | 'todo'
  | 'queued'
  | 'in_progress'
  | 'waiting_approval'
  | 'blocked'
  | 'done'
  | 'cancelled';

export type TaskPriority = 'low' | 'normal' | 'high' | 'urgent';

export interface TaskItem {
  id: string;
  project_id: string;
  title: string;
  description: string;
  status: TaskStatus;
  priority: TaskPriority;
  assignee_entity_id?: string | null;
  tags: string[];
  due_at?: string | null;
  created_at: string;
  updated_at: string;
}

export interface CreateTaskRequest {
  project_id: string;
  title: string;
  description?: string;
  priority?: TaskPriority;
  assignee_entity_id?: string | null;
  tags?: string[];
  due_at?: string | null;
}

export interface UpdateTaskRequest {
  title?: string;
  description?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  assignee_entity_id?: string | null;
  tags?: string[];
}

// ----------------------------------------------------------------------------
// infra.rs
// ----------------------------------------------------------------------------

export type InfraKind =
  | 'homelab_host'
  | 'proxmox_node'
  | 'proxmox_vm'
  | 'docker_host'
  | 'digital_ocean_droplet'
  | 'cloud_vm'
  | 'ups'
  | 'nas'
  | 'network_device'
  | 'sensor'
  | { custom: string };

export type HealthState = 'healthy' | 'warning' | 'critical' | 'offline' | 'unknown';

export interface UpsTelemetry {
  status: string; // "OL" | "OB" | "OB LB" | "CHRG"
  battery_charge_pct?: number | null;
  battery_runtime_sec?: number | null;
  load_pct?: number | null;
  input_voltage?: number | null;
  output_watts?: number | null;
}

export interface DiskTelemetry {
  mount_point: string;
  device?: string | null;
  fs_type?: string | null;
  used_gb: number;
  total_gb: number;
  read_mb_s?: number | null;
  write_mb_s?: number | null;
  io_util_pct?: number | null;
  is_db_disk?: boolean;
}

export interface ComputeTelemetry {
  cpu_usage_pct?: number | null;
  memory_used_mb?: number | null;
  memory_total_mb?: number | null;
  disk_used_gb?: number | null;
  disk_total_gb?: number | null;
  temperature_c?: number | null;
  uptime_sec?: number | null;
  active_vms?: number | null;
  disks?: DiskTelemetry[];
  io_pressure_avg10_pct?: number | null;
  db_latency_ms?: number | null;
  db_size_mb?: number | null;
  event_loop_stall_ms?: number | null;
}

export interface InfraTelemetryIngest {
  node_id: string;
  name: string;
  kind: InfraKind;
  health?: HealthState | null;
  compute?: ComputeTelemetry | null;
  ups?: UpsTelemetry | null;
  labels?: Record<string, string>;
  extra?: JsonValue;
}

export interface InfraSnapshot {
  node_id: string;
  name: string;
  kind: InfraKind;
  health: HealthState;
  compute?: ComputeTelemetry | null;
  ups?: UpsTelemetry | null;
  labels: Record<string, string>;
  extra?: JsonValue;
  alerts: string[];
  observed_at: string;
}

export interface DashboardOverview {
  server_time: string;
  latest_seq: number;
  infra_nodes: InfraSnapshot[];
  pending_approvals: number;
  active_agents: number;
  active_projects: number;
  open_tasks: number;
  registered_tools: number;
}

// ----------------------------------------------------------------------------
// policy.rs
// ----------------------------------------------------------------------------

export type PolicyEffect = 'deny' | 'require_approval' | 'allow';

export interface PermissionRule {
  id: string;
  subject: string;
  capability: string;
  effect: PolicyEffect;
  expires_at?: string | null;
  reason: string;
}

export interface PolicyDecision {
  effect: PolicyEffect;
  matched_rule_id: string | null;
  reason: string;
}

export type ApprovalKind =
  | 'lock_ai_permission'
  | 'lock_ai_feature_or_tool'
  | 'tool_action_review'
  | 'tool_permission_grant'
  | 'code_review'
  | 'user_question'
  | 'suggestion'
  | 'access_request'
  | 'extension_install'
  | 'compute_access'
  | { custom: string };

export type ApprovalStatus =
  | 'pending'
  | 'approved'
  | 'denied'
  | 'fulfilled'
  | 'expired';

export type CodeReviewAction = 'create_pr' | 'merge_and_push' | 'push_branch' | 'merge_local';

export type ApprovalContinuation =
  | {
      type: 'invoke_tool';
      tool_name: string;
      args: JsonValue;
    }
  | {
      type: 'approve_lock_ai_request';
      host_id: string;
      request_id: string;
      ttl_seconds?: number | null;
    }
  | {
      type: 'grant_permission';
      subject: string;
      capability: string;
      ttl_seconds?: number | null;
    }
  | {
      type: 'complete_code_review';
      project_id: string;
      repo_path: string;
      branch: string;
      base_branch: string;
      action: CodeReviewAction | string;
      title: string;
      summary: string;
    }
  | {
      type: 'answer_user_question';
      agent_id: string;
    }
  | {
      type: 'create_suggestion_pr';
      project_id?: string | null;
      repo_url?: string | null;
      title: string;
      body: string;
      branch_name?: string | null;
      file_path?: string | null;
      patch_or_script?: string | null;
    }
  | {
      type: 'grant_resource_access';
      resource_kind: string;
      target: string;
      scope?: string | null;
      runtime?: string | null;
      ttl_seconds?: number | null;
    }
  | {
      type: 'install_extension';
      catalog_id?: string | null;
      manifest_url?: string | null;
      name?: string | null;
    };

export interface ToolAllowRule {
  id: string;
  scope: string;
  runtime: string;
  tool_pattern: string;
  created_at: string;
}

export interface CodeReviewFileStat {
  path: string;
  status: string;
  insertions: number;
  deletions: number;
}

export interface CodeReviewCommitSummary {
  sha: string;
  short_sha: string;
  subject: string;
  author: string;
  date: string;
}

export interface CodeReviewPreview {
  kind: 'code_review';
  project_id: string;
  repo_path: string;
  repo_name: string;
  branch: string;
  base_branch: string;
  head_sha: string;
  has_remote: boolean;
  remote_url?: string | null;
  action: CodeReviewAction | string;
  session_id?: string | null;
  session_name?: string | null;
  commit_count: number;
  commits: CodeReviewCommitSummary[];
  files_changed: CodeReviewFileStat[];
  total_insertions: number;
  total_deletions: number;
  diff_patch: string;
  diff_truncated: boolean;
  approval_url?: string | null;
  review_url?: string | null;
}

export interface VsCodeStatusResponse {
  ok: boolean;
  desktop_available: boolean;
  desktop_binary?: string | null;
  web_available: boolean;
  web_running: boolean;
  web_ready?: boolean;
  web_status_message?: string | null;
  web_backend?: string | null;
  web_url?: string | null;
  folder_url?: string | null;
  project_path?: string | null;
  wsl_distro?: string | null;
  vscode_uri?: string | null;
}

export interface SubmitCodeReviewRequest {
  project_id?: string | null;
  agent_id?: string | null;
  agent_name?: string | null;
  title?: string | null;
  summary?: string | null;
  branch_name?: string | null;
  base_branch?: string | null;
  commit_message?: string | null;
  repo_subpath?: string | null;
  action?: CodeReviewAction | string | null;
}

export interface ApprovalItem {
  id: string;
  kind: ApprovalKind;
  title: string;
  summary: string;
  status: ApprovalStatus;
  requester_entity_id?: string | null;
  project_id?: string | null;
  target?: string | null;
  preview: Record<string, unknown> | JsonValue;
  on_approve_action?: ApprovalContinuation | null;
  decision_note?: string | null;
  decided_by?: string | null;
  execution_result?: JsonValue | null;
  created_at: string;
  updated_at: string;
  expires_at?: string | null;
}

export interface DecideApprovalRequest {
  approve: boolean;
  note?: string | null;
  decided_by?: string | null;
  override_args?: JsonValue | null;
}

// ----------------------------------------------------------------------------
// tools.rs
// ----------------------------------------------------------------------------

export type ToolTransport = 'http' | 'unix' | 'exec' | 'builtin';

export interface DeclaredToolPermissions {
  lockai_capabilities: string[];
  required_domains: string[];
  required_secrets: string[];
  requires_operator_opt_in: boolean;
}

export interface ReviewWorkflowSpec {
  follow_up_tool: string;
  review_title: string;
  notify_priority: string;
}

export interface CompatibilityRequirements {
  min_daemon_version?: string | null;
  max_daemon_version?: string | null;
  protocol_version?: number | null;
  uses_apis: string[];
  min_sdk_version?: string | null;
}

export type CompatibilityState = 'compatible' | 'auto_upgrade_available' | 'incompatible';

export interface CompatibilityReport {
  state: CompatibilityState;
  compatible: boolean;
  target_daemon_version: string;
  target_protocol_version: number;
  reasons: string[];
  missing_apis: string[];
  auto_upgrade_version?: string | null;
  auto_upgrade_source?: string | null;
}

export interface DaemonCompatProfile {
  daemon_version: string;
  protocol_version: number;
  supported_apis: string[];
}

export interface ExtensionCompatibilityAction {
  id: string;
  name: string;
  kind: ExtensionKind;
  current_version: string;
  uses_apis: string[];
  min_daemon_version?: string | null;
  max_daemon_version?: string | null;
  protocol_version?: number | null;
  extends_core: string[];
  enabled_before: boolean;
  enabled_after: boolean;
  action_taken:
    | 'kept'
    | 'would_upgrade'
    | 'upgraded'
    | 'would_disable'
    | 'disabled'
    | 'already_disabled'
    | 're_enabled'
    | string;
  upgraded_to?: string | null;
  report: CompatibilityReport;
}

export interface ToolCompatibilityAction {
  name: string;
  provider_id: string;
  version: string;
  uses_apis: string[];
  min_daemon_version?: string | null;
  max_daemon_version?: string | null;
  protocol_version?: number | null;
  enabled_before: boolean;
  enabled_after: boolean;
  action_taken:
    | 'kept'
    | 'would_disable'
    | 'disabled'
    | 'already_disabled'
    | 're_enabled'
    | string;
  report: CompatibilityReport;
}

export interface CompatibilitySummary {
  total_checked: number;
  compatible_count: number;
  auto_upgraded_count: number;
  auto_disabled_count: number;
  already_disabled_count: number;
  re_enabled_count: number;
}

export interface CompatibilityReconciliationResult {
  target: DaemonCompatProfile;
  applied: boolean;
  extensions: ExtensionCompatibilityAction[];
  tools: ToolCompatibilityAction[];
  summary: CompatibilitySummary;
}

export interface SelfTestScenarioResult {
  id: string;
  title: string;
  passed: boolean;
  expected: string;
  actual: string;
  uses_apis: string[];
}

export interface CompatibilitySelfTestReport {
  ok: boolean;
  duration_ms: number;
  simulated_target: DaemonCompatProfile;
  scenarios: SelfTestScenarioResult[];
}

export interface SimulateCompatibilityRequest {
  target_daemon_version?: string | null;
  target_protocol_version?: number | null;
  supported_apis?: string[] | null;
  removed_apis?: string[];
  apply?: boolean;
  fetch_remote?: boolean;
}

export interface ToolDefinition {
  name: string;
  provider_id: string;
  version?: string;
  category: string;
  description: string;
  args_hint: string;
  transport: ToolTransport;
  endpoint: string;
  args: string[];
  auth_token?: string | null;
  timeout_ms: number;
  default_effect: PolicyEffect;
  expose_to_lockai: boolean;
  declared_permissions: DeclaredToolPermissions;
  review_workflow?: ReviewWorkflowSpec | null;
  compatibility?: CompatibilityRequirements;
  compatibility_report?: CompatibilityReport | null;
  auto_disabled_reason?: string | null;
  enabled: boolean;
  metadata: Record<string, string>;
  registered_at: string;
}

export interface ToolInvokeRequest {
  tool_name: string;
  requester_entity_id?: string | null;
  project_id?: string | null;
  args: JsonValue;
  metadata?: Record<string, string>;
}

export interface ToolInvokeResponse {
  ok: boolean;
  result?: JsonValue | null;
  error?: string | null;
  approval_id?: string | null;
  awaiting_review: boolean;
}

// ----------------------------------------------------------------------------
// lockai.rs (HostSpec / HostRuntimeStatus)
// ----------------------------------------------------------------------------

export type HostProviderKind =
  | 'local'
  | 'docker'
  | 'proxmox'
  | 'ssh'
  | 'digital_ocean'
  | 'cloud_vm';

export interface HostSpec {
  id: string;
  name: string;
  provider: HostProviderKind;
  lockai_endpoint: string;
  default_driver: string;
  multi_tenant_vm: boolean;
  config: Record<string, unknown>;
}

export interface HostRuntimeStatus {
  host_id: string;
  provider: HostProviderKind;
  running: boolean;
  lockai_healthy: boolean;
  endpoint: string;
  detail?: string | null;
  checked_at: string;
}

// ----------------------------------------------------------------------------
// clawtree.rs
// ----------------------------------------------------------------------------

export type ClawtreeStatus =
  | 'idle'
  | 'working'
  | 'needs_input'
  | 'waiting_on_subagents';

export interface ClawtreeSession {
  name: string;
  nickname?: string | null;
  agent: string;
  folder: string;
  status: ClawtreeStatus;
  entity_id?: string | null;
  project_id?: string | null;
}

export interface ClawtreeSendRequest {
  to: string;
  message: string;
  from?: string | null;
}

export interface ClawtreeSendResponse {
  delivered: boolean;
  target: string;
  note: string;
}

// ----------------------------------------------------------------------------
// sync.rs
// ----------------------------------------------------------------------------

export interface ServerEvent {
  seq: number;
  event_id: string;
  event_type: string;
  entity_id?: string | null;
  project_id?: string | null;
  payload: JsonValue;
  created_at: string;
}

export type CommandAction =
  | ({ type: 'upsert_entity' } & UpsertEntityRequest)
  | ({ type: 'create_project' } & CreateProjectRequest)
  | {
      type: 'link_project_resource';
      project_id: string;
      resource: LinkProjectResourceRequest;
    }
  | {
      type: 'unlink_project_resource';
      project_id: string;
      resource_id: string;
    }
  | ({ type: 'create_task' } & CreateTaskRequest)
  | {
      type: 'update_task';
      task_id: string;
      patch: UpdateTaskRequest;
    }
  | ({ type: 'spawn_agent' } & SpawnAgentRequest)
  | {
      type: 'prompt_agent';
      agent_id: string;
      request: PromptAgentRequest;
    }
  | {
      type: 'decide_approval';
      approval_id: string;
      decision: DecideApprovalRequest;
    }
  | {
      type: 'invoke_tool';
      tool_name: string;
      requester_entity_id?: string | null;
      project_id?: string | null;
      args: JsonValue;
    }
  | {
      type: 'clawtree_send';
      to: string;
      message: string;
    };

export interface ClientCommand {
  command_id: string;
  client_id: string;
  queued_at: string;
  action: CommandAction;
}

export interface CommandAck {
  command_id: string;
  ok: boolean;
  deduplicated: boolean;
  result?: JsonValue | null;
  error?: string | null;
  event_seq?: number | null;
  processed_at: string;
}

export interface SyncRequest {
  client_id: string;
  after_seq: number;
  limit: number;
  commands: ClientCommand[];
}

export interface SyncResponse {
  server_time: string;
  acks: CommandAck[];
  events: ServerEvent[];
  latest_seq: number;
  has_more: boolean;
}

export interface NotificationRecord {
  id: string;
  channel: string;
  title: string;
  body: string;
  priority: string;
  approval_id?: string | null;
  data: JsonValue;
  delivered: boolean;
  created_at: string;
}

// ----------------------------------------------------------------------------
// Frontend Sync & UI Helper Types
// ----------------------------------------------------------------------------

export type SyncConnectionState =
  | 'live_sse'
  | 'syncing'
  | 'reconnecting'
  | 'ambiguous_retry'
  | 'offline';

export interface OutboxEntry {
  command: ClientCommand;
  status: 'queued' | 'in_flight' | 'ambiguous_retry' | 'failed';
  attempts: number;
  lastAttemptAt?: string;
  lastError?: string;
  summary: string;
  /** Normalized server URL that owns this command so switching daemons never replays across servers. */
  serverOrigin?: string;
}

export interface HealthResponse {
  ok: boolean;
  service: string;
  version: string;
  latest_seq: number;
  time: string;
  /** True when this core runs in client-only mode (e.g. mobile embedded core) and cannot host local sessions. */
  client_only?: boolean;
  /** True when this core can spawn and host local agent sessions on this machine. */
  can_host_local_sessions?: boolean;
  /** True when served by the in-process Tauri mobile embedded core. */
  embedded_mobile_core?: boolean;
}

// ----------------------------------------------------------------------------
// integrations.rs
// ----------------------------------------------------------------------------

export type AiProviderKind =
  | 'anthropic'
  | 'gemini'
  | 'openai'
  | 'github'
  | 'gitlab'
  | { custom: string };

export type IntegrationAuthMethod = 'cli_oauth' | 'api_key';

export type IntegrationStatus =
  | 'disconnected'
  | 'logging_in'
  | 'connected'
  | 'expired'
  | 'error';

export type LoginFlowStatus =
  | 'starting'
  | 'awaiting_user'
  | 'succeeded'
  | 'failed'
  | 'cancelled';

export interface ProviderIntegration {
  id: string;
  name: string;
  provider: AiProviderKind;
  auth_method: IntegrationAuthMethod;
  status: IntegrationStatus;
  is_default: boolean;
  account_label?: string | null;
  credential_hint?: string | null;
  cli_binary?: string | null;
  default_model?: string | null;
  isolate_from_host_user: boolean;
  supported_runtimes: AgentRuntime[];
  last_verified_at?: string | null;
  last_error?: string | null;
  metadata: Record<string, string>;
  created_at: string;
  updated_at: string;
}

export interface UpsertProviderIntegrationRequest {
  id?: string | null;
  name: string;
  provider: AiProviderKind;
  auth_method?: IntegrationAuthMethod;
  is_default?: boolean;
  cli_binary?: string | null;
  default_model?: string | null;
  supported_runtimes?: AgentRuntime[];
  metadata?: Record<string, string>;
}

export interface StartProviderLoginRequest {
  mode?: string | null;
  email?: string | null;
  hostname?: string | null;
  remote_client?: boolean;
}

export interface SetProviderCredentialsRequest {
  secret?: string;
  external_secret_ref?: string | null;
  account_label?: string | null;
  default_model?: string | null;
  hostname?: string | null;
  git_user_name?: string | null;
  git_user_email?: string | null;
}

export type McpTransportKind = 'stdio' | 'http';

export type McpAccessPolicy = 'all_agents' | 'selective_agents' | 'no_agents';

export interface McpServerIntegration {
  id: string;
  name: string;
  server_key: string;
  description: string;
  transport: McpTransportKind;
  command?: string | null;
  args: string[];
  url?: string | null;
  env: Record<string, string>;
  headers: Record<string, string>;
  secret_env_refs: Record<string, string>;
  secret_header_refs: Record<string, string>;
  configured_secret_env_keys: string[];
  configured_secret_header_keys: string[];
  access_policy: McpAccessPolicy;
  allowed_agent_ids: string[];
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface UpsertMcpIntegrationRequest {
  id?: string | null;
  name: string;
  server_key?: string | null;
  description?: string;
  transport: McpTransportKind;
  command?: string | null;
  args?: string[];
  url?: string | null;
  env?: Record<string, string>;
  headers?: Record<string, string>;
  secret_env?: Record<string, string>;
  secret_headers?: Record<string, string>;
  secret_env_refs?: Record<string, string>;
  secret_header_refs?: Record<string, string>;
  remove_secret_env_keys?: string[];
  remove_secret_header_keys?: string[];
  access_policy?: McpAccessPolicy;
  allowed_agent_ids?: string[];
  enabled?: boolean;
}

export interface UpdateMcpIntegrationRequest {
  name?: string;
  server_key?: string;
  description?: string;
  access_policy?: McpAccessPolicy;
  allowed_agent_ids?: string[];
  enabled?: boolean;
}

// ----------------------------------------------------------------------------
// git.rs (GitHub / GitLab repositories & project git operations)
// ----------------------------------------------------------------------------

export type GitProviderKind = 'github' | 'gitlab' | 'generic';

export interface GitRepoSummary {
  provider: GitProviderKind;
  full_name: string;
  name: string;
  owner: string;
  clone_url: string;
  ssh_url?: string | null;
  html_url?: string | null;
  default_branch?: string | null;
  private: boolean;
  description?: string | null;
}

export interface CreateRemoteRepoRequest {
  name: string;
  description?: string;
  private?: boolean;
  namespace?: string | null;
  auto_init?: boolean;
}

export type ProjectGitMode = 'clone' | 'create_remote' | 'init_local';

export interface ProjectGitSetup {
  mode: ProjectGitMode;
  integration_id?: string | null;
  remote_url?: string | null;
  additional_remote_urls?: string[];
  repo_name?: string | null;
  namespace?: string | null;
  private?: boolean;
  default_branch?: string | null;
  local_path?: string | null;
  create_readme?: boolean;
  push_initial_commit?: boolean;
}

export interface ProjectRepoGitStatus {
  resource_id?: string | null;
  label: string;
  is_primary?: boolean;
  configured: boolean;
  local_path?: string | null;
  branch?: string | null;
  remote_name?: string | null;
  remote_url?: string | null;
  provider?: GitProviderKind | null;
  integration_id?: string | null;
  ahead: number;
  behind: number;
  dirty: boolean;
  changed_files: string[];
  last_commit?: string | null;
  error?: string | null;
}

export interface GitStatusResponse {
  project_id: string;
  configured: boolean;
  local_path?: string | null;
  branch?: string | null;
  remote_name?: string | null;
  remote_url?: string | null;
  provider?: GitProviderKind | null;
  integration_id?: string | null;
  ahead: number;
  behind: number;
  dirty: boolean;
  changed_files: string[];
  last_commit?: string | null;
  error?: string | null;
  repos?: ProjectRepoGitStatus[];
}

export interface GitFetchRequest {
  remote?: string | null;
  prune?: boolean;
  integration_id?: string | null;
  resource_id?: string | null;
}

export interface GitPullRequest {
  remote?: string | null;
  branch?: string | null;
  rebase?: boolean;
  integration_id?: string | null;
  resource_id?: string | null;
}

export interface GitPushRequest {
  remote?: string | null;
  branch?: string | null;
  set_upstream?: boolean;
  force_with_lease?: boolean;
  integration_id?: string | null;
  resource_id?: string | null;
}

export interface GitOperationResponse {
  ok: boolean;
  operation: string;
  local_path: string;
  branch?: string | null;
  remote?: string | null;
  stdout: string;
  stderr: string;
  exit_code: number;
}

// ----------------------------------------------------------------------------
// usage.rs (Session Limits for Subscriptions & Unified Segmented API Cost Bar)
// ----------------------------------------------------------------------------

export type BillingMode = 'subscription' | 'api_key';

export interface UsageLimitWindow {
  label: string;
  window_minutes: number;
  used_pct: number;
  remaining_pct: number;
  used_tokens: number;
  limit_tokens?: number | null;
  used_requests: number;
  resets_at?: string | null;
  source: string;
}

export interface IntegrationUsageSummary {
  integration_id: string;
  name: string;
  provider: AiProviderKind;
  account_label?: string | null;
  status: IntegrationStatus;
  billing_mode: BillingMode;
  plan_label?: string | null;
  session_window?: UsageLimitWindow | null;
  weekly_window?: UsageLimitWindow | null;
  windows?: UsageLimitWindow[];
  period_spend_usd: number;
  period_budget_usd?: number | null;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  request_count: number;
  last_updated_at: string;
}

export interface ApiSpendSegment {
  provider: AiProviderKind;
  provider_key: string;
  label: string;
  color: string;
  spend_usd: number;
  share_of_spend_pct: number;
  share_of_budget_pct: number;
  input_tokens: number;
  output_tokens: number;
  request_count: number;
  integration_ids: string[];
}

export interface ApiCostBarSummary {
  period_label: string;
  period_start: string;
  total_spend_usd: number;
  budget_usd: number;
  remaining_budget_usd: number;
  budget_used_pct: number;
  segments: ApiSpendSegment[];
}

export interface UsageSummaryResponse {
  generated_at: string;
  subscriptions: IntegrationUsageSummary[];
  api_integrations: IntegrationUsageSummary[];
  api_cost_bar: ApiCostBarSummary;
}

export interface RecordUsageRequest {
  integration_id: string;
  agent_id?: string | null;
  project_id?: string | null;
  model?: string | null;
  input_tokens?: number;
  output_tokens?: number;
  cache_read_tokens?: number;
  cache_write_tokens?: number;
  cost_usd?: number | null;
  source?: string | null;
}

export interface UpdateUsageConfigRequest {
  monthly_api_budget_usd?: number | null;
  integration_id?: string | null;
  plan_label?: string | null;
  session_window_hours?: number | null;
  session_limit_tokens?: number | null;
  weekly_limit_tokens?: number | null;
  budget_usd?: number | null;
  reported_session_used_pct?: number | null;
  reported_session_resets_at?: string | null;
  reported_weekly_used_pct?: number | null;
  reported_weekly_resets_at?: string | null;
  clear_reported_override?: boolean;
}

export interface ProviderLoginSession {
  session_id: string;
  integration_id: string;
  provider: AiProviderKind;
  status: LoginFlowStatus;
  command: string[];
  auth_url?: string | null;
  user_code?: string | null;
  output_lines: string[];
  started_at: string;
  finished_at?: string | null;
  error?: string | null;
}

// ----------------------------------------------------------------------------
// transcript.rs (Structured JSONL conversation transcript for live agents)
// ----------------------------------------------------------------------------

export interface AgentTranscriptToolCall {
  name: string;
  summary: string;
  args?: JsonValue | null;
}

export interface AgentTranscriptMessage {
  id: string;
  role: 'user' | 'assistant' | 'error' | 'system' | string;
  text: string;
  thinking?: string | null;
  tool_calls?: AgentTranscriptToolCall[];
  model?: string | null;
  created_at?: string | null;
  /**
   * The client command that delivered this prompt, resolved by the daemon.
   *
   * Identity, so a client can recognise its own message instead of matching the prompt text
   * inside a time window — which failed whenever an echo arrived late, fell outside the loaded
   * page, or repeated words that had been sent before.
   *
   * Absent for messages the daemon cannot attribute (anything predating the receipt, or sent
   * before the last daemon restart), in which case the text fallback still applies.
   */
  command_id?: string | null;
}

export interface AgentTranscriptResponse {
  ok: boolean;
  source: string;
  conversation_id?: string | null;
  messages: AgentTranscriptMessage[];
  total_count?: number;
  start_index?: number;
  has_more?: boolean;
  /** True when the daemon served a fast tail-only cold read while full cache hydration runs. */
  partial?: boolean;
  status?: AgentSessionSpec['status'];
  queued_prompts?: Array<{
    id: string;
    agent_id: string;
    prompt: string;
    source: string;
    waiting_for_infra?: string | null;
    created_at: string;
  }>;
  queue_seq?: number;
  interactive_prompt?: InteractivePromptInfo | null;
  activity?: AgentActivityInfo | null;
  active_goal?: AgentGoalState | null;
  background?: AgentBackgroundActivity | null;
}

// ----------------------------------------------------------------------------
// vm_terminal.rs (Project VMs & Persistent Interactive VM Terminals)
// ----------------------------------------------------------------------------

export type VmTerminalTransport =
  | 'local_shell'
  | 'ssh'
  | 'docker_exec'
  | 'proxmox_console'
  | 'windows_host'
  | 'wsl_distro';

export type ProjectVmRelation =
  | 'default_host'
  | 'linked_resource'
  | 'active_agent'
  | 'local_workspace'
  | 'registered_host';

export type VmTerminalStatus = 'running' | 'exited';

export interface ProjectVmTarget {
  host_id: string;
  name: string;
  provider: HostProviderKind;
  relation: ProjectVmRelation;
  transport: VmTerminalTransport;
  connect_hint: string;
  ssh_target?: string | null;
  lockai_endpoint?: string | null;
  default_driver?: string | null;
  sandbox_ids: string[];
  agent_count: number;
  active_terminals: number;
  can_connect: boolean;
  config_hint?: string | null;
}

export interface VmTerminalSession {
  id: string;
  label: string;
  project_id?: string | null;
  host_id: string;
  host_name: string;
  provider: HostProviderKind;
  transport: VmTerminalTransport;
  target_summary: string;
  sandbox_id?: string | null;
  cwd?: string | null;
  status: VmTerminalStatus;
  exit_code?: number | null;
  cols: number;
  rows: number;
  created_at: string;
}

export interface CreateVmTerminalRequest {
  project_id?: string | null;
  host_id?: string | null;
  sandbox_id?: string | null;
  label?: string | null;
  ssh_target?: string | null;
  save_ssh_target?: boolean;
  cwd?: string | null;
  cols?: number;
  rows?: number;
}

// ----------------------------------------------------------------------------
// Built-In Desktop Browser Preview Tabs (core.browser extension + MCP)
// ----------------------------------------------------------------------------

export interface BrowserPreviewTab {
  id: string;
  url: string;
  title: string;
  project_id?: string | null;
  requester_entity_id?: string | null;
  viewport: 'desktop' | 'tablet' | 'mobile' | string;
  reload_seq: number;
  created_at: string;
  updated_at: string;
}

// ----------------------------------------------------------------------------
// managed_infra.rs (metrodeck-infra, Local PC Host Mode, Multi-Infra, Storage)
// ----------------------------------------------------------------------------

export type ManagedInfraMode = 'host_node' | 'control_plane' | 'local_hosted';

export type InfraAuthMode = 'disabled' | 'pairing_token' | 'oidc';

export type SessionAllocationMode = 'shared_host' | 'vm_per_tenant' | 'vm_per_session';

export type InfraEndpointKind = 'localhost' | 'lan' | 'tailscale' | 'netbird' | 'public';

export type InfraConnectivityMode = 'lan_only' | 'tailscale' | 'netbird' | 'public_port';

export interface InfraEndpointCandidate {
  kind: InfraEndpointKind;
  url: string;
  priority: number;
}

export interface TailscaleSummary {
  installed: boolean;
  active: boolean;
  dns_name?: string | null;
  ip?: string | null;
}

export interface NetbirdSummary {
  installed: boolean;
  active: boolean;
  fqdn?: string | null;
  ip?: string | null;
  management_url?: string | null;
}

export interface FirewallPortHelp {
  port: string;
  windows_powershell: string;
  linux_ufw: string;
  linux_firewalld: string;
}

export interface InfraOidcSettings {
  issuer_url: string;
  client_id: string;
  audience?: string | null;
  admin_groups: string[];
  allowed_subjects?: string[];
  allowed_emails?: string[];
}

export type HostComputeMode = 'active' | 'idle_only' | 'draining' | 'paused';
export type ComputeAccessTier =
  | 'catalog'
  | 'isolated_build'
  | 'container_engine_setup'
  | 'direct_ssh';
export type ComputeIsolationMode = 'auto' | 'vm' | 'container' | 'sandbox_dir' | 'direct_ssh';
export type ComputeWorkspaceSyncMode = 'none' | 'git_patch' | 'archive';
export type ComputeJobStatus =
  | 'queued'
  | 'syncing'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'timed_out'
  | 'killed_by_switch'
  | 'cancelled';

export interface ComputeHostPolicy {
  compute_mode: HostComputeMode;
  kill_switch_engaged: boolean;
  kill_switch_reason?: string | null;
  kill_switch_engaged_at?: string | null;
  owner_present: boolean;
  reclaim_on_owner_active: boolean;
  catalog_visible: boolean;
  catalog_requires_approval: boolean;
  allow_isolated_builds: boolean;
  isolated_builds_require_approval?: boolean;
  allow_direct_ssh: boolean;
  allow_container_network: boolean;
  max_cpu_pct: number;
  max_memory_mb?: number | null;
  max_concurrent_jobs: number;
  /** Share of the machine's cores all running jobs together may use; null = no combined limit. */
  total_cpu_pct?: number | null;
  /** MiB all running jobs together may use; null = no combined limit. */
  total_memory_mb?: number | null;
  /** MiB of disk all running jobs' folders together may use; null = no combined limit. */
  total_disk_mb?: number | null;
  default_grant_ttl_secs: number;
  max_direct_ssh_ttl_secs: number;
  allowed_toolchains?: string[];
  default_container_image?: string | null;
  preferred_container_runtime?: string | null;
  max_cache_mb?: number | null;
  /** Operator-configured job routing priority (0..=100, default 50; higher = preferred first). */
  job_priority?: number;
  updated_at?: string | null;
}

export interface ComputeCacheEntry {
  scope: string;
  name: string;
  size_bytes: number;
  size_mb: number;
  file_count: number;
  modified_at?: string | null;
}

export interface ComputeCapabilities {
  arch: string;
  os: string;
  hostname: string;
  cpu_cores: number;
  toolchains: string[];
  gpu_name?: string | null;
  gpu_vram_mb?: number | null;
  docker_available: boolean;
  container_cli_installed?: boolean;
  container_engine_running?: boolean;
  container_runtime?: string | null;
  container_docker_host?: string | null;
  container_engine_note?: string | null;
  bwrap_available?: boolean;
  seatbelt_available?: boolean;
  proxmox_available: boolean;
  lockai_available: boolean;
  probed_at: string;
}

export interface TelemetryHistoryPoint {
  observed_at: string;
  cpu_usage_pct?: number | null;
  memory_pct?: number | null;
  memory_used_mb?: number | null;
  memory_total_mb?: number | null;
  disk_pct?: number | null;
}

export interface ComputeCatalogEntry {
  infra_id: string;
  name: string;
  is_local: boolean;
  mode: ManagedInfraMode;
  health: HealthState;
  compute_mode: HostComputeMode;
  kill_switch_engaged: boolean;
  accepting_jobs: boolean;
  availability_reason: string;
  owner_present: boolean;
  capabilities?: ComputeCapabilities | null;
  compute_telemetry?: ComputeTelemetry | null;
  telemetry_history?: TelemetryHistoryPoint[];
  active_endpoint?: string | null;
  active_transport?: string | null;
  supported_isolations: ComputeIsolationMode[];
  allow_isolated_builds: boolean;
  allow_direct_ssh: boolean;
  active_jobs: number;
  max_concurrent_jobs: number;
  max_cpu_pct: number;
  max_memory_mb?: number | null;
  authorized_tiers: ComputeAccessTier[];
  requires_approval_for_isolated: boolean;
  requires_approval_for_direct_ssh: boolean;
  job_priority?: number;
  active_long_jobs?: number;
  routing_hint?: string;
  recommendation_score: number;
  tags: string[];
  ssh_configured: boolean;
}

export type ComputeJobPriority = 'low' | 'normal' | 'high';

export interface ComputeJobRecord {
  job_id: string;
  infra_id: string;
  infra_name: string;
  project_id?: string | null;
  requester_entity_id?: string | null;
  access_tier: ComputeAccessTier;
  isolation_used: ComputeIsolationMode;
  command: string;
  workdir?: string | null;
  status: ComputeJobStatus;
  exit_code?: number | null;
  stdout_tail: string;
  stderr_tail: string;
  artifacts_fetched: string[];
  error?: string | null;
  kill_reason?: string | null;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
  duration_ms?: number | null;
  timeout_secs?: number | null;
  effective_cpus?: number | null;
  effective_memory_mb?: number | null;
  effective_disk_mb?: number | null;
  priority?: ComputeJobPriority | string | null;
  cache_volume?: string | null;
  container_runtime?: string | null;
  host_version?: string | null;
}

export type InfraSetupState = 'installing' | 'ready' | 'failed';

export interface ManagedInfraSpec {
  id: string;
  name: string;
  mode: ManagedInfraMode;
  endpoint: string;
  endpoints?: InfraEndpointCandidate[];
  connectivity?: InfraConnectivityMode;
  auth_mode: InfraAuthMode;
  oidc?: InfraOidcSettings | null;
  allocation_mode: SessionAllocationMode;
  drivers: string[];
  has_credentials: boolean;
  health: HealthState;
  version?: string | null;
  last_seen_at?: string | null;
  setup_state?: InfraSetupState | null;
  setup_error?: string | null;
  setup_steps?: string[];
  last_setup_at?: string | null;
  strict_mode?: boolean;
  ssh_target?: string | null;
  ssh_port?: number | null;
  ssh_secret_id?: string | null;
  compute_policy?: ComputeHostPolicy;
  tags: string[];
  metadata: Record<string, string>;
  created_at: string;
  updated_at: string;
}

export interface ProjectInfraBinding {
  infra_id: string;
  label?: string | null;
  workspace_path?: string | null;
  allocation_mode?: SessionAllocationMode | null;
  tags?: string[];
}

export interface LocalHostInfraConfig {
  enabled: boolean;
  auth_mode: InfraAuthMode;
  bind_addr: string;
  public_url?: string | null;
  connectivity?: InfraConnectivityMode;
  endpoints?: InfraEndpointCandidate[];
  oidc?: InfraOidcSettings | null;
  pairing_token_hint?: string | null;
  monitoring_enabled: boolean;
  ups_policy_enabled: boolean;
  compute_policy?: ComputeHostPolicy;
  updated_at: string;
}

export interface LocalInfraStatusResponse {
  ok?: boolean;
  config: LocalHostInfraConfig;
  machine_infra_id?: string | null;
  peer_listener_urls?: string[];
  peer_listener_active?: boolean;
  detected_urls: string[];
  endpoints?: InfraEndpointCandidate[];
  tailscale?: TailscaleSummary;
  netbird?: NetbirdSummary;
  firewall_help?: FirewallPortHelp;
  account_oidc_available?: boolean;
  pairing_url?: string | null;
  pairing_token?: string | null;
  active_sessions?: number;
  updating?: boolean;
  update_state?: string | null;
  update_message?: string | null;
  update_target_version?: string | null;
  update_started_at?: string | null;
}

export interface UpdateLocalInfraRequest {
  enabled?: boolean;
  auth_mode?: InfraAuthMode;
  use_account_oidc?: boolean;
  connectivity?: InfraConnectivityMode;
  bind_addr?: string;
  public_url?: string;
  oidc?: InfraOidcSettings | null;
  rotate_token?: boolean;
  monitoring_enabled?: boolean;
  ups_policy_enabled?: boolean;
}

export type SyncTier = 'tier1_local' | 'tier2_hosted' | 'tier3_enterprise';

export type StorageBackendKind =
  | 'local'
  | 'replicated_dir'
  | 'private_git'
  | 'google_drive'
  | 'homelab_peer'
  | 'external_db';

export interface StorageBackendConfig {
  backend: StorageBackendKind;
  sync_tier?: SyncTier;
  replicated_dir?: string | null;
  git_repo_url?: string | null;
  git_branch: string;
  git_integration_id?: string | null;
  peer_endpoint?: string | null;
  external_db_label?: string | null;
  google_drive_file_id?: string | null;
  google_drive_email?: string | null;
  include_e2ee_vault?: boolean;
  org_id?: string | null;
  auto_sync_enabled: boolean;
  last_sync_at?: string | null;
  last_sync_status?: string | null;
  last_exported_files: number;
  updated_at: string;
}

export interface PluginCapabilityDescriptor {
  id: string;
  name: string;
  version: string;
  tier: SyncTier;
  capabilities: string[];
}

export interface TierCapabilitiesResponse {
  ok: boolean;
  data_sync_tier: SyncTier;
  vault_tier: SyncTier;
  storage_backend: StorageBackendKind;
  include_e2ee_vault: boolean;
  peer_endpoint?: string | null;
  e2ee_vault_present: boolean;
  e2ee_envelope_count: number;
  default_secret_vault?: string | null;
  org_id?: string | null;
  enterprise_plugins: PluginCapabilityDescriptor[];
}

export interface StorageStatusResponse {
  ok?: boolean;
  config: StorageBackendConfig;
  portable_dir: string;
  vault_dir: string;
  secrets_isolated: boolean;
}

export interface ConnectInfraRequest {
  name: string;
  endpoint: string;
  endpoints?: InfraEndpointCandidate[];
  connectivity?: InfraConnectivityMode;
  mode?: ManagedInfraMode;
  auth_mode?: InfraAuthMode;
  use_account_oidc?: boolean;
  auth_token?: string | null;
  oidc?: InfraOidcSettings | null;
  allocation_mode?: SessionAllocationMode;
  tags?: string[];
}

export interface InstallInfraSshRequest {
  name: string;
  ssh_target: string;
  ssh_port?: number;
  ssh_auth_mode?: 'auto' | 'ssh_key' | 'password';
  ssh_secret_id?: string | null;
  ssh_key_path?: string | null;
  ssh_private_key?: string | null;
  ssh_key_name?: string | null;
  ssh_key_passphrase?: string | null;
  ssh_password?: string | null;
  save_ssh_key_to_vault?: boolean;
  ssh_key_vault_source?: SecretSource | null;
  ssh_key_vault_target?: string | null;
  ssh_external_ref?: string | null;
  bootstrap_ssh_key?: boolean;
  mode?: ManagedInfraMode;
  auth_mode?: InfraAuthMode;
  use_account_oidc?: boolean;
  oidc?: InfraOidcSettings | null;
  infra_port?: number;
  connectivity?: InfraConnectivityMode;
  connectivity_methods?: Array<'tailscale' | 'netbird' | 'lan' | 'public_port'>;
  preferred_connectivity?: 'tailscale' | 'netbird' | 'lan' | 'public_port' | null;
  tailscale_endpoint?: string | null;
  netbird_endpoint?: string | null;
  lan_endpoint?: string | null;
  enable_tailscale?: boolean;
  tailscale_auto_install?: boolean;
  tailscale_advertise_subnet?: boolean;
  tailscale_auth_key?: string | null;
  enable_netbird?: boolean;
  netbird_auto_install?: boolean;
  netbird_setup_key?: string | null;
  netbird_management_url?: string | null;
  sudo_password?: string | null;
  open_firewall_port?: boolean;
  public_url?: string | null;
  allocation_mode?: SessionAllocationMode;
  enable_ups?: boolean;
  tags?: string[];
}

export interface InstallInfraProviderRequest {
  name: string;
  provider: 'proxmox' | 'docker' | 'digitalocean' | 'cloud_vm' | string;
  mode?: ManagedInfraMode;
  auth_mode?: InfraAuthMode;
  use_account_oidc?: boolean;
  oidc?: InfraOidcSettings | null;
  connectivity?: InfraConnectivityMode;
  enable_tailscale?: boolean;
  tailscale_auto_install?: boolean;
  tailscale_advertise_subnet?: boolean;
  tailscale_auth_key?: string | null;
  enable_netbird?: boolean;
  netbird_setup_key?: string | null;
  netbird_management_url?: string | null;
  sudo_password?: string | null;
  open_firewall_port?: boolean;
  public_url?: string | null;
  allocation_mode?: SessionAllocationMode;
  endpoint?: string | null;
  region?: string | null;
  template_or_image?: string | null;
  api_token?: string | null;
  tags?: string[];
}

export interface UpdateProjectInfrasRequest {
  default_infra_id?: string | null;
  infra_bindings: ProjectInfraBinding[];
}

export interface MigrateStorageRequest {
  backend: StorageBackendKind;
  sync_tier?: SyncTier;
  replicated_dir?: string | null;
  git_repo_url?: string | null;
  git_branch?: string | null;
  git_integration_id?: string | null;
  peer_endpoint?: string | null;
  peer_auth_token?: string | null;
  external_db_label?: string | null;
  external_db_uri?: string | null;
  google_drive_access_token?: string | null;
  google_drive_email?: string | null;
  include_e2ee_vault?: boolean;
  org_id?: string | null;
  auto_sync_enabled: boolean;
  sync_now?: boolean;
}

export interface SetupTailscaleRequest {
  advertise_lan_subnet?: boolean;
  custom_routes?: string | null;
  auth_key?: string | null;
  sudo_password?: string | null;
  ssh_password?: string | null;
  enable_ssh?: boolean;
  install_windows_client?: boolean;
}

export interface SetupTailscaleResponse {
  ok: boolean;
  installed: boolean;
  active: boolean;
  ip?: string | null;
  dns_name?: string | null;
  auth_url?: string | null;
  advertised_subnet?: string | null;
  needs_sudo_password: boolean;
  admin_console_url: string;
  output: string;
  infra?: ManagedInfraSpec | null;
}

export interface SetupNetbirdRequest {
  setup_key?: string | null;
  management_url?: string | null;
  sudo_password?: string | null;
  ssh_password?: string | null;
  install_windows_client?: boolean;
}

export interface SetupNetbirdResponse {
  ok: boolean;
  installed: boolean;
  active: boolean;
  ip?: string | null;
  fqdn?: string | null;
  management_url?: string | null;
  auth_url?: string | null;
  needs_sudo_password: boolean;
  admin_console_url: string;
  output: string;
  infra?: ManagedInfraSpec | null;
}

// ----------------------------------------------------------------------------
// extensions.rs (Core & Custom Extensions, MCP, Vault Secrets, Visual Policy)
// ----------------------------------------------------------------------------

export type ExtensionKind = 'core' | 'custom';

export type ExtensionRuntime = 'builtin' | 'script' | 'http' | 'mcp_stdio' | 'mcp_http';

export type ExtensionPermissionMode = 'off' | 'ask_approval' | 'auto_allow';

export type ExtensionScope = 'all_projects' | 'selected_projects';

export interface ExtensionSecretField {
  key: string;
  label: string;
  required: boolean;
  description: string;
  is_set: boolean;
}

export interface ExtensionConfigField {
  key: string;
  label: string;
  field_type: 'text' | 'url' | 'number' | 'boolean' | 'select' | string;
  required: boolean;
  description: string;
  default_value?: JsonValue | null;
  options: string[];
}

export interface ExtensionActionSpec {
  name: string;
  description: string;
  args_hint: string;
  default_effect?: PolicyEffect | null;
  expose_to_lockai: boolean;
  review_workflow?: ReviewWorkflowSpec | null;
}

export interface ExtensionPackage {
  id: string;
  name: string;
  version: string;
  available_version?: string | null;
  update_available?: boolean;
  description: string;
  kind: ExtensionKind;
  runtime: ExtensionRuntime;
  extends_core: string[];
  source_url?: string | null;
  endpoint: string;
  args: string[];
  target_infra_id?: string | null;
  enabled: boolean;
  permission_mode: ExtensionPermissionMode;
  scope: ExtensionScope;
  project_ids: string[];
  config_schema: ExtensionConfigField[];
  config_values: Record<string, JsonValue>;
  secret_fields: ExtensionSecretField[];
  actions: ExtensionActionSpec[];
  required_domains: string[];
  compatibility?: CompatibilityRequirements;
  compatibility_report?: CompatibilityReport | null;
  auto_disabled_reason?: string | null;
  health: HealthState;
  health_detail?: string | null;
  tags: string[];
  installed_at: string;
  updated_at: string;
}

export interface ExtensionCatalogItem {
  id: string;
  name: string;
  version: string;
  description: string;
  kind: ExtensionKind;
  runtime: ExtensionRuntime;
  extends_core: string[];
  default_permission_mode: ExtensionPermissionMode;
  actions: ExtensionActionSpec[];
  config_schema: ExtensionConfigField[];
  secret_fields: ExtensionSecretField[];
  compatibility?: CompatibilityRequirements;
  tags: string[];
  installed: boolean;
  installed_version?: string | null;
  update_available?: boolean;
}

export interface InstallExtensionRequest {
  catalog_id?: string | null;
  manifest_url?: string | null;
  git_repo_url?: string | null;
  git_ref?: string | null;
  manifest_subpath?: string | null;
  local_manifest_path?: string | null;
  trust_local_exec?: boolean;
  id?: string | null;
  name?: string | null;
  version?: string | null;
  description?: string | null;
  runtime?: ExtensionRuntime | null;
  extends_core?: string[];
  endpoint?: string | null;
  args?: string[];
  target_infra_id?: string | null;
  enabled?: boolean | null;
  permission_mode?: ExtensionPermissionMode | null;
  scope?: ExtensionScope | null;
  project_ids?: string[];
  config_schema?: ExtensionConfigField[];
  config_values?: Record<string, JsonValue>;
  secret_fields?: ExtensionSecretField[];
  secrets?: Record<string, string>;
  actions?: ExtensionActionSpec[];
  required_domains?: string[];
  compatibility?: CompatibilityRequirements | null;
  tags?: string[];
}

export interface PreviewExtensionSourceRequest {
  git_repo_url?: string | null;
  git_ref?: string | null;
  manifest_subpath?: string | null;
  local_manifest_path?: string | null;
  manifest_url?: string | null;
}

export interface PreviewExtensionSourceResponse {
  ok: boolean;
  manifest: ExtensionPackage;
  resolved_source: string;
  requires_trust_confirmation: boolean;
  security_warnings: string[];
  compatibility_report: CompatibilityReport;
}

export interface UpdateExtensionRequest {
  name?: string;
  description?: string;
  enabled?: boolean;
  permission_mode?: ExtensionPermissionMode;
  scope?: ExtensionScope;
  project_ids?: string[];
  target_infra_id?: string;
  extends_core?: string[];
  endpoint?: string;
  args?: string[];
  config_values?: Record<string, JsonValue>;
  actions?: ExtensionActionSpec[];
  compatibility?: CompatibilityRequirements;
  secrets?: Record<string, string>;
}

export interface TestExtensionActionRequest {
  action_name: string;
  args?: JsonValue;
  project_id?: string | null;
  direct_operator_test?: boolean;
}

// ----------------------------------------------------------------------------
// account_sync.rs (Setup Sync Profile, Linked Accounts, Desktop <-> Android Sync)
// ----------------------------------------------------------------------------

export type SyncStorageMode =
  | 'local_only'
  | 'account_sync'
  | 'google_drive'
  | 'private_git'
  | 'replicated_dir';

export type SyncIdentityProvider = 'google' | 'github' | 'gitlab' | 'oidc' | 'local';

export interface LinkedIdentityAccount {
  id: string;
  provider: SyncIdentityProvider;
  email?: string | null;
  display_name: string;
  avatar_url?: string | null;
  subject: string;
  is_primary: boolean;
  integration_id?: string | null;
  has_vault_token: boolean;
  linked_at: string;
}

export interface SyncedDeviceRecord {
  client_id: string;
  device_name: string;
  platform: string;
  last_sync_at: string;
  collab_endpoints?: string[];
}

export interface SyncedClientPreferences {
  project_tab_order: string[];
  active_project_id?: string | null;
  theme?: string | null;
  spawn_yolo_mode: boolean;
  pinned_project_tabs: boolean;
  extra: Record<string, JsonValue>;
}

export interface SetupSyncProfile {
  profile_id: string;
  onboarding_completed: boolean;
  storage_mode: SyncStorageMode;
  display_name: string;
  primary_email?: string | null;
  cloud_provider?: string | null;
  cloud_sync_endpoint?: string | null;
  auto_sync_android: boolean;
  linked_accounts: LinkedIdentityAccount[];
  devices: SyncedDeviceRecord[];
  preferences: SyncedClientPreferences;
  default_secret_vault?: string | null;
  default_vault_target?: string | null;
  collab_ready: boolean;
  sync_revision: number;
  last_synced_at?: string | null;
  updated_at: string;
}

export interface LinkableIntegrationHint {
  integration_id: string;
  provider: 'google' | 'github' | 'gitlab';
  name: string;
  account_label?: string | null;
  status: string;
}

export interface VaultAuditSummary {
  total_connected: number;
  in_default_vault: number;
  in_other_vault: number;
  in_local_disk: number;
  oauth_cli: number;
  local_project_secrets: number;
  migratable_count: number;
  split_brained: boolean;
}

export interface OnePasswordStatusResponse {
  ok: boolean;
  connected: boolean;
  mode: 'connect' | 'service_account' | 'desktop_cli' | string;
  connect_host: string;
  default_vault: string;
  account: string;
  tls_skip_verify: boolean;
  op_cli_installed: boolean;
  has_token: boolean;
  detail: string;
  updated_at?: string | null;
}

export interface OnePasswordVaultSummary {
  id: string;
  name: string;
  items?: number;
}

export interface HashiCorpVaultStatusResponse {
  ok: boolean;
  connected: boolean;
  cli_fallback_ready: boolean;
  ready: boolean;
  address: string;
  namespace: string;
  kv_mount: string;
  kv_version: number;
  path_prefix: string;
  auth_method: 'token' | 'approle' | string;
  approle_mount: string;
  role_id: string;
  tls_skip_verify: boolean;
  has_token: boolean;
  detail: string;
  updated_at?: string | null;
}

export interface HashiCorpVaultSecretEntry {
  key: string;
  path: string;
  ref: string;
}

export interface DefaultSecretVaultResponse {
  ok: boolean;
  default_secret_vault: string;
  explicit_default_vault?: string | null;
  default_vault_target?: string | null;
  bitwarden_connected: boolean;
  bitwarden_mode?: string;
  onepassword_connected?: boolean;
  onepassword_mode?: string;
  hashicorp_vault_connected?: boolean;
  hashicorp_vault_http_connected?: boolean;
  hashicorp_vault_address?: string;
  external_clis?: ExternalSecretClis;
  summary: VaultAuditSummary;
}

export interface MigrateVaultSecretsResponse {
  ok: boolean;
  target_vault: string;
  migrated_integrations: Array<{
    id: string;
    name: string;
    provider: string;
    external_secret_ref: string;
  }>;
  migrated_project_secrets: Array<{
    id: string;
    name: string;
    external_ref: string;
  }>;
  already_in_vault: string[];
  skipped_oauth: string[];
  errors: Array<{ id: string; name: string; error: string }>;
  summary: VaultAuditSummary;
}

export interface AccountProfileResponse {
  ok?: boolean;
  profile: SetupSyncProfile;
  oauth_configured: {
    google: boolean;
    github: boolean;
    gitlab: boolean;
    oidc: boolean;
  };
  oauth_client_ids?: {
    google?: string | null;
    github?: string | null;
    gitlab?: string | null;
    oidc?: string | null;
    oidc_issuer_url?: string | null;
  };
  oauth_redirect_uri?: string;
  linkable_integrations: LinkableIntegrationHint[];
  android_sync_uri: string;
}

export interface LinkAccountRequest {
  provider: SyncIdentityProvider;
  email?: string | null;
  display_name?: string | null;
  subject?: string | null;
  avatar_url?: string | null;
  integration_id?: string | null;
  access_token?: string | null;
  refresh_token?: string | null;
  id_token?: string | null;
  expires_in?: number | null;
  oidc_issuer_url?: string | null;
  make_primary?: boolean;
}

export interface CompleteOnboardingRequest {
  storage_mode: SyncStorageMode;
  display_name?: string | null;
  cloud_sync_endpoint?: string | null;
  auto_sync_android?: boolean;
  initial_account?: LinkAccountRequest | null;
}

export interface StartOAuthLinkRequest {
  provider: SyncIdentityProvider;
  client_id?: string | null;
  client_secret?: string | null;
  oidc_issuer_url?: string | null;
  redirect_base_url?: string | null;
  mobile_redirect_uri?: string | null;
  save_client_config?: boolean;
  open_host_browser?: boolean;
}

export interface SaveOAuthClientConfigRequest {
  provider: SyncIdentityProvider;
  client_id: string;
  client_secret?: string | null;
  oidc_issuer_url?: string | null;
}

export interface SetupSyncBundle {
  schema_version?: number;
  app_version?: string | null;
  profile: SetupSyncProfile;
  projects: Project[];
  managed_infras: ManagedInfraSpec[];
  extensions: ExtensionPackage[];
  tasks?: TaskItem[];
  notes?: Record<string, Record<string, string>>;
  note_meta?: Record<string, Record<string, string>>;
  note_tombstones?: Record<string, Record<string, string>>;
  project_secrets?: ProjectSecretSpec[];
  secrets?: ProjectSecretSpec[];
  tombstones?: Record<string, string>;
  exported_at: string;
}

export interface PushSetupSyncRequest {
  client_id: string;
  device_name?: string | null;
  platform?: string | null;
  base_revision?: number | null;
  preferences?: SyncedClientPreferences | null;
}

// ----------------------------------------------------------------------------
// secrets.rs (Project & Cross-Project Secrets, External Managers, E2EE Vault)
// ----------------------------------------------------------------------------

export type SecretKind = 'ssh_key' | 'api_token' | 'env_var' | 'certificate' | 'generic';

export type SecretSource =
  | 'local_vault'
  | 'one_password'
  | 'bitwarden'
  | 'hashicorp_vault'
  | 'infisical'
  | 'host_env';

export type SecretInjectionMode = 'host_broker_only' | 'ssh_agent_forward' | 'scoped_agent_env';

export interface ProjectSecretSpec {
  id: string;
  name: string;
  description: string;
  kind: SecretKind;
  source: SecretSource;
  external_ref?: string | null;
  injection_mode: SecretInjectionMode;
  env_var_name?: string | null;
  owner_project_id?: string | null;
  shared_with_projects: string[];
  target_infra_id?: string | null;
  ssh_host_hint?: string | null;
  require_approval: boolean;
  is_set: boolean;
  created_at: string;
  updated_at: string;
}

export interface ExternalSecretClis {
  one_password: boolean;
  bitwarden: boolean;
  bitwarden_bw?: boolean;
  bitwarden_bws?: boolean;
  hashicorp_vault: boolean;
  infisical: boolean;
}

export interface BitwardenStatusResponse {
  ok: boolean;
  mode: 'vault' | 'secrets_manager';
  server_url: string;
  email?: string | null;
  bw_installed: boolean;
  bws_installed: boolean;
  has_api_key: boolean;
  has_session: boolean;
  has_bws_token: boolean;
  bws_secret_count?: number | null;
  cli_status: string;
  unlocked: boolean;
  connected: boolean;
  detail?: string | null;
  updated_at?: string | null;
  native_sdk?: boolean;
  /** Present after configure: whether every stored Bitwarden reference resolves on this host. */
  access_check?: SecretAccessCheckResponse;
}

/** Vault backend family used by the bulk secret-access check. */
export type SecretAccessBackend =
  | 'bitwarden'
  | 'one_password'
  | 'hashicorp_vault'
  | 'infisical'
  | 'host_env'
  | 'local_vault'
  | 'unknown';

export interface SecretAccessCheckItem {
  kind: 'project_secret' | 'integration';
  id: string;
  name: string;
  backend: SecretAccessBackend;
  /** External pointer such as `bws://…` or `op://…` (never a secret value). */
  reference?: string;
  ok: boolean;
  error?: string;
  hint?: string;
}

/** `POST /api/v1/secrets/verify-all` — resolved values are never returned. */
export interface SecretAccessCheckResponse {
  ok: boolean;
  checked: number;
  passed: number;
  failed: number;
  by_backend: Record<string, { checked: number; failed: number }>;
  /** Failures first. */
  items: SecretAccessCheckItem[];
  message: string;
}

/** Per-device switch for carrying CLI OAuth sessions in the E2EE vault (default: off). */
export type CliSessionProvider = 'anthropic' | 'openai' | 'gemini' | 'github' | 'gitlab';

export interface CliSessionSyncPolicy {
  sync_cli_sessions: boolean;
  per_provider: Partial<Record<CliSessionProvider, boolean>>;
  updated_at?: string | null;
}

export interface ConfigureBitwardenRequest {
  mode?: 'vault' | 'secrets_manager';
  server_url?: string | null;
  email?: string | null;
  client_id?: string | null;
  client_secret?: string | null;
  session_key?: string | null;
  bws_access_token?: string | null;
}

export interface UnlockBitwardenRequest {
  master_password?: string | null;
  session_key?: string | null;
  totp_code?: string | null;
}

export interface CreateProjectSecretRequest {
  name: string;
  description?: string;
  kind?: SecretKind;
  source?: SecretSource;
  external_ref?: string | null;
  value?: string | null;
  injection_mode?: SecretInjectionMode;
  env_var_name?: string | null;
  owner_project_id?: string | null;
  shared_with_projects?: string[];
  target_infra_id?: string | null;
  ssh_host_hint?: string | null;
  require_approval?: boolean;
}

export interface UpdateProjectSecretRequest {
  name?: string;
  description?: string;
  kind?: SecretKind;
  source?: SecretSource;
  external_ref?: string;
  value?: string;
  injection_mode?: SecretInjectionMode;
  env_var_name?: string;
  shared_with_projects?: string[];
  target_infra_id?: string;
  ssh_host_hint?: string;
  require_approval?: boolean;
}

export interface PushExternalSecretRequest {
  name: string;
  description?: string;
  kind?: SecretKind;
  source: SecretSource;
  value: string;
  external_target?: string | null;
  injection_mode?: SecretInjectionMode;
  env_var_name?: string | null;
  owner_project_id?: string | null;
  target_infra_id?: string | null;
  ssh_host_hint?: string | null;
}

// ----------------------------------------------------------------------------
// updater.rs (Unified Versioning, Release Channels, Self-Update & Rollback)
// ----------------------------------------------------------------------------

export type UpdateChannel = 'alpha' | 'branch';

export interface BranchInfo {
  name: string;
  git_ref: string;
  sha: string;
  subject: string;
  committer_date: string;
  ahead_of_main: number;
  behind_main: number;
  touches_backend: boolean;
  touches_ui: boolean;
  touches_migrations: boolean;
  is_remote_only: boolean;
  is_main: boolean;
  recommended_mode: 'ui_only' | 'sandbox' | string;
}

export interface ActiveBranchSession {
  branch: string;
  slug: string;
  sha: string;
  mode: 'ui_only' | 'sandbox' | 'live' | string;
  worktree_path: string;
  ui_dist_path?: string | null;
  ui_preview_path?: string | null;
  sandbox_port?: number | null;
  sandbox_pid?: number | null;
  sandbox_tmux_socket?: string | null;
  started_at: string;
}

export interface BranchJobStatus {
  state:
    | 'idle'
    | 'preparing'
    | 'building_ui'
    | 'building_daemon'
    | 'starting_sandbox'
    | 'swapping_live'
    | 'active'
    | 'stopping'
    | 'failed'
    | string;
  branch?: string | null;
  mode?: string | null;
  message?: string | null;
  error?: string | null;
  logs: string[];
  started_at?: string | null;
  finished_at?: string | null;
}

export interface BranchesOverviewResponse {
  ok: boolean;
  repo_dir?: string | null;
  current_daemon_branch: string;
  current_daemon_sha: string;
  is_sandbox_daemon: boolean;
  sandbox_branch_name?: string | null;
  alpha_fallback_available: boolean;
  branches: BranchInfo[];
  active?: ActiveBranchSession | null;
  job: BranchJobStatus;
}

export interface ActivateBranchRequest {
  branch: string;
  mode?: 'auto' | 'ui_only' | 'sandbox' | 'live';
  allow_migrations?: boolean;
}

export interface StopBranchRequest {
  restore_live_alpha?: boolean;
}

export interface RepoVersionSnapshot {
  path: string;
  branch: string;
  head_sha: string;
  dirty: boolean;
  remote_url?: string | null;
  latest_tag?: string | null;
  ahead_count: number;
  behind_count: number;
  package_version?: string | null;
}

export interface DataSchemaVersions {
  sqlite_schema_version: number;
  sqlite_latest_version: number;
  sqlite_applied_migrations: string[];
  portable_tree_schema_version: number;
  sync_bundle_schema_version: number;
  vault_archive_version: number;
}

export interface PqcPostureInfo {
  tls_outbound_pqc_active: boolean;
  tls_kx_groups: string[];
  daemon_tls_enabled: boolean;
  vault_at_rest: string;
  vault_asymmetric_kem: string;
  oidc_supported_algs: string[];
  release_signing: string;
  release_signing_key_configured: boolean;
  release_signature_required: boolean;
  ssh_kex_preferred: string;
}

export interface BuildVersionInfo {
  service: string;
  version: string;
  git_sha: string;
  git_full_sha: string;
  git_branch: string;
  git_dirty: boolean;
  build_time: string;
  target_triple: string;
  build_profile: string;
  protocol_version: number;
  supported_apis?: string[];
  schema_versions?: DataSchemaVersions | null;
  pqc_status?: PqcPostureInfo | null;
  started_at: string;
  uptime_secs: number;
  executable_path?: string | null;
  binary_drift_detected: boolean;
  source_repo?: RepoVersionSnapshot | null;
  dashboard_repo?: RepoVersionSnapshot | null;
  changelog_excerpt?: string | null;
}

export interface IncomingCommit {
  sha: string;
  subject: string;
  author: string;
  date: string;
}

export interface UpdateConfig {
  channel: UpdateChannel | string;
  auto_check: boolean;
  auto_apply: boolean;
  release_repo: string;
  dashboard_repo: string;
  custom_manifest_url?: string | null;
  source_repo_dir?: string | null;
  dashboard_repo_dir?: string | null;
}

export interface CompanionToolStatus {
  name: string;
  cargo_package: string;
  description: string;
  bundle_group: 'core' | 'tools' | string;
  installed: boolean;
  installed_path?: string | null;
  installed_version?: string | null;
  latest_version?: string | null;
  update_available: boolean;
  asset_name?: string | null;
  download_url?: string | null;
  asset_sha256?: string | null;
  last_update_result?: string | null;
}

export interface UpdateCheckResult {
  checked_at: string;
  channel: string;
  source: string;
  current_version: string;
  available_version?: string | null;
  update_available: boolean;
  restart_required: boolean;
  release_url?: string | null;
  release_notes?: string | null;
  published_at?: string | null;
  asset_url?: string | null;
  asset_name?: string | null;
  asset_sha256?: string | null;
  incoming_commits: IncomingCommit[];
  status_message: string;
  companion_tools?: CompanionToolStatus[];
}

export interface UpdateJobState {
  state:
    | 'idle'
    | 'checking'
    | 'downloading'
    | 'pulling'
    | 'building'
    | 'installing'
    | 'completed'
    | 'failed'
    | string;
  strategy?: string | null;
  started_at?: string | null;
  finished_at?: string | null;
  message?: string | null;
  error?: string | null;
  logs: string[];
  restart_required: boolean;
  compatibility_summary?: CompatibilitySummary | null;
}

export interface RollbackBackupInfo {
  path: string;
  version_label: string;
  modified_at?: string | null;
}

export interface SystemUpdateStatusResponse {
  ok: boolean;
  version_info: BuildVersionInfo;
  config: UpdateConfig;
  last_check?: UpdateCheckResult | null;
  check?: UpdateCheckResult | null;
  job: UpdateJobState;
  rollback_backups: RollbackBackupInfo[];
  companion_tools?: CompanionToolStatus[];
}

export interface UpdateConfigPatch {
  channel?: UpdateChannel | string;
  auto_check?: boolean;
  auto_apply?: boolean;
  release_repo?: string;
  dashboard_repo?: string;
  custom_manifest_url?: string;
}

export interface ApplyUpdateRequest {
  strategy?: 'auto' | 'git' | 'release';
  rebuild_dashboard?: boolean;
  auto_restart?: boolean;
}

// =============================================================================
// Per-Infra Rotating Auth & Multi-Vault Secret Broker Leases
// =============================================================================

export type InfraLeaseStatus = 'active' | 'revoked' | 'compromised_reuse_detected';

export interface InfraTokenFamilyInfo {
  family_id: string;
  infra_id: string;
  label: string;
  status: InfraLeaseStatus;
  allowed_project_ids: string[];
  allowed_secret_ids: string[];
  allowed_scopes: string[];
  access_ttl_secs: number;
  refresh_ttl_secs: number;
  rotation_count: number;
  created_at: string;
  last_rotated_at?: string | null;
  last_used_at?: string | null;
  access_expires_at?: string | null;
  refresh_expires_at?: string | null;
  revoked_at?: string | null;
  revoked_reason?: string | null;
}

export interface IssueInfraLeaseRequest {
  label?: string;
  allowed_project_ids?: string[];
  allowed_secret_ids?: string[];
  allowed_scopes?: string[];
  access_ttl_secs?: number;
  refresh_ttl_secs?: number;
}

export interface IssueInfraLeaseResponse {
  ok: boolean;
  family: InfraTokenFamilyInfo;
  access_token: string;
  refresh_token: string;
}

export interface RevokeInfraLeaseRequest {
  family_id?: string | null;
  reason?: string | null;
}

export interface RevokeInfraLeaseResponse {
  ok: boolean;
  infra_id: string;
  revoked_count: number;
  families: InfraTokenFamilyInfo[];
}

export type InfraLeaseAuditAction =
  | 'issued'
  | 'rotated'
  | 'reuse_detected'
  | 'revoked'
  | 'secret_resolved'
  | 'denied';

export interface InfraLeaseAuditEvent {
  id: string;
  infra_id: string;
  family_id: string;
  action: InfraLeaseAuditAction;
  detail: string;
  secret_id?: string | null;
  created_at: string;
}

export interface ListInfraLeasesResponse {
  ok: boolean;
  infra_id: string;
  families: InfraTokenFamilyInfo[];
  audit: InfraLeaseAuditEvent[];
}

// ============================================================================
// Optional WebSocket Realtime Collaboration Layer (Presence, Live Drafts, Notes, Org)
// ============================================================================

export type CollabRole = 'owner' | 'admin' | 'editor' | 'viewer';

export type CollabScope =
  | { kind: 'personal'; profile_id: string }
  | { kind: 'org'; org_id: string; workspace_id?: string | null };

export interface CollabActor {
  user_id: string;
  client_id: string;
  display_name: string;
  email?: string | null;
  device_name: string;
  platform: string;
  role: CollabRole;
}

export interface CollabConfig {
  enabled: boolean;
  allow_draft_sync: boolean;
  allow_note_live_sync: boolean;
  allow_presence: boolean;
  org_id?: string | null;
  workspace_id?: string | null;
  relay_url?: string | null;
  max_peers_per_room: number;
  max_payload_bytes: number;
}

export interface UpdateCollabConfigRequest {
  enabled?: boolean;
  allow_draft_sync?: boolean;
  allow_note_live_sync?: boolean;
  allow_presence?: boolean;
  org_id?: string | null;
  workspace_id?: string | null;
  relay_url?: string | null;
}

export interface CollabTextOp {
  base_version: number;
  index: number;
  delete_count: number;
  insert: string;
  client_op_id?: number | null;
}

export interface CollabPresenceEntry {
  actor: CollabActor;
  room_id: string;
  activity: string;
  cursor_start?: number | null;
  cursor_end?: number | null;
  cursor_line?: number | null;
  cursor_col?: number | null;
  cursor_x?: number | null;
  cursor_y?: number | null;
  selected_ids?: string[] | null;
  active_tool?: string | null;
  last_seen_at: string;
}

export interface CollabDraftState {
  room_id: string;
  project_id: string;
  session_key: string;
  text: string;
  cursor_start?: number | null;
  cursor_end?: number | null;
  version: number;
  ops?: CollabTextOp[];
  updated_by: CollabActor;
  updated_at: string;
}

export interface CollabDraftAck {
  room_id: string;
  project_id: string;
  session_key: string;
  version: number;
  client_op_id?: number | null;
  text: string;
  ops?: CollabTextOp[];
  cursor_start?: number | null;
  cursor_end?: number | null;
}

export interface CollabNoteLiveState {
  room_id: string;
  project_id: string;
  rel_path: string;
  base_version?: number | null;
  content?: string | null;
  cursor_line?: number | null;
  cursor_col?: number | null;
  revision: number;
  dirty: boolean;
  updated_by: CollabActor;
  updated_at: string;
}

export interface CollabStatusResponse {
  ok: boolean;
  config: CollabConfig;
  scope: CollabScope;
  active_connections: number;
  active_rooms: number;
  peers: CollabActor[];
}

// ============================================================================
// Transferable Agent Capsules & Long-Lived Subagent Pool
// ============================================================================

export type AgentCapsuleKind = 'agent' | 'subagent_pool';
export type AgentSecurityProfile = 'isolated' | 'guarded' | 'spicy';
export type CapsuleCompatibilityLevel = 'compatible' | 'warn_harness_skew' | 'incompatible';

export interface CapsuleReplicationState {
  backend: string;
  status: string;
  remote_ref?: string | null;
  replicated_at?: string | null;
  last_error?: string | null;
}

export interface AgentCapsuleSummary {
  capsule_id: string;
  kind: AgentCapsuleKind;
  pool_id?: string | null;
  source_agent_id?: string | null;
  project_id?: string | null;
  label: string;
  runtime: AgentRuntime;
  transport: AgentTransport;
  security_profile: AgentSecurityProfile;
  harness_version: string;
  adapter_id: string;
  adapter_version: number;
  runtime_cli_version?: string | null;
  conversation_id?: string | null;
  notes?: string | null;
  last_worked_on?: string | null;
  tags: string[];
  file_count: number;
  size_bytes: number;
  uncompressed_bytes: number;
  payload_sha256: string;
  replication: CapsuleReplicationState;
  created_at: string;
}

export interface CapsuleCompatibilityReport {
  level: CapsuleCompatibilityLevel;
  reasons: string[];
  source_harness_version: string;
  current_harness_version: string;
  source_schema_version: number;
  current_schema_version: number;
  source_adapter_id: string;
  source_adapter_version: number;
  current_adapter_version: number;
}

export interface CapsuleReplicationConfig {
  auto_replicate_on_save: boolean;
  provider_override?: string | null;
  external_endpoint_url?: string | null;
  external_auth_header?: string | null;
  max_capsule_mb?: number | null;
}

export interface CreateAgentCapsuleRequest {
  label?: string;
  notes?: string;
  handoff_notes?: string;
  last_worked_on?: string;
  tags?: string[];
  pool_id?: string;
  replicate?: boolean;
}

export interface RestoreAgentCapsuleRequest {
  name?: string;
  project_id?: string;
  target_cwd?: string;
  target_infra_id?: string;
  integration_id?: string;
  override_security_profile?: AgentSecurityProfile;
  override_transport?: AgentTransport;
  override_model?: string;
  preserve_conversation_id?: boolean;
  start_immediately?: boolean;
}

export interface TransferAgentRequest {
  target_infra_id: string;
  target_project_id?: string;
  target_cwd?: string;
  target_integration_id?: string;
  override_security_profile?: AgentSecurityProfile;
  override_name?: string;
  pause_source?: boolean;
  preserve_conversation_id?: boolean;
  notes?: string;
  replicate?: boolean;
}

export type SubagentResidencyMode = 'always_warm' | 'warm_ttl' | 'on_demand';
export type SubagentPoolState = 'warm_idle' | 'busy' | 'dormant_capsule' | 'recovering';
export type SubagentResumeMode = 'auto' | 'resume_capsule' | 'fresh_with_notes';
export type SubagentWorkspaceMode = 'clean_scratch' | 'project_worktree' | 'project_workspace';

export interface SubagentPoolDispatchRecord {
  dispatch_id: string;
  requested_by_agent_id?: string | null;
  prompt_preview: string;
  resume_mode_used: SubagentResumeMode;
  workspace_mode: SubagentWorkspaceMode;
  dispatched_at: string;
  completed_at?: string | null;
  summary?: string | null;
}

export interface SubagentPoolMember {
  pool_id: string;
  name: string;
  role: string;
  description: string;
  capabilities: string[];
  runtime: AgentRuntime;
  transport: AgentTransport;
  security_profile: AgentSecurityProfile;
  model?: string | null;
  effort?: string | null;
  project_id?: string | null;
  infra_id?: string | null;
  integration_id?: string | null;
  mcp_ids: string[];
  residency_mode: SubagentResidencyMode;
  warm_ttl_secs: number;
  auto_clear_scratch: boolean;
  cold_resume_turn_threshold: number;
  scratch_dir?: string | null;
  active_agent_id?: string | null;
  latest_capsule_id?: string | null;
  state: SubagentPoolState;
  warm_cache_likely: boolean;
  last_worked_on?: string | null;
  handoff_notes?: string | null;
  learned_facts: string[];
  dispatch_count: number;
  estimated_turns_in_capsule: number;
  last_active_at?: string | null;
  recent_dispatches: SubagentPoolDispatchRecord[];
  created_at: string;
  updated_at: string;
}

export interface RegisterSubagentPoolRequest {
  pool_id?: string;
  name: string;
  role: string;
  description?: string;
  capabilities?: string[];
  runtime?: AgentRuntime;
  transport?: AgentTransport;
  security_profile?: AgentSecurityProfile;
  model?: string;
  effort?: string;
  project_id?: string;
  infra_id?: string;
  integration_id?: string;
  mcp_ids?: string[];
  residency_mode?: SubagentResidencyMode;
  warm_ttl_secs?: number;
  auto_clear_scratch?: boolean;
  cold_resume_turn_threshold?: number;
  initial_handoff_notes?: string;
  seed_from_agent_id?: string;
  seed_from_capsule_id?: string;
}

export interface DispatchSubagentPoolRequest {
  prompt: string;
  requested_by_agent_id?: string;
  project_id?: string;
  resume_mode?: SubagentResumeMode;
  workspace_mode?: SubagentWorkspaceMode;
  clear_scratch_before_dispatch?: boolean;
  delivery_mode?: 'queue' | 'steer';
}

export interface SaveSubagentPoolNotesRequest {
  last_worked_on?: string;
  handoff_notes?: string;
  learned_facts?: string[];
  append_facts?: string[];
  snapshot_capsule?: boolean;
  replicate_capsule?: boolean;
  clear_scratch?: boolean;
  hibernate_now?: boolean;
  dispatch_summary?: string;
}

// Helpers for Rust externally-tagged Custom(String) enums
export function formatKind(
  kind:
    | EntityKind
    | InfraKind
    | ApprovalKind
    | AgentRuntime
    | ProjectResourceKind
    | AiProviderKind
): string {
  if (typeof kind === 'string') return kind;
  return kind.custom;
}
